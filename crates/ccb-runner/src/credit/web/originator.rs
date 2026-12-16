//! SCD proposes a loan, chooses its fund, signs issuance and routes repayment to the settled holder.
use super::{
    super::Net,
    Action, Request,
    authority::BLOCKS_PER_READ,
    bonds::Position,
    codec::{from_hex, to_hex, wire, wire_opt},
    messages::{Envelope, Message, Role},
    views::{BondOrder, BondView, LoanView, PartyView, SyncView},
    wallet::Done,
};
use crate::ledger::Actor;
use anyhow::{Context, Result, bail, ensure};
use drex_atomic_ccb::cash::issuer_public_key;
use drex_credit::{
    bond::{self, BondState, Control, TRANSFER_EXPIRATION},
    issuance::{Offer, Proposal, burn_note, repayment_target},
    tracker::{NoteKind, Tracker, Whereabouts},
};
use miden_protocol::{
    Hasher, Word, account::AccountId, asset::AssetAmount, crypto::ecdh::ecgfp5::SecretKey,
    note::Note,
};
use miden_standards::account::policies::TokenRestrictionManager;
use serde::{Deserialize, Serialize};

#[derive(Deserialize, Serialize)]
struct Loan {
    #[serde(with = "wire")]
    terms: Proposal,
    #[serde(with = "wire_opt")]
    mint: Option<Note>,
    #[serde(with = "wire_opt")]
    offer: Option<Offer>,
    #[serde(with = "wire_opt")]
    escrow: Option<Note>,
    #[serde(with = "wire_opt")]
    repayment: Option<Note>,
    authorized: bool,
    reserved: bool,
    cancelled: bool,
    reclaimed: bool,
    cancel_sent: bool,
    /// Last holder sent a collection request (the repayment itself in older checkpoints).
    delivered: Option<Role>,
    #[serde(default)]
    ready: Option<Role>,
    #[serde(default)]
    position: Position,
    #[serde(default)]
    orders: Vec<BondOrder>,
    #[serde(skip, default = "not_issued")]
    bond_status: &'static str,
}
fn not_issued() -> &'static str {
    "not issued"
}

impl Loan {
    fn seize_after(&self) -> Option<u32> {
        let order = self.orders.last()?;
        (self.position.frozen && order.action == Action::FreezeBond.name())
            .then(|| order.block.saturating_add(TRANSFER_EXPIRATION))
    }
}
pub(super) struct Originator {
    pub actor: Actor,
    pub nft_faucet: AccountId,
    stablecoin: AccountId,
    bond_key: SecretKey,
    ledger: Tracker,
    first: u32,
    pub directory: Vec<(Role, AccountId)>,
    /// The lending pool, which can hold a bond and is no role: it gets no message.
    pool: Option<AccountId>,
    loans: Vec<Loan>,
}
impl Originator {
    pub fn new(
        actor: Actor,
        nft_faucet: AccountId,
        stablecoin: AccountId,
        bond_key: SecretKey,
        first: u32,
    ) -> Self {
        Self {
            actor,
            nft_faucet,
            stablecoin,
            bond_key,
            ledger: Tracker::new(nft_faucet, first),
            first,
            directory: vec![],
            pool: None,
            loans: vec![],
        }
    }
    pub fn know(&mut self, directory: Vec<(Role, AccountId)>) {
        for (_, id) in &directory {
            self.ledger.know(*id);
        }
        self.directory = directory;
    }
    /// Tell the originator of the lending pool, so that its ledger names it.
    pub fn know_pool(&mut self, pool: Option<AccountId>) {
        if let Some(pool) = pool {
            self.ledger.know(pool);
        }
        self.pool = pool;
    }
    fn loan(&mut self, id: Word) -> Result<&mut Loan> {
        self.loans
            .iter_mut()
            .find(|l| l.terms.id == id)
            .context("unknown proposal")
    }
    pub fn save(&self) -> Result<serde_json::Value> {
        Ok(serde_json::json!({"loans":self.loans,"ledger":to_hex(&self.ledger)}))
    }
    pub fn restore(&mut self, mut saved: serde_json::Value) -> Result<()> {
        let ledger: Tracker = from_hex(saved["ledger"].as_str().context("missing bond tracker")?)?;
        ensure!(
            ledger.faucet() == self.nft_faucet,
            "bond tracker belongs to another faucet"
        );
        self.ledger = ledger;
        self.loans = serde_json::from_value(saved["loans"].take())?;
        Ok(())
    }
    pub fn propose(
        &mut self,
        borrower: AccountId,
        principal: u64,
        interest_percent: u8,
    ) -> Result<(Done, Vec<Envelope>)> {
        let terms = Proposal {
            id: rand::random(),
            borrower,
            faucet: self.nft_faucet,
            cash: self.stablecoin,
            principal: AssetAmount::new(principal)?,
            interest_percent,
            salt: rand::random(),
            private_seed: rand::random(),
        };
        terms.repayment_amount()?;
        self.loans.push(Loan {
            terms,
            mint: None,
            offer: None,
            escrow: None,
            repayment: None,
            authorized: false,
            reserved: false,
            cancelled: false,
            reclaimed: false,
            cancel_sent: false,
            delivered: None,
            ready: None,
            position: Position::default(),
            orders: vec![],
            bond_status: not_issued(),
        });
        Ok((
            Done::Confirmed("Terms sent to the borrower.".into()),
            vec![Envelope {
                from: Role::Originator,
                to: Role::Borrower,
                message: Message::Terms { terms },
            }],
        ))
    }
    pub fn offer(&mut self, id: Word, fund: (Role, AccountId)) -> Result<(Done, Vec<Envelope>)> {
        let l = self.loan(id)?;
        ensure!(
            l.authorized && !l.cancelled,
            "authorization is not available"
        );
        let terms = l
            .terms
            .offer(fund.1, l.mint.as_ref().context("missing authorization")?)?;
        ensure!(
            l.offer.is_none_or(|prev| prev == terms),
            "loan already offered to another fund"
        );
        l.offer = Some(terms);
        Ok((
            Done::Confirmed(format!("Offer sent to {}.", fund.0.label())),
            vec![Envelope {
                from: Role::Originator,
                to: fund.0,
                message: Message::Funding { terms },
            }],
        ))
    }
    pub fn receive(&mut self, from: Role, message: Message) -> Result<Vec<Envelope>> {
        match (from, message) {
            (Role::Borrower, Message::Acceptance { loan, note }) => {
                let l = self.loan(loan)?;
                l.terms.mint_storage(&note)?;
                ensure!(
                    l.mint.as_ref().is_none_or(|known| known.id() == note.id()),
                    "conflicting authorization for this proposal"
                );
                l.mint = Some(note);
            }
            (Role::Creditor | Role::Investor, Message::Escrow { loan, note }) => {
                ensure!(
                    self.role_of(note.metadata().sender()) == Some(from),
                    "unexpected escrow sender"
                );
                let l = self.loan(loan)?;
                let offer = l.offer.context("loan has no selected fund")?;
                offer.validate_escrow(&note)?;
                ensure!(
                    note.has_attachments(),
                    "escrow has no stablecoin attachment"
                );
                let payout = offer.bond_note(note.recipient().serial_num());
                if let Some(prev) = &l.escrow {
                    ensure!(prev.id() == note.id(), "conflicting escrow");
                    return Ok(vec![]);
                }
                l.escrow = Some(note);
                self.ledger.expect(&payout);
            }
            (
                Role::Borrower,
                Message::Repayment {
                    loan,
                    note,
                    burn_serial,
                },
            ) => {
                let l = self.loan(loan)?;
                let original = l.offer.context("missing confirmed offer")?.bond();
                let (bond, height) = repayment_target(&note)?;
                if l.position.superseded(original, bond) {
                    return Ok(vec![]); // late handoff for a confiscated token
                }
                let expected = l
                    .terms
                    .repayment_for(l.position.current(original), height)?;
                ensure!(
                    l.terms.burn_serial() == burn_serial
                        && note.has_attachments()
                        && drex_credit::terms::same_details(&expected, note.header()),
                    "unexpected repayment"
                );
                if let Some(prev) = &l.repayment {
                    ensure!(prev.id() == note.id(), "conflicting repayment");
                }
                l.repayment = Some(note);
            }
            (Role::Creditor | Role::Investor, Message::CollectionReserved { loan, bond }) => {
                let l = self
                    .loans
                    .iter()
                    .find(|l| l.terms.id == loan)
                    .context("unknown proposal")?;
                let offer = l.offer.context("loan has no selected fund")?;
                if l.delivered == Some(from)
                    && l.position.current(offer.bond()).to_value_word() == bond
                    && let Whereabouts::Held(holder) = self.ledger.whereabouts(bond)
                    && self.role_of(holder) == Some(from)
                {
                    // Settle rechecks the restriction, holder and nullifier before
                    // releasing private details. A freeze can interrupt this exchange.
                    self.loan(loan)?.ready = Some(from);
                }
            }
            (_, other) => bail!("unexpected {} from {}", other.kind(), from.name()),
        }
        Ok(vec![])
    }
    pub async fn issue(&mut self, net: &mut Net, id: Word) -> Result<Done> {
        let l = self.loan(id)?;
        ensure!(!l.cancelled && !l.reclaimed, "loan closed before issuance");
        let (terms, offer, mint, escrow) = (
            l.terms,
            l.offer.context("loan has no fund")?,
            l.mint.clone().context("missing authorization")?,
            l.escrow.clone().context("missing escrow")?,
        );
        let receipt = net
            .issue_credit(&mut self.actor, &terms, &offer, &mint, &escrow)
            .await?;
        self.loan(id)?.bond_status = "issued";
        Ok(Done::Confirmed(format!(
            "Bond and principal issued in block {}.",
            receipt.block
        )))
    }
    /// Catch up before signing. In particular a fill proved before the freeze may
    /// already have paid a holder and put the CCB into its public BURN note.
    async fn check_order(&mut self, net: &Net, id: Word, request: &Request) -> Result<()> {
        let tip = net.tip().await?.as_u32();
        self.observe(net, tip).await?;
        ensure!(
            self.ledger.next_block() > net.tip().await?.as_u32(),
            "catching up the CCB tracker"
        );
        let view = self.view()?;
        let loan = view.loan(&id.to_hex()).context("unknown loan")?;
        loan.check_control(request.action, request.target, tip)
            .map_err(anyhow::Error::msg)?;
        if request.action == Action::SeizeBond {
            let first = self.first;
            let l = self.loan(id)?;
            if let Some(note) = &l.repayment {
                let spender = net.credit_spender(note, first.into()).await?;
                ensure!(
                    spender.is_none_or(|a| a == l.terms.borrower),
                    "the repayment was already collected"
                );
            }
        }
        Ok(())
    }

    pub async fn control(
        &mut self,
        net: &mut Net,
        request: &Request,
    ) -> Result<(Done, Vec<Envelope>)> {
        ensure!(request.actor == Role::Originator, "only SCD controls CCBs");
        let id = request.loan.context("missing loan")?;
        // A restart after submission must reconstruct the original decision, even
        // when public storage already contains its result.
        if !request.journal_exists(&net.dir, self.actor.id) {
            self.check_order(net, id, request).await?;
        }
        let loan = self.loan(id)?;
        ensure!(request.round == loan.orders.len() + 1, "stale CCB decision");
        let terms = loan.offer.context("missing offer")?;
        let bond = loan.position.current(terms.bond());
        let mut delivery = None;
        let (control, expected) = match request.action {
            Action::FreezeBond => (Control::Freeze, bond),
            Action::UnfreezeBond => (Control::Unfreeze, bond),
            Action::SeizeBond => {
                let target = request.target.context("missing replacement fund")?;
                let (_, fund) = self
                    .directory
                    .iter()
                    .find(|(role, _)| *role == target && super::FUNDS.contains(role))
                    .context("unknown replacement fund")?;
                let seed = request.seizure_seed.context("missing replacement seed")?;
                let salt = Hasher::hash_double_word(&[seed, bond.to_value_word()]);
                let next = TokenRestrictionManager::replacement_token(
                    self.nft_faucet,
                    bond.id().asset_class(),
                    salt,
                );
                let serial = Hasher::hash_double_word(&[seed, next.to_value_word()]);
                let (_, note) = delivery.insert((target, bond::delivery(next, *fund, serial)?));
                (
                    Control::Seize {
                        salt,
                        delivery: note,
                    },
                    next,
                )
            }
            _ => bail!("invalid CCB decision"),
        };
        let block = net
            .control_bond(&request.bond_label(), id, &mut self.actor, bond, control)
            .await?;
        let faucet = net.public_account(self.nft_faucet).await?;
        let state = BondState::read(&faucet, terms.bond())?;
        ensure!(
            state.current == expected && state.frozen == (request.action == Action::FreezeBond),
            "faucet did not confirm the requested CCB change"
        );
        let mut out = vec![];
        if let Some((target, note)) = delivery {
            self.ledger.expect(&note);
            out.push(Envelope {
                from: Role::Originator,
                to: target,
                message: Message::Replacement { terms, note },
            });
        }
        let loan = self.loan(id)?;
        loan.bond_status = loan.position.update(&faucet, terms.bond())?;
        if bond != expected {
            loan.repayment = None;
            loan.delivered = None;
            loan.ready = None;
        }
        loan.orders.push(BondOrder {
            action: request.action.name().into(),
            block,
            token: bond.to_value_word().to_hex(),
            replacement: (bond != expected).then(|| expected.to_value_word().to_hex()),
            target: request.target,
        });
        Ok((
            Done::Confirmed(format!(
                "{} confirmed in block {block}.",
                request.action.label()
            )),
            out,
        ))
    }

    pub async fn observe(&mut self, net: &Net, tip: u32) -> Result<SyncView> {
        let faucet = net.public_account(self.nft_faucet).await?;
        ensure!(
            issuer_public_key(&faucet)? == self.bond_key.public_key(),
            "unexpected bond tracking key"
        );
        for l in &mut self.loans {
            if let Some(offer) = l.offer {
                l.bond_status = l.position.update(&faucet, offer.bond())?;
            }
            if l.bond_status != "not issued" {
                continue;
            }
            if let Some(n) = &l.mint {
                net.rpc().get_note_by_id(n.id()).await?;
                let spender = net.credit_spender(n, self.first.into()).await?;
                l.cancelled = spender == Some(l.terms.borrower);
                l.authorized = spender.is_none();
            }
            if let Some(n) = &l.escrow {
                net.rpc().get_note_by_id(n.id()).await?;
                let spender = net.credit_spender(n, self.first.into()).await?;
                l.reclaimed = spender == Some(n.metadata().sender());
                l.reserved = spender.is_none();
            }
        }
        let next = self.ledger.next_block();
        for height in next..=tip.min(next.saturating_add(BLOCKS_PER_READ - 1)) {
            self.ledger.read_block(
                height,
                net.block(height.into()).await?.body(),
                &self.bond_key,
            )?;
        }
        Ok(SyncView::scanned(self.first, self.ledger.next_block(), tip))
    }
    /// A fund can reply to an earlier request just after it regains the bond. A retry
    /// lets refresh catch the tracker up and record the current recipient in settle.
    pub async fn collection_ready(
        &self,
        net: &Net,
        from: Role,
        loan: Word,
        bond: Word,
    ) -> Result<bool> {
        let Some(l) = self.loans.iter().find(|l| l.terms.id == loan) else {
            return Ok(true); // receive reports the unknown proposal
        };
        let (Some(offer), Some(note)) = (l.offer, &l.repayment) else {
            return Ok(true);
        };
        if l.position.current(offer.bond()).to_value_word() != bond {
            return Ok(false);
        }
        let unspent = Self::repayment_unspent(net, self.first, note).await?;
        ensure!(
            self.ledger.next_block() > net.tip().await?.as_u32(),
            "catching up the bond tracker"
        );
        if unspent
            && let Whereabouts::Held(holder) = self.ledger.whereabouts(bond)
            && self.role_of(holder) == Some(from)
        {
            ensure!(
                l.delivered == Some(from),
                "reconciling collection recipient"
            );
        }
        Ok(unspent)
    }

    async fn repayment_unspent(net: &Net, first: u32, note: &Note) -> Result<bool> {
        net.rpc().get_note_by_id(note.id()).await?;
        Ok(net
            .spent_at(note.nullifier(), first.into())
            .await?
            .is_none())
    }

    /// Called after scanning. Unsettled sale and delivery notes have no current wallet holder.
    pub async fn settle(&mut self, net: &mut Net) -> Result<Vec<Envelope>> {
        if self.ledger.next_block() <= net.tip().await?.as_u32() {
            return Ok(vec![]);
        }
        let mut out = Vec::new();
        for l in &mut self.loans {
            let role_of = |account: AccountId| {
                self.directory
                    .iter()
                    .find(|(_, id)| *id == account)
                    .map(|(role, _)| *role)
                    .context("holder is not enrolled")
            };
            if l.cancelled
                && !l.cancel_sent
                && let Some(offer) = l.offer
            {
                out.push(Envelope {
                    from: Role::Originator,
                    to: role_of(offer.creditor_id)?,
                    message: Message::Cancelled { loan: l.terms.id },
                });
            }
            let Some(offer) = l.offer else { continue };
            let bond = l.position.current(offer.bond());
            let item = bond.to_value_word();
            match self.ledger.whereabouts(item) {
                // The pool holds the bond as collateral and collects nothing: it gets no
                // message, and a repayment waits until a fund holds the bond again.
                Whereabouts::Held(id) if self.pool == Some(id) => {}
                Whereabouts::Held(id) if l.repayment.is_some() && !l.position.frozen => {
                    let role = role_of(id)?;
                    if l.delivered != Some(role) || l.ready == Some(role) {
                        let note = l.repayment.as_ref().context("missing repayment")?;
                        if repayment_target(note)?.0 == bond
                            && Self::repayment_unspent(net, self.first, note).await?
                        {
                            let loan = l.terms.id;
                            out.push(Envelope {
                                from: Role::Originator,
                                to: role,
                                message: if l.delivered == Some(role) {
                                    Message::Repayment {
                                        loan,
                                        note: note.clone(),
                                        burn_serial: l.terms.burn_serial(),
                                    }
                                } else {
                                    Message::ReserveCollection { loan, bond: item }
                                },
                            });
                        }
                    }
                }
                Whereabouts::InNote(record) if record.kind == NoteKind::Burn => {
                    let burn = burn_note(record.sender, bond, l.terms.burn_serial())?;
                    ensure!(burn.id() == record.note, "unexpected BURN note for bond");
                    net.take_credit_note("burn-bond", l.terms.id, &mut self.actor, &burn, &[])
                        .await?;
                }
                _ => {}
            }
        }
        Ok(out)
    }
    pub fn enqueued(&mut self, out: &[Envelope]) -> Result<()> {
        for e in out {
            match &e.message {
                Message::ReserveCollection { loan, .. } => self.loan(*loan)?.delivered = Some(e.to),
                Message::Repayment { loan, .. } => self.loan(*loan)?.ready = None,
                Message::Cancelled { loan } => self.loan(*loan)?.cancel_sent = true,
                _ => {}
            }
        }
        Ok(())
    }
    fn role_of(&self, account: AccountId) -> Option<Role> {
        self.directory
            .iter()
            .find(|(_, id)| *id == account)
            .map(|(role, _)| *role)
    }

    /// Where the bond of these terms is, by the originator's ledger.
    fn bond(&self, item: Word) -> BondView {
        let of = |state, account: AccountId, block| BondView {
            state,
            account: Some(account.to_hex()),
            role: self.role_of(account),
            pool: self.pool == Some(account),
            block,
            ..BondView::default()
        };
        let last = self.ledger.last_consumed(item);
        let last_block = last.and_then(|note| note.consumed).map(|(block, _)| block);
        match self.ledger.whereabouts(item) {
            Whereabouts::Unknown => BondView {
                state: "not-issued",
                ..BondView::default()
            },
            Whereabouts::Held(account) => of("held", account, last_block),
            // the account that returned the bond to the faucet
            Whereabouts::Burned => match last {
                Some(note) => of("burned", note.sender, last_block),
                None => BondView {
                    state: "burned",
                    ..BondView::default()
                },
            },
            Whereabouts::InNote(note) if note.sender == self.nft_faucet => BondView {
                state: "awaiting-claim",
                to_account: note.target.map(|account| account.to_hex()),
                to_role: note.target.and_then(|account| self.role_of(account)),
                block: Some(note.created),
                ..BondView::default()
            },
            Whereabouts::InNote(note) => {
                // A fund pledges a bond in a public note of the pool's own script. Every
                // other note of a script the ledger does not know is private.
                let to_pool = self.pool.is_some() && note.kind == NoteKind::Other && !note.private;
                let state = match note.kind {
                    NoteKind::Burn => "returning",
                    NoteKind::P2id => "in-transit",
                    NoteKind::Other if to_pool => "to-pool",
                    NoteKind::Swap | NoteKind::Other | NoteKind::BlindedPayment => "offered",
                };
                let to = note.target.filter(|_| note.kind == NoteKind::P2id);
                BondView {
                    to_account: to.map(|account| account.to_hex()),
                    to_role: to.and_then(|account| self.role_of(account)),
                    ..of(state, note.sender, Some(note.created))
                }
            }
        }
    }

    pub fn view(&self) -> Result<PartyView> {
        let loans = self
            .loans
            .iter()
            .map(|l| {
                let bond = l
                    .offer
                    .map(|offer| self.bond(l.position.current(offer.bond()).to_value_word()))
                    .unwrap_or(BondView {
                        state: "not-issued",
                        ..BondView::default()
                    });
                let (code, status) = if l.bond_status == "burned" {
                    ("burned", "Bond burned after collection.")
                } else if l.position.frozen && bond.state != "returning" {
                    (
                        "bond-frozen",
                        "CCB frozen. Transfers and collection are paused.",
                    )
                } else if l.bond_status == "issued" {
                    match bond.state {
                        "held" if bond.pool => ("pledged", "Bond held by the lending pool."),
                        "held" => ("funded", "Bond held by the fund."),
                        "to-pool" => ("pledging", "Bond on its way to the lending pool."),
                        "in-transit" if bond.pool => {
                            ("leaving-pool", "Bond on its way from the lending pool.")
                        }
                        "offered" | "in-transit" => {
                            ("changing-hands", "Bond transfer in progress.")
                        }
                        "returning" => ("repaid", "Repayment collected."),
                        "awaiting-claim" if l.position.generation() > 0 => {
                            ("replacement-issued", "Replacement CCB issued.")
                        }
                        _ => ("issued", "Bond and principal issued."),
                    }
                } else if l.reclaimed {
                    ("reclaimed", "Fund reclaimed its principal.")
                } else if l.cancelled {
                    ("cancelled", "Borrower cancelled authorization.")
                } else if l.reserved {
                    (
                        "reserved",
                        "Principal reserved. Awaiting automatic issuance.",
                    )
                } else if l.offer.is_some() {
                    ("offered", "Waiting for the fund to reserve principal.")
                } else if l.authorized {
                    ("authorized", "Authorized. Choose a fund.")
                } else {
                    ("proposed", "Waiting for borrower authorization.")
                };
                Ok(LoanView {
                    accepted: Some(l.authorized || l.bond_status != "not issued"),
                    offered: l.offer.is_some(),
                    escrowed: l.reserved,
                    cancelled: l.cancelled,
                    reclaimed: l.reclaimed,
                    creditor: l.offer.map(|o| o.creditor_id.to_hex()).unwrap_or_default(),
                    mint_sent: l.bond_status != "not issued",
                    bond_status: Some(l.bond_status),
                    bond_frozen: l.position.frozen,
                    bond_generation: l.position.generation(),
                    bond_orders: l.orders.clone(),
                    seize_after: l.seize_after(),
                    stage: if l.bond_status == "burned" {
                        "repaid"
                    } else if l.bond_status == "issued" {
                        "issued"
                    } else if l.cancelled || l.reclaimed {
                        "closed"
                    } else {
                        "proposed"
                    },
                    bond: Some(bond),
                    status: status.into(),
                    status_code: code,
                    ..terms_view(&l.terms)?
                })
            })
            .collect::<Result<_>>()?;
        Ok(PartyView {
            account: self.actor.id.to_hex(),
            loans,
            ..PartyView::default()
        })
    }
}
pub(super) fn terms_view(t: &Proposal) -> Result<LoanView> {
    let principal = t.principal.as_u64();
    let repayment = t.repayment_amount()?.as_u64();
    Ok(LoanView {
        id: t.id.to_hex(),
        borrower: Some(t.borrower.to_hex()),
        principal,
        interest_percent: t.interest_percent,
        interest: repayment - principal,
        repayment,
        ..LoanView::default()
    })
}
pub(super) fn bond_terms_view(t: &Offer) -> Result<LoanView> {
    let principal = t.principal.as_u64();
    let repayment = t.repayment_amount()?.as_u64();
    Ok(LoanView {
        id: t.id.to_hex(),
        creditor: t.creditor_id.to_hex(),
        principal,
        interest_percent: t.interest_percent,
        interest: repayment - principal,
        repayment,
        ..LoanView::default()
    })
}
