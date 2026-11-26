//! Confirm the reserve with the FIDC's wallet before handing it off.
use std::{fs, io::ErrorKind, path::Path};

use anyhow::{Context, Result, bail, ensure};
use drex_atomic_ccb::cash::{check_cash_note, fresh_seal_seed, sealed_output};
use drex_participant::{
    files::save,
    wallet::{decode_transaction, encode_transaction, policy_faucets, wait_for_transaction},
};
use miden_client::{
    Client, ClientError,
    keystore::FilesystemKeyStore,
    rpc::{NodeRpcClient, RpcError},
    store::TransactionFilter,
    transaction::{TransactionRequestBuilder, TransactionResult, TransactionStatus},
};
use miden_protocol::{
    block::BlockNumber,
    note::{Note, NoteId, NoteMetadata, PartialNote},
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
        Ok(bytes) => Ok(Some(decode_transaction(&bytes)?)),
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

/// The reserve as a funding transaction sealed it. The BRL faucet's attachment is part of the
/// note's ID, so each execution produces a different reserve for the same opening.
fn sealed_reserve(prepared: &Note, result: &TransactionResult) -> Result<Note> {
    let fund = prepared.metadata().sender();
    ensure!(
        result.executed_transaction().account_id() == fund && result.consumed_notes().is_empty(),
        "recorded funding transaction belongs to a different reserve"
    );
    let sealed = sealed_output(
        prepared,
        result
            .created_notes()
            .iter()
            .map(|note| (note.header(), note.attachments())),
    )
    .context("recorded funding transaction belongs to a different reserve")?;
    let [asset] = prepared.assets().as_slice() else {
        bail!("the reserve must contain exactly one asset");
    };
    check_cash_note(&sealed, asset.faucet_id())?;
    Ok(sealed)
}

/// Fund `prepared`, the reserve with its private opening, and return it as the chain records
/// it. `note_path` keeps the sealed reserve for the handoff, the refund and the CCB claim.
pub(super) async fn publish(
    wallet: &mut Client<FilesystemKeyStore>,
    rpc: &dyn NodeRpcClient,
    deposit: &PartialNote,
    prepared: &Note,
    note_path: &Path,
    journal: &Path,
    refund_height: u32,
) -> Result<(Note, BlockNumber)> {
    wallet.sync_state().await?;
    let cached = saved_funding(journal)?;
    if let Some(result) = &cached {
        let reserve = sealed_reserve(prepared, result)?;
        if let Some(block) = inclusion(rpc, reserve.id(), reserve.metadata()).await? {
            save(note_path, &reserve.to_bytes())?;
            return Ok((reserve, block));
        }
    }

    let tip = wallet.get_sync_height().await?;
    check_window(tip, refund_height)?;
    let fund = deposit.metadata().sender();
    let mut pending = false;
    let mut retry = None;
    if let Some(result) = cached {
        let expiry = result.executed_transaction().expiration_block_num();
        let records = wallet
            .get_transactions(TransactionFilter::Ids(vec![result.id()]))
            .await?;
        match records.first().map(|record| &record.status) {
            Some(TransactionStatus::Committed { .. }) => {
                bail!("confirmed funding is missing its reserve note")
            }
            Some(TransactionStatus::Pending) if tip < expiry => {
                pending = true;
                retry = Some(result);
            }
            // The wallet still counts the expired payment. A replacement would spend on top of it.
            Some(TransactionStatus::Pending) => {
                bail!("funding expired at block {expiry}. Retry once the wallet has discarded it")
            }
            Some(TransactionStatus::Discarded(_)) if tip < expiry => {
                bail!("funding discarded, retry at block {expiry}")
            }
            None if tip < expiry => retry = Some(result),
            Some(TransactionStatus::Discarded(_)) | None => {}
        }
    }
    let result = match retry {
        Some(result) => result,
        None => {
            let account = wallet
                .get_account(fund)
                .await?
                .context("FIDC wallet is missing")?;
            let send = SendNotesTransactionScript::new(
                &account.code_interface(),
                std::slice::from_ref(deposit),
            )?;
            // The BRL faucet's send policy encrypts the reserve's details to the issuer. It
            // reads the faucet's state and the reserve's spending rules, and needs a seed.
            let request = TransactionRequestBuilder::new()
                .custom_script(send.tx_script().clone())
                .script_arg(send.tx_script_args())
                .expected_output_recipients([prepared.recipient().clone()])
                .foreign_accounts(policy_faucets([prepared], fund)?)
                .ies_seal_seed(fresh_seal_seed())
                .build()?;
            wallet.execute_transaction(fund, request).await?
        }
    };
    let reserve = sealed_reserve(prepared, &result)?;
    let proof = wallet.prove_transaction(&result).await?;
    if !pending {
        // Record the exact transaction before admission so a retry submits the same payment
        // and finds the same reserve.
        save(journal, &encode_transaction(&result))?;
        save(note_path, &reserve.to_bytes())?;
        wallet.apply_transaction(&result, tip).await?;
    }
    match wallet.submit_proven_transaction(proof, &result).await {
        Ok(_) | Err(ClientError::SubmissionOutcomeUnknown { .. }) => {}
        Err(error) if !pending => return Err(error.into()),
        Err(_) => {} // The original attempt may already be in the mempool.
    }
    let block = wait_for_transaction(wallet, result.id()).await?;
    ensure!(
        inclusion(rpc, reserve.id(), reserve.metadata()).await? == Some(block),
        "confirmed funding is missing its reserve note"
    );
    Ok((reserve, block))
}
