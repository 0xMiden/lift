//! A lending pool that takes a bond as collateral and lets it go only by its rules.
//!
//! This is not part of the demo. It shows that the rules of a pool can be the pool's code
//! instead of its operator's promise. The pool's account has no procedure that moves an
//! arbitrary asset out of its vault. A bond leaves it only through
//! `collateral_pool.masm`: to its depositor for the loan and the fee before the deadline,
//! and to whoever pays for it from the deadline on.
//!
//! [`Pledge`] is what the depositor and the pool agree on, and [`Release`] what a redemption or
//! a purchase pays. Each derives its notes, as [`drex_credit::sale::BondSale`] does for a sale.

use std::sync::LazyLock;

use anyhow::{Context, Result, ensure};
use miden_protocol::account::component::AccountComponentMetadata;
use miden_protocol::account::{
    Account, AccountComponent, AccountId, StorageMapKey, StorageSlot, StorageSlotName,
};
use miden_protocol::asset::{Asset, AssetAmount, AssetId, FungibleAsset, NonFungibleAsset};
use miden_protocol::note::{
    Note, NoteAssets, NoteRecipient, NoteScript, NoteStorage, NoteTag, NoteType,
    PartialNoteMetadata,
};
use miden_protocol::{Felt, Hasher, Word};
use miden_standards::code_builder::CodeBuilder;
use miden_standards::note::P2idNoteStorage;

/// The name of the pool's component, which is also the path of its module.
const COMPONENT: &str = "drex::credit::collateral_pool";

const POOL_CODE: &str = include_str!("collateral_pool.masm");

pub const ERR_ONLY_DEPOSITOR_BEFORE_DEADLINE: &str =
    "before the deadline the bond goes only to its depositor";
pub const ERR_REDEMPTION_UNDERPAID: &str = "the redemption pays less than the loan and the fee";
pub const ERR_NO_DEAL: &str = "the pool holds no deal for this bond";
pub const ERR_FUNGIBLE_COLLATERAL: &str = "collateral must be a non-fungible asset";
pub const ERR_LOAN_CURRENCY: &str = "the pledge requests a different loan currency";

fn slot(name: &str) -> StorageSlotName {
    StorageSlotName::new(format!("{COMPONENT}::{name}")).expect("the slot name should be valid")
}

/// A note script that calls a procedure of the pool.
fn note_script(code: &str) -> NoteScript {
    CodeBuilder::default()
        .with_linked_module(COMPONENT, POOL_CODE)
        .expect("the pool's code should compile")
        .compile_note_script(code)
        .expect("the note script should compile")
}

static DEPOSIT_SCRIPT: LazyLock<NoteScript> =
    LazyLock::new(|| note_script(include_str!("collateral_deposit.masm")));

static RELEASE_SCRIPT: LazyLock<NoteScript> =
    LazyLock::new(|| note_script(include_str!("collateral_release.masm")));

/// The component that makes an account a collateral pool lending the stablecoin of
/// `stablecoin_faucet_id`. The account needs an auth component and nothing else: with the
/// basic wallet next to it, its assets could leave past the pool's rules.
pub fn component(stablecoin_faucet_id: AccountId) -> Result<AccountComponent> {
    let code = CodeBuilder::default().compile_component_code(COMPONENT, POOL_CODE)?;
    Ok(AccountComponent::new(
        code,
        vec![
            StorageSlot::with_empty_map(slot("deals")),
            StorageSlot::with_value(
                slot("currency"),
                AssetId::new_fungible(stablecoin_faucet_id).to_word(),
            ),
        ],
        AccountComponentMetadata::new(COMPONENT),
    )?)
}

/// What a pool recorded when it took a bond.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Deal {
    pub depositor: AccountId,
    /// The first block from which the pool may sell the bond.
    pub deadline: u32,
    pub redemption: AssetAmount,
}

/// The deal under which `pool` holds `bond`, if any. Only the pool's operator can call this:
/// the account is private, so the chain holds a commitment to its storage and nothing else.
pub fn deal(pool: &Account, bond: NonFungibleAsset) -> Result<Option<Deal>> {
    let key = StorageMapKey::new(Asset::from(bond).to_id_word());
    let entry = pool.storage().get_map_item(&slot("deals"), key)?;
    if entry == Word::empty() {
        return Ok(None);
    }
    Ok(Some(Deal {
        depositor: AccountId::try_from_elements(entry[0], entry[1])?,
        deadline: u32::try_from(entry[2].as_canonical_u64()).context("the deadline is a block")?,
        redemption: AssetAmount::try_from(entry[3])?,
    }))
}

fn stablecoins(faucet: AccountId, amount: AssetAmount) -> Result<Asset> {
    Ok(FungibleAsset::new(faucet, amount.as_u64())?.into())
}

fn serial_number(salt: Word, domain: u32) -> Word {
    Hasher::hash_double_word(&[salt, Word::from([domain, 0, 0, 0])])
}

/// A private note that `sender` creates.
fn private_note(
    sender: AccountId,
    tag: NoteTag,
    asset: Asset,
    recipient: NoteRecipient,
) -> Result<Note> {
    let metadata = PartialNoteMetadata::new(sender, NoteType::Private).with_tag(tag);
    Ok(Note::new(
        NoteAssets::new(vec![asset])?,
        metadata,
        recipient,
    ))
}

/// What a depositor and a pool agree on. Both derive the notes of the deposit from it.
#[derive(Clone, Copy, Debug)]
pub struct Pledge {
    pub depositor: AccountId,
    pub pool: AccountId,
    pub bond: NonFungibleAsset,
    pub stablecoin_faucet_id: AccountId,
    /// What the pool pays the depositor when it takes the bond.
    pub loan: AssetAmount,
    /// What the depositor pays to take the bond back: the loan and the pool's fee.
    pub redemption: AssetAmount,
    /// Last block that may include the loan. Once this height is reached the depositor can
    /// reclaim an unfilled note.
    pub accept_by: u32,
    /// Until this block, the pool returns the bond only to the depositor.
    pub deadline: u32,
    pub salt: Word,
}

impl Pledge {
    fn loan_recipient(&self) -> NoteRecipient {
        P2idNoteStorage::new(self.depositor).into_recipient(serial_number(self.salt, 1))
    }

    fn loan_tag(&self) -> NoteTag {
        NoteTag::with_account_target(self.depositor)
    }

    /// The pool can fill this note through `accept_by`. The depositor can then reclaim it.
    pub fn deposit_note(&self) -> Result<Note> {
        ensure!(
            self.accept_by < self.deadline,
            "the pledge must expire before the redemption deadline"
        );
        let mut storage = vec![
            Felt::try_from(self.loan.as_u64())?,
            Felt::try_from(self.redemption.as_u64())?,
            Felt::from(self.deadline),
            Felt::from(self.loan_tag()),
        ];
        storage.extend(self.loan_recipient().digest());
        storage.extend(AssetId::new_fungible(self.stablecoin_faucet_id).to_word());
        storage.extend([
            self.pool.suffix(),
            self.pool.prefix().as_felt(),
            self.accept_by.into(),
        ]);
        let recipient = NoteRecipient::new(
            serial_number(self.salt, 0),
            DEPOSIT_SCRIPT.clone(),
            NoteStorage::new(storage)?,
        );
        private_note(
            self.depositor,
            NoteTag::with_account_target(self.pool),
            self.bond.into(),
            recipient,
        )
    }

    /// The private P2ID note in which the pool pays the loan, as both parties expect it before
    /// it is on-chain. It holds the stablecoin, so its on-chain ID includes what the
    /// stablecoin's send policy attached (see [`drex_credit::terms::sealed`]).
    pub fn expected_loan_note(&self) -> Result<Note> {
        private_note(
            self.pool,
            self.loan_tag(),
            stablecoins(self.stablecoin_faucet_id, self.loan)?,
            self.loan_recipient(),
        )
    }
}

/// A payment to a pool for a bond it holds: the depositor's redemption, or a purchase once the
/// deadline has passed.
#[derive(Clone, Copy, Debug)]
pub struct Release {
    pub payer: AccountId,
    pub pool: AccountId,
    pub bond: NonFungibleAsset,
    pub stablecoin_faucet_id: AccountId,
    pub payment: AssetAmount,
    pub salt: Word,
}

impl Release {
    fn return_serial_number(&self) -> Word {
        serial_number(self.salt, 1)
    }

    fn return_tag(&self) -> NoteTag {
        NoteTag::with_account_target(self.payer)
    }

    /// The private note in which the payer offers the payment for the bond.
    pub fn release_note(&self) -> Result<Note> {
        let mut storage = Asset::from(self.bond).to_id_word().to_vec();
        storage.extend(self.return_serial_number());
        storage.push(Felt::from(self.return_tag()));
        let recipient = NoteRecipient::new(
            serial_number(self.salt, 0),
            RELEASE_SCRIPT.clone(),
            NoteStorage::new(storage)?,
        );
        private_note(
            self.payer,
            NoteTag::with_account_target(self.pool),
            stablecoins(self.stablecoin_faucet_id, self.payment)?,
            recipient,
        )
    }

    /// The private P2ID note in which the pool sends the bond to the payer, before the bond
    /// faucet's send policy attached the note's details for the originator.
    pub fn expected_return_note(&self) -> Result<Note> {
        private_note(
            self.pool,
            self.return_tag(),
            self.bond.into(),
            P2idNoteStorage::new(self.payer).into_recipient(self.return_serial_number()),
        )
    }
}
