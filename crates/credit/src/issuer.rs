//! What the stablecoin issuer does: the notes with which it mints, blocks and confiscates, and
//! what it reads from a block with its decryption key.

use anyhow::Result;
use miden_protocol::Word;
use miden_protocol::account::AccountId;
use miden_protocol::asset::{AssetAmount, FungibleAsset};
use miden_protocol::block::BlockBody;
use miden_protocol::crypto::ecdh::ecgfp5::SecretKey;
use miden_protocol::note::{Note, NoteTag};
use miden_protocol::transaction::{OutputNote, PrivateOutputNote};
use miden_standards::note::config::{
    BlocklistConfig, BlocklistConfigNote, SupplyRestrictionConfig, SupplyRestrictionConfigNote,
};
use miden_standards::note::{
    EncryptedAssetsAttachment, MintNote, MintNoteStorage, P2idNoteStorage,
};

/// The issuer's note that blocks or unblocks an account on the stablecoin faucet.
pub fn blocklist_note(
    issuer_id: AccountId,
    stablecoin_faucet_id: AccountId,
    config: BlocklistConfig,
    serial_number: Word,
) -> Result<Note> {
    Ok(BlocklistConfigNote::builder()
        .sender(issuer_id)
        .target(stablecoin_faucet_id)
        .config(config)
        .serial_number(serial_number)
        .build()?
        .into())
}

/// The issuer's note that freezes, unfreezes or confiscates an amount on the stablecoin faucet.
pub fn supply_restriction_note(
    issuer_id: AccountId,
    stablecoin_faucet_id: AccountId,
    config: SupplyRestrictionConfig,
    serial_number: Word,
) -> Result<Note> {
    Ok(SupplyRestrictionConfigNote::builder()
        .sender(issuer_id)
        .target(stablecoin_faucet_id)
        .config(config)
        .serial_number(serial_number)
        .build()?
        .into())
}

/// The issuer's note that confiscates `amount` of `account`'s stablecoins.
pub fn confiscate_note(
    issuer_id: AccountId,
    stablecoin_faucet_id: AccountId,
    account: AccountId,
    amount: AssetAmount,
    serial_number: Word,
) -> Result<Note> {
    supply_restriction_note(
        issuer_id,
        stablecoin_faucet_id,
        SupplyRestrictionConfig::Confiscate { account, amount },
        serial_number,
    )
}

/// The issuer's MINT note that makes the faucet mint `amount` stablecoins into a public P2ID
/// note for `target`, and that P2ID note.
pub fn mint_note(
    issuer_id: AccountId,
    stablecoin_faucet_id: AccountId,
    target: AccountId,
    amount: AssetAmount,
    serial_number: Word,
    p2id_serial_number: Word,
) -> Result<(Note, Note)> {
    let asset = FungibleAsset::new(stablecoin_faucet_id, amount.as_u64())?;
    let recipient = P2idNoteStorage::new(target).into_recipient(p2id_serial_number);
    let tag = NoteTag::with_account_target(target);
    let mint: Note = MintNote::builder()
        .sender(issuer_id)
        .mint_storage(MintNoteStorage::new_public_output(
            recipient.clone(),
            asset,
            tag,
        )?)
        .serial_number(serial_number)
        .build()?
        .into();
    let p2id = Note::new(
        miden_protocol::note::NoteAssets::new(vec![asset.into()])?,
        miden_protocol::note::PartialNoteMetadata::new(
            stablecoin_faucet_id,
            miden_protocol::note::NoteType::Public,
        )
        .with_tag(tag),
        recipient,
    );
    Ok((mint, p2id))
}

/// The private notes of a block whose encrypted asset attachment decrypts with the issuer's
/// `secret_key`, each with the note details the issuer learns from it.
///
/// A block holds only the headers and attachments of its private notes. The issuer accepts a
/// plaintext only if it recomputes the note's ID.
pub fn decrypt_block(
    body: &BlockBody,
    secret_key: &SecretKey,
) -> Vec<(PrivateOutputNote, EncryptedAssetsAttachment)> {
    body.output_notes()
        .filter_map(|(_, note)| {
            let OutputNote::Private(note) = note else {
                return None;
            };
            EncryptedAssetsAttachment::decrypt_and_verify_note(
                note.header(),
                note.attachments(),
                secret_key,
            )
            .map(|details| (note.clone(), details))
        })
        .collect()
}
