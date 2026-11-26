//! Operator entry points for a participant's own state and contacts.

use std::{fs, path::PathBuf};

use anyhow::{Context, Result, ensure};
use clap::{Args, Parser, Subcommand};
use drex_atomic_ccb::messages::Role;
use miden_protocol::{Word, account::AccountId, note::Note, utils::serde::Deserializable};
use miden_standards::note::{P2idNote, P2idNoteStorage};

use crate::{
    bootstrap::{issuer_dir, prepare_participant},
    config::peer_url,
    files::lock_directory,
    load_or_create_identity,
    peers::{self, ContactFile},
    wallet::{ParticipantWallet, check_role, open_store, open_wallet, wallet_identity},
};

#[derive(Parser)]
#[command(about = "Run a LIFT participant")]
pub struct Options {
    /// Directory for this participant's wallet, keys, contacts and loan state.
    #[arg(long, global = true, default_value = ".")]
    state_dir: PathBuf,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Prepare the local wallet and print its public contact as JSON.
    Init(Init),
    /// Install the public contacts this operator has verified.
    Enroll {
        #[arg(required = true)]
        contacts: Vec<PathBuf>,
    },
    /// Start the participant API.
    Serve,
}

#[derive(Args)]
struct Init {
    /// Expected genesis commitment for the configured Miden RPC.
    #[arg(long, value_parser = parse_genesis)]
    genesis: Word,
    /// Account ID of the BRL faucet on that chain.
    #[arg(long, value_parser = AccountId::from_hex)]
    brl_faucet: AccountId,
    /// HTTP base URL other participants use to reach this instance.
    #[arg(long, value_parser = peer_url)]
    url: String,
    /// Published P2ID note for this wallet. Repeat to claim a batch together.
    #[arg(long)]
    funding_note: Vec<PathBuf>,
    /// Published P2ID note for the SCD's CCB issuer wallet.
    #[arg(long)]
    issuer_funding_note: Option<PathBuf>,
}

fn parse_genesis(value: &str) -> Result<Word> {
    Ok(Word::try_from(value)?)
}

impl Options {
    pub async fn run(
        role: Role,
        serve: impl AsyncFnOnce(PathBuf, ParticipantWallet) -> Result<()>,
    ) -> Result<()> {
        let Self { state_dir, command } = Self::parse();
        let _lock = lock_directory(&state_dir)?;
        match command {
            Some(Command::Init(options)) => options.run(state_dir, role).await,
            Some(Command::Enroll { contacts }) => {
                let store = open_store(&state_dir).await?;
                check_role(store.as_ref(), role).await?;
                let (genesis, account) = wallet_identity(store.as_ref()).await?;
                peers::enroll(&state_dir, role, genesis, account, &contacts)
            }
            Some(Command::Serve) | None => {
                let wallet = open_wallet(&state_dir, false).await?;
                check_role(wallet.store.as_ref(), role).await?;
                serve(state_dir, wallet).await
            }
        }
    }
}

impl Init {
    async fn run(self, state: PathBuf, role: Role) -> Result<()> {
        ensure!(
            role == Role::Scd || self.issuer_funding_note.is_none(),
            "only the SCD has a CCB issuer wallet"
        );
        let (mut wallet, mut issuer) =
            prepare_participant(&state, role, self.genesis, self.brl_faucet).await?;
        let identity = load_or_create_identity(&state)?;
        let notes = funding_notes(&self.funding_note, wallet.account)?;
        let issuer_note = match (issuer.as_ref(), self.issuer_funding_note.as_ref()) {
            (Some(wallet), Some(path)) => {
                funding_notes(std::slice::from_ref(path), wallet.account)?
            }
            _ => Vec::new(),
        };
        crate::funding::claim(&state, &mut wallet, &notes).await?;
        if let Some(issuer) = issuer.as_mut() {
            crate::funding::claim(&issuer_dir(&state, issuer.account), issuer, &issuer_note)
                .await?;
        }
        let contact = ContactFile::new(
            role,
            wallet.genesis,
            wallet.account,
            identity.contact(),
            self.url,
            issuer.map(|wallet| wallet.account),
        );
        println!("{}", serde_json::to_string_pretty(&contact)?);
        Ok(())
    }
}

fn funding_notes(paths: &[PathBuf], account: AccountId) -> Result<Vec<Note>> {
    paths
        .iter()
        .map(|path| {
            let read = || -> Result<Note> {
                let note = Note::read_from_bytes(&fs::read(path)?)?;
                ensure!(
                    note.script().root() == P2idNote::script_root()
                        && P2idNoteStorage::try_from(note.storage().items())?.target() == account,
                    "expected a P2ID funding note addressed to {account}"
                );
                Ok(note)
            };
            read().with_context(|| format!("reading funding note {}", path.display()))
        })
        .collect()
}
