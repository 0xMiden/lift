//! Local view of a CCB. The original issue stays in the agreed terms. Only confirmed
//! links in the SCD's public storage can change which NFT a desk will accept.

use super::{super::issuance::BondTransfer, Request, codec::wire};
use anyhow::{Result, ensure};
use drex_credit::bond::BondState;
use miden_protocol::{Word, account::Account, asset::NonFungibleAsset};
use serde::{Deserialize, Serialize};

#[derive(Default, Deserialize, Serialize)]
pub(super) struct Position {
    #[serde(with = "wire")]
    replacements: Vec<Word>,
    pub frozen: bool,
}

impl Position {
    pub fn generation(&self) -> usize {
        self.replacements.len()
    }

    pub fn current(&self, original: NonFungibleAsset) -> NonFungibleAsset {
        self.replacements.last().map_or(original, |value| {
            NonFungibleAsset::from_parts(original.faucet_id(), *value)
        })
    }

    pub fn superseded(&self, original: NonFungibleAsset, bond: NonFungibleAsset) -> bool {
        bond.faucet_id() == original.faucet_id()
            && bond != self.current(original)
            && (bond == original || self.replacements.contains(&bond.to_value_word()))
    }

    pub fn update(&mut self, faucet: &Account, original: NonFungibleAsset) -> Result<&'static str> {
        let state = BondState::read(faucet, original)?;
        let replacements: Vec<_> = state
            .previous
            .into_iter()
            .chain([state.current.to_value_word()])
            .skip(1)
            .collect();
        ensure!(
            replacements.starts_with(&self.replacements),
            "inconsistent CCB history"
        );
        self.replacements = replacements;
        // A pre-freeze collection may have settled and been burned while the
        // restriction entry still exists. It no longer pauses an active bond.
        self.frozen = state.status == "issued" && state.frozen;
        Ok(state.status)
    }

    /// Reconstruct the exact note first. A journal can describe either a replay
    /// or a discarded transaction that needs a fresh transfer check.
    pub fn transfer(&self, original: NonFungibleAsset, request: &Request) -> Result<BondTransfer> {
        ensure!(
            request.round == self.generation(),
            "the CCB has been replaced"
        );
        Ok(BondTransfer {
            original,
            current: self.current(original),
        })
    }
}
