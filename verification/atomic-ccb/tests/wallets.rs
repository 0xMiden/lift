//! The wallets' own transaction requests, executed by SDK clients against an in-process node.
//! Each client holds one account and learns everything else from the node, as in a deployment.
#[allow(dead_code)]
mod support;

use std::{path::Path, sync::Arc};

use anyhow::{Context, Result};
use drex_atomic_ccb::cash::{
    attach_issuer_to_mint, check_cash_note, check_issuer_key, same_details,
};
use drex_atomic_ccb::loan::{open_reserve, private_brl_note};
use drex_ccb_runner::ledger::sealed;
use drex_ccb_runner::reserve::ReserveVerifier;
use drex_ccb_runner::setup::seed_request;
use drex_fidc::reserve_request;
use drex_participant::tracking::{Tracking, report};
use drex_participant::wallet::{claim_request, decode_transaction, encode_transaction};
use drex_scd::confirmation::settled;
use drex_scd::settlement_request;
use miden_client::{
    Client,
    builder::ClientBuilder,
    keystore::FilesystemKeyStore,
    note::NoteFile,
    rpc::{NodeRpcClient, encryption::TransactionEncryptionKey},
    store::Store,
    testing::mock::MockRpcApi,
    transaction::{TransactionRequest, TransactionResult},
};
use miden_client_sqlite_store::SqliteStore;
use miden_protocol::{
    account::{Account, AccountId, auth::AuthSecretKey},
    block::BlockNumber,
    crypto::dsa::eddsa_25519_sha512::KeyExchangeKey,
    note::{Note, NoteType},
    transaction::InputNote,
};
use miden_standards::account::faucets::FungibleFaucet;
use miden_standards::note::P2idNote;
use serde_json::json;
use support::{FUND_BALANCE, Market, PRINCIPAL, brl, brl_faucet, brl_signer, issuer_key};

struct Wallet {
    client: Client<FilesystemKeyStore>,
    id: AccountId,
}

impl Wallet {
    /// A wallet store holding the chain's genesis and one deployed account.
    async fn open(
        rpc: &Arc<MockRpcApi>,
        dir: &Path,
        account: &Account,
        key: &AuthSecretKey,
    ) -> Result<Self> {
        let dir = dir.join(account.id().to_hex());
        std::fs::create_dir_all(&dir)?;
        let store = SqliteStore::new(dir.join("store.sqlite3")).await?;
        let (genesis, _) = rpc
            .get_block_header_by_number(Some(BlockNumber::GENESIS), false)
            .await?;
        store
            .insert_genesis(&genesis, Some(&rpc.protocol_config()))
            .await?;
        // The in-process node attests no validator key. Sealing the inputs still runs.
        store
            .set_transaction_encryption_key(&TransactionEncryptionKey::new_unattested(
                b"mock-key-id".to_vec(),
                KeyExchangeKey::with_rng(&mut rand::rng()).public_key(),
                genesis.commitment(),
            ))
            .await?;
        let keys = Arc::new(FilesystemKeyStore::new(dir.join("keys"))?);
        keys.store_key(key)?;
        let mut client = ClientBuilder::new()
            .rpc(rpc.clone())
            .store(Arc::new(store))
            .authenticator(keys)
            .tx_discard_delta(None)
            .build()
            .await?;
        client.add_account(account, false).await?;
        client.sync_state().await?;
        Ok(Self {
            client,
            id: account.id(),
        })
    }

    /// Execute, journal, prove and submit the way the backends do, then include the block.
    /// Proving the journaled copy shows that a retry after a restart reproduces the sealed notes.
    async fn submit(
        &mut self,
        rpc: &MockRpcApi,
        request: TransactionRequest,
    ) -> Result<TransactionResult> {
        self.client.sync_state().await?;
        let executed = self
            .client
            .execute_transaction(self.id, request)
            .await
            .with_context(|| format!("executing as {}", self.id))?;
        let result = decode_transaction(&encode_transaction(&executed))?;
        assert_eq!(result.id(), executed.id());
        assert_eq!(
            result.transaction_arguments().ies_seal_seed(),
            executed.transaction_arguments().ies_seal_seed()
        );
        let proof = self.client.prove_transaction(&result).await?;
        for (proven, created) in proof
            .output_notes()
            .iter()
            .zip(result.created_notes().iter())
        {
            assert_eq!(proven.id(), created.id());
        }
        let tip = self.client.get_sync_height().await?;
        self.client.apply_transaction(&result, tip).await?;
        self.client
            .submit_proven_transaction(proof, &result)
            .await?;
        rpc.prove_block();
        self.client.sync_state().await?;
        Ok(result)
    }

    /// Import a private note the way a recipient does: its opening arrives off-chain and the
    /// node supplies the inclusion proof for its ID.
    async fn import(&mut self, rpc: &MockRpcApi, note: &Note) -> Result<InputNote> {
        let published = rpc.get_note_by_id(note.id()).await?;
        assert_eq!(published.metadata(), note.metadata());
        let proof = published.inclusion_proof().clone();
        self.client.sync_state().await?;
        self.client
            .import_notes(&[NoteFile::Committed {
                note: note.clone(),
                proof: proof.clone(),
            }])
            .await?;
        Ok(InputNote::Authenticated {
            note: note.clone(),
            proof,
        })
    }

    async fn balance(&self) -> Result<u64> {
        Ok(self
            .client
            .get_account_vault(self.id)
            .await?
            .get_balance(brl(1).id())?
            .as_u64())
    }
}

#[tokio::test]
async fn wallet_requests_mint_fund_settle_and_claim_through_sdk_clients() -> Result<()> {
    let m = Market::new().await?;
    let rpc = Arc::new(MockRpcApi::new(m.chain.clone()));
    let dir = tempfile::tempdir()?;
    let mut fund = Wallet::open(&rpc, dir.path(), &m.fund.account, &m.fund.key).await?;
    let mut debtor = Wallet::open(&rpc, dir.path(), &m.debtor.account, &m.debtor.key).await?;
    let mut issuer = Wallet::open(&rpc, dir.path(), &m.faucet_account, m.faucet_key()).await?;
    let faucet = rpc
        .get_account_details(brl_faucet())
        .await?
        .context("the BRL faucet is public")?;
    // The issuer's key file is checked against the key the public faucet encrypts to.
    check_issuer_key(&faucet, &issuer_key())?;
    let mut brl_issuer = Wallet::open(&rpc, dir.path(), &faucet, brl_signer()).await?;
    assert_eq!(fund.balance().await?, FUND_BALANCE);

    // Provisioning's mint, to a second holder.
    const EXTRA: u64 = 250_000_000;
    let minted: Note = P2idNote::builder()
        .sender(brl_faucet())
        .target(debtor.id)
        .asset(brl(EXTRA))
        .note_type(NoteType::Private)
        .serial_number(rand::random())
        .build()?
        .into();
    let minted = attach_issuer_to_mint(&minted, &faucet)?;
    let request = seed_request(vec![], vec![], std::slice::from_ref(&minted), brl_faucet())?;
    let mint = brl_issuer.submit(&rpc, request).await?;
    let minted = sealed(&mint, &minted)?;
    check_cash_note(&minted, brl_faucet())?;
    debtor.import(&rpc, &minted).await?;
    debtor
        .submit(&rpc, claim_request(&[&minted], debtor.id)?)
        .await?;
    assert_eq!(debtor.balance().await?, EXTRA);

    // The FIDC funds its reserve. Its ID exists only once the transaction has sealed it.
    let loan = m.offer(fund.id)?;
    let terms = loan.terms;
    let deposit = private_brl_note(fund.id, loan.reserve.digest(), terms.principal)?;
    let prepared = open_reserve(deposit.clone(), &loan.reserve)?;
    let account = fund.client.get_account(fund.id).await?.context("fund")?;
    let funding = fund
        .submit(&rpc, reserve_request(&account, &deposit, &prepared)?)
        .await?;
    let reserve = sealed(&funding, &prepared)?;
    assert_ne!(reserve.id(), prepared.id());
    let reference = funding.block_num().as_u32();
    assert_eq!(
        funding
            .executed_transaction()
            .expiration_block_num()
            .as_u32(),
        reference + 20
    );
    assert_eq!(fund.balance().await?, FUND_BALANCE - PRINCIPAL);

    // The SCD verifies the handoff with its own RPC and finds no settlement yet.
    let checked = ReserveVerifier {
        genesis: loan.offer.genesis,
        contracts: &m.contracts,
        fund: fund.id,
        terms,
    }
    .verify(rpc.as_ref(), &reserve)
    .await?
    .as_u32();
    let agreed = terms.payment_receipt(debtor.id, &loan.payout)?;
    let ccb = terms.bond_receipt(&loan.fund_opening)?;
    assert!(
        settled(rpc.as_ref(), &reserve, checked, &agreed, &ccb)
            .await?
            .is_none()
    );

    // The CCB faucet settles. It learns the payment's ID from its executed transaction.
    let input = issuer.import(&rpc, &reserve).await?;
    let [debtor_approval, scd_approval] = loan.approvals(&m.scd, &reserve);
    // The borrower's acceptance carries its current account, which changed with the claim.
    let borrower = debtor
        .client
        .get_account(debtor.id)
        .await?
        .context("debtor")?;
    let request = settlement_request(
        input,
        &agreed,
        &ccb,
        (&borrower).into(),
        (&m.scd.account).into(),
        (debtor_approval, scd_approval),
    )?;
    let settlement = issuer.submit(&rpc, request).await?;
    let payment = sealed(&settlement, &agreed)?;
    check_cash_note(&payment, brl_faucet())?;
    assert!(sealed(&settlement, &ccb)? == ccb && !ccb.has_attachments());
    assert!(
        settlement
            .executed_transaction()
            .expiration_block_num()
            .as_u32()
            <= terms.refund_height
    );

    // After a restart the SCD recovers the same sealed payment from the chain alone, by the
    // reserve's nullifier, and delivers it to the borrower.
    let (id, height, recovered) = settled(rpc.as_ref(), &reserve, checked, &agreed, &ccb)
        .await?
        .context("the settlement is confirmed")?;
    assert_eq!(id, settlement.id());
    assert_eq!(height, rpc.get_chain_tip_block_num());
    assert_eq!(recovered, payment);
    assert!(same_details(&agreed, recovered.header()));

    // Each recipient claims with only its own note.
    debtor.import(&rpc, &payment).await?;
    let claim = debtor
        .submit(&rpc, claim_request(&[&payment], debtor.id)?)
        .await?;
    assert_eq!(debtor.balance().await?, EXTRA + PRINCIPAL);
    fund.import(&rpc, &ccb).await?;
    fund.submit(&rpc, claim_request(&[&ccb], fund.id)?).await?;
    assert_eq!(
        fund.client
            .get_account_vault(fund.id)
            .await?
            .get(m.bond.id()),
        Some(m.bond.into())
    );

    // The issuer's service holds only the key file and the node's address. It follows every
    // block the node serves and arrives at the wallets' balances.
    let key_file = dir.path().join("issuer.key");
    std::fs::write(&key_file, &issuer_key().to_bytes()[..])?;
    let state = dir.path().join("issuer");
    std::fs::create_dir(&state)?;
    let mut tracking = Tracking::open(brl_faucet(), &key_file, Some(&state), 0)?;
    tracking.sync(rpc.as_ref()).await?;
    let tracker = tracking.tracker();
    assert_eq!(
        tracker.next_block(),
        rpc.get_chain_tip_block_num().as_u32() + 1
    );
    assert_eq!(tracker.net_flow(fund.id), i128::from(fund.balance().await?));
    assert_eq!(
        tracker.net_flow(debtor.id),
        i128::from(debtor.balance().await?)
    );
    assert_eq!(tracker.net_flow(issuer.id), 0);
    assert_eq!(tracker.open_notes().count(), 0);
    assert!(tracker.unread().is_empty());
    let faucet = rpc
        .get_account_details(brl_faucet())
        .await?
        .context("the BRL faucet is public")?;
    let supply = FungibleFaucet::try_from(faucet.storage())?
        .token_supply()
        .as_u64();
    assert_eq!(supply, FUND_BALANCE + EXTRA);
    assert_eq!(tracker.circulating(), i128::from(supply));

    // The API's view: balances per account, largest first, and each note with its sender and
    // spender, newest first.
    let view = report(tracker, supply, 0);
    assert_eq!(view["supplyMatches"], true);
    assert_eq!(view["circulating"], supply.to_string());
    assert_eq!(view["openAmount"], "0");
    assert_eq!(
        view["balances"],
        json!([
            {"account":debtor.id.to_hex(), "balance":(EXTRA + PRINCIPAL).to_string()},
            {"account":fund.id.to_hex(), "balance":(FUND_BALANCE - PRINCIPAL).to_string()},
            {"account":issuer.id.to_hex(), "balance":"0"},
        ])
    );
    let notes: Vec<_> = view["notes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|note| {
            (
                note["id"].as_str().unwrap().to_owned(),
                note["sender"].as_str().unwrap().to_owned(),
                note["amount"].as_str().unwrap().to_owned(),
                note["spentBy"].as_str().unwrap().to_owned(),
                note["minted"].as_bool().unwrap(),
            )
        })
        .collect();
    let row = |note: &Note, spender: AccountId, amount: u64| {
        let sender = note.metadata().sender();
        (
            note.id().to_string(),
            sender.to_hex(),
            amount.to_string(),
            spender.to_hex(),
            sender == brl_faucet(),
        )
    };
    assert_eq!(
        notes,
        [
            row(&payment, debtor.id, PRINCIPAL),
            row(&reserve, issuer.id, PRINCIPAL),
            row(&minted, debtor.id, EXTRA),
            row(&m.mint, fund.id, FUND_BALANCE),
        ]
    );
    assert_eq!(view["notes"][0]["transaction"], claim.id().to_string());
    // A different supply would mean BRL the issuer cannot account for.
    assert_eq!(report(tracker, supply + 1, 0)["supplyMatches"], false);
    assert_eq!(report(tracker, supply + 1, 1)["supplyMatches"], true);

    // A restart resumes from the saved cursor and log instead of reading the chain again.
    let resumed = Tracking::open(brl_faucet(), &key_file, Some(&state), 0)?;
    assert_eq!(resumed.tracker(), tracker);
    // The saved state cannot be replayed under another faucet.
    assert!(Tracking::open(fund.id, &key_file, Some(&state), 0).is_err());
    Ok(())
}
