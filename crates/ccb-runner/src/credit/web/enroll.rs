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
//! | `directory.json` | provisioner | the chain, the stablecoin and every role's contact |

use std::{fs, path::Path};

use anyhow::{Context, Result, ensure};
use drex_atomic_ccb::{cash::new_issuer_key, offer::decode_message};
use drex_credit::faucets::create_nft_faucet;
use drex_participant::{
    API_TOKEN_FILE,
    bootstrap::{create_wallet, load_or_create_account},
};
use miden_protocol::{
    Word,
    account::{AccountId, AccountType},
    note::Note,
    utils::serde::Serializable,
};
use miden_standards::note::EncryptedAssetsIssuerKey;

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
/// What the keyless observer is given: the chain and the public stablecoin faucet.
pub(super) const PUBLIC: &str = "public.json";
const STABLECOIN_FAUCET: &str = "stablecoin-faucet.id";
const STARTING_DONE: &str = "starting-balances.done";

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
    let wallet =
        load_or_create_account(state, WALLET, || create_wallet(rand::random(), kind, None))?;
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
        Role::Originator => {
            // Save the key first. A faucet whose key was lost could never be followed.
            let key_path = state.join(BOND_KEY);
            if !key_path.try_exists()? {
                save(&key_path, &new_issuer_key().to_bytes()[..])?;
            }
            let path = state.join(NFT_FAUCET);
            if !path.try_exists()? {
                let key = drex_atomic_ccb::cash::issuer_key_from_bytes(&fs::read(&key_path)?)?;
                let faucet = create_nft_faucet(
                    rand::random(),
                    actor.id,
                    EncryptedAssetsIssuerKey::new(key.public_key()),
                    net.fee_faucet,
                )?;
                let faucet = net
                    .deploy_network_account("nft-faucet", &mut actor, faucet)
                    .await?;
                save(&path, faucet.to_hex().as_bytes())?;
            }
        }
        Role::Authority => {
            // Save the key first. A faucet whose key was lost could never be read.
            let key_path = state.join(ISSUER_KEY);
            if !key_path.try_exists()? {
                save(&key_path, &new_issuer_key().to_bytes()[..])?;
            }
            let path = state.join(STABLECOIN_FAUCET);
            if !path.try_exists()? {
                let key = drex_atomic_ccb::cash::issuer_key_from_bytes(&fs::read(&key_path)?)?;
                let stablecoin = Stablecoin::deploy_faucet(&mut net, actor, key).await?;
                save(&path, stablecoin.faucet_id.to_hex().as_bytes())?;
            }
            save_enrollment(&enrollment.join(STABLECOIN), &fs::read(&path)?)?;
        }
        _ => {}
    }

    let bytes = receive_bytes(&enrollment.join(DIRECTORY), HANDOFF_TIMEOUT).await?;
    let file: DirectoryFile = serde_json::from_slice(&bytes)?;
    let directory = file.validate()?;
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
    let directory = DirectoryFile {
        genesis: net.ledger.genesis.to_hex(),
        stablecoin: stablecoin.to_hex(),
        first_block,
        peers: contacts,
    };
    directory.validate()?;
    let bytes = serde_json::to_vec_pretty(&directory)?;
    for role in Role::ALL {
        save_enrollment(&enrollments.join(role.name()).join(DIRECTORY), &bytes)?;
    }
    // the observer gets no contact: only the chain and the public faucet
    let public = serde_json::json!({
        "genesis": directory.genesis,
        "stablecoin": directory.stablecoin,
        "firstBlock": first_block,
    });
    save_enrollment(
        &enrollments.join("observer").join(PUBLIC),
        &serde_json::to_vec_pretty(&public)?,
    )?;
    println!("funded and enrolled {} roles", Role::ALL.len());
    Ok(())
}
