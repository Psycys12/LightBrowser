//! The message contract between the UI layer (HTML/JS) and the Rust core.
//!
//! Everything the UI can ask for is one `UiMessage`; everything the core tells
//! the UI is one `ShellEvent`. Keeping both in one file means the JS side has a
//! single place to match against.

use serde::{Deserialize, Serialize};

/// Sent from the chrome webview to Rust over `window.ipc.postMessage`.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum UiMessage {
    // ---- tabs ----
    NewTab {
        #[serde(default)]
        url: Option<String>,
        #[serde(default)]
        background: bool,
    },
    CloseTab {
        id: u32,
    },
    SelectTab {
        id: u32,
    },
    ReopenClosedTab,

    // ---- navigation ----
    Navigate {
        /// Raw omnibox text: a URL, a bare host, or search terms.
        input: String,
    },
    Back,
    Forward,
    Reload {
        #[serde(default)]
        hard: bool,
    },
    Stop,
    Home,

    // ---- view ----
    ZoomIn,
    ZoomOut,
    ZoomReset,
    ToggleDevtools,
    Print,
    ToggleFullscreen,

    // ---- omnibox ----
    /// Ask for autocomplete suggestions for what has been typed so far.
    Suggest {
        query: String,
    },

    // ---- bookmarks and history ----
    ToggleBookmark,
    RemoveBookmark {
        url: String,
    },
    RequestBookmarks,
    RequestHistory {
        #[serde(default)]
        query: Option<String>,
    },
    DeleteHistoryEntry {
        id: i64,
    },
    ClearHistory {
        /// Unix seconds; `None` clears everything.
        #[serde(default)]
        since: Option<i64>,
    },

    // ---- blocking ----
    /// Master switch.
    SetBlocking {
        enabled: bool,
    },
    /// Turn blocking off (or back on) for the current site.
    SetSiteBlocking {
        host: String,
        enabled: bool,
    },
    UpdateFilterLists {
        #[serde(default)]
        force: bool,
    },
    SetFilterList {
        id: String,
        enabled: bool,
    },
    AddCustomFilters {
        rules: String,
    },
    RequestShieldState,

    // ---- cosmetic filtering support ----
    /// A content page reporting requests it blocked in-page (fetch/XHR hook).
    /// Only the running total matters; the page logs the URLs to its console.
    PageBlocked {
        #[serde(default)]
        count: u32,
    },

    // ---- settings ----
    RequestSettings,
    SetSetting {
        key: String,
        value: serde_json::Value,
    },

    // ---- window ----
    NewWindow {
        #[serde(default)]
        private: bool,
    },
    /// The chrome UI telling Rust how tall it is, so content is laid out below it.
    ChromeHeight {
        px: f64,
    },
    OpenDownloads,
    // ---- from the content runtime ----
    /// A page finished loading enough to report itself.
    PageReady {
        url: String,
        #[serde(default)]
        title: String,
    },
    /// A keyboard combo caught inside a content page, which cannot reach the
    /// chrome document on its own.
    Shortcut {
        action: String,
    },
}

/// Sent from Rust into the chrome webview; the UI dispatches on `type`.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ShellEvent {
    /// Full tab list; the UI re-renders the strip from this.
    Tabs {
        tabs: Vec<TabView>,
        active: Option<u32>,
    },
    /// One tab changed: cheaper than resending the whole list.
    TabUpdated {
        tab: TabView,
    },
    /// Navigation state for the toolbar.
    NavState {
        id: u32,
        url: String,
        can_go_back: bool,
        can_go_forward: bool,
        loading: bool,
    },
    Suggestions {
        query: String,
        items: Vec<Suggestion>,
    },
    Bookmarks {
        items: Vec<BookmarkView>,
    },
    History {
        items: Vec<HistoryView>,
    },
    Downloads {
        items: Vec<DownloadView>,
    },
    Shield {
        enabled: bool,
        /// Blocking state for the current site only.
        site_enabled: bool,
        host: String,
        /// Blocked on the current page.
        page_blocked: u64,
        /// Blocked since the browser started.
        total_blocked: u64,
        lists: Vec<FilterListView>,
    },
    Settings {
        json: serde_json::Value,
    },
    /// A transient message for the UI to show in a toast.
    Notice {
        level: String,
        text: String,
    },
    FilterUpdateProgress {
        done: bool,
        fetched: usize,
    },
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TabView {
    pub id: u32,
    pub title: String,
    pub url: String,
    pub loading: bool,
    pub private: bool,
    pub bookmarked: bool,
    pub blocked_count: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Suggestion {
    /// "history" | "bookmark" | "search" | "url"
    pub kind: String,
    pub title: String,
    pub url: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BookmarkView {
    pub id: i64,
    pub title: String,
    pub url: String,
    pub folder: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryView {
    pub id: i64,
    pub title: String,
    pub url: String,
    pub visit_count: i64,
    pub last_visit: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadView {
    pub id: i64,
    pub url: String,
    pub path: String,
    pub bytes: i64,
    pub total: i64,
    pub state: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FilterListView {
    pub id: String,
    pub title: String,
    pub enabled: bool,
}

impl ShellEvent {
    /// The JS call that delivers this event to the chrome UI.
    pub fn to_script(&self) -> String {
        let json = serde_json::to_string(self).unwrap_or_else(|_| "null".into());
        // `JSON.parse` of a quoted literal, rather than interpolating an object
        // literal: the payload carries page titles, which are attacker-chosen
        // text and must never be parsed as code.
        format!(
            "window.__lb && window.__lb.dispatch(JSON.parse({}))",
            serde_json::to_string(&json).unwrap_or_else(|_| "\"null\"".into())
        )
    }
}
