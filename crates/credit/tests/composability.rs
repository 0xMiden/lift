//! The bond as collateral in another account, on the protocol's in-process chain.
//!
//! A fund that holds a bond pledges it to a lending pool, which is no party to the loan the bond
//! stands for. The fund either redeems the bond before the deadline, or it defaults and the pool
//! sells the bond. Every party's account is private, except the pool whose rules are its code,
//! which is a public network account. The tests check three things throughout:
//! the originator's ledger names the bond's holder, the stablecoin authority's ledger matches
//! every wallet and the supply, and the authority's controls bind the pool as they bind any
//! holder.
//!
//! - `a_bond_is_pledged_redeemed_and_liquidated`: the cycle with the faucet the demo uses. The
//!   pool is a wallet whose operator follows the rules. Deposit, redemption and liquidation are
//!   each one SWAP note (see [`drex_credit::sale`]), so each is atomic.
//! - `the_pool_releases_a_bond_only_by_its_rules`: the pool's rules as the pool's code (see
//!   [`pool`]). The pool is a network account without a key or an operator: the network executes
//!   the notes addressed to it, and a bond leaves it no other way.
//! - `an_unfilled_pledge_binds_the_lender_and_returns_to_the_depositor`: what that pool does not
//!   lend against, and how the depositor takes an unfilled pledge back.
//! - `only_listed_accounts_take_the_bond`: the same faucet with the protocol's allowlist as the
//!   bond's receive policy. An account the originator has not listed cannot take the bond.

mod support;

use support::allowlist::{allowlist_script, create_allowlisted_scd_faucet, is_allowed};

use anyhow::{Context, Result};
use drex_credit::faucets::{
    bond_status, create_scd_faucet, create_stablecoin_faucet, restricted_amounts, token_supply,
};
use drex_credit::issuance::{Offer, Proposal, burn_note};
use drex_credit::issuer::{blocklist_note, decrypt_block, mint_note, supply_restriction_note};
use drex_credit::pool::{self, Deal, Pledge, PoolTerms, Release};
use drex_credit::sale::BondSale;
use drex_credit::terms::{same_details, sealed};
use drex_credit::tracker::{FUNGIBLE, NoteKind, Tracker, Whereabouts};
use miden_protocol::Word;
use miden_protocol::account::auth::{AuthScheme, AuthSecretKey};
use miden_protocol::account::{Account, AccountBuilder, AccountId, AccountType};
use miden_protocol::asset::{Asset, AssetAmount, AssetId, FungibleAsset, NonFungibleAsset};
use miden_protocol::block::BlockNumber;
use miden_protocol::crypto::ecdh::ecgfp5::SecretKey;
use miden_protocol::errors::MasmError;
use miden_protocol::errors::tx_kernel::{
    ERR_VAULT_FUNGIBLE_ASSET_AMOUNT_LESS_THAN_AMOUNT_TO_WITHDRAW,
    ERR_VAULT_NON_FUNGIBLE_ASSET_TO_REMOVE_NOT_FOUND,
};
use miden_protocol::note::{Note, NoteAssets, NoteTag, NoteType, PartialNote};
use miden_protocol::testing::account_id::ACCOUNT_ID_FEE_FAUCET;
use miden_protocol::transaction::{
    ExecutedTransaction, OutputNote, RawOutputNote, TransactionScript,
};
use miden_protocol::utils::serde::{Deserializable, Serializable};
use miden_standards::account::auth::Approver;
use miden_standards::account::wallets::BasicWallet;
use miden_standards::code_builder::CodeBuilder;
use miden_standards::errors::standards::{
    ERR_ACCOUNT_IS_BLOCKED, ERR_ACCOUNT_IS_NOT_ALLOWED,
    ERR_NOTE_ACTIVE_ACCOUNT_IS_NOT_TARGET_ACCOUNT,
    ERR_SUPPLY_RESTRICTION_TRANSFER_EXCEEDS_UNRESTRICTED_BALANCE,
    ERR_TX_SCRIPT_ALLOWLIST_TX_SCRIPT_NOT_ALLOWED,
};
use miden_standards::note::config::{BlocklistConfig, SupplyRestrictionConfig};
use miden_standards::note::{
    EncryptedAssetsIssuerKey, NetworkNoteExt, P2idNoteStorage, SwapNote, TxFeeNote,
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

/// The loan the bond stands for: the fund pays the principal and whoever holds the bond
/// collects the repayment.
const PRINCIPAL: u64 = 1000;
const INTEREST: u64 = 50;
const REPAYMENT: u64 = PRINCIPAL + INTEREST;
/// What the pool lends against the bond, and what the fund pays to redeem it.
const LOAN: u64 = 800;
const REDEMPTION: u64 = LOAN + 8;
/// What the buyer pays for the bond of a fund that defaulted.
const PRICE: u64 = 900;
/// How many blocks after the deposit the fund has to redeem the bond.
const TERM: u32 = 60;
/// The terms of the pool whose rules are its code: the blocks the fund has to redeem a bond, the
/// pool's fee in basis points and the most it lends against one bond.
const POOL_TERM: u32 = 20;
const POOL_FEE: u16 = 200;
const POOL_MAX_LOAN: u32 = 900;
/// The cycles the node's network transaction builder allows a transaction by default.
const NETWORK_TX_CYCLES: usize = 1 << 19;
/// What takes a bond out of that pool: the loan and 2 %.
const POOL_REDEMPTION: u64 = LOAN + LOAN * POOL_FEE as u64 / 10_000;

const AUTH: Auth = Auth::BasicAuth {
    auth_scheme: AuthScheme::Falcon512Eidos,
};

type Attempt = Result<ExecutedTransaction, TransactionExecutorError>;

fn fee_faucet() -> AccountId {
    AccountId::try_from(ACCOUNT_ID_FEE_FAUCET).unwrap()
}

fn fee_asset() -> Asset {
    FungibleAsset::new(fee_faucet(), INITIAL_FEE_BALANCE)
        .unwrap()
        .into()
}

/// A non-fungible asset that the bond faucet did not issue.
fn foreign_nft() -> Asset {
    NonFungibleAsset::mock(&[7; 4])
}

/// Adds an existing private wallet that holds the fee asset and `assets`. The chain holds only
/// a commitment to its state, so its owner keeps the returned account current (see
/// [`World::commit`]).
fn add_private_wallet(builder: &mut MockChainBuilder, assets: &[Asset]) -> Result<Account> {
    let seed = builder.rng_mut().random();
    builder.add_account_from_builder(
        AUTH,
        AccountBuilder::new(seed)
            .account_type(AccountType::Private)
            .with_component(BasicWallet)
            .with_assets(assets.iter().copied().chain([fee_asset()])),
        AccountState::Exists,
    )
}

/// The executor refused the transaction because code that is not the account's asked the
/// kernel to act on the account: to take an asset out of its vault, or to create a note.
///
/// The kernel answers such a request only to a procedure of the account's code. The executor's
/// host looks the calling procedure up for the kernel, does not find it, and stops there. The
/// kernel's own check behind it is `ERR_ACCOUNT_PROC_NOT_PART_OF_ACCOUNT_CODE`.
fn assert_not_account_code(result: Attempt) {
    let Err(TransactionExecutorError::TransactionProgramExecutionFailed(error)) = result else {
        panic!(
            "the transaction must fail in the kernel: {:?}",
            result.map(|_| "it executed")
        );
    };
    let mut causes = vec![error.to_string()];
    let mut source = std::error::Error::source(&error);
    while let Some(cause) = source {
        causes.push(cause.to_string());
        source = cause.source();
    }
    let report = causes.join(": ");
    assert!(
        report.contains("push_procedure_index")
            && report.contains("is not in the account procedure index map"),
        "refused for another reason: {report}"
    );
}

fn non_fee_outputs(tx: &ExecutedTransaction) -> Vec<&RawOutputNote> {
    tx.output_notes()
        .iter()
        .filter(|note| note.metadata().tag() != TxFeeNote::TAG)
        .collect()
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

/// Runs a test on a thread of its own. The future of a test with many steps needs more stack in
/// a debug build than a test thread has.
fn on_large_stack<F>(test: fn() -> F) -> Result<()>
where
    F: Future<Output = Result<()>> + 'static,
{
    std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(test())
        })?
        .join()
        .map_err(|_| anyhow::anyhow!("the test panicked"))?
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

/// The parties. Their accounts are private, except the pool whose rules are its code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Who {
    Borrower,
    /// Funds the loans and pledges the bonds.
    Fund,
    /// Lends against a bond. No party to the loan the bond stands for.
    Pool,
    /// Buys the bond of a fund that defaulted.
    Buyer,
    /// Another lender, which the originator has not vetted.
    Other,
}
use Who::{Borrower, Buyer, Fund, Other, Pool};

const PARTIES: [Who; 5] = [Borrower, Fund, Pool, Buyer, Other];

/// One issued bond and the loan it stands for.
struct Loan {
    terms: Proposal,
    bond: NonFungibleAsset,
    /// The borrower's repayment note, on-chain since the issuance. Whoever holds the bond takes
    /// it.
    repayment: Note,
}

/// An offer of a bond for stablecoins, as the seller posted it.
struct Trade {
    seller: Who,
    buyer: Who,
    sale: BondSale,
    listing: Note,
}

/// What a refused transaction must leave as it was.
#[derive(Debug, PartialEq)]
struct Snapshot {
    tip: BlockNumber,
    /// The state commitments of the private accounts and of both faucets.
    states: Vec<Word>,
    cash: Vec<u64>,
    /// Which party holds each bond in its vault, if any.
    holders: Vec<Option<Who>>,
    spent: Vec<bool>,
}

/// The chain, both authorities with the ledgers they keep from the blocks, and the parties'
/// own copies of their private accounts. The copy of a network pool is its public state.
struct World {
    chain: MockChain,
    cash: AccountId,
    issuer: AccountId,
    issuer_key: SecretKey,
    /// The stablecoin authority's ledger.
    money: Tracker,
    scd: AccountId,
    signing: AuthSecretKey,
    tracking: SecretKey,
    /// The originator's ledger of its bonds.
    bonds: Tracker,
    accounts: Vec<Account>,
    /// The pool, if it is a network account: nobody holds a key for it, and the network executes
    /// its transactions.
    network_pool: Option<AccountId>,
}

impl World {
    /// With `listed`, the bond faucet has the allowlist as its receive policy and starts with
    /// these parties on it. With the pool in `coded_pools`, it is a network account whose rules
    /// are its code (see [`pool`]), which lends the stablecoin against the bonds of the faucet.
    async fn new(listed: Option<&[Who]>, coded_pools: &[Who]) -> Result<Self> {
        assert!(coded_pools.iter().all(|who| *who == Pool));
        let coded_pool = coded_pools.contains(&Pool);
        let mut builder = MockChain::builder().verification_base_fee(VERIFICATION_BASE_FEE);
        let issuer = builder
            .add_existing_wallet_with_assets(AUTH, [fee_asset()])?
            .id();
        let issuer_key = SecretKey::with_rng(&mut rand::rng());
        let cash_faucet = create_stablecoin_faucet(
            builder.rng_mut().random(),
            issuer,
            EncryptedAssetsIssuerKey::new(issuer_key.public_key()),
            fee_faucet(),
        )?;
        let cash = cash_faucet.id();
        let funding = builder.add_p2id_note(issuer, cash, &[fee_asset()], NoteType::Public)?;
        // With a coded pool, the fund also holds an asset the pool must not take as collateral.
        let stray = [foreign_nft()];
        let mut accounts = PARTIES
            .iter()
            .map(|who| {
                let assets: &[Asset] = if coded_pool && *who == Fund {
                    &stray
                } else {
                    &[]
                };
                add_private_wallet(&mut builder, assets)
            })
            .collect::<Result<Vec<_>>>()?;

        let signing = AuthSecretKey::new_falcon512_eidos();
        let tracking = SecretKey::with_rng(&mut rand::rng());
        let approver = Approver::from(&signing.public_key());
        let tracking_key = EncryptedAssetsIssuerKey::new(tracking.public_key());
        let mut faucet = match listed {
            None => create_scd_faucet(rand::random(), approver, tracking_key)?,
            Some(listed) => create_allowlisted_scd_faucet(
                rand::random(),
                approver,
                tracking_key,
                listed.iter().map(|who| accounts[*who as usize].id()),
            )?,
        };
        faucet.set_nonce(1u32.into())?;
        faucet.vault_mut().add_asset(fee_asset())?;
        let scd = faucet.id();
        builder.add_account(faucet)?;

        // The pool is a new account, which nobody signs for. Anyone funds it with the fee asset
        // in a public P2ID note.
        let coded_pool = if coded_pool {
            let terms = PoolTerms {
                stablecoin_faucet_id: cash,
                collateral_faucet_id: scd,
                term: POOL_TERM,
                fee: POOL_FEE,
                max_loan: POOL_MAX_LOAN,
            };
            let account = pool::create_pool(builder.rng_mut().random(), terms, fee_faucet())?;
            assert_eq!(PoolTerms::of(&account)?, terms);
            let funding =
                builder.add_p2id_note(issuer, account.id(), &[fee_asset()], NoteType::Public)?;
            Some((account, funding))
        } else {
            None
        };

        let mut chain = builder.build()?;
        // the network deploys the stablecoin faucet by consuming its funding note
        let tx = chain
            .build_transaction(cash_faucet)
            .authenticated_input_note(funding.id())
            .ies_seal_seed(None)
            .build()?
            .execute()
            .await?;
        chain.add_pending_executed_transaction(&tx)?;
        chain.prove_next_block()?;
        // and the pool in the same way: its first transaction consumes its funding note
        let mut network_pool = None;
        if let Some((account, funding)) = coded_pool {
            let id = account.id();
            let tx = chain
                .build_transaction(account)
                .authenticated_input_note(funding.id())
                .ies_seal_seed(None)
                .build()?
                .execute()
                .await?;
            chain.add_pending_executed_transaction(&tx)?;
            chain.prove_next_block()?;
            accounts[Pool as usize] = chain.committed_account(id)?.clone();
            network_pool = Some(id);
        }

        let mut money = Tracker::new(cash, 0);
        // the stablecoin authority knows its customers' accounts
        for account in &accounts {
            if Some(account.id()) == network_pool {
                // anyone reads the pool's state from the chain
                assert!(account.id().is_public());
                assert_eq!(chain.committed_account(account.id())?, account);
            } else {
                assert!(account.id().is_private());
                // the chain has no state of the account to read
                assert!(chain.committed_account(account.id()).is_err());
            }
            money.know(account.id());
        }
        Ok(Self {
            chain,
            cash,
            issuer,
            issuer_key,
            money,
            scd,
            signing,
            tracking,
            bonds: Tracker::new(scd, 0),
            accounts,
            network_pool,
        })
    }

    fn id(&self, who: Who) -> AccountId {
        self.accounts[who as usize].id()
    }

    fn tip(&self) -> u32 {
        self.chain.latest_block_header().block_num().as_u32()
    }

    fn cash_of(&self, who: Who) -> Result<u64> {
        Ok(self.accounts[who as usize]
            .vault()
            .get_balance(AssetId::new_fungible(self.cash))?
            .as_u64())
    }

    fn stablecoins(&self, amount: u64) -> Result<Asset> {
        Ok(FungibleAsset::new(self.cash, amount)?.into())
    }

    /// The party that holds `bond` in its vault, if any.
    fn holder(&self, bond: NonFungibleAsset) -> Option<Who> {
        PARTIES.into_iter().find(|who| {
            self.accounts[*who as usize]
                .vault()
                .get(Asset::from(bond).id())
                .is_some()
        })
    }

    /// Where the originator's ledger has `bond`.
    fn tracked(&self, bond: NonFungibleAsset) -> Whereabouts<'_> {
        self.bonds.whereabouts(bond.to_value_word())
    }

    /// `holder` has the bond in its vault, and the originator's ledger names it.
    fn assert_held_by(&self, bond: NonFungibleAsset, holder: Who) {
        assert_eq!(self.holder(bond), Some(holder));
        assert_eq!(self.tracked(bond), Whereabouts::Held(self.id(holder)));
    }

    /// The bond is in a SWAP note that `sender` created and nobody has filled, by the
    /// originator's ledger.
    fn assert_offered_by(&self, bond: NonFungibleAsset, sender: Who) {
        assert_eq!(self.holder(bond), None);
        let Whereabouts::InNote(note) = self.tracked(bond) else {
            panic!("the bond must be in a note");
        };
        assert_eq!((note.sender, note.kind), (self.id(sender), NoteKind::Swap));
    }

    fn snapshot(&self, bonds: &[NonFungibleAsset], notes: &[&Note]) -> Result<Snapshot> {
        let mut states: Vec<_> = self.accounts.iter().map(Account::to_commitment).collect();
        for faucet in [self.cash, self.scd] {
            states.push(self.chain.committed_account(faucet)?.to_commitment());
        }
        Ok(Snapshot {
            tip: self.chain.latest_block_header().block_num(),
            states,
            cash: PARTIES
                .iter()
                .map(|who| self.cash_of(*who))
                .collect::<Result<_>>()?,
            holders: bonds.iter().map(|bond| self.holder(*bond)).collect(),
            spent: notes
                .iter()
                .map(|note| self.chain.is_note_consumed(&note.nullifier()))
                .collect(),
        })
    }

    /// Both authorities read the new blocks. Then the stablecoin authority's ledger must equal
    /// what the wallets hold themselves, and add up to the supply.
    fn audit(&mut self, what: &str) -> Result<()> {
        read(&self.chain, &mut self.money, &self.issuer_key)?;
        read(&self.chain, &mut self.bonds, &self.tracking)?;
        let faucet = self.chain.committed_account(self.cash)?;
        let (mut held, mut confiscated) = (0, 0);
        for who in PARTIES {
            let own = self.cash_of(who)?;
            assert_eq!(
                self.money.balance(self.id(who), FUNGIBLE),
                own as i64,
                "{what}: the ledger's balance of {who:?} differs from the wallet's own"
            );
            held += own;
            confiscated += restricted_amounts(faucet, self.id(who))?.1.as_u64();
        }
        // nobody else holds anything: the bond faucet passes the principal on in the transaction
        // that takes it out of the escrow
        assert_eq!(
            self.money.held(FUNGIBLE),
            held as i64,
            "{what}: held outside the wallets"
        );
        assert_eq!(
            held + self.money.in_transit_amount(FUNGIBLE) - confiscated,
            token_supply(faucet)?.as_u64(),
            "{what}: the ledger does not add up to the token supply"
        );
        Ok(())
    }

    fn foreign(
        &self,
        faucets: &[AccountId],
    ) -> Result<Vec<(Account, miden_protocol::block::account_tree::AccountWitness)>> {
        faucets
            .iter()
            .map(|id| self.chain.get_foreign_account_inputs(*id))
            .collect()
    }

    /// The public accounts a transaction of `native` may read: both faucets, whose policies run
    /// when their tokens move, and a network pool, which prices the notes addressed to it.
    fn public_accounts(
        &self,
        native: AccountId,
    ) -> Result<Vec<(Account, miden_protocol::block::account_tree::AccountWitness)>> {
        let accounts: Vec<_> = [Some(self.cash), Some(self.scd), self.network_pool]
            .into_iter()
            .flatten()
            .filter(|id| *id != native)
            .collect();
        self.foreign(&accounts)
    }

    fn is_network(&self, who: Who) -> bool {
        Some(self.id(who)) == self.network_pool
    }

    // TRANSACTIONS OF THE PRIVATE ACCOUNTS
    // --------------------------------------------------------------------------------------------

    /// Applies a party's transaction to the chain and to the party's copy of its account. The
    /// block must hold only a commitment to the account's new state, unless the account is a
    /// network pool, whose state is public.
    fn commit(&mut self, who: Who, tx: &ExecutedTransaction) -> Result<()> {
        self.chain.add_pending_executed_transaction(tx)?;
        self.chain.prove_next_block()?;
        if self.is_network(who) {
            let id = self.id(who);
            let block = self.chain.latest_block();
            let update = block
                .body()
                .updated_accounts()
                .iter()
                .find(|update| update.account_id() == id)
                .context("the block must update the pool")?;
            assert!(!update.is_private(), "the pool's state must be public");
            let account = self.chain.committed_account(id)?.clone();
            assert_eq!(update.final_state_commitment(), account.to_commitment());
            self.accounts[who as usize] = account;
            return Ok(());
        }
        let account = &mut self.accounts[who as usize];
        account.apply_patch(tx.account_patch())?;
        let block = self.chain.latest_block();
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

    /// A party's transaction that creates `note`. Executed, not committed.
    async fn try_send(&self, who: Who, note: &Note) -> Result<Attempt> {
        let account = &self.accounts[who as usize];
        let partial = [PartialNote::from(note.clone())];
        let script = SendNotesTransactionScript::new(&account.code_interface(), &partial)?;
        Ok(self
            .chain
            .build_transaction(account.clone())
            .send_notes_script(&script)
            .expected_output_notes(vec![RawOutputNote::Full(note.clone())])
            .foreign_accounts(self.public_accounts(account.id())?)
            .native_fee_auth_args()
            .build()?
            .execute()
            .await)
    }

    /// A party creates `note`. Returns it as the chain recorded it: a faucet's send policy may
    /// have attached the note's details for its authority.
    async fn post(&mut self, who: Who, note: &Note) -> Result<Note> {
        let tx = self.try_send(who, note).await??;
        self.commit(who, &tx)?;
        sealed_by(note, &tx)
    }

    /// A transaction of the network pool, as the network executes it: without a signature,
    /// without an encryption seed and with nothing in the advice but what the chain holds.
    /// Executed, not committed.
    async fn try_network(
        &self,
        note: Option<&Note>,
        script: Option<TransactionScript>,
    ) -> Result<Attempt> {
        let pool = self
            .network_pool
            .context("the pool is not a network account")?;
        let mut builder = self
            .chain
            .build_transaction(pool)
            .foreign_accounts(self.public_accounts(pool)?)
            .ies_seal_seed(None);
        if let Some(note) = note {
            builder = builder.authenticated_input_note(note.clone());
        }
        if let Some(script) = script {
            builder = builder.tx_script(script);
        }
        Ok(builder.build()?.execute().await)
    }

    /// A party's transaction that consumes `note`, whose script creates `expected`. Executed,
    /// not committed.
    async fn try_take(&self, who: Who, note: &Note, expected: Vec<Note>) -> Result<Attempt> {
        if self.is_network(who) {
            return self.try_network(Some(note), None).await;
        }
        Ok(self
            .chain
            .build_transaction(MockTransactionInput::from(
                self.accounts[who as usize].clone(),
            ))
            .authenticated_input_note(note.clone())
            .expected_output_notes(expected.into_iter().map(RawOutputNote::Full).collect())
            .foreign_accounts(self.public_accounts(self.id(who))?)
            .native_fee_auth_args()
            .build()?
            .execute()
            .await)
    }

    async fn take(
        &mut self,
        who: Who,
        note: &Note,
        expected: Vec<Note>,
    ) -> Result<ExecutedTransaction> {
        let tx = self.try_take(who, note, expected).await??;
        self.commit(who, &tx)?;
        Ok(tx)
    }

    /// A party's transaction that runs `script`. Executed, not committed.
    async fn try_script(&self, who: Who, script: TransactionScript) -> Result<Attempt> {
        if self.is_network(who) {
            return self.try_network(None, Some(script)).await;
        }
        Ok(self
            .chain
            .build_transaction(MockTransactionInput::from(
                self.accounts[who as usize].clone(),
            ))
            .tx_script(script)
            .foreign_accounts(self.public_accounts(self.id(who))?)
            .native_fee_auth_args()
            .build()?
            .execute()
            .await)
    }

    // TRANSACTIONS OF THE AUTHORITIES
    // --------------------------------------------------------------------------------------------

    /// A transaction of the bond faucet, which only the SCD's key authorizes.
    async fn scd_tx(
        &mut self,
        notes: &[Note],
        script: Option<TransactionScript>,
    ) -> Result<ExecutedTransaction> {
        let mut builder = self
            .chain
            .build_transaction(self.scd)
            .authenticator(Some(BasicAuthenticator::new(std::slice::from_ref(
                &self.signing,
            ))))
            .native_fee_auth_args()
            .authenticated_input_notes(notes.to_vec())
            .foreign_accounts(self.foreign(&[self.cash])?);
        if let Some(script) = script {
            builder = builder.tx_script(script);
        }
        let tx = builder.build()?.execute().await?;
        self.chain.add_pending_executed_transaction(&tx)?;
        self.chain.prove_next_block()?;
        Ok(tx)
    }

    /// The originator puts a party on the bond's allowlist, or takes it off.
    async fn set_listed(&mut self, who: Who, listed: bool) -> Result<()> {
        let script = allowlist_script(self.id(who), listed)?;
        self.scd_tx(&[], Some(script)).await?;
        assert_eq!(self.is_listed(who)?, listed);
        Ok(())
    }

    fn is_listed(&self, who: Who) -> Result<bool> {
        is_allowed(self.chain.committed_account(self.scd)?, self.id(who))
    }

    /// The stablecoin authority sends a note to the faucet from its wallet and the network
    /// executes it.
    async fn issuer_note(&mut self, note: &Note) -> Result<ExecutedTransaction> {
        assert!(note.is_network_note());
        let issuer = self.chain.committed_account(self.issuer)?.clone();
        let partial = [PartialNote::from(note.clone())];
        let script = SendNotesTransactionScript::new(&issuer.code_interface(), &partial)?;
        let tx = self
            .chain
            .build_transaction(self.issuer)
            .send_notes_script(&script)
            .expected_output_notes(vec![RawOutputNote::Full(note.clone())])
            .foreign_accounts(self.foreign(&[self.cash])?)
            .native_fee_auth_args()
            .build()?
            .execute()
            .await?;
        self.chain.add_pending_executed_transaction(&tx)?;
        self.chain.prove_next_block()?;
        // the network executes without an encryption seed and without a signature
        let tx = self
            .chain
            .build_transaction(self.cash)
            .authenticated_input_note(note.id())
            .ies_seal_seed(None)
            .build()?
            .execute()
            .await?;
        self.chain.add_pending_executed_transaction(&tx)?;
        self.chain.prove_next_block()?;
        Ok(tx)
    }

    /// The faucet mints into a public P2ID note, which the party claims.
    async fn mint(&mut self, who: Who, amount: u64) -> Result<()> {
        let (mint, p2id) = mint_note(
            self.issuer,
            self.cash,
            self.id(who),
            AssetAmount::new(amount)?,
            rand::rng().random(),
            rand::rng().random(),
        )?;
        self.issuer_note(&mint).await?;
        self.take(who, &p2id, vec![]).await?;
        Ok(())
    }

    async fn set_blocked(&mut self, who: Who, blocked: bool) -> Result<()> {
        let account = self.id(who);
        let config = if blocked {
            BlocklistConfig::BlockAccount { account }
        } else {
            BlocklistConfig::UnblockAccount { account }
        };
        let note = blocklist_note(self.issuer, self.cash, config, rand::rng().random())?;
        self.issuer_note(&note).await?;
        Ok(())
    }

    async fn set_frozen(&mut self, who: Who, amount: u64, frozen: bool) -> Result<()> {
        let (account, amount) = (self.id(who), AssetAmount::new(amount)?);
        let config = if frozen {
            SupplyRestrictionConfig::Freeze { account, amount }
        } else {
            SupplyRestrictionConfig::Unfreeze { account, amount }
        };
        let note = supply_restriction_note(self.issuer, self.cash, config, rand::rng().random())?;
        self.issuer_note(&note).await?;
        Ok(())
    }

    // THE LOAN
    // --------------------------------------------------------------------------------------------

    /// The issuance as the demo runs it: the borrower authorizes the mint, the fund escrows the
    /// principal, and the bond faucet settles both in one transaction. The fund takes the bond,
    /// and the borrower takes the principal and posts its repayment.
    async fn issue(&mut self) -> Result<Loan> {
        let terms = Proposal {
            id: rand::random(),
            faucet: self.scd,
            borrower: self.id(Borrower),
            cash: self.cash,
            principal: AssetAmount::new(PRINCIPAL)?,
            interest_percent: 5,
            salt: rand::random(),
            private_seed: rand::random(),
        };
        assert_eq!(terms.repayment_amount()?, AssetAmount::new(REPAYMENT)?);
        let request = self
            .post(Borrower, &terms.mint_request(rand::random())?)
            .await?;
        let offer: Offer = terms.offer(self.id(Fund), &request)?;
        offer.validate(self.scd, self.cash)?;
        let escrow_serial = rand::random();
        let escrow = self.post(Fund, &offer.escrow(escrow_serial)?).await?;
        offer.validate_escrow(&escrow)?;
        let bond_note = offer.bond_note(escrow_serial);
        // the faucet's own note carries no attachment: the originator derives it
        self.bonds.expect(&bond_note);

        let tx = self.scd_tx(&[request.clone(), escrow], None).await?;
        let loan = sealed_by(&terms.loan_note(&request)?, &tx)?;
        self.take(Fund, &bond_note, vec![]).await?;
        self.take(Borrower, &loan, vec![]).await?;
        let repayment = self.post(Borrower, &terms.repayment(&request)?).await?;
        offer.validate_repayment(&repayment, terms.burn_serial())?;
        Ok(Loan {
            terms,
            bond: offer.bond(),
            repayment,
        })
    }

    /// A party's attempt to collect the repayment of `loan`. The SWAP note takes the bond out of
    /// the collector's vault into the BURN note.
    async fn try_collect(&self, who: Who, loan: &Loan) -> Result<Attempt> {
        let burn = burn_note(self.id(who), loan.bond, loan.terms.burn_serial())?;
        self.try_take(who, &loan.repayment, vec![burn]).await
    }

    /// The holder collects the repayment and the faucet burns the returned bond.
    async fn collect_and_burn(&mut self, who: Who, loan: &Loan) -> Result<()> {
        let burn = burn_note(self.id(who), loan.bond, loan.terms.burn_serial())?;
        let before = self.cash_of(who)?;
        let tx = self.take(who, &loan.repayment, vec![burn.clone()]).await?;
        let [RawOutputNote::Full(created)] = non_fee_outputs(&tx)[..] else {
            anyhow::bail!("collecting must create exactly the full BURN note");
        };
        assert_eq!(created, &burn);
        assert_eq!(self.cash_of(who)?, before + REPAYMENT);
        assert_eq!(self.holder(loan.bond), None);

        let item = loan.bond.to_value_word();
        let status = |world: &Self| bond_status(world.chain.committed_account(world.scd)?, item);
        assert_eq!(status(self)?, "issued");
        self.scd_tx(&[burn], None).await?;
        assert_eq!(status(self)?, "burned");
        self.audit("bond burned")?;
        assert_eq!(self.tracked(loan.bond), Whereabouts::Burned);
        Ok(())
    }

    // THE POOL WHOSE RULES ARE ITS CODE
    // --------------------------------------------------------------------------------------------

    /// Proves empty blocks until the chain has reached `block`.
    fn wait_until(&mut self, block: u32) -> Result<()> {
        if self.tip() < block {
            self.chain.prove_until_block(block)?;
        }
        Ok(())
    }

    /// The bond is in a public note that `sender` addressed to the pool, by the originator's
    /// ledger: a note that is neither a SWAP nor a payment.
    fn assert_in_pool_note(&self, bond: NonFungibleAsset, sender: Who) {
        assert_eq!(self.holder(bond), None);
        let Whereabouts::InNote(note) = self.tracked(bond) else {
            panic!("the bond must be in a note");
        };
        assert_eq!(
            (note.sender, note.kind, note.private),
            (self.id(sender), NoteKind::Other, false)
        );
    }

    /// Anyone can fund the pool. Here the other lender does: the faucet mints `amount` for it,
    /// and it sends the amount on in a public P2ID note that names the pool as its network
    /// target, which the network executes.
    async fn fund_pool(&mut self, amount: u64) -> Result<()> {
        let before = self.cash_of(Pool)?;
        self.mint(Other, amount).await?;
        let note = pool::funding_note(
            self.id(Other),
            self.id(Pool),
            self.stablecoins(amount)?,
            rand::random(),
        )?;
        let note = self.post_to_pool(Other, &note).await?;
        self.take(Pool, &note, vec![]).await?;
        self.audit("pool funded")?;
        assert_eq!(self.cash_of(Pool)?, before + amount);
        Ok(())
    }

    /// The deal under which the pool holds `bond`, from the pool's public state.
    fn deal(&self, bond: NonFungibleAsset) -> Result<Option<Deal>> {
        let pool = self.chain.committed_account(self.id(Pool))?;
        let deal = pool::deal(pool, bond)?;
        // the listing of the pool's deals agrees with the lookup of one
        let listed = pool::deals(pool)?
            .into_iter()
            .find(|(id, _)| *id == Asset::from(bond).to_id_word())
            .map(|(_, deal)| deal);
        assert_eq!(listed, deal);
        Ok(deal)
    }

    fn pledge_terms(&self, bond: NonFungibleAsset, loan: u64) -> Result<Pledge> {
        Ok(Pledge {
            depositor: self.id(Fund),
            pool: self.id(Pool),
            bond,
            stablecoin_faucet_id: self.cash,
            loan: AssetAmount::new(loan)?,
            accept_by: self.tip() + 10,
            salt: rand::random(),
        })
    }

    /// A party addresses `note` to the pool. Returns it as the chain recorded it: public, with
    /// the pool as its network target and nothing attached by a faucet's policy.
    async fn post_to_pool(&mut self, who: Who, note: &Note) -> Result<Note> {
        assert!(note.is_network_note());
        let posted = self.post(who, note).await?;
        assert_eq!(&posted, note);
        let block = self.chain.latest_block();
        let on_chain = block
            .body()
            .output_notes()
            .find(|(_, output)| output.id() == note.id())
            .map(|(_, output)| output)
            .context("the block must hold the note")?;
        assert!(matches!(on_chain, OutputNote::Public(_)));
        Ok(posted)
    }

    /// The fund hands `bond` to the pool in a deposit note that asks for `loan`. Returns the
    /// note as the chain recorded it.
    async fn pledge(&mut self, bond: NonFungibleAsset, loan: u64) -> Result<(Pledge, Note)> {
        let pledge = self.pledge_terms(bond, loan)?;
        let deposit = self.post_to_pool(Fund, &pledge.deposit_note()?).await?;
        self.audit("bond pledged")?;
        self.assert_in_pool_note(bond, Fund);
        Ok((pledge, deposit))
    }

    /// The network's attempt to execute a note against the pool.
    async fn try_execute(&self, note: &Note) -> Result<Attempt> {
        self.try_network(Some(note), None).await
    }

    /// The network executes the deposit note: the pool takes the bond and pays the loan in one
    /// transaction. The fund then claims the loan.
    async fn accept(&mut self, pledge: &Pledge, deposit: &Note) -> Result<()> {
        let (pool_cash, fund_cash) = (self.cash_of(Pool)?, self.cash_of(Fund)?);
        let loan = pledge.loan.as_u64();
        let tx = self.try_execute(deposit).await??;
        let reference = tx.block_header().block_num().as_u32();
        assert!(tx.measurements().total_cycles() < NETWORK_TX_CYCLES);
        self.commit(Pool, &tx)?;

        // one transaction consumed the deposit and created the note that pays the fund
        assert_eq!(tx.input_notes().num_notes(), 1);
        let expected = pledge.loan_note()?;
        let [RawOutputNote::Full(paid)] = non_fee_outputs(&tx)[..] else {
            anyhow::bail!("lending must create exactly the public note that pays the loan");
        };
        assert_eq!(paid, &expected);
        assert!(paid.metadata().is_public() && !paid.has_attachments());
        self.audit("loan paid")?;
        self.assert_held_by(pledge.bond, Pool);
        assert_eq!(self.money.in_transit_to(self.id(Fund), FUNGIBLE), loan);
        // the pool set the terms of the deal and recorded it in its public storage
        assert_eq!(
            self.deal(pledge.bond)?,
            Some(Deal {
                depositor: pledge.depositor,
                deadline: reference + POOL_TERM,
                redemption: AssetAmount::new(loan + loan * POOL_FEE as u64 / 10_000)?,
            })
        );
        self.take(Fund, &expected, vec![]).await?;
        self.audit("loan claimed")?;
        assert_eq!(
            (self.cash_of(Pool)?, self.cash_of(Fund)?),
            (pool_cash - loan, fund_cash + loan)
        );
        Ok(())
    }

    /// `payer` offers the pool `payment` for `bond` in a release note, which it can take back
    /// from block `reclaim_at` on. Returns the note as the chain recorded it.
    async fn bid(
        &mut self,
        payer: Who,
        bond: NonFungibleAsset,
        payment: u64,
        reclaim_at: u32,
    ) -> Result<(Release, Note)> {
        let release = Release {
            payer: self.id(payer),
            pool: self.id(Pool),
            bond,
            stablecoin_faucet_id: self.cash,
            payment: AssetAmount::new(payment)?,
            reclaim_at,
            salt: rand::random(),
        };
        let note = self.post_to_pool(payer, &release.release_note()?).await?;
        self.audit("payment offered")?;
        Ok((release, note))
    }

    /// The network executes the release note: the pool takes the payment and sends the bond to
    /// `payer` in one transaction. The payer then claims the bond.
    async fn release(&mut self, payer: Who, release: &Release, note: &Note) -> Result<()> {
        let before = self.cash_of(Pool)?;
        let tx = self.try_execute(note).await??;
        assert!(tx.measurements().total_cycles() < NETWORK_TX_CYCLES);
        self.commit(Pool, &tx)?;
        let returned = release.return_note()?;
        let [RawOutputNote::Full(sent)] = non_fee_outputs(&tx)[..] else {
            anyhow::bail!("releasing must create exactly the public note that returns the bond");
        };
        assert_eq!(sent, &returned);
        assert!(sent.metadata().is_public() && !sent.has_attachments());
        self.audit("bond released")?;
        assert_eq!(self.cash_of(Pool)?, before + release.payment.as_u64());
        assert_eq!(self.deal(release.bond)?, None);
        // the originator's ledger: the bond is on its way from the pool to the payer
        let Whereabouts::InNote(in_transit) = self.tracked(release.bond) else {
            panic!("the bond must be in a note");
        };
        assert_eq!(
            (in_transit.sender, in_transit.kind, in_transit.target),
            (self.id(Pool), NoteKind::P2id, Some(self.id(payer)))
        );
        self.take(payer, &returned, vec![]).await?;
        self.audit("bond claimed")?;
        self.assert_held_by(release.bond, payer);
        Ok(())
    }

    // TRADES
    // --------------------------------------------------------------------------------------------

    /// `seller` offers `bond` to `buyer` for `price` in a private SWAP note.
    async fn list(
        &mut self,
        seller: Who,
        buyer: Who,
        bond: NonFungibleAsset,
        price: u64,
    ) -> Result<Trade> {
        let sale = BondSale {
            seller_id: self.id(seller),
            buyer_id: self.id(buyer),
            bond,
            stablecoin_faucet_id: self.cash,
            price: AssetAmount::new(price)?,
            salt: rand::random(),
        };
        let listing = self.post(seller, &sale.sale_note()?).await?;
        // the bond faucet's policy attached the note's details for the originator
        assert_eq!(listing.attachments().num_attachments(), 1);
        self.audit("bond offered")?;
        self.assert_offered_by(bond, seller);
        Ok(Trade {
            seller,
            buyer,
            sale,
            listing,
        })
    }

    /// The buyer's attempt to pay the price and take the bond, in one transaction.
    async fn try_fill(&self, trade: &Trade) -> Result<Attempt> {
        self.try_take(
            trade.buyer,
            &trade.listing,
            vec![trade.sale.expected_payment_note()?],
        )
        .await
    }

    /// The buyer fills the offer. Returns the note that pays the seller, which the seller has
    /// yet to claim.
    async fn fill(&mut self, trade: &Trade) -> Result<Note> {
        let (bond, price) = (trade.sale.bond, trade.sale.price.as_u64());
        let before = self.cash_of(trade.buyer)?;
        let tx = self.try_fill(trade).await??;
        self.commit(trade.buyer, &tx)?;
        let payment = sealed_by(&trade.sale.expected_payment_note()?, &tx)?;
        self.audit("offer filled")?;
        self.assert_held_by(bond, trade.buyer);
        assert_eq!(self.cash_of(trade.buyer)?, before - price);
        assert_eq!(
            self.money.in_transit_to(self.id(trade.seller), FUNGIBLE),
            price
        );
        Ok(payment)
    }

    /// The buyer fills the offer and the seller claims the price.
    async fn settle(&mut self, trade: &Trade) -> Result<()> {
        let before = self.cash_of(trade.seller)?;
        let payment = self.fill(trade).await?;
        self.take(trade.seller, &payment, vec![]).await?;
        self.audit("price claimed")?;
        assert_eq!(
            self.cash_of(trade.seller)?,
            before + trade.sale.price.as_u64()
        );
        Ok(())
    }
}

// THE COLLATERAL CYCLE
// ================================================================================================

/// A fund pledges two bonds to a pool. It redeems the first before the deadline. It defaults on
/// the second, and the pool sells that bond to a buyer, who collects the borrower's repayment.
///
/// The pool is a private wallet and no party to either loan. The bond faucet is the one the
/// demo uses: it has no receive policy, so the pool needs nobody's consent to take a bond. The
/// deadline is a rule the pool's operator follows. Nothing on the chain holds it.
#[tokio::test]
async fn a_bond_is_pledged_redeemed_and_liquidated() -> Result<()> {
    let mut w = World::new(None, &[]).await?;
    w.mint(Fund, 2 * PRINCIPAL).await?;
    w.mint(Borrower, 2 * INTEREST).await?;
    // one unit short of the first loan
    w.mint(Pool, LOAN - 1).await?;
    w.mint(Buyer, PRICE).await?;
    w.audit("minted")?;

    let redeemed = w.issue().await?;
    let defaulted = w.issue().await?;
    w.audit("issued")?;
    let bonds = [redeemed.bond, defaulted.bond];
    for bond in bonds {
        w.assert_held_by(bond, Fund);
    }
    assert_eq!(w.cash_of(Fund)?, 0);
    assert_eq!(w.cash_of(Borrower)?, 0);

    // 1. DEPOSIT AND LOAN IN ONE TRANSACTION
    // --------------------------------------------------------------------------------------------

    let deadline = w.tip() + TERM;
    let deposit = w.list(Fund, Pool, redeemed.bond, LOAN).await?;
    let notes = [&deposit.listing, &redeemed.repayment, &defaulted.repayment];

    // one unit short, the pool's transaction does not execute, so there is nothing to submit
    let before = w.snapshot(&bonds, &notes)?;
    assert_eq!(before.spent, [false, false, false]);
    let result = w.try_fill(&deposit).await?;
    assert_transaction_executor_error!(
        result,
        ERR_VAULT_FUNGIBLE_ASSET_AMOUNT_LESS_THAN_AMOUNT_TO_WITHDRAW
    );
    assert_eq!(w.snapshot(&bonds, &notes)?, before);

    // with the loan amount, the same note fills
    w.mint(Pool, LOAN + 1).await?;
    let (pool_cash, fund_cash) = (w.cash_of(Pool)?, w.cash_of(Fund)?);
    let payment = w.fill(&deposit).await?;

    // 2. VISIBILITY
    // --------------------------------------------------------------------------------------------

    // the originator's ledger names the pool (asserted by `fill`, with the pool's own vault)
    w.assert_held_by(redeemed.bond, Pool);
    // The block of the deposit holds a commitment to the pool's new state and to the note that
    // pays the fund, and nothing else of either.
    let block = w.chain.latest_block();
    let [update] = block.body().updated_accounts() else {
        anyhow::bail!("the block must update exactly the pool");
    };
    assert_eq!(update.account_id(), w.id(Pool));
    assert!(update.is_private());
    let on_chain = block
        .body()
        .output_notes()
        .find(|(_, note)| note.id() == payment.id())
        .map(|(_, note)| note)
        .context("the block must hold the note that pays the fund")?;
    assert!(matches!(on_chain, OutputNote::Private(_)));
    // The stablecoin authority reads the loan amount from the block: the pool pays it, and the
    // note's nullifier will show the authority who claims it.
    let decrypted = decrypt_block(block.body(), &w.issuer_key);
    let [(header, details)] = &decrypted[..] else {
        anyhow::bail!("the authority must decrypt exactly the note that pays the fund");
    };
    assert_eq!(header.id(), payment.id());
    assert_eq!(header.metadata().sender(), w.id(Pool));
    assert_eq!(
        details.assets(),
        &NoteAssets::new(vec![w.stablecoins(LOAN)?])?
    );
    // the originator's key opens nothing of the payment
    assert!(decrypt_block(block.body(), &w.tracking).is_empty());
    // the authority's ledger: the loan amount left the pool and is on its way to the fund
    assert_eq!(
        w.money.balance(w.id(Pool), FUNGIBLE),
        (pool_cash - LOAN) as i64
    );
    assert_eq!(w.money.in_transit_to(w.id(Fund), FUNGIBLE), LOAN);
    assert_eq!(w.money.balance(w.id(Fund), FUNGIBLE), fund_cash as i64);

    w.take(Fund, &payment, vec![]).await?;
    w.audit("loan paid out")?;
    assert_eq!(w.money.in_transit_to(w.id(Fund), FUNGIBLE), 0);
    assert_eq!(
        w.money.balance(w.id(Fund), FUNGIBLE),
        (fund_cash + LOAN) as i64
    );

    // 3. THE AUTHORITY'S CONTROLS ON THE POOL
    // --------------------------------------------------------------------------------------------

    let second = w.list(Fund, Pool, defaulted.bond, LOAN).await?;
    let notes = [&second.listing, &redeemed.repayment, &defaulted.repayment];
    assert_eq!(w.cash_of(Pool)?, LOAN);

    // a blocked pool cannot pay out a loan
    w.set_blocked(Pool, true).await?;
    let before = w.snapshot(&bonds, &notes)?;
    let result = w.try_fill(&second).await?;
    assert_transaction_executor_error!(result, ERR_ACCOUNT_IS_BLOCKED);
    assert_eq!(w.snapshot(&bonds, &notes)?, before);
    w.set_blocked(Pool, false).await?;

    // with one unit frozen, it cannot lend that unit
    w.set_frozen(Pool, 1, true).await?;
    let before = w.snapshot(&bonds, &notes)?;
    let result = w.try_fill(&second).await?;
    assert_transaction_executor_error!(
        result,
        ERR_SUPPLY_RESTRICTION_TRANSFER_EXCEEDS_UNRESTRICTED_BALANCE
    );
    assert_eq!(w.snapshot(&bonds, &notes)?, before);
    w.set_frozen(Pool, 1, false).await?;

    w.settle(&second).await?;
    for bond in bonds {
        w.assert_held_by(bond, Pool);
    }
    assert_eq!((w.cash_of(Pool)?, w.cash_of(Fund)?), (0, 2 * LOAN));

    // 4. REDEMPTION BEFORE THE DEADLINE
    // --------------------------------------------------------------------------------------------

    // The pool offers the bond back for the loan and the fee, and the fund pays and takes it in
    // one transaction.
    assert!(w.tip() < deadline);
    let redemption = w.list(Pool, Fund, redeemed.bond, REDEMPTION).await?;
    w.settle(&redemption).await?;
    assert!(w.tip() < deadline);
    w.assert_held_by(redeemed.bond, Fund);
    assert_eq!(
        (w.cash_of(Pool)?, w.cash_of(Fund)?),
        (REDEMPTION, 2 * LOAN - REDEMPTION)
    );

    // the borrower's repayment goes to the fund again, and not to the pool
    let notes = [&redeemed.repayment, &defaulted.repayment];
    let before = w.snapshot(&bonds, &notes)?;
    let result = w.try_collect(Pool, &redeemed).await?;
    assert_transaction_executor_error!(result, ERR_VAULT_NON_FUNGIBLE_ASSET_TO_REMOVE_NOT_FOUND);
    assert_eq!(w.snapshot(&bonds, &notes)?, before);
    w.collect_and_burn(Fund, &redeemed).await?;

    // 5. DEFAULT AND LIQUIDATION
    // --------------------------------------------------------------------------------------------

    w.chain.prove_until_block(deadline + 1)?;
    assert!(w.tip() > deadline);
    w.audit("deadline passed")?;
    w.assert_held_by(defaulted.bond, Pool);

    let liquidation = w.list(Pool, Buyer, defaulted.bond, PRICE).await?;
    w.settle(&liquidation).await?;
    w.assert_held_by(defaulted.bond, Buyer);

    // the borrower's repayment goes to the buyer and to nobody else
    let before = w.snapshot(&bonds, &notes)?;
    assert_eq!(before.spent, [true, false]);
    for who in [Pool, Fund, Other] {
        let result = w.try_collect(who, &defaulted).await?;
        assert_transaction_executor_error!(
            result,
            ERR_VAULT_NON_FUNGIBLE_ASSET_TO_REMOVE_NOT_FOUND
        );
        assert_eq!(w.snapshot(&bonds, &notes)?, before);
    }
    w.collect_and_burn(Buyer, &defaulted).await?;

    assert_eq!(w.cash_of(Borrower)?, 0);
    assert_eq!(w.cash_of(Fund)?, 2 * LOAN - REDEMPTION + REPAYMENT);
    assert_eq!(w.cash_of(Pool)?, REDEMPTION + PRICE);
    assert_eq!(w.cash_of(Buyer)?, REPAYMENT);
    assert!(w.money.in_transit().is_empty() && w.bonds.in_transit().is_empty());
    Ok(())
}

// THE POOL'S RULES IN CODE
// ================================================================================================

/// What the pool does not lend against, and how the depositor takes an unfilled pledge back.
///
/// A deposit note names its pool and the last block that may include the loan. Until then only
/// that pool takes the bond, and only by lending. From then on only the depositor takes it.
/// Nobody decides for the pool: the network executes the note, and the pool's code refuses a
/// loan above its limit, another currency, collateral that is no bond of its faucet, and a loan
/// its vault or the stablecoin's authority does not allow.
#[tokio::test]
async fn an_unfilled_pledge_binds_the_lender_and_returns_to_the_depositor() -> Result<()> {
    let mut w = World::new(None, &[Pool]).await?;
    w.mint(Fund, PRINCIPAL).await?;
    w.mint(Borrower, INTEREST).await?;
    w.fund_pool(LOAN).await?;
    let loan = w.issue().await?;
    let (pledge, deposit) = w.pledge(loan.bond, LOAN).await?;

    // The network can still fill the pledge for inclusion in the last agreed block.
    w.chain.prove_until_block(pledge.accept_by - 1)?;
    let fill = w.try_execute(&deposit).await??;
    assert_eq!(fill.expiration_block_num().as_u32(), pledge.accept_by);

    // Only the named pool can fill. The depositor also has to wait to take the bond back.
    for who in [Other, Fund] {
        let attempt = w.try_take(who, &deposit, vec![]).await?;
        assert_transaction_executor_error!(attempt, ERR_NOTE_ACTIVE_ACCOUNT_IS_NOT_TARGET_ACCOUNT);
    }
    w.chain.prove_until_block(pledge.accept_by)?;
    for who in [Pool, Other] {
        let attempt = w.try_take(who, &deposit, vec![]).await?;
        assert_transaction_executor_error!(attempt, ERR_NOTE_ACTIVE_ACCOUNT_IS_NOT_TARGET_ACCOUNT);
    }
    let reclaim = w.take(Fund, &deposit, vec![]).await?;
    assert!(non_fee_outputs(&reclaim).is_empty());
    w.audit("unfilled pledge reclaimed")?;
    w.assert_held_by(loan.bond, Fund);
    assert_eq!(w.deal(loan.bond)?, None);
    assert_eq!(w.cash_of(Pool)?, LOAN);

    // WHAT THE POOL DOES NOT LEND AGAINST
    // --------------------------------------------------------------------------------------------

    // The same bond can be pledged again. This pledge asks for more than the pool lends against
    // one bond, the next for the fee token as its loan, and the third for one unit more than
    // the pool holds.
    let above = w.pledge_terms(loan.bond, u64::from(POOL_MAX_LOAN) + 1)?;
    let other_currency = Pledge {
        stablecoin_faucet_id: fee_faucet(),
        ..w.pledge_terms(loan.bond, LOAN)?
    };
    let underfunded = w.pledge_terms(loan.bond, LOAN + 1)?;
    let refusals = [
        (above, MasmError::from_static_str(pool::ERR_LOAN_ABOVE_MAX)),
        (
            other_currency,
            MasmError::from_static_str(pool::ERR_LOAN_CURRENCY),
        ),
        (
            underfunded,
            ERR_VAULT_FUNGIBLE_ASSET_AMOUNT_LESS_THAN_AMOUNT_TO_WITHDRAW,
        ),
    ];
    for (terms, error) in refusals {
        let terms = Pledge {
            accept_by: w.tip() + 10,
            ..terms
        };
        let note = w.post_to_pool(Fund, &terms.deposit_note()?).await?;
        w.audit("bond pledged")?;
        w.assert_in_pool_note(loan.bond, Fund);
        let notes = [&note, &loan.repayment];
        let before = w.snapshot(&[loan.bond], &notes)?;
        let attempt = w.try_execute(&note).await?;
        assert_transaction_executor_error!(attempt, error);
        assert_eq!(w.snapshot(&[loan.bond], &notes)?, before);
        // the pool did not lend, and the depositor takes the bond back once the pledge expired
        w.chain.prove_until_block(terms.accept_by)?;
        w.take(Fund, &note, vec![]).await?;
        w.audit("refused pledge reclaimed")?;
        w.assert_held_by(loan.bond, Fund);
        assert_eq!(w.deal(loan.bond)?, None);
    }

    // Collateral that is no bond of the pool's faucet: an ordinary fungible token, and a
    // non-fungible asset of another faucet. Asset types in the Rust builder do not constrain a
    // note on-chain, so the pool's code has to check.
    let terms = w.pledge_terms(loan.bond, LOAN)?;
    let template = terms.deposit_note()?;
    let with_collateral = |asset: Asset| -> Result<Note> {
        Ok(Note::with_attachments(
            NoteAssets::new(vec![asset])?,
            *template.metadata().partial_metadata(),
            template.recipient().clone(),
            template.attachments().clone(),
        ))
    };
    let fungible = with_collateral(FungibleAsset::new(fee_faucet(), 1)?.into())?;
    let foreign = with_collateral(foreign_nft())?;
    let fungible = w.post_to_pool(Fund, &fungible).await?;
    let attempt = w.try_execute(&fungible).await?;
    assert_transaction_executor_error!(
        attempt,
        MasmError::from_static_str(pool::ERR_FUNGIBLE_COLLATERAL)
    );
    let foreign = w.post_to_pool(Fund, &foreign).await?;
    let attempt = w.try_execute(&foreign).await?;
    assert_transaction_executor_error!(
        attempt,
        MasmError::from_static_str(pool::ERR_COLLATERAL_FAUCET)
    );

    // THE AUTHORITY'S CONTROLS ON THE POOL
    // --------------------------------------------------------------------------------------------

    // A pool the stablecoin's authority blocked cannot pay out a loan, whoever executes it.
    let (pledge, deposit) = w.pledge(loan.bond, LOAN).await?;
    w.set_blocked(Pool, true).await?;
    let notes = [&deposit, &loan.repayment];
    let before = w.snapshot(&[loan.bond], &notes)?;
    let attempt = w.try_execute(&deposit).await?;
    assert_transaction_executor_error!(attempt, ERR_ACCOUNT_IS_BLOCKED);
    assert_eq!(w.snapshot(&[loan.bond], &notes)?, before);
    w.set_blocked(Pool, false).await?;
    // unblocked, the pool lends against the same note
    w.accept(&pledge, &deposit).await?;

    w.wait_until(terms.accept_by)?;
    w.take(Fund, &fungible, vec![]).await?;
    w.take(Fund, &foreign, vec![]).await?;
    w.audit("refused collateral reclaimed")?;
    w.assert_held_by(loan.bond, Pool);
    assert_eq!((w.cash_of(Pool)?, w.cash_of(Fund)?), (0, LOAN));
    // the borrower's repayment is the only amount in a note
    assert_eq!(w.money.in_transit_amount(FUNGIBLE), REPAYMENT);
    assert!(w.bonds.in_transit().is_empty());
    Ok(())
}

/// The same cycle with a pool whose rules are its code. Before the deadline a bond leaves the
/// pool only to its depositor, for the loan and the pool's fee. From the deadline on it leaves
/// to whoever pays that amount. The bond is in the pool's vault in between, so the originator's
/// ledger names the pool.
///
/// The pool is a public network account. It has no key, no operator and no wallet component:
/// the network executes the notes addressed to it, without a signature and without an
/// encryption seed. A bond cannot be taken out with a transaction script, by filling a SWAP
/// note that asks for the bond, or by collecting the borrower's repayment.
#[test]
fn the_pool_releases_a_bond_only_by_its_rules() -> Result<()> {
    on_large_stack(pool_releases_a_bond_only_by_its_rules)
}

async fn pool_releases_a_bond_only_by_its_rules() -> Result<()> {
    let mut w = World::new(None, &[Pool]).await?;
    // the fund also offers a redemption that pays one unit too little, which it takes back
    w.mint(Fund, 2 * PRINCIPAL + POOL_REDEMPTION - 1).await?;
    w.mint(Borrower, 2 * INTEREST).await?;
    // one unit short of both loans
    w.fund_pool(2 * LOAN - 1).await?;
    // the buyer also offers one unit too little
    w.mint(Buyer, 2 * POOL_REDEMPTION - 1).await?;
    w.mint(Other, 1).await?;
    w.audit("minted")?;
    let redeemed = w.issue().await?;
    let defaulted = w.issue().await?;
    let bonds = [redeemed.bond, defaulted.bond];
    w.audit("issued")?;
    for bond in bonds {
        w.assert_held_by(bond, Fund);
    }

    // DEPOSIT AND LOAN IN ONE TRANSACTION
    // --------------------------------------------------------------------------------------------

    let (first, first_deposit) = w.pledge(redeemed.bond, LOAN).await?;
    w.accept(&first, &first_deposit).await?;
    let first_deal = w.deal(redeemed.bond)?.context("the first deal")?;
    assert_eq!(first_deal.redemption.as_u64(), POOL_REDEMPTION);

    // one unit short of the second loan, the network's transaction does not execute
    let (second, second_deposit) = w.pledge(defaulted.bond, LOAN).await?;
    let notes = [&second_deposit, &redeemed.repayment, &defaulted.repayment];
    let before = w.snapshot(&bonds, &notes)?;
    let result = w.try_execute(&second_deposit).await?;
    assert_transaction_executor_error!(
        result,
        ERR_VAULT_FUNGIBLE_ASSET_AMOUNT_LESS_THAN_AMOUNT_TO_WITHDRAW
    );
    assert_eq!(w.snapshot(&bonds, &notes)?, before);
    assert_eq!(w.deal(defaulted.bond)?, None);
    // with the loan amount in the pool, the same note fills
    w.fund_pool(1).await?;
    w.accept(&second, &second_deposit).await?;
    for bond in bonds {
        w.assert_held_by(bond, Pool);
    }
    let deal = w.deal(defaulted.bond)?.context("the second deal")?;
    let deadline = deal.deadline;
    assert_eq!(
        (deal.depositor, deal.redemption.as_u64()),
        (w.id(Fund), POOL_REDEMPTION)
    );

    // A BOND LEAVES THE POOL NO OTHER WAY
    // --------------------------------------------------------------------------------------------

    let bond = Asset::from(defaulted.bond);
    let notes = [&redeemed.repayment, &defaulted.repayment];
    let before = w.snapshot(&bonds, &notes)?;

    // A transaction script that asks the kernel for the bond itself, or calls the wallet
    // procedure that would move it into a note. The kernel removes an asset only for the
    // account's own code, and that procedure is not part of it.
    for withdrawal in [
        "exec.::miden::protocol::native_account::remove_asset",
        "call.::miden::standards::wallets::basic::move_asset_to_note",
    ] {
        let script = CodeBuilder::default().compile_tx_script(
            format!(
                "@transaction_script
                pub proc main
                    padw padw push.{value} push.{id}
                    # => [ASSET_ID, ASSET_VALUE, note_idx = 0, pad(7)]
                    {withdrawal}
                    dropw dropw dropw dropw
                end",
                value = bond.to_value_word(),
                id = bond.to_id_word(),
            )
            .as_str(),
        )?;
        let result = w.try_script(Pool, script).await?;
        assert_not_account_code(result);
        assert_eq!(w.snapshot(&bonds, &notes)?, before);
    }
    // A script that would be harmless is refused as well: the pool's auth admits only the
    // script with which the network sets a transaction's expiration.
    let script = CodeBuilder::default().compile_tx_script(
        "@transaction_script
        pub proc main
            push.1 drop
        end",
    )?;
    let result = w.try_script(Pool, script).await?;
    assert_transaction_executor_error!(result, ERR_TX_SCRIPT_ALLOWLIST_TX_SCRIPT_NOT_ALLOWED);

    // A SWAP note that asks for the bond, which a wallet holding it could fill.
    let accomplice: Note = SwapNote::builder()
        .sender(w.id(Other))
        .offered_asset(w.stablecoins(1)?)
        .requested_asset(bond)
        .serial_number(rand::random())
        .note_type(NoteType::Private)
        .payback_note_type(NoteType::Private)
        .payback_recipient(P2idNoteStorage::new(w.id(Other)).into_recipient(rand::random()))
        .payback_tag(NoteTag::with_account_target(w.id(Other)))
        .build()?
        .into();
    let accomplice = w.post(Other, &accomplice).await?;
    w.audit("swap offered")?;
    let notes = [&accomplice, &redeemed.repayment, &defaulted.repayment];
    let before = w.snapshot(&bonds, &notes)?;
    let result = w.try_take(Pool, &accomplice, vec![]).await?;
    assert_not_account_code(result);
    assert_eq!(w.snapshot(&bonds, &notes)?, before);

    // The borrower's repayment is such a SWAP note, so the pool cannot collect it either: the
    // repayment waits for whoever takes the bond out of the pool.
    let result = w.try_collect(Pool, &defaulted).await?;
    assert_not_account_code(result);
    assert_eq!(w.snapshot(&bonds, &notes)?, before);

    // BEFORE THE DEADLINE: ONLY TO THE DEPOSITOR, FOR THE LOAN AND THE FEE
    // --------------------------------------------------------------------------------------------

    assert!(w.tip() < first_deal.deadline);
    // a payment the pool does not accept goes back to its sender from this block on
    let reclaim_at = deadline + 20;
    // the buyer pays the loan and the fee, and is not the depositor
    let (purchase, purchase_note) = w
        .bid(Buyer, defaulted.bond, POOL_REDEMPTION, reclaim_at)
        .await?;
    // the depositor pays one unit less than the loan and the fee
    let (_, underpaid_note) = w
        .bid(Fund, redeemed.bond, POOL_REDEMPTION - 1, reclaim_at)
        .await?;
    let notes = [
        &purchase_note,
        &underpaid_note,
        &redeemed.repayment,
        &defaulted.repayment,
    ];
    let before = w.snapshot(&bonds, &notes)?;
    let result = w.try_execute(&purchase_note).await?;
    assert_transaction_executor_error!(
        result,
        MasmError::from_static_str(pool::ERR_ONLY_DEPOSITOR_BEFORE_DEADLINE)
    );
    let result = w.try_execute(&underpaid_note).await?;
    assert_transaction_executor_error!(
        result,
        MasmError::from_static_str(pool::ERR_REDEMPTION_UNDERPAID)
    );
    assert_eq!(w.snapshot(&bonds, &notes)?, before);

    // the depositor pays the loan and the fee, and the pool sends the bond back
    let (redemption, redemption_note) = w
        .bid(Fund, redeemed.bond, POOL_REDEMPTION, reclaim_at)
        .await?;
    w.release(Fund, &redemption, &redemption_note).await?;
    assert!(w.tip() < first_deal.deadline);
    // the deal is closed: the pool cannot be paid for that bond a second time
    let result = w.try_execute(&underpaid_note).await?;
    assert_transaction_executor_error!(result, MasmError::from_static_str(pool::ERR_NO_DEAL));
    w.collect_and_burn(Fund, &redeemed).await?;

    // FROM THE DEADLINE ON: TO WHOEVER PAYS THE LOAN AND THE FEE
    // --------------------------------------------------------------------------------------------

    // the fund did not redeem the second bond
    assert!(w.tip() < deadline);
    w.chain.prove_until_block(deadline)?;
    w.audit("deadline reached")?;
    w.assert_held_by(defaulted.bond, Pool);
    // one unit less than the loan and the fee still does not buy the bond
    let (_, short_note) = w
        .bid(Buyer, defaulted.bond, POOL_REDEMPTION - 1, reclaim_at)
        .await?;
    let notes = [
        &purchase_note,
        &short_note,
        &redeemed.repayment,
        &defaulted.repayment,
    ];
    let before = w.snapshot(&bonds, &notes)?;
    let result = w.try_execute(&short_note).await?;
    assert_transaction_executor_error!(
        result,
        MasmError::from_static_str(pool::ERR_REDEMPTION_UNDERPAID)
    );
    assert_eq!(w.snapshot(&bonds, &notes)?, before);
    // the note the pool had to refuse before the deadline now fills
    w.release(Buyer, &purchase, &purchase_note).await?;

    // the borrower's repayment goes to the buyer: not to the pool, and not to the first fund
    let notes = [&redeemed.repayment, &defaulted.repayment];
    let before = w.snapshot(&bonds, &notes)?;
    assert_eq!(before.spent, [true, false]);
    let result = w.try_collect(Pool, &defaulted).await?;
    assert_not_account_code(result);
    for who in [Fund, Other] {
        let result = w.try_collect(who, &defaulted).await?;
        assert_transaction_executor_error!(
            result,
            ERR_VAULT_NON_FUNGIBLE_ASSET_TO_REMOVE_NOT_FOUND
        );
    }
    assert_eq!(w.snapshot(&bonds, &notes)?, before);
    w.collect_and_burn(Buyer, &defaulted).await?;

    // A REFUSED PAYMENT RETURNS TO ITS SENDER
    // --------------------------------------------------------------------------------------------

    // not before the block the note names
    assert!(w.tip() < reclaim_at);
    let attempt = w.try_take(Fund, &underpaid_note, vec![]).await?;
    assert_transaction_executor_error!(attempt, ERR_NOTE_ACTIVE_ACCOUNT_IS_NOT_TARGET_ACCOUNT);
    w.chain.prove_until_block(reclaim_at)?;
    // from then on the pool cannot take it, and nobody but the sender can
    for who in [Pool, Buyer] {
        let attempt = w.try_take(who, &underpaid_note, vec![]).await?;
        assert_transaction_executor_error!(attempt, ERR_NOTE_ACTIVE_ACCOUNT_IS_NOT_TARGET_ACCOUNT);
    }
    w.take(Fund, &underpaid_note, vec![]).await?;
    w.take(Buyer, &short_note, vec![]).await?;
    w.audit("refused payments reclaimed")?;

    assert_eq!(w.cash_of(Borrower)?, 0);
    assert_eq!(
        w.cash_of(Fund)?,
        2 * LOAN - POOL_REDEMPTION + REPAYMENT + POOL_REDEMPTION - 1
    );
    assert_eq!(w.cash_of(Pool)?, 2 * POOL_REDEMPTION);
    assert_eq!(w.cash_of(Buyer)?, REPAYMENT + POOL_REDEMPTION - 1);
    assert!(w.bonds.in_transit().is_empty());
    // what nobody can take any more: the accomplice's unit
    assert_eq!(w.money.in_transit_amount(FUNGIBLE), 1);
    Ok(())
}

// CONTROLLED COMPOSABILITY
// ================================================================================================

/// The bond faucet with the protocol's allowlist as its receive policy: the bond goes into an
/// account only if the originator has listed it.
///
/// The fund and the pool start on the list. The other lender does not: it holds the loan amount
/// and the fund's offer, and cannot take the bond until the originator lists it.
#[tokio::test]
async fn only_listed_accounts_take_the_bond() -> Result<()> {
    let mut w = World::new(Some(&[Fund, Pool]), &[]).await?;
    assert_eq!(
        PARTIES.map(|who| w.is_listed(who).unwrap()),
        [false, true, true, false, false]
    );
    // the fund also buys one bond back and pays the fee of a redemption
    w.mint(Fund, 2 * PRINCIPAL + LOAN).await?;
    w.mint(Borrower, 2 * INTEREST).await?;
    w.mint(Pool, 2 * LOAN).await?;
    w.mint(Other, LOAN).await?;

    // 1. WITH THE FUND AND THE POOL LISTED, ISSUANCE AND DEPOSIT WORK
    // --------------------------------------------------------------------------------------------

    // the borrower never holds a bond, so it needs no listing
    let first = w.issue().await?;
    let second = w.issue().await?;
    w.audit("issued")?;
    let bonds = [first.bond, second.bond];
    for bond in bonds {
        w.assert_held_by(bond, Fund);
    }
    let deposit = w.list(Fund, Pool, first.bond, LOAN).await?;
    w.settle(&deposit).await?;
    w.assert_held_by(first.bond, Pool);

    // 2. AN ACCOUNT THAT IS NOT LISTED CANNOT TAKE THE BOND
    // --------------------------------------------------------------------------------------------

    let unvetted = w.list(Fund, Other, second.bond, LOAN).await?;
    let notes = [&unvetted.listing, &first.repayment, &second.repayment];
    let before = w.snapshot(&bonds, &notes)?;
    let result = w.try_fill(&unvetted).await?;
    assert_transaction_executor_error!(result, ERR_ACCOUNT_IS_NOT_ALLOWED);
    assert_eq!(w.snapshot(&bonds, &notes)?, before);

    // after the originator lists it, the same note fills
    w.set_listed(Other, true).await?;
    w.settle(&unvetted).await?;
    w.assert_held_by(second.bond, Other);

    // 3. A DELISTED POOL
    // --------------------------------------------------------------------------------------------

    w.set_listed(Pool, false).await?;
    // it cannot receive another bond
    let offer = w.list(Other, Pool, second.bond, LOAN).await?;
    let notes = [&offer.listing, &first.repayment, &second.repayment];
    let before = w.snapshot(&bonds, &notes)?;
    let result = w.try_fill(&offer).await?;
    assert_transaction_executor_error!(result, ERR_ACCOUNT_IS_NOT_ALLOWED);
    assert_eq!(w.snapshot(&bonds, &notes)?, before);
    // the fund, which is listed, takes that offer instead
    let offer = Trade {
        buyer: Fund,
        sale: BondSale {
            buyer_id: w.id(Fund),
            ..offer.sale
        },
        ..offer
    };
    w.settle(&offer).await?;
    w.assert_held_by(second.bond, Fund);

    // The bond the pool already holds stays in its vault, and the pool can still part with it:
    // the list is the receive policy and says nothing about sending. It can collect the
    // borrower's repayment, which returns the bond to the faucet (executed, not submitted).
    w.assert_held_by(first.bond, Pool);
    w.try_collect(Pool, &first).await??;
    // And it can send the bond to a listed account: the fund redeems it.
    let redemption = w.list(Pool, Fund, first.bond, REDEMPTION).await?;
    w.settle(&redemption).await?;
    w.assert_held_by(first.bond, Fund);

    // 4. REPAYMENT AND BURN
    // --------------------------------------------------------------------------------------------

    // The faucet is not on its own list and takes the returned bonds: it is exempt.
    for loan in [&first, &second] {
        w.collect_and_burn(Fund, loan).await?;
    }
    assert!(w.money.in_transit().is_empty() && w.bonds.in_transit().is_empty());
    Ok(())
}
