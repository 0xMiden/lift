//! Initialize an operator-owned wallet using the pinned Miden chain.

use std::{fs, path::Path, sync::Arc};

use anyhow::{Context, Result, bail, ensure};
use drex_atomic_ccb::{contracts::CcbContracts, messages::Role};
use miden_client::{
    Client, crypto::RngExt, keystore::FilesystemKeyStore, rpc::NodeRpcClient, store::Store,
};
use miden_client_sqlite_store::SqliteStore;
use miden_objects::account_file::AccountFile;
use miden_protocol::{
    Word,
    account::{Account, AccountId, AccountType, auth::AuthSecretKey},
    block::{BlockHeader, BlockNumber},
    protocol_config::ProtocolConfig,
};
use miden_standards::account::{
    auth::{Approver, AuthSingleSig},
    wallets::BasicWallet,
};

use crate::{
    API_TOKEN_FILE,
    files::{private_dir, save},
    wallet::{
        BRL_FAUCET, CCB_ISSUER, DATABASE, KEYSTORE, PARTICIPANT_ROLE, ParticipantWallet, Rpc,
        check_role, read_setting, rpc_client, wallet_builder, write_setting,
    },
};

pub const CCB_USER_FAUCET: &str = "ccb-user-faucet";

pub async fn prepare_participant(
    state: &Path,
    role: Role,
    genesis: Word,
    brl_faucet: AccountId,
) -> Result<(ParticipantWallet, Option<ParticipantWallet>)> {
    let rpc = rpc_client()?;
    let (header, protocol) = rpc.get_genesis_block_header().await?;
    ensure!(
        header.commitment() == genesis,
        "node belongs to a different chain"
    );
    let previous = state.join("wallet.mac");
    let previous = previous
        .try_exists()?
        .then(|| AccountFile::read(previous))
        .transpose()?;
    let mut legacy = state.join("wallets").join(genesis.to_hex());
    if let Some(file) = &previous {
        legacy.push(file.account().id().to_hex());
    }
    migrate_wallet(&state.join("wallet"), state)?;
    migrate_wallet(&legacy, state)?;

    let (mut client, store) = prepare_store(state, &header, &protocol, &rpc).await?;
    check_role(store.as_ref(), role).await?;
    let configured_brl: Option<AccountId> = read_setting(&client, BRL_FAUCET).await?;
    ensure!(
        configured_brl.is_none_or(|id| id == brl_faucet),
        "wallet is already configured for a different BRL faucet"
    );
    let scd_contracts = (role == Role::Scd)
        .then(|| CcbContracts::compile(brl_faucet))
        .transpose()?;
    let account = match client.get_account_headers().await?.as_slice() {
        [(header, _)] => header.id(),
        [] => {
            ensure!(
                !state.join("wallet/wallet.sqlite3").try_exists()?
                    && !legacy.join("wallet.sqlite3").try_exists()?,
                "empty wallet store conflicts with an existing legacy store"
            );
            let file = match previous {
                Some(file) => file,
                None => {
                    let borrower_contracts = (role == Role::Borrower)
                        .then(|| CcbContracts::compile(brl_faucet))
                        .transpose()?;
                    create_wallet(
                        client.rng().random::<Word>().as_bytes(),
                        AccountType::Private,
                        scd_contracts.as_ref().or(borrower_contracts.as_ref()),
                    )?
                }
            };
            ensure!(
                file.account().id().is_private(),
                "expected a private wallet"
            );
            add_account(&mut client, &file).await?;
            file.account().id()
        }
        _ => bail!("expected one account in the participant's wallet"),
    };
    ensure!(account.is_private(), "expected a private wallet");
    write_setting(&client, BRL_FAUCET, &brl_faucet).await?;
    write_setting(&client, PARTICIPANT_ROLE, &role.name().to_owned()).await?;
    private_dir(&state.join("loan"))?;
    let token = state.join(API_TOKEN_FILE);
    if !token.try_exists()? {
        save(&token, client.rng().random::<Word>().to_hex().as_bytes())?;
    }
    let mut wallet = ParticipantWallet {
        client,
        store,
        rpc,
        account,
        genesis,
    };
    let issuer = match scd_contracts {
        Some(contracts) => {
            Some(prepare_issuer(state, &header, &protocol, &mut wallet, &contracts).await?)
        }
        None => None,
    };
    Ok((wallet, issuer))
}

/// The SCD keeps its issuer's transaction key and SDK state in a separate wallet.
async fn prepare_issuer(
    state: &Path,
    genesis: &BlockHeader,
    protocol: &ProtocolConfig,
    owner: &mut ParticipantWallet,
    contracts: &CcbContracts,
) -> Result<ParticipantWallet> {
    let saved: Option<AccountId> = read_setting(&owner.client, CCB_ISSUER).await?;
    let (id, new) = if let Some(id) = saved {
        (id, None)
    } else {
        let file = load_or_create_account(state, CCB_USER_FAUCET, || {
            create_ccb_faucet(contracts, owner.account)
        })?;
        (file.account().id(), Some(file))
    };
    let dir = issuer_dir(state, id);
    if new.is_some() {
        private_dir(&dir)?;
    } else {
        ensure!(
            dir.join(DATABASE).is_file() && dir.join(KEYSTORE).is_dir(),
            "issuer wallet is missing"
        );
    }
    let (mut client, store) = prepare_store(&dir, genesis, protocol, &owner.rpc).await?;
    if let Some(file) = new {
        match client.get_account_headers().await?.as_slice() {
            [] => add_account(&mut client, &file).await?,
            [(header, _)] if header.id() == id => (),
            _ => bail!("issuer store belongs to a different account"),
        }
    }
    let issuer = client
        .get_account(id)
        .await?
        .context("missing issuer account")?;
    contracts.verify_issuer(&issuer, owner.account)?;
    if saved.is_none() {
        write_setting(&owner.client, CCB_ISSUER, &id).await?;
    }
    Ok(ParticipantWallet {
        client,
        store,
        rpc: owner.rpc.clone(),
        account: id,
        genesis: owner.genesis,
    })
}

pub fn issuer_dir(state: &Path, issuer: AccountId) -> std::path::PathBuf {
    state.join("issuers").join(issuer.to_hex())
}

async fn prepare_store(
    state: &Path,
    genesis: &BlockHeader,
    protocol: &ProtocolConfig,
    rpc: &Arc<Rpc>,
) -> Result<(Client<FilesystemKeyStore>, Arc<SqliteStore>)> {
    let store = Arc::new(SqliteStore::new(state.join(DATABASE)).await?);
    if let Some((stored, _)) = store.get_block_header_by_num(BlockNumber::GENESIS).await? {
        ensure!(
            stored.commitment() == genesis.commitment(),
            "wallet belongs to a different chain"
        );
    } else {
        store.insert_genesis(genesis, Some(protocol)).await?;
    }
    // The SDK pins the shared RPC client from the verified genesis and the protocol
    // configuration it commits to, both stored above.
    let client = wallet_builder(state, &store, rpc)?
        .tx_discard_delta(None)
        .build()
        .await?;
    Ok((client, store))
}

async fn add_account(client: &mut Client<FilesystemKeyStore>, file: &AccountFile) -> Result<()> {
    let keys = client
        .authenticator()
        .context("wallet key store is missing")?;
    for key in file.auth_secret_keys() {
        keys.store_key(key)?;
    }
    client.add_account(file.account(), false).await?;
    Ok(())
}

pub fn create_wallet(
    seed: [u8; 32],
    kind: AccountType,
    contracts: Option<&CcbContracts>,
) -> Result<AccountFile> {
    let key = AuthSecretKey::new_falcon512_eidos();
    let mut builder = Account::builder(seed)
        .account_type(kind)
        .with_component(BasicWallet)
        .with_component(AuthSingleSig::new(Approver::from(&key.public_key())));
    if let Some(contracts) = contracts {
        builder = builder.with_component(contracts.approval_component().clone());
    }
    Ok(AccountFile::new(builder.build()?, vec![key]))
}

pub fn create_ccb_faucet(contracts: &CcbContracts, scd: AccountId) -> Result<AccountFile> {
    let key = AuthSecretKey::new_falcon512_eidos();
    let account =
        contracts.create_faucet(rand::random(), scd, Approver::from(&key.public_key()))?;
    Ok(AccountFile::new(account, vec![key]))
}

pub fn load_or_create_account(
    state: &Path,
    label: &str,
    create: impl FnOnce() -> Result<AccountFile>,
) -> Result<AccountFile> {
    let path = state.join(format!("{label}.mac"));
    if path.try_exists()? {
        return Ok(AccountFile::read(&path)?);
    }
    let file = create()?;
    save(&path, &file.to_bytes())?;
    Ok(file)
}

fn migrate_wallet(from: &Path, to: &Path) -> Result<()> {
    let old_database = from.join("wallet.sqlite3");
    let database = to.join(DATABASE);
    if database.try_exists()? || !old_database.try_exists()? {
        return Ok(());
    }
    // Move the database last so a retry can finish moving its keys and SQLite journals.
    for (old_name, new_name) in [
        ("keys", KEYSTORE),
        ("wallet.sqlite3-wal", "store.sqlite3-wal"),
        ("wallet.sqlite3-shm", "store.sqlite3-shm"),
        ("wallet.sqlite3-journal", "store.sqlite3-journal"),
    ] {
        let old = from.join(old_name);
        if old.try_exists()? {
            let new = to.join(new_name);
            ensure!(
                !new.try_exists()?,
                "wallet migration would replace {}",
                new.display()
            );
            fs::rename(&old, &new).with_context(|| format!("moving {}", old.display()))?;
        }
    }
    #[cfg(unix)]
    fs::File::open(to)?.sync_all()?;
    fs::rename(&old_database, &database).with_context(|| {
        format!(
            "moving {} to {}",
            old_database.display(),
            database.display()
        )
    })?;
    #[cfg(unix)]
    {
        fs::File::open(to)?.sync_all()?;
        fs::File::open(from)?.sync_all()?;
    }
    Ok(())
}
