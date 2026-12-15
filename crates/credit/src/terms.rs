//! The terms the originator and the borrower agree on off-chain, what of them a fund learns,
//! and the notes each party derives from them.
//!
//! [`CreditTerms`] are the full terms. They name the borrower, and only the originator and the
//! borrower hold them. A fund gets [`BondTerms`]: the amounts, the bond and what it needs to
//! fill the issue note and the repayment note. They hold no account of the borrower. The fund
//! pays the principal to a note RECIPIENT the originator and the borrower agreed on, whose
//! target is behind a commitment the fund cannot open (see [`crate::payment`]).

use anyhow::{Context, Result};
use miden_protocol::account::AccountId;
use miden_protocol::asset::{Asset, AssetAmount, FungibleAsset, NonFungibleAsset};
use miden_protocol::note::{
    Note, NoteAssets, NoteAttachments, NoteDetailsCommitment, NoteHeader, NoteMetadata,
    NoteRecipient, NoteTag, NoteType, PartialNoteMetadata,
};
use miden_protocol::utils::serde::{
    ByteReader, ByteWriter, Deserializable, DeserializationError, Serializable,
};
use miden_protocol::{Felt, Hasher, Word};
use miden_standards::account::faucets::NonFungibleFaucet;
use miden_standards::note::{BurnNote, MintNote, MintNoteStorage, SwapNote, SwapNoteStorage};

use crate::payment::{self, BlindedRecipient};

pub(crate) fn read_amount(
    reader: &mut impl ByteReader,
) -> Result<AssetAmount, DeserializationError> {
    AssetAmount::new(reader.read_u64()?)
        .map_err(|error| DeserializationError::InvalidValue(error.to_string()))
}

/// The terms of the loan. They are the contract between the originator and the borrower: each
/// derives the notes it creates or watches the chain for from them. The fund named as creditor
/// gets [`BondTerms`] instead, once the borrower accepted.
#[derive(Clone, Copy, Debug)]
pub struct CreditTerms {
    pub originator_id: AccountId,
    pub nft_faucet_id: AccountId,
    pub stablecoin_faucet_id: AccountId,
    pub borrower_id: AccountId,
    pub creditor_id: AccountId,
    pub principal: AssetAmount,
    /// Fixed interest, regardless of the time passed until repayment.
    pub interest_percent: u8,
    pub salt: Word,
}

// The terms travel between the originator and the borrower off-chain and are kept in each
// one's own files.
impl Serializable for CreditTerms {
    fn write_into<W: ByteWriter>(&self, target: &mut W) {
        self.originator_id.write_into(target);
        self.nft_faucet_id.write_into(target);
        self.stablecoin_faucet_id.write_into(target);
        self.borrower_id.write_into(target);
        self.creditor_id.write_into(target);
        target.write_u64(self.principal.as_u64());
        target.write_u8(self.interest_percent);
        self.salt.write_into(target);
    }
}

impl Deserializable for CreditTerms {
    fn read_from<R: ByteReader>(source: &mut R) -> Result<Self, DeserializationError> {
        Ok(Self {
            originator_id: AccountId::read_from(source)?,
            nft_faucet_id: AccountId::read_from(source)?,
            stablecoin_faucet_id: AccountId::read_from(source)?,
            borrower_id: AccountId::read_from(source)?,
            creditor_id: AccountId::read_from(source)?,
            principal: read_amount(source)?,
            interest_percent: source.read_u8()?,
            salt: Word::read_from(source)?,
        })
    }
}

/// The notes of the flow whose serial numbers are derived from the [`CreditTerms`]. The
/// discriminant separates the serial numbers of the notes.
#[derive(Clone, Copy, Debug)]
pub enum CreditNote {
    Mint = 0,
    Issue = 1,
    Loan = 2,
    Repayment = 3,
    Burn = 4,
}

/// Domains of the other values derived from the salt, after those of [`CreditNote`].
const LOAN_BLINDING: u32 = 5;
const LOAN_TAG: u32 = 6;

impl CreditTerms {
    /// The NFT representing the bond. Its asset value commits to the terms, so the NFT is
    /// identifiable on-chain only by this commitment, while the terms themselves stay off-chain.
    pub fn bond(&self) -> NonFungibleAsset {
        NonFungibleAsset::from_parts(self.nft_faucet_id, self.bond_commitment())
    }

    /// The commitment to the terms, i.e. the asset value of the bond.
    pub fn bond_commitment(&self) -> Word {
        let mut terms_data = Vec::new();
        terms_data.extend_from_slice(&<[u8; 15]>::from(self.borrower_id));
        terms_data.extend_from_slice(&<[u8; 15]>::from(self.creditor_id));
        terms_data.extend_from_slice(&self.principal.as_u64().to_le_bytes());
        terms_data.push(self.interest_percent);

        NonFungibleFaucet::compute_asset_commitment(&terms_data, self.salt)
    }

    /// The serial number of the given note: the hash of the salt and the note as a domain
    /// separator.
    pub fn serial_number(&self, note: CreditNote) -> Word {
        self.derived(note as u32)
    }

    fn derived(&self, domain: u32) -> Word {
        Hasher::hash_double_word(&[self.salt, Word::from([domain, 0, 0, 0])])
    }

    /// The recipient of the loan note, which the originator and the borrower agree on by
    /// agreeing on the terms: a blinded payment to the borrower. The blinding is derived from
    /// the salt, which a fund does not get, so the commitment tells a fund nothing about the
    /// borrower.
    pub fn loan_payment(&self) -> BlindedRecipient {
        BlindedRecipient::new(
            self.borrower_id,
            self.derived(LOAN_BLINDING),
            self.serial_number(CreditNote::Loan),
        )
    }

    /// The recipient of the loan note (see [`Self::loan_payment`]).
    pub fn loan_recipient(&self) -> NoteRecipient {
        self.loan_payment().recipient()
    }

    /// The advice map entry with which the borrower consumes the loan note: the opening of the
    /// commitment in the note's storage.
    pub fn loan_opening(&self) -> (Word, Vec<Felt>) {
        payment::opening(self.borrower_id, self.derived(LOAN_BLINDING))
    }

    /// The tag of the loan note. A tag that targets an account shows the first bits of its ID,
    /// so this one is derived from the salt. The borrower finds the note by its contents.
    pub fn loan_tag(&self) -> NoteTag {
        NoteTag::new(self.derived(LOAN_TAG)[0].as_canonical_u64() as u32)
    }

    /// What a fund learns of the loan: everything it needs to finance it and to collect the
    /// repayment, without the borrower's account and without the salt.
    pub fn bond_terms(&self) -> BondTerms {
        BondTerms {
            originator_id: self.originator_id,
            nft_faucet_id: self.nft_faucet_id,
            stablecoin_faucet_id: self.stablecoin_faucet_id,
            creditor_id: self.creditor_id,
            principal: self.principal,
            interest_percent: self.interest_percent,
            bond_commitment: self.bond_commitment(),
            issue_serial: self.serial_number(CreditNote::Issue),
            loan: self.loan_payment(),
            loan_tag: self.loan_tag(),
            repayment_serial: self.serial_number(CreditNote::Repayment),
            burn_serial: self.serial_number(CreditNote::Burn),
        }
    }

    pub fn principal(&self) -> Result<Asset> {
        Ok(FungibleAsset::new(self.stablecoin_faucet_id, self.principal.as_u64())?.into())
    }

    pub fn interest(&self) -> Result<AssetAmount> {
        compute_interest(self.principal, self.interest_percent)
    }

    /// The amount of the principal plus interest.
    pub fn repayment_amount(&self) -> Result<AssetAmount> {
        Ok((self.principal + self.interest()?)?)
    }

    /// The principal plus interest.
    pub fn repayment(&self) -> Result<Asset> {
        Ok(
            FungibleAsset::new(self.stablecoin_faucet_id, self.repayment_amount()?.as_u64())?
                .into(),
        )
    }

    /// The private note paying the principal to the borrower, created as the payback of the
    /// issue note. It is a blinded payment (see [`crate::payment`]). `issue_payback_metadata` is the metadata of that note as it is on-chain.
    ///
    /// The stablecoin's send policy attaches the note's encrypted details when the note is
    /// sealed, and the attachments are part of the note's ID. The returned note carries none,
    /// so its ID is the on-chain one only for a stablecoin without such a policy. See [`sealed`]
    /// for the other case.
    pub fn loan_note(&self, issue_payback_metadata: &NoteMetadata) -> Result<Note> {
        Ok(Note::new(
            NoteAssets::new(vec![self.principal()?])?,
            *issue_payback_metadata.partial_metadata(),
            self.loan_recipient(),
        ))
    }

    /// The loan note as the borrower expects it before it is on-chain. Filling the issue note
    /// creates it with the creditor as sender and the tag the issue note fixes.
    pub fn expected_loan_note(&self) -> Result<Note> {
        let metadata =
            PartialNoteMetadata::new(self.creditor_id, NoteType::Private).with_tag(self.loan_tag());
        self.loan_note(&NoteMetadata::new(metadata, &NoteAttachments::default()))
    }

    /// The private SWAP note the faucet mints the bond into: the creditor takes the bond and
    /// pays the principal into the private loan note, of which the SWAP note holds only the
    /// RECIPIENT.
    pub fn issue_note(&self) -> Result<Note> {
        self.bond_terms().issue_note()
    }

    /// The public MINT note the originator sends to the faucet to mint the bond into the issue
    /// note. It only carries the commitment of the bond and the recipient digest of the issue
    /// note, so neither the terms nor the borrower are revealed.
    pub fn mint_note(&self, issue_note: &Note) -> Result<Note> {
        let mint_note = MintNote::builder()
            .sender(self.originator_id)
            .mint_storage(MintNoteStorage::new_private_output(
                issue_note.recipient().digest(),
                self.bond(),
                issue_note.metadata().tag(),
            ))
            .serial_number(self.serial_number(CreditNote::Mint))
            .build()?;

        Ok(mint_note.into())
    }

    /// The public BURN note the creditor creates when filling the repayment note.
    pub fn burn_note(&self) -> Result<Note> {
        self.bond_terms().burn_note_by(self.creditor_id)
    }

    /// The public BURN note `holder_id` creates when filling the repayment note (see
    /// [`BondTerms::burn_note_by`]).
    pub fn burn_note_by(&self, holder_id: AccountId) -> Result<Note> {
        self.bond_terms().burn_note_by(holder_id)
    }

    /// The private SWAP note the borrower repays the loan with: the bond holder takes the
    /// principal plus interest and sends the bond to the faucet in a public BURN payback note.
    ///
    /// Like the loan note, it holds the stablecoin, so its on-chain ID includes what the
    /// stablecoin's send policy attached (see [`sealed`]).
    pub fn repayment_note(&self) -> Result<Note> {
        self.bond_terms().repayment_note_from(self.borrower_id)
    }
}

/// A loan as the fund that finances it knows it, and as any later holder of the bond does.
///
/// It is derived from the [`CreditTerms`] by the originator (see [`CreditTerms::bond_terms`])
/// and holds no account of the borrower: the principal goes to the RECIPIENT `loan`, and the
/// repayment note is recognized by its contents, whoever sends it. The bond's commitment
/// commits to the full terms under their salt, which this does not hold either, so a fund
/// takes the originator's word that the bond is the one of these amounts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BondTerms {
    pub originator_id: AccountId,
    pub nft_faucet_id: AccountId,
    pub stablecoin_faucet_id: AccountId,
    /// The fund that finances the loan.
    pub creditor_id: AccountId,
    pub principal: AssetAmount,
    pub interest_percent: u8,
    /// The asset value of the bond, which also identifies the loan.
    pub bond_commitment: Word,
    pub issue_serial: Word,
    /// The recipient of the loan note. The fund creates the loan note for it.
    pub loan: BlindedRecipient,
    pub loan_tag: NoteTag,
    pub repayment_serial: Word,
    pub burn_serial: Word,
}

// The originator sends these to the fund, and a fund that sells the bond to its buyer.
impl Serializable for BondTerms {
    fn write_into<W: ByteWriter>(&self, target: &mut W) {
        self.originator_id.write_into(target);
        self.nft_faucet_id.write_into(target);
        self.stablecoin_faucet_id.write_into(target);
        self.creditor_id.write_into(target);
        target.write_u64(self.principal.as_u64());
        target.write_u8(self.interest_percent);
        self.bond_commitment.write_into(target);
        self.issue_serial.write_into(target);
        self.loan.write_into(target);
        self.loan_tag.write_into(target);
        self.repayment_serial.write_into(target);
        self.burn_serial.write_into(target);
    }
}

impl Deserializable for BondTerms {
    fn read_from<R: ByteReader>(source: &mut R) -> Result<Self, DeserializationError> {
        Ok(Self {
            originator_id: AccountId::read_from(source)?,
            nft_faucet_id: AccountId::read_from(source)?,
            stablecoin_faucet_id: AccountId::read_from(source)?,
            creditor_id: AccountId::read_from(source)?,
            principal: read_amount(source)?,
            interest_percent: source.read_u8()?,
            bond_commitment: Word::read_from(source)?,
            issue_serial: Word::read_from(source)?,
            loan: BlindedRecipient::read_from(source)?,
            loan_tag: NoteTag::read_from(source)?,
            repayment_serial: Word::read_from(source)?,
            burn_serial: Word::read_from(source)?,
        })
    }
}

impl BondTerms {
    pub fn bond(&self) -> NonFungibleAsset {
        NonFungibleAsset::from_parts(self.nft_faucet_id, self.bond_commitment)
    }

    pub fn principal(&self) -> Result<Asset> {
        Ok(FungibleAsset::new(self.stablecoin_faucet_id, self.principal.as_u64())?.into())
    }

    pub fn interest(&self) -> Result<AssetAmount> {
        compute_interest(self.principal, self.interest_percent)
    }

    /// The amount of the principal plus interest.
    pub fn repayment_amount(&self) -> Result<AssetAmount> {
        Ok((self.principal + self.interest()?)?)
    }

    /// The principal plus interest.
    pub fn repayment(&self) -> Result<Asset> {
        Ok(
            FungibleAsset::new(self.stablecoin_faucet_id, self.repayment_amount()?.as_u64())?
                .into(),
        )
    }

    /// The private SWAP note the faucet mints the bond into. Its storage holds the RECIPIENT of
    /// the loan note, its tag and the principal, so whoever fills it pays the principal to that
    /// recipient.
    pub fn issue_note(&self) -> Result<Note> {
        let bond = Asset::from(self.bond());
        let principal = self.principal()?;
        let storage = SwapNoteStorage::new_private(
            principal,
            self.loan.digest(),
            self.loan_tag,
            NoteAttachments::default(),
            None,
        )?;
        let metadata = PartialNoteMetadata::new(self.nft_faucet_id, NoteType::Private)
            .with_tag(SwapNote::create_tag(NoteType::Private, &bond, &principal));
        Ok(Note::new(
            NoteAssets::new(vec![bond])?,
            metadata,
            storage.into_recipient(self.issue_serial),
        ))
    }

    /// The loan note as `payer_id` creates it by filling the issue note: the principal for the
    /// agreed RECIPIENT, under the tag the issue note fixes. Like every note that holds the
    /// stablecoin, its on-chain ID includes what the stablecoin's send policy attached (see
    /// [`sealed`]).
    pub fn loan_note_from(&self, payer_id: AccountId) -> Result<Note> {
        let metadata =
            PartialNoteMetadata::new(payer_id, NoteType::Private).with_tag(self.loan_tag);
        Ok(Note::new(
            NoteAssets::new(vec![self.principal()?])?,
            metadata,
            self.loan.recipient(),
        ))
    }

    /// The commitment to the details of the loan note: the principal for the agreed RECIPIENT.
    /// Filling the issue note must create a note with it.
    pub fn loan_details_commitment(&self) -> Result<NoteDetailsCommitment> {
        Ok(self.loan_note_from(self.creditor_id)?.details_commitment())
    }

    /// The public BURN note `holder_id` creates when filling the repayment note. The repayment
    /// note fixes the BURN note's recipient, tag and attachments and not its sender, so whoever
    /// holds the bond can fill it.
    pub fn burn_note_by(&self, holder_id: AccountId) -> Result<Note> {
        let burn_note = BurnNote::builder()
            .sender(holder_id)
            .asset(self.bond())
            .serial_number(self.burn_serial)
            .build()?;

        Ok(burn_note.into())
    }

    /// The private SWAP note that repays the loan, as `sender` creates it: the bond holder
    /// takes the principal plus interest and sends the bond to the faucet in a public BURN
    /// payback note.
    ///
    /// Only the note's metadata depends on the sender. A fund does not know the borrower, so it
    /// recognizes the note by its contents ([`same_contents`]) and takes the sender from the
    /// chain, where the metadata of every note is public.
    pub fn repayment_note_from(&self, sender: AccountId) -> Result<Note> {
        // the BURN note's sender is not part of what the repayment note fixes
        let burn_note = self.burn_note_by(sender)?;

        let repayment_note = SwapNote::builder()
            .sender(sender)
            .offered_asset(self.repayment()?)
            .requested_asset(self.bond())
            .serial_number(self.repayment_serial)
            .note_type(NoteType::Private)
            .payback_note_type(NoteType::Public)
            .payback_recipient(burn_note.recipient().clone())
            .payback_tag(burn_note.metadata().tag())
            .payback_attachments(burn_note.attachments().iter().cloned())
            .build()?;

        Ok(repayment_note.into())
    }
}

/// The fixed interest owed on `principal`.
pub fn compute_interest(principal: AssetAmount, interest_percent: u8) -> Result<AssetAmount> {
    let interest = u128::from(principal.as_u64()) * u128::from(interest_percent) / 100;
    let interest = u64::try_from(interest).context("interest does not fit into a u64")?;

    Ok(AssetAmount::new(interest)?)
}

/// A note derived from the terms as the chain recorded it: with the attachments the
/// stablecoin's send policy added when the note was sealed.
///
/// A block lists the header and the attachments of a private note. The caller compares the
/// returned note's ID with the on-chain ID: they are equal only if the on-chain note has the
/// derived assets, recipient, sender, type and tag.
pub fn sealed(note: &Note, attachments: &NoteAttachments) -> Note {
    let (assets, metadata, recipient, _) = note.clone().into_parts();
    Note::with_attachments(
        assets,
        metadata.into_partial_metadata(),
        recipient,
        attachments.clone(),
    )
}

/// Whether an on-chain note has everything the derived `note` fixes: its assets, recipient,
/// sender, type and tag. Attachments added when the note was sealed are left out.
pub fn same_details(note: &Note, header: &NoteHeader) -> bool {
    note.details_commitment() == header.details_commitment()
        && note.metadata().partial_metadata() == header.metadata().partial_metadata()
}

/// Whether an on-chain note has the contents of the derived `note`: its assets, recipient, type
/// and tag, whoever sent it.
pub fn same_contents(note: &Note, header: &NoteHeader) -> bool {
    note.details_commitment() == header.details_commitment()
        && note.metadata().note_type() == header.metadata().note_type()
        && note.metadata().tag() == header.metadata().tag()
}

/// The derived `note` as `sender` created it: the same contents under that sender's metadata.
pub fn sent_by(note: &Note, sender: AccountId) -> Note {
    let (assets, metadata, recipient, attachments) = note.clone().into_parts();
    let metadata = PartialNoteMetadata::new(sender, metadata.note_type()).with_tag(metadata.tag());
    Note::with_attachments(assets, metadata, recipient, attachments)
}
