//! Persist and resume consumption of authenticated private notes.

use std::{collections::BTreeSet, fs, io::ErrorKind, path::Path};

use anyhow::{Context, Result, ensure};
use miden_client::{
    ClientError,
    rpc::NodeRpcClient,
    store::TransactionFilter,
    transaction::{
        TransactionRequest, TransactionRequestBuilder, TransactionResult, TransactionStatus,
    },
};
use miden_protocol::{
    account::AccountId,
    block::BlockNumber,
    note::Note,
    transaction::{ToInputNoteCommitments, TransactionId},
};

use crate::{
    files::save,
    wallet::{
        ParticipantWallet, decode_transaction, encode_transaction, policy_faucets, published_note,
        release_discarded_input, transaction_status, wait_for_transaction,
    },
};

// Bound how long the SDK can reserve inputs for a proof the node never admits.
const CLAIM_EXPIRATION_BLOCKS: u16 = 20;
type Receipt = (TransactionId, BlockNumber);

pub(crate) async fn claim(
    state: &Path,
    wallet: &mut ParticipantWallet,
    notes: &[Note],
) -> Result<()> {
    if notes.is_empty() {
        return Ok(());
    }
    let journal = state.join("initial-funding.transaction");
    wallet.client.sync_state().await?;
    if let Some(result) = read_journal(&journal)? {
        resume(&journal, wallet, &result).await?;
    }

    let mut imports = Vec::new();
    let mut consume = Vec::new();
    for note in notes {
        if let Some(record) = wallet.client.get_input_note(note.id()).await? {
            if record.is_consumed() {
                ensure!(
                    record.consumer_account() == Some(wallet.account),
                    "funding note was spent outside this wallet"
                );
                continue;
            }
            if record.is_committed() || record.is_processing() {
                consume.push(note);
                continue;
            }
        }
        imports.push(published_note(wallet.rpc.as_ref(), note).await?);
        consume.push(note);
    }
    if consume.is_empty() {
        return Ok(());
    }
    wallet.client.import_notes(&imports).await?;
    let (id, block) = execute(&journal, wallet, &consume).await?;
    eprintln!("claimed funding {id} in block {block}");
    Ok(())
}

/// Return the original receipt after a retry, including claims made before journaling.
pub async fn claim_notes(
    wallet: &mut ParticipantWallet,
    journal: &Path,
    notes: &[&Note],
) -> Result<Receipt> {
    ensure!(!notes.is_empty(), "no notes to claim");
    wallet.client.sync_state().await?;
    if let Some(result) = read_journal(journal)? {
        ensure!(
            result.executed_transaction().account_id() == wallet.account
                && result.consumed_notes().iter().count() == notes.len()
                && notes.iter().all(|note| result
                    .consumed_notes()
                    .iter()
                    .any(|input| input.id() == note.id())),
            "claim journal belongs to a different account or input notes"
        );
        if let Some(receipt) = resume(journal, wallet, &result).await? {
            return Ok(receipt);
        }
    }

    let mut imports = Vec::new();
    let mut recorded = Vec::new();
    for note in notes {
        if let Some(stored) = wallet.client.get_input_note(note.id()).await? {
            if stored.is_processing() || stored.is_consumed() {
                ensure!(
                    stored.consumer_account() == Some(wallet.account),
                    "note was claimed by a different wallet"
                );
                let id = *stored
                    .consumer_transaction_id()
                    .context("note was consumed outside this wallet store")?;
                let tx = wallet
                    .client
                    .get_transactions(TransactionFilter::Ids(vec![id]))
                    .await?
                    .into_iter()
                    .next()
                    .context("missing recorded claim transaction")?;
                if matches!(tx.status, TransactionStatus::Discarded(_)) {
                    let expiry = tx.details.expiration_block_num;
                    ensure!(
                        wallet.client.get_sync_height().await? >= expiry,
                        "claim was discarded. Retry from block {expiry}"
                    );
                    release_discarded_input(
                        wallet.store.as_ref(),
                        wallet.rpc.as_ref(),
                        &stored,
                        id,
                    )
                    .await?;
                } else {
                    recorded.push(id);
                }
                continue;
            }
            if stored.is_committed() {
                continue;
            }
        }
        imports.push(published_note(wallet.rpc.as_ref(), note).await?);
    }
    if let Some(id) = recorded.first().copied() {
        ensure!(
            recorded.len() == notes.len() && recorded.iter().all(|record| *record == id),
            "notes were not claimed together in the recorded transaction"
        );
        return Ok((id, wait_for_transaction(&mut wallet.client, id).await?));
    }
    wallet.client.import_notes(&imports).await?;
    execute(journal, wallet, notes).await
}

/// Consume private notes into `account`. Receiving a token whose faucet has a transfer
/// policy, such as BRL, runs that policy against the faucet's public state.
pub fn claim_request(notes: &[&Note], account: AccountId) -> Result<TransactionRequest> {
    Ok(TransactionRequestBuilder::new()
        .expiration_delta(CLAIM_EXPIRATION_BLOCKS)
        .foreign_accounts(policy_faucets(notes.iter().copied(), account)?)
        .build_consume_notes(notes.iter().map(|note| (*note).clone()).collect())?)
}

async fn execute(
    journal: &Path,
    wallet: &mut ParticipantWallet,
    notes: &[&Note],
) -> Result<Receipt> {
    let request = claim_request(notes, wallet.account)?;
    let result = wallet
        .client
        .execute_transaction(wallet.account, request)
        .await?;
    // A note imported ahead of the sync tip can be used unauthenticated. The SDK cannot release
    // that kind of reservation after expiry, so require authenticated inputs before applying.
    let mut earliest = result.block_num();
    let mut nullifiers = BTreeSet::new();
    for note in result.consumed_notes().iter() {
        let proof = note
            .proof()
            .context("claim inputs are not yet verified by the wallet. Retry after syncing")?;
        earliest = earliest.min(proof.location().block_num());
        nullifiers.insert(note.nullifier());
    }
    let heights = wallet
        .rpc
        .get_nullifier_commit_heights(nullifiers.clone(), earliest)
        .await?;
    ensure!(
        nullifiers.iter().all(|id| heights.get(id) == Some(&None)),
        "claim input is already spent"
    );
    submit(journal, wallet, &result, false).await
}

fn read_journal(journal: &Path) -> Result<Option<TransactionResult>> {
    match fs::read(journal) {
        Ok(bytes) => Ok(Some(
            decode_transaction(&bytes).context("reading claim journal")?,
        )),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

async fn resume(
    journal: &Path,
    wallet: &mut ParticipantWallet,
    result: &TransactionResult,
) -> Result<Option<Receipt>> {
    let expiry = result.executed_transaction().expiration_block_num();
    let height = wallet.client.get_sync_height().await?;
    let pending = match transaction_status(&wallet.client, result.id()).await? {
        Some(TransactionStatus::Committed { block_number, .. }) => {
            return Ok(Some((result.id(), block_number)));
        }
        Some(TransactionStatus::Pending) => true,
        None if height < expiry => {
            let account = wallet
                .client
                .get_account(wallet.account)
                .await?
                .context("claim wallet is missing")?;
            if account.to_commitment()
                != result
                    .executed_transaction()
                    .initial_account()
                    .to_commitment()
            {
                return Ok(None);
            }
            false
        }
        Some(TransactionStatus::Discarded(_)) => {
            ensure!(
                height >= expiry,
                "claim was discarded. Retry from block {expiry}"
            );
            for note in result.consumed_notes().iter() {
                if let Some(record) = wallet.client.get_input_note(note.id()).await? {
                    release_discarded_input(
                        wallet.store.as_ref(),
                        wallet.rpc.as_ref(),
                        &record,
                        result.id(),
                    )
                    .await?;
                }
            }
            return Ok(None);
        }
        None => return Ok(None),
    };
    Ok(Some(submit(journal, wallet, result, pending).await?))
}

async fn submit(
    journal: &Path,
    wallet: &mut ParticipantWallet,
    result: &TransactionResult,
    pending: bool,
) -> Result<Receipt> {
    let proof = wallet.client.prove_transaction(result).await?;
    if !pending {
        // The local patch must be recoverable even if the node admits the proof without replying.
        save(journal, &encode_transaction(&result))?;
        let tip = wallet.client.get_sync_height().await?;
        wallet.client.apply_transaction(result, tip).await?;
    }
    let admission = match wallet.client.submit_proven_transaction(proof, result).await {
        Ok(_) => None,
        Err(error) if pending || matches!(error, ClientError::SubmissionOutcomeUnknown { .. }) => {
            Some(error)
        }
        Err(error) => return Err(error.into()),
    };
    let id = result.id();
    let confirmation = wait_for_transaction(&mut wallet.client, id).await;
    let block = match admission {
        Some(error) => confirmation.with_context(|| format!("submitting claim {id}: {error}"))?,
        None => confirmation?,
    };
    Ok((id, block))
}
