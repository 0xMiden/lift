//! An issuer's read-only HTTP API. The process needs only its public account and chain IDs.
use std::{net::SocketAddr, sync::Arc};

use anyhow::{Context, Result, ensure};
use axum::{Json, Router, extract::State, routing::get};
use clap::{Parser, ValueEnum};
use drex_participant::{ApiError, config::rpc_endpoint};
use miden_client::rpc::{GrpcClient, NodeRpcClient, VerifyingRpcClient};
use miden_protocol::{Word, account::AccountId};
use miden_standards::account::faucets::FungibleFaucet;
use serde_json::{Value, json};
use tokio::net::TcpListener;

#[derive(Clone, Copy, ValueEnum)]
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
}

struct Service {
    issuer: Issuer,
    account: AccountId,
    rpc: VerifyingRpcClient<GrpcClient>,
}

#[tokio::main]
async fn main() -> Result<()> {
    let options = Options::parse();
    let rpc = VerifyingRpcClient::new(GrpcClient::new(&rpc_endpoint()?, 10_000));
    rpc.set_genesis_commitment(Word::try_from(options.genesis.as_str())?)
        .await?;
    ensure!(
        match options.issuer {
            Issuer::Ccb => options.account.is_private(),
            Issuer::Brl => options.account.is_public(),
        },
        "unexpected issuer account type"
    );
    let service = Arc::new(Service {
        issuer: options.issuer,
        account: options.account,
        rpc,
    });
    let app = Router::new()
        .route("/dashboard", get(overview))
        .with_state(service);
    axum::serve(TcpListener::bind(options.listen).await?, app).await?;
    Ok(())
}

async fn overview(State(s): State<Arc<Service>>) -> Result<Json<Value>, ApiError> {
    Ok(Json(snapshot(&s).await?))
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
        let account = s
            .rpc
            .get_account_details(s.account)
            .await?
            .context("BRL issuer has no public state")?;
        let token = FungibleFaucet::try_from(account)?;
        ensure!(
            token.symbol().to_string() == "BRL" && token.decimals() == 6,
            "expected the six-decimal BRL token"
        );
        response["role"] = "brl-issuer".into();
        response["balance"] = token.token_supply().as_u64().to_string().into();
        response["maxSupply"] = token.max_supply().as_u64().to_string().into();
    }
    Ok(response)
}
