//! `issuer_tracks_private_stablecoin_transfers`: the issuer follows a payment and the payment
//! back in private P2ID notes between private accounts.
//!
//! The protocol's test pays a loan's principal from the creditor to the borrower this way and
//! the repayment back. In this repository a fund and the borrower never pay each other by
//! account, so the same transfers run between two funds, with the test's amounts.
//!
//! A block holds only the new commitments to the fund's and the other fund's states. The
//! stablecoin faucet's send policy attaches the details of every private note holding the
//! stablecoin, encrypted to the issuer's public key. Of all observers of the chain, only the
//! issuer learns what a note holds and which nullifier it has: it sees the out-flow from the
//! sender when the note is created and the in-flow to the recipient when the nullifier appears.

use anyhow::{Result, bail, ensure};
use drex_credit::{
    issuer::decrypt_block,
    terms::compute_interest,
    tracker::{FUNGIBLE, Tracker},
};
use miden_protocol::{
    account::AccountType,
    asset::AssetAmount,
    block::BlockNumber,
    crypto::ecdh::ecgfp5::SecretKey,
    note::{NoteAssets, Nullifier},
};
use miden_standards::note::EncryptedAssetsAttachment;

use super::{IssuerView, Net, Stablecoin, balance, check, check_ledger, sealed_by, send_request};

const PRINCIPAL: u64 = 1000;
const INTEREST_PERCENT: u8 = 5;

pub(super) async fn run(net: &mut Net) -> Result<()> {
    let principal = AssetAmount::new(PRINCIPAL)?;
    let interest = compute_interest(principal, INTEREST_PERCENT)?;
    let return_amount = (principal + interest)?;

    // SETUP: the fund holds the amount it will pay and the other fund what it adds when it pays back
    // --------------------------------------------------------------------------------------------

    let issuer = net.wallet("issuer", AccountType::Private).await?;
    let mut fund = net.wallet("fund", AccountType::Private).await?;
    let mut other_fund = net.wallet("other-fund", AccountType::Private).await?;
    let fees = net.fund(&[issuer.id, fund.id, other_fund.id]).await?;
    let [issuer_fees, fund_fees, other_fund_fees] = fees.as_slice() else {
        bail!("the distributor must fund three wallets");
    };
    // the issuer's ledger starts before its faucet exists
    let first = net.tip().await?.as_u32();
    let mut stablecoin = Stablecoin::deploy(net, issuer, issuer_fees.clone()).await?;
    let mut ledger = Tracker::new(stablecoin.faucet_id, first);
    ledger.know(fund.id);
    ledger.know(other_fund.id);
    let stablecoin_id = stablecoin.asset_id();
    let principal_asset = stablecoin.asset(principal.as_u64())?;
    let return_asset = stablecoin.asset(return_amount.as_u64())?;

    let minted = stablecoin
        .mint(net, "mint-to-fund", fund.id, principal.as_u64())
        .await?;
    net.claim(
        "fund-claims-fees-and-mint",
        &mut fund,
        &[fund_fees.clone(), minted],
    )
    .await?;
    let minted = stablecoin
        .mint(net, "mint-to-other-fund", other_fund.id, interest.as_u64())
        .await?;
    let funded = net
        .claim(
            "other-fund-claims-fees-and-mint",
            &mut other_fund,
            &[other_fund_fees.clone(), minted],
        )
        .await?;

    let wallets = [("fund", &fund), ("other fund", &other_fund)];
    check_ledger(net, &stablecoin, &mut ledger, funded.block, &wallets, 0).await?;

    // From here on the issuer uses only its decryption key and the public RPC.
    let mut issuer_view = IssuerView {
        key: &stablecoin.secret_key,
        next: funded.block + 1,
    };

    // STEP 1: the fund pays the other fund in a private P2ID note
    // --------------------------------------------------------------------------------------------

    let note = stablecoin.payment(fund.id, other_fund.id, principal.as_u64())?;
    let request = send_request(std::slice::from_ref(&note), fund.id, &[])?;
    let sent = net.submit("fund-sends-payment", &mut fund, request).await?;
    net.verify_private_update(&fund, sent.block).await?;
    // the fund shares the details of the note with the other fund off-chain
    let payment_note = sealed_by(&note, &sent.result)?;

    // STEP 2: the issuer decrypts the payment note in the new block
    // --------------------------------------------------------------------------------------------

    // Anyone sees in the block that the fund's account changed and that it created a
    // private note, but only the account's new commitment and the note's header and
    // attachments. The issuer decrypts the attachment, which it accepts only if the decrypted
    // details recompute the note's ID: it learns the amount the fund sent, and computes the
    // nullifier that consuming the note will reveal.
    let (payment_block, payment_on_chain, payment_details) =
        issuer_view.single_new_note(net, sent.block).await?;
    check(
        "issuer found the payment note's block",
        payment_block,
        sent.block,
    )?;
    check(
        "issuer read the payment",
        payment_details.assets().clone(),
        NoteAssets::new(vec![principal_asset.into()])?,
    )?;
    check(
        "decrypted details recompute the payment note's ID",
        payment_details.note_id(payment_on_chain.metadata()),
        payment_on_chain.id(),
    )?;
    let payment_nullifier = payment_details.nullifier(payment_on_chain.metadata());
    // the nullifier is not on-chain until the note is consumed
    check(
        "payment note is unspent",
        net.spent_at(payment_nullifier, payment_block).await?,
        None,
    )?;

    // account by account: the fund's balance went down and the amount is on its way to the
    // other fund
    let wallets = [("fund", &fund), ("other fund", &other_fund)];
    check_ledger(
        net,
        &stablecoin,
        &mut ledger,
        sent.block,
        &wallets,
        principal.as_u64(),
    )
    .await?;
    check(
        "issuer's ledger: the payment is in transit to the other fund",
        ledger.in_transit_to(other_fund.id, FUNGIBLE),
        principal.as_u64(),
    )?;

    // another key cannot decrypt the attachment
    let other_secret_key = SecretKey::with_rng(&mut rand::rng());
    ensure!(
        EncryptedAssetsAttachment::decrypt_and_verify_note(
            payment_on_chain.header(),
            payment_on_chain.attachments(),
            &other_secret_key,
        )
        .is_none()
            && decrypt_block(net.block(payment_block).await?.body(), &other_secret_key).is_empty(),
        "another key must not decrypt the attachment"
    );
    println!("check  another key decrypts nothing");

    // STEP 3: the other fund consumes the payment note, revealing its nullifier
    // --------------------------------------------------------------------------------------------

    let consumed = net
        .claim(
            "other-fund-consumes-payment-note",
            &mut other_fund,
            std::slice::from_ref(&payment_note),
        )
        .await?;
    net.verify_private_update(&other_fund, consumed.block)
        .await?;

    // the consumption reveals the nullifier the issuer computed, so the issuer sees the note
    // spent
    check(
        "other fund's transaction reveals the nullifier the issuer computed",
        consumed
            .result
            .consumed_notes()
            .get_note(0)
            .note()
            .nullifier(),
        payment_nullifier,
    )?;
    issuer_sees_spent(
        net,
        "payment",
        payment_nullifier,
        payment_block,
        consumed.block,
    )
    .await?;

    let wallets = [("fund", &fund), ("other fund", &other_fund)];
    check_ledger(net, &stablecoin, &mut ledger, consumed.block, &wallets, 0).await?;

    // the chain only commits to the other fund's state, so the other fund checks its own copy
    check(
        "other fund holds the payment plus its own",
        balance(&other_fund, stablecoin_id).await?,
        return_amount,
    )?;

    // STEP 4: the other fund pays everything back in a private P2ID note
    // --------------------------------------------------------------------------------------------

    let note = stablecoin.payment(other_fund.id, fund.id, return_amount.as_u64())?;
    let request = send_request(std::slice::from_ref(&note), other_fund.id, &[])?;
    let returned = net
        .submit("other-fund-sends-payment-back", &mut other_fund, request)
        .await?;
    net.verify_private_update(&other_fund, returned.block)
        .await?;
    let return_note = sealed_by(&note, &returned.result)?;

    // the issuer decrypts the return note like the payment note
    let (return_block, return_on_chain, return_details) =
        issuer_view.single_new_note(net, returned.block).await?;
    check(
        "issuer read the payment back",
        return_details.assets().clone(),
        NoteAssets::new(vec![return_asset.into()])?,
    )?;
    let return_nullifier = return_details.nullifier(return_on_chain.metadata());

    // STEP 5: the fund consumes the return note, revealing its nullifier
    // --------------------------------------------------------------------------------------------

    let consumed = net
        .claim(
            "fund-consumes-return-note",
            &mut fund,
            std::slice::from_ref(&return_note),
        )
        .await?;
    net.verify_private_update(&fund, consumed.block).await?;
    check(
        "fund's transaction reveals the nullifier the issuer computed",
        consumed
            .result
            .consumed_notes()
            .get_note(0)
            .note()
            .nullifier(),
        return_nullifier,
    )?;
    issuer_sees_spent(
        net,
        "payment back",
        return_nullifier,
        return_block,
        consumed.block,
    )
    .await?;

    check(
        "fund holds what it paid plus what the other fund added",
        balance(&fund, stablecoin_id).await?,
        return_amount,
    )?;
    let wallets = [("fund", &fund), ("other fund", &other_fund)];
    check_ledger(net, &stablecoin, &mut ledger, consumed.block, &wallets, 0).await?;
    check(
        "issuer's ledger: everything minted is with the fund",
        (ledger.minted(FUNGIBLE), ledger.balance(fund.id, FUNGIBLE)),
        (return_amount.as_u64(), return_amount.as_u64() as i64),
    )?;
    Ok(())
}

/// The issuer asks the node where the nullifier it computed was created, and reads it in that
/// block.
async fn issuer_sees_spent(
    net: &Net,
    what: &str,
    nullifier: Nullifier,
    from: BlockNumber,
    expected: BlockNumber,
) -> Result<()> {
    check(
        &format!("issuer sees the {what} note's nullifier spent in block"),
        net.spent_at(nullifier, from).await?,
        Some(expected),
    )?;
    ensure!(
        net.block(expected)
            .await?
            .body()
            .created_nullifiers()
            .contains(&nullifier),
        "block {expected} does not create the {what} note's nullifier"
    );
    Ok(())
}
