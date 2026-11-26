//! One role of the credit demo as a backend of its own, holding only that role's keys.
//!
//! `bootstrap` prepares a role in its volume, `provision` funds the enrolled wallets and hands
//! out the directory of contacts, `serve` runs a role's API, and `observe` serves what anyone
//! reads from the chain. `check-forgery` shows that a peer rejects a message this role may not
//! send.
use std::{net::SocketAddr, path::PathBuf};

use anyhow::Result;
use clap::{Parser, Subcommand};
use drex_ccb_runner::credit::web::{self, Starting};

#[derive(Parser)]
#[command(about = "Run one role of the credit issuance demo")]
struct Options {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Create the role's wallet and message keys, claim its funding, deploy the faucet it
    /// controls and store the directory of its peers.
    Bootstrap {
        /// originator, creditor, investor, borrower, authority, holder or recovery.
        role: String,
        #[arg(long)]
        rpc: String,
        /// The role's private directory.
        #[arg(long)]
        state: PathBuf,
        /// The directory this role shares with the provisioner and with nobody else.
        #[arg(long)]
        enrollment: PathBuf,
        /// Where the other roles reach this role's backend.
        #[arg(long)]
        url: String,
        /// Stablecoins the issuer mints to the first fund at the start.
        #[arg(long, default_value_t = 1000)]
        creditor_balance: u64,
        /// Stablecoins the issuer mints to the second fund at the start.
        #[arg(long, default_value_t = 1000)]
        investor_balance: u64,
        /// Stablecoins the issuer mints to the borrower at the start.
        #[arg(long, default_value_t = 50)]
        borrower_balance: u64,
        /// Stablecoins the issuer mints to the public holder at the start.
        #[arg(long, default_value_t = 500)]
        holder_balance: u64,
    },
    /// Fund the enrolled wallets from the distributor and write the directory of contacts.
    Provision {
        #[arg(long)]
        rpc: String,
        #[arg(long)]
        state: PathBuf,
        /// The parent of every role's enrolment directory.
        #[arg(long)]
        enrollments: PathBuf,
        /// The USDCx distributor's account file.
        #[arg(long)]
        funding_account: PathBuf,
    },
    /// Serve an enrolled role's API.
    Serve {
        role: String,
        #[arg(long)]
        rpc: String,
        #[arg(long)]
        state: PathBuf,
        #[arg(long, default_value = "0.0.0.0:57331")]
        listen: SocketAddr,
    },
    /// Serve what anyone reads from the chain, without any key. Reads the RPC address from
    /// LIFT_RPC_URL.
    Observe {
        /// The chain and the public stablecoin faucet, from the provisioner.
        #[arg(long)]
        public: PathBuf,
        /// Directory for the API token of the observer's own desk.
        #[arg(long)]
        state: PathBuf,
        #[arg(long, default_value = "0.0.0.0:57331")]
        listen: SocketAddr,
    },
    /// Call this role's own API with its own token, from inside its container.
    Call {
        #[arg(long)]
        state: PathBuf,
        /// GET or POST.
        method: String,
        /// For example /state or /actions/claim.
        path: String,
    },
    /// Send a peer two messages this role may not send, and require that it rejects both.
    CheckForgery {
        role: String,
        #[arg(long)]
        state: PathBuf,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    match Options::parse().command {
        Command::Bootstrap {
            role,
            rpc,
            state,
            enrollment,
            url,
            creditor_balance,
            investor_balance,
            borrower_balance,
            holder_balance,
        } => {
            let starting = Starting {
                creditor: creditor_balance,
                investor: investor_balance,
                borrower: borrower_balance,
                holder: holder_balance,
            };
            web::bootstrap(&role, &rpc, &state, &enrollment, &url, starting).await
        }
        Command::Provision {
            rpc,
            state,
            enrollments,
            funding_account,
        } => web::provision(&rpc, &state, &enrollments, &funding_account).await,
        Command::Serve {
            role,
            rpc,
            state,
            listen,
        } => web::serve(&role, &rpc, &state, listen).await,
        Command::Observe {
            public,
            state,
            listen,
        } => web::observe(&public, &state, listen).await,
        Command::Call {
            state,
            method,
            path,
        } => web::call(&state, &method, &path).await,
        Command::CheckForgery { role, state } => web::check_forgery(&role, &state).await,
    }
}
