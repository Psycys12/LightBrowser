//! Turning what someone typed into either a URL or a search.

use lb_store::Settings;

/// Decide what the omnibox text means.
///
/// The rules follow what people already expect from Chrome and Firefox:
/// anything with a scheme is a URL; anything with a dot and no spaces is a
/// host; `localhost` and bare IPs are hosts; everything else is a search.
pub fn resolve(input: &str, settings: &Settings) -> String {
    let text = input.trim();
    if text.is_empty() {
        return settings.homepage.clone();
    }

    // Explicit scheme: trust it.
    if let Some((scheme, _)) = text.split_once("://")
        && matches!(
            scheme,
            "http" | "https" | "file" | "lightbrowser" | "data" | "about"
        )
    {
        return text.to_string();
    }
    if text.starts_with("about:") || text.starts_with("lightbrowser://") {
        return text.to_string();
    }

    // A bare internal page name, typed as "settings".
    if matches!(
        text,
        "settings" | "history" | "bookmarks" | "downloads" | "newtab"
    ) {
        return format!("lightbrowser://{text}");
    }

    if looks_like_host(text) {
        // Default to HTTPS. If a site is HTTP-only it will redirect, and
        // guessing HTTP first would silently downgrade every address typed.
        return format!("https://{text}");
    }

    settings.search().query_url(text)
}

fn looks_like_host(text: &str) -> bool {
    if text.contains(char::is_whitespace) {
        return false;
    }
    // host:port or a path on a known-looking host.
    let authority = text
        .split(['/', '?', '#'])
        .next()
        .unwrap_or(text)
        .trim_end_matches('.');
    let host = authority.split(':').next().unwrap_or(authority);

    if host.is_empty() {
        return false;
    }
    if host == "localhost" || host.parse::<std::net::IpAddr>().is_ok() {
        return true;
    }
    // Needs a dot, a plausible TLD, and no character that cannot be in a host.
    let Some((_, tld)) = host.rsplit_once('.') else {
        return false;
    };
    tld.len() >= 2
        && tld.chars().all(|c| c.is_ascii_alphabetic())
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_')
}

/// Display form for the omnibox: hide the scheme, keep everything else.
pub fn pretty(url: &str) -> &str {
    url.strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> Settings {
        Settings::default()
    }

    #[test]
    fn hosts_become_https_urls() {
        let s = settings();
        assert_eq!(resolve("example.com", &s), "https://example.com");
        assert_eq!(
            resolve("example.com/path?q=1", &s),
            "https://example.com/path?q=1"
        );
        assert_eq!(resolve("localhost:3000", &s), "https://localhost:3000");
        assert_eq!(resolve("192.168.1.1", &s), "https://192.168.1.1");
    }

    #[test]
    fn explicit_schemes_are_left_alone() {
        let s = settings();
        assert_eq!(resolve("http://example.com", &s), "http://example.com");
        assert_eq!(resolve("https://a.test/x", &s), "https://a.test/x");
        assert_eq!(resolve("about:blank", &s), "about:blank");
    }

    #[test]
    fn plain_words_become_a_search() {
        let s = settings();
        let got = resolve("how tall is everest", &s);
        assert!(got.starts_with("https://duckduckgo.com/?q="), "{got}");
        assert!(got.contains("how+tall+is+everest"), "{got}");
    }

    #[test]
    fn a_single_word_is_a_search_not_a_host() {
        // "rust" has no dot: searching is right, navigating to https://rust is not.
        let s = settings();
        assert!(resolve("rust", &s).contains("duckduckgo"));
    }

    #[test]
    fn internal_pages_resolve_by_name() {
        let s = settings();
        assert_eq!(resolve("settings", &s), "lightbrowser://settings");
    }

    #[test]
    fn empty_input_goes_home() {
        let s = settings();
        assert_eq!(resolve("   ", &s), s.homepage);
    }
}
