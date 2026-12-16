//! The borrower posts the authorization, follows its nullifier to the loan and repays the holder through SCD.
use super::{
    super::Net,
    Request,
    bonds::Position,
    codec::{wire, wire_opt},
    messages::{Envelope, Message, Role},
    originator::terms_view,
    views::{LoanView, PartyView},
    wallet::{Done, Wallet},
};
use anyhow::{Context, Result, bail, ensure};
use drex_credit::{
    bond::BondState,
    issuance::{Proposal, repayment_target},
};
use miden_protocol::{Hasher, Word, account::Account, note::Note};
use serde::{Deserialize, Serialize};

#[derive(Deserialize, Serialize)]
struct Loan {
    #[serde(with = "wire")]
    terms: Proposal,
    first: u32,
    #[serde(default, with = "wire_opt")]
    prepared_mint: Option<Note>,
    #[serde(with = "wire_opt")]
    mint: Option<Note>,
    #[serde(with = "wire_opt")]
    loan_note: Option<Note>,
    drawn: bool,
    #[serde(default)]
    position: Position,
    /// Keep the sealed SWAP until it is collected or a reclaim is confirmed.
    #[serde(default, with = "wire_opt")]
    payment: Option<Note>,
    repaid: bool,
    cancelled: bool,
}
pub(super) struct Borrower {
    pub wallet: Wallet,
    loans: Vec<Loan>,
}
impl Borrower {
    pub fn new(wallet: Wallet) -> Self {
        Self {
            wallet,
            loans: vec![],
        }
    }
    fn loan(&mut self, id: Word) -> Result<&mut Loan> {
        self.loans
            .iter_mut()
            .find(|l| l.terms.id == id)
            .context("unknown proposal")
    }
    pub fn save(&self) -> Result<serde_json::Value> {
        Ok(serde_json::to_value(&self.loans)?)
    }
    pub fn restore(&mut self, saved: serde_json::Value) -> Result<()> {
        self.loans = serde_json::from_value(saved)?;
        for loan in &mut self.loans {
            if loan.mint.is_none() && loan.prepared_mint.is_none() {
                // Earlier checkpoints derived the mint serial from the terms. Keep any
                // matching transaction already recorded in that wallet's journal resumable.
                let serial = Hasher::hash_double_word(&[
                    loan.terms.private_seed,
                    Word::from([2u32, 0, 0, 0]),
                ]);
                loan.prepared_mint = Some(loan.terms.mint_request(serial)?);
            }
        }
        Ok(())
    }
    pub fn receive(&mut self, from: Role, message: Message, tip: u32) -> Result<()> {
        match (from, message) {
            (Role::Originator, Message::Terms { terms }) => {
                ensure!(
                    terms.borrower == self.wallet.id() && terms.cash == self.wallet.stablecoin,
                    "proposal names another borrower or currency"
                );
                if let Ok(prev) = self.loan(terms.id) {
                    ensure!(prev.terms == terms, "conflicting terms for this proposal");
                    return Ok(());
                }
                terms.repayment_amount()?;
                self.loans.push(Loan {
                    terms,
                    first: tip,
                    prepared_mint: Some(terms.mint_request(rand::random())?),
                    mint: None,
                    loan_note: None,
                    drawn: false,
                    position: Position::default(),
                    payment: None,
                    repaid: false,
                    cancelled: false,
                });
            }
            (_, Message::Payment { note }) => self.wallet.accept(note),
            (_, other) => bail!("unexpected {} from {}", other.kind(), from.name()),
        }
        Ok(())
    }
    pub async fn accept(&mut self, net: &mut Net, id: Word) -> Result<(Done, Vec<Envelope>)> {
        let l = self.loan(id)?;
        let prepared = l
            .prepared_mint
            .as_ref()
            .or(l.mint.as_ref())
            .cloned()
            .context("missing prepared authorization")?;
        let note = net
            .post_loan_note("authorize-loan", id, &mut self.wallet.actor, &prepared)
            .await?;
        let l = self.loan(id)?;
        l.mint = Some(note.clone());
        l.prepared_mint = None;
        Ok((
            Done::Confirmed("Loan authorization confirmed.".into()),
            vec![Envelope {
                from: Role::Borrower,
                to: Role::Originator,
                message: Message::Acceptance { loan: id, note },
            }],
        ))
    }
    pub async fn cancel(&mut self, net: &mut Net, id: Word) -> Result<Done> {
        let note = self
            .loan(id)?
            .mint
            .clone()
            .context("no authorization to cancel")?;
        net.take_credit_note("cancel-request", id, &mut self.wallet.actor, &note, &[])
            .await?;
        self.loan(id)?.cancelled = true;
        Ok(Done::Confirmed("Authorization cancelled.".into()))
    }
    pub async fn take_loan(&mut self, net: &mut Net, id: Word) -> Result<Done> {
        let note = self
            .loan(id)?
            .loan_note
            .clone()
            .context("loan payment has not confirmed")?;
        net.take_credit_note("take-loan", id, &mut self.wallet.actor, &note, &[])
            .await?;
        self.loan(id)?.drawn = true;
        Ok(Done::Confirmed("Principal claimed.".into()))
    }
    pub async fn repay(
        &mut self,
        net: &mut Net,
        id: Word,
        request: &Request,
    ) -> Result<(Done, Vec<Envelope>)> {
        let l = self.loan(id)?;
        ensure!(
            l.drawn && !l.repaid && l.payment.is_none(),
            "repayment unavailable"
        );
        let terms = l.terms;
        let original = terms
            .mint_storage(l.mint.as_ref().context("missing confirmed authorization")?)?
            .asset();
        let transfer = l.position.transfer(original, request)?;
        let repayment = terms.repayment_for(transfer.current, request.deadline.into())?;
        let note = net
            .post_loan_note(
                &request.bond_label(),
                transfer.for_loan(id),
                &mut self.wallet.actor,
                &repayment,
            )
            .await?;
        self.loan(id)?.payment = Some(note.clone());
        Ok((
            Done::Confirmed("Repayment posted. Waiting for the bondholder to collect.".into()),
            vec![Envelope {
                from: Role::Borrower,
                to: Role::Originator,
                message: Message::Repayment {
                    loan: id,
                    note,
                    burn_serial: terms.burn_serial(),
                },
            }],
        ))
    }
    pub async fn reclaim(&mut self, net: &mut Net, id: Word, request: &Request) -> Result<Done> {
        let l = self.loan(id)?;
        let note = l.payment.clone().context("no pending repayment")?;
        let (bond, height) = repayment_target(&note)?;
        let original = l
            .terms
            .mint_storage(l.mint.as_ref().context("missing authorization")?)?
            .asset();
        let faucet = net.public_account(l.terms.faucet).await?;
        let state = BondState::read(&faucet, original)?;
        ensure!(
            !l.repaid
                && bond.faucet_id() == l.terms.faucet
                && state.previous.contains(&bond.to_value_word())
                && net.tip().await? >= height,
            "repayment is not eligible for recovery"
        );
        let (borrower, first) = (l.terms.borrower, l.first);
        net.take_credit_note(
            &request.bond_label(),
            id,
            &mut self.wallet.actor,
            &note,
            &[],
        )
        .await?;
        ensure!(
            net.credit_spender(&note, first.into()).await? == Some(borrower),
            "the borrower has not recovered the repayment"
        );
        self.loan(id)?.payment = None;
        Ok(Done::Confirmed(
            "Cash recovered. The loan is still due on the same terms.".into(),
        ))
    }

    pub fn loan_to_take(&self) -> Option<(Word, usize)> {
        self.loans
            .iter()
            .find(|l| l.loan_note.is_some() && !l.drawn)
            .map(|l| (l.terms.id, 0))
    }
    pub async fn observe(&mut self, net: &Net, _tip: u32) -> Result<()> {
        let mut faucet = None;
        for loan in &mut self.loans {
            let Some(mint) = &loan.mint else { continue };
            if loan.cancelled {
                continue;
            }
            if loan.loan_note.is_none()
                && net
                    .spent_at(mint.nullifier(), loan.first.into())
                    .await?
                    .is_some()
            {
                loan.loan_note = net
                    .issued_loan(mint, &loan.terms, loan.first.into())
                    .await?;
                loan.cancelled = loan.loan_note.is_none();
            }
            if let Some(note) = &loan.loan_note
                && !loan.drawn
            {
                loan.drawn = net
                    .spent_at(note.nullifier(), loan.first.into())
                    .await?
                    .is_some();
            }
            if loan.loan_note.is_some() && !loan.repaid {
                let faucet = match &faucet {
                    Some(f) => f,
                    None => faucet.insert(net.public_account(loan.terms.faucet).await?),
                };
                let original = loan.terms.mint_storage(mint)?.asset();
                loan.position.update(faucet, original)?;
                if let Some(payment) = &loan.payment
                    && let Some(spender) = net.credit_spender(payment, loan.first.into()).await?
                {
                    if spender != loan.terms.borrower {
                        loan.repaid = true;
                        loan.payment = None;
                    } else if loan
                        .position
                        .superseded(original, repayment_target(payment)?.0)
                    {
                        loan.payment = None;
                    }
                }
            }
        }
        Ok(())
    }
    pub async fn view(&self, faucet: Option<&Account>) -> Result<PartyView> {
        let loans = self
            .loans
            .iter()
            .map(|l| {
                let mut reclaim_at = None;
                if let (Some(mint), Some(payment)) = (&l.mint, &l.payment) {
                    let (bond, height) = repayment_target(payment)?;
                    if l.position
                        .superseded(l.terms.mint_storage(mint)?.asset(), bond)
                    {
                        reclaim_at = Some(height.as_u32());
                    }
                }
                let (status_code, status) = if l.cancelled {
                    ("cancelled", "Authorization cancelled.")
                } else if l.repaid {
                    ("repaid", "Principal and interest repaid.")
                } else if reclaim_at.is_some() {
                    (
                        "reclaim-repayment",
                        "CCB replaced. Recover the previous payment before paying again.",
                    )
                } else if l.position.frozen && l.drawn {
                    (
                        "bond-frozen",
                        "CCB frozen. Repayment and collection are paused.",
                    )
                } else if l.payment.is_some() {
                    ("repayment-pending", "Payment posted. Awaiting collection.")
                } else if l.drawn && l.position.generation() > 0 {
                    (
                        "bond-replaced",
                        "CCB replaced. Repay on the original terms.",
                    )
                } else if l.drawn {
                    ("drawn", "Principal received.")
                } else if l.loan_note.is_some() {
                    ("issued", "Principal ready to claim.")
                } else if l.mint.is_some() {
                    ("authorized", "Loan authorized on-chain.")
                } else {
                    ("proposed", "Terms ready for acceptance.")
                };
                Ok(LoanView {
                    accepted: Some(l.mint.is_some()),
                    cancelled: l.cancelled,
                    loan_note_seen: l.loan_note.is_some(),
                    drawn: l.drawn,
                    bond_frozen: !l.repaid && l.position.frozen,
                    bond_generation: l.position.generation(),
                    repayment_pending: l.payment.is_some(),
                    reclaim_at,
                    repaid: l.repaid,
                    stage: if l.repaid {
                        "repaid"
                    } else if l.cancelled {
                        "closed"
                    } else {
                        "open"
                    },
                    status: status.into(),
                    status_code,
                    ..terms_view(&l.terms)?
                })
            })
            .collect::<Result<_>>()?;
        self.wallet.view(faucet, loans).await
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::super::{
        Action, create_wallet, messages::test_proposal, new_issuer_key, scd_account,
    };
    use super::*;
    use crate::{files::save, ledger::Ledger};
    use drex_participant::wallet::{encode_transaction, transaction_status};
    use miden_client::{
        testing::mock::MockRpcApi,
        transaction::{TransactionRequestBuilder, TransactionResult, TransactionStatus},
    };
    use miden_objects::account_file::AccountFile;
    use miden_protocol::{
        Felt,
        account::{AccountType, StorageMapKey},
        asset::FungibleAsset,
    };
    use miden_standards::{
        account::{
            faucets::NonFungibleFaucet,
            policies::{TokenRestrictionManager, TokenRestrictionStorage},
        },
        note::EncryptedAssetsIssuerKey,
    };
    use miden_testing::MockChain;

    enum Change {
        Freeze,
        Replace,
    }

    struct InterruptedRepayment {
        net: Net,
        borrower: Borrower,
        rpc: Arc<MockRpcApi>,
        request: Request,
        saved: TransactionResult,
        expected: miden_protocol::note::NoteId,
        id: Word,
        _dir: tempfile::TempDir,
    }

    impl InterruptedRepayment {
        // The restored borrower still sees the original CCB. The public faucet now
        // records a later SCD decision. Cash alone never invokes the CCB policies.
        async fn new(change: Change) -> Result<Self> {
            let dir = tempfile::tempdir()?;
            let mut terms = test_proposal();
            let (mut account, keys) =
                create_wallet(rand::random(), AccountType::Private, None)?.into_parts();
            account.set_nonce(1u32.into())?;
            account.vault_mut().add_asset(
                FungibleAsset::new(terms.cash, terms.repayment_amount()?.as_u64())?.into(),
            )?;
            terms.borrower = account.id();
            let (mut faucet, _) =
                scd_account(EncryptedAssetsIssuerKey::new(new_issuer_key().public_key()))?
                    .into_parts();
            faucet.set_nonce(1u32.into())?;
            terms.faucet = faucet.id();
            let mint = terms.mint_request(Word::from([1u32, 3, 2, 5]))?;
            let bond = terms.mint_storage(&mint)?.asset();
            let key = |v: Word| StorageMapKey::new(Word::new([v[0], v[1], Felt::ZERO, Felt::ZERO]));
            let issued = Word::from([1u32, 0, 0, 0]);
            let original = key(bond.to_value_word());
            let status = NonFungibleFaucet::asset_status_slot();
            let storage = faucet.storage_mut();
            storage.set_map_item(status, original, issued)?;
            let restriction = match change {
                Change::Freeze => Word::from([1u32, 0, 0, 0]),
                Change::Replace => {
                    let next = TokenRestrictionManager::replacement_token(
                        terms.faucet,
                        bond.id().asset_class(),
                        Word::empty(),
                    )
                    .to_value_word();
                    storage.set_map_item(status, key(next), issued)?;
                    storage.set_map_item(
                        TokenRestrictionStorage::replacements_slot(),
                        original,
                        next,
                    )?;
                    Word::from([2u32, 0, 0, 0])
                }
            };
            storage.set_map_item(
                TokenRestrictionStorage::restrictions_slot(),
                original,
                restriction,
            )?;

            let mut chain = MockChain::builder();
            chain.add_account(account.clone())?;
            chain.add_account(faucet)?;
            let rpc = Arc::new(MockRpcApi::new(chain.build()?));
            let (ledger, actor) =
                Ledger::mock_actor(dir.path(), rpc.clone(), &AccountFile::new(account, keys))
                    .await?;
            let net = Net {
                fee_faucet: crate::setup::fee_faucet(&actor.client).await?,
                ledger,
                dir: dir.path().to_owned(),
                distributor: None,
                step: 0,
                events: Default::default(),
                scope: "repay".into(),
                records: Default::default(),
                blocks: Default::default(),
            };

            let request = Request {
                loan: Some(terms.id),
                deadline: drex_credit::bond::TRANSFER_EXPIRATION,
                ..Request::new(Action::Repay, Role::Borrower)
            };
            let payment = terms.repayment_for(bond, request.deadline.into())?;
            let expected = payment.id();
            let tx = TransactionRequestBuilder::new()
                .own_output_notes([payment])
                .expiration_delta(2)
                .build()?;
            let saved = actor.client.execute_transaction(actor.id, tx).await?;
            let stage = Net::loan_stage(actor.id, terms.id, &request.bond_label());
            let path = dir.path().join(format!("{stage}.transaction"));
            save(&path, &encode_transaction(&saved))?;
            let mut borrower = Borrower::new(Wallet::new(Role::Borrower, actor, terms.cash));
            borrower.receive(Role::Originator, Message::Terms { terms }, 0)?;
            let loan = borrower.loan(terms.id)?;
            loan.mint = Some(mint);
            loan.drawn = true;
            Ok(Self {
                net,
                borrower,
                rpc,
                request,
                saved,
                expected,
                id: terms.id,
                _dir: dir,
            })
        }

        async fn record_pending(&self) -> Result<()> {
            let client = &self.borrower.wallet.actor.client;
            client
                .apply_transaction(&self.saved, client.get_sync_height().await?)
                .await?;
            assert_eq!(
                transaction_status(client, self.saved.id()).await?,
                Some(TransactionStatus::Pending)
            );
            Ok(())
        }

        async fn expect_confirmation(&mut self) -> Result<()> {
            let (_, outbox) = self
                .borrower
                .repay(&mut self.net, self.id, &self.request)
                .await?;
            assert_eq!(outbox.len(), 1);
            let loan = self.borrower.loan(self.id)?;
            assert_eq!(loan.payment.as_ref().map(Note::id), Some(self.expected));
            let stage = Net::loan_stage(self.borrower.wallet.id(), self.id, "repay");
            let path = self.net.dir.join(format!("{stage}.transaction"));
            assert_eq!(std::fs::read(path)?, encode_transaction(&self.saved));
            Ok(())
        }

        async fn expect_refusal(&mut self, reason: &str) -> Result<()> {
            let result = self
                .borrower
                .repay(&mut self.net, self.id, &self.request)
                .await;
            let error = result.err().context("a new payment was posted")?;
            assert!(error.to_string().contains(reason), "{error:#}");
            assert!(self.borrower.loan(self.id)?.payment.is_none());
            assert!(
                !self
                    .request
                    .journal_exists(&self.net.dir, self.borrower.wallet.id())
            );
            Ok(())
        }
    }

    #[tokio::test]
    async fn a_discarded_repayment_rechecks_a_new_freeze() -> Result<()> {
        let mut payment = InterruptedRepayment::new(Change::Freeze).await?;
        payment.record_pending().await?;
        payment.rpc.prove_block();
        payment.rpc.prove_block();
        payment.expect_refusal("frozen this CCB").await?;
        let status =
            transaction_status(&payment.borrower.wallet.actor.client, payment.saved.id()).await?;
        assert!(matches!(status, Some(TransactionStatus::Discarded(_))));
        // The next request has its own reclaim height and must not hit the old journal.
        payment.request.deadline += 2;
        payment.expect_refusal("frozen this CCB").await
    }

    #[tokio::test]
    async fn an_expired_repayment_missing_from_the_wallet_rechecks_the_current_ccb() -> Result<()> {
        let mut payment = InterruptedRepayment::new(Change::Replace).await?;
        // Simulate a restart after saving the journal but before recording it in the wallet.
        payment.rpc.prove_block();
        payment.rpc.prove_block();
        payment.expect_refusal("CCB is no longer active").await
    }

    #[tokio::test]
    async fn a_committed_repayment_reconciles_despite_a_new_freeze() -> Result<()> {
        let mut payment = InterruptedRepayment::new(Change::Freeze).await?;
        payment.record_pending().await?;
        payment
            .rpc
            .add_pending_executed_transaction(payment.saved.executed_transaction());
        payment.rpc.prove_block();
        payment.expect_confirmation().await
    }

    #[tokio::test]
    async fn a_pending_repayment_can_still_commit_during_a_freeze() -> Result<()> {
        let mut payment = InterruptedRepayment::new(Change::Freeze).await?;
        payment.record_pending().await?;
        let rpc = payment.rpc.clone();
        rpc.add_pending_executed_transaction(payment.saved.executed_transaction());
        // The saved transaction is within the node's two-block admission cutoff.
        // Let the client wait for it while the mock node includes the original.
        let (result, ()) = tokio::join!(payment.expect_confirmation(), async {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            rpc.prove_block();
        });
        result
    }
}
