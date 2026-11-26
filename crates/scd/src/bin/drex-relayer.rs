use std::{net::SocketAddr, sync::Arc};

use anyhow::Result;
use axum::{
    Router,
    body::Bytes,
    extract::{DefaultBodyLimit, State},
    http::StatusCode,
    routing::post,
};
use clap::Parser;
use drex_scd::submission::{MAX_SUBMISSION_SIZE, relay_submission};
use tokio::net::TcpListener;

#[derive(Parser)]
#[command(about = "Relay validator-encrypted settlements to Miden")]
struct Options {
    #[arg(long, default_value = "0.0.0.0:57332")]
    listen: SocketAddr,
    #[arg(long)]
    rpc: String,
}

#[tokio::main]
async fn main() -> Result<()> {
    let options = Options::parse();
    let app = Router::new()
        .route("/submissions", post(submit))
        .layer(DefaultBodyLimit::max(MAX_SUBMISSION_SIZE))
        .with_state(Arc::new(options.rpc));
    axum::serve(TcpListener::bind(options.listen).await?, app).await?;
    Ok(())
}

async fn submit(State(rpc): State<Arc<String>>, body: Bytes) -> (StatusCode, String) {
    match relay_submission(rpc.as_ref().clone(), &body).await {
        Ok(tip) => (StatusCode::ACCEPTED, format!("node tip {tip}")),
        Err(error) => (StatusCode::BAD_GATEWAY, error.to_string()),
    }
}
