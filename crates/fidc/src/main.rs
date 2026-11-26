mod dashboard;
mod funding;

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::ErrorKind,
    path::PathBuf,
    sync::Arc,
};

use anyhow::{Context, Result, ensure};
use axum::{
    Router,
    body::Bytes,
    extract::{Path, State},
    routing::{get, post},
};
use drex_atomic_ccb::{
    cash::{check_cash_note, same_details},
    contracts::CcbContracts,
    loan::{FundOpening, LoanTerms, open_reserve, private_brl_note},
    messages::{MessageKind, Role},
    offer::decode_message,
};
use drex_fidc::refund_principal;
use drex_participant::{
    ApiError, Messenger, agreements,
    deployment::Options,
    files::{private_dir, save},
    run_operation, serve,
    wallet::{BRL_FAUCET, ParticipantWallet, claim_notes, read_setting},
};
use miden_client::rpc::{NodeRpcClient, RpcError};
use miden_protocol::{Word, note::Note, utils::serde::Serializable};
use tokio::sync::Mutex;

struct Fidc {
    state: PathBuf,
    wallet: ParticipantWallet,
    contracts: CcbContracts,
    messenger: Arc<Messenger>,
    previous_reserves: BTreeMap<Word, BTreeSet<Word>>,
}

#[tokio::main]
async fn main() -> Result<()> {
    Options::run(Role::Fidc, serve_backend).await
}

async fn serve_backend(state: PathBuf, wallet: ParticipantWallet) -> Result<()> {
    let brl_faucet = read_setting(&wallet.client, BRL_FAUCET)
        .await?
        .context("wallet has no BRL faucet")?;
    let contracts = CcbContracts::compile(brl_faucet)?;
    let mut previous_reserves = BTreeMap::<_, BTreeSet<_>>::new();
    for note in agreements::reserve_records::<Note>(&state, "fidc-reserve.note")? {
        let (ccb, commitment) = LoanTerms::reserve_keys(&note).context("invalid local reserve")?;
        previous_reserves.entry(ccb).or_default().insert(commitment);
    }
    let messenger = Arc::new(Messenger::load(
        &state,
        wallet.genesis,
        Role::Fidc,
        wallet.account,
    )?);
    let backend = Fidc {
        state,
        wallet,
        contracts,
        messenger: messenger.clone(),
        previous_reserves,
    };

    let api = Router::new()
        .route("/dashboard", get(dashboard::overview))
        .route("/loans", post(register_loan))
        .route("/loans/{loan}/reserve", post(fund_reserve))
        .route("/loans/{loan}/claim", post(claim_ccb))
        .route("/loans/{loan}/refund", post(refund))
        .route("/legacy-reserves/{commitment}/refund", post(refund_legacy))
        .with_state(Arc::new(Mutex::new(backend)));
    let inbox = messenger.clone().inbox();
    serve(messenger, api, inbox).await
}

async fn register_loan(
    State(fidc): State<Arc<Mutex<Fidc>>>,
    body: Bytes,
) -> Result<String, ApiError> {
    let agreement @ (genesis, terms): (Word, LoanTerms) = decode_message(&body)?;
    let fidc = fidc.lock().await;
    fidc.check_terms(genesis, &terms)?;
    fidc.check_registration(&terms).await?;
    Ok(agreements::register(
        &fidc.state,
        terms.bond.to_id_word(),
        &agreement,
    )?)
}

async fn fund_reserve(
    State(fidc): State<Arc<Mutex<Fidc>>>,
    Path(loan): Path<String>,
) -> Result<String, ApiError> {
    run_operation(fidc, async move |fidc| {
        let (genesis, terms) = agreements::load(&fidc.state, &loan)?;
        fidc.fund_reserve(genesis, terms).await
    })
    .await
}

async fn claim_ccb(
    State(fidc): State<Arc<Mutex<Fidc>>>,
    Path(loan): Path<String>,
) -> Result<String, ApiError> {
    run_operation(fidc, async move |fidc| {
        let (genesis, terms) = agreements::load(&fidc.state, &loan)?;
        fidc.claim_ccb(genesis, terms).await
    })
    .await
}

async fn refund(
    State(fidc): State<Arc<Mutex<Fidc>>>,
    Path(loan): Path<String>,
) -> Result<String, ApiError> {
    run_operation(fidc, async move |fidc| {
        let (genesis, terms) = agreements::load(&fidc.state, &loan)?;
        fidc.refund(genesis, terms).await
    })
    .await
}

async fn refund_legacy(
    State(fidc): State<Arc<Mutex<Fidc>>>,
    Path(commitment): Path<String>,
) -> Result<String, ApiError> {
    let commitment = Word::try_from(commitment.as_str()).map_err(anyhow::Error::from)?;
    run_operation(fidc, async move |fidc| fidc.refund_legacy(commitment).await).await
}

impl Fidc {
    fn check_terms(&self, genesis: Word, terms: &LoanTerms) -> Result<()> {
        ensure!(terms.refund_height > 0, "refund must open after genesis");
        ensure!(
            genesis == self.wallet.genesis,
            "funding terms belong to a different chain"
        );
        ensure!(
            terms.principal.id() == self.contracts.brl_id(),
            "principal uses a different BRL token"
        );
        self.messenger.check_ccb_issuer(terms.bond.faucet_id())
    }

    fn reserve_dir(&self, commitment: Word) -> PathBuf {
        self.state.join("loan/reserves").join(commitment.to_hex())
    }

    async fn check_registration(&self, terms: &LoanTerms) -> Result<()> {
        let id = terms.bond.to_id_word();
        if agreements::has_agreement(&self.state, id)? {
            return Ok(());
        }
        let (tip, _) = self
            .wallet
            .rpc
            .get_block_header_by_number(None, false)
            .await?;
        let Some(commitments) = self.previous_reserves.get(&id) else {
            return funding::check_window(tip.block_num(), terms.refund_height);
        };
        let mut existing = Vec::new();
        for commitment in commitments {
            let dir = self.reserve_dir(*commitment);
            let note: Note = decode_message(&fs::read(dir.join("fidc-reserve.note"))?)?;
            let published_or_pending = match self.wallet.rpc.get_note_by_id(note.id()).await {
                Ok(_) => true,
                Err(RpcError::NoteNotFound(_)) => {
                    funding::saved_funding(&dir.join("funding.transaction"))?.is_some_and(|tx| {
                        tip.block_num() < tx.executed_transaction().expiration_block_num()
                    })
                }
                Err(error) => return Err(error.into()),
            };
            // A settled reserve can still have a pending CCB claim.
            if published_or_pending {
                existing.push(*commitment);
            }
        }
        ensure!(
            existing.is_empty() || existing.contains(&terms.offer_commitment),
            "agreement differs from an existing reserve for this CCB"
        );
        if commitments.contains(&terms.offer_commitment) {
            self.saved_reserve(terms)?;
        }
        if existing.is_empty() {
            funding::check_window(tip.block_num(), terms.refund_height)?;
        }
        Ok(())
    }

    /// The local reserve. Before its funding transaction it is the note as prepared. From
    /// then on it carries the BRL issuer's attachment, which is part of its on-chain ID.
    fn saved_reserve(&self, terms: &LoanTerms) -> Result<Note> {
        let note: Note = decode_message(&fs::read(
            self.reserve_dir(terms.offer_commitment)
                .join("fidc-reserve.note"),
        )?)?;
        let opening = FundOpening::from_serial(note.serial_num())?;
        let account = self.wallet.account;
        let recipient = terms.reserve_recipient(&self.contracts, account, &opening)?;
        let prepared = open_reserve(
            private_brl_note(account, recipient.digest(), terms.principal)?,
            &recipient,
        )?;
        ensure!(
            note == prepared
                || (same_details(&prepared, note.header())
                    && check_cash_note(&note, terms.principal.faucet_id()).is_ok()),
            "local reserve differs from the registered agreement"
        );
        Ok(note)
    }

    async fn fund_reserve(&mut self, genesis: Word, terms: LoanTerms) -> Result<String> {
        self.check_terms(genesis, &terms)?;
        let loan = self.reserve_dir(terms.offer_commitment);
        let account = self.wallet.account;
        private_dir(&loan)?;
        let note_path = loan.join("fidc-reserve.note");
        let previous: Option<Note> = match fs::read(&note_path) {
            Ok(bytes) => Some(decode_message(&bytes)?),
            Err(error) if error.kind() == ErrorKind::NotFound => None,
            Err(error) => return Err(error.into()),
        };
        let opening = match &previous {
            Some(note) => FundOpening::from_serial(note.serial_num())?,
            None => FundOpening::new(account),
        };
        let recipient = terms.reserve_recipient(&self.contracts, account, &opening)?;
        let payment = private_brl_note(account, recipient.digest(), terms.principal)?;
        let prepared = open_reserve(payment.clone(), &recipient)?;
        if let Some(previous) = previous {
            ensure!(
                same_details(&prepared, previous.header()),
                "funding terms differ from the saved reserve"
            );
        } else {
            // Keep the opening before any transaction can spend the BRL.
            save(&note_path, &prepared.to_bytes())?;
        }
        let (reserve, height) = funding::publish(
            &mut self.wallet.client,
            self.wallet.rpc.as_ref(),
            &payment,
            &prepared,
            &note_path,
            &loan.join("funding.transaction"),
            terms.refund_height,
        )
        .await?;
        let message = self
            .messenger
            .send(MessageKind::Reserve, reserve.to_bytes())
            .await?;
        Ok(format!(
            "reserve {} block {height} message {message}",
            reserve.id()
        ))
    }

    fn ccb_note(&self, terms: &LoanTerms, reserve: &Note) -> Result<Option<Note>> {
        let opening = FundOpening::from_serial(reserve.serial_num())?;
        let expected = terms.bond_receipt(&opening)?;
        self.messenger.find_message(
            MessageKind::FidcClaim,
            expected.id().as_word(),
            |note: Note| (note == expected).then_some(note),
        )
    }

    async fn claim_ccb(&mut self, genesis: Word, terms: LoanTerms) -> Result<String> {
        self.check_terms(genesis, &terms)?;
        let reserve = self.saved_reserve(&terms)?;
        let note = self
            .ccb_note(&terms, &reserve)?
            .context("no matching CCB claim for this loan")?;
        let journal = self
            .reserve_dir(terms.offer_commitment)
            .join("claim.transaction");
        let (id, block) = claim_notes(&mut self.wallet, &journal, &[&note]).await?;
        Ok(format!("fidc-claim {id} block {block}"))
    }

    async fn refund(&mut self, genesis: Word, terms: LoanTerms) -> Result<String> {
        self.check_terms(genesis, &terms)?;
        let reserve = self.saved_reserve(&terms)?;
        ensure!(
            refund_principal(self.wallet.account, &reserve)? == terms.principal,
            "unexpected refundable principal"
        );
        self.refund_note(&reserve, terms.offer_commitment, terms.refund_height)
            .await
    }

    async fn refund_legacy(&mut self, commitment: Word) -> Result<String> {
        let path = self.reserve_dir(commitment).join("fidc-reserve.note");
        let reserve: Note = decode_message(&fs::read(path)?)?;
        ensure!(
            LoanTerms::reserve_keys(&reserve).is_some_and(|(_, id)| id == commitment)
                && reserve.script().root() == self.contracts.funding_script().root(),
            "reserve differs from its local funding record"
        );
        let principal = refund_principal(self.wallet.account, &reserve)?;
        ensure!(
            principal.id() == self.contracts.brl_id(),
            "reserve uses a different BRL token"
        );
        let refund_height = reserve.storage().items()[16]
            .as_canonical_u64()
            .try_into()?;
        self.refund_note(&reserve, commitment, refund_height).await
    }

    async fn refund_note(
        &mut self,
        reserve: &Note,
        commitment: Word,
        refund_height: u32,
    ) -> Result<String> {
        let (tip, _) = self
            .wallet
            .rpc
            .get_block_header_by_number(None, false)
            .await?;
        ensure!(
            tip.block_num().as_u32() >= refund_height,
            "reserve is refundable from block {}",
            refund_height
        );
        let journal = self.reserve_dir(commitment).join("refund.transaction");
        let (id, block) = claim_notes(&mut self.wallet, &journal, &[reserve]).await?;
        Ok(format!("refund {id} block {block}"))
    }
}
