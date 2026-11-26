//! Relay an isolated test chain's RPC. Apply one configured fault to the next submission.
use std::{convert::Infallible, fs, future::pending, io::ErrorKind, path::PathBuf, sync::Mutex};

use anyhow::{Context, Result, ensure};
use http_body_util::{BodyExt, Empty, combinators::UnsyncBoxBody};
use hyper::{
    Request, Response, Uri,
    body::{Bytes, Incoming},
    server::conn::http2,
    service::service_fn,
};
use hyper_util::{
    client::legacy::{Client, connect::HttpConnector},
    rt::{TokioExecutor, TokioIo},
};
use tokio::net::TcpListener;

type Body = UnsyncBoxBody<Bytes, hyper::Error>;

struct Proxy {
    upstream: Client<HttpConnector, Incoming>,
    endpoint: String,
    control: PathBuf,
    fault: Mutex<()>,
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let address = args.next().context("listen address")?;
    let endpoint = args.next().context("upstream HTTP endpoint")?;
    let control = PathBuf::from(args.next().context("control directory")?);
    let listener = TcpListener::bind(address).await?;
    let proxy = std::sync::Arc::new(Proxy {
        upstream: Client::builder(TokioExecutor::new())
            .http2_only(true)
            .build_http(),
        endpoint,
        control,
        fault: Mutex::new(()),
    });
    println!("{}", listener.local_addr()?.port());
    loop {
        let (stream, _) = listener.accept().await?;
        let proxy = proxy.clone();
        tokio::spawn(async move {
            let service = service_fn(move |request| {
                let proxy = proxy.clone();
                async move { proxy.forward(request).await }
            });
            let _ = http2::Builder::new(TokioExecutor::new())
                .serve_connection(TokioIo::new(stream), service)
                .await;
        });
    }
}

impl Proxy {
    fn next_fault(&self) -> Result<String> {
        let _lock = self.fault.lock().expect("fault lock");
        let path = self.control.join("next");
        match fs::read_to_string(&path) {
            Ok(mode) => {
                fs::remove_file(path)?;
                Ok(mode)
            }
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(String::new()),
            Err(error) => Err(error.into()),
        }
    }

    async fn forward(&self, mut request: Request<Incoming>) -> Result<Response<Body>> {
        let path = request.uri().path_and_query().context("RPC request path")?;
        let fault = if path.path().ends_with("/SubmitProvenTx") {
            self.next_fault()?
        } else {
            String::new()
        };
        if fault == "reject" {
            fs::write(
                self.control.join("observed"),
                "rejected before reaching the node",
            )?;
            return Ok(Response::builder()
                .header("content-type", "application/grpc")
                .header("grpc-status", "3")
                .header("grpc-message", "test submission rejected")
                .body(
                    Empty::new()
                        .map_err(|never: Infallible| match never {})
                        .boxed_unsync(),
                )?);
        }
        *request.uri_mut() =
            format!("{}{path}", self.endpoint.trim_end_matches('/')).parse::<Uri>()?;
        let response = self.upstream.request(request).await?;
        if fault == "hold" {
            let (parts, body) = response.into_parts();
            let body = body.collect().await?;
            let status = parts.headers.get("grpc-status").or_else(|| {
                body.trailers()
                    .and_then(|headers| headers.get("grpc-status"))
            });
            ensure!(
                parts.status.is_success() && status.is_some_and(|status| status == "0"),
                "the node did not admit the submission"
            );
            fs::write(self.control.join("observed"), "admitted, response held")?;
            return pending().await;
        }
        Ok(response.map(BodyExt::boxed_unsync))
    }
}
