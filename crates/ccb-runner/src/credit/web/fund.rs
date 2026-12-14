//! The fund verifies a blinded offer, reserves principal, claims its bond and collects or sells it.
use super::{
    super::{Net, is_rejection},
    codec::{wire, wire_opt},
    messages::{Envelope, Message, Role},
    originator::bond_terms_view,
    views::{LoanView, PartyView, PoolDealView, PoolView, SaleView},
    wallet::{Done, Wallet},
};
use anyhow::{Context, Result, bail, ensure};
use drex_credit::{
    faucets::{ERR_ACCOUNT_IS_BLOCKED, ERR_TRANSFER_EXCEEDS_UNRESTRICTED_BALANCE, bond_status},
    issuance::{Offer, burn_note},
    pool::{self, Deal, PoolTerms},
    sale::BondSale,
};
use miden_protocol::{
    Word,
    account::{Account, AccountId},
    asset::{Asset, AssetAmount},
    note::{Note, NoteDetails, NoteId},
};
use serde::{Deserialize, Serialize};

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
/// How many blocks the network has to execute a pledge before the bond returns to the fund,
/// and a payment before it returns to the payer. Short, so that a desk recovers from a
/// refusal within minutes, and long enough for the fund's proof, a block and the network's own
/// proof: the network scenario allows the same.
pub(super) const POOL_PATIENCE: u32 = 15;

/// What a fund asked the lending pool for with one of its bonds. Everything the notes derive
/// from is saved here or in the request that posts them, so a restart derives the same notes.
#[derive(Clone, Deserialize, Serialize)]
struct Pledge {
    /// Numbers this loan's pledges, so that each has its own journal entries.
    round: u32,
    loan: u64,
    accept_by: u32,
    #[serde(with = "wire")]
    salt: Word,
    #[serde(with = "wire")]
    note: Note,
    posted: u32,
    /// The pool took the bond and paid the loan.
    lent: bool,
    loan_claimed: bool,
    deadline: u32,
    redemption: u64,
    /// Why the network has not executed the pledge, as it reported it.
    refusal: Option<String>,
    /// The bond is with the fund again, or with whoever bought it from the pool.
    closed: bool,
}

/// A fund's payment to the lending pool for a bond: its own redemption, or a purchase.
#[derive(Clone, Deserialize, Serialize)]
struct PoolPayment {
    round: u32,
    amount: u64,
    reclaim_at: u32,
    #[serde(with = "wire")]
    salt: Word,
    #[serde(with = "wire")]
    note: Note,
    posted: u32,
    /// The pool took the payment and sent the bond.
    released: bool,
    refusal: Option<String>,
    /// The fund took the bond, or took its payment back.
    closed: bool,
    /// The payment redeems this fund's own pledge. Otherwise it buys a bond the other fund
    /// pledged.
    #[serde(default)]
    redeems: bool,
}

/// What a fund does next on a loan that is with the lending pool, without a decision of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PoolStep {
    /// Receive the loan the pool paid out.
    Loan,
    /// Take back a pledge the pool did not accept in time.
    Pledge,
    /// Receive the bond the pool released.
    Bond,
    /// Take back a payment the pool did not accept in time.
    Payment,
}

impl PoolStep {
    fn name(self) -> &'static str {
        match self {
            Self::Loan => "loan",
            Self::Pledge => "pledge",
            Self::Bond => "bond",
            Self::Payment => "payment",
        }
    }
}

/// Why the pool has not accepted a pledge or a payment: a code for a desk to word, and the
/// reason in words. The network reports an assertion by its message or only by its code.
pub(super) fn pool_refusal(error: &str) -> (&'static str, &'static str) {
    let is = |expected: &str| is_rejection(&anyhow::anyhow!("{error}"), expected);
    if is(pool::ERR_LOAN_ABOVE_MAX) {
        (
            "above-cap",
            "The lending pool lends less than this against one CCB.",
        )
    } else if is(pool::ERR_ONLY_DEPOSITOR_BEFORE_DEADLINE) {
        (
            "before-deadline",
            "Until the deadline only the fund that pledged the CCB can take it back.",
        )
    } else if is(pool::ERR_REDEMPTION_UNDERPAID) {
        (
            "underpaid",
            "The payment is less than the loan and the fee.",
        )
    } else if is(pool::ERR_NO_DEAL) {
        ("no-deal", "The lending pool no longer holds this CCB.")
    } else if is(pool::ERR_BOND_ALREADY_PLEDGED) {
        (
            "already-pledged",
            "The lending pool already holds this CCB.",
        )
    } else if is(pool::ERR_COLLATERAL_FAUCET) || is(pool::ERR_FUNGIBLE_COLLATERAL) {
        (
            "not-accepted-collateral",
            "The lending pool takes only CCBs of this originator.",
        )
    } else if is(pool::ERR_LOAN_CURRENCY) {
        (
            "other-currency",
            "The lending pool lends in another currency.",
        )
    } else if is(ERR_ACCOUNT_IS_BLOCKED) {
        (
            "account-blocked",
            "The stablecoin issuer has blocked an account of this exchange, so the lending pool \
             cannot settle it.",
        )
    } else if is(ERR_TRANSFER_EXCEEDS_UNRESTRICTED_BALANCE) {
        (
            "insufficient-available",
            "The lending pool has too little available to lend: part of what it holds is frozen \
             or confiscated.",
        )
    } else {
        (
            "other",
            "The lending pool could not settle this, for example because it holds too little to \
             lend.",
        )
    }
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
    collection_reserved: bool,
    repayment: Option<Repayment>,
    redeemed: bool,
    burned: bool,
    sale: Option<Sale>,
    /// This fund's pledge of the bond to the lending pool. Kept apart from `sale`: a bond a
    /// fund bought in a sale can be pledged.
    #[serde(default)]
    pledge: Option<Pledge>,
    /// This fund's payment to the pool for the bond.
    #[serde(default)]
    payment: Option<PoolPayment>,
    /// How many pledges and payments this fund posted for the loan.
    #[serde(default)]
    pledges: u32,
    #[serde(default)]
    payments: u32,
    /// The other fund told this one that it pledged the bond.
    #[serde(default)]
    noticed: bool,
    /// The fund did not redeem its pledge, and somebody bought the bond from the pool.
    #[serde(default)]
    forfeited: bool,
    /// The deal under which the pool holds the bond now, from the pool's public state.
    #[serde(skip)]
    deal: Option<Deal>,
}
impl Loan {
    fn reserved_for_collection(&self) -> bool {
        self.collection_reserved || self.repayment.is_some()
    }

    fn open_pledge(&self) -> Option<&Pledge> {
        self.pledge.as_ref().filter(|pledge| !pledge.closed)
    }

    fn open_payment(&self) -> Option<&PoolPayment> {
        self.payment.as_ref().filter(|payment| !payment.closed)
    }

    /// What the fund receives from the pool or takes back now, at chain height `tip`.
    fn pool_step(&self, tip: u32) -> Option<PoolStep> {
        if let Some(payment) = self.open_payment() {
            if payment.released {
                return Some(PoolStep::Bond);
            }
            if tip >= payment.reclaim_at {
                return Some(PoolStep::Payment);
            }
        }
        let pledge = self.open_pledge()?;
        if pledge.lent {
            (!pledge.loan_claimed).then_some(PoolStep::Loan)
        } else {
            (tip >= pledge.accept_by).then_some(PoolStep::Pledge)
        }
    }

    fn salt(&self, domain: u32, round: u32) -> Word {
        miden_protocol::Hasher::hash_double_word(&[self.serial, Word::from([domain, round, 0, 0])])
    }
}

/// The pool as a fund last read it from the chain.
#[derive(Clone, Copy)]
struct PoolState {
    terms: PoolTerms,
    balance: u64,
    block_seconds: Option<u32>,
}
pub(super) struct Fund {
    pub wallet: Wallet,
    faucet: AccountId,
    loans: Vec<Loan>,
    /// The lending pool, where the demo has one, and the other fund, which a pledge is told to.
    pool: Option<AccountId>,
    other: Option<Role>,
    pool_state: Option<PoolState>,
    /// The chain height at the fund's last look.
    tip: u32,
}
impl Fund {
    pub fn new(wallet: Wallet, faucet: AccountId) -> Self {
        Self {
            wallet,
            faucet,
            loans: vec![],
            pool: None,
            other: None,
            pool_state: None,
            tip: 0,
        }
    }

    /// Tell the fund of the lending pool and of the other fund.
    pub fn with_pool(mut self, pool: Option<AccountId>, other: Role) -> Self {
        self.pool = pool;
        self.other = Some(other);
        self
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
            self.loans.push(Loan {
                terms,
                serial: rand::random(),
                first,
                escrow: None,
                cancelled: false,
                reclaimed: false,
                claimable: false,
                issued: false,
                holds: false,
                collection_reserved: false,
                repayment: None,
                redeemed: false,
                burned: false,
                sale: None,
                pledge: None,
                payment: None,
                pledges: 0,
                payments: 0,
                noticed: false,
                forfeited: false,
                deal: None,
            });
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
    pub fn receive(&mut self, from: Role, message: Message, tip: u32) -> Result<Vec<Envelope>> {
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
            (Role::Originator, Message::ReserveCollection { loan }) => {
                let l = self.loan(loan)?;
                // A fund that offered the bond for sale or pledged it does not hold it and
                // leaves collection to whoever does.
                if !l.sale.as_ref().is_some_and(|s| s.terms.seller_id == me)
                    && l.open_pledge().is_none()
                {
                    l.collection_reserved = true;
                    return Ok(vec![Envelope {
                        from: role,
                        to: Role::Originator,
                        message: Message::CollectionReserved { loan },
                    }]);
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
                l.terms.validate_repayment(&note, burn_serial)?;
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
                ensure!(
                    sale.buyer_id == me
                        && sale.bond == terms.bond()
                        && sale.stablecoin_faucet_id == terms.cash,
                    "invalid sale offer"
                );
                let l = self.remember(terms, since.as_u32())?;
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
    pub fn bond_to_claim(&self) -> Option<Word> {
        self.loans.iter().find(|l| l.claimable).map(|l| l.terms.id)
    }
    pub async fn claim_bond(&mut self, net: &mut Net, id: Word) -> Result<Done> {
        let l = self.loan(id)?;
        let note = l.terms.bond_note(l.serial);
        net.take_credit_note("claim-bond", id, &mut self.wallet.actor, &note, &[])
            .await?;
        let l = self.loan(id)?;
        l.claimable = false;
        l.holds = true;
        Ok(Done::Confirmed("Bond claimed.".into()))
    }
    pub async fn accept_repayment(&mut self, net: &mut Net, id: Word) -> Result<Done> {
        let me = self.wallet.id();
        let l = self.loan(id)?;
        let payment = l
            .repayment
            .as_ref()
            .context("SCD has not delivered a repayment")?;
        let note = net
            .private_note(NoteId::from_raw(payment.id), &payment.details)
            .await?;
        l.terms.validate_repayment(&note, payment.burn_serial)?;
        let burn = burn_note(me, l.terms.bond(), payment.burn_serial)?;
        net.take_credit_note(
            "accept-repayment",
            id,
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
        price: u64,
    ) -> Result<(Done, Vec<Envelope>)> {
        let me = self.wallet.id();
        let role = self.wallet.role;
        let l = self.loan(id)?;
        ensure!(
            !l.reserved_for_collection(),
            "The bond is reserved for repayment collection."
        );
        let terms = l.terms;
        let sale = BondSale {
            seller_id: me,
            buyer_id: buyer.1,
            bond: terms.bond(),
            stablecoin_faucet_id: terms.cash,
            price: AssetAmount::new(price)?,
            salt: miden_protocol::Hasher::hash_double_word(&[
                l.serial,
                Word::from([7u32, 0, 0, 0]),
            ]),
        };
        let note = net
            .post_loan_note("offer-sale", id, &mut self.wallet.actor, &sale.sale_note()?)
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
    pub async fn buy(&mut self, net: &mut Net, id: Word) -> Result<Done> {
        let sale = self.loan(id)?.sale.as_ref().context("no sale offer")?;
        let note = sale.note.clone().context("sale note has not confirmed")?;
        let payment = sale.terms.expected_payment_note()?;
        net.take_credit_note("buy-bond", id, &mut self.wallet.actor, &note, &[payment])
            .await?;
        let l = self.loan(id)?;
        l.holds = true;
        l.sale.as_mut().context("missing sale")?.filled = true;
        Ok(Done::Confirmed("Bond purchased.".into()))
    }
    /// The terms of a pledge as the pool's notes derive from them.
    fn pledge_terms(
        &self,
        l: &Loan,
        loan: u64,
        accept_by: u32,
        round: u32,
    ) -> Result<pool::Pledge> {
        Ok(pool::Pledge {
            depositor: self.wallet.id(),
            pool: self.pool.context("this demo has no lending pool")?,
            bond: l.terms.bond(),
            stablecoin_faucet_id: l.terms.cash,
            loan: AssetAmount::new(loan)?,
            accept_by,
            salt: l.salt(8, round),
        })
    }

    fn release_terms(
        &self,
        l: &Loan,
        amount: u64,
        reclaim_at: u32,
        round: u32,
    ) -> Result<pool::Release> {
        Ok(pool::Release {
            payer: self.wallet.id(),
            pool: self.pool.context("this demo has no lending pool")?,
            bond: l.terms.bond(),
            stablecoin_faucet_id: l.terms.cash,
            payment: AssetAmount::new(amount)?,
            reclaim_at,
            salt: l.salt(9, round),
        })
    }

    fn known(&self, id: Word) -> Result<&Loan> {
        self.loans
            .iter()
            .find(|l| l.terms.id == id)
            .context("unknown fund offer")
    }

    /// Hand the bond to the lending pool for a loan of `amount`, in a public note the network
    /// executes through `accept_by`, and tell the other fund what it needs to buy the bond from
    /// the pool should this fund not redeem it.
    pub async fn pledge(
        &mut self,
        net: &mut Net,
        id: Word,
        amount: u64,
        accept_by: u32,
    ) -> Result<(Done, Vec<Envelope>)> {
        let role = self.wallet.role;
        let other = self.other.context("the fund knows no other fund")?;
        let pool = self.pool.context("this demo has no lending pool")?;
        let l = self.known(id)?;
        let notice = |since: u32| Envelope {
            from: role,
            to: other,
            message: Message::PledgeNotice {
                terms: l.terms,
                since: since.into(),
            },
        };
        let done = || Done::Confirmed("Bond pledged to the lending pool.".into());
        // the same request again, after a restart that lost only its acknowledgement
        if let Some(known) = l.open_pledge()
            && known.loan == amount
            && known.accept_by == accept_by
        {
            return Ok((done(), vec![notice(known.posted)]));
        }
        ensure!(
            l.open_pledge().is_none() && l.open_payment().is_none(),
            "The bond is already with the lending pool."
        );
        ensure!(
            !l.reserved_for_collection(),
            "The bond is reserved for repayment collection."
        );
        let round = l.pledges + 1;
        let terms = self.pledge_terms(l, amount, accept_by, round)?;
        let (note, block) = net
            .post_network_note(
                &format!("pledge-bond-{round}"),
                id,
                &mut self.wallet.actor,
                &terms.deposit_note()?,
                pool,
            )
            .await?;
        let l = self.loan(id)?;
        l.holds = false;
        l.pledges = round;
        l.pledge = Some(Pledge {
            round,
            loan: amount,
            accept_by,
            salt: terms.salt,
            note,
            posted: block.as_u32(),
            lent: false,
            loan_claimed: false,
            deadline: 0,
            redemption: 0,
            refusal: None,
            closed: false,
        });
        let l = self.known(id)?;
        let envelope = Envelope {
            from: role,
            to: other,
            message: Message::PledgeNotice {
                terms: l.terms,
                since: block,
            },
        };
        Ok((done(), vec![envelope]))
    }

    /// Pay the lending pool `amount` for the bond, in a public note the network executes until
    /// `reclaim_at`: the redemption of this fund's own pledge, or a purchase from the deadline
    /// on. `label` is the action, which keys the journal.
    pub async fn pay_pool(
        &mut self,
        net: &mut Net,
        id: Word,
        amount: u64,
        reclaim_at: u32,
        label: &str,
    ) -> Result<Done> {
        let pool = self.pool.context("this demo has no lending pool")?;
        let l = self.known(id)?;
        let done = || Done::Confirmed("Payment sent to the lending pool.".into());
        if let Some(known) = l.open_payment()
            && known.amount == amount
            && known.reclaim_at == reclaim_at
        {
            return Ok(done());
        }
        ensure!(
            l.open_payment().is_none(),
            "A payment to the lending pool for this bond is already under way."
        );
        let round = l.payments + 1;
        let terms = self.release_terms(l, amount, reclaim_at, round)?;
        let (note, block) = net
            .post_network_note(
                &format!("{label}-{round}"),
                id,
                &mut self.wallet.actor,
                &terms.release_note()?,
                pool,
            )
            .await?;
        let l = self.loan(id)?;
        let redeems = l.open_pledge().is_some();
        l.payments = round;
        l.payment = Some(PoolPayment {
            round,
            amount,
            reclaim_at,
            salt: terms.salt,
            note,
            posted: block.as_u32(),
            released: false,
            refusal: None,
            closed: false,
            redeems,
        });
        Ok(done())
    }

    /// The loan on which the fund can now receive something from the pool or take something
    /// back, as of its last look at the chain.
    pub fn pool_step(&self) -> Option<Word> {
        self.loans
            .iter()
            .find(|l| l.pool_step(self.tip).is_some())
            .map(|l| l.terms.id)
    }

    /// Receive what the pool sent for this loan, or take back what it did not accept: the loan
    /// it paid out, the bond it released, a pledge after `accept_by`, a payment after
    /// `reclaim_at`. Each is a public note that names this fund and nobody else.
    pub async fn collect_from_pool(&mut self, net: &mut Net, id: Word) -> Result<Done> {
        let tip = net.tip().await?.as_u32();
        let l = self.known(id)?;
        let step = l
            .pool_step(tip)
            .context("Nothing from the lending pool is waiting for this fund.")?;
        let (label, note, message) = match step {
            PoolStep::Loan => {
                let p = l.open_pledge().context("missing pledge")?;
                let terms = self.pledge_terms(l, p.loan, p.accept_by, p.round)?;
                (
                    format!("claim-pool-loan-{}", p.round),
                    terms.loan_note()?,
                    "The loan from the lending pool arrived.",
                )
            }
            PoolStep::Pledge => {
                let p = l.open_pledge().context("missing pledge")?;
                (
                    format!("reclaim-pledge-{}", p.round),
                    p.note.clone(),
                    "The lending pool did not lend. The bond is back with the fund.",
                )
            }
            PoolStep::Bond => {
                let q = l.open_payment().context("missing payment")?;
                let terms = self.release_terms(l, q.amount, q.reclaim_at, q.round)?;
                (
                    format!("take-pool-bond-{}", q.round),
                    terms.return_note()?,
                    "The bond arrived from the lending pool.",
                )
            }
            PoolStep::Payment => {
                let q = l.open_payment().context("missing payment")?;
                (
                    format!("reclaim-pool-payment-{}", q.round),
                    q.note.clone(),
                    "The lending pool did not accept the payment. It is back with the fund.",
                )
            }
        };
        net.take_credit_note(&label, id, &mut self.wallet.actor, &note, &[])
            .await?;
        let l = self.loan(id)?;
        match step {
            PoolStep::Loan => l.pledge.as_mut().context("missing pledge")?.loan_claimed = true,
            PoolStep::Pledge => l.pledge.as_mut().context("missing pledge")?.closed = true,
            PoolStep::Bond | PoolStep::Payment => {
                l.payment.as_mut().context("missing payment")?.closed = true;
            }
        }
        Ok(Done::Confirmed(message.into()))
    }

    /// Read the pool's public state and follow this fund's pledges and payments.
    async fn observe_pool(&mut self, net: &Net, tip: u32) -> Result<()> {
        let Some(pool_id) = self.pool else {
            return Ok(());
        };
        let me = self.wallet.id();
        // Until the provisioner has deployed the pool it has no public state: the fund then
        // shows no pool, and everything else of it works.
        let Some(account) = net.deployed(pool_id).await? else {
            self.pool_state = None;
            self.tip = tip;
            return Ok(());
        };
        let terms = PoolTerms::of(&account)?;
        let block_seconds = match net.block_seconds().await {
            Ok(seconds) => seconds,
            Err(_) => self.pool_state.and_then(|state| state.block_seconds),
        };
        self.pool_state = Some(PoolState {
            terms,
            balance: account
                .vault()
                .get_balance(miden_protocol::asset::AssetId::new_fungible(
                    terms.stablecoin_faucet_id,
                ))?
                .as_u64(),
            block_seconds,
        });
        for index in 0..self.loans.len() {
            let l = &self.loans[index];
            let deal = pool::deal(&account, l.terms.bond())?;
            let mut pledge = l.pledge.clone();
            let mut payment = l.payment.clone();
            let first = l.first;
            // a fund that holds the bond again, or pledged it again, has not lost it
            let mut forfeited = l.forfeited && !l.holds && l.open_pledge().is_none();
            // the payment first: whether the fund took the bond out itself decides below
            if let Some(q) = payment.as_mut().filter(|q| !q.closed) {
                if !q.released {
                    match net.credit_spender(&q.note, q.posted.into()).await? {
                        Some(spender) if spender == pool_id => {
                            q.released = true;
                            q.refusal = None;
                        }
                        Some(_) => q.closed = true,
                        None => q.refusal = net.network_refusal(q.note.id()).await,
                    }
                }
                if q.released {
                    let note = self
                        .release_terms(l, q.amount, q.reclaim_at, q.round)?
                        .return_note()?;
                    q.closed = net
                        .spent_at(note.nullifier(), first.into())
                        .await?
                        .is_some();
                }
            }
            if let Some(p) = pledge.as_mut().filter(|p| !p.closed) {
                if !p.lent {
                    match net.credit_spender(&p.note, p.posted.into()).await? {
                        Some(spender) if spender == pool_id => {
                            p.lent = true;
                            p.refusal = None;
                            // the pool recorded what it decided: the deadline and the amount
                            let recorded = deal.filter(|deal| deal.depositor == me);
                            p.deadline = recorded.map_or(0, |deal| deal.deadline);
                            p.redemption = match recorded {
                                Some(deal) => deal.redemption.as_u64(),
                                None => terms.redemption(AssetAmount::new(p.loan)?)?.as_u64(),
                            };
                        }
                        // the fund took its pledge back, possibly just before a restart
                        Some(_) => p.closed = true,
                        None => p.refusal = net.network_refusal(p.note.id()).await,
                    }
                }
                if p.lent && !p.loan_claimed {
                    let note = self
                        .pledge_terms(l, p.loan, p.accept_by, p.round)?
                        .loan_note()?;
                    p.loan_claimed = net
                        .spent_at(note.nullifier(), first.into())
                        .await?
                        .is_some();
                }
                // the bond left the pool: redeemed, or bought by somebody from the deadline on
                if p.lent && p.loan_claimed && deal.is_none_or(|deal| deal.depositor != me) {
                    p.closed = true;
                    // unless this fund's own payment took the bond out, somebody bought it
                    forfeited = !payment
                        .as_ref()
                        .is_some_and(|q| q.released && q.posted >= p.posted);
                }
            }
            let l = &mut self.loans[index];
            l.deal = deal;
            l.forfeited = forfeited;
            l.pledge = pledge;
            l.payment = payment;
        }
        self.tip = tip;
        Ok(())
    }

    /// The lending pool as the fund last read it.
    fn pool_view(&self) -> Option<PoolView> {
        let state = self.pool_state?;
        Some(PoolView {
            account: self.pool?.to_hex(),
            balance: state.balance,
            term: state.terms.term,
            fee: state.terms.fee,
            max_loan: state.terms.max_loan,
            block: self.tip,
            block_seconds: state.block_seconds,
        })
    }

    /// Where a loan's bond is on its way through the pool, if it is.
    fn pool_deal_view(&self, l: &Loan) -> Option<PoolDealView> {
        let me = self.wallet.id();
        let tip = self.tip;
        let seconds = |until: u32| {
            let per_block = self.pool_state?.block_seconds?;
            Some(u64::from(until.saturating_sub(tip)) * u64::from(per_block))
        };
        let refused = |refusal: &Option<String>| {
            let detail = refusal.clone()?;
            let (code, reason) = pool_refusal(&detail);
            Some((code, reason.to_owned(), detail))
        };
        let next = l.pool_step(tip).map(PoolStep::name);
        let deal = |deal: Deal, mine: bool, loan: Option<u64>| PoolDealView {
            state: "pledged",
            mine,
            loan,
            redemption: Some(deal.redemption.as_u64()),
            deadline: Some(deal.deadline),
            deadline_passed: tip >= deal.deadline,
            seconds_left: seconds(deal.deadline),
            next,
            ..PoolDealView::default()
        };
        if let Some(q) = l.open_payment() {
            let mine = q.redeems;
            let base = match l.deal {
                Some(held) => deal(held, mine, l.open_pledge().map(|p| p.loan)),
                None => PoolDealView {
                    mine,
                    redemption: Some(q.amount),
                    next,
                    ..PoolDealView::default()
                },
            };
            let refusal = refused(&q.refusal);
            return Some(PoolDealView {
                state: if q.released {
                    "released"
                } else if refusal.is_some() {
                    "payment-refused"
                } else {
                    "paying"
                },
                reason_code: refusal.as_ref().map(|(code, ..)| *code),
                reason: refusal.as_ref().map(|(_, reason, _)| reason.clone()),
                detail: refusal.map(|(.., detail)| detail),
                returns_at: (!q.released).then_some(q.reclaim_at),
                returns_in_seconds: seconds(q.reclaim_at).filter(|_| !q.released),
                ..base
            });
        }
        if let Some(p) = l.open_pledge() {
            if p.lent {
                let held = l.deal.filter(|held| held.depositor == me);
                return Some(PoolDealView {
                    loan_to_claim: !p.loan_claimed,
                    ..match held {
                        Some(held) => deal(held, true, Some(p.loan)),
                        None => PoolDealView {
                            state: "pledged",
                            mine: true,
                            loan: Some(p.loan),
                            redemption: Some(p.redemption),
                            deadline: Some(p.deadline).filter(|deadline| *deadline > 0),
                            deadline_passed: p.deadline > 0 && tip >= p.deadline,
                            seconds_left: seconds(p.deadline).filter(|_| p.deadline > 0),
                            next,
                            ..PoolDealView::default()
                        },
                    }
                });
            }
            let refusal = refused(&p.refusal);
            return Some(PoolDealView {
                state: if refusal.is_some() {
                    "pledge-refused"
                } else {
                    "pledging"
                },
                mine: true,
                loan: Some(p.loan),
                reason_code: refusal.as_ref().map(|(code, ..)| *code),
                reason: refusal.as_ref().map(|(_, reason, _)| reason.clone()),
                detail: refusal.map(|(.., detail)| detail),
                returns_at: Some(p.accept_by),
                returns_in_seconds: seconds(p.accept_by),
                next,
                ..PoolDealView::default()
            });
        }
        // the other fund pledged the bond, and the pool holds it
        l.deal
            .filter(|held| held.depositor != me && !l.holds)
            .map(|held| deal(held, false, None))
    }

    pub async fn observe(&mut self, net: &Net, tip: u32) -> Result<()> {
        let me = self.wallet.id();
        let wallet = self.wallet.actor.account().await?;
        let faucet = net.public_account(self.faucet).await?;
        for l in &mut self.loans {
            let asset = Asset::from(l.terms.bond());
            l.holds = wallet.vault().get(asset.id()) == Some(asset);
            let status = bond_status(&faucet, l.terms.bond().to_value_word())?;
            l.issued = status != "not issued";
            l.burned = status == "burned";
            if let Some(escrow) = &l.escrow {
                if !l.issued && !l.reclaimed {
                    l.reclaimed = net.credit_spender(escrow, l.first.into()).await? == Some(me);
                }
                if l.issued && !l.redeemed && !l.burned {
                    let note = l.terms.bond_note(l.serial);
                    l.claimable = !net.rpc().get_notes_by_id(&[note.id()]).await?.is_empty()
                        && net
                            .spent_at(note.nullifier(), l.first.into())
                            .await?
                            .is_none();
                }
            }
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
                let (code, status) = if sold {
                    ("sold", "Bond sold.")
                } else if l.forfeited && !l.holds {
                    (
                        "pool-forfeited",
                        "Not redeemed by the deadline. The lending pool sold the bond.",
                    )
                } else if l.burned {
                    ("burned", "Bond burned.")
                } else if l.redeemed {
                    ("repaid", "Repayment collected.")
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
                    } else if l.burned {
                        "repaid"
                    } else if l.reclaimed || code == "pool-notice" {
                        "closed"
                    } else {
                        "open"
                    },
                    ..bond_terms_view(&l.terms)?
                })
            })
            .collect::<Result<_>>()?;
        let mut view = self.wallet.view(faucet, loans).await?;
        view.pool = self.pool_view();
        Ok(view)
    }
}

#[cfg(test)]
mod tests {
    use drex_credit::pool::{Pledge as PoolPledge, Release};
    use miden_protocol::testing::account_id::{
        ACCOUNT_ID_PUBLIC_FUNGIBLE_FAUCET, ACCOUNT_ID_REGULAR_PUBLIC_ACCOUNT_IMMUTABLE_CODE,
        ACCOUNT_ID_SENDER,
    };

    use super::{super::messages::test_proposal, *};

    fn account(id: u128) -> AccountId {
        AccountId::try_from(id).unwrap()
    }

    /// A loan the fund holds the bond of, as it saves it.
    fn loan() -> Loan {
        let proposal = test_proposal();
        let fund = account(ACCOUNT_ID_SENDER);
        let terms = proposal
            .offer(
                fund,
                &proposal.mint_request(Word::from([1u32, 3, 2, 5])).unwrap(),
            )
            .unwrap();
        Loan {
            terms,
            serial: Word::from([7u32, 7, 7, 7]),
            escrow: None,
            first: 3,
            cancelled: false,
            reclaimed: false,
            claimable: false,
            issued: true,
            holds: true,
            collection_reserved: false,
            repayment: None,
            redeemed: false,
            burned: false,
            sale: None,
            pledge: None,
            payment: None,
            pledges: 0,
            payments: 0,
            noticed: false,
            forfeited: false,
            deal: None,
        }
    }

    fn pool() -> AccountId {
        account(ACCOUNT_ID_REGULAR_PUBLIC_ACCOUNT_IMMUTABLE_CODE)
    }

    fn pledge(l: &Loan, round: u32, accept_by: u32) -> Pledge {
        let terms = PoolPledge {
            depositor: l.terms.creditor_id,
            pool: pool(),
            bond: l.terms.bond(),
            stablecoin_faucet_id: account(ACCOUNT_ID_PUBLIC_FUNGIBLE_FAUCET),
            loan: AssetAmount::new(800).unwrap(),
            accept_by,
            salt: l.salt(8, round),
        };
        Pledge {
            round,
            loan: 800,
            accept_by,
            salt: terms.salt,
            note: terms.deposit_note().unwrap(),
            posted: 100,
            lent: false,
            loan_claimed: false,
            deadline: 0,
            redemption: 0,
            refusal: None,
            closed: false,
        }
    }

    fn payment(l: &Loan, round: u32, reclaim_at: u32) -> PoolPayment {
        let terms = Release {
            payer: l.terms.creditor_id,
            pool: pool(),
            bond: l.terms.bond(),
            stablecoin_faucet_id: account(ACCOUNT_ID_PUBLIC_FUNGIBLE_FAUCET),
            payment: AssetAmount::new(816).unwrap(),
            reclaim_at,
            salt: l.salt(9, round),
        };
        PoolPayment {
            round,
            amount: 816,
            reclaim_at,
            salt: terms.salt,
            note: terms.release_note().unwrap(),
            posted: 110,
            released: false,
            refusal: None,
            closed: false,
            redeems: false,
        }
    }

    #[test]
    fn a_fund_takes_from_the_pool_what_is_due_and_nothing_before() {
        let mut l = loan();
        assert_eq!(l.pool_step(1000), None);

        // a pledge the pool has not executed returns only from `accept_by` on
        l.pledge = Some(pledge(&l, 1, 115));
        assert_eq!(l.pool_step(114), None);
        assert_eq!(l.pool_step(115), Some(PoolStep::Pledge));
        // once the pool lent, the fund receives the loan, whatever the height
        l.pledge.as_mut().unwrap().lent = true;
        assert_eq!(l.pool_step(101), Some(PoolStep::Loan));
        assert_eq!(l.pool_step(500), Some(PoolStep::Loan));
        l.pledge.as_mut().unwrap().loan_claimed = true;
        assert_eq!(l.pool_step(500), None);

        // a payment the pool has not executed returns from `reclaim_at` on, and a released
        // bond is received at once
        l.payment = Some(payment(&l, 1, 125));
        assert_eq!(l.pool_step(124), None);
        assert_eq!(l.pool_step(125), Some(PoolStep::Payment));
        l.payment.as_mut().unwrap().released = true;
        assert_eq!(l.pool_step(111), Some(PoolStep::Bond));
        l.payment.as_mut().unwrap().closed = true;
        l.pledge.as_mut().unwrap().closed = true;
        assert_eq!(l.pool_step(1000), None);
        assert!(l.open_pledge().is_none() && l.open_payment().is_none());
        assert_eq!(
            [
                PoolStep::Loan,
                PoolStep::Pledge,
                PoolStep::Bond,
                PoolStep::Payment
            ]
            .map(PoolStep::name),
            ["loan", "pledge", "bond", "payment"]
        );
    }

    /// The notes of a pledge and of a payment derive from what the fund saved, so a backend
    /// that restarts finds the notes it posted. Each round has notes of its own.
    #[test]
    fn a_pledge_and_a_payment_survive_a_restart_with_the_same_notes() -> Result<()> {
        let mut l = loan();
        l.pledge = Some(Pledge {
            lent: true,
            deadline: 121,
            redemption: 816,
            refusal: Some("an earlier attempt failed".into()),
            ..pledge(&l, 1, 115)
        });
        l.payment = Some(payment(&l, 2, 125));
        (l.pledges, l.payments, l.noticed) = (1, 2, true);
        let saved = serde_json::to_value(vec![&l])?;
        let [restored]: [Loan; 1] = serde_json::from_value::<Vec<Loan>>(saved.clone())?
            .try_into()
            .ok()
            .context("one loan")?;
        assert_eq!(serde_json::to_value(vec![&restored])?, saved);
        let (before, after) = (
            l.pledge.as_ref().unwrap(),
            restored.pledge.as_ref().unwrap(),
        );
        assert_eq!(after.note.id(), before.note.id());
        assert_eq!(
            (
                after.round,
                after.loan,
                after.accept_by,
                after.deadline,
                after.redemption
            ),
            (1, 800, 115, 121, 816)
        );
        assert!(after.lent && !after.closed);
        assert_eq!(
            restored.payment.as_ref().unwrap().note.id(),
            l.payment.as_ref().unwrap().note.id()
        );
        assert_eq!(
            (restored.pledges, restored.payments, restored.noticed),
            (1, 2, true)
        );
        // the deal is read from the chain again, never from the file
        assert!(restored.deal.is_none());
        assert_eq!(restored.salt(8, 1), l.salt(8, 1));
        assert_ne!(l.salt(8, 1), l.salt(8, 2));
        assert_ne!(l.salt(8, 1), l.salt(9, 1));
        assert_ne!(pledge(&l, 1, 115).note.id(), pledge(&l, 2, 115).note.id());

        // a loan saved before there was a pool has none of this
        let mut old = saved;
        for field in [
            "pledge",
            "payment",
            "pledges",
            "payments",
            "noticed",
            "forfeited",
        ] {
            old[0].as_object_mut().context("a loan")?.remove(field);
        }
        let [old]: [Loan; 1] = serde_json::from_value::<Vec<Loan>>(old)?
            .try_into()
            .ok()
            .context("one loan")?;
        assert!(old.pledge.is_none() && old.payment.is_none() && !old.noticed);
        assert_eq!((old.pledges, old.payments), (0, 0));
        Ok(())
    }

    #[test]
    fn a_refusal_of_the_pool_is_told_in_the_words_of_a_desk() {
        let code = |message: &str| {
            let code = miden_protocol::errors::MasmError::new(message.to_owned())
                .code()
                .as_canonical_u64();
            format!("transaction failed: assertion failed with error code: {code}")
        };
        for (error, expected) in [
            (pool::ERR_LOAN_ABOVE_MAX, "lends less"),
            (
                pool::ERR_ONLY_DEPOSITOR_BEFORE_DEADLINE,
                "Until the deadline",
            ),
            (
                pool::ERR_REDEMPTION_UNDERPAID,
                "less than the loan and the fee",
            ),
            (pool::ERR_NO_DEAL, "no longer holds"),
            (pool::ERR_BOND_ALREADY_PLEDGED, "already holds"),
            (pool::ERR_COLLATERAL_FAUCET, "only CCBs of this originator"),
            (ERR_ACCOUNT_IS_BLOCKED, "blocked"),
            (
                ERR_TRANSFER_EXCEEDS_UNRESTRICTED_BALANCE,
                "too little available",
            ),
        ] {
            // the network names an assertion by its message or only by its code
            assert!(pool_refusal(error).1.contains(expected), "{error}");
            assert!(pool_refusal(&code(error)).1.contains(expected), "{error}");
        }
        assert_eq!(pool_refusal("the vault holds too little").0, "other");
        assert_eq!(pool_refusal(ERR_ACCOUNT_IS_BLOCKED).0, "account-blocked");
        // a desk's business view shows the reason: none of the ledger's words
        for error in [
            pool::ERR_LOAN_ABOVE_MAX,
            ERR_ACCOUNT_IS_BLOCKED,
            "anything else",
        ] {
            let text = pool_refusal(error).1.to_lowercase();
            for banned in ["note", "chain", "transaction", "vault", "faucet"] {
                assert!(!text.contains(banned), "{text}");
            }
        }
    }
}
