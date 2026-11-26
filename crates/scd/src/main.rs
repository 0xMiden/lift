mod acceptance;
mod dashboard;
mod settlement;

use std::{path::PathBuf, sync::Arc};

use anyhow::{Context, Result, ensure};
use axum::{
    Router,
    body::Bytes,
    extract::{Path, State},
    http::Uri,
    routing::{get, post},
};
use drex_atomic_ccb::{
    contracts::CcbContracts,
    messages::{MessageKind, Role},
    offer::{Offer, decode_message},
};
use drex_participant::{
    ApiError, Messenger, agreements,
    bootstrap::issuer_dir,
    config::http_endpoint,
    deployment::Options,
    files::{private_dir, save},
    http::HttpClient,
    run_operation, serve,
    wallet::{BRL_FAUCET, CCB_ISSUER, ParticipantWallet, approval_key, open_wallet},
};
use drex_scd::reserve::ReserveVerifier;
use miden_client::{
    Client,
    keystore::FilesystemKeyStore,
    rpc::{GrpcClient, VerifyingRpcClient},
};
use miden_client_sqlite_store::SqliteStore;
use miden_protocol::{
    Word,
    account::AccountId,
    note::{Note, NoteId},
    utils::serde::Serializable,
};
use tokio::sync::Mutex;

struct Scd {
    state: PathBuf,
    wallet: Client<FilesystemKeyStore>,
    issuer_wallet: Client<FilesystemKeyStore>,
    issuer_store: Arc<SqliteStore>,
    settlement_journal: PathBuf,
    rpc: Arc<VerifyingRpcClient<GrpcClient>>,
    genesis: Word,
    account: AccountId,
    issuer: AccountId,
    contracts: CcbContracts,
    messenger: Arc<Messenger>,
    acceptances: Arc<acceptance::Acceptances>,
    http: HttpClient,
    relayer_url: Uri,
}

#[tokio::main]
async fn main() -> Result<()> {
    Options::run(Role::Scd, serve_backend).await
}

async fn serve_backend(state: PathBuf, wallet: ParticipantWallet) -> Result<()> {
    let relayer_url = http_endpoint("LIFT_RELAYER_URL")?;
    let ParticipantWallet {
        client: wallet,
        rpc,
        genesis,
        account,
        ..
    } = wallet;
    let issuer: AccountId = wallet
        .get_setting(CCB_ISSUER.into())
        .await?
        .context("wallet has no CCB issuer")?;
    let issuer_dir = issuer_dir(&state, issuer);
    let issuer_state = open_wallet(&issuer_dir, true).await?;
    ensure!(
        issuer_state.account == issuer && issuer_state.genesis == genesis,
        "issuer store belongs to a different account or chain"
    );
    approval_key(&issuer_state.client, issuer)
        .await
        .context("bootstrap the SCD wallet with its CCB faucet signing key")?;
    let brl_faucet = wallet
        .get_setting(BRL_FAUCET.into())
        .await?
        .context("wallet has no BRL faucet")?;
    let contracts = CcbContracts::compile(brl_faucet)?;
    let messenger = Arc::new(Messenger::load(&state, genesis, Role::Scd, account)?);
    let acceptances = Arc::new(acceptance::Acceptances::open(&state, rpc.clone()).await?);
    let backend = Scd {
        state,
        wallet,
        issuer_wallet: issuer_state.client,
        issuer_store: issuer_state.store,
        settlement_journal: issuer_dir.join("settlement.transaction"),
        rpc,
        genesis,
        account,
        issuer,
        contracts,
        messenger: messenger.clone(),
        acceptances: acceptances.clone(),
        http: HttpClient::default(),
        relayer_url,
    };

    let api = Router::new()
        .route("/dashboard", get(dashboard::overview))
        .route("/loans", post(register_loan))
        .route("/loans/{loan}/verify", post(verify_reserve))
        .route("/loans/{loan}/unsettled", post(check_unsettled))
        .route("/loans/{loan}/settle", post(submit))
        .route("/loans/{loan}/deliver-claims", post(deliver_claims))
        .with_state(Arc::new(Mutex::new(backend)));
    let inbox = acceptances.inbox(messenger.clone());
    serve(messenger, api, inbox).await
}

async fn register_loan(
    State(scd): State<Arc<Mutex<Scd>>>,
    body: Bytes,
) -> Result<String, ApiError> {
    let agreement @ (fund, offer): (AccountId, Offer) = decode_message(&body)?;
    let scd = scd.lock().await;
    scd.check_offer(&offer)?;
    offer.validate_terms()?;
    scd.messenger.check_peer_account(Role::Fidc, fund)?;
    scd.acceptances.check_previous_offer(&offer)?;
    let previous = if scd
        .reserve_dir(offer.commitment())
        .join("scd-offer.bin")
        .try_exists()?
    {
        let (reserve, checked) = scd.verified_reserve(&offer)?;
        scd.reserve_note(&offer, fund, reserve)?;
        Some(settlement::saved_payout(&scd.authorization_path(&offer, reserve))?.map(|_| checked))
    } else {
        None
    };
    let registered = agreements::register(&scd.state, offer.bond.to_id_word(), &agreement)?;
    if let Some(authorized) = previous {
        scd.acceptances
            .restore(offer, &scd.messenger, authorized)
            .await?;
    }
    Ok(registered)
}

async fn verify_reserve(
    State(scd): State<Arc<Mutex<Scd>>>,
    Path(loan): Path<String>,
) -> Result<String, ApiError> {
    run_operation(scd, async move |scd| {
        let (fund, offer) = agreements::load(&scd.state, &loan)?;
        scd.verify_reserve(offer, fund, false).await
    })
    .await
}

async fn check_unsettled(
    State(scd): State<Arc<Mutex<Scd>>>,
    Path(loan): Path<String>,
) -> Result<String, ApiError> {
    run_operation(scd, async move |scd| {
        let (fund, offer) = agreements::load(&scd.state, &loan)?;
        scd.verify_reserve(offer, fund, true).await
    })
    .await
}

async fn submit(
    State(scd): State<Arc<Mutex<Scd>>>,
    Path(loan): Path<String>,
) -> Result<String, ApiError> {
    run_operation(scd, async move |scd| {
        let (fund, offer) = agreements::load(&scd.state, &loan)?;
        let (id, block) = scd.submit(offer, fund).await?;
        Ok(format!("settlement {id} block {block}"))
    })
    .await
}

async fn deliver_claims(
    State(scd): State<Arc<Mutex<Scd>>>,
    Path(loan): Path<String>,
) -> Result<String, ApiError> {
    run_operation(scd, async move |scd| {
        let (fund, offer) = agreements::load(&scd.state, &loan)?;
        scd.deliver_claims(offer, fund).await
    })
    .await
}

impl Scd {
    fn check_offer(&self, offer: &Offer) -> Result<()> {
        ensure!(
            offer.genesis == self.genesis,
            "agreed offer belongs to a different chain"
        );
        ensure!(
            offer.scd == self.account,
            "agreed offer belongs to a different SCD"
        );
        ensure!(
            offer.bond.faucet_id() == self.issuer,
            "agreed offer uses a different CCB issuer"
        );
        ensure!(
            offer.principal.id() == self.contracts.brl_id(),
            "principal uses a different BRL token"
        );
        self.messenger
            .check_peer_account(Role::Borrower, offer.borrower)?;
        Ok(())
    }

    fn reserve_dir(&self, offer: Word) -> PathBuf {
        acceptance::reserve_dir(&self.state, offer)
    }

    fn find_reserve(
        &self,
        verifier: &ReserveVerifier<'_>,
        previous: Option<NoteId>,
    ) -> Result<Option<Note>> {
        self.messenger.find_message(
            MessageKind::Reserve,
            verifier.terms.offer_commitment,
            |note: Note| {
                (previous.is_none_or(|id| note.id() == id) && verifier.check_terms(&note).is_ok())
                    .then_some(note)
            },
        )
    }

    async fn verify_reserve(
        &mut self,
        offer: Offer,
        fund: AccountId,
        check_unsettled: bool,
    ) -> Result<String> {
        self.check_offer(&offer)?;
        self.messenger.check_peer_account(Role::Fidc, fund)?;
        let terms = offer.loan_terms();
        let loan = self.reserve_dir(terms.offer_commitment);
        let receipt = loan.join("reserve-check.txt");
        let signed_path = loan.join("scd-offer.bin");
        let previous = if receipt.try_exists()? {
            Some(self.verified_reserve(&offer)?)
        } else {
            None
        };
        let verifier = ReserveVerifier {
            genesis: self.genesis,
            contracts: &self.contracts,
            fund,
            terms,
        };
        let note = self
            .find_reserve(&verifier, previous.map(|(id, _)| id))?
            .context("no matching FIDC reserve for this loan")?;
        if check_unsettled {
            let checked = verifier.unspent(self.rpc.as_ref(), &note).await?;
            return Ok(format!(
                "reserve {} unspent through block {checked}",
                note.id()
            ));
        }

        let checked = verifier.verify(self.rpc.as_ref(), &note).await?;

        self.wallet.sync_state().await?;
        let key = approval_key(&self.wallet, self.account).await?;
        let account = self
            .wallet
            .get_account(self.account)
            .await?
            .context("SCD wallet is missing")?;
        let signed = offer
            .sign(&key, (&account).into(), checked.as_u32())?
            .to_bytes();
        private_dir(&loan)?;
        if previous.is_none() {
            save(
                &receipt,
                format!("{} {} {checked}\n", self.genesis, note.id()).as_bytes(),
            )?;
        }
        save(&signed_path, &signed)?;
        self.acceptances.track(offer).await?;
        let message = self.messenger.send(MessageKind::Offer, signed).await?;
        Ok(format!(
            "verified reserve {} at block {checked} message {message}",
            note.id()
        ))
    }
}
