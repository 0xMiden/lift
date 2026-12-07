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
use miden_protocol::block::{BlockBody, BlockNumber};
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
    pub fn apply(&mut self, key: &SecretKey, block: BlockNumber, body: &BlockBody) -> Result<()> {
        let height = block.as_u32();
        ensure!(
            height == self.next_block,
            "expected block {} and got block {height}",
            self.next_block
        );
        let mut recorded = BTreeSet::new();
        for (_, note) in body.output_notes() {
            recorded.insert(note.id());
            // A public note shows its assets. A private one shows them only to the issuer.
            let (assets, nullifier) = match note {
                OutputNote::Public(note) => (note.assets().clone(), note.as_note().nullifier()),
                OutputNote::Private(note) => {
                    let Some(details) = EncryptedAssetsAttachment::decrypt_and_verify_note(
                        note.header(),
                        note.attachments(),
                        key,
                    ) else {
                        continue;
                    };
                    let nullifier = details.nullifier(note.metadata());
                    (details.assets().clone(), nullifier)
                }
            };
            if let Some(amount) = self.amount(&assets) {
                self.created(height, note.header(), nullifier, amount);
            }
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
            (
                nullifier.as_word(),
                note.id.as_word(),
                note.sender,
                note.amount,
                note.block,
            )
                .write_into(target);
        }
        target.write_usize(self.movements.len());
        for movement in &self.movements {
            (
                movement.block,
                movement.note.as_word(),
                movement.account,
                u8::from(movement.direction == Direction::Received),
                movement.amount,
                movement.transaction.map(|id| id.as_word()),
            )
                .write_into(target);
        }
        target.write_usize(self.unread.len());
        for note in &self.unread {
            (note.block, note.note.as_word(), note.sender).write_into(target);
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
                Nullifier::from_raw(nullifier),
                OpenNote {
                    id: NoteId::from_raw(id),
                    sender,
                    amount,
                    block,
                },
            );
        }
        for _ in 0..source.read_usize()? {
            let (block, note, account, received, amount, transaction): (
                u32,
                miden_protocol::Word,
                AccountId,
                u8,
                u64,
                Option<miden_protocol::Word>,
            ) = source.read()?;
            tracker.movements.push(Movement {
                block,
                note: NoteId::from_raw(note),
                account,
                direction: if received == 1 {
                    Direction::Received
                } else {
                    Direction::Sent
                },
                amount,
                transaction: transaction.map(TransactionId::from_raw),
            });
        }
        for _ in 0..source.read_usize()? {
            let (block, note, sender) = source.read()?;
            tracker.unread.push(UnreadNote {
                block,
                note: NoteId::from_raw(note),
                sender,
            });
        }
        Ok(tracker)
    }
}

#[cfg(test)]
mod tests {
    use miden_protocol::Word;
    use miden_protocol::asset::{Asset, FungibleAsset};
    use miden_protocol::block::code_tree::CodePatchCommitment;
    use miden_protocol::crypto::ies::ecgfp5_eidos;
    use miden_protocol::note::{
        Note, NoteAttachment, NoteAttachmentContent, NoteAttachments, NoteType, PartialNoteMetadata,
    };
    use miden_protocol::testing::account_id::{
        ACCOUNT_ID_PUBLIC_FUNGIBLE_FAUCET_1, ACCOUNT_ID_PUBLIC_FUNGIBLE_FAUCET_WITH_CALLBACKS,
    };
    use miden_protocol::transaction::{
        InputNoteCommitment, InputNotes, OrderedTransactionHeaders, PrivateOutputNote,
        PublicOutputNote, PublicTransactionLogs, TransactionHeader,
    };
    use miden_protocol::utils::FeltSliceExt;
    use miden_standards::note::P2idNoteStorage;

    use super::*;

    fn brl() -> AccountId {
        ACCOUNT_ID_PUBLIC_FUNGIBLE_FAUCET_WITH_CALLBACKS
            .try_into()
            .unwrap()
    }

    fn other_token() -> AccountId {
        ACCOUNT_ID_PUBLIC_FUNGIBLE_FAUCET_1.try_into().unwrap()
    }

    fn key(byte: u8) -> SecretKey {
        SecretKey::from_bytes(&[byte; 40]).unwrap()
    }

    fn holder(seed: u8) -> AccountId {
        AccountId::mock_private(seed)
    }

    /// The attachment the BRL faucet's policy adds: the note's details sealed to `key`.
    fn encrypted(note: &Note, key: &SecretKey) -> NoteAttachments {
        let details = EncryptedAssetsAttachment::new(
            note.serial_num(),
            note.script().root(),
            note.storage().commitment(),
            note.assets().clone(),
        );
        let envelope = ecgfp5_eidos::seal_with_rng(
            &key.public_key(),
            &details.to_elements(),
            &EncryptedAssetsAttachment::IES_CONTEXT,
            &mut rand::rng(),
        )
        .unwrap();
        let words = envelope.to_elements().to_words().unwrap();
        NoteAttachments::new(vec![NoteAttachment::new(
            EncryptedAssetsAttachment::ATTACHMENT_SCHEME,
            NoteAttachmentContent::new(words).unwrap(),
        )])
        .unwrap()
    }

    /// A pay-to-account note of `amount` of `token`, sealed to `key` when it is private.
    fn note(
        sender: AccountId,
        target: AccountId,
        token: AccountId,
        amount: u64,
        kind: NoteType,
        key: Option<&SecretKey>,
    ) -> Note {
        let asset: Asset = FungibleAsset::new(token, amount).unwrap().into();
        let plain = Note::new(
            NoteAssets::new(vec![asset]).unwrap(),
            PartialNoteMetadata::new(sender, kind),
            P2idNoteStorage::new(target).into_recipient(rand::random()),
        );
        match key {
            Some(key) => with_attachments(&plain, encrypted(&plain, key)),
            None => plain,
        }
    }

    fn with_attachments(note: &Note, attachments: NoteAttachments) -> Note {
        let (assets, metadata, recipient, _) = note.clone().into_parts();
        Note::with_attachments(
            assets,
            metadata.into_partial_metadata(),
            recipient,
            attachments,
        )
    }

    fn recorded(note: &Note) -> OutputNote {
        if note.metadata().is_private() {
            OutputNote::Private(
                PrivateOutputNote::new(note.header().clone(), note.attachments().clone()).unwrap(),
            )
        } else {
            OutputNote::Public(PublicOutputNote::new(note.clone()).unwrap())
        }
    }

    /// What one transaction shows in a block: its account, the nullifiers it spent and the
    /// headers of the notes it created.
    struct Tx<'a> {
        account: AccountId,
        spends: Vec<&'a Note>,
        creates: Vec<&'a Note>,
    }

    /// A block body. `dropped` notes were created and spent inside the block, so the block
    /// records neither the note nor its nullifier.
    fn block(txs: &[Tx<'_>], dropped: &[&Note]) -> BlockBody {
        let is_dropped = |note: &Note| dropped.iter().any(|d| d.id() == note.id());
        let mut outputs = Vec::new();
        let mut nullifiers = Vec::new();
        let mut headers = Vec::new();
        for (index, tx) in txs.iter().enumerate() {
            for note in &tx.creates {
                if !is_dropped(note) {
                    outputs.push((outputs.len(), recorded(note)));
                }
            }
            for note in &tx.spends {
                if !is_dropped(note) {
                    nullifiers.push(note.nullifier());
                }
            }
            headers.push(
                TransactionHeader::new(
                    tx.account,
                    Word::from([index as u32; 4]),
                    Word::from([index as u32 + 1; 4]),
                    InputNotes::new_unchecked(
                        tx.spends
                            .iter()
                            .map(|note| {
                                InputNoteCommitment::from_parts_unchecked(note.nullifier(), None)
                            })
                            .collect(),
                    ),
                    tx.creates
                        .iter()
                        .map(|note| note.header().clone())
                        .collect(),
                    Word::default(),
                    CodePatchCommitment::from_raw(Word::default()),
                )
                .unwrap(),
            );
        }
        BlockBody::new_unchecked(
            vec![],
            vec![outputs],
            nullifiers,
            vec![OrderedTransactionHeaders::new_unchecked(headers)],
            PublicTransactionLogs::default(),
        )
    }

    fn read(tracker: &mut Tracker, key: &SecretKey, body: &BlockBody) {
        tracker
            .apply(key, tracker.next_block().into(), body)
            .unwrap();
    }

    #[test]
    fn mint_transfer_and_claims_move_balances_in_chain_order() {
        let issuer = key(7);
        let (a, b) = (holder(1), holder(2));
        let mint = note(brl(), a, brl(), 500, NoteType::Private, Some(&issuer));
        let transfer = note(a, b, brl(), 120, NoteType::Private, Some(&issuer));
        let mut tracker = Tracker::new(brl(), 3);

        read(
            &mut tracker,
            &issuer,
            &block(
                &[Tx {
                    account: brl(),
                    spends: vec![],
                    creates: vec![&mint],
                }],
                &[],
            ),
        );
        assert_eq!(tracker.net_flow(brl()), -500);
        assert_eq!(tracker.open_amount(), 500);
        assert_eq!(tracker.circulating(), 500);
        assert_eq!(tracker.balances().count(), 0);

        // One block holds the claim of the mint and the transfer that spends from it.
        read(
            &mut tracker,
            &issuer,
            &block(
                &[Tx {
                    account: a,
                    spends: vec![&mint],
                    creates: vec![&transfer],
                }],
                &[],
            ),
        );
        assert_eq!(tracker.net_flow(a), 380);
        assert_eq!(tracker.open_amount(), 120);
        assert_eq!(tracker.circulating(), 500);

        read(&mut tracker, &issuer, &block(&[], &[]));
        read(
            &mut tracker,
            &issuer,
            &block(
                &[Tx {
                    account: b,
                    spends: vec![&transfer],
                    creates: vec![],
                }],
                &[],
            ),
        );
        assert_eq!(tracker.net_flow(b), 120);
        assert_eq!(tracker.open_amount(), 0);
        assert_eq!(tracker.circulating(), 500);
        assert_eq!(tracker.next_block(), 7);
        let log: Vec<_> = tracker
            .movements()
            .iter()
            .map(|m| (m.block, m.note, m.account, m.direction, m.amount))
            .collect();
        assert_eq!(
            log,
            [
                (3, mint.id(), brl(), Direction::Sent, 500),
                (4, transfer.id(), a, Direction::Sent, 120),
                (4, mint.id(), a, Direction::Received, 500),
                (6, transfer.id(), b, Direction::Received, 120),
            ]
        );
        assert!(tracker.movements()[0].transaction.is_none());
        assert!(tracker.movements()[3].transaction.is_some());
        assert_eq!(
            Tracker::read_from_bytes(&tracker.to_bytes()).unwrap(),
            tracker
        );

        // A block cannot be read twice, skipped or replayed.
        assert!(
            tracker
                .apply(&issuer, 6u32.into(), &block(&[], &[]))
                .is_err()
        );
        assert!(
            tracker
                .apply(&issuer, 8u32.into(), &block(&[], &[]))
                .is_err()
        );
    }

    #[test]
    fn only_notes_of_this_token_that_this_key_opens_are_counted() {
        let issuer = key(7);
        let (a, b) = (holder(1), holder(2));
        // Another issuer's key, another token sealed to this issuer's key, and no attachment.
        let foreign_key = note(a, b, brl(), 10, NoteType::Private, Some(&key(9)));
        let foreign_token = note(a, b, other_token(), 20, NoteType::Private, Some(&issuer));
        let bare = note(a, b, brl(), 30, NoteType::Private, None);
        // A valid attachment copied from a 1-unit note onto a note of 1,000 does not describe it.
        let small = note(a, b, brl(), 1, NoteType::Private, Some(&issuer));
        let large = note(a, b, brl(), 1000, NoteType::Private, None);
        let replayed = with_attachments(&large, small.attachments().clone());
        let counted = note(a, b, brl(), 40, NoteType::Private, Some(&issuer));

        let mut tracker = Tracker::new(brl(), 0);
        let notes = [&foreign_key, &foreign_token, &bare, &replayed, &counted];
        read(
            &mut tracker,
            &issuer,
            &block(
                &[Tx {
                    account: a,
                    spends: vec![],
                    creates: notes.to_vec(),
                }],
                &[],
            ),
        );
        assert_eq!(
            tracker.open_notes().map(|n| n.id).collect::<Vec<_>>(),
            [counted.id()]
        );
        assert_eq!(tracker.net_flow(a), -40);

        // Spending the notes the issuer could not read changes nothing it tracks.
        read(
            &mut tracker,
            &issuer,
            &block(
                &[Tx {
                    account: b,
                    spends: notes.to_vec(),
                    creates: vec![],
                }],
                &[],
            ),
        );
        assert_eq!(tracker.net_flow(b), 40);
        assert_eq!(tracker.movements().len(), 2);
        assert!(tracker.unread().is_empty());
    }

    #[test]
    fn public_notes_are_read_without_the_key_and_the_faucet_can_take_tokens_back() {
        let stranger = key(1);
        let a = holder(1);
        let mint = note(brl(), a, brl(), 300, NoteType::Public, None);
        let returned = note(a, brl(), brl(), 100, NoteType::Public, None);
        let mut tracker = Tracker::new(brl(), 0);
        for body in [
            block(
                &[Tx {
                    account: brl(),
                    spends: vec![],
                    creates: vec![&mint],
                }],
                &[],
            ),
            block(
                &[Tx {
                    account: a,
                    spends: vec![&mint],
                    creates: vec![&returned],
                }],
                &[],
            ),
            block(
                &[Tx {
                    account: brl(),
                    spends: vec![&returned],
                    creates: vec![],
                }],
                &[],
            ),
        ] {
            read(&mut tracker, &stranger, &body);
        }
        assert_eq!(tracker.net_flow(a), 200);
        // What the faucet took back is no longer in circulation, burned or not.
        assert_eq!(tracker.net_flow(brl()), -200);
        assert_eq!(tracker.circulating(), 200);
    }

    #[test]
    fn a_note_created_and_spent_inside_one_block_is_reported_as_unread() {
        let issuer = key(7);
        let (a, b) = (holder(1), holder(2));
        let mint = note(brl(), a, brl(), 500, NoteType::Private, Some(&issuer));
        let hidden = note(a, b, brl(), 200, NoteType::Private, Some(&issuer));
        let mut tracker = Tracker::new(brl(), 0);
        read(
            &mut tracker,
            &issuer,
            &block(
                &[
                    Tx {
                        account: brl(),
                        spends: vec![],
                        creates: vec![&mint],
                    },
                    Tx {
                        account: a,
                        spends: vec![],
                        creates: vec![&hidden],
                    },
                    Tx {
                        account: b,
                        spends: vec![&hidden],
                        creates: vec![],
                    },
                ],
                &[&hidden],
            ),
        );
        // The block holds neither the note nor its attachment, so the amount cannot be read.
        assert_eq!(tracker.net_flow(a), 0);
        assert_eq!(tracker.net_flow(b), 0);
        assert_eq!(
            tracker.unread(),
            [UnreadNote {
                block: 0,
                note: hidden.id(),
                sender: a
            }]
        );
        assert_eq!(tracker.open_amount(), 500);
    }
}
