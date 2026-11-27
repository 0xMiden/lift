//! What every account holder does with its own wallet: pay, and consume notes addressed to it.
//!
//! By default a wallet consumes the notes addressed to its account by itself, as soon as it
//! holds their details and they are on-chain: a mint, a payment, the price of a bond it sold.
//! Consuming such a note is no decision. Its holder can turn that off and claim by hand.

use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use drex_credit::faucets::{
    ERR_ACCOUNT_IS_BLOCKED, ERR_TRANSFER_EXCEEDS_UNRESTRICTED_BALANCE, restricted_amounts,
};
use miden_client::transaction::TransactionRequest;
use miden_protocol::{
    account::{Account, AccountId},
    asset::{AssetId, FungibleAsset},
    block::BlockNumber,
    note::{Note, NoteType},
};
use serde::Serialize;

use super::{
    super::{Net, Receipt, balance, consume_request, is_rejection, p2id, sealed_by, send_request},
    codec::{from_hex, to_hex},
    messages::{Envelope, Message, Role},
    views::{LoanView, PartyView},
};
use crate::ledger::Actor;

/// How long a wallet that claims by itself waits after a claim that did not go through, for
/// example because the account is blocked, before it tries again.
const AUTO_CLAIM_RETRY: Duration = Duration::from_secs(90);

/// How an action ended, other than by failing.
pub(super) enum Done {
    Confirmed(String),
    /// The chain's rules rejected the transaction. Nothing was submitted.
    Rejected(String),
}

/// A stablecoin note addressed to a party that has not consumed it yet.
#[derive(Clone, Debug, Serialize)]
pub(super) struct Unclaimed {
    pub note: String,
    pub amount: u64,
}

/// The amount of the stablecoin a note holds.
pub(super) fn stablecoin_amount(note: &Note, faucet: AccountId) -> u64 {
    note.assets()
        .iter()
        .filter(|asset| asset.faucet_id() == faucet)
        .filter_map(|asset| asset.as_fungible())
        .map(|asset| asset.amount().as_u64())
        .sum()
}

pub(super) fn unclaimed(notes: &[Note], faucet: AccountId) -> Vec<Unclaimed> {
    notes
        .iter()
        .map(|note| Unclaimed {
            note: note.id().to_hex(),
            amount: stablecoin_amount(note, faucet),
        })
        // a wallet's fee funding is not a stablecoin note
        .filter(|note| note.amount > 0)
        .collect()
}

/// Record a transaction the chain's rules rejected and say why.
pub(super) fn rejection(net: &Net, label: &str, account: AccountId, error: &anyhow::Error) -> Done {
    let known = [
        ERR_ACCOUNT_IS_BLOCKED,
        ERR_TRANSFER_EXCEEDS_UNRESTRICTED_BALANCE,
    ]
    .into_iter()
    .find(|reason| is_rejection(error, reason));
    let reason = match known {
        Some(reason) => reason.to_owned(),
        None => format!("{error:#}").chars().take(400).collect(),
    };
    net.record(label, "rejected", account, None, None, Some(reason.clone()));
    Done::Rejected(format!(
        "The transaction did not execute and nothing was submitted: {reason}."
    ))
}

/// Send `amount` of the stablecoin to `target` in a private P2ID note. Returns the note as the
/// transaction sealed it, for the sender to hand to the recipient.
pub(super) async fn pay(
    net: &mut Net,
    actor: &mut Actor,
    stablecoin: AccountId,
    target: AccountId,
    amount: u64,
    label: &str,
) -> Result<Result<(Note, BlockNumber), Done>> {
    let asset = FungibleAsset::new(stablecoin, amount)?;
    let note = p2id(actor.id, target, asset, NoteType::Private)?;
    let request = send_request(std::slice::from_ref(&note), actor.id, &[])?;
    let attempted = net.attempt(label, actor, request).await?;
    Ok(match attempted {
        Err(error) => Err(rejection(net, label, actor.id, &error)),
        Ok(receipt) => Ok((sealed_by(&note, &receipt.result)?, receipt.block)),
    })
}

/// Execute, prove and submit a transaction of `actor`. A transaction the chain's rules do not
/// let execute, such as one that moves frozen stablecoins or one of a blocked account, is
/// recorded and comes back as a rejection: nothing was submitted.
pub(super) async fn submit(
    net: &mut Net,
    actor: &mut Actor,
    label: &str,
    request: TransactionRequest,
) -> Result<Result<Receipt, Done>> {
    let attempted = net.attempt(label, actor, request).await?;
    Ok(attempted.map_err(|error| rejection(net, label, actor.id, &error)))
}

/// Consume notes whose details the wallet holds.
pub(super) async fn claim(
    net: &mut Net,
    actor: &mut Actor,
    notes: &[Note],
    label: &str,
) -> Result<Result<BlockNumber, Done>> {
    let mut inputs = Vec::new();
    for note in notes {
        inputs.push(net.input(actor, note).await?);
    }
    let request = consume_request(inputs, notes, actor.id, &[], vec![])?;
    let attempted = net.attempt(label, actor, request).await?;
    Ok(match attempted {
        Err(error) => Err(rejection(net, label, actor.id, &error)),
        Ok(receipt) => Ok(receipt.block),
    })
}

/// One account holder's wallet: its own store and keys, and the notes it was told about and
/// has not consumed yet.
pub(super) struct Wallet {
    pub role: Role,
    pub actor: Actor,
    pub stablecoin: AccountId,
    pub inbox: Vec<Note>,
    /// Whether the wallet consumes the notes addressed to it without being asked.
    pub auto_claim: bool,
    /// When the wallet may next try by itself, after a try that did not go through.
    auto_retry: Option<Instant>,
}

impl Wallet {
    pub fn new(role: Role, actor: Actor, stablecoin: AccountId) -> Self {
        Self {
            role,
            actor,
            stablecoin,
            inbox: Vec::new(),
            auto_claim: true,
            auto_retry: None,
        }
    }

    pub fn id(&self) -> AccountId {
        self.actor.id
    }

    /// The wallet's own holdings with the restrictions read from the public faucet, and
    /// whether it claims by itself. Without the faucet's state, when the node could not be
    /// asked for it, the wallet still shows what it holds: its restrictions are then unknown.
    pub async fn view(&self, faucet: Option<&Account>, loans: Vec<LoanView>) -> Result<PartyView> {
        let balance = balance(&self.actor, AssetId::new_fungible(self.stablecoin))
            .await?
            .as_u64();
        Ok(PartyView {
            account: self.id().to_hex(),
            balance: Some(balance),
            restrictions: faucet.and_then(|faucet| restricted_amounts(faucet, self.id()).ok()),
            loans,
            unclaimed: unclaimed(&self.inbox, self.stablecoin),
            auto_claim: Some(self.auto_claim),
        })
    }

    /// The notes the wallet was told about and has not consumed, and whether it claims by
    /// itself, to keep across a restart.
    pub fn save(&self) -> Result<serde_json::Value> {
        Ok(serde_json::json!({
            "inbox": self.inbox.iter().map(to_hex).collect::<Vec<_>>(),
            "autoClaim": self.auto_claim,
        }))
    }

    pub fn restore(&mut self, mut saved: serde_json::Value) -> Result<()> {
        let automatic = saved.get("autoClaim").and_then(serde_json::Value::as_bool);
        let auto_claim = automatic.unwrap_or(true);
        let inbox = saved
            .get_mut("inbox")
            .context("the saved wallet has no inbox")?;
        self.inbox = serde_json::from_value::<Vec<String>>(inbox.take())?
            .iter()
            .map(|note| from_hex(note))
            .collect::<Result<_>>()?;
        self.auto_claim = auto_claim;
        Ok(())
    }

    /// Whether the wallet should now consume by itself what is addressed to it.
    pub fn claims_now(&self) -> bool {
        self.auto_claim && self.auto_retry.is_none_or(|at| Instant::now() >= at)
    }

    /// Record how a step the wallet took by itself ended, so that one that did not go through
    /// is not tried again every few seconds.
    pub fn claimed_by_itself(&mut self, confirmed: bool) {
        self.auto_retry = (!confirmed).then(|| Instant::now() + AUTO_CLAIM_RETRY);
    }

    /// Turn claiming without being asked on or off.
    pub fn set_auto_claim(&mut self, enabled: bool) -> Done {
        self.auto_claim = enabled;
        self.auto_retry = None;
        Done::Confirmed(match enabled {
            true => format!(
                "{} now claims the notes addressed to its account by itself.",
                self.role.label()
            ),
            false => format!(
                "{} now claims the notes addressed to its account only when asked.",
                self.role.label()
            ),
        })
    }

    /// Take a note the wallet was told about, once.
    pub fn accept(&mut self, note: Note) {
        if self.inbox.iter().all(|known| known.id() != note.id()) {
            self.inbox.push(note);
        }
    }

    /// Forget the notes whose nullifiers are on-chain: the wallet consumed them, possibly
    /// just before a restart.
    pub async fn prune(&mut self, net: &Net) -> Result<()> {
        let mut unspent = Vec::new();
        for note in std::mem::take(&mut self.inbox) {
            if net.spent_at(note.nullifier(), 0.into()).await?.is_none() {
                unspent.push(note);
            }
        }
        self.inbox = unspent;
        Ok(())
    }

    /// Pay `amount` to `target` in a private note, and tell the recipient its details if the
    /// recipient is a role of the demo.
    pub async fn pay(
        &mut self,
        net: &mut Net,
        to: Option<Role>,
        target: AccountId,
        amount: u64,
    ) -> Result<(Done, Vec<Envelope>)> {
        let label = format!("{}-sends-payment", self.role.name());
        let paid = pay(
            net,
            &mut self.actor,
            self.stablecoin,
            target,
            amount,
            &label,
        )
        .await?;
        Ok(match paid {
            Err(rejected) => (rejected, vec![]),
            Ok((note, block)) => {
                let done = Done::Confirmed(format!(
                    "{} sent {amount} stablecoins in private note {} in block {block}.",
                    self.role.label(),
                    note.id()
                ));
                let outbox = to
                    .map(|to| Envelope {
                        from: self.role,
                        to,
                        message: Message::Payment { note },
                    })
                    .into_iter()
                    .collect();
                (done, outbox)
            }
        })
    }

    /// Consume every note the wallet was told about.
    pub async fn claim(&mut self, net: &mut Net) -> Result<Done> {
        let label = format!("{}-claims-notes", self.role.name());
        let notes = self.inbox.clone();
        ensure!(
            !notes.is_empty(),
            "no note is addressed to {}",
            self.role.label()
        );
        Ok(match claim(net, &mut self.actor, &notes, &label).await? {
            Err(rejected) => rejected,
            Ok(block) => {
                self.inbox.clear();
                Done::Confirmed(format!(
                    "{} consumed {} note(s) in block {block}.",
                    self.role.label(),
                    notes.len()
                ))
            }
        })
    }
}
