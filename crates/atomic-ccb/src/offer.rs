//! The two private, off-chain messages exchanged by the SCD and borrower.
use anyhow::{Result, ensure};
use miden_protocol::{
    Hasher, Word,
    account::{
        AccountId, PartialAccount,
        auth::{AuthSecretKey, PublicKey, PublicKeyCommitment, Signature},
    },
    asset::{FungibleAsset, NonFungibleAsset},
    utils::serde::{ByteReader, ByteWriter, Deserializable, DeserializationError, Serializable},
};

use crate::loan::{Approval, LoanTerms};

const FORMAT: &[u8] = b"LIFT/CCB/OFFER\x01";

/// All amounts are base units of the principal asset. Both block cutoffs are exclusive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Offer {
    /// Fresh per offer, kept between the SCD and borrower to hide the funding-side commitment.
    pub nonce: Word,
    pub genesis: Word,
    pub scd: AccountId,
    pub borrower: AccountId,
    pub bond: NonFungibleAsset,
    pub principal: FungibleAsset,
    pub installment: u64,
    pub maturity_unix: u32,
    pub accept_before: u32,
    pub refund_height: u32,
}

impl Serializable for Offer {
    fn write_into<W: ByteWriter>(&self, target: &mut W) {
        target.write_bytes(FORMAT);
        self.nonce.write_into(target);
        (self.genesis, self.scd, self.borrower).write_into(target);
        crate::wire::write_bond(target, self.bond);
        crate::wire::write_cash(target, self.principal);
        target.write_u64(self.installment);
        (self.maturity_unix, self.accept_before, self.refund_height).write_into(target);
    }
}

impl Deserializable for Offer {
    fn read_from<R: ByteReader>(source: &mut R) -> Result<Self, DeserializationError> {
        if source.read_slice(FORMAT.len())? != FORMAT {
            return Err(DeserializationError::InvalidValue(
                "unsupported LIFT offer format".into(),
            ));
        }
        Ok(Self {
            nonce: source.read()?,
            genesis: source.read()?,
            scd: source.read()?,
            borrower: source.read()?,
            bond: crate::wire::read_bond(source)?,
            principal: crate::wire::read_cash(source)?,
            installment: source.read()?,
            maturity_unix: source.read()?,
            accept_before: source.read()?,
            refund_height: source.read()?,
        })
    }
}

impl Offer {
    pub fn commitment(&self) -> Word {
        Hasher::hash(&self.to_bytes())
    }

    pub fn loan_terms(&self) -> LoanTerms {
        LoanTerms {
            bond: self.bond,
            principal: self.principal,
            refund_height: self.refund_height,
            offer_commitment: self.commitment(),
        }
    }

    pub fn validate_terms(&self) -> Result<()> {
        ensure!(
            self.accept_before > 0,
            "acceptance must close after genesis"
        );
        ensure!(
            self.accept_before < self.refund_height,
            "acceptance must close before refund"
        );
        Ok(())
    }

    fn check_window(&self, block: u32) -> Result<()> {
        self.validate_terms()?;
        ensure!(block < self.accept_before, "offer has expired");
        Ok(())
    }

    pub fn sign(
        &self,
        key: &AuthSecretKey,
        witness: PartialAccount,
        block: u32,
    ) -> Result<SignedOffer> {
        self.check_window(block)?;
        ensure!(
            witness.id() == self.scd && self.scd.is_private() && !witness.is_new(),
            "offer requires the confirmed private SCD account"
        );
        Ok(SignedOffer {
            offer: *self,
            key: key.public_key(),
            signature: key.sign(self.commitment()),
            witness,
        })
    }

    /// Reconstruct the VM approval from the borrower's returned signature and trusted public key.
    pub fn verify_acceptance(&self, key: &PublicKey, signature: Signature) -> Result<Approval> {
        let message = self.loan_terms().consent_message(self.borrower);
        Approval::verify(key, message, signature)
    }
}

pub struct SignedOffer {
    pub offer: Offer,
    key: PublicKey,
    signature: Signature,
    pub witness: PartialAccount,
}

impl SignedOffer {
    /// The receiver supplies their agreed terms (including chain and recipient) and trusted SCD key.
    pub fn verify(&self, expected: &Offer, scd_key: PublicKeyCommitment, block: u32) -> Result<()> {
        ensure!(
            self.offer == *expected,
            "offer differs from the borrower's agreed terms"
        );
        ensure!(
            self.key.to_commitment() == scd_key,
            "unexpected SCD signing key"
        );
        ensure!(
            self.key
                .verify(self.offer.commitment(), self.signature.clone()),
            "invalid SCD offer signature"
        );
        self.offer.check_window(block)
    }

    pub fn accept(
        &self,
        expected: &Offer,
        scd_key: PublicKeyCommitment,
        block: u32,
        borrower_key: &AuthSecretKey,
    ) -> Result<Signature> {
        self.verify(expected, scd_key, block)?;
        Ok(borrower_key.sign(self.offer.loan_terms().consent_message(self.offer.borrower)))
    }
}

impl Serializable for SignedOffer {
    fn write_into<W: ByteWriter>(&self, target: &mut W) {
        (&self.offer, &self.key, &self.signature).write_into(target);
        crate::wire::write_witness(target, &self.witness);
    }
}

impl Deserializable for SignedOffer {
    fn read_from<R: ByteReader>(source: &mut R) -> Result<Self, DeserializationError> {
        Ok(Self {
            offer: source.read()?,
            key: source.read()?,
            signature: source.read()?,
            witness: crate::wire::read_witness(source)?,
        })
    }
}

pub struct BorrowerAcceptance {
    pub signature: Signature,
    pub witness: PartialAccount,
}

impl Serializable for BorrowerAcceptance {
    fn write_into<W: ByteWriter>(&self, target: &mut W) {
        self.signature.write_into(target);
        crate::wire::write_witness(target, &self.witness);
    }
}

impl Deserializable for BorrowerAcceptance {
    fn read_from<R: ByteReader>(source: &mut R) -> Result<Self, DeserializationError> {
        Ok(Self {
            signature: source.read()?,
            witness: crate::wire::read_witness(source)?,
        })
    }
}

/// Require a single canonical message, including when it arrives through a file handoff.
pub fn decode_message<T: Deserializable + Serializable>(bytes: &[u8]) -> Result<T> {
    let value = T::read_from_bytes_with_budget(bytes, bytes.len())?;
    ensure!(value.to_bytes() == bytes, "noncanonical handoff encoding");
    Ok(value)
}
