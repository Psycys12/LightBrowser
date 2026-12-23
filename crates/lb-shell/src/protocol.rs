//! The `lightbrowser://` scheme: the chrome UI and the internal pages.
//!
//! Assets are compiled into the binary, so a LightBrowser build is one file
//! with no runtime asset directory to find, ship or keep in sync.

use std::borrow::Cow;

use wry::http::{Request, Response, header::CONTENT_TYPE};

/// Resolve `lightbrowser://<host>/<path>` to a response.
pub fn serve(request: &Request<Vec<u8>>) -> Response<Cow<'static, [u8]>> {
    let uri = request.uri();
    // Windows gives `http://lightbrowser.<host>/<path>`, the others
    // `lightbrowser://<host>/<path>`. Normalise to "host/path".
    let host = uri.host().unwrap_or_default();
    let host = host
        .strip_prefix("lightbrowser.")
        .unwrap_or(host)
        .trim_end_matches(".localhost");
    let path = uri.path().trim_start_matches('/');

    let key = if path.is_empty() {
        format!("{host}/index.html")
    } else {
        format!("{host}/{path}")
    };

    match asset(&key) {
        Some((body, mime)) => Response::builder()
            .status(200)
            .header(CONTENT_TYPE, mime)
            // The UI is local and fixed; a strict policy here costs nothing
            // and removes a whole class of injection bugs in our own pages.
            .header(
                "Content-Security-Policy",
                "default-src 'self' lightbrowser:; \
                 script-src 'self' lightbrowser: 'unsafe-inline'; \
                 style-src 'self' lightbrowser: 'unsafe-inline'; \
                 img-src 'self' lightbrowser: data: https:; \
                 connect-src 'none'; \
                 object-src 'none'; \
                 frame-src 'none'",
            )
            .header("X-Content-Type-Options", "nosniff")
            .body(Cow::Owned(body))
            .unwrap_or_else(|_| not_found()),
        None => not_found(),
    }
}

/// Internal pages, keyed as they appear in a URL.
fn asset(key: &str) -> Option<(Vec<u8>, &'static str)> {
    let html = "text/html; charset=utf-8";
    let css = "text/css; charset=utf-8";
    let js = "text/javascript; charset=utf-8";

    Some(match key {
        // The browser chrome itself.
        "ui/index.html" => (include_bytes!("../ui/index.html").to_vec(), html),
        "ui/chrome.css" => (include_bytes!("../ui/chrome.css").to_vec(), css),
        "ui/chrome.js" => (include_bytes!("../ui/chrome.js").to_vec(), js),

        // Pages shown inside a tab.
        "newtab" | "newtab/index.html" => (include_bytes!("../ui/newtab.html").to_vec(), html),
        "settings" | "settings/index.html" => {
            (include_bytes!("../ui/settings.html").to_vec(), html)
        }
        "history" | "history/index.html" => (include_bytes!("../ui/history.html").to_vec(), html),
        "bookmarks" | "bookmarks/index.html" => {
            (include_bytes!("../ui/bookmarks.html").to_vec(), html)
        }
        "downloads" | "downloads/index.html" => {
            (include_bytes!("../ui/downloads.html").to_vec(), html)
        }
        "page.css" | "ui/page.css" => (include_bytes!("../ui/page.css").to_vec(), css),
        _ => return None,
    })
}

fn not_found() -> Response<Cow<'static, [u8]>> {
    Response::builder()
        .status(404)
        .header(CONTENT_TYPE, "text/plain; charset=utf-8")
        .body(Cow::Borrowed(&b"Not found"[..]))
        .expect("static 404")
}
