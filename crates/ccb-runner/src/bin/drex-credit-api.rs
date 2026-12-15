//! The credit issuance flow as an HTTP service that a web page drives one step at a time.
//!
//! This is a demo: the one process plays every party and holds all of their keys, exactly as
//! `drex-credit-e2e` does. It has no authentication, so it must be reachable only by its own
//! frontend.
use std::{net::SocketAddr, path::PathBuf};

use anyhow::Result;
use clap::Parser;
use drex_ccb_runner::credit::web::{Config, Service, Starting};
use tokio::net::TcpSocket;

#[derive(Parser)]
#[command(
    about = "Serve the protocol's credit issuance flow on a Miden network, one step at a time"
)]
struct Options {
    /// Miden RPC URL.
    #[arg(long, default_value = "http://127.0.0.1:57394")]
    rpc: String,
    /// The USDCx distributor's account file, which funds every wallet with the fee asset.
    #[arg(long)]
    funding_account: PathBuf,
    /// Private directory for the current scenario's wallets, account files and transaction
    /// journal. Scenarios of earlier runs in it are removed.
    #[arg(long)]
    state: PathBuf,
    #[arg(long, default_value = "0.0.0.0:57331")]
    listen: SocketAddr,
    /// Stablecoins the issuer mints to the first fund when a scenario starts.
    #[arg(long, default_value_t = 1000)]
    creditor_balance: u64,
    /// Stablecoins the issuer mints to the second fund when a scenario starts.
    #[arg(long, default_value_t = 1000)]
    investor_balance: u64,
    /// Stablecoins the issuer mints to the borrower when a scenario starts.
    #[arg(long, default_value_t = 50)]
    borrower_balance: u64,
    /// Stablecoins the issuer mints to the public holder when a scenario starts.
    #[arg(long, default_value_t = 500)]
    holder_balance: u64,
}

#[tokio::main]
async fn main() -> Result<()> {
    let options = Options::parse();
    // Reserve the port before provisioning. A TCP health check can connect once restore succeeds.
    let socket = if options.listen.is_ipv4() {
        TcpSocket::new_v4()?
    } else {
        TcpSocket::new_v6()?
    };
    #[cfg(unix)]
    socket.set_reuseaddr(true)?;
    socket.bind(options.listen)?;
    let service = Service::start(Config {
        rpc: options.rpc,
        state: options.state,
        funding_account: options.funding_account,
        starting: Starting {
            creditor: options.creditor_balance,
            investor: options.investor_balance,
            borrower: options.borrower_balance,
            holder: options.holder_balance,
            // the single-process demo has no lending pool
            pool: 0,
        },
    })
    .await?;
    let listener = socket.listen(1024)?;
    axum::serve(listener, service.router()).await?;
    Ok(())
}
