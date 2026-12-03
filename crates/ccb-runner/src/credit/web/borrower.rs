//! The borrower posts the authorization, follows its nullifier to the loan and repays the holder through SCD.
use super::{
    super::Net,
    codec::{wire, wire_opt},
    messages::{Envelope, Message, Role},
    originator::terms_view,
    views::{LoanView, PartyView},
    wallet::{Done, Wallet},
};
use anyhow::{Context, Result, bail, ensure};
use drex_credit::issuance::Proposal;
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
    pub async fn repay(&mut self, net: &mut Net, id: Word) -> Result<(Done, Vec<Envelope>)> {
        let l = self.loan(id)?;
        let terms = l.terms;
        let repayment =
            terms.repayment(l.mint.as_ref().context("missing confirmed authorization")?)?;
        let note = net
            .post_loan_note("repay", id, &mut self.wallet.actor, &repayment)
            .await?;
        self.loan(id)?.repaid = true;
        Ok((
            Done::Confirmed("Repayment confirmed and sent to SCD.".into()),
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
    pub fn loan_to_take(&self) -> Option<Word> {
        self.loans
            .iter()
            .find(|l| l.loan_note.is_some() && !l.drawn)
            .map(|l| l.terms.id)
    }
    pub async fn observe(&mut self, net: &Net, _tip: u32) -> Result<()> {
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
        }
        Ok(())
    }
    pub async fn view(&self, faucet: Option<&Account>) -> Result<PartyView> {
        let loans = self
            .loans
            .iter()
            .map(|l| {
                let (status_code, status) = if l.cancelled {
                    ("cancelled", "Authorization cancelled.")
                } else if l.repaid {
                    ("repaid", "Principal and interest repaid.")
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
