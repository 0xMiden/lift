//! Enrolment of the role backends: each role creates its own wallet and message keys, a
//! provisioner that holds no role's key funds the wallets and hands every role the same
//! directory of public contacts.
//!
//! A role and the provisioner exchange files in that role's enrolment directory, which no
//! other role mounts. Only public data and the role's own funding note cross it:
//!
//! | File | From | Content |
//! | --- | --- | --- |
//! | `contact.json` | role | its account, message keys and address |
//! | `funding.bin` | provisioner | the role's private note of the fee asset |
//! | `stablecoin.txt` | authority | the stablecoin faucet it deployed |
//! | `directory.json` | provisioner | the chain, the stablecoin, the lending pool and every role's contact |
//!
//! The lending pool is no role: it is a public network account without a key. The provisioner
//! creates and deploys it, since it holds the fee asset a deployment needs and the pool's terms
//! are public. The issuer's bootstrap then funds it with stablecoins, as it mints every other
//! starting balance. The pool's desk backend reads `pool/pool.json`, which names public
//! accounts only.

use std::{fs, path::Path};

use crate::credit::issuance::scd_account;
use anyhow::{Context, Result, ensure};
use drex_atomic_ccb::{
    cash::{issuer_key_from_bytes, issuer_public_key, new_issuer_key},
    offer::decode_message,
};
use drex_credit::pool::{self, PoolTerms};
use drex_participant::{
    API_TOKEN_FILE,
    bootstrap::{create_wallet, load_or_create_account},
};
use miden_objects::account_file::AccountFile;
use miden_protocol::{
    Word,
    account::{Account, AccountId, AccountType},
    asset::AssetId,
    note::Note,
    utils::serde::Serializable,
};
use miden_standards::{
    account::{access::Ownable2Step, fees::FeePolicyManager},
    note::EncryptedAssetsIssuerKey,
};

use super::{
    super::{Net, Stablecoin},
    HOLDERS, Starting,
    messages::Role,
    role::{BOND_KEY, Backend, ISSUER_KEY, NFT_FAUCET, Party, WALLET},
    transport::{ContactFile, DirectoryFile, PEER_FILE, load_or_create_identity},
};
use crate::{
    files::{private_dir, save, save_enrollment},
    handoff::{HANDOFF_TIMEOUT, receive_bytes},
};

const CONTACT: &str = "contact.json";
const FUNDING: &str = "funding.bin";
const STABLECOIN: &str = "stablecoin.txt";
const DIRECTORY: &str = "directory.json";
const STABLECOIN_FAUCET: &str = "stablecoin-faucet.id";
const STARTING_DONE: &str = "starting-balances.done";
const POOL_ACCOUNT: &str = "pool.mac";
const POOL_SERIALS: &str = "pool-capital.serials";
const POOL_FUNDED: &str = "pool-capital.done";
/// The directory of the pool's desk backend, next to the roles' enrolment directories.
pub(super) const POOL_DIRECTORY: &str = "pool.json";
/// How many blocks a fund has to redeem a bond, and the pool's fee in basis points.
const POOL_TERM: u32 = 20;
const POOL_FEE: u16 = 200;

/// What the pool's desk backend knows: public accounts and nothing else. The funds are named so
/// that the desk can say which fund pledged a bond. The pool's deals name those accounts on
/// the chain anyway.
#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
pub(super) struct PoolDirectory {
    pub genesis: String,
    pub pool: String,
    pub stablecoin: String,
    /// The faucet whose bonds the pool takes: the originator's.
    pub collateral: String,
    pub funds: Vec<(Role, String)>,
}

/// Both journal entries depend on the faucet ID. Reuse the account file the deployer
/// writes before sending the fee note, including on retries of earlier bootstraps.
fn load_or_create_faucet(
    state: &Path,
    issuer: AccountId,
    fee_faucet: AccountId,
) -> Result<Account> {
    let key_path = state.join(ISSUER_KEY);
    let read_key =
        || issuer_key_from_bytes(&fs::read(&key_path).context("reading the issuer's key")?);
    let file = load_or_create_account(state, Stablecoin::FAUCET_LABEL, || {
        // A previous attempt may have saved the key before creating the account.
        if !key_path.try_exists()? {
            save(&key_path, &new_issuer_key().to_bytes()[..])?;
        }
        let faucet = Stablecoin::new_faucet(issuer, &read_key()?, fee_faucet)?;
        Ok(AccountFile::new(faucet, vec![]))
    })?;
    let (faucet, _) = file.into_parts();
    drex_credit::faucets::token_supply(&faucet).context("reading the saved stablecoin faucet")?;
    ensure!(
        faucet.is_new()
            && faucet.is_public()
            && Ownable2Step::try_from_storage(faucet.storage())?.owner() == Some(issuer)
            && issuer_public_key(&faucet)? == read_key()?.public_key()
            && FeePolicyManager::fee_asset_id_from_storage(&faucet.storage().to_header())
                == Some(AssetId::new_fungible(fee_faucet)),
        "the saved stablecoin faucet does not match this issuer, key or fee asset"
    );
    Ok(faucet)
}

/// The claim can commit before the ID is saved. In that case only the file is missing.
async fn finish_faucet_deployment(
    path: &Path,
    faucet: Account,
    deployed: Option<Account>,
    deploy: impl AsyncFnOnce(Account) -> Result<AccountId>,
) -> Result<()> {
    let id = faucet.id();
    let confirmed = match deployed {
        Some(account) => {
            ensure!(!account.is_new(), "the stablecoin faucet is not deployed");
            account.id()
        }
        None => deploy(faucet).await?,
    };
    ensure!(
        confirmed == id,
        "the deployed stablecoin faucet has another ID"
    );
    save(path, id.to_hex().as_bytes())
}

/// Prepare one role in its own volume: wallet, message keys and API token, its funding, the
/// faucet it controls if it has one, and the directory of its peers. Safe to run again.
pub async fn bootstrap(
    role: &str,
    rpc: &str,
    state: &Path,
    enrollment: &Path,
    url: &str,
    starting: Starting,
) -> Result<()> {
    let role = Role::parse(role).with_context(|| format!("there is no role `{role}`"))?;
    private_dir(state)?;
    let identity = load_or_create_identity(state)?;
    let token = state.join(API_TOKEN_FILE);
    if !token.try_exists()? {
        save(
            &token,
            Word::from(rand::random::<[u32; 4]>()).to_hex().as_bytes(),
        )?;
    }
    // The issuer reads the balances of the holder and the recovery account from the chain.
    let kind = match role {
        Role::Holder | Role::Recovery => AccountType::Public,
        _ => AccountType::Private,
    };
    let wallet = load_or_create_account(state, WALLET, || {
        if role == Role::Originator {
            let path = state.join(BOND_KEY);
            if !path.try_exists()? {
                save(&path, &new_issuer_key().to_bytes()[..])?;
            }
            let key = drex_atomic_ccb::cash::issuer_key_from_bytes(&fs::read(path)?)?;
            scd_account(EncryptedAssetsIssuerKey::new(key.public_key()))
        } else {
            create_wallet(rand::random(), kind, None)
        }
    })?;
    let account = wallet.account().id();
    let contact = ContactFile::new(role, account, &identity.contact(), url);
    save_enrollment(
        &enrollment.join(CONTACT),
        &serde_json::to_vec_pretty(&contact)?,
    )?;
    println!("{} enrolled as {}", role.name(), account.to_hex());

    let funding: Note =
        decode_message(&receive_bytes(&enrollment.join(FUNDING), HANDOFF_TIMEOUT).await?)?;
    let (mut net, mut actor) = Net::open(rpc, state, &wallet).await?;
    net.scope = "bootstrap".into();
    // a wallet's first transaction deploys it
    if net.spent_at(funding.nullifier(), 0.into()).await?.is_none() {
        // Every role is funded in the same block. Proving a transaction takes a few gigabytes
        // of memory, so on a small host the roles take turns.
        let turn = std::env::var("CREDIT_BOOTSTRAP_STAGGER_SECONDS")
            .ok()
            .and_then(|seconds| seconds.parse::<u64>().ok())
            .unwrap_or(0);
        tokio::time::sleep(std::time::Duration::from_secs(turn * role as u64)).await;
        net.claim("claims-fees", &mut actor, &[funding]).await?;
    }

    match role {
        Role::Originator => save(&state.join(NFT_FAUCET), account.to_hex().as_bytes())?,
        Role::Authority => {
            let path = state.join(STABLECOIN_FAUCET);
            if !path.try_exists()? {
                let faucet = load_or_create_faucet(state, account, net.fee_faucet)?;
                let deployed = net.deployed(faucet.id()).await?;
                finish_faucet_deployment(&path, faucet, deployed, async |faucet| {
                    net.deploy_network_account(Stablecoin::FAUCET_LABEL, &mut actor, faucet)
                        .await
                })
                .await?;
            }
            save_enrollment(&enrollment.join(STABLECOIN), &fs::read(&path)?)?;
        }
        _ => {}
    }

    let bytes = receive_bytes(&enrollment.join(DIRECTORY), HANDOFF_TIMEOUT).await?;
    let file: DirectoryFile = serde_json::from_slice(&bytes)?;
    let directory = file.validate(Some(role))?;
    ensure!(
        directory.genesis == net.ledger.genesis,
        "the directory belongs to a different chain"
    );
    ensure!(
        directory.account(role)? == account,
        "the directory names another account for this role"
    );
    if role == Role::Authority {
        let deployed = fs::read_to_string(state.join(STABLECOIN_FAUCET))?;
        ensure!(
            directory.stablecoin == AccountId::from_hex(deployed.trim())?,
            "the directory names another stablecoin faucet"
        );
    }
    save(&state.join(PEER_FILE), &bytes)?;
    // Release the wallet's store before the issuer's backend opens it again.
    drop(actor);
    drop(net);

    // The issuer mints the starting balances and leaves the notes' details in its outbox,
    // from where its backend delivers them. Each account holder claims its own.
    let done = state.join(STARTING_DONE);
    if role == Role::Authority && !done.try_exists()? {
        let mut backend = Backend::open(state, role, rpc).await?;
        backend.net.scope = "bootstrap".into();
        let amounts = [
            starting.creditor,
            starting.investor,
            starting.borrower,
            starting.holder,
            0,
        ];
        for (holder, amount) in HOLDERS.into_iter().zip(amounts) {
            if amount == 0 {
                continue;
            }
            let target = (holder, backend.messenger.directory.account(holder)?);
            let Party::Authority(authority) = &mut backend.party else {
                unreachable!("the issuer's backend");
            };
            let (_, outbox) = authority.mint(&mut backend.net, target, amount).await?;
            backend.send(&outbox)?;
            backend.save()?;
        }
        save(&done, &[])?;
    }
    // The issuer funds the lending pool: it mints to its own wallet and sends the stablecoins
    // on in a note the network executes against the pool. The serials are saved first, so a
    // second run derives the same notes and the journal finds what the first one sent.
    let funded = state.join(POOL_FUNDED);
    if role == Role::Authority
        && let Some(pool) = directory.pool.filter(|_| starting.pool > 0)
        && !funded.try_exists()?
    {
        let mut backend = Backend::open(state, role, rpc).await?;
        backend.net.scope = "bootstrap".into();
        let path = state.join(POOL_SERIALS);
        if !path.try_exists()? {
            let serials: [Word; 3] = [rand::random(), rand::random(), rand::random()];
            save(&path, &serials.to_bytes())?;
        }
        let serials: [Word; 3] = decode_message(&fs::read(&path)?)?;
        // the provisioner hands out the directory before it has deployed the pool
        let waiting = tokio::time::Instant::now() + HANDOFF_TIMEOUT;
        while backend.net.deployed(pool).await?.is_none() {
            ensure!(
                tokio::time::Instant::now() < waiting,
                "the lending pool was not deployed"
            );
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        }
        let Party::Authority(authority) = &mut backend.party else {
            unreachable!("the issuer's backend");
        };
        authority
            .fund_pool(
                &mut backend.net,
                pool,
                starting.pool,
                serials,
                directory.first_block,
            )
            .await?;
        backend.save()?;
        save(&funded, &[])?;
    }
    println!("{} is ready", role.name());
    Ok(())
}

/// Fund the enrolled wallets from the distributor and give every role the directory. The
/// provisioner holds the distributor's key and no role's key. Safe to run again.
pub async fn provision(
    rpc: &str,
    state: &Path,
    enrollments: &Path,
    funding_account: &Path,
    pool_max_loan: u32,
) -> Result<()> {
    private_dir(state)?;
    let mut contacts = Vec::new();
    for role in Role::ALL {
        let path = enrollments.join(role.name()).join(CONTACT);
        let contact: ContactFile =
            serde_json::from_slice(&receive_bytes(&path, HANDOFF_TIMEOUT).await?)?;
        ensure!(
            contact.role == role,
            "the {} enrolled as another role",
            role.name()
        );
        contacts.push(contact);
    }
    let accounts = contacts
        .iter()
        .map(|contact| Ok(AccountId::from_hex(&contact.account)?))
        .collect::<Result<Vec<_>>>()?;

    let mut net = Net::connect(rpc, state, funding_account).await?;
    net.scope = "provision".into();
    let first_block = state.join("first-block");
    if !first_block.try_exists()? {
        save(
            &first_block,
            net.tip().await?.as_u32().to_string().as_bytes(),
        )?;
    }
    let first_block: u32 = fs::read_to_string(first_block)?.trim().parse()?;

    // Record the funding notes before handing them out, so a second run funds nobody twice.
    let funded = |role: Role| state.join(format!("funding-{}.bin", role.name()));
    if !funded(Role::ALL[0]).try_exists()? {
        let notes = net.fund(&accounts).await?;
        for (role, note) in Role::ALL.into_iter().zip(&notes).rev() {
            save(&funded(role), &note.to_bytes())?;
        }
    }
    for role in Role::ALL {
        save_enrollment(
            &enrollments.join(role.name()).join(FUNDING),
            &fs::read(funded(role))?,
        )?;
    }

    let authority = enrollments.join(Role::Authority.name()).join(STABLECOIN);
    let stablecoin = String::from_utf8(receive_bytes(&authority, HANDOFF_TIMEOUT).await?)?;
    let stablecoin = AccountId::from_hex(stablecoin.trim())?;
    let deployed = net.public_account(stablecoin).await?;
    ensure!(
        drex_credit::faucets::token_supply(&deployed).is_ok(),
        "the issuer registered an account that is not its stablecoin faucet"
    );
    // The lending pool: created once, with the terms it keeps for good. Its ID follows from
    // the saved account, so the roles get their directories before it is deployed.
    let terms = PoolTerms {
        stablecoin_faucet_id: stablecoin,
        collateral_faucet_id: accounts[Role::Originator as usize],
        term: POOL_TERM,
        fee: POOL_FEE,
        max_loan: pool_max_loan,
    };
    let pool_file = state.join(POOL_ACCOUNT);
    if !pool_file.try_exists()? {
        let account = pool::create_pool(rand::random(), terms, net.fee_faucet)?;
        save(&pool_file, &AccountFile::new(account, vec![]).to_bytes())?;
    }
    let pool_account = AccountFile::read(&pool_file)
        .context("reading the lending pool's account")?
        .account()
        .clone();
    let pool = pool_account.id();
    let directory = DirectoryFile {
        genesis: net.ledger.genesis.to_hex(),
        stablecoin: stablecoin.to_hex(),
        first_block,
        pool: Some(pool.to_hex()),
        peers: contacts,
    };
    directory.validate(None)?;
    // Each role gets the contacts it has to do with. A fund and the borrower get none of each
    // other: the originator stands between them.
    for role in Role::ALL {
        let bytes = serde_json::to_vec_pretty(&directory.for_role(role))?;
        save_enrollment(&enrollments.join(role.name()).join(DIRECTORY), &bytes)?;
    }
    let funds = [Role::Creditor, Role::Investor]
        .map(|role| (role, accounts[role as usize].to_hex()))
        .to_vec();
    let pool_directory = PoolDirectory {
        genesis: directory.genesis.clone(),
        pool: pool.to_hex(),
        stablecoin: stablecoin.to_hex(),
        collateral: terms.collateral_faucet_id.to_hex(),
        funds,
    };
    private_dir(&enrollments.join("pool"))?;
    save_enrollment(
        &enrollments.join("pool").join(POOL_DIRECTORY),
        &serde_json::to_vec_pretty(&pool_directory)?,
    )?;
    println!("funded and enrolled {} roles", Role::ALL.len());

    // Deploy the pool with the distributor's fee asset. Nobody holds a key for it: this is
    // the one transaction of a network account that a user submits.
    if net.deployed(pool).await?.is_none() {
        let mut distributor = net.distributor.take().context("distributor is in use")?;
        net.deploy_network_account("pool", &mut distributor, pool_account)
            .await?;
        net.distributor = Some(distributor);
    }
    let deployed = PoolTerms::of(&net.public_account(pool).await?)?;
    ensure!(
        deployed == terms,
        "the deployed lending pool has other terms than this provisioner was asked for. Its \
         terms cannot change: reset the roles to create a pool with new ones"
    );
    println!("the lending pool is {}", pool.to_hex());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::credit::deployment_funding;
    use miden_protocol::{
        Felt,
        testing::account_id::{
            ACCOUNT_ID_FEE_FAUCET, ACCOUNT_ID_PRIVATE_SENDER, ACCOUNT_ID_PUBLIC_FUNGIBLE_FAUCET,
            ACCOUNT_ID_SENDER,
        },
    };

    #[tokio::test]
    async fn authority_retries_the_same_funded_faucet() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let state = dir.path();
        let marker = state.join(STABLECOIN_FAUCET);
        let issuer = AccountId::try_from(ACCOUNT_ID_SENDER)?;
        let fee = AccountId::try_from(ACCOUNT_ID_FEE_FAUCET)?;
        let faucet = load_or_create_faucet(state, issuer, fee)?;
        let id = faucet.id();
        let (operation, note) = deployment_funding(issuer, id, fee)?;

        // Stop after the send. The account must already be durable, but the ID cannot
        // be announced until the claim commits.
        let interrupted = finish_faucet_deployment(&marker, faucet, None, async |account| {
            let saved = AccountFile::read(state.join("stablecoin-faucet.mac"))?;
            assert_eq!(saved.account(), &account);
            anyhow::bail!("interrupted after funding")
        })
        .await;
        assert_eq!(
            interrupted.unwrap_err().to_string(),
            "interrupted after funding"
        );
        assert!(!marker.try_exists()?);

        let retry = load_or_create_faucet(state, issuer, fee)?;
        assert_eq!(retry.id(), id);
        finish_faucet_deployment(&marker, retry, None, async |account| {
            let (stage, funding) = deployment_funding(issuer, account.id(), fee)?;
            assert_eq!(stage, operation);
            assert_eq!(funding.id(), note.id());
            Ok(account.id())
        })
        .await?;
        assert_eq!(fs::read_to_string(marker)?, id.to_hex());
        Ok(())
    }

    #[tokio::test]
    async fn authority_recovers_the_id_after_the_claim_without_another_deployment() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let state = dir.path();
        let issuer = AccountId::try_from(ACCOUNT_ID_SENDER)?;
        let fee = AccountId::try_from(ACCOUNT_ID_FEE_FAUCET)?;
        let mut deployed = load_or_create_faucet(state, issuer, fee)?;
        let id = deployed.id();
        deployed.increment_nonce(Felt::ONE)?;

        let marker = state.join(STABLECOIN_FAUCET);
        let retry = load_or_create_faucet(state, issuer, fee)?;
        finish_faucet_deployment(&marker, retry, Some(deployed), async |_| {
            panic!("the faucet was already deployed")
        })
        .await?;
        assert_eq!(fs::read_to_string(marker)?, id.to_hex());
        Ok(())
    }

    #[test]
    fn authority_rejects_mismatched_faucet_state_without_replacing_it() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let state = dir.path();
        let issuer = AccountId::try_from(ACCOUNT_ID_SENDER)?;
        let fee = AccountId::try_from(ACCOUNT_ID_FEE_FAUCET)?;
        let key = new_issuer_key();
        save(&state.join(ISSUER_KEY), &key.to_bytes()[..])?;
        let faucet = load_or_create_faucet(state, issuer, fee)?;
        assert_eq!(issuer_public_key(&faucet)?, key.public_key());
        let other_issuer = AccountId::try_from(ACCOUNT_ID_PRIVATE_SENDER)?;
        let other_fee = AccountId::try_from(ACCOUNT_ID_PUBLIC_FUNGIBLE_FAUCET)?;
        assert!(load_or_create_faucet(state, other_issuer, fee).is_err());
        assert!(load_or_create_faucet(state, issuer, other_fee).is_err());
        save(&state.join(ISSUER_KEY), &new_issuer_key().to_bytes()[..])?;
        assert!(load_or_create_faucet(state, issuer, fee).is_err());
        let saved = AccountFile::read(state.join("stablecoin-faucet.mac"))?;
        assert_eq!(saved.account(), &faucet);
        Ok(())
    }
}
