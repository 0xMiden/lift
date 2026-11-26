//! Local private handoffs for the offer and its acceptance.
use std::{fs, path::Path};

use anyhow::{Result, ensure};
use drex_atomic_ccb::{
    loan::Approval,
    offer::{Offer, SignedOffer, decode_message},
};
use drex_borrower::{scd_signing_key, tip};
use drex_ccb_runner::files::save;
use miden_client::rpc::NodeRpcClient;
use miden_protocol::{
    Word,
    account::{
        Account,
        auth::{AuthSecretKey, Signature},
    },
    utils::serde::Serializable,
};

pub async fn exchange(
    dir: &Path,
    rpc: &dyn NodeRpcClient,
    expected: &Offer,
    checked_block: u32,
    scd_key: &AuthSecretKey,
    scd_account: &Account,
    borrower_key: &AuthSecretKey,
) -> Result<Approval> {
    let borrower = dir.join("borrower");
    let scd = dir.join("scd");
    let proposal = borrower.join("scd-offer.bin");
    let response = scd.join("borrower-acceptance.bin");
    let receipt = scd.join("accepted-at.bin");
    // This copy represents the borrower's independently agreed terms in the local demo.
    let borrower_terms: Offer = decode_message(&fs::read(borrower.join("agreed-terms.bin"))?)?;
    ensure!(
        borrower_terms == *expected,
        "borrower and SCD agreed on different terms"
    );
    if !proposal.try_exists()? {
        let signed = expected.sign(scd_key, scd_account.into(), checked_block)?;
        save(&proposal, &signed.to_bytes())?;
        println!(
            "SCD signed offer {} after checking the reserve.",
            expected.commitment()
        );
    }
    let signed: SignedOffer = decode_message(&fs::read(proposal)?)?;
    let (scd_pin, height) = scd_signing_key(rpc, &borrower_terms, &signed).await?;
    let prior_receipt = receipt.try_exists()?;
    if !response.try_exists()? {
        ensure!(
            !prior_receipt,
            "the SCD is missing the recorded borrower acceptance"
        );
        let acceptance = signed.accept(&borrower_terms, scd_pin, height, borrower_key)?;
        save(&response, &acceptance.to_bytes())?;
    }
    let received = if prior_receipt {
        // The SCD's private receipt permits settlement after timely acceptance until refund.
        let (digest, height): (Word, u32) = decode_message(&fs::read(&receipt)?)?;
        ensure!(
            digest == expected.commitment(),
            "receipt belongs to a different offer"
        );
        height
    } else {
        tip(rpc).await?
    };
    signed.verify(expected, scd_pin, received)?;
    let acceptance: Signature = decode_message(&fs::read(response)?)?;
    let approval = expected.verify_acceptance(&borrower_key.public_key(), acceptance)?;
    if !prior_receipt {
        save(&receipt, &(expected.commitment(), received).to_bytes())?;
        println!(
            "Borrower verified the offer and the SCD received its signed acceptance at block {received}."
        );
    }
    Ok(approval)
}
