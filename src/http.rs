use std::error::Error;
use std::fmt;
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use axum::body::Bytes;
use axum::http::Uri;
use boring::ssl::{SslConnector, SslConnectorBuilder, SslMethod};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::client::legacy::connect::{Connected, Connection};
use hyper_util::rt::{TokioExecutor, TokioIo};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio_socks::tcp::Socks5Stream;
use tower_service::Service;

use crate::proxy_pool::split_host_port;

pub type BoxError = Box<dyn Error + Send + Sync>;

pub struct SocksStream(Socks5Stream<TcpStream>);

impl fmt::Debug for SocksStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SocksStream")
    }
}

impl AsyncRead for SocksStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.0).poll_read(cx, buf)
    }
}

impl AsyncWrite for SocksStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

impl Connection for SocksStream {
    fn connected(&self) -> Connected {
        Connected::new()
    }
}

#[derive(Debug)]
pub enum InnerTcp {
    Direct(TcpStream),
    Socks(SocksStream),
}

impl AsyncRead for InnerTcp {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            InnerTcp::Direct(io) => Pin::new(io).poll_read(cx, buf),
            InnerTcp::Socks(io) => Pin::new(io).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for InnerTcp {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        match self.get_mut() {
            InnerTcp::Direct(io) => Pin::new(io).poll_write(cx, buf),
            InnerTcp::Socks(io) => Pin::new(io).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            InnerTcp::Direct(io) => Pin::new(io).poll_flush(cx),
            InnerTcp::Socks(io) => Pin::new(io).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            InnerTcp::Direct(io) => Pin::new(io).poll_shutdown(cx),
            InnerTcp::Socks(io) => Pin::new(io).poll_shutdown(cx),
        }
    }
}

impl Connection for InnerTcp {
    fn connected(&self) -> Connected {
        Connected::new()
    }
}

/// Connects through a SOCKS5 proxy (Cloudflare WARP's local proxy mode or a
/// custom outbound proxy), resolving DNS remotely.
#[derive(Clone)]
pub struct SocksConnector {
    proxy: String,
    prefer_ipv6: bool,
    connect_timeout: Duration,
}

impl Service<Uri> for SocksConnector {
    type Response = SocksStream;
    type Error = BoxError;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, uri: Uri) -> Self::Future {
        let proxy = self.proxy.clone();
        let prefer_ipv6 = self.prefer_ipv6;
        let connect_timeout = self.connect_timeout;
        Box::pin(async move {
            let host = uri.host().ok_or("URI missing host")?.to_string();
            let port = uri
                .port_u16()
                .unwrap_or(if uri.scheme_str() == Some("https") {
                    443
                } else {
                    80
                });
            let (proxy_host, proxy_port) =
                split_host_port(&proxy).ok_or("invalid SOCKS proxy URL")?;
            let proxy_addr = (proxy_host.as_str(), proxy_port);
            let deadline = tokio::time::Instant::now() + connect_timeout;

            // WARP gives each rotation a fresh IPv6 /64 while its IPv4 exits
            // are shared CGNAT addresses whose free quota is often already
            // burned. Resolve the target ourselves and ask the SOCKS proxy
            // for the IPv6 literal, keeping SNI = hostname for TLS.
            if prefer_ipv6 {
                let resolved: Vec<SocketAddr> = tokio::time::timeout_at(
                    deadline,
                    tokio::net::lookup_host((host.as_str(), port)),
                )
                .await
                .ok()
                .and_then(|it| it.ok())
                .map(|it| it.collect())
                .unwrap_or_default();
                if let Some(v6) = resolved.iter().copied().find(SocketAddr::is_ipv6) {
                    let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                    if !remaining.is_zero()
                        && let Ok(Ok(stream)) =
                            tokio::time::timeout_at(deadline, Socks5Stream::connect(proxy_addr, v6))
                                .await
                    {
                        return Ok(SocksStream(stream));
                    }
                }
            }

            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return Err(Box::new(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "SOCKS connect timed out",
                )) as BoxError);
            }
            let stream = tokio::time::timeout_at(
                deadline,
                Socks5Stream::connect(proxy_addr, (host.as_str(), port)),
            )
            .await
            .map_err(|_| {
                Box::new(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "SOCKS connect timed out",
                )) as BoxError
            })?
            .map_err(|e| Box::new(e) as BoxError)?;
            Ok(SocksStream(stream))
        })
    }
}

#[derive(Clone)]
pub enum InnerConnector {
    Direct(HttpConnector),
    Socks(SocksConnector),
}

impl Service<Uri> for InnerConnector {
    type Response = TokioIo<InnerTcp>;
    type Error = BoxError;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        match self {
            InnerConnector::Direct(connector) => connector
                .poll_ready(cx)
                .map_err(|e| Box::new(e) as BoxError),
            InnerConnector::Socks(connector) => connector.poll_ready(cx),
        }
    }

    fn call(&mut self, uri: Uri) -> Self::Future {
        match self {
            InnerConnector::Direct(connector) => {
                let fut = connector.call(uri);
                Box::pin(async move {
                    fut.await
                        .map(|io| TokioIo::new(InnerTcp::Direct(io.into_inner())))
                        .map_err(|e| Box::new(e) as BoxError)
                })
            }
            InnerConnector::Socks(connector) => {
                let fut = connector.call(uri);
                Box::pin(async move {
                    fut.await
                        .map(|stream| TokioIo::new(InnerTcp::Socks(stream)))
                })
            }
        }
    }
}

/// BoringSSL TLS context matching the OpenCode CLI's Bun/BoringSSL stack
/// (the gateway rejects OpenSSL/Node-style transport fingerprints with a
/// synthetic 429 FreeUsageLimitError even when IP quota is available).
pub fn ssl_builder() -> SslConnectorBuilder {
    let mut builder = SslConnector::builder(SslMethod::tls()).expect("boringssl init");
    if let Err(err) = builder.set_alpn_protos(b"\x08http/1.1") {
        log::warn!("Unable to set ALPN: {err}");
    }
    if let Err(err) = builder.set_curves_list("X25519MLKEM768:X25519:P-256:P-384") {
        log::warn!("Unable to set TLS curves list: {err}");
    }
    builder
}

pub type UpstreamClient =
    Client<hyper_boring::HttpsConnector<InnerConnector>, http_body_util::Full<Bytes>>;

/// One-shot upstream client: HTTP/1.1, BoringSSL TLS stack (Bun-compatible),
/// optional per-request proxy (Cloudflare WARP SOCKS5 or custom proxy).
pub fn upstream_client(
    proxy: Option<&str>,
    prefer_ipv6: bool,
    connect_timeout: Duration,
) -> UpstreamClient {
    let inner = match proxy {
        Some(url) => InnerConnector::Socks(SocksConnector {
            proxy: url.to_string(),
            prefer_ipv6,
            connect_timeout,
        }),
        None => {
            let mut http = HttpConnector::new();
            http.enforce_http(false);
            http.set_connect_timeout(Some(connect_timeout));
            InnerConnector::Direct(http)
        }
    };
    let https = hyper_boring::HttpsConnector::with_connector(inner, ssl_builder())
        .expect("failed to build BoringSSL connector");
    let mut builder = Client::builder(TokioExecutor::new());
    builder.pool_max_idle_per_host(0);
    builder.http1_max_headers(128);
    builder.build(https)
}

pub fn response_data_stream(
    response: hyper::Response<hyper::body::Incoming>,
) -> impl futures_util::Stream<Item = Result<Bytes, std::io::Error>> + Send + 'static {
    use futures_util::StreamExt;
    use http_body_util::BodyExt;
    response
        .into_body()
        .into_data_stream()
        .map(|item| item.map_err(|e| std::io::Error::other(e.to_string())))
}

pub async fn collect_body(response: hyper::Response<hyper::body::Incoming>) -> Bytes {
    use http_body_util::BodyExt;
    response
        .into_body()
        .collect()
        .await
        .map(|collected| collected.to_bytes())
        .unwrap_or_default()
}

/// Plain client for probe calls (public IP lookups, discovery, location).
pub fn probe_client(proxy: Option<&str>, timeout: Duration) -> reqwest::Client {
    let mut builder = reqwest::Client::builder()
        .connect_timeout(timeout)
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::none());
    builder = match proxy {
        Some(url) => match reqwest::Proxy::all(url) {
            Ok(p) => builder.proxy(p),
            Err(err) => {
                log::warn!("Invalid probe proxy URL '{url}': {err}; going direct");
                builder.no_proxy()
            }
        },
        None => builder.no_proxy(),
    };
    builder.build().expect("failed to build probe HTTP client")
}
