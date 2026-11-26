//! Confirm the reserve with the FIDC's wallet before handing it off.
use std::{fs, io::ErrorKind, path::Path};

use anyhow::{Context, Result, ensure};
use drex_atomic_ccb::offer::decode_message;
use drex_participant::{files::save, wallet::wait_for_transaction};
use miden_client::{
    Client, ClientError,
    keystore::FilesystemKeyStore,
    rpc::{NodeRpcClient, RpcError},
    store::TransactionFilter,
    transaction::{TransactionRequestBuilder, TransactionResult, TransactionStatus},
};
use miden_protocol::{
    block::BlockNumber,
    note::{NoteId, NoteMetadata, PartialNote},
    utils::serde::Serializable,
};
use miden_standards::tx_script::SendNotesTransactionScript;

pub(super) async fn inclusion(
    rpc: &dyn NodeRpcClient,
    id: NoteId,
    metadata: &NoteMetadata,
) -> Result<Option<BlockNumber>> {
    match rpc.get_note_by_id(id).await {
        Ok(note) => {
            ensure!(
                note.metadata() == metadata,
                "published reserve metadata differs"
            );
            Ok(Some(note.inclusion_proof().location().block_num()))
        }
        Err(RpcError::NoteNotFound(_)) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

pub(super) fn saved_funding(journal: &Path) -> Result<Option<TransactionResult>> {
    match fs::read(journal) {
        Ok(bytes) => Ok(Some(decode_message(&bytes)?)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

pub(super) fn check_window(tip: BlockNumber, refund_height: u32) -> Result<()> {
    ensure!(
        tip.as_u32() < refund_height,
        "reserve refund window has opened"
    );
    ensure!(
        refund_height - tip.as_u32() <= u32::from(u16::MAX),
        "refund block exceeds the settlement expiration range"
    );
    Ok(())
}

pub(super) async fn publish(
    wallet: &mut Client<FilesystemKeyStore>,
    rpc: &dyn NodeRpcClient,
    deposit: &PartialNote,
    journal: &Path,
    refund_height: u32,
) -> Result<BlockNumber> {
    wallet.sync_state().await?;
    if let Some(block) = inclusion(rpc, deposit.id(), deposit.metadata()).await? {
        return Ok(block);
    }

    let tip = wallet.get_sync_height().await?;
    check_window(tip, refund_height)?;
    let fund = deposit.metadata().sender();
    let cached = saved_funding(journal)?;
    let (result, pending) = match cached {
        Some(result) if tip < result.executed_transaction().expiration_block_num() => {
            ensure!(
                result.executed_transaction().account_id() == fund
                    && result.consumed_notes().is_empty()
                    && result
                        .created_notes()
                        .iter()
                        .any(|note| note.id() == deposit.id()),
                "recorded funding transaction belongs to a different reserve"
            );
            let records = wallet
                .get_transactions(TransactionFilter::Ids(vec![result.id()]))
                .await?;
            let pending = match records.first().map(|record| &record.status) {
                Some(TransactionStatus::Pending) => true,
                None => false,
                Some(TransactionStatus::Committed { .. }) => {
                    anyhow::bail!("confirmed funding is missing its reserve note")
                }
                Some(TransactionStatus::Discarded(_)) => anyhow::bail!(
                    "funding discarded, retry at block {}",
                    result.executed_transaction().expiration_block_num()
                ),
            };
            (result, pending)
        }
        _ => {
            let account = wallet
                .get_account(fund)
                .await?
                .context("FIDC wallet is missing")?;
            let send = SendNotesTransactionScript::new(
                &account.code_interface(),
                std::slice::from_ref(deposit),
            )?;
            let request = TransactionRequestBuilder::new()
                .custom_script(send.tx_script().clone())
                .script_arg(send.tx_script_args())
                .build()?;
            (wallet.execute_transaction(fund, request).await?, false)
        }
    };
    let proof = wallet.prove_transaction(&result).await?;
    if !pending {
        // Record the exact transaction before admission so a retry submits the same payment.
        save(journal, &result.to_bytes())?;
        wallet.apply_transaction(&result, tip).await?;
    }
    match wallet.submit_proven_transaction(proof, &result).await {
        Ok(_) | Err(ClientError::SubmissionOutcomeUnknown { .. }) => {}
        Err(error) if !pending => return Err(error.into()),
        Err(_) => {} // The original attempt may already be in the mempool.
    }
    let block = wait_for_transaction(wallet, result.id()).await?;
    ensure!(
        inclusion(rpc, deposit.id(), deposit.metadata()).await? == Some(block),
        "confirmed funding is missing its reserve note"
    );
    Ok(block)
}
