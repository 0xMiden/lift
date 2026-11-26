//! FIDC reserve operations.
use anyhow::{Context, Result, bail, ensure};
use drex_atomic_ccb::cash::fresh_seal_seed;
use drex_participant::wallet::policy_faucets;
use miden_client::transaction::{TransactionRequest, TransactionRequestBuilder};
use miden_protocol::{
    account::{Account, AccountId},
    asset::FungibleAsset,
    note::{Note, PartialNote},
};
use miden_standards::tx_script::SendNotesTransactionScript;

/// The FIDC's payment into its reserve. `deposit` names only the reserve's digest and
/// `prepared` is the same note with its private spending rules.
///
/// Sending BRL runs the BRL faucet's policy, which encrypts the reserve's details to the
/// issuer. The policy reads the faucet's public state and the spending rules, and the
/// encryption needs a seed that no other transaction may reuse.
pub fn reserve_request(
    fund: &Account,
    deposit: &PartialNote,
    prepared: &Note,
) -> Result<TransactionRequest> {
    let send =
        SendNotesTransactionScript::new(&fund.code_interface(), std::slice::from_ref(deposit))?;
    Ok(TransactionRequestBuilder::new()
        .custom_script(send.tx_script().clone())
        .script_arg(send.tx_script_args())
        .expected_output_recipients([prepared.recipient().clone()])
        .foreign_accounts(policy_faucets([prepared], fund.id())?)
        .ies_seal_seed(fresh_seal_seed())
        .build()?)
}

/// Check the reserve's ownership and expected cash credit before claiming its refund.
pub fn refund_principal(fund: AccountId, note: &Note) -> Result<FungibleAsset> {
    ensure!(
        note.metadata().sender() == fund,
        "this reserve belongs to another fund"
    );
    let [asset] = note.assets().as_slice() else {
        bail!("the reserve must contain exactly one asset");
    };
    asset.as_fungible().context("expected a cash reserve")
}
