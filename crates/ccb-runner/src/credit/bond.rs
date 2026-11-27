//! `credit_issuance_and_repayment`: issuance of the bond NFT against the principal, and
//! repayment of the principal plus interest against burning the bond.

use anyhow::{Context, Result, bail, ensure};
use drex_credit::{
    faucets::{create_nft_faucet, is_burned},
    terms::CreditTerms,
};
use miden_protocol::{
    account::AccountType,
    asset::{Asset, AssetAmount},
    crypto::ecdh::ecgfp5::SecretKey,
    transaction::RawOutputNote,
};
use miden_standards::note::{EncryptedAssetsIssuerKey, NetworkNoteExt};
use tokio::time::{Instant, sleep};

use super::{
    NETWORK_TIMEOUT, Net, POLL, Stablecoin, balance, check, consume_request, non_fee_outputs,
    send_request,
};

const PRINCIPAL: u64 = 1000;
const INTEREST_PERCENT: u8 = 5;

pub(super) async fn run(net: &mut Net) -> Result<()> {
    // SETUP: private wallets, the stablecoin and the network faucet of the bond
    // --------------------------------------------------------------------------------------------

    let issuer = net.wallet("issuer", AccountType::Private).await?;
    let mut originator = net.wallet("originator", AccountType::Private).await?;
    let mut creditor = net.wallet("creditor", AccountType::Private).await?;
    let mut borrower = net.wallet("borrower", AccountType::Private).await?;
    let fees = net
        .fund(&[issuer.id, originator.id, creditor.id, borrower.id])
        .await?;
    let [issuer_fees, originator_fees, creditor_fees, borrower_fees] = fees.as_slice() else {
        bail!("the distributor must fund four wallets");
    };
    let mut stablecoin = Stablecoin::deploy(net, issuer, issuer_fees.clone()).await?;
    let stablecoin_id = stablecoin.asset_id();

    net.claim(
        "originator-claims-fees",
        &mut originator,
        std::slice::from_ref(originator_fees),
    )
    .await?;
    // The faucet encrypts the details of private notes holding the bond to the originator's key.
    // This scenario does not read them: `bond-tracking` does.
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

    // The creditor holds the principal and the borrower holds the interest upfront, so it can
    // repay the full amount after receiving the principal.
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
    check(
        "creditor holds the principal",
        balance(&creditor, stablecoin_id).await?,
        terms.principal,
    )?;
    check(
        "borrower holds the interest",
        balance(&borrower, stablecoin_id).await?,
        terms.interest()?,
    )?;

    // STEP 1: the parties agree on the terms off-chain
    // --------------------------------------------------------------------------------------------

    // The originator and the borrower hold the terms. The creditor gets them without the
    // borrower's account and without the salt: the amounts, the bond, and the recipient of the
    // loan note it will pay the principal into, whose target is behind a commitment. From here
    // on the creditor uses only these.
    let funding = terms.bond_terms();
    // the creditor derives the ID of the issue note it will watch the chain for
    let issue_note = funding.issue_note()?;
    let issue_id = issue_note.id();
    check(
        "creditor derives the originator's issue note",
        issue_id,
        terms.issue_note()?.id(),
    )?;

    // STEP 2: the credit originator issues a public MINT note to the network faucet
    // --------------------------------------------------------------------------------------------

    let mint_note = terms.mint_note(&terms.issue_note()?)?;
    let request = send_request(
        std::slice::from_ref(&mint_note),
        originator.id,
        &[nft_faucet_id],
    )?;
    let sent = net
        .submit("originator-sends-mint-note", &mut originator, request)
        .await?;
    net.verify_private_update(&originator, sent.block).await?;

    // STEP 3: the network faucet consumes the MINT note, creating the private issue SWAP note
    // --------------------------------------------------------------------------------------------

    let (_, minted_at) = net
        .network_transaction(
            "faucet-mints-bond-into-issue-note",
            &mint_note,
            nft_faucet_id,
            sent.block,
        )
        .await?;

    // STEP 4: the creditor sees the issue note on-chain and consumes it
    // --------------------------------------------------------------------------------------------

    // The chain holds no details of the private note. The creditor asks for the ID it derived
    // and provides its own copy of the note.
    let deadline = Instant::now() + NETWORK_TIMEOUT;
    let published = loop {
        match net.rpc().get_note_by_id(issue_id).await {
            Ok(note) => break note,
            Err(error) => ensure!(
                Instant::now() < deadline,
                "the issue note {issue_id} is not on-chain: {error}"
            ),
        }
        sleep(POLL).await;
    };
    ensure!(
        published.metadata().is_private() && published.metadata() == issue_note.metadata(),
        "the faucet must create exactly the private issue note"
    );
    check(
        "issue note is committed in the faucet's block",
        published.inclusion_proof().location().block_num(),
        minted_at,
    )?;

    // Filling the note creates the loan note for the RECIPIENT in the issue note's storage.
    // The loan note holds the stablecoin, whose policy encrypts what the RECIPIENT hashes to
    // the issuer, so the transaction provides the recipient. The creditor built it from the
    // serial number and the commitment it was told: it names no account.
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

    // the chain only commits to the creditor's state, so the creditor checks its own copy
    check(
        "creditor holds the bond",
        creditor.account().await?.vault().get(bond.id()),
        Some(bond),
    )?;
    check(
        "creditor paid the principal",
        balance(&creditor, stablecoin_id).await?,
        AssetAmount::ZERO,
    )?;

    // STEP 5: the payback is a private loan note paying the principal to the agreed RECIPIENT
    // --------------------------------------------------------------------------------------------

    let [loan_header] = non_fee_outputs(&filled.result)[..] else {
        bail!("filling the issue note must create exactly the loan note");
    };
    ensure!(
        loan_header.metadata().is_private()
            && loan_header.header().details_commitment() == funding.loan_details_commitment()?
            && loan_header.metadata().tag() == funding.loan_tag,
        "the loan note must be the private note for the agreed RECIPIENT"
    );

    // The borrower derives the loan note from the terms, finds it on-chain and consumes it,
    // opening the commitment to its own account.
    check(
        "the creditor's loan note is the one the borrower expects",
        expected_loan.id(),
        terms.expected_loan_note()?.id(),
    )?;
    let (loan_note, loan_block) = net
        .watch_for("borrower-finds-loan-note", &expected_loan, sent.block)
        .await?;
    check("loan note ID", loan_note.id(), loan_header.id())?;
    check("loan note block", loan_block, filled.block)?;
    ensure!(
        terms
            .loan_note(loan_header.metadata())?
            .details_commitment()
            == loan_note.details_commitment(),
        "the loan note differs from the terms"
    );

    let consumed = net
        .claim_opening(
            "borrower-consumes-loan-note",
            &mut borrower,
            std::slice::from_ref(&loan_note),
            vec![terms.loan_opening()],
        )
        .await?;
    net.verify_private_update(&borrower, consumed.block).await?;
    check(
        "borrower holds principal plus interest",
        balance(&borrower, stablecoin_id).await?,
        repayment_amount,
    )?;

    // STEP 6: the borrower repays the loan with a private repayment SWAP note
    // --------------------------------------------------------------------------------------------

    let expected_repayment = terms.repayment_note()?;
    let request = send_request(std::slice::from_ref(&expected_repayment), borrower.id, &[])?;
    let repaid = net
        .submit("borrower-sends-repayment-note", &mut borrower, request)
        .await?;
    net.verify_private_update(&borrower, repaid.block).await?;
    check(
        "borrower paid principal plus interest",
        balance(&borrower, stablecoin_id).await?,
        AssetAmount::ZERO,
    )?;

    // STEP 7: the creditor sees the repayment note on-chain and consumes it
    // --------------------------------------------------------------------------------------------

    // The creditor derived what the repayment note holds and asks for, and was not told who
    // repays. It recognizes the note by its contents and reads the sender from the chain.
    let (repayment_note, repayment_block) = net
        .watch_for_contents(
            "creditor-finds-repayment-note",
            &funding.repayment_note_from(creditor.id)?,
            filled.block,
        )
        .await?;
    check(
        "creditor found the borrower's repayment note",
        repayment_note.id(),
        super::sealed_by(&expected_repayment, &repaid.result)?.id(),
    )?;
    check("repayment note block", repayment_block, repaid.block)?;

    // Creating the BURN network note asks the faucet for its fee, so the faucet is a foreign
    // account of this transaction.
    let burn_note = funding.burn_note_by(creditor.id)?;
    let input = net.input(&mut creditor, &repayment_note).await?;
    let request = consume_request(
        vec![input],
        std::slice::from_ref(&repayment_note),
        creditor.id,
        &[nft_faucet_id],
        vec![burn_note.clone()],
    )?;
    let redeemed = net
        .submit("creditor-fills-repayment-note", &mut creditor, request)
        .await?;
    net.verify_private_update(&creditor, redeemed.block).await?;

    check(
        "creditor no longer holds the bond",
        creditor.account().await?.vault().get(bond.id()),
        None,
    )?;
    check(
        "creditor holds principal plus interest",
        balance(&creditor, stablecoin_id).await?,
        repayment_amount,
    )?;

    // STEP 8: the consumption created a public BURN note for the faucet carrying the bond
    // --------------------------------------------------------------------------------------------

    let [RawOutputNote::Full(created_burn)] = non_fee_outputs(&redeemed.result)[..] else {
        bail!("filling the repayment note must create exactly the full BURN note");
    };
    ensure!(
        created_burn == &burn_note,
        "the BURN note differs from the terms"
    );
    ensure!(
        burn_note.is_network_note(),
        "the BURN note must be a network note"
    );
    let published = net
        .rpc()
        .get_note_by_id(burn_note.id())
        .await
        .context("the BURN note is not on-chain")?;
    check(
        "BURN note is committed in the creditor's block",
        published.inclusion_proof().location().block_num(),
        redeemed.block,
    )?;

    // STEP 9: the network faucet consumes the BURN note
    // --------------------------------------------------------------------------------------------

    net.network_transaction(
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
    Ok(())
}
