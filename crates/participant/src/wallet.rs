//! LIFT wallet checks, approval keys, and confirmed claim receipts.

use std::{collections::BTreeSet, path::Path, sync::Arc, time::Duration};

use anyhow::{Context, Result, bail, ensure};
use drex_atomic_ccb::{cash::runs_transfer_policy, messages::Role};
use miden_client::{
    Client,
    builder::{ClientBuilder, DEFAULT_GRPC_TIMEOUT_MS},
    keystore::FilesystemKeyStore,
    note::NoteFile,
    rpc::{
        AccountStateAt, GrpcClient, NodeRpcClient,
        domain::account::{AccountFetch, GetAccountRequest},
    },
    store::{
        InputNoteRecord, InputNoteState, Store, TransactionFilter,
        input_note_states::CommittedNoteState,
    },
    transaction::{ForeignAccount, TransactionResult, TransactionStatus},
};
use miden_client_sqlite_store::SqliteStore;
use miden_protocol::{
    Word,
    account::{AccountId, PartialAccount, auth::AuthSecretKey},
    block::{BlockHeader, BlockNumber, account_tree::AccountIdKey},
    note::Note,
    transaction::TransactionId,
    utils::serde::{Deserializable, Serializable},
};
use miden_standards::account::auth::AuthSingleSig;
use tokio::time::{interval, timeout};

use crate::config::rpc_endpoint;
pub use crate::funding::{claim_notes, claim_request};

pub const BRL_FAUCET: &str = "lift.brl_faucet";
pub const CCB_ISSUER: &str = "lift.ccb_issuer";
pub(crate) const PARTICIPANT_ROLE: &str = "lift.participant_role";
pub(crate) const DATABASE: &str = "store.sqlite3";
pub(crate) const KEYSTORE: &str = "keystore";

pub(crate) type Rpc = GrpcClient;

pub struct ParticipantWallet {
    pub client: Client<FilesystemKeyStore>,
    pub store: Arc<SqliteStore>,
    pub rpc: Arc<GrpcClient>,
    pub account: AccountId,
    pub genesis: Word,
}

/// Open an initialized wallet. Only initialization may create its database and keystore.
pub(crate) async fn open_store(state: &Path) -> Result<Arc<SqliteStore>> {
    let database = state.join(DATABASE);
    ensure!(
        database.is_file(),
        "initialize the wallet in {} before opening it",
        state.display()
    );
    Ok(Arc::new(SqliteStore::new(database).await?))
}

pub(crate) fn wallet_builder(
    state: &Path,
    store: &Arc<SqliteStore>,
    rpc: &Arc<Rpc>,
) -> Result<ClientBuilder<FilesystemKeyStore>> {
    Ok(ClientBuilder::new()
        .rpc(rpc.clone())
        .store(store.clone())
        .filesystem_keystore(state.join(KEYSTORE))?)
}

pub async fn open_wallet(state: &Path, is_issuer: bool) -> Result<ParticipantWallet> {
    let store = open_store(state).await?;
    ensure!(state.join(KEYSTORE).is_dir(), "wallet key store is missing");
    let (genesis, account) = wallet_identity(store.as_ref()).await?;
    let rpc = rpc_client()?;
    let mut builder = wallet_builder(state, &store, &rpc)?;
    if is_issuer {
        // A relayed proof can still land until its on-chain expiration.
        builder = builder.tx_discard_delta(None);
    }
    let mut client = builder.build().await?;
    client.sync_state().await?;
    Ok(ParticipantWallet {
        client,
        store,
        rpc,
        account,
        genesis,
    })
}

/// Read the funded account and chain from the provisioned SDK store.
pub(crate) async fn wallet_identity(store: &dyn Store) -> Result<(Word, AccountId)> {
    let accounts = store.get_account_headers().await?;
    let [(header, _)] = accounts.as_slice() else {
        bail!("expected one account in the participant's wallet");
    };
    let account = header.id();
    ensure!(account.is_private(), "expected a private wallet");
    let (genesis, _) = store
        .get_block_header_by_num(BlockNumber::GENESIS)
        .await?
        .context("wallet store has no genesis block")?;
    Ok((genesis.commitment(), account))
}

pub(crate) fn rpc_client() -> Result<Arc<Rpc>> {
    Ok(Arc::new(GrpcClient::new(
        &rpc_endpoint()?,
        DEFAULT_GRPC_TIMEOUT_MS,
    )))
}

pub(crate) async fn check_role(store: &dyn Store, role: Role) -> Result<()> {
    let saved = store
        .get_setting(PARTICIPANT_ROLE.into())
        .await?
        .map(|bytes| String::read_from_bytes(&bytes))
        .transpose()?;
    ensure!(
        saved.is_none_or(|saved| saved == role.name()),
        "wallet was initialized for a different role"
    );
    Ok(())
}

/// The SDK stores user settings as bytes. LIFT settings use canonical Miden serialization.
pub async fn read_setting<T: Deserializable>(
    client: &Client<FilesystemKeyStore>,
    key: &str,
) -> Result<Option<T>> {
    let Some(bytes) = client.get_setting(key.into()).await? else {
        return Ok(None);
    };
    Ok(Some(T::read_from_bytes(&bytes).with_context(|| {
        format!("decoding wallet setting {key}")
    })?))
}

pub(crate) async fn write_setting<T: Serializable>(
    client: &Client<FilesystemKeyStore>,
    key: &str,
    value: &T,
) -> Result<()> {
    Ok(client.set_setting(key.into(), value.to_bytes()).await?)
}

/// Moving a token whose faucet has a transfer policy runs that policy against the faucet's
/// public state. Name those faucets up front so the transaction loads them at its reference
/// block. The BRL faucet is one: its policy encrypts each private BRL note to the issuer.
pub fn policy_faucets<'a>(
    notes: impl IntoIterator<Item = &'a Note>,
    executor: AccountId,
) -> Result<Vec<ForeignAccount>> {
    let faucets: BTreeSet<_> = notes
        .into_iter()
        .flat_map(|note| note.assets().iter())
        .map(|asset| asset.faucet_id())
        .filter(|faucet| *faucet != executor && faucet.is_public() && runs_transfer_policy(*faucet))
        .collect();
    faucets
        .into_iter()
        .map(|faucet| Ok(ForeignAccount::public(faucet, AccountFetch::new())?))
        .collect()
}

/// Journal an executed transaction in the SDK's protobuf encoding.
pub fn encode_transaction(result: &TransactionResult) -> Vec<u8> {
    miden_client_proto::encode(result)
}

pub fn decode_transaction(bytes: &[u8]) -> Result<TransactionResult> {
    Ok(miden_client_proto::decode(bytes)?)
}

/// Read the key matching the account's single-signature component for LIFT approvals.
pub async fn approval_key(
    client: &Client<FilesystemKeyStore>,
    id: AccountId,
) -> Result<AuthSecretKey> {
    let signer = client
        .account_reader(id)
        .get_storage_item(AuthSingleSig::public_key_slot().clone())
        .await?
        .into();
    client
        .authenticator()
        .context("wallet key store is missing")?
        .get_key_sync(signer)?
        .context("wallet signing key is missing")
}

/// Authenticate a private account snapshot against the account tree at a pinned block.
pub async fn verify_snapshot(
    rpc: &dyn NodeRpcClient,
    header: &BlockHeader,
    account: &PartialAccount,
    role: &str,
) -> Result<()> {
    let id = account.id();
    let (height, proof) = rpc
        .get_account(GetAccountRequest::new(id).at(AccountStateAt::Block(header.block_num())))
        .await?;
    let commitment = account.to_commitment();
    ensure!(
        height == header.block_num()
            && proof.account_id() == id
            && proof.account_commitment() == commitment,
        "{role} account witness does not match the confirmed state"
    );
    proof
        .into_parts()
        .0
        .into_proof()
        .verify_presence(
            &AccountIdKey::from(id).as_word(),
            &commitment,
            &header.account_root(),
        )
        .with_context(|| format!("{role} account proof does not match the confirmed block"))?;
    Ok(())
}

pub(crate) async fn published_note(rpc: &dyn NodeRpcClient, note: &Note) -> Result<NoteFile> {
    let published = rpc.get_note_by_id(note.id()).await?;
    // The private RPC response carries its metadata separately from its ID.
    ensure!(
        published.metadata() == note.metadata(),
        "published note differs from the claim details"
    );
    Ok(NoteFile::Committed {
        note: note.clone(),
        proof: published.inclusion_proof().clone(),
    })
}

pub async fn wait_for_transaction(
    wallet: &mut Client<FilesystemKeyStore>,
    id: TransactionId,
) -> Result<BlockNumber> {
    timeout(Duration::from_secs(240), async {
        let mut poll = interval(Duration::from_secs(2));
        loop {
            poll.tick().await;
            wallet.sync_state().await?;
            match transaction_status(wallet, id).await? {
                Some(TransactionStatus::Committed { block_number, .. }) => return Ok(block_number),
                Some(TransactionStatus::Discarded(reason)) => {
                    bail!("transaction discarded: {reason:?}")
                }
                Some(TransactionStatus::Pending) | None => {}
            }
        }
    })
    .await
    .context("waiting for transaction confirmation")?
}

pub async fn transaction_status(
    wallet: &Client<FilesystemKeyStore>,
    id: TransactionId,
) -> Result<Option<TransactionStatus>> {
    Ok(wallet
        .get_transactions(TransactionFilter::Ids(vec![id]))
        .await?
        .into_iter()
        .next()
        .map(|tx| tx.status))
}

/// Restore the authenticated input of a transaction already discarded by the wallet.
pub async fn release_discarded_input(
    store: &dyn Store,
    rpc: &dyn NodeRpcClient,
    record: &InputNoteRecord,
    transaction: TransactionId,
) -> Result<()> {
    let InputNoteState::ProcessingAuthenticated(state) = record.state() else {
        return Ok(());
    };
    if state.submission_data.consumer_transaction != transaction {
        return Ok(());
    }
    // SDK v0.18 rolls back the discarded account patch but retains the note reservation.
    let nullifier = record
        .nullifier()
        .context("authenticated note has no nullifier")?;
    let heights = rpc
        .get_nullifier_commit_heights(
            BTreeSet::from([nullifier]),
            state.inclusion_proof.location().block_num(),
        )
        .await?;
    ensure!(
        heights.get(&nullifier) == Some(&None),
        "the discarded transaction's input is already spent"
    );
    let committed = CommittedNoteState {
        metadata: state.metadata,
        inclusion_proof: state.inclusion_proof.clone(),
        block_note_root: state.block_note_root,
    };
    let restored = InputNoteRecord::new(
        record.details().clone(),
        record.attachments().clone(),
        record.created_at(),
        committed.into(),
    );
    store.upsert_input_notes(&[restored]).await?;
    Ok(())
}
