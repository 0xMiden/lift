//! Files exchanged with the local demo's funding service.
use std::{fs, io::ErrorKind, path::Path, time::Duration};

use anyhow::{Context, Result};
use drex_atomic_ccb::{messages::Contact, offer::decode_message};
use miden_protocol::{
    Word,
    account::AccountId,
    note::Note,
    utils::serde::{Deserializable, Serializable},
};
use tokio::time::{sleep, timeout};

pub const CHAIN: &str = "chain.bin";
pub const REGISTRATION: &str = "wallet-registration.bin";
pub const CONTACTS: &str = "contacts.json";
pub const CLAIM: &str = "claim-funding.bin";
pub const ISSUER_REGISTRATION: &str = "issuer-registration.bin";
pub const ISSUER_FUNDING: &str = "issuer-funding.bin";
pub const HANDOFF_TIMEOUT: Duration = Duration::from_secs(420);

pub type Chain = (Word, AccountId);
pub type Registration = (Word, AccountId, Contact);
pub type IssuerRegistration = (Word, AccountId, AccountId);
pub type Funding = (Note, Option<Note>, Option<AccountId>);

pub async fn receive<T: Deserializable + Serializable>(path: &Path, wait: Duration) -> Result<T> {
    decode_message(&receive_bytes(path, wait).await?)
}

pub async fn receive_bytes(path: &Path, wait: Duration) -> Result<Vec<u8>> {
    timeout(wait, async {
        loop {
            match fs::read(path) {
                Ok(bytes) => return Ok(bytes),
                Err(error) if error.kind() == ErrorKind::NotFound => {
                    sleep(Duration::from_millis(500)).await;
                }
                Err(error) => return Err(error.into()),
            }
        }
    })
    .await
    .with_context(|| format!("waiting for {}", path.display()))?
}
