//! The V1 CCB handoffs retain their original asset and account witness encodings.
use miden_protocol::{
    Word,
    account::{
        AccountStorageHeader, PartialAccount, PartialStorage, PartialStorageMap, StorageMapKey,
        StorageSlotHeader, StorageSlotType,
    },
    asset::{AssetComposition, AssetId, FungibleAsset, NonFungibleAsset, PartialVault},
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
    out.write(account.id());
    out.write(account.nonce());
    out.write(account.code());

    let storage = account.storage();
    out.write_u8(storage.header().num_slots());
    for slot in storage.header().slots() {
        out.write(slot.name());
        out.write_u8(slot.slot_type() as u8);
        out.write(slot.value());
    }
    out.write_usize(storage.maps().count());
    for map in storage.maps() {
        out.write(map.root());
        out.write(map.partial_smt());
        out.write_usize(map.entries().count());
        out.write_many(map.entries().map(|(key, _)| key));
    }

    let vault = account.vault();
    out.write(vault.partial_smt());
    out.write_usize(vault.asset_ids().count());
    out.write_many(vault.asset_ids());
    out.write(account.seed());
}

pub(crate) fn read_witness(
    src: &mut impl ByteReader,
) -> Result<PartialAccount, DeserializationError> {
    let id = src.read()?;
    let nonce = src.read()?;
    let code = src.read()?;
    let slot_count = src.read_u8()?;
    let mut slots = Vec::with_capacity(slot_count.into());
    for _ in 0..slot_count {
        let name = src.read()?;
        let kind = StorageSlotType::try_from(src.read_u8()?).map_err(invalid)?;
        slots.push(StorageSlotHeader::new(name, kind, src.read()?));
    }
    let header = AccountStorageHeader::new(slots).map_err(invalid)?;
    let map_count = src.read_usize()?;
    if map_count > header.map_slot_roots().count() {
        return Err(invalid("too many storage maps in CCB witness"));
    }
    let mut maps = Vec::with_capacity(map_count);
    for _ in 0..map_count {
        let root: Word = src.read()?;
        let tree = src.read()?;
        let keys: Vec<StorageMapKey> = src.read()?;
        let map = PartialStorageMap::try_from_parts(tree, keys).map_err(invalid)?;
        if map.root() != root {
            return Err(invalid("storage map root differs from CCB witness"));
        }
        maps.push(map);
    }
    let storage = PartialStorage::new(header, maps).map_err(invalid)?;
    let tree = src.read()?;
    let assets: Vec<AssetId> = src.read()?;
    let vault = PartialVault::try_from_parts(tree, assets).map_err(invalid)?;
    PartialAccount::new(id, nonce, code, storage, vault, src.read()?).map_err(invalid)
}
