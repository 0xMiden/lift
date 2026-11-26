//! SCD reserve verification and settlement.
pub mod confirmation;
pub mod reserve;
pub mod submission;

use anyhow::Result;
use drex_atomic_ccb::{
    cash::fresh_seal_seed,
    loan::{Approval, settlement_args},
};
use drex_participant::wallet::policy_faucets;
use miden_client::transaction::{ForeignAccount, TransactionRequest, TransactionRequestBuilder};
use miden_protocol::{account::PartialAccount, note::Note, transaction::InputNote};

/// The faucet's settlement of one reserve. `payment` and `ccb` are the notes as agreed. The
/// BRL faucet's policy runs twice, when the faucet takes the reserve's BRL and when it seals
/// the payment, and the second run encrypts the payment's details to the BRL issuer.

pub fn settlement_request(
    reserve: InputNote,
    payment: &Note,
    ccb: &Note,
    borrower: PartialAccount,
    scd: PartialAccount,
    approvals: (Approval, Approval),
) -> Result<TransactionRequest> {
    let reserve_id = reserve.id();
    let mut foreign = vec![
        ForeignAccount::private(borrower)?,
        ForeignAccount::private(scd)?,
    ];
    foreign.extend(policy_faucets(
        [reserve.note(), payment],
        ccb.metadata().sender(),
    )?);
    let args = settlement_args(reserve_id, payment.recipient(), approvals.0, approvals.1);
    Ok(TransactionRequestBuilder::new()
        .explicit_input_notes([(reserve, args.note_args().get(&reserve_id).copied())])
        .extend_advice_map(
            args.advice_inputs()
                .map()
                .iter()
                .map(|(key, value)| (*key, value.as_ref())),
        )
        .foreign_accounts(foreign)
        .ies_seal_seed(fresh_seal_seed())
        .expected_output_recipients([payment.recipient().clone(), ccb.recipient().clone()])
        .build()?)
}
