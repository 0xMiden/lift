//! Drive the independently running participants through their HTTP APIs.

use anyhow::Result;
use clap::{Parser, Subcommand};
use drex_ccb_runner::e2e;

#[derive(Parser)]
#[command(about = "Exercise the LIFT participant APIs")]
struct Options {
    /// Public Miden RPC used to confirm receipts.
    #[arg(long, global = true, default_value = "http://127.0.0.1:57394")]
    rpc: String,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run a registered loan using the scenario on stdin.
    E2e {
        /// Check that the borrower rejects mismatched terms.
        #[arg(long)]
        expect_rejection: bool,
        /// Complete settlement and claims for a loan the borrower already accepted.
        #[arg(long, conflicts_with = "expect_rejection")]
        resume: bool,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    let options = Options::parse();
    match options.command {
        Command::E2e {
            expect_rejection,
            resume,
        } => e2e::run(&options.rpc, expect_rejection, resume).await,
    }
}
