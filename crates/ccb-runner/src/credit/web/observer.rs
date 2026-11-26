//! The network desk's backend: an observer with no key and no role.
//!
//! It reads blocks from the public RPC, as anyone can, and reports only what they hold: which
//! accounts had transactions, how many notes each block consumed, the headers of the notes it
//! created (and the script of a public note, such as a MINT or a BURN note), and the public
//! state of the stablecoin faucet. It receives no message from any role and is given no
//! contact: only the chain and the address of the public faucet.

use std::{
    collections::VecDeque,
    fs,
    net::SocketAddr,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Context, Result};
use axum::{Json, Router, extract::State, routing::get};
use drex_credit::faucets::token_supply;
use drex_participant::{
    API_TOKEN_FILE,
    config::rpc_endpoint,
    files::{private_dir, save},
    require_token,
};
use miden_client::rpc::{GrpcClient, NodeRpcClient};
use miden_protocol::{Word, account::AccountId, transaction::OutputNote};
use miden_standards::note::{BurnNote, MintNote, P2idNote, SwapNote, TxFeeNote};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::{net::TcpListener, time::sleep};

/// How many blocks with transactions the observer keeps to show.
const KEPT_BLOCKS: usize = 200;

#[derive(Clone, Serialize)]
struct TransactionView {
    id: String,
    account: String,
    /// Whether the account's state is public. A private account shows only a commitment.
    public: bool,
    consumed: usize,
}

#[derive(Clone, Serialize)]
struct NoteView {
    id: String,
    /// The account that created the note. A note's header is public.
    sender: String,
    private: bool,
    /// The standard script of a public note, if it is one. A private note's script is hidden.
    script: Option<&'static str>,
    /// Whether the note carries attachments, such as details encrypted to a token's issuer.
    attachments: bool,
}

#[derive(Clone, Serialize)]
struct BlockView {
    number: u32,
    transactions: Vec<TransactionView>,
    notes: Vec<NoteView>,
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct Observed {
    block: u32,
    read_from: u32,
    read_through: u32,
    transactions: u64,
    public_notes: u64,
    private_notes: u64,
    consumed_notes: u64,
    supply: Option<u64>,
    error: Option<String>,
    blocks: VecDeque<BlockView>,
}

struct Observer {
    rpc: GrpcClient,
    stablecoin: AccountId,
    next: u32,
    observed: Arc<Mutex<Observed>>,
}

impl Observer {
    async fn read(&mut self) -> Result<()> {
        let (tip, _) = self.rpc.get_block_header_by_number(None, false).await?;
        let tip = tip.block_num().as_u32();
        for number in self.next..=tip {
            let (block, _) = self.rpc.get_block_by_number(number.into(), false).await?;
            let body = block.body();
            let transactions: Vec<_> = body
                .transactions()
                .iter()
                .flat_map(|group| group.as_slice())
                .map(|tx| TransactionView {
                    id: tx.id().to_string(),
                    account: tx.account_id().to_hex(),
                    public: tx.account_id().is_public(),
                    consumed: tx.input_notes().iter().count(),
                })
                .collect();
            let notes: Vec<_> = body
                .output_notes()
                .map(|(_, note)| {
                    let script = note.recipient().map(|recipient| recipient.script().root());
                    let fee = note.metadata().tag() == TxFeeNote::TAG;
                    let standard = [
                        ("MINT", MintNote::script_root()),
                        ("BURN", BurnNote::script_root()),
                        ("P2ID", P2idNote::script_root()),
                        ("SWAP", SwapNote::script_root()),
                    ];
                    NoteView {
                        id: note.id().to_hex(),
                        sender: note.metadata().sender().to_hex(),
                        private: matches!(note, OutputNote::Private(_)),
                        script: match script {
                            Some(_) if fee => Some("transaction fee"),
                            Some(root) => standard
                                .into_iter()
                                .find(|(_, known)| *known == root)
                                .map(|(name, _)| name)
                                .or(Some("other")),
                            None => None,
                        },
                        attachments: note.metadata().has_attachments(),
                    }
                })
                .collect();
            let mut observed = self.lock();
            observed.transactions += transactions.len() as u64;
            observed.consumed_notes += transactions
                .iter()
                .map(|tx| tx.consumed as u64)
                .sum::<u64>();
            observed.private_notes += notes.iter().filter(|note| note.private).count() as u64;
            observed.public_notes += notes.iter().filter(|note| !note.private).count() as u64;
            if !transactions.is_empty() {
                if observed.blocks.len() == KEPT_BLOCKS {
                    observed.blocks.pop_front();
                }
                observed.blocks.push_back(BlockView {
                    number,
                    transactions,
                    notes,
                });
            }
            observed.read_through = number;
            drop(observed);
            self.next = number + 1;
        }
        let faucet = self
            .rpc
            .get_account_details(self.stablecoin)
            .await?
            .context("the stablecoin faucet has no public state")?;
        let supply = token_supply(&faucet)?.as_u64();
        let mut observed = self.lock();
        observed.block = tip;
        observed.supply = Some(supply);
        observed.error = None;
        Ok(())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Observed> {
        self.observed
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// Serve what anyone reads from the chain. `public` names the chain and the stablecoin faucet.
/// `state` holds only the API token of the observer's own desk.
pub async fn observe(public: &Path, state: &Path, listen: SocketAddr) -> Result<()> {
    let listener = TcpListener::bind(listen).await?;
    private_dir(state)?;
    let token = state.join(API_TOKEN_FILE);
    if !token.try_exists()? {
        save(
            &token,
            Word::from(rand::random::<[u32; 4]>()).to_hex().as_bytes(),
        )?;
    }
    let public: Value =
        serde_json::from_slice(&fs::read(public).context("reading the public chain data")?)?;
    let text = |field: &str| {
        public[field]
            .as_str()
            .context("incomplete public chain data")
    };
    let stablecoin = AccountId::from_hex(text("stablecoin")?)?;
    let first = u32::try_from(public["firstBlock"].as_u64().unwrap_or(0))?;
    let rpc = GrpcClient::new(&rpc_endpoint()?, 10_000);
    rpc.set_genesis_commitment(Word::try_from(text("genesis")?)?)
        .await?;

    let observed = Arc::new(Mutex::new(Observed {
        read_from: first,
        ..Observed::default()
    }));
    let mut observer = Observer {
        rpc,
        stablecoin,
        next: first,
        observed: observed.clone(),
    };
    tokio::spawn(async move {
        loop {
            if let Err(error) = observer.read().await {
                observer.lock().error = Some(format!("{error:#}"));
            }
            sleep(Duration::from_secs(3)).await;
        }
    });

    let faucet = stablecoin.to_hex();
    let app = Router::new()
        .route("/state", get(view))
        .with_state((observed, faucet));
    println!("the observer is ready");
    axum::serve(listener, require_token(app, state)?).await?;
    Ok(())
}

async fn view(State((observed, faucet)): State<(Arc<Mutex<Observed>>, String)>) -> Json<Value> {
    let observed = observed
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut network = json!(&*observed);
    network["stablecoinFaucet"] = json!(faucet);
    Json(json!({
        "service": "credit-observer",
        "phase": "ready",
        "block": observed.block,
        "roles": {"network": network},
    }))
}
