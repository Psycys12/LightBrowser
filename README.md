# LightBrowser

A small, fast browser written in Rust, with ad and tracker blocking built in.
Runs on Linux, Windows and macOS from one codebase.

## What it is

LightBrowser is a **browser shell**: the window, tabs, omnibox, history,
bookmarks, downloads, settings and blocking are all Rust, and page rendering
comes from the webview the operating system already ships —
WebKitGTK on Linux, WebView2 on Windows, WKWebView on macOS.

That choice is deliberate. A rendering engine written from scratch (HTML
parsing, CSS cascade, layout, a JavaScript VM) is a decade of work before the
first real site renders correctly; Servo has been at it since 2012. Using the
system engine means **full modern web compatibility on day one**, a binary
8.5 MB instead of 200 MB, and no bundled copy of Chromium to update. The
engine sits behind one boundary (`crates/lb-shell/src/app.rs`), so swapping in
Servo later is a change to one crate, not a rewrite.

## Features

| | |
|---|---|
| Tabs | Open, close, reorder, duplicate, reopen closed (`Ctrl+Shift+T`), `Ctrl+1`–`9` |
| Omnibox | URL/search detection, history and bookmark autocomplete, 5 search engines |
| Blocking | EasyList, EasyPrivacy, uBlock Origin lists, network-level + cosmetic |
| Privacy | Private windows, DNT/GPC headers, per-site allowlist |
| Browsing | Back/forward, reload, stop, home, zoom, print, find, devtools, fullscreen |
| Data | History with search, bookmarks, downloads, session restore |
| Platform | One binary per OS, native webview, no Electron, no bundled Chromium |

## Ad blocking

Two layers, both driven by the same filter lists, parsed by Brave's
[`adblock`](https://crates.io/crates/adblock) engine (the one shipping in Brave).

**1. Network layer.** A loopback HTTP proxy (`crates/lb-proxy`) that the
webview is pointed at. Blocked requests never open a socket, so blocking saves
bandwidth and battery, not just screen space. Plain HTTP is filtered on the
full URL; HTTPS is filtered on the hostname from the `CONNECT` line.

LightBrowser does **not** man-in-the-middle TLS. Forging certificates is
exactly the posture a browser exists to prevent, so paths inside an HTTPS
request stay invisible to the proxy by design.

**2. Page layer.** A content script (`crates/lb-shell/src/inject.rs`) injected
before any page script runs. It applies cosmetic filters (element hiding),
runs filter-list scriptlets, and hooks `fetch`, `XMLHttpRequest` and
`sendBeacon` to catch the path-level requests the proxy cannot see inside
HTTPS.

Blocking is on by default, with a per-site switch in the shield panel and a
master switch in settings.

## Building

### Linux

```sh
./scripts/setup-linux.sh     # WebKitGTK + GTK development headers
cargo build --release
./target/release/lightbrowser
```

### Windows

Needs two things:

1. [Rust](https://rustup.rs) — the `x86_64-pc-windows-msvc` default toolchain.
2. **C build tools**, for the bundled SQLite: either
   [Visual Studio Build Tools](https://visualstudio.microsoft.com/visual-cpp-build-tools/)
   with the "Desktop development with C++" workload, or
   `winget install Microsoft.VisualStudio.2022.BuildTools`.

The [WebView2 runtime](https://developer.microsoft.com/microsoft-edge/webview2/)
is already on Windows 10 1803+ and all of Windows 11.

```powershell
git clone <this repo>; cd LightBrowser
cargo build --release
.\target\release\lightbrowser.exe
```

#### Cross-compiling from Linux

Possible but not the easy path: SQLite needs a C compiler targeting Windows.

```sh
sudo apt install mingw-w64
rustup target add x86_64-pc-windows-gnu
cargo build --release --target x86_64-pc-windows-gnu
```

The GNU target is less exercised than MSVC for WebView2; building on Windows
itself, or letting the `windows-latest` CI job do it, is more reliable.

### macOS

Nothing to install — WKWebView is part of the system.

```sh
cargo build --release
./target/release/lightbrowser
```

> On macOS, `wry` exposes no proxy hook for WKWebView, so network-layer
> blocking is unavailable there; cosmetic filtering and the in-page hooks still
> run. See "Known limitations".

## Tests

```sh
cargo test --workspace                                    # 22 tests, no network
cargo test -p lb-adblock --test live_lists -- --ignored   # downloads the real lists
```

The live test is the one that proves blocking works: it fetches all six default
lists (~4.6 MB), then asserts that real ad URLs are blocked and that Wikipedia,
jsDelivr and Google Fonts are not.

## Layout

```
crates/
  lb-adblock/   filter lists, network decisions, cosmetic rules
  lb-proxy/     the loopback filtering proxy
  lb-store/     settings (JSON) + history/bookmarks/downloads (SQLite)
  lb-shell/     window, tabs, omnibox, UI, event loop
    ui/         the browser's own interface, compiled into the binary
```

### How state flows

`wry` callbacks fire from inside the webview, and `tao`/`wry` are
main-thread-only. So **no callback touches application state directly** — each
one posts a `UserEvent` through the event loop proxy, and the loop applies it
with exclusive access. Reentrancy bugs (a title-changed callback arriving while
a tab is being closed) are ruled out by construction rather than by locking.

The UI layer owns no browsing state: Rust is the single source of truth and
pushes `ShellEvent`s into the chrome webview. That is why a tab can never show
a title belonging to a different page.

## Configuration

Settings live in `settings.json` in the profile directory:

- Linux — `~/.local/share/lightbrowser/`
- macOS — `~/Library/Application Support/org.LightBrowser.LightBrowser/`
- Windows — `%APPDATA%\LightBrowser\LightBrowser\data\`

Override with `LIGHTBROWSER_PROFILE=/path`. Logging: `LIGHTBROWSER_LOG=lb_proxy=debug`.

## Keyboard shortcuts

`Ctrl+T` new tab · `Ctrl+W` close tab · `Ctrl+Shift+T` reopen · `Ctrl+1`–`9`
select · `Ctrl+L` omnibox · `Ctrl+R`/`F5` reload · `Alt+←`/`Alt+→` back/forward
· `Ctrl+D` bookmark · `Ctrl+H` history · `Ctrl+J` downloads · `Ctrl+N` window ·
`Ctrl+Shift+N` private window · `Ctrl+P` print · `Ctrl+±/0` zoom · `F11`
fullscreen · `F12` devtools. On macOS, `Cmd` in place of `Ctrl`.

## Known limitations

- **macOS network blocking.** No proxy hook in `wry` for WKWebView. The page
  layer still blocks. Fixing it properly means `WKContentRuleList`, which the
  `adblock` crate can already target via `FilterSet::into_content_blocking`.
- **HTTPS path rules.** Not enforced at the network layer, by design (see
  above). The in-page hooks cover the common cases.
- **One window per process.** A second window is a second process. It keeps
  this version honest and means a crash in one window cannot take the other
  down; a shared-state multi-window mode is a later change.
- **No extensions.** The system webviews have no extension API in common.
- **Favicons** are not fetched yet; tabs show a placeholder.
- **Third-party cookies** cannot be blocked: `wry` exposes no cookie policy on
  any of the three webviews. There is deliberately no setting for it rather
  than a switch that does nothing.

## Licence

MPL-2.0.
