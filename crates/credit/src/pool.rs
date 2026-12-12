//! A lending pool that takes a bond as collateral and lets it go only by its rules.
//!
//! The pool is a public network account: nobody holds a key for it. The network executes the
//! notes addressed to it, its auth component admits only the note scripts of this module (and
//! P2ID, which funds it), and its rules are its code (`asm/collateral_pool.masm`). The account
//! has no procedure that moves an arbitrary asset out of its vault. A bond leaves it only to
//! its depositor for the loan and the fee before the deadline, and to whoever pays that amount
//! from the deadline on.
//!
//! The pool sets the terms ([`PoolTerms`]), at its creation. Anyone funds it
//! ([`funding_note`]). [`Pledge`] is what a depositor asks the pool for, and [`Release`] what a
//! redemption or a purchase pays. Each derives its notes, as [`crate::sale::BondSale`] does for
//! a sale. Every note of this module is public: a note addressed to a network account has to
//! be, and the network executes without an encryption seed, so the pool cannot seal a private
//! note of a token whose faucet attaches the note's details for its authority.

use std::sync::LazyLock;

use anyhow::{Context, Result, ensure};
use miden_protocol::account::component::AccountComponentMetadata;
use miden_protocol::account::{
    Account, AccountBuilder, AccountComponent, AccountId, AccountType, StorageMapKey, StorageSlot,
    StorageSlotContent, StorageSlotName,
};
use miden_protocol::asset::{Asset, AssetAmount, AssetId, FungibleAsset, NonFungibleAsset};
use miden_protocol::note::{
    Note, NoteAssets, NoteAttachment, NoteAttachments, NoteRecipient, NoteScript, NoteScriptRoot,
    NoteStorage, NoteTag, NoteType, PartialNoteMetadata,
};
use miden_protocol::{Felt, Hasher, Word};
use miden_standards::account::auth::AuthNetworkAccount;
use miden_standards::code_builder::CodeBuilder;
use miden_standards::note::{
    FeeSponsorshipNote, NetworkAccountTarget, NoteExecutionHint, P2idNote, P2idNoteStorage,
};
use miden_standards::tx_script::ExpirationTransactionScript;

use crate::faucets::zero_fee_policy;

/// The name of the pool's component, which is also the path of its module.
const COMPONENT: &str = "drex::credit::collateral_pool";

const POOL_CODE: &str = include_str!("../asm/collateral_pool.masm");

/// One hundred percent in basis points, `BASIS_POINTS` in `asm/collateral_pool.masm`.
pub const BASIS_POINTS: u16 = 10_000;

pub const ERR_ONLY_DEPOSITOR_BEFORE_DEADLINE: &str =
    "before the deadline the bond goes only to its depositor";
pub const ERR_REDEMPTION_UNDERPAID: &str = "the payment is less than the loan and the fee";
pub const ERR_NO_DEAL: &str = "the pool holds no deal for this bond";
pub const ERR_FUNGIBLE_COLLATERAL: &str = "collateral must be a non-fungible asset";
pub const ERR_COLLATERAL_FAUCET: &str = "the pool takes only bonds of its collateral faucet";
pub const ERR_LOAN_CURRENCY: &str = "the pledge requests a different loan currency";
pub const ERR_LOAN_ABOVE_MAX: &str =
    "the pledge requests more than the pool lends against one bond";
pub const ERR_BOND_ALREADY_PLEDGED: &str = "the pool already holds this bond under a deal";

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
    LazyLock::new(|| note_script(include_str!("../asm/collateral_deposit.masm")));

static RELEASE_SCRIPT: LazyLock<NoteScript> =
    LazyLock::new(|| note_script(include_str!("../asm/collateral_release.masm")));

/// The root of the script of a [`Pledge::deposit_note`].
pub fn deposit_script_root() -> NoteScriptRoot {
    DEPOSIT_SCRIPT.root()
}

/// The root of the script of a [`Release::release_note`].
pub fn release_script_root() -> NoteScriptRoot {
    RELEASE_SCRIPT.root()
}

// THE POOL
// ================================================================================================

/// What a pool decides at its creation. Its code applies these to every deal, and nobody can
/// change them afterwards.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PoolTerms {
    /// The stablecoin the pool lends and is paid in.
    pub stablecoin_faucet_id: AccountId,
    /// The faucet whose bonds the pool takes as collateral.
    pub collateral_faucet_id: AccountId,
    /// How many blocks after the loan the depositor alone may redeem the bond.
    pub term: u32,
    /// The pool's fee on a loan, in basis points.
    pub fee: u16,
    /// The most the pool lends against one bond.
    pub max_loan: u32,
}

impl PoolTerms {
    fn validate(&self) -> Result<()> {
        ensure!(
            self.fee <= BASIS_POINTS,
            "the fee is at most {BASIS_POINTS} basis points"
        );
        ensure!(self.term > 0, "the term is at least one block");
        ensure!(self.max_loan > 0, "the pool must lend something");
        Ok(())
    }

    /// The pool's fee on `loan`, rounded down, as `compute_fee_amount` computes it.
    pub fn fee_amount(&self, loan: AssetAmount) -> Result<AssetAmount> {
        let fee = u128::from(loan.as_u64()) * u128::from(self.fee) / u128::from(BASIS_POINTS);
        Ok(AssetAmount::new(u64::try_from(fee)?)?)
    }

    /// What takes a bond out of the pool that it lent `loan` against: the loan and the fee.
    pub fn redemption(&self, loan: AssetAmount) -> Result<AssetAmount> {
        let total = loan
            .as_u64()
            .checked_add(self.fee_amount(loan)?.as_u64())
            .context("the redemption amount overflows")?;
        Ok(AssetAmount::new(total)?)
    }

    /// The pool's terms, from the account's public storage.
    pub fn of(pool: &Account) -> Result<Self> {
        let storage = pool.storage();
        let currency = storage.get_item(&slot("currency"))?;
        let collateral = storage.get_item(&slot("collateral"))?;
        let terms = storage.get_item(&slot("terms"))?;
        let number = |felt: Felt| u32::try_from(felt.as_canonical_u64());
        Ok(Self {
            stablecoin_faucet_id: AssetId::try_from(currency)
                .context("the pool's currency is an asset ID")?
                .faucet_id(),
            collateral_faucet_id: AccountId::try_from_elements(collateral[0], collateral[1])?,
            term: number(terms[0]).context("the term is a number of blocks")?,
            fee: u16::try_from(terms[1].as_canonical_u64())
                .context("the fee is in basis points")?,
            max_loan: number(terms[2]).context("the highest loan")?,
        })
    }
}

/// The component that makes an account a collateral pool with these terms. The account needs
/// an auth component and nothing else: with the basic wallet next to it, its assets could
/// leave past the pool's rules.
pub fn component(terms: PoolTerms) -> Result<AccountComponent> {
    terms.validate()?;
    let code = CodeBuilder::default().compile_component_code(COMPONENT, POOL_CODE)?;
    let collateral = terms.collateral_faucet_id;
    Ok(AccountComponent::new(
        code,
        vec![
            StorageSlot::with_empty_map(slot("deals")),
            StorageSlot::with_value(
                slot("currency"),
                AssetId::new_fungible(terms.stablecoin_faucet_id).to_word(),
            ),
            StorageSlot::with_value(
                slot("collateral"),
                Word::from([
                    collateral.suffix(),
                    collateral.prefix().as_felt(),
                    Felt::ZERO,
                    Felt::ZERO,
                ]),
            ),
            StorageSlot::with_value(
                slot("terms"),
                Word::from([terms.term, u32::from(terms.fee), terms.max_loan, 0]),
            ),
        ],
        AccountComponentMetadata::new(COMPONENT),
    )?)
}

/// A new pool: a public network account with the pool's component and no key.
///
/// Its auth component admits deposit and release notes, P2ID notes, with which anyone funds the
/// pool, and fee sponsorship notes. It prices all of them at zero in the chain's fee asset, so
/// the pool pays the fees of the transactions the network executes against it out of its vault
/// (see [`crate::faucets::create_stablecoin_faucet`] for why the account must be a network
/// account). The only transaction script it admits is the one the network attaches to set the
/// expiration. It has no owner: nobody can change the allowlists or the fees.
pub fn create_pool(
    init_seed: [u8; 32],
    terms: PoolTerms,
    fee_faucet_id: AccountId,
) -> Result<Account> {
    let accepted = [deposit_script_root(), release_script_root()];
    // `custom` installs neither the basic wallet nor the note that reconfigures the account
    let auth = AuthNetworkAccount::custom(
        accepted
            .into_iter()
            .chain([P2idNote::script_root(), FeeSponsorshipNote::script_root()])
            .collect(),
        zero_fee_policy(accepted, fee_faucet_id),
    )?
    .with_allowed_tx_scripts([ExpirationTransactionScript::script_root()]);
    Ok(AccountBuilder::new(init_seed)
        .account_type(AccountType::Public)
        .with_components(auth)
        .with_component(component(terms)?)
        .build()?)
}

/// What a pool recorded when it took a bond.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Deal {
    pub depositor: AccountId,
    /// The first block from which anyone who pays the redemption amount takes the bond.
    pub deadline: u32,
    pub redemption: AssetAmount,
}

/// The deal under which `pool` holds `bond`, if any. The pool is a public account, so anyone
/// reads this from the chain.
pub fn deal(pool: &Account, bond: NonFungibleAsset) -> Result<Option<Deal>> {
    let key = StorageMapKey::new(Asset::from(bond).to_id_word());
    let entry = pool.storage().get_map_item(&slot("deals"), key)?;
    if entry == Word::empty() {
        return Ok(None);
    }
    Ok(Some(deal_of(entry)?))
}

fn deal_of(entry: Word) -> Result<Deal> {
    Ok(Deal {
        depositor: AccountId::try_from_elements(entry[0], entry[1])?,
        deadline: u32::try_from(entry[2].as_canonical_u64()).context("the deadline is a block")?,
        redemption: AssetAmount::try_from(entry[3])?,
    })
}

/// Every deal the pool holds a bond under, each with the bond's asset ID, from the account's
/// public storage. A bond in the pool's vault is under exactly one of these deals.
pub fn deals(pool: &Account) -> Result<Vec<(Word, Deal)>> {
    let slot = pool
        .storage()
        .get(&slot("deals"))
        .context("the account has no deals: it is not a collateral pool")?;
    let StorageSlotContent::Map(map) = slot.content() else {
        anyhow::bail!("the pool's deals are not a map");
    };
    map.entries()
        .filter(|(_, entry)| **entry != Word::empty())
        .map(|(key, entry)| Ok((Word::from(*key), deal_of(*entry)?)))
        .collect()
}

// NOTES
// ================================================================================================

fn stablecoins(faucet: AccountId, amount: AssetAmount) -> Result<Asset> {
    Ok(FungibleAsset::new(faucet, amount.as_u64())?.into())
}

fn serial_number(salt: Word, domain: u32) -> Word {
    Hasher::hash_double_word(&[salt, Word::from([domain, 0, 0, 0])])
}

/// A public note that `sender` addresses to the network account `pool`.
fn network_note(
    sender: AccountId,
    pool: AccountId,
    asset: Asset,
    recipient: NoteRecipient,
) -> Result<Note> {
    let metadata = PartialNoteMetadata::new(sender, NoteType::Public)
        .with_tag(NoteTag::with_account_target(pool));
    let target = NetworkAccountTarget::new(pool, NoteExecutionHint::Always)?;
    Ok(Note::with_attachments(
        NoteAssets::new(vec![asset])?,
        metadata,
        recipient,
        NoteAttachments::new(vec![NoteAttachment::from(target)])?,
    ))
}

/// The public P2ID note in which `pool` sends `asset` to `target`.
fn payout(pool: AccountId, target: AccountId, asset: Asset, serial_number: Word) -> Result<Note> {
    let metadata = PartialNoteMetadata::new(pool, NoteType::Public)
        .with_tag(NoteTag::with_account_target(target));
    Ok(Note::new(
        NoteAssets::new(vec![asset])?,
        metadata,
        P2idNoteStorage::new(target).into_recipient(serial_number),
    ))
}

/// The note with which `sender` gives `asset` to the pool, such as the stablecoins the pool
/// lends: a public P2ID note with the pool as its network target, so that the network executes
/// it. A P2ID note without that target stays on the chain, since nobody else can execute a
/// transaction of the pool.
pub fn funding_note(
    sender: AccountId,
    pool: AccountId,
    asset: Asset,
    serial_number: Word,
) -> Result<Note> {
    Ok(P2idNote::builder()
        .sender(sender)
        .target(pool)
        .asset(asset)
        .note_type(NoteType::Public)
        .serial_number(serial_number)
        .attachment(NetworkAccountTarget::new(pool, NoteExecutionHint::Always)?)
        .build()?
        .into())
}

/// What a depositor asks a pool for. The pool's terms decide the rest: the deadline and the
/// redemption amount (see [`PoolTerms`] and [`deal`]).
#[derive(Clone, Copy, Debug)]
pub struct Pledge {
    pub depositor: AccountId,
    pub pool: AccountId,
    pub bond: NonFungibleAsset,
    pub stablecoin_faucet_id: AccountId,
    /// What the pool pays the depositor when it takes the bond.
    pub loan: AssetAmount,
    /// Last block that may include the loan. Once this height is reached the depositor can
    /// reclaim an unfilled note.
    pub accept_by: u32,
    pub salt: Word,
}

impl Pledge {
    fn loan_serial_number(&self) -> Word {
        serial_number(self.salt, 1)
    }

    /// The note with which the depositor hands the bond to the pool. The network executes it
    /// against the pool through `accept_by`. The depositor can then reclaim it.
    pub fn deposit_note(&self) -> Result<Note> {
        let mut storage = vec![
            Felt::try_from(self.loan.as_u64())?,
            Felt::from(NoteTag::with_account_target(self.depositor)),
            self.pool.suffix(),
            self.pool.prefix().as_felt(),
        ];
        storage.extend(self.loan_serial_number());
        storage.extend(AssetId::new_fungible(self.stablecoin_faucet_id).to_word());
        storage.push(self.accept_by.into());
        let recipient = NoteRecipient::new(
            serial_number(self.salt, 0),
            DEPOSIT_SCRIPT.clone(),
            NoteStorage::new(storage)?,
        );
        network_note(self.depositor, self.pool, self.bond.into(), recipient)
    }

    /// The public P2ID note in which the pool pays the loan to the depositor.
    pub fn loan_note(&self) -> Result<Note> {
        payout(
            self.pool,
            self.depositor,
            stablecoins(self.stablecoin_faucet_id, self.loan)?,
            self.loan_serial_number(),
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
    /// At least the redemption amount of the bond's deal.
    pub payment: AssetAmount,
    /// Once the chain reaches this height, the payer can take back a payment the pool did not
    /// accept.
    pub reclaim_at: u32,
    pub salt: Word,
}

impl Release {
    fn return_serial_number(&self) -> Word {
        serial_number(self.salt, 1)
    }

    /// The note in which the payer offers the payment for the bond. The network executes it
    /// against the pool until `reclaim_at`.
    pub fn release_note(&self) -> Result<Note> {
        let mut storage = Asset::from(self.bond).to_id_word().to_vec();
        storage.extend(self.return_serial_number());
        storage.extend([
            Felt::from(NoteTag::with_account_target(self.payer)),
            self.pool.suffix(),
            self.pool.prefix().as_felt(),
            self.reclaim_at.into(),
        ]);
        let recipient = NoteRecipient::new(
            serial_number(self.salt, 0),
            RELEASE_SCRIPT.clone(),
            NoteStorage::new(storage)?,
        );
        network_note(
            self.payer,
            self.pool,
            stablecoins(self.stablecoin_faucet_id, self.payment)?,
            recipient,
        )
    }

    /// The public P2ID note in which the pool sends the bond to the payer.
    pub fn return_note(&self) -> Result<Note> {
        payout(
            self.pool,
            self.payer,
            self.bond.into(),
            self.return_serial_number(),
        )
    }
}
