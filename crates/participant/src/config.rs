use std::{env, net::SocketAddr};

use anyhow::{Context, Result, ensure};
use axum::http::Uri;
use drex_atomic_ccb::messages::Role;
use miden_client::rpc::Endpoint;

const DEFAULT_HTTP_PORT: u16 = 57331;

pub fn demo_api() -> bool {
    env::var("LIFT_DEMO_API").as_deref() == Ok("1")
}

pub fn role_api_url(role: Role) -> Result<String> {
    let setting = match role {
        Role::Fidc => "LIFT_FIDC_URL",
        Role::Scd => "LIFT_SCD_URL",
        Role::Borrower => "LIFT_BORROWER_URL",
    };
    let url = env::var(setting).with_context(|| format!("reading {setting}"))?;
    peer_url(&url).with_context(|| format!("invalid {setting}"))
}

pub(crate) fn peer_url(url: &str) -> Result<String> {
    let uri = parse_http_endpoint(url)?;
    ensure!(
        uri.query().is_none(),
        "peer address must be a base URL without a query"
    );
    Ok(uri.to_string().trim_end_matches('/').to_owned())
}

pub fn http_endpoint(setting: &str) -> Result<Uri> {
    let url = env::var(setting).with_context(|| format!("reading {setting}"))?;
    parse_http_endpoint(&url).with_context(|| format!("invalid {setting}"))
}

fn parse_http_endpoint(url: &str) -> Result<Uri> {
    let uri: Uri = url.parse()?;
    let valid_authority = uri.authority().is_some_and(|authority| {
        let host = authority.host();
        let address = authority.as_str();
        !host.is_empty()
            && !address.contains('@')
            && address.strip_prefix(host).is_some_and(|suffix| {
                suffix.is_empty() || (suffix.starts_with(':') && authority.port_u16().is_some())
            })
    });
    ensure!(
        uri.scheme_str() == Some("http") && valid_authority && !url.contains('#'),
        "expected an absolute HTTP URL with a valid host and port and no credentials or fragment"
    );
    Ok(uri)
}

pub(crate) fn listen_addr() -> Result<SocketAddr> {
    match env::var("LIFT_LISTEN_ADDR") {
        Ok(address) => address.parse().context("invalid LIFT_LISTEN_ADDR"),
        Err(env::VarError::NotPresent) => Ok(SocketAddr::from(([0, 0, 0, 0], DEFAULT_HTTP_PORT))),
        Err(error) => Err(error).context("reading LIFT_LISTEN_ADDR"),
    }
}

pub fn rpc_endpoint() -> Result<Endpoint> {
    match env::var("LIFT_RPC_URL") {
        Ok(url) => Endpoint::try_from(url.as_str())
            .map_err(anyhow::Error::msg)
            .context("invalid LIFT_RPC_URL"),
        Err(env::VarError::NotPresent) => Ok(Endpoint::localhost()),
        Err(error) => Err(error).context("reading LIFT_RPC_URL"),
    }
}
