//! The credit flow as the runner drives it on a real network, on the protocol's in-process
//! chain.
//!
//! The protocol tests the flow itself. These tests cover what this crate adds or changes:
//! - the composed send policy as this crate builds it for a network faucet: a
//!   blocked sender is rejected, a confiscated amount cannot be spent, and the attachment of a
//!   private note decrypts with the issuer's key;
//! - the stablecoin faucet as a network account that the issuer drives with notes sent from its
//!   wallet, executed without an encryption seed as the network does;
//! - the bond flow with a stablecoin that has the policy, where the loan and repayment notes
//!   get an attachment when they are sealed;
//! - the fund's side of that flow from what it is told alone: it pays the principal to a
//!   RECIPIENT and never holds the borrower's account;
//! - what the protocol's test leaves out after the issuance: a sale or a repayment that cannot
//!   complete both legs changes nothing, and a spent note is not filled twice.
//! - the issuer's controls on a private account, of which the chain holds only a commitment.

use anyhow::{Context, Result};
use drex_credit::bond::{self, BondState, Control};
use drex_credit::faucets::{
    bond_status, create_nft_faucet, create_scd_faucet, create_stablecoin_faucet, is_burned,
    restricted_amounts, token_supply,
};
use drex_credit::issuance::{Proposal, burn_note};
use drex_credit::issuer::{
    blocklist_note, confiscate_note, decrypt_block, mint_note, supply_restriction_note,
};
use drex_credit::payment;
use drex_credit::sale::BondSale;
use drex_credit::terms::{BondTerms, CreditTerms, same_contents, same_details, sealed};
use miden_protocol::account::auth::{AuthScheme, AuthSecretKey};
use miden_protocol::account::{Account, AccountBuilder, AccountId, AccountType, StorageMapKey};
use miden_protocol::asset::{Asset, AssetAmount, AssetId, FungibleAsset, NonFungibleAsset};
use miden_protocol::block::BlockNumber;
use miden_protocol::crypto::ecdh::ecgfp5::SecretKey;
use miden_protocol::errors::ProposedBlockError;
use miden_protocol::errors::tx_kernel::{
    ERR_VAULT_FUNGIBLE_ASSET_AMOUNT_LESS_THAN_AMOUNT_TO_WITHDRAW,
    ERR_VAULT_NON_FUNGIBLE_ASSET_TO_REMOVE_NOT_FOUND,
};
use miden_protocol::note::{Note, NoteAssets, NoteStorage, NoteType, PartialNote};
use miden_protocol::testing::account_id::ACCOUNT_ID_FEE_FAUCET;
use miden_protocol::transaction::{ExecutedTransaction, RawOutputNote};
use miden_protocol::utils::serde::{Deserializable, Serializable};
use miden_protocol::{Felt, Word};
use miden_standards::account::auth::Approver;
use miden_standards::account::faucets::NonFungibleFaucet;
use miden_standards::account::policies::{
    TokenRestriction, TokenRestrictionManager, TokenRestrictionStorage,
};
use miden_standards::account::wallets::BasicWallet;
use miden_standards::errors::standards::{
    ERR_ACCOUNT_IS_BLOCKED, ERR_SUPPLY_RESTRICTION_TRANSFER_EXCEEDS_UNRESTRICTED_BALANCE,
    ERR_TOKEN_RESTRICTION_POLICY_SENT_TOKEN_IS_RESTRICTED,
};
use miden_standards::note::config::{BlocklistConfig, SupplyRestrictionConfig};
use miden_standards::note::{
    EncryptedAssetsAttachment, EncryptedAssetsIssuerKey, NetworkNoteExt, P2idNote, P2idNoteStorage,
    TxFeeNote,
};
use miden_standards::tx_script::SendNotesTransactionScript;
use miden_testing::{
    AccountState, Auth, MockChain, MockChainBuilder, MockTransactionInput,
    assert_transaction_executor_error,
};
use miden_tx::TransactionExecutorError;
use miden_tx::auth::BasicAuthenticator;
use rand::RngExt;

const VERIFICATION_BASE_FEE: u32 = 500;
const INITIAL_FEE_BALANCE: u64 = 1_000_000;

/// The runner recognizes a rejection by its message, without the protocol's testing feature.
#[test]
fn rejection_messages_are_the_protocol_ones() {
    assert_eq!(
        drex_credit::faucets::ERR_ACCOUNT_IS_BLOCKED,
        ERR_ACCOUNT_IS_BLOCKED.message()
    );
    assert_eq!(
        drex_credit::faucets::ERR_TRANSFER_EXCEEDS_UNRESTRICTED_BALANCE,
        ERR_SUPPLY_RESTRICTION_TRANSFER_EXCEEDS_UNRESTRICTED_BALANCE.message()
    );
    assert_eq!(
        drex_credit::faucets::ERR_SEND_RESTRICTED_CCB,
        ERR_TOKEN_RESTRICTION_POLICY_SENT_TOKEN_IS_RESTRICTED.message()
    );
}

fn fee_faucet() -> AccountId {
    AccountId::try_from(ACCOUNT_ID_FEE_FAUCET).unwrap()
}

fn fee_asset() -> Asset {
    FungibleAsset::new(fee_faucet(), INITIAL_FEE_BALANCE)
        .unwrap()
        .into()
}

fn scd_faucet() -> Result<(Account, AuthSecretKey, SecretKey)> {
    let signing = AuthSecretKey::new_falcon512_eidos();
    let tracking = SecretKey::with_rng(&mut rand::rng());
    let mut faucet = create_scd_faucet(
        rand::random(),
        Approver::from(&signing.public_key()),
        EncryptedAssetsIssuerKey::new(tracking.public_key()),
    )?;
    faucet.set_nonce(1u32.into())?;
    faucet.vault_mut().add_asset(fee_asset())?;
    Ok((faucet, signing, tracking))
}

fn add_scd(builder: &mut MockChainBuilder) -> Result<(AccountId, AuthSecretKey, SecretKey)> {
    let (faucet, signing, tracking) = scd_faucet()?;
    let scd = faucet.id();
    builder.add_account(faucet)?;
    Ok((scd, signing, tracking))
}

fn add_wallet_with_cash(
    builder: &mut MockChainBuilder,
    cash: &Stablecoin,
    amount: u64,
) -> Result<AccountId> {
    Ok(builder
        .add_existing_wallet_with_assets(
            Auth::BasicAuth {
                auth_scheme: AuthScheme::Falcon512Eidos,
            },
            [fee_asset(), cash.asset(amount)?.into()],
        )?
        .id())
}

fn add_wallet(builder: &mut MockChainBuilder) -> Result<Account> {
    builder.add_existing_wallet_with_assets(
        Auth::BasicAuth {
            auth_scheme: AuthScheme::Falcon512Eidos,
        },
        [fee_asset()],
    )
}

fn commit(chain: &mut MockChain, tx: &ExecutedTransaction) -> Result<()> {
    chain.add_pending_executed_transaction(tx)?;
    chain.prove_next_block()?;
    Ok(())
}

fn non_fee_outputs(tx: &ExecutedTransaction) -> Vec<&RawOutputNote> {
    tx.output_notes()
        .iter()
        .filter(|note| note.metadata().tag() != TxFeeNote::TAG)
        .collect()
}

/// A network account's transaction, as the network transaction builder executes it: without
/// an encryption seed and without a signature.
async fn network_consume(
    chain: &mut MockChain,
    account: impl Into<miden_testing::MockTransactionInput>,
    note: &Note,
) -> Result<ExecutedTransaction> {
    let tx = chain
        .build_transaction(account)
        .authenticated_input_note(note.id())
        .ies_seal_seed(None)
        .build()?
        .execute()
        .await?;
    commit(chain, &tx)?;
    Ok(tx)
}

/// A wallet's transaction that creates `notes`. `foreign` are the accounts the transaction
/// reads: the target of a network note, which prices it, and the stablecoin faucet, whose
/// policy runs when a note holding the stablecoin is sealed.
async fn send(
    chain: &MockChain,
    sender: AccountId,
    notes: &[Note],
    foreign: &[AccountId],
) -> Result<Result<ExecutedTransaction, TransactionExecutorError>> {
    let account = chain.committed_account(sender)?;
    let partial: Vec<_> = notes.iter().cloned().map(PartialNote::from).collect();
    let script = SendNotesTransactionScript::new(&account.code_interface(), &partial)?;
    let foreign = foreign
        .iter()
        .map(|id| chain.get_foreign_account_inputs(*id))
        .collect::<Result<Vec<_>>>()?;
    Ok(chain
        .build_transaction(sender)
        .send_notes_script(&script)
        .expected_output_notes(notes.iter().cloned().map(RawOutputNote::Full).collect())
        .foreign_accounts(foreign)
        .native_fee_auth_args()
        .build()?
        .execute()
        .await)
}

/// A wallet's transaction that consumes `note`, whose details the wallet holds.
async fn consume(
    chain: &mut MockChain,
    account: AccountId,
    note: &Note,
    expected: Vec<Note>,
    foreign: &[AccountId],
) -> Result<ExecutedTransaction> {
    let tx = try_consume(chain, account, note, expected, foreign).await??;
    commit(chain, &tx)?;
    Ok(tx)
}

/// A wallet's attempt to consume the blinded payment `note`, with `opening` in the advice.
async fn open_payment(
    chain: &MockChain,
    account: AccountId,
    note: &Note,
    opening: Option<(Word, Vec<Felt>)>,
    foreign: &[AccountId],
) -> Result<Result<ExecutedTransaction, TransactionExecutorError>> {
    let foreign = foreign
        .iter()
        .map(|id| chain.get_foreign_account_inputs(*id))
        .collect::<Result<Vec<_>>>()?;
    let mut builder = chain
        .build_transaction(account)
        .authenticated_input_note(note.clone())
        .foreign_accounts(foreign)
        .native_fee_auth_args();
    if let Some((key, value)) = opening {
        builder = builder.add_advice_map_entry(key, value);
    }
    Ok(builder.build()?.execute().await)
}

/// The derived `note` as `tx` sealed it.
fn sealed_by(note: &Note, tx: &ExecutedTransaction) -> Result<Note> {
    let output = tx
        .output_notes()
        .iter()
        .find(|output| same_details(note, output.header()))
        .context("the transaction did not create the derived note")?;
    let sealed = sealed(note, output.attachments());
    assert_eq!(sealed.id(), output.id());
    Ok(sealed)
}

struct Stablecoin {
    faucet_id: AccountId,
    issuer_id: AccountId,
    secret_key: SecretKey,
}

impl Stablecoin {
    fn asset(&self, amount: u64) -> Result<FungibleAsset> {
        Ok(FungibleAsset::new(self.faucet_id, amount)?)
    }

    fn asset_id(&self) -> AssetId {
        AssetId::new_fungible(self.faucet_id)
    }

    /// The issuer sends a note to the faucet from its wallet and the network executes it.
    async fn issuer_note(&self, chain: &mut MockChain, note: &Note) -> Result<ExecutedTransaction> {
        assert!(note.is_network_note());
        let tx = send(
            chain,
            self.issuer_id,
            std::slice::from_ref(note),
            &[self.faucet_id],
        )
        .await??;
        // the issuer's own note is public, so sealing it needs no attachment
        commit(chain, &tx)?;
        network_consume(chain, self.faucet_id, note).await
    }

    /// The issuer mints `amount` to `target`, which claims the public P2ID note.
    async fn mint(&self, chain: &mut MockChain, target: AccountId, amount: u64) -> Result<()> {
        let (mint, p2id) = mint_note(
            self.issuer_id,
            self.faucet_id,
            target,
            AssetAmount::new(amount)?,
            rand::rng().random(),
            rand::rng().random(),
        )?;
        let tx = self.issuer_note(chain, &mint).await?;
        let [RawOutputNote::Full(minted)] = non_fee_outputs(&tx)[..] else {
            anyhow::bail!("the faucet must create exactly the full P2ID note");
        };
        assert_eq!(minted, &p2id);
        consume(chain, target, &p2id, vec![], &[self.faucet_id]).await?;
        Ok(())
    }
}

/// Deploys a network account by consuming its public funding note.
async fn deploy(chain: &mut MockChain, account: Account, funding: &Note) -> Result<()> {
    network_consume(chain, account, funding).await?;
    Ok(())
}

/// Adds the issuer's wallet and the stablecoin faucet, which the caller deploys with the
/// returned funding note once the chain is built.
fn add_stablecoin(builder: &mut MockChainBuilder) -> Result<(Stablecoin, Account, Note)> {
    let issuer = add_wallet(builder)?;
    let secret_key = SecretKey::with_rng(&mut rand::rng());
    let faucet = create_stablecoin_faucet(
        builder.rng_mut().random(),
        issuer.id(),
        EncryptedAssetsIssuerKey::new(secret_key.public_key()),
        fee_faucet(),
    )?;
    let funding =
        builder.add_p2id_note(issuer.id(), faucet.id(), &[fee_asset()], NoteType::Public)?;
    let stablecoin = Stablecoin {
        faucet_id: faucet.id(),
        issuer_id: issuer.id(),
        secret_key,
    };
    Ok((stablecoin, faucet, funding))
}

/// A private P2ID note in which `holder` sends `amount` stablecoins.
fn transfer(
    stablecoin: &Stablecoin,
    holder: AccountId,
    target: AccountId,
    amount: u64,
) -> Result<Note> {
    Ok(P2idNote::builder()
        .sender(holder)
        .target(target)
        .assets(vec![stablecoin.asset(amount)?])
        .note_type(NoteType::Private)
        .serial_number(rand::rng().random())
        .build()?
        .into())
}

/// The issuer blocks a holder, confiscates part of its balance, re-mints it to a recovery
/// account and unblocks the holder. Every issuer action is a note its wallet sends to the
/// network faucet.
#[tokio::test]
async fn issuer_blocks_confiscates_and_remints_through_notes() -> Result<()> {
    const HOLDER_AMOUNT: u64 = 500;
    const CONFISCATED_AMOUNT: u64 = 300;
    const SPENDABLE_AMOUNT: u64 = HOLDER_AMOUNT - CONFISCATED_AMOUNT;

    let mut builder = MockChain::builder().verification_base_fee(VERIFICATION_BASE_FEE);
    let (stablecoin, faucet, funding) = add_stablecoin(&mut builder)?;
    let holder = add_wallet(&mut builder)?.id();
    let recovery = add_wallet(&mut builder)?.id();
    let other = add_wallet(&mut builder)?.id();
    let mut chain = builder.build()?;
    deploy(&mut chain, faucet, &funding).await?;
    let faucet_account = |chain: &MockChain| chain.committed_account(stablecoin.faucet_id).cloned();

    stablecoin.mint(&mut chain, holder, HOLDER_AMOUNT).await?;
    let supply_before = token_supply(&faucet_account(&chain)?)?;
    assert_eq!(supply_before, AssetAmount::new(HOLDER_AMOUNT)?);

    // a blocked sender is rejected
    let block = blocklist_note(
        stablecoin.issuer_id,
        stablecoin.faucet_id,
        BlocklistConfig::BlockAccount { account: holder },
        rand::rng().random(),
    )?;
    stablecoin.issuer_note(&mut chain, &block).await?;
    let note = transfer(&stablecoin, holder, other, SPENDABLE_AMOUNT)?;
    let result = send(&chain, holder, &[note], &[stablecoin.faucet_id]).await?;
    assert_transaction_executor_error!(result, ERR_ACCOUNT_IS_BLOCKED);

    // confiscating removes the amount from the supply
    let confiscate = confiscate_note(
        stablecoin.issuer_id,
        stablecoin.faucet_id,
        holder,
        AssetAmount::new(CONFISCATED_AMOUNT)?,
        rand::rng().random(),
    )?;
    stablecoin.issuer_note(&mut chain, &confiscate).await?;
    let faucet = faucet_account(&chain)?;
    assert_eq!(token_supply(&faucet)?, AssetAmount::new(SPENDABLE_AMOUNT)?);
    assert_eq!(
        restricted_amounts(&faucet, holder)?,
        (AssetAmount::ZERO, AssetAmount::new(CONFISCATED_AMOUNT)?)
    );

    // re-minting adds it back
    stablecoin
        .mint(&mut chain, recovery, CONFISCATED_AMOUNT)
        .await?;
    assert_eq!(
        chain
            .committed_account(recovery)?
            .vault()
            .get_balance(stablecoin.asset_id())?,
        AssetAmount::new(CONFISCATED_AMOUNT)?
    );
    assert_eq!(token_supply(&faucet_account(&chain)?)?, supply_before);

    let unblock = blocklist_note(
        stablecoin.issuer_id,
        stablecoin.faucet_id,
        BlocklistConfig::UnblockAccount { account: holder },
        rand::rng().random(),
    )?;
    stablecoin.issuer_note(&mut chain, &unblock).await?;
    assert_eq!(
        chain
            .committed_account(holder)?
            .vault()
            .get_balance(stablecoin.asset_id())?,
        AssetAmount::new(HOLDER_AMOUNT)?
    );

    // Freezing part of the remaining balance reduces what the holder can spend.
    let amount = AssetAmount::new(100)?;
    let restriction = |config| {
        supply_restriction_note(
            stablecoin.issuer_id,
            stablecoin.faucet_id,
            config,
            rand::rng().random(),
        )
    };
    let freeze = restriction(SupplyRestrictionConfig::Freeze {
        account: holder,
        amount,
    })?;
    stablecoin.issuer_note(&mut chain, &freeze).await?;
    let faucet = faucet_account(&chain)?;
    assert_eq!(
        restricted_amounts(&faucet, holder)?,
        (amount, AssetAmount::new(CONFISCATED_AMOUNT)?)
    );
    assert_eq!(token_supply(&faucet)?, supply_before);
    let note = transfer(&stablecoin, holder, other, SPENDABLE_AMOUNT)?;
    let result = send(&chain, holder, &[note], &[stablecoin.faucet_id]).await?;
    assert_transaction_executor_error!(
        result,
        ERR_SUPPLY_RESTRICTION_TRANSFER_EXCEEDS_UNRESTRICTED_BALANCE
    );
    let unfreeze = restriction(SupplyRestrictionConfig::Unfreeze {
        account: holder,
        amount,
    })?;
    stablecoin.issuer_note(&mut chain, &unfreeze).await?;

    // After release, the confiscated amount still cannot be spent.
    let note = transfer(&stablecoin, holder, other, SPENDABLE_AMOUNT + 1)?;
    let result = send(&chain, holder, &[note], &[stablecoin.faucet_id]).await?;
    assert_transaction_executor_error!(
        result,
        ERR_SUPPLY_RESTRICTION_TRANSFER_EXCEEDS_UNRESTRICTED_BALANCE
    );

    // the rest can, and the issuer decrypts the note
    let note = transfer(&stablecoin, holder, other, SPENDABLE_AMOUNT)?;
    let tx = send(
        &chain,
        holder,
        std::slice::from_ref(&note),
        &[stablecoin.faucet_id],
    )
    .await??;
    commit(&mut chain, &tx)?;
    let sent = sealed_by(&note, &tx)?;
    assert_eq!(sent.attachments().num_attachments(), 1);

    let block = chain.latest_block();
    let decrypted = decrypt_block(block.body(), &stablecoin.secret_key);
    let [(on_chain, details)] = &decrypted[..] else {
        anyhow::bail!("the issuer must decrypt exactly one note of the block");
    };
    assert_eq!(on_chain.id(), sent.id());
    assert_eq!(
        details.assets(),
        &NoteAssets::new(vec![stablecoin.asset(SPENDABLE_AMOUNT)?.into()])?
    );
    assert_eq!(details.nullifier(on_chain.metadata()), sent.nullifier());
    // another key reads nothing
    let other_key = SecretKey::with_rng(&mut rand::rng());
    assert!(decrypt_block(block.body(), &other_key).is_empty());

    assert_eq!(
        chain
            .committed_account(holder)?
            .vault()
            .get_balance(stablecoin.asset_id())?,
        AssetAmount::new(CONFISCATED_AMOUNT)?
    );

    // the recipient claims the sealed note, revealing the nullifier the issuer computed
    consume(&mut chain, other, &sent, vec![], &[stablecoin.faucet_id]).await?;
    assert!(chain.is_note_consumed(&details.nullifier(on_chain.metadata())));
    Ok(())
}

/// Adds an existing private wallet. The chain holds only a commitment to its state, so the
/// caller keeps the returned account current with [`commit_private`].
fn add_private_wallet(builder: &mut MockChainBuilder) -> Result<Account> {
    let seed = builder.rng_mut().random();
    builder.add_account_from_builder(
        Auth::BasicAuth {
            auth_scheme: AuthScheme::Falcon512Eidos,
        },
        AccountBuilder::new(seed)
            .account_type(AccountType::Private)
            .with_component(BasicWallet)
            .with_assets([fee_asset()]),
        AccountState::Exists,
    )
}

/// Commits the transaction of a private account and applies it to the owner's copy, which must
/// then match the commitment in the block. The block holds nothing else about the account.
fn commit_private(
    chain: &mut MockChain,
    account: &mut Account,
    tx: &ExecutedTransaction,
) -> Result<()> {
    commit(chain, tx)?;
    account.apply_patch(tx.account_patch())?;
    let block = chain.latest_block();
    let update = block
        .body()
        .updated_accounts()
        .iter()
        .find(|update| update.account_id() == account.id())
        .context("the block must update the account")?;
    assert!(
        update.is_private(),
        "the block must hold only the account's commitment"
    );
    assert_eq!(update.final_state_commitment(), account.to_commitment());
    Ok(())
}

/// Like [`send`], for a private wallet: the transaction runs on the owner's copy of the account.
async fn send_private(
    chain: &MockChain,
    sender: &Account,
    notes: &[Note],
    foreign: &[AccountId],
) -> Result<Result<ExecutedTransaction, TransactionExecutorError>> {
    let partial: Vec<_> = notes.iter().cloned().map(PartialNote::from).collect();
    let script = SendNotesTransactionScript::new(&sender.code_interface(), &partial)?;
    let foreign = foreign
        .iter()
        .map(|id| chain.get_foreign_account_inputs(*id))
        .collect::<Result<Vec<_>>>()?;
    Ok(chain
        .build_transaction(sender.clone())
        .send_notes_script(&script)
        .expected_output_notes(notes.iter().cloned().map(RawOutputNote::Full).collect())
        .foreign_accounts(foreign)
        .native_fee_auth_args()
        .build()?
        .execute()
        .await)
}

/// A private wallet's attempt to claim `note`, on the owner's copy of the account.
async fn claim_private(
    chain: &MockChain,
    account: &Account,
    note: &Note,
    foreign: &[AccountId],
) -> Result<Result<ExecutedTransaction, TransactionExecutorError>> {
    let foreign = foreign
        .iter()
        .map(|id| chain.get_foreign_account_inputs(*id))
        .collect::<Result<Vec<_>>>()?;
    Ok(chain
        .build_transaction(MockTransactionInput::from(account.clone()))
        .authenticated_input_note(note.clone())
        .foreign_accounts(foreign)
        .native_fee_auth_args()
        .build()?
        .execute()
        .await)
}

/// The issuer's controls bind a private account.
///
/// The faucet stores what it froze and confiscated under the account's ID, in its own public
/// storage. The check runs inside the holder's own transaction, on the balance the transaction
/// starts with and on what it receives and sends, so it needs nothing public about the account.
/// The chain holds only commitments to the holder's state. The faucet does not know the
/// holder's balance either: the issuer chooses the amount to confiscate.
#[tokio::test]
async fn issuer_controls_bind_a_private_holder() -> Result<()> {
    const HOLDER_AMOUNT: u64 = 500;
    const LATE_AMOUNT: u64 = 50;
    const FROZEN_AMOUNT: u64 = 100;
    const CONFISCATED_AMOUNT: u64 = 300;
    const SUPPLY: u64 = HOLDER_AMOUNT + LATE_AMOUNT;
    const SPENDABLE_AMOUNT: u64 = SUPPLY - CONFISCATED_AMOUNT;

    let mut builder = MockChain::builder().verification_base_fee(VERIFICATION_BASE_FEE);
    let (stablecoin, faucet, funding) = add_stablecoin(&mut builder)?;
    let mut holder = add_private_wallet(&mut builder)?;
    let holder_id = holder.id();
    assert!(holder_id.is_private());
    let recovery = add_wallet(&mut builder)?.id();
    let other = add_wallet(&mut builder)?.id();
    let mut chain = builder.build()?;
    deploy(&mut chain, faucet, &funding).await?;
    // the chain has no state of the holder to read
    assert!(chain.committed_account(holder_id).is_err());
    let money = [stablecoin.faucet_id];
    let own_balance = |holder: &Account| -> Result<u64> {
        Ok(holder.vault().get_balance(stablecoin.asset_id())?.as_u64())
    };
    let faucet_account = |chain: &MockChain| chain.committed_account(stablecoin.faucet_id).cloned();
    let restricted = |chain: &MockChain| -> Result<(u64, u64)> {
        let (frozen, confiscated) = restricted_amounts(&faucet_account(chain)?, holder_id)?;
        Ok((frozen.as_u64(), confiscated.as_u64()))
    };
    let supply =
        |chain: &MockChain| -> Result<u64> { Ok(token_supply(&faucet_account(chain)?)?.as_u64()) };
    let amount = |amount: u64| AssetAmount::new(amount);
    let mint_to_holder = |amount: u64| {
        mint_note(
            stablecoin.issuer_id,
            stablecoin.faucet_id,
            holder_id,
            AssetAmount::new(amount)?,
            rand::rng().random(),
            rand::rng().random(),
        )
    };

    // the faucet mints into a public P2ID note, which the private holder claims
    let (mint, p2id) = mint_to_holder(HOLDER_AMOUNT)?;
    stablecoin.issuer_note(&mut chain, &mint).await?;
    let tx = claim_private(&chain, &holder, &p2id, &money).await??;
    commit_private(&mut chain, &mut holder, &tx)?;
    assert_eq!(own_balance(&holder)?, HOLDER_AMOUNT);
    // a second note stays unclaimed until the holder is unblocked
    let (mint, late) = mint_to_holder(LATE_AMOUNT)?;
    stablecoin.issuer_note(&mut chain, &mint).await?;
    assert_eq!(supply(&chain)?, SUPPLY);

    // FREEZE
    // --------------------------------------------------------------------------------------------

    let restriction = |config| {
        supply_restriction_note(
            stablecoin.issuer_id,
            stablecoin.faucet_id,
            config,
            rand::rng().random(),
        )
    };
    let freeze = restriction(SupplyRestrictionConfig::Freeze {
        account: holder_id,
        amount: amount(FROZEN_AMOUNT)?,
    })?;
    stablecoin.issuer_note(&mut chain, &freeze).await?;
    assert_eq!(restricted(&chain)?, (FROZEN_AMOUNT, 0));
    assert_eq!(supply(&chain)?, SUPPLY);
    // one unit of the frozen amount cannot be sent
    let note = transfer(
        &stablecoin,
        holder_id,
        other,
        HOLDER_AMOUNT - FROZEN_AMOUNT + 1,
    )?;
    let result = send_private(&chain, &holder, &[note], &money).await?;
    assert_transaction_executor_error!(
        result,
        ERR_SUPPLY_RESTRICTION_TRANSFER_EXCEEDS_UNRESTRICTED_BALANCE
    );
    // the available part can: the transaction executes, and the holder does not submit it
    let note = transfer(&stablecoin, holder_id, other, HOLDER_AMOUNT - FROZEN_AMOUNT)?;
    send_private(&chain, &holder, &[note], &money).await??;
    let unfreeze = restriction(SupplyRestrictionConfig::Unfreeze {
        account: holder_id,
        amount: amount(FROZEN_AMOUNT)?,
    })?;
    stablecoin.issuer_note(&mut chain, &unfreeze).await?;
    assert_eq!(restricted(&chain)?, (0, 0));
    // unfrozen, the whole balance can be sent
    let note = transfer(&stablecoin, holder_id, other, HOLDER_AMOUNT)?;
    send_private(&chain, &holder, &[note], &money).await??;

    // BLOCK
    // --------------------------------------------------------------------------------------------

    let block = blocklist_note(
        stablecoin.issuer_id,
        stablecoin.faucet_id,
        BlocklistConfig::BlockAccount { account: holder_id },
        rand::rng().random(),
    )?;
    stablecoin.issuer_note(&mut chain, &block).await?;
    // a blocked private account neither sends nor claims
    let note = transfer(&stablecoin, holder_id, other, 1)?;
    let result = send_private(&chain, &holder, &[note], &money).await?;
    assert_transaction_executor_error!(result, ERR_ACCOUNT_IS_BLOCKED);
    let result = claim_private(&chain, &holder, &late, &money).await?;
    assert_transaction_executor_error!(result, ERR_ACCOUNT_IS_BLOCKED);

    // CONFISCATE, RE-MINT, UNBLOCK
    // --------------------------------------------------------------------------------------------

    // The holder makes no transaction, so its state and the chain's commitment to it stay as
    // they were.
    let commitment = holder.to_commitment();
    let confiscate = confiscate_note(
        stablecoin.issuer_id,
        stablecoin.faucet_id,
        holder_id,
        amount(CONFISCATED_AMOUNT)?,
        rand::rng().random(),
    )?;
    stablecoin.issuer_note(&mut chain, &confiscate).await?;
    assert_eq!(restricted(&chain)?, (0, CONFISCATED_AMOUNT));
    assert_eq!(supply(&chain)?, SUPPLY - CONFISCATED_AMOUNT);
    stablecoin
        .mint(&mut chain, recovery, CONFISCATED_AMOUNT)
        .await?;
    assert_eq!(
        chain
            .committed_account(recovery)?
            .vault()
            .get_balance(stablecoin.asset_id())?,
        amount(CONFISCATED_AMOUNT)?
    );
    assert_eq!(supply(&chain)?, SUPPLY);
    let unblock = blocklist_note(
        stablecoin.issuer_id,
        stablecoin.faucet_id,
        BlocklistConfig::UnblockAccount { account: holder_id },
        rand::rng().random(),
    )?;
    stablecoin.issuer_note(&mut chain, &unblock).await?;
    assert_eq!(holder.to_commitment(), commitment);
    assert_eq!(own_balance(&holder)?, HOLDER_AMOUNT);
    assert!(chain.committed_account(holder_id).is_err());

    // unblocked, the holder claims the second note
    let tx = claim_private(&chain, &holder, &late, &money).await??;
    commit_private(&mut chain, &mut holder, &tx)?;
    assert_eq!(own_balance(&holder)?, SUPPLY);

    // one unit of the confiscated amount cannot be sent
    let note = transfer(&stablecoin, holder_id, other, SPENDABLE_AMOUNT + 1)?;
    let result = send_private(&chain, &holder, &[note], &money).await?;
    assert_transaction_executor_error!(
        result,
        ERR_SUPPLY_RESTRICTION_TRANSFER_EXCEEDS_UNRESTRICTED_BALANCE
    );
    // the rest can
    let note = transfer(&stablecoin, holder_id, other, SPENDABLE_AMOUNT)?;
    let tx = send_private(&chain, &holder, std::slice::from_ref(&note), &money).await??;
    commit_private(&mut chain, &mut holder, &tx)?;
    assert_eq!(own_balance(&holder)?, CONFISCATED_AMOUNT);
    let sent = sealed_by(&note, &tx)?;
    consume(&mut chain, other, &sent, vec![], &money).await?;

    // what is left is exactly the confiscated amount, and none of it moves
    let note = transfer(&stablecoin, holder_id, other, 1)?;
    let result = send_private(&chain, &holder, &[note], &money).await?;
    assert_transaction_executor_error!(
        result,
        ERR_SUPPLY_RESTRICTION_TRANSFER_EXCEEDS_UNRESTRICTED_BALANCE
    );
    // what the wallets hold, less what the faucet confiscated, is the supply
    let held = own_balance(&holder)?
        + [recovery, other]
            .iter()
            .map(|id| {
                Ok(chain
                    .committed_account(*id)?
                    .vault()
                    .get_balance(stablecoin.asset_id())?
                    .as_u64())
            })
            .sum::<Result<u64>>()?;
    assert_eq!(held - CONFISCATED_AMOUNT, supply(&chain)?);
    assert_eq!(restricted(&chain)?, (0, CONFISCATED_AMOUNT));
    Ok(())
}

/// The bond flow with a stablecoin that has the composed policy. The loan note and the
/// repayment note hold the stablecoin, so each gets the issuer's attachment when it is sealed
/// and its ID is known only then. Both network faucets execute without an encryption seed.
#[tokio::test]
async fn credit_issuance_and_repayment_with_the_policy_stablecoin() -> Result<()> {
    let mut builder = MockChain::builder().verification_base_fee(VERIFICATION_BASE_FEE);
    let (stablecoin, stablecoin_faucet, stablecoin_funding) = add_stablecoin(&mut builder)?;
    let originator = add_wallet(&mut builder)?.id();
    let creditor = add_wallet(&mut builder)?.id();
    let borrower = add_wallet(&mut builder)?.id();
    // the faucet encrypts the details of private notes holding the bond to the originator's key
    let originator_key = SecretKey::with_rng(&mut rand::rng());
    let nft_faucet = create_nft_faucet(
        builder.rng_mut().random(),
        originator,
        EncryptedAssetsIssuerKey::new(originator_key.public_key()),
        fee_faucet(),
    )?;
    let nft_funding = builder.add_p2id_note(
        originator,
        nft_faucet.id(),
        &[fee_asset()],
        NoteType::Public,
    )?;
    let mut chain = builder.build()?;
    deploy(&mut chain, stablecoin_faucet, &stablecoin_funding).await?;
    let nft_faucet_id = nft_faucet.id();
    deploy(&mut chain, nft_faucet, &nft_funding).await?;

    let terms = CreditTerms {
        originator_id: originator,
        nft_faucet_id,
        stablecoin_faucet_id: stablecoin.faucet_id,
        borrower_id: borrower,
        creditor_id: creditor,
        principal: AssetAmount::new(1000)?,
        interest_percent: 5,
        salt: Word::from([1u32, 2, 3, 4]),
    };
    let repayment_amount = terms.repayment_amount()?;
    let bond = Asset::from(terms.bond());
    let balance = |chain: &MockChain, account: AccountId| -> Result<AssetAmount> {
        Ok(chain
            .committed_account(account)?
            .vault()
            .get_balance(stablecoin.asset_id())?)
    };

    stablecoin
        .mint(&mut chain, creditor, terms.principal.as_u64())
        .await?;
    stablecoin
        .mint(&mut chain, borrower, terms.interest()?.as_u64())
        .await?;

    // the originator's MINT note makes the faucet create the private issue note
    let issue_note = terms.issue_note()?;
    let mint = terms.mint_note(&issue_note)?;
    let tx = send(
        &chain,
        originator,
        std::slice::from_ref(&mint),
        &[nft_faucet_id],
    )
    .await??;
    commit(&mut chain, &tx)?;
    let tx = network_consume(&mut chain, nft_faucet_id, &mint).await?;
    let [issued] = non_fee_outputs(&tx)[..] else {
        anyhow::bail!("the faucet must create exactly the issue note");
    };
    assert_eq!(issued.id(), issue_note.id());
    assert!(issued.metadata().is_private());

    // The creditor knows the loan as the originator told it: without the borrower's account
    // and without the salt. It derives the same issue note.
    let funding = terms.bond_terms();
    assert_eq!(funding.issue_note()?.id(), issue_note.id());
    // Nothing of what it was told holds the borrower's account ID, and it reads back the same.
    let told = funding.to_bytes();
    let borrower_bytes = <[u8; 15]>::from(borrower);
    assert!(!told.windows(15).any(|window| window == borrower_bytes));
    assert!(
        terms
            .to_bytes()
            .windows(15)
            .any(|window| window == borrower_bytes)
    );
    assert_eq!(BondTerms::read_from_bytes(&told)?, funding);
    // What it holds of the loan note's recipient is the public script and a commitment that
    // is neither the storage of a P2ID note for the borrower nor the hash of the borrower's ID
    // alone, so it cannot find the borrower among the accounts it knows.
    let recipient = funding.loan.recipient();
    assert_eq!(recipient.script().root(), payment::script_root());
    assert_eq!(
        recipient.storage().to_elements(),
        funding.loan.target_commitment.to_vec()
    );
    assert_ne!(
        recipient.storage().commitment(),
        NoteStorage::from(P2idNoteStorage::new(borrower)).commitment()
    );
    assert_ne!(
        funding.loan.target_commitment,
        payment::target_commitment(borrower, Word::empty())
    );
    assert_eq!(recipient.digest(), terms.loan_recipient().digest());

    // The RECIPIENT alone is not enough: the stablecoin's policy encrypts what it hashes to
    // the issuer and finds none of it in the advice.
    let both = [stablecoin.faucet_id, nft_faucet_id];
    let foreign = both
        .map(|id| chain.get_foreign_account_inputs(id))
        .into_iter()
        .collect::<Result<Vec<_>>>()?;
    let without_recipient = chain
        .build_transaction(creditor)
        .authenticated_input_note(issue_note.clone())
        .foreign_accounts(foreign)
        .native_fee_auth_args()
        .build()?
        .execute()
        .await;
    assert!(without_recipient.is_err());

    // The creditor fills it with the loan note it built from what it was told. The loan note
    // is sealed with the issuer's attachment. Taking the bond runs the bond faucet's policy, as
    // paying the principal runs the stablecoin's.
    let expected_loan = funding.loan_note_from(creditor)?;
    assert_eq!(expected_loan.id(), terms.expected_loan_note()?.id());
    let tx = consume(
        &mut chain,
        creditor,
        &funding.issue_note()?,
        vec![expected_loan.clone()],
        &both,
    )
    .await?;
    assert_eq!(
        chain.committed_account(creditor)?.vault().get(bond.id()),
        Some(bond)
    );
    assert_eq!(balance(&chain, creditor)?, AssetAmount::ZERO);
    let [loan_header] = non_fee_outputs(&tx)[..] else {
        anyhow::bail!("filling the issue note must create exactly the loan note");
    };
    assert!(loan_header.metadata().is_private());
    assert_eq!(
        loan_header.header().details_commitment(),
        funding.loan_details_commitment()?
    );
    assert_eq!(loan_header.metadata().tag(), funding.loan_tag);
    assert_eq!(
        terms.loan_note(loan_header.metadata())?.id(),
        expected_loan.id()
    );
    // the borrower derives the note from the full terms and the on-chain attachment
    let loan = sealed_by(&expected_loan, &tx)?;
    assert_ne!(loan.id(), expected_loan.id());

    // the issuer reads the principal from the block
    let decrypted = decrypt_block(chain.latest_block().body(), &stablecoin.secret_key);
    let [(_, details)] = &decrypted[..] else {
        anyhow::bail!("the issuer must decrypt exactly the loan note");
    };
    assert_eq!(
        details.assets(),
        &NoteAssets::new(vec![terms.principal()?])?
    );

    // The creditor holds the whole note and cannot take the principal back: it cannot open
    // the commitment, and with the opening it still is not the target.
    let money = [stablecoin.faucet_id];
    assert!(
        open_payment(&chain, creditor, &loan, None, &money)
            .await?
            .is_err()
    );
    let wrong = payment::opening(creditor, Word::from([7u32, 7, 7, 7]));
    assert!(
        open_payment(&chain, creditor, &loan, Some(wrong), &money)
            .await?
            .is_err()
    );
    assert!(
        open_payment(&chain, creditor, &loan, Some(terms.loan_opening()), &money)
            .await?
            .is_err()
    );
    // the borrower needs the opening too
    assert!(
        open_payment(&chain, borrower, &loan, None, &money)
            .await?
            .is_err()
    );
    let tx = open_payment(&chain, borrower, &loan, Some(terms.loan_opening()), &money).await??;
    commit(&mut chain, &tx)?;
    assert_eq!(balance(&chain, borrower)?, repayment_amount);

    // the borrower repays in a private SWAP note, sealed the same way
    let expected_repayment = terms.repayment_note()?;
    let tx = send(
        &chain,
        borrower,
        std::slice::from_ref(&expected_repayment),
        &[stablecoin.faucet_id],
    )
    .await??;
    commit(&mut chain, &tx)?;
    let repayment = sealed_by(&expected_repayment, &tx)?;
    assert_eq!(balance(&chain, borrower)?, AssetAmount::ZERO);

    // The creditor recognizes the repayment note by its contents and reads its sender from
    // the chain: what it was told does not say who repays.
    let template = funding.repayment_note_from(creditor)?;
    assert!(!same_details(&template, repayment.header()));
    assert!(same_contents(&template, repayment.header()));
    let found = sealed(
        &funding.repayment_note_from(repayment.metadata().sender())?,
        repayment.attachments(),
    );
    assert_eq!(found.id(), repayment.id());

    // the creditor fills it: the bond goes to the faucet in the public BURN note
    let burn = funding.burn_note_by(creditor)?;
    assert_eq!(burn, terms.burn_note()?);
    let tx = consume(
        &mut chain,
        creditor,
        &found,
        vec![burn.clone()],
        &[stablecoin.faucet_id, nft_faucet_id],
    )
    .await?;
    assert_eq!(
        chain.committed_account(creditor)?.vault().get(bond.id()),
        None
    );
    assert_eq!(balance(&chain, creditor)?, repayment_amount);
    let [RawOutputNote::Full(created_burn)] = non_fee_outputs(&tx)[..] else {
        anyhow::bail!("filling the repayment note must create exactly the full BURN note");
    };
    assert_eq!(created_burn, &burn);
    assert!(burn.is_network_note());

    network_consume(&mut chain, nft_faucet_id, &burn).await?;
    assert!(is_burned(
        chain.committed_account(nft_faucet_id)?,
        terms.bond_commitment()
    )?);
    Ok(())
}

/// The application builders must agree with the two standard note scripts. In particular, the
/// borrower's precomputed principal note changes its ID when the stablecoin policy attaches it.
#[tokio::test]
async fn signed_scd_issues_the_fund_bond_and_the_exact_private_principal() -> Result<()> {
    let mut builder = MockChain::builder().verification_base_fee(500);
    let (stablecoin, mut cash, _) = add_stablecoin(&mut builder)?;
    cash.set_nonce(1u32.into())?;
    builder.add_account(cash)?;
    let borrower = add_wallet(&mut builder)?;
    let creditor = add_wallet(&mut builder)?;
    let (scd, signing, _) = add_scd(&mut builder)?;
    let terms = Proposal {
        id: rand::random(),
        faucet: scd,
        borrower: borrower.id(),
        cash: stablecoin.faucet_id,
        principal: AssetAmount::new(1000)?,
        interest_percent: 5,
        salt: rand::random(),
        private_seed: rand::random(),
    };
    let request = terms.mint_request(rand::random())?;
    let offer = terms.offer(creditor.id(), &request)?;
    offer.validate(scd, stablecoin.faucet_id)?;
    let escrow = offer.escrow(rand::random())?;
    let bond = offer.bond_note(escrow.recipient().serial_num());
    let payout = terms.loan_note(&request)?;
    for note in [&request, &escrow] {
        builder.add_output_note(RawOutputNote::Full(note.clone()));
    }
    let mut chain = builder.build()?;
    let issue = chain
        .build_transaction(scd)
        .authenticator(Some(BasicAuthenticator::new(&[signing])))
        .native_fee_auth_args()
        .authenticated_input_notes([request.clone(), escrow.clone()])
        .foreign_accounts([chain.get_foreign_account_inputs(stablecoin.faucet_id)?])
        .build()?
        .execute()
        .await?;
    assert_eq!(
        issue
            .input_notes()
            .iter()
            .map(|n| n.id())
            .collect::<Vec<_>>(),
        [request.id(), escrow.id()]
    );
    let outputs = non_fee_outputs(&issue);
    assert_eq!(outputs.len(), 2);
    assert_eq!(outputs[0].id(), bond.id());
    assert!(!bond.has_attachments());
    let paid = sealed_by(&payout, &issue)?;
    assert_eq!(outputs[1].id(), paid.id());
    assert_ne!(payout.id(), paid.id());
    assert!(
        EncryptedAssetsAttachment::decrypt_and_verify_note(
            paid.header(),
            paid.attachments(),
            &stablecoin.secret_key
        )
        .is_some()
    );
    commit(&mut chain, &issue)?;
    assert_eq!(
        chain
            .committed_account(scd)?
            .vault()
            .get_balance(stablecoin.asset_id())?,
        AssetAmount::ZERO
    );
    let repayment = terms.repayment(&request)?;
    offer.validate_repayment(&repayment, terms.burn_serial())?;
    assert_eq!(repayment.metadata().sender(), borrower.id());
    Ok(())
}

#[test]
fn a_saved_fund_offer_verifies_all_commitments_without_private_loan_identifiers() -> Result<()> {
    use drex_credit::issuance::{Offer, Proposal};
    use miden_protocol::testing::account_id::{
        ACCOUNT_ID_PRIVATE_SENDER, ACCOUNT_ID_PUBLIC_FUNGIBLE_FAUCET,
        ACCOUNT_ID_PUBLIC_NON_FUNGIBLE_FAUCET, ACCOUNT_ID_SENDER,
    };

    let proposal = Proposal {
        id: Word::from([13u32, 29, 71, 107]),
        faucet: ACCOUNT_ID_PUBLIC_NON_FUNGIBLE_FAUCET.try_into()?,
        borrower: ACCOUNT_ID_PRIVATE_SENDER.try_into()?,
        cash: ACCOUNT_ID_PUBLIC_FUNGIBLE_FAUCET.try_into()?,
        principal: AssetAmount::new(1_000)?,
        interest_percent: 5,
        salt: Word::from([2u32, 3, 17, 19]),
        private_seed: Word::from([31u32, 37, 41, 43]),
    };
    let mint = proposal.mint_request(Word::from([5u32, 7, 11, 13]))?;
    let offer = proposal.offer(ACCOUNT_ID_SENDER.try_into()?, &mint)?;
    let wire = offer.to_bytes();
    let stored = Offer::read_from_bytes(&wire)?;
    stored.validate(proposal.faucet, proposal.cash)?;
    assert_eq!(stored.bond(), proposal.mint_storage(&mint)?.asset());
    let other = proposal.mint_request(Word::from([17u32, 19, 23, 29]))?;
    let other_offer = proposal.offer(stored.creditor_id, &other)?;
    assert_eq!(other_offer.id, stored.id);
    assert_ne!(other_offer.bond(), stored.bond());
    for secret in [
        proposal.borrower.to_bytes(),
        mint.recipient().serial_num().to_bytes(),
        mint.id().as_word().to_bytes(),
        proposal.private_seed.to_bytes(),
        proposal.burn_serial().to_bytes(),
    ] {
        assert!(!wire.windows(secret.len()).any(|window| window == secret));
    }
    for changed in [
        Offer {
            principal: AssetAmount::new(999)?,
            ..stored
        },
        Offer {
            interest_percent: 6,
            ..stored
        },
        Offer {
            salt: Word::default(),
            ..stored
        },
    ] {
        assert!(changed.validate(proposal.faucet, proposal.cash).is_err());
    }
    Ok(())
}

/// Like [`consume`], but only executes: the caller decides what a failure means and whether to
/// commit.
async fn try_consume(
    chain: &MockChain,
    account: AccountId,
    note: &Note,
    expected: Vec<Note>,
    foreign: &[AccountId],
) -> Result<Result<ExecutedTransaction, TransactionExecutorError>> {
    let foreign = foreign
        .iter()
        .map(|id| chain.get_foreign_account_inputs(*id))
        .collect::<Result<Vec<_>>>()?;
    Ok(chain
        .build_transaction(account)
        .authenticated_input_note(note.clone())
        .expected_output_notes(expected.into_iter().map(RawOutputNote::Full).collect())
        .foreign_accounts(foreign)
        .native_fee_auth_args()
        .build()?
        .execute()
        .await)
}

/// A transaction of the SCD faucet, which only its signing key authorizes.
async fn scd_consume(
    chain: &mut MockChain,
    scd: AccountId,
    signing: &AuthSecretKey,
    notes: &[Note],
    foreign: &[AccountId],
) -> Result<ExecutedTransaction> {
    let foreign = foreign
        .iter()
        .map(|id| chain.get_foreign_account_inputs(*id))
        .collect::<Result<Vec<_>>>()?;
    let tx = chain
        .build_transaction(scd)
        .authenticator(Some(BasicAuthenticator::new(std::slice::from_ref(signing))))
        .native_fee_auth_args()
        .authenticated_input_notes(notes.to_vec())
        .foreign_accounts(foreign)
        .build()?
        .execute()
        .await?;
    commit(chain, &tx)?;
    Ok(tx)
}

/// What a failed settlement must leave as it was: the chain's tip, every party's stablecoins,
/// who holds each bond, and which notes are spent.
#[derive(Debug, PartialEq)]
struct Ledger {
    tip: BlockNumber,
    cash: Vec<AssetAmount>,
    bond: Vec<bool>,
    other_bond: Vec<bool>,
    spent: Vec<bool>,
}

/// The block refused `tx` because it consumes `note`, which an earlier block already spent.
fn assert_already_spent(refused: Result<()>, note: &Note) {
    let error = refused.expect_err("the chain must refuse a second spend of the note");
    let spent = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<ProposedBlockError>());
    assert!(
        matches!(spent, Some(ProposedBlockError::NullifierSpent(nullifier)) if *nullifier == note.nullifier()),
        "refused for another reason: {error:#}"
    );
}

async fn restrict(
    chain: &mut MockChain,
    signing: &AuthSecretKey,
    bond: miden_protocol::asset::NonFungibleAsset,
    control: Control<'_>,
) -> Result<TokenRestriction> {
    let scd = bond.faucet_id();
    let id = bond.id().asset_class();
    let script = control.script(bond)?;
    let action = chain
        .build_transaction(scd)
        .authenticator(Some(BasicAuthenticator::new(std::slice::from_ref(signing))))
        .native_fee_auth_args()
        .tx_script(script)
        .build()?
        .execute()
        .await?;
    if let Control::Seize {
        delivery: expected, ..
    } = control
    {
        let out = non_fee_outputs(&action);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].id(), expected.id());
    }
    commit(chain, &action)?;
    Ok(TokenRestrictionStorage::get_restriction(
        chain.committed_account(scd)?.storage(),
        id,
    )?)
}

/// The sale and the repayment of an issued bond are all or nothing.
///
/// Both are SWAP notes. The script first moves the requested asset out of the consumer's vault
/// into the payback note and only then hands over the offered asset. A consumer that does not
/// hold the requested asset fails in the executor: there is no proof and nothing reaches the
/// chain, so the note stays unspent and nothing moves. A second fill of a spent note executes,
/// and the chain refuses its block.
#[tokio::test]
async fn sale_and_repayment_are_all_or_nothing() -> Result<()> {
    const PRINCIPAL: u64 = 1000;
    const INTEREST: u64 = 50;
    const REPAYMENT: u64 = PRINCIPAL + INTEREST;
    const PRICE: u64 = 900;
    const STRANGER_CASH: u64 = 2 * REPAYMENT;

    let mut builder = MockChain::builder().verification_base_fee(VERIFICATION_BASE_FEE);
    let (stablecoin, mut cash_faucet, _) = add_stablecoin(&mut builder)?;
    cash_faucet.set_nonce(1u32.into())?;
    builder.add_account(cash_faucet)?;
    let cash = stablecoin.faucet_id;
    let borrower = add_wallet_with_cash(&mut builder, &stablecoin, INTEREST)?;
    // FIDC 1 funds the loan and sells the bond
    let creditor = add_wallet(&mut builder)?.id();
    // FIDC 2 is one unit short of the price until it claims `top_up`
    let buyer = add_wallet_with_cash(&mut builder, &stablecoin, PRICE - 1)?;
    // holds enough stablecoins for either note and has no part in this loan
    let stranger = add_wallet_with_cash(&mut builder, &stablecoin, STRANGER_CASH)?;
    // funds another loan of the same faucet, so it holds a bond, but not this one
    let other = add_wallet(&mut builder)?.id();
    let top_up = builder.add_p2id_note(
        stranger,
        buyer,
        &[stablecoin.asset(1)?.into()],
        NoteType::Public,
    )?;

    let (scd, signing, tracking) = add_scd(&mut builder)?;
    let both = [cash, scd];

    let terms = Proposal {
        id: rand::random(),
        faucet: scd,
        borrower,
        cash,
        principal: AssetAmount::new(PRINCIPAL)?,
        interest_percent: 5,
        salt: rand::random(),
        private_seed: rand::random(),
    };
    assert_eq!(terms.repayment_amount()?, AssetAmount::new(REPAYMENT)?);
    let request = terms.mint_request(rand::random())?;
    let offer = terms.offer(creditor, &request)?;
    offer.validate(scd, cash)?;
    let escrow = offer.escrow(rand::random())?;
    let bond_note = offer.bond_note(escrow.recipient().serial_num());
    let bond = offer.bond();

    let other_terms = Proposal {
        id: rand::random(),
        salt: rand::random(),
        private_seed: rand::random(),
        ..terms
    };
    let other_request = other_terms.mint_request(rand::random())?;
    let other_offer = other_terms.offer(other, &other_request)?;
    let other_escrow = other_offer.escrow(rand::random())?;
    let other_bond_note = other_offer.bond_note(other_escrow.recipient().serial_num());
    let other_bond = other_offer.bond();
    assert_ne!(other_bond, bond);
    assert_eq!(other_bond.faucet_id(), bond.faucet_id());

    for note in [&request, &escrow, &other_request, &other_escrow] {
        builder.add_output_note(RawOutputNote::Full(note.clone()));
    }
    let mut chain = builder.build()?;

    let parties = [scd, borrower, creditor, buyer, stranger, other];
    let ledger = |chain: &MockChain, notes: &[&Note]| -> Result<Ledger> {
        let vaults = parties
            .iter()
            .map(|id| Ok(chain.committed_account(*id)?.vault()))
            .collect::<Result<Vec<_>>>()?;
        Ok(Ledger {
            tip: chain.latest_block_header().block_num(),
            cash: vaults
                .iter()
                .map(|vault| Ok(vault.get_balance(stablecoin.asset_id())?))
                .collect::<Result<_>>()?,
            bond: vaults
                .iter()
                .map(|vault| vault.get(Asset::from(bond).id()).is_some())
                .collect(),
            other_bond: vaults
                .iter()
                .map(|vault| vault.get(Asset::from(other_bond).id()).is_some())
                .collect(),
            spent: notes
                .iter()
                .map(|note| chain.is_note_consumed(&note.nullifier()))
                .collect(),
        })
    };
    let holders = |held: &[bool]| -> Vec<AccountId> {
        parties
            .iter()
            .zip(held)
            .filter_map(|(id, held)| held.then_some(*id))
            .collect()
    };
    let balance = |chain: &MockChain, account: AccountId| -> Result<u64> {
        Ok(chain
            .committed_account(account)?
            .vault()
            .get_balance(stablecoin.asset_id())?
            .as_u64())
    };

    // ISSUANCE
    // --------------------------------------------------------------------------------------------

    let issue = scd_consume(
        &mut chain,
        scd,
        &signing,
        &[request.clone(), escrow.clone()],
        &[cash],
    )
    .await?;
    let loan = sealed_by(&terms.loan_note(&request)?, &issue)?;
    scd_consume(
        &mut chain,
        scd,
        &signing,
        &[other_request.clone(), other_escrow.clone()],
        &[cash],
    )
    .await?;
    consume(&mut chain, creditor, &bond_note, vec![], &both).await?;
    consume(&mut chain, other, &other_bond_note, vec![], &both).await?;
    consume(&mut chain, borrower, &loan, vec![], &both).await?;
    assert_eq!(balance(&chain, borrower)?, REPAYMENT);

    let expected_repayment = terms.repayment(&request)?;
    let tx = send(
        &chain,
        borrower,
        std::slice::from_ref(&expected_repayment),
        &[cash],
    )
    .await??;
    commit(&mut chain, &tx)?;
    let repayment = sealed_by(&expected_repayment, &tx)?;
    offer.validate_repayment(&repayment, terms.burn_serial())?;
    assert!(chain.is_note_committed(&repayment.id()));
    let burn_by = |holder: AccountId| burn_note(holder, bond, terms.burn_serial());

    let before = ledger(&chain, &[&repayment])?;
    assert_eq!(holders(&before.bond), [creditor]);
    assert_eq!(holders(&before.other_bond), [other]);
    assert_eq!(before.spent, [false]);

    // 1. REPAYMENT TO AN ACCOUNT WITHOUT A BOND
    // --------------------------------------------------------------------------------------------

    let result = try_consume(
        &chain,
        stranger,
        &repayment,
        vec![burn_by(stranger)?],
        &both,
    )
    .await?;
    assert_transaction_executor_error!(result, ERR_VAULT_NON_FUNGIBLE_ASSET_TO_REMOVE_NOT_FOUND);
    assert_eq!(ledger(&chain, &[&repayment])?, before);

    // 2. REPAYMENT TO THE HOLDER OF ANOTHER BOND OF THE SAME FAUCET
    // --------------------------------------------------------------------------------------------

    let result = try_consume(&chain, other, &repayment, vec![burn_by(other)?], &both).await?;
    assert_transaction_executor_error!(result, ERR_VAULT_NON_FUNGIBLE_ASSET_TO_REMOVE_NOT_FOUND);
    assert_eq!(ledger(&chain, &[&repayment])?, before);

    // 3. FREEZING THE HELD BOND AND THEN A LISTING
    // --------------------------------------------------------------------------------------------

    let sale = BondSale {
        seller_id: creditor,
        buyer_id: buyer,
        bond,
        stablecoin_faucet_id: cash,
        price: AssetAmount::new(PRICE)?,
        salt: rand::random(),
    };
    let expected_listing = sale.sale_note()?;
    // The borrower has posted the cash, but the holder has not collected it.
    assert_eq!(
        restrict(&mut chain, &signing, bond, Control::Freeze).await?,
        TokenRestriction::Frozen
    );
    let frozen = ledger(&chain, &[&repayment])?;
    let blocked = send(
        &chain,
        creditor,
        std::slice::from_ref(&expected_listing),
        &both,
    )
    .await?;
    assert_transaction_executor_error!(
        blocked,
        ERR_TOKEN_RESTRICTION_POLICY_SENT_TOKEN_IS_RESTRICTED
    );
    let blocked = try_consume(
        &chain,
        creditor,
        &repayment,
        vec![burn_by(creditor)?],
        &both,
    )
    .await?;
    assert_transaction_executor_error!(
        blocked,
        ERR_TOKEN_RESTRICTION_POLICY_SENT_TOKEN_IS_RESTRICTED
    );
    assert_eq!(ledger(&chain, &[&repayment])?, frozen);
    // An unrelated CCB of the same faucet can still be sent by its owner.
    let unrelated = BondSale {
        seller_id: other,
        bond: other_bond,
        salt: rand::random(),
        ..sale
    }
    .sale_note()?;
    let allowed = send(&chain, other, std::slice::from_ref(&unrelated), &both).await??;
    assert_eq!(
        allowed.expiration_block_num().as_u32(),
        allowed.block_header().block_num().as_u32() + bond::TRANSFER_EXPIRATION
    );
    let sealed_other = sealed_by(&unrelated, &allowed)?;
    assert!(
        EncryptedAssetsAttachment::decrypt_and_verify_note(
            sealed_other.header(),
            sealed_other.attachments(),
            &tracking
        )
        .is_some()
    );
    assert_eq!(
        restrict(&mut chain, &signing, bond, Control::Unfreeze).await?,
        TokenRestriction::Unrestricted
    );
    let tx = send(
        &chain,
        creditor,
        std::slice::from_ref(&expected_listing),
        &both,
    )
    .await??;
    commit(&mut chain, &tx)?;
    let listing = sealed_by(&expected_listing, &tx)?;
    assert!(
        EncryptedAssetsAttachment::decrypt_and_verify_note(
            listing.header(),
            listing.attachments(),
            &tracking
        )
        .is_some()
    );
    // A pre-existing listing pays the seller in cash. No new bond output is sealed on fill.
    assert_eq!(
        restrict(&mut chain, &signing, bond, Control::Freeze).await?,
        TokenRestriction::Frozen
    );
    let notes = [&repayment, &listing];
    let before = ledger(&chain, &notes)?;
    // the bond is in the sale note
    assert_eq!(holders(&before.bond), []);
    assert_eq!(before.spent, [false, false]);
    assert_eq!(balance(&chain, buyer)?, PRICE - 1);

    let price_note = sale.expected_payment_note()?;
    let result = try_consume(&chain, buyer, &listing, vec![price_note.clone()], &both).await?;
    assert_transaction_executor_error!(
        result,
        ERR_VAULT_FUNGIBLE_ASSET_AMOUNT_LESS_THAN_AMOUNT_TO_WITHDRAW
    );
    assert_eq!(ledger(&chain, &notes)?, before);

    // Even a fully funded buyer cannot take a CCB listed before the freeze.
    consume(&mut chain, buyer, &top_up, vec![], &both).await?;
    let before_purchase = ledger(&chain, &notes)?;
    let frozen_fill = try_consume(&chain, buyer, &listing, vec![price_note.clone()], &both).await?;
    assert_transaction_executor_error!(
        frozen_fill,
        miden_protocol::errors::MasmError::from_static_str(
            drex_credit::faucets::ERR_RECEIVE_RESTRICTED_CCB
        )
    );
    assert_eq!(ledger(&chain, &notes)?, before_purchase);
    assert_eq!(
        restrict(&mut chain, &signing, bond, Control::Unfreeze).await?,
        TokenRestriction::Unrestricted
    );
    let tx = consume(&mut chain, buyer, &listing, vec![price_note.clone()], &both).await?;
    assert_eq!(
        tx.expiration_block_num().as_u32(),
        tx.block_header().block_num().as_u32() + bond::TRANSFER_EXPIRATION
    );
    let proceeds = sealed_by(&price_note, &tx)?;
    consume(&mut chain, creditor, &proceeds, vec![], &both).await?;
    let before = ledger(&chain, &notes)?;
    assert_eq!(holders(&before.bond), [buyer]);
    assert_eq!(before.spent, [false, true]);
    assert_eq!(balance(&chain, buyer)?, 0);
    assert_eq!(balance(&chain, creditor)?, PRICE);

    assert_eq!(
        restrict(&mut chain, &signing, bond, Control::Freeze).await?,
        TokenRestriction::Frozen
    );
    let blocked = try_consume(&chain, buyer, &repayment, vec![burn_by(buyer)?], &both).await?;
    assert_transaction_executor_error!(
        blocked,
        ERR_TOKEN_RESTRICTION_POLICY_SENT_TOKEN_IS_RESTRICTED
    );
    assert_eq!(
        restrict(&mut chain, &signing, bond, Control::Unfreeze).await?,
        TokenRestriction::Unrestricted
    );
    let before = ledger(&chain, &notes)?;

    // 4. REPAYMENT TO THE SELLER AFTER THE SALE
    // --------------------------------------------------------------------------------------------

    let result = try_consume(
        &chain,
        creditor,
        &repayment,
        vec![burn_by(creditor)?],
        &both,
    )
    .await?;
    assert_transaction_executor_error!(result, ERR_VAULT_NON_FUNGIBLE_ASSET_TO_REMOVE_NOT_FOUND);
    assert_eq!(ledger(&chain, &notes)?, before);

    // 5. A SECOND FILL OF THE SALE NOTE
    // --------------------------------------------------------------------------------------------

    // The stranger can pay the price, so its transaction executes. The chain refuses the block.
    let second_price = BondSale {
        buyer_id: stranger,
        ..sale
    }
    .expected_payment_note()?;
    let second_fill = try_consume(&chain, stranger, &listing, vec![second_price], &both).await??;
    assert_already_spent(commit(&mut chain, &second_fill), &listing);
    assert_eq!(ledger(&chain, &notes)?, before);

    // THE HOLDER COLLECTS
    // --------------------------------------------------------------------------------------------

    let burn = burn_by(buyer)?;
    let collect = consume(&mut chain, buyer, &repayment, vec![burn.clone()], &both).await?;
    let [RawOutputNote::Full(created_burn)] = non_fee_outputs(&collect)[..] else {
        anyhow::bail!("collecting must create exactly the full BURN note");
    };
    assert_eq!(created_burn, &burn);
    let before = ledger(&chain, &notes)?;
    // the bond is in the BURN note
    assert_eq!(holders(&before.bond), []);
    assert_eq!(before.spent, [true, true]);
    assert_eq!(balance(&chain, buyer)?, REPAYMENT);
    assert_eq!(balance(&chain, borrower)?, 0);

    // 6. A SECOND COLLECTION OF THE REPAYMENT NOTE
    // --------------------------------------------------------------------------------------------

    // The bond is unique and has left the holder, so nobody can execute a second collection.
    let result = try_consume(&chain, buyer, &repayment, vec![burn.clone()], &both).await?;
    assert_transaction_executor_error!(result, ERR_VAULT_NON_FUNGIBLE_ASSET_TO_REMOVE_NOT_FOUND);
    assert_eq!(ledger(&chain, &notes)?, before);
    // The collection itself, submitted again, is refused by the chain.
    assert_already_spent(commit(&mut chain, &collect), &repayment);
    assert_eq!(ledger(&chain, &notes)?, before);

    // THE BURN NOTE RETURNS THE BOND
    // --------------------------------------------------------------------------------------------

    // The money has already changed hands. A later freeze must leave that settlement intact.
    assert_eq!(
        restrict(&mut chain, &signing, bond, Control::Freeze).await?,
        TokenRestriction::Frozen
    );
    assert_eq!(
        bond_status(chain.committed_account(scd)?, bond.to_value_word())?,
        "issued"
    );
    scd_consume(&mut chain, scd, &signing, std::slice::from_ref(&burn), &[]).await?;
    assert_eq!(
        bond_status(chain.committed_account(scd)?, bond.to_value_word())?,
        "burned"
    );
    let after = ledger(&chain, &notes)?;
    assert_eq!(holders(&after.bond), []);
    assert_eq!(holders(&after.other_bond), [other]);
    assert_eq!(after.cash, before.cash);

    Ok(())
}

// Populate the faucet maps directly so the reader sees a long history without executing
// hundreds of seizures. Both registries key tokens by the first two limbs of the asset value.
fn token_key(value: Word) -> StorageMapKey {
    StorageMapKey::new(Word::new([value[0], value[1], Felt::ZERO, Felt::ZERO]))
}

fn replacement_chain(links: usize) -> Result<(Account, Vec<Word>)> {
    let (mut faucet, ..) = scd_faucet()?;
    let mut current = NonFungibleAsset::from_parts(faucet.id(), Word::from([1u32, 2, 3, 4]));
    let mut values = vec![current.to_value_word()];
    for _ in 0..links {
        current = TokenRestrictionManager::replacement_token(
            faucet.id(),
            current.id().asset_class(),
            Word::empty(),
        );
        values.push(current.to_value_word());
    }
    let storage = faucet.storage_mut();
    let statuses = NonFungibleFaucet::asset_status_slot();
    let restrictions = TokenRestrictionStorage::restrictions_slot();
    let issued = Word::from([1u32, 0, 0, 0]);
    let confiscated = Word::from([2u32, 0, 0, 0]);
    for &value in &values {
        storage.set_map_item(statuses, token_key(value), issued)?;
    }
    for pair in values.windows(2) {
        let key = token_key(pair[0]);
        storage.set_map_item(restrictions, key, confiscated)?;
        storage.set_map_item(TokenRestrictionStorage::replacements_slot(), key, pair[1])?;
    }
    Ok((faucet, values))
}

#[test]
fn ccb_replacement_chain_preserves_issuance_order_and_final_restriction() -> Result<()> {
    let (mut faucet, values) = replacement_chain(1024)?;
    let original = NonFungibleAsset::from_parts(faucet.id(), values[0]);
    let (&last, previous) = values.split_last().unwrap();
    let frozen = Word::from([1u32, 0, 0, 0]);
    faucet.storage_mut().set_map_item(
        TokenRestrictionStorage::restrictions_slot(),
        token_key(last),
        frozen,
    )?;

    let state = BondState::read(&faucet, original)?;
    assert_eq!(state.previous, previous);
    assert_eq!(
        state.current,
        NonFungibleAsset::from_parts(faucet.id(), last)
    );
    assert_eq!(state.status, "issued");
    assert!(state.frozen);
    Ok(())
}

#[test]
fn ccb_replacement_chain_rejects_cycles() -> Result<()> {
    let (mut faucet, values) = replacement_chain(64)?;
    let original = NonFungibleAsset::from_parts(faucet.id(), values[0]);
    // Redirect the last link to itself, the original or an intermediate replacement.
    let source = token_key(values[63]);
    for target in [values[63], values[0], values[32]] {
        faucet.storage_mut().set_map_item(
            TokenRestrictionStorage::replacements_slot(),
            source,
            target,
        )?;
        let error = BondState::read(&faucet, original).unwrap_err();
        assert_eq!(error.to_string(), "cyclic CCB replacements");
    }
    Ok(())
}

#[tokio::test]
async fn seizure_with_open_payment_requires_reclaim_and_pays_only_the_replacement_holder()
-> Result<()> {
    const PRINCIPAL: u64 = 1000;
    const INTEREST: u64 = 50;
    const REPAYMENT: u64 = PRINCIPAL + INTEREST;

    let mut builder = MockChain::builder().verification_base_fee(VERIFICATION_BASE_FEE);
    let (stablecoin, mut cash_faucet, _) = add_stablecoin(&mut builder)?;
    cash_faucet.set_nonce(1u32.into())?;
    builder.add_account(cash_faucet)?;
    let cash = stablecoin.faucet_id;
    let borrower = add_wallet_with_cash(&mut builder, &stablecoin, INTEREST)?;
    let creditor = add_wallet(&mut builder)?.id();
    let buyer = add_wallet(&mut builder)?.id();
    let (scd, signing, tracking) = add_scd(&mut builder)?;
    let both = [cash, scd];

    let terms = Proposal {
        id: rand::random(),
        faucet: scd,
        borrower,
        cash,
        principal: AssetAmount::new(PRINCIPAL)?,
        interest_percent: 5,
        salt: rand::random(),
        private_seed: rand::random(),
    };
    assert_eq!(terms.repayment_amount()?, AssetAmount::new(REPAYMENT)?);
    let request = terms.mint_request(rand::random())?;
    let offer = terms.offer(creditor, &request)?;
    offer.validate(scd, cash)?;
    let escrow = offer.escrow(rand::random())?;
    let bond_note = offer.bond_note(escrow.recipient().serial_num());
    let bond = offer.bond();

    for note in [&request, &escrow] {
        builder.add_output_note(RawOutputNote::Full(note.clone()));
    }
    let mut chain = builder.build()?;
    let balance = |chain: &MockChain, account: AccountId| -> Result<u64> {
        Ok(chain
            .committed_account(account)?
            .vault()
            .get_balance(stablecoin.asset_id())?
            .as_u64())
    };

    // ISSUANCE
    // --------------------------------------------------------------------------------------------

    let issue = scd_consume(
        &mut chain,
        scd,
        &signing,
        &[request.clone(), escrow.clone()],
        &[cash],
    )
    .await?;
    let loan = sealed_by(&terms.loan_note(&request)?, &issue)?;
    consume(&mut chain, creditor, &bond_note, vec![], &both).await?;
    consume(&mut chain, borrower, &loan, vec![], &both).await?;
    assert_eq!(balance(&chain, borrower)?, REPAYMENT);
    let sale = BondSale {
        seller_id: creditor,
        buyer_id: buyer,
        bond,
        stablecoin_faucet_id: cash,
        price: AssetAmount::new(900)?,
        salt: rand::random(),
    };
    let height = BlockNumber::from(chain.latest_block_header().block_num().as_u32() + 6);
    let pending = terms.repayment_for(bond, height)?;
    let post = send(&chain, borrower, std::slice::from_ref(&pending), &[cash]).await??;
    commit(&mut chain, &post)?;
    let pending = sealed_by(&pending, &post)?;
    assert_eq!(balance(&chain, borrower)?, 0);

    // The confiscated bond stays in the old wallet. Only its replacement is usable.
    assert_eq!(
        restrict(&mut chain, &signing, bond, Control::Freeze).await?,
        TokenRestriction::Frozen
    );
    let salt = rand::random();
    let replacement =
        TokenRestrictionManager::replacement_token(scd, bond.id().asset_class(), salt);
    let delivery = bond::delivery(replacement, buyer, rand::random())?;
    assert_eq!(
        restrict(
            &mut chain,
            &signing,
            bond,
            Control::Seize {
                salt,
                delivery: &delivery
            }
        )
        .await?,
        TokenRestriction::Confiscated {
            replacement_value: replacement.to_value_word()
        }
    );
    consume(&mut chain, buyer, &delivery, vec![], &both).await?;
    assert!(
        chain
            .committed_account(creditor)?
            .vault()
            .get(bond.id())
            .is_some()
    );
    assert!(
        chain
            .committed_account(buyer)?
            .vault()
            .get(replacement.id())
            .is_some()
    );
    let blocked = send(&chain, creditor, &[sale.sale_note()?], &both).await?;
    assert_transaction_executor_error!(
        blocked,
        ERR_TOKEN_RESTRICTION_POLICY_SENT_TOKEN_IS_RESTRICTED
    );
    let resale = BondSale {
        seller_id: buyer,
        buyer_id: creditor,
        bond: replacement,
        salt: rand::random(),
        ..sale
    }
    .sale_note()?;
    let transfer = send(&chain, buyer, std::slice::from_ref(&resale), &both).await??;
    let sealed_resale = sealed_by(&resale, &transfer)?;
    assert!(
        EncryptedAssetsAttachment::decrypt_and_verify_note(
            sealed_resale.header(),
            sealed_resale.attachments(),
            &tracking
        )
        .is_some()
    );
    // The resale above was simulated only. Neither the old fund nor an early reclaimer gets cash.
    let old_burn = burn_note(creditor, bond, terms.burn_serial())?;
    let rejected = try_consume(&chain, creditor, &pending, vec![old_burn], &both).await?;
    assert_transaction_executor_error!(
        rejected,
        ERR_TOKEN_RESTRICTION_POLICY_SENT_TOKEN_IS_RESTRICTED
    );
    let early = try_consume(&chain, borrower, &pending, vec![], &both).await?;
    assert_transaction_executor_error!(
        early,
        miden_standards::errors::standards::ERR_RECLAIM_HEIGHT_NOT_REACHED
    );
    assert!(!chain.is_note_consumed(&pending.nullifier()));
    assert_eq!(balance(&chain, creditor)?, 0);
    chain.prove_until_block(height)?;
    consume(&mut chain, borrower, &pending, vec![], &both).await?;
    assert!(chain.is_note_consumed(&pending.nullifier()));
    assert_eq!(balance(&chain, borrower)?, REPAYMENT);
    let state = BondState::read(chain.committed_account(scd)?, bond)?;
    assert_eq!(state.previous, [bond.to_value_word()]);
    assert!(!state.frozen);
    let current = state.current;
    assert_eq!(current, replacement);
    let second = terms.repayment_for(current, BlockNumber::from(height.as_u32() + 6))?;
    assert!(
        offer
            .validate_repayment_for(&pending, terms.burn_serial(), current)
            .is_err()
    );
    assert!(
        offer
            .validate_repayment_for(&second, terms.burn_serial(), bond)
            .is_err()
    );
    offer.validate_repayment_for(&second, terms.burn_serial(), current)?;
    let post = send(&chain, borrower, std::slice::from_ref(&second), &[cash]).await??;
    commit(&mut chain, &post)?;
    let second = sealed_by(&second, &post)?;
    let burn = burn_note(buyer, current, terms.burn_serial())?;
    let prior = balance(&chain, buyer)?;
    // A collection executed against the pre-freeze state can still settle during
    // the grace period. SCD must be able to burn that return even while frozen.
    let paid = try_consume(&chain, buyer, &second, vec![burn.clone()], &both).await??;
    assert_eq!(
        restrict(&mut chain, &signing, current, Control::Freeze).await?,
        TokenRestriction::Frozen
    );
    commit(&mut chain, &paid)?;
    assert_eq!(non_fee_outputs(&paid)[0].id(), burn.id());
    assert_eq!(balance(&chain, borrower)?, 0);
    assert_eq!(balance(&chain, buyer)?, prior + REPAYMENT);
    assert_eq!(balance(&chain, creditor)?, 0);
    scd_consume(&mut chain, scd, &signing, &[burn], &[]).await?;
    assert!(is_burned(
        chain.committed_account(scd)?,
        current.to_value_word()
    )?);
    assert_eq!(
        BondState::read(chain.committed_account(scd)?, bond)?.status,
        "burned"
    );
    Ok(())
}
