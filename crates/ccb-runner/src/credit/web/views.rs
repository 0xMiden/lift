//! What each role knows, as the service shows it and as it decides which actions are valid.

use std::collections::BTreeMap;

use miden_protocol::asset::AssetAmount;
use serde::{Deserialize, Serialize};

use super::{Action, messages::Role, wallet::Unclaimed};

/// The lending pool's name in the API, where a role's name stands otherwise: as the target of
/// the issuer's controls and as the holder of a bond.
pub(super) const POOL: &str = "pool";
/// The pool as a person reads it. The desks show the same name (`frontends/ui/parties.js`).
pub(super) const POOL_LABEL: &str = "Lending pool";

/// A sale of a bond as one of its two parties sees it.
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SaleView {
    pub price: u64,
    pub seller: String,
    pub buyer: String,
    /// Whether this party sells.
    pub selling: bool,
    /// Whether the party has seen the sale note on-chain.
    pub on_chain: bool,
    /// Whether the buyer filled the sale note, as far as this party has seen.
    pub filled: bool,
}

/// The lending pool as anyone reads it from the chain: a public account without a key, whose
/// terms are in its storage.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PoolView {
    pub account: String,
    /// The stablecoins the pool holds and can lend.
    pub balance: u64,
    /// The pool's terms, as [`drex_credit::pool::PoolTerms`] has them.
    pub term: u32,
    pub fee: u16,
    pub max_loan: u32,
    /// The block at which this was read.
    pub block: u32,
    /// How many seconds a block takes, measured from the last blocks.
    pub block_seconds: Option<u32>,
}

/// A bond's passage through the lending pool, as a fund sees it on one of its loans.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PoolDealView {
    /// `pledging`: this fund sent the bond and the pool has not lent yet. `pledge-refused`:
    /// the pool has not accepted it, and the bond returns to the fund. `pledged`: the pool
    /// holds the bond under a deal. `paying`: this fund sent its payment and the pool has not
    /// released the bond yet. `payment-refused`: the pool has not accepted the payment, which
    /// returns to the fund. `released`: the pool sent the bond to this fund.
    pub state: &'static str,
    /// Whether this fund pledged the bond. Otherwise the other fund did.
    pub mine: bool,
    /// What the pool lent. Only the fund that pledged knows it.
    pub loan: Option<u64>,
    /// What takes the bond out of the pool.
    pub redemption: Option<u64>,
    /// The first block from which anyone who pays the redemption amount takes the bond.
    pub deadline: Option<u32>,
    pub deadline_passed: bool,
    /// A freeze outlasted the pool's deadline, so the desks moved it. See `fund::Hold`.
    pub deadline_extended: bool,
    /// Roughly how long until the deadline, from the block interval.
    pub seconds_left: Option<u64>,
    /// Whether the fund still has to receive the loan the pool paid out.
    pub loan_to_claim: bool,
    /// Why the pool has not accepted: a code, the reason in words, and what the network
    /// reported.
    pub reason_code: Option<&'static str>,
    pub reason: Option<String>,
    pub detail: Option<String>,
    /// The block from which what the pool has not accepted returns to the fund, and roughly
    /// how long until then.
    pub returns_at: Option<u32>,
    pub returns_in_seconds: Option<u64>,
    /// What the fund receives next from the pool or takes back, if it can now: `loan`,
    /// `bond`, `pledge` or `payment`.
    pub next: Option<&'static str>,
}

/// Where a bond is, as the originator reads it from the chain.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct BondView {
    /// `not-issued`; `awaiting-claim`: original or replacement awaiting its fund; `held`: in an
    /// account's vault, which is the lending pool's if `pool` is set; `in-transit`: in a payment
    /// note, private between wallets and public from the pool; `offered`: in a private swap
    /// note that whoever holds its details can take; `to-pool`: in the public note that
    /// pledges it to the lending pool; `returning`: in the public BURN note; `burned`.
    pub state: &'static str,
    /// The holder, or the account that created the note the bond is in, or that returned it.
    pub account: Option<String>,
    pub role: Option<Role>,
    /// Whether `account` is the lending pool, which is no role.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub pool: bool,
    /// The account a payment note names, if the originator knows such an account.
    pub to_account: Option<String>,
    pub to_role: Option<Role>,
    /// The block of the last change.
    pub block: Option<u32>,
}

/// Confirmed decisions in the SCD's own log. The payment issuer, funds and borrower
/// receive neither this history nor the identity of the replacement holder.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct BondOrder {
    pub action: String,
    pub block: u32,
    pub token: String,
    pub replacement: Option<String>,
    pub target: Option<Role>,
}

/// A loan as one role knows it. A role fills only the fields it has learnt, from messages, its
/// own transactions and the chain.
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct LoanView {
    pub id: String,
    pub principal: u64,
    pub interest_percent: u8,
    pub interest: u64,
    pub repayment: u64,
    /// The borrower's account. A fund is not told it, so its view has none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub borrower: Option<String>,
    pub creditor: String,
    pub status: String,
    /// A code for the state `status` describes, for a program to read. Each role has its own
    /// set, chosen where it chooses the status. It is finer than `stage`.
    pub status_code: &'static str,
    /// Whether the borrower accepted the terms, for the two parties that know: the originator
    /// and the borrower. A fund learns of a loan only once it is accepted.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accepted: Option<bool>,
    /// `open` while the role still has something to do or to wait for on the loan, `issued`
    /// at the originator once the bond is with a fund, `closed` once it is repaid or sold on.
    pub stage: &'static str,

    // the originator's
    pub mint_sent: bool,
    pub offered: bool,
    pub escrowed: bool,
    pub cancelled: bool,
    pub reclaimed: bool,
    pub bond_claimable: bool,
    /// How the faucet's public storage records the bond.
    pub bond_status: Option<&'static str>,
    /// Where the bond is, by the ledger the originator keeps from the blocks with its key.
    pub bond: Option<BondView>,
    /// Current restrictions read independently by each party from the SCD faucet.
    pub bond_frozen: bool,
    pub bond_generation: usize,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub bond_orders: Vec<BondOrder>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seize_after: Option<u32>,

    // a fund's
    /// The terms name this fund as the creditor.
    pub named_creditor: bool,
    pub issue_note_seen: bool,
    pub funded: bool,
    pub holds_bond: bool,
    #[serde(skip)]
    pub collection_reserved: bool,
    pub repayment_seen: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repayment_sender: Option<String>,
    pub redeemed: bool,
    pub burned: bool,
    pub sale: Option<SaleView>,
    /// The bond's passage through the lending pool, if it is on one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pool: Option<PoolDealView>,

    // the borrower's
    pub loan_note_seen: bool,
    pub drawn: bool,
    pub repayment_pending: bool,
    /// Present only if an outstanding payment requests a superseded token.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reclaim_at: Option<u32>,
    pub repaid: bool,

    /// The actions this role can take on the loan now.
    pub actions: Vec<&'static str>,
}

impl LoanView {
    /// Reused after refreshing the tracker immediately before SCD signs.
    pub fn check_control(
        &self,
        action: Action,
        target: Option<Role>,
        tip: u32,
    ) -> Result<(), &'static str> {
        if self.bond_status != Some("issued")
            || self
                .bond
                .as_ref()
                .is_none_or(|b| matches!(b.state, "returning" | "burned" | "not-issued"))
        {
            return Err("Only an issued, unsettled CCB can be restricted.");
        }
        if action == Action::FreezeBond {
            if self.bond_frozen {
                return Err("This CCB is already frozen.");
            }
        } else if !self.bond_frozen {
            return Err("Freeze this CCB first.");
        }
        if action == Action::SeizeBond {
            if target.is_none() || target != self.seizure_target() {
                return Err(
                    "Seizure requires a fund-held or listed CCB and the other fund as recipient.",
                );
            }
            if self.seize_after.is_none_or(|at| tip < at) {
                return Err("Wait for transfers proved before the freeze to expire.");
            }
        }
        Ok(())
    }

    pub fn seizure_target(&self) -> Option<Role> {
        let bond = self.bond.as_ref()?;
        if bond.pool || !matches!(bond.state, "held" | "offered") {
            return None;
        }
        match bond.role? {
            Role::Creditor => Some(Role::Investor),
            Role::Investor => Some(Role::Creditor),
            _ => None,
        }
    }

    pub fn ready_to_issue(&self) -> bool {
        self.accepted == Some(true)
            && self.escrowed
            && !self.cancelled
            && !self.reclaimed
            && self.bond_status == Some("not issued")
    }
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PartyView {
    pub account: String,
    /// The stablecoin balance in the party's own copy of its account.
    pub balance: Option<u64>,
    /// The frozen and confiscated amounts read from the stablecoin faucet.
    #[serde(skip)]
    pub restrictions: Option<(AssetAmount, AssetAmount)>,
    pub loans: Vec<LoanView>,
    /// The lending pool, for a role that deals with it: a fund.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pool: Option<PoolView>,
    pub unclaimed: Vec<Unclaimed>,
    /// Whether the account's wallet claims the notes addressed to it by itself. `None` for a
    /// role without such a wallet.
    pub auto_claim: Option<bool>,
}

impl PartyView {
    /// What the party can spend: what it holds, less what the issuer froze or confiscated.
    /// `None` without the faucet's record of those.
    pub fn available(&self) -> Option<u64> {
        let (frozen, confiscated) = self.restrictions?;
        Some(
            self.balance?
                .saturating_sub(frozen.as_u64())
                .saturating_sub(confiscated.as_u64()),
        )
    }

    pub fn loan(&self, id: &str) -> Option<&LoanView> {
        self.loans.iter().find(|loan| loan.id == id)
    }
}

/// An account as the stablecoin's issuer sees it: in the faucet's public storage, in the
/// account's public state if it has one, and in the ledger the issuer keeps from the blocks
/// once it decrypts them.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CustomerView {
    /// `None` for the lending pool, an account holder that is no role.
    pub role: Option<Role>,
    pub account: String,
    pub public_balance: Option<u64>,
    pub blocked: bool,
    pub frozen: u64,
    pub confiscated: u64,
    /// What the account holds by the issuer's ledger. `None` while the issuer does not decrypt.
    pub balance: Option<i64>,
    /// What is on its way to the account in notes it has not consumed.
    pub in_transit: Option<u64>,
}

/// An account in the issuer's ledger that is no desk of the demo.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct OtherAccountView {
    pub account: String,
    pub balance: i64,
    pub in_transit: u64,
    pub blocked: bool,
    pub frozen: u64,
    pub confiscated: u64,
}

/// A mint the issuer ordered.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub(super) struct MintedView {
    pub account: String,
    pub amount: u64,
    pub note: String,
    pub block: u32,
}

/// One note that moved the token, as its authority read it from the chain.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct MovementView {
    pub note: String,
    /// `payment`, `swap`, `burn` or `other`: what the note's script does.
    pub kind: &'static str,
    pub amount: u64,
    /// Whether the faucet created the note, which is a mint.
    pub minted: bool,
    pub from: String,
    /// The account a payment names, if the authority knows such an account.
    pub to: Option<String>,
    pub private: bool,
    pub block: u32,
    pub consumed_block: Option<u32>,
    pub consumed_by: Option<String>,
    /// Whether the faucet consumed the note, which is a burn.
    pub burned: bool,
}

/// How far the issuer has read the chain, and whether it decrypts what it reads.
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct TrackingView {
    pub decrypting: bool,
    pub read_from: u32,
    pub read_through: u32,
    /// Whether the ledger includes every block up to the chain tip.
    pub caught_up: bool,
    /// Private notes in the blocks read. Anyone sees that many.
    pub private_notes: u64,
    /// Of those, the ones the issuer's key opened and the ones it does not open.
    pub opened: u64,
    pub not_ours: u64,
}

/// The issuer's ledger added up, next to the supply in the faucet's public storage.
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct TotalsView {
    pub held: i64,
    pub in_transit: u64,
    /// In transit in notes that name no account the issuer knows.
    pub in_transit_unnamed: u64,
    pub confiscated: u64,
    pub minted: u64,
    pub burned: u64,
    /// Whether held plus in transit, less confiscated, is the supply.
    pub matches_supply: bool,
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct AuthorityView {
    pub account: String,
    pub faucet: String,
    pub supply: u64,
    pub customers: Vec<CustomerView>,
    pub others: Vec<OtherAccountView>,
    /// Confiscated and not yet re-minted.
    pub pending_remint: u64,
    pub minted: Vec<MintedView>,
    pub tracking: TrackingView,
    /// `None` while the issuer does not decrypt.
    pub totals: Option<TotalsView>,
    /// The most recent notes that moved the stablecoin, newest first.
    pub movements: Vec<MovementView>,
}

impl AuthorityView {
    pub fn customer(&self, role: Option<Role>) -> Option<&CustomerView> {
        self.customers.iter().find(|customer| customer.role == role)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Phase {
    #[default]
    Provisioning,
    Ready,
    Failed,
}

/// The last observed block, if any, and why the latest refresh failed if it did.
#[derive(Clone, Debug, Default, Serialize)]
pub(super) struct SyncView {
    pub block: u32,
    pub observed: bool,
    pub error: Option<String>,
    /// The tip the scanner was trying to cover in its last successful refresh.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<u32>,
}

impl SyncView {
    pub fn at_block(block: u32) -> Self {
        Self {
            block,
            observed: true,
            ..Self::default()
        }
    }

    pub fn scanned(first: u32, next: u32, target: u32) -> Self {
        let observed = next > first;
        Self {
            block: if observed { next - 1 } else { 0 },
            observed,
            target: Some(target),
            ..Self::default()
        }
    }

    pub fn observe(&mut self, block: u32) {
        *self = Self::at_block(block);
    }
}

/// Everything the service shows, read by the background sync and after each action.
#[derive(Clone, Debug, Default)]
pub(super) struct Snapshot {
    pub phase: Phase,
    pub error: Option<String>,
    pub network_sync: SyncView,
    pub nft_faucet: String,
    pub parties: BTreeMap<Role, PartyView>,
    pub sync: BTreeMap<Role, SyncView>,
    pub authority: AuthorityView,
}

impl Snapshot {
    pub fn party(&self, role: Role) -> Option<&PartyView> {
        self.parties.get(&role)
    }

    pub fn refresh_role(&mut self, role: Role, read: anyhow::Result<SyncView>) {
        let sync = self.sync.entry(role).or_default();
        match read {
            Ok(read) => *sync = read,
            Err(error) => sync.error = Some(format!("{error:#}")),
        }
    }
}
