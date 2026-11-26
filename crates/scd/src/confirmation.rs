//! Recognize the settlement of a reserve in an executed transaction and on the chain.
use std::collections::BTreeSet;

use anyhow::{Context, Result, bail, ensure};
use drex_atomic_ccb::cash::{check_cash_note, same_details, seal};
use miden_client::{rpc::NodeRpcClient, transaction::TransactionResult};
use miden_protocol::{
    block::BlockNumber,
    note::{Note, NoteHeader},
    transaction::{OutputNote, TransactionHeader, TransactionId},
};

/// Check that the transaction spent the reserve and created the two agreed notes, and return
/// the header of the payment as sealed.
pub fn check_settlement<'a>(
    tx: &'a TransactionHeader,
    reserve: &Note,
    payment: &Note,
    ccb: &Note,
) -> Result<&'a NoteHeader> {
    ensure!(
        tx.account_id() == ccb.metadata().sender()
            && tx
                .input_notes()
                .iter()
                .map(|input| input.nullifier())
                .eq([reserve.nullifier()]),
        "settlement did not consume the verified reserve on the agreed issuer"
    );
    let outputs: Vec<_> = tx
        .output_notes()
        .iter()
        .filter(|note| note.metadata().is_private())
        .collect();
    let sealed = outputs
        .iter()
        .copied()
        .find(|note| note.id() != ccb.id() && same_details(payment, note));
    ensure!(
        outputs.len() == 2 && outputs.iter().any(|note| note.id() == ccb.id()),
        "settlement did not create both agreed private notes"
    );
    sealed.context("settlement did not create both agreed private notes")
}

/// The payment as the executed settlement sealed it.
pub fn sealed_payment(
    result: &TransactionResult,
    sealed: &NoteHeader,
    payment: &Note,
) -> Result<Note> {
    let output = result
        .created_notes()
        .iter()
        .find(|note| note.id() == sealed.id())
        .context("settlement did not create the agreed payment")?;
    checked_payment(payment, seal(payment, output.attachments()), sealed)
}

fn checked_payment(agreed: &Note, payment: Note, sealed: &NoteHeader) -> Result<Note> {
    let [asset] = agreed.assets().as_slice() else {
        bail!("the payment must contain exactly one asset");
    };
    ensure!(
        payment.id() == sealed.id(),
        "sealed payment differs from the settlement's output"
    );
    check_cash_note(&payment, asset.faucet_id())?;
    Ok(payment)
}

/// Find the settlement on the chain by the reserve it spent. The payment's ID is fixed only
/// when the settlement seals it, so the SCD reads the sealed payment from that block.
/// Returns nothing while the reserve is unspent or after the FIDC refunded it.
pub async fn settled(
    rpc: &dyn NodeRpcClient,
    reserve: &Note,
    checked: u32,
    payment: &Note,
    ccb: &Note,
) -> Result<Option<(TransactionId, BlockNumber, Note)>> {
    let nullifier = reserve.nullifier();
    // The reserve was unspent when the SCD verified it at this height.
    let spends = rpc
        .get_nullifier_commit_heights(BTreeSet::from([nullifier]), checked.into())
        .await?;
    let Some(height) = spends.get(&nullifier).copied().flatten() else {
        return Ok(None);
    };
    let settlement = confirmed_settlement(rpc, height, reserve, payment, ccb).await?;
    Ok(settlement.map(|(id, payment)| (id, height, payment)))
}

/// Read the transaction that spent the reserve. A refund by the FIDC is not a settlement.
async fn confirmed_settlement(
    rpc: &dyn NodeRpcClient,
    height: BlockNumber,
    reserve: &Note,
    payment: &Note,
    ccb: &Note,
) -> Result<Option<(TransactionId, Note)>> {
    let (block, _) = rpc.get_block_by_number(height, false).await?;
    let transaction = block
        .body()
        .transactions()
        .iter()
        .flat_map(|batch| batch.as_slice())
        .find(|tx| {
            tx.input_notes()
                .iter()
                .any(|input| input.nullifier() == reserve.nullifier())
        })
        .context("settlement block did not spend the verified reserve")?;
    if transaction.account_id() == reserve.metadata().sender() {
        return Ok(None);
    }
    let sealed = check_settlement(transaction, reserve, payment, ccb)?;
    // A block keeps a private note's header and attachments.
    let attachments = block
        .body()
        .output_notes()
        .find_map(|(_, note)| match note {
            OutputNote::Private(note) if note.id() == sealed.id() => Some(note.attachments()),
            _ => None,
        })
        .context("settlement block is missing the payment note")?;
    let payment = checked_payment(payment, seal(payment, attachments), sealed)?;
    Ok(Some((transaction.id(), payment)))
}
