use anyhow::Result;
use clap::Parser;
use drex_atomic_ccb::messages::Role;
use drex_ccb_runner::provision::bootstrap;

#[derive(Parser)]
#[command(about = "Register and fund a participant in the local Compose network")]
struct Options {
    role: Role,
}

#[tokio::main]
async fn main() -> Result<()> {
    bootstrap(Options::parse().role).await
}
