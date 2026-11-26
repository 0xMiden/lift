//! Provisioning and coordination for the LIFT demo.
pub mod credit;
pub mod e2e;
pub mod files;
pub(crate) mod handoff;
pub mod ledger;
pub mod provision;
pub mod setup;
pub mod state;

pub use drex_scd::reserve;

use anyhow::{Result, ensure};
use miden_client::rpc::NodeRpcClient;
use miden_protocol::Word;

pub async fn confirm_transaction(rpc: &dyn NodeRpcClient, id: Word, height: u32) -> Result<()> {
    let (block, _) = rpc.get_block_by_number(height.into(), false).await?;
    ensure!(
        block
            .body()
            .transactions()
            .iter()
            .flat_map(|batch| batch.as_slice())
            .any(|tx| tx.id().as_word() == id),
        "transaction {id} is missing from block {height}"
    );
    Ok(())
}
