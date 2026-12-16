//! What one role tells another off-chain.
//!
//! A role never reads another role's state. Everything it learns from a counterparty arrives
//! as a [`Message`] in an [`Envelope`]. With the roles in one process, the desk hands it from
//! the sender's outbox to the recipient's `receive`. With one process per role it travels as a
//! signed and encrypted envelope over HTTP (see [`super::transport`]), and the recipient
//! accepts it only from a role that may send that kind of message.

use anyhow::{Context, Result, bail, ensure};
use drex_atomic_ccb::offer::decode_message;
use drex_credit::{
    issuance::{Offer, Proposal},
    sale::BondSale,
};
use miden_protocol::{Word, block::BlockNumber, note::Note, utils::serde::Serializable};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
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

    /// The party as a person reads it: who it stands for in the CCB flow, and its role. The
    /// desks show the same names (`frontends/ui/parties.js`).
    pub fn label(self) -> &'static str {
        match self {
            Self::Originator => "SCD (originator)",
            Self::Creditor => "FIDC 1 (first fund)",
            Self::Investor => "FIDC 2 (second fund)",
            Self::Borrower => "Company A (borrower)",
            Self::Authority => "Stablecoin issuer (token authority)",
            Self::Holder => "Company B (account holder)",
            Self::Recovery => "Recovery account (forced transfer)",
        }
    }

    /// Whether this role has anything to do with `other` directly. A fund and the borrower do
    /// not: the originator stands between them. Neither holds the other's contact, neither
    /// accepts a message from the other, and neither pays the other by name. What passes
    /// between them is on-chain: notes that name no account.
    pub fn knows(self, other: Self) -> bool {
        let fund = |role| matches!(role, Self::Creditor | Self::Investor);
        !((fund(self) && other == Self::Borrower) || (self == Self::Borrower && fund(other)))
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|role| role.name() == name)
    }
}

#[derive(Clone)]
pub(super) enum Message {
    /// Originator to the borrower: the terms it proposes. Nobody else gets them.
    Terms {
        terms: Proposal,
    },
    /// Borrower to the originator: it accepts the terms of this loan.
    Acceptance {
        loan: Word,
        note: Note,
    },
    /// The fund selling a bond to the fund buying it: what the seller knows of the loan, the
    /// details of the sale, and the block from which the buyer has to watch for the repayment.
    SaleOffer {
        terms: Offer,
        sale: BondSale,
        since: BlockNumber,
    },
    /// The creator of a note to its recipient: the note's details, which the chain does not
    /// hold for a private note. The authority sends it for a mint, a payer for a payment.
    Payment {
        note: Note,
    },
    /// Originator to the fund it chose, once the borrower accepted: the loan without the
    /// borrower. A fund hears nothing of a loan the borrower has not accepted.
    Funding {
        terms: Offer,
    },
    Escrow {
        loan: Word,
        note: Note,
    },
    Repayment {
        loan: Word,
        note: Note,
        burn_serial: Word,
    },
    Cancelled {
        loan: Word,
    },
    /// SCD asks the settled holder to reserve its bond without identifying the borrower.
    ReserveCollection {
        loan: Word,
        bond: Word,
    },
    /// The fund has durably excluded a sale and can receive the private repayment note.
    CollectionReserved {
        loan: Word,
        bond: Word,
    },
    /// A fund that pledges a bond to the lending pool tells the other fund what it knows of
    /// the loan, as it would for a sale, and the block from which the pledge can be on the
    /// chain. From the pool's deadline on the other fund can buy the bond from the pool, and
    /// with this it can hold it and collect. It names no borrower: an [`Offer`] holds only a
    /// commitment to the borrower's account.
    PledgeNotice {
        terms: Offer,
        since: BlockNumber,
    },
    /// SCD supplies only the fund-safe terms and the new fund's private delivery.
    Replacement {
        terms: Offer,
        note: Note,
    },
}

/// The kinds of message, as the envelope names them.
const KINDS: [&str; 12] = [
    "terms",
    "acceptance",
    "sale-offer",
    "payment",
    "funding",
    "escrow",
    "repayment",
    "cancelled",
    "reserve-collection",
    "collection-reserved",
    "pledge-notice",
    "replacement",
];

impl Message {
    pub fn needs_faucet(&self) -> bool {
        matches!(self, Self::SaleOffer { .. } | Self::Replacement { .. })
    }

    /// Whether `sender` may send this kind of message to `recipient`. A recipient rejects
    /// every other envelope, whoever signed it.
    pub fn allowed(kind: &str, sender: Role, recipient: Role) -> bool {
        use Role::{Authority, Borrower, Creditor, Investor, Originator};
        let holds_stablecoins = |role| !matches!(role, Originator | Authority);
        match kind {
            // the terms name the borrower, so no fund may be sent them
            "terms" => sender == Originator && recipient == Borrower,
            "funding" | "replacement" => {
                sender == Originator && matches!(recipient, Creditor | Investor)
            }
            "acceptance" => sender == Borrower && recipient == Originator,
            "escrow" => matches!(sender, Creditor | Investor) && recipient == Originator,
            "repayment" => {
                (sender == Borrower && recipient == Originator)
                    || (sender == Originator && matches!(recipient, Creditor | Investor))
            }
            "cancelled" | "reserve-collection" => {
                sender == Originator && matches!(recipient, Creditor | Investor)
            }
            "collection-reserved" => {
                matches!(sender, Creditor | Investor) && recipient == Originator
            }
            "sale-offer" | "pledge-notice" => matches!(
                (sender, recipient),
                (Creditor, Investor) | (Investor, Creditor)
            ),
            // a mint from the issuer, or a payment from another account holder, but never
            // between a fund and the borrower
            "payment" => {
                holds_stablecoins(recipient)
                    && sender != recipient
                    && sender.knows(recipient)
                    && (sender == Authority || holds_stablecoins(sender))
            }
            _ => false,
        }
    }

    /// The envelope's tag: the kind of message and the role that claims to send it. The
    /// sender's signature covers the tag.
    pub fn tag(&self, sender: Role) -> u8 {
        let kind = KINDS.iter().position(|kind| *kind == self.kind());
        (kind.unwrap_or(0) as u8) << 4 | sender as u8
    }

    /// The kind and the claimed sender in an envelope's tag.
    pub fn read_tag(tag: u8) -> Result<(&'static str, Role)> {
        let kind = KINDS
            .get(usize::from(tag >> 4))
            .context("unknown kind of credit message")?;
        let sender = Role::ALL
            .get(usize::from(tag & 0x0f))
            .context("unknown sender role")?;
        Ok((kind, *sender))
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        match self {
            Self::Terms { terms } => terms.to_bytes(),
            Self::Acceptance { loan, note } | Self::Escrow { loan, note } => {
                (loan, note).to_bytes()
            }
            Self::Repayment {
                loan,
                note,
                burn_serial,
            } => (loan, note, burn_serial).to_bytes(),
            Self::Cancelled { loan } => loan.to_bytes(),
            Self::ReserveCollection { loan, bond } | Self::CollectionReserved { loan, bond } => {
                (loan, bond).to_bytes()
            }
            Self::Replacement { terms, note } => (terms, note).to_bytes(),
            Self::SaleOffer { terms, sale, since } => (*terms, (*sale, since.as_u32())).to_bytes(),
            Self::PledgeNotice { terms, since } => (*terms, since.as_u32()).to_bytes(),
            Self::Payment { note } => note.to_bytes(),
            Self::Funding { terms } => terms.to_bytes(),
        }
    }

    pub fn from_bytes(kind: &str, bytes: &[u8]) -> Result<Self> {
        Ok(match kind {
            "terms" => Self::Terms {
                terms: decode_message(bytes)?,
            },
            "acceptance" => {
                let (loan, note) = decode_message(bytes)?;
                Self::Acceptance { loan, note }
            }
            "escrow" => {
                let (loan, note) = decode_message(bytes)?;
                Self::Escrow { loan, note }
            }
            "cancelled" => Self::Cancelled {
                loan: decode_message(bytes)?,
            },
            "reserve-collection" => {
                let (loan, bond) = decode_message(bytes)?;
                Self::ReserveCollection { loan, bond }
            }
            "collection-reserved" => {
                let (loan, bond) = decode_message(bytes)?;
                Self::CollectionReserved { loan, bond }
            }
            "replacement" => {
                let (terms, note) = decode_message(bytes)?;
                Self::Replacement { terms, note }
            }
            "repayment" => {
                let (loan, note, burn_serial) = decode_message(bytes)?;
                Self::Repayment {
                    loan,
                    note,
                    burn_serial,
                }
            }
            "sale-offer" => {
                let (terms, (sale, since)): (Offer, (BondSale, u32)) = decode_message(bytes)?;
                // The recipient checks the exact token against the faucet's replacement chain.
                ensure!(
                    sale.bond.faucet_id() == terms.storage.faucet_id(),
                    "wrong sale faucet"
                );
                Self::SaleOffer {
                    terms,
                    sale,
                    since: since.into(),
                }
            }
            "pledge-notice" => {
                let (terms, since): (Offer, u32) = decode_message(bytes)?;
                Self::PledgeNotice {
                    terms,
                    since: since.into(),
                }
            }
            "payment" => Self::Payment {
                note: decode_message(bytes)?,
            },
            "funding" => Self::Funding {
                terms: decode_message(bytes)?,
            },
            other => bail!("unknown kind of credit message `{other}`"),
        })
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Self::Terms { .. } => "terms",
            Self::Acceptance { .. } => "acceptance",
            Self::Escrow { .. } => "escrow",
            Self::Repayment { .. } => "repayment",
            Self::Cancelled { .. } => "cancelled",
            Self::ReserveCollection { .. } => "reserve-collection",
            Self::CollectionReserved { .. } => "collection-reserved",
            Self::SaleOffer { .. } => "sale-offer",
            Self::PledgeNotice { .. } => "pledge-notice",
            Self::Replacement { .. } => "replacement",
            Self::Payment { .. } => "payment",
            Self::Funding { .. } => "funding",
        }
    }

    /// The loan or note the message is about.
    pub fn subject(&self) -> String {
        match self {
            Self::Terms { terms } => terms.id.to_hex(),
            Self::Funding { terms }
            | Self::Replacement { terms, .. }
            | Self::SaleOffer { terms, .. }
            | Self::PledgeNotice { terms, .. } => terms.id.to_hex(),
            Self::Acceptance { loan, .. }
            | Self::Escrow { loan, .. }
            | Self::Repayment { loan, .. }
            | Self::ReserveCollection { loan, .. }
            | Self::CollectionReserved { loan, .. }
            | Self::Cancelled { loan } => loan.to_hex(),
            Self::Payment { note } => note.id().to_hex(),
        }
    }
}

#[derive(Clone)]
pub(super) struct Envelope {
    pub from: Role,
    pub to: Role,
    pub message: Message,
}

/// A role's pending handoff, saved atomically alongside its loan state.
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Handoff {
    from: Role,
    to: Role,
    kind: String,
    payload: Vec<u8>,
}
impl Handoff {
    pub fn capture(e: &Envelope) -> Self {
        Self {
            from: e.from,
            to: e.to,
            kind: e.message.kind().into(),
            payload: e.message.to_bytes(),
        }
    }
    pub fn envelope(&self) -> Result<Envelope> {
        ensure!(
            Message::allowed(&self.kind, self.from, self.to),
            "invalid saved handoff"
        );
        Ok(Envelope {
            from: self.from,
            to: self.to,
            message: Message::from_bytes(&self.kind, &self.payload)?,
        })
    }
}

/// A delivered message as the timeline shows it. The content stays with the two roles.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Delivered {
    pub from: Role,
    pub to: Role,
    pub kind: String,
    pub subject: String,
    pub block: u32,
}

#[cfg(test)]
pub(super) fn test_proposal() -> drex_credit::issuance::Proposal {
    use miden_protocol::{
        account::AccountId,
        asset::AssetAmount,
        testing::account_id::{
            ACCOUNT_ID_PUBLIC_FUNGIBLE_FAUCET, ACCOUNT_ID_PUBLIC_NON_FUNGIBLE_FAUCET,
            ACCOUNT_ID_SENDER,
        },
    };
    Proposal {
        id: Word::from([10u32, 0, 0, 0]),
        borrower: AccountId::try_from(ACCOUNT_ID_SENDER).unwrap(),
        faucet: AccountId::try_from(ACCOUNT_ID_PUBLIC_NON_FUNGIBLE_FAUCET).unwrap(),
        cash: AccountId::try_from(ACCOUNT_ID_PUBLIC_FUNGIBLE_FAUCET).unwrap(),
        principal: AssetAmount::from(1000u32),
        interest_percent: 5,
        salt: Word::empty(),
        private_seed: Word::from([20u32, 0, 0, 0]),
    }
}
