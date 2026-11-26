//! What one role tells another off-chain.
//!
//! A role never reads another role's state. Everything it learns from a counterparty arrives
//! as a [`Message`] in an [`Envelope`], which the desk hands from the sender's outbox to the
//! recipient's `receive`. With the roles in one process the hand-over is a function call. With
//! one process per role it is where the signed and encrypted peer messages go.

use drex_credit::{sale::BondSale, terms::CreditTerms};
use miden_protocol::{Word, block::BlockNumber, note::Note};
use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Role {
    /// Proposes loans and controls the network faucet of the bonds.
    Originator,
    /// The first fund.
    Creditor,
    /// A second fund, which can also buy a bond from the first.
    Investor,
    Borrower,
    /// The stablecoin's issuer.
    Authority,
    /// An account with a public balance, the subject of the seizure.
    Holder,
    /// The account confiscated amounts are re-minted to.
    Recovery,
}

impl Role {
    pub const ALL: [Self; 7] = [
        Self::Originator,
        Self::Creditor,
        Self::Investor,
        Self::Borrower,
        Self::Authority,
        Self::Holder,
        Self::Recovery,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Originator => "originator",
            Self::Creditor => "creditor",
            Self::Investor => "investor",
            Self::Borrower => "borrower",
            Self::Authority => "authority",
            Self::Holder => "holder",
            Self::Recovery => "recovery",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|role| role.name() == name)
    }
}

pub(super) enum Message {
    /// Originator to the borrower and to the fund it names as creditor: the terms it proposes.
    Terms { terms: CreditTerms },
    /// Borrower to the originator: it accepts the terms of this loan.
    Acceptance { loan: Word },
    /// The fund selling a bond to the fund buying it: the loan's terms, the details of the
    /// sale, and the block from which the buyer has to watch for the repayment.
    SaleOffer {
        terms: CreditTerms,
        sale: BondSale,
        since: BlockNumber,
    },
    /// The creator of a note to its recipient: the note's details, which the chain does not
    /// hold for a private note. The authority sends it for a mint, a payer for a payment.
    Payment { note: Note },
}

impl Message {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Terms { .. } => "terms",
            Self::Acceptance { .. } => "acceptance",
            Self::SaleOffer { .. } => "sale-offer",
            Self::Payment { .. } => "payment",
        }
    }

    /// The loan or note the message is about.
    pub fn subject(&self) -> String {
        match self {
            Self::Terms { terms } | Self::SaleOffer { terms, .. } => {
                terms.bond_commitment().to_hex()
            }
            Self::Acceptance { loan } => loan.to_hex(),
            Self::Payment { note } => note.id().to_hex(),
        }
    }
}

pub(super) struct Envelope {
    pub from: Role,
    pub to: Role,
    pub message: Message,
}

/// A delivered message as the timeline shows it. The content stays with the two roles.
#[derive(Clone, Debug, Serialize)]
pub(super) struct Delivered {
    pub from: Role,
    pub to: Role,
    pub kind: &'static str,
    pub subject: String,
    pub block: u32,
}
