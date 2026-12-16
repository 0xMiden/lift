//! SCD's per-CCB powers. A confiscation issues a new NFT in the same transaction.
//! The original loan and mint commitment stay unchanged throughout this chain.

use std::collections::HashSet;

use anyhow::{Result, ensure};
use miden_protocol::{
    Word,
    account::{Account, AccountId},
    asset::{Asset, NonFungibleAsset},
    note::{Note, NoteType},
    transaction::TransactionScript,
};
use miden_standards::{
    account::policies::{TokenRestriction, TokenRestrictionManager, TokenRestrictionStorage},
    code_builder::CodeBuilder,
    note::P2idNote,
};

use crate::faucets::bond_status;

/// Both transfer policies apply the standards' DEFAULT_EXPIRATION_BLOCK_DELTA. Before
/// confiscating, SCD waits out proofs that could have read the faucet before the freeze.
pub const TRANSFER_EXPIRATION: u32 = 20;

/// The current NFT and all earlier values of this loan, in issuance order. A confiscated
/// token can still be present in a vault and have asset status "issued".
#[derive(Clone, Debug)]
pub struct BondState {
    pub current: NonFungibleAsset,
    pub previous: Vec<Word>,
    pub frozen: bool,
    pub status: &'static str,
}

impl BondState {
    pub fn read(faucet: &Account, original: NonFungibleAsset) -> Result<Self> {
        ensure!(faucet.id() == original.faucet_id(), "wrong CCB faucet");
        let mut current = original;
        let mut previous = Vec::new();
        let mut seen = HashSet::new();
        loop {
            let value = current.to_value_word();
            let status = bond_status(faucet, value)?;
            ensure!(
                previous.is_empty() || status != "not issued",
                "missing replacement CCB"
            );
            let restriction = TokenRestrictionStorage::get_restriction(
                faucet.storage(),
                current.id().asset_class(),
            )?;
            let TokenRestriction::Confiscated { replacement_value } = restriction else {
                return Ok(Self {
                    current,
                    previous,
                    status,
                    frozen: restriction == TokenRestriction::Frozen,
                });
            };
            // Keep issuance order in `previous`. Allocate the cycle check only on the first link.
            if previous.is_empty() {
                seen.insert(value);
            }
            ensure!(seen.insert(replacement_value), "cyclic CCB replacements");
            previous.push(value);
            current = NonFungibleAsset::from_parts(faucet.id(), replacement_value);
        }
    }
}

/// A private delivery by the issuing faucet. Its own outputs have no tracking attachment,
/// so SCD must also give this note to its tracker before reading the block.
pub fn delivery(bond: NonFungibleAsset, fund: AccountId, serial: Word) -> Result<Note> {
    Ok(P2idNote::builder()
        .sender(bond.faucet_id())
        .target(fund)
        .assets([Asset::from(bond)])
        .note_type(NoteType::Private)
        .serial_number(serial)
        .build()?
        .into())
}

pub enum Control<'a> {
    Freeze,
    Unfreeze,
    Seize { salt: Word, delivery: &'a Note },
}

impl Control<'_> {
    /// The SCD signs this as a transaction of its AuthControlled faucet. Only a
    /// confiscation has an output, which the manager creates and the script seals.
    pub fn script(&self, bond: NonFungibleAsset) -> Result<TransactionScript> {
        let id = bond.id().asset_class();
        let (method, args) = match self {
            Self::Freeze => ("freeze", String::new()),
            Self::Unfreeze => ("unfreeze", String::new()),
            Self::Seize { salt, delivery } => {
                let next = TokenRestrictionManager::replacement_token(bond.faucet_id(), id, *salt);
                ensure!(
                    delivery.metadata().is_private()
                        && delivery.metadata().sender() == bond.faucet_id()
                        && delivery.assets().iter().copied().eq([Asset::from(next)]),
                    "wrong replacement delivery"
                );
                (
                    "confiscate",
                    format!(
                        "push.{} push.{} push.{} push.{salt}",
                        delivery.recipient().digest(),
                        delivery.metadata().note_type() as u8,
                        delivery.metadata().tag()
                    ),
                )
            }
        };
        let finish = if matches!(self, Self::Seize { .. }) {
            "exec.::miden::protocol::output_note::seal exec.::miden::core::sys::truncate_stack"
        } else {
            "drop drop"
        };
        Ok(CodeBuilder::default()
            .with_dynamically_linked_package(TokenRestrictionManager::code())?
            .compile_tx_script(format!(
                "@transaction_script
                 pub proc main
                    {args}
                    push.{} push.{}
                    call.::miden::standards::components::faucets::policies::transfer::token_restriction::manager::{method}
                    {finish}
                 end", id.prefix(), id.suffix()
            ))?)
    }
}
