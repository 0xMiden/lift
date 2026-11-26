//! Drive a synthetic loan through the participant APIs and confirm its receipts.

use std::{io::Read, time::Duration};

use anyhow::{Context, Result, bail, ensure};
use drex_participant::http::HttpClient;
use http::{
    Request, StatusCode,
    header::{AUTHORIZATION, CONTENT_TYPE},
};
use miden_client::rpc::NodeRpcClient;
use miden_protocol::{Word, note::NoteId};
use serde::{Deserialize, Serialize};

use crate::{confirm_transaction, reserve::read_client};

#[derive(Deserialize, Serialize)]
pub struct Scenario {
    pub genesis: String,
    pub loan: String,
    pub fidc: Participant,
    pub scd: Participant,
    pub borrower: Participant,
}

#[derive(Deserialize, Serialize)]
pub struct Participant {
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
}

impl Participant {
    async fn request(&self, http: &HttpClient, path: &str, payload: &[u8]) -> Result<Response> {
        let mut request = Request::post(format!("{}{path}", self.url.trim_end_matches('/')))
            .header(CONTENT_TYPE, "application/octet-stream");
        if let Some(token) = &self.token {
            request = request.header(AUTHORIZATION, format!("Bearer {token}"));
        }
        let request = request.body(payload.to_vec().into())?;
        let (status, body) = http
            .send(request, Duration::from_secs(420))
            .await
            .with_context(|| format!("POST {path}"))?;
        Ok(Response {
            status,
            body: body.to_vec(),
        })
    }

    pub(crate) async fn post(
        &self,
        http: &HttpClient,
        path: &str,
        payload: &[u8],
    ) -> Result<String> {
        self.request(http, path, payload)
            .await?
            .text()
            .with_context(|| format!("POST {path}"))
    }
}

struct Response {
    status: StatusCode,
    body: Vec<u8>,
}

impl Response {
    fn text(self) -> Result<String> {
        ensure!(
            self.status.is_success(),
            "{} — {}",
            self.status,
            String::from_utf8_lossy(&self.body)
        );
        Ok(String::from_utf8(self.body)?)
    }
}

pub async fn run(rpc: &str, expect_rejection: bool, resume: bool) -> Result<()> {
    const MAX_SCENARIO: u64 = 1024 * 1024;
    let mut bytes = Vec::new();
    std::io::stdin()
        .lock()
        .take(MAX_SCENARIO + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MAX_SCENARIO,
        "E2E scenario is too large"
    );
    let Scenario {
        genesis,
        loan,
        fidc,
        scd,
        borrower,
    } = serde_json::from_slice(&bytes).context("reading the E2E scenario from stdin")?;
    let rpc = read_client(rpc, Word::try_from(genesis.as_str())?).await?;
    let loan = Word::try_from(loan.as_str())?;
    let action = |name: &str| format!("/loans/{loan}/{name}");
    let http = HttpClient::default();

    if !resume {
        let funding = fidc.post(&http, &action("reserve"), &[]).await?;
        let fields: Vec<_> = funding.split_whitespace().collect();
        let ["reserve", reserve, "block", height, ..] = fields.as_slice() else {
            bail!("invalid funding receipt");
        };
        let reserve = NoteId::try_from_hex(reserve)?;
        let height: u32 = height.parse()?;
        let published = rpc.get_note_by_id(reserve).await?;
        ensure!(
            published.id() == reserve
                && published.inclusion_proof().location().block_num().as_u32() == height,
            "funding receipt differs from the confirmed reserve"
        );
        println!("reserve {reserve} block {height}");

        scd.post(&http, &action("verify"), &[]).await?;
        let accepted = borrower.request(&http, &action("accept"), &[]).await?;
        if expect_rejection {
            let reason = String::from_utf8(accepted.body)?;
            ensure!(
                accepted.status == StatusCode::BAD_REQUEST
                    && reason.contains("offer differs from the borrower's agreed terms"),
                "borrower did not reject the mismatched terms: {} — {reason}",
                accepted.status
            );
            let denied = scd.request(&http, &action("settle"), &[]).await?;
            ensure!(
                denied.status == StatusCode::BAD_REQUEST
                    && String::from_utf8_lossy(&denied.body)
                        .contains("no matching acceptance message for this loan"),
                "SCD did not require the borrower's acceptance for this loan"
            );
            let unsettled = scd.post(&http, &action("unsettled"), &[]).await?;
            ensure!(
                unsettled.starts_with(&format!("reserve {reserve} unspent through block ")),
                "SCD did not confirm that the rejected loan stayed unsettled"
            );
            println!("{reason}\n{unsettled}");
            return Ok(());
        }

        accepted.text().context("borrower acceptance")?;
    }
    let settlement = confirm_retry(&http, &rpc, &scd, &action("settle"), "settlement").await?;
    let claims = scd.post(&http, &action("deliver-claims"), &[]).await?;
    ensure!(
        claims.lines().next() == Some(settlement.as_str()),
        "claims refer to a different settlement"
    );
    for (party, stage) in [(&borrower, "borrower-claim"), (&fidc, "fidc-claim")] {
        confirm_retry(&http, &rpc, party, &action("claim"), stage).await?;
    }
    Ok(())
}

async fn confirm_retry(
    http: &HttpClient,
    rpc: &dyn NodeRpcClient,
    party: &Participant,
    path: &str,
    stage: &str,
) -> Result<String> {
    let receipt = match party.request(http, path, &[]).await {
        Ok(response) => response.text().with_context(|| format!("POST {path}"))?,
        Err(error) => party
            .post(http, path, &[])
            .await
            .with_context(|| format!("initial POST {path} failed: {error}"))?,
    };
    ensure!(
        party.post(http, path, &[]).await? == receipt,
        "retry returned a different {stage} receipt"
    );
    let fields: Vec<_> = receipt.split_whitespace().collect();
    let [label, transaction, "block", height] = fields.as_slice() else {
        bail!("invalid {stage} receipt");
    };
    ensure!(*label == stage, "expected a {stage} receipt");
    let transaction = Word::try_from(*transaction)?;
    let height = height.parse()?;
    confirm_transaction(rpc, transaction, height).await?;
    println!("{stage} confirmed {transaction} block {height}");
    Ok(receipt)
}
