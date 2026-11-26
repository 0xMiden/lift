//! What the BRL issuer reads from the chain with its decryption key.
//!
//! A block shows who created each note and which account spent each nullifier. For a private
//! note it shows nothing about the contents. The BRL faucet makes every private BRL note carry
//! its details encrypted to the issuer, so the issuer alone learns the amount and can compute
//! the nullifier that spending the note will reveal. Following both gives a balance per account.
//!
//! The tracker debits the sender when a note appears and credits the account whose transaction
//! spends it. A note the faucet itself creates is an issuance, so the faucet's own net flow is
//! minus the amount in circulation.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Result, ensure};
use miden_protocol::account::AccountId;
use miden_protocol::block::ProvenBlock;
use miden_protocol::crypto::ecdh::ecgfp5::SecretKey;
use miden_protocol::note::{NoteAssets, NoteHeader, NoteId, Nullifier};
use miden_protocol::transaction::{OutputNote, TransactionId};
use miden_protocol::utils::serde::{
    ByteReader, ByteWriter, Deserializable, DeserializationError, Serializable,
};
use miden_standards::note::EncryptedAssetsAttachment;

/// A BRL note the issuer has read and not yet seen spent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenNote {
    pub id: NoteId,
    pub sender: AccountId,
    pub amount: u64,
    pub block: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    /// The account created a note and its balance fell.
    Sent,
    /// The account spent a note and its balance rose.
    Received,
}

/// One change to an account's balance, in chain order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Movement {
    pub block: u32,
    pub note: NoteId,
    pub account: AccountId,
    pub direction: Direction,
    pub amount: u64,
    /// The spending transaction. A block records a new note without naming its transaction.
    pub transaction: Option<TransactionId>,
}

/// A note marked as encrypted to a token issuer that never reached a block. The node drops a
/// note that is created and spent within one batch or block, together with its attachment, so
/// its amount cannot be read from the chain.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnreadNote {
    pub block: u32,
    pub note: NoteId,
    pub sender: AccountId,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Flow {
    received: u128,
    sent: u128,
}

/// The issuer's view of every BRL note from the faucet's first block onward.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tracker {
    faucet: AccountId,
    next_block: u32,
    flows: BTreeMap<AccountId, Flow>,
    open: BTreeMap<Nullifier, OpenNote>,
    movements: Vec<Movement>,
    unread: Vec<UnreadNote>,
}

impl Tracker {
    /// Start before `first_block`, which must be at or before the faucet's first transaction.
    pub fn new(faucet: AccountId, first_block: u32) -> Self {
        Self {
            faucet,
            next_block: first_block,
            flows: BTreeMap::new(),
            open: BTreeMap::new(),
            movements: Vec::new(),
            unread: Vec::new(),
        }
    }

    pub fn faucet(&self) -> AccountId {
        self.faucet
    }

    /// The first block the tracker has not read.
    pub fn next_block(&self) -> u32 {
        self.next_block
    }

    /// What an account received minus what it sent. Negative only for the faucet.
    pub fn net_flow(&self, account: AccountId) -> i128 {
        let flow = self.flows.get(&account).copied().unwrap_or_default();
        flow.received as i128 - flow.sent as i128
    }

    /// Balances of every account other than the faucet that has held BRL.
    pub fn balances(&self) -> impl Iterator<Item = (AccountId, i128)> + '_ {
        self.flows
            .keys()
            .filter(|account| **account != self.faucet)
            .map(|account| (*account, self.net_flow(*account)))
    }

    /// BRL in notes that no account has spent yet.
    pub fn open_notes(&self) -> impl Iterator<Item = &OpenNote> {
        self.open.values()
    }

    pub fn open_amount(&self) -> u128 {
        self.open.values().map(|note| u128::from(note.amount)).sum()
    }

    pub fn movements(&self) -> &[Movement] {
        &self.movements
    }

    pub fn unread(&self) -> &[UnreadNote] {
        &self.unread
    }

    /// BRL outside the faucet: every holder's balance plus the notes still open. The faucet's
    /// public supply minus the BRL in its own vault must equal this amount.
    pub fn circulating(&self) -> i128 {
        self.balances().map(|(_, balance)| balance).sum::<i128>() + self.open_amount() as i128
    }

    /// Read the next block. `key` decrypts the private notes that hold this faucet's token.
    pub fn apply(&mut self, key: &SecretKey, block: &ProvenBlock) -> Result<()> {
        let height = block.header().block_num().as_u32();
        ensure!(
            height == self.next_block,
            "expected block {} and got block {height}",
            self.next_block
        );
        let body = block.body();
        let mut recorded = BTreeSet::new();
        for (_, note) in body.output_notes() {
            recorded.insert(note.id());
            let (header, assets) = match note {
                OutputNote::Public(note) => (note.header(), Some(note.assets().clone())),
                OutputNote::Private(note) => (
                    note.header(),
                    EncryptedAssetsAttachment::decrypt_and_verify_note(
                        note.header(),
                        note.attachments(),
                        key,
                    )
                    .map(|details| details.assets().clone()),
                ),
            };
            let Some(amount) = assets.and_then(|assets| self.amount(&assets)) else {
                continue;
            };
            let nullifier = match note {
                OutputNote::Public(note) => note.as_note().nullifier(),
                OutputNote::Private(note) => EncryptedAssetsAttachment::decrypt_and_verify_note(
                    note.header(),
                    note.attachments(),
                    key,
                )
                .expect("the note decrypted above")
                .nullifier(header.metadata()),
            };
            self.created(height, header, nullifier, amount);
        }

        let spent: BTreeSet<_> = body.created_nullifiers().iter().copied().collect();
        for tx in body
            .transactions()
            .iter()
            .flat_map(|batch| batch.as_slice())
        {
            for input in tx.input_notes().iter() {
                let nullifier = input.nullifier();
                if !spent.contains(&nullifier) {
                    continue;
                }
                if let Some(note) = self.open.remove(&nullifier) {
                    self.flows.entry(tx.account_id()).or_default().received +=
                        u128::from(note.amount);
                    self.movements.push(Movement {
                        block: height,
                        note: note.id,
                        account: tx.account_id(),
                        direction: Direction::Received,
                        amount: note.amount,
                        transaction: Some(tx.id()),
                    });
                }
            }
            for header in tx.output_notes() {
                let marked =
                    header.metadata().is_private()
                        && header.metadata().attachment_headers().iter().any(|a| {
                            a.scheme() == Some(EncryptedAssetsAttachment::ATTACHMENT_SCHEME)
                        });
                if marked && !recorded.contains(&header.id()) {
                    self.unread.push(UnreadNote {
                        block: height,
                        note: header.id(),
                        sender: header.metadata().sender(),
                    });
                }
            }
        }
        self.next_block = height + 1;
        Ok(())
    }

    /// The amount of this faucet's token among a note's assets. A note of another token can be
    /// encrypted to the same key and is none of this issuer's business.
    fn amount(&self, assets: &NoteAssets) -> Option<u64> {
        let amount: u64 = assets
            .iter()
            .filter_map(|asset| asset.as_fungible())
            .filter(|asset| asset.faucet_id() == self.faucet)
            .map(|asset| asset.amount().as_u64())
            .sum();
        (amount > 0).then_some(amount)
    }

    fn created(&mut self, block: u32, header: &NoteHeader, nullifier: Nullifier, amount: u64) {
        let sender = header.metadata().sender();
        self.flows.entry(sender).or_default().sent += u128::from(amount);
        self.movements.push(Movement {
            block,
            note: header.id(),
            account: sender,
            direction: Direction::Sent,
            amount,
            transaction: None,
        });
        self.open.insert(
            nullifier,
            OpenNote {
                id: header.id(),
                sender,
                amount,
                block,
            },
        );
    }
}

impl Serializable for Tracker {
    fn write_into<W: ByteWriter>(&self, target: &mut W) {
        (self.faucet, self.next_block).write_into(target);
        target.write_usize(self.flows.len());
        for (account, flow) in &self.flows {
            account.write_into(target);
            target.write_u128(flow.received);
            target.write_u128(flow.sent);
        }
        target.write_usize(self.open.len());
        for (nullifier, note) in &self.open {
            (*nullifier, note.id, note.sender, note.amount, note.block).write_into(target);
        }
        target.write_usize(self.movements.len());
        for movement in &self.movements {
            (
                movement.block,
                movement.note,
                movement.account,
                u8::from(movement.direction == Direction::Received),
                movement.amount,
                movement.transaction,
            )
                .write_into(target);
        }
        target.write_usize(self.unread.len());
        for note in &self.unread {
            (note.block, note.note, note.sender).write_into(target);
        }
    }
}

impl Deserializable for Tracker {
    fn read_from<R: ByteReader>(source: &mut R) -> Result<Self, DeserializationError> {
        let (faucet, next_block) = source.read()?;
        let mut tracker = Self::new(faucet, next_block);
        for _ in 0..source.read_usize()? {
            let account = source.read()?;
            let flow = Flow {
                received: source.read_u128()?,
                sent: source.read_u128()?,
            };
            tracker.flows.insert(account, flow);
        }
        for _ in 0..source.read_usize()? {
            let (nullifier, id, sender, amount, block) = source.read()?;
            tracker.open.insert(
                nullifier,
                OpenNote {
                    id,
                    sender,
                    amount,
                    block,
                },
            );
        }
        for _ in 0..source.read_usize()? {
            let (block, note, account, received, amount, transaction): (
                u32,
                NoteId,
                AccountId,
                u8,
                u64,
                Option<TransactionId>,
            ) = source.read()?;
            tracker.movements.push(Movement {
                block,
                note,
                account,
                direction: if received == 1 {
                    Direction::Received
                } else {
                    Direction::Sent
                },
                amount,
                transaction,
            });
        }
        for _ in 0..source.read_usize()? {
            let (block, note, sender) = source.read()?;
            tracker.unread.push(UnreadNote {
                block,
                note,
                sender,
            });
        }
        Ok(tracker)
    }
}
