//! LIFT atomic issuance against the production note and account code.
mod support;

use std::collections::BTreeSet;

use anyhow::Result;
use drex_atomic_ccb::loan::{LoanTerms, ccb_asset, private_payment_recipient};
use drex_atomic_ccb::offer::{Offer, SignedOffer, decode_message};
use drex_borrower::{scd_signing_key, verify_offer};
use drex_ccb_runner::reserve::ReserveVerifier;
use miden_client::testing::mock::MockRpcApi;
use miden_protocol::note::{Note, NoteRecipient, NoteTag, NoteType};
use miden_protocol::{Word, utils::serde::Serializable};
use miden_standards::account::auth::AuthSingleSig;
use miden_standards::account::faucets::AssetStatus;
use miden_standards::note::{MintNote, MintNoteStorage, P2idNoteStorage, TxFeeNote};
use support::{
    EXPIRY, Market, PRINCIPAL, assert_rejected, brl, consume_private, include, is_published, prove,
    sealed,
};

#[tokio::test]
async fn funded_issuance_creates_both_private_notes_and_each_recipient_claims() -> Result<()> {
    let mut m = Market::new().await?;
    let loan = m.offer(m.fund.account.id())?;

    // The FIDC prepares its deposit using only the economic terms and its own opening.
    let reserve = m.deposit(&loan.reserve, loan.terms.principal).await?;
    assert_eq!(
        m.fund.account.vault().get(brl(1).id()),
        Some(brl(PRINCIPAL).into())
    );
    assert_eq!(m.status()?, AssetStatus::NotIssued);

    // One faucet transaction spends the reserve, mints the CCB and creates both notes.
    let agreed_payment = loan
        .terms
        .payment_receipt(m.debtor.account.id(), &loan.payout)?;
    let ccb = loan.terms.bond_receipt(&loan.fund_opening)?;
    let rpc = MockRpcApi::new(m.chain.clone());
    let checked = ReserveVerifier {
        contracts: &m.contracts,
        fund: m.fund.account.id(),
        terms: loan.terms,
        genesis: loan.offer.genesis,
    }
    .verify(&rpc, &reserve)
    .await?
    .as_u32();

    // Exchange only the two off-chain packets, then authorize the real reserve and payout.
    let signed: SignedOffer = decode_message(
        &loan
            .offer
            .sign(&m.scd.key, (&m.scd.account).into(), checked)?
            .to_bytes(),
    )?;
    let (scd_pin, height) = scd_signing_key(&rpc, &loan.offer, &signed).await?;
    let acceptance = signed.accept(&loan.offer, scd_pin, height, &m.debtor.key)?;
    let debtor = loan.offer.verify_acceptance(
        &m.debtor.key.public_key(),
        decode_message(&acceptance.to_bytes())?,
    )?;
    let scd = debtor.authorize_deposit(&m.scd.key, reserve.id(), &loan.payout);
    let approvals = [debtor, scd];
    let unsigned = m
        .settlement(&reserve, &loan.payout, approvals.clone())?
        .authenticator(None);
    assert_rejected(
        consume_private(&m.chain, unsigned, &reserve).await,
        "no authenticator is assigned",
    );
    let tx = m.settle(&reserve, &loan.payout, approvals).await?;
    assert_eq!(tx.account_id(), m.faucet);
    assert!(tx.expiration_block_num().as_u32() <= loan.terms.refund_height);
    // The BRL faucet's attachment is part of the payment's ID, so the SCD reads the sealed note
    // from its own transaction. The CCB faucet has no transfer policy and its note is as agreed.
    let payment = sealed(&agreed_payment, &tx)?;
    assert_ne!(payment.id(), agreed_payment.id());
    assert_eq!(payment.attachments().num_attachments(), 1);
    assert!(sealed(&ccb, &tx)? == ccb && !ccb.has_attachments());
    let mut expected = BTreeSet::from([payment.id(), ccb.id()]);
    for note in tx.output_notes().iter() {
        if note.metadata().note_type() == NoteType::Public
            && note.metadata().tag() == TxFeeNote::TAG
            && note
                .recipient()
                .is_some_and(|r| r.script().root() == TxFeeNote::script_root())
        {
            continue;
        }
        assert!(
            note.metadata().is_private() && expected.remove(&note.id()),
            "unexpected output {}",
            note.id()
        );
    }
    assert!(expected.is_empty(), "missing outputs {expected:?}");
    let faucet_update = tx.account_patch().clone();
    let settlement = prove(tx)?;
    assert!(!settlement.account_update().details().is_public());
    include(&mut m.chain, settlement.clone())?;
    m.faucet_account.apply_patch(&faucet_update)?;
    assert_eq!(m.status()?, AssetStatus::Issued);
    assert!(m.chain.is_note_consumed(&reserve.nullifier()));
    for note in [&payment, &ccb] {
        assert!(m.chain.is_note_committed(&note.id()));
        assert!(m.chain.get_public_note(&note.id()).is_none());
    }
    assert_eq!(m.debtor.account.vault().get(brl(1).id()), None);
    assert_eq!(m.fund.account.vault().get(m.bond.id()), None);

    // Resubmit exactly the same verified settlement. Block construction checks the
    // reserve's nullifier and rejects a second inclusion of the proof.
    assert_rejected(
        include(&mut m.chain, settlement),
        &format!(
            "note with nullifier {} is already spent",
            reserve.nullifier()
        ),
    );

    // The FIDC cannot claim the debtor's BRL, even if it obtains the private opening.
    assert_rejected(
        m.fund.claim(&m.chain, &payment).await,
        "not the target account",
    );
    let tx = m.debtor.claim(&m.chain, &payment).await?;
    m.debtor.commit(&mut m.chain, tx)?;
    assert!(m.chain.is_note_unspent(&ccb.nullifier()));
    let tx = m.fund.claim(&m.chain, &ccb).await?;
    m.fund.commit(&mut m.chain, tx)?;
    assert_eq!(
        m.debtor.account.vault().get(brl(1).id()),
        Some(brl(PRINCIPAL).into())
    );
    assert_eq!(m.fund.account.vault().get(m.bond.id()), Some(m.bond.into()));

    // A fresh deposit with both signatures still cannot mint the same CCB twice.
    let second = m.offer(m.fund.account.id())?;
    let fresh = m.deposit(&second.reserve, second.terms.principal).await?;
    assert_rejected(
        m.settle(&fresh, &second.payout, second.approvals(&m.scd, &fresh))
            .await,
        "asset commitment has already been issued",
    );
    assert!(m.chain.is_note_unspent(&fresh.nullifier()));

    Ok(())
}

#[tokio::test]
async fn missing_consent_wrong_payout_and_partial_funding_cannot_settle() -> Result<()> {
    let mut m = Market::new().await?;
    let loan = m.offer(m.fund.account.id())?;
    let funded = m.deposit(&loan.reserve, loan.terms.principal).await?;
    let [debtor, scd] = loan.approvals(&m.scd, &funded);
    for only in [&scd, &debtor] {
        assert_rejected(
            m.settle(&funded, &loan.payout, [only.clone(), only.clone()])
                .await,
            "wallet approval is missing",
        );
    }

    // Change one signed business field at a time. A valid signature on other terms
    // cannot authorize these outputs. The SCD also has to bind the correct debtor message.
    let account = m.debtor.account.id();
    let other_bond = ccb_asset(m.faucet, b"another CCB", Word::from([5u32; 4]));
    for (terms, receiver) in [
        (
            LoanTerms {
                principal: brl(PRINCIPAL + 1),
                ..loan.terms
            },
            account,
        ),
        (
            LoanTerms {
                bond: other_bond,
                ..loan.terms
            },
            account,
        ),
        (
            LoanTerms {
                refund_height: EXPIRY + 1,
                ..loan.terms
            },
            account,
        ),
        (
            Offer {
                installment: PRINCIPAL + 1,
                ..loan.offer
            }
            .loan_terms(),
            account,
        ),
        (loan.terms, m.fund.account.id()),
    ] {
        let other = terms.approve_as_debtor(receiver, &m.debtor.key);
        assert_rejected(
            m.settle(&funded, &loan.payout, [other, scd.clone()]).await,
            "wallet approval is missing",
        );
    }
    let other = loan
        .terms
        .approve_as_debtor(m.fund.account.id(), &m.debtor.key);
    let wrong_link = other.authorize_deposit(&m.scd.key, funded.id(), &loan.payout);
    assert_rejected(
        m.settle(&funded, &loan.payout, [debtor.clone(), wrong_link])
            .await,
        "wallet approval is missing",
    );

    // A replacement opening for the same debtor would leave their expected BRL note absent.
    let substituted = private_payment_recipient(account);
    assert_rejected(
        m.settle(&funded, &substituted, [debtor.clone(), scd.clone()])
            .await,
        "wallet approval is missing",
    );

    // Same reserve destination, different actual note ID. An SCD approval for the full
    // deposit cannot authorize this one. With its own approval the shortfall is detected
    // after the mint instruction, so the rollback covers both the NFT and the payment.
    let short = m.deposit(&loan.reserve, brl(PRINCIPAL - 1)).await?;
    assert_rejected(
        m.settle(&short, &loan.payout, [debtor, scd]).await,
        "wallet approval is missing",
    );
    assert_rejected(
        m.settle(&short, &loan.payout, loan.approvals(&m.scd, &short))
            .await,
        "funding amount differs from the agreement",
    );
    assert!(m.chain.is_note_unspent(&funded.nullifier()));
    assert!(m.chain.is_note_unspent(&short.nullifier()));
    assert_eq!(m.status()?, AssetStatus::NotIssued);
    assert!(!is_published(
        &m.chain,
        &loan
            .terms
            .payment_receipt(m.debtor.account.id(), &loan.payout)?
    ));
    let ccb = loan.terms.bond_receipt(&loan.fund_opening)?;
    assert!(!m.chain.is_note_committed(&ccb.id()) && !is_published(&m.chain, &ccb));

    // The agreed height separates settlement from refund. The FIDC recovers exactly
    // what its short note contains, using its ordinary wallet authorization.
    assert_rejected(
        m.fund.claim(&m.chain, &short).await,
        "funding is still reserved",
    );
    m.chain.prove_until_block(EXPIRY)?;
    assert_rejected(
        m.debtor.claim(&m.chain, &short).await,
        "unexpected CCB faucet",
    );
    assert_rejected(
        m.settle(&funded, &loan.payout, loan.approvals(&m.scd, &funded))
            .await,
        "funding has expired",
    );
    let refund = m.fund.claim(&m.chain, &short).await?;
    m.fund.commit(&mut m.chain, refund)?;
    assert!(m.chain.is_note_consumed(&short.nullifier()));
    assert_eq!(
        m.fund.account.vault().get(brl(1).id()),
        Some(brl(PRINCIPAL).into())
    );
    assert_eq!(m.status()?, AssetStatus::NotIssued);
    Ok(())
}

#[tokio::test]
async fn wrong_funding_account_and_non_p2id_payout_are_rejected() -> Result<()> {
    let mut m = Market::new().await?;
    let loan = m.offer(m.scd.account.id())?;
    assert_rejected(
        loan.terms
            .reserve_recipient(&m.contracts, m.fund.account.id(), &loan.fund_opening),
        "offer names a different FIDC",
    );
    let deposit = m.deposit(&loan.reserve, loan.terms.principal).await?;
    assert_rejected(
        m.settle(&deposit, &loan.payout, loan.approvals(&m.scd, &deposit))
            .await,
        "unexpected fund",
    );
    assert!(m.chain.is_note_unspent(&deposit.nullifier()));

    // The SCD attempts to authorize a BRL note with the right account and a different
    // spending script. The VM always constructs P2ID and refuses the mismatched approval.
    let loan = m.offer(m.fund.account.id())?;
    let payout = NoteRecipient::new(
        loan.payout.serial_num(),
        m.contracts.funding_script().clone(),
        loan.payout.storage().clone(),
    );
    assert_rejected(
        loan.terms.payment_receipt(m.debtor.account.id(), &payout),
        "the payment must use P2ID",
    );
    let deposit = m.deposit(&loan.reserve, loan.terms.principal).await?;
    let scd = loan
        .debtor_signature
        .authorize_deposit(&m.scd.key, deposit.id(), &payout);
    assert_rejected(
        m.settle(&deposit, &payout, [loan.debtor_signature, scd])
            .await,
        "wallet approval is missing",
    );
    assert!(m.chain.is_note_unspent(&deposit.nullifier()));
    assert_eq!(m.status()?, AssetStatus::NotIssued);
    Ok(())
}

#[tokio::test]
async fn bare_mint_without_brl_fails_the_issuer_policy() -> Result<()> {
    let m = Market::new().await?;
    let recipient =
        P2idNoteStorage::new(m.fund.account.id()).into_recipient(Word::from([5u32, 6, 7, 8]));
    let mint: Note = MintNote::builder()
        .sender(m.scd.account.id())
        .serial_number(Word::from([9u32, 10, 11, 12]))
        .mint_storage(MintNoteStorage::new_private_output(
            recipient.digest(),
            m.bond,
            NoteTag::new(0),
        ))
        .build()?
        .into();
    // Hand the standard MINT note directly to the faucet. Even with its owner named
    // as sender, the issuer's own mint policy requires the funding script to be active.
    let result = m
        .faucet_transaction()
        .unauthenticated_input_note(mint)
        .build()?
        .execute()
        .await
        .map_err(Into::into);
    assert_rejected(result, "CCB issuance requires the funding script");
    assert_eq!(m.status()?, AssetStatus::NotIssued);
    Ok(())
}

#[tokio::test]
async fn scd_verifies_only_a_confirmed_matching_live_reserve() -> Result<()> {
    let mut market = Market::new().await?;
    let fund = market.fund.account.id();
    let loan = market.offer(fund)?;
    let before_funding = MockRpcApi::new(market.chain.clone());
    let reserve = market.deposit(&loan.reserve, loan.terms.principal).await?;
    let funded = MockRpcApi::new(market.chain.clone());
    let short = market.deposit(&loan.reserve, brl(PRINCIPAL - 1)).await?;
    let verifier = ReserveVerifier {
        contracts: &market.contracts,
        fund,
        terms: loan.terms,
        genesis: market.chain.block_header(0).commitment(),
    };
    assert_rejected(
        verifier.verify(&before_funding, &reserve).await,
        "no confirmed inclusion",
    );
    assert_eq!(
        verifier.verify(&funded, &reserve).await?,
        funded.get_chain_tip_block_num()
    );
    let wrong_chain = ReserveVerifier {
        genesis: Word::default(),
        ..verifier
    };
    assert_rejected(
        wrong_chain.verify(&funded, &reserve).await,
        "unexpected reserve network",
    );
    let wrong_fund = ReserveVerifier {
        fund: market.scd.account.id(),
        ..verifier
    };
    assert_rejected(
        wrong_fund.verify(&funded, &reserve).await,
        "created by the agreed FIDC",
    );
    let another_issuer =
        miden_protocol::testing::account_id::ACCOUNT_ID_PUBLIC_NON_FUNGIBLE_FAUCET.try_into()?;
    for terms in [
        LoanTerms {
            refund_height: EXPIRY + 1,
            ..loan.terms
        },
        LoanTerms {
            principal: brl(PRINCIPAL + 1),
            ..loan.terms
        },
        LoanTerms {
            bond: ccb_asset(market.faucet, b"other CCB", Word::default()),
            ..loan.terms
        },
        LoanTerms {
            bond: miden_protocol::asset::NonFungibleAsset::from_parts(
                another_issuer,
                loan.terms.bond.to_value_word(),
            ),
            ..loan.terms
        },
    ] {
        assert_rejected(
            ReserveVerifier { terms, ..verifier }
                .verify(&funded, &reserve)
                .await,
            "script or loan terms differ",
        );
    }
    let short_chain = MockRpcApi::new(market.chain.clone());
    assert_rejected(
        verifier.verify(&short_chain, &short).await,
        "deposited asset or principal differs",
    );

    let tx = market
        .settle(
            &reserve,
            &loan.payout,
            loan.approvals(&market.scd, &reserve),
        )
        .await?;
    include(&mut market.chain, prove(tx)?)?;
    let used = MockRpcApi::new(market.chain.clone());
    assert_rejected(verifier.verify(&used, &reserve).await, "already spent");
    funded.mock_chain.write().prove_until_block(EXPIRY)?;
    assert_rejected(
        verifier.verify(&funded, &reserve).await,
        "reserve has expired",
    );
    Ok(())
}

#[tokio::test]
async fn borrower_checks_scd_terms_deadline_and_exact_acceptance() -> Result<()> {
    let market = Market::new().await?;
    let offer = market.offer(market.fund.account.id())?.offer;
    let scd = &market.scd.key;
    let borrower = &market.debtor.key;
    let pin = scd.public_key().to_commitment();
    let height = offer.accept_before - 1;
    let signed = offer.sign(scd, (&market.scd.account).into(), height)?;
    let acceptance = signed.accept(&offer, pin, height, borrower)?;
    for changed in [
        Offer {
            principal: brl(PRINCIPAL + 1),
            ..offer
        },
        Offer {
            installment: offer.installment + 1,
            ..offer
        },
        Offer {
            borrower: market.fund.account.id(),
            ..offer
        },
        Offer {
            nonce: Word::from([42u32; 4]),
            ..offer
        },
        Offer {
            maturity_unix: offer.maturity_unix + 1,
            ..offer
        },
    ] {
        // A valid SCD signature on unexpected terms and a modified packet each fail separately.
        assert_rejected(
            changed
                .sign(scd, (&market.scd.account).into(), height)?
                .accept(&offer, pin, height, borrower),
            "agreed terms",
        );
        let mut modified: SignedOffer = decode_message(&signed.to_bytes())?;
        modified.offer = changed;
        assert_rejected(
            modified.verify(&changed, pin, height),
            "invalid SCD offer signature",
        );
        assert_rejected(
            changed.verify_acceptance(&borrower.public_key(), acceptance.clone()),
            "did not accept this offer",
        );
    }
    let other_signer = offer.sign(&market.fund.key, (&market.scd.account).into(), height)?;
    assert_rejected(
        other_signer.accept(&offer, pin, height, borrower),
        "unexpected SCD signing key",
    );
    let mut forged_scd = market.scd.account.clone();
    forged_scd.storage_mut().set_item(
        AuthSingleSig::public_key_slot(),
        market.fund.key.public_key().to_commitment().into(),
    )?;
    let forged = offer.sign(&market.fund.key, (&forged_scd).into(), height)?;
    let rpc = MockRpcApi::new(market.chain.clone());
    assert_rejected(
        verify_offer(&rpc, &offer, &forged).await,
        "SCD account witness does not match the confirmed state",
    );
    assert_rejected(
        signed.accept(&offer, pin, offer.accept_before, borrower),
        "offer has expired",
    );
    let mut unknown_version = signed.to_bytes();
    unknown_version[b"LIFT/CCB/OFFER".len()] += 1;
    assert_rejected(
        decode_message::<SignedOffer>(&unknown_version),
        "unsupported LIFT offer format",
    );
    let mut extra = signed.to_bytes();
    extra.push(0);
    assert!(decode_message::<SignedOffer>(&extra).is_err());
    Ok(())
}
