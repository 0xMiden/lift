use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, ValueEnum};
use drex_ccb_runner::credit::{self, Scenario};

#[derive(Parser)]
#[command(
    about = "Run the protocol's credit issuance test flow against a Miden network",
    long_about = "Run borrower-authorized issuance, escrow reclaim and asset tracking against a \
                  running Miden network, with real accounts, proofs and the network transaction \
                  builder. Prints the transaction and block of every step and exits non-zero on \
                  the first mismatch."
)]
struct Options {
    /// Miden RPC URL.
    #[arg(long, default_value = "http://127.0.0.1:57394")]
    rpc: String,
    /// The USDCx distributor's account file, which funds every wallet with the fee asset.
    #[arg(long)]
    funding_account: PathBuf,
    /// Directory for this run's wallets, account files and transaction journal. Each scenario
    /// needs a fresh subdirectory.
    #[arg(long)]
    state: PathBuf,
    /// The scenario to run.
    #[arg(value_enum, default_value_t = Run::All)]
    scenario: Run,
}

#[derive(Clone, Copy, ValueEnum)]
enum Run {
    /// credit_issuance_and_repayment
    Bond,
    /// Cancellation and return of the escrowed principal.
    EscrowReclaim,
    /// stablecoin_confiscation_and_remint
    Confiscation,
    /// issuer_tracks_private_stablecoin_transfers
    Tracking,
    /// issuer_tracks_private_bond_transfers
    BondTracking,
    /// A bond pledged to a lending pool and sold after the fund defaults.
    Collateral,
    /// A bond pledged to a lending pool that is a network account whose rules are its code.
    Pool,
    /// All credit scenarios.
    All,
}

#[tokio::main]
async fn main() -> Result<()> {
    let options = Options::parse();
    let scenarios: &[Scenario] = match options.scenario {
        Run::Bond => &[Scenario::Bond],
        Run::EscrowReclaim => &[Scenario::EscrowReclaim],
        Run::Confiscation => &[Scenario::Confiscation],
        Run::Tracking => &[Scenario::Tracking],
        Run::BondTracking => &[Scenario::BondTracking],
        Run::Collateral => &[Scenario::Collateral],
        Run::Pool => &[Scenario::Pool],
        Run::All => &Scenario::ALL,
    };
    credit::run(
        &options.rpc,
        &options.state,
        &options.funding_account,
        scenarios,
    )
    .await
}
