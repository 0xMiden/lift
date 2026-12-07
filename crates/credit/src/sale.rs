//! The sale of a bond from its holder to another investor before repayment.
//!
//! This is not part of the protocol's `credit_issuance` test. It uses the same note as the
//! issuance: a private SWAP note that offers the bond for stablecoins, with a private P2ID
//! payback note to the seller. The seller hands the buyer the loan's terms and the details of
//! the sale off-chain.

use anyhow::Result;
use miden_protocol::account::AccountId;
use miden_protocol::asset::{Asset, AssetAmount, FungibleAsset, NonFungibleAsset};
use miden_protocol::note::{
    Note, NoteAssets, NoteAttachments, NoteMetadata, NoteTag, NoteType, PartialNoteMetadata,
};
use miden_protocol::utils::serde::{
    ByteReader, ByteWriter, Deserializable, DeserializationError, Serializable,
};
use miden_protocol::{Hasher, Word};
use miden_standards::note::{P2idNoteStorage, SwapNote};

/// What the seller and the buyer of a bond agree on. Both derive the notes of the sale from it.
#[derive(Clone, Copy, Debug)]
pub struct BondSale {
    pub seller_id: AccountId,
    pub buyer_id: AccountId,
    pub bond: NonFungibleAsset,
    pub stablecoin_faucet_id: AccountId,
    pub price: AssetAmount,
    pub salt: Word,
}

// The details of a sale travel from the seller to the buyer off-chain.
impl Serializable for BondSale {
    fn write_into<W: ByteWriter>(&self, target: &mut W) {
        self.seller_id.write_into(target);
        self.buyer_id.write_into(target);
        target.write(miden_protocol::asset::AssetComposition::None);
        target.write(self.bond.faucet_id());
        target.write(self.bond.to_value_word());
        self.stablecoin_faucet_id.write_into(target);
        target.write_u64(self.price.as_u64());
        self.salt.write_into(target);
    }
}

impl Deserializable for BondSale {
    fn read_from<R: ByteReader>(source: &mut R) -> Result<Self, DeserializationError> {
        Ok(Self {
            seller_id: AccountId::read_from(source)?,
            buyer_id: AccountId::read_from(source)?,
            bond: {
                if !source
                    .read::<miden_protocol::asset::AssetComposition>()?
                    .is_none()
                {
                    return Err(DeserializationError::InvalidValue(
                        "expected a non-fungible sale asset".into(),
                    ));
                }
                NonFungibleAsset::from_parts(source.read()?, source.read()?)
            },
            stablecoin_faucet_id: AccountId::read_from(source)?,
            price: crate::terms::read_amount(source)?,
            salt: Word::read_from(source)?,
        })
    }
}

impl BondSale {
    fn serial_number(&self, domain: u32) -> Word {
        Hasher::hash_double_word(&[self.salt, Word::from([domain, 0, 0, 0])])
    }

    pub fn price(&self) -> Result<Asset> {
        Ok(FungibleAsset::new(self.stablecoin_faucet_id, self.price.as_u64())?.into())
    }

    fn payment_recipient(&self) -> miden_protocol::note::NoteRecipient {
        P2idNoteStorage::new(self.seller_id).into_recipient(self.serial_number(1))
    }

    /// The private SWAP note in which the seller offers the bond for the price.
    pub fn sale_note(&self) -> Result<Note> {
        Ok(SwapNote::builder()
            .sender(self.seller_id)
            .offered_asset(self.bond)
            .requested_asset(self.price()?)
            .serial_number(self.serial_number(0))
            .note_type(NoteType::Private)
            .payback_note_type(NoteType::Private)
            .payback_recipient(self.payment_recipient())
            .payback_tag(NoteTag::with_account_target(self.seller_id))
            .build()?
            .into())
    }

    /// The private P2ID note paying the price to the seller, as both parties expect it before
    /// it is on-chain. The buyer creates it by filling the sale note. It holds the stablecoin,
    /// so its on-chain ID includes what the stablecoin's send policy attached (see
    /// [`crate::terms::sealed`]).
    pub fn expected_payment_note(&self) -> Result<Note> {
        let metadata = PartialNoteMetadata::new(self.buyer_id, NoteType::Private)
            .with_tag(NoteTag::with_account_target(self.seller_id));
        let metadata = NoteMetadata::new(metadata, &NoteAttachments::default());
        Ok(Note::new(
            NoteAssets::new(vec![self.price()?])?,
            *metadata.partial_metadata(),
            self.payment_recipient(),
        ))
    }
}
