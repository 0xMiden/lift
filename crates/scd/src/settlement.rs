use std::{
    collections::BTreeSet,
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    time::Duration,
};

use crate::{Scd, acceptance::signing_key};
use anyhow::{Context, Result, bail, ensure};
use axum::http::{Request, StatusCode, header::CONTENT_TYPE};
use drex_atomic_ccb::{
    cash::{check_cash_note, same_details, seal},
    loan::{Approval, FundOpening, private_payment_recipient},
    messages::{MessageKind, Role},
    offer::{Offer, SignedOffer, decode_message},
};
use drex_participant::{
    files::save,
    wallet::{
        approval_key, decode_transaction, encode_transaction, release_discarded_input,
        transaction_status, wait_for_transaction,
    },
};
use drex_scd::{
    reserve::ReserveVerifier,
    settlement_request,
    submission::{MAX_SUBMISSION_SIZE, seal_submission},
};
use miden_client::{
    note::NoteFile,
    rpc::NodeRpcClient,
    transaction::{TransactionResult, TransactionStatus},
};
use miden_protocol::{
    Word,
    account::{AccountId, PartialAccount, auth::Signature},
    block::BlockNumber,
    note::{Note, NoteHeader, NoteId, NoteRecipient},
    transaction::{InputNote, OutputNote, TransactionHeader, TransactionId},
    utils::serde::Serializable,
};

impl Scd {
    pub(super) async fn submit(
        &mut self,
        offer: Offer,
        fund: AccountId,
    ) -> Result<(TransactionId, BlockNumber)> {
        let Authorization {
            reserve,
            checked,
            payout,
            approvals,
            borrower,
        } = self.authorize_offer(&offer).await?;
        let note = self.reserve_note(&offer, fund, reserve)?;
        let (payment, ccb) = settlement_notes(&offer, &note, &payout)?;
        let wallet = &mut self.issuer_wallet;
        wallet.sync_state().await?;
        let verifier = ReserveVerifier {
            genesis: self.genesis,
            contracts: &self.contracts,
            fund: note.metadata().sender(),
            terms: offer.loan_terms(),
        };
        if let Err(reserve_error) = verifier.verify(self.rpc.as_ref(), &note).await {
            // A prior submission can commit between wallet sync and the reserve check.
            let Some((id, height, _)) =
                settled(self.rpc.as_ref(), &note, checked, &payment, &ccb).await?
            else {
                return Err(reserve_error);
            };
            let committed = wait_for_transaction(wallet, id).await?;
            ensure!(
                committed == height,
                "issuer wallet recorded a different settlement block"
            );
            return Ok((id, height));
        }

        let height = wallet.get_sync_height().await?;
        let mut pending = false;
        // The SDK can re-encode a recorded transaction with different bytes.
        let cached: Option<TransactionResult> = match fs::read(&self.settlement_journal) {
            Ok(bytes) => Some(decode_transaction(&bytes)?),
            Err(error) if error.kind() == ErrorKind::NotFound => None,
            Err(error) => return Err(error.into()),
        };
        let cached = if let Some(result) = cached {
            let expiry = result.executed_transaction().expiration_block_num();
            match transaction_status(wallet, result.id()).await? {
                Some(TransactionStatus::Pending) => {
                    pending = true;
                    Some(result)
                }
                None if height < expiry => Some(result),
                Some(TransactionStatus::Discarded(reason)) if height < expiry => {
                    bail!("settlement discarded ({reason:?}), retry at block {expiry}");
                }
                _ => None,
            }
        } else {
            None
        };
        let result = if let Some(result) = cached {
            let header = result.executed_transaction().into();
            let sealed = check_settlement(&header, &note, &payment, &ccb)
                .context("the CCB faucet already has a different settlement pending")?;
            sealed_payment(&result, sealed, &payment)?;
            result
        } else {
            let account = wallet
                .get_account(self.issuer)
                .await?
                .context("CCB issuer is missing")?;
            self.contracts.verify_issuer(&account, offer.scd)?;

            let published = self.rpc.get_note_by_id(note.id()).await?;
            let proof = published.inclusion_proof().clone();
            match wallet.get_input_note(note.id()).await? {
                Some(record) if record.is_processing() => {
                    let consumer = *record
                        .consumer_transaction_id()
                        .context("the reserve has no recorded consumer transaction")?;
                    ensure!(
                        matches!(
                            transaction_status(wallet, consumer).await?,
                            Some(TransactionStatus::Discarded(_))
                        ),
                        "the reserve is already being processed"
                    );
                    release_discarded_input(
                        self.issuer_store.as_ref(),
                        self.rpc.as_ref(),
                        &record,
                        consumer,
                    )
                    .await?;
                }
                Some(record) if record.is_committed() => {}
                _ => {
                    wallet
                        .import_notes(&[NoteFile::Committed {
                            note: note.clone(),
                            proof: proof.clone(),
                        }])
                        .await?;
                }
            }
            let input = InputNote::Authenticated {
                note: note.clone(),
                proof,
            };
            let scd = self
                .wallet
                .get_account(self.account)
                .await?
                .context("SCD wallet is missing")?;
            let request =
                settlement_request(input, &payment, &ccb, borrower, (&scd).into(), approvals)?;
            let result = wallet.execute_transaction(self.issuer, request).await?;
            let header = result.executed_transaction().into();
            let sealed = check_settlement(&header, &note, &payment, &ccb)?;
            sealed_payment(&result, sealed, &payment)?;
            result
        };
        let proof = wallet.prove_transaction(&result).await?;
        let submission =
            seal_submission(wallet, self.rpc.as_ref(), self.genesis, &proof, &result).await?;
        ensure!(
            submission.len() <= MAX_SUBMISSION_SIZE,
            "settlement exceeds the relayer submission limit"
        );
        if !pending {
            // Persist the private update before the relayer can publish the transaction.
            save(&self.settlement_journal, &encode_transaction(&result))?;
            wallet.apply_transaction(&result, height).await?;
        }
        let request = Request::post(&self.relayer_url)
            .header(CONTENT_TYPE, "application/octet-stream")
            .body(submission.into())?;
        let admission = self
            .http
            .send(request, Duration::from_secs(100))
            .await
            .and_then(|(status, body)| {
                ensure!(
                    status == StatusCode::ACCEPTED,
                    "relayer rejected settlement ({status}): {}",
                    String::from_utf8_lossy(&body)
                );
                Ok(())
            });
        let id = result.id();
        // The node can admit the proof before the relay's response reaches the SCD.
        let confirmation = wait_for_transaction(wallet, id).await;
        let block = match admission {
            Ok(()) => confirmation?,
            Err(error) => confirmation.context(error)?,
        };
        Ok((id, block))
    }

    pub(super) async fn deliver_claims(&mut self, offer: Offer, fund: AccountId) -> Result<String> {
        self.check_offer(&offer)?;
        let ConfirmedSettlement {
            id,
            height,
            payment,
            ccb,
        } = self
            .confirmed_loan(&offer, fund)
            .await?
            .context("settlement payment is not confirmed")?;
        let committed = wait_for_transaction(&mut self.issuer_wallet, id).await?;
        ensure!(
            committed == height,
            "issuer wallet recorded a different settlement block"
        );

        let (borrower, fidc) = tokio::join!(
            self.messenger
                .deliver_once(MessageKind::BorrowerClaim, payment),
            self.messenger.deliver_once(MessageKind::FidcClaim, ccb),
        );
        let borrower = borrower.context("delivering the borrower's payment")?;
        let fidc = fidc.context("delivering the FIDC's CCB")?;
        Ok(format!(
            "settlement {id} block {height}\nborrower-message {borrower}\nfidc-message {fidc}"
        ))
    }

    pub(super) async fn confirmed_loan(
        &self,
        offer: &Offer,
        fund: AccountId,
    ) -> Result<Option<ConfirmedSettlement>> {
        let (reserve, checked) = self.verified_reserve(offer)?;
        let Some(payout) = saved_payout(&self.authorization_path(offer, reserve))? else {
            return Ok(None);
        };
        let note = self.reserve_note(offer, fund, reserve)?;
        let (payment, ccb) = settlement_notes(offer, &note, &payout)?;
        let Some((id, height, payment)) =
            settled(self.rpc.as_ref(), &note, checked, &payment, &ccb).await?
        else {
            return Ok(None);
        };
        Ok(Some(ConfirmedSettlement {
            id,
            height,
            payment: (offer.commitment(), &payment).to_bytes(),
            ccb: ccb.to_bytes(),
        }))
    }

    pub(super) fn reserve_note(
        &self,
        offer: &Offer,
        fund: AccountId,
        reserve: NoteId,
    ) -> Result<Note> {
        self.messenger.check_peer_account(Role::Fidc, fund)?;
        self.messenger
            .find_message(MessageKind::Reserve, offer.commitment(), |note: Note| {
                (note.id() == reserve && note.metadata().sender() == fund).then_some(note)
            })?
            .context("verified FIDC reserve is missing from the inbox")
    }

    async fn authorize_offer(&mut self, offer: &Offer) -> Result<Authorization> {
        self.check_offer(offer)?;
        self.wallet.sync_state().await?;
        let key = approval_key(&self.wallet, self.account).await?;
        let (reserve, checked) = self.verified_reserve(offer)?;
        let signed: SignedOffer = decode_message(&fs::read(
            self.reserve_dir(offer.commitment()).join("scd-offer.bin"),
        )?)?;
        let (received_at, consent) = self
            .acceptances
            .get(offer)?
            .context("no matching acceptance message for this loan")?;
        ensure!(
            checked <= received_at,
            "acceptance predates the reserve verification"
        );
        ensure!(
            consent.witness.id() == offer.borrower,
            "consent belongs to a different borrower"
        );
        let debtor_key = signing_key(&consent)?;
        let acceptance = offer.verify_acceptance(&debtor_key, consent.signature)?;
        let path = self.authorization_path(offer, reserve);
        let saved = saved_payout(&path)?;
        signed.verify(offer, key.public_key().to_commitment(), received_at)?;
        let is_new = saved.is_none();
        let payout = saved.unwrap_or_else(|| private_payment_recipient(offer.borrower));
        let approval = acceptance.authorize_deposit(&key, reserve, &payout);
        if is_new {
            save(&path, &(&payout, &approval).to_bytes())?;
        }
        Ok(Authorization {
            reserve,
            checked,
            payout,
            approvals: (acceptance, approval),
            borrower: consent.witness,
        })
    }

    pub(super) fn verified_reserve(&self, offer: &Offer) -> Result<(NoteId, u32)> {
        let loan = self.reserve_dir(offer.commitment());
        let receipt = fs::read_to_string(loan.join("reserve-check.txt"))?;
        let mut fields = receipt.split_whitespace();
        let (Some(chain), Some(reserve), Some(checked), None) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            bail!("invalid reserve verification receipt");
        };
        ensure!(
            offer.genesis == self.genesis && Word::try_from(chain)? == self.genesis,
            "offer or reserve receipt belongs to a different chain"
        );
        Ok((NoteId::try_from_hex(reserve)?, checked.parse()?))
    }

    pub(super) fn authorization_path(&self, offer: &Offer, reserve: NoteId) -> PathBuf {
        self.reserve_dir(offer.commitment())
            .join(format!("settlement-authorization-{reserve}.bin"))
    }
}

pub(super) struct ConfirmedSettlement {
    pub id: TransactionId,
    pub height: BlockNumber,
    pub payment: Vec<u8>,
    pub ccb: Vec<u8>,
}

struct Authorization {
    reserve: NoteId,
    /// Height at which the SCD verified the reserve unspent.
    checked: u32,
    payout: NoteRecipient,
    approvals: (Approval, Approval),
    borrower: PartialAccount,
}

pub(super) fn saved_payout(path: &Path) -> Result<Option<NoteRecipient>> {
    match fs::read(path) {
        Ok(bytes) => {
            let (payout, _): (NoteRecipient, (Word, Word, Signature)) = decode_message(&bytes)?;
            Ok(Some(payout))
        }
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// The payment and the CCB as agreed. The CCB faucet has no transfer policy, so the CCB note
/// is final. The payment gains the BRL issuer's attachment when the settlement seals it.
fn settlement_notes(offer: &Offer, reserve: &Note, payout: &NoteRecipient) -> Result<(Note, Note)> {
    let terms = offer.loan_terms();
    let fund = FundOpening::from_serial(reserve.serial_num())?;
    Ok((
        terms.payment_receipt(offer.borrower, payout)?,
        terms.bond_receipt(&fund)?,
    ))
}

/// Check that the transaction spent the reserve and created the two agreed notes, and return
/// the header of the payment as sealed.
fn check_settlement<'a>(
    tx: &'a TransactionHeader,
    reserve: &Note,
    payment: &Note,
    ccb: &Note,
) -> Result<&'a NoteHeader> {
    ensure!(
        tx.account_id() == ccb.metadata().sender()
            && tx
                .input_notes()
                .iter()
                .map(|input| input.nullifier())
                .eq([reserve.nullifier()]),
        "settlement did not consume the verified reserve on the agreed issuer"
    );
    let outputs: Vec<_> = tx
        .output_notes()
        .iter()
        .filter(|note| note.metadata().is_private())
        .collect();
    let sealed = outputs
        .iter()
        .copied()
        .find(|note| note.id() != ccb.id() && same_details(payment, note));
    ensure!(
        outputs.len() == 2 && outputs.iter().any(|note| note.id() == ccb.id()),
        "settlement did not create both agreed private notes"
    );
    sealed.context("settlement did not create both agreed private notes")
}

/// The payment as the executed settlement sealed it.
fn sealed_payment(result: &TransactionResult, sealed: &NoteHeader, payment: &Note) -> Result<Note> {
    let output = result
        .created_notes()
        .iter()
        .find(|note| note.id() == sealed.id())
        .context("settlement did not create the agreed payment")?;
    checked_payment(payment, seal(payment, output.attachments()), sealed)
}

fn checked_payment(agreed: &Note, payment: Note, sealed: &NoteHeader) -> Result<Note> {
    let [asset] = agreed.assets().as_slice() else {
        bail!("the payment must contain exactly one asset");
    };
    ensure!(
        payment.id() == sealed.id(),
        "sealed payment differs from the settlement's output"
    );
    check_cash_note(&payment, asset.faucet_id())?;
    Ok(payment)
}

/// Find the settlement on the chain by the reserve it spent. The payment's ID is fixed only
/// when the settlement seals it, so the SCD reads the sealed payment from that block.
/// Returns nothing while the reserve is unspent or after the FIDC refunded it.
async fn settled(
    rpc: &dyn NodeRpcClient,
    reserve: &Note,
    checked: u32,
    payment: &Note,
    ccb: &Note,
) -> Result<Option<(TransactionId, BlockNumber, Note)>> {
    let nullifier = reserve.nullifier();
    // The reserve was unspent when the SCD verified it at this height.
    let spends = rpc
        .get_nullifier_commit_heights(BTreeSet::from([nullifier]), checked.into())
        .await?;
    let Some(height) = spends.get(&nullifier).copied().flatten() else {
        return Ok(None);
    };
    let settlement = confirmed_settlement(rpc, height, reserve, payment, ccb).await?;
    Ok(settlement.map(|(id, payment)| (id, height, payment)))
}

/// Read the transaction that spent the reserve. A refund by the FIDC is not a settlement.
async fn confirmed_settlement(
    rpc: &dyn NodeRpcClient,
    height: BlockNumber,
    reserve: &Note,
    payment: &Note,
    ccb: &Note,
) -> Result<Option<(TransactionId, Note)>> {
    let (block, _) = rpc.get_block_by_number(height, false).await?;
    let transaction = block
        .body()
        .transactions()
        .iter()
        .flat_map(|batch| batch.as_slice())
        .find(|tx| {
            tx.input_notes()
                .iter()
                .any(|input| input.nullifier() == reserve.nullifier())
        })
        .context("settlement block did not spend the verified reserve")?;
    if transaction.account_id() == reserve.metadata().sender() {
        return Ok(None);
    }
    let sealed = check_settlement(transaction, reserve, payment, ccb)?;
    // A block keeps a private note's header and attachments.
    let attachments = block
        .body()
        .output_notes()
        .find_map(|(_, note)| match note {
            OutputNote::Private(note) if note.id() == sealed.id() => Some(note.attachments()),
            _ => None,
        })
        .context("settlement block is missing the payment note")?;
    let payment = checked_payment(payment, seal(payment, attachments), sealed)?;
    Ok(Some((transaction.id(), payment)))
}
