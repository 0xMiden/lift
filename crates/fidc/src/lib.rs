//! FIDC reserve operations.
use anyhow::{Context, Result, bail, ensure};
use miden_protocol::{account::AccountId, asset::FungibleAsset, note::Note};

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
