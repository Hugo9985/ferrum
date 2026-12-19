//! Ferrum — a lightweight, hardened browser shell.
//!
//! The UI and all policy live in memory-safe Rust; web content is rendered by
//! the platform WebView (WebKitGTK, WebView2, WKWebView) in its own sandboxed
//! processes and reaches the network only through Ferrum's filtering proxy.
#![forbid(unsafe_code)]
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod adblock;
mod browser;
mod config;
mod content_scripts;
mod downloads;
mod net;
mod security;
mod shortcuts;
mod state;
mod storage;
mod ui;

use std::process::ExitCode;
use std::sync::{Arc, RwLock};

use anyhow::{Context, Result};
use tao::event_loop::{ControlFlow, EventLoopBuilder};

use crate::adblock::{FilterEngine, LIST_MAX_AGE};
use crate::browser::{App, Job, UserEvent, spawn_workers};
use crate::config::{Paths, Settings};
use crate::downloads::DownloadList;
use crate::net::{NetPolicy, ProxyServer, Resolver};
use crate::storage::Storage;
use crate::ui::Shared;

fn main() -> ExitCode {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();
    // A GUI build has no console, so a fatal error must be shown and kept on
    // disk or the window would just vanish. Panics abort in release builds;
    // the hook runs before the abort.
    std::panic::set_hook(Box::new(|info| report_fatal(&format!("internal error: {info}"))));
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            report_fatal(&format!("{e:#}"));
            ExitCode::FAILURE
        }
    }
}

/// Logs a fatal error, appends it to `crash.log` in the profile folder and,
/// on Windows, shows it in a message box.
fn report_fatal(message: &str) {
    log::error!("{message}");
    eprintln!("ferrum: {message}");
    let log_path = directories::ProjectDirs::from("org", "Ferrum", "Ferrum").map(|d| d.data_dir().join("crash.log"));
    if let Some(path) = &log_path {
        use std::io::Write;
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or_default();
        let _ = path.parent().map(std::fs::create_dir_all);
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(f, "[{stamp}] ferrum {}: {message}", env!("CARGO_PKG_VERSION"));
        }
    }
    #[cfg(windows)]
    {
        let mut text = format!("Ferrum could not start.\n\n{message}");
        if let Some(path) = &log_path {
            text.push_str(&format!("\n\nDetails saved to:\n{}", path.display()));
        }
        let _ = rfd::MessageDialog::new()
            .set_level(rfd::MessageLevel::Error)
            .set_title("Ferrum")
            .set_description(text)
            .set_buttons(rfd::MessageButtons::Ok)
            .show();
    }
}

fn run() -> Result<()> {
    // One crypto provider (ring) for Ferrum's own TLS clients (filter lists,
    // DoH, HTTPS probes). Page traffic uses the WebView's TLS stack. ring is
    // chosen over aws-lc because it builds without CMake/NASM on every target;
    // rustls flags it deprecated only for lacking post-quantum key exchange.
    #[allow(deprecated)]
    rustls::crypto::ring::default_provider()
        .install_default()
        .map_err(|_| anyhow::anyhow!("a TLS crypto provider was already installed"))?;
    let paths = Paths::discover()?;
    let settings = Settings::load(&paths.settings);
    let storage = Arc::new(Storage::open(&paths.database).context("open profile database")?);

    let filter = Arc::new(FilterEngine::new(&paths.filters));
    let resolver = Resolver::new(settings.doh.clone(), settings.doh_strict);
    let policy = Arc::new(NetPolicy::new(filter, resolver, settings.block_trackers, settings.https_only));
    policy.set_shield_exceptions(storage.shield_exceptions().unwrap_or_default());
    let proxy = ProxyServer::start(Arc::clone(&policy))?;

    let downloads = Arc::new(DownloadList::new(&paths.quarantine, &paths.downloads));
    let update_lists = settings.auto_update_filters
        && policy.filter.lists_age().map(|a| a > LIST_MAX_AGE).unwrap_or(true);
    let shared = Arc::new(Shared {
        settings: RwLock::new(settings),
        storage,
        downloads,
        policy: Arc::clone(&policy),
    });

    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let events = event_loop.create_proxy();
    {
        let notify = events.clone();
        policy.set_notifier(Box::new(move || {
            let _ = notify.send_event(UserEvent::ShieldChanged);
        }));
    }

    let (job_tx, job_rx) = crossbeam_channel::bounded::<Job>(256);
    spawn_workers(2, job_rx, events.clone(), Arc::clone(&shared), proxy.port)?;
    // Build the full filter engine off the UI thread.
    let _ = job_tx.send(Job::LoadFilters { then_update: update_lists });

    let mut app = App::new(shared, paths, proxy.port, events, job_tx);
    let initial_url = std::env::args().nth(1).and_then(|a| {
        url::Url::parse(&a)
            .ok()
            .filter(|u| u.scheme() == "https" || u.scheme() == "http")
            .map(String::from)
    });
    app.open_window(&event_loop, false, initial_url)?;

    event_loop.run(move |event, target, control_flow| {
        if *control_flow == ControlFlow::Exit {
            return;
        }
        app.handle(event, target, control_flow);
    })
}
