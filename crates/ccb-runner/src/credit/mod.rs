//! Run the protocol's credit issuance flow against a running Miden network.
//!
//! Each scenario creates its own accounts and faucets and plays every party from one process.
//! Each party still has its own SDK store and key store, and learns about the others only from
//! what they hand over explicitly or from the chain.
mod bond;
mod collateral;
mod confiscation;
mod issuance;
mod pool;
mod record;
mod tracking;
pub mod web;

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use drex_credit::{
    faucets::{create_stablecoin_faucet, restricted_amounts, token_supply},
    issuer::{decrypt_block, mint_note},
    terms::{same_details, sealed},
    tracker::{FUNGIBLE, Tracker},
};
use drex_participant::{
    bootstrap::create_wallet,
    wallet::{encode_transaction, transaction_status},
};
use miden_client::{
    rpc::{NodeRpcClient, domain::account::AccountFetch, domain::status::NetworkNoteStatus},
    transaction::{
        ForeignAccount, TransactionRequest, TransactionRequestBuilder, TransactionResult,
        TransactionStatus,
    },
};
use miden_objects::account_file::AccountFile;
use miden_protocol::{
    Felt, Word,
    account::{Account, AccountId, AccountType},
    asset::{AssetAmount, AssetId, FungibleAsset},
    block::{BlockNumber, SignedBlock},
    crypto::ecdh::ecgfp5::SecretKey,
    errors::MasmError,
    note::{Note, NoteRecipient, NoteType, Nullifier},
    transaction::{
        IesSealSeed, InputNote, OutputNote, PrivateOutputNote, RawOutputNote, TransactionId,
    },
};
use miden_standards::note::{
    EncryptedAssetsAttachment, EncryptedAssetsIssuerKey, NetworkNoteExt, P2idNote,
};
use tokio::time::{Instant, sleep};

use crate::{
    files::{private_dir, save},
    ledger::{Actor, Ledger},
    setup::fee_faucet,
};

/// USDCx each wallet starts with, enough to pay for all of its transactions.
const WALLET_FEES: u64 = 10_000_000;
/// USDCx a network faucet starts with. The faucet pays for the transactions the network
/// executes against it.
const FAUCET_FEES: u64 = 4_000_000;
/// How long to wait for a wallet's transaction to be included.
const COMMIT_TIMEOUT: Duration = Duration::from_secs(240);
/// How long to wait for the network transaction builder to execute a network note.
const NETWORK_TIMEOUT: Duration = Duration::from_secs(300);
const POLL: Duration = Duration::from_secs(2);
/// How many recent blocks a run keeps in memory.
const BLOCK_CACHE: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scenario {
    /// `credit_issuance_and_repayment`
    Bond,
    EscrowReclaim,
    /// `stablecoin_confiscation_and_remint`
    Confiscation,
    /// `issuer_tracks_private_stablecoin_transfers`
    Tracking,
    /// `issuer_tracks_private_bond_transfers` (protocol PR 4284)
    BondTracking,
    /// A bond pledged to a lending pool and sold after the fund defaults.
    Collateral,
    /// A bond pledged to a lending pool that is a network account whose rules are its code.
    Pool,
}

impl Scenario {
    pub const ALL: [Self; 7] = [
        Self::Bond,
        Self::EscrowReclaim,
        Self::Confiscation,
        Self::Tracking,
        Self::BondTracking,
        Self::Collateral,
        Self::Pool,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::Bond => "bond",
            Self::EscrowReclaim => "escrow-reclaim",
            Self::Confiscation => "confiscation",
            Self::Tracking => "tracking",
            Self::BondTracking => "bond-tracking",
            Self::Collateral => "collateral",
            Self::Pool => "pool",
        }
    }
}

/// Run the scenarios in order. `state` receives one fresh directory per scenario with the
/// parties' stores, account files and the journal of submitted transactions.
pub async fn run(
    rpc: &str,
    state: &Path,
    funding_account: &Path,
    scenarios: &[Scenario],
) -> Result<()> {
    private_dir(state)?;
    for scenario in scenarios {
        let dir = state.join(scenario.name());
        ensure!(
            !dir.try_exists()?,
            "{} already holds a run of this scenario. Choose a fresh state directory",
            dir.display()
        );
        private_dir(&dir)?;
        println!("== {} ==", scenario.name());
        let mut net = Net::connect(rpc, &dir, funding_account).await?;
        match scenario {
            Scenario::Bond => bond::run(&mut net, bond::Outcome::Issue).await,
            Scenario::EscrowReclaim => bond::run(&mut net, bond::Outcome::Reclaim).await,
            Scenario::Confiscation => confiscation::run(&mut net).await,
            Scenario::Tracking => tracking::run(&mut net).await,
            Scenario::BondTracking => bond::run(&mut net, bond::Outcome::Sale).await,
            Scenario::Collateral => collateral::run(&mut net).await,
            Scenario::Pool => pool::run(&mut net).await,
        }
        .with_context(|| format!("scenario {}", scenario.name()))?;
        println!("== {} passed ==", scenario.name());
    }
    Ok(())
}

/// One executed step: a party's confirmed transaction, a transaction the network executed, or
/// a transaction the chain's rules rejected.
#[derive(Clone, Debug, serde::Serialize)]
pub struct Event {
    pub step: u32,
    /// The `id` of the outcome of the step the event belongs to. Zero outside a step.
    #[serde(rename = "stepId")]
    pub step_id: u64,
    /// What the step belongs to, such as the action a user started.
    pub scope: String,
    pub label: String,
    /// `transaction`, `network` or `rejected`.
    pub kind: &'static str,
    pub account: String,
    pub transaction: Option<String>,
    pub block: Option<u32>,
    pub detail: Option<String>,
    /// The loan a party's own transaction belongs to. Only that party's log has it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub loan: Option<String>,
}

/// A confirmed transaction of one party.
pub(crate) struct Receipt {
    pub result: TransactionResult,
    pub block: BlockNumber,
}

/// The chain and the files of one scenario run.
pub(crate) struct Net {
    pub ledger: Ledger,
    dir: PathBuf,
    pub fee_faucet: AccountId,
    /// Taken out only while the distributor's own transaction runs.
    distributor: Option<Actor>,
    step: u32,
    /// Every step so far, in order. Shared so that an observer can follow a run.
    pub events: Arc<Mutex<Vec<Event>>>,
    pub scope: String,
    /// What every transaction of the run consumed, changed and created.
    pub records: record::Records,
    blocks: Mutex<BTreeMap<u32, SignedBlock>>,
}

impl Net {
    async fn connect(rpc: &str, dir: &Path, funding_account: &Path) -> Result<Self> {
        let ledger = Ledger::connect(rpc, dir).await?;
        let file = AccountFile::read(funding_account).context("loading the USDCx distributor")?;
        // The file holds the distributor's genesis state. A store that starts from it cannot
        // follow transactions another store submitted, so start from the chain's state.
        let (account, keys) = file.into_parts();
        let account = match ledger.rpc().get_account_details(account.id()).await? {
            Some(current) => current,
            None => account,
        };
        let file = AccountFile::new(account, keys);
        let distributor = ledger.actor(&dir.join("wallets"), &file).await?;
        let fee_faucet = fee_faucet(&distributor.client).await?;
        Ok(Self {
            ledger,
            dir: dir.to_owned(),
            fee_faucet,
            distributor: Some(distributor),
            step: 0,
            events: Arc::default(),
            scope: String::new(),
            records: record::Records::default(),
            blocks: Mutex::default(),
        })
    }

    /// The chain as one party sees it, with that party's wallet and without the distributor.
    /// `dir` is the party's own private directory.
    pub async fn open(rpc: &str, dir: &Path, wallet: &AccountFile) -> Result<(Self, Actor)> {
        let ledger = Ledger::connect(rpc, dir).await?;
        let actor = ledger.actor(&dir.join("wallets"), wallet).await?;
        let fee_faucet = fee_faucet(&actor.client).await?;
        let net = Self {
            ledger,
            dir: dir.to_owned(),
            fee_faucet,
            distributor: None,
            step: 0,
            events: Arc::default(),
            scope: String::new(),
            records: record::Records::default(),
            blocks: Mutex::default(),
        };
        Ok((net, actor))
    }

    pub fn rpc(&self) -> &dyn NodeRpcClient {
        self.ledger.rpc()
    }

    fn record(
        &self,
        label: &str,
        kind: &'static str,
        account: AccountId,
        transaction: Option<TransactionId>,
        block: Option<BlockNumber>,
        detail: Option<String>,
    ) {
        self.record_for(None, label, kind, account, transaction, block, detail);
    }

    #[allow(clippy::too_many_arguments)]
    fn record_for(
        &self,
        loan: Option<Word>,
        label: &str,
        kind: &'static str,
        account: AccountId,
        transaction: Option<TransactionId>,
        block: Option<BlockNumber>,
        detail: Option<String>,
    ) {
        if let ("rejected", Some(reason)) = (kind, &detail) {
            self.records.explain(label, reason);
        }
        self.events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(Event {
                step: self.step,
                step_id: self.records.step,
                scope: self.scope.clone(),
                label: label.to_owned(),
                kind,
                account: account.to_hex(),
                transaction: transaction.map(|id| id.to_string()),
                block: block.map(|block| block.as_u32()),
                detail,
                loan: loan.map(|loan| loan.to_hex()),
            });
    }

    fn frame<'a>(&'a self, label: &'a str) -> record::Frame<'a> {
        record::Frame {
            seq: self.step,
            action: &self.scope,
            label,
            fee_faucet: self.fee_faucet,
        }
    }

    pub async fn tip(&self) -> Result<BlockNumber> {
        let (header, _) = self.rpc().get_block_header_by_number(None, false).await?;
        Ok(header.block_num())
    }

    /// A committed block. Blocks do not change, so each one is requested once.
    pub async fn block(&self, number: BlockNumber) -> Result<SignedBlock> {
        let cached = |blocks: &Mutex<BTreeMap<u32, SignedBlock>>| {
            blocks
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .get(&number.as_u32())
                .cloned()
        };
        if let Some(block) = cached(&self.blocks) {
            return Ok(block);
        }
        let (block, _) = self.rpc().get_block_by_number(number, false).await?;
        ensure!(
            block.header().block_num() == number,
            "node returned a different block"
        );
        let mut blocks = self
            .blocks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        while blocks.len() >= BLOCK_CACHE {
            blocks.pop_first();
        }
        blocks.insert(number.as_u32(), block.clone());
        Ok(block)
    }

    /// The store and key store of a party's account, in the party's own directory.
    pub async fn party(&self, label: &str, file: &AccountFile) -> Result<Actor> {
        save(&self.dir.join(format!("{label}.mac")), &file.to_bytes())?;
        let actor = self.ledger.actor(&self.dir.join("wallets"), file).await?;
        println!("account  {label}  {}", actor.id.to_hex());
        Ok(actor)
    }

    /// A new wallet with its own signing key.
    pub async fn wallet(&self, label: &str, kind: AccountType) -> Result<Actor> {
        let file = create_wallet(rand::random(), kind, None)?;
        self.party(label, &file).await
    }

    /// A network account. Nobody holds a key for it: its store only executes the transaction
    /// that deploys it.
    pub async fn network_account(&self, label: &str, account: Account) -> Result<Actor> {
        self.party(label, &AccountFile::new(account, vec![])).await
    }

    /// Execute, prove and submit a party's transaction and wait until a block includes it.
    pub async fn submit(
        &mut self,
        label: &str,
        party: &mut Actor,
        request: TransactionRequest,
    ) -> Result<Receipt> {
        self.attempt(label, party, request)
            .await?
            .with_context(|| format!("executing {label}"))
    }

    /// Like [`Self::submit`], but a transaction that does not execute is not a failure of the
    /// run: the inner error is the executor's, for a caller that reports rejections.
    pub async fn attempt(
        &mut self,
        label: &str,
        party: &mut Actor,
        request: TransactionRequest,
    ) -> Result<Result<Receipt, anyhow::Error>> {
        self.step += 1;
        let step = format!("{:02}-{label}", self.step);
        party.client.sync_state().await?;
        let started = Instant::now();
        let pending = record::Pending::of(&request);
        let result = match party.client.execute_transaction(party.id, request).await {
            Ok(result) => result,
            Err(error) => {
                let error = anyhow::Error::from(error);
                let account = party.account().await.ok();
                let reason = format!("{error:#}");
                self.records.rejected(
                    self.frame(label),
                    party.id,
                    account.as_ref(),
                    &pending,
                    &reason,
                );
                return Ok(Err(error));
            }
        };
        let proving = Instant::now();
        let proof = party.client.prove_transaction(&result).await?;
        let proving = proving.elapsed();
        // Record the transaction before the node admits it.
        save(
            &self.dir.join(format!("{step}.transaction")),
            &encode_transaction(&result),
        )?;
        let tip = party.client.get_sync_height().await?;
        party.client.apply_transaction(&result, tip).await?;
        party
            .client
            .submit_proven_transaction(proof, &result)
            .await
            .with_context(|| {
                // A transaction that reads a transfer policy or a fee policy expires 20 blocks
                // after its reference block, and the proof has to be ready before that.
                format!(
                    "submitting {label}, {}s after executing it at reference block {}",
                    started.elapsed().as_secs(),
                    result.block_num()
                )
            })?;

        let deadline = Instant::now() + COMMIT_TIMEOUT;
        let block = loop {
            party.client.sync_state().await?;
            match transaction_status(&party.client, result.id()).await? {
                Some(TransactionStatus::Committed { block_number, .. }) => break block_number,
                Some(TransactionStatus::Discarded(reason)) => {
                    bail!(
                        "{label}: transaction {} was discarded: {reason:?}",
                        result.id()
                    )
                }
                Some(TransactionStatus::Pending) | None => {}
            }
            ensure!(
                Instant::now() < deadline,
                "{label}: transaction {} is still pending after {COMMIT_TIMEOUT:?}",
                result.id()
            );
            sleep(POLL).await;
        };
        crate::confirm_transaction(self.rpc(), result.id().as_word(), block.as_u32()).await?;
        println!("{step}  tx {}  block {block}", result.id());
        self.record(
            label,
            "transaction",
            party.id,
            Some(result.id()),
            Some(block),
            None,
        );
        self.records.own(
            self.frame(label),
            &pending,
            &result,
            block.as_u32(),
            Some(proving),
        );
        Ok(Ok(Receipt { result, block }))
    }

    /// Execute a party's transaction that the chain's rules must reject, and return the
    /// execution error.
    pub async fn rejected(
        &mut self,
        label: &str,
        party: &mut Actor,
        request: TransactionRequest,
        expected: &str,
    ) -> Result<()> {
        self.step += 1;
        party.client.sync_state().await?;
        let pending = record::Pending::of(&request);
        let error = match party.client.execute_transaction(party.id, request).await {
            Ok(result) => bail!(
                "{label}: transaction {} executed, expected the rejection `{expected}`",
                result.id()
            ),
            Err(error) => anyhow::Error::from(error),
        };
        let code = error_code(expected);
        ensure!(
            is_rejection(&error, expected),
            "{label}: rejected for a different reason than `{expected}` (error code {code}): \
             {error:#} {error:?}"
        );
        println!(
            "{:02}-{label}  rejected: {expected} (error code {code})",
            self.step
        );
        self.record(
            label,
            "rejected",
            party.id,
            None,
            None,
            Some(expected.to_owned()),
        );
        let account = party.account().await.ok();
        self.records.rejected(
            self.frame(label),
            party.id,
            account.as_ref(),
            &pending,
            expected,
        );
        Ok(())
    }

    /// Execute and prove a party's transaction that is valid on its own, and have the node
    /// refuse it because the chain already spent one of its input notes. Nothing of it is
    /// applied to the party's store.
    pub async fn refused(
        &mut self,
        label: &str,
        party: &mut Actor,
        request: TransactionRequest,
        expected: &str,
    ) -> Result<()> {
        self.step += 1;
        party.client.sync_state().await?;
        let pending = record::Pending::of(&request);
        let result = party
            .client
            .execute_transaction(party.id, request)
            .await
            .with_context(|| format!("{label}: the transaction must execute on its own"))?;
        let proof = party.client.prove_transaction(&result).await?;
        let error = match party.client.submit_proven_transaction(proof, &result).await {
            Ok(block) => bail!(
                "{label}: the node admitted transaction {} at block {block}, expected the \
                 refusal `{expected}`",
                result.id()
            ),
            Err(error) => anyhow::Error::from(error),
        };
        ensure!(
            format!("{error:#} {error:?}").contains(expected),
            "{label}: refused for a different reason than `{expected}`: {error:#} {error:?}"
        );
        println!(
            "{:02}-{label}  proven transaction {} refused by the node: {expected}",
            self.step,
            result.id()
        );
        self.record(
            label,
            "rejected",
            party.id,
            None,
            None,
            Some(expected.to_owned()),
        );
        let account = party.account().await.ok();
        self.records.rejected(
            self.frame(label),
            party.id,
            account.as_ref(),
            &pending,
            expected,
        );
        Ok(())
    }

    /// Fund new wallets with the fee asset from the distributor, in private P2ID notes that
    /// the distributor hands to each owner.
    pub async fn fund(&mut self, targets: &[AccountId]) -> Result<Vec<Note>> {
        let asset = FungibleAsset::new(self.fee_faucet, WALLET_FEES)?;
        let mut distributor = self.distributor.take().context("distributor is in use")?;
        let notes = targets
            .iter()
            .map(|target| p2id(distributor.id, *target, asset, NoteType::Private))
            .collect::<Result<Vec<_>>>()?;
        let receipt = match send_request(&notes, distributor.id, &[]) {
            Ok(request) => self.submit("fund-wallets", &mut distributor, request).await,
            Err(error) => Err(error),
        };
        self.distributor = Some(distributor);
        let receipt = receipt?;
        notes
            .iter()
            .map(|note| sealed_by(note, &receipt.result))
            .collect()
    }

    /// A party claims notes whose details it holds. Claiming is the first transaction of a new
    /// wallet, which deploys it.
    pub async fn claim(
        &mut self,
        label: &str,
        party: &mut Actor,
        notes: &[Note],
    ) -> Result<Receipt> {
        self.claim_opening(label, party, notes, vec![]).await
    }

    /// Like [`Self::claim`], with `openings` in the transaction's advice: what a blinded
    /// payment note's script asks its target for (see [`drex_credit::payment`]).
    pub async fn claim_opening(
        &mut self,
        label: &str,
        party: &mut Actor,
        notes: &[Note],
        openings: Vec<(Word, Vec<Felt>)>,
    ) -> Result<Receipt> {
        let mut inputs = Vec::new();
        for note in notes {
            inputs.push(self.input(party, note).await?);
        }
        let request = consume_request_with(inputs, notes, party.id, &[], vec![], openings)?;
        self.submit(label, party, request).await
    }

    /// The note with its inclusion proof from the node. The party supplies the details.
    pub async fn input(&self, party: &mut Actor, note: &Note) -> Result<InputNote> {
        self.ledger.input(party, note).await
    }

    /// A note the chain already spent, with its inclusion proof from the node. It is not
    /// imported into a store: the SDK does not execute with a note it knows is spent, and what
    /// [`Self::refused`] shows is the node's own rule.
    pub async fn spent_input(&self, note: &Note) -> Result<InputNote> {
        let fetched = self.rpc().get_note_by_id(note.id()).await?;
        ensure!(
            fetched.id() == note.id() && fetched.metadata() == note.metadata(),
            "published note differs from the agreed private note"
        );
        Ok(InputNote::Authenticated {
            note: note.clone(),
            proof: fetched.inclusion_proof().clone(),
        })
    }

    /// Deploy a network account: its owner funds it with the fee asset in a public P2ID note,
    /// and the account's first transaction consumes that note. The node accepts this one
    /// transaction of a network account from a user. Afterwards only the network transaction
    /// builder executes against it. A retry with the same account reuses the funding note.
    pub async fn deploy_network_account(
        &mut self,
        label: &str,
        owner: &mut Actor,
        account: Account,
    ) -> Result<AccountId> {
        let id = account.id();
        let mut deployer = self.network_account(label, account).await?;
        let (operation, funding) = deployment_funding(owner.id, id, self.fee_faucet)?;
        let funding = self
            .post_loan_note(&format!("fund-{label}"), operation, owner, &funding)
            .await?;
        self.take_credit_note(
            &format!("deploy-{label}"),
            operation,
            &mut deployer,
            &funding,
            &[],
        )
        .await?;
        let deployed = self
            .rpc()
            .get_account_details(id)
            .await?
            .with_context(|| format!("{label} is not on-chain after its deployment"))?;
        ensure!(
            deployed.is_public() && deployed.nonce().as_canonical_u64() == 1,
            "{label} was not deployed as a public account"
        );
        Ok(id)
    }

    /// Why the network has not executed a network note so far: the error of its last attempt,
    /// if it made one. `None` while it has not tried, or if the node cannot say.
    pub async fn network_refusal(&self, note: miden_protocol::note::NoteId) -> Option<String> {
        let info = self.rpc().get_network_note_status(note).await.ok()?;
        info.last_error.filter(|_| info.attempt_count > 0)
    }

    /// The public state of an account, or `None` while the account is not on-chain. The node
    /// answers a lookup of an unknown public account with an error, not with an empty result.
    pub async fn deployed(&self, id: AccountId) -> Result<Option<Account>> {
        match self.rpc().get_account_details(id).await {
            Ok(account) => Ok(account),
            Err(error) if error.to_string().contains("account not found") => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    /// The current public state of an account, from the node.
    pub async fn public_account(&self, id: AccountId) -> Result<Account> {
        self.rpc()
            .get_account_details(id)
            .await?
            .with_context(|| format!("account {} has no public state", id.to_hex()))
    }

    /// Wait until the network transaction builder has executed the network note against
    /// `account`, and return that transaction and its block.
    pub async fn network_transaction(
        &mut self,
        label: &str,
        note: &Note,
        account: AccountId,
        from: BlockNumber,
    ) -> Result<(TransactionId, BlockNumber)> {
        ensure!(note.is_network_note(), "{label}: not a network note");
        self.step += 1;
        let nullifier = note.nullifier();
        let deadline = Instant::now() + NETWORK_TIMEOUT;
        let block = loop {
            if let Some(block) = self.spent_at(nullifier, from).await? {
                break block;
            }
            let status = self.rpc().get_network_note_status(note.id()).await;
            let report = match &status {
                Ok(info) => format!(
                    "status {}, {} attempts, last error: {}",
                    info.status,
                    info.attempt_count,
                    info.last_error.as_deref().unwrap_or("none")
                ),
                Err(error) => format!("status unavailable: {error}"),
            };
            ensure!(
                !matches!(&status, Ok(info) if matches!(info.status, NetworkNoteStatus::Discarded)),
                "{label}: the network discarded note {}: {report}",
                note.id()
            );
            ensure!(
                Instant::now() < deadline,
                "{label}: the network did not execute note {} within {NETWORK_TIMEOUT:?}: {report}",
                note.id()
            );
            sleep(POLL).await;
        };
        let body = self.block(block).await?;
        let transaction = body
            .body()
            .transactions()
            .iter()
            .flat_map(|group| group.as_slice())
            .find(|tx| {
                tx.account_id() == account
                    && tx
                        .input_notes()
                        .iter()
                        .any(|input| input.nullifier() == nullifier)
            })
            .with_context(|| {
                format!(
                    "{label}: block {block} spends note {} outside {}",
                    note.id(),
                    account.to_hex()
                )
            })?
            .id();
        println!(
            "{:02}-{label}  network tx {transaction}  block {block}",
            self.step
        );
        self.record(
            label,
            "network",
            account,
            Some(transaction),
            Some(block),
            None,
        );
        self.records
            .network(self.frame(label), &body, transaction, note);
        Ok((transaction, block))
    }

    /// The block in which the nullifier was created, if any, searching from `from`.
    pub async fn spent_at(
        &self,
        nullifier: Nullifier,
        from: BlockNumber,
    ) -> Result<Option<BlockNumber>> {
        let heights = self
            .rpc()
            .get_nullifier_commit_heights(BTreeSet::from([nullifier]), from)
            .await?;
        Ok(heights.get(&nullifier).copied().flatten())
    }

    /// Find a private payment with the agreed sender, recipient and assets. Verify its ID
    /// with the attachments the sender published before importing it into the wallet.
    pub async fn find(
        &self,
        label: &str,
        expected: &Note,
        from: u32,
        through: u32,
    ) -> Result<Option<(Note, BlockNumber)>> {
        for number in from..=through {
            let block = self.block(number.into()).await?;
            let mut found = None;
            for (_, output) in block.body().output_notes() {
                let OutputNote::Private(output) = output else {
                    continue;
                };
                if same_details(expected, output.header()) {
                    let note = sealed(expected, output.attachments());
                    ensure!(
                        found.is_none(),
                        "{label}: block {number} holds the derived note more than once"
                    );
                    ensure!(
                        note.id() == output.id(),
                        "{label}: the on-chain note differs from the derived one"
                    );
                    found = Some(note);
                }
            }
            if let Some(note) = found {
                return Ok(Some((note, number.into())));
            }
        }
        Ok(None)
    }

    /// Check that the block holds only a commitment to the private account's new state, and
    /// that it is the commitment to the state in the owner's store.
    pub async fn verify_private_update(&self, party: &Actor, block: BlockNumber) -> Result<()> {
        let account = party.account().await?;
        let signed = self.block(block).await?;
        let update = signed
            .body()
            .updated_accounts()
            .iter()
            .find(|update| update.account_id() == party.id)
            .context("the block must update the account")?;
        ensure!(
            update.is_private(),
            "the block must hold only the account's commitment"
        );
        ensure!(
            update.final_state_commitment() == account.to_commitment(),
            "the owner's copy of the account differs from the on-chain commitment"
        );
        Ok(())
    }
}

/// The stablecoin of one scenario: the issuer's wallet, its decryption key and the faucet.
pub(crate) struct Stablecoin {
    pub issuer: Actor,
    pub faucet_id: AccountId,
    pub secret_key: SecretKey,
}

impl Stablecoin {
    const FAUCET_LABEL: &str = "stablecoin-faucet";

    fn new_faucet(
        issuer: AccountId,
        secret_key: &SecretKey,
        fee_faucet: AccountId,
    ) -> Result<Account> {
        create_stablecoin_faucet(
            rand::random(),
            issuer,
            EncryptedAssetsIssuerKey::new(secret_key.public_key()),
            fee_faucet,
        )
    }

    /// Create the issuer's private wallet and deploy the stablecoin faucet it controls.
    /// `issuer_fees` is the issuer's funding note from the distributor.
    pub async fn deploy(net: &mut Net, mut issuer: Actor, issuer_fees: Note) -> Result<Self> {
        net.claim("issuer-claims-fees", &mut issuer, &[issuer_fees])
            .await?;
        let secret_key = SecretKey::with_rng(&mut rand::rng());
        let faucet = Self::new_faucet(issuer.id, &secret_key, net.fee_faucet)?;
        let faucet_id = net
            .deploy_network_account(Self::FAUCET_LABEL, &mut issuer, faucet)
            .await?;
        Ok(Self {
            issuer,
            faucet_id,
            secret_key,
        })
    }

    pub fn asset(&self, amount: u64) -> Result<FungibleAsset> {
        Ok(FungibleAsset::new(self.faucet_id, amount)?)
    }

    pub fn asset_id(&self) -> AssetId {
        AssetId::new_fungible(self.faucet_id)
    }

    /// The issuer sends a note to the faucet from its wallet, and the network executes it.
    /// Creating the note asks the faucet for the note's fee, so the faucet is a foreign
    /// account of the issuer's transaction.
    pub async fn issuer_note(
        &mut self,
        net: &mut Net,
        label: &str,
        note: &Note,
    ) -> Result<BlockNumber> {
        let request = send_request(
            std::slice::from_ref(note),
            self.issuer.id,
            &[self.faucet_id],
        )?;
        let receipt = net
            .submit(&format!("issuer-sends-{label}"), &mut self.issuer, request)
            .await?;
        let (_, block) = net
            .network_transaction(
                &format!("faucet-executes-{label}"),
                note,
                self.faucet_id,
                receipt.block,
            )
            .await?;
        Ok(block)
    }

    /// The issuer has the faucet mint `amount` into a public P2ID note for `target`. Returns
    /// the note once the chain holds exactly it.
    pub async fn mint(
        &mut self,
        net: &mut Net,
        label: &str,
        target: AccountId,
        amount: u64,
    ) -> Result<Note> {
        let (mint, p2id) = mint_note(
            self.issuer.id,
            self.faucet_id,
            target,
            AssetAmount::new(amount)?,
            rand::random(),
            rand::random(),
        )?;
        self.issuer_note(net, label, &mint).await?;
        let minted = net
            .rpc()
            .get_note_by_id(p2id.id())
            .await
            .with_context(|| format!("{label}: the faucet did not create the P2ID note"))?;
        ensure!(
            minted.metadata() == p2id.metadata(),
            "{label}: the minted note differs from the requested one"
        );
        Ok(p2id)
    }

    /// The faucet's public state.
    pub async fn faucet(&self, net: &Net) -> Result<Account> {
        net.public_account(self.faucet_id).await
    }

    /// A private P2ID note in which `sender` pays `amount` stablecoins to `target`.
    pub fn payment(&self, sender: AccountId, target: AccountId, amount: u64) -> Result<Note> {
        p2id(sender, target, self.asset(amount)?, NoteType::Private)
    }
}

/// What the stablecoin issuer reads from the chain with nothing but its decryption key.
pub(crate) struct IssuerView<'a> {
    pub key: &'a SecretKey,
    /// The first block the issuer has not read.
    pub next: BlockNumber,
}

impl IssuerView<'_> {
    /// Read every block up to `through` and return the single private note whose attachment
    /// decrypts with the issuer's key, the block it is in and the details the issuer learns.
    pub async fn single_new_note(
        &mut self,
        net: &Net,
        through: BlockNumber,
    ) -> Result<(BlockNumber, PrivateOutputNote, EncryptedAssetsAttachment)> {
        reached(net, through).await?;
        let mut decrypted = Vec::new();
        for number in self.next.as_u32()..=through.as_u32() {
            let block = net.block(number.into()).await?;
            for (note, details) in decrypt_block(block.body(), self.key) {
                decrypted.push((BlockNumber::from(number), note, details));
            }
        }
        self.next = through + 1;
        let Ok([note]) = <[_; 1]>::try_from(decrypted) else {
            bail!("the issuer must decrypt exactly one note in the blocks it read");
        };
        Ok(note)
    }
}

/// Wait until the chain has reached block `through`.
pub(crate) async fn reached(net: &Net, through: BlockNumber) -> Result<()> {
    let deadline = Instant::now() + COMMIT_TIMEOUT;
    while net.tip().await? < through {
        ensure!(
            Instant::now() < deadline,
            "the chain did not reach block {through}"
        );
        sleep(POLL).await;
    }
    Ok(())
}

/// An authority reads every block up to `through` into its ledger, with its decryption key and
/// the public RPC only.
pub(crate) async fn follow(
    net: &Net,
    tracker: &mut Tracker,
    key: &SecretKey,
    through: BlockNumber,
) -> Result<()> {
    reached(net, through).await?;
    for number in tracker.next_block()..=through.as_u32() {
        let block = net.block(number.into()).await?;
        tracker.read_block(number, block.body(), key)?;
    }
    Ok(())
}

/// The issuer's ledger at rest, against what only the account holders and the faucet know: its
/// balance of every wallet is the wallet's own, the notes nobody consumed hold `in_transit`, and
/// what it accounts for, less what the faucet records as confiscated, is the token supply.
pub(crate) async fn check_ledger(
    net: &Net,
    stablecoin: &Stablecoin,
    tracker: &mut Tracker,
    through: BlockNumber,
    wallets: &[(&str, &Actor)],
    in_transit: u64,
) -> Result<()> {
    check_ledger_with(net, stablecoin, tracker, through, wallets, &[], in_transit).await
}

/// The chain's height, and how many seconds a block takes by the timestamps of the last blocks:
/// `None` on a chain too short to tell.
pub(crate) async fn block_seconds(rpc: &dyn NodeRpcClient) -> Result<(u32, Option<u32>)> {
    const SPAN: u32 = 20;
    let (tip, _) = rpc.get_block_header_by_number(None, false).await?;
    let number = tip.block_num().as_u32();
    let span = SPAN.min(number.saturating_sub(1));
    if span == 0 {
        return Ok((number, None));
    }
    let (earlier, _) = rpc
        .get_block_header_by_number(Some((number - span).into()), false)
        .await?;
    let elapsed = tip.timestamp().saturating_sub(earlier.timestamp());
    let seconds = Some((elapsed + span / 2) / span).filter(|seconds| *seconds > 0);
    Ok((number, seconds))
}

/// Like [`check_ledger`], with `public` accounts nobody holds a store for, such as a network
/// account: their balance is the one in their on-chain state.
pub(crate) async fn check_ledger_with(
    net: &Net,
    stablecoin: &Stablecoin,
    tracker: &mut Tracker,
    through: BlockNumber,
    wallets: &[(&str, &Actor)],
    public: &[(&str, AccountId)],
    in_transit: u64,
) -> Result<()> {
    follow(net, tracker, &stablecoin.secret_key, through).await?;
    let faucet = stablecoin.faucet(net).await?;
    let mut held = 0;
    let mut confiscated = 0;
    let holders = wallets
        .iter()
        .map(|(name, wallet)| (*name, wallet.id, Some(*wallet)))
        .chain(public.iter().map(|(name, id)| (*name, *id, None)));
    for (name, id, wallet) in holders {
        // a public account's balance is on-chain, a private one's only in its owner's store
        let own = match wallet {
            Some(wallet) if !id.is_public() => balance(wallet, stablecoin.asset_id()).await?,
            _ => net
                .public_account(id)
                .await?
                .vault()
                .get_balance(stablecoin.asset_id())?,
        };
        check(
            &format!("issuer's ledger: {name}'s balance is the wallet's own"),
            tracker.balance(id, FUNGIBLE),
            own.as_u64() as i64,
        )?;
        held += own.as_u64();
        confiscated += restricted_amounts(&faucet, id)?.1.as_u64();
    }
    check(
        "issuer's ledger: nobody else holds stablecoins",
        tracker.held(FUNGIBLE),
        held as i64,
    )?;
    check(
        "issuer's ledger: in notes nobody consumed",
        tracker.in_transit_amount(FUNGIBLE),
        in_transit,
    )?;
    check(
        "issuer's ledger: held plus in transit, less confiscated, is the token supply",
        held + in_transit - confiscated,
        token_supply(&faucet)?.as_u64(),
    )
}

fn error_code(message: &str) -> u64 {
    MasmError::new(message.to_owned()).code().as_canonical_u64()
}

/// Whether the executor's `error` is the assertion with the message `expected`.
///
/// The executor names an assertion by its message only if it knows the source of the failing
/// code, which it does for the standards library and not for the stablecoin's own policy
/// component. The error code is derived from the message and always there.
pub(crate) fn is_rejection(error: &anyhow::Error, expected: &str) -> bool {
    let text = format!("{error:#} {error:?}");
    text.contains(expected) || text.contains(&format!("error code: {}", error_code(expected)))
}

pub(crate) fn p2id(
    sender: AccountId,
    target: AccountId,
    asset: FungibleAsset,
    note_type: NoteType,
) -> Result<Note> {
    p2id_with_serial(sender, target, asset, note_type, rand::random())
}

fn p2id_with_serial(
    sender: AccountId,
    target: AccountId,
    asset: FungibleAsset,
    note_type: NoteType,
    serial: Word,
) -> Result<Note> {
    Ok(P2idNote::builder()
        .sender(sender)
        .target(target)
        .asset(asset)
        .note_type(note_type)
        .serial_number(serial)
        .build()?
        .into())
}

fn deployment_funding(
    owner: AccountId,
    account: AccountId,
    fee_faucet: AccountId,
) -> Result<(Word, Note)> {
    use miden_protocol::Hasher;

    let domain = Hasher::hash(b"drex::network-account-deployment");
    let id = Word::from([
        account.prefix().as_felt(),
        account.suffix(),
        Felt::ZERO,
        Felt::ZERO,
    ]);
    let operation = Hasher::hash_double_word(&[domain, id]);
    let serial = Hasher::hash_double_word(&[domain, operation]);
    // The deployer submits the first transaction itself, so the note needs no network target.
    let note = p2id_with_serial(
        owner,
        account,
        FungibleAsset::new(fee_faucet, FAUCET_FEES)?,
        NoteType::Public,
        serial,
    )?;
    Ok((operation, note))
}

/// Public faucets whose state a transaction reads.
fn foreign(accounts: impl IntoIterator<Item = AccountId>) -> Result<Vec<ForeignAccount>> {
    accounts
        .into_iter()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(|id| Ok(ForeignAccount::public(id, AccountFetch::new())?))
        .collect()
}

/// Faucets with a transfer policy among the assets of `notes`. Moving such a token runs the
/// faucet's policy against its public state.
fn policy_faucets<'a>(
    notes: impl IntoIterator<Item = &'a Note>,
    executor: AccountId,
) -> impl Iterator<Item = AccountId> {
    notes
        .into_iter()
        .flat_map(|note| note.assets().iter())
        .map(|asset| asset.faucet_id())
        .filter(move |faucet| {
            *faucet != executor
                && faucet.is_public()
                && drex_atomic_ccb::cash::runs_transfer_policy(*faucet)
        })
        .collect::<Vec<_>>()
        .into_iter()
}

/// A fresh encryption seed if the transaction seals a private note that holds a token whose
/// faucet runs a transfer policy.
fn seal_seed<'a>(
    sealed: impl IntoIterator<Item = &'a Note>,
    executor: AccountId,
) -> Option<IesSealSeed> {
    let private: Vec<_> = sealed
        .into_iter()
        .filter(|note| note.metadata().is_private())
        .collect();
    policy_faucets(private, executor)
        .next()
        .map(|_| drex_atomic_ccb::cash::fresh_seal_seed())
}

/// A request that creates `notes`. `targets` are the network accounts the notes are sent to,
/// which price them.
pub(crate) fn send_request(
    notes: &[Note],
    sender: AccountId,
    targets: &[AccountId],
) -> Result<TransactionRequest> {
    let faucets = policy_faucets(notes, sender).chain(targets.iter().copied());
    let mut request = TransactionRequestBuilder::new()
        .own_output_notes(notes.iter().cloned())
        .foreign_accounts(foreign(faucets)?);
    if let Some(seed) = seal_seed(notes, sender) {
        request = request.ies_seal_seed(seed);
    }
    Ok(request.build()?)
}

/// A request that consumes `inputs`, the authenticated forms of `notes`. `created` are the
/// notes the consumed notes' scripts create, such as the payback of a SWAP note: their
/// recipients go into the advice, and a private one holding the stablecoin is sealed with a
/// fresh seed. `targets` are the network accounts created notes are sent to.
pub(crate) fn consume_request(
    inputs: Vec<InputNote>,
    notes: &[Note],
    account: AccountId,
    targets: &[AccountId],
    created: Vec<Note>,
) -> Result<TransactionRequest> {
    consume_request_with(inputs, notes, account, targets, created, vec![])
}

/// Like [`consume_request`], with further entries for the advice map, which a consumed note's
/// script reads.
pub(crate) fn consume_request_with(
    inputs: Vec<InputNote>,
    notes: &[Note],
    account: AccountId,
    targets: &[AccountId],
    created: Vec<Note>,
    advice: Vec<(Word, Vec<Felt>)>,
) -> Result<TransactionRequest> {
    let faucets =
        policy_faucets(notes.iter().chain(&created), account).chain(targets.iter().copied());
    let recipients: Vec<NoteRecipient> = created
        .iter()
        .map(|note| note.recipient().clone())
        .collect();
    let mut request = TransactionRequestBuilder::new()
        .explicit_input_notes(inputs.into_iter().map(|input| (input, None)))
        .foreign_accounts(foreign(faucets)?)
        .expected_output_recipients(recipients)
        .extend_advice_map(advice);
    if let Some(seed) = seal_seed(&created, account) {
        request = request.ies_seal_seed(seed);
    }
    Ok(request.build()?)
}

/// The prepared `note` as the transaction sealed it.
pub(crate) fn sealed_by(note: &Note, result: &TransactionResult) -> Result<Note> {
    let mut matches = result
        .created_notes()
        .iter()
        .filter(|output| same_details(note, output.header()));
    let output = matches
        .next()
        .context("the transaction did not create the prepared note")?;
    ensure!(
        matches.next().is_none(),
        "the transaction created the prepared note more than once"
    );
    let note = sealed(note, output.attachments());
    ensure!(
        note.id() == output.id(),
        "sealed note differs from the note the transaction created"
    );
    Ok(note)
}

/// The notes a transaction created other than the note paying its fee.
pub(crate) fn non_fee_outputs(result: &TransactionResult) -> Vec<&RawOutputNote> {
    result
        .created_notes()
        .iter()
        .filter(|note| note.metadata().tag() != miden_standards::note::TxFeeNote::TAG)
        .collect()
}

/// The stablecoin balance in the owner's own copy of its account.
pub(crate) async fn balance(party: &Actor, asset: AssetId) -> Result<AssetAmount> {
    Ok(party.account().await?.vault().get_balance(asset)?)
}

pub(crate) fn check<T: PartialEq + std::fmt::Debug>(
    what: &str,
    actual: T,
    expected: T,
) -> Result<()> {
    ensure!(
        actual == expected,
        "{what}: expected {expected:?}, found {actual:?}"
    );
    println!("check  {what}: {actual:?}");
    Ok(())
}

#[cfg(test)]
#[tokio::test]
async fn retry_reuses_original_deployment_funding() -> Result<()> {
    use drex_credit::pool::{PoolTerms, create_pool};
    use drex_participant::wallet::decode_transaction;
    use miden_protocol::{
        note::PartialNote,
        testing::account_id::{ACCOUNT_ID_FEE_FAUCET, ACCOUNT_ID_PUBLIC_NON_FUNGIBLE_FAUCET},
    };
    use miden_standards::tx_script::SendNotesTransactionScript;
    use miden_testing::{Auth, MockChain};

    let dir = tempfile::tempdir()?;
    let pool_file = dir.path().join("pool.mac");
    let fee_faucet = AccountId::try_from(ACCOUNT_ID_FEE_FAUCET)?;
    let fee_id = AssetId::new_fungible(fee_faucet);
    let terms = PoolTerms {
        stablecoin_faucet_id: fee_faucet,
        collateral_faucet_id: AccountId::try_from(ACCOUNT_ID_PUBLIC_NON_FUNGIBLE_FAUCET)?,
        term: 20,
        fee: 100,
        max_loan: 1000,
    };
    let pool = create_pool([1; 32], terms, fee_faucet)?;
    let mut builder = MockChain::builder();
    let distributor = builder.add_existing_wallet_with_assets(
        Auth::IncrNonce,
        [FungibleAsset::new(fee_faucet, 2 * FAUCET_FEES)?.into()],
    )?;
    let mut chain = builder.build()?;
    let journal_keys = |operation, pool| {
        (
            Net::loan_stage(distributor.id(), operation, "fund-pool"),
            Net::loan_stage(pool, operation, "deploy-pool"),
        )
    };
    let (operation, funding) = deployment_funding(distributor.id(), pool.id(), fee_faucet)?;
    let keys = journal_keys(operation, pool.id());
    assert_ne!(keys.0, keys.1);
    assert!(funding.metadata().is_public());
    assert!(funding.attachments().is_empty());

    save(&pool_file, &AccountFile::new(pool, vec![]).to_bytes())?;
    let send = SendNotesTransactionScript::new(
        &distributor.code_interface(),
        &[PartialNote::from(funding.clone())],
    )?;
    let sent = chain
        .build_transaction(distributor.id())
        .send_notes_script(&send)
        .expected_output_note(RawOutputNote::Full(funding.clone()))
        .build()?
        .execute()
        .await?;
    let sent = TransactionResult::new(sent, vec![]);
    let journal_path = |stage: &str| dir.path().join(format!("{stage}.transaction"));
    save(&journal_path(&keys.0), &encode_transaction(&sent))?;
    chain.add_pending_executed_transaction(sent.executed_transaction())?;
    chain.prove_next_block()?;
    assert!(chain.is_note_committed(&funding.id()));
    assert!(chain.is_note_unspent(&funding.nullifier()));
    assert!(!journal_path(&keys.1).try_exists()?);

    // Restart between the committed send and the claim, using the saved account and journal.
    let pool = AccountFile::read(&pool_file)?.account().clone();
    let (operation, retry) = deployment_funding(distributor.id(), pool.id(), fee_faucet)?;
    let retry_keys = journal_keys(operation, pool.id());
    assert_eq!(retry.id(), funding.id());
    assert_eq!(retry_keys, keys);
    let replay = decode_transaction(&std::fs::read(journal_path(&retry_keys.0))?)?;
    assert_eq!(replay.id(), sent.id());
    let original = sealed_by(&retry, &replay)?;
    assert_eq!(original.id(), funding.id());
    let claimed = chain
        .build_transaction(pool.clone())
        .authenticated_input_note(original.id())
        .build()?
        .execute()
        .await?;
    let claimed = TransactionResult::new(claimed, vec![]);
    assert!(
        claimed
            .consumed_notes()
            .iter()
            .map(InputNote::id)
            .eq([funding.id()])
    );
    save(&journal_path(&retry_keys.1), &encode_transaction(&claimed))?;
    chain.add_pending_executed_transaction(claimed.executed_transaction())?;
    chain.prove_next_block()?;
    assert!(chain.is_note_consumed(&original.nullifier()));

    let distributor = chain.committed_account(distributor.id())?;
    assert_eq!(
        distributor.vault().get_balance(fee_id)?.as_u64(),
        FAUCET_FEES
    );
    let deployed = chain.committed_account(pool.id())?;
    assert!(deployed.is_public());
    assert_eq!(deployed.nonce(), Felt::ONE);
    assert_eq!(deployed.vault().get_balance(fee_id)?.as_u64(), FAUCET_FEES);

    let other = create_pool([2; 32], terms, fee_faucet)?;
    let (operation, other_funding) = deployment_funding(distributor.id(), other.id(), fee_faucet)?;
    let other_keys = journal_keys(operation, other.id());
    assert_ne!(other_funding.serial_num(), funding.serial_num());
    assert_ne!(other_funding.id(), funding.id());
    assert_ne!(other_keys.0, keys.0);
    assert_ne!(other_keys.1, keys.1);
    Ok(())
}
