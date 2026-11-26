//! An issuer's read-only HTTP API. Without a key the process needs only its public account
//! and chain IDs. With the BRL issuer's decryption key it also follows every BRL note.
use std::{net::SocketAddr, path::PathBuf, sync::Arc, time::Duration};

use anyhow::{Context, Result, ensure};
use axum::{Json, Router, extract::State, routing::get};
use clap::{Parser, ValueEnum};
use drex_atomic_ccb::cash::check_issuer_key;
use drex_participant::{
    API_TOKEN_FILE, ApiError,
    config::{demo_api, rpc_endpoint},
    files::{private_dir, save},
    require_token,
    tracking::{self, Tracking},
};
use miden_client::rpc::{AccountStateAt, GrpcClient, NodeRpcClient};
use miden_protocol::{
    Word,
    account::{Account, AccountId},
    asset::AssetId,
};
use miden_standards::account::faucets::FungibleFaucet;
use serde_json::{Value, json};
use tokio::{net::TcpListener, sync::Mutex, time::sleep};

#[derive(Clone, Copy, PartialEq, ValueEnum)]
enum Issuer {
    Ccb,
    Brl,
}

#[derive(Parser)]
struct Options {
    #[arg(value_enum)]
    issuer: Issuer,
    #[arg(long, value_parser = AccountId::from_hex)]
    account: AccountId,
    #[arg(long)]
    genesis: String,
    #[arg(long, default_value = "0.0.0.0:57331")]
    listen: SocketAddr,
    /// The BRL issuer's decryption key. With it the service reads the amount, sender and
    /// spender of every BRL note and reports a balance per account.
    #[arg(long)]
    issuer_key: Option<PathBuf>,
    /// Private directory for the tracker's cursor, its movement log and the API token.
    #[arg(long, requires = "issuer_key")]
    state: Option<PathBuf>,
    /// First block to read. It must not be later than the faucet's first transaction.
    #[arg(long, default_value_t = 0, requires = "issuer_key")]
    first_block: u32,
    /// Read the chain to its tip, print the issuer's view as JSON and exit.
    #[arg(long, requires = "issuer_key")]
    audit: bool,
}

struct Service {
    issuer: Issuer,
    account: AccountId,
    rpc: GrpcClient,
    tracking: Option<Mutex<Tracking>>,
}

#[tokio::main]
async fn main() -> Result<()> {
    let options = Options::parse();
    let rpc = GrpcClient::new(&rpc_endpoint()?, 10_000);
    rpc.set_genesis_commitment(Word::try_from(options.genesis.as_str())?)
        .await?;
    ensure!(
        match options.issuer {
            Issuer::Ccb => options.account.is_private(),
            Issuer::Brl => options.account.is_public(),
        },
        "unexpected issuer account type"
    );
    let tracking = match &options.issuer_key {
        Some(key) => {
            ensure!(
                options.issuer == Issuer::Brl,
                "only the BRL issuer tracks its token"
            );
            if let Some(state) = &options.state {
                private_dir(state)?;
            }
            let tracking = Tracking::open(
                options.account,
                key,
                options.state.as_deref(),
                options.first_block,
            )?;
            // The key is the issuer's only if the public faucet encrypts to it.
            check_issuer_key(
                &brl_faucet(&rpc, options.account, None).await?,
                tracking.key(),
            )?;
            Some(Mutex::new(tracking))
        }
        None => None,
    };
    let service = Arc::new(Service {
        issuer: options.issuer,
        account: options.account,
        rpc,
        tracking,
    });
    if options.audit {
        let view = snapshot(&service).await?;
        println!("{}", serde_json::to_string_pretty(&view)?);
        return Ok(());
    }

    let mut app = Router::new()
        .route("/dashboard", get(overview))
        .route("/balances", get(balances))
        .route("/movements", get(movements))
        .with_state(service.clone());
    if service.tracking.is_some() {
        // Balances per account are private. Serve them only to the issuer's own frontend.
        let state = options
            .state
            .context("tracking needs a private --state directory")?;
        let token = state.join(API_TOKEN_FILE);
        if !demo_api() && !token.try_exists()? {
            save(
                &token,
                Word::from(rand::random::<[u32; 4]>()).to_hex().as_bytes(),
            )?;
        }
        app = require_token(app, &state)?;
        tokio::spawn(async move {
            // Keep the saved cursor close to the tip between requests.
            loop {
                if let Some(tracking) = &service.tracking
                    && let Err(error) = tracking.lock().await.sync(&service.rpc).await
                {
                    eprintln!("tracking: {error:#}");
                }
                sleep(Duration::from_secs(5)).await;
            }
        });
    }
    axum::serve(TcpListener::bind(options.listen).await?, app).await?;
    Ok(())
}

async fn overview(State(s): State<Arc<Service>>) -> Result<Json<Value>, ApiError> {
    Ok(Json(snapshot(&s).await?))
}

async fn balances(State(s): State<Arc<Service>>) -> Result<Json<Value>, ApiError> {
    let mut tracking = tracked(&s)?.lock().await;
    tracking.sync(&s.rpc).await?;
    Ok(Json(tracking::balances(tracking.tracker())))
}

async fn movements(State(s): State<Arc<Service>>) -> Result<Json<Value>, ApiError> {
    let mut tracking = tracked(&s)?.lock().await;
    tracking.sync(&s.rpc).await?;
    Ok(Json(tracking::movements(tracking.tracker())))
}

fn tracked(s: &Service) -> Result<&Mutex<Tracking>> {
    s.tracking
        .as_ref()
        .context("this issuer API runs without the issuer's decryption key")
}

/// The faucet's public state at the chain tip, or at the last block the tracker has read.
async fn brl_faucet(rpc: &GrpcClient, account: AccountId, at: Option<u32>) -> Result<Account> {
    let at = at.map_or(AccountStateAt::ChainTip, |block| {
        AccountStateAt::Block(block.into())
    });
    let (_, _, account) = rpc
        .get_account_details_at(account, at)
        .await?
        .context("BRL issuer has no public state")?;
    Ok(account)
}

async fn snapshot(s: &Service) -> Result<Value> {
    let (tip, _) = s.rpc.get_block_header_by_number(None, false).await?;
    let block = tip.block_num();
    let from = block.as_u32().saturating_sub(255);
    let records = s
        .rpc
        .sync_transactions(from.into(), block, vec![s.account])
        .await?;
    let mut transactions = records
        .into_iter()
        .map(|r| (r.block_num.as_u32(), r.transaction_header.id().to_string()))
        .collect::<Vec<_>>();
    transactions.sort_unstable_by(|a, b| b.cmp(a));
    let transactions: Vec<_> = transactions
        .into_iter()
        .map(|(block, id)| json!({"id":id, "block":block}))
        .collect();
    let mut response = json!({"role":"ccb-issuer", "account":s.account.to_hex(), "block":block.as_u32(), "fromBlock":from, "transactions":transactions});
    if matches!(s.issuer, Issuer::Brl) {
        let mut tracking = match &s.tracking {
            Some(tracking) => Some(tracking.lock().await),
            None => None,
        };
        if let Some(tracking) = &mut tracking {
            // Read the chain first so the public supply is never behind the tracked notes.
            tracking.sync(&s.rpc).await?;
        }
        // Compare the tracked notes with the supply at the same block.
        let through = tracking
            .as_ref()
            .and_then(|tracking| tracking.tracker().next_block().checked_sub(1));
        let account = brl_faucet(&s.rpc, s.account, through).await?;
        let token = FungibleFaucet::try_from(&account)?;
        ensure!(
            token.symbol().to_string() == "BRL" && token.decimals() == 6,
            "expected the six-decimal BRL token"
        );
        let supply = token.token_supply().as_u64();
        response["role"] = "brl-issuer".into();
        response["balance"] = supply.to_string().into();
        response["maxSupply"] = token.max_supply().as_u64().to_string().into();
        if let Some(tracking) = &tracking {
            let held = account
                .vault()
                .get_balance(AssetId::new_fungible(s.account))?
                .as_u64();
            response["tracking"] = tracking::report(tracking.tracker(), supply, held);
        }
    }
    Ok(response)
}
