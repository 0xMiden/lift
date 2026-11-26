//! The credit originator: it proposes the terms of a loan, and issues the bond of an accepted
//! loan through the network faucet it controls.

use anyhow::{Context, Result, bail, ensure};
use drex_credit::{faucets::bond_status, terms::CreditTerms};
use miden_protocol::{Word, account::AccountId, asset::AssetAmount, block::BlockNumber};

use super::{
    super::{Net, send_request},
    messages::{Envelope, Message, Role},
    views::{LoanView, PartyView},
    wallet::Done,
};
use crate::ledger::Actor;

struct Loan {
    terms: CreditTerms,
    accepted: bool,
    /// The block of the MINT note, once it is sent.
    mint_block: Option<BlockNumber>,
    /// How the faucet's public storage records the bond, as last read.
    bond_status: &'static str,
}

pub(super) struct Originator {
    pub actor: Actor,
    pub nft_faucet: AccountId,
    stablecoin: AccountId,
    loans: Vec<Loan>,
}

impl Originator {
    pub fn new(actor: Actor, nft_faucet: AccountId, stablecoin: AccountId) -> Self {
        Self {
            actor,
            nft_faucet,
            stablecoin,
            loans: Vec::new(),
        }
    }

    fn loan(&mut self, id: Word) -> Result<&mut Loan> {
        self.loans
            .iter_mut()
            .find(|loan| loan.terms.bond_commitment() == id)
            .context("the originator has no such loan")
    }

    /// Propose a loan to the borrower and to the fund named as creditor. Nothing goes
    /// on-chain: the terms stay between the three parties.
    pub fn propose(
        &mut self,
        borrower: AccountId,
        creditor: (Role, AccountId),
        principal: u64,
        interest_percent: u8,
    ) -> Result<(Done, Vec<Envelope>)> {
        let terms = CreditTerms {
            originator_id: self.actor.id,
            nft_faucet_id: self.nft_faucet,
            stablecoin_faucet_id: self.stablecoin,
            borrower_id: borrower,
            creditor_id: creditor.1,
            principal: AssetAmount::new(principal)?,
            interest_percent,
            salt: rand::random(),
        };
        // the repayment must be a valid amount
        terms.repayment_amount()?;
        self.loans.push(Loan {
            terms,
            accepted: false,
            mint_block: None,
            bond_status: "not issued",
        });
        let outbox = [Role::Borrower, creditor.0]
            .into_iter()
            .map(|to| Envelope {
                from: Role::Originator,
                to,
                message: Message::Terms { terms },
            })
            .collect();
        Ok((
            Done::Confirmed(format!(
                "The originator proposed loan {} to the borrower and the {}. Nothing is \
                 on-chain yet.",
                terms.bond_commitment().to_hex(),
                creditor.0.name()
            )),
            outbox,
        ))
    }

    pub fn receive(&mut self, from: Role, message: Message) -> Result<()> {
        match (from, message) {
            (Role::Borrower, Message::Acceptance { loan }) => {
                self.loan(loan)?.accepted = true;
                Ok(())
            }
            (_, message) => bail!(
                "the originator does not expect a {} message",
                message.kind()
            ),
        }
    }

    /// Send a public MINT note to the network faucet, which consumes it and mints the bond
    /// into the private issue SWAP note.
    pub async fn issue(&mut self, net: &mut Net, id: Word) -> Result<Done> {
        let nft_faucet = self.nft_faucet;
        let (terms, accepted, mint_block) = {
            let loan = self.loan(id)?;
            (loan.terms, loan.accepted, loan.mint_block)
        };
        ensure!(accepted, "the borrower has not accepted the terms");
        let issue_note = terms.issue_note()?;
        let mint_note = terms.mint_note(&issue_note)?;
        let sent = match mint_block {
            Some(block) => block,
            None => {
                let request = send_request(
                    std::slice::from_ref(&mint_note),
                    self.actor.id,
                    &[nft_faucet],
                )?;
                let sent = net
                    .submit("originator-sends-mint-note", &mut self.actor, request)
                    .await?;
                net.verify_private_update(&self.actor, sent.block).await?;
                self.loan(id)?.mint_block = Some(sent.block);
                sent.block
            }
        };
        let (_, minted_at) = net
            .network_transaction(
                "faucet-mints-bond-into-issue-note",
                &mint_note,
                nft_faucet,
                sent,
            )
            .await?;
        Ok(Done::Confirmed(format!(
            "The MINT note was included in block {sent}. The network faucet consumed it in \
             block {minted_at} and minted the bond into private issue note {}.",
            issue_note.id()
        )))
    }

    /// Read how the faucet's public storage records each bond.
    pub async fn observe(&mut self, net: &Net) -> Result<()> {
        let faucet = net.public_account(self.nft_faucet).await?;
        for loan in &mut self.loans {
            loan.bond_status = bond_status(&faucet, loan.terms.bond_commitment())?;
        }
        Ok(())
    }

    pub fn view(&self) -> Result<PartyView> {
        let loans = self
            .loans
            .iter()
            .map(|loan| {
                let status = match (loan.accepted, loan.mint_block, loan.bond_status) {
                    (false, ..) => "Proposed. Waiting for the borrower to accept.",
                    (true, None, _) => "Accepted by the borrower. The bond is not issued.",
                    (true, Some(_), "not issued") => {
                        "MINT note sent. Waiting for the network faucet."
                    }
                    (_, _, "burned") => "The faucet records the bond as burned.",
                    _ => "The faucet minted the bond into the issue note.",
                };
                Ok(LoanView {
                    accepted: loan.accepted,
                    mint_sent: loan.mint_block.is_some(),
                    bond_status: Some(loan.bond_status),
                    status: status.into(),
                    ..terms_view(&loan.terms)?
                })
            })
            .collect::<Result<_>>()?;
        Ok(PartyView {
            account: self.actor.id.to_hex(),
            balance: None,
            loans,
            unclaimed: vec![],
        })
    }
}

/// The terms of a loan, which all of its parties know.
pub(super) fn terms_view(terms: &CreditTerms) -> Result<LoanView> {
    Ok(LoanView {
        id: terms.bond_commitment().to_hex(),
        principal: terms.principal.as_u64(),
        interest_percent: terms.interest_percent,
        interest: terms.interest()?.as_u64(),
        repayment: terms.repayment_amount()?.as_u64(),
        borrower: terms.borrower_id.to_hex(),
        creditor: terms.creditor_id.to_hex(),
        ..LoanView::default()
    })
}
