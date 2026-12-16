//! The credit flow as a demo that web pages drive one step at a time, one page per role.
//!
//! One process plays every party and holds all of their keys, exactly as the runner does. The
//! roles are still separate in code: each one is a struct in its own module that owns its
//! wallet, its SDK store and what it knows. A role learns from a counterparty only through a
//! [`messages::Message`], which the [`Desk`] hands from the sender to the recipient, and from
//! the chain. That hand-over is where the peer messaging goes when each role runs in its own
//! process.
//!
//! Nothing is scripted. The originator proposes loans with any terms, and an action is valid
//! whenever the role that takes it has seen what it needs. Every action that changes the chain
//! is a real transaction, executed by a single worker, one at a time.
//!
//! Between actions the worker keeps every role current: every few seconds it runs each role's
//! SDK client sync and lets the role look at the chain, so a note created at one desk shows at
//! the desk that waits for it without anyone asking. The same worker executes the actions, so a
//! sync never runs while a transaction of the same client is in flight.
//!
//! The shared service restores its active scenario and transaction journal after restart.

mod advanced;
mod authority;
mod bonds;
mod borrower;
mod checkpoint;
mod codec;
mod enroll;
mod fund;
mod messages;
mod originator;
mod pooldesk;
mod role;
mod transport;
mod views;
mod wallet;

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use super::issuance::scd_account;
use anyhow::{Context, Result, bail};
use axum::{
    Json, Router,
    extract::{Path as UrlPath, Query, State},
    http::StatusCode,
    routing::{get, post},
};
use drex_atomic_ccb::cash::new_issuer_key;
use drex_participant::{ApiError, bootstrap::create_wallet};
use miden_protocol::{
    Word,
    account::{AccountId, AccountType},
};
use miden_standards::note::EncryptedAssetsIssuerKey;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::{
    runtime::Handle,
    sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel},
    sync::oneshot,
};

use self::{
    authority::Authority,
    borrower::Borrower,
    fund::Fund,
    messages::{Delivered, Envelope, Message, Role},
    originator::Originator,
    views::{AuthorityView, PartyView, Phase, Snapshot, SyncView},
    wallet::{Done, Wallet},
};
pub use self::{
    enroll::{bootstrap, provision},
    pooldesk::{pool_token, serve_pool},
    role::{call, check_forgery, serve},
};
use super::record;
use super::{Event, Net, Stablecoin};
use crate::files::private_dir;

/// How long the worker waits for an action before it syncs every role again.
const SYNC_INTERVAL: Duration = Duration::from_secs(3);
/// Back off a failed automatic operation while other loans and wallets can still make progress.
const AUTO_RETRY: Duration = Duration::from_secs(90);
/// The most one mint or one loan moves.
const MAX_AMOUNT: u64 = 1_000_000_000;

pub struct Config {
    pub rpc: String,
    /// Private directory containing the active scenario and prior runs.
    pub state: PathBuf,
    /// The USDCx distributor's account file, which funds every wallet with the fee asset.
    pub funding_account: PathBuf,
    /// The stablecoins the issuer mints to each account holder when a scenario starts.
    pub starting: Starting,
}

#[derive(Clone, Copy, Debug)]
pub struct Starting {
    pub creditor: u64,
    pub investor: u64,
    pub borrower: u64,
    pub holder: u64,
    /// The stablecoins the lending pool starts with, where the demo has one.
    pub pool: u64,
}

// ACTIONS
// ================================================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Action {
    ProposeLoan,
    OfferLoan,
    CancelRequest,
    ReclaimEscrow,
    ClaimBond,
    IssueBond,
    FreezeBond,
    UnfreezeBond,
    SeizeBond,
    AcceptTerms,
    TakeLoan,
    Repay,
    ReclaimRepayment,
    FundLoan,
    AcceptRepayment,
    OfferSale,
    BuyBond,
    /// Hand the bond to the lending pool for a loan.
    PledgeBond,
    /// Pay the pool the loan and its fee and take the bond back.
    RedeemBond,
    /// Buy a bond another fund pledged, from the pool's deadline on.
    BuyFromPool,
    /// Receive what the pool sent, or take back what it did not accept.
    CollectFromPool,
    Pay,
    Claim,
    /// The wallet consumes the notes addressed to its account by itself. The default.
    AutoClaim,
    /// The wallet consumes them only when its holder asks.
    ManualClaim,
    Mint,
    Block,
    Unblock,
    Freeze,
    Unfreeze,
    Confiscate,
    Remint,
    Decrypt,
    StopDecrypting,
    Reset,
}

/// The roles with a wallet that holds stablecoins.
const HOLDERS: [Role; 5] = [
    Role::Creditor,
    Role::Investor,
    Role::Borrower,
    Role::Holder,
    Role::Recovery,
];
const FUNDS: [Role; 2] = [Role::Creditor, Role::Investor];

impl Action {
    pub const ALL: [Self; 35] = [
        Self::ProposeLoan,
        Self::OfferLoan,
        Self::CancelRequest,
        Self::ReclaimEscrow,
        Self::ClaimBond,
        Self::IssueBond,
        Self::FreezeBond,
        Self::UnfreezeBond,
        Self::SeizeBond,
        Self::AcceptTerms,
        Self::TakeLoan,
        Self::Repay,
        Self::ReclaimRepayment,
        Self::FundLoan,
        Self::AcceptRepayment,
        Self::OfferSale,
        Self::BuyBond,
        Self::PledgeBond,
        Self::RedeemBond,
        Self::BuyFromPool,
        Self::CollectFromPool,
        Self::Pay,
        Self::Claim,
        Self::AutoClaim,
        Self::ManualClaim,
        Self::Mint,
        Self::Block,
        Self::Unblock,
        Self::Freeze,
        Self::Unfreeze,
        Self::Confiscate,
        Self::Remint,
        Self::Decrypt,
        Self::StopDecrypting,
        Self::Reset,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::ProposeLoan => "propose-loan",
            Self::OfferLoan => "offer-loan",
            Self::CancelRequest => "cancel-request",
            Self::ReclaimEscrow => "reclaim-escrow",
            Self::ClaimBond => "claim-bond",
            Self::IssueBond => "issue-bond",
            Self::FreezeBond => "freeze-bond",
            Self::UnfreezeBond => "unfreeze-bond",
            Self::SeizeBond => "seize-bond",
            Self::AcceptTerms => "accept-terms",
            Self::TakeLoan => "take-loan",
            Self::Repay => "repay",
            Self::ReclaimRepayment => "reclaim-repayment",
            Self::FundLoan => "fund-loan",
            Self::AcceptRepayment => "accept-repayment",
            Self::OfferSale => "offer-sale",
            Self::BuyBond => "buy-bond",
            Self::PledgeBond => "pledge-bond",
            Self::RedeemBond => "redeem-bond",
            Self::BuyFromPool => "buy-from-pool",
            Self::CollectFromPool => "collect-from-pool",
            Self::Pay => "pay",
            Self::Claim => "claim",
            Self::AutoClaim => "auto-claim",
            Self::ManualClaim => "manual-claim",
            Self::Mint => "mint",
            Self::Block => "block",
            Self::Unblock => "unblock",
            Self::Freeze => "freeze",
            Self::Unfreeze => "unfreeze",
            Self::Confiscate => "confiscate",
            Self::Remint => "remint",
            Self::Decrypt => "decrypt",
            Self::StopDecrypting => "stop-decrypting",
            Self::Reset => "reset",
        }
    }

    /// The roles that can take the action. The `actor` parameter chooses among several.
    fn actors(self) -> &'static [Role] {
        match self {
            Self::ProposeLoan
            | Self::OfferLoan
            | Self::IssueBond
            | Self::FreezeBond
            | Self::UnfreezeBond
            | Self::SeizeBond => &[Role::Originator],
            Self::AcceptTerms
            | Self::CancelRequest
            | Self::TakeLoan
            | Self::Repay
            | Self::ReclaimRepayment => &[Role::Borrower],
            Self::FundLoan
            | Self::ClaimBond
            | Self::ReclaimEscrow
            | Self::AcceptRepayment
            | Self::OfferSale
            | Self::BuyBond
            | Self::PledgeBond
            | Self::RedeemBond
            | Self::BuyFromPool
            | Self::CollectFromPool => &FUNDS,
            Self::Pay | Self::Claim | Self::AutoClaim | Self::ManualClaim => &HOLDERS,
            Self::Mint
            | Self::Block
            | Self::Unblock
            | Self::Freeze
            | Self::Unfreeze
            | Self::Confiscate
            | Self::Remint
            | Self::Decrypt
            | Self::StopDecrypting => &[Role::Authority],
            Self::Reset => &[],
        }
    }

    /// Whether the action is about one loan.
    fn on_loan(self) -> bool {
        matches!(
            self,
            Self::IssueBond
                | Self::FreezeBond
                | Self::UnfreezeBond
                | Self::SeizeBond
                | Self::ReclaimRepayment
                | Self::OfferLoan
                | Self::CancelRequest
                | Self::ReclaimEscrow
                | Self::ClaimBond
                | Self::AcceptTerms
                | Self::TakeLoan
                | Self::Repay
                | Self::FundLoan
                | Self::AcceptRepayment
                | Self::OfferSale
                | Self::BuyBond
                | Self::PledgeBond
                | Self::RedeemBond
                | Self::BuyFromPool
                | Self::CollectFromPool
        )
    }

    fn label(self) -> &'static str {
        match self {
            Self::ProposeLoan => "Propose a loan",
            Self::IssueBond => "Issue",
            Self::FreezeBond => "Freeze CCB",
            Self::UnfreezeBond => "Unfreeze CCB",
            Self::SeizeBond => "Seize and replace CCB",
            Self::OfferLoan => "Offer loan",
            Self::CancelRequest => "Cancel request",
            Self::ReclaimEscrow => "Reclaim escrow",
            Self::ClaimBond => "Claim bond",
            Self::AcceptTerms => "Accept the terms",
            Self::TakeLoan => "Take the loan",
            Self::Repay => "Repay",
            Self::ReclaimRepayment => "Recover repayment",
            Self::FundLoan => "Fund the loan",
            Self::AcceptRepayment => "Accept the repayment",
            Self::OfferSale => "Offer the bond for sale",
            Self::BuyBond => "Buy the bond",
            Self::PledgeBond => "Borrow against the bond",
            Self::RedeemBond => "Redeem the bond",
            Self::BuyFromPool => "Buy the bond from the pool",
            Self::CollectFromPool => "Receive from the lending pool",
            Self::Pay => "Send stablecoins",
            Self::Claim => "Claim received notes",
            Self::AutoClaim => "Claim automatically",
            Self::ManualClaim => "Claim by hand",
            Self::Mint => "Mint",
            Self::Block => "Block",
            Self::Unblock => "Unblock",
            Self::Freeze => "Freeze",
            Self::Unfreeze => "Unfreeze",
            Self::Confiscate => "Confiscate",
            Self::Remint => "Re-mint to the recovery account",
            Self::Decrypt => "Decrypt everything",
            Self::StopDecrypting => "Stop decrypting",
            Self::Reset => "Start a fresh scenario",
        }
    }

    /// What the action does.
    fn summary(self) -> &'static str {
        match self {
            Self::ProposeLoan => "Send private terms to the borrower.",
            Self::AcceptTerms => "Authorize the loan by publishing a private MINT_ON_PAYMENT note.",
            Self::OfferLoan => "Send the selected fund the terms and commitments it can verify.",
            Self::FundLoan => "Reserve the principal in a private ESCROW note.",
            Self::IssueBond => "Sign one transaction to deliver the bond and principal.",
            Self::FreezeBond => "Pause transfers and collection for this CCB.",
            Self::UnfreezeBond => "Allow transfers and collection again.",
            Self::SeizeBond => {
                "Permanently disable the frozen CCB and deliver its replacement to the other fund."
            }
            Self::ClaimBond => "Receive the original or replacement bond from SCD.",
            Self::ReclaimRepayment => {
                "Return the unpaid cash before submitting a payment for the replacement CCB."
            }
            Self::CancelRequest => "Spend the authorization to cancel the request.",
            Self::ReclaimEscrow => "Return the reserved principal to this fund.",
            Self::TakeLoan => "Claim the principal from the issuance transaction.",
            Self::Repay => "Send the sealed repayment note to SCD for delivery to the bondholder.",
            Self::AcceptRepayment => {
                "Collect principal and interest and return the bond for SCD to burn."
            }
            Self::OfferSale => {
                "Puts the bond into a private SWAP note that asks for the price, and sends the \
                 other fund the amounts of the loan off-chain."
            }
            Self::BuyBond => {
                "Fills the sale note: takes the bond and pays the price to the seller in a \
                 private note."
            }
            Self::PledgeBond => {
                "Puts the bond into a public note for the lending pool, a network account \
                 without a key. The network executes it: the pool takes the bond and pays the \
                 loan in one transaction. The pledge, the loan and the deadline are public."
            }
            Self::RedeemBond => {
                "Pays the loan and the pool's fee in a public note. The network executes it: \
                 the pool takes the payment and sends the bond back."
            }
            Self::BuyFromPool => {
                "Pays the pool what the fund that pledged the bond owes, in a public note. From \
                 the deadline on the pool sends the bond to whoever pays that."
            }
            Self::CollectFromPool => {
                "Consumes the public note the pool created for this fund, or takes back a note \
                 the pool did not accept in time."
            }
            Self::Pay => {
                "Sends stablecoins in a private P2ID note. The faucet's send policy decides \
                 whether it executes."
            }
            Self::Claim => "Consumes the notes addressed to this account.",
            Self::AutoClaim => {
                "From now on this account consumes the notes addressed to it by itself: mints, \
                 payments and, for the borrower, the loan note."
            }
            Self::ManualClaim => {
                "From now on this account consumes the notes addressed to it only when asked."
            }
            Self::Mint => "Has the faucet mint stablecoins into a public note for an account.",
            Self::Block => "Puts an account on the faucet's blocklist.",
            Self::Unblock => "Takes an account off the blocklist.",
            Self::Freeze => "Temporarily freezes part of an account's stablecoin balance.",
            Self::Unfreeze => "Releases an amount from the account's frozen balance.",
            Self::Confiscate => {
                "Marks part of an account's balance as confiscated. It leaves the token supply."
            }
            Self::Remint => "Mints a confiscated amount to the recovery account.",
            Self::Decrypt => {
                "Opens every private stablecoin note with the issuer's key, from the first block \
                 to the chain tip and from then on in every new block, and keeps a balance per \
                 account."
            }
            Self::StopDecrypting => {
                "Discards the balances the issuer worked out. It keeps reading blocks without \
                 opening their private notes."
            }
            Self::Reset => {
                "Creates new accounts and faucets on the same chain. The current scenario is \
                 discarded."
            }
        }
    }

    /// The action with its parameters, if the role that takes it can take it now.
    fn request(self, snapshot: &Snapshot, params: &Params) -> Result<Request, String> {
        if self == Self::Reset {
            return Ok(Request::new(self, Role::Originator));
        }
        match snapshot.phase {
            Phase::Ready => {}
            Phase::Provisioning => {
                return Err("The demo accounts are still being provisioned.".into());
            }
            Phase::Failed => {
                return Err("This scenario could not be provisioned. Start a fresh one.".into());
            }
        }
        let role = |name: &Option<String>, among: &[Role], what: &str| -> Result<Role, String> {
            let name = match (name, among) {
                (Some(name), _) => name,
                (None, [only]) => return Ok(*only),
                (None, _) => return Err(format!("{} needs the parameter `{what}`.", self.name())),
            };
            Role::parse(name)
                .filter(|role| among.contains(role))
                .ok_or_else(|| format!("`{name}` cannot be the {what} of {}.", self.name()))
        };
        let actor = role(&params.actor, self.actors(), "actor")?;
        let mut request = Request::new(self, actor);
        let party = snapshot.party(actor);
        let balance = party.and_then(|party| party.balance).unwrap_or(0);
        // What the account can spend: what it holds, less what the issuer froze or confiscated.
        // A desk shows it as "Available". Without the faucet's record, what it holds.
        let restricted = party.and_then(|party| party.restrictions);
        let available = party.and_then(PartyView::available).unwrap_or(balance);
        let amount = |given: Option<u64>, what: &str, most: u64| match given {
            Some(amount) if (1..=most).contains(&amount) => Ok(amount),
            Some(amount) => Err(format!(
                "The {what} must be between 1 and {most}, not {amount}."
            )),
            None => Err(format!("{} needs the parameter `{what}`.", self.name())),
        };
        let needs = |condition: bool, otherwise: &str| match condition {
            true => Ok(()),
            false => Err(otherwise.to_owned()),
        };
        let holds = |needed: u64, what: &str| {
            needs(
                available >= needed,
                &match restricted {
                    Some(_) if available != balance => format!(
                        "{} has {available} stablecoins available of the {balance} it holds, \
                         and the {what} is {needed}.",
                        actor.label()
                    ),
                    _ => format!(
                        "{} holds {balance} stablecoins and the {what} is {needed}.",
                        actor.label()
                    ),
                },
            )
        };

        let loan = if self.on_loan() {
            let id = params
                .loan
                .as_deref()
                .ok_or_else(|| format!("{} needs the parameter `loan`.", self.name()))?;
            request.loan = Some(Word::try_from(id).map_err(|_| "Not a loan ID.".to_owned())?);
            Some(
                party
                    .and_then(|party| party.loan(id))
                    .ok_or_else(|| format!("{} knows no loan {id}.", actor.label()))?,
            )
        } else {
            None
        };

        let sync = snapshot.sync.get(&actor);
        let tip = sync.map_or(0, |s| s.block);
        if let Some(loan) = loan
            && matches!(
                self,
                Self::ClaimBond
                    | Self::Repay
                    | Self::AcceptRepayment
                    | Self::OfferSale
                    | Self::BuyBond
                    | Self::PledgeBond
                    | Self::RedeemBond
                    | Self::BuyFromPool
            )
        {
            needs(!loan.bond_frozen, "SCD has frozen this CCB.")?;
            request.round = loan.bond_generation;
        }
        match (self, loan) {
            (Self::ProposeLoan, _) => {
                request.amount = amount(params.principal, "principal", MAX_AMOUNT)?;
                request.percent = match params.interest_percent {
                    Some(percent) if percent <= 100 => percent,
                    Some(_) => return Err("The interest is at most 100 percent.".into()),
                    None => return Err("propose-loan needs `interestPercent`.".into()),
                };
                // the demo has one borrower
                role(&params.borrower, &[Role::Borrower], "borrower")?;
            }
            (Self::AcceptTerms, Some(loan)) => {
                needs(
                    loan.accepted != Some(true),
                    "The borrower already accepted these terms.",
                )?;
            }
            (Self::OfferLoan, Some(loan)) => {
                needs(
                    loan.accepted == Some(true) && !loan.cancelled && !loan.offered,
                    "The loan needs an available borrower authorization.",
                )?;
                request.target = Some(role(&params.creditor, &FUNDS, "creditor")?);
            }
            (Self::IssueBond, Some(loan)) => {
                needs(
                    loan.ready_to_issue(),
                    "Issuance needs an unspent authorization and funded escrow.",
                )?;
            }
            (Self::FreezeBond | Self::UnfreezeBond | Self::SeizeBond, Some(loan)) => {
                needs(
                    sync.is_some_and(|s| {
                        s.observed && s.error.is_none() && s.target.is_none_or(|t| t <= tip)
                    }),
                    "Wait for SCD to finish reading the chain.",
                )?;
                request.round = loan.bond_orders.len() + 1;
                needs(
                    params.decision.is_none_or(|n| n == request.round),
                    "The CCB has changed. Review the current decision.",
                )?;
                if self == Self::SeizeBond {
                    request.target = Some(role(&params.target, &FUNDS, "target")?);
                }
                loan.check_control(self, request.target, tip)?;
            }
            (Self::CancelRequest, Some(loan)) => needs(
                loan.accepted == Some(true) && !loan.loan_note_seen && !loan.cancelled,
                "Authorization is unavailable.",
            )?,
            (Self::ReclaimEscrow, Some(loan)) => needs(
                loan.escrowed && !loan.issue_note_seen && !loan.reclaimed,
                "Escrow is unavailable.",
            )?,
            (Self::ClaimBond, Some(loan)) => {
                needs(loan.bond_claimable, "No issued bond is available to claim.")?
            }
            (Self::FundLoan, Some(loan)) => {
                needs(
                    loan.offered
                        && loan.named_creditor
                        && !loan.issue_note_seen
                        && !loan.funded
                        && !loan.cancelled
                        && !loan.reclaimed,
                    "Offer is unavailable for funding.",
                )?;
                holds(loan.principal, "principal")?;
            }
            (Self::TakeLoan, Some(loan)) => {
                needs(!loan.drawn, "The borrower already took the loan.")?;
                needs(
                    loan.loan_note_seen,
                    "The borrower has not seen the loan note on-chain.",
                )?;
            }
            (Self::Repay, Some(loan)) => {
                needs(loan.drawn, "The borrower has not taken the loan.")?;
                needs(!loan.repaid, "The loan is already repaid.")?;
                needs(
                    !loan.repayment_pending,
                    "A repayment is already outstanding.",
                )?;
                request.deadline = tip.saturating_add(drex_credit::bond::TRANSFER_EXPIRATION);
                holds(loan.repayment, "repayment")?;
            }
            (Self::ReclaimRepayment, Some(loan)) => {
                needs(
                    loan.repayment_pending
                        && !loan.repaid
                        && loan.reclaim_at.is_some_and(|at| tip >= at),
                    "No superseded repayment can be recovered yet.",
                )?;
                request.round = loan.bond_generation;
            }
            (Self::AcceptRepayment, Some(loan)) => {
                needs(!loan.burned, "The bond is already burned.")?;
                needs(!loan.redeemed, "The repayment has already been collected.")?;
                needs(loan.holds_bond, "The fund does not hold the bond.")?;
                needs(
                    loan.repayment_seen,
                    "The fund has not received the repayment.",
                )?;
            }
            (Self::OfferSale, Some(loan)) => {
                needs(loan.holds_bond, "The fund does not hold the bond.")?;
                needs(loan.sale.is_none(), fund::ALREADY_LISTED)?;
                needs(
                    !loan.collection_reserved,
                    "The bond is reserved for repayment collection.",
                )?;
                request.amount =
                    amount(params.price.or(Some(loan.principal)), "price", MAX_AMOUNT)?;
                request.target = FUNDS.into_iter().find(|fund| *fund != actor);
            }
            (Self::BuyBond, Some(loan)) => {
                let sale = loan.sale.as_ref().filter(|sale| !sale.selling);
                let sale = sale.ok_or("Nobody offered this bond to the fund.")?;
                needs(!sale.filled, "The fund already bought this bond.")?;
                needs(
                    sale.on_chain,
                    "The fund has not seen the sale note on-chain.",
                )?;
                holds(sale.price, "price")?;
            }
            (Self::PledgeBond | Self::RedeemBond | Self::BuyFromPool, Some(loan)) => {
                let pool = party
                    .and_then(|party| party.pool.as_ref())
                    .ok_or("This demo has no lending pool.")?;
                request.deadline = pool.block + fund::POOL_PATIENCE;
                if self == Self::PledgeBond {
                    needs(loan.holds_bond, "The fund does not hold the bond.")?;
                    needs(
                        !loan.collection_reserved,
                        "The bond is reserved for repayment collection.",
                    )?;
                    needs(
                        !loan.redeemed && !loan.burned,
                        "The loan is already repaid.",
                    )?;
                    needs(
                        loan.pool.is_none(),
                        "The bond is already with the lending pool.",
                    )?;
                    let most = u64::from(pool.max_loan);
                    // by default 80 % of the principal, and no more than the pool lends
                    let default = (loan.principal * 80 / 100).clamp(1, most);
                    let asked = params.amount.unwrap_or(default);
                    needs(
                        (1..=most).contains(&asked),
                        &format!(
                            "The lending pool lends between 1 and {most} against one bond, not \
                             {asked}."
                        ),
                    )?;
                    needs(
                        asked <= pool.balance,
                        &format!(
                            "The lending pool holds {} stablecoins and cannot lend {asked}.",
                            pool.balance
                        ),
                    )?;
                    request.amount = asked;
                } else {
                    // the fund that pledged redeems before the deadline, and from the deadline
                    // on the other fund buys. A freeze that outlasted the pool's deadline
                    // moves the one the desks apply: see `fund::Hold`.
                    let redeems = self == Self::RedeemBond;
                    let [no_deal, wrong_side, what] = match redeems {
                        true => [
                            "The fund has no bond of this loan with the lending pool.",
                            "The deadline has passed. The bond now goes to whoever pays the \
                             lending pool.",
                            "redemption amount",
                        ],
                        false => [
                            "The lending pool holds no bond of this loan for another fund.",
                            "Until the deadline only the fund that pledged the bond can take it \
                             back.",
                            "price",
                        ],
                    };
                    let deal = loan
                        .pool
                        .as_ref()
                        .filter(|deal| deal.mine == redeems && deal.state == "pledged")
                        .ok_or(no_deal)?;
                    needs(deal.deadline_passed != redeems, wrong_side)?;
                    let redemption = deal
                        .redemption
                        .ok_or("The lending pool has not set the redemption amount yet.")?;
                    holds(redemption, what)?;
                    request.amount = redemption;
                }
            }
            (Self::CollectFromPool, Some(loan)) => needs(
                loan.pool.as_ref().is_some_and(|deal| deal.next.is_some()),
                "Nothing from the lending pool is waiting for this fund.",
            )?,
            (Self::Pay, _) => {
                holds(1, "least to send")?;
                request.amount = amount(params.amount, "amount", available)?;
                // without a target the payment goes to an account outside the demo
                if params.target.is_some() {
                    let target = role(&params.target, &HOLDERS, "target")?;
                    needs(target != actor, "An account cannot pay itself.")?;
                    needs(
                        actor.knows(target),
                        "A fund and the borrower do not pay each other directly. The \
                         originator stands between them.",
                    )?;
                    request.target = Some(target);
                }
            }
            (Self::Claim, _) => {
                needs(
                    party.is_some_and(|party| !party.unclaimed.is_empty()),
                    "No unclaimed note is addressed to this account.",
                )?;
            }
            (Self::AutoClaim | Self::ManualClaim, _) => {
                let automatic = party.and_then(|party| party.auto_claim) == Some(true);
                needs(
                    automatic != (self == Self::AutoClaim),
                    match automatic {
                        true => "This account already claims by itself.",
                        false => "This account already claims only when asked.",
                    },
                )?;
            }
            (Self::Mint, _) => {
                request.amount = amount(params.amount, "amount", MAX_AMOUNT)?;
                request.target = Some(role(&params.target, &HOLDERS, "target")?);
            }
            (Self::Block | Self::Unblock | Self::Freeze | Self::Unfreeze | Self::Confiscate, _) => {
                // The lending pool is an account holder like any other, and no role.
                let target = match params.target.as_deref() {
                    Some(views::POOL) => None,
                    _ => Some(role(&params.target, &HOLDERS, "target")?),
                };
                let customer = snapshot.authority.customer(target).ok_or(match target {
                    Some(_) => "The issuer does not know this account.",
                    None => "This demo has no lending pool.",
                })?;
                request.target = target;
                request.pool = target.is_none();
                match self {
                    Self::Block => needs(!customer.blocked, "The account is already blocked.")?,
                    Self::Unblock => needs(customer.blocked, "The account is not blocked.")?,
                    Self::Unfreeze => {
                        needs(
                            customer.frozen > 0,
                            "This account has no frozen stablecoins.",
                        )?;
                        request.amount = amount(params.amount, "amount", customer.frozen)?;
                    }
                    _ => {
                        if self == Self::Confiscate {
                            needs(
                                customer.blocked,
                                "Block the account first, so that its balance cannot change.",
                            )?;
                        }
                        // What the account holds: on-chain for a public account, and for a
                        // private one in the ledger the issuer keeps once it decrypts.
                        let tracking = &snapshot.authority.tracking;
                        let ledger = customer
                            .balance
                            .filter(|_| tracking.decrypting && tracking.caught_up)
                            .map(|balance| u64::try_from(balance).unwrap_or(0));
                        let held = customer.public_balance.or(ledger);
                        let unrestricted = |balance: u64| {
                            balance.saturating_sub(customer.frozen + customer.confiscated)
                        };
                        let most = match (self, held) {
                            (_, Some(balance)) if customer.public_balance.is_some() => {
                                unrestricted(balance)
                            }
                            // The faucet would confiscate any amount, also more than the
                            // account holds, and the re-mint would then create stablecoins.
                            (Self::Confiscate, Some(balance)) => unrestricted(balance),
                            (Self::Confiscate, None) => {
                                return Err("The authority does not know what this private \
                                            account holds. Decrypt the chain first and wait \
                                            until the ledger has caught up."
                                    .into());
                            }
                            // Freezing more than a private account holds is allowed: the
                            // faucet then also freezes what the account receives later.
                            _ => MAX_AMOUNT,
                        };
                        needs(
                            most > 0,
                            "All of the account's balance is already restricted.",
                        )?;
                        request.amount = amount(params.amount, "amount", most)?;
                    }
                }
            }
            (Self::Remint, _) => {
                let pending = snapshot.authority.pending_remint;
                needs(pending > 0, "Nothing is confiscated and not yet re-minted.")?;
                request.amount = amount(params.amount.or(Some(pending)), "amount", pending)?;
                request.target = Some(Role::Recovery);
            }
            (Self::Decrypt, _) => needs(
                !snapshot.authority.tracking.decrypting,
                "The authority already decrypts every block.",
            )?,
            (Self::StopDecrypting, _) => needs(
                snapshot.authority.tracking.decrypting,
                "The authority is not decrypting.",
            )?,
            _ => return Err(format!("{} cannot run.", self.name())),
        }
        Ok(request)
    }
}

/// The parameters of an action, from the query string.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Params {
    /// The role that takes the action, where several can.
    actor: Option<String>,
    /// The role the action addresses.
    target: Option<String>,
    loan: Option<String>,
    amount: Option<u64>,
    principal: Option<u64>,
    interest_percent: Option<u8>,
    creditor: Option<String>,
    borrower: Option<String>,
    price: Option<u64>,
    /// Forms carry the decision number they displayed when confirming a CCB order.
    decision: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Request {
    action: Action,
    /// Retain the origin of the step when its journal is reopened in another process.
    #[serde(default)]
    automatic: bool,
    actor: Role,
    target: Option<Role>,
    #[serde(with = "codec::wire_opt")]
    loan: Option<Word>,
    amount: u64,
    percent: u8,
    /// Generation of the CCB, or the next SCD decision number. Prevents a repeated
    /// freeze, sale, claim or repayment from reusing an earlier transaction.
    #[serde(default)]
    round: usize,
    /// Private entropy for the replacement and its delivery, saved before signing.
    #[serde(
        default,
        with = "codec::wire_opt",
        skip_serializing_if = "Option::is_none"
    )]
    seizure_seed: Option<Word>,
    /// The block through which the lending pool can accept what the action sends it. It is
    /// part of the note, and fixed here so that a restart posts the same note. For a
    /// repayment this is the block from which the borrower can reclaim the cash.
    #[serde(default)]
    deadline: u32,
    /// The exact pool submission or collection step this request is reconciling.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pool_operation: Option<fund::PoolOperation>,
    /// The issuer's action addresses the lending pool, which is no role.
    #[serde(default)]
    pool: bool,
}

impl Request {
    /// Allocate entropy only for a submitted seizure. Rendering the available
    /// actions is read-only, and retries use the saved request unchanged.
    fn for_submission(mut self) -> Self {
        if self.action == Action::SeizeBond {
            self.seizure_seed = Some(rand::random());
        }
        self
    }

    fn automatic(mut self) -> Self {
        self.automatic = true;
        self
    }

    fn bond_label(&self) -> String {
        let name = self.action.name();
        if self.round == 0 {
            name.into()
        } else {
            format!("{name}-{}", self.round)
        }
    }

    // The SDK journal is persisted before submission. An error before that point can be retried
    // as a fresh action. After submission only this exact request can resume the operation.
    fn journal_exists(&self, dir: &Path, actor: AccountId) -> bool {
        if let Some(operation) = self.pool_operation {
            return self.journal_exists_for(dir, actor, &operation.label(self.action));
        }
        let label = match self.action {
            Action::AcceptTerms => "authorize-loan",
            Action::IssueBond => "issue-credit",
            Action::PledgeBond
            | Action::RedeemBond
            | Action::BuyFromPool
            | Action::CollectFromPool => {
                return false;
            }
            _ => return self.journal_exists_for(dir, actor, &self.bond_label()),
        };
        self.journal_exists_for(dir, actor, label)
    }

    fn journal_exists_for(&self, dir: &Path, actor: AccountId, label: &str) -> bool {
        let Some(id) = self.loan else { return false };
        let stage = Net::loan_stage(actor, id, label);
        dir.join(format!("{stage}.transaction")).exists()
    }

    fn new(action: Action, actor: Role) -> Self {
        Self {
            action,
            actor,
            target: None,
            loan: None,
            automatic: false,
            amount: 0,
            percent: 0,
            round: 0,
            seizure_seed: None,
            deadline: 0,
            pool_operation: None,
            pool: false,
        }
    }
}

/// The step `wallet` takes by itself now, if it claims by itself: consuming the notes it was
/// told about, or `loan_to_take`, the loan whose note the borrower found on-chain. Each is a
/// note that names this account and nobody else, so consuming it is no decision.
fn auto_step(wallet: &Wallet, loan_to_take: Option<(Word, usize)>) -> Option<Request> {
    if !wallet.claims_now() {
        return None;
    }
    if !wallet.inbox.is_empty() {
        return Some(Request::new(Action::Claim, wallet.role));
    }
    loan_to_take.map(|(loan, round)| Request {
        loan: Some(loan),
        round,
        ..Request::new(
            if wallet.role == Role::Borrower {
                Action::TakeLoan
            } else {
                Action::ClaimBond
            },
            wallet.role,
        )
    })
}

#[derive(Default)]
struct AutoIssuance {
    retry_after: HashMap<String, Instant>,
}

impl AutoIssuance {
    fn next(&mut self, snapshot: &Snapshot) -> Option<Request> {
        // A failed refresh retains the last good view, including loans that were ready then.
        let sync = snapshot.sync.get(&Role::Originator)?;
        if !sync.observed || sync.error.is_some() || snapshot.network_sync.error.is_some() {
            return None;
        }
        let now = Instant::now();
        self.retry_after.retain(|_, deadline| *deadline > now);
        let loan = snapshot
            .party(Role::Originator)?
            .loans
            .iter()
            .find(|loan| loan.ready_to_issue() && !self.retry_after.contains_key(&loan.id))?;
        Some(Request {
            loan: Some(Word::try_from(loan.id.as_str()).ok()?),
            ..Request::new(Action::IssueBond, Role::Originator)
        })
    }

    fn finished(&mut self, request: &Request, confirmed: bool) {
        if !confirmed
            && request.action == Action::IssueBond
            && let Some(loan) = request.loan
        {
            self.retry_after
                .insert(loan.to_hex(), Instant::now() + AUTO_RETRY);
        }
    }
}

/// The label of a step an account took by itself.
fn auto_label(action: Action) -> &'static str {
    match action {
        Action::IssueBond => "Issue (automatic)",
        Action::TakeLoan => "Take the loan (automatic)",
        Action::ClaimBond => "Claim bond (automatic)",
        Action::CollectFromPool => "Receive from the lending pool (automatic)",
        _ => "Claim received notes (automatic)",
    }
}

// THE DESK
// ================================================================================================

/// The roles of one scenario and the chain they share. The desk calls the role an action
/// belongs to and carries messages between roles. It reads no role's state itself.
struct Desk {
    net: Net,
    originator: Originator,
    creditor: Fund,
    investor: Fund,
    borrower: Borrower,
    authority: Authority,
    holder: Wallet,
    recovery: Wallet,
    /// An account outside the demo that a holder can pay. It never needs to exist.
    outside: AccountId,
    delivered: Vec<Delivered>,
    messengers: std::collections::BTreeMap<Role, transport::Messenger>,
    pending: Option<Request>,
    outgoing: Vec<messages::Handoff>,
    /// What each role knew at the last sync. A role whose sync fails keeps it.
    last: Snapshot,
}

impl Desk {
    /// Create the wallets and both faucets, and have the issuer mint the starting balances.
    async fn provision(mut net: Net, starting: Starting) -> Result<Self> {
        let private = AccountType::Private;
        let issuer = net.wallet("issuer", private).await?;
        let bond_key = new_issuer_key();
        crate::files::save(&net.dir.join("bond.key"), &bond_key.to_bytes()[..])?;
        let mut originator = net
            .party(
                "originator",
                &scd_account(EncryptedAssetsIssuerKey::new(bond_key.public_key()))?,
            )
            .await?;
        let creditor = net.wallet("creditor", private).await?;
        let investor = net.wallet("investor", private).await?;
        let borrower = net.wallet("borrower", private).await?;
        // The holder and the recovery account are public, so the issuer reads their balances
        // from the chain.
        let holder = net.wallet("holder", AccountType::Public).await?;
        let recovery = net.wallet("recovery", AccountType::Public).await?;
        let outside = create_wallet(rand::random(), private, None)?.account().id();
        let role_accounts = [
            (Role::Authority, issuer.id),
            (Role::Originator, originator.id),
            (Role::Creditor, creditor.id),
            (Role::Investor, investor.id),
            (Role::Borrower, borrower.id),
            (Role::Holder, holder.id),
            (Role::Recovery, recovery.id),
        ];
        net.records
            .log()
            .register_roles(role_accounts.map(|(role, id)| (role.name(), id.to_hex())));
        let wallets = role_accounts.map(|(_, id)| id);
        let fees = net.fund(&wallets).await?;
        let [issuer_fees, originator_fees, holder_fees @ ..] = fees.as_slice() else {
            bail!("the distributor must fund every wallet");
        };

        let first = net.tip().await?.as_u32();
        let stablecoin = Stablecoin::deploy(&mut net, issuer, issuer_fees.clone()).await?;
        net.claim(
            "originator-claims-fees",
            &mut originator,
            std::slice::from_ref(originator_fees),
        )
        .await?;
        let nft_faucet = originator.id;
        let token = stablecoin.faucet_id;
        let wallet = |role, actor| Wallet::new(role, actor, token);
        let mut desk = Self {
            net,
            originator: Originator::new(originator, nft_faucet, token, bond_key, first),
            creditor: Fund::new(wallet(Role::Creditor, creditor), nft_faucet),
            investor: Fund::new(wallet(Role::Investor, investor), nft_faucet),
            borrower: Borrower::new(wallet(Role::Borrower, borrower)),
            authority: Authority::new(stablecoin, first),
            holder: wallet(Role::Holder, holder),
            recovery: wallet(Role::Recovery, recovery),
            outside,
            delivered: Vec::new(),
            messengers: Default::default(),
            pending: None,
            outgoing: vec![],
            last: Snapshot::default(),
        };
        desk.authority.customers = HOLDERS
            .into_iter()
            .map(|role| (role, desk.account(role)))
            .collect();
        let directory = Role::ALL
            .into_iter()
            .map(|role| (role, desk.account(role)))
            .collect();
        desk.originator.know(directory);
        desk.prepare_transport(first)?;
        desk.save_accounts(first)?;
        let starting = [
            starting.creditor,
            starting.investor,
            starting.borrower,
            starting.holder,
            0,
        ];
        for ((role, amount), fees) in HOLDERS.into_iter().zip(starting).zip(holder_fees) {
            if amount > 0 {
                let target = (role, desk.account(role));
                let (_, outbox) = desk.authority.mint(&mut desk.net, target, amount).await?;
                desk.deliver(outbox).await?;
            }
            // a wallet's first transaction deploys it and claims its fee funding
            let (net, wallet) = desk.wallet(role)?;
            wallet.inbox.push(fees.clone());
            if let Done::Rejected(reason) = wallet.claim(net).await? {
                bail!(
                    "the {}'s first transaction was rejected: {reason}",
                    role.name()
                );
            }
        }
        desk.checkpoint()?;
        Ok(desk)
    }

    fn account(&self, role: Role) -> AccountId {
        match role {
            Role::Originator => self.originator.actor.id,
            Role::Creditor => self.creditor.wallet.id(),
            Role::Investor => self.investor.wallet.id(),
            Role::Borrower => self.borrower.wallet.id(),
            Role::Authority => self.authority.stablecoin.issuer.id,
            Role::Holder => self.holder.id(),
            Role::Recovery => self.recovery.id(),
        }
    }

    fn wallet(&mut self, role: Role) -> Result<(&mut Net, &mut Wallet)> {
        let wallet = match role {
            Role::Creditor => &mut self.creditor.wallet,
            Role::Investor => &mut self.investor.wallet,
            Role::Borrower => &mut self.borrower.wallet,
            Role::Holder => &mut self.holder,
            Role::Recovery => &mut self.recovery,
            Role::Originator | Role::Authority => bail!("the {} holds no stablecoins", role.name()),
        };
        Ok((&mut self.net, wallet))
    }

    /// Issue a funded loan or let a wallet claim notes addressed to it.
    fn auto_step(&self, issuance: &mut AutoIssuance) -> Option<Request> {
        if let Some(request) = issuance.next(&self.last) {
            return Some(request);
        }
        HOLDERS.into_iter().find_map(|role| {
            let wallet = match role {
                Role::Creditor => &self.creditor.wallet,
                Role::Investor => &self.investor.wallet,
                Role::Borrower => &self.borrower.wallet,
                Role::Holder => &self.holder,
                _ => &self.recovery,
            };
            let loan = match role {
                Role::Borrower => self.borrower.loan_to_take(),
                Role::Creditor => self.creditor.bond_to_claim(),
                Role::Investor => self.investor.bond_to_claim(),
                _ => None,
            };
            auto_step(wallet, loan)
        })
    }

    fn fund(&mut self, role: Role) -> Result<(&mut Net, &mut Fund)> {
        let fund = match role {
            Role::Creditor => &mut self.creditor,
            Role::Investor => &mut self.investor,
            _ => bail!("the {} is not a fund", role.name()),
        };
        Ok((&mut self.net, fund))
    }

    /// Hand each message to its recipient. This is all one role ever gets from another. A
    /// recipient's answer is delivered the same way.
    async fn deliver(&mut self, outbox: Vec<Envelope>) -> Result<()> {
        let tip = self.net.tip().await?.as_u32();
        let faucet = if outbox.iter().any(|e| e.message.needs_faucet()) {
            Some(self.net.public_account(self.originator.nft_faucet).await?)
        } else {
            None
        };
        Self::dispatch_messages(outbox, tip, &mut self.delivered, |from, to, message| {
            let sealed = self.messengers[&from].seal_as(from, to, &message)?;
            let (_, sender, message) = self.messengers[&to].open(&sealed)?;
            anyhow::ensure!(sender == from, "unexpected message sender");
            match (to, message) {
                (Role::Originator, message) => return self.originator.receive(from, message),
                (Role::Borrower, message) => self.borrower.receive(from, message, tip)?,
                (Role::Creditor, message) => {
                    return self.creditor.receive(from, message, tip, faucet.as_ref());
                }
                (Role::Investor, message) => {
                    return self.investor.receive(from, message, tip, faucet.as_ref());
                }
                (Role::Holder, Message::Payment { note }) => self.holder.accept(note),
                (Role::Recovery, Message::Payment { note }) => self.recovery.accept(note),
                (to, message) => {
                    bail!(
                        "the {} does not expect a {} message",
                        to.name(),
                        message.kind()
                    )
                }
            }
            Ok(vec![])
        })
    }

    fn dispatch_messages(
        outbox: Vec<Envelope>,
        tip: u32,
        delivered: &mut Vec<Delivered>,
        mut receive: impl FnMut(Role, Role, Message) -> Result<Vec<Envelope>>,
    ) -> Result<()> {
        let mut outbox = std::collections::VecDeque::from(outbox);
        while let Some(Envelope { from, to, message }) = outbox.pop_front() {
            anyhow::ensure!(
                Message::allowed(message.kind(), from, to),
                "{} may not send a {} message to {}",
                from.label(),
                message.kind(),
                to.label()
            );
            let delivery = Delivered {
                from,
                to,
                kind: message.kind().to_owned(),
                subject: message.subject(),
                block: tip,
            };
            let replies = receive(from, to, message)?;
            delivered.push(delivery);
            outbox.extend(replies);
        }
        Ok(())
    }

    async fn run(&mut self, request: &Request) -> Result<Done> {
        self.flush_outgoing().await?;
        anyhow::ensure!(
            self.pending
                .as_ref()
                .is_none_or(|pending| pending == request),
            "An interrupted action must reconcile first."
        );
        if request.action.on_loan() {
            self.pending = Some(request.clone());
            self.checkpoint()?;
        }
        let action_result = self.run_action(request).await;
        let (done, outbox) = match action_result {
            Ok(result) => result,
            Err(error) => {
                let account = self.account(request.actor);
                let definitive = matches!(
                    error.downcast_ref::<miden_client::errors::ClientError>(),
                    Some(miden_client::errors::ClientError::TransactionExecutorError(
                        _
                    ))
                );
                if definitive || !request.journal_exists(&self.net.dir, account) {
                    self.pending = None;
                    self.checkpoint()?;
                }
                if definitive {
                    return Ok(wallet::rejection(
                        &self.net,
                        request.action.name(),
                        account,
                        &error,
                    ));
                }
                return Err(error);
            }
        };
        self.outgoing = outbox.iter().map(messages::Handoff::capture).collect();
        self.pending = None;
        if self.outgoing.is_empty() {
            self.checkpoint()?;
        } else {
            self.flush_outgoing().await?;
        }
        Ok(done)
    }

    async fn run_action(&mut self, request: &Request) -> Result<(Done, Vec<Envelope>)> {
        let Request {
            action,
            actor,
            amount,
            ..
        } = *request;
        let loan = || request.loan.context("the action needs a loan");
        let target = |desk: &Self| {
            let role = request.target.context("the action needs a target")?;
            anyhow::Ok((role, desk.account(role)))
        };
        let subject = |desk: &Self| target(desk).map(|(role, account)| (role.label(), account));
        Ok(match action {
            Action::ProposeLoan => {
                self.originator
                    .propose(self.account(Role::Borrower), amount, request.percent)?
            }
            Action::OfferLoan => self.originator.offer(loan()?, target(self)?)?,
            Action::AcceptTerms => self.borrower.accept(&mut self.net, loan()?).await?,
            Action::CancelRequest => (self.borrower.cancel(&mut self.net, loan()?).await?, vec![]),
            Action::ReclaimEscrow => {
                let (net, fund) = self.fund(actor)?;
                (fund.reclaim(net, loan()?).await?, vec![])
            }
            Action::ClaimBond => {
                let (net, fund) = self.fund(actor)?;
                (fund.claim_bond(net, loan()?, request).await?, vec![])
            }
            Action::IssueBond => (self.originator.issue(&mut self.net, loan()?).await?, vec![]),
            Action::FreezeBond | Action::UnfreezeBond | Action::SeizeBond => {
                self.originator.control(&mut self.net, request).await?
            }
            Action::TakeLoan => (
                self.borrower.take_loan(&mut self.net, loan()?).await?,
                vec![],
            ),
            Action::Repay => self.borrower.repay(&mut self.net, loan()?, request).await?,
            Action::ReclaimRepayment => (
                self.borrower
                    .reclaim(&mut self.net, loan()?, request)
                    .await?,
                vec![],
            ),
            Action::FundLoan => {
                let (net, fund) = self.fund(actor)?;
                fund.fund_loan(net, loan()?).await?
            }
            Action::AcceptRepayment => {
                let (net, fund) = self.fund(actor)?;
                (fund.accept_repayment(net, loan()?, request).await?, vec![])
            }
            Action::OfferSale => {
                let buyer = target(self)?;
                let (net, fund) = self.fund(actor)?;
                fund.offer_sale(net, loan()?, buyer, request).await?
            }
            Action::BuyBond => {
                let (net, fund) = self.fund(actor)?;
                (fund.buy(net, loan()?, request).await?, vec![])
            }
            Action::PledgeBond
            | Action::RedeemBond
            | Action::BuyFromPool
            | Action::CollectFromPool => bail!("the single-process demo has no lending pool"),
            Action::Pay => {
                let (to, account) = match request.target {
                    Some(role) => (Some(role), self.account(role)),
                    None => (None, self.outside),
                };
                let (net, wallet) = self.wallet(actor)?;
                wallet.pay(net, to, account, amount).await?
            }
            Action::Claim => {
                let (net, wallet) = self.wallet(actor)?;
                (wallet.claim(net).await?, vec![])
            }
            Action::AutoClaim | Action::ManualClaim => {
                let (_, wallet) = self.wallet(actor)?;
                (wallet.set_auto_claim(action == Action::AutoClaim), vec![])
            }
            Action::Mint => {
                let to = target(self)?;
                self.authority.mint(&mut self.net, to, amount).await?
            }
            Action::Block | Action::Unblock => {
                let account = subject(self)?;
                let blocked = action == Action::Block;
                let done = self
                    .authority
                    .set_blocked(&mut self.net, account, blocked)
                    .await?;
                (done, vec![])
            }
            Action::Freeze | Action::Unfreeze => {
                let account = subject(self)?;
                let done = self
                    .authority
                    .set_frozen(&mut self.net, account, amount, action == Action::Freeze)
                    .await?;
                (done, vec![])
            }
            Action::Confiscate => {
                let account = subject(self)?;
                let done = self
                    .authority
                    .confiscate(&mut self.net, account, amount)
                    .await?;
                (done, vec![])
            }
            Action::Remint => {
                let recovery = target(self)?;
                self.authority
                    .remint(&mut self.net, recovery, amount)
                    .await?
            }
            Action::Decrypt => (self.authority.decrypt(), vec![]),
            Action::StopDecrypting => (self.authority.stop_decrypting(), vec![]),
            Action::Reset => bail!("reset is not a step of a scenario"),
        })
    }

    fn refresh_tip(snapshot: &mut Snapshot, read: Result<u32>) -> Option<u32> {
        match read {
            Ok(tip) => {
                snapshot.network_sync.observe(tip);
                Some(tip)
            }
            Err(error) => {
                snapshot.network_sync.error = Some("The node could not be reached.".into());
                for role in Role::ALL {
                    snapshot.sync.entry(role).or_default().error =
                        Some(format!("The node could not be reached: {error:#}"));
                }
                None
            }
        }
    }

    fn refresh_party(snapshot: &mut Snapshot, role: Role, read: Result<(PartyView, SyncView)>) {
        let read = read.map(|(view, sync)| {
            snapshot.parties.insert(role, view);
            sync
        });
        snapshot.refresh_role(role, read);
    }

    fn refresh_authority(snapshot: &mut Snapshot, read: Result<(AuthorityView, SyncView)>) {
        let read = read.map(|(view, sync)| {
            snapshot.authority = view;
            sync
        });
        snapshot.refresh_role(Role::Authority, read);
    }

    /// Bring every role up to date and collect what each one knows: sync its SDK client, let it
    /// look at the chain, and read its view. A role that fails keeps its last view and shows
    /// the error.
    async fn refresh(&mut self) -> Snapshot {
        let mut snapshot = std::mem::take(&mut self.last);
        snapshot.phase = Phase::Ready;
        snapshot.nft_faucet = self.originator.nft_faucet.to_hex();
        if let Err(error) = self.flush_outgoing().await {
            snapshot.network_sync.error = Some(format!("Delivering saved handoffs: {error:#}"));
            self.last = snapshot.clone();
            return snapshot;
        }
        // Reconciliation is a step of the service, not a background read. Keep
        // the saved position intact until the journal has been reconciled.
        if self.pending.is_some() {
            self.last = snapshot.clone();
            return snapshot;
        }
        let Some(tip) =
            Self::refresh_tip(&mut snapshot, self.net.tip().await.map(|tip| tip.as_u32()))
        else {
            self.last = snapshot.clone();
            return snapshot;
        };

        let view = async {
            self.originator.actor.client.sync_state().await?;
            let sync = self.originator.observe(&self.net, tip).await?;
            let out = self.originator.settle(&mut self.net).await?;
            if !out.is_empty() {
                self.originator.enqueued(&out)?;
                self.outgoing = out.iter().map(messages::Handoff::capture).collect();
                self.flush_outgoing().await?;
            }
            Ok((self.originator.view()?, sync))
        };
        Self::refresh_party(&mut snapshot, Role::Originator, view.await);

        // A wallet shows what it holds also when the faucet cannot be read: its restrictions are
        // then unknown. The authority's view is of the faucet and fails without it.
        let stablecoin = self.authority.stablecoin.faucet(&self.net).await;
        let faucet = || {
            stablecoin
                .as_ref()
                .map_err(|error| anyhow::anyhow!("Could not read the stablecoin faucet: {error:#}"))
        };
        for fund in [&mut self.creditor, &mut self.investor] {
            let role = fund.wallet.role;
            let view = async {
                fund.wallet.actor.client.sync_state().await?;
                fund.observe(&self.net, tip).await?;
                let view = fund.view(stablecoin.as_ref().ok()).await?;
                Ok((view, SyncView::at_block(tip)))
            };
            Self::refresh_party(&mut snapshot, role, view.await);
        }
        let view = async {
            self.borrower.wallet.actor.client.sync_state().await?;
            self.borrower.observe(&self.net, tip).await?;
            let view = self.borrower.view(stablecoin.as_ref().ok()).await?;
            Ok((view, SyncView::at_block(tip)))
        };
        Self::refresh_party(&mut snapshot, Role::Borrower, view.await);
        for wallet in [&mut self.holder, &mut self.recovery] {
            let role = wallet.role;
            let view = async {
                wallet.actor.client.sync_state().await?;
                let view = wallet.view(stablecoin.as_ref().ok(), vec![]).await?;
                Ok((view, SyncView::at_block(tip)))
            };
            Self::refresh_party(&mut snapshot, role, view.await);
        }

        // The issuer reads the new blocks and decrypts nothing until it is asked to.
        let view: Result<(AuthorityView, SyncView)> = async {
            self.authority.stablecoin.issuer.client.sync_state().await?;
            let sync = self.authority.observe(&self.net, tip).await?;
            let view = self.authority.view(&self.net, tip, faucet()?).await?;
            Ok((view, sync))
        }
        .await;
        Self::refresh_authority(&mut snapshot, view);
        self.last = snapshot.clone();
        snapshot
    }
}

// THE SERVICE
// ================================================================================================

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Running {
    action: &'static str,
    role: &'static str,
    label: &'static str,
    started_at: u64,
    /// Numbers the steps of this process. The step's outcome, transaction records and events
    /// carry it.
    id: u64,
    /// Whether an account took the step by itself, with nobody asking.
    automatic: bool,
    /// The values the step's message will name, from its request.
    #[serde(skip)]
    facts: Value,
    /// An attempt to reconcile this step failed and the worker is trying it again. Until
    /// that succeeds every other action waits, so a fresh scenario is the only way out.
    #[serde(skip)]
    stalled: bool,
}

/// Why a fresh scenario cannot start now. It can start over a step that is stalled.
fn reset_blocked(running: Option<&Running>) -> Option<String> {
    running
        .is_some_and(|step| !step.stalled)
        .then(|| "A step is running.".to_owned())
}

impl Running {
    fn for_request(request: &Request, id: u64) -> Self {
        let action = request.action;
        let (label, facts) = if request.automatic {
            (auto_label(action), advanced::automatic(request))
        } else {
            (action.label(), advanced::facts(request))
        };
        Self {
            action: action.name(),
            role: if action == Action::Reset {
                "system"
            } else {
                request.actor.name()
            },
            label,
            started_at: now(),
            id,
            automatic: request.automatic,
            facts,
            stalled: false,
        }
    }
}

/// How an action ended.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Outcome {
    action: &'static str,
    role: &'static str,
    label: &'static str,
    /// `confirmed`, `rejected` by the chain's rules, or `failed`.
    outcome: &'static str,
    message: String,
    started_at: u64,
    finished_at: u64,
    /// The step's `id`, a `code` for the action and how it ended, the `facts` its message
    /// names, and its `shape`: how many transactions it took and who executed them.
    #[serde(flatten)]
    info: advanced::StepInfo,
}

#[derive(Default)]
struct Inner {
    scenario: u32,
    snapshot: Snapshot,
    running: Option<Running>,
    results: Vec<Outcome>,
    delivered: Vec<Delivered>,
    events: Arc<Mutex<Vec<Event>>>,
    /// The transaction records of the scenario's chain access, which every role shares.
    records: record::Log,
    /// How many steps this process has started.
    steps: u64,
}

pub struct Service {
    inner: Mutex<Inner>,
    commands: UnboundedSender<Request>,
}

/// Each desk runs its non-Send SDK futures on one thread. Executing the borrower’s
/// authorization can exhaust the default blocking-pool stack in an unoptimized build.
fn spawn_wallet_worker<F: Future<Output = ()> + 'static>(
    work: impl FnOnce() -> F + Send + 'static,
) -> std::io::Result<()> {
    let runtime = Handle::current();
    std::thread::Builder::new()
        .name("credit-wallet".into())
        .stack_size(32 * 1024 * 1024)
        .spawn(move || runtime.block_on(work()))?;
    Ok(())
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

impl Service {
    /// Start the worker that provisions a scenario and then executes one action at a time.
    /// Call it inside a multi-threaded Tokio runtime.
    pub async fn start(config: Config) -> Result<Arc<Self>> {
        let (commands, requests) = unbounded_channel();
        let service = Arc::new(Self {
            inner: Mutex::default(),
            commands,
        });
        let active = checkpoint::active_dir(&config.state)?;
        let (opened, ready) = oneshot::channel();
        let restore = active.map(|dir| (dir, opened));
        let restoring = restore.is_some();
        let worker = service.clone();
        spawn_wallet_worker(move || worker.work(config, requests, restore))?;
        if restoring {
            ready
                .await
                .context("the shared credit wallet worker stopped")??;
        }
        Ok(service)
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn finish(&self, outcome: &'static str, message: String, desk: Option<(Snapshot, &Desk)>) {
        let mut inner = self.lock();
        let delivered = inner.delivered.len();
        if let Some((snapshot, desk)) = desk {
            inner.snapshot = snapshot;
            inner.delivered = desk.delivered.clone();
        }
        if let Some(running) = inner.running.take() {
            let messages = inner.delivered.len().saturating_sub(delivered);
            let (id, action, facts) = (running.id, running.action, running.facts);
            let info =
                advanced::StepInfo::finish(id, action, outcome, facts, &inner.records, messages);
            inner.results.push(Outcome {
                action: running.action,
                role: running.role,
                label: running.label,
                outcome,
                message,
                started_at: running.started_at,
                finished_at: now(),
                info,
            });
        }
    }

    async fn work(
        self: Arc<Self>,
        config: Config,
        mut requests: UnboundedReceiver<Request>,
        mut restore: Option<(PathBuf, oneshot::Sender<Result<()>>)>,
    ) {
        loop {
            let events = Arc::<Mutex<Vec<Event>>>::default();
            let mut records = record::Records::default();
            {
                let mut inner = self.lock();
                inner.steps += 1;
                records.step = inner.steps;
                inner.records = records.log();
                inner.scenario += 1;
                inner.snapshot = Snapshot::default();
                inner.results.clear();
                inner.delivered.clear();
                inner.events = events.clone();
                inner.running = Some(Running {
                    action: "provision",
                    role: "system",
                    label: "Provision the demo accounts",
                    started_at: now(),
                    id: inner.steps,
                    automatic: false,
                    facts: json!({}),
                    stalled: false,
                });
            }
            let active = restore.as_ref().map(|(dir, _)| dir.clone());
            let mut desk = match provision_desk(&config, events, records, active).await {
                Ok((desk, snapshot)) => {
                    let message = if restore.is_some() {
                        // The messages shown on reopening were counted when first delivered.
                        self.lock().delivered.clone_from(&desk.delivered);
                        "The wallets and active loans were restored."
                    } else {
                        "The wallets and both faucets are deployed, and the issuer minted the \
                         starting balances."
                    };
                    self.finish("confirmed", message.into(), Some((snapshot, &desk)));
                    if let Some(request) = &desk.pending {
                        self.begin_step(request);
                    }
                    if let Some((_, opened)) = restore.take() {
                        let _ = opened.send(Ok(()));
                    }
                    Some(desk)
                }
                Err(error) => {
                    if let Some((_, opened)) = restore.take() {
                        let _ = opened.send(Err(error.context("reopening the active credit run")));
                        return;
                    }
                    let message = format!("{error:#}");
                    eprintln!("provisioning failed: {message}");
                    self.lock().snapshot = Snapshot {
                        phase: Phase::Failed,
                        error: Some(message.clone()),
                        ..Snapshot::default()
                    };
                    self.finish("failed", message, None);
                    None
                }
            };
            let mut issuance = AutoIssuance::default();
            loop {
                let request = match tokio::time::timeout(SYNC_INTERVAL, requests.recv()).await {
                    Ok(Some(request)) => request,
                    Ok(None) => return,
                    Err(_) => {
                        // nothing to do: keep every role current with the chain, and let an
                        // account that claims by itself take what is addressed to it
                        if let Some(desk) = &mut desk {
                            let request = if let Some(pending) = &desk.pending {
                                Some(pending.clone())
                            } else {
                                let snapshot = desk.refresh().await;
                                {
                                    let mut inner = self.lock();
                                    inner.snapshot = snapshot;
                                    let shown = inner.delivered.len();
                                    inner.delivered.extend_from_slice(&desk.delivered[shown..]);
                                }
                                desk.auto_step(&mut issuance)
                                    .map(Request::automatic)
                                    .filter(|request| self.begin_step(request))
                            };
                            if let Some(request) = request {
                                let confirmed = self.perform(desk, &request).await;
                                if request.automatic && desk.pending.is_none() {
                                    issuance.finished(&request, confirmed);
                                    if let Ok((_, wallet)) = desk.wallet(request.actor) {
                                        wallet.claimed_by_itself(confirmed);
                                    }
                                }
                            }
                        }
                        continue;
                    }
                };
                let (Some(desk), false) = (&mut desk, request.action == Action::Reset) else {
                    break;
                };
                self.perform(desk, &request).await;
            }
        }
    }

    /// Reserve a step for an automatic action or a restored request.
    fn begin_step(&self, request: &Request) -> bool {
        let mut inner = self.lock();
        if inner.running.is_some() {
            return false;
        }
        inner.steps += 1;
        inner.running = Some(Running::for_request(request, inner.steps));
        true
    }

    /// Execute one step and record how it ended. Returns whether it was confirmed.
    async fn perform(&self, desk: &mut Desk, request: &Request) -> bool {
        desk.net.scope = request.action.name().to_owned();
        record_step(&mut desk.net.records, self.lock().running.as_ref());
        let done = desk.run(request).await;
        record_step(&mut desk.net.records, None);
        desk.net.scope = "sync".into();
        // An RPC error after journalling is not a final outcome. Keep this step
        // open so its next attempt records the confirmation under the same ID.
        if let Err(error) = &done
            && desk.pending.is_some()
        {
            let mut inner = self.lock();
            inner.snapshot.network_sync.error =
                Some(format!("Reconciling interrupted loan action: {error:#}"));
            if let Some(step) = &mut inner.running {
                step.stalled = true;
            }
            return false;
        }
        let snapshot = desk.refresh().await;
        let (outcome, message) = match done {
            Ok(Done::Confirmed(message)) => ("confirmed", message),
            Ok(Done::Rejected(message)) => ("rejected", message),
            Err(error) => ("failed", format!("{error:#}")),
        };
        if outcome == "failed" {
            eprintln!("{} failed: {message}", request.action.name());
        }
        self.finish(outcome, message, Some((snapshot, desk)));
        outcome == "confirmed"
    }

    pub fn router(self: Arc<Self>) -> Router {
        Router::new()
            .route("/state", get(state))
            .route("/actions/{name}", post(act))
            .with_state(self)
    }
}

async fn provision_desk(
    config: &Config,
    events: Arc<Mutex<Vec<Event>>>,
    records: record::Records,
    active: Option<PathBuf>,
) -> Result<(Desk, Snapshot)> {
    private_dir(&config.state)?;
    let dir = active.clone().unwrap_or_else(|| {
        config
            .state
            .join(format!("run-{}-{}", now(), rand::random::<u32>()))
    });
    private_dir(&dir)?;
    let mut net = Net::connect(&config.rpc, &dir, &config.funding_account).await?;
    net.events = events;
    net.records = records;
    net.scope = "provision".into();
    let mut desk = if active.is_some() {
        Desk::reopen(net).await?
    } else {
        let desk = Desk::provision(net, config.starting).await?;
        crate::files::save(
            &config.state.join("active-credit-run"),
            dir.file_name()
                .context("missing run directory")?
                .as_encoded_bytes(),
        )?;
        desk
    };
    desk.net.records.step = 0;
    let snapshot = desk.refresh().await;
    Ok((desk, snapshot))
}

#[derive(Deserialize)]
struct StateQuery {
    history: Option<String>,
}

#[derive(Clone, Copy)]
enum History {
    All,
    None,
    Network,
    Role(Role),
    HolderRecovery,
}

impl StateQuery {
    fn selection(&self) -> Result<History> {
        Ok(match self.history.as_deref() {
            None => History::All,
            Some("none") => History::None,
            Some("network") => History::Network,
            Some("holder-recovery") => History::HolderRecovery,
            Some(name) => History::Role(
                Role::parse(name)
                    .with_context(|| format!("Unknown history selection `{name}`."))?,
            ),
        })
    }
}

impl History {
    fn roles(&self) -> &[Role] {
        match self {
            Self::All => &Role::ALL,
            Self::Role(role) => std::slice::from_ref(role),
            Self::HolderRecovery => &[Role::Holder, Role::Recovery],
            Self::None | Self::Network => &[],
        }
    }

    fn for_split(self, role: Role) -> Result<bool> {
        match self {
            Self::All => Ok(true),
            Self::None => Ok(false),
            Self::Role(selected) if selected == role => Ok(true),
            _ => bail!("This backend only serves the {}'s history.", role.name()),
        }
    }
}

async fn state(
    State(service): State<Arc<Service>>,
    Query(query): Query<StateQuery>,
) -> Result<Json<Value>, ApiError> {
    let captured = service.capture_state(query.selection()?);
    Ok(Json(captured.response()))
}

impl Service {
    fn capture_state(&self, history: History) -> SharedState {
        SharedState::capture(&self.lock(), history)
    }
}

async fn act(
    State(service): State<Arc<Service>>,
    UrlPath(name): UrlPath<String>,
    Query(params): Query<Params>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let action = Action::ALL
        .into_iter()
        .find(|action| action.name() == name)
        .with_context(|| format!("There is no action `{name}`."))?;
    let mut inner = service.lock();
    if let Some(running) = &inner.running {
        if action == Action::Reset && reset_blocked(Some(running)).is_none() {
            // The worker replaces the stalled step when it provisions the new scenario.
            service
                .commands
                .send(Request::new(action, Role::Originator))
                .context("the worker stopped")?;
            return Ok((
                StatusCode::ACCEPTED,
                Json(json!({"started": action.name()})),
            ));
        }
        return Err(anyhow::anyhow!(
            "Another step is running: {}. One step runs at a time.",
            running.label
        )
        .into());
    }
    let request = action
        .request(&inner.snapshot, &params)
        .map_err(anyhow::Error::msg)?
        .for_submission();
    let started = json!({
        "started": action.name(),
        "actor": request.actor.name(),
        "target": request.target.map(Role::name),
        "loan": request.loan.map(|loan| loan.to_hex()),
        "amount": request.amount,
    });
    let running = Running::for_request(&request, inner.steps + 1);
    service
        .commands
        .send(request)
        .context("the worker stopped")?;
    inner.steps += 1;
    inner.running = Some(running);
    Ok((StatusCode::ACCEPTED, Json(started)))
}

// VIEWS
// ================================================================================================

/// The four scenarios of the protocol's test, as sequences of actions with the test's amounts.
/// They are a guide: nothing enforces their order or their amounts.
fn presets() -> Value {
    json!([
        {
            "name": "bond",
            "test": "credit_issuance_and_repayment",
            "steps": [
                "originator: propose-loan principal=1000 interestPercent=5",
                "borrower: accept-terms (publish the authorization)",
                "originator: offer-loan creditor=creditor",
                "creditor: fund-loan (reserve the principal)",
                "originator: issue-bond (automatic)",
                "creditor: claim-bond",
                "borrower: take-loan (by itself, unless it claims by hand)",
                "borrower: repay",
                "creditor: accept-repayment",
            ],
        },
        {
            "name": "confiscation",
            "test": "stablecoin_confiscation_and_remint",
            "steps": [
                "authority: block target=holder",
                "holder: pay amount=200 (rejected: account is blocked)",
                "authority: confiscate target=holder amount=300",
                "authority: remint",
                "recovery: claim (by itself, unless it claims by hand)",
                "authority: unblock target=holder",
                "holder: pay amount=201 (refused: 200 of its 500 are available)",
                "holder: pay amount=200",
                "authority: decrypt (the holder keeps the 300 it cannot spend)",
            ],
        },
        {
            "name": "tracking",
            "test": "issuer_tracks_private_stablecoin_transfers",
            "steps": [
                "investor: manual-claim (so that the payment stays in transit)",
                "creditor: pay target=investor amount=1000",
                "authority: decrypt (1000 left the creditor and is in transit to the investor)",
                "investor: claim (the authority sees the investor's balance grow)",
                "investor: pay target=creditor amount=1050",
                "creditor: claim (by itself, unless it claims by hand)",
            ],
        },
        {
            "name": "bond tracking",
            "test": "issuer_tracks_private_bond_transfers",
            "steps": [
                "originator: propose-loan, borrower: accept-terms, originator: offer-loan creditor=creditor",
                "creditor: fund-loan, originator: issue-bond (automatic), creditor: claim-bond",
                "creditor: offer-sale (the originator sees the bond leave the creditor)",
                "investor: buy-bond (the originator sees the investor hold the bond)",
                "borrower: take-loan, repay",
                "investor: accept-repayment (the originator sees the bond burned)",
            ],
        },
    ])
}

/// One role's part of the state: what it knows, the actions it can take now and why not the
/// others, and how current it is. `busy` is whether a step that blocks it is running.
fn role_json(snapshot: &Snapshot, role: Role, busy: bool) -> Value {
    let ready = snapshot.phase == Phase::Ready && !busy;
    let allowed = |action: Action, params: &Params| -> Result<(), String> {
        if busy {
            // a desk does not learn which step another desk runs
            return Err("A step is running.".to_owned());
        }
        action.request(snapshot, params).map(|_| ())
    };
    // The actions the role can take that are not about one loan, with why not if not. An
    // action that needs parameters is judged with those the page would send by default.
    let actions = |defaults: &Params| -> Vec<Value> {
        Action::ALL
            .into_iter()
            .filter(|action| !action.on_loan() && action.actors().contains(&role))
            .map(|action| {
                let params = Params {
                    actor: Some(role.name().into()),
                    ..defaults.clone()
                };
                let reason = allowed(action, &params).err();
                advanced::action_json(action.name(), action.label(), action.summary(), reason)
            })
            .collect()
    };

    if role == Role::Authority {
        let authority = &snapshot.authority;
        // Keep treasury amounts exact above JavaScript's safe integer range.
        let account_amounts = |mut value: Value,
                               held: Option<i128>,
                               in_transit: Option<u64>,
                               frozen: u64,
                               confiscated: u64| {
            value["heldAmount"] = json!(held.map(|amount| amount.to_string()));
            value["inTransitAmount"] = json!(in_transit.map(|amount| amount.to_string()));
            value["frozenAmount"] = json!(frozen.to_string());
            value["confiscatedAmount"] = json!(confiscated.to_string());
            value
        };
        let customers: Vec<Value> = authority
            .customers
            .iter()
            .map(|customer| {
                let held = customer
                    .balance
                    .map(i128::from)
                    .or_else(|| customer.public_balance.map(i128::from));
                let mut value = account_amounts(
                    json!(customer),
                    held,
                    customer.in_transit,
                    customer.frozen,
                    customer.confiscated,
                );
                // the lending pool is listed with the account holders, under its own name
                let target = customer.role.map_or(views::POOL, Role::name);
                if customer.role.is_none() {
                    value["role"] = json!(target);
                }
                value["actions"] = [
                    Action::Block,
                    Action::Unblock,
                    Action::Freeze,
                    Action::Unfreeze,
                    Action::Confiscate,
                ]
                .into_iter()
                .filter(|action| {
                    let params = Params {
                        target: Some(target.into()),
                        amount: Some(1),
                        ..Params::default()
                    };
                    ready && allowed(*action, &params).is_ok()
                })
                .map(Action::name)
                .collect();
                value
            })
            .collect();
        let others: Vec<Value> = authority
            .others
            .iter()
            .map(|account| {
                account_amounts(
                    json!(account),
                    Some(i128::from(account.balance)),
                    Some(account.in_transit),
                    account.frozen,
                    account.confiscated,
                )
            })
            .collect();
        let mut view = json!(authority);
        view["role"] = json!(role);
        view["sync"] = json!(snapshot.sync.get(&role));
        view["supplyAmount"] = json!(authority.supply.to_string());
        if let Some(totals) = &authority.totals {
            let amounts = &mut view["totals"];
            amounts["heldAmount"] = json!(totals.held.to_string());
            amounts["inTransitAmount"] = json!(totals.in_transit.to_string());
            amounts["inTransitUnnamedAmount"] = json!(totals.in_transit_unnamed.to_string());
            amounts["confiscatedAmount"] = json!(totals.confiscated.to_string());
        }
        view["customers"] = json!(customers);
        view["others"] = json!(others);
        // The issuer's key opens notes that hold its stablecoin. It has no terms, no bond and
        // no note of the NFT faucet, and no role sends it a message.
        view["loans"] = Value::Null;
        view["actions"] = json!(actions(&Params {
            target: Some("holder".into()),
            amount: Some(1),
            ..Params::default()
        }));
        return view;
    }

    let Some(party) = snapshot.party(role) else {
        return Value::Null;
    };
    let mut party = party.clone();
    for loan in &mut party.loans {
        loan.actions = Action::ALL
            .into_iter()
            .filter(|action| {
                action.on_loan() && *action != Action::IssueBond && action.actors().contains(&role)
            })
            .filter(|action| {
                let params = Params {
                    actor: Some(role.name().into()),
                    loan: Some(loan.id.clone()),
                    creditor: (*action == Action::OfferLoan).then(|| "creditor".into()),
                    target: (*action == Action::SeizeBond)
                        .then(|| loan.seizure_target().map(|r| r.name().into()))
                        .flatten(),
                    // The form can offer a smaller loan even if the usual 80% is unavailable.
                    amount: (*action == Action::PledgeBond).then_some(1),
                    ..Params::default()
                };
                ready && allowed(*action, &params).is_ok()
            })
            .map(Action::name)
            .collect();
    }
    let defaults = match role {
        Role::Originator => Params {
            principal: Some(1000),
            interest_percent: Some(5),
            creditor: Some("creditor".into()),
            ..Params::default()
        },
        _ => Params {
            // When availability is unknown, use holdings to check whether Pay can be offered.
            amount: party
                .available()
                .or(party.balance)
                .filter(|amount| *amount > 0),
            ..Params::default()
        },
    };
    let mut value = json!(party);
    if let (Some(available), Some((frozen, confiscated))) = (party.available(), party.restrictions)
    {
        let frozen = frozen.as_u64();
        let confiscated = confiscated.as_u64();
        value["availableBalance"] = json!(available.to_string());
        value["frozenAmount"] = json!(frozen.to_string());
        value["confiscatedAmount"] = json!(confiscated.to_string());
    } else if party.balance.is_some() {
        value["availableBalance"] = Value::Null;
    }
    value["role"] = json!(role);
    value["sync"] = json!(snapshot.sync.get(&role));
    value["actions"] = json!(actions(&defaults));
    if role == Role::Originator {
        value["nftFaucet"] = json!(snapshot.nft_faucet);
        value["stablecoin"] = json!(snapshot.authority.faucet);
    }
    value
}

/// Attribute network records to the participant running the step, if it has one.
fn record_step(records: &mut record::Records, running: Option<&Running>) {
    let (step, actor) = running.map_or((0, None), |step| (step.id, Some(step.role)));
    records.set_step(step, actor);
}

/// The ordinary state and step history shared by both response formats.
struct StateSnapshot {
    snapshot: Snapshot,
    running: Option<Running>,
    results: Vec<Outcome>,
    log: Vec<Event>,
}

impl StateSnapshot {
    fn capture(
        snapshot: &Snapshot,
        running: &Option<Running>,
        results: &[Outcome],
        events: &Mutex<Vec<Event>>,
    ) -> Self {
        Self {
            snapshot: snapshot.clone(),
            running: running.clone(),
            results: results.to_vec(),
            log: events
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone(),
        }
    }
}

struct SharedState {
    scenario: u32,
    state: StateSnapshot,
    delivered: Vec<Delivered>,
    network: Option<Vec<record::TxRecord>>,
    transactions: Vec<(Role, Vec<record::TxRecord>)>,
}

impl SharedState {
    fn capture(inner: &Inner, history: History) -> Self {
        let state = StateSnapshot::capture(
            &inner.snapshot,
            &inner.running,
            &inner.results,
            &inner.events,
        );
        let mut captured = Self {
            scenario: inner.scenario,
            state,
            delivered: inner.delivered.clone(),
            network: None,
            transactions: Vec::new(),
        };
        let snapshot = &inner.snapshot;
        if snapshot.phase == Phase::Ready && !matches!(history, History::None) {
            // Each role sees the records it would have in its own process. The network
            // sees only what the chain holds.
            inner.records.with_records(|records| {
                if matches!(history, History::All | History::Network) {
                    captured.network = Some(records.public());
                }
                for &role in history.roles() {
                    let account = match role {
                        Role::Authority => Some(&snapshot.authority.account),
                        _ => snapshot.party(role).map(|party| &party.account),
                    };
                    if let Some(account) = account {
                        let shown = records.for_role(role.name(), account);
                        captured.transactions.push((role, shown));
                    }
                }
            });
        }
        captured
    }

    fn response(self) -> Value {
        let StateSnapshot {
            snapshot,
            running,
            results,
            log,
        } = self.state;
        let busy = running.is_some();
        let mut roles = shared_roles(&snapshot, busy);
        if let Some(network) = self.network {
            advanced::attach(&mut roles["network"], network);
        }
        for (role, records) in self.transactions {
            let view = &mut roles[role.name()];
            let account = view["account"].as_str().unwrap_or_default();
            let shown = advanced::shown_to(role, account, records);
            advanced::attach(view, shown);
        }
        let reset = reset_blocked(running.as_ref());
        json!({
            "service": "credit-demo",
            "scenario": self.scenario,
            "phase": snapshot.phase,
            "error": snapshot.error,
            "block": snapshot.network_sync.block,
            "running": running,
            "lastResult": results.last(),
            "results": results,
            "presets": presets(),
            "system": {"actions": [advanced::action_json(
                Action::Reset.name(),
                Action::Reset.label(),
                Action::Reset.summary(),
                reset,
            )]},
            "roles": roles,
            // A role can have a failed refresh before it has an account view.
            "roleSync": snapshot.sync,
            // off-chain messages between roles: who told whom about what, not the content
            "messages": self.delivered,
            "log": log,
        })
    }
}

fn shared_roles(snapshot: &Snapshot, busy: bool) -> Value {
    let authority = &snapshot.authority;
    if snapshot.phase == Phase::Ready {
        let accounts = |roles: &[Role]| -> Vec<Value> {
            roles
                .iter()
                .filter_map(|role| {
                    let party = snapshot.party(*role)?;
                    let public = authority
                        .customer(Some(*role))
                        .and_then(|c| c.public_balance);
                    Some(json!({"role": role, "account": party.account, "balance": public}))
                })
                .collect()
        };
        let mut roles = json!({
            // what anyone reads from the chain
            "network": {
                "block": snapshot.network_sync.block,
                "sync": snapshot.network_sync,
                "stablecoinFaucet": {"account": authority.faucet, "supply": authority.supply},
                "nftFaucet": {"account": snapshot.nft_faucet},
                "publicAccounts": accounts(&[Role::Holder, Role::Recovery]),
                "privateAccounts": accounts(&[
                    Role::Originator,
                    Role::Creditor,
                    Role::Investor,
                    Role::Borrower,
                ]),
            },
        });
        for role in Role::ALL {
            roles[role.name()] = role_json(snapshot, role, busy);
        }
        roles
    } else {
        Value::Null
    }
}

#[cfg(test)]
mod tests {
    use miden_protocol::asset::AssetAmount;

    use super::{
        views::{AuthorityView, CustomerView, LoanView, PartyView, SaleView, TotalsView},
        *,
    };

    const LOAN: &str = "0x0100000000000000000000000000000000000000000000000000000000000000";

    fn view(inner: &Inner) -> Value {
        SharedState::capture(inner, History::All).response()
    }

    fn loan() -> LoanView {
        LoanView {
            id: LOAN.into(),
            principal: 1000,
            interest_percent: 5,
            interest: 50,
            repayment: 1050,
            ..LoanView::default()
        }
    }

    /// A scenario with one proposed loan that every party knows.
    fn ready() -> Snapshot {
        let mut snapshot = Snapshot {
            phase: Phase::Ready,
            ..Snapshot::default()
        };
        for (role, balance) in [
            (Role::Originator, None),
            (Role::Creditor, Some(1000)),
            (Role::Investor, Some(1000)),
            (Role::Borrower, Some(50)),
            (Role::Holder, Some(500)),
            (Role::Recovery, Some(0)),
        ] {
            let mut loans = vec![];
            if matches!(role, Role::Originator | Role::Creditor | Role::Borrower) {
                loans.push(LoanView {
                    bond_status: (role == Role::Originator).then_some("not issued"),
                    named_creditor: role == Role::Creditor,
                    ..loan()
                });
            }
            snapshot.parties.insert(
                role,
                PartyView {
                    balance,
                    loans,
                    ..PartyView::default()
                },
            );
        }
        snapshot.authority = AuthorityView {
            customers: vec![CustomerView {
                role: Some(Role::Holder),
                account: String::new(),
                public_balance: Some(500),
                blocked: false,
                frozen: 0,
                confiscated: 0,
                balance: None,
                in_transit: None,
            }],
            ..AuthorityView::default()
        };
        snapshot
    }

    #[test]
    fn sync_party_reports_observation_before_and_after_a_failed_refresh() {
        let role = Role::Creditor;
        let mut inner = Inner {
            snapshot: Snapshot {
                phase: Phase::Ready,
                ..Snapshot::default()
            },
            ..Inner::default()
        };
        let refresh_party = |inner: &mut Inner, tip, result: Result<PartyView>| {
            assert_eq!(Desk::refresh_tip(&mut inner.snapshot, Ok(tip)), Some(tip));
            let read = result.map(|view| (view, SyncView::at_block(tip)));
            Desk::refresh_party(&mut inner.snapshot, role, read);
            view(inner)
        };
        let fail = || Err(anyhow::anyhow!("private wallet error"));
        let party = || {
            Ok(PartyView {
                balance: Some(5),
                ..PartyView::default()
            })
        };

        let first = refresh_party(&mut inner, 0, fail());
        assert_eq!(first["roles"]["creditor"], Value::Null);
        assert_eq!(
            first["roleSync"]["creditor"],
            json!({"block": 0, "observed": false, "error": "private wallet error"})
        );
        assert_eq!(
            first["roles"]["network"]["sync"],
            json!({"block": 0, "observed": true, "error": null})
        );

        let genesis = refresh_party(&mut inner, 0, party());
        assert_eq!(
            genesis["roles"]["creditor"]["sync"],
            json!({"block": 0, "observed": true, "error": null})
        );
        let stale_genesis = refresh_party(&mut inner, 1, fail());
        assert_eq!(
            stale_genesis["roles"]["creditor"]["sync"],
            json!({"block": 0, "observed": true, "error": "private wallet error"})
        );

        refresh_party(&mut inner, 41, party());
        let stale = refresh_party(&mut inner, 42, fail());
        assert_eq!(
            stale["roles"]["creditor"]["sync"],
            json!({"block": 41, "observed": true, "error": "private wallet error"})
        );
        assert_eq!(stale["roles"]["creditor"]["balance"], 5);
        assert_eq!(stale["block"], 42);
        assert_eq!(stale["roles"]["network"]["block"], 42);
        assert_eq!(
            stale["roles"]["network"]["sync"],
            json!({"block": 42, "observed": true, "error": null})
        );
    }

    #[test]
    fn sync_scanners_publish_cursor_coverage_and_keep_it_on_failure() -> Result<()> {
        use drex_credit::tracker::Tracker;
        use miden_protocol::testing::account_id::ACCOUNT_ID_FEE_FAUCET;

        let faucet = AccountId::try_from(ACCOUNT_ID_FEE_FAUCET)?;
        let waiting = Authority::tracking(20, 20, 0, 0, None);
        assert_eq!(
            (waiting.read_from, waiting.read_through, waiting.caught_up),
            (20, 19, false)
        );
        let genesis = Authority::tracking(0, 1, 0, 0, None);
        assert_eq!((genesis.read_through, genesis.caught_up), (0, true));
        for (role, decrypting) in [
            (Role::Authority, false),
            (Role::Authority, true),
            (Role::Originator, true),
        ] {
            let mut inner = Inner {
                snapshot: Snapshot {
                    phase: Phase::Ready,
                    ..Snapshot::default()
                },
                ..Inner::default()
            };
            let refresh = |inner: &mut Inner, tip, cursor: Result<(u32, u32)>, account: &str| {
                let snapshot = &mut inner.snapshot;
                Desk::refresh_tip(snapshot, Ok(tip));
                let read = cursor.map(|(first, next)| {
                    let ledger = decrypting.then(|| Tracker::new(faucet, next));
                    let next = match role {
                        Role::Authority => Authority::scan_cursor(
                            if decrypting { tip + 1 } else { next },
                            ledger.as_ref(),
                        ),
                        _ => ledger.unwrap().next_block(),
                    };
                    SyncView::scanned(first, next, tip)
                });
                if role == Role::Authority {
                    Desk::refresh_authority(
                        snapshot,
                        read.map(|sync| {
                            (
                                AuthorityView {
                                    account: account.into(),
                                    ..AuthorityView::default()
                                },
                                sync,
                            )
                        }),
                    );
                } else {
                    Desk::refresh_party(
                        snapshot,
                        role,
                        read.map(|sync| {
                            (
                                PartyView {
                                    account: account.into(),
                                    ..PartyView::default()
                                },
                                sync,
                            )
                        }),
                    );
                }
                view(inner)
            };
            let fail = || Err(anyhow::anyhow!("scan failed"));
            let first = refresh(&mut inner, 0, fail(), "");
            assert_eq!(
                first["roleSync"][role.name()],
                json!({"block": 0, "observed": false, "error": "scan failed"})
            );
            let untouched = refresh(&mut inner, 0, Ok((20, 20)), "waiting");
            assert_eq!(
                untouched["roleSync"][role.name()],
                json!({"block": 0, "observed": false, "target": 0, "error": null})
            );
            let genesis = refresh(&mut inner, 0, Ok((0, 1)), "genesis");
            assert_eq!(
                genesis["roleSync"][role.name()],
                json!({"block": 0, "observed": true, "target": 0, "error": null})
            );
            let partial = refresh(&mut inner, 3030, Ok((1, 1001)), "partial");
            assert_eq!(
                partial["roleSync"][role.name()],
                json!({"block": 1000, "observed": true, "target": 3030, "error": null})
            );
            assert_eq!(partial["roles"][role.name()]["account"], "partial");
            let failed = refresh(&mut inner, 3030, fail(), "unpublished");
            assert_eq!(
                failed["roleSync"][role.name()],
                json!({"block": 1000, "observed": true, "target": 3030, "error": "scan failed"})
            );
            assert_eq!(failed["roles"][role.name()]["account"], "partial");
            let current = refresh(&mut inner, 3030, Ok((1, 3031)), "current");
            assert_eq!(
                current["roleSync"][role.name()],
                json!({"block": 3030, "observed": true, "target": 3030, "error": null})
            );
            let failed = refresh(&mut inner, 3032, fail(), "unpublished");
            assert_eq!(
                failed["roleSync"][role.name()],
                json!({"block": 3030, "observed": true, "target": 3030, "error": "scan failed"})
            );
            assert_eq!(failed["roles"][role.name()]["account"], "current");
            assert_eq!(
                failed["roles"]["network"]["sync"],
                json!({"block": 3032, "observed": true, "error": null})
            );
        }
        Ok(())
    }

    #[test]
    fn sync_public_tip_retains_its_last_observation_with_a_generic_error() {
        let mut inner = Inner {
            snapshot: ready(),
            ..Inner::default()
        };
        let refresh_tip = |inner: &mut Inner, result| {
            Desk::refresh_tip(&mut inner.snapshot, result);
            view(inner)
        };
        let fail = || Err(anyhow::anyhow!("private RPC diagnostic"));
        let first = refresh_tip(&mut inner, fail());
        assert_eq!(first["roles"]["network"]["block"], 0);
        assert_eq!(
            first["roles"]["network"]["sync"],
            json!({"block": 0, "observed": false, "error": "The node could not be reached."})
        );
        assert_eq!(
            first["roles"]["authority"]["sync"],
            json!({"block": 0, "observed": false, "error": "The node could not be reached: private RPC diagnostic"})
        );
        refresh_tip(&mut inner, Ok(42));
        let stale = refresh_tip(&mut inner, fail());
        assert_eq!(stale["block"], 42);
        assert_eq!(stale["roles"]["network"]["block"], 42);
        assert_eq!(
            stale["roles"]["network"]["sync"],
            json!({"block": 42, "observed": true, "error": "The node could not be reached."})
        );
        let recovered = refresh_tip(&mut inner, Ok(43));
        assert_eq!(
            recovered["roles"]["network"]["sync"],
            json!({"block": 43, "observed": true, "error": null})
        );
    }

    #[test]
    fn dispatch_counts_only_successful_messages_and_replies() -> Result<()> {
        let proposal = messages::test_proposal();
        let mint = proposal.mint_request(Word::from([1u32, 3, 2, 5]))?;
        let terms = proposal.offer(proposal.borrower, &mint)?;
        let loan = proposal.id;
        let expected = [
            (Role::Borrower, Role::Originator, "acceptance"),
            (Role::Originator, Role::Creditor, "funding"),
        ];
        for fail_reply in [false, true] {
            let mut delivered = vec![];
            let mut attempts = vec![];
            let result = Desk::dispatch_messages(
                vec![Envelope {
                    from: Role::Borrower,
                    to: Role::Originator,
                    message: Message::Acceptance {
                        loan,
                        note: mint.clone(),
                    },
                }],
                42,
                &mut delivered,
                |from, to, message| {
                    attempts.push((from, to, message.kind()));
                    match message {
                        Message::Acceptance { .. } => Ok(vec![Envelope {
                            from: Role::Originator,
                            to: Role::Creditor,
                            message: Message::Funding { terms },
                        }]),
                        Message::Funding { .. } if !fail_reply => Ok(vec![]),
                        _ => bail!("recipient declined"),
                    }
                },
            );
            assert_eq!(result.is_err(), fail_reply);
            assert_eq!(attempts, expected);
            let actual: Vec<_> = delivered
                .iter()
                .map(|d| (d.from, d.to, d.kind.as_str()))
                .collect();
            let delivered_count = if fail_reply { 1 } else { 2 };
            assert_eq!(actual, expected[..delivered_count]);
        }
        Ok(())
    }

    fn card_steps(state: &Value, role: &str) -> Vec<u64> {
        state["roles"][role]["transactions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|record| record["step"].as_u64().unwrap())
            .collect()
    }

    #[test]
    fn unrelated_activity_preserves_a_quiet_desks_latest_card() {
        use super::super::record::tests::{register_sample_roles, sample};

        let mut inner = Inner {
            snapshot: ready(),
            ..Inner::default()
        };
        for role in [Role::Borrower, Role::Creditor] {
            inner.snapshot.parties.get_mut(&role).unwrap().account = format!("0x{}", role.name());
        }
        register_sample_roles(&inner.records);
        inner.records.push(sample(7, "own", "0xborrower"));
        assert_eq!(card_steps(&view(&inner), "borrower"), [7]);
        for id in 8..=208 {
            inner.records.push(sample(id, "own", "0xcreditor"));
        }
        let bare = view(&inner);
        for (role, expected) in [
            (Role::Borrower, vec![7]),
            (Role::Creditor, (179..=208).rev().collect()),
        ] {
            let selected = SharedState::capture(&inner, History::Role(role)).response();
            assert_eq!(card_steps(&bare, role.name()), expected);
            assert_eq!(card_steps(&selected, role.name()), expected);
        }
    }

    #[test]
    fn a_fresh_scenario_can_start_over_a_stalled_step_only() {
        let request = Request {
            loan: Some(Word::from([1u32, 0, 0, 0])),
            ..Request::new(Action::Repay, Role::Borrower)
        };
        let mut inner = Inner {
            snapshot: ready(),
            running: Some(Running::for_request(&request, 7)),
            ..Inner::default()
        };
        let reset = |inner: &Inner| view(inner)["system"]["actions"][0].clone();
        assert_eq!(reset(&inner)["available"], false);
        assert_eq!(reset(&inner)["reason"], "A step is running.");

        // The worker marks the step once an attempt to reconcile it has failed.
        inner.running.as_mut().unwrap().stalled = true;
        assert_eq!(reset(&inner)["available"], true);
        // Loan actions still wait for the step.
        let roles = view(&inner)["roles"].clone();
        assert!(roles["borrower"]["actions"].as_array().is_some());
        assert!(reset_blocked(None).is_none());
    }

    #[tokio::test]
    async fn shared_records_follow_step_owners_across_history_and_scenarios() {
        use super::super::record::tests::{register_sample_roles, sample};
        use axum::response::IntoResponse;

        let mut snapshot = ready();
        for (role, account) in [
            (Role::Creditor, "0xcreditor"),
            (Role::Holder, "0xholder"),
            (Role::Recovery, "0xrecovery"),
            (Role::Originator, "0xoriginator"),
            (Role::Borrower, "0xborrower"),
            (Role::Investor, "0xinvestor"),
        ] {
            snapshot.parties.get_mut(&role).unwrap().account = account.into();
        }
        let result = |id, role, log: &record::Log| Outcome {
            action: "pay",
            role,
            label: "Pay",
            outcome: "confirmed",
            message: format!("Payment {id} confirmed."),
            started_at: 1,
            finished_at: 2,
            info: advanced::StepInfo::finish(id, "pay", "confirmed", json!({}), log, 0),
        };
        let mut records = record::Records::default();
        let mut inner = Inner {
            scenario: 1,
            snapshot,
            steps: 120,
            records: records.log(),
            running: Some(Running {
                action: "pay",
                role: "creditor",
                label: "Pay",
                started_at: 3,
                id: 120,
                automatic: false,
                facts: json!({}),
                stalled: false,
            }),
            ..Inner::default()
        };
        register_sample_roles(&inner.records);
        let mut fund_record = sample(3, "own", "0xcreditor");
        fund_record.inputs[0].sender = Some("0xborrower".into());
        for (actor, tx) in [
            (None, sample(0, "network", "0xfaucet")),
            (None, sample(0, "own", "0xholder")),
            (Some("creditor"), sample(3, "network", "0xfaucet")),
            (Some("creditor"), sample(3, "own", "0xoriginator")),
            (Some("creditor"), fund_record),
            (None, sample(4, "rejected", "0xborrower")),
            (None, sample(5, "network", "0xfaucet")),
            (None, sample(6, "own", "0xrecovery")),
            (Some("holder"), sample(7, "network", "0xfaucet")),
        ] {
            records.set_step(tx.step, actor);
            inner.records.push(tx);
        }
        record_step(&mut records, inner.running.as_ref());
        inner.records.push(sample(120, "network", "0xfaucet"));
        inner.results.extend([
            result(3, "creditor", &inner.records),
            result(7, "holder", &inner.records),
        ]);
        inner.events.lock().unwrap().push(Event {
            step: 4,
            step_id: 3,
            scope: "pay".into(),
            label: "Payment recorded".into(),
            kind: "transaction",
            account: "0xcreditor".into(),
            transaction: Some("0xtx".into()),
            block: Some(12),
            detail: None,
            loan: None,
        });
        let (commands, _) = unbounded_channel();
        let service = Arc::new(Service {
            inner: Mutex::new(inner),
            commands,
        });
        let read = |history, network, roles: &[Role]| {
            let captured = service.capture_state(history);
            assert_eq!(captured.network.is_some(), network);
            assert_eq!(
                captured
                    .transactions
                    .iter()
                    .map(|(role, _)| *role)
                    .collect::<Vec<_>>(),
                roles
            );
            let guard = service.inner.try_lock().unwrap();
            let response = captured.response();
            drop(guard);
            response
        };
        let state = read(History::All, true, &Role::ALL);
        assert_eq!(card_steps(&state, "creditor"), [120, 3, 3]);
        assert_eq!(card_steps(&state, "holder"), [7, 0]);
        assert_eq!(card_steps(&state, "recovery"), [6]);
        assert_eq!(card_steps(&state, "originator"), [3]);
        assert_eq!(card_steps(&state, "network"), [120, 7, 6, 5, 3, 3, 3, 0, 0]);
        let fund = &state["roles"]["creditor"]["transactions"][1];
        assert_eq!(fund["kind"], "own");
        assert_eq!(
            state["roles"]["creditor"]["transactions"][2]["kind"],
            "network"
        );
        assert_eq!(fund["inputs"][0]["sender"], Value::Null);
        assert_eq!(fund["outputs"][0]["sender"], "0xcreditor");
        let public = &state["roles"]["network"]["transactions"][4];
        assert_eq!(public["account"]["details"], "commitments");
        assert_eq!(public["inputs"][0]["known"], "nullifier");
        assert_eq!(public["outputs"][0]["known"], "header");
        assert_eq!(public["outputs"][0]["assets"], Value::Null);
        assert_eq!(state["results"][0]["shape"]["transactions"], 3);
        assert_eq!(state["running"]["id"], 120);
        assert_eq!(state["log"][0]["stepId"], 3);

        let no_cards = read(History::None, false, &[]);
        assert!(
            no_cards["roles"]
                .as_object()
                .unwrap()
                .values()
                .all(|role| role.get("transactions").is_none())
        );
        let check = |history, network: bool, roles: &[Role]| {
            let selected = read(history, network, roles);
            let mut expected = no_cards.clone();
            for name in roles
                .iter()
                .copied()
                .map(Role::name)
                .chain(network.then_some("network"))
            {
                expected["roles"][name]["transactions"] =
                    state["roles"][name]["transactions"].clone();
            }
            assert_eq!(selected, expected);
        };
        check(History::All, true, &Role::ALL);
        check(History::Network, true, &[]);
        check(
            History::HolderRecovery,
            false,
            &[Role::Holder, Role::Recovery],
        );
        for role in Role::ALL {
            check(History::Role(role), false, &[role]);
        }
        let read_http = |url: &str| {
            let uri = url.parse().unwrap();
            super::state(State(service.clone()), Query::try_from_uri(&uri).unwrap())
        };
        for (url, expected) in [("/state", &state), ("/state?history=none", &no_cards)] {
            let response = read_http(url).await.ok().unwrap().0;
            assert_eq!(&response, expected);
        }
        let unknown = read_http("/state?history=fund").await.into_response();
        assert_eq!(unknown.status(), StatusCode::BAD_REQUEST);

        let mut inner = service.lock();
        inner
            .results
            .extend((8..120).map(|id| result(id, "borrower", &record::Log::default())));
        let history = json!(inner.results);
        let with_history = view(&inner);
        assert_eq!(with_history["roles"], state["roles"]);
        assert_eq!(with_history["results"], history);
        assert_eq!(with_history["lastResult"], json!(inner.results.last()));
        drop(inner);

        record_step(&mut records, None);
        service.finish("confirmed", "Payment confirmed.".into(), None);
        assert!(service.begin_step(&Request::new(Action::Claim, Role::Borrower).automatic()));
        record_step(&mut records, service.lock().running.as_ref());
        assert_eq!(records.step, 121);
        let log = records.log();
        log.push(sample(121, "network", "0xfaucet"));
        for id in 122..=322 {
            log.push(sample(id, "rejected", "0xcreditor"));
        }
        log.push(sample(121, "network", "0xborrower"));
        log.push(sample(0, "network", "0xfaucet"));
        log.push(sample(119, "network", "0xfaucet"));

        let running = read(History::All, true, &Role::ALL);
        assert_eq!(running["running"]["automatic"], true);
        assert_eq!(running["running"]["role"], "borrower");
        assert_eq!(card_steps(&running, "borrower"), [121, 121, 4]);
        let borrower = &running["roles"]["borrower"]["transactions"];
        assert_eq!(borrower[0]["account"]["id"], "0xborrower");
        assert_eq!(borrower[1]["account"]["id"], "0xfaucet");
        assert_eq!(card_steps(&running, "network")[..4], [119, 0, 121, 121]);
        for role in Role::ALL.into_iter().filter(|&role| role != Role::Borrower) {
            assert!(!card_steps(&running, role.name()).contains(&121));
        }

        record_step(&mut records, None);
        assert_eq!(records.step, 0);
        service.finish("confirmed", "Notes claimed.".into(), None);
        // Even a late record for the automatic step must have no actor after it finishes.
        log.push(sample(121, "network", "0xfaucet"));
        let completed = read(History::All, true, &Role::ALL);
        assert_eq!(card_steps(&completed, "borrower"), [121, 121, 4]);
        assert_eq!(
            card_steps(&completed, "network")[..5],
            [121, 119, 0, 121, 121]
        );
        assert_eq!(completed["lastResult"]["shape"]["transactions"], 1);
        assert_eq!(completed["lastResult"]["facts"]["blocks"], json!([12]));

        assert!(service.begin_step(&Request::new(Action::Claim, Role::Investor).automatic()));
        record_step(&mut records, service.lock().running.as_ref());
        log.push(sample(records.step, "network", "0xfaucet"));
        assert_eq!(
            card_steps(
                &read(History::Role(Role::Investor), false, &[Role::Investor]),
                "investor"
            ),
            [122]
        );
        service.lock().snapshot.parties.remove(&Role::Investor);
        let missing = read(History::Role(Role::Investor), false, &[]);
        assert!(missing["roles"]["investor"].is_null());

        let mut inner = service.lock();
        inner.snapshot.phase = Phase::Failed;
        let unavailable = SharedState::capture(&inner, History::All);
        assert!(unavailable.transactions.is_empty() && unavailable.network.is_none());
        inner.snapshot.phase = Phase::Ready;
        inner.scenario = 2;
        inner.running = None;
        inner.results.clear();
        inner.records = record::Log::default();
        inner
            .records
            .register_roles(Role::ALL.map(|role| (role.name(), format!("0xnew-{}", role.name()))));
        inner
            .snapshot
            .parties
            .get_mut(&Role::Holder)
            .unwrap()
            .account = "0xnew-holder".into();
        inner.records.push(sample(123, "own", "0xholder"));
        inner.records.push(sample(123, "own", "0xnew-holder"));
        inner.records.push(sample(123, "network", "0xfaucet"));
        let outcome = result(123, "system", &inner.records);
        inner.results.push(outcome);
        let reset = view(&inner);
        assert_eq!(card_steps(&reset, "holder"), [123]);
        assert_eq!(card_steps(&reset, "network"), [123, 123, 123]);
        assert!(card_steps(&reset, "borrower").is_empty());
        assert!(card_steps(&reset, "creditor").is_empty());
        assert_eq!(reset["results"], json!(inner.results));
    }

    fn on_loan(actor: &str) -> Params {
        Params {
            actor: Some(actor.into()),
            loan: Some(LOAN.into()),
            ..Params::default()
        }
    }

    fn the_loan(snapshot: &mut Snapshot, role: Role) -> &mut LoanView {
        &mut snapshot.parties.get_mut(&role).unwrap().loans[0]
    }

    #[test]
    fn scd_controls_require_a_current_unsettled_bond_and_a_fresh_decision() {
        let mut snapshot = ready();
        let scd = Role::Originator;
        let order = on_loan("originator");
        let loan = the_loan(&mut snapshot, scd);
        loan.bond_status = Some("issued");
        loan.bond = Some(views::BondView {
            state: "held",
            role: Some(Role::Creditor),
            ..Default::default()
        });
        assert!(Action::FreezeBond.request(&snapshot, &order).is_err());
        snapshot.refresh_role(scd, Ok(SyncView::at_block(40)));
        for actor in ["authority", "borrower", "creditor", "investor"] {
            assert!(
                Action::FreezeBond
                    .request(&snapshot, &on_loan(actor))
                    .is_err()
            );
        }
        let freeze = Action::FreezeBond.request(&snapshot, &order).unwrap();
        assert_eq!(freeze.bond_label(), "freeze-bond-1");
        let seize = Params {
            target: Some("investor".into()),
            decision: Some(2),
            ..order.clone()
        };
        let loan = the_loan(&mut snapshot, scd);
        loan.bond_frozen = true;
        loan.bond_orders.push(views::BondOrder {
            action: freeze.action.name().into(),
            block: 40,
            token: LOAN.into(),
            replacement: None,
            target: None,
        });
        loan.seize_after = Some(60);
        assert!(Action::FreezeBond.request(&snapshot, &order).is_err());
        assert!(Action::UnfreezeBond.request(&snapshot, &order).is_ok());
        assert!(Action::SeizeBond.request(&snapshot, &seize).is_err());
        snapshot.refresh_role(scd, Ok(SyncView::at_block(60)));
        let request = Action::SeizeBond
            .request(&snapshot, &seize)
            .unwrap()
            .for_submission();
        assert_eq!(request.bond_label(), "seize-bond-2");
        assert_eq!(request.target, Some(Role::Investor));
        assert!(request.seizure_seed.is_some());
        assert_eq!(
            serde_json::from_value::<Request>(json!(request)).unwrap(),
            request
        );
        assert_eq!(
            advanced::facts(&request),
            json!({"actor":"originator","loan":LOAN,"target":"investor"})
        );
        for bad in [
            Params {
                decision: Some(1),
                ..seize.clone()
            },
            Params {
                target: Some("creditor".into()),
                ..seize.clone()
            },
            Params {
                target: Some("recovery".into()),
                ..seize.clone()
            },
        ] {
            assert!(Action::SeizeBond.request(&snapshot, &bad).is_err());
        }
        for (state, pool, allowed) in [
            ("offered", false, true),
            ("in-transit", false, false),
            ("held", true, false),
            ("to-pool", false, false),
            ("returning", false, false),
        ] {
            let bond = the_loan(&mut snapshot, scd).bond.as_mut().unwrap();
            bond.state = state;
            bond.pool = pool;
            assert_eq!(
                Action::SeizeBond.request(&snapshot, &seize).is_ok(),
                allowed,
                "{state}"
            );
        }
        assert!(Action::UnfreezeBond.request(&snapshot, &order).is_err());
    }

    #[test]
    fn recovery_needs_a_superseded_outstanding_payment_at_its_reclaim_height() {
        let mut snapshot = ready();
        let borrower = Role::Borrower;
        let params = on_loan("borrower");
        snapshot.refresh_role(borrower, Ok(SyncView::at_block(19)));
        let loan = the_loan(&mut snapshot, borrower);
        loan.repayment_pending = true;
        loan.drawn = true;
        assert!(
            Action::ReclaimRepayment
                .request(&snapshot, &params)
                .is_err()
        );
        let loan = the_loan(&mut snapshot, borrower);
        loan.bond_generation = 2;
        loan.reclaim_at = Some(20);
        assert!(
            Action::ReclaimRepayment
                .request(&snapshot, &params)
                .is_err()
        );
        snapshot.refresh_role(borrower, Ok(SyncView::at_block(20)));
        let refund = Action::ReclaimRepayment
            .request(&snapshot, &params)
            .unwrap();
        assert_eq!(refund.bond_label(), "reclaim-repayment-2");
        assert!(
            Action::Repay
                .request(&snapshot, &params)
                .unwrap_err()
                .contains("outstanding")
        );
        the_loan(&mut snapshot, borrower).repaid = true;
        assert!(
            Action::ReclaimRepayment
                .request(&snapshot, &params)
                .is_err()
        );
    }

    #[test]
    fn automatic_issuance_uses_fresh_observations_and_retries_each_loan_independently() {
        let mut snapshot = ready();
        let mut issuance = AutoIssuance::default();
        let scd = Role::Originator;
        the_loan(&mut snapshot, scd).accepted = Some(true);
        the_loan(&mut snapshot, scd).escrowed = true;
        assert!(issuance.next(&snapshot).is_none());
        snapshot.refresh_role(scd, Ok(SyncView::at_block(7)));
        snapshot.refresh_role(scd, Err(anyhow::anyhow!("could not read the faucet")));
        assert!(issuance.next(&snapshot).is_none());
        snapshot.refresh_role(scd, Ok(SyncView::at_block(8)));
        snapshot.network_sync.error = Some("could not reconcile a pending transaction".into());
        assert!(issuance.next(&snapshot).is_none());
        snapshot.network_sync.observe(8);

        let second_id = Word::from([2u32, 0, 0, 0]);
        let mut second = the_loan(&mut snapshot, scd).clone();
        second.id = second_id.to_hex();
        snapshot.parties.get_mut(&scd).unwrap().loans.push(second);
        let first = issuance.next(&snapshot).unwrap();
        assert_eq!((first.action, first.actor), (Action::IssueBond, scd));
        assert_eq!(first.loan.unwrap().to_hex(), LOAN);
        issuance.finished(&first, false);
        assert_eq!(issuance.next(&snapshot).unwrap().loan, Some(second_id));
        snapshot.parties.get_mut(&scd).unwrap().loans[1].cancelled = true;
        assert!(issuance.next(&snapshot).is_none());
        issuance.retry_after.insert(LOAN.into(), Instant::now());
        assert_eq!(issuance.next(&snapshot).unwrap().loan, first.loan);
        the_loan(&mut snapshot, scd).bond_status = Some("issued");
        assert!(issuance.next(&snapshot).is_none());
    }

    #[test]
    fn a_loan_needs_terms_and_the_borrowers_acceptance() {
        let mut snapshot = ready();
        let propose = |principal, percent, creditor: &str| Params {
            principal,
            interest_percent: percent,
            creditor: Some(creditor.into()),
            ..Params::default()
        };
        let proposed = Action::ProposeLoan
            .request(&snapshot, &propose(Some(250), Some(12), "investor"))
            .unwrap();
        assert_eq!(
            (proposed.amount, proposed.percent, proposed.target),
            (250, 12, None)
        );
        for bad in [
            propose(None, Some(5), "creditor"),
            propose(Some(0), Some(5), "creditor"),
            propose(Some(100), Some(101), "creditor"),
            Params {
                borrower: Some("holder".into()),
                ..propose(Some(100), Some(5), "creditor")
            },
        ] {
            assert!(Action::ProposeLoan.request(&snapshot, &bad).is_err());
        }

        // the originator cannot issue before the borrower accepted
        assert!(
            Action::IssueBond
                .request(&snapshot, &on_loan("originator"))
                .is_err()
        );
        assert!(
            Action::AcceptTerms
                .request(&snapshot, &on_loan("borrower"))
                .is_ok()
        );
        the_loan(&mut snapshot, Role::Borrower).accepted = Some(true);
        the_loan(&mut snapshot, Role::Originator).accepted = Some(true);
        assert!(
            Action::AcceptTerms
                .request(&snapshot, &on_loan("borrower"))
                .is_err()
        );
        assert!(
            Action::IssueBond
                .request(&snapshot, &on_loan("originator"))
                .is_err()
        );
        let choose = Params {
            creditor: Some("investor".into()),
            ..on_loan("originator")
        };
        assert_eq!(
            Action::OfferLoan
                .request(&snapshot, &choose)
                .unwrap()
                .target,
            Some(Role::Investor)
        );
        the_loan(&mut snapshot, Role::Originator).escrowed = true;
        assert!(
            Action::IssueBond
                .request(&snapshot, &on_loan("originator"))
                .is_ok()
        );
        let desk = role_json(&snapshot, Role::Originator, false);
        assert!(
            !desk["loans"][0]["actions"]
                .as_array()
                .unwrap()
                .contains(&json!("issue-bond"))
        );
        the_loan(&mut snapshot, Role::Originator).bond_status = Some("issued");
        assert!(
            Action::IssueBond
                .request(&snapshot, &on_loan("originator"))
                .is_err()
        );
    }

    #[test]
    fn each_party_acts_on_what_it_has_seen() {
        let mut snapshot = ready();
        // nothing is on-chain yet
        for (action, actor) in [
            (Action::FundLoan, "creditor"),
            (Action::TakeLoan, "borrower"),
            (Action::Repay, "borrower"),
            (Action::AcceptRepayment, "creditor"),
        ] {
            assert!(
                action.request(&snapshot, &on_loan(actor)).is_err(),
                "{action:?}"
            );
        }
        // only the fund the terms name knows the loan
        assert!(
            Action::FundLoan
                .request(&snapshot, &on_loan("investor"))
                .is_err()
        );

        the_loan(&mut snapshot, Role::Creditor).offered = true;
        assert!(
            Action::FundLoan
                .request(&snapshot, &on_loan("creditor"))
                .is_ok()
        );
        snapshot.parties.get_mut(&Role::Creditor).unwrap().balance = Some(999);
        assert!(
            Action::FundLoan
                .request(&snapshot, &on_loan("creditor"))
                .is_err()
        );

        let borrower = the_loan(&mut snapshot, Role::Borrower);
        borrower.loan_note_seen = true;
        assert!(
            Action::TakeLoan
                .request(&snapshot, &on_loan("borrower"))
                .is_ok()
        );
        the_loan(&mut snapshot, Role::Borrower).drawn = true;
        // the borrower holds only the interest
        assert!(
            Action::Repay
                .request(&snapshot, &on_loan("borrower"))
                .is_err()
        );
        snapshot.parties.get_mut(&Role::Borrower).unwrap().balance = Some(1050);
        assert!(
            Action::Repay
                .request(&snapshot, &on_loan("borrower"))
                .is_ok()
        );

        let creditor = the_loan(&mut snapshot, Role::Creditor);
        creditor.funded = true;
        creditor.holds_bond = true;
        assert!(
            Action::AcceptRepayment
                .request(&snapshot, &on_loan("creditor"))
                .is_err()
        );
        the_loan(&mut snapshot, Role::Creditor).repayment_seen = true;
        assert!(
            Action::AcceptRepayment
                .request(&snapshot, &on_loan("creditor"))
                .is_ok()
        );
        // After collection SCD owns the burn action.
        let creditor = the_loan(&mut snapshot, Role::Creditor);
        creditor.holds_bond = false;
        creditor.redeemed = true;
        assert!(
            Action::AcceptRepayment
                .request(&snapshot, &on_loan("creditor"))
                .is_err()
        );
        the_loan(&mut snapshot, Role::Creditor).burned = true;
        assert!(
            Action::AcceptRepayment
                .request(&snapshot, &on_loan("creditor"))
                .is_err()
        );
    }

    /// The terms name the borrower, so only the borrower gets them. A fund is told of a loan
    /// by the originator alone, in a message of its own kind, and what a fund shows of a loan
    /// has neither the borrower nor whether it accepted.
    #[test]
    fn a_fund_never_gets_the_terms() {
        for fund in FUNDS {
            for sender in Role::ALL {
                assert!(!Message::allowed("terms", sender, fund));
                assert_eq!(
                    Message::allowed("funding", sender, fund),
                    sender == Role::Originator
                );
            }
        }
        assert!(Message::allowed("terms", Role::Originator, Role::Borrower));
        assert!(!Message::allowed(
            "funding",
            Role::Originator,
            Role::Borrower
        ));

        let view = serde_json::to_value(LoanView {
            creditor: "0xfund".into(),
            ..loan()
        })
        .unwrap();
        assert!(view.get("borrower").is_none() && view.get("accepted").is_none());
        let view = serde_json::to_value(LoanView {
            borrower: Some("0xborrower".into()),
            accepted: Some(false),
            ..loan()
        })
        .unwrap();
        assert_eq!(view["borrower"], "0xborrower");
        assert_eq!(view["accepted"], false);
    }

    /// What an account can spend is what it holds less what the issuer froze or confiscated.
    /// Paying, funding, buying and repaying are bounded by that, and the reason names both
    /// numbers the desk shows. Without the faucet's record, by what the account holds.
    #[test]
    fn spending_is_bounded_by_the_available_amount() {
        let mut snapshot = ready();
        let restrict = |snapshot: &mut Snapshot, role, frozen: u64, confiscated: u64| {
            snapshot.parties.get_mut(&role).unwrap().restrictions = Some((
                AssetAmount::new(frozen).unwrap(),
                AssetAmount::new(confiscated).unwrap(),
            ));
        };
        let pay = |snapshot: &Snapshot, amount| {
            let params = Params {
                actor: Some("holder".into()),
                amount: Some(amount),
                ..Params::default()
            };
            Action::Pay.request(snapshot, &params).map(|_| ())
        };
        // the holder holds 500
        assert!(pay(&snapshot, 500).is_ok());
        restrict(&mut snapshot, Role::Holder, 100, 300);
        assert!(pay(&snapshot, 100).is_ok());
        assert_eq!(
            pay(&snapshot, 101).unwrap_err(),
            "The amount must be between 1 and 100, not 101."
        );
        let view = role_json(&snapshot, Role::Holder, false);
        let offered = view["actions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|action| action["name"] == "pay")
            .unwrap();
        assert_eq!(offered["available"], true, "{offered}");
        restrict(&mut snapshot, Role::Holder, 200, 300);
        assert_eq!(
            pay(&snapshot, 1).unwrap_err(),
            "Company B (account holder) has 0 stablecoins available of the 500 it holds, and \
             the least to send is 1."
        );

        // the fund holds 1,000 and the loan's principal is 1,000
        the_loan(&mut snapshot, Role::Creditor).offered = true;
        let fund = on_loan("creditor");
        assert!(Action::FundLoan.request(&snapshot, &fund).is_ok());
        restrict(&mut snapshot, Role::Creditor, 1, 0);
        assert_eq!(
            Action::FundLoan.request(&snapshot, &fund).unwrap_err(),
            "FIDC 1 (first fund) has 999 stablecoins available of the 1000 it holds, and the \
             principal is 1000."
        );
    }

    /// The issuer confiscates no more than an account holds. It reads a public account's
    /// balance on-chain. A private account's it knows only from its ledger, so it confiscates
    /// from one only while it decrypts and has caught up. Freezing more than a private account
    /// holds stays allowed: the faucet then freezes what the account receives later.
    #[test]
    fn a_confiscation_is_bounded_by_what_the_account_holds() {
        let mut snapshot = ready();
        snapshot.authority.customers.push(CustomerView {
            role: Some(Role::Creditor),
            account: String::new(),
            public_balance: None,
            blocked: true,
            frozen: 100,
            confiscated: 0,
            balance: None,
            in_transit: None,
        });
        let on = |amount| Params {
            target: Some("creditor".into()),
            amount: Some(amount),
            ..Params::default()
        };
        fn fund(snapshot: &mut Snapshot) -> &mut CustomerView {
            snapshot.authority.customers.last_mut().unwrap()
        }
        let confiscate = |snapshot: &Snapshot, amount| {
            Action::Confiscate
                .request(snapshot, &on(amount))
                .map(|_| ())
        };
        // not decrypting: the authority does not know what the fund holds
        assert!(
            confiscate(&snapshot, 1)
                .unwrap_err()
                .starts_with("The authority does not know what this private account holds.")
        );
        // decrypting, but the ledger is behind the chain
        snapshot.authority.tracking.decrypting = true;
        fund(&mut snapshot).balance = Some(1000);
        assert!(confiscate(&snapshot, 1).is_err());
        snapshot.authority.tracking.caught_up = true;
        assert!(confiscate(&snapshot, 900).is_ok());
        assert_eq!(
            confiscate(&snapshot, 1500).unwrap_err(),
            "The amount must be between 1 and 900, not 1500."
        );
        fund(&mut snapshot).confiscated = 900;
        assert_eq!(
            confiscate(&snapshot, 1).unwrap_err(),
            "All of the account's balance is already restricted."
        );
        // freezing more than it holds is allowed for a private account, with or without ledger
        assert!(Action::Freeze.request(&snapshot, &on(5000)).is_ok());
        snapshot.authority.tracking.decrypting = false;
        assert!(Action::Freeze.request(&snapshot, &on(5000)).is_ok());
        // a public account's balance is on-chain: both are bounded by it, as before
        let holder = |amount| Params {
            target: Some("holder".into()),
            amount: Some(amount),
            ..Params::default()
        };
        assert!(Action::Freeze.request(&snapshot, &holder(500)).is_ok());
        assert!(Action::Freeze.request(&snapshot, &holder(501)).is_err());
    }

    /// A fund and the borrower do not pay each other by name. The two funds do, and anybody
    /// pays the account holder or an outside account.
    #[test]
    fn a_fund_and_the_borrower_do_not_pay_each_other() {
        let snapshot = ready();
        let pay = |actor: &str, target: Option<&str>| {
            let params = Params {
                actor: Some(actor.into()),
                target: target.map(str::to_owned),
                amount: Some(1),
                ..Params::default()
            };
            Action::Pay.request(&snapshot, &params).map(|_| ())
        };
        for (actor, target) in [
            ("creditor", "borrower"),
            ("investor", "borrower"),
            ("borrower", "creditor"),
            ("borrower", "investor"),
        ] {
            assert!(
                pay(actor, Some(target))
                    .unwrap_err()
                    .starts_with("A fund and the borrower do not pay each other directly."),
                "{actor} to {target}"
            );
        }
        for (actor, target) in [
            ("creditor", Some("investor")),
            ("investor", Some("creditor")),
            ("creditor", Some("holder")),
            ("borrower", Some("holder")),
            ("holder", Some("borrower")),
            ("borrower", None),
            ("creditor", None),
        ] {
            assert_eq!(pay(actor, target), Ok(()), "{actor} to {target:?}");
        }
    }

    /// An account claims by itself by default, and its holder can switch that off and on.
    #[test]
    fn an_account_claims_by_itself_unless_told_not_to() {
        let mut snapshot = ready();
        let holder = Params {
            actor: Some("holder".into()),
            ..Params::default()
        };
        let set = |snapshot: &mut Snapshot, automatic| {
            snapshot.parties.get_mut(&Role::Holder).unwrap().auto_claim = Some(automatic);
        };
        set(&mut snapshot, true);
        assert!(Action::ManualClaim.request(&snapshot, &holder).is_ok());
        assert_eq!(
            Action::AutoClaim.request(&snapshot, &holder).unwrap_err(),
            "This account already claims by itself."
        );
        set(&mut snapshot, false);
        assert!(Action::AutoClaim.request(&snapshot, &holder).is_ok());
        assert!(Action::ManualClaim.request(&snapshot, &holder).is_err());
        // the originator and the authority hold no stablecoins
        let originator = Params {
            actor: Some("originator".into()),
            ..Params::default()
        };
        assert!(Action::AutoClaim.request(&snapshot, &originator).is_err());
    }

    /// The lending pool as a fund read it: 1000 to lend, 900 at most against one bond.
    fn with_pool(snapshot: &mut Snapshot) {
        for fund in FUNDS {
            snapshot.parties.get_mut(&fund).unwrap().pool = Some(views::PoolView {
                account: "0xpool".into(),
                balance: 1000,
                term: 20,
                fee: 200,
                max_loan: 900,
                block: 100,
                block_seconds: Some(12),
            });
        }
    }

    /// What a fund's request to the pool would send, or why it is refused.
    fn to_pool(snapshot: &Snapshot, action: Action, params: &Params) -> Result<(u64, u32), String> {
        let request = action.request(snapshot, params)?;
        Ok((request.amount, request.deadline))
    }

    fn refused(result: Result<(u64, u32), String>, reason: &str) {
        let error = result.unwrap_err();
        assert!(error.contains(reason), "{error}");
    }

    #[test]
    fn a_fund_pledges_a_bond_it_holds_within_what_the_pool_lends() {
        let mut snapshot = ready();
        the_loan(&mut snapshot, Role::Creditor).holds_bond = true;
        let pledge = |snapshot: &Snapshot, amount: Option<u64>| {
            let params = Params {
                amount,
                ..on_loan("creditor")
            };
            to_pool(snapshot, Action::PledgeBond, &params)
        };
        // without a pool, as in the single-process demo
        refused(pledge(&snapshot, None), "This demo has no lending pool.");
        with_pool(&mut snapshot);
        let state = role_json(&snapshot, Role::Creditor, false);
        assert_eq!(state["pool"]["maxLoan"], 900);
        assert_eq!(state["pool"]["balance"], 1000);
        let actions = state["loans"][0]["actions"].as_array().unwrap();
        assert!(actions.contains(&json!("pledge-bond")));
        // by default 80 % of the principal, and the pool accepts it for a few blocks
        let until = 100 + fund::POOL_PATIENCE;
        assert_eq!(pledge(&snapshot, None), Ok((800, until)));
        assert_eq!(pledge(&snapshot, Some(900)), Ok((900, until)));
        // above the pool's cap, and above what it holds
        refused(pledge(&snapshot, Some(901)), "between 1 and 900");
        refused(pledge(&snapshot, Some(0)), "between 1 and 900");
        let creditor = snapshot.parties.get_mut(&Role::Creditor).unwrap();
        creditor.pool.as_mut().unwrap().balance = 500;
        let state = role_json(&snapshot, Role::Creditor, false);
        let actions = state["loans"][0]["actions"].as_array().unwrap();
        assert!(actions.contains(&json!("pledge-bond")));
        assert_eq!(pledge(&snapshot, Some(500)), Ok((500, until)));
        refused(
            pledge(&snapshot, None),
            "The lending pool holds 500 stablecoins and cannot lend 800.",
        );
        refused(
            pledge(&snapshot, Some(501)),
            "The lending pool holds 500 stablecoins and cannot lend 501.",
        );
        let creditor = snapshot.parties.get_mut(&Role::Creditor).unwrap();
        creditor.pool.as_mut().unwrap().balance = 0;
        let state = role_json(&snapshot, Role::Creditor, false);
        let actions = state["loans"][0]["actions"].as_array().unwrap();
        assert!(!actions.contains(&json!("pledge-bond")));
        // a principal whose 80 % is above the cap is capped by default
        the_loan(&mut snapshot, Role::Creditor).principal = 5000;
        with_pool(&mut snapshot);
        assert_eq!(pledge(&snapshot, None), Ok((900, until)));

        // a bond reserved for collection, already with the pool or not held cannot be pledged
        the_loan(&mut snapshot, Role::Creditor).collection_reserved = true;
        refused(pledge(&snapshot, None), "reserved");
        let loan = the_loan(&mut snapshot, Role::Creditor);
        loan.collection_reserved = false;
        loan.pool = Some(views::PoolDealView::default());
        refused(pledge(&snapshot, None), "already");
        let loan = the_loan(&mut snapshot, Role::Creditor);
        loan.pool = None;
        loan.holds_bond = false;
        refused(pledge(&snapshot, None), "The fund does not hold the bond.");
    }

    #[test]
    fn a_pledged_bond_is_redeemed_before_the_deadline_and_bought_after_it() {
        use Action::{BuyFromPool as Buy, CollectFromPool as Collect, RedeemBond as Redeem};
        let mut snapshot = ready();
        with_pool(&mut snapshot);
        let investor = snapshot.parties.get_mut(&Role::Investor).unwrap();
        investor.loans.push(loan());
        let ask = |snapshot: &Snapshot, action, fund| to_pool(snapshot, action, &on_loan(fund));
        // the pool holds the bond the first fund pledged
        let held = |snapshot: &mut Snapshot, deadline_passed: bool| {
            for (fund, mine) in [(Role::Creditor, true), (Role::Investor, false)] {
                the_loan(snapshot, fund).pool = Some(views::PoolDealView {
                    state: "pledged",
                    mine,
                    redemption: Some(816),
                    deadline_passed,
                    ..views::PoolDealView::default()
                });
            }
        };
        let balance = |snapshot: &mut Snapshot, fund, amount| {
            snapshot.parties.get_mut(&fund).unwrap().balance = Some(amount);
        };
        // nothing is with the pool yet
        refused(ask(&snapshot, Redeem, "creditor"), "has no bond");
        refused(ask(&snapshot, Buy, "investor"), "holds no bond");

        held(&mut snapshot, false);
        // a pledged bond is neither sold nor collected: the fund does not hold it
        for action in [Action::OfferSale, Action::AcceptRepayment] {
            assert!(ask(&snapshot, action, "creditor").is_err());
        }
        // only the fund that pledged redeems, and before the deadline nobody else buys
        let until = 100 + fund::POOL_PATIENCE;
        assert_eq!(ask(&snapshot, Redeem, "creditor"), Ok((816, until)));
        refused(ask(&snapshot, Redeem, "investor"), "has no bond");
        refused(ask(&snapshot, Buy, "creditor"), "holds no bond");
        refused(ask(&snapshot, Buy, "investor"), "Until the deadline");
        // the fund needs the loan and the fee
        balance(&mut snapshot, Role::Creditor, 815);
        refused(
            ask(&snapshot, Redeem, "creditor"),
            "redemption amount is 816",
        );
        balance(&mut snapshot, Role::Creditor, 1800);
        // while the pool has not lent, or a payment is under way, there is nothing to pay
        for state in ["pledging", "pledge-refused", "paying", "released"] {
            let loan = the_loan(&mut snapshot, Role::Creditor);
            loan.pool.as_mut().unwrap().state = state;
            assert!(ask(&snapshot, Redeem, "creditor").is_err(), "{state}");
        }

        // from the deadline on the other fund buys, and the fund that pledged no longer redeems
        held(&mut snapshot, true);
        refused(ask(&snapshot, Redeem, "creditor"), "deadline has passed");
        assert_eq!(ask(&snapshot, Buy, "investor"), Ok((816, until)));
        balance(&mut snapshot, Role::Investor, 100);
        refused(ask(&snapshot, Buy, "investor"), "price is 816");

        // the fund receives what the pool sent only when something waits for it
        assert!(ask(&snapshot, Collect, "creditor").is_err());
        let loan = the_loan(&mut snapshot, Role::Creditor);
        loan.pool.as_mut().unwrap().next = Some("bond");
        assert!(ask(&snapshot, Collect, "creditor").is_ok());
    }

    #[test]
    fn the_issuer_blocks_the_lending_pool_like_any_account_holder() {
        let mut snapshot = ready();
        let on_pool = |snapshot: &Snapshot, action: Action, amount: Option<u64>| {
            let params = Params {
                target: Some("pool".into()),
                amount,
                ..Params::default()
            };
            action.request(snapshot, &params)
        };
        assert_eq!(
            on_pool(&snapshot, Action::Block, None).unwrap_err(),
            "This demo has no lending pool."
        );
        snapshot.authority.customers.push(CustomerView {
            role: None,
            account: "0xpool".into(),
            public_balance: Some(1000),
            blocked: false,
            frozen: 0,
            confiscated: 0,
            balance: None,
            in_transit: None,
        });
        let block = on_pool(&snapshot, Action::Block, None).unwrap();
        assert!(block.pool && block.target.is_none());
        assert_eq!(advanced::facts(&block)["target"], "pool");
        // Its balance is public, so the issuer freezes within it, and confiscates once the
        // pool is blocked. A minted note names no network target: nothing is minted to it.
        for (blocked, action, amount, allowed) in [
            (false, Action::Unblock, None, false),
            (false, Action::Freeze, Some(1000), true),
            (false, Action::Freeze, Some(1001), false),
            (false, Action::Confiscate, Some(1), false),
            (false, Action::Mint, Some(1), false),
            (true, Action::Block, None, false),
            (true, Action::Unblock, None, true),
            (true, Action::Confiscate, Some(300), true),
        ] {
            snapshot.authority.customers.last_mut().unwrap().blocked = blocked;
            let request = on_pool(&snapshot, action, amount);
            assert_eq!(request.is_ok(), allowed, "{} {blocked}", action.name());
        }

        // the treasury lists the pool with the account holders, and offers its controls
        let state = role_json(&snapshot, Role::Authority, false);
        let rows = state["customers"].as_array().unwrap();
        let pool = rows.iter().find(|row| row["role"] == "pool").unwrap();
        assert_eq!(pool["heldAmount"], "1000");
        assert_eq!(pool["blocked"], true);
        assert!(
            pool["actions"]
                .as_array()
                .unwrap()
                .contains(&json!("unblock"))
        );

        // a request saved before there was a pool addresses none, and one that does survives
        let saved = json!({"action": "Block", "actor": "authority", "target": "holder",
            "loan": null, "amount": 0, "percent": 0});
        let old: Request = serde_json::from_value(saved).unwrap();
        assert!(!old.pool && old.deadline == 0);
        let again: Request = serde_json::from_value(serde_json::to_value(&block).unwrap()).unwrap();
        assert_eq!(again, block);
    }

    #[test]
    fn a_buyer_cannot_relist_the_same_ccb_but_can_sell_a_replacement() {
        for (buyer, generation) in [
            (Role::Investor, 0),
            (Role::Creditor, 1),
            (Role::Investor, 2),
        ] {
            let mut snapshot = ready();
            let params = on_loan(buyer.name());
            snapshot.parties.get_mut(&buyer).unwrap().loans = vec![LoanView {
                holds_bond: true,
                bond_generation: generation,
                sale: Some(SaleView {
                    selling: false,
                    filled: true,
                    price: 121,
                    on_chain: true,
                    ..SaleView::default()
                }),
                ..loan()
            }];
            let view = role_json(&snapshot, buyer, false);
            let actions = view["loans"][0]["actions"].as_array().unwrap();
            assert!(!actions.contains(&json!("offer-sale")), "{actions:?}");
            assert_eq!(
                Action::OfferSale.request(&snapshot, &params).unwrap_err(),
                "This CCB has already been offered for sale."
            );

            let next = the_loan(&mut snapshot, buyer);
            next.bond_generation += 1;
            next.sale = None;
            let offer = Action::OfferSale.request(&snapshot, &params).unwrap();
            assert_eq!(offer.round, generation + 1);
        }
    }

    #[test]
    fn only_the_holder_of_the_bond_sells_it() {
        let mut snapshot = ready();
        assert!(
            Action::OfferSale
                .request(&snapshot, &on_loan("creditor"))
                .is_err()
        );
        the_loan(&mut snapshot, Role::Creditor).holds_bond = true;
        let offer = Action::OfferSale
            .request(
                &snapshot,
                &Params {
                    price: Some(990),
                    ..on_loan("creditor")
                },
            )
            .unwrap();
        assert_eq!((offer.amount, offer.target), (990, Some(Role::Investor)));

        // the buyer learns of the loan from the seller, and buys once it sees the sale note
        assert!(
            Action::BuyBond
                .request(&snapshot, &on_loan("investor"))
                .is_err()
        );
        let sale = SaleView {
            price: 990,
            ..SaleView::default()
        };
        let investor = snapshot.parties.get_mut(&Role::Investor).unwrap();
        investor.loans.push(LoanView {
            sale: Some(sale.clone()),
            ..loan()
        });
        assert!(
            Action::BuyBond
                .request(&snapshot, &on_loan("investor"))
                .is_err()
        );
        the_loan(&mut snapshot, Role::Investor).sale = Some(SaleView {
            on_chain: true,
            ..sale
        });
        assert!(
            Action::BuyBond
                .request(&snapshot, &on_loan("investor"))
                .is_ok()
        );
        // the buyer then collects the repayment
        let investor = the_loan(&mut snapshot, Role::Investor);
        investor.holds_bond = true;
        investor.repayment_seen = true;
        assert!(
            Action::AcceptRepayment
                .request(&snapshot, &on_loan("investor"))
                .is_ok()
        );
    }

    #[test]
    fn authority_customer_json_keeps_exact_balance_amounts() {
        const HELD: i64 = 18_014_398_509_482_013;
        const FROZEN: u64 = 9_007_199_254_740_993;
        const CONFISCATED: u64 = 9_007_199_254_740_995;
        const IN_TRANSIT: u64 = 9_007_199_254_740_997;
        const SUPPLY: u64 = HELD as u64 + IN_TRANSIT - CONFISCATED;

        let mut snapshot = ready();
        snapshot.authority.supply = SUPPLY;
        snapshot.authority.totals = Some(TotalsView {
            held: HELD,
            in_transit: IN_TRANSIT,
            confiscated: CONFISCATED,
            matches_supply: true,
            ..TotalsView::default()
        });
        let holder = &mut snapshot.authority.customers[0];
        holder.balance = Some(HELD);
        holder.frozen = FROZEN;
        holder.confiscated = CONFISCATED;
        holder.in_transit = Some(IN_TRANSIT);

        let view = role_json(&snapshot, Role::Authority, false);
        let customer = &view["customers"][0];

        assert_eq!(view["supply"].as_u64(), Some(SUPPLY));
        assert_eq!(view["supplyAmount"].as_str(), Some("18014398509482015"));
        assert_eq!(
            view["totals"]["heldAmount"].as_str(),
            Some("18014398509482013")
        );
        assert_eq!(
            view["totals"]["inTransitAmount"].as_str(),
            Some("9007199254740997")
        );
        assert_eq!(view["totals"]["inTransitUnnamedAmount"].as_str(), Some("0"));
        assert_eq!(
            view["totals"]["confiscatedAmount"].as_str(),
            Some("9007199254740995")
        );
        assert_eq!(customer["heldAmount"].as_str(), Some("18014398509482013"));
        assert_eq!(
            customer["inTransitAmount"].as_str(),
            Some("9007199254740997")
        );
        assert_eq!(customer["frozen"].as_u64(), Some(FROZEN));
        assert_eq!(customer["frozenAmount"].as_str(), Some("9007199254740993"));
        assert_eq!(
            customer["confiscatedAmount"].as_str(),
            Some("9007199254740995")
        );
    }

    #[test]
    fn party_json_keeps_the_balance_and_restrictions_exact() {
        const HELD: u64 = 27_021_597_764_222_985;
        const FROZEN: u64 = 9_007_199_254_740_993;
        const CONFISCATED: u64 = 9_007_199_254_740_995;

        let mut snapshot = ready();
        let holder = snapshot.parties.get_mut(&Role::Holder).unwrap();
        holder.balance = Some(HELD);

        let unavailable = role_json(&snapshot, Role::Holder, false);
        assert_eq!(unavailable["balance"].as_u64(), Some(HELD));
        assert_eq!(unavailable.get("availableBalance"), Some(&Value::Null));

        let holder = snapshot.parties.get_mut(&Role::Holder).unwrap();
        holder.restrictions = Some((
            AssetAmount::new(FROZEN).unwrap(),
            AssetAmount::new(CONFISCATED).unwrap(),
        ));

        let view = role_json(&snapshot, Role::Holder, false);
        assert_eq!(view["balance"].as_u64(), Some(HELD));
        assert_eq!(view["availableBalance"].as_str(), Some("9007199254740997"));
        assert_eq!(view["frozenAmount"].as_str(), Some("9007199254740993"));
        assert_eq!(view["confiscatedAmount"].as_str(), Some("9007199254740995"));
    }

    #[test]
    fn the_issuer_acts_on_an_account_and_decrypts_on_request() {
        let mut snapshot = ready();
        let on = |amount| Params {
            target: Some("holder".into()),
            amount,
            ..Params::default()
        };
        assert!(
            Action::Confiscate
                .request(&snapshot, &on(Some(300)))
                .is_err()
        );
        assert!(Action::Unblock.request(&snapshot, &on(None)).is_err());
        assert!(
            Action::Remint
                .request(&snapshot, &Params::default())
                .is_err()
        );
        assert!(Action::Block.request(&snapshot, &on(None)).is_ok());
        snapshot.authority.customers[0].blocked = true;
        assert!(Action::Block.request(&snapshot, &on(None)).is_err());
        assert!(
            Action::Confiscate
                .request(&snapshot, &on(Some(300)))
                .is_ok()
        );
        assert!(
            Action::Confiscate
                .request(&snapshot, &on(Some(501)))
                .is_err()
        );
        snapshot.authority.customers[0].confiscated = 300;
        snapshot.authority.pending_remint = 300;
        assert!(
            Action::Confiscate
                .request(&snapshot, &on(Some(201)))
                .is_err()
        );
        assert_eq!(
            Action::Remint
                .request(&snapshot, &Params::default())
                .unwrap()
                .amount,
            300
        );

        // The holder may try any amount it holds. The faucet's policy decides.
        let pay = |amount| Params {
            actor: Some("holder".into()),
            amount: Some(amount),
            ..Params::default()
        };
        assert!(Action::Pay.request(&snapshot, &pay(201)).is_ok());
        assert!(Action::Pay.request(&snapshot, &pay(501)).is_err());
        assert!(Action::Pay.request(&snapshot, &pay(0)).is_err());

        // the issuer decrypts nothing until it is asked to, and then every block
        assert!(
            Action::StopDecrypting
                .request(&snapshot, &Params::default())
                .is_err()
        );
        assert!(
            Action::Decrypt
                .request(&snapshot, &Params::default())
                .is_ok()
        );
        snapshot.authority.tracking.decrypting = true;
        assert!(
            Action::Decrypt
                .request(&snapshot, &Params::default())
                .is_err()
        );
        assert!(
            Action::StopDecrypting
                .request(&snapshot, &Params::default())
                .is_ok()
        );
    }

    #[tokio::test]
    async fn starting_with_a_saved_run_reports_a_failed_reopen() -> Result<()> {
        let state = tempfile::tempdir()?;
        let saved = state.path().join("run-existing");
        std::fs::create_dir(&saved)?;
        std::fs::write(state.path().join("active-credit-run"), "run-existing")?;
        let result = Service::start(Config {
            rpc: "http://127.0.0.1:invalid-port".into(),
            state: state.path().to_owned(),
            funding_account: state.path().join("distributor.mac"),
            starting: Starting {
                creditor: 0,
                investor: 0,
                borrower: 0,
                holder: 0,
                pool: 0,
            },
        })
        .await;
        let error = result
            .err()
            .context("the service started with an unavailable saved run")?;
        assert!(
            error
                .to_string()
                .contains("reopening the active credit run")
        );
        assert_eq!(checkpoint::active_dir(state.path())?, Some(saved));
        Ok(())
    }

    #[test]
    fn only_a_reset_is_valid_before_the_scenario_is_ready() {
        let provisioning = Snapshot::default();
        assert!(
            Action::AcceptTerms
                .request(&provisioning, &on_loan("borrower"))
                .is_err()
        );
        assert!(
            Action::Reset
                .request(&provisioning, &Params::default())
                .is_ok()
        );
        let mut names: Vec<_> = Action::ALL.iter().map(|action| action.name()).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), Action::ALL.len());
    }
}
