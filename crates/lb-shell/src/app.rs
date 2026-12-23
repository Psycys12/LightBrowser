//! Window, tabs and the handling of every UI message.
//!
//! Threading model: `tao` and `wry` are main-thread-only, and webview callbacks
//! fire from inside the webview. So no callback touches [`App`] directly — each
//! one posts a [`UserEvent`] through the event loop proxy, and the loop applies
//! it with exclusive access. That removes a whole class of reentrancy bugs
//! (a title-changed callback firing while a tab is being closed) by
//! construction rather than by locking.

use std::{collections::VecDeque, path::PathBuf, sync::Arc};

use anyhow::{Context, Result};
use lb_adblock::Blocker;
use lb_store::{Profile, Settings, Theme};
use tao::{
    dpi::LogicalSize,
    event_loop::{EventLoopProxy, EventLoopWindowTarget},
    window::{Window, WindowBuilder},
};
use wry::{
    PageLoadEvent, Rect, WebView, WebViewBuilder, WebViewId,
    dpi::{LogicalPosition as WvPos, LogicalSize as WvSize},
    http::Request as HttpRequest,
};

use crate::{
    inject,
    ipc::{
        BookmarkView, DownloadView, FilterListView, HistoryView, ShellEvent, Suggestion, TabView,
        UiMessage,
    },
    omnibox, protocol,
};

/// Everything the event loop can be asked to do.
#[derive(Debug, Clone)]
pub enum UserEvent {
    /// A message from the chrome UI or from a page.
    Ipc {
        source: Source,
        msg: UiMessage,
    },
    TitleChanged {
        tab: u32,
        title: String,
    },
    PageLoad {
        tab: u32,
        started: bool,
        url: String,
    },
    Navigating {
        tab: u32,
        url: String,
    },
    /// The page asked to open a link in a new tab or window.
    OpenInNewTab {
        url: String,
        background: bool,
    },
    DownloadStarted {
        url: String,
        path: PathBuf,
    },
    DownloadFinished {
        url: String,
        ok: bool,
    },
    /// A filter-list refresh finished on a worker thread.
    FiltersUpdated {
        fetched: usize,
    },
    /// The proxy blocked a request. The URL is logged by the proxy itself, so
    /// only the fact of it needs to travel here.
    Blocked,
    Notice {
        level: String,
        text: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Chrome,
    Tab(u32),
}

struct Tab {
    id: u32,
    webview: WebView,
    title: String,
    url: String,
    loading: bool,
    blocked: u64,
    bookmarked: bool,
    zoom: f64,
}

impl Tab {
    fn view(&self, private: bool) -> TabView {
        TabView {
            id: self.id,
            title: self.title.clone(),
            url: self.url.clone(),
            loading: self.loading,
            private,
            bookmarked: self.bookmarked,
            blocked_count: self.blocked,
        }
    }
}

pub struct App {
    window: Window,
    /// The browser's own interface, laid out above the content area.
    chrome: WebView,
    tabs: Vec<Tab>,
    active: Option<u32>,
    next_id: u32,
    /// Recently closed tabs, for Ctrl+Shift+T.
    closed: VecDeque<String>,
    chrome_height: f64,
    profile: Profile,
    blocker: Arc<Blocker>,
    proxy_addr: Option<std::net::SocketAddr>,
    proxy: EventLoopProxy<UserEvent>,
    /// Blocked requests since launch, across every tab.
    total_blocked: u64,
    private: bool,
}

/// How tall the chrome is before the UI has measured itself. Matches the CSS
/// so the first paint does not jump.
const DEFAULT_CHROME_HEIGHT: f64 = 75.0;
const MAX_CLOSED_TABS: usize = 25;

impl App {
    pub fn new(
        target: &EventLoopWindowTarget<UserEvent>,
        proxy: EventLoopProxy<UserEvent>,
        profile: Profile,
        blocker: Arc<Blocker>,
        proxy_addr: Option<std::net::SocketAddr>,
    ) -> Result<Self> {
        let private = profile.private;
        let window = WindowBuilder::new()
            .with_title(if private {
                "LightBrowser — Private"
            } else {
                "LightBrowser"
            })
            .with_inner_size(LogicalSize::new(1280.0, 820.0))
            .with_min_inner_size(LogicalSize::new(480.0, 360.0))
            .build(target)
            .context("creating the browser window")?;

        let chrome = Self::build_chrome(&window, proxy.clone())?;

        let app = Self {
            window,
            chrome,
            tabs: Vec::new(),
            active: None,
            next_id: 1,
            closed: VecDeque::new(),
            chrome_height: DEFAULT_CHROME_HEIGHT,
            profile,
            blocker,
            proxy_addr,
            proxy,
            total_blocked: 0,
            private,
        };

        app.apply_theme();
        Ok(app)
    }

    /// The chrome webview: our own UI, so it gets devtools and no proxy (it
    /// never makes network requests — its CSP forbids them).
    fn build_chrome(window: &Window, proxy: EventLoopProxy<UserEvent>) -> Result<WebView> {
        let webview = WebViewBuilder::new()
            .with_url(protocol::to_webview_url("lightbrowser://ui/index.html"))
            .with_transparent(false)
            .with_devtools(cfg!(debug_assertions))
            .with_hotkeys_zoom(false)
            .with_custom_protocol("lightbrowser".into(), |_id: WebViewId<'_>, request| {
                protocol::serve(&request)
            })
            .with_ipc_handler(move |req: HttpRequest<String>| {
                dispatch_ipc(&proxy, Source::Chrome, req.body());
            })
            .with_bounds(Rect {
                position: WvPos::new(0.0, 0.0).into(),
                size: WvSize::new(
                    window.inner_size().width as f64,
                    DEFAULT_CHROME_HEIGHT * window.scale_factor(),
                )
                .into(),
            })
            .build_as_child(window)
            .context("creating the chrome webview")?;
        Ok(webview)
    }

    // ---------------- tabs ----------------

    pub fn open_tab(&mut self, url: &str, background: bool) -> Result<u32> {
        let id = self.next_id;
        self.next_id += 1;

        let proxy = self.proxy.clone();
        let proxy_nav = self.proxy.clone();
        let proxy_title = self.proxy.clone();
        let proxy_load = self.proxy.clone();
        let proxy_new = self.proxy.clone();
        let proxy_dl = self.proxy.clone();
        let proxy_dlc = self.proxy.clone();
        let download_dir = self.profile.download_dir();
        let dnt = self.profile.settings.send_do_not_track;

        let mut builder = WebViewBuilder::new()
            .with_url(protocol::to_webview_url(url))
            .with_devtools(true)
            .with_incognito(self.private)
            .with_hotkeys_zoom(true)
            .with_back_forward_navigation_gestures(true)
            .with_initialization_script(inject::CONTENT_RUNTIME)
            .with_custom_protocol("lightbrowser".into(), |_id: WebViewId<'_>, request| {
                protocol::serve(&request)
            })
            .with_ipc_handler(move |req: HttpRequest<String>| {
                dispatch_ipc(&proxy, Source::Tab(id), req.body());
            })
            .with_navigation_handler(move |url| {
                let _ = proxy_nav.send_event(UserEvent::Navigating {
                    tab: id,
                    url: protocol::from_webview_url(&url),
                });
                true
            })
            .with_document_title_changed_handler(move |title| {
                let _ = proxy_title.send_event(UserEvent::TitleChanged { tab: id, title });
            })
            .with_on_page_load_handler(move |event, url| {
                let _ = proxy_load.send_event(UserEvent::PageLoad {
                    tab: id,
                    started: matches!(event, PageLoadEvent::Started),
                    url: protocol::from_webview_url(&url),
                });
            })
            .with_new_window_req_handler(move |url, _features| {
                // `target="_blank"` and `window.open` become tabs, not windows:
                // that is what people expect from a tabbed browser, and it keeps
                // popups inside the same blocking and session context.
                let _ = proxy_new.send_event(UserEvent::OpenInNewTab {
                    url: protocol::from_webview_url(&url),
                    background: false,
                });
                wry::NewWindowResponse::Deny
            })
            .with_download_started_handler(move |url, path| {
                // Default to the user's download directory with the server's
                // filename; wry hands us the suggested path to rewrite.
                let name = path
                    .file_name()
                    .map(|n| n.to_os_string())
                    .unwrap_or_else(|| "download".into());
                *path = unique_path(&download_dir, name.as_ref());
                let _ = proxy_dl.send_event(UserEvent::DownloadStarted {
                    url,
                    path: path.clone(),
                });
                true
            })
            .with_download_completed_handler(move |url, _path, ok| {
                let _ = proxy_dlc.send_event(UserEvent::DownloadFinished { url, ok });
            })
            .with_bounds(self.content_rect());

        if dnt {
            let mut headers = wry::http::HeaderMap::new();
            headers.insert("DNT", wry::http::HeaderValue::from_static("1"));
            headers.insert("Sec-GPC", wry::http::HeaderValue::from_static("1"));
            builder = builder.with_headers(headers);
        }

        // Routing the content through our loopback proxy is what makes blocking
        // work at the network layer. macOS's WKWebView has no proxy hook in
        // wry, so there the in-page hooks and cosmetic filters carry the load.
        if let Some(addr) = self.proxy_addr {
            #[cfg(any(target_os = "windows", target_os = "linux"))]
            {
                builder = builder.with_proxy_config(wry::ProxyConfig::Http(wry::ProxyEndpoint {
                    host: addr.ip().to_string(),
                    port: addr.port().to_string(),
                }));
            }
            #[cfg(not(any(target_os = "windows", target_os = "linux")))]
            let _ = addr;
        }

        let webview = builder
            .build_as_child(&self.window)
            .context("creating a content webview")?;

        webview.set_visible(false)?;

        self.tabs.push(Tab {
            id,
            webview,
            title: String::new(),
            url: url.to_string(),
            loading: true,
            blocked: 0,
            bookmarked: false,
            zoom: self.profile.settings.zoom_default,
        });

        if !background || self.active.is_none() {
            self.select_tab(id)?;
        }
        self.push_tabs();
        Ok(id)
    }

    pub fn close_tab(&mut self, id: u32) -> Result<()> {
        let Some(index) = self.tabs.iter().position(|t| t.id == id) else {
            return Ok(());
        };
        let tab = self.tabs.remove(index);
        if !tab.url.is_empty() && tab.url != "about:blank" {
            self.closed.push_front(tab.url.clone());
            self.closed.truncate(MAX_CLOSED_TABS);
        }
        drop(tab); // tears down the webview and its renderer process

        if self.active == Some(id) {
            // Focus the tab that took this one's place, or the last one.
            let next = self
                .tabs
                .get(index)
                .or_else(|| self.tabs.last())
                .map(|t| t.id);
            self.active = None;
            if let Some(next) = next {
                self.select_tab(next)?;
            }
        }

        if self.tabs.is_empty() {
            // Closing the last tab closes the window, as everywhere else.
            self.save_session();
            return Err(anyhow::anyhow!("__lb_quit"));
        }

        self.push_tabs();
        Ok(())
    }

    pub fn select_tab(&mut self, id: u32) -> Result<()> {
        if self.active == Some(id) {
            return Ok(());
        }
        for tab in &self.tabs {
            let show = tab.id == id;
            let _ = tab.webview.set_visible(show);
            if show {
                let _ = tab.webview.set_bounds(self.content_rect());
                let _ = tab.webview.focus();
            }
        }
        self.active = Some(id);
        self.push_tabs();
        self.push_nav_state();
        self.push_shield();
        Ok(())
    }

    fn active_tab(&self) -> Option<&Tab> {
        self.active
            .and_then(|id| self.tabs.iter().find(|t| t.id == id))
    }

    fn active_tab_mut(&mut self) -> Option<&mut Tab> {
        let id = self.active?;
        self.tabs.iter_mut().find(|t| t.id == id)
    }

    fn tab_mut(&mut self, id: u32) -> Option<&mut Tab> {
        self.tabs.iter_mut().find(|t| t.id == id)
    }

    // ---------------- layout ----------------

    /// The content area: everything below the chrome.
    fn content_rect(&self) -> Rect {
        let size = self.window.inner_size();
        let scale = self.window.scale_factor();
        let logical_w = size.width as f64 / scale;
        let logical_h = size.height as f64 / scale;
        Rect {
            position: WvPos::new(0.0, self.chrome_height).into(),
            size: WvSize::new(logical_w, (logical_h - self.chrome_height).max(0.0)).into(),
        }
    }

    pub fn relayout(&mut self) {
        let size = self.window.inner_size();
        let scale = self.window.scale_factor();
        let logical_w = size.width as f64 / scale;

        let _ = self.chrome.set_bounds(Rect {
            position: WvPos::new(0.0, 0.0).into(),
            size: WvSize::new(logical_w, self.chrome_height).into(),
        });

        if let Some(id) = self.active
            && let Some(tab) = self.tabs.iter().find(|t| t.id == id)
        {
            let _ = tab.webview.set_bounds(self.content_rect());
        }
    }

    pub fn set_chrome_height(&mut self, px: f64) {
        // Clamp: a broken UI script must not be able to hide the page or the
        // toolbar entirely.
        let px = px.clamp(40.0, 220.0);
        if (px - self.chrome_height).abs() > 0.5 {
            self.chrome_height = px;
            self.relayout();
        }
    }

    // ---------------- pushing state to the UI ----------------

    fn emit(&self, event: &ShellEvent) {
        let _ = self.chrome.evaluate_script(&event.to_script());
    }

    /// Internal pages (history, settings …) listen on `window.__lbPage`.
    fn emit_to_tab(&self, id: u32, event: &ShellEvent) {
        if let Some(tab) = self.tabs.iter().find(|t| t.id == id) {
            let json = serde_json::to_string(event).unwrap_or_else(|_| "null".into());
            let script = format!(
                "window.__lbPage && window.__lbPage.dispatch(JSON.parse({}))",
                serde_json::to_string(&json).unwrap_or_else(|_| "\"null\"".into())
            );
            let _ = tab.webview.evaluate_script(&script);
        }
    }

    fn reply(&self, source: Source, event: &ShellEvent) {
        match source {
            Source::Chrome => self.emit(event),
            Source::Tab(id) => self.emit_to_tab(id, event),
        }
    }

    pub fn push_tabs(&self) {
        let private = self.private;
        self.emit(&ShellEvent::Tabs {
            tabs: self.tabs.iter().map(|t| t.view(private)).collect(),
            active: self.active,
        });
    }

    fn push_tab(&self, id: u32) {
        if let Some(tab) = self.tabs.iter().find(|t| t.id == id) {
            self.emit(&ShellEvent::TabUpdated {
                tab: tab.view(self.private),
            });
        }
    }

    fn push_nav_state(&self) {
        if let Some(tab) = self.active_tab() {
            self.emit(&ShellEvent::NavState {
                id: tab.id,
                url: tab.url.clone(),
                can_go_back: tab.webview.can_go_back().unwrap_or(false),
                can_go_forward: tab.webview.can_go_forward().unwrap_or(false),
                loading: tab.loading,
            });
        }
    }

    fn push_shield(&self) {
        let host = self
            .active_tab()
            .and_then(|t| url::Url::parse(&t.url).ok())
            .and_then(|u| u.host_str().map(str::to_string))
            .unwrap_or_default();

        let event = ShellEvent::Shield {
            enabled: self.blocker.is_enabled(),
            site_enabled: !self.blocker.is_allowlisted(&host),
            host,
            page_blocked: self.active_tab().map(|t| t.blocked).unwrap_or(0),
            total_blocked: self.total_blocked,
            lists: lb_adblock::DEFAULT_LISTS
                .iter()
                .map(|l| FilterListView {
                    id: l.id.to_string(),
                    title: l.title.to_string(),
                    enabled: self
                        .profile
                        .settings
                        .enabled_lists
                        .iter()
                        .any(|e| e == l.id),
                })
                .collect(),
        };
        self.emit(&event);
        // Internal pages show the counter too.
        if let Some(id) = self.active {
            self.emit_to_tab(id, &event);
        }
    }

    fn push_settings(&self, source: Source) {
        if let Ok(json) = serde_json::to_value(&self.profile.settings) {
            self.reply(source, &ShellEvent::Settings { json });
        }
    }

    fn notice(&self, level: &str, text: impl Into<String>) {
        self.emit(&ShellEvent::Notice {
            level: level.into(),
            text: text.into(),
        });
    }

    fn apply_theme(&self) {
        let theme = match self.profile.settings.theme {
            Theme::System => "",
            Theme::Light => "light",
            Theme::Dark => "dark",
        };
        let _ = self.chrome.evaluate_script(&format!(
            "document.documentElement.dataset.theme = {};",
            serde_json::to_string(theme).unwrap_or_else(|_| "\"\"".into())
        ));
    }

    // ---------------- session ----------------

    fn save_session(&self) {
        if self.private || !self.profile.settings.restore_session {
            return;
        }
        let urls: Vec<&str> = self
            .tabs
            .iter()
            .map(|t| t.url.as_str())
            .filter(|u| !u.is_empty() && *u != "about:blank")
            .collect();
        if let Ok(json) = serde_json::to_string(&urls) {
            let _ = self.profile.db.save_session(&json);
        }
    }

    pub fn restore_session(&mut self) -> Result<usize> {
        if self.private || !self.profile.settings.restore_session {
            return Ok(0);
        }
        let Some(json) = self.profile.db.load_session()? else {
            return Ok(0);
        };
        let urls: Vec<String> = serde_json::from_str(&json).unwrap_or_default();
        let n = urls.len();
        for (i, url) in urls.into_iter().enumerate() {
            self.open_tab(&url, i > 0)?;
        }
        Ok(n)
    }

    pub fn shutdown(&self) {
        self.save_session();
        if let Err(e) = self.profile.save_settings() {
            tracing::warn!(error = %e, "could not save settings");
        }
    }
}

/// Parse one IPC payload and forward it, or log why it could not be handled.
fn dispatch_ipc(proxy: &EventLoopProxy<UserEvent>, source: Source, body: &str) {
    match serde_json::from_str::<UiMessage>(body) {
        Ok(msg) => {
            let _ = proxy.send_event(UserEvent::Ipc { source, msg });
        }
        Err(e) => tracing::debug!(error = %e, body = %truncate(body, 200), "unhandled IPC message"),
    }
}

fn truncate(s: &str, n: usize) -> &str {
    match s.char_indices().nth(n) {
        Some((i, _)) => &s[..i],
        None => s,
    }
}

/// Never overwrite an existing download: append " (2)", " (3)", … as browsers do.
fn unique_path(dir: &std::path::Path, name: &std::ffi::OsStr) -> PathBuf {
    let base = PathBuf::from(name);
    let stem = base
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "download".into());
    let ext = base.extension().map(|e| e.to_string_lossy().to_string());

    let build = |n: u32| -> PathBuf {
        let filename = match (&ext, n) {
            (Some(ext), 0) => format!("{stem}.{ext}"),
            (Some(ext), n) => format!("{stem} ({n}).{ext}"),
            (None, 0) => stem.clone(),
            (None, n) => format!("{stem} ({n})"),
        };
        dir.join(filename)
    };

    let mut n = 0;
    loop {
        let candidate = build(n);
        if !candidate.exists() || n > 999 {
            return candidate;
        }
        n += 1;
    }
}

// ---------------- message handling ----------------

impl App {
    /// Apply one event from the loop. Returning `Err` with the marker
    /// `__lb_quit` asks the caller to close the window.
    pub fn handle(&mut self, event: UserEvent) -> Result<()> {
        match event {
            UserEvent::Ipc { source, msg } => self.handle_ui(source, msg)?,

            UserEvent::TitleChanged { tab, title } => {
                if let Some(t) = self.tab_mut(tab) {
                    t.title = title.clone();
                    let url = t.url.clone();
                    if tab == self.active.unwrap_or(0) {
                        self.window.set_title(&format!("{title} — LightBrowser"));
                    }
                    if !self.private {
                        let _ = self.profile.db.record_visit(&url, &title);
                    }
                    self.push_tab(tab);
                }
            }

            UserEvent::Navigating { tab, url } => {
                if let Some(t) = self.tab_mut(tab) {
                    // A new document means the previous page's block count no
                    // longer describes what is on screen.
                    if t.url != url {
                        t.blocked = 0;
                    }
                    t.url = url;
                    t.loading = true;
                    t.bookmarked = false;
                }
                let bookmarked = self
                    .tabs
                    .iter()
                    .find(|t| t.id == tab)
                    .map(|t| self.profile.db.is_bookmarked(&t.url).unwrap_or(false))
                    .unwrap_or(false);
                if let Some(t) = self.tab_mut(tab) {
                    t.bookmarked = bookmarked;
                }
                self.push_tab(tab);
                self.push_nav_state();
                self.push_shield();
            }

            UserEvent::PageLoad { tab, started, url } => {
                if let Some(t) = self.tab_mut(tab) {
                    t.loading = started;
                    t.url = url.clone();
                }
                if !started {
                    self.apply_cosmetics(tab, &url);
                    if let Some(t) = self.tabs.iter().find(|t| t.id == tab) {
                        let zoom = t.zoom;
                        if (zoom - 1.0).abs() > f64::EPSILON {
                            let _ = t.webview.zoom(zoom);
                        }
                    }
                }
                self.push_tab(tab);
                self.push_nav_state();
            }

            UserEvent::OpenInNewTab { url, background } => {
                self.open_tab(&url, background)?;
            }

            UserEvent::DownloadStarted { url, path } => {
                if let Ok(id) = self
                    .profile
                    .db
                    .add_download(&url, &path.to_string_lossy(), 0)
                {
                    tracing::info!(%url, path = %path.display(), id, "download started");
                }
                self.notice(
                    "info",
                    format!(
                        "Downloading {}",
                        path.file_name().unwrap_or_default().to_string_lossy()
                    ),
                );
            }

            UserEvent::DownloadFinished { url, ok } => {
                self.notice(
                    if ok { "info" } else { "error" },
                    if ok {
                        "Download finished"
                    } else {
                        "Download failed"
                    },
                );
                tracing::info!(%url, ok, "download finished");
            }

            UserEvent::FiltersUpdated { fetched } => {
                self.emit(&ShellEvent::FilterUpdateProgress {
                    done: true,
                    fetched,
                });
            }

            UserEvent::Blocked => {
                self.total_blocked += 1;
                if let Some(t) = self.active_tab_mut() {
                    t.blocked += 1;
                }
                // The counter changes far too often to re-render on each hit;
                // the shield panel pulls fresh numbers when it opens, and the
                // badge updates on the next tab push.
            }

            UserEvent::Notice { level, text } => self.notice(&level, text),
        }
        Ok(())
    }

    fn handle_ui(&mut self, source: Source, msg: UiMessage) -> Result<()> {
        use UiMessage as M;
        match msg {
            // ---- tabs ----
            M::NewTab { url, background } => {
                let url = url.unwrap_or_else(|| self.profile.settings.homepage.clone());
                self.open_tab(&url, background)?;
            }
            M::CloseTab { id } => self.close_tab(id)?,
            M::SelectTab { id } => self.select_tab(id)?,
            M::ReopenClosedTab => {
                if let Some(url) = self.closed.pop_front() {
                    self.open_tab(&url, false)?;
                }
            }

            // ---- navigation ----
            M::Navigate { input } => {
                let url = omnibox::resolve(&input, &self.profile.settings);
                match self.active_tab() {
                    Some(tab) => {
                        let _ = tab.webview.load_url(&protocol::to_webview_url(&url));
                    }
                    None => {
                        self.open_tab(&url, false)?;
                    }
                }
            }
            M::Back => {
                if let Some(tab) = self.active_tab() {
                    let _ = tab.webview.go_back();
                }
            }
            M::Forward => {
                if let Some(tab) = self.active_tab() {
                    let _ = tab.webview.go_forward();
                }
            }
            M::Reload { hard } => {
                if let Some(tab) = self.active_tab() {
                    if hard {
                        // Re-request the document itself rather than replaying
                        // from cache.
                        let url = protocol::to_webview_url(&tab.url);
                        let _ = tab.webview.load_url(&url);
                    } else {
                        let _ = tab.webview.reload();
                    }
                }
            }
            M::Stop => {
                if let Some(tab) = self.active_tab() {
                    let _ = tab.webview.evaluate_script("window.stop()");
                }
            }
            M::Home => {
                let home = protocol::to_webview_url(&self.profile.settings.homepage);
                if let Some(tab) = self.active_tab() {
                    let _ = tab.webview.load_url(&home);
                }
            }

            // ---- view ----
            M::ZoomIn | M::ZoomOut | M::ZoomReset => {
                let factor = match msg {
                    M::ZoomIn => 1.1,
                    M::ZoomOut => 1.0 / 1.1,
                    _ => 0.0,
                };
                let default = self.profile.settings.zoom_default;
                if let Some(tab) = self.active_tab_mut() {
                    tab.zoom = if factor == 0.0 {
                        default
                    } else {
                        (tab.zoom * factor).clamp(0.25, 5.0)
                    };
                    let z = tab.zoom;
                    let _ = tab.webview.zoom(z);
                }
            }
            M::ToggleDevtools => {
                if let Some(tab) = self.active_tab() {
                    if tab.webview.is_devtools_open() {
                        tab.webview.close_devtools();
                    } else {
                        tab.webview.open_devtools();
                    }
                }
            }
            M::Print => {
                if let Some(tab) = self.active_tab() {
                    let _ = tab.webview.print();
                }
            }
            M::ToggleFullscreen => {
                let full = self.window.fullscreen().is_some();
                self.window.set_fullscreen(if full {
                    None
                } else {
                    Some(tao::window::Fullscreen::Borderless(None))
                });
            }

            // ---- omnibox ----
            M::Suggest { query } => {
                let items = self.suggestions(&query);
                self.reply(source, &ShellEvent::Suggestions { query, items });
            }

            // ---- bookmarks and history ----
            M::ToggleBookmark => {
                if let Some((url, title, was)) = self
                    .active_tab()
                    .map(|t| (t.url.clone(), t.title.clone(), t.bookmarked))
                {
                    if was {
                        self.profile.db.remove_bookmark(&url)?;
                    } else {
                        self.profile.db.add_bookmark(&url, &title, "")?;
                    }
                    if let Some(tab) = self.active_tab_mut() {
                        tab.bookmarked = !was;
                    }
                    let id = self.active.unwrap_or(0);
                    self.push_tab(id);
                    self.notice(
                        "info",
                        if was {
                            "Bookmark removed"
                        } else {
                            "Bookmarked"
                        },
                    );
                }
            }
            M::RemoveBookmark { url } => {
                self.profile.db.remove_bookmark(&url)?;
                if let Some(tab) = self.active_tab_mut()
                    && tab.url == url
                {
                    tab.bookmarked = false;
                }
                self.push_tabs();
            }
            M::RequestBookmarks => {
                let items = self
                    .profile
                    .db
                    .bookmarks()?
                    .into_iter()
                    .map(|b| BookmarkView {
                        id: b.id,
                        title: b.title,
                        url: b.url,
                        folder: b.folder,
                    })
                    .collect();
                self.reply(source, &ShellEvent::Bookmarks { items });
            }
            M::RequestHistory { query } => {
                let rows = match query.as_deref().map(str::trim) {
                    Some(q) if !q.is_empty() => self.profile.db.search_history(q, 300)?,
                    _ => self.profile.db.recent_history(300)?,
                };
                let items = rows
                    .into_iter()
                    .map(|h| HistoryView {
                        id: h.id,
                        title: h.title,
                        url: h.url,
                        visit_count: h.visit_count,
                        last_visit: h.last_visit,
                    })
                    .collect();
                self.reply(source, &ShellEvent::History { items });
            }
            M::DeleteHistoryEntry { id } => self.profile.db.delete_history_entry(id)?,
            M::ClearHistory { since } => {
                let n = self.profile.db.clear_history(since)?;
                self.notice("info", format!("Cleared {n} entries"));
            }

            // ---- blocking ----
            M::SetBlocking { enabled } => {
                self.blocker.set_enabled(enabled);
                self.profile.settings.blocking_enabled = enabled;
                let _ = self.profile.save_settings();
                self.push_shield();
                self.notice(
                    "info",
                    if enabled {
                        "Blocking on"
                    } else {
                        "Blocking off"
                    },
                );
            }
            M::SetSiteBlocking { host, enabled } => {
                if host.is_empty() {
                    return Ok(());
                }
                if enabled {
                    self.blocker.unallowlist(&host);
                    self.profile.settings.allowlist.retain(|h| h != &host);
                } else {
                    self.blocker.allowlist(&host);
                    if !self.profile.settings.allowlist.contains(&host) {
                        self.profile.settings.allowlist.push(host.clone());
                    }
                }
                let _ = self.profile.save_settings();
                self.push_shield();
                // The change only takes effect for requests made from now on.
                if let Some(tab) = self.active_tab() {
                    let _ = tab.webview.reload();
                }
            }
            M::SetFilterList { id, enabled } => {
                let lists = &mut self.profile.settings.enabled_lists;
                if enabled {
                    if !lists.contains(&id) {
                        lists.push(id);
                    }
                } else {
                    lists.retain(|l| l != &id);
                }
                let _ = self.profile.save_settings();
                self.refresh_filters(false);
            }
            M::UpdateFilterLists { force } => self.refresh_filters(force),
            M::AddCustomFilters { rules } => {
                let ids = self.profile.settings.enabled_lists.clone();
                let blocker = Arc::clone(&self.blocker);
                let added = rules.lines().filter(|l| !l.trim().is_empty()).count();
                for line in rules.lines().map(str::trim).filter(|l| !l.is_empty()) {
                    self.profile.settings.custom_filters.push(line.to_string());
                }
                let _ = self.profile.save_settings();
                let proxy = self.proxy.clone();
                std::thread::spawn(move || {
                    let _ = blocker.add_custom_rules(&rules, &ids);
                    let _ = proxy.send_event(UserEvent::Notice {
                        level: "info".into(),
                        text: format!("Added {added} filter rules"),
                    });
                });
            }
            M::RequestShieldState => self.push_shield(),

            // ---- cosmetic filtering ----
            M::PageBlocked { count } => {
                if let Source::Tab(id) = source {
                    let delta = {
                        let tab = self.tabs.iter_mut().find(|t| t.id == id);
                        match tab {
                            // The page reports a running total, so take the
                            // difference rather than adding it twice.
                            Some(t) => {
                                let d = (count as u64).saturating_sub(t.blocked);
                                t.blocked = count as u64;
                                d
                            }
                            None => 0,
                        }
                    };
                    self.total_blocked += delta;
                    self.push_tab(id);
                }
            }
            M::PageReady { url, title } => {
                if let Source::Tab(id) = source {
                    if let Some(t) = self.tab_mut(id) {
                        t.url = url.clone();
                        if !title.is_empty() {
                            t.title = title.clone();
                        }
                        t.loading = false;
                    }
                    if !self.private {
                        let _ = self.profile.db.record_visit(&url, &title);
                    }
                    self.apply_cosmetics(id, &url);
                    self.push_tab(id);
                    self.push_nav_state();
                }
            }

            // ---- settings ----
            M::RequestSettings => self.push_settings(source),
            M::SetSetting { key, value } => self.set_setting(&key, value)?,

            // ---- window ----
            M::NewWindow { private } => {
                // One window per process keeps the first version honest; a
                // second window is a second process, which also means a crash
                // in one cannot take the other down.
                self.spawn_window(private);
            }
            M::ChromeHeight { px } => self.set_chrome_height(px),
            M::OpenDownloads => {
                let items = self
                    .profile
                    .db
                    .downloads(200)?
                    .into_iter()
                    .map(|d| DownloadView {
                        id: d.id,
                        url: d.url,
                        path: d.path,
                        bytes: d.bytes,
                        total: d.total,
                        state: d.state,
                    })
                    .collect();
                self.reply(source, &ShellEvent::Downloads { items });
            }

            // ---- shortcuts forwarded from a content page ----
            M::Shortcut { action } => self.handle_shortcut(&action)?,
        }
        Ok(())
    }

    fn handle_shortcut(&mut self, action: &str) -> Result<()> {
        use UiMessage as M;
        let msg = match action {
            "newTab" => M::NewTab {
                url: None,
                background: false,
            },
            "closeTab" => match self.active {
                Some(id) => M::CloseTab { id },
                None => return Ok(()),
            },
            "reload" => M::Reload { hard: false },
            "back" => M::Back,
            "forward" => M::Forward,
            "home" => M::Home,
            "bookmark" => M::ToggleBookmark,
            "print" => M::Print,
            "devtools" => M::ToggleDevtools,
            "fullscreen" => M::ToggleFullscreen,
            "zoomIn" => M::ZoomIn,
            "zoomOut" => M::ZoomOut,
            "zoomReset" => M::ZoomReset,
            "newWindow" => M::NewWindow { private: false },
            "newPrivateWindow" => M::NewWindow { private: true },
            "reopenTab" => M::ReopenClosedTab,
            "history" => M::NewTab {
                url: Some("lightbrowser://history".into()),
                background: false,
            },
            "bookmarks" => M::NewTab {
                url: Some("lightbrowser://bookmarks".into()),
                background: false,
            },
            "downloads" => M::NewTab {
                url: Some("lightbrowser://downloads".into()),
                background: false,
            },
            "focusOmnibox" => {
                let _ = self
                    .chrome
                    .evaluate_script("document.getElementById('omnibox').focus()");
                let _ = self.chrome.focus();
                return Ok(());
            }
            other => {
                // Ctrl+1..9 selects the nth tab; Ctrl+9 is the last one, as in
                // Chrome and Firefox.
                if let Some(n) = other
                    .strip_prefix("selectTab")
                    .and_then(|d| d.parse::<usize>().ok())
                {
                    let index = if n == 9 {
                        self.tabs.len().saturating_sub(1)
                    } else {
                        n - 1
                    };
                    if let Some(tab) = self.tabs.get(index) {
                        let id = tab.id;
                        self.select_tab(id)?;
                    }
                }
                return Ok(());
            }
        };
        self.handle_ui(Source::Chrome, msg)
    }

    /// Hand a page the element-hiding rules that apply to it.
    fn apply_cosmetics(&self, tab: u32, url: &str) {
        if !url.starts_with("http") {
            return;
        }
        let cosmetics = self.blocker.cosmetics_for(url);
        let hide: Vec<String> = cosmetics.hide_selectors.iter().cloned().collect();
        let patterns: Vec<String> = if self.blocker.is_enabled() {
            inject::IN_PAGE_PATTERNS
                .iter()
                .map(|s| s.to_string())
                .collect()
        } else {
            Vec::new()
        };
        if hide.is_empty() && patterns.is_empty() && cosmetics.injected_script.is_empty() {
            return;
        }
        let script = inject::apply_rules_script(&hide, &patterns, &cosmetics.injected_script);
        if let Some(t) = self.tabs.iter().find(|t| t.id == tab) {
            let _ = t.webview.evaluate_script(&script);
        }
    }

    /// Omnibox suggestions: history and bookmarks first, then the search the
    /// text would run, then the URL it would resolve to.
    fn suggestions(&self, query: &str) -> Vec<Suggestion> {
        let q = query.trim();
        if q.is_empty() {
            return Vec::new();
        }
        let mut items = Vec::new();

        // What Enter would actually do, shown first so the behaviour is never
        // a surprise.
        let resolved = omnibox::resolve(q, &self.profile.settings);
        if resolved.starts_with("http") && omnibox::pretty(&resolved).starts_with(q) {
            items.push(Suggestion {
                kind: "url".into(),
                title: q.to_string(),
                url: resolved.clone(),
            });
        } else {
            items.push(Suggestion {
                kind: "search".into(),
                title: format!("Search for “{q}”"),
                url: resolved.clone(),
            });
        }

        if let Ok(rows) = self.profile.db.search_history(q, 8) {
            for h in rows {
                if h.url == resolved {
                    continue;
                }
                items.push(Suggestion {
                    kind: "history".into(),
                    title: if h.title.is_empty() {
                        h.url.clone()
                    } else {
                        h.title
                    },
                    url: h.url,
                });
            }
        }

        if let Ok(marks) = self.profile.db.bookmarks() {
            let needle = q.to_lowercase();
            for b in marks.into_iter().filter(|b| {
                b.title.to_lowercase().contains(&needle) || b.url.to_lowercase().contains(&needle)
            }) {
                if items.iter().any(|s| s.url == b.url) {
                    continue;
                }
                items.push(Suggestion {
                    kind: "bookmark".into(),
                    title: if b.title.is_empty() {
                        b.url.clone()
                    } else {
                        b.title
                    },
                    url: b.url,
                });
            }
        }

        items.truncate(10);
        items
    }

    /// Download and rebuild filter lists on a worker thread: parsing several
    /// hundred thousand rules must never block a frame.
    fn refresh_filters(&self, force: bool) {
        let blocker = Arc::clone(&self.blocker);
        let ids = self.profile.settings.enabled_lists.clone();
        let proxy = self.proxy.clone();
        std::thread::spawn(move || {
            let fetched = blocker.refresh_lists(&ids, force).unwrap_or_else(|e| {
                tracing::warn!(error = %e, "filter refresh failed");
                0
            });
            let _ = proxy.send_event(UserEvent::FiltersUpdated { fetched });
        });
    }

    fn set_setting(&mut self, key: &str, value: serde_json::Value) -> Result<()> {
        // Round-trip through JSON so one code path covers every field and the
        // types stay checked by serde rather than by hand.
        let mut json = serde_json::to_value(&self.profile.settings)?;
        if let Some(obj) = json.as_object_mut() {
            if !obj.contains_key(key) {
                tracing::warn!(key, "unknown setting ignored");
                return Ok(());
            }
            obj.insert(key.to_string(), value);
        }
        match serde_json::from_value::<Settings>(json) {
            Ok(next) => {
                let theme_changed = next.theme != self.profile.settings.theme;
                let lists_changed = next.enabled_lists != self.profile.settings.enabled_lists;
                self.profile.settings = next;
                self.profile.save_settings()?;
                if theme_changed {
                    self.apply_theme();
                }
                if lists_changed {
                    self.refresh_filters(false);
                }
                self.push_settings(Source::Chrome);
                Ok(())
            }
            Err(e) => {
                tracing::warn!(key, error = %e, "rejected setting value");
                self.notice("error", format!("Could not change {key}"));
                Ok(())
            }
        }
    }

    /// Start another LightBrowser process for a new window.
    fn spawn_window(&self, private: bool) {
        let Ok(exe) = std::env::current_exe() else {
            self.notice("error", "Could not open a new window");
            return;
        };
        let mut cmd = std::process::Command::new(exe);
        if private {
            cmd.arg("--private");
        }
        match cmd.spawn() {
            Ok(_) => {}
            Err(e) => {
                tracing::warn!(error = %e, "could not spawn a new window");
                self.notice("error", "Could not open a new window");
            }
        }
    }

    pub fn has_tabs(&self) -> bool {
        !self.tabs.is_empty()
    }
}
