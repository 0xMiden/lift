use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::{Args, Parser, Subcommand};
use drex_ccb_runner::{files::lock_directory, provision};

#[derive(Parser)]
#[command(
    about = "Provision participants on the local demo chain",
    subcommand_negates_reqs = true,
    args_conflicts_with_subcommands = true
)]
struct Options {
    #[command(flatten)]
    provision: Option<Provision>,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Args)]
struct Provision {
    #[arg(long)]
    rpc: String,
    #[arg(long)]
    state: PathBuf,
    #[arg(long)]
    enrollments: PathBuf,
    #[arg(long)]
    funding_account: PathBuf,
    /// Where to deliver the BRL issuer's decryption key for its tracking service.
    #[arg(long)]
    issuer_key: Option<PathBuf>,
}

#[derive(Subcommand)]
enum Command {
    /// Print the genesis, CCB issuer and BRL issuer IDs.
    IssuerAccounts {
        #[arg(long)]
        enrollments: PathBuf,
    },
    /// Write a synthetic E2E scenario to stdout.
    DemoAgreements {
        #[arg(long)]
        rpc: String,
        #[arg(long)]
        enrollments: PathBuf,
        #[arg(long)]
        borrower_base_units: u64,
        #[arg(long, default_value_t = 120)]
        accept_in: u32,
        #[arg(long, default_value_t = 240)]
        refund_in: u32,
        /// Export unregistered agreements for testing participant upgrades.
        #[arg(long)]
        fixture: bool,
        /// Register a walkthrough and keep terms in this directory until all roles acknowledge.
        #[arg(long, conflicts_with = "fixture")]
        register: Option<PathBuf>,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    let options = Options::parse();
    if let Some(command) = options.command {
        return match command {
            Command::IssuerAccounts { enrollments } => {
                let (genesis, ccb, brl) = provision::issuer_accounts(&enrollments).await?;
                println!("{genesis} {} {}", ccb.to_hex(), brl.to_hex());
                Ok(())
            }
            Command::DemoAgreements {
                rpc,
                enrollments,
                borrower_base_units,
                accept_in,
                refund_in,
                fixture,
                register,
            } => {
                let _lock = register.as_deref().map(lock_directory).transpose()?;
                let pending = register.map(|dir| dir.join("pending.bin"));
                let loan = provision::demo_fixture(
                    &rpc,
                    &enrollments,
                    borrower_base_units,
                    accept_in,
                    refund_in,
                    pending.as_deref(),
                )
                .await?;
                if fixture {
                    serde_json::to_writer(std::io::stdout().lock(), &loan)?;
                } else {
                    let scenario = loan.register().await?;
                    if let Some(path) = pending {
                        std::fs::remove_file(path)?;
                        println!("Registered CCB {}", scenario.loan);
                    } else {
                        serde_json::to_writer(std::io::stdout().lock(), &scenario)?;
                    }
                }
                Ok(())
            }
        };
    }
    let options = options.provision.context("missing provisioning options")?;
    provision::run(
        &options.rpc,
        &options.state,
        &options.enrollments,
        &options.funding_account,
        options.issuer_key.as_deref(),
    )
    .await
}
