//! The credit originator: it proposes the terms of a loan to the borrower, tells the fund it
//! chose of the loan once the borrower accepted, issues the bond through the network faucet it
//! controls, and follows each bond from holder to holder.
//!
//! The fund never gets the terms. It gets what it needs to finance the loan and to collect the
//! repayment ([`drex_credit::terms::BondTerms`]): no account of the borrower, and the RECIPIENT
//! of the loan note, which the originator and the borrower agreed on with the terms.
//!
//! The bond faucet's send policy attaches the details of every private note holding a bond,
//! encrypted to the originator's key (protocol PR 4284). The originator reads every block with
//! that key and keeps a ledger of its bonds ([`Tracker`]): which account holds each one, or
//! which note it is in. Nobody tells it of a sale: it learns it from the chain. Its key opens
//! no note that holds stablecoins, so it does not see what was paid.

use anyhow::{Context, Result, bail, ensure};
use drex_atomic_ccb::cash::issuer_public_key;
use drex_credit::{
    faucets::bond_status,
    terms::{BondTerms, CreditTerms},
    tracker::{NoteKind, Tracker, Whereabouts},
};
use miden_protocol::{
    Word, account::AccountId, asset::AssetAmount, block::BlockNumber,
    crypto::ecdh::ecgfp5::SecretKey,
};
use serde::{Deserialize, Serialize};

use super::{
    super::{Net, send_request},
    authority::BLOCKS_PER_READ,
    codec::{from_hex, to_hex, wire},
    messages::{Envelope, Message, Role},
    views::{BondView, LoanView, PartyView, SyncView},
    wallet::Done,
};
use crate::ledger::Actor;

#[derive(Deserialize, Serialize)]
struct Loan {
    #[serde(with = "wire")]
    terms: CreditTerms,
    accepted: bool,
    /// The block of the MINT note, once it is sent.
    mint_block: Option<u32>,
    /// How the faucet's public storage records the bond, as last read.
    #[serde(skip, default = "not_issued")]
    bond_status: &'static str,
}

fn not_issued() -> &'static str {
    "not issued"
}

pub(super) struct Originator {
    pub actor: Actor,
    pub nft_faucet: AccountId,
    stablecoin: AccountId,
    /// The key that opens private notes holding a bond. The faucet's public storage holds its
    /// public half.
    bond_key: SecretKey,
    /// Where each bond is, read from the blocks with the key.
    ledger: Tracker,
    first: u32,
    /// The accounts the originator can put a name to.
    pub directory: Vec<(Role, AccountId)>,
    loans: Vec<Loan>,
}

impl Originator {
    /// `first` is the first block the originator reads, no later than its faucet's deployment.
    pub fn new(
        actor: Actor,
        nft_faucet: AccountId,
        stablecoin: AccountId,
        bond_key: SecretKey,
        first: u32,
    ) -> Self {
        Self {
            actor,
            nft_faucet,
            stablecoin,
            bond_key,
            ledger: Tracker::new(nft_faucet, first),
            first,
            directory: Vec::new(),
            loans: Vec::new(),
        }
    }

    /// Tell the originator the accounts of the demo's roles, so that it names them.
    pub fn know(&mut self, directory: Vec<(Role, AccountId)>) {
        for (_, account) in &directory {
            self.ledger.know(*account);
        }
        self.directory = directory;
    }

    fn loan(&mut self, id: Word) -> Result<&mut Loan> {
        self.loans
            .iter_mut()
            .find(|loan| loan.terms.bond_commitment() == id)
            .context("the originator has no such loan")
    }

    /// What the originator has to keep across a restart.
    pub fn save(&self) -> Result<serde_json::Value> {
        Ok(serde_json::json!({"loans": self.loans, "ledger": to_hex(&self.ledger)}))
    }

    pub fn restore(&mut self, mut saved: serde_json::Value) -> Result<()> {
        self.loans = serde_json::from_value(saved["loans"].take())?;
        let ledger: Tracker = from_hex(&serde_json::from_value::<String>(saved["ledger"].take())?)?;
        ensure!(
            ledger.faucet() == self.nft_faucet,
            "the saved ledger is of another faucet"
        );
        self.ledger = ledger;
        let directory = std::mem::take(&mut self.directory);
        self.know(directory);
        Ok(())
    }

    /// Propose a loan to the borrower. Nothing goes on-chain, and the fund that is to finance
    /// it hears of it only once the borrower accepted (see [`Self::receive`]).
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
        // The faucet will mint the bond into the issue note, which carries no attachment. The
        // originator derives it from the terms, so its ledger recognizes it on-chain.
        self.ledger.expect(&terms.issue_note()?);
        self.loans.push(Loan {
            terms,
            accepted: false,
            mint_block: None,
            bond_status: "not issued",
        });
        let outbox = vec![Envelope {
            from: Role::Originator,
            to: Role::Borrower,
            message: Message::Terms { terms },
        }];
        Ok((
            Done::Confirmed(format!(
                "{} proposed loan {} to {}. Nothing is on-chain yet, and {} hears of the loan \
                 only once the borrower accepted.",
                Role::Originator.label(),
                terms.bond_commitment().to_hex(),
                Role::Borrower.label(),
                creditor.0.label()
            )),
            outbox,
        ))
    }

    /// Apply a message, and return what the originator sends in answer: when the borrower
    /// accepts, the chosen fund gets the loan without the borrower.
    pub fn receive(&mut self, from: Role, message: Message) -> Result<Vec<Envelope>> {
        match (from, message) {
            (Role::Borrower, Message::Acceptance { loan }) => {
                let loan = self.loan(loan)?;
                loan.accepted = true;
                let terms = loan.terms;
                // An acceptance that arrives again gets the same answer: the fund ignores a
                // loan it already knows.
                let fund = self
                    .role_of(terms.creditor_id)
                    .context("the terms name a fund the originator does not know")?;
                Ok(vec![Envelope {
                    from: Role::Originator,
                    to: fund,
                    message: Message::Funding {
                        terms: terms.bond_terms(),
                    },
                }])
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
        let published = net.rpc().get_note_by_id(mint_note.id()).await.ok();
        let sent = match (mint_block, published) {
            (Some(block), _) => BlockNumber::from(block),
            // sent before a restart that lost the record of it
            (None, Some(note)) => note.inclusion_proof().location().block_num(),
            (None, None) => {
                let request = send_request(
                    std::slice::from_ref(&mint_note),
                    self.actor.id,
                    &[nft_faucet],
                )?;
                let sent = net
                    .submit("originator-sends-mint-note", &mut self.actor, request)
                    .await?;
                net.verify_private_update(&self.actor, sent.block).await?;
                sent.block
            }
        };
        self.loan(id)?.mint_block = Some(sent.as_u32());
        let (_, minted_at) = net
            .network_transaction(
                "faucet-mints-bond-into-issue-note",
                &mint_note,
                nft_faucet,
                sent,
            )
            .await?;
        // the block shows the issue note's header, and the originator knows the note
        net.reveal(&issue_note);
        Ok(Done::Confirmed(format!(
            "The MINT note was included in block {sent}. The network faucet consumed it in \
             block {minted_at} and minted the bond into private issue note {}.",
            issue_note.id()
        )))
    }

    /// Read how the faucet's public storage records each bond, and read the new blocks into
    /// the ledger with the originator's key.
    pub async fn observe(&mut self, net: &Net, tip: u32) -> Result<SyncView> {
        let faucet = net.public_account(self.nft_faucet).await?;
        ensure!(
            issuer_public_key(&faucet)? == self.bond_key.public_key(),
            "the bond faucet encrypts to another key than the originator's"
        );
        for loan in &mut self.loans {
            loan.bond_status = bond_status(&faucet, loan.terms.bond_commitment())?;
        }
        let next = self.ledger.next_block();
        for number in next..=tip.min(next.saturating_add(BLOCKS_PER_READ - 1)) {
            let block = net.block(number.into()).await?;
            self.ledger
                .read_block(number, block.body(), &self.bond_key)?;
        }
        Ok(SyncView::scanned(self.first, self.ledger.next_block(), tip))
    }

    fn role_of(&self, account: AccountId) -> Option<Role> {
        self.directory
            .iter()
            .find(|(_, id)| *id == account)
            .map(|(role, _)| *role)
    }

    /// Where the bond of these terms is, by the originator's ledger.
    fn bond(&self, terms: &CreditTerms) -> BondView {
        let item = terms.bond_commitment();
        let of = |state, account: AccountId, block| BondView {
            state,
            account: Some(account.to_hex()),
            role: self.role_of(account),
            block,
            ..BondView::default()
        };
        let last = self.ledger.last_consumed(item);
        let last_block = last.and_then(|note| note.consumed).map(|(block, _)| block);
        match self.ledger.whereabouts(item) {
            Whereabouts::Unknown => BondView {
                state: "not-issued",
                ..BondView::default()
            },
            Whereabouts::Held(account) => of("held", account, last_block),
            // the account that returned the bond to the faucet
            Whereabouts::Burned => match last {
                Some(note) => of("burned", note.sender, last_block),
                None => BondView {
                    state: "burned",
                    ..BondView::default()
                },
            },
            Whereabouts::InNote(note) if note.sender == self.nft_faucet => BondView {
                state: "issue-note",
                block: Some(note.created),
                ..BondView::default()
            },
            Whereabouts::InNote(note) => {
                let state = match note.kind {
                    NoteKind::Burn => "returning",
                    NoteKind::P2id => "in-transit",
                    NoteKind::Swap | NoteKind::Other | NoteKind::BlindedPayment => "offered",
                };
                let to = note.target.filter(|_| note.kind == NoteKind::P2id);
                BondView {
                    to_account: to.map(|account| account.to_hex()),
                    to_role: to.and_then(|account| self.role_of(account)),
                    ..of(state, note.sender, Some(note.created))
                }
            }
        }
    }

    pub fn view(&self) -> Result<PartyView> {
        let loans = self
            .loans
            .iter()
            .map(|loan| {
                let bond = self.bond(&loan.terms);
                let status = match (loan.accepted, loan.mint_block, loan.bond_status) {
                    (false, ..) => "Proposed. Waiting for the borrower to accept.",
                    (true, None, _) => {
                        "Accepted by the borrower, and the fund was told. The bond is not issued."
                    }
                    (true, Some(_), "not issued") => {
                        "MINT note sent. Waiting for the network faucet."
                    }
                    (_, _, "burned") => "The faucet records the bond as burned.",
                    // from here on the originator reads the chain with its key
                    _ => match bond.state {
                        "held" => "Funded. The bond is with its holder.",
                        "in-transit" | "offered" => "The bond is changing hands.",
                        "returning" => "Repaid. The bond is on its way back to the faucet.",
                        _ => "The faucet minted the bond into the issue note.",
                    },
                };
                let stage = match loan.bond_status {
                    "not issued" => "proposed",
                    "burned" => "repaid",
                    _ => "issued",
                };
                // the same order as the status
                let status_code = match (loan.accepted, loan.mint_block, loan.bond_status) {
                    (false, ..) => "proposed",
                    (true, None, _) => "accepted",
                    (true, Some(_), "not issued") => "mint-sent",
                    (_, _, "burned") => "burned",
                    _ => match bond.state {
                        "held" => "funded",
                        "in-transit" | "offered" => "changing-hands",
                        "returning" => "repaid",
                        _ => "issued",
                    },
                };
                Ok(LoanView {
                    accepted: Some(loan.accepted),
                    stage,
                    mint_sent: loan.mint_block.is_some(),
                    bond_status: Some(loan.bond_status),
                    bond: Some(bond),
                    status: status.into(),
                    status_code,
                    ..terms_view(&loan.terms)?
                })
            })
            .collect::<Result<_>>()?;
        Ok(PartyView {
            account: self.actor.id.to_hex(),
            loans,
            ..PartyView::default()
        })
    }
}

/// The terms of a loan, as the originator and the borrower know them.
pub(super) fn terms_view(terms: &CreditTerms) -> Result<LoanView> {
    Ok(LoanView {
        borrower: Some(terms.borrower_id.to_hex()),
        ..bond_terms_view(&terms.bond_terms())?
    })
}

/// A loan as a fund knows it: without the borrower.
pub(super) fn bond_terms_view(terms: &BondTerms) -> Result<LoanView> {
    Ok(LoanView {
        id: terms.bond_commitment.to_hex(),
        principal: terms.principal.as_u64(),
        interest_percent: terms.interest_percent,
        interest: terms.interest()?.as_u64(),
        repayment: terms.repayment_amount()?.as_u64(),
        creditor: terms.creditor_id.to_hex(),
        stage: "open",
        ..LoanView::default()
    })
}
