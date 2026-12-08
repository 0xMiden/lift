//! `stablecoin_confiscation_and_remint`: the issuer freezes part of a holder's balance, blocks
//! the holder, confiscates part of its balance, re-mints it to a recovery account and unblocks
//! the holder.
//!
//! Confiscating removes the amount from the token supply and re-minting adds it back, so the
//! net effect on the token supply is zero. The holder's balance is unchanged, but after it is
//! unblocked it can only spend the part that is not confiscated.
//!
//! The sequence runs twice: on a public holder, whose balance anyone reads from the chain, and
//! on a private one, of which the chain holds only a commitment. The faucet records what it
//! froze and confiscated under the account's ID either way, and the holder's own transaction
//! checks it.

use anyhow::{Result, bail};
use drex_credit::{
    faucets::{
        ERR_ACCOUNT_IS_BLOCKED, ERR_TRANSFER_EXCEEDS_UNRESTRICTED_BALANCE, restricted_amounts,
        token_supply,
    },
    issuer::{blocklist_note, confiscate_note, supply_restriction_note},
    tracker::{FUNGIBLE, Tracker},
};
use drex_participant::bootstrap::create_wallet;
use miden_protocol::{
    account::{AccountId, AccountType},
    asset::AssetAmount,
    note::{Note, NoteAssets},
};
use miden_standards::note::config::{BlocklistConfig, SupplyRestrictionConfig};

use super::{IssuerView, Net, Stablecoin, balance, check, check_ledger, sealed_by, send_request};
use crate::ledger::Actor;

const HOLDER_AMOUNT: u64 = 500;
const FROZEN_AMOUNT: u64 = 100;
const CONFISCATED_AMOUNT: u64 = 300;
const SPENDABLE_AMOUNT: u64 = HOLDER_AMOUNT - CONFISCATED_AMOUNT;

pub(super) async fn run(net: &mut Net) -> Result<()> {
    // SETUP
    // --------------------------------------------------------------------------------------------

    // The first holder and the recovery account are public, so their balances are read from the
    // chain. The second holder and the issuer's wallet are private.
    let issuer = net.wallet("issuer", AccountType::Private).await?;
    let mut holder = net.wallet("holder", AccountType::Public).await?;
    let mut private_holder = net.wallet("private-holder", AccountType::Private).await?;
    let mut recovery = net.wallet("recovery", AccountType::Public).await?;
    // the account the holders pay never needs to exist
    let payee = create_wallet(rand::random(), AccountType::Private, None)?
        .account()
        .id();
    let fees = net
        .fund(&[issuer.id, holder.id, private_holder.id, recovery.id])
        .await?;
    let [issuer_fees, holder_fees, private_holder_fees, recovery_fees] = fees.as_slice() else {
        bail!("the distributor must fund four wallets");
    };
    // the issuer's ledger starts before its faucet exists
    let first = net.tip().await?.as_u32();
    let mut stablecoin = Stablecoin::deploy(net, issuer, issuer_fees.clone()).await?;
    let mut ledger = Tracker::new(stablecoin.faucet_id, first);
    for id in [holder.id, private_holder.id, recovery.id] {
        ledger.know(id);
    }
    net.claim(
        "recovery-claims-fees",
        &mut recovery,
        std::slice::from_ref(recovery_fees),
    )
    .await?;

    let mut scenario = Controls {
        net,
        stablecoin: &mut stablecoin,
        ledger: &mut ledger,
        payee,
        in_transit: 0,
    };
    scenario
        .run("", &mut holder, &private_holder, &mut recovery, holder_fees)
        .await?;
    scenario
        .run(
            "private-",
            &mut private_holder,
            &holder,
            &mut recovery,
            private_holder_fees,
        )
        .await?;

    let in_transit = ledger.in_transit();
    check(
        "issuer's ledger: one note in transit per holder",
        in_transit.len(),
        2,
    )?;
    check(
        "issuer's ledger: the notes in transit name no account the issuer knows",
        in_transit.iter().all(|note| note.target.is_none()),
        true,
    )?;
    check(
        "issuer's ledger: minted in total",
        ledger.minted(FUNGIBLE),
        2 * (HOLDER_AMOUNT + CONFISCATED_AMOUNT),
    )?;
    Ok(())
}

/// The issuer's controls on one holder after another, against one faucet and one ledger.
struct Controls<'a> {
    net: &'a mut Net,
    stablecoin: &'a mut Stablecoin,
    ledger: &'a mut Tracker,
    payee: AccountId,
    /// What earlier holders sent to the payee, which nobody consumes.
    in_transit: u64,
}

impl Controls<'_> {
    /// The holder's balance: a public account's from the chain, a private one's from its
    /// owner's store, which is the only place that has it.
    async fn balance(&self, holder: &Actor) -> Result<AssetAmount> {
        let asset = self.stablecoin.asset_id();
        Ok(match holder.id.is_public() {
            true => self
                .net
                .public_account(holder.id)
                .await?
                .vault()
                .get_balance(asset)?,
            false => balance(holder, asset).await?,
        })
    }

    /// The issuer's ledger against every wallet and the supply, at the chain's tip.
    async fn check_ledger(
        &mut self,
        holder: &Actor,
        other_holder: &Actor,
        recovery: &Actor,
    ) -> Result<()> {
        let wallets = [
            ("holder", holder),
            ("other holder", other_holder),
            ("recovery", recovery),
        ];
        let tip = self.net.tip().await?;
        check_ledger(
            self.net,
            self.stablecoin,
            self.ledger,
            tip,
            &wallets,
            self.in_transit,
        )
        .await
    }

    /// A payment the holder's own transaction must refuse.
    async fn rejected(
        &mut self,
        label: &str,
        holder: &mut Actor,
        amount: u64,
        reason: &str,
    ) -> Result<()> {
        let note = self.stablecoin.payment(holder.id, self.payee, amount)?;
        let request = send_request(&[note], holder.id, &[])?;
        self.net.rejected(label, holder, request, reason).await
    }

    async fn issuer_note(&mut self, label: &str, note: &Note) -> Result<()> {
        self.stablecoin.issuer_note(self.net, label, note).await?;
        Ok(())
    }

    /// `prefix` distinguishes the steps of this holder in the journal. `other_holder` is the
    /// holder of the other run, which the ledger check covers too.
    async fn run(
        &mut self,
        prefix: &str,
        holder: &mut Actor,
        other_holder: &Actor,
        recovery: &mut Actor,
        holder_fees: &Note,
    ) -> Result<()> {
        let holder_amount = AssetAmount::new(HOLDER_AMOUNT)?;
        let frozen = AssetAmount::new(FROZEN_AMOUNT)?;
        let confiscated = AssetAmount::new(CONFISCATED_AMOUNT)?;
        let label = |step: &str| format!("{prefix}{step}");
        let (issuer_id, faucet_id) = (self.stablecoin.issuer.id, self.stablecoin.faucet_id);
        let stablecoin_id = self.stablecoin.asset_id();
        let recovery_before = self
            .net
            .public_account(recovery.id)
            .await?
            .vault()
            .get_balance(stablecoin_id)?;

        let minted = self
            .stablecoin
            .mint(self.net, &label("mint-to-holder"), holder.id, HOLDER_AMOUNT)
            .await?;
        let claimed = self
            .net
            .claim(
                &label("holder-claims-fees-and-stablecoins"),
                holder,
                &[holder_fees.clone(), minted],
            )
            .await?;
        if !holder.id.is_public() {
            self.net
                .verify_private_update(holder, claimed.block)
                .await?;
            check(
                "the chain holds only a commitment to the private holder",
                self.net
                    .rpc()
                    .get_account_details(holder.id)
                    .await?
                    .is_none(),
                true,
            )?;
        }
        check(
            "holder's balance",
            self.balance(holder).await?,
            holder_amount,
        )?;
        let supply_before_confiscation = token_supply(&self.stablecoin.faucet(self.net).await?)?;
        // the issuer's ledger has the holder's balance, which for a private holder only the
        // holder's own store has
        self.check_ledger(holder, other_holder, recovery).await?;

        // STEP 1: the issuer freezes part of the balance, which the holder cannot send
        // ----------------------------------------------------------------------------------------

        let freeze = supply_restriction_note(
            issuer_id,
            faucet_id,
            SupplyRestrictionConfig::Freeze {
                account: holder.id,
                amount: frozen,
            },
            rand::random(),
        )?;
        self.issuer_note(&label("freeze-note"), &freeze).await?;
        check(
            "holder's (frozen, confiscated) amounts",
            restricted_amounts(&self.stablecoin.faucet(self.net).await?, holder.id)?,
            (frozen, AssetAmount::ZERO),
        )?;
        self.rejected(
            &label("holder-sends-frozen-amount"),
            holder,
            HOLDER_AMOUNT - FROZEN_AMOUNT + 1,
            ERR_TRANSFER_EXCEEDS_UNRESTRICTED_BALANCE,
        )
        .await?;
        self.check_ledger(holder, other_holder, recovery).await?;
        let unfreeze = supply_restriction_note(
            issuer_id,
            faucet_id,
            SupplyRestrictionConfig::Unfreeze {
                account: holder.id,
                amount: frozen,
            },
            rand::random(),
        )?;
        self.issuer_note(&label("unfreeze-note"), &unfreeze).await?;
        check(
            "holder's (frozen, confiscated) amounts",
            restricted_amounts(&self.stablecoin.faucet(self.net).await?, holder.id)?,
            (AssetAmount::ZERO, AssetAmount::ZERO),
        )?;

        // STEP 2: the issuer blocks the holder, so its balance cannot change anymore
        // ----------------------------------------------------------------------------------------

        let block_note = blocklist_note(
            issuer_id,
            faucet_id,
            BlocklistConfig::BlockAccount { account: holder.id },
            rand::random(),
        )?;
        self.issuer_note(&label("block-note"), &block_note).await?;
        self.rejected(
            &label("blocked-holder-sends"),
            holder,
            SPENDABLE_AMOUNT,
            ERR_ACCOUNT_IS_BLOCKED,
        )
        .await?;

        // STEP 3: the faucet consumes the confiscate note
        // ----------------------------------------------------------------------------------------

        let confiscate =
            confiscate_note(issuer_id, faucet_id, holder.id, confiscated, rand::random())?;
        self.issuer_note(&label("confiscate-note"), &confiscate)
            .await?;

        let faucet = self.stablecoin.faucet(self.net).await?;
        check(
            "token supply after confiscation",
            token_supply(&faucet)?,
            (supply_before_confiscation - confiscated)?,
        )?;
        check(
            "holder's (frozen, confiscated) amounts",
            restricted_amounts(&faucet, holder.id)?,
            (AssetAmount::ZERO, confiscated),
        )?;

        // The issuer's ledger shows the holder's balance unchanged: the confiscated amount
        // stays in its vault and leaves the supply.
        self.check_ledger(holder, other_holder, recovery).await?;

        // STEP 4: the faucet consumes the MINT note, re-minting the amount to the recovery
        // account
        // ----------------------------------------------------------------------------------------

        let reminted = self
            .stablecoin
            .mint(
                self.net,
                &label("remint-note"),
                recovery.id,
                CONFISCATED_AMOUNT,
            )
            .await?;
        self.net
            .claim(&label("recovery-claims-reminted"), recovery, &[reminted])
            .await?;
        check(
            "recovery account's balance on-chain",
            self.net
                .public_account(recovery.id)
                .await?
                .vault()
                .get_balance(stablecoin_id)?,
            (recovery_before + confiscated)?,
        )?;
        self.check_ledger(holder, other_holder, recovery).await?;
        // the confiscation and the re-mint cancel out
        check(
            "token supply after re-mint",
            token_supply(&self.stablecoin.faucet(self.net).await?)?,
            supply_before_confiscation,
        )?;

        // STEP 5: the issuer unblocks the holder, which can spend only what is not confiscated
        // ----------------------------------------------------------------------------------------

        let unblock_note = blocklist_note(
            issuer_id,
            faucet_id,
            BlocklistConfig::UnblockAccount { account: holder.id },
            rand::random(),
        )?;
        let unblocked_at = self
            .stablecoin
            .issuer_note(self.net, &label("unblock-note"), &unblock_note)
            .await?;
        check(
            "holder's balance is unchanged",
            self.balance(holder).await?,
            holder_amount,
        )?;

        self.rejected(
            &label("holder-sends-confiscated-amount"),
            holder,
            SPENDABLE_AMOUNT + 1,
            ERR_TRANSFER_EXCEEDS_UNRESTRICTED_BALANCE,
        )
        .await?;

        let note = self
            .stablecoin
            .payment(holder.id, self.payee, SPENDABLE_AMOUNT)?;
        let request = send_request(std::slice::from_ref(&note), holder.id, &[])?;
        let sent = self
            .net
            .submit(&label("holder-sends-spendable-amount"), holder, request)
            .await?;
        let sent_note = sealed_by(&note, &sent.result)?;
        if !holder.id.is_public() {
            self.net.verify_private_update(holder, sent.block).await?;
        }

        // the issuer decrypts the private note in which the holder sent the spendable amount
        let mut issuer_view = IssuerView {
            key: &self.stablecoin.secret_key,
            next: unblocked_at,
        };
        let (block, on_chain, details) = issuer_view.single_new_note(self.net, sent.block).await?;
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
            NoteAssets::new(vec![self.stablecoin.asset(SPENDABLE_AMOUNT)?.into()])?,
        )?;

        check(
            "holder's balance is the confiscated amount",
            self.balance(holder).await?,
            confiscated,
        )?;
        // Nobody consumes the payee's note, so the amount stays in transit, to an account the
        // issuer cannot name: the payee never had a transaction.
        self.in_transit += SPENDABLE_AMOUNT;
        self.check_ledger(holder, other_holder, recovery).await?;
        // what is left is exactly the confiscated amount, and none of it moves
        self.rejected(
            &label("holder-sends-what-is-left"),
            holder,
            1,
            ERR_TRANSFER_EXCEEDS_UNRESTRICTED_BALANCE,
        )
        .await
    }
}
