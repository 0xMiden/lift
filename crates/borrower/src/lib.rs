//! Borrower verification of the signed SCD offer.
use anyhow::{Context, Result, ensure};
use drex_atomic_ccb::offer::{Offer, SignedOffer};
use drex_participant::wallet::verify_snapshot;
use miden_client::rpc::NodeRpcClient;
use miden_protocol::account::auth::PublicKeyCommitment;
use miden_standards::account::auth::AuthSingleSig;

pub async fn scd_signing_key(
    rpc: &dyn NodeRpcClient,
    expected: &Offer,
    signed: &SignedOffer,
) -> Result<(PublicKeyCommitment, u32)> {
    let account = &signed.witness;
    ensure!(
        expected.scd.is_private() && account.id() == expected.scd && !account.is_new(),
        "account witness differs from the agreed private SCD"
    );
    let (header, _) = rpc.get_block_header_by_number(None, false).await?;
    verify_snapshot(rpc, &header, account, "SCD").await?;
    let slot = account
        .storage()
        .header()
        .find_slot_header_by_name(AuthSingleSig::public_key_slot())
        .context("SCD account witness is missing its signing key commitment")?;
    Ok((slot.value().into(), header.block_num().as_u32()))
}

pub async fn tip(rpc: &dyn NodeRpcClient) -> Result<u32> {
    Ok(rpc
        .get_block_header_by_number(None, false)
        .await?
        .0
        .block_num()
        .as_u32())
}

pub async fn verify_offer(
    rpc: &dyn NodeRpcClient,
    expected: &Offer,
    signed: &SignedOffer,
) -> Result<u32> {
    let (key, height) = scd_signing_key(rpc, expected, signed).await?;
    signed.verify(expected, key, height)?;
    Ok(height)
}
