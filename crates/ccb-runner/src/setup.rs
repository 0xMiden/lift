//! Deploy and fund the demo accounts through transactions on the running chain.
use std::{fmt::Write as _, fs, io::ErrorKind, path::Path};

use anyhow::{Context, Result, ensure};
use drex_atomic_ccb::contracts::CcbContracts;
use drex_participant::bootstrap::{
    CCB_USER_FAUCET, create_ccb_faucet, create_wallet, load_or_create_account,
};
use miden_client::{Client, keystore::FilesystemKeyStore, transaction::TransactionRequestBuilder};
use miden_objects::account_file::AccountFile;
use miden_protocol::{
    account::{AccountId, AccountType, auth::AuthSecretKey},
    asset::{Asset, FungibleAsset},
    note::{Note, NoteType},
    utils::serde::{Deserializable, Serializable},
};
use miden_standards::{
    account::{
        auth::{Approver, AuthSingleSig},
        faucets::{FungibleFaucet, TokenName, create_singlesig_user_fungible_faucet},
        policies::{BurnPolicy, MintPolicy, TokenPolicyManager},
    },
    note::{P2idNote, P2idNoteStorage},
};

use crate::{
    files::{lock_directory, save},
    ledger::{Actor, Ledger},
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

    let brl = load_or_create_account(&state, BRL_FAUCET, create_brl_faucet)?;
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
    let fund_1_brl = payment(
        &state.join("fund_1.brl.note"),
        brl.account().id(),
        fund_1.account().id(),
        brl_asset,
    )?;
    let fund_2_brl = payment(
        &state.join("fund_2.brl.note"),
        brl.account().id(),
        fund_2.account().id(),
        brl_asset,
    )?;
    let mint_notes = [fund_1_brl, fund_2_brl];
    let participants = [
        (BRL_FAUCET, brl, None),
        ("ccb_issuer", issuer, None),
        ("borrower_1", borrower_1, None),
        ("borrower_2", borrower_2, None),
        ("fund_1", fund_1, Some(&mint_notes[0])),
        ("fund_2", fund_2, Some(&mint_notes[1])),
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
        let outputs = if label == BRL_FAUCET {
            &mint_notes[..]
        } else {
            &[]
        };
        claim_seed_notes(
            &ledger,
            label,
            &mut actor,
            [fee_note].into_iter().chain(brl_note),
            outputs,
        )
        .await?;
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
    let expected: Vec<_> = notes.iter().map(Note::id).collect();
    ledger
        .transaction("distribute-fees", distributor, request, &expected)
        .await?;
    Ok(notes)
}

pub(crate) async fn claim_seed_notes<'a>(
    ledger: &Ledger,
    stage: &str,
    actor: &mut Actor,
    notes: impl IntoIterator<Item = &'a Note>,
    outputs: &[Note],
) -> Result<()> {
    let mut inputs = Vec::new();
    for note in notes {
        inputs.push((ledger.input(actor, note).await?, None));
    }
    let request = TransactionRequestBuilder::new()
        .explicit_input_notes(inputs)
        .own_output_notes(outputs.iter().cloned())
        .build()?;
    let expected: Vec<_> = outputs.iter().map(Note::id).collect();
    ledger.transaction(stage, actor, request, &expected).await?;
    Ok(())
}

pub(crate) fn create_brl_faucet() -> Result<AccountFile> {
    let key = AuthSecretKey::new_falcon512_poseidon2();
    let faucet = FungibleFaucet::builder()
        .name(TokenName::new("Brazilian Real")?)
        .symbol("BRL".try_into()?)
        .decimals(6)
        .max_supply(100_000_000_000_000u64.try_into()?)
        .build()?;
    let policies = TokenPolicyManager::builder()
        .active_mint_policy(MintPolicy::allow_all())
        .active_burn_policy(BurnPolicy::allow_all())
        .build();
    let account = create_singlesig_user_fungible_faucet(
        rand::random(),
        faucet,
        AuthSingleSig::new(Approver::from(&key.public_key())),
        policies,
        AccountType::Public,
    )?;
    Ok(AccountFile::new(account, vec![key]))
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
                .salt(rand::random())
                .build()?
                .into();
            save(path, &note.to_bytes())?;
            Ok(note)
        }
        Err(error) => Err(error.into()),
    }
}
