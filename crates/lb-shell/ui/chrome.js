/* LightBrowser chrome UI.
 *
 * This page owns no browsing state of its own: Rust is the single source of
 * truth and pushes `ShellEvent`s in through `window.__lb.dispatch`. The UI's
 * only job is to render what it is told and post intents back. That split is
 * why a tab can never show a title that belongs to a different page.
 */
'use strict';

const $  = (id) => document.getElementById(id);
const send = (msg) => {
  try { window.ipc.postMessage(JSON.stringify(msg)); }
  catch (e) { console.error('ipc failed', e); }
};

const state = {
  tabs: [],
  active: null,
  suggestions: [],
  highlight: -1,
  /** The user is typing: don't let a navigation event overwrite the box. */
  editing: false,
  zoom: 1,
  shield: { enabled: true, siteEnabled: true, host: '', pageBlocked: 0, totalBlocked: 0, lists: [] },
};

/* ---------------- rendering ---------------- */

const tabsEl = $('tabs');

function renderTabs() {
  // Reuse existing nodes keyed by id so that the browser keeps the element
  // identity: re-creating them would restart the loading spinner on every
  // keystroke of a page title.
  const seen = new Set();

  for (const tab of state.tabs) {
    seen.add(tab.id);
    let el = tabsEl.querySelector(`[data-id="${tab.id}"]`);
    if (!el) {
      el = document.createElement('button');
      el.className = 'tab';
      el.dataset.id = tab.id;
      el.setAttribute('role', 'tab');
      el.innerHTML =
        '<span class="fav"></span>' +
        '<span class="title"></span>' +
        '<span class="shield-dot"></span>' +
        '<span class="close" role="button" aria-label="Close tab">' +
        '<svg viewBox="0 0 10 10"><path d="M1 1l8 8M9 1L1 9"/></svg></span>';
      tabsEl.appendChild(el);
    }
    const title = tab.title || hostOf(tab.url) || 'New tab';
    el.querySelector('.title').textContent = title;
    el.title = title + (tab.url ? '\n' + tab.url : '');
    el.setAttribute('aria-selected', String(tab.id === state.active));
    el.classList.toggle('loading', !!tab.loading);
    el.classList.toggle('private', !!tab.private);
    el.classList.toggle('has-blocks', tab.blockedCount > 0);
    el.querySelector('.shield-dot').textContent = tab.blockedCount > 999 ? '999+' : tab.blockedCount;
  }

  for (const el of [...tabsEl.children]) {
    if (!seen.has(Number(el.dataset.id))) el.remove();
  }
  // Keep DOM order in step with the model after a reorder.
  state.tabs.forEach((tab, i) => {
    const el = tabsEl.querySelector(`[data-id="${tab.id}"]`);
    if (el && tabsEl.children[i] !== el) tabsEl.insertBefore(el, tabsEl.children[i]);
  });
}

function activeTab() {
  return state.tabs.find((t) => t.id === state.active) || null;
}

function renderToolbar() {
  const tab = activeTab();
  document.body.classList.toggle('loading', !!(tab && tab.loading));
  $('bookmark').classList.toggle('on', !!(tab && tab.bookmarked));
  if (tab && !state.editing) setOmniValue(tab.url);
}

function setOmniValue(url) {
  const box = $('omnibox');
  const scheme = $('scheme');
  if (!url || url === 'about:blank') {
    box.value = '';
    scheme.className = 'scheme';
    return;
  }
  if (url.startsWith('lightbrowser://')) {
    box.value = url.replace('lightbrowser://', '');
    scheme.className = 'scheme internal';
    return;
  }
  // Show the URL without the scheme, the way every current browser does, but
  // keep the real value for copying by restoring it on focus.
  box.value = url.replace(/^https?:\/\//, '');
  box.dataset.full = url;
  scheme.className = 'scheme ' + (url.startsWith('https://') ? 'secure' : 'insecure');
}

function renderShield() {
  const s = state.shield;
  const btn = $('shield');
  btn.classList.toggle('off', !s.enabled || !s.siteEnabled);
  const count = $('shield-count');
  count.textContent = s.pageBlocked > 999 ? '999+' : s.pageBlocked;
  count.hidden = s.pageBlocked === 0;
  $('shield-host').textContent = s.host || 'this site';
  $('count-page').textContent = s.pageBlocked.toLocaleString();
  $('count-total').textContent = s.totalBlocked.toLocaleString();
  $('site-toggle').checked = s.siteEnabled;
  $('global-toggle').checked = s.enabled;
}

function renderSuggestions() {
  const list = $('suggest');
  list.textContent = '';
  if (!state.suggestions.length) {
    list.hidden = true;
    $('omnibox').setAttribute('aria-expanded', 'false');
    return;
  }
  state.suggestions.forEach((s, i) => {
    const li = document.createElement('li');
    li.setAttribute('role', 'option');
    li.setAttribute('aria-selected', String(i === state.highlight));
    li.dataset.index = i;

    const kind = document.createElement('span');
    kind.className = 's-kind';
    kind.textContent = s.kind;

    const title = document.createElement('span');
    title.className = 's-title';
    title.textContent = s.title;

    const url = document.createElement('span');
    url.className = 's-url';
    url.textContent = s.url;

    li.append(kind, title, url);
    list.appendChild(li);
  });
  list.hidden = false;
  $('omnibox').setAttribute('aria-expanded', 'true');
}

function hostOf(url) {
  try { return new URL(url).host; } catch { return ''; }
}

function toast(text, level) {
  const el = document.createElement('div');
  el.className = 'toast' + (level === 'error' ? ' error' : '');
  el.textContent = text;
  $('toasts').appendChild(el);
  setTimeout(() => el.remove(), 3200);
}

/* ---------------- events from Rust ---------------- */

window.__lb = {
  dispatch(ev) {
    switch (ev.type) {
      case 'tabs':
        state.tabs = ev.tabs;
        state.active = ev.active;
        renderTabs();
        renderToolbar();
        break;

      case 'tabUpdated': {
        const i = state.tabs.findIndex((t) => t.id === ev.tab.id);
        if (i >= 0) state.tabs[i] = ev.tab; else state.tabs.push(ev.tab);
        renderTabs();
        renderToolbar();
        break;
      }

      case 'navState': {
        $('back').disabled = !ev.canGoBack;
        $('forward').disabled = !ev.canGoForward;
        if (ev.id === state.active && !state.editing) setOmniValue(ev.url);
        document.body.classList.toggle('loading', ev.loading);
        break;
      }

      case 'suggestions':
        // Discard answers for a query the user has already typed past.
        if (ev.query !== $('omnibox').value.trim()) break;
        state.suggestions = ev.items;
        state.highlight = -1;
        renderSuggestions();
        break;

      case 'shield':
        state.shield = {
          enabled: ev.enabled, siteEnabled: ev.siteEnabled, host: ev.host,
          pageBlocked: ev.pageBlocked, totalBlocked: ev.totalBlocked, lists: ev.lists,
        };
        renderShield();
        break;

      case 'settings':
        if (ev.json && ev.json.theme) {
          document.documentElement.dataset.theme =
            ev.json.theme === 'system' ? '' : ev.json.theme;
        }
        break;

      case 'notice':
        toast(ev.text, ev.level);
        break;

      case 'filterUpdateProgress':
        if (ev.done) toast(ev.fetched ? `Updated ${ev.fetched} filter lists` : 'Filter lists are up to date');
        break;
    }
  },
};

/* ---------------- user input ---------------- */

// Tab strip: one listener for the whole strip rather than per-tab handlers.
tabsEl.addEventListener('click', (e) => {
  const tab = e.target.closest('.tab');
  if (!tab) return;
  const id = Number(tab.dataset.id);
  if (e.target.closest('.close')) send({ type: 'closeTab', id });
  else send({ type: 'selectTab', id });
});

// Middle-click closes, as everywhere else.
tabsEl.addEventListener('auxclick', (e) => {
  if (e.button !== 1) return;
  const tab = e.target.closest('.tab');
  if (tab) {
    e.preventDefault();
    send({ type: 'closeTab', id: Number(tab.dataset.id) });
  }
});

$('newtab').onclick  = () => send({ type: 'newTab' });
$('back').onclick    = () => send({ type: 'back' });
$('forward').onclick = () => send({ type: 'forward' });
$('home').onclick    = () => send({ type: 'home' });
$('reload').onclick  = () => {
  const tab = activeTab();
  send(tab && tab.loading ? { type: 'stop' } : { type: 'reload', hard: false });
};
$('bookmark').onclick = () => send({ type: 'toggleBookmark' });

// ---- omnibox ----

const omni = $('omnibox');
let suggestTimer = null;

omni.addEventListener('focus', () => {
  state.editing = true;
  if (omni.dataset.full) omni.value = omni.dataset.full;  // reveal the real URL
  omni.select();
});

omni.addEventListener('blur', () => {
  state.editing = false;
  state.suggestions = [];
  renderSuggestions();
  renderToolbar();
});

omni.addEventListener('input', () => {
  const q = omni.value.trim();
  clearTimeout(suggestTimer);
  if (!q) { state.suggestions = []; renderSuggestions(); return; }
  // Debounced: each keystroke would otherwise run a LIKE query over history.
  suggestTimer = setTimeout(() => send({ type: 'suggest', query: q }), 70);
});

omni.addEventListener('keydown', (e) => {
  const n = state.suggestions.length;
  if (e.key === 'ArrowDown' && n) {
    e.preventDefault();
    state.highlight = (state.highlight + 1) % n;
    renderSuggestions();
  } else if (e.key === 'ArrowUp' && n) {
    e.preventDefault();
    state.highlight = (state.highlight - 1 + n) % n;
    renderSuggestions();
  } else if (e.key === 'Enter') {
    const pick = state.highlight >= 0 ? state.suggestions[state.highlight] : null;
    send({ type: 'navigate', input: pick ? pick.url : omni.value });
    state.suggestions = [];
    renderSuggestions();
    omni.blur();
  } else if (e.key === 'Escape') {
    renderToolbar();
    omni.blur();
  }
});

$('suggest').addEventListener('mousedown', (e) => {
  // mousedown, not click: blur would clear the list first.
  const li = e.target.closest('li');
  if (!li) return;
  e.preventDefault();
  send({ type: 'navigate', input: state.suggestions[Number(li.dataset.index)].url });
  state.suggestions = [];
  renderSuggestions();
  omni.blur();
});

// ---- panels ----

function togglePanel(panel, button) {
  const open = panel.hidden;
  closePanels();
  panel.hidden = !open;
  button.setAttribute('aria-expanded', String(open));
}

function closePanels() {
  for (const p of ['shield-panel', 'menu-panel']) $(p).hidden = true;
  for (const b of ['shield', 'menu']) $(b).setAttribute('aria-expanded', 'false');
}

$('shield').onclick = (e) => {
  e.stopPropagation();
  send({ type: 'requestShieldState' });
  togglePanel($('shield-panel'), $('shield'));
};

$('menu').onclick = (e) => {
  e.stopPropagation();
  togglePanel($('menu-panel'), $('menu'));
};

document.addEventListener('click', (e) => {
  if (!e.target.closest('.panel') && !e.target.closest('#shield') && !e.target.closest('#menu')) {
    closePanels();
  }
});

$('site-toggle').onchange = (e) =>
  send({ type: 'setSiteBlocking', host: state.shield.host, enabled: e.target.checked });

$('global-toggle').onchange = (e) =>
  send({ type: 'setBlocking', enabled: e.target.checked });

$('update-lists').onclick = () => {
  toast('Updating filter lists…');
  send({ type: 'updateFilterLists', force: true });
};

$('open-filter-settings').onclick = () => {
  closePanels();
  send({ type: 'newTab', url: 'lightbrowser://settings#filters' });
};

$('menu-panel').addEventListener('click', (e) => {
  const btn = e.target.closest('[data-act]');
  if (!btn) return;
  const act = btn.dataset.act;
  const page = { bookmarks: 'bookmarks', history: 'history', downloads: 'downloads', settings: 'settings' }[act];
  if (page) {
    closePanels();
    send({ type: 'newTab', url: `lightbrowser://${page}` });
    return;
  }
  switch (act) {
    case 'newTab':     send({ type: 'newTab' }); break;
    case 'newWindow':  send({ type: 'newWindow', private: false }); break;
    case 'newPrivate': send({ type: 'newWindow', private: true }); break;
    case 'zoomIn':     send({ type: 'zoomIn' });  state.zoom = Math.min(5, state.zoom * 1.1); break;
    case 'zoomOut':    send({ type: 'zoomOut' }); state.zoom = Math.max(0.25, state.zoom / 1.1); break;
    case 'print':      send({ type: 'print' }); break;
    case 'devtools':   send({ type: 'toggleDevtools' }); break;
  }
  $('zoom-level').textContent = Math.round(state.zoom * 100) + '%';
  if (!['zoomIn', 'zoomOut'].includes(act)) closePanels();
});

/* ---------------- keyboard ----------------
 * Only shortcuts the chrome itself owns. Anything that must work while a page
 * has focus is bound to a real accelerator in Rust, because key events in the
 * content webview never reach this document.
 */
document.addEventListener('keydown', (e) => {
  const mod = e.ctrlKey || e.metaKey;
  if (mod && e.key === 'l') { e.preventDefault(); omni.focus(); }
  else if (e.key === 'Escape') closePanels();
});

/* Report our height so Rust can lay the content webview out directly below. */
function reportHeight() {
  const h = $('strip').offsetHeight + document.querySelector('.toolbar').offsetHeight;
  send({ type: 'chromeHeight', px: h });
}
new ResizeObserver(reportHeight).observe(document.body);

window.addEventListener('DOMContentLoaded', () => {
  reportHeight();
  send({ type: 'requestSettings' });
  send({ type: 'requestShieldState' });
});
