//! How the authority of a token follows it account by account: the stablecoin's issuer follows
//! the stablecoin, and the originator follows its bonds.
//!
//! The tracker reads blocks in order with the authority's decryption key and keeps a ledger per
//! account. A block shows, for every transaction, the account that executed it, the nullifiers
//! of the notes it consumed and the headers of the notes it created. A public note shows what it
//! holds. A private note that holds the token carries its details encrypted to the authority
//! (the faucet's send policy attaches them), so the authority learns the amount and computes the
//! note's nullifier.
//!
//! - When a note holding the token is created, the tracker debits its sender. A note the faucet
//!   itself creates is a mint and debits nobody.
//! - Until the note's nullifier appears, the amount is in transit: to the account a P2ID note
//!   names, or to nobody the tracker can name for a note anyone holding its details can take,
//!   such as a SWAP note, and for a blinded payment, whose storage commitment hides its target.
//! - When the nullifier appears, the tracker credits the account whose transaction revealed it.
//!   If that account is the faucet, the amount is burned.
//!
//! The faucet's own private notes carry no attachment (see `asm/bond_send_policy.masm`). The
//! authority registers such a note with [`Tracker::expect`], from the details it derived.
//!
//! What the tracker cannot see: a note created and consumed inside the same batch never reaches
//! a block. The flows of this repository consume only notes that are already in a block.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use anyhow::{Result, ensure};
use miden_protocol::Word;
use miden_protocol::account::AccountId;
use miden_protocol::asset::Asset;
use miden_protocol::block::BlockBody;
use miden_protocol::crypto::ecdh::ecgfp5::SecretKey;
use miden_protocol::note::{Note, NoteAssets, NoteId, NoteScriptRoot, NoteStorage, Nullifier};
use miden_protocol::transaction::OutputNote;
use miden_protocol::utils::serde::{
    ByteReader, ByteWriter, Deserializable, DeserializationError, Serializable,
};
use miden_standards::note::{
    BurnNote, EncryptedAssetsAttachment, P2idNote, P2idNoteStorage, SwapNote,
};

/// How many consumed notes the tracker keeps for its log of movements.
const KEPT_MOVEMENTS: usize = 200;

/// What a note does, as far as its script is a standard one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoteKind {
    /// Pays one named account.
    P2id = 0,
    /// Offers its assets in exchange for another asset, to whoever holds its details.
    Swap = 1,
    /// Returns its assets to the faucet, which burns them.
    Burn = 2,
    Other = 3,
    /// Pays one account that the note's storage commitment does not name (see
    /// [`crate::payment`]). The authority learns the account when it consumes the note.
    BlindedPayment = 4,
}

impl NoteKind {
    fn of(script_root: NoteScriptRoot) -> Self {
        if script_root == P2idNote::script_root() {
            Self::P2id
        } else if script_root == SwapNote::script_root() {
            Self::Swap
        } else if script_root == BurnNote::script_root() {
            Self::Burn
        } else if script_root == crate::payment::script_root() {
            Self::BlindedPayment
        } else {
            Self::Other
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::P2id | Self::BlindedPayment => "payment",
            Self::Swap => "swap",
            Self::Burn => "burn",
            Self::Other => "other",
        }
    }
}

/// One note holding the tracked token, from its creation to its consumption.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Movement {
    pub note: NoteId,
    /// What of the token the note holds: `(item, amount)`. A fungible token has the single item
    /// [`FUNGIBLE`]. A non-fungible one has an item per asset, with amount 1.
    pub holdings: Vec<(Word, u64)>,
    /// The account that created the note. The faucet itself for a mint.
    pub sender: AccountId,
    pub created: u32,
    pub private: bool,
    pub kind: NoteKind,
    /// The commitment to the note's storage, from which a P2ID note's target is recognized.
    storage_commitment: Word,
    /// The account a P2ID note pays, or the faucet for a BURN note.
    pub target: Option<AccountId>,
    /// The block and the account of the transaction that consumed the note.
    pub consumed: Option<(u32, AccountId)>,
}

impl Movement {
    /// The amount of a fungible token the note holds.
    pub fn amount(&self) -> u64 {
        self.holdings.iter().map(|(_, amount)| amount).sum()
    }
}

/// The single item of a fungible token.
pub const FUNGIBLE: Word = Word::new([miden_protocol::Felt::ZERO; 4]);

/// Where one item of the token is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Whereabouts<'a> {
    /// The tracker has seen no note holding it.
    Unknown,
    /// In a note nobody has consumed yet.
    InNote(&'a Movement),
    Held(AccountId),
    /// The faucet consumed the note that returned it.
    Burned,
}

/// The ledger of one token, as its authority reads it from the chain.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tracker {
    faucet: AccountId,
    /// The first block the tracker has not read.
    next: u32,
    balances: BTreeMap<(AccountId, Word), i64>,
    /// The notes holding the token whose nullifier has not appeared.
    open: BTreeMap<Nullifier, Movement>,
    /// The most recent consumed notes, oldest first.
    closed: VecDeque<Movement>,
    /// Private notes without an attachment that the authority derived itself.
    expected: BTreeMap<NoteId, (Nullifier, Movement)>,
    /// Accounts a P2ID note's target is recognized among: those the authority was told about
    /// and every account that had a transaction.
    known: BTreeSet<AccountId>,
    minted: BTreeMap<Word, u64>,
    burned: BTreeMap<Word, u64>,
    /// How many private notes the tracker opened, and how many its key does not open.
    opened: u64,
    unopened: u64,
}

fn holdings(assets: &NoteAssets, faucet: AccountId) -> Vec<(Word, u64)> {
    assets
        .iter()
        .filter(|asset| asset.faucet_id() == faucet)
        .map(|asset: &Asset| match asset.as_fungible() {
            Some(fungible) => (FUNGIBLE, fungible.amount().as_u64()),
            None => (asset.to_value_word(), 1),
        })
        .collect()
}

fn p2id_storage_commitment(target: AccountId) -> Word {
    NoteStorage::from(P2idNoteStorage::new(target)).commitment()
}

impl Tracker {
    /// A tracker of `faucet`'s token that starts reading at block `first`, which must be no
    /// later than the faucet's first mint.
    pub fn new(faucet: AccountId, first: u32) -> Self {
        Self {
            faucet,
            next: first,
            balances: BTreeMap::new(),
            open: BTreeMap::new(),
            closed: VecDeque::new(),
            expected: BTreeMap::new(),
            known: BTreeSet::new(),
            minted: BTreeMap::new(),
            burned: BTreeMap::new(),
            opened: 0,
            unopened: 0,
        }
    }

    pub fn faucet(&self) -> AccountId {
        self.faucet
    }

    /// The first block the tracker has not read.
    pub fn next_block(&self) -> u32 {
        self.next
    }

    /// Tell the tracker of an account, so that it recognizes P2ID notes that pay it.
    pub fn know(&mut self, account: AccountId) {
        if self.known.insert(account) {
            self.resolve_targets();
        }
    }

    /// Register a private note that carries no attachment and whose details the authority
    /// derived, such as the note a network faucet mints a bond into. It has to be registered
    /// before the tracker reads the note's block.
    pub fn expect(&mut self, note: &Note) {
        let script_root = note.recipient().script().root();
        let movement = self.movement(
            note.id(),
            holdings(note.assets(), self.faucet),
            note.metadata().sender(),
            0,
            true,
            script_root,
            note.recipient().storage().commitment(),
        );
        if !movement.holdings.is_empty() {
            self.expected
                .insert(note.id(), (note.nullifier(), movement));
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn movement(
        &self,
        note: NoteId,
        holdings: Vec<(Word, u64)>,
        sender: AccountId,
        created: u32,
        private: bool,
        script_root: NoteScriptRoot,
        storage_commitment: Word,
    ) -> Movement {
        let kind = NoteKind::of(script_root);
        let mut movement = Movement {
            note,
            holdings,
            sender,
            created,
            private,
            kind,
            storage_commitment,
            target: None,
            consumed: None,
        };
        movement.target = self.target_of(&movement);
        movement
    }

    fn target_of(&self, movement: &Movement) -> Option<AccountId> {
        match movement.kind {
            NoteKind::Burn => Some(self.faucet),
            NoteKind::P2id => self
                .known
                .iter()
                .copied()
                .find(|id| p2id_storage_commitment(*id) == movement.storage_commitment),
            NoteKind::Swap | NoteKind::Other | NoteKind::BlindedPayment => None,
        }
    }

    /// Name the targets of open P2ID notes that pay an account the tracker has learnt of since.
    fn resolve_targets(&mut self) {
        let resolved: Vec<_> = self
            .open
            .iter()
            .filter(|(_, movement)| movement.target.is_none())
            .filter_map(|(nullifier, movement)| Some((*nullifier, self.target_of(movement)?)))
            .collect();
        for (nullifier, target) in resolved {
            if let Some(movement) = self.open.get_mut(&nullifier) {
                movement.target = Some(target);
            }
        }
    }

    /// Read the next block. `key` is the authority's decryption key. The tracker accepts a
    /// plaintext only if it recomputes the note's ID.
    pub fn read_block(&mut self, number: u32, body: &BlockBody, key: &SecretKey) -> Result<()> {
        ensure!(
            number == self.next,
            "the tracker expects block {}, not {number}",
            self.next
        );
        let transactions = || {
            body.transactions()
                .iter()
                .flat_map(|group| group.as_slice())
        };
        let learnt = self.known.len();
        self.known.extend(transactions().map(|tx| tx.account_id()));
        if self.known.len() != learnt {
            self.resolve_targets();
        }

        // the notes the block creates
        for (_, output) in body.output_notes() {
            let created = match output {
                OutputNote::Public(public) => {
                    let note = public.as_note();
                    let held = holdings(note.assets(), self.faucet);
                    (!held.is_empty()).then(|| {
                        let movement = self.movement(
                            note.id(),
                            held,
                            note.metadata().sender(),
                            number,
                            false,
                            note.recipient().script().root(),
                            note.recipient().storage().commitment(),
                        );
                        (note.nullifier(), movement)
                    })
                }
                OutputNote::Private(private) => {
                    if let Some((nullifier, mut movement)) = self.expected.remove(&private.id()) {
                        movement.created = number;
                        movement.target = self.target_of(&movement);
                        Some((nullifier, movement))
                    } else {
                        let details = EncryptedAssetsAttachment::decrypt_and_verify_note(
                            private.header(),
                            private.attachments(),
                            key,
                        );
                        match details {
                            None => {
                                self.unopened += 1;
                                None
                            }
                            Some(details) => {
                                self.opened += 1;
                                let held = holdings(details.assets(), self.faucet);
                                (!held.is_empty()).then(|| {
                                    let movement = self.movement(
                                        private.id(),
                                        held,
                                        private.metadata().sender(),
                                        number,
                                        true,
                                        details.script_root(),
                                        details.storage_commitment(),
                                    );
                                    (details.nullifier(private.metadata()), movement)
                                })
                            }
                        }
                    }
                }
            };
            let Some((nullifier, movement)) = created else {
                continue;
            };
            for (item, amount) in &movement.holdings {
                if movement.sender == self.faucet {
                    *self.minted.entry(*item).or_default() += amount;
                } else {
                    *self.balances.entry((movement.sender, *item)).or_default() -= *amount as i64;
                }
            }
            self.open.insert(nullifier, movement);
        }

        // the notes the block's transactions consume
        for tx in transactions() {
            for input in tx.input_notes().iter() {
                let Some(mut movement) = self.open.remove(&input.nullifier()) else {
                    continue;
                };
                let consumer = tx.account_id();
                for (item, amount) in &movement.holdings {
                    if consumer == self.faucet {
                        *self.burned.entry(*item).or_default() += amount;
                    } else {
                        *self.balances.entry((consumer, *item)).or_default() += *amount as i64;
                    }
                }
                movement.consumed = Some((number, consumer));
                if self.closed.len() == KEPT_MOVEMENTS {
                    self.closed.pop_front();
                }
                self.closed.push_back(movement);
            }
        }
        self.balances.retain(|_, balance| *balance != 0);
        self.next = number + 1;
        Ok(())
    }

    /// What `account` holds of `item`, by the tracker's ledger. Negative only if the tracker
    /// missed how the account came to hold what it sent.
    pub fn balance(&self, account: AccountId, item: Word) -> i64 {
        self.balances.get(&(account, item)).copied().unwrap_or(0)
    }

    /// Every account that holds something, with the item and the amount.
    pub fn balances(&self) -> impl Iterator<Item = (AccountId, Word, i64)> + '_ {
        self.balances
            .iter()
            .map(|((account, item), balance)| (*account, *item, *balance))
    }

    /// The notes holding the token that nobody has consumed, oldest first.
    pub fn in_transit(&self) -> Vec<&Movement> {
        let mut open: Vec<_> = self.open.values().collect();
        open.sort_by_key(|movement| movement.created);
        open
    }

    /// The most recent consumed notes, oldest first.
    pub fn consumed(&self) -> impl Iterator<Item = &Movement> + '_ {
        self.closed.iter()
    }

    /// The amount of `item` in notes nobody has consumed.
    pub fn in_transit_amount(&self, item: Word) -> u64 {
        self.open
            .values()
            .flat_map(|movement| &movement.holdings)
            .filter(|(held, _)| *held == item)
            .map(|(_, amount)| amount)
            .sum()
    }

    /// The amount of `item` in unconsumed P2ID notes that pay `account`.
    pub fn in_transit_to(&self, account: AccountId, item: Word) -> u64 {
        self.open
            .values()
            .filter(|movement| movement.kind == NoteKind::P2id && movement.target == Some(account))
            .flat_map(|movement| &movement.holdings)
            .filter(|(held, _)| *held == item)
            .map(|(_, amount)| amount)
            .sum()
    }

    /// The amount of `item` in the accounts' vaults.
    pub fn held(&self, item: Word) -> i64 {
        self.balances
            .iter()
            .filter(|((_, held), _)| *held == item)
            .map(|(_, balance)| balance)
            .sum()
    }

    pub fn minted(&self, item: Word) -> u64 {
        self.minted.get(&item).copied().unwrap_or(0)
    }

    pub fn burned(&self, item: Word) -> u64 {
        self.burned.get(&item).copied().unwrap_or(0)
    }

    /// How many private notes the key opened, and how many it does not open.
    pub fn private_notes(&self) -> (u64, u64) {
        (self.opened, self.unopened)
    }

    /// Where one item of a non-fungible token is.
    pub fn whereabouts(&self, item: Word) -> Whereabouts<'_> {
        let in_note = self
            .open
            .values()
            .find(|movement| movement.holdings.iter().any(|(held, _)| *held == item));
        if let Some(movement) = in_note {
            return Whereabouts::InNote(movement);
        }
        let holder = self
            .balances
            .iter()
            .find(|((_, held), balance)| *held == item && **balance > 0);
        if let Some(((account, _), _)) = holder {
            return Whereabouts::Held(*account);
        }
        if self.burned(item) > 0 {
            Whereabouts::Burned
        } else {
            Whereabouts::Unknown
        }
    }

    /// The consumed note that last moved `item`, if the tracker still keeps it.
    pub fn last_consumed(&self, item: Word) -> Option<&Movement> {
        self.closed
            .iter()
            .rev()
            .find(|movement| movement.holdings.iter().any(|(held, _)| *held == item))
    }
}

// The authority keeps its tracker in its own files across a restart.
impl Serializable for Movement {
    fn write_into<W: ByteWriter>(&self, target: &mut W) {
        self.note.as_word().write_into(target);
        self.holdings.write_into(target);
        self.sender.write_into(target);
        target.write_u32(self.created);
        target.write_bool(self.private);
        target.write_u8(self.kind as u8);
        self.storage_commitment.write_into(target);
        self.target.write_into(target);
        self.consumed.write_into(target);
    }
}

impl Deserializable for Movement {
    fn read_from<R: ByteReader>(source: &mut R) -> Result<Self, DeserializationError> {
        Ok(Self {
            note: NoteId::from_raw(source.read()?),
            holdings: Vec::read_from(source)?,
            sender: AccountId::read_from(source)?,
            created: source.read_u32()?,
            private: source.read_bool()?,
            kind: match source.read_u8()? {
                0 => NoteKind::P2id,
                1 => NoteKind::Swap,
                2 => NoteKind::Burn,
                3 => NoteKind::Other,
                4 => NoteKind::BlindedPayment,
                other => {
                    return Err(DeserializationError::InvalidValue(format!(
                        "unknown kind of note {other}"
                    )));
                }
            },
            storage_commitment: Word::read_from(source)?,
            target: Option::read_from(source)?,
            consumed: Option::read_from(source)?,
        })
    }
}

fn write_amounts<W: ByteWriter>(amounts: &BTreeMap<Word, u64>, target: &mut W) {
    amounts
        .iter()
        .map(|(item, amount)| (*item, *amount))
        .collect::<Vec<_>>()
        .write_into(target);
}

impl Serializable for Tracker {
    fn write_into<W: ByteWriter>(&self, target: &mut W) {
        self.faucet.write_into(target);
        target.write_u32(self.next);
        self.balances
            .iter()
            .map(|((account, item), balance)| (*account, *item, *balance as u64))
            .collect::<Vec<_>>()
            .write_into(target);
        self.open
            .iter()
            .map(|(nullifier, movement)| (nullifier.as_word(), movement.clone()))
            .collect::<Vec<_>>()
            .write_into(target);
        self.closed
            .iter()
            .cloned()
            .collect::<Vec<_>>()
            .write_into(target);
        self.expected
            .values()
            .map(|(nullifier, movement)| (nullifier.as_word(), movement.clone()))
            .collect::<Vec<_>>()
            .write_into(target);
        self.known
            .iter()
            .copied()
            .collect::<Vec<_>>()
            .write_into(target);
        write_amounts(&self.minted, target);
        write_amounts(&self.burned, target);
        target.write_u64(self.opened);
        target.write_u64(self.unopened);
    }
}

impl Deserializable for Tracker {
    fn read_from<R: ByteReader>(source: &mut R) -> Result<Self, DeserializationError> {
        let faucet = AccountId::read_from(source)?;
        let next = source.read_u32()?;
        let balances = Vec::<(AccountId, Word, u64)>::read_from(source)?
            .into_iter()
            .map(|(account, item, balance)| ((account, item), balance as i64))
            .collect();
        let open = Vec::<(Word, Movement)>::read_from(source)?
            .into_iter()
            .map(|(word, movement)| (Nullifier::from_raw(word), movement))
            .collect();
        let closed = Vec::<Movement>::read_from(source)?.into();
        let expected = Vec::<(Word, Movement)>::read_from(source)?
            .into_iter()
            .map(|(nullifier, movement)| {
                (movement.note, (Nullifier::from_raw(nullifier), movement))
            })
            .collect();
        let known = Vec::<AccountId>::read_from(source)?.into_iter().collect();
        let minted = Vec::<(Word, u64)>::read_from(source)?.into_iter().collect();
        let burned = Vec::<(Word, u64)>::read_from(source)?.into_iter().collect();
        Ok(Self {
            faucet,
            next,
            balances,
            open,
            closed,
            expected,
            known,
            minted,
            burned,
            opened: source.read_u64()?,
            unopened: source.read_u64()?,
        })
    }
}
