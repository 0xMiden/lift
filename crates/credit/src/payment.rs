//! A payment by RECIPIENT: the payer creates a private note for a recipient that does not name
//! its target.
//!
//! A note's RECIPIENT is `hash(hash(hash(serial_num, 0), script_root), storage_commitment)`. To
//! create a private note, a transaction needs the digest. To create one that holds a token
//! whose send policy attaches the note's details for the token's authority, it needs what the
//! digest hashes, because the policy reads that from the advice. And for such a transaction to
//! be proven, the pinned transaction host needs the note's script and storage as well: once
//! the advice opens a RECIPIENT, the prover host refuses a note whose script it does not find,
//! and with the script it rebuilds the recipient from the storage. So the payer holds the
//! whole note, and what keeps it from knowing the target is the note itself.
//!
//! With the standard P2ID script, the storage is the target's account ID. The note here uses
//! `asm/blinded_payment.masm` instead: P2ID with the target behind a salted commitment. Its
//! storage is `hash(target, blinding)`, and the target opens it when it consumes the note. The
//! payer is given [`BlindedRecipient`]: the serial number and that commitment. It can build the
//! note and cannot test the commitment against the accounts it knows, because it does not hold
//! the blinding.

use std::sync::LazyLock;

use miden_protocol::account::AccountId;
use miden_protocol::note::{NoteRecipient, NoteScript, NoteScriptRoot, NoteStorage};
use miden_protocol::utils::serde::{
    ByteReader, ByteWriter, Deserializable, DeserializationError, Serializable,
};
use miden_protocol::{Felt, Hasher, Word};
use miden_standards::code_builder::CodeBuilder;

static SCRIPT: LazyLock<NoteScript> = LazyLock::new(|| {
    CodeBuilder::default()
        .compile_note_script(include_str!("../asm/blinded_payment.masm"))
        .expect("the blinded payment script should compile")
});

/// The script of a blinded payment note.
pub fn script() -> NoteScript {
    SCRIPT.clone()
}

/// The root of the blinded payment script. Everyone can compute it: the script is public.
pub fn script_root() -> NoteScriptRoot {
    SCRIPT.root()
}

/// The account ID as the word the commitment hashes: `[suffix, prefix, 0, 0]`.
fn target_word(target: AccountId) -> Word {
    Word::new([
        target.suffix(),
        target.prefix().as_felt(),
        Felt::ZERO,
        Felt::ZERO,
    ])
}

/// The commitment to the target of a blinded payment: `hash(target, blinding)`.
pub fn target_commitment(target: AccountId, blinding: Word) -> Word {
    Hasher::hash_double_word(&[target_word(target), blinding])
}

/// The advice map entry with which `target` consumes a blinded payment note: the opening of the
/// note's target commitment. Only who knows the target and the blinding can provide it.
pub fn opening(target: AccountId, blinding: Word) -> (Word, Vec<Felt>) {
    let value = target_word(target)
        .iter()
        .chain(blinding.iter())
        .copied()
        .collect();
    (target_commitment(target, blinding), value)
}

/// The recipient of a blinded payment, as its payer is told it: everything the note's RECIPIENT
/// hashes besides the public script. It names no account.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlindedRecipient {
    pub serial_num: Word,
    /// `hash(target, blinding)`. It is the note's whole storage.
    pub target_commitment: Word,
}

impl BlindedRecipient {
    /// The recipient of a payment to `target`, for the parties that agree on it.
    pub fn new(target: AccountId, blinding: Word, serial_num: Word) -> Self {
        Self {
            serial_num,
            target_commitment: target_commitment(target, blinding),
        }
    }

    /// The note's recipient: the serial number, the public script and the commitment as storage.
    pub fn recipient(&self) -> NoteRecipient {
        let storage = NoteStorage::new(self.target_commitment.to_vec())
            .expect("one word fits into a note's storage");
        NoteRecipient::new(self.serial_num, script(), storage)
    }

    /// The note's RECIPIENT.
    pub fn digest(&self) -> Word {
        self.recipient().digest()
    }
}

impl Serializable for BlindedRecipient {
    fn write_into<W: ByteWriter>(&self, target: &mut W) {
        self.serial_num.write_into(target);
        self.target_commitment.write_into(target);
    }
}

impl Deserializable for BlindedRecipient {
    fn read_from<R: ByteReader>(source: &mut R) -> Result<Self, DeserializationError> {
        Ok(Self {
            serial_num: Word::read_from(source)?,
            target_commitment: Word::read_from(source)?,
        })
    }
}
