//! The stablecoin's issuer: it mints, blocks accounts, confiscates and re-mints through its
//! network faucet, and follows its stablecoin account by account.
//!
//! Reading the chain and decrypting are separate. Until it is asked to decrypt, the issuer only
//! counts the private notes of the blocks it reads, of which anyone sees the header and the
//! attachments. Once asked, it decrypts every block from the first one to the chain tip and
//! every new block as it arrives, and keeps a ledger: what each account holds and what is on
//! its way to it ([`Tracker`]). It learns nothing about a bond: its key opens only notes that
//! hold its stablecoin.

use anyhow::{Result, ensure};
use drex_credit::{
    faucets::{is_blocked, restricted_amounts, token_supply},
    issuer::{blocklist_note, confiscate_note, mint_note, supply_restriction_note},
    pool,
    tracker::{FUNGIBLE, Movement, NoteKind, Tracker},
};
use miden_protocol::{
    Word,
    account::{Account, AccountId},
    asset::AssetAmount,
    transaction::OutputNote,
};
use miden_standards::note::config::{BlocklistConfig, SupplyRestrictionConfig};

use super::{
    super::{Net, Stablecoin, send_request},
    codec::{from_hex, to_hex},
    messages::{Envelope, Message, Role},
    views::{
        AuthorityView, CustomerView, MintedView, MovementView, OtherAccountView, PoolAccountView,
        SyncView, TotalsView, TrackingView,
    },
    wallet::Done,
};

/// How many blocks the issuer reads between two looks at its desk, so that catching up on a
/// long chain does not hold up its steps.
pub(super) const BLOCKS_PER_READ: u32 = 1000;
/// How many movements the desk shows.
const SHOWN_MOVEMENTS: usize = 40;

/// A note that moved a token, for a desk.
pub(super) fn movement_view(movement: &Movement, faucet: AccountId) -> MovementView {
    let consumed = movement.consumed;
    MovementView {
        note: movement.note.to_hex(),
        kind: movement.kind.name(),
        amount: movement.amount(),
        minted: movement.sender == faucet,
        from: movement.sender.to_hex(),
        to: movement
            .target
            .filter(|_| movement.kind == NoteKind::P2id)
            .map(|target| target.to_hex()),
        private: movement.private,
        block: movement.created,
        consumed_block: consumed.map(|(block, _)| block),
        consumed_by: consumed.map(|(_, account)| account.to_hex()),
        burned: consumed.is_some_and(|(_, account)| account == faucet),
    }
}

pub(super) struct Authority {
    pub stablecoin: Stablecoin,
    /// The accounts the issuer knows the holders of.
    pub customers: Vec<(Role, AccountId)>,
    /// The lending pool: an account holder without a desk of its own role.
    pub pool: Option<AccountId>,
    first: u32,
    /// The first block the issuer has not looked at, while it does not decrypt.
    next: u32,
    /// The private notes in the blocks it looked at without decrypting.
    seen: u64,
    /// The issuer's ledger, once it was asked to decrypt.
    ledger: Option<Tracker>,
    minted: Vec<MintedView>,
    pending_remint: u64,
}

impl Authority {
    /// `first` is the first block the issuer reads, no later than its faucet's deployment.
    pub fn new(stablecoin: Stablecoin, first: u32) -> Self {
        Self {
            stablecoin,
            customers: Vec::new(),
            pool: None,
            first,
            next: first,
            seen: 0,
            ledger: None,
            minted: Vec::new(),
            pending_remint: 0,
        }
    }

    /// What the issuer has to keep across a restart: how far it read, its ledger if it
    /// decrypts, and what it minted and confiscated.
    pub fn save(&self) -> Result<serde_json::Value> {
        Ok(serde_json::json!({
            "next": self.next,
            "seen": self.seen,
            "ledger": self.ledger.as_ref().map(to_hex),
            "minted": self.minted,
            "pendingRemint": self.pending_remint,
        }))
    }

    pub fn restore(&mut self, mut saved: serde_json::Value) -> Result<()> {
        self.next = serde_json::from_value(saved["next"].take())?;
        self.seen = serde_json::from_value(saved["seen"].take())?;
        self.ledger = serde_json::from_value::<Option<String>>(saved["ledger"].take())?
            .map(|ledger| from_hex(&ledger))
            .transpose()?;
        if let Some(ledger) = &self.ledger {
            ensure!(
                ledger.faucet() == self.stablecoin.faucet_id,
                "the saved ledger is of another faucet"
            );
        }
        self.minted = serde_json::from_value(saved["minted"].take())?;
        self.pending_remint = serde_json::from_value(saved["pendingRemint"].take())?;
        Ok(())
    }

    /// Have the faucet mint `amount` into a public note for an account, and tell its holder.
    pub async fn mint(
        &mut self,
        net: &mut Net,
        to: (Role, AccountId),
        amount: u64,
    ) -> Result<(Done, Vec<Envelope>)> {
        let label = format!("mint-to-{}", to.0.name());
        let note = self.stablecoin.mint(net, &label, to.1, amount).await?;
        self.minted.push(MintedView {
            account: to.1.to_hex(),
            amount,
            note: note.id().to_hex(),
            block: net.tip().await?.as_u32(),
        });
        let done = Done::Confirmed(format!(
            "The faucet minted {amount} stablecoins into public note {} for {}, which has yet \
             to claim it.",
            note.id(),
            to.0.label()
        ));
        Ok((
            done,
            vec![Envelope {
                from: Role::Authority,
                to: to.0,
                message: Message::Payment { note },
            }],
        ))
    }

    /// Give the lending pool the stablecoins it lends: mint `amount` to the issuer's own
    /// wallet, receive it, and send it on in a public note with the pool as its network target.
    /// A minted note has no such target, so the network would never execute it against the
    /// pool. Every step is journalled under the first serial and safe to run again.
    pub async fn fund_pool(
        &mut self,
        net: &mut Net,
        pool: AccountId,
        amount: u64,
        [mint_serial, capital_serial, funding_serial]: [Word; 3],
        from: u32,
    ) -> Result<()> {
        let (issuer, faucet) = (self.stablecoin.issuer.id, self.stablecoin.faucet_id);
        let (mint, capital) = mint_note(
            issuer,
            faucet,
            issuer,
            AssetAmount::new(amount)?,
            mint_serial,
            capital_serial,
        )?;
        let funding = pool::funding_note(
            issuer,
            pool,
            self.stablecoin.asset(amount)?.into(),
            funding_serial,
        )?;
        let key = mint_serial;
        let actor = &mut self.stablecoin.issuer;
        let notes = std::slice::from_ref(&mint);
        let request = send_request(notes, issuer, &[faucet])?;
        net.loan_transaction("mint-pool-capital", key, actor, request, notes)
            .await?;
        net.network_transaction("faucet-mints-pool-capital", &mint, faucet, from.into())
            .await?;
        net.take_credit_note("receive-pool-capital", key, actor, &capital, &[])
            .await?;
        net.post_network_note("fund-pool", key, actor, &funding, pool)
            .await?;
        net.network_transaction("pool-receives-capital", &funding, pool, from.into())
            .await?;
        Ok(())
    }

    /// Put an account on the faucet's blocklist, or take it off.
    pub async fn set_blocked(
        &mut self,
        net: &mut Net,
        target: (&str, AccountId),
        blocked: bool,
    ) -> Result<Done> {
        let account = target.1;
        let (label, config) = if blocked {
            ("block-note", BlocklistConfig::BlockAccount { account })
        } else {
            ("unblock-note", BlocklistConfig::UnblockAccount { account })
        };
        let note = blocklist_note(
            self.stablecoin.issuer.id,
            self.stablecoin.faucet_id,
            config,
            rand::random(),
        )?;
        let block = self.stablecoin.issuer_note(net, label, &note).await?;
        Ok(Done::Confirmed(format!(
            "The faucet {} {} in block {block}.",
            if blocked { "blocked" } else { "unblocked" },
            target.0
        )))
    }

    /// Freeze or release part of the holder's balance through the issuer's network faucet.
    pub async fn set_frozen(
        &mut self,
        net: &mut Net,
        (name, account): (&str, AccountId),
        amount: u64,
        freeze: bool,
    ) -> Result<Done> {
        let amount = AssetAmount::new(amount)?;
        let (config, label, verb) = if freeze {
            (
                SupplyRestrictionConfig::Freeze { account, amount },
                "freeze-note",
                "froze",
            )
        } else {
            (
                SupplyRestrictionConfig::Unfreeze { account, amount },
                "unfreeze-note",
                "unfroze",
            )
        };
        let note = supply_restriction_note(
            self.stablecoin.issuer.id,
            self.stablecoin.faucet_id,
            config,
            rand::random(),
        )?;
        let block = self.stablecoin.issuer_note(net, label, &note).await?;
        Ok(Done::Confirmed(format!(
            "The faucet {verb} {amount} stablecoins for {name} in block {block}."
        )))
    }

    /// Confiscate `amount` of an account's stablecoins. They leave the token supply and stay
    /// in the account's vault, unspendable.
    pub async fn confiscate(
        &mut self,
        net: &mut Net,
        target: (&str, AccountId),
        amount: u64,
    ) -> Result<Done> {
        let note = confiscate_note(
            self.stablecoin.issuer.id,
            self.stablecoin.faucet_id,
            target.1,
            AssetAmount::new(amount)?,
            rand::random(),
        )?;
        let block = self
            .stablecoin
            .issuer_note(net, "confiscate-note", &note)
            .await?;
        self.pending_remint += amount;
        Ok(Done::Confirmed(format!(
            "The faucet confiscated {amount} of the stablecoins of {} in block {block}. They \
             left the token supply and stay in its vault, unspendable.",
            target.0
        )))
    }

    /// Mint a confiscated amount to the recovery account.
    pub async fn remint(
        &mut self,
        net: &mut Net,
        recovery: (Role, AccountId),
        amount: u64,
    ) -> Result<(Done, Vec<Envelope>)> {
        ensure!(
            amount <= self.pending_remint,
            "only {} is confiscated and not re-minted",
            self.pending_remint
        );
        let minted = self.mint(net, recovery, amount).await?;
        self.pending_remint -= amount;
        Ok(minted)
    }

    /// Start decrypting: every block from the first one the issuer read, and from then on
    /// every new block. The ledger fills as [`Self::observe`] reads.
    pub fn decrypt(&mut self) -> Done {
        let mut ledger = Tracker::new(self.stablecoin.faucet_id, self.first);
        for (_, account) in &self.customers {
            ledger.know(*account);
        }
        if let Some(pool) = self.pool {
            ledger.know(pool);
        }
        self.ledger = Some(ledger);
        Done::Confirmed(
            "The authority decrypts every private stablecoin note from the first block it read \
             to the chain tip, and from now on every new block. It accepts a decrypted note only \
             if the details recompute the note's ID."
                .into(),
        )
    }

    /// Stop decrypting and forget the ledger. The issuer keeps reading blocks and counts their
    /// private notes without opening them.
    pub fn stop_decrypting(&mut self) -> Done {
        if let Some(ledger) = self.ledger.take() {
            let (opened, unopened) = ledger.private_notes();
            self.next = ledger.next_block();
            self.seen = opened + unopened;
        }
        Done::Confirmed(
            "The authority stopped decrypting and discarded what it had read. Balances are \
             hidden from it again until it decrypts."
                .into(),
        )
    }

    /// Read the new blocks: into the ledger if the issuer decrypts, and otherwise only to count
    /// the private notes it could try its key on.
    pub async fn observe(&mut self, net: &Net, tip: u32) -> Result<SyncView> {
        let next = Self::scan_cursor(self.next, self.ledger.as_ref());
        let through = tip.min(next.saturating_add(BLOCKS_PER_READ - 1));
        match &mut self.ledger {
            Some(ledger) => {
                for number in next..=through {
                    let block = net.block(number.into()).await?;
                    ledger.read_block(number, block.body(), &self.stablecoin.secret_key)?;
                }
            }
            None => {
                for number in next..=through {
                    let block = net.block(number.into()).await?;
                    let private = block
                        .body()
                        .output_notes()
                        .filter(|(_, note)| matches!(note, OutputNote::Private(_)));
                    self.seen += private.count() as u64;
                    self.next = number + 1;
                }
            }
        }
        let next = Self::scan_cursor(self.next, self.ledger.as_ref());
        Ok(SyncView::scanned(self.first, next, tip))
    }

    pub(super) fn scan_cursor(next: u32, ledger: Option<&Tracker>) -> u32 {
        ledger.map_or(next, Tracker::next_block)
    }

    pub(super) fn tracking(
        first: u32,
        next: u32,
        tip: u32,
        seen: u64,
        ledger: Option<&Tracker>,
    ) -> TrackingView {
        let read_next = Self::scan_cursor(next, ledger);
        let (opened, not_ours) = ledger.map_or((0, 0), Tracker::private_notes);
        TrackingView {
            decrypting: ledger.is_some(),
            read_from: first,
            read_through: read_next.saturating_sub(1),
            caught_up: read_next > first && read_next > tip,
            private_notes: ledger.map_or(seen, |_| opened + not_ours),
            opened,
            not_ours,
        }
    }

    /// The issuer's view: the faucet's public storage, the public state of public accounts,
    /// and its ledger.
    pub async fn view(&self, net: &Net, tip: u32, faucet: &Account) -> Result<AuthorityView> {
        let supply = token_supply(faucet)?.as_u64();
        let ledger = self.ledger.as_ref();
        let mut customers = Vec::new();
        let mut confiscated_total = 0;
        for (role, account) in &self.customers {
            let (frozen, confiscated) = restricted_amounts(faucet, *account)?;
            confiscated_total += confiscated.as_u64();
            let public_balance = match account.is_public() {
                true => Some(
                    net.public_account(*account)
                        .await?
                        .vault()
                        .get_balance(self.stablecoin.asset_id())?
                        .as_u64(),
                ),
                false => None,
            };
            customers.push(CustomerView {
                role: *role,
                account: account.to_hex(),
                public_balance,
                blocked: is_blocked(faucet, *account)?,
                frozen: frozen.as_u64(),
                confiscated: confiscated.as_u64(),
                balance: ledger.map(|ledger| ledger.balance(*account, FUNGIBLE)),
                in_transit: ledger.map(|ledger| ledger.in_transit_to(*account, FUNGIBLE)),
            });
        }

        // The pool is a public account: its balance is on-chain, like the holder's.
        let mut pool = None;
        if let Some(account) = self.pool {
            let (frozen, confiscated) = restricted_amounts(faucet, account)?;
            confiscated_total += confiscated.as_u64();
            // before its deployment the pool has no public state and holds nothing
            let public_balance = match net.rpc().get_account_details(account).await? {
                Some(state) => Some(
                    state
                        .vault()
                        .get_balance(self.stablecoin.asset_id())?
                        .as_u64(),
                ),
                None => None,
            };
            pool = Some(PoolAccountView {
                account: account.to_hex(),
                public_balance,
                blocked: is_blocked(faucet, account)?,
                frozen: frozen.as_u64(),
                confiscated: confiscated.as_u64(),
                balance: ledger.map(|ledger| ledger.balance(account, FUNGIBLE)),
                in_transit: ledger.map(|ledger| ledger.in_transit_to(account, FUNGIBLE)),
            });
        }

        // accounts in the ledger that are no desk of the demo
        let mut others = Vec::new();
        let (mut totals, mut movements) = (None, Vec::new());
        if let Some(ledger) = ledger {
            let known = |account: AccountId| {
                self.pool == Some(account) || self.customers.iter().any(|(_, id)| *id == account)
            };
            let mut named = 0;
            for (account, _, balance) in ledger.balances().filter(|(id, ..)| !known(*id)) {
                let (frozen, confiscated) = restricted_amounts(faucet, account)?;
                confiscated_total += confiscated.as_u64();
                others.push(OtherAccountView {
                    account: account.to_hex(),
                    balance,
                    in_transit: ledger.in_transit_to(account, FUNGIBLE),
                    blocked: is_blocked(faucet, account)?,
                    frozen: frozen.as_u64(),
                    confiscated: confiscated.as_u64(),
                });
            }
            for customer in &customers {
                named += customer.in_transit.unwrap_or(0);
            }
            named += pool.as_ref().and_then(|pool| pool.in_transit).unwrap_or(0);
            named += others.iter().map(|other| other.in_transit).sum::<u64>();
            let (held, in_transit) = (ledger.held(FUNGIBLE), ledger.in_transit_amount(FUNGIBLE));
            totals = Some(TotalsView {
                held,
                in_transit,
                in_transit_unnamed: in_transit.saturating_sub(named),
                confiscated: confiscated_total,
                minted: ledger.minted(FUNGIBLE),
                burned: ledger.burned(FUNGIBLE),
                matches_supply: held + in_transit as i64 - confiscated_total as i64
                    == supply as i64,
            });
            // notes nobody consumed first, then the consumed ones, newest first
            let open = ledger.in_transit().into_iter().rev();
            let closed: Vec<_> = ledger.consumed().collect();
            movements = open
                .chain(closed.into_iter().rev())
                .take(SHOWN_MOVEMENTS)
                .map(|movement| movement_view(movement, self.stablecoin.faucet_id))
                .collect();
        }
        Ok(AuthorityView {
            account: self.stablecoin.issuer.id.to_hex(),
            faucet: self.stablecoin.faucet_id.to_hex(),
            supply,
            customers,
            pool,
            others,
            pending_remint: self.pending_remint,
            minted: self.minted.clone(),
            tracking: Self::tracking(self.first, self.next, tip, self.seen, ledger),
            totals,
            movements,
        })
    }
}
