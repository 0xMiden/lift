//! Private material the operator needs to resume this exact loan after a restart.
use std::fs;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use drex_atomic_ccb::contracts::CcbContracts;
use drex_atomic_ccb::loan::{FundOpening, ccb_asset, private_payment_recipient};
use drex_atomic_ccb::offer::Offer;
use miden_protocol::account::AccountId;
use miden_protocol::asset::FungibleAsset;
use miden_protocol::block::BlockHeader;
use miden_protocol::note::NoteRecipient;
use miden_protocol::utils::serde::{ByteReader, Serializable, SliceReader};
use miden_protocol::{Hasher, Word};
use miden_standards::note::P2idNoteStorage;

use crate::files::save;

pub struct Agreement {
    pub principal: FungibleAsset,
    pub issuer: AccountId,
    pub scd: AccountId,
    pub fund: AccountId,
    pub debtor: AccountId,
}

impl Agreement {
    pub fn prepare(
        &self,
        dir: &Path,
        genesis: Word,
        document: &[u8],
        tip: &BlockHeader,
        refund_after: u16,
        contracts: &CcbContracts,
    ) -> Result<(Offer, NoteRecipient, FundOpening)> {
        let path = dir.join("agreement");
        let (salt, nonce, payout, schedule, fund, saved_commitment) = if path.try_exists()? {
            let saved = fs::read(&path)?;
            let mut input = SliceReader::new(&saved);
            let (chain, salt, payout) = input.read::<(Word, Word, NoteRecipient)>()?;
            ensure!(chain == genesis, "this loan belongs to a different chain");
            ensure!(
                P2idNoteStorage::try_from(payout.storage().items())?.target() == self.debtor,
                "the saved payout belongs to a different debtor"
            );
            let nonce = input.read::<Word>()?;
            let schedule = input.read::<(u32, u32, u32)>()?;
            let fund = FundOpening::from_serial(input.read()?)?;
            let commitment = input.read::<Word>()?;
            ensure!(
                !input.has_more_bytes(),
                "unexpected data in the saved agreement"
            );
            (salt, nonce, payout, schedule, fund, Some(commitment))
        } else {
            // Never create a second payable offer in a directory that already records a loan.
            for entry in fs::read_dir(dir)? {
                let name = entry?.file_name();
                let name = name.to_string_lossy();
                ensure!(
                    name != "fidc-reserve.note" && !name.ends_with(".transaction"),
                    "loan records already exist here; restore the saved agreement to resume"
                );
            }
            let height = tip.block_num().as_u32();
            let lifetime = u32::from(refund_after);
            let refund = height
                .checked_add(lifetime)
                .context("refund height overflow")?;
            let maturity = tip
                .timestamp()
                .checked_add(30 * 86400)
                .context("maturity overflow")?;
            (
                rand::random(),
                rand::random(),
                private_payment_recipient(self.debtor),
                (height + lifetime / 2, refund, maturity),
                FundOpening::new(self.fund),
                None,
            )
        };
        let (accept_before, refund_height, maturity_unix) = schedule;
        let offer = Offer {
            nonce,
            genesis,
            scd: self.scd,
            borrower: self.debtor,
            accept_before,
            maturity_unix,
            installment: self.principal.amount().as_u64(),
            principal: self.principal,
            bond: ccb_asset(self.issuer, document, salt),
            refund_height,
        };
        let reserve = offer
            .loan_terms()
            .reserve_recipient(contracts, self.fund, &fund)?;
        let commitment = Hasher::merge(&[reserve.digest(), payout.digest()]);
        if let Some(saved) = saved_commitment {
            ensure!(
                saved == commitment,
                "the saved agreement differs from these accounts, contracts or CCB document"
            );
        } else {
            let mut data = (genesis, salt, &payout).to_bytes();
            nonce.write_into(&mut data);
            (schedule, fund.serial(), commitment).write_into(&mut data);
            save(&path, &data)?;
        }
        Ok((offer, payout, fund))
    }
}
