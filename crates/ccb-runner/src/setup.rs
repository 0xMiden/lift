//! Deploy and fund the demo accounts through transactions on the running chain.
use std::{fmt::Write as _, fs, io::ErrorKind, path::Path};

use anyhow::{Context, Result, ensure};
use drex_atomic_ccb::{
    cash::{self, check_issuer_key, fresh_seal_seed, issuer_key_from_bytes, new_issuer_key},
    contracts::CcbContracts,
};
use drex_participant::{
    bootstrap::{CCB_USER_FAUCET, create_ccb_faucet, create_wallet, load_or_create_account},
    wallet::policy_faucets,
};
use miden_client::{
    Client,
    keystore::FilesystemKeyStore,
    transaction::{TransactionRequest, TransactionRequestBuilder},
};
use miden_objects::account_file::AccountFile;
use miden_protocol::{
    Word,
    account::{AccountId, AccountType, auth::AuthSecretKey},
    asset::{Asset, FungibleAsset},
    note::{Note, NoteType},
    transaction::InputNote,
    utils::serde::{Deserializable, Serializable},
};
use miden_standards::{
    account::auth::Approver,
    note::{P2idNote, P2idNoteStorage},
};

use crate::{
    files::{lock_directory, save},
    ledger::{Actor, Ledger, sealed},
};

const FEE_BALANCE: u64 = 10_000_000; // 10 USDCx
pub(crate) const FUND_BALANCE: u64 = 100_000_000_000; // 100,000 BRL
const BRL_FAUCET: &str = "faucet_brl";

pub async fn run(rpc: &str, accounts: &Path, funding_account: &Path) -> Result<()> {
    let state = accounts.join(".drex");
    let _lock = lock_directory(&state)?;
    let ledger = Ledger::connect(rpc, &state).await?;
    let chain = state.join("genesis");
    let genesis = ledger.genesis.to_hex();
    let manifest = accounts.join("accounts.tsv");
    match fs::read_to_string(&chain) {
        Ok(saved) => ensure!(
            saved == genesis,
            "this accounts directory belongs to another chain"
        ),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            ensure!(
                !manifest.try_exists()?,
                "these accounts predate the setup command. Choose a fresh accounts directory"
            );
            save(&chain, genesis.as_bytes())?;
        }
        Err(error) => return Err(error.into()),
    }
    if manifest.try_exists()? {
        let ccb = AccountFile::read(accounts.join("ccb_faucet.mac"))?;
        let scd = AccountFile::read(accounts.join("ccb_issuer.mac"))?;
        ensure!(
            ccb.account().id().is_private()
                && scd.account().id().is_private()
                && ccb.auth_secret_keys().len() == 1,
            "setup requires a private SCD and signed private CCB faucet. Choose a fresh accounts directory"
        );
        println!("LIFT accounts are ready in {}", accounts.display());
        return Ok(());
    }

    let distributor =
        AccountFile::read(funding_account).context("loading the USDCx distributor")?;
    let wallets = state.join("wallets");
    let mut distributor = ledger.actor(&wallets, &distributor).await?;
    let fee_faucet = fee_faucet(&distributor.client).await?;

    let brl = load_or_create_brl_faucet(&state, BRL_FAUCET)?;
    let contracts = CcbContracts::compile(brl.account().id())?;
    let issuer = load_or_create_account(&state, "ccb_issuer", || {
        create_wallet(rand::random(), AccountType::Private, Some(&contracts))
    })?;
    ensure!(
        issuer.account().id().is_private(),
        "setup requires a private SCD. Choose a fresh accounts directory"
    );
    let ccb = load_or_create_account(&state, CCB_USER_FAUCET, || {
        create_ccb_faucet(&contracts, issuer.account().id())
    })?;
    contracts.verify_issuer(ccb.account(), issuer.account().id())?;
    let borrower_1 = load_or_create_account(&state, "borrower_1", || {
        create_wallet(rand::random(), AccountType::Private, Some(&contracts))
    })?;
    let borrower_2 = load_or_create_account(&state, "borrower_2", || {
        create_wallet(rand::random(), AccountType::Private, Some(&contracts))
    })?;
    let fund_1 = load_or_create_account(&state, "fund_1", || {
        create_wallet(rand::random(), AccountType::Private, None)
    })?;
    let fund_2 = load_or_create_account(&state, "fund_2", || {
        create_wallet(rand::random(), AccountType::Private, None)
    })?;

    let brl_asset = FungibleAsset::new(brl.account().id(), FUND_BALANCE)?;
    let fund_1_brl = mint_payment(
        &state.join("fund_1.brl.note"),
        brl.account(),
        fund_1.account().id(),
        brl_asset,
    )?;
    let fund_2_brl = mint_payment(
        &state.join("fund_2.brl.note"),
        brl.account(),
        fund_2.account().id(),
        brl_asset,
    )?;
    // The faucet mints both notes in its first transaction. Minting seals them with the BRL
    // issuer's attachment, so the funds claim the notes that transaction returns.
    let mut mint_notes = vec![fund_1_brl, fund_2_brl];
    let participants = [
        (BRL_FAUCET, brl, None),
        ("ccb_issuer", issuer, None),
        ("borrower_1", borrower_1, None),
        ("borrower_2", borrower_2, None),
        ("fund_1", fund_1, Some(0)),
        ("fund_2", fund_2, Some(1)),
        ("ccb_faucet", ccb, None),
    ];

    // Save the exact private notes before submitting. Reruns reuse the same accounts and
    // transaction journal, including when a previous attempt stopped between transactions.
    let fee_notes = distribute_fees(
        &ledger,
        &state,
        &mut distributor,
        fee_faucet,
        participants
            .iter()
            .map(|(label, file, _)| (*label, file.account().id())),
    )
    .await?;

    let mut account_ids = String::new();
    for ((label, file, brl_note), fee_note) in participants.into_iter().zip(&fee_notes) {
        let mut actor = ledger.actor(&wallets, &file).await?;
        let is_faucet = label == BRL_FAUCET;
        let outputs = if is_faucet { &mint_notes[..] } else { &[] };
        let brl_note = brl_note.map(|index: usize| &mint_notes[index]);
        let minted = claim_seed_notes(
            &ledger,
            label,
            &mut actor,
            [fee_note].into_iter().chain(brl_note),
            outputs,
        )
        .await?;
        if is_faucet {
            mint_notes = minted;
        }
        let snapshot = AccountFile::new(actor.account().await?, file.into_parts().1);
        save(&accounts.join(format!("{label}.mac")), &snapshot.to_bytes())?;
        writeln!(account_ids, "{label}\t{}", actor.id.to_hex())?;
    }

    save(&manifest, account_ids.as_bytes())?;
    println!("LIFT accounts are ready in {}", accounts.display());
    Ok(())
}

pub(crate) async fn fee_faucet(client: &Client<FilesystemKeyStore>) -> Result<AccountId> {
    let header = client.get_latest_block_header().await?;
    Ok(client
        .get_protocol_config(header.protocol_config_commitment())
        .await?
        .fee_asset_id()
        .faucet_id())
}

pub(crate) async fn distribute_fees<'a>(
    ledger: &Ledger,
    state: &Path,
    distributor: &mut Actor,
    fee_faucet: AccountId,
    targets: impl IntoIterator<Item = (&'a str, AccountId)>,
) -> Result<Vec<Note>> {
    let asset = FungibleAsset::new(fee_faucet, FEE_BALANCE)?;
    let notes = targets
        .into_iter()
        .map(|(label, target)| {
            payment(
                &state.join(format!("{label}.fees.note")),
                distributor.id,
                target,
                asset,
            )
        })
        .collect::<Result<Vec<_>>>()?;
    let request = TransactionRequestBuilder::new()
        .own_output_notes(notes.iter().cloned())
        .build()?;
    let result = ledger
        .transaction("distribute-fees", distributor, request, &notes)
        .await?;
    notes.iter().map(|note| sealed(&result, note)).collect()
}

/// Claim the notes and create `outputs`, returned as the transaction sealed them.
pub(crate) async fn claim_seed_notes<'a>(
    ledger: &Ledger,
    stage: &str,
    actor: &mut Actor,
    notes: impl IntoIterator<Item = &'a Note>,
    outputs: &[Note],
) -> Result<Vec<Note>> {
    let notes: Vec<_> = notes.into_iter().collect();
    let mut inputs = Vec::new();
    for note in &notes {
        inputs.push((ledger.input(actor, note).await?, None));
    }
    let request = seed_request(inputs, notes, outputs, actor.id)?;
    let result = ledger.transaction(stage, actor, request, outputs).await?;
    outputs.iter().map(|note| sealed(&result, note)).collect()
}

/// Consume `inputs`, the authenticated forms of `notes`, and create `outputs`. The BRL
/// faucet mints its first notes this way.
pub fn seed_request(
    inputs: Vec<(InputNote, Option<Word>)>,
    notes: Vec<&Note>,
    outputs: &[Note],
    account: AccountId,
) -> Result<TransactionRequest> {
    let mut request = TransactionRequestBuilder::new()
        .explicit_input_notes(inputs)
        .own_output_notes(outputs.iter().cloned())
        .foreign_accounts(policy_faucets(notes, account)?);
    if !outputs.is_empty() {
        // An outgoing third-party asset may invoke its issuer's encrypted transfer policy.
        request = request.ies_seal_seed(fresh_seal_seed());
    }
    Ok(request.build()?)
}

/// File holding the BRL issuer's decryption key, next to the faucet's account file.
pub fn issuer_key_path(state: &Path, label: &str) -> std::path::PathBuf {
    state.join(format!("{label}.issuer.key"))
}

/// Create the BRL faucet with a new issuer decryption key, or load both. The faucet's storage
/// publishes the public half and every private BRL note is encrypted to it. The secret half
/// goes into its own owner-only file. Whoever reads that file can follow every BRL note.
pub(crate) fn load_or_create_brl_faucet(state: &Path, label: &str) -> Result<AccountFile> {
    let key_path = issuer_key_path(state, label);
    let file = load_or_create_account(state, label, || {
        // Save the key first. A faucet whose key was lost could never be audited.
        let secret = new_issuer_key();
        save(&key_path, &secret.to_bytes()[..])?;
        let signer = AuthSecretKey::new_falcon512_eidos();
        let account = cash::create_brl_faucet(
            rand::random(),
            Approver::from(&signer.public_key()),
            secret.public_key(),
        )?;
        Ok(AccountFile::new(account, vec![signer]))
    })?;
    let secret = fs::read(&key_path)
        .with_context(|| format!("reading the BRL issuer key {}", key_path.display()))?;
    check_issuer_key(file.account(), &issuer_key_from_bytes(&secret)?).context(
        "this BRL faucet was created without transfer tracking. Choose a fresh directory",
    )?;
    Ok(file)
}

pub(crate) fn mint_payment(
    path: &Path,
    faucet: &miden_protocol::account::Account,
    target: AccountId,
    asset: FungibleAsset,
) -> Result<Note> {
    let note = payment(path, faucet.id(), target, asset)?;
    if note.has_attachments() {
        drex_atomic_ccb::cash::check_cash_note(&note, faucet.id())?;
        return Ok(note);
    }
    let sealed = drex_atomic_ccb::cash::attach_issuer_to_mint(&note, faucet)?;
    save(path, &sealed.to_bytes())?;
    Ok(sealed)
}

pub(crate) fn payment(
    path: &Path,
    sender: AccountId,
    target: AccountId,
    asset: FungibleAsset,
) -> Result<Note> {
    match fs::read(path) {
        Ok(bytes) => {
            let note = Note::read_from_bytes(&bytes)?;
            ensure!(
                note.metadata().sender() == sender
                    && P2idNoteStorage::try_from(note.storage().items())?.target() == target
                    && note.assets().as_slice() == [Asset::from(asset)],
                "saved setup note differs from the requested payment at {}",
                path.display()
            );
            Ok(note)
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {
            let note: Note = P2idNote::builder()
                .sender(sender)
                .target(target)
                .asset(asset)
                .note_type(NoteType::Private)
                .serial_number(rand::random())
                .build()?
                .into();
            save(path, &note.to_bytes())?;
            Ok(note)
        }
        Err(error) => Err(error.into()),
    }
}
