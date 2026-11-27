//! The stablecoin's issuer: it mints, blocks accounts, confiscates and re-mints through its
//! network faucet, and reads private notes that hold its stablecoin with its decryption key.
//!
//! Reading the chain and decrypting are separate. The issuer lists the private notes of the
//! blocks it has read, of which anyone sees the header and the attachments. It decrypts only
//! what it is asked to: one note, the notes of one transaction, or everything from a block on.
//! It learns nothing about a bond: its key opens only notes that hold its stablecoin.

use anyhow::{Result, ensure};
use drex_credit::{
    faucets::{is_blocked, restricted_amounts, token_supply},
    issuer::{blocklist_note, confiscate_note, supply_restriction_note},
};
use miden_protocol::{
    account::AccountId,
    asset::AssetAmount,
    note::Nullifier,
    transaction::{OutputNote, PrivateOutputNote},
};
use miden_standards::note::{
    EncryptedAssetsAttachment,
    config::{BlocklistConfig, SupplyRestrictionConfig},
};
use serde::{Deserialize, Serialize};

use super::{
    super::{Net, Stablecoin},
    codec::wire,
    messages::{Envelope, Message, Role},
    views::{AuthorityView, CustomerView, MintedView, NoteView},
    wallet::Done,
};

/// Which of the notes it has seen the issuer decrypts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Scope {
    Note(String),
    Transaction(String),
    /// Every note from this block on.
    Since(u32),
}

#[derive(Deserialize, Serialize)]
enum Reading {
    /// Seen in a block and not decrypted.
    Sealed,
    /// The issuer's key does not open the note: it does not hold the stablecoin.
    NotOurs,
    Decrypted {
        amount: u64,
        #[serde(with = "wire")]
        nullifier: Nullifier,
        /// The block, account and transaction that revealed the nullifier.
        spent: Option<(u32, Option<String>, Option<String>)>,
    },
}

#[derive(Deserialize, Serialize)]
struct Seen {
    #[serde(with = "wire")]
    note: PrivateOutputNote,
    block: u32,
    transaction: Option<String>,
    reading: Reading,
}

pub(super) struct Authority {
    pub stablecoin: Stablecoin,
    /// The accounts the issuer knows the holders of.
    pub customers: Vec<(Role, AccountId)>,
    first: u32,
    /// The first block the issuer has not read.
    next: u32,
    seen: Vec<Seen>,
    minted: Vec<MintedView>,
    pending_remint: u64,
}

impl Authority {
    /// `first` is the first block the issuer reads, no later than its faucet's deployment.
    pub fn new(stablecoin: Stablecoin, first: u32) -> Self {
        Self {
            stablecoin,
            customers: Vec::new(),
            first,
            next: first,
            seen: Vec::new(),
            minted: Vec::new(),
            pending_remint: 0,
        }
    }

    /// What the issuer has to keep across a restart: how far it read, what it saw and
    /// decrypted, and what it minted and confiscated.
    pub fn save(&self) -> Result<serde_json::Value> {
        Ok(serde_json::json!({
            "next": self.next,
            "seen": self.seen,
            "minted": self.minted,
            "pendingRemint": self.pending_remint,
        }))
    }

    pub fn restore(&mut self, mut saved: serde_json::Value) -> Result<()> {
        self.next = serde_json::from_value(saved["next"].take())?;
        self.seen = serde_json::from_value(saved["seen"].take())?;
        self.minted = serde_json::from_value(saved["minted"].take())?;
        self.pending_remint = serde_json::from_value(saved["pendingRemint"].take())?;
        Ok(())
    }

    /// Have the faucet mint `amount` into a public note for an account, and tell its holder.
    pub async fn mint(
        &mut self,
        net: &mut Net,
        to: (Role, AccountId),
        amount: u64,
    ) -> Result<(Done, Vec<Envelope>)> {
        let label = format!("mint-to-{}", to.0.name());
        let note = self.stablecoin.mint(net, &label, to.1, amount).await?;
        self.minted.push(MintedView {
            account: to.1.to_hex(),
            amount,
            note: note.id().to_hex(),
            block: net.tip().await?.as_u32(),
        });
        let done = Done::Confirmed(format!(
            "The faucet minted {amount} stablecoins into public note {} for the {}, which has \
             yet to claim it.",
            note.id(),
            to.0.name()
        ));
        Ok((
            done,
            vec![Envelope {
                from: Role::Authority,
                to: to.0,
                message: Message::Payment { note },
            }],
        ))
    }

    /// Put an account on the faucet's blocklist, or take it off.
    pub async fn set_blocked(
        &mut self,
        net: &mut Net,
        target: (Role, AccountId),
        blocked: bool,
    ) -> Result<Done> {
        let account = target.1;
        let (label, config) = if blocked {
            ("block-note", BlocklistConfig::BlockAccount { account })
        } else {
            ("unblock-note", BlocklistConfig::UnblockAccount { account })
        };
        let note = blocklist_note(
            self.stablecoin.issuer.id,
            self.stablecoin.faucet_id,
            config,
            rand::random(),
        )?;
        let block = self.stablecoin.issuer_note(net, label, &note).await?;
        Ok(Done::Confirmed(format!(
            "The faucet {} the {} in block {block}.",
            if blocked { "blocked" } else { "unblocked" },
            target.0.name()
        )))
    }

    /// Freeze or release part of the holder's balance through the issuer's network faucet.
    pub async fn set_frozen(
        &mut self,
        net: &mut Net,
        (role, account): (Role, AccountId),
        amount: u64,
        freeze: bool,
    ) -> Result<Done> {
        let amount = AssetAmount::new(amount)?;
        let (config, label, verb) = if freeze {
            (
                SupplyRestrictionConfig::Freeze { account, amount },
                "freeze-note",
                "froze",
            )
        } else {
            (
                SupplyRestrictionConfig::Unfreeze { account, amount },
                "unfreeze-note",
                "unfroze",
            )
        };
        let note = supply_restriction_note(
            self.stablecoin.issuer.id,
            self.stablecoin.faucet_id,
            config,
            rand::random(),
        )?;
        let block = self.stablecoin.issuer_note(net, label, &note).await?;
        Ok(Done::Confirmed(format!(
            "The faucet {verb} {amount} stablecoins for the {} in block {block}.",
            role.name()
        )))
    }

    /// Confiscate `amount` of an account's stablecoins. They leave the token supply and stay
    /// in the account's vault, unspendable.
    pub async fn confiscate(
        &mut self,
        net: &mut Net,
        target: (Role, AccountId),
        amount: u64,
    ) -> Result<Done> {
        let note = confiscate_note(
            self.stablecoin.issuer.id,
            self.stablecoin.faucet_id,
            target.1,
            AssetAmount::new(amount)?,
            rand::random(),
        )?;
        let block = self
            .stablecoin
            .issuer_note(net, "confiscate-note", &note)
            .await?;
        self.pending_remint += amount;
        Ok(Done::Confirmed(format!(
            "The faucet confiscated {amount} of the {}'s stablecoins in block {block}. They \
             left the token supply and stay in its vault, unspendable.",
            target.0.name()
        )))
    }

    /// Mint a confiscated amount to the recovery account.
    pub async fn remint(
        &mut self,
        net: &mut Net,
        recovery: (Role, AccountId),
        amount: u64,
    ) -> Result<(Done, Vec<Envelope>)> {
        ensure!(
            amount <= self.pending_remint,
            "only {} is confiscated and not re-minted",
            self.pending_remint
        );
        let minted = self.mint(net, recovery, amount).await?;
        self.pending_remint -= amount;
        Ok(minted)
    }

    /// Decrypt the sealed notes in `scope` with the issuer's key. The issuer accepts a
    /// plaintext only if it recomputes the note's ID.
    pub fn decrypt(&mut self, scope: &Scope) -> Done {
        let (mut opened, mut foreign) = (0, 0);
        for seen in &mut self.seen {
            let selected = match scope {
                Scope::Note(id) => &seen.note.id().to_hex() == id,
                Scope::Transaction(id) => seen.transaction.as_ref() == Some(id),
                Scope::Since(block) => seen.block >= *block,
            };
            if !selected || !matches!(seen.reading, Reading::Sealed) {
                continue;
            }
            let details = EncryptedAssetsAttachment::decrypt_and_verify_note(
                seen.note.header(),
                seen.note.attachments(),
                &self.stablecoin.secret_key,
            );
            seen.reading = match details {
                None => {
                    foreign += 1;
                    Reading::NotOurs
                }
                Some(details) => {
                    opened += 1;
                    Reading::Decrypted {
                        amount: details
                            .assets()
                            .iter()
                            .filter(|asset| asset.faucet_id() == self.stablecoin.faucet_id)
                            .filter_map(|asset| asset.as_fungible())
                            .map(|asset| asset.amount().as_u64())
                            .sum(),
                        nullifier: details.nullifier(seen.note.metadata()),
                        spent: None,
                    }
                }
            };
        }
        Done::Confirmed(format!(
            "The issuer's key opened {opened} note(s). It does not open {foreign} other(s), \
             which hold no stablecoin."
        ))
    }

    /// Whether any note in `scope` is still sealed.
    pub fn sealed_in(notes: &[NoteView], scope: &Scope) -> bool {
        notes.iter().any(|note| {
            note.state == "sealed"
                && match scope {
                    Scope::Note(id) => &note.note == id,
                    Scope::Transaction(id) => note.transaction.as_ref() == Some(id),
                    Scope::Since(block) => note.block >= *block,
                }
        })
    }

    /// Read the new blocks and list their private notes without decrypting them, then ask
    /// the node whether the nullifiers of the decrypted notes have appeared.
    pub async fn observe(&mut self, net: &Net, tip: u32) -> Result<()> {
        for number in self.next..=tip {
            let block = net.block(number.into()).await?;
            for (_, output) in block.body().output_notes() {
                let OutputNote::Private(note) = output else {
                    continue;
                };
                // a block lists the notes each of its transactions created
                let transaction = block
                    .body()
                    .transactions()
                    .iter()
                    .flat_map(|group| group.as_slice())
                    .find(|tx| {
                        tx.output_notes()
                            .iter()
                            .any(|created| created.id() == note.id())
                    })
                    .map(|tx| tx.id().to_string());
                self.seen.push(Seen {
                    note: note.clone(),
                    block: number,
                    transaction,
                    reading: Reading::Sealed,
                });
            }
        }
        self.next = tip + 1;

        for seen in &mut self.seen {
            let Reading::Decrypted {
                nullifier,
                spent: spent @ None,
                ..
            } = &mut seen.reading
            else {
                continue;
            };
            let Some(block) = net.spent_at(*nullifier, seen.block.into()).await? else {
                continue;
            };
            // the block names the account of the transaction that revealed the nullifier
            let spender = net
                .block(block)
                .await?
                .body()
                .transactions()
                .iter()
                .flat_map(|group| group.as_slice())
                .find(|tx| {
                    tx.input_notes()
                        .iter()
                        .any(|input| input.nullifier() == *nullifier)
                })
                .map(|tx| (tx.account_id().to_hex(), tx.id().to_string()));
            let (account, transaction) = spender.unzip();
            *spent = Some((block.as_u32(), account, transaction));
        }
        Ok(())
    }

    /// The issuer's view: the faucet's public storage, the public state of public accounts,
    /// and the notes it has seen.
    pub async fn view(&self, net: &Net) -> Result<AuthorityView> {
        let faucet = self.stablecoin.faucet(net).await?;
        let mut customers = Vec::new();
        for (role, account) in &self.customers {
            let (frozen, confiscated) = restricted_amounts(&faucet, *account)?;
            let public_balance = match account.is_public() {
                true => Some(
                    net.public_account(*account)
                        .await?
                        .vault()
                        .get_balance(self.stablecoin.asset_id())?
                        .as_u64(),
                ),
                false => None,
            };
            customers.push(CustomerView {
                role: *role,
                account: account.to_hex(),
                public_balance,
                blocked: is_blocked(&faucet, *account)?,
                frozen: frozen.as_u64(),
                confiscated: confiscated.as_u64(),
            });
        }
        let notes = self
            .seen
            .iter()
            .map(|seen| {
                let mut view = NoteView {
                    note: seen.note.id().to_hex(),
                    block: seen.block,
                    sender: seen.note.metadata().sender().to_hex(),
                    transaction: seen.transaction.clone(),
                    state: "sealed",
                    amount: None,
                    nullifier: None,
                    spent_block: None,
                    spent_by: None,
                    spent_transaction: None,
                };
                match &seen.reading {
                    Reading::Sealed => {}
                    Reading::NotOurs => view.state = "not-ours",
                    Reading::Decrypted {
                        amount,
                        nullifier,
                        spent,
                    } => {
                        view.state = "decrypted";
                        view.amount = Some(*amount);
                        view.nullifier = Some(nullifier.to_hex());
                        if let Some((block, account, transaction)) = spent {
                            view.spent_block = Some(*block);
                            view.spent_by = account.clone();
                            view.spent_transaction = transaction.clone();
                        }
                    }
                }
                view
            })
            .collect();
        Ok(AuthorityView {
            account: self.stablecoin.issuer.id.to_hex(),
            faucet: self.stablecoin.faucet_id.to_hex(),
            supply: token_supply(&faucet)?.as_u64(),
            customers,
            pending_remint: self.pending_remint,
            minted: self.minted.clone(),
            notes,
            read_from: self.first,
            read_through: self.next.saturating_sub(1),
        })
    }
}
