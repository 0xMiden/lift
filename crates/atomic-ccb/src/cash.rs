//! The BRL token and the notes that carry it.
//!
//! The BRL faucet's send policy encrypts the details of every private note holding BRL to the
//! issuer's key and appends the ciphertext to the note as an attachment. The attachment is part
//! of the note's ID and nullifier, so a party that prepared a BRL note off-chain learns its
//! on-chain identity only from the transaction that sealed it.

use anyhow::{Context, Result, ensure};
use miden_protocol::account::{Account, AccountId, AccountType, AssetCallbackFlag};
use miden_protocol::crypto::ecdh::ecgfp5::{PublicKey, SecretKey};
use miden_protocol::note::{Note, NoteAttachments, NoteHeader};
use miden_protocol::transaction::IesSealSeed;
use miden_standards::account::auth::{Approver, AuthSingleSig};
use miden_standards::account::faucets::{
    FungibleFaucet, TokenName, create_singlesig_user_fungible_faucet,
};
use miden_standards::account::policies::{BurnPolicy, MintPolicy, SendPolicy, TokenPolicyManager};
use miden_standards::note::{EncryptedAssetsAttachment, EncryptedAssetsIssuerKey};

/// The issuer's decryption key is 40 bytes on disk.
pub const ISSUER_KEY_BYTES: usize = 40;

/// Build the public BRL faucet. Its send policy encrypts every private BRL note to `issuer_key`.
///
/// The policy registers the faucet's asset callbacks, which the account ID commits to, so the
/// policy cannot be added to an existing faucet.
pub fn create_brl_faucet(
    seed: [u8; 32],
    approver: Approver,
    issuer_key: PublicKey,
) -> Result<Account> {
    let faucet = FungibleFaucet::builder()
        .name(TokenName::new("Brazilian Real")?)
        .symbol("BRL".try_into()?)
        .decimals(6)
        .max_supply(100_000_000_000_000u64.try_into()?)
        .build()?;
    let policies = TokenPolicyManager::builder()
        .active_mint_policy(MintPolicy::allow_all())
        .active_burn_policy(BurnPolicy::allow_all())
        .active_send_policy(SendPolicy::with_encrypted_assets(
            EncryptedAssetsIssuerKey::new(issuer_key),
        ))
        .build();
    let account = create_singlesig_user_fungible_faucet(
        seed,
        faucet,
        AuthSingleSig::new(approver),
        policies,
        AccountType::Public,
    )?;
    ensure!(
        runs_transfer_policy(account.id()),
        "the BRL faucet must run its transfer callbacks"
    );
    Ok(account)
}

/// A fresh decryption key for the BRL issuer.
pub fn new_issuer_key() -> SecretKey {
    SecretKey::with_rng(&mut rand::rng())
}

/// The key the faucet's public storage tells senders to encrypt to.
pub fn issuer_public_key(faucet: &Account) -> Result<PublicKey> {
    let [head, tail] = EncryptedAssetsIssuerKey::slot_names();
    let head = faucet
        .storage()
        .get_item(head)
        .context("the BRL faucet has no issuer key")?;
    let tail = faucet.storage().get_item(tail)?;
    PublicKey::from_elements([head[0], head[1], head[2], head[3], tail[0]])
        .ok()
        .context("the BRL faucet's issuer key is invalid")
}

/// A decryption key is the issuer's only if the faucet encrypts to its public half.
pub fn check_issuer_key(faucet: &Account, key: &SecretKey) -> Result<()> {
    ensure!(
        issuer_public_key(faucet)? == key.public_key(),
        "the issuer key does not match the key in the BRL faucet's storage"
    );
    Ok(())
}

pub fn issuer_key_from_bytes(bytes: &[u8]) -> Result<SecretKey> {
    let bytes: &[u8; ISSUER_KEY_BYTES] = bytes
        .try_into()
        .ok()
        .with_context(|| format!("the issuer key file must hold {ISSUER_KEY_BYTES} bytes"))?;
    SecretKey::from_bytes(bytes)
        .ok()
        .context("the issuer key file does not hold a valid key")
}

/// A transaction that seals a private BRL note needs a seed for the encryption. Each
/// transaction gets its own. A retry of the same recorded transaction reuses its seed.
pub fn fresh_seal_seed() -> IesSealSeed {
    IesSealSeed::new(rand::random())
}

/// Whether moving this faucet's token runs the faucet's transfer callbacks. A transaction
/// that does so needs the faucet's public state.
pub fn runs_transfer_policy(faucet: AccountId) -> bool {
    faucet.asset_callback_flag() == AssetCallbackFlag::Enabled
}

/// Compare a prepared note with a published one by everything their creator chose: sender,
/// type, tag, assets and spending rules. Attachments added when the note was sealed are left out.
pub fn same_details(note: &Note, header: &NoteHeader) -> bool {
    note.details_commitment() == header.details_commitment()
        && note.metadata().partial_metadata() == header.metadata().partial_metadata()
}

/// A faucet's own freshly minted asset bypasses its transfer callbacks. The signing BRL
/// issuer supplies the same encrypted details explicitly when minting a private note.
pub fn attach_issuer_to_mint(note: &Note, faucet: &Account) -> Result<Note> {
    use miden_protocol::crypto::ies::ecgfp5_eidos;
    use miden_protocol::note::{NoteAttachment, NoteAttachmentContent};
    ensure!(
        note.metadata().sender() == faucet.id()
            && note.metadata().is_private()
            && note
                .assets()
                .iter()
                .all(|asset| asset.faucet_id() == faucet.id()),
        "expected a private BRL mint"
    );
    if note.has_attachments() {
        check_cash_note(note, faucet.id())?;
        return Ok(note.clone());
    }
    let details = EncryptedAssetsAttachment::new(
        note.recipient().serial_num(),
        note.script().root(),
        note.storage().commitment(),
        note.assets().clone(),
    );
    let envelope = ecgfp5_eidos::seal_with_rng(
        &issuer_public_key(faucet)?,
        &details.to_elements(),
        &EncryptedAssetsAttachment::IES_CONTEXT,
        &mut rand::rng(),
    )?;
    let elements = envelope.to_elements();
    let (words, remainder) = elements.as_chunks::<4>();
    ensure!(
        remainder.is_empty(),
        "encrypted mint details do not fill whole words"
    );
    let content = NoteAttachmentContent::new(words.iter().copied().map(Into::into).collect())?;
    let attachment = NoteAttachment::new(EncryptedAssetsAttachment::ATTACHMENT_SCHEME, content);
    Ok(seal(note, &NoteAttachments::new(vec![attachment])?))
}

/// A private note holding BRL carries the issuer's encrypted attachment and nothing else.
pub fn check_cash_note(note: &Note, brl_faucet: AccountId) -> Result<()> {
    ensure!(
        note.assets()
            .iter()
            .any(|asset| asset.faucet_id() == brl_faucet),
        "note {} holds no BRL",
        note.id()
    );
    let attachments = note.attachments();
    if note.metadata().is_private() && runs_transfer_policy(brl_faucet) {
        ensure!(
            attachments.num_attachments() == 1
                && attachments
                    .find(EncryptedAssetsAttachment::ATTACHMENT_SCHEME)
                    .is_some(),
            "BRL note {} must carry exactly the token issuer's attachment",
            note.id()
        );
    } else {
        ensure!(
            attachments.is_empty(),
            "BRL note {} carries an unexpected attachment",
            note.id()
        );
    }
    Ok(())
}

/// Give a note prepared off-chain the attachments it was sealed with.
pub fn seal(note: &Note, attachments: &NoteAttachments) -> Note {
    let (assets, metadata, recipient, _) = note.clone().into_parts();
    Note::with_attachments(
        assets,
        metadata.into_partial_metadata(),
        recipient,
        attachments.clone(),
    )
}

/// Find the prepared note among the notes a transaction created or a block recorded, and
/// return it as sealed there. Exactly one of them may match.
pub fn sealed_output<'a>(
    note: &Note,
    outputs: impl IntoIterator<Item = (&'a NoteHeader, &'a NoteAttachments)>,
) -> Result<Note> {
    let mut matches = outputs
        .into_iter()
        .filter(|(header, _)| same_details(note, header));
    let (header, attachments) = matches
        .next()
        .context("the transaction did not create the agreed note")?;
    ensure!(
        matches.next().is_none(),
        "the transaction created the agreed note more than once"
    );
    let sealed = seal(note, attachments);
    ensure!(
        sealed.id() == header.id(),
        "sealed note differs from the note the transaction created"
    );
    Ok(sealed)
}
