//! Borrower authorization, creditor escrow and settlement by the originator's bond faucet.
use anyhow::{Context, Result, ensure};
use miden_protocol::{
    Felt, Hasher, Word,
    account::AccountId,
    asset::{Asset, AssetAmount, FungibleAsset, NonFungibleAsset},
    block::BlockNumber,
    note::{Note, NoteAssets, NoteStorage, NoteType},
    utils::serde::{ByteReader, ByteWriter, Deserializable, DeserializationError, Serializable},
};
use miden_standards::note::{
    BurnNote, EscrowNote, MintOnPaymentNote, MintOnPaymentNoteStorage, SwapNote, SwapNoteStorage,
    SwapReclaim,
};

use crate::terms::{compute_interest, same_details};

/// The originator and borrower share these values privately before posting a request.
/// The proposal ID survives cancellation and is independent of every on-chain identifier.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Proposal {
    pub id: Word,
    pub faucet: AccountId,
    pub borrower: AccountId,
    pub cash: AccountId,
    pub principal: AssetAmount,
    pub interest_percent: u8,
    pub salt: Word,
    pub private_seed: Word,
}

fn commitment(interest: u8, salt: Word) -> Word {
    let mut elements = vec![Felt::from(interest)];
    elements.extend(salt);
    Hasher::hash_elements(&elements)
}

fn money(cash: AccountId, amount: AssetAmount) -> Result<Asset> {
    Ok(FungibleAsset::new(cash, amount.as_u64())?.into())
}

impl Proposal {
    fn serial(&self, domain: u32) -> Word {
        Hasher::hash_double_word(&[self.private_seed, Word::from([domain, 0, 0, 0])])
    }
    pub fn repayment_amount(&self) -> Result<AssetAmount> {
        Ok((self.principal + compute_interest(self.principal, self.interest_percent)?)?)
    }
    pub fn mint_request(&self, borrower_serial: Word) -> Result<Note> {
        Ok(MintOnPaymentNote::builder()
            .sender(self.borrower)
            .faucet_id(self.faucet)
            .terms_commitment(commitment(self.interest_percent, self.salt))
            .payment_asset(money(self.cash, self.principal)?)
            .serial_number(borrower_serial)
            .build()?
            .into())
    }
    pub fn mint_storage(&self, request: &Note) -> Result<MintOnPaymentNoteStorage> {
        ensure!(
            self.mint_request(request.recipient().serial_num())?.id() == request.id(),
            "mint request differs from the agreed terms"
        );
        Ok(MintOnPaymentNoteStorage::try_from(
            request.storage().items(),
        )?)
    }
    pub fn offer(&self, fund: AccountId, request: &Note) -> Result<Offer> {
        let storage = self.mint_storage(request)?;
        Ok(Offer {
            id: self.id,
            creditor_id: fund,
            cash: self.cash,
            principal: self.principal,
            interest_percent: self.interest_percent,
            salt: self.salt,
            storage,
        })
    }
    pub fn loan_note(&self, request: &Note) -> Result<Note> {
        let storage = self.mint_storage(request)?;
        Ok(storage.payment_note(
            self.borrower,
            request.recipient().serial_num(),
            money(self.cash, self.principal)?,
        )?)
    }
    pub fn burn_serial(&self) -> Word {
        self.serial(1)
    }
    pub fn repayment(&self, request: &Note) -> Result<Note> {
        repayment(
            self.borrower,
            self.mint_storage(request)?.asset(),
            money(self.cash, self.repayment_amount()?)?,
            self.serial(0),
            self.burn_serial(),
            None,
        )
    }

    /// One reclaimable payment per generation of this CCB. The amount and borrower never
    /// change. Both parties resolve the current token from the original mint commitment.
    pub fn repayment_for(&self, bond: NonFungibleAsset, reclaim_at: BlockNumber) -> Result<Note> {
        ensure!(bond.faucet_id() == self.faucet, "wrong repayment faucet");
        repayment(
            self.borrower,
            bond,
            money(self.cash, self.repayment_amount()?)?,
            Hasher::hash_double_word(&[self.serial(0), bond.to_value_word()]),
            self.burn_serial(),
            Some(SwapReclaim::new(self.borrower, reclaim_at)?),
        )
    }
}

impl Serializable for Proposal {
    fn write_into<W: ByteWriter>(&self, out: &mut W) {
        self.id.write_into(out);
        self.faucet.write_into(out);
        self.borrower.write_into(out);
        self.cash.write_into(out);
        out.write_u64(self.principal.as_u64());
        out.write_u8(self.interest_percent);
        self.salt.write_into(out);
        self.private_seed.write_into(out);
    }
}
impl Deserializable for Proposal {
    fn read_from<R: ByteReader>(src: &mut R) -> Result<Self, DeserializationError> {
        Ok(Self {
            id: src.read()?,
            faucet: src.read()?,
            borrower: src.read()?,
            cash: src.read()?,
            principal: crate::terms::read_amount(src)?,
            interest_percent: src.read_u8()?,
            salt: src.read()?,
            private_seed: src.read()?,
        })
    }
}

/// The fund receives the mint storage commitments. The mint note itself stays with SCD and the borrower.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Offer {
    pub id: Word,
    pub creditor_id: AccountId,
    pub cash: AccountId,
    pub principal: AssetAmount,
    pub interest_percent: u8,
    pub salt: Word,
    pub storage: MintOnPaymentNoteStorage,
}

impl Offer {
    pub fn validate(&self, expected_faucet: AccountId, cash: AccountId) -> Result<()> {
        ensure!(
            self.storage.faucet_id() == expected_faucet && self.cash == cash,
            "offer names an unexpected faucet"
        );
        ensure!(
            self.storage.terms_commitment() == commitment(self.interest_percent, self.salt),
            "interest terms differ from the mint request"
        );
        let principal = NoteAssets::new(vec![money(cash, self.principal)?])?;
        ensure!(
            self.storage.payment_assets_commitment() == principal.commitment(),
            "principal differs from the mint request"
        );
        self.repayment_amount()?;
        Ok(())
    }
    pub fn bond(&self) -> NonFungibleAsset {
        self.storage.asset()
    }
    pub fn repayment_amount(&self) -> Result<AssetAmount> {
        Ok((self.principal + compute_interest(self.principal, self.interest_percent)?)?)
    }
    pub fn escrow(&self, serial: Word) -> Result<Note> {
        Ok(EscrowNote::builder()
            .sender(self.creditor_id)
            .asset(money(self.cash, self.principal)?)
            .sibling_script_root(MintOnPaymentNote::script_root())
            .sibling_storage_commitment(self.storage.commitment())
            .delivery_assets(NoteAssets::new(vec![self.bond().into()])?)
            .serial_number(serial)
            .build()?
            .into())
    }
    pub fn validate_escrow(&self, note: &Note) -> Result<()> {
        let expected = self.escrow(note.recipient().serial_num())?;
        ensure!(
            same_details(&expected, note.header()),
            "escrow does not match the offer"
        );
        Ok(())
    }
    pub fn bond_note(&self, escrow_serial: Word) -> Note {
        self.storage.minted_note(self.creditor_id, escrow_serial)
    }
    pub fn validate_repayment(&self, note: &Note, burn_serial: Word) -> Result<()> {
        self.check_payment(note, burn_serial, self.bond(), None)
    }

    pub fn validate_repayment_for(
        &self,
        note: &Note,
        burn_serial: Word,
        bond: NonFungibleAsset,
    ) -> Result<()> {
        let (_, height) = repayment_target(note)?;
        ensure!(
            bond.faucet_id() == self.storage.faucet_id(),
            "wrong repayment faucet"
        );
        self.check_payment(
            note,
            burn_serial,
            bond,
            Some(SwapReclaim::new(note.metadata().sender(), height)?),
        )
    }

    fn check_payment(
        &self,
        note: &Note,
        burn_serial: Word,
        bond: NonFungibleAsset,
        reclaim: Option<SwapReclaim>,
    ) -> Result<()> {
        let expected = repayment(
            note.metadata().sender(),
            bond,
            money(self.cash, self.repayment_amount()?)?,
            note.recipient().serial_num(),
            burn_serial,
            reclaim,
        )?;
        ensure!(
            same_details(&expected, note.header()),
            "repayment does not match the bond and agreed amount"
        );
        Ok(())
    }
}

impl Serializable for Offer {
    fn write_into<W: ByteWriter>(&self, out: &mut W) {
        self.id.write_into(out);
        self.creditor_id.write_into(out);
        self.cash.write_into(out);
        out.write_u64(self.principal.as_u64());
        out.write_u8(self.interest_percent);
        self.salt.write_into(out);
        NoteStorage::from(self.storage).write_into(out);
    }
}
impl Deserializable for Offer {
    fn read_from<R: ByteReader>(src: &mut R) -> Result<Self, DeserializationError> {
        let id = src.read()?;
        let creditor_id = src.read()?;
        let cash = src.read()?;
        let principal = crate::terms::read_amount(src)?;
        let interest_percent = src.read_u8()?;
        let salt = src.read()?;
        let storage = MintOnPaymentNoteStorage::try_from(NoteStorage::read_from(src)?.items())
            .map_err(|e| DeserializationError::InvalidValue(e.to_string()))?;
        Ok(Self {
            id,
            creditor_id,
            cash,
            principal,
            interest_percent,
            salt,
            storage,
        })
    }
}

/// A public burn is consumed in a transaction signed by the user faucet.
pub fn burn_note(holder: AccountId, bond: NonFungibleAsset, serial: Word) -> Result<Note> {
    let note: Note = BurnNote::builder()
        .sender(holder)
        .asset(bond)
        .serial_number(serial)
        .build()?
        .into();
    Ok(Note::new(
        note.assets().clone(),
        *note.metadata().partial_metadata(),
        note.recipient().clone(),
    ))
}

/// Read the requested CCB and the earliest block at which the borrower can retrieve the
/// cash. Callers still verify the complete note against the agreed terms and faucet.
pub fn repayment_target(note: &Note) -> Result<(NonFungibleAsset, BlockNumber)> {
    let swap = SwapNoteStorage::try_from(note.storage().items())?;
    let claim = swap.reclaim().context("missing repayment reclaim")?;
    ensure!(
        claim.reclaimer() == note.metadata().sender(),
        "unexpected repayment reclaimer"
    );
    let asset = swap.requested_asset();
    Ok((
        NonFungibleAsset::from_id_and_value(asset.id(), asset.to_value_word())?,
        claim.reclaim_height(),
    ))
}

fn repayment(
    sender: AccountId,
    bond: NonFungibleAsset,
    amount: Asset,
    serial: Word,
    burn_serial: Word,
    reclaim: Option<SwapReclaim>,
) -> Result<Note> {
    let burn = burn_note(sender, bond, burn_serial)?;
    let builder = SwapNote::builder()
        .sender(sender)
        .offered_asset(amount)
        .requested_asset(bond)
        .serial_number(serial)
        .note_type(NoteType::Private)
        .payback_note_type(NoteType::Public)
        .payback_recipient(burn.recipient().clone())
        .payback_tag(burn.metadata().tag());
    Ok(builder.maybe_reclaim(reclaim).build()?.into())
}
