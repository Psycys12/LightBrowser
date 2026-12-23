//! LightBrowser — a small, fast, cross-platform browser.
//!
//! The binary wires five things together and then gets out of the way:
//!
//! 1. the **profile** (settings, history, bookmarks) from `lb-store`;
//! 2. the **filter engine** from `lb-adblock`, built from cached lists;
//! 3. the **filtering proxy** from `lb-proxy`, on a Tokio runtime of its own;
//! 4. the **window and tabs** from `app`, on the main thread, where every
//!    platform requires its UI to live;
//! 5. the **event loop**, which is the only place `App` is ever mutated.

// On Windows, a GUI subsystem binary: no console window flashes up on launch.
#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

mod app;
mod inject;
mod ipc;
mod omnibox;
mod protocol;

use std::sync::Arc;

use anyhow::{Context, Result};
use app::{App, UserEvent};
use lb_adblock::Blocker;
use lb_store::Profile;
use tao::{
    event::{Event, StartCause, WindowEvent},
    event_loop::{ControlFlow, EventLoopBuilder},
};

fn main() -> Result<()> {
    init_tracing();

    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        print_help();
        return Ok(());
    }
    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("lightbrowser {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }

    let private = args.iter().any(|a| a == "--private" || a == "-p");
    let initial_url = args.iter().find(|a| !a.starts_with('-')).cloned();

    // ---- profile ----
    let dir = Profile::default_dir()?;
    let profile = if private {
        Profile::open_private(&dir)?
    } else {
        Profile::open(&dir)?
    };
    tracing::info!(dir = %profile.dir.display(), private, "profile open");

    // ---- blocking ----
    let blocker = Arc::new(
        Blocker::from_cache(profile.filter_cache_dir(), &profile.settings.enabled_lists)
            .context("building the filter engine")?,
    );
    blocker.set_enabled(profile.settings.blocking_enabled);
    for host in &profile.settings.allowlist {
        blocker.allowlist(host);
    }

    // ---- proxy, on its own runtime ----
    // A multi-thread runtime, and never the UI thread: a slow origin server
    // must not be able to stall a repaint.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .thread_name("lb-net")
        .build()
        .context("starting the network runtime")?;

    // tao panics deep inside GTK if there is no display. Checking first turns
    // an unreadable Rust backtrace into one line the user can act on.
    #[cfg(target_os = "linux")]
    if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
        anyhow::bail!(
            "no display found: LightBrowser needs a graphical session \
             (DISPLAY or WAYLAND_DISPLAY must be set)"
        );
    }

    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy_handle = event_loop.create_proxy();

    // Blocked-request notifications travel from the proxy's threads into the
    // event loop, which is the only owner of the counters.
    let (block_tx, mut block_rx) = tokio::sync::mpsc::unbounded_channel::<lb_proxy::BlockEvent>();
    {
        let proxy_handle = proxy_handle.clone();
        runtime.spawn(async move {
            while block_rx.recv().await.is_some() {
                let _ = proxy_handle.send_event(UserEvent::Blocked);
            }
        });
    }

    let proxy_addr = match runtime.block_on(lb_proxy::start(Arc::clone(&blocker), Some(block_tx))) {
        Ok(handle) => Some(handle.addr),
        Err(e) => {
            // Losing the proxy costs network-layer blocking, not the browser:
            // cosmetic filtering and the in-page hooks still run.
            tracing::error!(error = %e, "filtering proxy could not start; blocking is reduced");
            None
        }
    };

    // ---- window ----
    let mut app = App::new(
        &event_loop,
        proxy_handle.clone(),
        profile,
        Arc::clone(&blocker),
        proxy_addr,
    )?;

    // First run, or no cached lists: fetch them in the background so the
    // window appears immediately either way.
    {
        let blocker = Arc::clone(&blocker);
        let proxy_handle = proxy_handle.clone();
        let ids = enabled_list_ids(&dir);
        std::thread::spawn(move || {
            let fetched = blocker.refresh_lists(&ids, false).unwrap_or(0);
            if fetched > 0 {
                let _ = proxy_handle.send_event(UserEvent::FiltersUpdated { fetched });
            }
        });
    }

    let mut opened = false;

    event_loop.run(move |event, _target, control_flow| {
        *control_flow = ControlFlow::Wait;

        match event {
            Event::NewEvents(StartCause::Init) => {
                // Open the first tab only once the loop is running: on some
                // platforms a child webview created before this point is not
                // attached to the window yet.
                if !opened {
                    opened = true;
                    let restored = app.restore_session().unwrap_or(0);
                    if restored == 0 {
                        let url = initial_url
                            .clone()
                            .map(|u| omnibox::resolve(&u, &Default::default()))
                            .unwrap_or_else(|| "lightbrowser://newtab".to_string());
                        if let Err(e) = app.open_tab(&url, false) {
                            tracing::error!(error = %e, "could not open the first tab");
                            *control_flow = ControlFlow::Exit;
                        }
                    }
                }
            }

            Event::UserEvent(user_event) => {
                if let Err(e) = app.handle(user_event) {
                    if e.to_string() == "__lb_quit" {
                        app.shutdown();
                        *control_flow = ControlFlow::Exit;
                    } else {
                        tracing::warn!(error = %e, "handling an event failed");
                    }
                }
            }

            Event::WindowEvent { event, .. } => match event {
                WindowEvent::CloseRequested => {
                    app.shutdown();
                    *control_flow = ControlFlow::Exit;
                }
                WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => app.relayout(),
                WindowEvent::Moved(_) => {}
                _ => {}
            },

            Event::LoopDestroyed => app.shutdown(),

            _ => {}
        }

        if !app.has_tabs() && opened {
            app.shutdown();
            *control_flow = ControlFlow::Exit;
        }
    });
}

/// Read just the enabled-list ids without holding the profile open, for the
/// background refresh started before the event loop runs.
fn enabled_list_ids(dir: &std::path::Path) -> Vec<String> {
    lb_store::Settings::load(&dir.join("settings.json")).enabled_lists
}

fn init_tracing() {
    use tracing_subscriber::{EnvFilter, fmt};
    let filter = EnvFilter::try_from_env("LIGHTBROWSER_LOG")
        .unwrap_or_else(|_| EnvFilter::new("lb_shell=info,lb_proxy=info,lb_adblock=info,warn"));
    fmt().with_env_filter(filter).with_target(true).init();
}

fn print_help() {
    println!(
        "\
lightbrowser {version}
A small, fast browser with ad and tracker blocking built in.

USAGE:
    lightbrowser [OPTIONS] [URL]

OPTIONS:
    -p, --private     Open a private window; nothing is written to disk
    -h, --help        Show this help
    -V, --version     Show the version

ENVIRONMENT:
    LIGHTBROWSER_PROFILE   Use this directory for the profile
    LIGHTBROWSER_LOG       Log filter, e.g. lb_proxy=debug
",
        version = env!("CARGO_PKG_VERSION")
    );
}
