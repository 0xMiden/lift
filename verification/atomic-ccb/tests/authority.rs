//! What the BRL issuer can read from the chain, and what nobody else can.
#[allow(dead_code)]
mod support;

use std::collections::BTreeMap;

use anyhow::Result;
use drex_atomic_ccb::authority::{Direction, Tracker};
use drex_atomic_ccb::cash::check_cash_note;
use drex_atomic_ccb::loan::{open_reserve, private_brl_note};
use miden_protocol::account::AccountId;
use miden_protocol::crypto::ecdh::ecgfp5::SecretKey;
use miden_protocol::note::{Note, NoteId};
use miden_protocol::transaction::{IesSealSeed, OutputNote, PrivateOutputNote};
use miden_protocol::utils::serde::{Deserializable, Serializable};
use miden_standards::account::faucets::FungibleFaucet;
use miden_standards::note::EncryptedAssetsAttachment;
use miden_testing::MockChain;
use support::{
    EXPIRY, FUND_BALANCE, Market, PRINCIPAL, assert_rejected, brl, brl_faucet, include, issuer_key,
    prove, sealed,
};

/// Every private note the chain has recorded. A block holds its header and attachments only.
fn private_notes(chain: &MockChain) -> Vec<PrivateOutputNote> {
    chain
        .proven_blocks()
        .iter()
        .flat_map(|block| block.body().output_notes())
        .filter_map(|(_, note)| match note {
            OutputNote::Private(note) => Some(note.clone()),
            OutputNote::Public(_) => None,
        })
        .collect()
}

/// An auditor holding only a decryption key reads the amount of each note it can open.
fn audit(chain: &MockChain, key: &SecretKey) -> Vec<(NoteId, AccountId, u64)> {
    private_notes(chain)
        .iter()
        .filter_map(|note| {
            let details = EncryptedAssetsAttachment::decrypt_and_verify_note(
                note.header(),
                note.attachments(),
                key,
            )?;
            // The decrypted details must reproduce the ID the chain committed to.
            assert_eq!(details.note_id(note.metadata()), note.id());
            let [asset] = details.assets().as_slice() else {
                panic!("a BRL note holds one asset");
            };
            let asset = asset.as_fungible().expect("BRL is fungible");
            assert_eq!(asset.faucet_id(), brl_faucet());
            Some((note.id(), note.metadata().sender(), asset.amount().as_u64()))
        })
        .collect()
}

fn track(tracker: &mut Tracker, chain: &MockChain) -> Result<()> {
    for block in chain.proven_blocks() {
        if block.header().block_num().as_u32() >= tracker.next_block() {
            tracker.apply(&issuer_key(), block.header().block_num(), block.body())?;
        }
    }
    Ok(())
}

/// The faucet's public supply, less what sits in its own vault, is what holders and notes hold.
fn circulating_supply(chain: &MockChain) -> Result<i128> {
    let faucet = chain.committed_account(brl_faucet())?;
    let supply = FungibleFaucet::try_from(faucet.storage())?
        .token_supply()
        .as_u64();
    let held = faucet.vault().get_balance(brl(1).id())?.as_u64();
    Ok(i128::from(supply) - i128::from(held))
}

#[tokio::test]
async fn issuer_key_reads_the_mint_reserve_and_payment_and_tracks_both_claims() -> Result<()> {
    let mut m = Market::new().await?;
    let (fund, debtor, issuer) = (m.fund.account.id(), m.debtor.account.id(), m.faucet);
    let loan = m.offer(fund)?;
    let reserve = m.deposit(&loan.reserve, loan.terms.principal).await?;
    let tx = m
        .settle(&reserve, &loan.payout, loan.approvals(&m.scd, &reserve))
        .await?;
    let payment = sealed(&loan.terms.payment_receipt(debtor, &loan.payout)?, &tx)?;
    let ccb = loan.terms.bond_receipt(&loan.fund_opening)?;
    include(&mut m.chain, prove(tx)?)?;
    for note in [&m.mint, &reserve, &payment] {
        check_cash_note(note, brl_faucet())?;
    }

    // (a) The issuer key opens exactly the three BRL notes, with their senders and amounts.
    // The IDs match the notes the parties hold, and so do the nullifiers the issuer derives.
    let key = issuer_key();
    assert_eq!(
        audit(&m.chain, &key),
        [
            (m.mint.id(), brl_faucet(), FUND_BALANCE),
            (reserve.id(), fund, PRINCIPAL),
            (payment.id(), issuer, PRINCIPAL),
        ]
    );
    let published = private_notes(&m.chain);
    for held in [&m.mint, &reserve, &payment] {
        let note = published
            .iter()
            .find(|note| note.id() == held.id())
            .unwrap();
        let details = EncryptedAssetsAttachment::decrypt_and_verify_note(
            note.header(),
            note.attachments(),
            &key,
        )
        .unwrap();
        assert_eq!(details.nullifier(note.metadata()), held.nullifier());
        assert_eq!(details.assets(), held.assets());
        // The issuer learns the opening of the spending rules but not the rules' inputs.
        assert_eq!(details.serial_num(), held.serial_num());
        assert_eq!(details.script_root(), held.script().root());
        assert_eq!(details.storage_commitment(), held.storage().commitment());
    }

    // (b) Any other key opens nothing.
    let stranger = SecretKey::from_bytes(&[8; 40]).unwrap();
    assert_eq!(audit(&m.chain, &stranger), []);

    // (c) The CCB note is the only other private note. It carries no attachment, so the BRL
    // issuer learns neither the instrument nor the terms.
    assert_eq!(published.len(), 4);
    let on_chain = published.iter().find(|note| note.id() == ccb.id()).unwrap();
    assert!(on_chain.attachments().is_empty() && !on_chain.metadata().has_attachments());
    assert!(
        EncryptedAssetsAttachment::decrypt_and_verify_note(
            on_chain.header(),
            on_chain.attachments(),
            &key
        )
        .is_none()
    );

    // (d) Before the claims the payment is still an open note. The CCB faucet passed the
    // principal on in the transaction that received it.
    let mut tracker = Tracker::new(brl_faucet(), 0);
    track(&mut tracker, &m.chain)?;
    let principal = i128::from(PRINCIPAL);
    let initial = i128::from(FUND_BALANCE);
    assert_eq!(tracker.net_flow(fund), initial - principal);
    assert_eq!(tracker.net_flow(issuer), 0);
    assert_eq!(tracker.net_flow(debtor), 0);
    assert_eq!(
        tracker
            .open_notes()
            .map(|note| (note.id, note.sender, note.amount))
            .collect::<Vec<_>>(),
        [(payment.id(), issuer, PRINCIPAL)]
    );
    assert_eq!(tracker.circulating(), circulating_supply(&m.chain)?);

    let tx = m.debtor.claim(&m.chain, &payment).await?;
    let claim = tx.id();
    m.debtor.commit(&mut m.chain, tx)?;
    let tx = m.fund.claim(&m.chain, &ccb).await?;
    m.fund.commit(&mut m.chain, tx)?;
    track(&mut tracker, &m.chain)?;
    assert_eq!(tracker.net_flow(fund), initial - principal);
    assert_eq!(tracker.net_flow(debtor), principal);
    assert_eq!(tracker.net_flow(issuer), 0);
    assert_eq!(tracker.net_flow(brl_faucet()), -initial);
    assert_eq!(tracker.open_notes().count(), 0);
    assert!(tracker.unread().is_empty());
    assert_eq!(tracker.circulating(), initial);
    assert_eq!(tracker.circulating(), circulating_supply(&m.chain)?);
    assert_eq!(
        tracker.balances().collect::<BTreeMap<_, _>>(),
        BTreeMap::from([
            (issuer, 0),
            (debtor, principal),
            (fund, initial - principal)
        ])
    );
    // The tracked balances are the wallets' real balances.
    for wallet in [&m.fund, &m.debtor] {
        assert_eq!(
            i128::from(wallet.account.vault().get_balance(brl(1).id())?.as_u64()),
            tracker.net_flow(wallet.account.id())
        );
    }

    use Direction::{Received, Sent};
    let log: Vec<_> = tracker
        .movements()
        .iter()
        .map(|m| (m.note, m.account, m.direction, m.amount))
        .collect();
    assert_eq!(
        log,
        [
            (m.mint.id(), brl_faucet(), Sent, FUND_BALANCE),
            (m.mint.id(), fund, Received, FUND_BALANCE),
            (reserve.id(), fund, Sent, PRINCIPAL),
            (payment.id(), issuer, Sent, PRINCIPAL),
            (reserve.id(), issuer, Received, PRINCIPAL),
            (payment.id(), debtor, Received, PRINCIPAL),
        ]
    );
    assert_eq!(tracker.movements().last().unwrap().transaction, Some(claim));

    // A restarted tracker continues from its saved state.
    assert_eq!(Tracker::read_from_bytes(&tracker.to_bytes())?, tracker);
    // A key that opens nothing sees no BRL at all.
    let mut blind = Tracker::new(brl_faucet(), 0);
    for block in m.chain.proven_blocks() {
        blind.apply(&stranger, block.header().block_num(), block.body())?;
    }
    assert_eq!(blind.movements(), []);
    assert_eq!(blind.circulating(), 0);
    Ok(())
}

#[tokio::test]
async fn issuer_sees_a_refunded_reserve_return_to_the_fund() -> Result<()> {
    let mut m = Market::new().await?;
    let fund = m.fund.account.id();
    let loan = m.offer(fund)?;
    let reserve = m.deposit(&loan.reserve, loan.terms.principal).await?;
    let mut tracker = Tracker::new(brl_faucet(), 0);
    track(&mut tracker, &m.chain)?;
    assert_eq!(tracker.net_flow(fund), i128::from(FUND_BALANCE - PRINCIPAL));
    assert_eq!(tracker.open_amount(), u128::from(PRINCIPAL));

    m.chain.prove_until_block(EXPIRY)?;
    let refund = m.fund.claim(&m.chain, &reserve).await?;
    m.fund.commit(&mut m.chain, refund)?;
    track(&mut tracker, &m.chain)?;
    assert_eq!(tracker.net_flow(fund), i128::from(FUND_BALANCE));
    assert_eq!(tracker.open_amount(), 0);
    assert_eq!(tracker.circulating(), circulating_supply(&m.chain)?);
    // Reading a block twice or out of order would count its notes twice.
    let latest = m.chain.latest_block();
    assert_rejected(
        tracker.apply(&issuer_key(), latest.header().block_num(), latest.body()),
        "expected block",
    );
    Ok(())
}

#[tokio::test]
async fn sealing_brl_needs_a_seed_and_fixes_the_note_id_only_at_execution() -> Result<()> {
    let m = Market::new().await?;
    let loan = m.offer(m.fund.account.id())?;
    let principal = loan.terms.principal;
    let prepared = open_reserve(
        private_brl_note(m.fund.account.id(), loan.reserve.digest(), principal)?,
        &loan.reserve,
    )?;
    let execute = async |seed: Option<[u8; 32]>| -> Result<Note> {
        let tx = m
            .funding(&loan.reserve, principal)?
            .ies_seal_seed(seed.map(IesSealSeed::new))
            .build()?
            .execute()
            .await?;
        // The faucet's policy reads state another transaction can change, so the funding
        // expires 20 blocks after its reference block.
        let reference = tx.tx_inputs().block_header().block_num().as_u32();
        assert_eq!(tx.expiration_block_num().as_u32(), reference + 20);
        sealed(&prepared, &tx)
    };
    assert_rejected(execute(None).await, "no IES seal seed");

    // Two executions of the same request produce different attachments, so the reserve's ID
    // cannot be computed before the transaction that creates it. Replaying the recorded seed
    // reproduces the note.
    let first = execute(Some([1; 32])).await?;
    let second = execute(Some([2; 32])).await?;
    assert_ne!(first.id(), prepared.id());
    assert_ne!(first.id(), second.id());
    assert_ne!(first.nullifier(), second.nullifier());
    assert_eq!(first.details_commitment(), second.details_commitment());
    assert_eq!(execute(Some([1; 32])).await?, first);
    Ok(())
}
