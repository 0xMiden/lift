//! The BRL issuer's tracking service: follow the chain with the decryption key and report
//! who holds the token.
use std::{
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use drex_atomic_ccb::{
    authority::{Direction, Tracker},
    cash::issuer_key_from_bytes,
};
use miden_client::rpc::NodeRpcClient;
use miden_protocol::{
    account::AccountId,
    crypto::ecdh::ecgfp5::SecretKey,
    utils::serde::{Deserializable, Serializable},
};
use serde_json::{Value, json};

use crate::files::save;

const STATE_FILE: &str = "tracker.bin";
/// Save the cursor this often while catching up on a long chain.
const SAVE_EVERY: u32 = 500;

pub struct Tracking {
    key: SecretKey,
    state: Option<PathBuf>,
    tracker: Tracker,
    saved_block: u32,
}

impl Tracking {
    /// Load the issuer's key and resume from the saved cursor and movement log. Without a
    /// state directory every start reads the chain again from `first_block`.
    pub fn open(
        faucet: AccountId,
        key_file: &Path,
        state: Option<&Path>,
        first_block: u32,
    ) -> Result<Self> {
        let key = fs::read(key_file)
            .with_context(|| format!("reading the issuer key {}", key_file.display()))?;
        let key = issuer_key_from_bytes(&key)?;
        let state = state.map(|dir| dir.join(STATE_FILE));
        let tracker = match state.as_deref().map(fs::read) {
            Some(Ok(bytes)) => {
                let tracker = Tracker::read_from_bytes(&bytes).context("reading tracker state")?;
                ensure!(
                    tracker.faucet() == faucet,
                    "tracker state belongs to a different faucet"
                );
                tracker
            }
            Some(Err(error)) if error.kind() != ErrorKind::NotFound => return Err(error.into()),
            _ => Tracker::new(faucet, first_block),
        };
        let saved_block = tracker.next_block();
        Ok(Self {
            key,
            state,
            tracker,
            saved_block,
        })
    }

    pub fn key(&self) -> &SecretKey {
        &self.key
    }

    pub fn tracker(&self) -> &Tracker {
        &self.tracker
    }

    /// Read every block up to the chain tip. A block lists a private note's header and
    /// attachments, which is all the issuer needs. The note sync endpoint omits them.
    pub async fn sync(&mut self, rpc: &dyn NodeRpcClient) -> Result<()> {
        let (tip, _) = rpc.get_block_header_by_number(None, false).await?;
        let tip = tip.block_num().as_u32();
        while self.tracker.next_block() <= tip {
            let height = self.tracker.next_block();
            let (block, _) = rpc.get_block_by_number(height.into(), false).await?;
            ensure!(
                block.header().block_num().as_u32() == height,
                "node returned a different block"
            );
            self.tracker
                .apply(&self.key, block.header().block_num(), block.body())?;
            if self.tracker.next_block() - self.saved_block >= SAVE_EVERY {
                self.save()?;
            }
        }
        self.save()
    }

    fn save(&mut self) -> Result<()> {
        if let Some(path) = &self.state
            && self.saved_block != self.tracker.next_block()
        {
            save(path, &self.tracker.to_bytes())?;
            self.saved_block = self.tracker.next_block();
        }
        Ok(())
    }
}

/// Amounts are base units as decimal strings, like the wallets' dashboards.
pub fn balances(tracker: &Tracker) -> Value {
    let mut holders: Vec<_> = tracker.balances().collect();
    holders.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    holders
        .into_iter()
        .map(
            |(account, balance)| json!({"account":account.to_hex(), "balance":balance.to_string()}),
        )
        .collect()
}

/// Every balance change, newest first.
pub fn movements(tracker: &Tracker) -> Value {
    tracker
        .movements()
        .iter()
        .rev()
        .map(|movement| {
            let mut row = json!({
                "block":movement.block,
                "note":movement.note.to_string(),
                "account":movement.account.to_hex(),
                "direction":match movement.direction {
                    Direction::Sent => "sent",
                    Direction::Received => "received",
                },
                "amount":movement.amount.to_string(),
            });
            if let Some(transaction) = movement.transaction {
                row["transaction"] = transaction.to_string().into();
            }
            row
        })
        .collect()
}

/// Every BRL note the issuer read, newest first, with the account that spent it.
pub fn notes(tracker: &Tracker) -> Value {
    let mut notes = Vec::<Value>::new();
    for movement in tracker.movements() {
        let id = movement.note.to_string();
        match movement.direction {
            Direction::Sent => notes.push(json!({
                "id":id,
                "sender":movement.account.to_hex(),
                "minted":movement.account == tracker.faucet(),
                "amount":movement.amount.to_string(),
                "block":movement.block,
            })),
            Direction::Received => {
                if let Some(note) = notes
                    .iter_mut()
                    .rev()
                    .find(|note| note["id"] == id.as_str())
                {
                    note["spentBy"] = movement.account.to_hex().into();
                    note["spentBlock"] = movement.block.into();
                    if let Some(transaction) = movement.transaction {
                        note["transaction"] = transaction.to_string().into();
                    }
                }
            }
        }
    }
    notes.reverse();
    notes.into()
}

/// The issuer's view. `supply` is the faucet's public token supply and `faucet_balance`
/// the BRL in the faucet's own public vault. Their difference is what the issuer must find
/// in holders' balances and unspent notes.
pub fn report(tracker: &Tracker, supply: u64, faucet_balance: u64) -> Value {
    let circulating = tracker.circulating();
    json!({
        "throughBlock":tracker.next_block().checked_sub(1),
        "circulating":circulating.to_string(),
        "openAmount":tracker.open_amount().to_string(),
        "supplyMatches":circulating == i128::from(supply) - i128::from(faucet_balance),
        "balances":balances(tracker),
        "notes":notes(tracker),
        "unread":tracker.unread().iter().map(|note| json!({
            "block":note.block, "note":note.note.to_string(), "sender":note.sender.to_hex(),
        })).collect::<Vec<_>>(),
    })
}
