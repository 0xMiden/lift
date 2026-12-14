//! The lending pool's desk backend: what anyone reads about the pool from the chain.
//!
//! The pool is a public network account without a key (see [`drex_credit::pool`]). Nobody
//! operates it, so this backend has no wallet, no key, no message identity and no action. It
//! serves the pool's public state to the pool's desk, under an API token like every other
//! backend. Its directory names public accounts only: the pool, the two faucets and the two
//! funds, whose accounts the pool's deals name on the chain anyway.

use std::{
    fs,
    net::SocketAddr,
    path::Path,
    sync::{Arc, Mutex, PoisonError},
};

use anyhow::{Context, Result, ensure};
use axum::{Json, Router, extract::State, routing::get};
use drex_credit::pool::{self, BASIS_POINTS, Deal, PoolTerms};
use drex_participant::{API_TOKEN_FILE, files::private_dir, files::save, require_token};
use miden_client::rpc::NodeRpcClient;
use miden_protocol::{Word, account::AccountId, asset::AssetId};
use serde_json::{Value, json};
use tokio::{net::TcpListener, time::sleep};

use super::{
    super::block_seconds,
    SYNC_INTERVAL,
    enroll::PoolDirectory,
    views::{POOL, SyncView},
};
use crate::ledger::Ledger;

/// The pool as the node holds it now.
struct Reading {
    tip: u32,
    block_seconds: Option<u32>,
    terms: PoolTerms,
    balance: u64,
    deals: Vec<(Word, Deal)>,
}

async fn read(rpc: &dyn NodeRpcClient, pool: AccountId) -> Result<Reading> {
    let (tip, block_seconds) = block_seconds(rpc).await?;
    let account = rpc
        .get_account_details(pool)
        .await?
        .context("The lending pool is not on the ledger yet.")?;
    let terms = PoolTerms::of(&account)?;
    Ok(Reading {
        tip,
        block_seconds,
        terms,
        balance: account
            .vault()
            .get_balance(AssetId::new_fungible(terms.stablecoin_faucet_id))?
            .as_u64(),
        deals: pool::deals(&account)?,
    })
}

/// The loan that the pool's fee turns into `redemption`, if there is one. The pool records
/// only the redemption amount of a deal.
fn loan_of(redemption: u64, fee: u16) -> Option<u64> {
    let whole = u64::from(BASIS_POINTS);
    let loan = (redemption * whole).div_ceil(whole + u64::from(fee));
    (loan + loan * u64::from(fee) / whole == redemption).then_some(loan)
}

struct Desk {
    directory: PoolDirectory,
    /// The desk's view by the last reading of the chain, and how the latest reading went.
    state: Mutex<(Value, SyncView)>,
}

impl Desk {
    /// The pool's terms, its balance and the deals it holds bonds under, soonest deadline first.
    fn view(&self, reading: &Reading) -> Value {
        let (tip, terms) = (reading.tip, reading.terms);
        let seconds = |blocks: u32| Some(u64::from(blocks) * u64::from(reading.block_seconds?));
        let mut deals = reading.deals.clone();
        deals.sort_by_key(|(bond, deal)| (deal.deadline, bond.to_hex()));
        let deals: Vec<Value> = deals
            .iter()
            .map(|(bond, deal)| {
                let depositor = deal.depositor.to_hex();
                // the fund that pledged the bond, if the depositor is an enrolled fund
                let funds = &self.directory.funds;
                let fund = funds.iter().find(|(_, account)| *account == depositor);
                json!({
                    "bond": bond.to_hex(),
                    "depositorRole": fund.map(|(role, _)| role),
                    "depositor": depositor,
                    "loan": loan_of(deal.redemption.as_u64(), terms.fee),
                    "redemption": deal.redemption.as_u64(),
                    "deadline": deal.deadline,
                    "deadlinePassed": tip >= deal.deadline,
                    "secondsLeft": seconds(deal.deadline.saturating_sub(tip)),
                })
            })
            .collect();
        json!({
            "role": POOL,
            "account": self.directory.pool,
            "stablecoin": self.directory.stablecoin,
            "collateral": self.directory.collateral,
            "balance": reading.balance,
            "term": terms.term,
            "fee": terms.fee,
            "maxLoan": terms.max_loan,
            "block": tip,
            "blockSeconds": reading.block_seconds,
            "termSeconds": seconds(terms.term),
            "deals": deals,
            // nobody operates the pool: its desk has nothing to act with
            "actions": [],
            "loans": Value::Null,
        })
    }

    /// Take a reading of the chain. A failed one keeps the last view and shows the error.
    fn publish(&self, read: Result<Reading>) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        match read {
            Ok(reading) => *state = (self.view(&reading), SyncView::at_block(reading.tip)),
            Err(error) => state.1.error = Some(format!("{error:#}")),
        }
    }

    /// The backend's state, in the shape of a role backend's, which the desk reads.
    fn response(&self) -> Value {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let (mut role, sync) = state.clone();
        if role.is_object() {
            role["sync"] = json!(sync);
        }
        json!({
            "service": "credit-role",
            "role": POOL,
            "phase": "ready",
            "error": Value::Null,
            "block": sync.block,
            "running": Value::Null,
            "lastResult": Value::Null,
            "results": [],
            "roles": {POOL: role},
            "roleSync": {POOL: sync},
            "undelivered": 0,
            "log": [],
        })
    }
}

/// Create the API token of the pool's desk backend, if it has none. The backend's container
/// copies it to the volume it shares with its desk before it serves.
pub fn pool_token(state: &Path) -> Result<()> {
    private_dir(state)?;
    let token = state.join(API_TOKEN_FILE);
    if !token.try_exists()? {
        let secret = Word::from(rand::random::<[u32; 4]>()).to_hex();
        save(&token, secret.as_bytes())?;
    }
    Ok(())
}

/// Serve the pool's public state until the process stops. `directory` is the file the
/// provisioner wrote for this backend.
pub async fn serve_pool(
    rpc: &str,
    state: &Path,
    directory: &Path,
    listen: SocketAddr,
) -> Result<()> {
    pool_token(state)?;
    let bytes = fs::read(directory)
        .with_context(|| format!("reading the pool's directory {}", directory.display()))?;
    let directory: PoolDirectory = serde_json::from_slice(&bytes)?;
    let pool = AccountId::from_hex(&directory.pool)?;
    ensure!(
        pool.is_public(),
        "the lending pool must be a public account"
    );
    let listener = TcpListener::bind(listen).await?;
    let ledger = Ledger::connect(rpc, state).await?;
    ensure!(
        ledger.genesis.to_hex() == directory.genesis,
        "the node belongs to a different chain"
    );
    let desk = Arc::new(Desk {
        directory,
        state: Mutex::default(),
    });
    let worker = desk.clone();
    // The RPC client's futures are not Send, so one thread keeps reading.
    super::spawn_wallet_worker(move || async move {
        loop {
            worker.publish(read(ledger.rpc(), pool).await);
            sleep(SYNC_INTERVAL).await;
        }
    })?;
    println!("the lending pool's desk backend is ready");
    axum::serve(listener, routes(desk, state)?).await?;
    Ok(())
}

/// The backend's whole API: its state, for whoever presents its token. It has no action and
/// no message inbox, since nothing acts for the pool and nobody writes to it.
fn routes(desk: Arc<Desk>, state: &Path) -> Result<Router> {
    let view = |State(desk): State<Arc<Desk>>| async move { Json(desk.response()) };
    require_token(
        Router::new().route("/state", get(view)).with_state(desk),
        state,
    )
}

#[cfg(test)]
mod tests {
    use miden_protocol::testing::account_id::{
        ACCOUNT_ID_PUBLIC_FUNGIBLE_FAUCET, ACCOUNT_ID_PUBLIC_NON_FUNGIBLE_FAUCET, ACCOUNT_ID_SENDER,
    };

    use super::{super::messages::Role, *};

    fn account(id: u128) -> AccountId {
        AccountId::try_from(id).unwrap()
    }

    fn desk() -> Desk {
        Desk {
            directory: PoolDirectory {
                genesis: "0x00".into(),
                pool: "0xpool".into(),
                stablecoin: "0xcash".into(),
                collateral: "0xbonds".into(),
                funds: vec![(Role::Creditor, account(ACCOUNT_ID_SENDER).to_hex())],
            },
            state: Mutex::default(),
        }
    }

    #[test]
    fn the_loan_is_read_back_from_the_redemption_amount() {
        // with a fee of 2 %, 101 would need a loan of 99.02
        for (redemption, fee, loan) in [
            (816, 200, Some(800)),
            (1, 200, Some(1)),
            (51, 200, Some(50)),
            (101, 200, None),
            (800, 0, Some(800)),
        ] {
            assert_eq!(loan_of(redemption, fee), loan, "{redemption}");
        }
    }

    /// What the isolation check asks the running backend, asked here of the same routes.
    #[tokio::test]
    async fn the_api_serves_its_state_to_its_own_token_and_has_nothing_else() -> Result<()> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let work = tempfile::tempdir()?;
        pool_token(work.path())?;
        let token = fs::read_to_string(work.path().join(API_TOKEN_FILE))?;
        // a second start keeps the token the desk already holds
        pool_token(work.path())?;
        assert_eq!(fs::read_to_string(work.path().join(API_TOKEN_FILE))?, token);
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let app = routes(Arc::new(desk()), work.path())?;
        tokio::spawn(async move { axum::serve(listener, app).await });
        let request = async |method: &str, path: &str, token: Option<&str>| -> Result<String> {
            let mut stream = tokio::net::TcpStream::connect(address).await?;
            let authorization = token
                .map(|token| format!("Authorization: Bearer {token}\r\n"))
                .unwrap_or_default();
            let text = format!(
                "{method} {path} HTTP/1.0\r\nHost: localhost\r\nContent-Length: 0\r\n{authorization}\r\n"
            );
            stream.write_all(text.as_bytes()).await?;
            let mut answer = String::new();
            stream.read_to_string(&mut answer).await?;
            Ok(answer.lines().next().unwrap_or_default().to_owned())
        };
        let own = Some(token.trim());
        for (method, path, token, status) in [
            ("GET", "/state", None, "401 Unauthorized"),
            (
                "GET",
                "/state",
                Some("another backend's token"),
                "401 Unauthorized",
            ),
            ("GET", "/state", own, "200 OK"),
            ("POST", "/state", own, "405 Method Not Allowed"),
            ("POST", "/actions/pledge-bond", own, "404 Not Found"),
            ("POST", "/actions/block", None, "404 Not Found"),
            ("POST", "/messages", own, "404 Not Found"),
        ] {
            let answer = request(method, path, token).await?;
            assert_eq!(answer, format!("HTTP/1.0 {status}"), "{method} {path}");
        }
        Ok(())
    }

    /// Before its first reading the backend has no view, and afterwards it has no action.
    #[test]
    fn the_state_names_the_pool_and_offers_no_action() -> Result<()> {
        let desk = desk();
        let empty = desk.response();
        assert_eq!(empty["service"], "credit-role");
        assert_eq!(empty["roles"]["pool"], Value::Null);
        assert_eq!(empty["roleSync"]["pool"]["observed"], false);

        let deal = |bond: u32, depositor: u128, deadline: u32| {
            let deal = Deal {
                depositor: account(depositor),
                deadline,
                redemption: miden_protocol::asset::AssetAmount::new(816).unwrap(),
            };
            (Word::from([bond, 2, 3, 4]), deal)
        };
        desk.publish(Ok(Reading {
            tip: 120,
            block_seconds: Some(12),
            terms: PoolTerms {
                stablecoin_faucet_id: account(ACCOUNT_ID_PUBLIC_FUNGIBLE_FAUCET),
                collateral_faucet_id: account(ACCOUNT_ID_PUBLIC_NON_FUNGIBLE_FAUCET),
                term: 20,
                fee: 200,
                max_loan: 900,
            },
            balance: 200,
            deals: vec![
                deal(1, ACCOUNT_ID_PUBLIC_FUNGIBLE_FAUCET, 150),
                deal(2, ACCOUNT_ID_SENDER, 140),
                deal(3, ACCOUNT_ID_SENDER, 120),
            ],
        }));
        let state = desk.response();
        let view = &state["roles"]["pool"];
        let expected = json!({"balance": 200, "term": 20, "fee": 200, "maxLoan": 900,
            "termSeconds": 240, "block": 120, "actions": [], "loans": null});
        for (field, value) in expected.as_object().unwrap() {
            assert_eq!(&view[field], value, "{field}");
        }
        assert_eq!(state["block"], 120);
        // the deals, soonest deadline first, each with the fund that pledged if it is one
        let deals: Vec<_> = view["deals"]
            .as_array()
            .unwrap()
            .iter()
            .map(|deal| {
                let fields = ["depositorRole", "deadline", "deadlinePassed", "secondsLeft"];
                fields.map(|field| deal[field].clone())
            })
            .collect();
        assert_eq!(
            json!(deals),
            json!([
                ["creditor", 120, true, 0],
                ["creditor", 140, false, 240],
                [null, 150, false, 360],
            ])
        );
        assert_eq!(view["deals"][1]["loan"], 800);
        assert_eq!(view["deals"][1]["redemption"], 816);

        // a failed reading keeps the last view
        desk.publish(Err(anyhow::anyhow!("the node is away")));
        let stale = desk.response();
        assert_eq!(stale["roles"]["pool"]["balance"], 200);
        assert_eq!(stale["roleSync"]["pool"]["error"], "the node is away");
        Ok(())
    }
}
