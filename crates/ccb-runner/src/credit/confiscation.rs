//! `stablecoin_confiscation_and_remint`: the issuer blocks a holder, confiscates part of its
//! balance, re-mints it to a recovery account and unblocks the holder.
//!
//! Confiscating removes the amount from the token supply and re-minting adds it back, so the
//! net effect on the token supply is zero. The holder's balance is unchanged, but after it is
//! unblocked it can only spend the part that is not confiscated.

use anyhow::{Result, bail};
use drex_credit::{
    faucets::{
        ERR_ACCOUNT_IS_BLOCKED, ERR_TRANSFER_EXCEEDS_UNRESTRICTED_BALANCE, restricted_amounts,
        token_supply,
    },
    issuer::{blocklist_note, confiscate_note},
    tracker::{FUNGIBLE, Tracker},
};
use drex_participant::bootstrap::create_wallet;
use miden_protocol::{account::AccountType, asset::AssetAmount, note::NoteAssets};
use miden_standards::note::config::BlocklistConfig;

use super::{IssuerView, Net, Stablecoin, check, check_ledger, sealed_by, send_request};

const HOLDER_AMOUNT: u64 = 500;
const CONFISCATED_AMOUNT: u64 = 300;
const SPENDABLE_AMOUNT: u64 = HOLDER_AMOUNT - CONFISCATED_AMOUNT;

pub(super) async fn run(net: &mut Net) -> Result<()> {
    let holder_amount = AssetAmount::new(HOLDER_AMOUNT)?;
    let confiscated = AssetAmount::new(CONFISCATED_AMOUNT)?;

    // SETUP: the holder holds all stablecoins in circulation
    // --------------------------------------------------------------------------------------------

    // The holder and the recovery account are public, so their balances are read from the
    // chain. The issuer's wallet is private.
    let issuer = net.wallet("issuer", AccountType::Private).await?;
    let mut holder = net.wallet("holder", AccountType::Public).await?;
    let mut recovery = net.wallet("recovery", AccountType::Public).await?;
    // the account the holder pays never needs to exist
    let payee = create_wallet(rand::random(), AccountType::Private, None)?
        .account()
        .id();
    let fees = net.fund(&[issuer.id, holder.id, recovery.id]).await?;
    let [issuer_fees, holder_fees, recovery_fees] = fees.as_slice() else {
        bail!("the distributor must fund three wallets");
    };
    // the issuer's ledger starts before its faucet exists
    let first = net.tip().await?.as_u32();
    let mut stablecoin = Stablecoin::deploy(net, issuer, issuer_fees.clone()).await?;
    let mut ledger = Tracker::new(stablecoin.faucet_id, first);
    ledger.know(holder.id);
    ledger.know(recovery.id);
    let stablecoin_id = stablecoin.asset_id();
    let (issuer_id, faucet_id) = (stablecoin.issuer.id, stablecoin.faucet_id);

    let minted = stablecoin
        .mint(net, "mint-to-holder", holder.id, HOLDER_AMOUNT)
        .await?;
    net.claim(
        "holder-claims-fees-and-stablecoins",
        &mut holder,
        &[holder_fees.clone(), minted],
    )
    .await?;
    net.claim(
        "recovery-claims-fees",
        &mut recovery,
        std::slice::from_ref(recovery_fees),
    )
    .await?;
    let supply_before_confiscation = token_supply(&stablecoin.faucet(net).await?)?;
    check(
        "token supply before confiscation",
        supply_before_confiscation,
        holder_amount,
    )?;

    // STEP 1: the issuer blocks the holder, so its balance cannot change anymore
    // --------------------------------------------------------------------------------------------

    let block_note = blocklist_note(
        issuer_id,
        faucet_id,
        BlocklistConfig::BlockAccount { account: holder.id },
        rand::random(),
    )?;
    stablecoin
        .issuer_note(net, "block-note", &block_note)
        .await?;

    let note = stablecoin.payment(holder.id, payee, SPENDABLE_AMOUNT)?;
    let request = send_request(&[note], holder.id, &[])?;
    net.rejected(
        "blocked-holder-sends",
        &mut holder,
        request,
        ERR_ACCOUNT_IS_BLOCKED,
    )
    .await?;

    // STEP 2: the faucet consumes the confiscate note
    // --------------------------------------------------------------------------------------------

    let confiscate = confiscate_note(issuer_id, faucet_id, holder.id, confiscated, rand::random())?;
    stablecoin
        .issuer_note(net, "confiscate-note", &confiscate)
        .await?;

    let faucet = stablecoin.faucet(net).await?;
    check(
        "token supply after confiscation",
        token_supply(&faucet)?,
        (holder_amount - confiscated)?,
    )?;
    check(
        "holder's (frozen, confiscated) amounts",
        restricted_amounts(&faucet, holder.id)?,
        (AssetAmount::ZERO, confiscated),
    )?;

    // The issuer's ledger shows the holder's balance unchanged: the confiscated amount stays in
    // its vault and leaves the supply.
    let wallets = [("holder", &holder), ("recovery", &recovery)];
    let tip = net.tip().await?;
    check_ledger(net, &stablecoin, &mut ledger, tip, &wallets, 0).await?;

    // STEP 3: the faucet consumes the MINT note, re-minting the amount to the recovery account
    // --------------------------------------------------------------------------------------------

    let reminted = stablecoin
        .mint(net, "remint-note", recovery.id, CONFISCATED_AMOUNT)
        .await?;
    net.claim("recovery-claims-reminted", &mut recovery, &[reminted])
        .await?;
    check(
        "recovery account's balance on-chain",
        net.public_account(recovery.id)
            .await?
            .vault()
            .get_balance(stablecoin_id)?,
        confiscated,
    )?;
    let wallets = [("holder", &holder), ("recovery", &recovery)];
    let tip = net.tip().await?;
    check_ledger(net, &stablecoin, &mut ledger, tip, &wallets, 0).await?;
    // the confiscation and the re-mint cancel out
    check(
        "token supply after re-mint",
        token_supply(&stablecoin.faucet(net).await?)?,
        supply_before_confiscation,
    )?;

    // STEP 4: the issuer unblocks the holder, which can spend only what is not confiscated
    // --------------------------------------------------------------------------------------------

    let unblock_note = blocklist_note(
        issuer_id,
        faucet_id,
        BlocklistConfig::UnblockAccount { account: holder.id },
        rand::random(),
    )?;
    let unblocked_at = stablecoin
        .issuer_note(net, "unblock-note", &unblock_note)
        .await?;
    check(
        "holder's balance on-chain is unchanged",
        net.public_account(holder.id)
            .await?
            .vault()
            .get_balance(stablecoin_id)?,
        holder_amount,
    )?;

    let note = stablecoin.payment(holder.id, payee, SPENDABLE_AMOUNT + 1)?;
    let request = send_request(&[note], holder.id, &[])?;
    net.rejected(
        "holder-sends-confiscated-amount",
        &mut holder,
        request,
        ERR_TRANSFER_EXCEEDS_UNRESTRICTED_BALANCE,
    )
    .await?;

    let note = stablecoin.payment(holder.id, payee, SPENDABLE_AMOUNT)?;
    let request = send_request(std::slice::from_ref(&note), holder.id, &[])?;
    let sent = net
        .submit("holder-sends-spendable-amount", &mut holder, request)
        .await?;
    let sent_note = sealed_by(&note, &sent.result)?;

    // the issuer decrypts the private note in which the holder sent the spendable amount
    let mut issuer_view = IssuerView {
        key: &stablecoin.secret_key,
        next: unblocked_at,
    };
    let (block, on_chain, details) = issuer_view.single_new_note(net, sent.block).await?;
    check(
        "issuer decrypted the note in the holder's block",
        block,
        sent.block,
    )?;
    check(
        "issuer decrypted the holder's note",
        on_chain.id(),
        sent_note.id(),
    )?;
    check(
        "issuer read the amount the holder sent",
        details.assets().clone(),
        NoteAssets::new(vec![stablecoin.asset(SPENDABLE_AMOUNT)?.into()])?,
    )?;

    check(
        "holder's balance on-chain is the confiscated amount",
        net.public_account(holder.id)
            .await?
            .vault()
            .get_balance(stablecoin_id)?,
        confiscated,
    )?;
    // Nobody consumes the payee's note, so the amount stays in transit, to an account the
    // issuer cannot name: the payee never had a transaction.
    let wallets = [("holder", &holder), ("recovery", &recovery)];
    check_ledger(
        net,
        &stablecoin,
        &mut ledger,
        sent.block,
        &wallets,
        SPENDABLE_AMOUNT,
    )
    .await?;
    check(
        "issuer's ledger: the note in transit names no account the issuer knows",
        ledger.in_transit().first().map(|note| note.target),
        Some(None),
    )?;
    check(
        "issuer's ledger: minted in total",
        ledger.minted(FUNGIBLE),
        HOLDER_AMOUNT + CONFISCATED_AMOUNT,
    )?;
    Ok(())
}
