//! One role of the credit demo as a backend of its own, holding only that role's keys.
//!
//! `bootstrap` prepares a role in its volume, `provision` funds the enrolled wallets and hands
//! out the directory of contacts, and `serve` runs a role's API.
//! `check-forgery` shows that a peer rejects a message this role may not send.
//!
//! The lending pool is no role. `provision` creates and deploys it, the issuer's `bootstrap`
//! funds it, and `serve-pool` serves its public state to its read-only desk.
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
        /// Stablecoins the issuer gives the lending pool to lend at the start.
        #[arg(long, env = "CREDIT_POOL_BALANCE", default_value_t = 1000)]
        pool_balance: u64,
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
        /// The most the lending pool lends against one bond, fixed when the pool is created.
        /// By default nine tenths of the demo's default loan of 1000.
        #[arg(long, env = "CREDIT_POOL_MAX_LOAN", default_value_t = 900)]
        pool_max_loan: u32,
    },
    /// Serve the lending pool's public state to its desk. It holds no wallet and no key.
    ServePool {
        #[arg(long)]
        rpc: String,
        /// The backend's own directory, which holds its API token.
        #[arg(long)]
        state: PathBuf,
        /// The file the provisioner wrote for this backend.
        #[arg(long)]
        directory: PathBuf,
        #[arg(long, default_value = "0.0.0.0:57331")]
        listen: SocketAddr,
    },
    /// Create the API token of the pool's desk backend, if it has none.
    PoolToken {
        #[arg(long)]
        state: PathBuf,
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
            pool_balance,
        } => {
            let starting = Starting {
                creditor: creditor_balance,
                investor: investor_balance,
                borrower: borrower_balance,
                holder: holder_balance,
                pool: pool_balance,
            };
            web::bootstrap(&role, &rpc, &state, &enrollment, &url, starting).await
        }
        Command::Provision {
            rpc,
            state,
            enrollments,
            funding_account,
            pool_max_loan,
        } => web::provision(&rpc, &state, &enrollments, &funding_account, pool_max_loan).await,
        Command::ServePool {
            rpc,
            state,
            directory,
            listen,
        } => web::serve_pool(&rpc, &state, &directory, listen).await,
        Command::PoolToken { state } => web::pool_token(&state),
        Command::Serve {
            role,
            rpc,
            state,
            listen,
        } => web::serve(&role, &rpc, &state, listen).await,
        Command::Call {
            state,
            method,
            path,
        } => web::call(&state, &method, &path).await,
        Command::CheckForgery { role, state } => web::check_forgery(&role, &state).await,
    }
}
