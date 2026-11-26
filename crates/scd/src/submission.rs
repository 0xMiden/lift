//! The protobuf handoff between the SCD and the settlement relayer.

use std::time::Duration;

use anyhow::{Context, Result, ensure};
use miden_client::{
    Client,
    keystore::FilesystemKeyStore,
    rpc::{NodeRpcClient, encryption::seal_transaction_inputs},
    transaction::TransactionResult,
};
use miden_protocol::{Word, block::BlockNumber, transaction::ProvenTransaction};
use prost::Message;
use tonic::{
    Request,
    metadata::MetadataValue,
    transport::{ClientTlsConfig, Endpoint},
};

#[allow(dead_code, clippy::all)]
mod wire {
    include!(concat!(env!("OUT_DIR"), "/settlement_rpc.rs"));
}

use wire::{
    miden::node::v1::{
        StatusRequest, SubmitProvenTxRequest, node_service_client::NodeServiceClient,
    },
    submission::{ProvenTransactionSubmission, SealedTransactionInputs},
};

const API_ACCEPT: &str = "application/vnd.miden; version=0.18.0";
pub const MAX_SUBMISSION_SIZE: usize = 16 * 1024 * 1024;

/// Verify the validator's encryption key and prepare a submission for the relayer.
pub async fn seal_submission(
    client: &Client<FilesystemKeyStore>,
    rpc: &dyn NodeRpcClient,
    genesis: Word,
    proof: &ProvenTransaction,
    result: &TransactionResult,
) -> Result<Vec<u8>> {
    let attested = rpc.get_transaction_encryption_key().await?;
    let key = attested.verify(genesis, &client.get_validator_config().await?)?;
    let sealed = seal_transaction_inputs(&mut rand::rng(), &key, proof.id(), result.tx_inputs())?;
    Ok(ProvenTransactionSubmission {
        transaction: Some(proof.into()),
        sealed_transaction_inputs: Some(SealedTransactionInputs {
            key_id: sealed.key_id().to_vec(),
            ciphertext: sealed.ciphertext().to_vec(),
        }),
    }
    .encode_to_vec())
}

/// Forward the proof and sealed inputs to the standard RPC.
pub async fn relay_submission(url: String, bytes: &[u8]) -> Result<BlockNumber> {
    let submission = ProvenTransactionSubmission::decode(bytes)?;
    ensure!(
        submission.transaction.is_some()
            && submission
                .sealed_transaction_inputs
                .as_ref()
                .is_some_and(|inputs| !inputs.key_id.is_empty() && !inputs.ciphertext.is_empty()),
        "expected a proof and validator-encrypted transaction inputs"
    );
    let timeout = Duration::from_secs(90);
    let mut endpoint = Endpoint::from_shared(url)?
        .connect_timeout(timeout)
        .timeout(timeout);
    if endpoint.uri().scheme_str() == Some("https") {
        endpoint = endpoint.tls_config(ClientTlsConfig::new().with_native_roots())?;
    }
    let mut client = NodeServiceClient::new(endpoint.connect().await?);
    let mut status = Request::new(StatusRequest {});
    status
        .metadata_mut()
        .insert("accept", MetadataValue::from_static(API_ACCEPT));
    let genesis: Word = client
        .status(status)
        .await?
        .into_inner()
        .genesis_commitment
        .context("node status omitted the genesis commitment")?
        .try_into()?;
    let mut request = Request::new(SubmitProvenTxRequest {
        submission: Some(submission),
    });
    request.metadata_mut().insert(
        "accept",
        format!("{API_ACCEPT}; genesis={genesis}").parse()?,
    );
    Ok(client
        .submit_proven_tx(request)
        .await?
        .into_inner()
        .block_num
        .into())
}
