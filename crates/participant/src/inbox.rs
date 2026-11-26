//! Index authenticated V1 inbox files by the data needed to find a loan.
use std::{
    collections::HashMap,
    fs,
    io::{self, ErrorKind},
    path::{Path, PathBuf},
};

use anyhow::Result;
use drex_atomic_ccb::{
    loan::LoanTerms,
    messages::MessageKind,
    offer::{BorrowerAcceptance, SignedOffer, decode_message},
};
use miden_protocol::{Hasher, Word, block::account_tree::AccountIdKey, note::Note};

use crate::files::{private_dir, save};

#[derive(Default)]
pub(super) struct Inbox {
    payloads: HashMap<(MessageKind, Word), Word>,
    index: HashMap<(MessageKind, Word), Vec<Word>>,
}

impl Inbox {
    pub(super) fn load(state: &Path, role: drex_atomic_ccb::messages::Role) -> Result<Self> {
        let mut inbox = Self::default();
        for kind in MessageKind::ALL
            .into_iter()
            .filter(|kind| kind.route().1 == role)
        {
            let entries = match fs::read_dir(directory(state, kind)) {
                Ok(entries) => entries,
                Err(error) if error.kind() == ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
            };
            for entry in entries {
                let path = entry?.path();
                if path.extension().is_some_and(|ext| ext == "bin")
                    && let Some(id) = path
                        .file_stem()
                        .and_then(|name| name.to_str())
                        .and_then(|hex| Word::try_from(hex).ok())
                {
                    let data = fs::read(&path)?;
                    inbox.index(kind, id, Hasher::hash(&data), &data);
                }
            }
        }
        Ok(inbox)
    }

    pub(super) fn record(
        &mut self,
        state: &Path,
        kind: MessageKind,
        id: Word,
        payload: &[u8],
    ) -> Result<()> {
        let dir = directory(state, kind);
        private_dir(&dir)?;
        let path = dir.join(format!("{id}.bin"));
        let digest = Hasher::hash(payload);
        if !path.try_exists()? {
            if let Some(previous) = self.payloads.get(&(kind, digest)) {
                // Preserve the old envelope-ID lookup across rollback without copying the payload.
                fs::hard_link(dir.join(format!("{previous}.bin")), &path)?;
                #[cfg(unix)]
                fs::File::open(&dir)?.sync_all()?;
            } else {
                save(&path, payload)?;
            }
        }
        self.index(kind, id, digest, payload);
        Ok(())
    }

    fn index(&mut self, kind: MessageKind, id: Word, digest: Word, payload: &[u8]) {
        if let std::collections::hash_map::Entry::Vacant(entry) =
            self.payloads.entry((kind, digest))
        {
            entry.insert(id);
            if let Some(key) = message_key(kind, payload) {
                self.index.entry((kind, key)).or_default().push(id);
            }
        }
    }

    pub(super) fn messages(&self, kind: MessageKind, key: Word) -> &[Word] {
        self.index.get(&(kind, key)).map_or(&[], Vec::as_slice)
    }
}

pub(super) fn directory(state: &Path, kind: MessageKind) -> PathBuf {
    state.join("loan/inbox").join(kind.name())
}

pub(super) fn read(state: &Path, kind: MessageKind, id: Word) -> io::Result<Vec<u8>> {
    fs::read(directory(state, kind).join(format!("{id}.bin")))
}

fn message_key(kind: MessageKind, bytes: &[u8]) -> Option<Word> {
    Some(match kind {
        MessageKind::Reserve => LoanTerms::reserve_keys(&decode_message(bytes).ok()?)?.1,
        MessageKind::Offer => decode_message::<SignedOffer>(bytes)
            .ok()?
            .offer
            .bond
            .to_id_word(),
        MessageKind::Acceptance => AccountIdKey::from(
            decode_message::<BorrowerAcceptance>(bytes)
                .ok()?
                .witness
                .id(),
        )
        .as_word(),
        MessageKind::BorrowerClaim => decode_message::<(Word, Note)>(bytes).ok()?.0,
        MessageKind::FidcClaim => decode_message::<Note>(bytes).ok()?.id().as_word(),
        MessageKind::ConsentRequest | MessageKind::ConsentReceipt => return None,
    })
}
