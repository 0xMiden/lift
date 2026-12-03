//! The original CCB asset encodings are part of signed offer commitments.
use miden_objects::{DecodeMessage, Verify, prost::Message, proto};
use miden_protocol::{
    account::PartialAccount,
    asset::{AssetComposition, AssetId, FungibleAsset, NonFungibleAsset},
    utils::serde::{ByteReader, ByteWriter, DeserializationError},
};

fn invalid(error: impl std::fmt::Display) -> DeserializationError {
    DeserializationError::InvalidValue(error.to_string())
}

pub(crate) fn write_cash(out: &mut impl ByteWriter, cash: FungibleAsset) {
    out.write(cash.id());
    out.write_u64(cash.amount().as_u64());
}

pub(crate) fn read_cash(src: &mut impl ByteReader) -> Result<FungibleAsset, DeserializationError> {
    let id: AssetId = src.read()?;
    if !id.composition().is_fungible() {
        return Err(invalid("expected a fungible asset"));
    }
    FungibleAsset::new(id.faucet_id(), src.read_u64()?).map_err(invalid)
}

pub(crate) fn write_bond(out: &mut impl ByteWriter, bond: NonFungibleAsset) {
    out.write(AssetComposition::None);
    out.write(bond.faucet_id());
    out.write(bond.to_value_word());
}

pub(crate) fn read_bond(
    src: &mut impl ByteReader,
) -> Result<NonFungibleAsset, DeserializationError> {
    if !src.read::<AssetComposition>()?.is_none() {
        return Err(invalid("expected a non-fungible asset"));
    }
    Ok(NonFungibleAsset::from_parts(src.read()?, src.read()?))
}

pub(crate) fn write_witness(out: &mut impl ByteWriter, account: &PartialAccount) {
    out.write(proto::account::PartialAccount::from(account).encode_to_vec());
}

pub(crate) fn read_witness(
    src: &mut impl ByteReader,
) -> Result<PartialAccount, DeserializationError> {
    let bytes: Vec<u8> = src.read()?;
    proto::account::PartialAccount::decode(bytes.as_slice())
        .map_err(invalid)?
        .decode_fields()
        .map_err(invalid)?
        .verify()
        .map_err(invalid)
}
