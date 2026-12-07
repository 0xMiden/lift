//! Local wallets and transaction execution for the LIFT issuance tests.
use std::sync::LazyLock;

use anyhow::{Context, Result};
use drex_atomic_ccb::cash::{
    create_brl_faucet, fresh_seal_seed, runs_transfer_policy, same_details, sealed_output,
};
use drex_atomic_ccb::contracts::CcbContracts;
use drex_atomic_ccb::loan::{
    Approval, FundOpening, LoanTerms, ccb_asset, open_reserve, private_brl_note,
    private_payment_recipient, settlement_args,
};
use drex_atomic_ccb::offer::Offer;
use miden_protocol::account::auth::AuthSecretKey;
use miden_protocol::account::{Account, AccountComponent, AccountId, AccountType};
use miden_protocol::asset::{FungibleAsset, NonFungibleAsset};
use miden_protocol::crypto::ecdh::ecgfp5::SecretKey;
use miden_protocol::note::{Note, NoteRecipient, NoteType, PartialNote};
use miden_protocol::testing::account_id::ACCOUNT_ID_FEE_FAUCET;
use miden_protocol::transaction::{
    ExecutedTransaction, InputNote, InputNotes, ProvenTransaction, RawOutputNote,
    TransactionVerifier,
};
use miden_protocol::{MIN_PROOF_SECURITY_LEVEL, ONE, Word};
use miden_standards::account::auth::{
    Approver, AuthSingleSig, FeeConversionInfo, commit_fee_conversion_info,
};
use miden_standards::account::faucets::{AssetStatus, NonFungibleFaucet};
use miden_standards::account::wallets::BasicWallet;
use miden_standards::note::P2idNote;
use miden_standards::tx_script::SendNotesTransactionScript;
use miden_testing::{MockChain, MockChainNote, MockTransactionBuilder};
use miden_tx::auth::BasicAuthenticator;
use miden_tx::{LocalTransactionProver, TransactionExecutor};

pub(super) const PRINCIPAL: u64 = 1_000_000_000; // 1,000 BRL in base units.
pub(super) const EXPIRY: u32 = 12;

/// What the fund holds before any loan.
pub(super) const FUND_BALANCE: u64 = 2 * PRINCIPAL;

/// The BRL faucet as provisioning builds it, with a fixed issuer decryption key. Every test
/// chain starts from this same undeployed account.
static BRL: LazyLock<(Account, AuthSecretKey)> = LazyLock::new(|| {
    let key = AuthSecretKey::new_falcon512_eidos();
    let mut faucet = create_brl_faucet(
        [5; 32],
        Approver::from(&key.public_key()),
        issuer_key().public_key(),
    )
    .unwrap();
    fund_fees(&mut faucet).unwrap();
    (faucet, key)
});

/// The secret only the BRL issuer holds.
pub(super) fn issuer_key() -> SecretKey {
    SecretKey::from_bytes(&[7; 40]).unwrap()
}

pub(super) fn brl_faucet() -> AccountId {
    BRL.0.id()
}

/// The faucet's transaction signing key, which provisioning holds.
#[allow(dead_code)]
pub(super) fn brl_signer() -> &'static AuthSecretKey {
    &BRL.1
}

pub(super) fn brl(amount: u64) -> FungibleAsset {
    FungibleAsset::new(brl_faucet(), amount).unwrap()
}

pub(super) struct Wallet {
    pub account: Account,
    pub key: AuthSecretKey,
}

impl Wallet {
    fn new(seed: u8, kind: AccountType, approval: Option<&AccountComponent>) -> Result<Self> {
        let key = AuthSecretKey::new_falcon512_eidos();
        let signer = Approver::new(key.public_key().to_commitment(), key.auth_scheme());
        let mut builder = Account::builder([seed; 32])
            .account_type(kind)
            .with_component(BasicWallet)
            .with_component(AuthSingleSig::new(signer));
        if let Some(component) = approval {
            builder = builder.with_component(component.clone());
        }
        let mut account = builder.build()?;
        fund_fees(&mut account)?;
        Ok(Self { account, key })
    }

    fn transaction<'a>(&self, chain: &'a MockChain) -> MockTransactionBuilder<'a> {
        signed_transaction(
            chain.build_transaction(self.account.clone()),
            chain.fee_faucet_id(),
            &self.key,
        )
    }

    /// Receiving a token whose faucet runs transfer callbacks reads that faucet's state.
    pub async fn claim(&self, chain: &MockChain, note: &Note) -> Result<ExecutedTransaction> {
        let mut faucets = Vec::new();
        for asset in note.assets().iter() {
            if runs_transfer_policy(asset.faucet_id()) {
                faucets.push(chain.get_foreign_account_inputs(asset.faucet_id())?);
            }
        }
        let tx = self.transaction(chain).foreign_accounts(faucets);
        consume_private(chain, tx, note).await
    }

    pub fn commit(&mut self, chain: &mut MockChain, tx: ExecutedTransaction) -> Result<()> {
        let patch = tx.account_patch().clone();
        include(chain, prove(tx)?)?;
        self.account.apply_patch(&patch)?;
        Ok(())
    }
}

fn signed_transaction<'a>(
    builder: MockTransactionBuilder<'a>,
    fee_faucet: AccountId,
    key: &AuthSecretKey,
) -> MockTransactionBuilder<'a> {
    let (args, advice) = commit_fee_conversion_info(
        FeeConversionInfo::one_to_one(fee_faucet),
        Word::from([21u32, 22, 23, 24]),
    );
    // Only a transaction that seals a private BRL note gets an encryption seed, as in the wallets.
    builder
        .authenticator(Some(BasicAuthenticator::new(std::slice::from_ref(key))))
        .auth_args(args)
        .add_advice_map_entry(args, advice)
        .ies_seal_seed(None)
}

/// The notes a transaction created, as the chain will record them.
pub(super) fn sealed(note: &Note, tx: &ExecutedTransaction) -> Result<Note> {
    sealed_output(
        note,
        tx.output_notes()
            .iter()
            .map(|output| (output.header(), output.attachments())),
    )
}

/// Whether any confirmed note has these contents, whatever was attached when it was sealed.
pub(super) fn is_published(chain: &MockChain, note: &Note) -> bool {
    chain.committed_notes().values().any(|published| {
        same_details(
            note,
            match published {
                MockChainNote::Private(note, _) => note.header(),
                MockChainNote::Public(note, _) => note.header(),
            },
        )
    })
}

fn fund_fees(account: &mut Account) -> Result<()> {
    account.set_nonce(ONE)?;
    let fee_token = FungibleAsset::new(ACCOUNT_ID_FEE_FAUCET.try_into()?, 10_000_000)?;
    account.vault_mut().add_asset(fee_token.into())?;
    Ok(())
}

pub(super) struct Loan {
    pub offer: Offer,
    pub terms: LoanTerms,
    pub fund_opening: FundOpening,
    pub payout: NoteRecipient,
    pub reserve: NoteRecipient,
    pub debtor_signature: Approval,
}

impl Loan {
    pub fn approvals(&self, scd: &Wallet, deposit: &Note) -> [Approval; 2] {
        let link = self
            .debtor_signature
            .authorize_deposit(&scd.key, deposit.id(), &self.payout);
        [self.debtor_signature.clone(), link]
    }
}

pub(super) struct Market {
    pub chain: MockChain,
    pub debtor: Wallet,
    pub fund: Wallet,
    pub scd: Wallet,
    pub faucet: AccountId,
    pub faucet_account: Account,
    faucet_key: AuthSecretKey,
    pub contracts: CcbContracts,
    pub bond: NonFungibleAsset,
    /// The fund's initial BRL as the faucet's mint transaction sealed it.
    #[allow(dead_code)]
    pub mint: Note,
}

impl Market {
    /// Deploy the accounts, then mint the fund's BRL and claim it in two transactions, the way
    /// provisioning funds the FIDC.
    pub async fn new() -> Result<Self> {
        let contracts = CcbContracts::compile(brl_faucet())?;
        let approval = Some(contracts.approval_component());
        let debtor = Wallet::new(1, AccountType::Private, approval)?;
        let mut fund = Wallet::new(2, AccountType::Private, None)?;
        let scd = Wallet::new(3, AccountType::Private, approval)?;
        let faucet_key = AuthSecretKey::new_falcon512_eidos();
        let mut faucet = contracts.create_faucet(
            [4; 32],
            scd.account.id(),
            Approver::from(&faucet_key.public_key()),
        )?;
        fund_fees(&mut faucet)?;
        let bond = ccb_asset(
            faucet.id(),
            b"LIFT test CCB",
            Word::from([39u32, 28, 17, 96]),
        );
        let mut chain = MockChain::builder().verification_base_fee(500);
        for account in [
            &debtor.account,
            &fund.account,
            &scd.account,
            &faucet,
            &BRL.0,
        ] {
            chain.add_account(account.clone())?;
        }
        let mut chain = chain.build()?;

        let note: Note = P2idNote::builder()
            .sender(brl_faucet())
            .target(fund.account.id())
            .asset(brl(FUND_BALANCE))
            .note_type(NoteType::Private)
            .serial_number(Word::from([11u32, 12, 13, 14]))
            .build()?
            .into();
        let note = drex_atomic_ccb::cash::attach_issuer_to_mint(&note, &BRL.0)?;
        let script = SendNotesTransactionScript::new(
            &BRL.0.code_interface(),
            &[PartialNote::from(note.clone())],
        )?;
        let tx = signed_transaction(
            chain.build_transaction(brl_faucet()),
            chain.fee_faucet_id(),
            &BRL.1,
        )
        .send_notes_script(&script)
        .expected_output_note(RawOutputNote::Full(note.clone()))
        .ies_seal_seed(Some(fresh_seal_seed()))
        .build()?
        .execute()
        .await?;
        let mint = sealed(&note, &tx)?;
        chain.add_pending_executed_transaction(&tx)?;
        chain.prove_next_block()?;
        let tx = fund.claim(&chain, &mint).await?;
        chain.add_pending_executed_transaction(&tx)?;
        chain.prove_next_block()?;
        fund.account.apply_patch(tx.account_patch())?;

        Ok(Self {
            chain,
            mint,
            debtor,
            fund,
            scd,
            faucet: faucet.id(),
            faucet_account: faucet,
            faucet_key,
            contracts,
            bond,
        })
    }

    pub fn offer(&self, buyer: AccountId) -> Result<Loan> {
        let payout = private_payment_recipient(self.debtor.account.id());
        let fund_opening = FundOpening::new(buyer);
        let offer = Offer {
            nonce: Word::from([7u32; 4]),
            genesis: self.chain.block_header(0).commitment(),
            scd: self.scd.account.id(),
            borrower: self.debtor.account.id(),
            installment: PRINCIPAL,
            maturity_unix: 1_800_000_000,
            accept_before: EXPIRY - 2,
            principal: brl(PRINCIPAL),
            bond: self.bond,
            refund_height: EXPIRY,
        };
        let terms = offer.loan_terms();
        let reserve = terms.reserve_recipient(&self.contracts, buyer, &fund_opening)?;
        let debtor_signature = terms.approve_as_debtor(self.debtor.account.id(), &self.debtor.key);
        Ok(Loan {
            offer,
            terms,
            fund_opening,
            payout,
            reserve,
            debtor_signature,
        })
    }

    /// The FIDC's wallet sends BRL to the reserve. The reserve opening allows its
    /// holder to reconstruct the note for settlement or refund after the deposit is included.
    pub async fn deposit(
        &mut self,
        reserve: &NoteRecipient,
        amount: FungibleAsset,
    ) -> Result<Note> {
        let tx = self.funding(reserve, amount)?.build()?.execute().await?;
        let payment = private_brl_note(self.fund.account.id(), reserve.digest(), amount)?;
        // The BRL faucet's attachment gives the reserve its ID. The FIDC reads it from its own
        // transaction before handing the note to the SCD.
        let note = sealed(&open_reserve(payment, reserve)?, &tx)?;
        self.fund.commit(&mut self.chain, tx)?;
        assert!(self.chain.is_note_committed(&note.id()));
        Ok(note)
    }

    /// The FIDC's funding transaction. Sending BRL runs the faucet's policy, which needs the
    /// faucet's state, the reserve's spending rules and an encryption seed.
    pub fn funding(
        &self,
        reserve: &NoteRecipient,
        amount: FungibleAsset,
    ) -> Result<MockTransactionBuilder<'_>> {
        let payment = private_brl_note(self.fund.account.id(), reserve.digest(), amount)?;
        let script = SendNotesTransactionScript::new(
            &self.fund.account.code_interface(),
            std::slice::from_ref(&payment),
        )?;
        Ok(self
            .fund
            .transaction(&self.chain)
            .send_notes_script(&script)
            .expected_output_note(RawOutputNote::Full(open_reserve(payment, reserve)?))
            .foreign_accounts([self.chain.get_foreign_account_inputs(brl_faucet())?])
            .ies_seal_seed(Some(fresh_seal_seed())))
    }

    pub async fn settle(
        &self,
        funding: &Note,
        payout: &NoteRecipient,
        approvals: [Approval; 2],
    ) -> Result<ExecutedTransaction> {
        let tx = self.settlement(funding, payout, approvals)?;
        consume_private(&self.chain, tx, funding).await
    }

    pub fn faucet_transaction(&self) -> MockTransactionBuilder<'_> {
        signed_transaction(
            self.chain.build_transaction(self.faucet_account.clone()),
            self.chain.fee_faucet_id(),
            &self.faucet_key,
        )
    }

    pub fn settlement(
        &self,
        funding: &Note,
        payout: &NoteRecipient,
        [debtor, scd]: [Approval; 2],
    ) -> Result<MockTransactionBuilder<'_>> {
        let args = settlement_args(funding.id(), payout, debtor, scd);
        Ok(self
            .faucet_transaction()
            .extend_note_args(args.note_args().clone())
            .extend_advice_inputs(args.advice_inputs().clone())
            .foreign_accounts([
                self.chain
                    .get_foreign_account_inputs(self.debtor.account.clone())?,
                self.chain
                    .get_foreign_account_inputs(self.scd.account.clone())?,
                self.chain.get_foreign_account_inputs(brl_faucet())?,
            ])
            .ies_seal_seed(Some(fresh_seal_seed())))
    }

    #[allow(dead_code)]
    pub fn faucet_key(&self) -> &AuthSecretKey {
        &self.faucet_key
    }

    pub fn status(&self) -> Result<AssetStatus> {
        Ok(NonFungibleFaucet::get_asset_status(
            self.faucet_account.storage(),
            self.bond.to_value_word(),
        )?)
    }
}

// The mock's ID-only input lookup resolves public notes. For a private note the holder
// supplies its opening and authenticates it with the inclusion proof for its published ID.
pub(super) async fn consume_private(
    chain: &MockChain,
    builder: MockTransactionBuilder<'_>,
    note: &Note,
) -> Result<ExecutedTransaction> {
    let proof = chain
        .committed_notes()
        .get(&note.id())
        .context("private note was not published")?
        .inclusion_proof()
        .clone();
    let tx = builder
        .required_block(proof.location().block_num())
        .build()?;
    let inputs = InputNotes::new(vec![InputNote::Authenticated {
        note: note.clone(),
        proof,
    }])?;
    let mut executor = TransactionExecutor::new(&tx).with_source_manager(tx.source_manager());
    if let Some(auth) = tx.authenticator() {
        executor = executor.with_authenticator(auth);
    }
    Ok(executor
        .execute_transaction(
            tx.account().id(),
            tx.tx_inputs().block_header().block_num(),
            inputs,
            tx.tx_args().clone(),
        )
        .await?)
}

pub(super) fn prove(tx: ExecutedTransaction) -> Result<ProvenTransaction> {
    let proof = LocalTransactionProver::default().prove(tx)?;
    assert!(
        TransactionVerifier::new(MIN_PROOF_SECURITY_LEVEL)
            .verify(&proof)?
            .is_complete()
    );
    Ok(proof)
}

pub(super) fn include(chain: &mut MockChain, tx: ProvenTransaction) -> Result<()> {
    chain.add_pending_proven_transaction(tx);
    chain.prove_next_block()?;
    Ok(())
}

pub(super) fn assert_rejected<T>(result: Result<T>, expected: &str) {
    let error = result.err().expect("expected rejection");
    let reason = format!("{error:#}");
    assert!(
        reason.contains(expected),
        "expected {expected:?}, got {reason}"
    );
}
