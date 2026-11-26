use std::time::Duration;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use drex_ccb_runner::confirm_transaction;
use miden_client::rpc::{Endpoint, GrpcClient, NodeRpcClient, VerifyingRpcClient};
use miden_protocol::{Word, account::AccountId};
use tokio::time::timeout;

const RPC_TIMEOUT_MS: u64 = 10_000;

#[derive(Parser)]
#[command(about = "Read public Miden node status")]
struct Options {
    #[arg(long)]
    rpc: String,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Verify a transaction's inclusion in the specified public block.
    Confirm { transaction: String, block: u32 },
    /// List confirmed transactions of an account after a block.
    Transactions { account: String, after: u32 },
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let options = Options::parse();
    let endpoint = Endpoint::try_from(options.rpc.as_str()).map_err(anyhow::Error::msg)?;
    let rpc = GrpcClient::new(&endpoint, RPC_TIMEOUT_MS);
    match options.command {
        Some(Command::Confirm { transaction, block }) => {
            let transaction = Word::try_from(transaction.as_str())?;
            confirm_transaction(&VerifyingRpcClient::new(rpc), transaction, block).await?;
            println!("confirmed {transaction} block {block}");
            return Ok(());
        }
        Some(Command::Transactions { account, after }) => {
            let account = AccountId::from_hex(&account)?;
            let rpc = VerifyingRpcClient::new(rpc);
            let (tip, _) = rpc.get_block_header_by_number(None, false).await?;
            if tip.block_num().as_u32() > after {
                for tx in rpc
                    .sync_transactions(after.into(), tip.block_num(), vec![account])
                    .await?
                {
                    println!("{} {}", tx.transaction_header.id(), tx.block_num);
                }
            }
            return Ok(());
        }
        None => {}
    }
    let status = timeout(
        Duration::from_millis(RPC_TIMEOUT_MS),
        rpc.get_status_unversioned(),
    )
    .await??;
    let genesis = status
        .genesis_commitment
        .context("node status omitted the genesis commitment")?;
    println!("Miden chain {genesis} confirmed block {}", status.chain_tip);
    Ok(())
}
