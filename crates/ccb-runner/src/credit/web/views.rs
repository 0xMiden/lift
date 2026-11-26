//! What each role knows, as the service shows it and as it decides which actions are valid.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::{messages::Role, wallet::Unclaimed};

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
    pub borrower: String,
    pub creditor: String,
    pub status: String,
    /// The borrower accepted the terms.
    pub accepted: bool,

    // the originator's
    pub mint_sent: bool,
    /// How the faucet's public storage records the bond.
    pub bond_status: Option<&'static str>,

    // a fund's
    /// The terms name this fund as the creditor.
    pub named_creditor: bool,
    pub issue_note_seen: bool,
    pub funded: bool,
    pub holds_bond: bool,
    pub repayment_seen: bool,
    pub redeemed: bool,
    pub burned: bool,
    pub sale: Option<SaleView>,

    // the borrower's
    pub loan_note_seen: bool,
    pub drawn: bool,
    pub repaid: bool,

    /// The actions this role can take on the loan now.
    pub actions: Vec<&'static str>,
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PartyView {
    pub account: String,
    /// The stablecoin balance in the party's own copy of its account.
    pub balance: Option<u64>,
    pub loans: Vec<LoanView>,
    pub unclaimed: Vec<Unclaimed>,
}

impl PartyView {
    pub fn loan(&self, id: &str) -> Option<&LoanView> {
        self.loans.iter().find(|loan| loan.id == id)
    }
}

/// An account as the stablecoin's issuer sees it in the faucet's public storage and, for a
/// public account, in the account's public state.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CustomerView {
    pub role: Role,
    pub account: String,
    pub public_balance: Option<u64>,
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

/// A private note the issuer saw in a block.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct NoteView {
    pub note: String,
    pub block: u32,
    /// The account that created the note. A note's header is public.
    pub sender: String,
    pub transaction: Option<String>,
    /// `sealed`: seen and not decrypted. `decrypted`. `not-ours`: the issuer's key does not
    /// open it.
    pub state: &'static str,
    pub amount: Option<u64>,
    pub nullifier: Option<String>,
    pub spent_block: Option<u32>,
    pub spent_by: Option<String>,
    pub spent_transaction: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct AuthorityView {
    pub account: String,
    pub faucet: String,
    pub supply: u64,
    pub customers: Vec<CustomerView>,
    /// Confiscated and not yet re-minted.
    pub pending_remint: u64,
    pub minted: Vec<MintedView>,
    pub notes: Vec<NoteView>,
    pub read_from: u32,
    pub read_through: u32,
}

impl AuthorityView {
    pub fn customer(&self, role: Role) -> Option<&CustomerView> {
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

/// How current a role's state is: the block its client last synced to, and why the last sync
/// failed if it did.
#[derive(Clone, Debug, Default, Serialize)]
pub(super) struct SyncView {
    pub block: u32,
    pub error: Option<String>,
}

/// Everything the service shows, read by the background sync and after each action.
#[derive(Clone, Debug, Default)]
pub(super) struct Snapshot {
    pub phase: Phase,
    pub error: Option<String>,
    pub tip: u32,
    pub nft_faucet: String,
    pub parties: BTreeMap<Role, PartyView>,
    pub sync: BTreeMap<Role, SyncView>,
    pub authority: AuthorityView,
}

impl Snapshot {
    pub fn party(&self, role: Role) -> Option<&PartyView> {
        self.parties.get(&role)
    }
}
