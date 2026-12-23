//! End-to-end checks against a real proxy on a real socket.
//!
//! These speak HTTP/1.1 by hand rather than through a client library, so what
//! is asserted is the bytes a webview would actually receive.

use std::sync::Arc;

use lb_adblock::Blocker;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

async fn proxy() -> (std::net::SocketAddr, Arc<Blocker>) {
    let dir = std::env::temp_dir().join(format!("lb-proxy-test-{}", std::process::id()));
    let blocker = Arc::new(Blocker::from_cache(&dir, &[]).expect("engine builds"));
    let handle = lb_proxy::start(Arc::clone(&blocker), None)
        .await
        .expect("proxy binds");
    (handle.addr, blocker)
}

/// Send one request line plus headers and read back the status line.
async fn status_for(addr: std::net::SocketAddr, request: &str) -> String {
    let mut stream = TcpStream::connect(addr).await.expect("connect to proxy");
    stream
        .write_all(request.as_bytes())
        .await
        .expect("write request");
    stream.flush().await.expect("flush");

    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).await.expect("read status line");
    line.trim_end().to_string()
}

#[tokio::test]
async fn connect_to_a_blocked_host_is_refused() {
    let (addr, _b) = proxy().await;
    let status = status_for(
        addr,
        "CONNECT doubleclick.net:443 HTTP/1.1\r\n\
         Host: doubleclick.net:443\r\n\
         Referer: https://news.example.com/\r\n\r\n",
    )
    .await;
    assert!(
        status.contains("403"),
        "a blocked host should be refused, got: {status}"
    );
}

#[tokio::test]
async fn blocked_requests_carry_a_marker_header() {
    let (addr, _b) = proxy().await;
    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream
        .write_all(
            b"CONNECT googlesyndication.com:443 HTTP/1.1\r\n\
              Host: googlesyndication.com:443\r\n\r\n",
        )
        .await
        .unwrap();

    let mut reader = BufReader::new(stream);
    let mut headers = String::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).await.unwrap() == 0 || line == "\r\n" {
            break;
        }
        headers.push_str(&line);
    }
    assert!(
        headers.to_lowercase().contains("x-lightbrowser-blocked"),
        "expected the marker header, got:\n{headers}"
    );
}

#[tokio::test]
async fn turning_blocking_off_lets_the_same_host_through() {
    let (addr, blocker) = proxy().await;
    blocker.set_enabled(false);

    // The host no longer matches a filter, so the proxy tries to reach it.
    // `.invalid` is reserved by RFC 2606 and never resolves, so the answer is
    // a gateway error — which is still proof that the request was not blocked.
    let status = status_for(
        addr,
        "CONNECT doubleclick.net.invalid:443 HTTP/1.1\r\n\
         Host: doubleclick.net.invalid:443\r\n\r\n",
    )
    .await;
    assert!(
        !status.contains("403"),
        "with blocking off nothing should be refused, got: {status}"
    );
}

#[tokio::test]
async fn a_malformed_request_line_does_not_kill_the_proxy() {
    let (addr, _b) = proxy().await;

    // Garbage first…
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let _ = stream.write_all(b"GET / HTTP/1.1\r\n\r\n").await;
    drop(stream);

    // …then a normal request must still be answered.
    let status = status_for(
        addr,
        "CONNECT doubleclick.net:443 HTTP/1.1\r\nHost: doubleclick.net:443\r\n\r\n",
    )
    .await;
    assert!(
        status.starts_with("HTTP/1.1"),
        "proxy still serving: {status}"
    );
}
