mod dashboard;

use std::{fs, io::ErrorKind, path::PathBuf, sync::Arc};

use anyhow::{Context, Result, ensure};
use axum::{
    Router,
    body::Bytes,
    extract::{Path, State},
    routing::{get, post},
};
use drex_atomic_ccb::{
    cash::{check_cash_note, same_details},
    messages::{MessageKind, Role},
    offer::{BorrowerAcceptance, Offer, SignedOffer, decode_message},
};
use drex_borrower::{scd_signing_key, tip};
use drex_participant::{
    ApiError, Messenger, agreements,
    deployment::Options,
    files::{private_dir, save},
    run_operation, serve,
    wallet::{BRL_FAUCET, ParticipantWallet, approval_key, claim_notes, read_setting},
};
use miden_protocol::{
    Word,
    account::{AccountId, auth::Signature},
    note::Note,
    utils::serde::Serializable,
};
use tokio::sync::Mutex;

struct Borrower {
    state: PathBuf,
    wallet: ParticipantWallet,
    brl: AccountId,
    messenger: Arc<Messenger>,
}

#[tokio::main]
async fn main() -> Result<()> {
    Options::run(Role::Borrower, serve_backend).await
}

async fn serve_backend(state: PathBuf, wallet: ParticipantWallet) -> Result<()> {
    let brl = read_setting(&wallet.client, BRL_FAUCET)
        .await?
        .context("wallet has no BRL faucet")?;
    let messenger = Arc::new(Messenger::load(
        &state,
        wallet.genesis,
        Role::Borrower,
        wallet.account,
    )?);
    let backend = Borrower {
        state,
        wallet,
        brl,
        messenger: messenger.clone(),
    };

    let api = Router::new()
        .route("/dashboard", get(dashboard::overview))
        .route("/public-key", get(public_key))
        .route("/loans", post(register_loan))
        .route("/loans/{loan}/accept", post(accept_offer))
        .route("/loans/{loan}/claim", post(claim_payment))
        .with_state(Arc::new(Mutex::new(backend)));
    let inbox = messenger.clone().inbox();
    serve(messenger, api, inbox).await
}

async fn public_key(State(borrower): State<Arc<Mutex<Borrower>>>) -> Result<Vec<u8>, ApiError> {
    let borrower = borrower.lock().await;
    let account = borrower.wallet.account;
    let key = approval_key(&borrower.wallet.client, account).await?;
    Ok((account, key.public_key()).to_bytes())
}

async fn register_loan(
    State(borrower): State<Arc<Mutex<Borrower>>>,
    body: Bytes,
) -> Result<String, ApiError> {
    let offer: Offer = decode_message(&body)?;
    let borrower = borrower.lock().await;
    borrower.check_offer(&offer)?;
    offer.validate_terms()?;
    Ok(agreements::register(
        &borrower.state,
        offer.bond.to_id_word(),
        &offer,
    )?)
}

async fn accept_offer(
    State(borrower): State<Arc<Mutex<Borrower>>>,
    Path(loan): Path<String>,
) -> Result<String, ApiError> {
    run_operation(borrower, async move |borrower| {
        let offer = agreements::load(&borrower.state, &loan)?;
        borrower.accept_offer(offer).await
    })
    .await
}

async fn claim_payment(
    State(borrower): State<Arc<Mutex<Borrower>>>,
    Path(loan): Path<String>,
) -> Result<String, ApiError> {
    run_operation(borrower, async move |borrower| {
        let offer = agreements::load(&borrower.state, &loan)?;
        borrower.claim_payment(offer).await
    })
    .await
}

impl Borrower {
    fn check_offer(&self, expected: &Offer) -> Result<()> {
        ensure!(
            expected.genesis == self.wallet.genesis && expected.borrower == self.wallet.account,
            "agreement belongs to a different chain or borrower"
        );
        ensure!(
            expected.principal.faucet_id() == self.brl,
            "principal uses a different BRL token"
        );
        self.messenger.check_peer_account(Role::Scd, expected.scd)?;
        self.messenger.check_ccb_issuer(expected.bond.faucet_id())
    }

    fn loan_dir(&self, offer: &Offer) -> PathBuf {
        self.state
            .join("loan/borrower")
            .join(offer.commitment().to_hex())
    }

    async fn accept_offer(&mut self, expected: Offer) -> Result<String> {
        self.check_offer(&expected)?;
        let id = self.wallet.account;
        self.wallet.client.sync_state().await?;
        let account = self
            .wallet
            .client
            .get_account(id)
            .await?
            .context("borrower wallet is missing")?;
        ensure!(
            expected.borrower == account.id() && !account.is_new(),
            "agreement belongs to a different borrower"
        );

        let loan = self.loan_dir(&expected);
        let consent = loan.join("consent.bin");
        let key = approval_key(&self.wallet.client, id).await?;
        let (height, signature, new_receipt) = match fs::read(&consent) {
            Ok(bytes) => {
                let (height, signature): (u32, Signature) = decode_message(&bytes)?;
                (height, signature, false)
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {
                let (height, signature) =
                    if tip(self.wallet.rpc.as_ref()).await? >= expected.accept_before {
                        self.messenger
                            .prior_consent(expected.commitment())
                            .await
                            .context("offer expired and the SCD could not return a prior consent")?
                    } else {
                        let signed = self.signed_offer(&expected)?;
                        let (scd_key, height) =
                            scd_signing_key(self.wallet.rpc.as_ref(), &expected, &signed).await?;
                        (height, signed.accept(&expected, scd_key, height, &key)?)
                    };
                (height, signature, true)
            }
            Err(error) => return Err(error.into()),
        };
        ensure!(
            height < expected.accept_before,
            "consent was recorded after the cutoff"
        );
        expected.verify_acceptance(&key.public_key(), signature.clone())?;
        if new_receipt {
            private_dir(&loan)?;
            save(&consent, &(height, &signature).to_bytes())?;
        }
        let acceptance = BorrowerAcceptance {
            signature,
            witness: (&account).into(),
        };
        let message = self
            .messenger
            .send(MessageKind::Acceptance, acceptance.to_bytes())
            .await?;
        Ok(format!(
            "accepted offer at block {height} message {message}"
        ))
    }

    fn signed_offer(&self, expected: &Offer) -> Result<SignedOffer> {
        let (signed, different_terms) = self.incoming_offer(expected)?;
        signed.context(if different_terms {
            "offer differs from the borrower's agreed terms"
        } else {
            "no signed offer for this loan"
        })
    }

    fn incoming_offer(&self, expected: &Offer) -> Result<(Option<SignedOffer>, bool)> {
        let mut different_terms = false;
        let signed = self.messenger.latest_witness(
            MessageKind::Offer,
            expected.bond.to_id_word(),
            |signed: SignedOffer| {
                different_terms |= signed.offer.bond == expected.bond && signed.offer != *expected;
                (signed.offer == *expected)
                    .then(|| (signed.witness.nonce().as_canonical_u64(), signed))
            },
        )?;
        Ok((signed, different_terms))
    }

    /// The SCD delivers the payment as its settlement sealed it. It must be the agreed
    /// principal for this wallet, carrying only the BRL issuer's attachment.
    fn payment_note(&self, offer: &Offer) -> Result<Option<Note>> {
        let account = self.wallet.account;
        let commitment = offer.commitment();
        self.messenger.find_message(
            MessageKind::BorrowerClaim,
            commitment,
            |(loan, note): (Word, Note)| {
                let agreed = offer
                    .loan_terms()
                    .payment_receipt(account, note.recipient())
                    .ok()?;
                (loan == commitment
                    && same_details(&agreed, note.header())
                    && check_cash_note(&note, self.brl).is_ok())
                .then_some(note)
            },
        )
    }

    async fn claim_payment(&mut self, offer: Offer) -> Result<String> {
        self.check_offer(&offer)?;
        let note = self
            .payment_note(&offer)?
            .context("no matching BRL payment for this loan")?;

        let loan = self.loan_dir(&offer);
        private_dir(&loan)?;
        let (id, block) =
            claim_notes(&mut self.wallet, &loan.join("claim.transaction"), &[&note]).await?;
        Ok(format!("borrower-claim {id} block {block}"))
    }
}
