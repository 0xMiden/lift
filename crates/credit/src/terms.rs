//! The terms the originator, borrower and creditor agree on off-chain, and the notes each party
//! derives from them.

use anyhow::{Context, Result};
use miden_protocol::account::AccountId;
use miden_protocol::asset::{Asset, AssetAmount, FungibleAsset, NonFungibleAsset};
use miden_protocol::note::{
    Note, NoteAssets, NoteAttachments, NoteHeader, NoteMetadata, NoteTag, NoteType,
    PartialNoteMetadata,
};
use miden_protocol::utils::serde::{
    ByteReader, ByteWriter, Deserializable, DeserializationError, Serializable,
};
use miden_protocol::{Hasher, Word};
use miden_standards::account::faucets::NonFungibleFaucet;
use miden_standards::note::{BurnNote, MintNote, MintNoteStorage, P2idNoteStorage, SwapNote};

/// The terms of the loan. They are the contract between the parties: each one derives the notes
/// it creates or watches the chain for from them.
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

// The terms travel between the parties off-chain and are kept in each party's own files.
impl Serializable for CreditTerms {
    fn write_into<W: ByteWriter>(&self, target: &mut W) {
        self.originator_id.write_into(target);
        self.nft_faucet_id.write_into(target);
        self.stablecoin_faucet_id.write_into(target);
        self.borrower_id.write_into(target);
        self.creditor_id.write_into(target);
        self.principal.write_into(target);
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
            principal: AssetAmount::read_from(source)?,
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
        Hasher::hash_double_word(&[self.salt, Word::from([note as u32, 0, 0, 0])])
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

    /// The private P2ID note paying the principal to the borrower, created as the payback of
    /// the issue note. `issue_payback_metadata` is the metadata of that note as it is on-chain.
    ///
    /// The stablecoin's send policy attaches the note's encrypted details when the note is
    /// sealed, and the attachments are part of the note's ID. The returned note carries none,
    /// so its ID is the on-chain one only for a stablecoin without such a policy. See [`sealed`]
    /// for the other case.
    pub fn loan_note(&self, issue_payback_metadata: &NoteMetadata) -> Result<Note> {
        Ok(Note::new(
            NoteAssets::new(vec![self.principal()?])?,
            *issue_payback_metadata.partial_metadata(),
            P2idNoteStorage::new(self.borrower_id)
                .into_recipient(self.serial_number(CreditNote::Loan)),
        ))
    }

    /// The loan note as the borrower expects it before it is on-chain. Filling the issue note
    /// creates it with the creditor as sender and the tag the issue note fixes.
    pub fn expected_loan_note(&self) -> Result<Note> {
        let metadata = PartialNoteMetadata::new(self.creditor_id, NoteType::Private)
            .with_tag(NoteTag::with_account_target(self.borrower_id));
        self.loan_note(&NoteMetadata::new(metadata, &NoteAttachments::default()))
    }

    /// The private SWAP note the faucet mints the bond into: the creditor takes the bond and
    /// pays the principal to the borrower in a private P2ID loan note.
    pub fn issue_note(&self) -> Result<Note> {
        let loan_recipient = P2idNoteStorage::new(self.borrower_id)
            .into_recipient(self.serial_number(CreditNote::Loan));

        let issue_note = SwapNote::builder()
            .sender(self.nft_faucet_id)
            .offered_asset(self.bond())
            .requested_asset(self.principal()?)
            .serial_number(self.serial_number(CreditNote::Issue))
            .note_type(NoteType::Private)
            .payback_note_type(NoteType::Private)
            .payback_recipient(loan_recipient)
            .payback_tag(NoteTag::with_account_target(self.borrower_id))
            .build()?;

        Ok(issue_note.into())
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
        self.burn_note_by(self.creditor_id)
    }

    /// The public BURN note `holder_id` creates when filling the repayment note. The repayment
    /// note fixes the BURN note's recipient, tag and attachments and not its sender, so whoever
    /// holds the bond can fill it.
    pub fn burn_note_by(&self, holder_id: AccountId) -> Result<Note> {
        let burn_note = BurnNote::builder()
            .sender(holder_id)
            .asset(self.bond())
            .serial_number(self.serial_number(CreditNote::Burn))
            .build()?;

        Ok(burn_note.into())
    }

    /// The private SWAP note the borrower repays the loan with: the bond holder takes the
    /// principal plus interest and sends the bond to the faucet in a public BURN payback note.
    ///
    /// Like the loan note, it holds the stablecoin, so its on-chain ID includes what the
    /// stablecoin's send policy attached (see [`sealed`]).
    pub fn repayment_note(&self) -> Result<Note> {
        let burn_note = self.burn_note()?;

        let repayment_note = SwapNote::builder()
            .sender(self.borrower_id)
            .offered_asset(self.repayment()?)
            .requested_asset(self.bond())
            .serial_number(self.serial_number(CreditNote::Repayment))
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
