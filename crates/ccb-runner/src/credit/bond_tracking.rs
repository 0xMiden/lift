//! `issuer_tracks_private_bond_transfers` (protocol PR 4284): the originator follows the bond
//! while it changes hands privately between issuance and repayment.
//!
//! The bond faucet's send policy attaches the details of every private note holding the bond
//! that an account other than the faucet creates, encrypted to the originator's public key. The
//! faucet's own note, the issue note, carries no attachment: the originator derives it from the
//! terms. The creditor then transfers the bond to another fund in a private P2ID note, which
//! the originator did not derive. It decrypts that note's attachment in the block, so it learns
//! that the bond left the creditor, and computes the nullifier that appears on-chain once the
//! other fund takes the bond. The other fund collects the repayment and returns the bond in the
//! public BURN note.
//!
//! On the pinned protocol revision the faucet's policy is this repository's stand-in for
//! protocol PR 4283 (see `crates/credit/asm/bond_send_policy.masm`). The network transaction
//! builder executes the faucet without an encryption seed, which is what that PR is about.

use anyhow::{Result, bail, ensure};
use drex_credit::{
    faucets::{create_nft_faucet, is_burned},
    issuer::decrypt_block,
    terms::CreditTerms,
    tracker::{NoteKind, Tracker, Whereabouts},
};
use miden_protocol::{
    account::AccountType,
    asset::{Asset, AssetAmount},
    crypto::ecdh::ecgfp5::SecretKey,
    note::{Note, NoteAssets, NoteType},
    transaction::RawOutputNote,
};
use miden_standards::note::{EncryptedAssetsIssuerKey, P2idNote};

use super::{
    Net, Stablecoin, balance, check, check_ledger, consume_request, follow, non_fee_outputs,
    sealed_by, send_request,
};

const PRINCIPAL: u64 = 1000;
const INTEREST_PERCENT: u8 = 5;

pub(super) async fn run(net: &mut Net) -> Result<()> {
    // SETUP: private wallets, the stablecoin and the bond faucet that encrypts to the originator
    // --------------------------------------------------------------------------------------------

    let issuer = net.wallet("issuer", AccountType::Private).await?;
    let mut originator = net.wallet("originator", AccountType::Private).await?;
    let mut creditor = net.wallet("creditor", AccountType::Private).await?;
    let mut borrower = net.wallet("borrower", AccountType::Private).await?;
    // a second creditor, to which the creditor can transfer the bond
    let mut other_fund = net.wallet("other-fund", AccountType::Private).await?;
    let fees = net
        .fund(&[
            issuer.id,
            originator.id,
            creditor.id,
            borrower.id,
            other_fund.id,
        ])
        .await?;
    let [
        issuer_fees,
        originator_fees,
        creditor_fees,
        borrower_fees,
        other_fund_fees,
    ] = fees.as_slice()
    else {
        bail!("the distributor must fund five wallets");
    };
    // both authorities read the chain from before their faucets exist
    let first = net.tip().await?.as_u32();
    let mut stablecoin = Stablecoin::deploy(net, issuer, issuer_fees.clone()).await?;
    let stablecoin_id = stablecoin.asset_id();
    let mut money = Tracker::new(stablecoin.faucet_id, first);
    for wallet in [&creditor, &borrower, &other_fund] {
        money.know(wallet.id);
    }

    net.claim(
        "originator-claims-fees",
        &mut originator,
        std::slice::from_ref(originator_fees),
    )
    .await?;
    // The originator keeps the secret key. The faucet's public storage holds the public key.
    let originator_key = SecretKey::with_rng(&mut rand::rng());
    let nft_faucet = create_nft_faucet(
        rand::random(),
        originator.id,
        EncryptedAssetsIssuerKey::new(originator_key.public_key()),
        net.fee_faucet,
    )?;
    let nft_faucet_id = net
        .deploy_network_account("nft-faucet", &mut originator, nft_faucet)
        .await?;
    // From here on the originator follows the bond with its decryption key and the public RPC.
    let mut bonds = Tracker::new(nft_faucet_id, first);

    let terms = CreditTerms {
        originator_id: originator.id,
        nft_faucet_id,
        stablecoin_faucet_id: stablecoin.faucet_id,
        borrower_id: borrower.id,
        creditor_id: creditor.id,
        principal: AssetAmount::new(PRINCIPAL)?,
        interest_percent: INTEREST_PERCENT,
        salt: rand::random(),
    };
    let repayment_amount = terms.repayment_amount()?;
    let bond = Asset::from(terms.bond());
    let item = terms.bond_commitment();

    let principal = stablecoin
        .mint(net, "mint-principal", creditor.id, PRINCIPAL)
        .await?;
    let interest = stablecoin
        .mint(
            net,
            "mint-interest",
            borrower.id,
            terms.interest()?.as_u64(),
        )
        .await?;
    net.claim(
        "creditor-claims-fees-and-principal",
        &mut creditor,
        &[creditor_fees.clone(), principal],
    )
    .await?;
    net.claim(
        "borrower-claims-fees-and-interest",
        &mut borrower,
        &[borrower_fees.clone(), interest],
    )
    .await?;
    net.claim(
        "other-fund-claims-fees",
        &mut other_fund,
        std::slice::from_ref(other_fund_fees),
    )
    .await?;

    // STEP 1: the network faucet mints the bond into the private issue note
    // --------------------------------------------------------------------------------------------

    let issue_note = terms.issue_note()?;
    let issue_nullifier = issue_note.nullifier();
    let mint_note = terms.mint_note(&issue_note)?;
    // the faucet's own note carries no attachment: the originator derives it from the terms
    bonds.expect(&issue_note);
    let request = send_request(
        std::slice::from_ref(&mint_note),
        originator.id,
        &[nft_faucet_id],
    )?;
    let sent = net
        .submit("originator-sends-mint-note", &mut originator, request)
        .await?;
    net.verify_private_update(&originator, sent.block).await?;
    let (_, minted_at) = net
        .network_transaction(
            "faucet-mints-bond-into-issue-note",
            &mint_note,
            nft_faucet_id,
            sent.block,
        )
        .await?;

    // The network executed the faucet without an encryption seed. The note it created is
    // exactly the derived one, private and without an attachment.
    let published = net.rpc().get_note_by_id(issue_note.id()).await?;
    ensure!(
        published.metadata().is_private() && published.metadata() == issue_note.metadata(),
        "the faucet must create exactly the private issue note"
    );
    // a note's metadata commits to its attachments, so the on-chain note has none either
    check(
        "issue note is the derived one, without an attachment",
        (published.id(), issue_note.attachments().is_empty()),
        (issue_note.id(), true),
    )?;
    follow(net, &mut bonds, &originator_key, minted_at).await?;
    let Whereabouts::InNote(in_issue_note) = bonds.whereabouts(item) else {
        bail!("the originator's ledger must show the bond in the issue note");
    };
    check(
        "originator's ledger: the bond is in the issue note the faucet minted it into",
        (in_issue_note.note, in_issue_note.sender, in_issue_note.kind),
        (issue_note.id(), nft_faucet_id, NoteKind::Swap),
    )?;

    // STEP 2: the creditor consumes the issue note and the borrower the loan note
    // --------------------------------------------------------------------------------------------

    // Taking the bond runs the bond faucet's policy and paying the principal the stablecoin's,
    // so both faucets are foreign accounts of this transaction.
    // The creditor knows the loan without the borrower: it pays the principal to the recipient
    // the originator gave it, whose target is behind a commitment.
    let funding = terms.bond_terms();
    let expected_loan = funding.loan_note_from(creditor.id)?;
    let input = net.input(&mut creditor, &issue_note).await?;
    let request = consume_request(
        vec![input],
        std::slice::from_ref(&issue_note),
        creditor.id,
        &[],
        vec![expected_loan.clone()],
    )?;
    let filled = net
        .submit("creditor-fills-issue-note", &mut creditor, request)
        .await?;
    net.verify_private_update(&creditor, filled.block).await?;

    // The terms name the creditor as the taker of the issue note. The block names the account
    // whose transaction revealed the note's nullifier, so the originator knows that the
    // creditor holds the bond. The creditor's own state confirms it.
    check(
        "originator sees the issue note's nullifier spent in block",
        net.spent_at(issue_nullifier, minted_at).await?,
        Some(filled.block),
    )?;
    follow(net, &mut bonds, &originator_key, filled.block).await?;
    check(
        "originator's ledger: the creditor holds the bond",
        bonds.whereabouts(item),
        Whereabouts::Held(creditor.id),
    )?;
    check(
        "creditor holds the bond",
        creditor.account().await?.vault().get(bond.id()),
        Some(bond),
    )?;

    let loan_note = sealed_by(&terms.expected_loan_note()?, &filled.result)?;
    let taken = net
        .claim_opening(
            "borrower-consumes-loan-note",
            &mut borrower,
            std::slice::from_ref(&loan_note),
            vec![terms.loan_opening()],
        )
        .await?;
    net.verify_private_update(&borrower, taken.block).await?;

    // STEP 3: the creditor transfers the bond to the other fund in a private P2ID note
    // --------------------------------------------------------------------------------------------

    let transfer: Note = P2idNote::builder()
        .sender(creditor.id)
        .target(other_fund.id)
        .assets([bond])
        .note_type(NoteType::Private)
        .serial_number(rand::random())
        .build()?
        .into();
    // The faucet's send policy encrypts the details of the note, so the transaction provides
    // them and a fresh encryption seed.
    let request = send_request(std::slice::from_ref(&transfer), creditor.id, &[])?;
    let transferred = net
        .submit("creditor-transfers-bond", &mut creditor, request)
        .await?;
    net.verify_private_update(&creditor, transferred.block)
        .await?;
    // the creditor shares the note as the transaction created it, i.e. with the attachment,
    // with the other fund off-chain
    let [RawOutputNote::Full(created)] = non_fee_outputs(&transferred.result)[..] else {
        bail!("the transaction must create exactly the full transfer note");
    };
    let transfer_note = sealed_by(&transfer, &transferred.result)?;
    check("transfer note as created", created.id(), transfer_note.id())?;
    check(
        "transfer note carries the originator's attachment",
        transfer_note.attachments().num_attachments(),
        1,
    )?;

    // STEP 4: the originator decrypts the transfer note in the new block
    // --------------------------------------------------------------------------------------------

    // Anyone sees in the block that the creditor created a private note, but not what it
    // holds. The originator decrypts the attachment: it learns that the note holds the bond,
    // and computes the nullifier that consuming the note will reveal.
    let block = net.block(transferred.block).await?;
    let decrypted = decrypt_block(block.body(), &originator_key);
    let [(transfer_on_chain, transfer_details)] = &decrypted[..] else {
        bail!("the originator must decrypt exactly the transfer note in its block");
    };
    check(
        "originator read the sender of the transfer",
        transfer_on_chain.metadata().sender(),
        creditor.id,
    )?;
    check(
        "originator read the bond",
        transfer_details.assets().clone(),
        NoteAssets::new(vec![bond])?,
    )?;
    let transfer_nullifier = transfer_details.nullifier(transfer_on_chain.metadata());
    check(
        "originator computed the transfer note's nullifier",
        transfer_nullifier,
        transfer_note.nullifier(),
    )?;
    check(
        "transfer note is unspent",
        net.spent_at(transfer_nullifier, transferred.block).await?,
        None,
    )?;
    // neither another key nor the stablecoin issuer's opens the note
    let other_key = SecretKey::with_rng(&mut rand::rng());
    ensure!(
        decrypt_block(block.body(), &other_key).is_empty()
            && decrypt_block(block.body(), &stablecoin.secret_key).is_empty(),
        "only the originator's key must decrypt the transfer note"
    );
    println!("check  no other key decrypts the transfer note");

    // The ledger says the same. The other fund's account is known from its transactions, so
    // the originator names the note's recipient.
    follow(net, &mut bonds, &originator_key, transferred.block).await?;
    let Whereabouts::InNote(in_transfer) = bonds.whereabouts(item) else {
        bail!("the originator's ledger must show the bond in the transfer note");
    };
    check(
        "originator's ledger: the bond is on its way from the creditor to the other fund",
        (in_transfer.sender, in_transfer.kind, in_transfer.target),
        (creditor.id, NoteKind::P2id, Some(other_fund.id)),
    )?;
    check(
        "originator's ledger: the creditor no longer holds the bond",
        bonds.balance(creditor.id, item),
        0,
    )?;

    // STEP 5: the other fund consumes the transfer note, revealing its nullifier
    // --------------------------------------------------------------------------------------------

    let received = net
        .claim(
            "other-fund-consumes-transfer-note",
            &mut other_fund,
            std::slice::from_ref(&transfer_note),
        )
        .await?;
    net.verify_private_update(&other_fund, received.block)
        .await?;

    // the originator sees on-chain that the next holder took the bond
    check(
        "originator sees the transfer note's nullifier spent in block",
        net.spent_at(transfer_nullifier, transferred.block).await?,
        Some(received.block),
    )?;
    follow(net, &mut bonds, &originator_key, received.block).await?;
    check(
        "originator's ledger: the other fund holds the bond",
        bonds.whereabouts(item),
        Whereabouts::Held(other_fund.id),
    )?;
    check(
        "other fund holds the bond",
        other_fund.account().await?.vault().get(bond.id()),
        Some(bond),
    )?;

    // STEP 6: the borrower repays the loan with the private repayment SWAP note
    // --------------------------------------------------------------------------------------------

    let expected_repayment = terms.repayment_note()?;
    let request = send_request(std::slice::from_ref(&expected_repayment), borrower.id, &[])?;
    let repaid = net
        .submit("borrower-sends-repayment-note", &mut borrower, request)
        .await?;
    net.verify_private_update(&borrower, repaid.block).await?;
    // The other fund learnt with the bond what the creditor knew of the loan, which does not
    // name the borrower. It recognizes the repayment note on-chain by its contents.
    let (repayment_note, _) = net
        .watch_for_contents(
            "other-fund-finds-repayment-note",
            &funding.repayment_note_from(other_fund.id)?,
            received.block,
        )
        .await?;

    // STEP 7: the other fund fills the repayment note, returning the bond in the public BURN note
    // --------------------------------------------------------------------------------------------

    // The repayment note fixes the BURN note's recipient and not its sender, so whoever holds
    // the bond fills it.
    let burn_note = funding.burn_note_by(other_fund.id)?;
    let input = net.input(&mut other_fund, &repayment_note).await?;
    let request = consume_request(
        vec![input],
        std::slice::from_ref(&repayment_note),
        other_fund.id,
        &[nft_faucet_id],
        vec![burn_note.clone()],
    )?;
    let redeemed = net
        .submit("other-fund-fills-repayment-note", &mut other_fund, request)
        .await?;
    net.verify_private_update(&other_fund, redeemed.block)
        .await?;
    check(
        "other fund no longer holds the bond",
        other_fund.account().await?.vault().get(bond.id()),
        None,
    )?;
    check(
        "other fund holds principal plus interest",
        balance(&other_fund, stablecoin_id).await?,
        repayment_amount,
    )?;

    // the BURN note is public, so the policy adds no attachment and anyone sees the bond return
    let [RawOutputNote::Full(created_burn)] = non_fee_outputs(&redeemed.result)[..] else {
        bail!("filling the repayment note must create exactly the full BURN note");
    };
    ensure!(
        created_burn == &burn_note
            && created_burn.attachments() == terms.burn_note()?.attachments(),
        "the BURN note differs from the terms"
    );
    follow(net, &mut bonds, &originator_key, redeemed.block).await?;
    let Whereabouts::InNote(returning) = bonds.whereabouts(item) else {
        bail!("the originator's ledger must show the bond in the BURN note");
    };
    check(
        "originator's ledger: the other fund returned the bond to the faucet",
        (returning.sender, returning.kind, returning.target),
        (other_fund.id, NoteKind::Burn, Some(nft_faucet_id)),
    )?;

    // STEP 8: the network faucet consumes the BURN note
    // --------------------------------------------------------------------------------------------

    let (_, burned_at) = net
        .network_transaction(
            "faucet-burns-bond",
            &burn_note,
            nft_faucet_id,
            redeemed.block,
        )
        .await?;
    let nft_faucet = net.public_account(nft_faucet_id).await?;
    check(
        "bond is burned",
        is_burned(&nft_faucet, terms.bond_commitment())?,
        true,
    )?;
    follow(net, &mut bonds, &originator_key, burned_at).await?;
    check(
        "originator's ledger: the bond is burned",
        bonds.whereabouts(item),
        Whereabouts::Burned,
    )?;
    check(
        "originator's ledger: who moved the bond, note by note",
        bonds
            .consumed()
            .map(|note| (note.sender, note.consumed.map(|(_, by)| by)))
            .collect::<Vec<_>>(),
        vec![
            (nft_faucet_id, Some(creditor.id)),
            (creditor.id, Some(other_fund.id)),
            (other_fund.id, Some(nft_faucet_id)),
        ],
    )?;

    // The stablecoin's issuer followed the money through the same blocks. It read no bond:
    // its key opens none of the notes that carry one.
    let wallets = [
        ("creditor", &creditor),
        ("borrower", &borrower),
        ("other fund", &other_fund),
    ];
    check_ledger(net, &stablecoin, &mut money, burned_at, &wallets, 0).await?;
    Ok(())
}
