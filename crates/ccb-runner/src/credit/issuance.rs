//! Real-client submission and committed-block discovery for the credit desks and the runner.
use anyhow::{Context, Result, ensure};
use drex_credit::{
    bond::{BondState, Control},
    faucets::create_scd_faucet,
    issuance::{Offer, Proposal},
    terms::{same_details, sealed},
};
use drex_participant::wallet::transaction_status;
use miden_client::transaction::{TransactionRequest, TransactionRequestBuilder, TransactionStatus};
use miden_objects::account_file::AccountFile;
use miden_protocol::{
    Word,
    account::{AccountId, auth::AuthSecretKey},
    asset::NonFungibleAsset,
    block::BlockNumber,
    note::{Note, NoteDetails, NoteId},
    transaction::OutputNote,
};
use miden_standards::{account::auth::Approver, note::EncryptedAssetsIssuerKey};

use super::{Net, Receipt, consume_request, non_fee_outputs, record, send_request};
use crate::ledger::Actor;

/// A desk builds the note from the saved position, including on restart. The ledger
/// checks that position against the live faucet only if it needs a new execution.
#[derive(Clone, Copy)]
pub(super) struct BondTransfer {
    pub original: NonFungibleAsset,
    pub current: NonFungibleAsset,
}

impl BondTransfer {
    pub fn for_loan(self, id: Word) -> LoanTarget {
        LoanTarget {
            id,
            transfer: Some(self),
        }
    }
}

pub(super) struct LoanTarget {
    id: Word,
    transfer: Option<BondTransfer>,
}

impl From<Word> for LoanTarget {
    fn from(id: Word) -> Self {
        Self { id, transfer: None }
    }
}

impl LoanTarget {
    async fn check(&self, net: &Net) -> Result<()> {
        if let Some(transfer) = self.transfer {
            let faucet = net.public_account(transfer.original.faucet_id()).await?;
            let state = BondState::read(&faucet, transfer.original)?;
            ensure!(
                state.current == transfer.current && state.status == "issued",
                "the CCB is no longer active"
            );
            ensure!(!state.frozen, "SCD has frozen this CCB.");
        }
        Ok(())
    }
}

pub(super) fn scd_account(key: EncryptedAssetsIssuerKey) -> Result<AccountFile> {
    let signing_key = AuthSecretKey::new_falcon512_eidos();
    let account = create_scd_faucet(
        rand::random(),
        Approver::from(&signing_key.public_key()),
        key,
    )?;
    Ok(AccountFile::new(account, vec![signing_key]))
}

impl Net {
    pub(super) fn loan_stage(actor: AccountId, id: Word, label: &str) -> String {
        format!("{}-{}-{label}", actor.to_hex(), id.to_hex())
    }

    /// The journal key identifies a business action across restarts. Before creating another
    /// transaction the ledger resolves the original transaction in the SDK store and on chain.
    pub(super) async fn loan_transaction(
        &mut self,
        label: &str,
        loan: impl Into<LoanTarget>,
        actor: &mut Actor,
        request: TransactionRequest,
        expected: &[Note],
    ) -> Result<Receipt> {
        let loan = loan.into();
        let stage = Self::loan_stage(actor.id, loan.id, label);
        let pending = record::Pending::of(&request);
        let (result, proving) = self
            .ledger
            .checked_transaction(&stage, actor, request, expected, loan.check(self))
            .await?;
        let Some(TransactionStatus::Committed {
            block_number: block,
            ..
        }) = transaction_status(&actor.client, result.id()).await?
        else {
            anyhow::bail!("confirmed {label} is missing from the wallet");
        };
        // A repeat of a journalled issuance can return to the caller without another card.
        let recorded = proving.is_none()
            && self.records.log().with_records(|records| {
                records
                    .iter()
                    .any(|record| record.id.as_deref() == Some(&result.id().to_hex()))
            });
        if !recorded {
            self.step += 1;
            self.record_for(
                Some(loan.id),
                label,
                "transaction",
                actor.id,
                Some(result.id()),
                Some(block),
                None,
            );
            self.records.own(
                self.frame(label),
                &pending,
                &result,
                block.as_u32(),
                proving,
            );
        }
        Ok(Receipt { result, block })
    }

    pub(super) async fn post_loan_note(
        &mut self,
        label: &str,
        loan: impl Into<LoanTarget>,
        actor: &mut Actor,
        note: &Note,
    ) -> Result<Note> {
        let notes = std::slice::from_ref(note);
        let request = send_request(notes, actor.id, &[])?;
        let receipt = self
            .loan_transaction(label, loan, actor, request, notes)
            .await?;
        super::sealed_by(note, &receipt.result)
    }

    /// Post a public note addressed to the network account `target`, which prices it, under
    /// the journal key of a loan.
    pub(super) async fn post_network_note(
        &mut self,
        label: &str,
        loan: impl Into<LoanTarget>,
        actor: &mut Actor,
        note: &Note,
        target: miden_protocol::account::AccountId,
    ) -> Result<(Note, BlockNumber)> {
        let notes = std::slice::from_ref(note);
        let request = send_request(notes, actor.id, &[target])?;
        let receipt = self
            .loan_transaction(label, loan, actor, request, notes)
            .await?;
        Ok((super::sealed_by(note, &receipt.result)?, receipt.block))
    }

    pub(super) async fn take_credit_note(
        &mut self,
        label: &str,
        loan: impl Into<LoanTarget>,
        actor: &mut Actor,
        note: &Note,
        outputs: &[Note],
    ) -> Result<Receipt> {
        let input = self.input(actor, note).await?;
        let request = consume_request(
            vec![input],
            std::slice::from_ref(note),
            actor.id,
            &[],
            outputs.to_vec(),
        )?;
        self.loan_transaction(label, loan, actor, request, outputs)
            .await
    }

    pub(super) async fn issue_credit(
        &mut self,
        actor: &mut Actor,
        terms: &Proposal,
        offer: &Offer,
        mint: &Note,
        escrow: &Note,
    ) -> Result<Receipt> {
        ensure!(
            actor.id == terms.faucet && terms.offer(offer.creditor_id, mint)? == *offer,
            "request differs from the authorized offer"
        );
        offer.validate(actor.id, terms.cash)?;
        offer.validate_escrow(escrow)?;
        let expected = [
            offer.bond_note(escrow.recipient().serial_num()),
            terms.loan_note(mint)?,
        ];
        let inputs = vec![
            self.input(actor, mint).await?,
            self.input(actor, escrow).await?,
        ];
        let request = consume_request(
            inputs,
            &[mint.clone(), escrow.clone()],
            actor.id,
            &[],
            expected.to_vec(),
        )?;
        let receipt = self
            .loan_transaction("issue-credit", terms.id, actor, request, &expected)
            .await?;
        ensure!(
            receipt
                .result
                .consumed_notes()
                .iter()
                .map(|input| (input.id(), input.proof().is_some()))
                .eq([(mint.id(), true), (escrow.id(), true)]),
            "issuance must consume the authenticated mint request followed by the authenticated escrow"
        );
        let outputs = non_fee_outputs(&receipt.result);
        ensure!(
            outputs.len() == 2
                && outputs.iter().all(|output| output.metadata().is_private())
                && outputs[0].id() == expected[0].id()
                && same_details(&expected[1], outputs[1].header())
                && !outputs[1].attachments().is_empty(),
            "issuance must deliver the bond and loan in the same transaction"
        );
        Ok(receipt)
    }

    /// Only the SCD's own account signs a CCB decision. A seizure must produce
    /// exactly the private delivery we committed to before submitting.
    pub(super) async fn control_bond(
        &mut self,
        label: &str,
        id: Word,
        actor: &mut Actor,
        bond: NonFungibleAsset,
        control: Control<'_>,
    ) -> Result<u32> {
        ensure!(actor.id == bond.faucet_id(), "wrong CCB signer");
        let expected = match control {
            Control::Seize { delivery, .. } => std::slice::from_ref(delivery),
            _ => &[],
        };
        let request = TransactionRequestBuilder::new()
            .custom_script(control.script(bond)?)
            .expected_output_recipients(expected.iter().map(|n| n.recipient().clone()))
            .build()?;
        let receipt = self
            .loan_transaction(label, id, actor, request, expected)
            .await?;
        let outputs = non_fee_outputs(&receipt.result);
        ensure!(
            outputs
                .iter()
                .map(|n| n.id())
                .eq(expected.iter().map(Note::id)),
            "unexpected CCB control outputs"
        );
        Ok(receipt.block.as_u32())
    }

    pub(super) async fn credit_spender(
        &self,
        note: &Note,
        from: BlockNumber,
    ) -> Result<Option<miden_protocol::account::AccountId>> {
        let nullifier = note.nullifier();
        let Some(height) = self.spent_at(nullifier, from).await? else {
            return Ok(None);
        };
        let block = self.block(height).await?;
        let spender = block
            .body()
            .transactions()
            .iter()
            .flat_map(|b| b.as_slice())
            .find(|tx| tx.input_notes().iter().any(|n| n.nullifier() == nullifier))
            .context("note spend missing from its confirmed block")?;
        Ok(Some(spender.account_id()))
    }

    /// The borrower can find its payment only after its mint request has been consumed.
    pub(super) async fn issued_loan(
        &self,
        mint: &Note,
        terms: &Proposal,
        from: BlockNumber,
    ) -> Result<Option<Note>> {
        let Some(number) = self.spent_at(mint.nullifier(), from).await? else {
            return Ok(None);
        };
        let block = self.block(number).await?;
        let tx = block
            .body()
            .transactions()
            .iter()
            .flat_map(|b| b.as_slice())
            .find(|tx| {
                tx.input_notes()
                    .iter()
                    .any(|input| input.nullifier() == mint.nullifier())
            })
            .context("mint request spend is missing from its block")?;
        if tx.account_id() == terms.borrower {
            return Ok(None);
        }
        ensure!(
            tx.account_id() == terms.faucet,
            "unexpected account consumed the request"
        );
        let expected = terms.loan_note(mint)?;
        let header = tx
            .output_notes()
            .iter()
            .find(|h| same_details(&expected, h))
            .context("the issuing transaction lacks the agreed loan")?;
        let output = block
            .body()
            .output_notes()
            .find_map(|(_, n)| match n {
                OutputNote::Private(n) if n.header() == header => Some(n),
                _ => None,
            })
            .context("missing private loan output")?;
        let actual = sealed(&expected, output.attachments());
        ensure!(
            actual.id() == header.id(),
            "loan attachments differ from the issuing transaction"
        );
        Ok(Some(actual))
    }

    /// A holder persists the repayment's details and ID. Its sender and attachments can be
    /// recovered from the committed block when the holder decides to collect.
    pub(super) async fn private_note(&self, id: NoteId, details: &NoteDetails) -> Result<Note> {
        let record = self.rpc().get_note_by_id(id).await?;
        let block = self
            .block(record.inclusion_proof().location().block_num())
            .await?;
        let output = block
            .body()
            .output_notes()
            .find_map(|(_, n)| match n {
                OutputNote::Private(n) if n.id() == id => Some(n),
                _ => None,
            })
            .context("private note missing from its commitment block")?;
        let (assets, recipient) = details.clone().into_parts();
        let note = Note::with_attachments(
            assets,
            *output.metadata().partial_metadata(),
            recipient,
            output.attachments().clone(),
        );
        ensure!(
            note.id() == id,
            "private note details do not match its on-chain commitment"
        );
        Ok(note)
    }
}
