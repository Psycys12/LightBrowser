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

    // Try "<host>/<path>" first, then the bare path: shared assets such as
    // page.css are linked relatively from every internal page, so they arrive
    // under whichever host asked for them.
    match asset(&key).or_else(|| asset(path)) {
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

/// wry serves custom protocols as `http://<scheme>.<host>/<path>` on Windows,
/// but as `<scheme>://<host>/<path>` elsewhere. These two functions are the
/// only place that difference exists; everything above speaks the canonical
/// `lightbrowser://` form.
///
/// They use `cfg!` rather than `#[cfg]` so the rewrite is compiled and tested
/// on every platform and branch-eliminated at build time — a Windows-only
/// `#[cfg]` block is code nobody compiles until it is too late.
pub fn to_webview_url(url: &str) -> String {
    if cfg!(target_os = "windows") {
        windows_form(url)
    } else {
        url.to_string()
    }
}

/// The inverse: what the webview reports, turned back into the canonical form,
/// so history, bookmarks and the omnibox only ever see one spelling.
pub fn from_webview_url(url: &str) -> String {
    if cfg!(target_os = "windows") {
        canonical_form(url)
    } else {
        url.to_string()
    }
}

fn windows_form(url: &str) -> String {
    match url.strip_prefix("lightbrowser://") {
        Some(rest) => format!("http://lightbrowser.{rest}"),
        None => url.to_string(),
    }
}

fn canonical_form(url: &str) -> String {
    match url.strip_prefix("http://lightbrowser.") {
        // A bare host arrives as "http://lightbrowser.settings/"; the trailing
        // slash is not part of the canonical name.
        Some(rest) => format!("lightbrowser://{}", rest.trim_end_matches('/')),
        None => url.to_string(),
    }
}

fn not_found() -> Response<Cow<'static, [u8]>> {
    Response::builder()
        .status(404)
        .header(CONTENT_TYPE, "text/plain; charset=utf-8")
        .body(Cow::Borrowed(&b"Not found"[..]))
        .expect("static 404")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn internal_urls_round_trip_through_the_windows_form() {
        for url in [
            "lightbrowser://ui/index.html",
            "lightbrowser://settings",
            "lightbrowser://newtab",
            "lightbrowser://history",
        ] {
            let win = windows_form(url);
            assert!(win.starts_with("http://lightbrowser."), "{win}");
            assert_eq!(canonical_form(&win), url, "round trip failed for {url}");
        }
    }

    #[test]
    fn a_bare_host_loses_its_trailing_slash() {
        // WebView2 reports "http://lightbrowser.settings/" for a host with no
        // path; without trimming, history would hold two spellings of one page.
        assert_eq!(
            canonical_form("http://lightbrowser.settings/"),
            "lightbrowser://settings"
        );
    }

    #[test]
    fn ordinary_web_urls_are_untouched_in_both_directions() {
        for url in [
            "https://example.com/path?q=1",
            "http://localhost:3000/",
            "about:blank",
        ] {
            assert_eq!(windows_form(url), url);
            assert_eq!(canonical_form(url), url);
        }
    }

    #[test]
    fn a_site_merely_named_like_ours_is_not_rewritten() {
        // "lightbrowser.com" must not be mistaken for our internal scheme.
        assert_eq!(
            canonical_form("http://lightbrowser.com/page"),
            "lightbrowser://com/page",
        );
    }

    #[test]
    fn the_chrome_ui_and_every_internal_page_resolve() {
        for key in [
            "ui/index.html",
            "ui/chrome.css",
            "ui/chrome.js",
            "newtab",
            "settings",
            "history",
            "bookmarks",
            "downloads",
            "page.css",
        ] {
            assert!(asset(key).is_some(), "missing asset: {key}");
        }
        assert!(asset("nope/missing.html").is_none());
    }
}
