//! Prepare and sign a loan, fund its reserve and supply the faucet's settlement inputs.

use anyhow::{Result, ensure};
use miden_protocol::account::AccountId;
use miden_protocol::account::auth::{AuthSecretKey, PublicKey, PublicKeyCommitment, Signature};
use miden_protocol::asset::{Asset, FungibleAsset, NonFungibleAsset};
use miden_protocol::note::{
    Note, NoteAssets, NoteId, NoteRecipient, NoteStorage, NoteTag, NoteType, PartialNote,
    PartialNoteMetadata,
};
use miden_protocol::transaction::TransactionArgs;
use miden_protocol::utils::serde::{
    ByteReader, ByteWriter, Deserializable, DeserializationError, Serializable,
};
use miden_protocol::{Felt, Hasher, Word};
use miden_standards::account::faucets::NonFungibleFaucet;
use miden_standards::note::{P2idNote, P2idNoteStorage};

use crate::contracts::CcbContracts;

/// An off-chain loan approval. At settlement the faucet verifies the signature on
/// this exact message using the key authorized for the signer.
#[derive(Clone)]
pub struct Approval {
    public_key: PublicKeyCommitment,
    message: Word,
    signature: Signature,
}

impl Approval {
    fn sign(key: &AuthSecretKey, message: Word) -> Self {
        Self {
            public_key: key.public_key().to_commitment(),
            message,
            signature: key.sign(message),
        }
    }

    pub(crate) fn verify(key: &PublicKey, message: Word, signature: Signature) -> Result<Self> {
        ensure!(
            key.verify(message, signature.clone()),
            "borrower did not accept this offer"
        );
        Ok(Self {
            public_key: key.to_commitment(),
            message,
            signature,
        })
    }

    /// The SCD binds the approved debtor message to the published FIDC note ID and to
    /// the private BRL note the debtor will be able to find and claim. The faucet checks all three.
    pub fn authorize_deposit(
        &self,
        scd_key: &AuthSecretKey,
        deposit: NoteId,
        payout: &NoteRecipient,
    ) -> Self {
        let funded_consent = Hasher::merge(&[self.message, deposit.as_word()]);
        Self::sign(scd_key, Hasher::merge(&[funded_consent, payout.digest()]))
    }
}

impl Serializable for Approval {
    fn write_into<W: ByteWriter>(&self, target: &mut W) {
        (Word::from(self.public_key), self.message, &self.signature).write_into(target);
    }
}

/// Prepare the debtor's BRL destination. P2ID (pay to account ID) lets only that
/// account claim its note. The SCD and debtor keep the opening private.
/// The salt and serial are fresh for every loan.
pub fn private_payment_recipient(debtor: AccountId) -> NoteRecipient {
    P2idNoteStorage::new(debtor)
        .with_salt(rand::random())
        .into_recipient(rand::random())
}

/// Identify the NFT by its issuing faucet and a salted commitment to the CCB document.
pub fn ccb_asset(faucet: AccountId, document: &[u8], salt: Word) -> NonFungibleAsset {
    NonFungibleAsset::from_parts(
        faucet,
        NonFungibleFaucet::compute_asset_commitment(document, salt),
    )
}

/// The SCD and FIDC keep this opening private. The reserve's secret serial encodes
/// the FIDC's account and two fresh random field elements, in standard P2ID storage order.
#[derive(Clone, Copy)]
pub struct FundOpening(P2idNoteStorage);

impl FundOpening {
    pub fn new(fund: AccountId) -> Self {
        Self(P2idNoteStorage::new(fund).with_salt(rand::random()))
    }

    pub fn from_serial(serial: Word) -> Result<Self> {
        Ok(Self(P2idNoteStorage::try_from(serial.as_elements())?))
    }

    pub fn serial(&self) -> Word {
        let fund = self.0.target();
        let [a, b] = self.0.salt();
        Word::new([fund.suffix(), fund.prefix().as_felt(), a, b])
    }
}

/// Shared economic terms. The debtor adds their own receiving account when signing.
#[derive(Clone, Copy)]
pub struct LoanTerms {
    /// The BRL token and exact amount the debtor must be able to claim.
    pub principal: FungibleAsset,
    /// The NFT for this particular credit instrument (CCB), including its issuing faucet.
    pub bond: NonFungibleAsset,
    /// First reference block at which the fund can take back an unspent reserve.
    pub refund_height: u32,
    /// Digest of the canonical SCD proposal, including its repayment schedule.
    pub offer_commitment: Word,
}

/// The separately supplied FIDC agreement consists of a chain commitment and these terms.
impl Serializable for LoanTerms {
    fn write_into<W: ByteWriter>(&self, target: &mut W) {
        (
            self.principal,
            self.bond,
            self.refund_height,
            self.offer_commitment,
        )
            .write_into(target);
    }
}

impl Deserializable for LoanTerms {
    fn read_from<R: ByteReader>(source: &mut R) -> Result<Self, DeserializationError> {
        let (principal, bond, refund_height, offer_commitment) = source.read()?;
        Ok(Self {
            principal,
            bond,
            refund_height,
            offer_commitment,
        })
    }
}

impl LoanTerms {
    /// Read the CCB ID and loan commitment from a reserve opening. Verify the full
    /// note against the agreement before using it in a transaction.
    pub fn reserve_keys(note: &Note) -> Option<(Word, Word)> {
        let fields = note.storage().items();
        if fields.len() != 21 {
            return None;
        }
        let bond = Word::new(fields[8..12].try_into().ok()?);
        let commitment = Word::new(fields[17..21].try_into().ok()?);
        Some((bond, commitment))
    }

    // Two native assets (ID and value each), followed by the first refundable block and the offer digest.
    fn economic_fields(&self) -> Vec<Felt> {
        let mut fields = Asset::from(self.principal).as_elements().to_vec();
        fields.extend(Asset::from(self.bond).as_elements());
        fields.push(Felt::from(self.refund_height));
        fields.extend(self.offer_commitment.as_elements());
        fields
    }

    /// Sign the CCB, the BRL principal, the deadline and the account that must receive
    /// the money. The debtor can do this without any funding note or FIDC information.
    pub fn approve_as_debtor(&self, receiving_account: AccountId, key: &AuthSecretKey) -> Approval {
        Approval::sign(key, self.consent_message(receiving_account))
    }

    pub(crate) fn consent_message(&self, receiving_account: AccountId) -> Word {
        let mut fields = self.economic_fields();
        fields.extend([
            receiving_account.suffix(),
            receiving_account.prefix().as_felt(),
        ]);
        // "CCB" identifies this signature format across both the wallet and the MASM verifier.
        Hasher::hash_elements_in_domain(&fields, Felt::from(0x434342u32))
    }

    /// The FIDC builds its own deposit destination from its opening and the economic terms.
    /// It needs neither the debtor's account nor any private payment details.
    pub fn reserve_recipient(
        &self,
        contracts: &CcbContracts,
        fund: AccountId,
        opening: &FundOpening,
    ) -> Result<NoteRecipient> {
        ensure!(opening.0.target() == fund, "offer names a different FIDC");
        ensure!(
            self.principal.id() == contracts.brl_id,
            "principal uses a different BRL token"
        );
        Ok(NoteRecipient::new(
            opening.serial(),
            contracts.funding_script().clone(),
            NoteStorage::new(self.economic_fields())?,
        ))
    }

    /// The full BRL principal must be claimable by the account that signed the loan.
    pub fn payment_receipt(&self, debtor: AccountId, payout: &NoteRecipient) -> Result<Note> {
        ensure!(
            payout.script().root() == P2idNote::script_root(),
            "the payment must use P2ID"
        );
        ensure!(
            P2idNoteStorage::try_from(payout.storage().items())?.target() == debtor,
            "payment names a different debtor"
        );
        private_receipt(self.bond.faucet_id(), self.principal.into(), payout.clone())
    }

    /// FIDC's CCB note. The same faucet transaction mints the NFT into a private
    /// note that only the fund can claim, independently of the debtor's claim.
    pub fn bond_receipt(&self, fund: &FundOpening) -> Result<Note> {
        // A nonzero domain gives the CCB a different secret serial from the reserve.
        let serial = Hasher::merge(&[fund.serial(), Word::from([1u32; 4])]);
        private_receipt(
            self.bond.faucet_id(),
            self.bond.into(),
            fund.0.into_recipient(serial),
        )
    }
}

fn private_receipt(faucet: AccountId, asset: Asset, recipient: NoteRecipient) -> Result<Note> {
    Ok(Note::new(
        NoteAssets::new(vec![asset])?,
        PartialNoteMetadata::new(faucet, NoteType::Private).with_tag(NoteTag::new(0)),
        recipient,
    ))
}

/// The FIDC pays BRL to its private funding script. A generic tag avoids identifying a recipient.
pub fn private_brl_note(
    sender: AccountId,
    destination: Word,
    asset: FungibleAsset,
) -> Result<PartialNote> {
    Ok(PartialNote::new(
        PartialNoteMetadata::new(sender, NoteType::Private).with_tag(NoteTag::new(0)),
        destination,
        NoteAssets::new(vec![asset.into()])?,
        Default::default(),
    ))
}

/// Match the published deposit to its private spending rules for settlement or refund.
pub fn open_reserve(payment: PartialNote, recipient: &NoteRecipient) -> Result<Note> {
    ensure!(
        payment.recipient_digest() == recipient.digest(),
        "funding destination mismatch"
    );
    let (assets, header, attachments) = payment.into_parts();
    Ok(Note::with_attachments(
        assets,
        *header.metadata().partial_metadata(),
        recipient.clone(),
        attachments,
    ))
}

/// Prepare the faucet transaction's note argument and private witnesses. Its executor
/// also needs the authenticated reserve and the debtor and SCD foreign account inputs.
pub fn settlement_args(
    funding_note: NoteId,
    payout: &NoteRecipient,
    debtor: Approval,
    scd: Approval,
) -> TransactionArgs {
    let mut args =
        TransactionArgs::default().with_note_args([(funding_note, payout.serial_num())].into());
    // The MASM script builds the standard P2ID recipient from the private serial in the note
    // argument and these four storage elements (account suffix, prefix and two salt elements).
    args.extend_advice_map([(payout.serial_num(), payout.storage().items().to_vec())]);
    for approval in [debtor, scd] {
        args.add_signature(approval.public_key, approval.message, approval.signature);
    }
    args
}
