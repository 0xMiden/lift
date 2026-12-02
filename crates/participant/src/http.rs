//! HTTP transport for the local demo services.

use std::time::Duration;

use anyhow::{Context, Result};
use axum::{
    body::Bytes,
    http::{Request, StatusCode},
};
use http_body_util::{BodyExt, Full, Limited};
use hyper_util::{
    client::legacy::{Client, connect::HttpConnector},
    rt::TokioExecutor,
};
use tokio::time::timeout;

pub struct HttpClient(Client<HttpConnector, Full<Bytes>>);

impl Default for HttpClient {
    fn default() -> Self {
        Self(Client::builder(TokioExecutor::new()).build_http())
    }
}

impl HttpClient {
    pub async fn send(
        &self,
        request: Request<Bytes>,
        deadline: Duration,
    ) -> Result<(StatusCode, Bytes)> {
        const MAX_RESPONSE: usize = 64 * 1024;
        self.send_limited(request, deadline, MAX_RESPONSE).await
    }

    /// Like [`Self::send`], for a caller that expects an answer of up to `limit` bytes.
    pub async fn send_limited(
        &self,
        request: Request<Bytes>,
        deadline: Duration,
        limit: usize,
    ) -> Result<(StatusCode, Bytes)> {
        timeout(deadline, async {
            let response = self.0.request(request.map(Full::new)).await?;
            let status = response.status();
            let body = Limited::new(response.into_body(), limit)
                .collect()
                .await
                .map_err(anyhow::Error::from_boxed)?
                .to_bytes();
            Ok((status, body))
        })
        .await
        .context("waiting for the HTTP response")?
    }
}
