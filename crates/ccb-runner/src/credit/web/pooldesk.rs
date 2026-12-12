//! The lending pool's desk backend: what anyone reads about the pool from the chain.
//!
//! The pool is a public network account without a key (see [`drex_credit::pool`]). Nobody
//! operates it, so this backend has nothing to operate with: no wallet, no key, no message
//! identity and no action. It reads the pool's public state from the node and serves it to the
//! pool's desk, under an API token like every other backend. Its directory names public
//! accounts only: the pool, the two faucets and the two funds, whose accounts the pool's deals
//! name on the chain anyway.

use std::{
    fs,
    net::SocketAddr,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use axum::{Json, Router, extract::State, routing::get};
use drex_credit::pool::{self, Deal, PoolTerms};
use drex_participant::{API_TOKEN_FILE, files::private_dir, files::save, require_token};
use miden_client::rpc::NodeRpcClient;
use miden_protocol::{Word, account::AccountId, asset::AssetId};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::{net::TcpListener, time::sleep};

use super::{
    SYNC_INTERVAL,
    enroll::PoolDirectory,
    messages::Role,
    views::{POOL, POOL_LABEL, SyncView},
};
use crate::ledger::Ledger;

const HISTORY_FILE: &str = "pool-history.json";
/// How many closed deals the desk shows.
const KEPT_HISTORY: usize = 20;
/// Over how many blocks the block interval is measured.
const INTERVAL_SPAN: u32 = 20;

/// A deal the pool holds a bond under, as its public storage records it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DealView {
    /// The bond's asset ID.
    bond: String,
    depositor: String,
    /// The fund that pledged the bond, if the depositor is an enrolled fund.
    depositor_role: Option<Role>,
    /// What the pool lent. The pool records the redemption amount only: this is the loan
    /// that, with the pool's fee, gives exactly that amount, if there is one.
    loan: Option<u64>,
    redemption: u64,
    /// The first block from which anyone who pays the redemption amount takes the bond.
    deadline: u32,
    #[serde(default)]
    deadline_passed: bool,
    #[serde(default)]
    seconds_left: Option<u64>,
    /// The block at which this backend first saw the deal, and the one at which it saw that
    /// the pool no longer holds it.
    seen: u32,
    #[serde(default)]
    closed: Option<u32>,
}

/// The loan that the pool's fee turns into `redemption`, if the amount is one the pool sets.
fn loan_of(redemption: u64, fee: u16) -> Option<u64> {
    let with_fee = |loan: u64| loan + loan * u64::from(fee) / 10_000;
    let loan = (redemption * 10_000).div_ceil(10_000 + u64::from(fee));
    (with_fee(loan) == redemption).then_some(loan)
}

/// What the backend keeps across a restart: the deals it has seen, open and closed. Nothing of
/// it is secret, and all of it could be read from the chain again.
#[derive(Default, Serialize, Deserialize)]
struct History {
    open: Vec<DealView>,
    closed: Vec<DealView>,
}

impl History {
    fn load(state: &Path) -> Self {
        fs::read(state.join(HISTORY_FILE))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    /// Take the pool's current deals: a deal seen before keeps the block it was first seen
    /// at, and one the pool no longer holds moves to the closed ones. Returns whether anything
    /// changed that is worth saving.
    fn update(&mut self, current: Vec<DealView>, tip: u32) -> bool {
        let same = |a: &DealView, b: &DealView| {
            a.bond == b.bond && a.depositor == b.depositor && a.deadline == b.deadline
        };
        let mut changed = false;
        for old in std::mem::take(&mut self.open) {
            if !current.iter().any(|deal| same(deal, &old)) {
                self.closed.push(DealView {
                    closed: Some(tip),
                    deadline_passed: tip >= old.deadline,
                    seconds_left: None,
                    ..old
                });
                changed = true;
            } else {
                self.open.push(old);
            }
        }
        let mut open = Vec::new();
        for mut deal in current {
            match self.open.iter().find(|old| same(old, &deal)) {
                Some(old) => deal.seen = old.seen,
                None => changed = true,
            }
            open.push(deal);
        }
        open.sort_by_key(|deal| (deal.deadline, deal.bond.clone()));
        self.open = open;
        if self.closed.len() > KEPT_HISTORY {
            let excess = self.closed.len() - KEPT_HISTORY;
            self.closed.drain(..excess);
        }
        changed
    }
}

/// The pool as the node holds it now.
struct Reading {
    tip: u32,
    block_seconds: Option<u32>,
    terms: PoolTerms,
    balance: u64,
    deals: Vec<(Word, Deal)>,
}

async fn read(rpc: &dyn NodeRpcClient, pool: AccountId) -> Result<Reading> {
    let (header, _) = rpc.get_block_header_by_number(None, false).await?;
    let tip = header.block_num().as_u32();
    let span = INTERVAL_SPAN.min(tip.saturating_sub(1));
    let block_seconds = if span == 0 {
        None
    } else {
        let (earlier, _) = rpc
            .get_block_header_by_number(Some((tip - span).into()), false)
            .await?;
        let elapsed = header.timestamp().saturating_sub(earlier.timestamp());
        Some((elapsed + span / 2) / span).filter(|seconds| *seconds > 0)
    };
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

#[derive(Default)]
struct Inner {
    view: Value,
    sync: SyncView,
}

struct Desk {
    directory: PoolDirectory,
    pool: AccountId,
    funds: Vec<(Role, AccountId)>,
    inner: Mutex<Inner>,
}

impl Desk {
    fn deal_view(&self, bond: Word, deal: &Deal, reading: &Reading) -> DealView {
        let tip = reading.tip;
        DealView {
            bond: bond.to_hex(),
            depositor: deal.depositor.to_hex(),
            depositor_role: self
                .funds
                .iter()
                .find(|(_, account)| *account == deal.depositor)
                .map(|(role, _)| *role),
            loan: loan_of(deal.redemption.as_u64(), reading.terms.fee),
            redemption: deal.redemption.as_u64(),
            deadline: deal.deadline,
            deadline_passed: tip >= deal.deadline,
            seconds_left: reading
                .block_seconds
                .map(|seconds| u64::from(deal.deadline.saturating_sub(tip)) * u64::from(seconds)),
            seen: tip,
            closed: None,
        }
    }

    fn view(&self, reading: &Reading, history: &History) -> Value {
        json!({
            "role": POOL,
            "name": POOL_LABEL,
            "account": self.directory.pool,
            "stablecoin": self.directory.stablecoin,
            "collateral": self.directory.collateral,
            "balance": reading.balance,
            "term": reading.terms.term,
            "fee": reading.terms.fee,
            "maxLoan": reading.terms.max_loan,
            "block": reading.tip,
            "blockSeconds": reading.block_seconds,
            // how long a fund has to redeem, from the block interval
            "termSeconds": reading
                .block_seconds
                .map(|seconds| u64::from(reading.terms.term) * u64::from(seconds)),
            "deals": history.open,
            "closedDeals": history.closed.iter().rev().collect::<Vec<_>>(),
            // nobody operates the pool: its desk has nothing to act with
            "actions": [],
            "loans": Value::Null,
        })
    }

    /// Take a reading of the chain into what the desk is served. A failed one keeps the last
    /// view and shows the error.
    fn publish(&self, read: Result<Reading>, history: &mut History, state: &Path) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match read {
            Ok(reading) => {
                let current = reading
                    .deals
                    .iter()
                    .map(|(bond, deal)| self.deal_view(*bond, deal, &reading))
                    .collect();
                if history.update(current, reading.tip)
                    && let Err(error) = serde_json::to_vec(history)
                        .map_err(anyhow::Error::from)
                        .and_then(|bytes| save(&state.join(HISTORY_FILE), &bytes))
                {
                    eprintln!("saving the pool's history: {error:#}");
                }
                inner.view = self.view(&reading, history);
                inner.sync = SyncView::at_block(reading.tip);
            }
            Err(error) => inner.sync.error = Some(format!("{error:#}")),
        }
    }

    fn response(&self) -> Value {
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut role = inner.view.clone();
        if role.is_object() {
            role["sync"] = json!(inner.sync);
        }
        json!({
            "service": "credit-role",
            "role": POOL,
            "phase": "ready",
            "error": Value::Null,
            "block": inner.sync.block,
            "running": Value::Null,
            "lastResult": Value::Null,
            "results": [],
            "roles": {POOL: role},
            "roleSync": {POOL: inner.sync},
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
        save(
            &token,
            Word::from(rand::random::<[u32; 4]>()).to_hex().as_bytes(),
        )?;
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
    let funds = directory
        .funds
        .iter()
        .map(|(role, account)| Ok((*role, AccountId::from_hex(account)?)))
        .collect::<Result<Vec<_>>>()?;
    let listener = TcpListener::bind(listen).await?;
    let ledger = Ledger::connect(rpc, state).await?;
    ensure!(
        ledger.genesis.to_hex() == directory.genesis,
        "the node belongs to a different chain"
    );
    let desk = Arc::new(Desk {
        directory,
        pool,
        funds,
        inner: Mutex::default(),
    });

    let worker = desk.clone();
    let state_dir = state.to_owned();
    // The RPC client's futures are not Send, so one thread keeps reading.
    super::spawn_wallet_worker(move || async move {
        let mut history = History::load(&state_dir);
        loop {
            let read = read(ledger.rpc(), worker.pool).await;
            worker.publish(read, &mut history, &state_dir);
            sleep(SYNC_INTERVAL.max(Duration::from_secs(1))).await;
        }
    })?;

    let app = routes(desk.clone(), state)?;
    println!("the lending pool's desk backend is ready");
    axum::serve(listener, app).await?;
    Ok(())
}

/// The backend's whole API: its state, for whoever presents its token. It has no action and
/// no message inbox, since nothing acts for the pool and nobody writes to it.
fn routes(desk: Arc<Desk>, state: &Path) -> Result<Router> {
    require_token(
        Router::new().route("/state", get(view)).with_state(desk),
        state,
    )
}

async fn view(State(desk): State<Arc<Desk>>) -> Json<Value> {
    Json(desk.response())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn deal(bond: &str, deadline: u32) -> DealView {
        DealView {
            bond: bond.into(),
            depositor: "0xfund".into(),
            depositor_role: Some(Role::Creditor),
            loan: Some(800),
            redemption: 816,
            deadline,
            deadline_passed: false,
            seconds_left: Some(120),
            seen: 10,
            closed: None,
        }
    }

    #[test]
    fn the_loan_is_read_back_from_the_redemption_amount() {
        assert_eq!(loan_of(816, 200), Some(800));
        assert_eq!(loan_of(1, 200), Some(1));
        assert_eq!(loan_of(918, 200), Some(900));
        // with a fee of 2 % no loan is redeemed for 51: 50 gives 51, and so it is found
        assert_eq!(loan_of(51, 200), Some(50));
        // 101 would need a loan of 99.02
        assert_eq!(loan_of(101, 200), None);
        assert_eq!(loan_of(800, 0), Some(800));
    }

    #[test]
    fn a_deal_the_pool_no_longer_holds_moves_to_the_history() {
        let mut history = History::default();
        assert!(history.update(vec![deal("a", 30), deal("b", 25)], 10));
        assert_eq!(
            history
                .open
                .iter()
                .map(|d| d.bond.as_str())
                .collect::<Vec<_>>(),
            ["b", "a"]
        );
        // seen again later: it keeps the block it was first seen at, and nothing is saved
        let mut later = deal("a", 30);
        later.seen = 12;
        assert!(!history.update(vec![later, deal("b", 25)], 12));
        assert!(history.open.iter().all(|deal| deal.seen == 10));

        // "b" left the pool after its deadline, "a" stays
        assert!(history.update(vec![deal("a", 30)], 27));
        assert_eq!(history.open.len(), 1);
        let [closed] = history.closed.as_slice() else {
            panic!("one closed deal");
        };
        assert_eq!((closed.bond.as_str(), closed.closed), ("b", Some(27)));
        assert!(closed.deadline_passed);

        // the same bond pledged again is a new deal
        assert!(history.update(vec![deal("a", 30), deal("b", 60)], 40));
        assert_eq!(history.open.len(), 2);
        assert_eq!(history.closed.len(), 1);

        let saved = serde_json::to_vec(&history).unwrap();
        let restored: History = serde_json::from_slice(&saved).unwrap();
        assert_eq!(restored.open, history.open);
        assert_eq!(restored.closed, history.closed);
    }

    #[test]
    fn the_history_keeps_only_the_latest_closed_deals() {
        let mut history = History::default();
        for round in 0..(KEPT_HISTORY as u32 + 5) {
            history.update(vec![deal("a", round)], round);
        }
        history.update(vec![], 100);
        assert_eq!(history.closed.len(), KEPT_HISTORY);
        assert_eq!(history.closed.last().unwrap().closed, Some(100));
    }

    /// What the isolation check asks the running backend, asked here of the same routes.
    #[tokio::test]
    async fn the_api_serves_its_state_to_its_own_token_and_has_nothing_else() -> Result<()> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let work = tempfile::tempdir()?;
        pool_token(work.path())?;
        let token = fs::read_to_string(work.path().join(API_TOKEN_FILE))?;
        let desk = Arc::new(Desk {
            directory: PoolDirectory {
                genesis: "0x00".into(),
                pool: "0xpool".into(),
                stablecoin: "0xcash".into(),
                collateral: "0xbonds".into(),
                first_block: 1,
                funds: vec![],
            },
            pool: AccountId::try_from(
                miden_protocol::testing::account_id::ACCOUNT_ID_REGULAR_PUBLIC_ACCOUNT_IMMUTABLE_CODE,
            )?,
            funds: vec![],
            inner: Mutex::default(),
        });
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let app = routes(desk, work.path())?;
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
        assert_eq!(
            request("GET", "/state", None).await?,
            "HTTP/1.0 401 Unauthorized"
        );
        assert_eq!(
            request("GET", "/state", Some("another backend's token")).await?,
            "HTTP/1.0 401 Unauthorized"
        );
        assert_eq!(request("GET", "/state", own).await?, "HTTP/1.0 200 OK");
        assert_eq!(
            request("POST", "/state", own).await?,
            "HTTP/1.0 405 Method Not Allowed"
        );
        for path in [
            "/actions/claim",
            "/actions/pledge-bond",
            "/actions/block",
            "/messages",
        ] {
            assert_eq!(
                request("POST", path, own).await?,
                "HTTP/1.0 404 Not Found",
                "{path}"
            );
            assert_eq!(
                request("POST", path, None).await?,
                "HTTP/1.0 404 Not Found",
                "{path}"
            );
        }
        Ok(())
    }

    /// Before its first reading the backend has no view, and afterwards it has no action.
    #[test]
    fn the_state_names_the_pool_and_offers_no_action() -> Result<()> {
        let pool = AccountId::try_from(
            miden_protocol::testing::account_id::ACCOUNT_ID_REGULAR_PUBLIC_ACCOUNT_IMMUTABLE_CODE,
        )?;
        let fund = AccountId::try_from(miden_protocol::testing::account_id::ACCOUNT_ID_SENDER)?;
        let cash = AccountId::try_from(
            miden_protocol::testing::account_id::ACCOUNT_ID_PUBLIC_FUNGIBLE_FAUCET,
        )?;
        let bonds = AccountId::try_from(
            miden_protocol::testing::account_id::ACCOUNT_ID_PUBLIC_NON_FUNGIBLE_FAUCET,
        )?;
        let desk = Desk {
            directory: PoolDirectory {
                genesis: "0x00".into(),
                pool: pool.to_hex(),
                stablecoin: cash.to_hex(),
                collateral: bonds.to_hex(),
                first_block: 1,
                funds: vec![(Role::Creditor, fund.to_hex())],
            },
            pool,
            funds: vec![(Role::Creditor, fund)],
            inner: Mutex::default(),
        };
        let empty = desk.response();
        assert_eq!(empty["service"], "credit-role");
        assert_eq!(empty["roles"]["pool"], Value::Null);
        assert_eq!(empty["roleSync"]["pool"]["observed"], false);

        let reading = Reading {
            tip: 120,
            block_seconds: Some(12),
            terms: PoolTerms {
                stablecoin_faucet_id: cash,
                collateral_faucet_id: bonds,
                term: 20,
                fee: 200,
                max_loan: 900,
            },
            balance: 200,
            deals: vec![(
                Word::from([1u32, 2, 3, 4]),
                Deal {
                    depositor: fund,
                    deadline: 140,
                    redemption: miden_protocol::asset::AssetAmount::new(816)?,
                },
            )],
        };
        let work = tempfile::tempdir()?;
        let mut history = History::default();
        desk.publish(Ok(reading), &mut history, work.path());
        let state = desk.response();
        let view = &state["roles"]["pool"];
        assert_eq!(
            (&state["block"], &view["balance"]),
            (&json!(120), &json!(200))
        );
        assert_eq!(view["actions"], json!([]));
        assert_eq!(
            (&view["term"], &view["fee"], &view["maxLoan"]),
            (&json!(20), &json!(200), &json!(900))
        );
        assert_eq!(view["termSeconds"], 240);
        let deal = &view["deals"][0];
        assert_eq!(
            (
                &deal["depositorRole"],
                &deal["loan"],
                &deal["redemption"],
                &deal["deadline"]
            ),
            (&json!("creditor"), &json!(800), &json!(816), &json!(140))
        );
        assert_eq!(
            (&deal["deadlinePassed"], &deal["secondsLeft"]),
            (&json!(false), &json!(240))
        );
        // the deals it has seen are kept, and a failed reading keeps the last view
        assert!(work.path().join(HISTORY_FILE).exists());
        desk.publish(
            Err(anyhow::anyhow!("the node is away")),
            &mut history,
            work.path(),
        );
        let stale = desk.response();
        assert_eq!(stale["roles"]["pool"]["balance"], 200);
        assert_eq!(stale["roleSync"]["pool"]["error"], "the node is away");
        Ok(())
    }

    #[test]
    fn the_token_is_created_once() -> Result<()> {
        let work = tempfile::tempdir()?;
        let state = work.path().join("pool");
        pool_token(&state)?;
        let first = fs::read(state.join(API_TOKEN_FILE))?;
        assert!(!first.is_empty());
        pool_token(&state)?;
        assert_eq!(fs::read(state.join(API_TOKEN_FILE))?, first);
        Ok(())
    }
}
