//! Public contact exchange and the local directory of approved peers.

use std::{fs, io::ErrorKind, path::Path};

use anyhow::{Context, Result, ensure};
use drex_atomic_ccb::messages::{Contact, MessageKind, Role};
use miden_protocol::{
    Word,
    account::AccountId,
    crypto::dsa::eddsa_25519_sha512::PublicKey,
    utils::{hex_to_bytes, serde::Deserializable},
};
use serde::{Deserialize, Serialize};

use crate::{config::peer_url, files::save};

const PEER_FILE: &str = "peers.json";

#[derive(Deserialize, Serialize)]
pub struct ContactFile {
    role: String,
    genesis: String,
    account: String,
    signing_key: String,
    encryption_key: String,
    url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ccb_issuer: Option<String>,
}

impl ContactFile {
    pub fn new(
        role: Role,
        genesis: Word,
        account: AccountId,
        (signing_key, encryption_key): Contact,
        url: String,
        issuer: Option<AccountId>,
    ) -> Self {
        Self {
            role: role.name().into(),
            genesis: genesis.to_hex(),
            account: account.to_hex(),
            signing_key: signing_key.to_string(),
            encryption_key: encryption_key.to_string(),
            url,
            ccb_issuer: issuer.map(AccountId::to_hex),
        }
    }
}

#[derive(Deserialize, Serialize)]
struct Enrollment {
    owner: String,
    peers: Vec<ContactFile>,
}

pub(crate) struct Peer {
    pub account: AccountId,
    pub keys: Contact,
    pub url: String,
    pub issuer: Option<AccountId>,
}

pub(crate) type Peers = [Option<Peer>; Role::ALL.len()];

fn validate(
    contacts: &[ContactFile],
    role: Role,
    genesis: Word,
    owner: AccountId,
) -> Result<Peers> {
    let required = Role::ALL.map(|peer| exchanges_messages(role, peer));
    let mut peers: Peers = Default::default();
    for file in contacts {
        let peer: Role = file.role.parse().map_err(anyhow::Error::msg)?;
        let slot = peer as usize;
        ensure!(required[slot], "unexpected peer role {}", peer.name());
        ensure!(peers[slot].is_none(), "duplicate peer role {}", peer.name());
        ensure!(
            Word::try_from(file.genesis.as_str())? == genesis,
            "{} contact belongs to a different chain",
            peer.name()
        );
        let account = AccountId::from_hex(&file.account)?;
        ensure!(account.is_private(), "peer must use a private account");
        let issuer = file
            .ccb_issuer
            .as_deref()
            .map(AccountId::from_hex)
            .transpose()?;
        ensure!(
            (peer == Role::Scd) == issuer.is_some(),
            "only an SCD contact must specify its CCB issuer"
        );
        let signing_key = PublicKey::read_from_bytes(&hex_to_bytes::<32>(&file.signing_key)?)?;
        let encryption_key =
            PublicKey::read_from_bytes(&hex_to_bytes::<32>(&file.encryption_key)?)?;
        ensure!(
            peers
                .iter()
                .flatten()
                .all(|other| other.keys.0 != signing_key && other.keys.1 != encryption_key),
            "enrolled roles must have distinct signing and encryption keys"
        );
        ensure!(
            account != owner && peers.iter().flatten().all(|other| other.account != account),
            "duplicate participant account"
        );
        if let Some(issuer) = issuer {
            ensure!(
                issuer.is_private() && issuer != owner && issuer != account,
                "the CCB issuer must be a separate private account"
            );
        }
        peers[slot] = Some(Peer {
            account,
            keys: (signing_key, encryption_key),
            url: peer_url(&file.url).with_context(|| format!("invalid {} address", peer.name()))?,
            issuer,
        });
    }
    for peer in Role::ALL {
        ensure!(
            !required[peer as usize] || peers[peer as usize].is_some(),
            "missing {} contact",
            peer.name()
        );
    }
    Ok(peers)
}

pub fn exchanges_messages(role: Role, peer: Role) -> bool {
    MessageKind::ALL.iter().any(|kind| {
        let (sender, recipient) = kind.route();
        (sender == role && recipient == peer) || (sender == peer && recipient == role)
    })
}

pub(crate) fn enroll(
    state: &Path,
    role: Role,
    genesis: Word,
    owner: AccountId,
    contacts: &[std::path::PathBuf],
) -> Result<()> {
    let peers = contacts
        .iter()
        .map(|path| {
            let load = || -> Result<ContactFile> { Ok(serde_json::from_slice(&fs::read(path)?)?) };
            load().with_context(|| format!("reading contact {}", path.display()))
        })
        .collect::<Result<Vec<_>>>()?;
    enroll_contacts(state, role, genesis, owner, peers)
}

pub fn enroll_contacts(
    state: &Path,
    role: Role,
    genesis: Word,
    owner: AccountId,
    peers: Vec<ContactFile>,
) -> Result<()> {
    validate(&peers, role, genesis, owner)?;
    let enrollment = Enrollment {
        owner: owner.to_hex(),
        peers,
    };
    save(
        &state.join(PEER_FILE),
        &serde_json::to_vec_pretty(&enrollment)?,
    )
}

pub(crate) fn load(
    state: &Path,
    role: Role,
    genesis: Word,
    owner: AccountId,
) -> Result<Option<Peers>> {
    let bytes = match fs::read(state.join(PEER_FILE)) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let enrollment: Enrollment =
        serde_json::from_slice(&bytes).context("reading enrolled contacts")?;
    ensure!(
        AccountId::from_hex(&enrollment.owner)? == owner,
        "peer enrollment belongs to a different local account"
    );
    Ok(Some(validate(&enrollment.peers, role, genesis, owner)?))
}
