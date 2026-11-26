//! Record when a signed consent arrived. Its private account snapshot can be refreshed separately.
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context, Result, ensure};
use axum::{Router, body::Bytes, extract::State, http::StatusCode, routing::post};
use drex_atomic_ccb::{
    messages::{MessageKind, Role},
    offer::{BorrowerAcceptance, Offer, SignedOffer, decode_message},
};
use drex_participant::{
    ApiError, Messenger, PRIOR_CONSENT_PATH, agreements,
    files::{private_dir, save},
    wallet::verify_snapshot,
};
use miden_client::rpc::NodeRpcClient;
use miden_protocol::{
    Hasher, Word,
    account::auth::{PublicKey, Signature},
    block::account_tree::AccountIdKey,
    utils::serde::{Deserializable, Serializable},
};
use miden_standards::account::auth::AuthSingleSig;
use tokio::sync::Mutex;

pub(super) struct Acceptances {
    state: PathBuf,
    rpc: Arc<dyn NodeRpcClient>,
    previous_offers: BTreeMap<Word, BTreeSet<Word>>,
    // V1 has no loan identifier in the consent payload. A signature without an index entry
    // can only match an offer waiting for consent, irrespective of the inbox's history.
    offers: Mutex<BTreeMap<Word, Offer>>,
}

impl Acceptances {
    pub(super) async fn open(state: &Path, rpc: Arc<dyn NodeRpcClient>) -> Result<Self> {
        let (tip, _) = rpc.get_block_header_by_number(None, false).await?;
        let mut offers = BTreeMap::new();
        let mut previous_offers = BTreeMap::<_, BTreeSet<_>>::new();
        for signed in agreements::reserve_records::<SignedOffer>(state, "scd-offer.bin")? {
            let offer = signed.offer;
            let commitment = offer.commitment();
            let id = offer.bond.to_id_word();
            previous_offers.entry(id).or_default().insert(commitment);
            if tip.block_num().as_u32() < offer.accept_before
                && agreements::has_agreement(state, id)?
                && !acceptance_path(state, commitment).try_exists()?
            {
                offers.insert(commitment, offer);
            }
        }
        Ok(Self {
            state: state.to_owned(),
            rpc,
            previous_offers,
            offers: Mutex::new(offers),
        })
    }

    pub(super) async fn track(&self, offer: Offer) -> Result<()> {
        let mut offers = self.offers.lock().await;
        if !self.receipt(&offer).try_exists()? {
            offers.insert(offer.commitment(), offer);
        }
        Ok(())
    }

    pub(super) fn check_previous_offer(&self, offer: &Offer) -> Result<()> {
        if let Some(previous) = self.previous_offers.get(&offer.bond.to_id_word()) {
            ensure!(
                previous.contains(&offer.commitment()),
                "agreement differs from an existing offer for this CCB"
            );
        }
        Ok(())
    }

    /// A V1 inbox stores the payload without its arrival block. Before the cutoff it
    /// can still be verified. An existing settlement authorization proves timely consent.
    pub(super) async fn restore(
        &self,
        offer: Offer,
        messenger: &Messenger,
        authorized_at: Option<u32>,
    ) -> Result<()> {
        let (tip, _) = self.rpc.get_block_header_by_number(None, false).await?;
        let height = tip.block_num().as_u32();
        let mut offers = self.offers.lock().await;
        if self.get(&offer)?.is_some() {
            return Ok(());
        }
        if height < offer.accept_before {
            offers.insert(offer.commitment(), offer);
        }
        let verified_at = authorized_at.unwrap_or(height);
        if verified_at >= offer.accept_before {
            return Ok(());
        }
        let Some(acceptance) = messenger.latest_witness(
            MessageKind::Acceptance,
            AccountIdKey::from(offer.borrower).as_word(),
            |acceptance: BorrowerAcceptance| {
                let key = signing_key(&acceptance).ok()?;
                offer
                    .verify_acceptance(&key, acceptance.signature.clone())
                    .ok()?;
                Some((acceptance.witness.nonce().as_canonical_u64(), acceptance))
            },
        )?
        else {
            return Ok(());
        };
        if authorized_at.is_some()
            || verify_snapshot(self.rpc.as_ref(), &tip, &acceptance.witness, "borrower")
                .await
                .is_ok()
        {
            self.save(
                &offer,
                verified_at,
                &acceptance,
                &self.signature_file(&acceptance.signature),
            )?;
            offers.remove(&offer.commitment());
        }
        Ok(())
    }

    pub(super) fn get(&self, offer: &Offer) -> Result<Option<(u32, BorrowerAcceptance)>> {
        read(&self.receipt(offer))
    }

    fn receipt(&self, offer: &Offer) -> PathBuf {
        acceptance_path(&self.state, offer.commitment())
    }

    fn signature_file(&self, signature: &Signature) -> PathBuf {
        self.state
            .join("loan/consent/signatures")
            .join(format!("{}.bin", Hasher::hash(&signature.to_bytes())))
    }

    async fn record(&self, payload: &[u8]) -> Result<()> {
        let acceptance: BorrowerAcceptance = decode_message(payload)?;
        let key = signing_key(&acceptance)?;
        let mut offers = self.offers.lock().await;
        let (tip, _) = self.rpc.get_block_header_by_number(None, false).await?;
        let height = tip.block_num().as_u32();
        let signature = self.signature_file(&acceptance.signature);
        let offer = if let Some(commitment) = read::<Word>(&signature)? {
            let signed: SignedOffer = decode_message(&fs::read(
                reserve_dir(&self.state, commitment).join("scd-offer.bin"),
            )?)?;
            ensure!(
                signed.offer.commitment() == commitment,
                "consent index names another offer"
            );
            signed
                .offer
                .verify_acceptance(&key, acceptance.signature.clone())?;
            signed.offer
        } else {
            offers.retain(|_, offer| height < offer.accept_before);
            *offers
                .values()
                .find(|offer| {
                    offer.borrower == acceptance.witness.id()
                        && offer
                            .verify_acceptance(&key, acceptance.signature.clone())
                            .is_ok()
                })
                .context("no open offer matches the acceptance")?
        };
        ensure!(
            offer.borrower == acceptance.witness.id(),
            "consent belongs to a different borrower"
        );
        let previous = self.get(&offer)?;
        let first_height = previous.as_ref().map_or(height, |(first, _)| *first);
        ensure!(first_height < offer.accept_before, "offer has expired");
        verify_snapshot(self.rpc.as_ref(), &tip, &acceptance.witness, "borrower").await?;
        self.save(&offer, first_height, &acceptance, &signature)?;
        offers.remove(&offer.commitment());
        Ok(())
    }

    fn prior_consent(&self, messenger: &Messenger, envelope: &[u8]) -> Result<Vec<u8>> {
        let message = messenger.open(envelope)?;
        ensure!(
            message.kind == MessageKind::ConsentRequest,
            "expected a consent lookup"
        );
        let commitment: Word = decode_message(&message.payload)?;
        let (height, acceptance): (u32, BorrowerAcceptance) =
            read(&acceptance_path(&self.state, commitment))?.context("no prior consent receipt")?;
        messenger.check_peer_account(Role::Borrower, acceptance.witness.id())?;
        messenger.seal(
            MessageKind::ConsentReceipt,
            (commitment, height, acceptance.signature).to_bytes(),
        )
    }

    fn save(
        &self,
        offer: &Offer,
        height: u32,
        acceptance: &BorrowerAcceptance,
        signature: &Path,
    ) -> Result<()> {
        private_dir(
            signature
                .parent()
                .context("missing consent index directory")?,
        )?;
        // The index alone cannot establish timeliness. An acknowledgment requires the receipt.
        save(signature, &offer.commitment().to_bytes())?;
        save(&self.receipt(offer), &(height, acceptance).to_bytes())
    }

    pub(super) fn inbox(self: Arc<Self>, messenger: Arc<Messenger>) -> Router {
        Router::new()
            .route("/messages", post(receive))
            .route(PRIOR_CONSENT_PATH, post(prior_consent))
            .with_state((messenger, self))
    }
}

async fn receive(
    State((messenger, accepted)): State<(Arc<Messenger>, Arc<Acceptances>)>,
    body: Bytes,
) -> StatusCode {
    let receive = async {
        let message = messenger.receive(&body)?;
        if message.kind == MessageKind::Acceptance {
            accepted.record(&message.payload).await?;
        }
        Ok::<_, anyhow::Error>(())
    };
    match receive.await {
        Ok(()) => StatusCode::NO_CONTENT,
        Err(_) => StatusCode::BAD_REQUEST,
    }
}

async fn prior_consent(
    State((messenger, accepted)): State<(Arc<Messenger>, Arc<Acceptances>)>,
    body: Bytes,
) -> Result<Vec<u8>, ApiError> {
    Ok(accepted.prior_consent(&messenger, &body)?)
}

pub(super) fn signing_key(acceptance: &BorrowerAcceptance) -> Result<PublicKey> {
    let Signature::Falcon512Poseidon2(falcon) = &acceptance.signature else {
        anyhow::bail!("consent requires the Falcon signing key");
    };
    let key = PublicKey::Falcon512Poseidon2(falcon.public_key().clone());
    let witness = &acceptance.witness;
    let slot = witness
        .storage()
        .header()
        .find_slot_header_by_name(AuthSingleSig::public_key_slot())
        .context("borrower witness has no signing key")?;
    ensure!(
        witness.id().is_private()
            && !witness.is_new()
            && slot.value() == key.to_commitment().into(),
        "consent signing key differs from the borrower witness"
    );
    Ok(key)
}

fn read<T: Deserializable + Serializable>(path: &Path) -> Result<Option<T>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(decode_message(&bytes)?)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

pub(super) fn reserve_dir(state: &Path, offer: Word) -> PathBuf {
    state.join("loan/reserves").join(offer.to_hex())
}

fn acceptance_path(state: &Path, commitment: Word) -> PathBuf {
    reserve_dir(state, commitment).join("borrower-acceptance.bin")
}
