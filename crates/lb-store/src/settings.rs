//! User settings: a JSON file in the profile directory.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum Theme {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct SearchEngine {
    pub name: String,
    /// `{}` is replaced with the percent-encoded query.
    pub template: String,
}

impl SearchEngine {
    pub fn query_url(&self, terms: &str) -> String {
        self.template.replace("{}", &percent_encode(terms))
    }
}

/// Privacy-first defaults: DuckDuckGo, no telemetry, blocking on.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Settings {
    pub theme: Theme,
    pub homepage: String,
    pub search_engines: Vec<SearchEngine>,
    pub default_search: usize,
    /// Ad and tracker blocking master switch.
    pub blocking_enabled: bool,
    /// Filter list ids from `lb_adblock::DEFAULT_LISTS`.
    pub enabled_lists: Vec<String>,
    /// Hosts where blocking is turned off.
    pub allowlist: Vec<String>,
    /// Rules the user wrote by hand.
    pub custom_filters: Vec<String>,
    pub restore_session: bool,
    pub send_do_not_track: bool,
    pub download_dir: Option<PathBuf>,
    pub zoom_default: f64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: Theme::System,
            homepage: "lightbrowser://newtab".into(),
            search_engines: vec![
                SearchEngine {
                    name: "DuckDuckGo".into(),
                    template: "https://duckduckgo.com/?q={}".into(),
                },
                SearchEngine {
                    name: "Google".into(),
                    template: "https://www.google.com/search?q={}".into(),
                },
                SearchEngine {
                    name: "Bing".into(),
                    template: "https://www.bing.com/search?q={}".into(),
                },
                SearchEngine {
                    name: "Brave".into(),
                    template: "https://search.brave.com/search?q={}".into(),
                },
                SearchEngine {
                    name: "Wikipedia".into(),
                    template: "https://en.wikipedia.org/w/index.php?search={}".into(),
                },
            ],
            default_search: 0,
            blocking_enabled: true,
            enabled_lists: lb_default_list_ids(),
            allowlist: Vec::new(),
            custom_filters: Vec::new(),
            restore_session: true,
            send_do_not_track: true,
            download_dir: None,
            zoom_default: 1.0,
        }
    }
}

/// Ids of the lists that are on by default. Kept here rather than imported so
/// `lb-store` stays independent of the blocking crate.
fn lb_default_list_ids() -> Vec<String> {
    [
        "easylist",
        "easyprivacy",
        "ublock-filters",
        "ublock-privacy",
        "ublock-badware",
        "peter-lowe",
    ]
    .into_iter()
    .map(String::from)
    .collect()
}

impl Settings {
    pub fn load(path: &Path) -> Self {
        match std::fs::read_to_string(path) {
            Ok(text) => match serde_json::from_str::<Settings>(&text) {
                Ok(s) => s,
                Err(e) => {
                    // A corrupt settings file must not stop the browser from
                    // opening; keep the bad file aside so nothing is lost.
                    tracing::warn!(error = %e, "settings unreadable, using defaults");
                    let _ = std::fs::rename(path, path.with_extension("json.bad"));
                    Settings::default()
                }
            },
            Err(_) => Settings::default(),
        }
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("json.part");
        std::fs::write(&tmp, serde_json::to_vec_pretty(self)?)
            .with_context(|| format!("writing {}", tmp.display()))?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    }

    pub fn search(&self) -> &SearchEngine {
        self.search_engines
            .get(self.default_search)
            .unwrap_or(&self.search_engines[0])
    }
}

/// Percent-encode a search term for a query string.
pub fn percent_encode(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}
