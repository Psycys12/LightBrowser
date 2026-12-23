//! Scripts injected into every content page at document start.
//!
//! The proxy blocks at the socket, but it cannot see paths inside HTTPS. These
//! scripts close that gap from inside the page: they hide what loaded anyway
//! (cosmetic filters) and stop same-host ad requests that the proxy had to wave
//! through because the hostname itself is legitimate.

/// Runs before any page script. Must be defensive: pages are hostile, and
/// anything we leave on `window` is reachable by them.
pub const CONTENT_RUNTIME: &str = r#"
(function () {
  'use strict';
  if (window.__lbContent) return;

  // Keep private references before the page can patch the prototypes.
  const _fetch = window.fetch;
  const _XHROpen = XMLHttpRequest.prototype.open;
  const _defineProperty = Object.defineProperty;
  const _postMessage = (window.ipc && window.ipc.postMessage)
    ? window.ipc.postMessage.bind(window.ipc)
    : null;

  let blockedCount = 0;
  let patterns = [];     // substrings that mark an ad/tracker request
  let hideSelectors = [];

  const send = (msg) => { if (_postMessage) { try { _postMessage(JSON.stringify(msg)); } catch (_) {} } };

  const matchesBlocked = (url) => {
    if (typeof url !== 'string' || !url) return false;
    for (let i = 0; i < patterns.length; i++) {
      if (url.indexOf(patterns[i]) !== -1) return true;
    }
    return false;
  };

  const note = (url) => {
    blockedCount++;
    send({ type: 'pageBlocked', url: String(url).slice(0, 2000), count: blockedCount });
  };

  // ---- network hooks -------------------------------------------------

  window.fetch = function (input, init) {
    const url = (typeof input === 'string') ? input
              : (input && input.url) ? input.url : '';
    if (matchesBlocked(url)) {
      note(url);
      // Resolve rather than reject: a rejected fetch often takes the page's
      // own rendering down with it.
      return Promise.resolve(new Response('', { status: 204, statusText: 'Blocked by LightBrowser' }));
    }
    return _fetch.apply(this, arguments);
  };

  XMLHttpRequest.prototype.open = function (method, url) {
    if (matchesBlocked(url)) {
      note(url);
      arguments[1] = 'data:text/plain,';
    }
    return _XHROpen.apply(this, arguments);
  };

  if (typeof navigator.sendBeacon === 'function') {
    const _beacon = navigator.sendBeacon.bind(navigator);
    navigator.sendBeacon = function (url, data) {
      if (matchesBlocked(url)) { note(url); return true; }   // pretend success
      return _beacon(url, data);
    };
  }

  // ---- cosmetic filtering --------------------------------------------

  const styleEl = () => {
    let el = document.getElementById('__lb_cosmetic');
    if (!el) {
      el = document.createElement('style');
      el.id = '__lb_cosmetic';
      (document.head || document.documentElement).appendChild(el);
    }
    return el;
  };

  const applyHiding = () => {
    if (!hideSelectors.length || !document.documentElement) return;
    // One rule for all selectors: far cheaper than per-node work, and it
    // applies to nodes added later without any observer.
    styleEl().textContent = hideSelectors.join(',') + '{display:none!important}';
  };

  // Elements injected before our style element exists still get caught, because
  // CSS applies retroactively once the rule lands.
  const onReady = (fn) => {
    if (document.readyState === 'loading') {
      document.addEventListener('DOMContentLoaded', fn, { once: true });
    } else { fn(); }
  };

  // ---- the handle the shell talks to ---------------------------------

  _defineProperty(window, '__lbContent', {
    value: Object.freeze({
      /** Called by the shell once per navigation with this page's rules. */
      applyRules(rules) {
        try {
          if (Array.isArray(rules.hide)) hideSelectors = rules.hide;
          if (Array.isArray(rules.patterns)) patterns = rules.patterns;
          onReady(applyHiding);
          applyHiding();
          if (rules.script) {
            // Scriptlets run in the page's own world, as the filter authors
            // intend (they patch page globals).
            try { (0, eval)(rules.script); } catch (_) {}
          }
        } catch (_) {}
      },
      stats() { return { blocked: blockedCount }; }
    }),
    writable: false,
    configurable: false,
    enumerable: false
  });

  // ---- keyboard ------------------------------------------------------

  // Key events inside a content page never reach the chrome document, and the
  // three platforms disagree about menu accelerators. Forwarding the combos we
  // care about over IPC is the one approach that behaves the same everywhere.
  const COMBOS = {
    't': 'newTab', 'w': 'closeTab', 'r': 'reload', 'l': 'focusOmnibox',
    'd': 'bookmark', 'n': 'newWindow', 'j': 'downloads', 'h': 'history',
    'p': 'print', '=': 'zoomIn', '+': 'zoomIn', '-': 'zoomOut', '0': 'zoomReset',
  };

  window.addEventListener('keydown', (e) => {
    const mod = e.ctrlKey || e.metaKey;
    let action = null;

    if (mod && e.shiftKey && (e.key === 'N' || e.key === 'n')) action = 'newPrivateWindow';
    else if (mod && e.shiftKey && (e.key === 'T' || e.key === 't')) action = 'reopenTab';
    else if (mod && e.shiftKey && (e.key === 'O' || e.key === 'o')) action = 'bookmarks';
    else if (mod && !e.shiftKey && COMBOS[e.key]) action = COMBOS[e.key];
    else if (mod && e.key >= '1' && e.key <= '9') action = 'selectTab' + e.key;
    else if (e.key === 'F5') action = 'reload';
    else if (e.key === 'F12') action = 'devtools';
    else if (e.key === 'F11') action = 'fullscreen';
    else if (e.altKey && e.key === 'ArrowLeft') action = 'back';
    else if (e.altKey && e.key === 'ArrowRight') action = 'forward';
    else if (e.altKey && e.key === 'Home') action = 'home';

    if (action) {
      // Let the page keep combos it genuinely uses for editing (Ctrl+C, …);
      // only the ones we claim are swallowed.
      e.preventDefault();
      e.stopPropagation();
      send({ type: 'shortcut', action });
    }
  }, true);

  // ---- quality-of-life -----------------------------------------------

  // Tell the shell about the page as soon as it is usable, so the toolbar
  // stops showing a stale title.
  onReady(() => {
    send({ type: 'pageReady', url: location.href, title: document.title });
  });
})();
"#;

/// Build the one-shot call that hands a page its rules.
pub fn apply_rules_script(hide: &[String], patterns: &[String], scriptlets: &str) -> String {
    let payload = serde_json::json!({
        "hide": hide,
        "patterns": patterns,
        "script": scriptlets,
    });
    let json = serde_json::to_string(&payload).unwrap_or_else(|_| "{}".into());
    format!(
        "window.__lbContent && window.__lbContent.applyRules(JSON.parse({}))",
        serde_json::to_string(&json).unwrap_or_else(|_| "\"{}\"".into())
    )
}

/// Hostname fragments we ask the in-page hooks to stop. The proxy already
/// blocks these at the socket for plain HTTP and for whole hosts over HTTPS;
/// this catches path-level requests inside an HTTPS page, where the proxy is
/// blind.
pub const IN_PAGE_PATTERNS: &[&str] = &[
    "/pagead/",
    "/adsid/",
    "googlesyndication.com",
    "doubleclick.net",
    "google-analytics.com/collect",
    "googletagmanager.com/gtm.js",
    "/analytics.js",
    "/gtag/js",
    "/collect?v=",
    "/track?",
    "/pixel?",
    "/beacon?",
    "facebook.com/tr",
    "/ads/ga-audiences",
    "scorecardresearch.com/b",
];
