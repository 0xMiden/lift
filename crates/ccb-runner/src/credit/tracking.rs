//! `issuer_tracks_private_stablecoin_transfers`: the issuer follows the principal and the
//! repayment in private P2ID notes between private accounts.
//!
//! A block holds only the new commitments to the creditor's and the borrower's states. The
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
    let repayment_amount = (principal + interest)?;

    // SETUP: the creditor holds the principal and the borrower the interest
    // --------------------------------------------------------------------------------------------

    let issuer = net.wallet("issuer", AccountType::Private).await?;
    let mut creditor = net.wallet("creditor", AccountType::Private).await?;
    let mut borrower = net.wallet("borrower", AccountType::Private).await?;
    let fees = net.fund(&[issuer.id, creditor.id, borrower.id]).await?;
    let [issuer_fees, creditor_fees, borrower_fees] = fees.as_slice() else {
        bail!("the distributor must fund three wallets");
    };
    // the issuer's ledger starts before its faucet exists
    let first = net.tip().await?.as_u32();
    let mut stablecoin = Stablecoin::deploy(net, issuer, issuer_fees.clone()).await?;
    let mut ledger = Tracker::new(stablecoin.faucet_id, first);
    ledger.know(creditor.id);
    ledger.know(borrower.id);
    let stablecoin_id = stablecoin.asset_id();
    let principal_asset = stablecoin.asset(principal.as_u64())?;
    let repayment_asset = stablecoin.asset(repayment_amount.as_u64())?;

    let minted = stablecoin
        .mint(net, "mint-principal", creditor.id, principal.as_u64())
        .await?;
    net.claim(
        "creditor-claims-fees-and-principal",
        &mut creditor,
        &[creditor_fees.clone(), minted],
    )
    .await?;
    let minted = stablecoin
        .mint(net, "mint-interest", borrower.id, interest.as_u64())
        .await?;
    let funded = net
        .claim(
            "borrower-claims-fees-and-interest",
            &mut borrower,
            &[borrower_fees.clone(), minted],
        )
        .await?;

    let wallets = [("creditor", &creditor), ("borrower", &borrower)];
    check_ledger(net, &stablecoin, &mut ledger, funded.block, &wallets, 0).await?;

    // From here on the issuer uses only its decryption key and the public RPC.
    let mut issuer_view = IssuerView {
        key: &stablecoin.secret_key,
        next: funded.block + 1,
    };

    // STEP 1: the creditor funds the borrower with the principal in a private P2ID note
    // --------------------------------------------------------------------------------------------

    let note = stablecoin.payment(creditor.id, borrower.id, principal.as_u64())?;
    let request = send_request(std::slice::from_ref(&note), creditor.id, &[])?;
    let sent = net
        .submit("creditor-sends-principal", &mut creditor, request)
        .await?;
    net.verify_private_update(&creditor, sent.block).await?;
    // the creditor shares the details of the note with the borrower off-chain
    let loan_note = sealed_by(&note, &sent.result)?;

    // STEP 2: the issuer decrypts the loan note in the new block
    // --------------------------------------------------------------------------------------------

    // Anyone sees in the block that the creditor's account changed and that it created a
    // private note, but only the account's new commitment and the note's header and
    // attachments. The issuer decrypts the attachment, which it accepts only if the decrypted
    // details recompute the note's ID: it learns the amount the creditor sent, and computes the
    // nullifier that consuming the note will reveal.
    let (loan_block, loan_on_chain, loan_details) =
        issuer_view.single_new_note(net, sent.block).await?;
    check("issuer found the loan note's block", loan_block, sent.block)?;
    check(
        "issuer read the principal",
        loan_details.assets().clone(),
        NoteAssets::new(vec![principal_asset.into()])?,
    )?;
    check(
        "decrypted details recompute the loan note's ID",
        loan_details.note_id(loan_on_chain.metadata()),
        loan_on_chain.id(),
    )?;
    let loan_nullifier = loan_details.nullifier(loan_on_chain.metadata());
    // the nullifier is not on-chain until the note is consumed
    check(
        "loan note is unspent",
        net.spent_at(loan_nullifier, loan_block).await?,
        None,
    )?;

    // account by account: the creditor's balance went down and the amount is on its way to the
    // borrower
    let wallets = [("creditor", &creditor), ("borrower", &borrower)];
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
        "issuer's ledger: the principal is in transit to the borrower",
        ledger.in_transit_to(borrower.id, FUNGIBLE),
        principal.as_u64(),
    )?;

    // another key cannot decrypt the attachment
    let other_secret_key = SecretKey::with_rng(&mut rand::rng());
    ensure!(
        EncryptedAssetsAttachment::decrypt_and_verify_note(
            loan_on_chain.header(),
            loan_on_chain.attachments(),
            &other_secret_key,
        )
        .is_none()
            && decrypt_block(net.block(loan_block).await?.body(), &other_secret_key).is_empty(),
        "another key must not decrypt the attachment"
    );
    println!("check  another key decrypts nothing");

    // STEP 3: the borrower consumes the loan note, revealing its nullifier
    // --------------------------------------------------------------------------------------------

    let consumed = net
        .claim(
            "borrower-consumes-loan-note",
            &mut borrower,
            std::slice::from_ref(&loan_note),
        )
        .await?;
    net.verify_private_update(&borrower, consumed.block).await?;

    // the consumption reveals the nullifier the issuer computed, so the issuer sees the note
    // spent
    check(
        "borrower's transaction reveals the nullifier the issuer computed",
        consumed
            .result
            .consumed_notes()
            .get_note(0)
            .note()
            .nullifier(),
        loan_nullifier,
    )?;
    issuer_sees_spent(net, "loan", loan_nullifier, loan_block, consumed.block).await?;

    let wallets = [("creditor", &creditor), ("borrower", &borrower)];
    check_ledger(net, &stablecoin, &mut ledger, consumed.block, &wallets, 0).await?;

    // the chain only commits to the borrower's state, so the borrower checks its own copy
    check(
        "borrower holds principal plus interest",
        balance(&borrower, stablecoin_id).await?,
        repayment_amount,
    )?;

    // STEP 4: the borrower repays the principal plus interest in a private P2ID note
    // --------------------------------------------------------------------------------------------

    let note = stablecoin.payment(borrower.id, creditor.id, repayment_amount.as_u64())?;
    let request = send_request(std::slice::from_ref(&note), borrower.id, &[])?;
    let repaid = net
        .submit("borrower-sends-repayment", &mut borrower, request)
        .await?;
    net.verify_private_update(&borrower, repaid.block).await?;
    let repayment_note = sealed_by(&note, &repaid.result)?;

    // the issuer decrypts the repayment note like the loan note
    let (repayment_block, repayment_on_chain, repayment_details) =
        issuer_view.single_new_note(net, repaid.block).await?;
    check(
        "issuer read the repayment",
        repayment_details.assets().clone(),
        NoteAssets::new(vec![repayment_asset.into()])?,
    )?;
    let repayment_nullifier = repayment_details.nullifier(repayment_on_chain.metadata());

    // STEP 5: the creditor consumes the repayment note, revealing its nullifier
    // --------------------------------------------------------------------------------------------

    let consumed = net
        .claim(
            "creditor-consumes-repayment-note",
            &mut creditor,
            std::slice::from_ref(&repayment_note),
        )
        .await?;
    net.verify_private_update(&creditor, consumed.block).await?;
    check(
        "creditor's transaction reveals the nullifier the issuer computed",
        consumed
            .result
            .consumed_notes()
            .get_note(0)
            .note()
            .nullifier(),
        repayment_nullifier,
    )?;
    issuer_sees_spent(
        net,
        "repayment",
        repayment_nullifier,
        repayment_block,
        consumed.block,
    )
    .await?;

    check(
        "creditor holds principal plus interest",
        balance(&creditor, stablecoin_id).await?,
        repayment_amount,
    )?;
    let wallets = [("creditor", &creditor), ("borrower", &borrower)];
    check_ledger(net, &stablecoin, &mut ledger, consumed.block, &wallets, 0).await?;
    check(
        "issuer's ledger: everything minted is with the creditor",
        (
            ledger.minted(FUNGIBLE),
            ledger.balance(creditor.id, FUNGIBLE),
        ),
        (repayment_amount.as_u64(), repayment_amount.as_u64() as i64),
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
