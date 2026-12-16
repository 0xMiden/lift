//! The fund verifies a blinded offer, reserves principal, claims its bond and collects or sells it.
use super::{
    super::{Net, block_seconds, is_rejection},
    Action, Request,
    bonds::Position,
    codec::{wire, wire_opt},
    messages::{Envelope, Message, Role},
    originator::bond_terms_view,
    views::{LoanView, PartyView, PoolDealView, PoolView, SaleView},
    wallet::{Done, Wallet},
};
use anyhow::{Context, Result, bail, ensure};
use drex_credit::{
    bond::{self, BondState},
    faucets::{ERR_ACCOUNT_IS_BLOCKED, ERR_TRANSFER_EXCEEDS_UNRESTRICTED_BALANCE},
    issuance::{Offer, burn_note, repayment_target},
    pool::{self, Deal, PoolTerms},
    sale::BondSale,
};
use miden_protocol::{
    Word,
    account::{Account, AccountId},
    asset::{Asset, AssetAmount, AssetId, NonFungibleAsset},
    note::{Note, NoteDetails, NoteId},
};
use serde::{Deserialize, Serialize};

pub(super) const ALREADY_LISTED: &str = "This CCB has already been offered for sale.";

#[derive(Deserialize, Serialize)]
struct Sale {
    #[serde(with = "wire")]
    terms: BondSale,
    #[serde(with = "wire_opt")]
    note: Option<Note>,
    cursor: u32,
    filled: bool,
}
#[derive(Deserialize, Serialize)]
struct Repayment {
    #[serde(with = "wire")]
    sender: AccountId,
    #[serde(with = "wire")]
    id: Word,
    #[serde(with = "wire")]
    details: NoteDetails,
    #[serde(with = "wire")]
    burn_serial: Word,
}
/// How many blocks the network has to execute a note for the pool before it returns to the
/// fund. Short, so that a desk recovers from a refusal within minutes, and long enough for the
/// fund's proof, a block and the network's own proof.
pub(super) const POOL_PATIENCE: u32 = 15;

/// The two notes a fund posts for the lending pool: the pledge of its bond for a loan, and the
/// payment for a bond, which redeems its own pledge or buys what the other fund pledged.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub(super) enum Side {
    Pledge,
    Payment,
}

impl Side {
    pub fn for_send(action: Action) -> Self {
        match action {
            Action::PledgeBond => Self::Pledge,
            Action::RedeemBond | Action::BuyFromPool => Self::Payment,
            _ => unreachable!("only a pledge or payment goes to the lending pool"),
        }
    }
}

/// Keep the journal and the replay on the same round, even when another step becomes due.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub(super) enum PoolOperation {
    Send { round: u32 },
    Collect(PoolStep),
}

impl PoolOperation {
    pub fn label(self, action: Action) -> String {
        match self {
            Self::Send { round } => format!("{}-{round}", action.name()),
            Self::Collect(step) => step.label(),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub(super) struct PoolStep {
    side: Side,
    receive: bool,
    round: u32,
}

impl PoolStep {
    fn label(self) -> String {
        let [_, label, _] = step_words(self.side, self.receive);
        format!("{label}-{}", self.round)
    }
}

/// A note this fund posted for the pool. The note derives from the loan's serial, `round`,
/// `amount` and `until`, so a restart derives the same one.
#[derive(Clone, Deserialize, Serialize)]
struct Sent {
    /// Keep a previous round's receipts derivable after a CCB is replaced.
    #[serde(default, with = "wire_opt")]
    collateral: Option<Word>,
    /// Numbers the notes of one loan, so that each has its own journal entries.
    round: u32,
    /// The loan asked for, or the amount paid.
    amount: u64,
    /// The block from which the fund can take back a note the network has not executed.
    until: u32,
    #[serde(with = "wire")]
    note: Note,
    posted: u32,
    /// The pool executed the note: it lent, or it released the bond.
    executed: bool,
    /// The fund received what the pool sent in return.
    received: bool,
    /// Why the network has not executed the note, as it reported it.
    refusal: Option<String>,
    /// Nothing of it is left to do. A pledge stays open while the pool holds the bond.
    closed: bool,
    /// A payment that redeems this fund's own pledge. Otherwise it buys the other fund's.
    redeems: bool,
}

/// What a fund does on a loan without a decision of its own: receive what the pool sent for
/// its note of `side`, or take back a note the pool did not accept in time. Returns the step's
/// name for a desk, its journal label and what to tell the desk afterwards.
fn step_words(side: Side, receive: bool) -> [&'static str; 3] {
    match (side, receive) {
        (Side::Pledge, true) => [
            "loan",
            "claim-pool-loan",
            "The loan from the lending pool arrived.",
        ],
        (Side::Pledge, false) => [
            "pledge",
            "reclaim-pledge",
            "The lending pool did not lend. The bond is back with the fund.",
        ],
        (Side::Payment, true) => [
            "bond",
            "take-pool-bond",
            "The bond arrived from the lending pool.",
        ],
        (Side::Payment, false) => [
            "payment",
            "reclaim-pool-payment",
            "The lending pool did not accept the payment. It is back with the fund.",
        ],
    }
}

/// The errors of the pool and of the stablecoin a desk words, each with a code and the reason.
const REFUSALS: [(&[&str], &str, &str); 9] = [
    (
        &[pool::ERR_LOAN_ABOVE_MAX],
        "above-cap",
        "The lending pool lends less than this against one CCB.",
    ),
    (
        &[pool::ERR_ONLY_DEPOSITOR_BEFORE_DEADLINE],
        "before-deadline",
        "Until the deadline only the fund that pledged the CCB can take it back.",
    ),
    (
        &[pool::ERR_REDEMPTION_UNDERPAID],
        "underpaid",
        "The payment is less than the loan and the fee.",
    ),
    (
        &[pool::ERR_NO_DEAL],
        "no-deal",
        "The lending pool no longer holds this CCB.",
    ),
    (
        &[pool::ERR_BOND_ALREADY_PLEDGED],
        "already-pledged",
        "The lending pool already holds this CCB.",
    ),
    (
        &[pool::ERR_COLLATERAL_FAUCET, pool::ERR_FUNGIBLE_COLLATERAL],
        "not-accepted-collateral",
        "The lending pool takes only CCBs of this originator.",
    ),
    (
        &[pool::ERR_LOAN_CURRENCY],
        "other-currency",
        "The lending pool lends in another currency.",
    ),
    (
        &[ERR_ACCOUNT_IS_BLOCKED],
        "account-blocked",
        "The stablecoin issuer has blocked an account of this exchange, so the lending pool \
         cannot settle it.",
    ),
    (
        &[ERR_TRANSFER_EXCEEDS_UNRESTRICTED_BALANCE],
        "insufficient-available",
        "The lending pool has too little available to lend: part of what it holds is frozen or \
         confiscated.",
    ),
];
const OTHER_REFUSAL: (&str, &str) = (
    "other",
    "The lending pool could not settle this, for example because it holds too little to lend.",
);

/// Why the pool has not accepted a note: a code for a desk to word, and the reason in words.
/// The network reports an assertion by its message or only by its code.
fn pool_refusal(error: &str) -> (&'static str, &'static str) {
    let error = anyhow::anyhow!("{error}");
    REFUSALS
        .iter()
        .find(|(errors, ..)| errors.iter().any(|expected| is_rejection(&error, expected)))
        .map_or(OTHER_REFUSAL, |(_, code, reason)| (code, reason))
}

#[derive(Deserialize, Serialize)]
struct Loan {
    #[serde(with = "wire")]
    terms: Offer,
    #[serde(with = "wire")]
    serial: Word,
    #[serde(with = "wire_opt")]
    escrow: Option<Note>,
    first: u32,
    cancelled: bool,
    reclaimed: bool,
    claimable: bool,
    issued: bool,
    holds: bool,
    #[serde(default)]
    position: Position,
    #[serde(default, with = "wire_opt")]
    replacement: Option<Note>,
    /// Check for proceeds from a sale that settled while this desk was offline.
    #[serde(default)]
    prior_sales: Vec<Sale>,
    #[serde(default)]
    collection_reserved: bool,
    repayment: Option<Repayment>,
    redeemed: bool,
    burned: bool,
    /// Each token has one listing shared by the seller and buyer. Only a confirmed
    /// replacement frees this slot, even if the buyer has already filled the swap.
    sale: Option<Sale>,
    /// This fund's open or last pledge of the bond to the lending pool, and its payment to the
    /// pool for the bond. Kept apart from `sale`: a bond bought in a sale can be pledged.
    #[serde(default)]
    pledge: Option<Sent>,
    #[serde(default)]
    payment: Option<Sent>,
    /// How many notes this fund posted to the pool for the loan.
    #[serde(default)]
    rounds: u32,
    /// The other fund told this one that it pledged the bond.
    #[serde(default)]
    noticed: bool,
    /// The fund did not redeem its pledge, and somebody bought the bond from the pool.
    #[serde(default)]
    forfeited: bool,
    /// A freeze this desk saw on the bond while the pool held it under a deal.
    #[serde(default)]
    hold: Option<Hold>,
    /// The deal under which the pool holds the bond now, from the pool's public state.
    #[serde(skip)]
    deal: Option<Deal>,
}

/// SCD can freeze a pledged bond. While it is frozen the pool cannot release it, so the fund
/// that pledged it cannot redeem. If the freeze is still on when the deal's deadline passes,
/// the desks give that fund the pool's term again from the block they see the freeze lifted,
/// and offer the purchase to the other fund only after it. The pool itself keeps its deadline:
/// this is a rule of the desks, from what each of them saw.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
struct Hold {
    /// The deadline of the deal this is about. Another deal starts afresh.
    deadline: u32,
    /// Whether the bond was frozen when this desk last looked before the deadline.
    frozen: bool,
    /// The first block from which the other fund may buy, once the freeze was seen lifted.
    until: Option<u32>,
}

impl Hold {
    /// Follow the bond of `deal` at `tip`. `term` is what the pool gives a fund to redeem.
    fn observe(
        hold: Option<Self>,
        deal: Option<Deal>,
        frozen: bool,
        tip: u32,
        term: u32,
    ) -> Option<Self> {
        let deal = deal?;
        let mut hold = hold
            .filter(|hold| hold.deadline == deal.deadline)
            .unwrap_or(Self {
                deadline: deal.deadline,
                ..Self::default()
            });
        if tip < deal.deadline {
            hold.frozen = frozen;
        } else if hold.frozen && hold.until.is_none() && !frozen {
            hold.until = Some(tip.saturating_add(term));
        }
        Some(hold)
    }

    /// From which block the deal's bond goes to whoever pays, as the desks apply it. `None`
    /// while a freeze that outlasted the deadline is still on.
    fn open_from(hold: Option<Self>, deal: Deal) -> Option<u32> {
        match hold.filter(|hold| hold.deadline == deal.deadline && hold.frozen) {
            Some(hold) => hold.until,
            None => Some(deal.deadline),
        }
    }

    /// Whether the fund that pledged no longer redeems and the other fund may buy.
    fn passed(hold: Option<Self>, deal: Deal, tip: u32) -> bool {
        Self::open_from(hold, deal).is_some_and(|at| tip >= at)
    }
}

impl Loan {
    fn new(terms: Offer, serial: Word, first: u32) -> Self {
        Self {
            terms,
            serial,
            first,
            escrow: None,
            cancelled: false,
            reclaimed: false,
            claimable: false,
            issued: false,
            holds: false,
            position: Position::default(),
            replacement: None,
            prior_sales: vec![],
            collection_reserved: false,
            repayment: None,
            redeemed: false,
            burned: false,
            sale: None,
            pledge: None,
            payment: None,
            rounds: 0,
            noticed: false,
            forfeited: false,
            hold: None,
            deal: None,
        }
    }

    fn bond(&self) -> NonFungibleAsset {
        self.position.current(self.terms.bond())
    }

    fn delivery(&self) -> Option<Note> {
        if self.position.generation() > 0 {
            self.replacement.clone()
        } else {
            self.escrow
                .as_ref()
                .map(|_| self.terms.bond_note(self.serial))
        }
    }

    fn observe_bond(&mut self, faucet: &Account, me: AccountId) -> Result<()> {
        let before = self.bond();
        let status = self.position.update(faucet, self.terms.bond())?;
        self.issued = status != "not issued";
        self.burned = status == "burned";
        if before != self.bond() {
            // The old token may remain in the wallet forever. Nothing tied to it
            // authorizes a sale or collection against the replacement.
            if let Some(sale) = self.sale.take()
                && !sale.filled
                && sale.terms.seller_id == me
            {
                self.prior_sales.push(sale);
            }
            self.replacement = None;
            self.collection_reserved = false;
            self.repayment = None;
            self.claimable = false;
            self.holds = false;
            self.noticed = false;
            self.forfeited = false;
            self.hold = None;
            self.deal = None;
        }
        Ok(())
    }

    fn reserved_for_collection(&self) -> bool {
        self.collection_reserved || self.repayment.is_some()
    }

    fn collection_reply(&mut self, role: Role) -> Envelope {
        self.collection_reserved = true;
        Envelope {
            from: role,
            to: Role::Originator,
            message: Message::CollectionReserved {
                loan: self.terms.id,
                bond: self.bond().to_value_word(),
            },
        }
    }

    // Called after the wallet sync. A sale or pledge can outlive the transfer of the
    // bond back into this vault, including while the loan still awaits a manual claim.
    fn reserve_if_held(
        &mut self,
        role: Role,
        requested: &impl Fn(Word, Word) -> bool,
    ) -> Option<Envelope> {
        (self.holds
            && !self.position.frozen
            && !self.reserved_for_collection()
            && requested(self.terms.id, self.bond().to_value_word()))
        .then(|| self.collection_reply(role))
    }

    fn slot(&mut self, side: Side) -> &mut Option<Sent> {
        match side {
            Side::Pledge => &mut self.pledge,
            Side::Payment => &mut self.payment,
        }
    }

    /// The note of `side` that still has something to do.
    fn open(&self, side: Side) -> Option<&Sent> {
        match side {
            Side::Pledge => &self.pledge,
            Side::Payment => &self.payment,
        }
        .as_ref()
        .filter(|sent| !sent.closed)
    }

    /// What the fund receives from the pool or takes back, with payment before pledge.
    /// Without a tip, include reclaims whose journal can establish that they were ready.
    fn pool_steps(&self, tip: Option<u32>) -> impl Iterator<Item = PoolStep> + '_ {
        [Side::Payment, Side::Pledge]
            .into_iter()
            .filter_map(move |side| {
                let sent = self.open(side)?;
                // A frozen bond cannot enter the vault. Allow cash receipts and
                // refunds while deferring bond receipts until SCD unfreezes it.
                if tip.is_some() && self.position.frozen && (side == Side::Payment) == sent.executed
                {
                    return None;
                }
                let available = match sent.executed {
                    true => !sent.received,
                    false => tip.is_none_or(|tip| tip >= sent.until),
                };
                available.then_some(PoolStep {
                    side,
                    receive: sent.executed,
                    round: sent.round,
                })
            })
    }

    fn pool_step(&self, tip: u32) -> Option<PoolStep> {
        self.pool_steps(Some(tip)).next()
    }

    fn pool_send_round(&self, side: Side, (amount, until): (u64, u32)) -> u32 {
        self.open(side)
            .filter(|sent| sent.amount == amount && sent.until == until)
            .map_or(self.rounds + 1, |sent| sent.round)
    }

    /// The note of `round` that the fund `me` posts for `pool`, and the one the pool answers
    /// with: the pledge and the loan, or the payment and the bond.
    fn pool_notes(
        &self,
        (me, pool): (AccountId, AccountId),
        side: Side,
        (round, amount, until): (u32, u64, u32),
    ) -> Result<(Note, Note)> {
        let bond = self
            .open(side)
            .filter(|sent| sent.round == round)
            .and_then(|sent| sent.collateral)
            .map_or_else(
                || self.bond(),
                |value| NonFungibleAsset::from_parts(self.terms.storage.faucet_id(), value),
            );
        let stablecoin_faucet_id = self.terms.cash;
        let salt = miden_protocol::Hasher::hash_double_word(&[
            self.serial,
            Word::from([8u32, round, 0, 0]),
        ]);
        let amount = AssetAmount::new(amount)?;
        Ok(match side {
            Side::Pledge => {
                let pledge = pool::Pledge {
                    depositor: me,
                    pool,
                    bond,
                    stablecoin_faucet_id,
                    loan: amount,
                    accept_by: until,
                    salt,
                };
                (pledge.deposit_note()?, pledge.loan_note()?)
            }
            Side::Payment => {
                let release = pool::Release {
                    payer: me,
                    pool,
                    bond,
                    stablecoin_faucet_id,
                    payment: amount,
                    reclaim_at: until,
                    salt,
                };
                (release.release_note()?, release.return_note()?)
            }
        })
    }

    fn pool_collection_note(
        &self,
        accounts: (AccountId, AccountId),
        step: PoolStep,
    ) -> Result<Note> {
        let sent = self
            .open(step.side)
            .filter(|sent| sent.round == step.round)
            .context("missing note")?;
        Ok(if step.receive {
            self.pool_notes(accounts, step.side, (sent.round, sent.amount, sent.until))?
                .1
        } else {
            sent.note.clone()
        })
    }
}

pub(super) struct Fund {
    pub wallet: Wallet,
    faucet: AccountId,
    loans: Vec<Loan>,
    /// The lending pool, where the demo has one.
    pub pool: Option<AccountId>,
    /// The pool as the fund last read it from the chain, at height `tip`.
    pool_view: Option<PoolView>,
    tip: u32,
}
impl Fund {
    pub fn new(wallet: Wallet, faucet: AccountId) -> Self {
        Self {
            wallet,
            faucet,
            loans: vec![],
            pool: None,
            pool_view: None,
            tip: 0,
        }
    }
    fn loan(&mut self, id: Word) -> Result<&mut Loan> {
        self.loans
            .iter_mut()
            .find(|l| l.terms.id == id)
            .context("unknown fund offer")
    }
    fn remember(&mut self, terms: Offer, first: u32) -> Result<&mut Loan> {
        terms.validate(self.faucet, self.wallet.stablecoin)?;
        if !self.loans.iter().any(|l| l.terms.id == terms.id) {
            self.loans.push(Loan::new(terms, rand::random(), first));
        }
        let l = self.loan(terms.id)?;
        ensure!(l.terms == terms, "conflicting terms for a known loan");
        Ok(l)
    }
    pub fn save(&self) -> Result<serde_json::Value> {
        Ok(serde_json::to_value(&self.loans)?)
    }
    pub fn restore(&mut self, saved: serde_json::Value) -> Result<()> {
        self.loans = serde_json::from_value(saved)?;
        for l in &self.loans {
            l.terms.validate(self.faucet, self.wallet.stablecoin)?;
        }
        Ok(())
    }
    pub fn reserve_collections(&mut self, requested: impl Fn(Word, Word) -> bool) -> Vec<Envelope> {
        self.loans
            .iter_mut()
            .filter_map(|loan| loan.reserve_if_held(self.wallet.role, &requested))
            .collect()
    }

    pub fn receive(
        &mut self,
        from: Role,
        message: Message,
        tip: u32,
        faucet: Option<&Account>,
    ) -> Result<Vec<Envelope>> {
        let me = self.wallet.id();
        let role = self.wallet.role;
        match (from, message) {
            (Role::Originator, Message::Funding { terms }) => {
                ensure!(terms.creditor_id == me, "offer names another fund");
                self.remember(terms, tip)?;
            }
            (Role::Originator, Message::Cancelled { loan }) => {
                self.loan(loan)?.cancelled = true;
            }
            (Role::Originator, Message::Replacement { terms, note }) => {
                let faucet = faucet.context("missing CCB faucet")?;
                let state = BondState::read(faucet, terms.bond())?;
                let expected = bond::delivery(state.current, me, note.recipient().serial_num())?;
                ensure!(
                    !state.previous.is_empty() && note.id() == expected.id(),
                    "unexpected replacement delivery"
                );
                let l = self.remember(terms, tip)?;
                l.observe_bond(faucet, me)?;
                ensure!(
                    l.replacement.as_ref().is_none_or(|n| n.id() == note.id()),
                    "conflicting replacement"
                );
                l.replacement = Some(note);
            }
            (Role::Originator, Message::ReserveCollection { loan, bond }) => {
                let shared = self.pool.is_none();
                let l = self.loan(loan)?;
                // The shared desk dispatches the reply synchronously. With the pool, the
                // split backend checkpoints this request and answers after its next sync.
                if shared
                    && l.bond().to_value_word() == bond
                    && !l.sale.as_ref().is_some_and(|s| s.terms.seller_id == me)
                {
                    return Ok(vec![l.collection_reply(role)]);
                }
            }
            (
                Role::Originator,
                Message::Repayment {
                    loan,
                    note,
                    burn_serial,
                },
            ) => {
                let l = self.loan(loan)?;
                if l.position
                    .superseded(l.terms.bond(), repayment_target(&note)?.0)
                {
                    return Ok(vec![]);
                }
                ensure!(l.collection_reserved, "missing collection reservation");
                l.terms
                    .validate_repayment_for(&note, burn_serial, l.bond())?;
                if let Some(p) = &l.repayment {
                    ensure!(p.id == note.id().as_word(), "conflicting repayment");
                }
                l.repayment = Some(Repayment {
                    sender: note.metadata().sender(),
                    id: note.id().as_word(),
                    details: note.details().clone(),
                    burn_serial,
                });
            }
            (Role::Creditor | Role::Investor, Message::SaleOffer { terms, sale, since }) => {
                let faucet = faucet.context("missing CCB faucet")?;
                let state = BondState::read(faucet, terms.bond())?;
                if state.previous.contains(&sale.bond.to_value_word()) {
                    return Ok(vec![]);
                }
                ensure!(
                    sale.buyer_id == me
                        && sale.bond == state.current
                        && state.status == "issued"
                        && sale.stablecoin_faucet_id == terms.cash,
                    "invalid sale offer"
                );
                let l = self.remember(terms, since.as_u32())?;
                l.observe_bond(faucet, me)?;
                if let Some(known) = &l.sale {
                    ensure!(
                        known.terms.sale_note()?.id() == sale.sale_note()?.id(),
                        "conflicting sale"
                    );
                } else {
                    l.sale = Some(Sale {
                        terms: sale,
                        note: None,
                        cursor: since.as_u32(),
                        filled: false,
                    });
                }
            }
            (Role::Creditor | Role::Investor, Message::PledgeNotice { terms, since }) => {
                ensure!(self.pool.is_some(), "this fund knows no lending pool");
                self.remember(terms, since.as_u32())?.noticed = true;
            }
            (_, Message::Payment { note }) => self.wallet.accept(note),
            (_, other) => bail!("unexpected {} from {}", other.kind(), from.name()),
        }
        Ok(vec![])
    }
    pub async fn fund_loan(&mut self, net: &mut Net, id: Word) -> Result<(Done, Vec<Envelope>)> {
        let l = self.loan(id)?;
        ensure!(
            !l.cancelled && !l.reclaimed,
            "loan has been cancelled or reclaimed"
        );
        let expected = l.terms.escrow(l.serial)?;
        let note = net
            .post_loan_note("fund-loan", id, &mut self.wallet.actor, &expected)
            .await?;
        ensure!(
            note.has_attachments(),
            "escrow missing the stablecoin attachment"
        );
        self.loan(id)?.escrow = Some(note.clone());
        Ok((
            Done::Confirmed("Principal reserved in escrow.".into()),
            vec![Envelope {
                from: self.wallet.role,
                to: Role::Originator,
                message: Message::Escrow { loan: id, note },
            }],
        ))
    }
    pub async fn reclaim(&mut self, net: &mut Net, id: Word) -> Result<Done> {
        let note = self
            .loan(id)?
            .escrow
            .clone()
            .context("escrow has not confirmed")?;
        net.take_credit_note("reclaim-escrow", id, &mut self.wallet.actor, &note, &[])
            .await?;
        self.loan(id)?.reclaimed = true;
        Ok(Done::Confirmed("Escrow reclaimed.".into()))
    }
    pub fn bond_to_claim(&self) -> Option<(Word, usize)> {
        self.loans
            .iter()
            .find(|l| l.claimable && !l.position.frozen)
            .map(|l| (l.terms.id, l.position.generation()))
    }
    pub async fn claim_bond(&mut self, net: &mut Net, id: Word, request: &Request) -> Result<Done> {
        let l = self.loan(id)?;
        let transfer = l.position.transfer(l.terms.bond(), request)?;
        let note = l.delivery().context("missing CCB delivery")?;
        net.take_credit_note(
            &request.bond_label(),
            transfer.for_loan(id),
            &mut self.wallet.actor,
            &note,
            &[],
        )
        .await?;
        let l = self.loan(id)?;
        l.claimable = false;
        l.holds = true;
        Ok(Done::Confirmed("Bond claimed.".into()))
    }
    pub async fn accept_repayment(
        &mut self,
        net: &mut Net,
        id: Word,
        request: &Request,
    ) -> Result<Done> {
        let me = self.wallet.id();
        let l = self.loan(id)?;
        let transfer = l.position.transfer(l.terms.bond(), request)?;
        let bond = transfer.current;
        let payment = l
            .repayment
            .as_ref()
            .context("SCD has not delivered a repayment")?;
        let note = net
            .private_note(NoteId::from_raw(payment.id), &payment.details)
            .await?;
        l.terms
            .validate_repayment_for(&note, payment.burn_serial, bond)?;
        let burn = burn_note(me, bond, payment.burn_serial)?;
        net.take_credit_note(
            &request.bond_label(),
            transfer.for_loan(id),
            &mut self.wallet.actor,
            &note,
            &[burn],
        )
        .await?;
        self.loan(id)?.redeemed = true;
        Ok(Done::Confirmed(
            "Repayment collected. Bond returned for burning.".into(),
        ))
    }
    pub async fn offer_sale(
        &mut self,
        net: &mut Net,
        id: Word,
        buyer: (Role, AccountId),
        request: &Request,
    ) -> Result<(Done, Vec<Envelope>)> {
        let me = self.wallet.id();
        let role = self.wallet.role;
        let l = self.loan(id)?;
        // A restored request can reach the fund without going through the action menu.
        ensure!(l.holds, "The fund does not hold the bond.");
        ensure!(l.sale.is_none(), ALREADY_LISTED);
        ensure!(
            !l.reserved_for_collection(),
            "The bond is reserved for repayment collection."
        );
        let terms = l.terms;
        let transfer = l.position.transfer(terms.bond(), request)?;
        let sale = BondSale {
            seller_id: me,
            buyer_id: buyer.1,
            bond: transfer.current,
            stablecoin_faucet_id: terms.cash,
            price: AssetAmount::new(request.amount)?,
            salt: miden_protocol::Hasher::hash_double_word(&[
                l.serial,
                Word::from([7u32, u32::try_from(request.round)?, 0, 0]),
            ]),
        };
        let note = net
            .post_loan_note(
                &request.bond_label(),
                transfer.for_loan(id),
                &mut self.wallet.actor,
                &sale.sale_note()?,
            )
            .await?;
        let since = net
            .rpc()
            .get_note_by_id(note.id())
            .await?
            .inclusion_proof()
            .location()
            .block_num();
        let l = self.loan(id)?;
        l.holds = false;
        l.sale = Some(Sale {
            terms: sale,
            note: Some(note),
            cursor: since.as_u32(),
            filled: false,
        });
        Ok((
            Done::Confirmed("Bond offered for sale.".into()),
            vec![Envelope {
                from: role,
                to: buyer.0,
                message: Message::SaleOffer { terms, sale, since },
            }],
        ))
    }
    pub async fn buy(&mut self, net: &mut Net, id: Word, request: &Request) -> Result<Done> {
        let l = self.loan(id)?;
        let transfer = l.position.transfer(l.terms.bond(), request)?;
        let sale = l.sale.as_ref().context("no sale offer")?;
        ensure!(
            sale.terms.bond == transfer.current,
            "the sale is for an obsolete CCB"
        );
        let note = sale.note.clone().context("sale note has not confirmed")?;
        let payment = sale.terms.expected_payment_note()?;
        net.take_credit_note(
            &request.bond_label(),
            transfer.for_loan(id),
            &mut self.wallet.actor,
            &note,
            &[payment],
        )
        .await?;
        let l = self.loan(id)?;
        l.holds = true;
        l.sale.as_mut().context("missing sale")?.filled = true;
        Ok(Done::Confirmed("Bond purchased.".into()))
    }

    pub fn pool_send_round(&mut self, id: Word, side: Side, terms: (u64, u32)) -> Result<u32> {
        Ok(self.loan(id)?.pool_send_round(side, terms))
    }

    /// Post a note for the lending pool, which the network executes until `until`: the pledge
    /// of the bond for a loan of `amount`, or the payment of `amount` for the bond. `label` is
    /// the action and round, which key the journal. A pledge is told to the other fund, which
    /// needs the loan's terms to buy the bond from the pool should this fund not redeem it.
    pub async fn send_to_pool(
        &mut self,
        net: &mut Net,
        id: Word,
        side: Side,
        (round, amount, until): (u32, u64, u32),
        request: &Request,
    ) -> Result<(Done, Vec<Envelope>)> {
        let (me, role) = (self.wallet.id(), self.wallet.role);
        let pool = self.pool.context("this demo has no lending pool")?;
        let l = self.loan(id)?;
        let terms = l.terms;
        // the same request again, after a restart that lost only its acknowledgement
        let known = l
            .open(side)
            .filter(|sent| sent.round == round && sent.amount == amount && sent.until == until)
            .map(|sent| sent.posted);
        let posted = match known {
            Some(posted) => posted,
            None => {
                let transfer = l.position.transfer(terms.bond(), request)?;
                let label = PoolOperation::Send { round }.label(request.action);
                ensure!(
                    l.open(Side::Payment).is_none(),
                    "A payment to the lending pool for this bond is already under way."
                );
                let redeems = l.open(Side::Pledge).is_some();
                if side == Side::Pledge {
                    ensure!(!redeems, "The bond is already with the lending pool.");
                    ensure!(
                        !l.reserved_for_collection(),
                        "The bond is reserved for repayment collection."
                    );
                }
                ensure!(
                    round == l.rounds + 1,
                    "the saved lending pool round has changed"
                );
                let (note, _) = l.pool_notes((me, pool), side, (round, amount, until))?;
                let (note, block) = net
                    .post_network_note(
                        &label,
                        transfer.for_loan(id),
                        &mut self.wallet.actor,
                        &note,
                        pool,
                    )
                    .await?;
                let l = self.loan(id)?;
                l.rounds = round;
                l.holds &= side == Side::Payment;
                *l.slot(side) = Some(Sent {
                    collateral: Some(transfer.current.to_value_word()),
                    round,
                    amount,
                    until,
                    note,
                    posted: block.as_u32(),
                    executed: false,
                    received: false,
                    refusal: None,
                    closed: false,
                    redeems,
                });
                block.as_u32()
            }
        };
        Ok(match side {
            Side::Pledge => (
                Done::Confirmed("Bond pledged to the lending pool.".into()),
                vec![Envelope {
                    from: role,
                    to: match role {
                        Role::Creditor => Role::Investor,
                        _ => Role::Creditor,
                    },
                    message: Message::PledgeNotice {
                        terms,
                        since: posted.into(),
                    },
                }],
            ),
            Side::Payment => (
                Done::Confirmed("Payment sent to the lending pool.".into()),
                vec![],
            ),
        })
    }

    /// The loan on which the fund can now receive something from the pool or take something
    /// back, as of its last look at the chain.
    pub fn pool_step(&self) -> Option<Word> {
        self.loans
            .iter()
            .find(|l| l.pool_step(self.tip).is_some())
            .map(|l| l.terms.id)
    }

    pub fn pool_steps(
        &mut self,
        id: Word,
        tip: Option<u32>,
    ) -> Result<impl Iterator<Item = PoolStep> + '_> {
        Ok(self.loan(id)?.pool_steps(tip))
    }

    /// Receive what the pool sent for this loan, or take back what it did not accept: the loan
    /// it paid out, the bond it released, a pledge or a payment after its `until`. Each is a
    /// public note that names this fund and nobody else.
    pub async fn collect_from_pool(
        &mut self,
        net: &mut Net,
        id: Word,
        step: PoolStep,
    ) -> Result<Done> {
        let PoolStep { side, receive, .. } = step;
        let me = self.wallet.id();
        let pool = self.pool.context("this demo has no lending pool")?;
        let [_, _, message] = step_words(side, receive);
        let note = self.loan(id)?.pool_collection_note((me, pool), step)?;
        net.take_credit_note(&step.label(), id, &mut self.wallet.actor, &note, &[])
            .await?;
        let sent = self.loan(id)?.slot(side).as_mut().context("missing note")?;
        sent.received = receive;
        // a pledge whose loan the fund received stays open: the pool holds the bond
        sent.closed = !(receive && side == Side::Pledge);
        Ok(Done::Confirmed(message.into()))
    }

    /// Follow this fund's notes of `side`: whether the pool executed them, and whether the
    /// fund received what the pool sent in return.
    async fn follow(&mut self, net: &Net, pool: AccountId, side: Side) -> Result<()> {
        let me = self.wallet.id();
        for l in &mut self.loans {
            let Some(mut sent) = l.open(side).cloned() else {
                continue;
            };
            if !sent.executed {
                match net.credit_spender(&sent.note, sent.posted.into()).await? {
                    Some(spender) if spender == pool => {
                        sent.executed = true;
                        sent.refusal = None;
                    }
                    // the fund took its note back, possibly just before a restart
                    Some(_) => sent.closed = true,
                    None => sent.refusal = net.network_refusal(sent.note.id()).await,
                }
            }
            if sent.executed && !sent.received {
                let (_, answer) =
                    l.pool_notes((me, pool), side, (sent.round, sent.amount, sent.until))?;
                sent.received = net
                    .spent_at(answer.nullifier(), l.first.into())
                    .await?
                    .is_some();
            }
            // a payment is done once the fund has the bond
            sent.closed |= side == Side::Payment && sent.received;
            *l.slot(side) = Some(sent);
        }
        Ok(())
    }

    /// Read the pool's public state and follow this fund's pledges and payments. The pledges
    /// before the state, so that one the fund saw executed has its deal there, and the payments
    /// after it, so that a bond the state no longer has is known to be redeemed.
    async fn observe_pool(&mut self, net: &Net, tip: u32) -> Result<()> {
        self.tip = tip;
        let Some(pool) = self.pool else {
            return Ok(());
        };
        let me = self.wallet.id();
        self.follow(net, pool, Side::Pledge).await?;
        // Until the provisioner has deployed the pool it has no public state: the fund then
        // shows no pool, and everything else of it works.
        let Some(account) = net.deployed(pool).await? else {
            self.pool_view = None;
            return Ok(());
        };
        self.follow(net, pool, Side::Payment).await?;
        let terms = PoolTerms::of(&account)?;
        let last = self.pool_view.as_ref().and_then(|view| view.block_seconds);
        self.pool_view = Some(PoolView {
            account: pool.to_hex(),
            balance: account
                .vault()
                .get_balance(AssetId::new_fungible(terms.stablecoin_faucet_id))?
                .as_u64(),
            term: terms.term,
            fee: terms.fee,
            max_loan: terms.max_loan,
            block: tip,
            block_seconds: block_seconds(net.rpc())
                .await
                .map_or(last, |(_, seconds)| seconds),
        });
        for l in &mut self.loans {
            l.deal = pool::deal(&account, l.bond())?;
            l.hold = Hold::observe(l.hold, l.deal, l.position.frozen, tip, terms.term);
            let mine = l.deal.is_some_and(|deal| deal.depositor == me);
            // a fund that holds the bond again, or pledged it again, has not lost it
            l.forfeited &= !l.holds && l.open(Side::Pledge).is_none();
            // the bond left the pool: redeemed, or bought by somebody from the deadline on
            if let Some(p) = l
                .pledge
                .as_mut()
                .filter(|p| !p.closed && p.received && !mine)
            {
                p.closed = true;
                // unless this fund's own payment took the bond out, somebody bought it
                l.forfeited = !l
                    .payment
                    .as_ref()
                    .is_some_and(|q| q.executed && q.posted >= p.posted);
            }
        }
        Ok(())
    }

    /// Where a loan's bond is on its way through the pool, if it is.
    fn pool_deal_view(&self, l: &Loan) -> Option<PoolDealView> {
        let (me, tip) = (self.wallet.id(), self.tip);
        let seconds = |until: u32| {
            let per_block = self.pool_view.as_ref()?.block_seconds?;
            Some(u64::from(until.saturating_sub(tip)) * u64::from(per_block))
        };
        let (pledge, payment) = (l.open(Side::Pledge), l.open(Side::Payment));
        let mine = payment.map_or(pledge.is_some(), |q| q.redeems);
        // the deal the pool holds the bond under: this fund's, or the other fund's
        let held = l.deal.filter(|deal| (deal.depositor == me) == mine);
        let open_from = |deal: Deal| Hold::open_from(l.hold, deal);
        if pledge.is_none() && payment.is_none() && (held.is_none() || l.holds) {
            return None;
        }
        let mut view = PoolDealView {
            state: "pledged",
            mine,
            loan: pledge.map(|p| p.amount),
            redemption: held
                .map(|deal| deal.redemption.as_u64())
                .or(payment.map(|q| q.amount)),
            deadline: held.map(|deal| open_from(deal).unwrap_or(deal.deadline)),
            deadline_passed: held.is_some_and(|deal| Hold::passed(l.hold, deal, tip)),
            deadline_extended: held.is_some_and(|deal| open_from(deal) != Some(deal.deadline)),
            seconds_left: held.and_then(open_from).and_then(seconds),
            loan_to_claim: payment.is_none() && pledge.is_some_and(|p| p.executed && !p.received),
            next: l
                .pool_step(tip)
                .map(|step| step_words(step.side, step.receive)[0]),
            ..PoolDealView::default()
        };
        // the note the pool has yet to execute: a payment before the pledge it redeems
        if let Some(sent) = payment.or(pledge).filter(|sent| !sent.executed) {
            let refusal = sent.refusal.as_deref().map(pool_refusal);
            view.state = match (payment.is_some(), refusal.is_some()) {
                (true, false) => "paying",
                (true, true) => "payment-refused",
                (false, false) => "pledging",
                (false, true) => "pledge-refused",
            };
            view.reason_code = refusal.map(|(code, _)| code);
            view.reason = refusal.map(|(_, reason)| reason.to_owned());
            view.detail = sent.refusal.clone();
            view.returns_at = Some(sent.until);
            view.returns_in_seconds = seconds(sent.until);
        } else if payment.is_some() {
            view.state = "released";
        }
        Some(view)
    }

    pub async fn observe(&mut self, net: &Net, tip: u32) -> Result<()> {
        let me = self.wallet.id();
        let wallet = self.wallet.actor.account().await?;
        let faucet = net.public_account(self.faucet).await?;
        for l in &mut self.loans {
            l.observe_bond(&faucet, me)?;
            let asset = Asset::from(l.bond());
            l.holds = wallet.vault().get(asset.id()) == Some(asset);
            if let Some(escrow) = &l.escrow
                && !l.issued
                && !l.reclaimed
            {
                l.reclaimed = net.credit_spender(escrow, l.first.into()).await? == Some(me);
            }
            l.claimable = false;
            if l.issued
                && !l.redeemed
                && !l.burned
                && !l.holds
                && let Some(note) = l.delivery()
            {
                l.claimable = !net.rpc().get_notes_by_id(&[note.id()]).await?.is_empty()
                    && net
                        .spent_at(note.nullifier(), l.first.into())
                        .await?
                        .is_none();
            }
            for sale in &l.prior_sales {
                if let Some((note, _)) = net
                    .find(
                        "seller-finds-payment-note",
                        &sale.terms.expected_payment_note()?,
                        sale.cursor,
                        tip,
                    )
                    .await?
                {
                    self.wallet.accept(note);
                }
            }
            l.prior_sales.clear();
            if let Some(sale) = &mut l.sale
                && !sale.filled
                && sale.cursor <= tip
            {
                if sale.terms.seller_id == me {
                    if let Some((note, _)) = net
                        .find(
                            "seller-finds-payment-note",
                            &sale.terms.expected_payment_note()?,
                            sale.cursor,
                            tip,
                        )
                        .await?
                    {
                        sale.filled = true;
                        self.wallet.accept(note);
                    }
                } else if sale.note.is_none() {
                    sale.note = net
                        .find(
                            "buyer-finds-sale-note",
                            &sale.terms.sale_note()?,
                            sale.cursor,
                            tip,
                        )
                        .await?
                        .map(|p| p.0);
                } else if l.holds {
                    sale.filled = true;
                }
                sale.cursor = tip + 1;
            }
            if let Some(p) = &l.repayment
                && !l.redeemed
            {
                let note = net.private_note(NoteId::from_raw(p.id), &p.details).await?;
                l.redeemed = net.credit_spender(&note, l.first.into()).await? == Some(me);
            }
        }
        self.observe_pool(net, tip).await
    }
    pub async fn view(&self, faucet: Option<&Account>) -> Result<PartyView> {
        let me = self.wallet.id();
        let loans = self
            .loans
            .iter()
            .map(|l| {
                let sale = l.sale.as_ref().map(|s| SaleView {
                    selling: s.terms.seller_id == me,
                    seller: s.terms.seller_id.to_hex(),
                    buyer: s.terms.buyer_id.to_hex(),
                    price: s.terms.price.as_u64(),
                    on_chain: s.note.is_some(),
                    filled: s.filled,
                });
                let pool = self.pool_deal_view(l);
                // a fund that sold the bond can buy it from the pool later and hold it again
                let sold = sale.as_ref().is_some_and(|s| s.selling && s.filled)
                    && !l.holds
                    && pool.is_none();
                // Later restrictions and repayment of the successor do not reopen
                // a former holder's closed position. A new sale can involve it again.
                let retired = l.position.generation() > 0
                    && l.replacement.is_none()
                    && !l.holds
                    && !l.redeemed
                    && sale.is_none()
                    && pool.is_none();
                let (code, status) = if sold {
                    ("sold", "Bond sold.")
                } else if retired {
                    ("bond-replaced", "CCB replaced. The previous token can no longer be used.")
                } else if l.forfeited && !l.holds {
                    (
                        "pool-forfeited",
                        "Not redeemed by the deadline. The lending pool sold the bond.",
                    )
                } else if l.burned {
                    ("burned", "Bond burned.")
                } else if l.redeemed {
                    ("repaid", "Repayment collected.")
                } else if l.position.frozen {
                    ("bond-frozen", "CCB frozen. Transfers and collection are paused.")
                } else if l.holds && l.repayment.is_some() {
                    ("repayment-available", "Repayment ready to collect.")
                } else if l.holds {
                    ("funded", "Bond held in this wallet.")
                } else if let Some(pool) = &pool {
                    match (pool.state, pool.mine) {
                        ("pledging", _) => (
                            "pledging",
                            "Bond sent to the lending pool. Waiting for its loan.",
                        ),
                        ("pledge-refused", _) => (
                            "pledge-refused",
                            "The lending pool has not lent. The bond returns to the fund.",
                        ),
                        ("paying", _) => ("pool-paying", "Payment sent to the lending pool."),
                        ("payment-refused", _) => (
                            "pool-payment-refused",
                            "The lending pool has not accepted the payment. It returns to the fund.",
                        ),
                        ("released", _) => {
                            ("pool-released", "The lending pool released the bond to this fund.")
                        }
                        (_, true) => ("pledged", "Bond pledged to the lending pool."),
                        (_, false) => (
                            "pool-held",
                            "Bond pledged to the lending pool by the other fund.",
                        ),
                    }
                } else if l.noticed && l.escrow.is_none() && sale.is_none() {
                    (
                        "pool-notice",
                        "The other fund pledged this bond to the lending pool.",
                    )
                } else if let Some(s) = &sale {
                    if s.selling {
                        ("sale-offered", "Bond offered for sale.")
                    } else if s.on_chain {
                        ("sale-available", "Sale note confirmed. Ready to buy.")
                    } else {
                        (
                            "sale-proposed",
                            "Sale offered. Waiting for its note to confirm.",
                        )
                    }
                } else if l.claimable && l.replacement.is_some() {
                    ("replacement-issued", "Replacement CCB ready to claim.")
                } else if l.claimable {
                    ("issued", "Bond ready to claim.")
                } else if l.reclaimed {
                    ("reclaimed", "Escrow reclaimed.")
                } else if l.cancelled {
                    ("cancelled", "Borrower cancelled authorization.")
                } else if l.escrow.is_some() {
                    ("reserved", "Principal reserved for issuance.")
                } else {
                    ("offered", "Loan offered for funding.")
                };
                Ok(LoanView {
                    offered: true,
                    escrowed: l.escrow.is_some() && !l.reclaimed,
                    cancelled: l.cancelled,
                    reclaimed: l.reclaimed,
                    bond_claimable: l.claimable,
                    named_creditor: l.terms.creditor_id == me,
                    issue_note_seen: l.issued,
                    bond_frozen: !retired && !l.redeemed && l.position.frozen,
                    bond_generation: l.position.generation(),
                    funded: l.escrow.is_some(),
                    holds_bond: l.holds,
                    collection_reserved: l.reserved_for_collection(),
                    repayment_seen: l.repayment.is_some(),
                    repayment_sender: l.repayment.as_ref().map(|p| p.sender.to_hex()),
                    redeemed: l.redeemed,
                    burned: l.burned,
                    sale,
                    pool,
                    status_code: code,
                    status: status.into(),
                    stage: if sold || code == "pool-forfeited" {
                        "sold"
                    } else if l.reclaimed || matches!(code, "pool-notice" | "bond-replaced") {
                        "closed"
                    } else if l.burned {
                        "repaid"
                    } else {
                        "open"
                    },
                    ..bond_terms_view(&l.terms)?
                })
            })
            .collect::<Result<_>>()?;
        let mut view = self.wallet.view(faucet, loans).await?;
        view.pool = self.pool_view.clone();
        Ok(view)
    }
}

#[cfg(test)]
pub(super) mod tests {
    use miden_protocol::testing::account_id::{
        ACCOUNT_ID_REGULAR_PUBLIC_ACCOUNT_IMMUTABLE_CODE, ACCOUNT_ID_SENDER,
    };

    use super::{
        super::{Request, messages::test_proposal},
        *,
    };

    const FUND_AND_POOL: (u128, u128) = (
        ACCOUNT_ID_SENDER,
        ACCOUNT_ID_REGULAR_PUBLIC_ACCOUNT_IMMUTABLE_CODE,
    );

    fn loan() -> Loan {
        let proposal = test_proposal();
        let mint = proposal.mint_request(Word::from([1u32, 3, 2, 5])).unwrap();
        let fund = AccountId::try_from(FUND_AND_POOL.0).unwrap();
        let terms = proposal.offer(fund, &mint).unwrap();
        Loan::new(terms, Word::from([7u32, 7, 7, 7]), 3)
    }

    fn notes(l: &Loan, side: Side, round: u32, until: u32) -> (Note, Note) {
        let roles = (
            l.terms.creditor_id,
            AccountId::try_from(FUND_AND_POOL.1).unwrap(),
        );
        l.pool_notes(roles, side, (round, 800, until)).unwrap()
    }

    fn sent(l: &Loan, side: Side, round: u32, until: u32) -> Option<Sent> {
        Some(Sent {
            collateral: Some(l.bond().to_value_word()),
            round,
            amount: 800,
            until,
            note: notes(l, side, round, until).0,
            posted: 100,
            executed: false,
            received: false,
            refusal: None,
            closed: false,
            redeems: false,
        })
    }

    pub(in crate::credit::web) fn pool_collection_steps(tip: Option<u32>) -> Vec<PoolStep> {
        let mut l = loan();
        l.pledge = sent(&l, Side::Pledge, 1, 115);
        l.pledge.as_mut().unwrap().executed = true;
        l.payment = sent(&l, Side::Payment, 2, 125);
        l.pool_steps(tip).collect()
    }

    #[test]
    fn a_freeze_across_the_deadline_gives_the_depositor_the_term_again() -> Result<()> {
        let deal = Deal {
            depositor: loan().terms.creditor_id,
            deadline: 120,
            redemption: AssetAmount::new(816)?,
        };
        let (deal, term) = (Some(deal), 20);
        let look = |hold, frozen, tip| Hold::observe(hold, deal, frozen, tip, term);
        let open = |hold| Hold::open_from(hold, deal.unwrap());

        // No freeze, or one lifted before the deadline, leaves the pool's deadline alone.
        let mut hold = look(None, false, 100);
        assert_eq!(open(hold), Some(120));
        hold = look(hold, true, 105);
        hold = look(hold, false, 119);
        hold = look(hold, false, 121);
        assert_eq!(open(hold), Some(120));
        // A freeze that starts after the deadline finds the bond already open to a buyer.
        hold = look(hold, true, 122);
        hold = look(hold, false, 130);
        assert_eq!(open(hold), Some(120));

        // Still frozen at the deadline: nobody is offered the bond until it is lifted.
        let mut hold = look(None, true, 119);
        assert_eq!(open(hold), None);
        hold = look(hold, true, 125);
        assert_eq!(open(hold), None);
        assert!(!Hold::passed(hold, deal.unwrap(), 125));
        // The term runs again from the block the desk sees the freeze lifted, once.
        hold = look(hold, false, 131);
        assert_eq!(open(hold), Some(151));
        assert!(!Hold::passed(hold, deal.unwrap(), 150));
        assert!(Hold::passed(hold, deal.unwrap(), 151));
        assert!(Hold::passed(None, deal.unwrap(), 120) && !Hold::passed(None, deal.unwrap(), 119));
        hold = look(hold, true, 140);
        hold = look(hold, false, 145);
        assert_eq!(open(hold), Some(151));

        // It is saved with the loan, and belongs to one deal only.
        let saved: Option<Hold> = serde_json::from_value(serde_json::to_value(hold)?)?;
        assert_eq!(saved, hold);
        let next = Some(Deal {
            deadline: 200,
            ..deal.unwrap()
        });
        let fresh = Hold::observe(hold, next, false, 160, term);
        assert_eq!(Hold::open_from(fresh, next.unwrap()), Some(200));
        assert_eq!(Hold::open_from(hold, next.unwrap()), Some(200));
        assert_eq!(Hold::observe(hold, None, true, 160, term), None);
        Ok(())
    }

    #[test]
    fn a_frozen_pledge_only_defers_receipts_of_the_ccb() {
        let mut l = loan();
        l.position.frozen = true;
        l.holds = true;
        assert!(l.reserve_if_held(Role::Creditor, &|_, _| true).is_none());
        l.holds = false;
        l.pledge = sent(&l, Side::Pledge, 1, 115);
        assert!(l.pool_step(120).is_none()); // reclaiming the pledge returns the CCB
        l.pledge.as_mut().unwrap().executed = true;
        assert_eq!(l.pool_step(120).unwrap().side, Side::Pledge); // cash disbursement
        l.pledge.as_mut().unwrap().received = true;
        l.payment = sent(&l, Side::Payment, 2, 125);
        assert_eq!(l.pool_step(125).unwrap().side, Side::Payment); // refund
        l.payment.as_mut().unwrap().executed = true;
        assert!(l.pool_step(125).is_none());
        l.position.frozen = false;
        assert!(l.pool_step(125).unwrap().receive);
    }

    #[test]
    fn a_filled_sale_does_not_prevent_collection_after_a_pool_buyback() -> Result<()> {
        let mut l = loan();
        let sale = BondSale {
            seller_id: l.terms.creditor_id,
            buyer_id: AccountId::try_from(FUND_AND_POOL.1)?,
            bond: l.terms.bond(),
            stablecoin_faucet_id: l.terms.cash,
            price: AssetAmount::from(1000u32),
            salt: Word::from([3u32, 1, 4, 1]),
        };
        l.sale = Some(Sale {
            note: Some(sale.sale_note()?),
            terms: sale,
            cursor: 50,
            filled: true,
        });
        let id = l.terms.id;
        let requested = |loan, _| loan == id;
        assert!(l.reserve_if_held(Role::Creditor, &requested).is_none());

        l.payment = sent(&l, Side::Payment, 1, 115);
        let p = l.payment.as_mut().unwrap();
        (p.executed, p.received, p.closed) = (true, true, true);
        l.holds = true;
        let reply = l
            .reserve_if_held(Role::Creditor, &requested)
            .context("buyback reply")?;
        assert!(
            matches!(reply.message, Message::CollectionReserved { loan, .. } if loan == l.terms.id)
        );
        assert!(l.reserve_if_held(Role::Creditor, &requested).is_none());
        Ok(())
    }

    #[test]
    fn a_redeemed_bond_can_be_reserved_while_the_pool_loan_awaits_manual_claim() -> Result<()> {
        let mut l = loan();
        l.pledge = sent(&l, Side::Pledge, 1, 115);
        l.pledge.as_mut().unwrap().executed = true;
        l.payment = sent(&l, Side::Payment, 2, 120);
        let p = l.payment.as_mut().unwrap();
        (p.executed, p.received, p.closed, p.redeems) = (true, true, true, true);
        let id = l.terms.id;
        let requested = |loan, _| loan == id;
        l.holds = true;
        assert!(l.reserve_if_held(Role::Creditor, &requested).is_some());
        assert_eq!(l.pool_step(120).unwrap().label(), "claim-pool-loan-1");
        assert!(l.reserve_if_held(Role::Creditor, &requested).is_none());
        Ok(())
    }

    #[test]
    fn collection_after_a_refused_pledge_survives_a_restart() -> Result<()> {
        use super::super::{messages::Handoff, transport::Messenger};
        use std::collections::BTreeSet;

        // Submission has finished and the pledge is still open when the request arrives.
        let mut l = loan();
        l.pledge = sent(&l, Side::Pledge, 1, 115);
        l.rounds = 1;
        let id = l.terms.id;
        let mut processed = BTreeSet::new();
        let saved = serde_json::to_vec(&l)?;
        assert!(processed.insert(Messenger::collection_request_id(
            id,
            l.bond().to_value_word()
        )));
        assert!(!processed.insert(Messenger::collection_request_id(
            id,
            l.bond().to_value_word()
        )));
        let saved_ids = serde_json::to_vec(&processed)?;
        let mut l: Loan = serde_json::from_slice(&saved)?;
        let processed: BTreeSet<String> = serde_json::from_slice(&saved_ids)?;
        let requested =
            |loan, bond| processed.contains(&Messenger::collection_request_id(loan, bond));
        l.pledge.as_mut().unwrap().refusal = Some("pool refused the pledge".into());
        assert_eq!(l.pool_step(115).unwrap().label(), "reclaim-pledge-1");
        assert!(l.reserve_if_held(Role::Creditor, &requested).is_none());
        l.pledge.as_mut().unwrap().closed = true;
        // Claiming (automatically or manually) precedes the next confirmed observation.
        assert!(l.reserve_if_held(Role::Creditor, &requested).is_none());
        l.holds = true;
        assert!(l.reserve_if_held(Role::Creditor, &|_, _| false).is_none());
        let reply = l
            .reserve_if_held(Role::Creditor, &requested)
            .context("missing reservation after reclaim")?;
        let saved = serde_json::to_vec(&(l, Handoff::capture(&reply)))?;
        let (mut restored, handoff): (Loan, Handoff) = serde_json::from_slice(&saved)?;
        assert!(
            matches!(handoff.envelope()?.message, Message::CollectionReserved { loan, .. } if loan == id)
        );
        assert!(
            restored
                .reserve_if_held(Role::Creditor, &requested)
                .is_none()
        );
        Ok(())
    }

    #[test]
    fn a_fund_takes_from_the_pool_what_is_due_and_nothing_before() -> Result<()> {
        let mut l = loan();
        assert_eq!(l.pool_step(1000), None);
        for (side, round, reclaim, claim) in [
            (Side::Pledge, 1, "reclaim-pledge-1", "claim-pool-loan-1"),
            (
                Side::Payment,
                2,
                "reclaim-pool-payment-2",
                "take-pool-bond-2",
            ),
        ] {
            let (posted, answer) = notes(&l, side, round, 115);
            let accounts = (l.terms.creditor_id, AccountId::try_from(FUND_AND_POOL.1)?);
            // a note the pool has not executed returns only from `until` on
            *l.slot(side) = sent(&l, side, round, 115);
            assert_eq!(l.pool_step(114), None);
            // once the pool executes it, the answer is available at any height
            for (executed, tip, label, note) in
                [(false, 115, reclaim, posted), (true, 101, claim, answer)]
            {
                l.slot(side).as_mut().unwrap().executed = executed;
                let step = l.pool_step(tip).context("a collection step is due")?;
                assert_eq!(step.label(), label);
                let saved = serde_json::to_vec(&(&l, step))?;
                let (restored, step): (Loan, PoolStep) = serde_json::from_slice(&saved)?;
                assert_eq!(
                    restored.pool_collection_note(accounts, step)?.id(),
                    note.id()
                );
            }
            l.slot(side).as_mut().unwrap().received = true;
            // a pledge stays open, and a payment for the bond comes before it
            assert_eq!(l.pool_step(500), None);
        }
        l.payment.as_mut().unwrap().received = false;
        l.pledge.as_mut().unwrap().received = false;
        assert_eq!(l.pool_step(500).unwrap().label(), "take-pool-bond-2");
        for side in [Side::Pledge, Side::Payment] {
            l.slot(side).as_mut().unwrap().closed = true;
        }
        assert_eq!(l.pool_step(1000), None);
        Ok(())
    }

    /// A backend that restarts derives the notes it posted from what it saved, and each round
    /// and each side has notes of its own.
    #[test]
    fn a_restart_derives_the_same_notes_from_the_saved_loan() -> Result<()> {
        let mut l = loan();
        l.pledge = sent(&l, Side::Pledge, 1, 115);
        l.payment = sent(&l, Side::Payment, 2, 125);
        l.payment.as_mut().unwrap().redeems = true;
        (l.rounds, l.noticed, l.forfeited) = (2, true, true);
        l.deal = Some(Deal {
            depositor: l.terms.creditor_id,
            deadline: 121,
            redemption: AssetAmount::new(816)?,
        });
        let saved = serde_json::to_value(vec![&l])?;
        let restore = |saved| -> Result<Loan> {
            let mut loans: Vec<Loan> = serde_json::from_value(saved)?;
            loans.pop().context("one loan")
        };
        let mut restored = restore(saved.clone())?;
        assert_eq!(serde_json::to_value(vec![&restored])?, saved);
        // the deal is read from the chain again, never from the file
        assert!(restored.deal.is_none());
        let mut ids = Vec::new();
        for (side, round, until) in [(Side::Pledge, 1, 115), (Side::Payment, 2, 125)] {
            let (posted, answer) = notes(&restored, side, round, until);
            assert_eq!(posted.id(), restored.open(side).unwrap().note.id());
            ids.extend([posted.id(), answer.id()]);
            ids.push(notes(&restored, side, round + 2, until).0.id());
        }
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), 6);

        for (action, side, round, deadline, label) in [
            (Action::PledgeBond, Side::Pledge, 1, 115, "pledge-bond-1"),
            (Action::RedeemBond, Side::Payment, 2, 125, "redeem-bond-2"),
            (
                Action::BuyFromPool,
                Side::Payment,
                3,
                135,
                "buy-from-pool-3",
            ),
        ] {
            if action == Action::BuyFromPool {
                restored.pledge.as_mut().unwrap().closed = true;
                restored.payment.as_mut().unwrap().closed = true;
            }
            // Older requests saved the amount and deadline, but no operation identity.
            let request = Request {
                loan: Some(l.terms.id),
                amount: 800,
                deadline,
                ..Request::new(action, Role::Creditor)
            };
            let request: Request = serde_json::from_value(serde_json::to_value(&request)?)?;
            assert_eq!(request.pool_operation, None);
            assert_eq!(Side::for_send(action), side);
            let recovered = restored.pool_send_round(side, (request.amount, request.deadline));
            assert_eq!(recovered, round);
            assert_eq!(
                PoolOperation::Send { round: recovered }.label(action),
                label
            );
            let accounts = (l.terms.creditor_id, AccountId::try_from(FUND_AND_POOL.1)?);
            let replayed = restored.pool_notes(
                accounts,
                side,
                (recovered, request.amount, request.deadline),
            )?;
            assert_eq!(replayed.0.id(), notes(&l, side, round, deadline).0.id());
        }
        assert_eq!(restored.pool_send_round(Side::Pledge, (800, 115)), 3);

        // a loan saved before there was a pool has none of this
        let mut old = saved;
        for field in ["pledge", "payment", "rounds", "noticed", "forfeited"] {
            old[0].as_object_mut().context("a loan")?.remove(field);
        }
        let old = restore(old)?;
        assert!(old.pledge.is_none() && old.payment.is_none());
        assert!(old.rounds == 0 && !old.noticed && !old.forfeited);
        Ok(())
    }

    #[test]
    fn a_refusal_of_the_pool_is_told_in_the_words_of_a_desk() {
        for (errors, code, reason) in REFUSALS {
            for error in errors {
                // the network names an assertion by its message or only by its code
                let number = miden_protocol::errors::MasmError::new((*error).to_owned())
                    .code()
                    .as_canonical_u64();
                let by_code =
                    format!("transaction failed: assertion failed with error code: {number}");
                assert_eq!(pool_refusal(error), (code, reason));
                assert_eq!(pool_refusal(&by_code), (code, reason));
            }
        }
        assert_eq!(pool_refusal("the vault holds too little"), OTHER_REFUSAL);
        // a desk's business view shows the reason: none of the ledger's words
        for (.., reason) in REFUSALS.iter().chain([&(&[][..], "", OTHER_REFUSAL.1)]) {
            let text = reason.to_lowercase();
            for banned in ["note", "chain", "transaction", "vault", "faucet"] {
                assert!(!text.contains(banned), "{text}");
            }
        }
    }
}
