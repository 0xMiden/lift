//! The demo and provisioner's transaction journal and SDK submission.
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use drex_atomic_ccb::cash::{same_details, sealed_output};
use drex_participant::wallet::{
    decode_transaction, encode_transaction, release_discarded_input, transaction_status,
};
use miden_client::{
    Client,
    builder::ClientBuilder,
    keystore::FilesystemKeyStore,
    rpc::{Endpoint, GrpcClient, NodeRpcClient},
    transaction::{TransactionRequest, TransactionResult, TransactionStatus},
};
use miden_client_sqlite_store::SqliteStore;
use miden_objects::{account_file::AccountFile, note_file::NoteFile};
use miden_protocol::{
    Word,
    account::{Account, AccountId},
    asset::FungibleAsset,
    block::BlockNumber,
    note::{Note, NoteId},
    transaction::{InputNote, RawOutputNote, TransactionId},
};
use miden_standards::note::TxFeeNote;
use tokio::time::{Instant, interval};

use crate::files::{private_dir, save};

/// Compare the authenticated balance before the claim with the balance in its confirmed patch.
/// Both belong to this transaction, so even a later transfer cannot change the result.
pub fn verify_credit(claim: &TransactionResult, principal: FungibleAsset) -> Result<()> {
    let inputs = claim.tx_inputs();
    let before = inputs.account().vault().get(principal.id())?;
    let expected = match before {
        Some(asset) => principal.add(asset.as_fungible().context("expected a cash balance")?)?,
        None => principal,
    };
    ensure!(
        claim
            .account_patch()
            .vault()
            .updated_assets()
            .any(|asset| asset == expected.into()),
        "the confirmed transaction must credit the entire principal"
    );
    Ok(())
}

/// A private note as the transaction sealed it. A faucet's transfer policy can attach data
/// when a note is sealed, and the attachment is part of the note's on-chain ID. The BRL faucet
/// attaches the note's details encrypted to its issuer.
pub fn sealed(result: &TransactionResult, note: &Note) -> Result<Note> {
    sealed_output(
        note,
        result
            .created_notes()
            .iter()
            .map(|output| (output.header(), output.attachments())),
    )
}

fn verify_result(
    stage: &str,
    account: AccountId,
    inputs: &[NoteId],
    expected: &[Note],
    result: &TransactionResult,
) -> Result<()> {
    ensure!(
        result.executed_transaction().account_id() == account
            && result
                .consumed_notes()
                .iter()
                .map(InputNote::id)
                .eq(inputs.iter().copied()),
        "{stage} belongs to a different account or consumes different input notes"
    );
    let mut outputs = Vec::new();
    let mut has_fee = false;
    for output in result.created_notes().iter() {
        if let RawOutputNote::Full(note) = output
            && note.metadata().is_public()
            && !expected
                .iter()
                .any(|agreed| same_details(agreed, output.header()))
        {
            let [asset] = note.assets().as_slice() else {
                bail!("{stage} created a public note with unexpected assets");
            };
            let serial = TxFeeNote::derive_serial_number(
                account,
                result.tx_inputs().account().nonce(),
                result.block_num(),
            );
            // The standard note fixes its fee tag, script, empty storage and attachments.
            let fee: Note = TxFeeNote::builder()
                .sender(account)
                .serial_number(serial)
                .asset(*asset)
                .build()?
                .into();
            ensure!(
                !has_fee
                    && asset.id() == result.tx_inputs().protocol_config().fee_asset_id()
                    && note.id() == fee.id(),
                "{stage} created an unexpected public note"
            );
            has_fee = true;
        } else {
            outputs.push(output.header());
        }
    }
    // Each private output is one agreed note, apart from what was attached at sealing.
    let agreed: BTreeSet<_> = expected
        .iter()
        .filter_map(|note| sealed(result, note).ok())
        .map(|note| note.id())
        .collect();
    ensure!(
        agreed.len() == expected.len()
            && outputs.len() == expected.len()
            && outputs.iter().all(|output| {
                agreed.contains(&output.id())
                    && expected.iter().any(|note| same_details(note, output))
            }),
        "{stage} did not produce the exact notes agreed by the parties"
    );
    Ok(())
}

pub struct Ledger {
    rpc: Arc<dyn NodeRpcClient>,
    endpoint: Endpoint,
    pub genesis: Word,
    journal: PathBuf,
}

pub struct Actor {
    pub client: Client<FilesystemKeyStore>,
    pub id: AccountId,
    store: Arc<SqliteStore>,
}

impl Actor {
    pub async fn account(&self) -> Result<Account> {
        self.client
            .get_account(self.id)
            .await?
            .context("wallet account missing from its store")
    }

    async fn wait_for_commit(
        &mut self,
        stage: &str,
        id: TransactionId,
        mut status: Option<TransactionStatus>,
    ) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(240);
        let mut poll = interval(Duration::from_secs(2));
        loop {
            match status {
                Some(TransactionStatus::Committed { block_number, .. }) => {
                    println!("{stage}  {id}  block {block_number}");
                    return Ok(());
                }
                Some(TransactionStatus::Discarded(reason)) => {
                    bail!("{stage} discarded: {reason:?}")
                }
                Some(TransactionStatus::Pending) | None => {}
            }
            ensure!(
                Instant::now() < deadline,
                "{stage} is still pending. Rerun the same command to resume"
            );
            poll.tick().await;
            self.client.sync_state().await?;
            status = transaction_status(&self.client, id).await?;
        }
    }
}

impl Ledger {
    pub async fn connect(url: &str, journal: &Path) -> Result<Self> {
        let endpoint = Endpoint::try_from(url).map_err(anyhow::Error::msg)?;
        let rpc = Arc::new(GrpcClient::new(&endpoint, 90_000));
        let (header, _) = rpc
            .get_block_header_by_number(Some(BlockNumber::GENESIS), false)
            .await?;
        let genesis = header.commitment();
        rpc.set_genesis_commitment(genesis).await?;
        Ok(Self {
            rpc,
            endpoint,
            genesis,
            journal: journal.to_owned(),
        })
    }

    pub fn rpc(&self) -> &dyn NodeRpcClient {
        self.rpc.as_ref()
    }

    pub async fn confirmed_settlement(
        &self,
        faucet: &mut Actor,
        input: NoteId,
        outputs: &[Note],
    ) -> Result<Option<TransactionResult>> {
        let bytes = match fs::read(self.journal.join("settlement.transaction")) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(err.into()),
        };
        let result = decode_transaction(&bytes)?;
        verify_result("settlement", faucet.id, &[input], outputs, &result)?;
        faucet.client.sync_state().await?;
        let status = transaction_status(&faucet.client, result.id()).await?;
        if matches!(status, Some(TransactionStatus::Committed { .. })) {
            faucet
                .wait_for_commit("settlement", result.id(), status)
                .await?;
            return Ok(Some(result));
        }
        Ok(None)
    }

    pub async fn actor(&self, wallets: &Path, file: &AccountFile) -> Result<Actor> {
        // Each SDK client caches its genesis handshake for its own SQLite store.
        let builder = ClientBuilder::new().grpc_client(&self.endpoint, Some(90_000));
        self.actor_with(wallets, file, builder).await
    }

    #[cfg(test)]
    pub(crate) async fn mock_actor(
        dir: &Path,
        rpc: Arc<dyn NodeRpcClient>,
        file: &AccountFile,
    ) -> Result<(Self, Actor)> {
        let ledger = Self {
            genesis: rpc.get_genesis_block_header().await?.0.commitment(),
            rpc: rpc.clone(),
            endpoint: Endpoint::localhost(),
            journal: dir.to_owned(),
        };
        let actor = ledger
            .actor_with(dir, file, ClientBuilder::new().rpc(rpc))
            .await?;
        Ok((ledger, actor))
    }

    async fn actor_with(
        &self,
        wallets: &Path,
        file: &AccountFile,
        builder: ClientBuilder<FilesystemKeyStore>,
    ) -> Result<Actor> {
        let id = file.account().id();
        let dir = wallets.join(self.genesis.to_hex()).join(id.to_hex());
        private_dir(&dir)?;
        let keys = Arc::new(FilesystemKeyStore::new(dir.join("keys"))?);
        for key in file.auth_secret_keys() {
            keys.store_key(key)?;
        }
        let store = Arc::new(SqliteStore::new(dir.join("wallet.sqlite3")).await?);
        let mut client = builder
            .store(store.clone())
            .authenticator(keys)
            .build()
            .await?;
        client.ensure_genesis_in_place().await?;
        let (header, _) = client
            .get_block_header_by_num(BlockNumber::GENESIS)
            .await?
            .context("wallet store has no genesis block")?;
        ensure!(
            header.commitment() == self.genesis,
            "wallet belongs to a different chain"
        );
        if client.get_account(id).await?.is_none() {
            client.add_account(file.account(), false).await?;
        }
        client.sync_state().await?;
        Ok(Actor { client, id, store })
    }

    pub async fn input(&self, actor: &mut Actor, note: &Note) -> Result<InputNote> {
        // The executing wallet already has the private note. The node supplies its inclusion
        // proof. A private recipient's account ID never needs to be requested from the fund.
        let fetched = self.rpc.get_note_by_id(note.id()).await?;
        ensure!(
            fetched.id() == note.id() && fetched.metadata() == note.metadata(),
            "published note differs from the agreed private note"
        );
        let proof = fetched.inclusion_proof().clone();
        if !actor
            .client
            .get_input_note(note.id())
            .await?
            .is_some_and(|record| record.is_authenticated() || record.is_consumed())
        {
            actor
                .client
                .import_notes(&[NoteFile::Committed {
                    note: note.clone(),
                    proof: proof.clone(),
                }])
                .await?;
        }
        Ok(InputNote::Authenticated {
            note: note.clone(),
            proof,
        })
    }

    async fn release_discarded_inputs(
        &self,
        actor: &Actor,
        result: &TransactionResult,
    ) -> Result<()> {
        for input in result.consumed_notes().iter() {
            let Some(record) = actor.client.get_input_note(input.id()).await? else {
                continue;
            };
            release_discarded_input(actor.store.as_ref(), self.rpc(), &record, result.id()).await?;
        }
        Ok(())
    }

    pub async fn transaction(
        &self,
        stage: &str,
        actor: &mut Actor,
        request: TransactionRequest,
        expected: &[Note],
    ) -> Result<TransactionResult> {
        Ok(self
            .transaction_with_proving(stage, actor, request, expected)
            .await?
            .0)
    }

    pub async fn transaction_with_proving(
        &self,
        stage: &str,
        actor: &mut Actor,
        request: TransactionRequest,
        expected: &[Note],
    ) -> Result<(TransactionResult, Option<Duration>)> {
        self.checked_transaction(stage, actor, request, expected, async { Ok(()) })
            .await
    }

    pub(crate) async fn checked_transaction(
        &self,
        stage: &str,
        actor: &mut Actor,
        request: TransactionRequest,
        expected: &[Note],
        before_execute: impl Future<Output = Result<()>>,
    ) -> Result<(TransactionResult, Option<Duration>)> {
        let path = self.journal.join(format!("{stage}.transaction"));
        let cached = match fs::read(&path) {
            Ok(bytes) => Some(decode_transaction(&bytes)?),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
            Err(err) => return Err(err.into()),
        };
        actor.client.sync_state().await?;
        let account = actor.id;
        let inputs: Vec<_> = request.input_note_ids().collect();
        let mut retry = None;
        let mut pending = false;
        if let Some(result) = cached {
            verify_result(stage, account, &inputs, expected, &result)?;
            let status = transaction_status(&actor.client, result.id()).await?;
            match status {
                Some(TransactionStatus::Committed { .. }) => {
                    actor.wait_for_commit(stage, result.id(), status).await?;
                    return Ok((result, None));
                }
                Some(TransactionStatus::Pending) => {
                    // The pinned node reserves the last two blocks before expiry
                    // (SERVER_MEMPOOL_EXPIRATION_SLACK). The original submission
                    // might still commit, but another proof cannot be admitted.
                    const EXPIRATION_SLACK: u32 = 2;
                    let tip = actor.client.get_sync_height().await?.as_u32();
                    let expiry = result.executed_transaction().expiration_block_num();
                    if expiry.as_u32() <= tip.saturating_add(EXPIRATION_SLACK) {
                        actor.wait_for_commit(stage, result.id(), status).await?;
                        return Ok((result, None));
                    }
                    pending = true;
                    retry = Some(result);
                }
                Some(TransactionStatus::Discarded(_)) | None => {
                    // A different or restored wallet store might not know about this payment.
                    // Never issue a replacement if the recorded transaction already landed.
                    let tip = actor.client.get_sync_height().await?;
                    let expiry = result.executed_transaction().expiration_block_num();
                    let records = self
                        .rpc
                        .sync_transactions(
                            result.tx_inputs().ref_block(),
                            tip.min(expiry),
                            vec![account],
                        )
                        .await?;
                    if let Some(record) = records
                        .iter()
                        .find(|r| r.transaction_header.id() == result.id())
                    {
                        bail!(
                            "{stage} {} was confirmed in block {}. Restore the wallet store that recorded it",
                            result.id(),
                            record.block_num
                        );
                    }
                    if status.is_none() && tip < expiry {
                        retry = Some(result);
                    } else {
                        if matches!(status, Some(TransactionStatus::Discarded(_))) {
                            self.release_discarded_inputs(actor, &result).await?;
                        }
                        // Both desks keep a request pending while its journal exists.
                        // Retire only a confirmed discard or an expired, unrecorded
                        // transaction after the chain check above. A fresh attempt
                        // can then fail validation without blocking the desk.
                        let retired = self.journal.join(format!("{}.discarded", result.id()));
                        fs::rename(&path, retired)?;
                    }
                }
            }
        }
        let result = match retry {
            Some(result) => result,
            None => {
                before_execute.await?;
                let result = actor.client.execute_transaction(actor.id, request).await?;
                verify_result(stage, account, &inputs, expected, &result)?;
                result
            }
        };
        println!("{stage}  proving {}", result.id());
        let started = Instant::now();
        let proof = actor.client.prove_transaction(&result).await?;
        let proving = started.elapsed();
        if !pending {
            // A wallet only scans new blocks. Record the exact pending payment before RPC
            // admission, so even an immediate inclusion is recognized after a restart.
            save(&path, &encode_transaction(&result))?;
            let tip = actor.client.get_sync_height().await?;
            actor.client.apply_transaction(&result, tip).await?;
        }
        let submission = actor.client.submit_proven_transaction(proof, &result).await;
        if let Err(error) = submission {
            if !pending {
                return Err(error.into());
            }
            // The first attempt may already be in the mempool. Only inclusion counts as success.
            eprintln!("{stage} resubmission: {error}. Waiting for the recorded transaction.");
        }
        actor.wait_for_commit(stage, result.id(), None).await?;
        Ok((result, Some(proving)))
    }
}
