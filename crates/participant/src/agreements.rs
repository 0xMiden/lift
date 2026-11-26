//! Each participant stores the terms its own frontend registered for a CCB.
use std::{
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use drex_atomic_ccb::offer::decode_message;
use miden_protocol::{
    Word,
    utils::serde::{Deserializable, Serializable},
};

use crate::files::{private_dir, save};

fn directory(state: &Path) -> PathBuf {
    state.join("loan/agreements")
}

/// Called under the local wallet lock. A CCB can only be registered with one agreement.
pub fn register(state: &Path, id: Word, agreement: &impl Serializable) -> Result<String> {
    let dir = directory(state);
    private_dir(&dir)?;
    let path = dir.join(format!("{id}.bin"));
    let bytes = agreement.to_bytes();
    match fs::read(&path) {
        Ok(stored) => ensure!(
            stored == bytes,
            "different agreement already registered for this CCB"
        ),
        Err(error) if error.kind() == ErrorKind::NotFound => save(&path, &bytes)?,
        Err(error) => return Err(error.into()),
    }
    Ok(id.to_hex())
}

pub fn load<T: Deserializable + Serializable>(state: &Path, id: &str) -> Result<T> {
    let id = Word::try_from(id)?;
    let path = directory(state).join(format!("{id}.bin"));
    decode_message(&fs::read(path).context("reading the registered loan agreement")?)
}

pub fn has_agreement(state: &Path, id: Word) -> Result<bool> {
    Ok(directory(state).join(format!("{id}.bin")).try_exists()?)
}

pub fn list<T: Deserializable + Serializable>(state: &Path) -> Result<Vec<T>> {
    let entries = match fs::read_dir(directory(state)) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut paths = Vec::new();
    for entry in entries {
        let path = entry?.path();
        if path.extension().is_some_and(|extension| extension == "bin") {
            paths.push(path);
        }
    }
    paths.sort_unstable();
    paths
        .iter()
        .map(|path| decode_message(&fs::read(path)?))
        .collect()
}

/// Read local reserve records from deployments that predate the loan registry.
pub fn reserve_records<T: Deserializable + Serializable>(
    state: &Path,
    name: &str,
) -> Result<Vec<T>> {
    let entries = match fs::read_dir(state.join("loan/reserves")) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut records = Vec::new();
    for entry in entries {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            match fs::read(entry.path().join(name)) {
                Ok(bytes) => records.push(decode_message(&bytes)?),
                Err(error) if error.kind() == ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
            }
        }
    }
    Ok(records)
}
