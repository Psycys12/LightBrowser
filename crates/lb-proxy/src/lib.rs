//! A loopback HTTP/HTTPS proxy that applies LightBrowser's filter lists
//! *before* a connection is made.
//!
//! Why a proxy: none of the three system webviews (WebKitGTK, WebView2,
//! WKWebView) exposes a portable "cancel this request" hook through `wry`.
//! Pointing the webview at a proxy we own is the one mechanism that works
//! identically on Linux, Windows and macOS, and it blocks requests at the
//! socket — the bytes are never fetched, so blocking also saves bandwidth and
//! battery, not just screen space.
//!
//! What it can see:
//!
//! * **Plain HTTP** — the full URL, so path-level rules apply.
//! * **HTTPS** — only the hostname, from the `CONNECT` line. We deliberately
//!   do *not* man-in-the-middle TLS: forging certificates in a browser is
//!   exactly the posture a browser exists to prevent. Hostname rules cover the
//!   large majority of ad and tracker filters; path-level rules on HTTPS are
//!   handled in the page by cosmetic filtering and the fetch/XHR hooks.

use std::{
    net::{Ipv4Addr, SocketAddr},
    sync::Arc,
};

use anyhow::{Context, Result};
use bytes::Bytes;
use http_body_util::{BodyExt, Empty, combinators::BoxBody};
use hyper::{
    Method, Request, Response, StatusCode, body::Incoming, client::conn::http1 as client_http1,
    server::conn::http1 as server_http1, service::service_fn,
};
use hyper_util::rt::TokioIo;
use lb_adblock::{Blocker, Verdict};
use tokio::net::{TcpListener, TcpStream};

/// One blocked request, forwarded to the UI for the shield counter.
#[derive(Debug, Clone)]
pub struct BlockEvent {
    pub url: String,
    pub filter: Option<String>,
}

pub type BlockSink = tokio::sync::mpsc::UnboundedSender<BlockEvent>;

pub struct ProxyHandle {
    pub addr: SocketAddr,
}

/// Bind the proxy on loopback and serve it on `runtime`. Returns as soon as
/// the listener is bound, so callers know the port to configure the webview
/// with before the first page loads.
pub async fn start(blocker: Arc<Blocker>, sink: Option<BlockSink>) -> Result<ProxyHandle> {
    // Port 0: let the OS pick. Never a fixed port — two LightBrowser windows,
    // or any other program, must not collide.
    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .context("binding filtering proxy on loopback")?;
    let addr = listener.local_addr()?;
    tracing::info!(%addr, "filtering proxy listening");

    tokio::spawn(async move {
        loop {
            let (stream, peer) = match listener.accept().await {
                Ok(v) => v,
                Err(e) => {
                    tracing::warn!(error = %e, "accept failed");
                    continue;
                }
            };
            // Only our own webview may use this proxy.
            if !peer.ip().is_loopback() {
                continue;
            }
            let blocker = Arc::clone(&blocker);
            let sink = sink.clone();
            tokio::spawn(async move {
                let service =
                    service_fn(move |req| handle(req, Arc::clone(&blocker), sink.clone()));
                if let Err(e) = server_http1::Builder::new()
                    .preserve_header_case(true)
                    .title_case_headers(true)
                    .serve_connection(TokioIo::new(stream), service)
                    .with_upgrades()
                    .await
                {
                    tracing::debug!(error = %e, "proxy connection ended");
                }
            });
        }
    });

    Ok(ProxyHandle { addr })
}

type Resp = Response<BoxBody<Bytes, hyper::Error>>;

async fn handle(
    req: Request<Incoming>,
    blocker: Arc<Blocker>,
    sink: Option<BlockSink>,
) -> Result<Resp, hyper::Error> {
    if req.method() == Method::CONNECT {
        connect(req, blocker, sink).await
    } else {
        forward(req, blocker, sink).await
    }
}

/// HTTPS: authority-form CONNECT. We see the host, never the path.
async fn connect(
    req: Request<Incoming>,
    blocker: Arc<Blocker>,
    sink: Option<BlockSink>,
) -> Result<Resp, hyper::Error> {
    let Some(authority) = req.uri().authority().map(|a| a.to_string()) else {
        return Ok(bad_request("CONNECT requires authority form"));
    };
    let host = authority
        .split(':')
        .next()
        .unwrap_or(&authority)
        .to_string();
    let referer = header(&req, hyper::header::REFERER);

    if let Verdict::Block { filter } = blocker.check_host(&host, &referer) {
        tracing::debug!(%host, ?filter, "blocked (CONNECT)");
        report(&sink, format!("https://{host}/"), filter);
        // 403 rather than a hung socket: the page's error handling fires at
        // once instead of waiting out a connect timeout.
        return Ok(blocked_response());
    }

    tokio::spawn(async move {
        match hyper::upgrade::on(req).await {
            Ok(upgraded) => {
                if let Err(e) = tunnel(TokioIo::new(upgraded), &authority).await {
                    tracing::debug!(error = %e, %authority, "tunnel ended");
                }
            }
            Err(e) => tracing::warn!(error = %e, "upgrade failed"),
        }
    });

    Ok(Response::new(empty()))
}

/// Pipe bytes both ways between the client and the origin, blind to content.
async fn tunnel<T>(mut client: T, authority: &str) -> Result<()>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let mut server = TcpStream::connect(authority)
        .await
        .with_context(|| format!("connecting to {authority}"))?;
    server.set_nodelay(true).ok();
    tokio::io::copy_bidirectional(&mut client, &mut server).await?;
    Ok(())
}

/// Plain HTTP: absolute-form request line, so the full URL is visible and
/// path-level filters apply.
async fn forward(
    req: Request<Incoming>,
    blocker: Arc<Blocker>,
    sink: Option<BlockSink>,
) -> Result<Resp, hyper::Error> {
    let url = req.uri().to_string();
    let referer = header(&req, hyper::header::REFERER);
    let kind = request_type(&req);

    match blocker.check(&url, &referer, kind) {
        Verdict::Block { filter } => {
            tracing::debug!(%url, ?filter, "blocked (HTTP)");
            report(&sink, url, filter);
            return Ok(blocked_response());
        }
        Verdict::Allow => {}
    }

    let Some(authority) = req.uri().authority().map(|a| a.to_string()) else {
        return Ok(bad_request("expected absolute-form request URI"));
    };
    let port = req.uri().port_u16().unwrap_or(80);
    let hostname = req.uri().host().unwrap_or_default().to_string();

    let stream = match TcpStream::connect((hostname.as_str(), port)).await {
        Ok(s) => s,
        Err(e) => {
            tracing::debug!(error = %e, %authority, "upstream connect failed");
            return Ok(bad_gateway());
        }
    };
    stream.set_nodelay(true).ok();

    let (mut sender, conn) = match client_http1::Builder::new()
        .preserve_header_case(true)
        .title_case_headers(true)
        .handshake(TokioIo::new(stream))
        .await
    {
        Ok(v) => v,
        Err(e) => {
            tracing::debug!(error = %e, "upstream handshake failed");
            return Ok(bad_gateway());
        }
    };
    tokio::spawn(async move {
        if let Err(e) = conn.await {
            tracing::debug!(error = %e, "upstream connection ended");
        }
    });

    // Rewrite absolute-form to origin-form, as an origin server expects.
    let mut req = req;
    let path = req
        .uri()
        .path_and_query()
        .map(|p| p.as_str().to_owned())
        .unwrap_or_else(|| "/".into());
    *req.uri_mut() = path.parse().unwrap_or_else(|_| "/".parse().unwrap());

    match sender.send_request(req).await {
        Ok(resp) => Ok(resp.map(|b| b.boxed())),
        Err(e) => {
            tracing::debug!(error = %e, "upstream request failed");
            Ok(bad_gateway())
        }
    }
}

/// Best-effort request type from `Sec-Fetch-Dest`, which every current engine
/// sends. Filter lists lean on `$script`, `$image`, `$third-party`, so getting
/// this right materially improves match quality.
fn request_type(req: &Request<Incoming>) -> &'static str {
    let dest = req
        .headers()
        .get("sec-fetch-dest")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    match dest {
        "script" => "script",
        "style" => "stylesheet",
        "image" => "image",
        "font" => "font",
        "document" => "document",
        "iframe" | "frame" => "sub_frame",
        "empty" => "xmlhttprequest",
        "audio" | "video" | "track" => "media",
        "manifest" => "other",
        _ => {
            // Fall back to Accept sniffing for engines that omit the header.
            let accept = req
                .headers()
                .get(hyper::header::ACCEPT)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            if accept.contains("text/html") {
                "document"
            } else if accept.contains("image/") {
                "image"
            } else if accept.contains("text/css") {
                "stylesheet"
            } else {
                "other"
            }
        }
    }
}

fn header(req: &Request<Incoming>, name: hyper::header::HeaderName) -> String {
    req.headers()
        .get(name)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string()
}

fn report(sink: &Option<BlockSink>, url: String, filter: Option<String>) {
    if let Some(tx) = sink {
        let _ = tx.send(BlockEvent { url, filter });
    }
}

fn empty() -> BoxBody<Bytes, hyper::Error> {
    Empty::<Bytes>::new()
        .map_err(|never| match never {})
        .boxed()
}

fn blocked_response() -> Resp {
    Response::builder()
        .status(StatusCode::FORBIDDEN)
        .header("x-lightbrowser-blocked", "1")
        .header(hyper::header::CACHE_CONTROL, "no-store")
        .body(empty())
        .expect("static response")
}

fn bad_gateway() -> Resp {
    Response::builder()
        .status(StatusCode::BAD_GATEWAY)
        .body(empty())
        .expect("static response")
}

fn bad_request(_why: &str) -> Resp {
    Response::builder()
        .status(StatusCode::BAD_REQUEST)
        .body(empty())
        .expect("static response")
}
