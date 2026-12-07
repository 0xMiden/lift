//! Atomic issuance of a CCB on Miden. The SCD controls the issuing network
//! account (the faucet). The investment fund (FIDC) funds the loan without
//! learning the debtor's account ID.
//!
//! ```text
//! FIDC wallet -> private BRL funding note
//!                  |
//!                  +-- Before the refund height, the faucet settles in one transaction
//!                  |     +-> Private BRL payment note for the debtor
//!                  |     +-> Private note holding the new CCB NFT for the FIDC
//!                  |
//!                  +-- From the refund height, the FIDC can reclaim an unspent deposit
//! ```
//!
//! Compile the on-chain programs with [`contracts::CcbContracts`]. Prepare the
//! private notes, off-chain signatures and settlement arguments with [`loan`].

pub mod authority;
pub mod cash;
pub mod contracts;
pub mod loan;
pub mod messages;
pub mod offer;
mod wire;
