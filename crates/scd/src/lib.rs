//! SCD reserve verification and settlement.
pub mod reserve;
pub mod submission;

use anyhow::Result;
use drex_atomic_ccb::loan::{Approval, settlement_args};
use miden_client::transaction::{ForeignAccount, TransactionRequest, TransactionRequestBuilder};
use miden_protocol::{account::PartialAccount, note::Note, transaction::InputNote};

pub fn settlement_request(
    reserve: InputNote,
    payment: &Note,
    ccb: &Note,
    borrower: PartialAccount,
    scd: PartialAccount,
    approvals: (Approval, Approval),
) -> Result<TransactionRequest> {
    let reserve_id = reserve.id();
    let args = settlement_args(reserve_id, payment.recipient(), approvals.0, approvals.1);
    Ok(TransactionRequestBuilder::new()
        .explicit_input_notes([(reserve, args.note_args().get(&reserve_id).copied())])
        .extend_advice_map(
            args.advice_inputs()
                .map()
                .iter()
                .map(|(key, value)| (*key, value.as_ref())),
        )
        .foreign_accounts([
            ForeignAccount::private(borrower)?,
            ForeignAccount::private(scd)?,
        ])
        .expected_output_recipients([payment.recipient().clone(), ccb.recipient().clone()])
        .build()?)
}
