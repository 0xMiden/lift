//! The credit issuance and repayment flow of the protocol's `credit_issuance` test (protocol
//! PR 4277), as the parties of a real network build it.
//!
//! A credit originator and a borrower agree on the terms of a loan off-chain, and a creditor
//! finances it without learning who the borrower is. The bond is an NFT issued by a network
//! faucet the originator controls. A stablecoin whose issuer can block accounts, confiscate
//! balances and read every private note pays the principal and the repayment.
//!
//! [`terms`] derives every note of the flow from the agreed terms, and what a creditor learns
//! of them. [`payment`] is the note the creditor pays the principal into: a payment to a
//! RECIPIENT whose target the creditor cannot name. [`faucets`] builds the two
//! faucets, including the stablecoin's composed send policy. [`issuer`] is what the stablecoin
//! issuer does: its administrative notes and what it reads from the chain with its key.
//! [`sale`] is the sale of a bond to another investor, which the protocol's test does not have.
//! [`pool`] is a lending pool that takes a bond as collateral: a network account whose rules are
//! its code, which is no part of the protocol's test either.
//! [`tracker`] is how an authority follows its token account by account: the issuer the
//! stablecoin, and the originator its bonds (protocol PR 4284).

pub mod bond;
pub mod faucets;
pub mod issuance;
pub mod issuer;
pub mod payment;
pub mod pool;
pub mod sale;
pub mod terms;
pub mod tracker;
