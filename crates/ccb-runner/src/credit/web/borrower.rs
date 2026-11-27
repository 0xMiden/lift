//! The borrower: it accepts the terms of a loan, takes the principal from the loan note and
//! repays principal plus interest in the repayment note.

use anyhow::{Context, Result, bail, ensure};
use drex_credit::terms::CreditTerms;
use miden_protocol::{Word, account::Account, note::Note};
use serde::{Deserialize, Serialize};

use super::{
    super::{Net, send_request},
    codec::{wire, wire_opt},
    messages::{Envelope, Message, Role},
    originator::terms_view,
    views::{LoanView, PartyView},
    wallet::{Done, Wallet, submit},
};

#[derive(Deserialize, Serialize)]
struct Loan {
    #[serde(with = "wire")]
    terms: CreditTerms,
    accepted: bool,
    /// The first block the borrower has not searched for the loan note.
    cursor: u32,
    /// The loan note as the chain recorded it, once the borrower found it.
    #[serde(with = "wire_opt")]
    loan_note: Option<Note>,
    drawn: bool,
    repaid: bool,
}

pub(super) struct Borrower {
    pub wallet: Wallet,
    loans: Vec<Loan>,
}

impl Borrower {
    pub fn new(wallet: Wallet) -> Self {
        Self {
            wallet,
            loans: Vec::new(),
        }
    }

    fn loan(&mut self, id: Word) -> Result<&mut Loan> {
        self.loans
            .iter_mut()
            .find(|loan| loan.terms.bond_commitment() == id)
            .context("the borrower has no such loan")
    }

    /// What the borrower has to keep across a restart, apart from its wallet's notes.
    pub fn save(&self) -> Result<serde_json::Value> {
        Ok(serde_json::to_value(&self.loans)?)
    }

    pub fn restore(&mut self, saved: serde_json::Value) -> Result<()> {
        self.loans = serde_json::from_value(saved)?;
        Ok(())
    }

    /// `tip` is the chain tip at the time of the message, from which the borrower watches.
    pub fn receive(&mut self, from: Role, message: Message, tip: u32) -> Result<()> {
        match (from, message) {
            (Role::Originator, Message::Terms { terms }) => {
                ensure!(
                    terms.borrower_id == self.wallet.id(),
                    "the terms name another borrower"
                );
                if self.loan(terms.bond_commitment()).is_ok() {
                    // the same terms again
                    return Ok(());
                }
                self.loans.push(Loan {
                    terms,
                    accepted: false,
                    cursor: tip,
                    loan_note: None,
                    drawn: false,
                    repaid: false,
                });
                Ok(())
            }
            (_, Message::Payment { note }) => {
                self.wallet.accept(note);
                Ok(())
            }
            (_, message) => bail!("the borrower does not expect a {} message", message.kind()),
        }
    }

    /// Accept the terms and tell the originator.
    pub fn accept(&mut self, id: Word) -> Result<(Done, Vec<Envelope>)> {
        let loan = self.loan(id)?;
        ensure!(!loan.accepted, "the borrower already accepted these terms");
        loan.accepted = true;
        Ok((
            Done::Confirmed(format!(
                "{} accepted loan {} and told {}, which now tells the fund.",
                Role::Borrower.label(),
                id.to_hex(),
                Role::Originator.label()
            )),
            vec![Envelope {
                from: Role::Borrower,
                to: Role::Originator,
                message: Message::Acceptance { loan: id },
            }],
        ))
    }

    /// Consume the loan note the borrower found on-chain.
    pub async fn take_loan(&mut self, net: &mut Net, id: Word) -> Result<Done> {
        let note = self
            .loan(id)?
            .loan_note
            .clone()
            .context("the borrower has not found the loan note on-chain")?;
        // The loan note names its target only in a commitment, which the borrower opens.
        let opening = self.loan(id)?.terms.loan_opening();
        let consumed = net
            .claim_opening(
                "borrower-consumes-loan-note",
                &mut self.wallet.actor,
                std::slice::from_ref(&note),
                vec![opening],
            )
            .await?;
        net.verify_private_update(&self.wallet.actor, consumed.block)
            .await?;
        self.loan(id)?.drawn = true;
        Ok(Done::Confirmed(format!(
            "{} consumed loan note {} in block {}.",
            Role::Borrower.label(),
            note.id(),
            consumed.block
        )))
    }

    /// Repay the loan with a private repayment SWAP note, which whoever holds the bond can
    /// fill.
    pub async fn repay(&mut self, net: &mut Net, id: Word) -> Result<Done> {
        let terms = self.loan(id)?.terms;
        let repayment = terms.repayment_note()?;
        let request = send_request(std::slice::from_ref(&repayment), self.wallet.id(), &[])?;
        // the stablecoin's policy decides whether the repayment leaves the account
        let label = "borrower-sends-repayment-note";
        let repaid = match submit(net, &mut self.wallet.actor, label, request).await? {
            Ok(repaid) => repaid,
            Err(rejected) => return Ok(rejected),
        };
        net.verify_private_update(&self.wallet.actor, repaid.block)
            .await?;
        self.loan(id)?.repaid = true;
        Ok(Done::Confirmed(format!(
            "{} sent {} stablecoins in a private repayment note in block {}. Only the holder \
             of the bond can fill it.",
            Role::Borrower.label(),
            terms.repayment_amount()?.as_u64(),
            repaid.block
        )))
    }

    /// The loan whose note is on-chain and not taken yet, if any. The note pays the borrower
    /// and nobody else, so a wallet that claims by itself takes it without being asked.
    pub fn loan_to_take(&self) -> Option<Word> {
        self.loans
            .iter()
            .find(|loan| loan.loan_note.is_some() && !loan.drawn)
            .map(|loan| loan.terms.bond_commitment())
    }

    /// Search the new blocks for the loan notes of accepted loans. The borrower derives each
    /// note from the terms and recognizes it by its contents.
    pub async fn observe(&mut self, net: &Net, tip: u32) -> Result<()> {
        for loan in &mut self.loans {
            if let (Some(note), false) = (&loan.loan_note, loan.drawn) {
                // The borrower's own transaction reveals the note's nullifier. Seeing it
                // on-chain also recovers a loan taken just before a restart.
                loan.drawn = net.spent_at(note.nullifier(), 0.into()).await?.is_some();
            }
            if loan.loan_note.is_some() || loan.cursor > tip {
                continue;
            }
            let expected = loan.terms.expected_loan_note()?;
            let found = net
                .find("borrower-finds-loan-note", &expected, loan.cursor, tip)
                .await?;
            loan.loan_note = found.map(|(note, _)| note);
            loan.cursor = tip + 1;
        }
        Ok(())
    }

    pub async fn view(&self, faucet: Option<&Account>) -> Result<PartyView> {
        let loans = self
            .loans
            .iter()
            .map(|loan| {
                let status = match (loan.accepted, &loan.loan_note, loan.drawn, loan.repaid) {
                    (false, ..) => "Proposed by the originator. Not accepted yet.",
                    (true, None, ..) => "Accepted. Watching the chain for the loan note.",
                    (true, Some(_), false, _) => {
                        "The loan note is on-chain, addressed to this account."
                    }
                    (_, _, true, false) => "Holds the principal. The repayment is due.",
                    (_, _, true, true) => "Repaid principal plus interest.",
                };
                // the same order as the status
                let status_code = match (loan.accepted, &loan.loan_note, loan.drawn, loan.repaid) {
                    (false, ..) => "proposed",
                    (true, None, ..) => "accepted",
                    (true, Some(_), false, _) => "funded",
                    (_, _, true, false) => "drawn",
                    (_, _, true, true) => "repaid",
                };
                Ok(LoanView {
                    accepted: Some(loan.accepted),
                    stage: if loan.repaid { "repaid" } else { "open" },
                    loan_note_seen: loan.loan_note.is_some(),
                    drawn: loan.drawn,
                    repaid: loan.repaid,
                    status: status.into(),
                    status_code,
                    ..terms_view(&loan.terms)?
                })
            })
            .collect::<Result<_>>()?;
        self.wallet.view(faucet, loans).await
    }
}
