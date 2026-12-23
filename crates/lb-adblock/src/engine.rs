//! Wraps Brave's `adblock` engine: network decisions + cosmetic filtering.

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use adblock::{
    Engine as AdEngine,
    lists::{FilterSet, ParseOptions},
    request::Request,
};
use anyhow::{Context, Result};
use parking_lot::RwLock;

use crate::lists::{DEFAULT_LISTS, ListSpec};

/// Re-fetch a cached list once it is older than this.
const MAX_LIST_AGE: Duration = Duration::from_secs(60 * 60 * 24 * 4);

/// Minimal list compiled into the binary, so a brand-new profile with no
/// network still blocks the most common ad and tracker hosts.
const BUILTIN_SEED: &str = include_str!("../assets/seed.txt");

/// Verdict for a single network request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Allow,
    /// Blocked; carries the filter that matched, for the UI and logs.
    Block {
        filter: Option<String>,
    },
}

impl Verdict {
    pub fn is_block(&self) -> bool {
        matches!(self, Verdict::Block { .. })
    }
}

/// Element-hiding payload for one page.
#[derive(Debug, Clone, Default)]
pub struct Cosmetics {
    /// Selectors to style `display: none !important`.
    pub hide_selectors: BTreeSet<String>,
    /// Scriptlets to run in the page.
    pub injected_script: String,
    /// `$generichide` matched: skip generic cosmetic rules on this page.
    pub generichide: bool,
}

pub struct Blocker {
    engine: RwLock<AdEngine>,
    cache_dir: PathBuf,
    enabled: RwLock<bool>,
    /// Hosts the user has allowlisted ("don't block on this site").
    exceptions: RwLock<BTreeSet<String>>,
    /// Rules the user added by hand or with the element picker.
    custom_rules: RwLock<Vec<String>>,
}

impl Blocker {
    /// Build an engine from whatever is already cached on disk, plus the
    /// built-in seed list. Never touches the network — call
    /// [`Blocker::refresh_lists`] for that, off the UI thread.
    pub fn from_cache(cache_dir: impl AsRef<Path>, enabled_ids: &[String]) -> Result<Self> {
        let cache_dir = cache_dir.as_ref().to_path_buf();
        std::fs::create_dir_all(&cache_dir)
            .with_context(|| format!("creating filter cache dir {}", cache_dir.display()))?;

        let mut set = FilterSet::new(/* debug */ true);
        set.add_filter_list(BUILTIN_SEED.to_string(), ParseOptions::default());

        let mut loaded = 0usize;
        for spec in active_specs(enabled_ids) {
            let path = cache_dir.join(format!("{}.txt", spec.id));
            match std::fs::read_to_string(&path) {
                Ok(text) => {
                    set.add_filter_list(text, ParseOptions::default());
                    loaded += 1;
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    tracing::info!(list = spec.id, "not cached yet; will fetch on refresh");
                }
                Err(e) => tracing::warn!(list = spec.id, error = %e, "could not read cached list"),
            }
        }
        tracing::info!(loaded, "filter lists loaded from cache");

        Ok(Self {
            engine: RwLock::new(AdEngine::new_with_filter_set(set)),
            cache_dir,
            enabled: RwLock::new(true),
            exceptions: RwLock::new(BTreeSet::new()),
            custom_rules: RwLock::new(Vec::new()),
        })
    }

    pub fn is_enabled(&self) -> bool {
        *self.enabled.read()
    }

    pub fn set_enabled(&self, on: bool) {
        *self.enabled.write() = on;
    }

    pub fn allowlist(&self, host: &str) {
        self.exceptions.write().insert(host.to_ascii_lowercase());
    }

    pub fn unallowlist(&self, host: &str) {
        self.exceptions.write().remove(&host.to_ascii_lowercase());
    }

    pub fn is_allowlisted(&self, host: &str) -> bool {
        let host = host.to_ascii_lowercase();
        let ex = self.exceptions.read();
        // An entry for `example.com` also covers `cdn.example.com`.
        ex.iter()
            .any(|e| host == *e || host.ends_with(&format!(".{e}")))
    }

    /// Decide one request. `request_type` uses the Chrome webRequest
    /// vocabulary: "script", "image", "sub_frame", "xmlhttprequest", …
    pub fn check(&self, url: &str, source_url: &str, request_type: &str) -> Verdict {
        if !self.is_enabled() {
            return Verdict::Allow;
        }
        if let Some(h) = host_of(source_url).or_else(|| host_of(url))
            && self.is_allowlisted(&h)
        {
            return Verdict::Allow;
        }

        let Ok(request) = Request::new(url, source_url, request_type, "GET") else {
            return Verdict::Allow;
        };

        let result = self.engine.read().check_network_request(&request);

        // A `$redirect` rule means "serve a stand-in instead of fetching this",
        // which for us is the same refusal: we have no resource library to
        // serve from, so both answers stop the request.
        if result.should_block() || result.redirect.is_some() {
            return Verdict::Block {
                filter: result.filter.and_then(|f| f.raw_line),
            };
        }
        Verdict::Allow
    }

    /// Hostname-only decision, for CONNECT tunnels where the path is encrypted.
    pub fn check_host(&self, host: &str, source_url: &str) -> Verdict {
        self.check(&format!("https://{host}/"), source_url, "other")
    }

    /// Element-hiding rules that apply to `url`.
    pub fn cosmetics_for(&self, url: &str) -> Cosmetics {
        if !self.is_enabled() {
            return Cosmetics::default();
        }
        if let Some(h) = host_of(url)
            && self.is_allowlisted(&h)
        {
            return Cosmetics::default();
        }
        let r = self.engine.read().url_cosmetic_resources(url);
        Cosmetics {
            hide_selectors: r.hide_selectors.into_iter().collect(),
            injected_script: r.injected_script,
            generichide: r.generichide,
        }
    }

    /// Download any list that is missing or stale and rebuild the engine.
    /// Blocking; run it on a worker thread.
    pub fn refresh_lists(&self, enabled_ids: &[String], force: bool) -> Result<usize> {
        let client = reqwest::blocking::Client::builder()
            .user_agent("LightBrowser/0.1 (filter updater)")
            .timeout(Duration::from_secs(45))
            .build()?;

        let mut fetched = 0usize;
        for spec in active_specs(enabled_ids) {
            let path = self.cache_dir.join(format!("{}.txt", spec.id));
            if !force && fresh(&path) {
                continue;
            }
            match client
                .get(spec.url)
                .send()
                .and_then(|r| r.error_for_status())
            {
                Ok(resp) => match resp.text() {
                    Ok(text) if text.len() > 512 => {
                        // Write to a temp file first: a half-written list must
                        // never replace a good one.
                        let tmp = path.with_extension("txt.part");
                        if let Err(e) = std::fs::write(&tmp, &text) {
                            tracing::warn!(list = spec.id, error = %e, "write failed");
                            continue;
                        }
                        let _ = std::fs::rename(&tmp, &path);
                        fetched += 1;
                        tracing::info!(list = spec.id, bytes = text.len(), "updated");
                    }
                    Ok(_) => tracing::warn!(list = spec.id, "response too short, keeping cache"),
                    Err(e) => tracing::warn!(list = spec.id, error = %e, "decode failed"),
                },
                Err(e) => tracing::warn!(list = spec.id, error = %e, "fetch failed"),
            }
        }

        if fetched > 0 || force {
            self.rebuild(enabled_ids)?;
        }
        Ok(fetched)
    }

    /// Re-read every cached list and swap in a fresh engine.
    pub fn rebuild(&self, enabled_ids: &[String]) -> Result<()> {
        let mut set = FilterSet::new(true);
        set.add_filter_list(BUILTIN_SEED.to_string(), ParseOptions::default());
        for spec in active_specs(enabled_ids) {
            let path = self.cache_dir.join(format!("{}.txt", spec.id));
            if let Ok(text) = std::fs::read_to_string(&path) {
                set.add_filter_list(text, ParseOptions::default());
            }
        }
        let custom = self.custom_rules.read().join("\n");
        if !custom.is_empty() {
            set.add_filter_list(custom, ParseOptions::default());
        }
        // Build off the lock, then swap: readers keep serving the old engine
        // while a rebuild of several hundred thousand rules runs.
        let fresh = AdEngine::new_with_filter_set(set);
        *self.engine.write() = fresh;
        tracing::info!("filter engine rebuilt");
        Ok(())
    }

    /// Add rules typed by the user (custom filters, element picker) and rebuild.
    pub fn add_custom_rules(&self, rules: &str, enabled_ids: &[String]) -> Result<()> {
        {
            let mut c = self.custom_rules.write();
            for line in rules.lines().map(str::trim).filter(|l| !l.is_empty()) {
                c.push(line.to_string());
            }
        }
        self.rebuild(enabled_ids)
    }

    /// Every custom rule, newest last.
    pub fn custom_rules(&self) -> Vec<String> {
        self.custom_rules.read().clone()
    }
}

fn active_specs(enabled_ids: &[String]) -> impl Iterator<Item = &'static ListSpec> + use<'_> {
    DEFAULT_LISTS
        .iter()
        .filter(move |s| enabled_ids.iter().any(|id| id == s.id))
}

fn fresh(path: &Path) -> bool {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .map(|t| SystemTime::now().duration_since(t).unwrap_or_default() < MAX_LIST_AGE)
        .unwrap_or(false)
}

fn host_of(url: &str) -> Option<String> {
    url::Url::parse(url)
        .ok()?
        .host_str()
        .map(|h| h.to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A blocker with no cached lists: only the built-in seed is loaded, which
    /// is exactly the state of a brand-new profile with no network.
    fn seeded() -> Blocker {
        let dir = std::env::temp_dir().join(format!("lb-test-{}", std::process::id()));
        Blocker::from_cache(&dir, &[]).expect("engine builds from the seed alone")
    }

    #[test]
    fn known_ad_hosts_are_blocked_on_a_fresh_profile() {
        let b = seeded();
        assert!(
            b.check(
                "https://pagead2.googlesyndication.com/pagead/js/adsbygoogle.js",
                "https://news.example.com/",
                "script"
            )
            .is_block()
        );
        assert!(
            b.check_host("doubleclick.net", "https://news.example.com/")
                .is_block()
        );
    }

    #[test]
    fn ordinary_pages_are_not_blocked() {
        let b = seeded();
        assert_eq!(
            b.check("https://example.com/index.html", "", "document"),
            Verdict::Allow
        );
        assert_eq!(
            b.check(
                "https://cdn.example.com/app.js",
                "https://example.com/",
                "script"
            ),
            Verdict::Allow
        );
    }

    #[test]
    fn the_master_switch_stops_all_blocking() {
        let b = seeded();
        b.set_enabled(false);
        assert_eq!(
            b.check_host("doubleclick.net", "https://news.example.com/"),
            Verdict::Allow
        );
        b.set_enabled(true);
        assert!(
            b.check_host("doubleclick.net", "https://news.example.com/")
                .is_block()
        );
    }

    #[test]
    fn allowlisting_a_site_covers_its_subdomains() {
        let b = seeded();
        b.allowlist("example.com");
        assert!(b.is_allowlisted("example.com"));
        assert!(b.is_allowlisted("cdn.example.com"));
        // …but not a different site that merely ends in the same letters.
        assert!(!b.is_allowlisted("notexample.com"));
        assert!(!b.is_allowlisted("example.com.evil.test"));
    }

    #[test]
    fn an_allowlisted_page_stops_blocking_its_requests() {
        let b = seeded();
        b.allowlist("news.example.com");
        assert_eq!(
            b.check(
                "https://pagead2.googlesyndication.com/pagead/js/adsbygoogle.js",
                "https://news.example.com/",
                "script"
            ),
            Verdict::Allow
        );
        // Another site keeps its protection.
        assert!(
            b.check(
                "https://pagead2.googlesyndication.com/pagead/js/adsbygoogle.js",
                "https://other.example.org/",
                "script"
            )
            .is_block()
        );
    }

    #[test]
    fn malformed_urls_never_panic_and_default_to_allowing() {
        let b = seeded();
        assert_eq!(b.check("not a url", "", "script"), Verdict::Allow);
        assert_eq!(b.check("", "", "script"), Verdict::Allow);
    }

    #[test]
    fn cosmetic_rules_come_back_for_a_page() {
        let b = seeded();
        let c = b.cosmetics_for("https://example.com/article");
        // The seed carries generic hiding rules for common ad containers.
        assert!(
            c.hide_selectors.iter().any(|s| s.contains("adsbygoogle")),
            "expected a generic ad-container rule, got {:?}",
            c.hide_selectors
        );
    }

    #[test]
    fn allowlisted_pages_get_no_cosmetic_rules() {
        let b = seeded();
        b.allowlist("example.com");
        assert!(
            b.cosmetics_for("https://example.com/article")
                .hide_selectors
                .is_empty()
        );
    }
}
