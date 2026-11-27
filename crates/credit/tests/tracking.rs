//! The authorities follow their tokens account by account, on the protocol's in-process chain.
//!
//! - `originator_tracks_private_bond_transfers` is the protocol's
//!   `issuer_tracks_private_bond_transfers` (protocol PR 4284) with this crate's bond faucet,
//!   whose send policy stands in for protocol PR 4283, and with the [`Tracker`] reading every
//!   block next to the test's own assertions.
//! - `ledgers_match_the_wallets_and_the_supply` runs a whole loan with a secondary sale and a
//!   seizure, and checks after every step that the ledgers the two authorities keep from the
//!   blocks alone equal the wallets' own balances, the stablecoin's supply and the bond's
//!   holder.

use anyhow::{Context, Result};
use drex_credit::faucets::{
    create_nft_faucet, create_stablecoin_faucet, is_burned, restricted_amounts, token_supply,
};
use drex_credit::issuer::{blocklist_note, confiscate_note, decrypt_block, mint_note};
use drex_credit::sale::BondSale;
use drex_credit::terms::{CreditTerms, same_details, sealed};
use drex_credit::tracker::{FUNGIBLE, NoteKind, Tracker, Whereabouts};
use miden_protocol::Word;
use miden_protocol::account::auth::AuthScheme;
use miden_protocol::account::{Account, AccountBuilder, AccountId, AccountType};
use miden_protocol::asset::{Asset, AssetAmount, AssetId, FungibleAsset};
use miden_protocol::crypto::ecdh::ecgfp5::SecretKey;
use miden_protocol::note::{Note, NoteAssets, NoteType, PartialNote};
use miden_protocol::testing::account_id::{
    ACCOUNT_ID_FEE_FAUCET, ACCOUNT_ID_PUBLIC_FUNGIBLE_FAUCET,
};
use miden_protocol::transaction::{ExecutedTransaction, RawOutputNote};
use miden_protocol::utils::serde::{Deserializable, Serializable};
use miden_standards::account::wallets::BasicWallet;
use miden_standards::note::config::BlocklistConfig;
use miden_standards::note::{EncryptedAssetsIssuerKey, NetworkNoteExt, P2idNote, TxFeeNote};
use miden_standards::tx_script::SendNotesTransactionScript;
use miden_testing::{AccountState, Auth, MockChain, MockChainBuilder, MockTransactionInput};
use rand::RngExt;

const VERIFICATION_BASE_FEE: u32 = 500;
const INITIAL_FEE_BALANCE: u64 = 1_000_000;

fn fee_faucet() -> AccountId {
    AccountId::try_from(ACCOUNT_ID_FEE_FAUCET).unwrap()
}

fn fee_asset() -> Asset {
    FungibleAsset::new(fee_faucet(), INITIAL_FEE_BALANCE)
        .unwrap()
        .into()
}

const AUTH: Auth = Auth::BasicAuth {
    auth_scheme: AuthScheme::Falcon512Eidos,
};

fn add_wallet(builder: &mut MockChainBuilder) -> Result<Account> {
    builder.add_existing_wallet_with_assets(AUTH, [fee_asset()])
}

/// Adds an existing private wallet. The chain holds only a commitment to its state, so the
/// caller keeps the returned account current with [`commit_private`].
fn add_private_wallet(
    builder: &mut MockChainBuilder,
    assets: impl IntoIterator<Item = Asset>,
) -> Result<Account> {
    let seed = builder.rng_mut().random();
    builder.add_account_from_builder(
        AUTH,
        AccountBuilder::new(seed)
            .account_type(AccountType::Private)
            .with_component(BasicWallet)
            .with_assets(assets),
        AccountState::Exists,
    )
}

fn commit(chain: &mut MockChain, tx: &ExecutedTransaction) -> Result<()> {
    chain.add_pending_executed_transaction(tx)?;
    chain.prove_next_block()?;
    Ok(())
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
    assert!(update.is_private());
    assert_eq!(update.final_state_commitment(), account.to_commitment());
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
    account: impl Into<MockTransactionInput>,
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

/// A wallet's transaction that creates `notes`. `foreign` are the faucets whose state the
/// transaction reads. Not committed.
async fn send(
    chain: &MockChain,
    sender: impl Into<MockTransactionInput>,
    interface: &Account,
    notes: &[Note],
    foreign: &[AccountId],
) -> Result<ExecutedTransaction> {
    let partial: Vec<_> = notes.iter().cloned().map(PartialNote::from).collect();
    let script = SendNotesTransactionScript::new(&interface.code_interface(), &partial)?;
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
        .await?)
}

/// A wallet's transaction that consumes `note`, whose details the wallet holds. `expected` are
/// the notes the consumed note's script creates. Not committed.
async fn consume(
    chain: &MockChain,
    account: impl Into<MockTransactionInput>,
    note: &Note,
    expected: Vec<Note>,
    foreign: &[AccountId],
) -> Result<ExecutedTransaction> {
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
        .await?)
}

/// A wallet's transaction that consumes the loan `note` of `terms`, a blinded payment: the
/// borrower opens the commitment in the note's storage.
async fn consume_loan(
    chain: &MockChain,
    account: impl Into<MockTransactionInput>,
    note: &Note,
    terms: &CreditTerms,
    foreign: &[AccountId],
) -> Result<ExecutedTransaction> {
    let foreign = foreign
        .iter()
        .map(|id| chain.get_foreign_account_inputs(*id))
        .collect::<Result<Vec<_>>>()?;
    let (key, value) = terms.loan_opening();
    Ok(chain
        .build_transaction(account)
        .authenticated_input_note(note.clone())
        .add_advice_map_entry(key, value)
        .foreign_accounts(foreign)
        .native_fee_auth_args()
        .build()?
        .execute()
        .await?)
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

/// The authority reads every block it has not read yet.
fn read(chain: &MockChain, tracker: &mut Tracker, key: &SecretKey) -> Result<()> {
    for block in &chain.proven_blocks()[tracker.next_block() as usize..] {
        tracker.read_block(block.header().block_num().as_u32(), block.body(), key)?;
    }
    // what the authority saves and loads across a restart is the same ledger
    assert_eq!(&Tracker::read_from_bytes(&tracker.to_bytes())?, tracker);
    Ok(())
}

// THE PROTOCOL'S TEST
// ================================================================================================

const PRINCIPAL: u64 = 1000;
const INTEREST_PERCENT: u8 = 5;

/// The originator tracks the bond while it changes hands privately between issuance and
/// repayment (the protocol's `issuer_tracks_private_bond_transfers`).
///
/// The NFT faucet's send policy attaches the details of every private note holding the bond
/// that an account other than the faucet creates, encrypted to the originator's public key. The
/// originator derives the issue note from the terms, but not the private note in which the
/// creditor transfers the bond to the other fund. It decrypts that note's attachment, so it
/// learns that the bond left the creditor, and computes the nullifier that appears on-chain once
/// the other fund takes the bond. The other fund then collects the repayment and returns the
/// bond to the faucet in the public BURN note.
///
/// As in the protocol's test, the parties' wallets are private and the stablecoin is an asset
/// without a policy. The network faucet executes without an encryption seed, as the network
/// transaction builder does.
#[tokio::test]
async fn originator_tracks_private_bond_transfers() -> Result<()> {
    let originator_secret_key = SecretKey::with_rng(&mut rand::rng());
    let stablecoin_faucet_id = AccountId::try_from(ACCOUNT_ID_PUBLIC_FUNGIBLE_FAUCET)?;
    let principal = AssetAmount::new(PRINCIPAL)?;
    let stablecoins = |amount: u64| -> Result<Asset> {
        Ok(FungibleAsset::new(stablecoin_faucet_id, amount)?.into())
    };

    let mut builder = MockChain::builder().verification_base_fee(VERIFICATION_BASE_FEE);
    let mut originator = add_private_wallet(&mut builder, [fee_asset()])?;
    let mut creditor = add_private_wallet(&mut builder, [fee_asset(), stablecoins(PRINCIPAL)?])?;
    let mut borrower = add_private_wallet(
        &mut builder,
        [
            fee_asset(),
            stablecoins(PRINCIPAL * u64::from(INTEREST_PERCENT) / 100)?,
        ],
    )?;
    let mut other_fund = add_private_wallet(&mut builder, [fee_asset()])?;
    let nft_faucet = create_nft_faucet(
        builder.rng_mut().random(),
        originator.id(),
        EncryptedAssetsIssuerKey::new(originator_secret_key.public_key()),
        fee_faucet(),
    )?;
    let nft_faucet_id = nft_faucet.id();
    let funding = builder.add_p2id_note(
        originator.id(),
        nft_faucet_id,
        &[fee_asset()],
        NoteType::Public,
    )?;
    let mut chain = builder.build()?;
    network_consume(&mut chain, nft_faucet, &funding).await?;

    let terms = CreditTerms {
        originator_id: originator.id(),
        nft_faucet_id,
        stablecoin_faucet_id,
        borrower_id: borrower.id(),
        creditor_id: creditor.id(),
        principal,
        interest_percent: INTEREST_PERCENT,
        salt: Word::from([1u32, 2, 3, 4]),
    };
    let bond = Asset::from(terms.bond());
    let item = terms.bond_commitment();
    let stablecoin_asset_id = AssetId::new_fungible(stablecoin_faucet_id);

    // the originator's ledger of the bond, read from the blocks with its key
    let mut tracker = Tracker::new(nft_faucet_id, 0);
    read(&chain, &mut tracker, &originator_secret_key)?;
    assert_eq!(tracker.whereabouts(item), Whereabouts::Unknown);

    // STEP 1: the network faucet mints the bond into the private issue note
    // --------------------------------------------------------------------------------------------

    let issue_note = terms.issue_note()?;
    let issue_nullifier = issue_note.nullifier();
    let mint_note = terms.mint_note(&issue_note)?;
    // the faucet's own note carries no attachment: the originator derives it from the terms
    tracker.expect(&issue_note);

    let tx = send(
        &chain,
        originator.clone(),
        &originator,
        std::slice::from_ref(&mint_note),
        &[nft_faucet_id],
    )
    .await?;
    commit_private(&mut chain, &mut originator, &tx)?;

    let tx = network_consume(&mut chain, nft_faucet_id, &mint_note).await?;
    let [issued_note] = non_fee_outputs(&tx)[..] else {
        anyhow::bail!("the faucet must create exactly the issue note");
    };
    assert_eq!(issued_note.id(), issue_note.id());
    assert!(issued_note.metadata().is_private());
    assert!(issued_note.attachments().is_empty());

    read(&chain, &mut tracker, &originator_secret_key)?;
    let Whereabouts::InNote(in_issue_note) = tracker.whereabouts(item) else {
        anyhow::bail!("the bond must be in the issue note");
    };
    assert_eq!(
        (in_issue_note.note, in_issue_note.sender, in_issue_note.kind),
        (issue_note.id(), nft_faucet_id, NoteKind::Swap)
    );
    assert_eq!(tracker.minted(item), 1);

    // STEP 2: the creditor consumes the issue note and the borrower the loan note
    // --------------------------------------------------------------------------------------------

    // Adding the bond to the vault invokes the faucet's asset callback, so the faucet is a
    // foreign account of this transaction.
    let tx = consume(
        &chain,
        creditor.clone(),
        &issue_note,
        vec![],
        &[nft_faucet_id],
    )
    .await?;
    commit_private(&mut chain, &mut creditor, &tx)?;

    // The terms name the creditor as the taker of the issue note. The block names the account
    // whose transaction revealed the note's nullifier, so the originator knows that the
    // creditor holds the bond. The creditor's own state confirms it.
    assert!(chain.is_note_consumed(&issue_nullifier));
    assert_eq!(creditor.vault().get(bond.id()), Some(bond));
    read(&chain, &mut tracker, &originator_secret_key)?;
    assert_eq!(tracker.whereabouts(item), Whereabouts::Held(creditor.id()));

    let [loan_note_header] = non_fee_outputs(&tx)[..] else {
        anyhow::bail!("filling the issue note must create exactly the loan note");
    };
    let loan_note = terms.loan_note(loan_note_header.metadata())?;
    let tx = consume_loan(&chain, borrower.clone(), &loan_note, &terms, &[]).await?;
    commit_private(&mut chain, &mut borrower, &tx)?;

    // STEP 3: the creditor transfers the bond to the other fund in a private P2ID note
    // --------------------------------------------------------------------------------------------

    let transfer_note: Note = P2idNote::builder()
        .sender(creditor.id())
        .target(other_fund.id())
        .assets([bond])
        .note_type(NoteType::Private)
        .serial_number(rand::rng().random())
        .build()?
        .into();
    // The faucet's send policy encrypts the details of the note, so the transaction provides
    // them by expecting the note.
    let tx = send(
        &chain,
        creditor.clone(),
        &creditor,
        std::slice::from_ref(&transfer_note),
        &[nft_faucet_id],
    )
    .await?;
    // the creditor shares the note as the transaction created it, i.e. with the attachment,
    // with the other fund off-chain
    let [RawOutputNote::Full(transfer_note)] = non_fee_outputs(&tx)[..] else {
        anyhow::bail!("the transaction must create exactly the full transfer note");
    };
    let transfer_note = transfer_note.clone();
    assert_eq!(transfer_note.attachments().num_attachments(), 1);
    commit_private(&mut chain, &mut creditor, &tx)?;

    // STEP 4: the originator decrypts the transfer note in the new block
    // --------------------------------------------------------------------------------------------

    // Anyone sees in the block that the creditor created a private note, but not what it
    // holds. The originator decrypts the attachment: it learns that the note holds the bond,
    // and computes the nullifier that consuming the note will reveal.
    let decrypted = decrypt_block(chain.latest_block().body(), &originator_secret_key);
    let [(transfer_on_chain, transfer_details)] = &decrypted[..] else {
        anyhow::bail!("the originator must decrypt exactly the transfer note");
    };
    assert_eq!(transfer_on_chain.metadata().sender(), creditor.id());
    assert_eq!(transfer_details.assets(), &NoteAssets::new(vec![bond])?);
    let transfer_nullifier = transfer_details.nullifier(transfer_on_chain.metadata());
    assert_eq!(transfer_nullifier, transfer_note.nullifier());
    assert!(chain.is_note_unspent(&transfer_nullifier));
    // another key reads nothing
    let other_key = SecretKey::with_rng(&mut rand::rng());
    assert!(decrypt_block(chain.latest_block().body(), &other_key).is_empty());

    // The ledger says the same. The other fund has had no transaction, so the originator names
    // the note's recipient only because it was told of that account.
    read(&chain, &mut tracker, &originator_secret_key)?;
    let Whereabouts::InNote(in_transfer) = tracker.whereabouts(item) else {
        anyhow::bail!("the bond must be in the transfer note");
    };
    assert_eq!(
        (in_transfer.sender, in_transfer.kind, in_transfer.target),
        (creditor.id(), NoteKind::P2id, None)
    );
    tracker.know(other_fund.id());
    let Whereabouts::InNote(in_transfer) = tracker.whereabouts(item) else {
        anyhow::bail!("the bond must be in the transfer note");
    };
    assert_eq!(in_transfer.target, Some(other_fund.id()));
    assert_eq!(tracker.balance(creditor.id(), item), 0);
    assert_eq!(tracker.in_transit_to(other_fund.id(), item), 1);

    // STEP 5: the other fund consumes the transfer note, revealing its nullifier
    // --------------------------------------------------------------------------------------------

    let tx = consume(
        &chain,
        other_fund.clone(),
        &transfer_note,
        vec![],
        &[nft_faucet_id],
    )
    .await?;
    commit_private(&mut chain, &mut other_fund, &tx)?;

    // the originator sees on-chain that the next holder took the bond
    assert!(chain.is_note_consumed(&transfer_nullifier));
    assert_eq!(other_fund.vault().get(bond.id()), Some(bond));
    read(&chain, &mut tracker, &originator_secret_key)?;
    assert_eq!(
        tracker.whereabouts(item),
        Whereabouts::Held(other_fund.id())
    );

    // STEP 6: the borrower repays the loan with the private repayment SWAP note
    // --------------------------------------------------------------------------------------------

    let repayment_note = terms.repayment_note()?;
    let tx = send(
        &chain,
        borrower.clone(),
        &borrower,
        std::slice::from_ref(&repayment_note),
        &[nft_faucet_id],
    )
    .await?;
    commit_private(&mut chain, &mut borrower, &tx)?;

    // STEP 7: the other fund fills the repayment note, returning the bond in the public BURN note
    // --------------------------------------------------------------------------------------------

    // Creating the BURN network note asks the faucet for its fee and invokes its send policy,
    // so the faucet is a foreign account of this transaction.
    let tx = consume(
        &chain,
        other_fund.clone(),
        &repayment_note,
        vec![],
        &[nft_faucet_id],
    )
    .await?;
    commit_private(&mut chain, &mut other_fund, &tx)?;
    assert_eq!(other_fund.vault().get(bond.id()), None);
    assert_eq!(
        other_fund.vault().get_balance(stablecoin_asset_id)?,
        terms.repayment_amount()?
    );

    // the BURN note is public, so the policy adds no attachment and anyone sees the bond return
    let [RawOutputNote::Full(burn_note)] = non_fee_outputs(&tx)[..] else {
        anyhow::bail!("filling the repayment note must create exactly the full BURN note");
    };
    let burn_note = burn_note.clone();
    assert_eq!(burn_note.metadata().sender(), other_fund.id());
    assert_eq!(burn_note.assets(), &NoteAssets::new(vec![bond])?);
    assert_eq!(burn_note.attachments(), terms.burn_note()?.attachments());
    read(&chain, &mut tracker, &originator_secret_key)?;
    let Whereabouts::InNote(returning) = tracker.whereabouts(item) else {
        anyhow::bail!("the bond must be in the BURN note");
    };
    assert_eq!(
        (returning.sender, returning.kind, returning.target),
        (other_fund.id(), NoteKind::Burn, Some(nft_faucet_id))
    );

    // STEP 8: the network faucet consumes the BURN note
    // --------------------------------------------------------------------------------------------

    network_consume(&mut chain, nft_faucet_id, &burn_note).await?;
    assert!(is_burned(
        chain.committed_account(nft_faucet_id)?,
        terms.bond_commitment()
    )?);
    read(&chain, &mut tracker, &originator_secret_key)?;
    assert_eq!(tracker.whereabouts(item), Whereabouts::Burned);
    assert_eq!((tracker.minted(item), tracker.burned(item)), (1, 1));
    assert_eq!(tracker.held(item), 0);
    assert!(tracker.in_transit().is_empty());
    // every account's transactions since the loan: issue, transfer and BURN notes moved the bond
    let moved: Vec<_> = tracker
        .consumed()
        .map(|movement| (movement.sender, movement.consumed.map(|(_, by)| by)))
        .collect();
    assert_eq!(
        moved,
        vec![
            (nft_faucet_id, Some(creditor.id())),
            (creditor.id(), Some(other_fund.id())),
            (other_fund.id(), Some(nft_faucet_id)),
        ]
    );
    Ok(())
}

// THE LEDGERS OF BOTH AUTHORITIES
// ================================================================================================

struct Stablecoin {
    faucet_id: AccountId,
    issuer_id: AccountId,
    secret_key: SecretKey,
}

impl Stablecoin {
    fn asset(&self, amount: u64) -> Result<FungibleAsset> {
        Ok(FungibleAsset::new(self.faucet_id, amount)?)
    }

    /// The issuer sends a note to the faucet from its wallet and the network executes it.
    async fn issuer_note(&self, chain: &mut MockChain, note: &Note) -> Result<ExecutedTransaction> {
        assert!(note.is_network_note());
        let issuer = chain.committed_account(self.issuer_id)?.clone();
        let tx = send(
            chain,
            self.issuer_id,
            &issuer,
            std::slice::from_ref(note),
            &[self.faucet_id],
        )
        .await?;
        commit(chain, &tx)?;
        network_consume(chain, self.faucet_id, note).await
    }

    /// The issuer has the faucet mint `amount` into a public P2ID note for `target`.
    async fn mint(&self, chain: &mut MockChain, target: AccountId, amount: u64) -> Result<Note> {
        let (mint, p2id) = mint_note(
            self.issuer_id,
            self.faucet_id,
            target,
            AssetAmount::new(amount)?,
            rand::rng().random(),
            rand::rng().random(),
        )?;
        self.issuer_note(chain, &mint).await?;
        Ok(p2id)
    }
}

/// A wallet's committed transaction that creates `note`, returned as the chain recorded it.
async fn pay(
    chain: &mut MockChain,
    sender: AccountId,
    note: &Note,
    foreign: &[AccountId],
) -> Result<Note> {
    let account = chain.committed_account(sender)?.clone();
    let tx = send(chain, sender, &account, std::slice::from_ref(note), foreign).await?;
    commit(chain, &tx)?;
    sealed_by(note, &tx)
}

/// A wallet's committed transaction that consumes `note`.
async fn take(
    chain: &mut MockChain,
    account: AccountId,
    note: &Note,
    expected: Vec<Note>,
    foreign: &[AccountId],
) -> Result<ExecutedTransaction> {
    let tx = consume(chain, account, note, expected, foreign).await?;
    commit(chain, &tx)?;
    Ok(tx)
}

/// Both authorities and the accounts whose wallets their ledgers are compared with.
struct Books {
    stablecoin: Stablecoin,
    money: Tracker,
    nft_faucet_id: AccountId,
    originator_key: SecretKey,
    bonds: Tracker,
    wallets: Vec<AccountId>,
}

impl Books {
    /// Both authorities read the new blocks. Then, for the stablecoin: the ledger's balance of
    /// every wallet is the wallet's own, the notes nobody consumed hold `in_transit`, and what
    /// the ledger accounts for, less what the faucet records as confiscated, is the supply.
    fn check(&mut self, chain: &MockChain, what: &str, in_transit: u64) -> Result<()> {
        read(chain, &mut self.money, &self.stablecoin.secret_key)?;
        read(chain, &mut self.bonds, &self.originator_key)?;
        let faucet = chain.committed_account(self.stablecoin.faucet_id)?;
        let asset_id = AssetId::new_fungible(self.stablecoin.faucet_id);
        let mut confiscated = 0;
        for wallet in &self.wallets {
            let own = chain
                .committed_account(*wallet)?
                .vault()
                .get_balance(asset_id)?;
            assert_eq!(
                self.money.balance(*wallet, FUNGIBLE),
                own.as_u64() as i64,
                "{what}: the ledger's balance of {wallet} differs from the wallet's own"
            );
            confiscated += restricted_amounts(faucet, *wallet)?.1.as_u64();
        }
        assert_eq!(
            self.money.in_transit_amount(FUNGIBLE),
            in_transit,
            "{what}: in transit"
        );
        // nobody outside the compared wallets holds anything
        let held: i64 = self
            .wallets
            .iter()
            .map(|w| self.money.balance(*w, FUNGIBLE))
            .sum();
        assert_eq!(
            self.money.held(FUNGIBLE),
            held,
            "{what}: held outside the wallets"
        );
        assert_eq!(
            held as u64 + in_transit - confiscated,
            token_supply(faucet)?.as_u64(),
            "{what}: the ledger does not add up to the token supply"
        );
        Ok(())
    }

    /// The bond is in `holder`'s vault, by the originator's ledger and by the vault itself.
    fn bond_held_by(
        &self,
        chain: &MockChain,
        terms: &CreditTerms,
        holder: AccountId,
    ) -> Result<()> {
        let bond = Asset::from(terms.bond());
        assert_eq!(
            self.bonds.whereabouts(terms.bond_commitment()),
            Whereabouts::Held(holder)
        );
        for wallet in &self.wallets {
            let holds = chain
                .committed_account(*wallet)?
                .vault()
                .get(bond.id())
                .is_some();
            assert_eq!(holds, *wallet == holder);
        }
        Ok(())
    }

    /// The bond is in a note of this kind that `sender` created and nobody consumed.
    fn bond_in_note(&self, terms: &CreditTerms, sender: AccountId, kind: NoteKind) {
        let Whereabouts::InNote(note) = self.bonds.whereabouts(terms.bond_commitment()) else {
            panic!("the bond must be in a note");
        };
        assert_eq!((note.sender, note.kind), (sender, kind));
    }
}

/// A loan with a secondary sale and a seizure, with the stablecoin and the bond faucet of the
/// real network. After every step, the ledger each authority keeps from the blocks and its key
/// alone equals what the wallets hold.
#[tokio::test]
async fn ledgers_match_the_wallets_and_the_supply() -> Result<()> {
    let mut builder = MockChain::builder().verification_base_fee(VERIFICATION_BASE_FEE);
    let issuer = add_wallet(&mut builder)?.id();
    let secret_key = SecretKey::with_rng(&mut rand::rng());
    let stablecoin_faucet = create_stablecoin_faucet(
        builder.rng_mut().random(),
        issuer,
        EncryptedAssetsIssuerKey::new(secret_key.public_key()),
        fee_faucet(),
    )?;
    let stablecoin = Stablecoin {
        faucet_id: stablecoin_faucet.id(),
        issuer_id: issuer,
        secret_key,
    };
    let stablecoin_funding = builder.add_p2id_note(
        issuer,
        stablecoin.faucet_id,
        &[fee_asset()],
        NoteType::Public,
    )?;
    let originator = add_wallet(&mut builder)?.id();
    let creditor = add_wallet(&mut builder)?.id();
    let investor = add_wallet(&mut builder)?.id();
    let borrower = add_wallet(&mut builder)?.id();
    let holder = add_wallet(&mut builder)?.id();
    let recovery = add_wallet(&mut builder)?.id();
    let originator_key = SecretKey::with_rng(&mut rand::rng());
    let nft_faucet = create_nft_faucet(
        builder.rng_mut().random(),
        originator,
        EncryptedAssetsIssuerKey::new(originator_key.public_key()),
        fee_faucet(),
    )?;
    let nft_faucet_id = nft_faucet.id();
    let nft_funding =
        builder.add_p2id_note(originator, nft_faucet_id, &[fee_asset()], NoteType::Public)?;
    let mut chain = builder.build()?;
    network_consume(&mut chain, stablecoin_faucet, &stablecoin_funding).await?;
    network_consume(&mut chain, nft_faucet, &nft_funding).await?;

    let money_faucet = stablecoin.faucet_id;
    let both = [money_faucet, nft_faucet_id];
    let wallets = vec![creditor, investor, borrower, holder, recovery];
    let mut books = Books {
        money: Tracker::new(money_faucet, 0),
        stablecoin,
        nft_faucet_id,
        originator_key,
        bonds: Tracker::new(nft_faucet_id, 0),
        wallets: wallets.clone(),
    };
    // the issuer knows its customers' accounts
    for wallet in wallets {
        books.money.know(wallet);
    }
    books.check(&chain, "nothing minted", 0)?;

    // MINTS: a minted amount is in transit to its target until the target claims it
    // --------------------------------------------------------------------------------------------

    let mut minted = Vec::new();
    for (target, amount) in [
        (creditor, 1000),
        (investor, 505),
        (borrower, 50),
        (holder, 500),
    ] {
        minted.push((
            target,
            books.stablecoin.mint(&mut chain, target, amount).await?,
        ));
    }
    books.check(&chain, "minted, not claimed", 2055)?;
    assert_eq!(books.money.in_transit_to(holder, FUNGIBLE), 500);
    assert_eq!(books.money.minted(FUNGIBLE), 2055);
    for (target, note) in &minted {
        take(&mut chain, *target, note, vec![], &[money_faucet]).await?;
    }
    books.check(&chain, "claimed", 0)?;

    // THE LOAN
    // --------------------------------------------------------------------------------------------

    let terms = CreditTerms {
        originator_id: originator,
        nft_faucet_id,
        stablecoin_faucet_id: money_faucet,
        borrower_id: borrower,
        creditor_id: creditor,
        principal: AssetAmount::new(1000)?,
        interest_percent: 5,
        salt: Word::from([5u32, 6, 7, 8]),
    };
    let item = terms.bond_commitment();
    let issue_note = terms.issue_note()?;
    let mint = terms.mint_note(&issue_note)?;
    books.bonds.expect(&issue_note);
    let account = chain.committed_account(originator)?.clone();
    let tx = send(
        &chain,
        originator,
        &account,
        std::slice::from_ref(&mint),
        &[nft_faucet_id],
    )
    .await?;
    commit(&mut chain, &tx)?;
    network_consume(&mut chain, nft_faucet_id, &mint).await?;
    books.check(&chain, "bond issued", 0)?;
    books.bond_in_note(&terms, nft_faucet_id, NoteKind::Swap);

    // the creditor funds the loan: the principal is in transit to the borrower
    let expected_loan = terms.expected_loan_note()?;
    let tx = take(
        &mut chain,
        creditor,
        &issue_note,
        vec![expected_loan.clone()],
        &both,
    )
    .await?;
    let loan = sealed_by(&expected_loan, &tx)?;
    books.check(&chain, "loan funded", 1000)?;
    books.bond_held_by(&chain, &terms, creditor)?;
    // The loan note is a payment to a RECIPIENT that names no account, not even to the issuer:
    // its storage is a commitment to the target under a blinding. The issuer sees the amount
    // in transit and learns the borrower when the borrower consumes the note.
    assert_eq!(books.money.in_transit_to(borrower, FUNGIBLE), 0);
    let [in_loan_note] = books.money.in_transit()[..] else {
        anyhow::bail!("exactly the loan note must be in transit");
    };
    assert_eq!(
        (
            in_loan_note.kind,
            in_loan_note.target,
            in_loan_note.amount()
        ),
        (NoteKind::BlindedPayment, None, 1000)
    );
    let tx = consume_loan(&chain, borrower, &loan, &terms, &[money_faucet]).await?;
    commit(&mut chain, &tx)?;
    books.check(&chain, "loan taken", 0)?;
    assert_eq!(books.money.balance(borrower, FUNGIBLE), 1050);
    let taken = books
        .money
        .consumed()
        .last()
        .context("the loan note was consumed")?;
    assert_eq!(taken.consumed.map(|(_, account)| account), Some(borrower));

    // THE SECONDARY SALE: the bond moves in a private SWAP note the originator did not derive
    // --------------------------------------------------------------------------------------------

    let sale = BondSale {
        seller_id: creditor,
        buyer_id: investor,
        bond: terms.bond(),
        stablecoin_faucet_id: money_faucet,
        price: AssetAmount::new(505)?,
        salt: Word::from([9u32, 9, 9, 9]),
    };
    let derived = sale.sale_note()?;
    let sale_note = pay(&mut chain, creditor, &derived, &[nft_faucet_id]).await?;
    // the bond faucet's policy sealed the note, so its ID is known only now
    assert_eq!(sale_note.attachments().num_attachments(), 1);
    assert_ne!(sale_note.id(), derived.id());
    books.check(&chain, "bond offered", 0)?;
    books.bond_in_note(&terms, creditor, NoteKind::Swap);
    // the stablecoin's issuer cannot open the note that holds the bond, nor the originator the
    // notes that hold stablecoins
    assert!(decrypt_block(chain.latest_block().body(), &books.stablecoin.secret_key).is_empty());
    assert!(books.money.private_notes().1 > 0 && books.bonds.private_notes().1 > 0);

    let expected_payment = sale.expected_payment_note()?;
    let tx = take(
        &mut chain,
        investor,
        &sale_note,
        vec![expected_payment.clone()],
        &both,
    )
    .await?;
    let payment = sealed_by(&expected_payment, &tx)?;
    books.check(&chain, "bond bought", 505)?;
    books.bond_held_by(&chain, &terms, investor)?;
    assert_eq!(books.money.in_transit_to(creditor, FUNGIBLE), 505);
    take(&mut chain, creditor, &payment, vec![], &[money_faucet]).await?;
    books.check(&chain, "price claimed", 0)?;

    // REPAYMENT AND BURN
    // --------------------------------------------------------------------------------------------

    let repayment = pay(
        &mut chain,
        borrower,
        &terms.repayment_note()?,
        &[money_faucet],
    )
    .await?;
    // a SWAP note names no recipient: whoever holds the bond takes it
    books.check(&chain, "repaid", 1050)?;
    let offer = books.money.in_transit()[0];
    assert_eq!(
        (offer.sender, offer.kind, offer.target),
        (borrower, NoteKind::Swap, None)
    );

    let burn = terms.burn_note_by(investor)?;
    take(&mut chain, investor, &repayment, vec![burn.clone()], &both).await?;
    books.check(&chain, "repayment collected", 0)?;
    books.bond_in_note(&terms, investor, NoteKind::Burn);
    network_consume(&mut chain, nft_faucet_id, &burn).await?;
    books.check(&chain, "bond burned", 0)?;
    assert_eq!(books.bonds.whereabouts(item), Whereabouts::Burned);
    assert!(is_burned(
        chain.committed_account(books.nft_faucet_id)?,
        item
    )?);
    assert_eq!(
        [creditor, investor, borrower].map(|wallet| books.money.balance(wallet, FUNGIBLE)),
        [505, 1050, 0]
    );

    // THE SEIZURE: a confiscated amount stays in the holder's vault and leaves the supply
    // --------------------------------------------------------------------------------------------

    let (issuer_id, faucet_id) = (books.stablecoin.issuer_id, money_faucet);
    let block = blocklist_note(
        issuer_id,
        faucet_id,
        BlocklistConfig::BlockAccount { account: holder },
        rand::rng().random(),
    )?;
    books.stablecoin.issuer_note(&mut chain, &block).await?;
    let confiscate = confiscate_note(
        issuer_id,
        faucet_id,
        holder,
        AssetAmount::new(300)?,
        rand::rng().random(),
    )?;
    books
        .stablecoin
        .issuer_note(&mut chain, &confiscate)
        .await?;
    books.check(&chain, "confiscated", 0)?;
    assert_eq!(books.money.balance(holder, FUNGIBLE), 500);

    let reminted = books.stablecoin.mint(&mut chain, recovery, 300).await?;
    books.check(&chain, "re-minted, not claimed", 300)?;
    take(&mut chain, recovery, &reminted, vec![], &[money_faucet]).await?;
    books.check(&chain, "re-mint claimed", 0)?;
    assert_eq!(books.money.balance(recovery, FUNGIBLE), 300);

    let unblock = blocklist_note(
        issuer_id,
        faucet_id,
        BlocklistConfig::UnblockAccount { account: holder },
        rand::rng().random(),
    )?;
    books.stablecoin.issuer_note(&mut chain, &unblock).await?;
    // the holder pays an account the issuer has never seen: the amount stays in transit, to
    // nobody the issuer can name
    let outside = add_private_wallet(&mut MockChain::builder(), [])?.id();
    let note: Note = P2idNote::builder()
        .sender(holder)
        .target(outside)
        .assets(vec![books.stablecoin.asset(200)?])
        .note_type(NoteType::Private)
        .serial_number(rand::rng().random())
        .build()?
        .into();
    pay(&mut chain, holder, &note, &[money_faucet]).await?;
    books.check(&chain, "holder paid an outside account", 200)?;
    let unnamed = books.money.in_transit()[0];
    assert_eq!(
        (unnamed.sender, unnamed.kind, unnamed.target),
        (holder, NoteKind::P2id, None)
    );
    assert_eq!(books.money.balance(holder, FUNGIBLE), 300);
    Ok(())
}
