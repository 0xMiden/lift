//! Read-only views of participant agreements and confirmed wallet activity.
use anyhow::Result;
use drex_atomic_ccb::{loan::LoanTerms, offer::Offer};
use miden_client::transaction::TransactionStatus;
use miden_protocol::{account::AccountId, note::Note};
use serde_json::{Value, json};

use crate::wallet::{ParticipantWallet, transaction_status};

pub fn terms(terms: &LoanTerms, step: &str) -> Value {
    json!({"id":terms.bond.to_id_word().to_hex(), "issuer":terms.bond.faucet_id().to_hex(),
        "principal":terms.principal.amount().as_u64().to_string(), "refundBlock":terms.refund_height, "step":step})
}

/// Only the originator and debtor receive the offer's bilateral fields.
pub fn offer(offer: &Offer, step: &str) -> Value {
    let mut row = terms(&offer.loan_terms(), step);
    row["maturity"] = json!(offer.maturity_unix);
    row["installment"] = json!(offer.installment.to_string());
    row["acceptBefore"] = json!(offer.accept_before);
    row
}

pub fn overview(
    role: &str,
    account: AccountId,
    block: u32,
    balance: Option<u64>,
    loans: Vec<Value>,
) -> Overview {
    axum::Json(
        json!({"role":role, "account":account.to_hex(), "block":block, "balance":balance.map(|v|v.to_string()), "loans":loans}),
    )
}

pub type Overview = axum::Json<Value>;

/// Read the synced receipt for a local note consumption. The wallet may still have a pending claim.
pub async fn claim_receipt(
    wallet: &ParticipantWallet,
    note: &Note,
    operation: &str,
) -> Result<Option<String>> {
    let record = wallet.client.get_input_note(note.id()).await?;
    let Some(id) = record
        .as_ref()
        .filter(|record| record.consumer_account() == Some(wallet.account))
        .and_then(|record| record.consumer_transaction_id().copied())
    else {
        return Ok(None);
    };
    let status = transaction_status(&wallet.client, id).await?;
    Ok(match status {
        Some(TransactionStatus::Committed { block_number, .. }) => {
            Some(format!("{operation} {id} block {block_number}"))
        }
        _ => None,
    })
}
