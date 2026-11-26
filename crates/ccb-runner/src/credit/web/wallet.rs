//! What every account holder does with its own wallet: pay, and consume notes addressed to it.

use anyhow::{Result, ensure};
use drex_credit::faucets::{ERR_ACCOUNT_IS_BLOCKED, ERR_TRANSFER_EXCEEDS_UNRESTRICTED_BALANCE};
use miden_protocol::{
    account::AccountId,
    asset::{AssetId, FungibleAsset},
    block::BlockNumber,
    note::{Note, NoteType},
};
use serde::Serialize;

use super::{
    super::{Net, balance, consume_request, is_rejection, p2id, sealed_by, send_request},
    messages::{Envelope, Message, Role},
};
use crate::ledger::Actor;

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
}

impl Wallet {
    pub fn new(role: Role, actor: Actor, stablecoin: AccountId) -> Self {
        Self {
            role,
            actor,
            stablecoin,
            inbox: Vec::new(),
        }
    }

    pub fn id(&self) -> AccountId {
        self.actor.id
    }

    /// The stablecoin balance in the owner's own copy of its account.
    pub async fn balance(&self) -> Result<u64> {
        Ok(balance(&self.actor, AssetId::new_fungible(self.stablecoin))
            .await?
            .as_u64())
    }

    pub fn unclaimed(&self) -> Vec<Unclaimed> {
        unclaimed(&self.inbox, self.stablecoin)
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
                    "The {} sent {amount} stablecoins in private note {} in block {block}.",
                    self.role.name(),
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
            "no note is addressed to the {}",
            self.role.name()
        );
        Ok(match claim(net, &mut self.actor, &notes, &label).await? {
            Err(rejected) => rejected,
            Ok(block) => {
                self.inbox.clear();
                Done::Confirmed(format!(
                    "The {} consumed {} note(s) in block {block}.",
                    self.role.name(),
                    notes.len()
                ))
            }
        })
    }
}
