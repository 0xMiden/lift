//! A structured record of every transaction a run touches, for a view that shows each one as
//! notes consumed and account state before, the transaction, and notes created and account
//! state after.
//!
//! A record holds only what the party that produced it has: its own transaction in full, as it
//! executed it, and a transaction the network executed as the block shows it, joined with the
//! network note the party sent. `known` on a note and `details` on an account say how much
//! that is, so that a view can say "unknown to this desk" instead of guessing.
//!
//! Records are kept in memory only, and building one never fails a step: a value that cannot be
//! read is left out.

use std::{
    collections::{BTreeMap, VecDeque},
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use miden_client::transaction::{RequestTransactionScript, TransactionRequest, TransactionResult};
use miden_protocol::{
    MAX_INPUT_NOTES_PER_TX, MAX_OUTPUT_NOTES_PER_TX, Word,
    account::{Account, AccountId},
    asset::Asset,
    block::SignedBlock,
    note::{
        Note, NoteAttachments, NoteHeader, NoteMetadata, NoteRecipient, NoteScriptRoot, PartialNote,
    },
    transaction::{ExecutedTransaction, OutputNote, RawOutputNote, TransactionId},
};
use miden_standards::note::{NetworkNoteExt, StandardNote, TxFeeNote};
use serde::Serialize;

/// How many recent records a run keeps for step facts and local history.
const KEEP: usize = 200;
/// How many transactions each history shows.
pub(super) const SHOWN: usize = 30;
const ROLE_COUNT: usize = 7;
const PUBLIC_HISTORY: usize = ROLE_COUNT;
/// How much of an executor's error a rejected record keeps.
const REASON_LENGTH: usize = 400;

// THE RECORD
// ================================================================================================

/// One transaction: a party's own, one the network executed, or one the chain's rules rejected
/// when the party executed it.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TxRecord {
    /// The step the transaction belongs to: the `id` of the step's outcome. Zero outside a step.
    pub step: u64,
    /// The `step` of the event in the log that reports the same transaction.
    pub seq: u32,
    /// The action the step ran.
    pub action: String,
    pub label: String,
    /// `own`, `network` or `rejected`.
    pub kind: &'static str,
    /// `executed`: the party executed the transaction itself. `block`: it read it from a block.
    pub source: &'static str,
    pub id: Option<String>,
    pub block: Option<u32>,
    pub reference_block: Option<u32>,
    pub expiration_block: Option<u32>,
    /// Unix seconds: the block's timestamp where the party read the block, otherwise when it
    /// saw the transaction committed or rejected.
    pub committed_at: u64,
    pub account: AccountSide,
    pub inputs: Vec<NoteSide>,
    /// The number of request inputs left out when the request exceeds the protocol limit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub omitted_inputs: Option<usize>,
    pub outputs: Vec<NoteSide>,
    /// The accounts whose public state the transaction read.
    pub foreign_accounts: Vec<String>,
    pub proof: Option<Proof>,
    pub rejection: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountSide {
    pub id: String,
    pub public: bool,
    /// Whether the transaction is the account's first.
    pub new: Option<bool>,
    pub before: Option<AccountState>,
    pub after: Option<AccountState>,
    /// What the transaction changed in the vault. `None` where the party cannot know.
    pub vault: Option<Vec<VaultChange>>,
    /// `full`: the state as its owner has it. `commitments`: only what a block holds.
    pub details: &'static str,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountState {
    /// All zeros before an account's first transaction.
    pub commitment: String,
    pub nonce: Option<u64>,
    pub vault_root: Option<String>,
    pub storage_commitment: Option<String>,
}

/// One asset of the vault before and after. A fungible asset's values are amounts in decimal,
/// a non-fungible one's are its value word. `None` is "not in the vault".
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VaultChange {
    /// `token`, `nft` or `fee`.
    pub asset: &'static str,
    pub faucet: String,
    pub before: Option<String>,
    pub after: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NoteAsset {
    /// `token`, `nft` or `fee`.
    pub asset: &'static str,
    pub faucet: String,
    /// The amount of a fungible asset, in decimal.
    pub amount: Option<String>,
    /// The value word of a non-fungible asset.
    pub value: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Attachment {
    pub scheme: u16,
    /// `None` where the party has only the note's header, which names the scheme.
    pub words: Option<Vec<String>>,
}

/// A note a transaction consumed or created, as far as the party knows it.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NoteSide {
    pub id: Option<String>,
    pub nullifier: Option<String>,
    /// `public` or `private`.
    pub note_type: Option<&'static str>,
    /// The standard note the script is, such as `P2ID`, `SWAP`, `MINT` or `BURN`, or
    /// `BLINDED_PAYMENT` for the note a fund pays a loan's principal into.
    pub script: Option<&'static str>,
    pub script_root: Option<String>,
    pub sender: Option<String>,
    pub tag: Option<u32>,
    pub recipient_digest: Option<String>,
    /// `None` where the party does not know what the note holds.
    pub assets: Option<Vec<NoteAsset>>,
    pub attachments: Option<Vec<Attachment>>,
    /// Whether the note pays the transaction's fee.
    pub fee: bool,
    /// Whether the note is addressed to a network account, which the network executes.
    pub network: bool,
    pub created_block: Option<u32>,
    /// `full`: the whole note. `partial`: everything but the script and its inputs, of a note
    /// the party's own transaction created for a recipient it did not name. `header`: the ID
    /// and the metadata, as a block holds a private note. `nullifier`: nothing else.
    pub known: &'static str,
    /// Whether the party filled the note in from what it knows itself, where the block it read
    /// holds the note's header only.
    pub derived: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Proof {
    /// Whether the party proved the transaction itself.
    pub local: bool,
    pub millis: Option<u64>,
    /// The VM cycles of the execution the proof covers.
    pub cycles: u64,
}

impl TxRecord {
    /// The record as anyone reads it from the chain, or `None` if the chain does not hold it.
    ///
    /// A private account shows its commitments only, a consumed private note its nullifier and
    /// a created private note its header and attachments.
    pub fn public(&self) -> Option<Self> {
        if self.kind == "rejected" {
            return None;
        }
        let mut record = self.clone();
        record.source = "block";
        record.reference_block = None;
        record.expiration_block = None;
        record.foreign_accounts.clear();
        record.proof = None;
        if !record.account.public {
            let commitment = |state: AccountState| AccountState {
                commitment: state.commitment,
                nonce: None,
                vault_root: None,
                storage_commitment: None,
            };
            record.account.before = record.account.before.map(commitment);
            record.account.after = record.account.after.map(commitment);
            record.account.vault = None;
            record.account.details = "commitments";
        }
        for input in &mut record.inputs {
            if input.note_type != Some("public") {
                *input = NoteSide {
                    nullifier: input.nullifier.take(),
                    known: "nullifier",
                    ..NoteSide::default()
                };
            }
        }
        for output in &mut record.outputs {
            if output.note_type != Some("public") {
                *output = NoteSide {
                    id: output.id.take(),
                    note_type: output.note_type,
                    sender: output.sender.take(),
                    tag: output.tag,
                    attachments: output.attachments.take(),
                    fee: output.fee,
                    created_block: output.created_block,
                    known: "header",
                    ..NoteSide::default()
                };
            }
        }
        Some(record)
    }
}

// BUILDING
// ================================================================================================

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

fn asset_kind(faucet: AccountId, fungible: bool, fee_faucet: AccountId) -> &'static str {
    match (faucet == fee_faucet, fungible) {
        (true, _) => "fee",
        (false, true) => "token",
        (false, false) => "nft",
    }
}

/// A vault entry as a view shows it: the amount of a fungible asset, the value word otherwise.
fn asset_value(asset: &Asset) -> String {
    match asset.as_fungible() {
        Some(fungible) => fungible.amount().as_u64().to_string(),
        None => asset.to_value_word().to_hex(),
    }
}

fn note_assets<'a>(
    assets: impl IntoIterator<Item = &'a Asset>,
    fee_faucet: AccountId,
) -> Vec<NoteAsset> {
    assets
        .into_iter()
        .map(|asset| {
            let fungible = asset.as_fungible();
            NoteAsset {
                asset: asset_kind(asset.faucet_id(), fungible.is_some(), fee_faucet),
                faucet: asset.faucet_id().to_hex(),
                amount: fungible.map(|asset| asset.amount().as_u64().to_string()),
                value: fungible.is_none().then(|| asset.to_value_word().to_hex()),
            }
        })
        .collect()
}

fn attachments(attachments: &NoteAttachments) -> Vec<Attachment> {
    attachments
        .iter()
        .map(|attachment| Attachment {
            scheme: attachment.attachment_scheme().as_u16(),
            words: Some(
                attachment
                    .content()
                    .as_words()
                    .iter()
                    .map(Word::to_hex)
                    .collect(),
            ),
        })
        .collect()
}

fn note_type(metadata: &NoteMetadata) -> &'static str {
    if metadata.is_private() {
        "private"
    } else {
        "public"
    }
}

/// The standard note a script is, or the credit flow's payment to a recipient whose target is
/// behind a commitment.
fn script_name(root: NoteScriptRoot) -> Option<&'static str> {
    if root == drex_credit::payment::script_root() {
        return Some("BLINDED_PAYMENT");
    }
    StandardNote::from_script_root(root).map(|note| note.name())
}

/// What a note's header says. A block holds this much of a private note.
fn header_side(header: &NoteHeader, created_block: Option<u32>) -> NoteSide {
    let metadata = header.metadata();
    NoteSide {
        id: Some(header.id().to_hex()),
        note_type: Some(note_type(metadata)),
        sender: Some(metadata.sender().to_hex()),
        tag: Some(metadata.tag().as_u32()),
        attachments: Some(
            metadata
                .attachment_headers()
                .iter()
                .filter_map(|header| header.scheme())
                .map(|scheme| Attachment {
                    scheme: scheme.as_u16(),
                    words: None,
                })
                .collect(),
        ),
        fee: metadata.tag() == TxFeeNote::TAG,
        created_block,
        known: "header",
        ..NoteSide::default()
    }
}

/// A note whose details the party holds.
fn full_side(note: &Note, fee_faucet: AccountId, created_block: Option<u32>) -> NoteSide {
    let root = note.script().root();
    NoteSide {
        nullifier: Some(note.nullifier().to_string()),
        script: script_name(root),
        script_root: Some(root.to_string()),
        recipient_digest: Some(note.recipient().digest().to_hex()),
        assets: Some(note_assets(note.assets().iter(), fee_faucet)),
        attachments: Some(attachments(note.attachments())),
        network: note.is_network_note(),
        known: "full",
        ..header_side(note.header(), created_block)
    }
}

/// A note the party's transaction created without holding its recipient's details. `scripts`
/// are the scripts of the recipients the transaction's request named: a note for one of them
/// is known in full.
fn partial_side(
    note: &PartialNote,
    scripts: &BTreeMap<Word, NoteScriptRoot>,
    fee_faucet: AccountId,
    created_block: Option<u32>,
) -> NoteSide {
    let root = scripts.get(&note.recipient_digest()).copied();
    NoteSide {
        script: root.and_then(script_name),
        script_root: root.map(|root| root.to_string()),
        recipient_digest: Some(note.recipient_digest().to_hex()),
        assets: Some(note_assets(note.assets().iter(), fee_faucet)),
        attachments: Some(attachments(note.attachments())),
        // a network note is public, and a transaction creates a public note in full
        network: false,
        known: if root.is_some() { "full" } else { "partial" },
        ..header_side(note.header(), created_block)
    }
}

/// What a party's request tells about the transaction before it executes. The request is
/// consumed by the execution, and an execution that is rejected returns nothing else.
pub(crate) struct Pending {
    /// The scripts the request names, by recipient digest, up to the output limit.
    scripts: BTreeMap<Word, NoteScriptRoot>,
    foreign: Vec<String>,
    /// Full input notes or the number omitted when the request exceeds the input limit.
    inputs: Result<Vec<Note>, usize>,
}

impl Pending {
    pub fn of(request: &TransactionRequest) -> Self {
        let inputs = request.input_notes();
        let inputs = Self::capture_inputs(inputs.len(), || {
            inputs.iter().map(|input| input.note().clone()).collect()
        });
        let own_outputs = match request.transaction_script() {
            RequestTransactionScript::Generated {
                own_output_notes, ..
            } => own_output_notes.as_slice(),
            _ => &[],
        };
        let scripts = Self::capture_scripts(
            own_outputs
                .iter()
                .map(Note::recipient)
                .chain(request.expected_output_recipients()),
        );
        Self {
            scripts,
            foreign: request
                .foreign_accounts()
                .keys()
                .map(|id| id.to_hex())
                .collect(),
            inputs,
        }
    }

    fn capture_inputs(
        count: usize,
        capture: impl FnOnce() -> Vec<Note>,
    ) -> Result<Vec<Note>, usize> {
        if count > MAX_INPUT_NOTES_PER_TX {
            return Err(count);
        }
        Ok(capture())
    }

    fn capture_scripts<'a>(
        recipients: impl Iterator<Item = &'a NoteRecipient>,
    ) -> BTreeMap<Word, NoteScriptRoot> {
        let mut scripts = BTreeMap::new();
        for recipient in recipients.take(MAX_OUTPUT_NOTES_PER_TX) {
            scripts
                .entry(recipient.digest())
                .or_insert_with(|| recipient.script().root());
        }
        scripts
    }
}

fn state_of(account: &Account) -> AccountState {
    AccountState {
        commitment: account.to_commitment().to_hex(),
        nonce: Some(account.nonce().as_canonical_u64()),
        vault_root: Some(account.vault().root().to_hex()),
        storage_commitment: Some(account.storage().to_commitment().to_hex()),
    }
}

/// What a transaction changed in its account's vault, from the patch and the vault it started
/// from. An asset whose earlier value cannot be read is left out.
fn vault_changes(tx: &ExecutedTransaction, fee_faucet: AccountId) -> Vec<VaultChange> {
    let before = tx.tx_inputs().account().vault();
    let patch = tx.account_patch().vault();
    let updated = patch.updated_assets().filter_map(|asset| {
        let earlier = before.get(asset.id()).ok()?;
        Some(VaultChange {
            asset: asset_kind(asset.faucet_id(), asset.is_fungible(), fee_faucet),
            faucet: asset.faucet_id().to_hex(),
            before: earlier.as_ref().map(asset_value),
            after: Some(asset_value(&asset)),
        })
    });
    let removed = patch.removed_asset_ids().filter_map(|id| {
        let earlier = before.get(*id).ok()??;
        Some(VaultChange {
            asset: asset_kind(id.faucet_id(), earlier.is_fungible(), fee_faucet),
            faucet: id.faucet_id().to_hex(),
            before: Some(asset_value(&earlier)),
            after: None,
        })
    });
    updated.chain(removed).collect()
}

/// The frame every record of a run shares.
#[derive(Clone, Copy)]
pub(crate) struct Frame<'a> {
    pub seq: u32,
    pub action: &'a str,
    pub label: &'a str,
    pub fee_faucet: AccountId,
}

impl Frame<'_> {
    fn record(&self, step: u64, kind: &'static str, account: AccountSide) -> TxRecord {
        TxRecord {
            step,
            seq: self.seq,
            action: self.action.to_owned(),
            label: self.label.to_owned(),
            kind,
            source: "executed",
            id: None,
            block: None,
            reference_block: None,
            expiration_block: None,
            committed_at: now(),
            account,
            inputs: Vec::new(),
            omitted_inputs: None,
            outputs: Vec::new(),
            foreign_accounts: Vec::new(),
            proof: None,
            rejection: None,
        }
    }

    /// A transaction the party executed, as it executed it. `block` is where it was committed.
    pub(crate) fn executed(
        &self,
        step: u64,
        tx: &ExecutedTransaction,
        scripts: &BTreeMap<Word, NoteScriptRoot>,
        block: u32,
    ) -> TxRecord {
        let (before, after) = (tx.initial_account(), tx.final_account());
        let earlier = before.to_header();
        let account = AccountSide {
            id: tx.account_id().to_hex(),
            public: tx.account_id().is_public(),
            new: Some(before.is_new()),
            before: Some(AccountState {
                commitment: before.initial_commitment().to_hex(),
                nonce: Some(before.nonce().as_canonical_u64()),
                vault_root: Some(earlier.vault_root().to_hex()),
                storage_commitment: Some(earlier.storage_commitment().to_hex()),
            }),
            after: Some(AccountState {
                commitment: after.to_commitment().to_hex(),
                nonce: Some(after.nonce().as_canonical_u64()),
                vault_root: Some(after.vault_root().to_hex()),
                storage_commitment: Some(after.storage_commitment().to_hex()),
            }),
            vault: Some(vault_changes(tx, self.fee_faucet)),
            details: "full",
        };
        let mut record = self.record(step, "own", account);
        record.id = Some(tx.id().to_string());
        record.block = Some(block);
        record.reference_block = Some(tx.block_header().block_num().as_u32());
        record.expiration_block = Some(tx.expiration_block_num().as_u32());
        record.inputs = tx
            .input_notes()
            .iter()
            .map(|input| {
                let created = input
                    .location()
                    .map(|location| location.block_num().as_u32());
                full_side(input.note(), self.fee_faucet, created)
            })
            .collect();
        record.outputs = tx
            .output_notes()
            .iter()
            .map(|output| match output {
                RawOutputNote::Full(note) => full_side(note, self.fee_faucet, Some(block)),
                RawOutputNote::Partial(note) => {
                    partial_side(note, scripts, self.fee_faucet, Some(block))
                }
            })
            .collect();
        record
    }

    /// A transaction the network executed against `account`, as block `block` holds it: the
    /// commitments of the account, the nullifiers it consumed and the notes it created, a
    /// public one in full and a private one as its header and attachments. `sent` is the
    /// network note the party sent, which it recognizes among the nullifiers.
    pub(crate) fn in_block(
        &self,
        step: u64,
        block: &SignedBlock,
        transaction: TransactionId,
        sent: &Note,
    ) -> Option<TxRecord> {
        let number = block.header().block_num().as_u32();
        let header = block
            .body()
            .transactions()
            .iter()
            .flat_map(|group| group.as_slice())
            .find(|tx| tx.id() == transaction)?;
        let state = |commitment: Word| AccountState {
            commitment: commitment.to_hex(),
            nonce: None,
            vault_root: None,
            storage_commitment: None,
        };
        let initial = header.initial_state_commitment();
        let account = AccountSide {
            id: header.account_id().to_hex(),
            public: header.account_id().is_public(),
            new: Some(initial == Word::empty()),
            before: Some(state(initial)),
            after: Some(state(header.final_state_commitment())),
            vault: None,
            details: "commitments",
        };
        let mut record = self.record(step, "network", account);
        record.source = "block";
        record.id = Some(transaction.to_string());
        record.block = Some(number);
        record.committed_at = u64::from(block.header().timestamp());
        record.inputs = header
            .input_notes()
            .iter()
            .map(|input| {
                if input.nullifier() == sent.nullifier() {
                    return full_side(sent, self.fee_faucet, None);
                }
                // an unauthenticated note comes with its header
                let side = match input.header() {
                    Some(header) => header_side(header, None),
                    None => NoteSide {
                        known: "nullifier",
                        ..NoteSide::default()
                    },
                };
                NoteSide {
                    nullifier: Some(input.nullifier().to_string()),
                    ..side
                }
            })
            .collect();
        record.outputs = self.block_outputs(
            header.output_notes(),
            block.body().output_notes().map(|(_, note)| note),
            number,
        );
        Some(record)
    }

    fn block_outputs<'n>(
        &self,
        headers: &[NoteHeader],
        mut notes: impl Iterator<Item = &'n OutputNote>,
        number: u32,
    ) -> Vec<NoteSide> {
        // A block mixes outputs from many transactions. Keep a slot for each requested ID.
        let mut requested: BTreeMap<_, _> =
            headers.iter().map(|header| (header.id(), None)).collect();
        let mut remaining = requested.len();
        while remaining > 0 {
            let Some(note) = notes.next() else { break };
            if let Some(slot) = requested.get_mut(&note.id())
                && slot.is_none()
            {
                *slot = Some(note);
                remaining -= 1;
            }
        }
        headers
            .iter()
            .map(|output| match requested[&output.id()] {
                Some(OutputNote::Public(note)) => {
                    full_side(note.as_note(), self.fee_faucet, Some(number))
                }
                Some(OutputNote::Private(note)) => NoteSide {
                    attachments: Some(attachments(note.attachments())),
                    ..header_side(note.header(), Some(number))
                },
                None => header_side(output, Some(number)),
            })
            .collect()
    }

    /// A transaction that did not execute: what it would have consumed and the account it
    /// would have changed. `account` is the party's own copy of its account.
    fn rejected(
        &self,
        step: u64,
        id: AccountId,
        account: Option<&Account>,
        pending: &Pending,
        reason: &str,
    ) -> TxRecord {
        let account = AccountSide {
            id: id.to_hex(),
            public: id.is_public(),
            new: account.map(|account| account.nonce().as_canonical_u64() == 0),
            before: account.map(state_of),
            after: None,
            vault: None,
            details: "full",
        };
        let mut record = self.record(step, "rejected", account);
        match &pending.inputs {
            Ok(inputs) => {
                record.inputs = inputs
                    .iter()
                    .map(|note| full_side(note, self.fee_faucet, None))
                    .collect();
            }
            Err(count) => record.omitted_inputs = Some(*count),
        }
        record.foreign_accounts = pending.foreign.clone();
        record.rejection = Some(reason.chars().take(REASON_LENGTH).collect());
        record
    }
}

// THE RECORDS OF A RUN
// ================================================================================================

/// The records of a run, shared so that a service can show them while a step runs.
#[derive(Clone, Debug, Default)]
pub(crate) struct Log(Arc<Mutex<Retained>>);

#[derive(Debug, Default)]
pub(super) struct Retained {
    entries: VecDeque<Entry>,
    shared: Option<SharedHistory>,
}

#[derive(Debug)]
struct Entry {
    record: TxRecord,
    members: [bool; ROLE_COUNT + 1],
}

#[derive(Debug)]
struct SharedHistory {
    accounts: [(&'static str, String); ROLE_COUNT],
    actor: Option<(u64, usize)>,
}

impl Retained {
    fn older_count(&self) -> usize {
        self.entries.len().saturating_sub(KEEP)
    }

    /// The working window, oldest first, regardless of which older cards are retained.
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = &TxRecord> {
        self.entries
            .range(self.older_count()..)
            .map(|entry| &entry.record)
    }

    fn history(&self, slot: usize) -> impl Iterator<Item = &TxRecord> {
        self.entries
            .iter()
            .rev()
            .filter(move |entry| entry.members[slot])
            .map(|entry| &entry.record)
    }

    /// A shared role's own transactions and the network transactions of its steps.
    pub fn for_role(&self, role: &str, account: &str) -> Vec<TxRecord> {
        let Some(slot) = self.shared.as_ref().and_then(|shared| {
            shared
                .accounts
                .iter()
                .position(|(name, id)| *name == role && id == account)
        }) else {
            return Vec::new();
        };
        self.history(slot).cloned().collect()
    }

    /// Every retained record as anyone reads it from the chain, newest first.
    pub fn public(&self) -> Vec<TxRecord> {
        self.history(PUBLIC_HISTORY)
            .filter_map(TxRecord::public)
            .collect()
    }
}

impl Log {
    fn lock(&self) -> MutexGuard<'_, Retained> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Register the fixed desks of a shared scenario before its first append.
    pub fn register_roles(&self, accounts: [(&'static str, String); ROLE_COUNT]) {
        self.lock().shared = Some(SharedHistory {
            accounts,
            actor: None,
        });
    }

    pub fn push(&self, record: TxRecord) {
        let mut records = self.lock();
        let mut members = [false; ROLE_COUNT + 1];
        if let Some(shared) = &records.shared {
            for (slot, (_, account)) in shared.accounts.iter().enumerate() {
                members[slot] = record.account.id == *account;
            }
            if let Some((step, slot)) = shared.actor
                && record.kind == "network"
                && record.step == step
            {
                members[slot] = true;
            }
            members[PUBLIC_HISTORY] = record.kind != "rejected";
            // Only histories that gain a card can lose their oldest card.
            for (slot, member) in members.into_iter().enumerate() {
                if member
                    && let Some(oldest) = records
                        .entries
                        .iter_mut()
                        .rev()
                        .filter(|entry| entry.members[slot])
                        .nth(SHOWN - 1)
                {
                    oldest.members[slot] = false;
                }
            }
        } else if records.entries.len() == KEEP {
            records.entries.pop_front();
        }
        records.entries.push_back(Entry { record, members });
        // The newest KEEP entries are the working window. Older entries survive only
        // while a history still shows them.
        let mut older = records.older_count();
        if older > 0 {
            records.entries.retain(|entry| {
                if older == 0 {
                    return true;
                }
                older -= 1;
                entry.members.iter().any(|&member| member)
            });
        }
    }

    /// Read the working window or selected histories while holding the log lock.
    pub(super) fn with_records<T>(&self, read: impl FnOnce(&Retained) -> T) -> T {
        read(&self.lock())
    }

    /// Every record in the working window, oldest first.
    #[cfg(test)]
    pub fn all(&self) -> Vec<TxRecord> {
        self.with_records(|records| records.iter().cloned().collect())
    }
}

/// The records a run writes, and the step it is in.
#[derive(Default)]
pub(crate) struct Records {
    /// The step whose transactions are recorded now. Zero outside a step.
    pub step: u64,
    log: Log,
}

impl Records {
    pub fn log(&self) -> Log {
        self.log.clone()
    }

    pub fn set_step(&mut self, step: u64, actor: Option<&str>) {
        self.step = step;
        if let Some(shared) = &mut self.log.lock().shared {
            shared.actor = actor
                .filter(|_| step != 0)
                .and_then(|actor| shared.accounts.iter().position(|(role, _)| *role == actor))
                .map(|slot| (step, slot));
        }
    }

    /// Record a party's own committed transaction.
    pub fn own(
        &self,
        frame: Frame,
        pending: &Pending,
        result: &TransactionResult,
        block: u32,
        proving: Option<Duration>,
    ) {
        let tx = result.executed_transaction();
        let mut record = frame.executed(self.step, tx, &pending.scripts, block);
        record.foreign_accounts = pending.foreign.clone();
        record.proof = Some(Proof {
            local: true,
            millis: proving.map(|elapsed| elapsed.as_millis().try_into().unwrap_or(u64::MAX)),
            cycles: tx.measurements().total_cycles() as u64,
        });
        self.log.push(record);
    }

    /// Record the transaction with which the network executed the note `sent`.
    pub fn network(
        &self,
        frame: Frame,
        block: &SignedBlock,
        transaction: TransactionId,
        sent: &Note,
    ) {
        match frame.in_block(self.step, block, transaction, sent) {
            Some(record) => self.log.push(record),
            None => eprintln!(
                "{}: block {} does not hold transaction {transaction}, so it is not recorded",
                frame.label,
                block.header().block_num()
            ),
        }
    }

    /// Record a transaction the chain's rules rejected at execution.
    pub fn rejected(
        &self,
        frame: Frame,
        id: AccountId,
        account: Option<&Account>,
        pending: &Pending,
        reason: &str,
    ) {
        self.log
            .push(frame.rejected(self.step, id, account, pending, reason));
    }

    /// Fill in a note the network created for which a block gave this party the header only,
    /// from the note as the party derives it itself. Returns whether a record held the note.
    #[cfg(test)]
    pub fn reveal(&self, note: &Note, fee_faucet: AccountId) -> bool {
        let id = note.id().to_hex();
        let mut records = self.log.lock();
        let output = records
            .entries
            .iter_mut()
            .rev()
            .flat_map(|entry| entry.record.outputs.iter_mut())
            .find(|output| output.id.as_deref() == Some(&id) && output.known != "full");
        match output {
            Some(output) => {
                *output = NoteSide {
                    derived: true,
                    ..full_side(note, fee_faucet, output.created_block)
                };
                true
            }
            None => false,
        }
    }

    /// Give the last rejected transaction the reason its caller recognized in the executor's
    /// error.
    pub fn explain(&self, label: &str, reason: &str) {
        let mut records = self.log.lock();
        if let Some(record) = records.entries.back_mut().map(|entry| &mut entry.record)
            && record.kind == "rejected"
            && record.label == label
        {
            record.rejection = Some(reason.to_owned());
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    const SAMPLE_ROLES: [&str; ROLE_COUNT] = [
        "originator",
        "creditor",
        "investor",
        "borrower",
        "authority",
        "holder",
        "recovery",
    ];

    pub(crate) fn register_sample_roles(log: &Log) {
        log.register_roles(SAMPLE_ROLES.map(|role| (role, format!("0x{role}"))));
    }

    /// A record of `kind` for `account` in step `step`, with one private note on each side.
    pub(crate) fn sample(step: u64, kind: &'static str, account: &str) -> TxRecord {
        let private = |id: &str| NoteSide {
            id: Some(id.to_owned()),
            nullifier: Some(format!("nullifier-of-{id}")),
            note_type: Some("private"),
            script: Some("P2ID"),
            script_root: Some("0xroot".into()),
            sender: Some(account.to_owned()),
            tag: Some(7),
            recipient_digest: Some("0xrecipient".into()),
            assets: Some(vec![NoteAsset {
                asset: "token",
                faucet: "0xfaucet".into(),
                amount: Some("1000".into()),
                value: None,
            }]),
            attachments: Some(vec![Attachment {
                scheme: 3,
                words: Some(vec!["0xword".into()]),
            }]),
            fee: false,
            network: false,
            created_block: Some(11),
            known: "full",
            derived: false,
        };
        let state = |commitment: &str, nonce| AccountState {
            commitment: commitment.to_owned(),
            nonce: Some(nonce),
            vault_root: Some("0xvault".into()),
            storage_commitment: Some("0xstorage".into()),
        };
        TxRecord {
            step,
            seq: 4,
            action: "pay".into(),
            label: "holder-sends-payment".into(),
            kind,
            source: "executed",
            id: (kind != "rejected").then(|| "0xtx".into()),
            block: (kind != "rejected").then_some(12),
            reference_block: Some(10),
            expiration_block: Some(30),
            committed_at: 1_700_000_000,
            account: AccountSide {
                id: account.to_owned(),
                public: false,
                new: Some(false),
                before: Some(state("0xbefore", 1)),
                after: (kind != "rejected").then(|| state("0xafter", 2)),
                vault: Some(vec![VaultChange {
                    asset: "token",
                    faucet: "0xfaucet".into(),
                    before: Some("1000".into()),
                    after: None,
                }]),
                details: "full",
            },
            inputs: vec![private("0xin")],
            omitted_inputs: None,
            outputs: vec![private("0xout")],
            foreign_accounts: vec!["0xfaucet".into()],
            proof: Some(Proof {
                local: true,
                millis: Some(1500),
                cycles: 70_000,
            }),
            rejection: (kind == "rejected").then(|| "account is blocked".into()),
        }
    }

    #[test]
    fn block_outputs_stop_at_the_last_match_and_follow_header_order() -> anyhow::Result<()> {
        use miden_protocol::{
            note::{
                NoteAttachment, NoteAttachmentContent, NoteAttachmentScheme, NoteType,
                PartialNoteMetadata,
            },
            testing::account_id::ACCOUNT_ID_FEE_FAUCET,
            transaction::{PrivateOutputNote, PublicOutputNote},
        };

        let frame = Frame {
            seq: 1,
            action: "issue-bond",
            label: "issuer-issues-bond",
            fee_faucet: AccountId::try_from(ACCOUNT_ID_FEE_FAUCET)?,
        };
        let base = Note::mock_noop(Word::from([1u32; 4]));
        let tail = OutputNote::Private(PrivateOutputNote::new(
            *base.header(),
            base.attachments().clone(),
        )?);
        let (assets, metadata, recipient, _) = base.into_parts();
        let public = OutputNote::Public(PublicOutputNote::new(Note::new(
            assets.clone(),
            PartialNoteMetadata::new(metadata.sender(), NoteType::Public),
            recipient.clone(),
        ))?);
        let contents = Word::from([42u32; 4]);
        let private = Note::with_attachments(
            assets,
            metadata.into_partial_metadata(),
            recipient,
            NoteAttachments::new(vec![NoteAttachment::new(
                NoteAttachmentScheme::new(1)?,
                NoteAttachmentContent::new(vec![contents])?,
            )])?,
        );
        let private = OutputNote::Private(PrivateOutputNote::new(
            *private.header(),
            private.attachments().clone(),
        )?);
        let body = [&public, &private, &tail];
        let mut visited = 0;
        frame.block_outputs(
            std::slice::from_ref(private.header()),
            body.into_iter().inspect(|_| visited += 1),
            81,
        );
        assert_eq!(
            visited, 2,
            "read beyond the transaction's last matching output"
        );
        assert!(
            frame
                .block_outputs(
                    &[],
                    body.into_iter()
                        .inspect(|_| panic!("read an output for an empty header")),
                    81
                )
                .is_empty()
        );

        let missing = Note::mock_noop(Word::from([2u32; 4]));
        let headers = [*private.header(), *missing.header(), *public.header()];
        let sides = frame.block_outputs(&headers, body.into_iter(), 81);
        assert_eq!(
            sides.iter().map(|side| side.id.clone()).collect::<Vec<_>>(),
            headers.map(|header| Some(header.id().to_hex()))
        );
        assert_eq!(
            sides.iter().map(|side| side.known).collect::<Vec<_>>(),
            ["header", "header", "full"]
        );
        assert_eq!(
            sides[0].attachments.as_ref().unwrap()[0].words,
            Some(vec![contents.to_hex()])
        );
        assert!(sides[1].assets.is_none());
        Ok(())
    }

    #[test]
    fn rejected_requests_omit_inputs_above_the_protocol_limit() -> anyhow::Result<()> {
        use miden_protocol::testing::{
            account_id::{ACCOUNT_ID_FEE_FAUCET, ACCOUNT_ID_SENDER},
            noop_auth_component::NoopAuthComponent,
        };
        use miden_standards::testing::mock_account::MockAccountExt;

        let frame = Frame {
            seq: 2,
            action: "claim",
            label: "receiver-claims-notes",
            fee_faucet: AccountId::try_from(ACCOUNT_ID_FEE_FAUCET)?,
        };
        let account = Account::mock(ACCOUNT_ID_SENDER, [NoopAuthComponent]);
        for (count, omitted) in [
            (0, None),
            (MAX_INPUT_NOTES_PER_TX, None),
            (MAX_INPUT_NOTES_PER_TX + 1, Some(MAX_INPUT_NOTES_PER_TX + 1)),
        ] {
            let mut captures = 0;
            let pending = Pending {
                inputs: Pending::capture_inputs(count, || {
                    captures += 1;
                    Vec::new()
                }),
                scripts: BTreeMap::new(),
                foreign: Vec::new(),
            };
            let record = frame.rejected(9, account.id(), Some(&account), &pending, "declined");
            assert_eq!(captures, usize::from(omitted.is_none()));
            assert!(record.inputs.is_empty());
            assert_eq!(record.omitted_inputs, omitted);
            assert_eq!(record.rejection.as_deref(), Some("declined"));
            assert_eq!(record.account.id, account.id().to_hex());
            assert_eq!(record.account.before, Some(state_of(&account)));
            let value = serde_json::to_value(record)?;
            assert_eq!(
                value.get("omittedInputs").and_then(|value| value.as_u64()),
                omitted.map(|count| count as u64)
            );
        }
        Ok(())
    }

    #[test]
    fn request_capture_keeps_full_inputs_and_bounded_output_scripts() -> anyhow::Result<()> {
        use miden_client::transaction::TransactionRequestBuilder;
        use miden_protocol::testing::account_id::ACCOUNT_ID_FEE_FAUCET;

        let note = Note::mock_noop(Word::empty());
        let own = Note::mock_noop(Word::from([1u32; 4]));
        let expected = Note::mock_noop(Word::from([2u32; 4]));
        let request = TransactionRequestBuilder::new()
            .input_notes([(note.clone(), None)])
            .own_output_notes([own.clone()])
            .expected_output_recipients([expected.recipient().clone()])
            .build()?;
        let pending = Pending::of(&request);
        assert_eq!(
            pending.scripts,
            BTreeMap::from([
                (own.recipient().digest(), own.script().root()),
                (expected.recipient().digest(), expected.script().root()),
            ])
        );
        let frame = Frame {
            seq: 2,
            action: "claim",
            label: "receiver-claims-notes",
            fee_faucet: AccountId::try_from(ACCOUNT_ID_FEE_FAUCET)?,
        };
        let record = frame.rejected(9, note.metadata().sender(), None, &pending, "declined");
        assert_eq!(record.omitted_inputs, None);
        assert_eq!(record.inputs, [full_side(&note, frame.fee_faucet, None)]);

        for (count, captured) in [
            (0, 0),
            (MAX_OUTPUT_NOTES_PER_TX, MAX_OUTPUT_NOTES_PER_TX),
            (MAX_OUTPUT_NOTES_PER_TX + 1, MAX_OUTPUT_NOTES_PER_TX),
        ] {
            let mut visits = 0;
            Pending::capture_scripts((0..count).map(|_| {
                visits += 1;
                own.recipient()
            }));
            assert_eq!(visits, captured);
        }
        Ok(())
    }

    /// A wallet consumes a public P2ID note on the protocol's in-process chain, and the record
    /// says what the transaction consumed, changed and created.
    #[tokio::test]
    async fn an_executed_transaction_becomes_a_record() -> anyhow::Result<()> {
        use miden_protocol::{
            account::auth::AuthScheme,
            asset::FungibleAsset,
            note::NoteType,
            testing::account_id::{ACCOUNT_ID_FEE_FAUCET, ACCOUNT_ID_PUBLIC_FUNGIBLE_FAUCET},
        };
        use miden_testing::{Auth, MockChain};

        let fee_faucet = AccountId::try_from(ACCOUNT_ID_FEE_FAUCET)?;
        let token_faucet = AccountId::try_from(ACCOUNT_ID_PUBLIC_FUNGIBLE_FAUCET)?;
        let fees = Asset::from(FungibleAsset::new(fee_faucet, 1_000_000)?);
        let auth = || Auth::BasicAuth {
            auth_scheme: AuthScheme::Falcon512Eidos,
        };
        let mut builder = MockChain::builder().verification_base_fee(500);
        let sender = builder.add_existing_wallet_with_assets(auth(), [fees])?;
        let receiver = builder.add_existing_wallet_with_assets(auth(), [fees])?;
        let payment = Asset::from(FungibleAsset::new(token_faucet, 250)?);
        let note =
            builder.add_p2id_note(sender.id(), receiver.id(), &[payment], NoteType::Public)?;
        let chain = builder.build()?;
        let tx = chain
            .build_transaction(receiver.id())
            .authenticated_input_note(note.id())
            .native_fee_auth_args()
            .build()?
            .execute()
            .await?;

        let frame = Frame {
            seq: 2,
            action: "claim",
            label: "receiver-claims-notes",
            fee_faucet,
        };
        let record = frame.executed(9, &tx, &BTreeMap::new(), 5);
        println!("{}", serde_json::to_string_pretty(&record)?);

        assert_eq!((record.step, record.seq, record.kind), (9, 2, "own"));
        assert_eq!(record.source, "executed");
        assert_eq!(record.id, Some(tx.id().to_string()));
        assert_eq!(record.block, Some(5));
        assert_eq!(
            record.expiration_block,
            Some(tx.expiration_block_num().as_u32())
        );

        let account = &record.account;
        assert_eq!(account.id, receiver.id().to_hex());
        assert_eq!((account.details, account.new), ("full", Some(false)));
        let (before, after) = (
            account.before.clone().unwrap(),
            account.after.clone().unwrap(),
        );
        assert_eq!(before.commitment, receiver.to_commitment().to_hex());
        assert_eq!(
            after.commitment,
            tx.final_account().to_commitment().to_hex()
        );
        assert_eq!(after.nonce, before.nonce.map(|nonce| nonce + 1));
        assert_ne!(before.vault_root, after.vault_root);
        // the wallet received the payment and paid the fee from what it held
        let vault = account.vault.clone().unwrap();
        let token = vault.iter().find(|change| change.asset == "token").unwrap();
        assert_eq!(token.faucet, token_faucet.to_hex());
        assert_eq!(
            (token.before.as_deref(), token.after.as_deref()),
            (None, Some("250"))
        );
        let fee = vault.iter().find(|change| change.asset == "fee").unwrap();
        assert_eq!(fee.before.as_deref(), Some("1000000"));
        let paid = 1_000_000 - fee.after.as_deref().unwrap().parse::<u64>()?;
        assert!(paid > 0);

        let [input] = &record.inputs[..] else {
            panic!("the transaction consumed one note");
        };
        assert_eq!(input.id, Some(note.id().to_hex()));
        assert_eq!(input.nullifier, Some(note.nullifier().to_string()));
        assert_eq!((input.script, input.known), (Some("P2ID"), "full"));
        assert_eq!(input.note_type, Some("public"));
        assert_eq!(input.sender, Some(sender.id().to_hex()));
        assert_eq!(
            input.assets,
            Some(vec![NoteAsset {
                asset: "token",
                faucet: token_faucet.to_hex(),
                amount: Some("250".into()),
                value: None,
            }])
        );
        assert!(!input.fee && !input.network);

        // the only note the transaction created pays its fee
        let [output] = &record.outputs[..] else {
            panic!("the transaction created one note");
        };
        assert!(output.fee);
        assert_eq!(output.created_block, Some(5));
        assert_eq!(
            output.assets.as_ref().unwrap()[0],
            NoteAsset {
                asset: "fee",
                faucet: fee_faucet.to_hex(),
                amount: Some(paid.to_string()),
                value: None,
            }
        );

        // the chain's wallets are public, so anyone reads the same from the chain
        assert!(account.public);
        let public = record.public().unwrap();
        assert_eq!(public.source, "block");
        assert_eq!(public.account, record.account);
        assert_eq!(public.inputs, record.inputs);
        assert_eq!(public.outputs, record.outputs);

        // A note a block gave as a header is filled in from the note the party derives.
        let mut records = Records::default();
        let log = records.log();
        register_sample_roles(&log);
        let mut read = record.clone();
        read.step = 1;
        read.kind = "network";
        read.account.id = "0xholder".into();
        read.outputs = vec![header_side(note.header(), Some(5))];
        records.set_step(1, Some("borrower"));
        log.push(read);
        for step in 2..=KEEP as u64 + 1 {
            log.push(sample(step, "rejected", "0xother"));
        }
        assert_eq!(log.all()[0].step, 2);
        assert!(records.reveal(&note, fee_faucet));
        log.with_records(|records| {
            let holder = records.for_role("holder", "0xholder");
            assert_eq!(holder, records.for_role("borrower", "0xborrower"));
            assert_eq!(records.public(), [holder[0].public().unwrap()]);
            let revealed = &holder[0].outputs[0];
            assert_eq!((revealed.known, revealed.derived), ("full", true));
            assert_eq!(revealed.created_block, Some(5));
            assert_eq!(revealed.script, Some("P2ID"));
            assert_eq!(revealed.assets, input.assets);
        });
        // a note that is known already, or that no record holds, is left alone
        assert!(!records.reveal(&note, fee_faucet));
        Ok(())
    }

    #[test]
    fn a_record_serializes_in_camel_case_with_every_field() {
        let value = serde_json::to_value(sample(3, "own", "0xholder")).unwrap();
        let keys = |value: &serde_json::Value| -> Vec<String> {
            value.as_object().unwrap().keys().cloned().collect()
        };
        assert_eq!(
            keys(&value),
            [
                "account",
                "action",
                "block",
                "committedAt",
                "expirationBlock",
                "foreignAccounts",
                "id",
                "inputs",
                "kind",
                "label",
                "outputs",
                "proof",
                "referenceBlock",
                "rejection",
                "seq",
                "source",
                "step",
            ]
        );
        assert_eq!(
            keys(&value["account"]),
            ["after", "before", "details", "id", "new", "public", "vault"]
        );
        assert_eq!(
            keys(&value["account"]["before"]),
            ["commitment", "nonce", "storageCommitment", "vaultRoot"]
        );
        assert_eq!(
            value["account"]["vault"][0],
            serde_json::json!({
                "asset": "token", "faucet": "0xfaucet", "before": "1000", "after": null,
            })
        );
        assert_eq!(
            keys(&value["outputs"][0]),
            [
                "assets",
                "attachments",
                "createdBlock",
                "derived",
                "fee",
                "id",
                "known",
                "network",
                "noteType",
                "nullifier",
                "recipientDigest",
                "script",
                "scriptRoot",
                "sender",
                "tag",
            ]
        );
        assert_eq!(
            value["proof"],
            serde_json::json!({"local": true, "millis": 1500, "cycles": 70_000})
        );
        assert_eq!(value["rejection"], serde_json::Value::Null);
    }

    #[test]
    fn the_public_form_of_a_private_transaction_holds_what_a_block_holds() {
        let public = sample(3, "own", "0xholder").public().unwrap();
        assert_eq!(public.source, "block");
        assert_eq!(public.account.details, "commitments");
        assert_eq!(public.account.vault, None);
        let before = public.account.before.unwrap();
        assert_eq!(before.commitment, "0xbefore");
        assert_eq!((before.nonce, before.vault_root), (None, None));
        assert_eq!(
            public.inputs,
            [NoteSide {
                nullifier: Some("nullifier-of-0xin".into()),
                known: "nullifier",
                ..NoteSide::default()
            }]
        );
        let output = &public.outputs[0];
        assert_eq!(output.known, "header");
        assert_eq!(output.id.as_deref(), Some("0xout"));
        assert_eq!(
            (&output.assets, &output.script, &output.nullifier),
            (&None, &None, &None)
        );
        // the attachment of a private note is on-chain
        assert!(output.attachments.is_some());
        assert!(public.foreign_accounts.is_empty());
        assert_eq!((public.proof, public.reference_block), (None, None));

        // a transaction that never executed is not on the chain at all
        assert_eq!(sample(3, "rejected", "0xholder").public(), None);
    }

    #[test]
    fn the_log_keeps_the_newest_records_and_explains_a_rejection() {
        let records = Records::default();
        register_sample_roles(&records.log);
        for step in 0..KEEP as u64 + 5 {
            records.log.push(sample(step, "own", "0xholder"));
        }
        let kept = records.log().all();
        assert_eq!(kept.len(), KEEP);
        assert_eq!(kept[0].step, 5);

        records.log.push(sample(300, "rejected", "0xholder"));
        records.explain("another-label", "not this one");
        let last = records.log().all().pop().unwrap();
        assert_eq!(last.rejection.as_deref(), Some("account is blocked"));
        records.explain("holder-sends-payment", "exceeds the unrestricted balance");
        let last = records.log().all().pop().unwrap();
        assert_eq!(
            last.rejection.as_deref(),
            Some("exceeds the unrestricted balance")
        );
        // a confirmed transaction takes no reason
        records.log.push(sample(301, "own", "0xholder"));
        records.explain("holder-sends-payment", "late");
        assert_eq!(records.log().all().pop().unwrap().rejection, None);

        for step in 302..302 + KEEP as u64 {
            records.log.push(sample(step, "rejected", "0xother"));
        }
        records.log.with_records(|retained| {
            assert_eq!(retained.iter().next().unwrap().step, 302);
            assert_eq!(retained.for_role("holder", "0xholder")[1], last);
            assert!(retained.public().iter().all(|tx| tx.step != 300));
        });
    }

    #[test]
    fn shared_retention_is_bounded_by_the_union_of_the_windows() {
        let log = Log::default();
        register_sample_roles(&log);
        let accounts = SAMPLE_ROLES.map(|role| (role, format!("0x{role}")));
        let mut step = 0;
        let mut append = |count, kind, account: &str| {
            for _ in 0..count {
                step += 1;
                log.push(sample(step, kind, account));
            }
        };
        for (_, account) in &accounts {
            append(SHOWN, "rejected", account);
        }
        append(SHOWN, "own", "0xfaucet");
        append(KEEP, "rejected", "0xother");

        let bound = KEEP + (ROLE_COUNT + 1) * SHOWN;
        log.with_records(|records| {
            assert_eq!(records.entries.len(), bound);
            assert_eq!(records.public().len(), SHOWN);
            for (role, account) in &accounts {
                assert_eq!(records.for_role(role, account).len(), SHOWN);
            }
            assert_eq!(
                records.iter().map(|record| record.step).collect::<Vec<_>>(),
                ((bound - KEEP + 1) as u64..=bound as u64).collect::<Vec<_>>()
            );
        });
        log.push(sample(step + 1, "rejected", "0xother"));
        assert_eq!(log.lock().entries.len(), bound);
    }

    #[test]
    fn an_old_record_is_evicted_when_its_last_history_membership_expires() {
        let mut records = Records::default();
        let log = records.log();
        register_sample_roles(&log);
        records.set_step(1, Some("borrower"));
        log.push(sample(1, "network", "0xholder"));
        records.set_step(0, None);
        let mut step = 1;
        let mut append = |count, kind, account: &str| {
            for _ in 0..count {
                step += 1;
                log.push(sample(step, kind, account));
            }
        };
        let first = || log.lock().entries.front().unwrap().record.step;

        append(KEEP, "rejected", "0xother");
        assert_eq!(log.all()[0].step, 2);
        assert_eq!(first(), 1);
        append(SHOWN, "rejected", "0xholder");
        assert_eq!(first(), 1);
        append(SHOWN, "rejected", "0xborrower");
        assert_eq!(first(), 1);
        log.with_records(|records| {
            for role in ["holder", "borrower"] {
                assert!(
                    records
                        .for_role(role, &format!("0x{role}"))
                        .iter()
                        .all(|record| record.step != 1)
                );
            }
            assert_eq!(records.public()[0].step, 1);
        });
        append(SHOWN, "own", "0xfaucet");
        assert_ne!(first(), 1);
    }
}
