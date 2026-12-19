//! Windows, web views and the application controller.
//!
//! Threading model: every `WebView` lives on the main (UI) thread. Engine
//! callbacks never touch application state directly — they post a
//! [`UserEvent`] to the event loop (a move, no copies of payloads), and the
//! controller handles it. Background work (HTTPS probes, filter-list
//! downloads) runs on a small worker pool fed by a `crossbeam` channel.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use crossbeam_channel::Sender;
use serde_json::json;
use tao::dpi::{LogicalPosition, LogicalSize};
use tao::event::{Event, StartCause, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopProxy, EventLoopWindowTarget};
use tao::window::{ResizeDirection, Window, WindowBuilder, WindowId};
use url::Url;
use wry::{
    NewWindowResponse, PageLoadEvent, PermissionResponse, ProxyConfig, ProxyEndpoint, Rect,
    WebContext, WebView, WebViewBuilder,
};

#[cfg(target_os = "linux")]
use gtk::prelude::*;
#[cfg(target_os = "linux")]
use tao::platform::unix::WindowExtUnix;
#[cfg(target_os = "linux")]
use wry::WebViewBuilderExtUnix;
#[cfg(windows)]
use wry::WebViewBuilderExtWindows;

use crate::config::{APP_NAME, Paths, Settings, Theme};
use crate::content_scripts;
use crate::security::{
    self, ChromeMsg, ContentMsg, DownloadAction, KeyCombo, MainFrameAction, NavCheck, PageName,
    PopupKind, PrefChange, Resolved, WindowAction,
};
use crate::shortcuts::{Action, match_shortcut};
use crate::state::{TabId, TabManager, is_blank_page};
use crate::ui::{self, Shared, chrome_height};

const ZOOM_STEPS: [f64; 14] = [0.3, 0.5, 0.67, 0.8, 0.9, 1.0, 1.1, 1.2, 1.33, 1.5, 1.7, 2.0, 2.4, 3.0];
const RESIZE_BORDER: f64 = 4.0;
const SUSPEND_CHECK: Duration = Duration::from_secs(30);
const PROGRESS_TICK: Duration = Duration::from_millis(500);
const SHIELD_REFRESH: Duration = Duration::from_millis(300);
const MAX_PERMITS_PER_TAB: usize = 32;
const KEY_RATE_LIMIT: u32 = 30;
const POPUP_LIMIT: u32 = 3;
const POPUP_WINDOW: Duration = Duration::from_secs(10);

// ---------------------------------------------------------------------------
// Events and jobs
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IpcSource {
    Chrome,
    Overlay,
    Sidebar,
    Content(TabId),
}

#[derive(Debug)]
pub enum UserEvent {
    Ipc { win: WindowId, source: IpcSource, body: String, origin: String },
    PageLoad { win: WindowId, tab: TabId, finished: bool, url: String },
    TitleChanged { win: WindowId, tab: TabId, title: String },
    NewWindowRequest { win: WindowId, tab: TabId, url: String },
    DownloadsChanged,
    Readerable { win: WindowId, tab: TabId, yes: bool },
    ProbeResult { win: WindowId, tab: TabId, https: Url, http: Url, ok: bool },
    FiltersUpdated(std::result::Result<usize, String>),
    ShieldChanged,
}

pub enum Job {
    Probe { win: WindowId, tab: TabId, https: Url, http: Url },
    LoadFilters { then_update: bool },
    UpdateFilters,
}

/// Internal URLs Rust itself loaded into each tab. The navigation gate only
/// lets a content view reach an internal page that is on this list.
#[derive(Default)]
pub struct Permits(Mutex<HashMap<TabId, Vec<String>>>);

impl Permits {
    fn grant(&self, tab: TabId, url: &str) {
        if let Ok(mut m) = self.0.lock() {
            let v = m.entry(tab).or_default();
            if !v.iter().any(|p| p == url) {
                if v.len() >= MAX_PERMITS_PER_TAB {
                    v.remove(0);
                }
                v.push(url.to_owned());
            }
        }
    }

    fn find(&self, tab: TabId, url: &str) -> Option<String> {
        self.0.lock().ok().and_then(|m| {
            m.get(&tab)
                .and_then(|v| v.iter().find(|p| security::same_internal_resource(p, url)).cloned())
        })
    }

    fn forget(&self, tab: TabId) {
        if let Ok(mut m) = self.0.lock() {
            m.remove(&tab);
        }
    }
}

// ---------------------------------------------------------------------------
// Windows
// ---------------------------------------------------------------------------

struct Overlay {
    view: WebView,
    ready: bool,
    kind: Option<PopupKind>,
    rect: (f64, f64, f64, f64),
    extra: serde_json::Value,
}

struct BrowserWindow {
    window: Window,
    #[cfg(target_os = "linux")]
    fixed: gtk::Fixed,
    private: bool,
    custom_titlebar: bool,
    chrome: WebView,
    chrome_ready: bool,
    tabs: TabManager,
    views: HashMap<TabId, WebView>,
    overlay: Option<Overlay>,
    overlay_stale: bool,
    sidebar: Option<WebView>,
    suggestions: Vec<serde_json::Value>,
    last_query: String,
    readerable: HashSet<TabId>,
    reader_on: HashSet<TabId>,
    key_window: (Instant, u32),
}

// ---------------------------------------------------------------------------
// Application
// ---------------------------------------------------------------------------

pub struct App {
    shared: Arc<Shared>,
    paths: Paths,
    proxy_port: u16,
    events: EventLoopProxy<UserEvent>,
    jobs: Sender<Job>,
    windows: HashMap<WindowId, BrowserWindow>,
    context: WebContext,
    permits: Arc<Permits>,
    view_seq: u64,
    shield_refresh_at: Option<Instant>,
    next_suspend_check: Instant,
    theme_stamp: u64,
    /// Autoplay as set when Ferrum started (see `view_autoplay`).
    startup_autoplay: bool,
}

fn rect(x: f64, y: f64, w: f64, h: f64) -> Rect {
    Rect {
        position: LogicalPosition::new(x, y).into(),
        size: LogicalSize::new(w.max(1.0), h.max(1.0)).into(),
    }
}

fn platform() -> &'static str {
    if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(windows) {
        "windows"
    } else {
        "linux"
    }
}

fn host_of(url: &str) -> Option<String> {
    Url::parse(url).ok().and_then(|u| u.host_str().map(str::to_owned))
}

fn js_call(func: &str, arg: &serde_json::Value) -> String {
    // serde_json output is a valid JS expression; U+2028/9 are legal in
    // string literals since ES2019.
    format!("{func}({arg})")
}

impl App {
    pub fn new(
        shared: Arc<Shared>,
        paths: Paths,
        proxy_port: u16,
        events: EventLoopProxy<UserEvent>,
        jobs: Sender<Job>,
    ) -> Self {
        let context = WebContext::new(Some(paths.webdata.clone()));
        let startup_autoplay = shared.settings.read().map(|s| s.autoplay).unwrap_or_default();
        Self {
            shared,
            paths,
            proxy_port,
            events,
            jobs,
            windows: HashMap::new(),
            context,
            permits: Arc::new(Permits::default()),
            view_seq: 0,
            shield_refresh_at: None,
            next_suspend_check: Instant::now() + SUSPEND_CHECK,
            theme_stamp: 0,
            startup_autoplay,
        }
    }

    fn settings(&self) -> Settings {
        self.shared.settings.read().map(|s| s.clone()).unwrap_or_default()
    }

    /// Autoplay for a new view. On Windows every view shares one WebView2
    /// browser process whose launch arguments (autoplay among them) must be
    /// identical for all views, or WebView2 refuses to create the view
    /// (ERROR_INVALID_STATE). There a change applies after a restart.
    fn view_autoplay(&self) -> bool {
        if cfg!(windows) { self.startup_autoplay } else { self.settings().autoplay }
    }

    fn next_view_id(&mut self, private: bool, kind: &str) -> String {
        self.view_seq = self.view_seq.wrapping_add(1);
        ui::view_id(private, kind, self.view_seq)
    }

    fn build_view(builder: WebViewBuilder<'_>, w: &BrowserWindow) -> Result<WebView> {
        #[cfg(target_os = "linux")]
        {
            let v = builder.build_gtk(&w.fixed).context("create web view")?;
            w.fixed.show_all();
            Ok(v)
        }
        #[cfg(not(target_os = "linux"))]
        {
            builder.build_as_child(&w.window).context("create web view")
        }
    }

    // ----------------------------------------------------------- windows

    pub fn open_window(&mut self, target: &EventLoopWindowTarget<UserEvent>, private: bool, url: Option<String>) -> Result<WindowId> {
        let settings = self.settings();
        let custom_titlebar = !settings.use_system_titlebar && !cfg!(target_os = "macos");
        let title = if private { format!("{APP_NAME} Private Browsing") } else { APP_NAME.to_owned() };
        #[allow(unused_mut)]
        let mut wb = WindowBuilder::new()
            .with_title(title)
            .with_inner_size(LogicalSize::new(1280.0, 820.0))
            .with_min_inner_size(LogicalSize::new(520.0, 320.0))
            .with_decorations(!custom_titlebar);
        #[cfg(target_os = "macos")]
        {
            use tao::platform::macos::WindowBuilderExtMacOS;
            wb = wb.with_titlebar_transparent(true).with_fullsize_content_view(true).with_title_hidden(true);
        }
        #[cfg(windows)]
        {
            use tao::platform::windows::WindowBuilderExtWindows;
            wb = wb.with_undecorated_shadow(true);
        }
        let window = wb.build(target).context("create window")?;

        #[cfg(target_os = "linux")]
        let fixed = {
            let fixed = gtk::Fixed::new();
            let vbox = window.default_vbox().ok_or_else(|| anyhow::anyhow!("window has no GTK container"))?;
            vbox.pack_start(&fixed, true, true, 0);
            vbox.show_all();
            fixed
        };

        let win_id = window.id();
        let chrome_id = self.next_view_id(private, "chrome");
        let ch = chrome_height(settings.show_bookmarks_bar);
        let width = window.inner_size().to_logical::<f64>(window.scale_factor()).width;
        let chrome_bounds = rect(0.0, 0.0, width, ch);
        let events = self.events.clone();
        let chrome_builder = base_builder(&self.shared, self.proxy_port, self.view_autoplay(), Some(&mut self.context), private, &chrome_id, chrome_bounds)
            .with_url(security::internal_url("chrome/index.html"))
            .with_initialization_script(crate::shortcuts::KEY_FORWARDER_JS)
            .with_background_color(settings.theme.frame_rgba())
            .with_hotkeys_zoom(false)
            .with_navigation_handler(|url| security::is_chrome_origin(&url))
            .with_new_window_req_handler(|_, _| NewWindowResponse::Deny)
            .with_download_started_handler(|_, _| false)
            .with_ipc_handler(move |req: wry::http::Request<String>| {
                let origin = req.uri().to_string();
                let _ = events.send_event(UserEvent::Ipc { win: win_id, source: IpcSource::Chrome, body: req.into_body(), origin });
            });

        // Build the chrome view against a temporary window record.
        #[cfg(target_os = "linux")]
        let chrome = chrome_builder.build_gtk(&fixed).context("create chrome view")?;
        #[cfg(not(target_os = "linux"))]
        let chrome = chrome_builder.build_as_child(&window).context("create chrome view")?;

        let bw = BrowserWindow {
            window,
            #[cfg(target_os = "linux")]
            fixed,
            private,
            custom_titlebar,
            chrome,
            chrome_ready: false,
            tabs: TabManager::new(),
            views: HashMap::new(),
            overlay: None,
            overlay_stale: false,
            sidebar: None,
            suggestions: Vec::new(),
            last_query: String::new(),
            readerable: HashSet::new(),
            reader_on: HashSet::new(),
            key_window: (Instant::now(), 0),
        };
        self.windows.insert(win_id, bw);
        let start = url.unwrap_or_else(|| self.home_url(private, &settings));
        self.new_tab(win_id, Some(start), true, false)?;
        self.layout(win_id);
        Ok(win_id)
    }

    fn home_url(&self, private: bool, settings: &Settings) -> String {
        if private {
            security::page_url(PageName::Privatebrowsing)
        } else if settings.homepage == "about:home" {
            security::page_url(PageName::Home)
        } else if settings.homepage == "about:blank" {
            "about:blank".to_owned()
        } else {
            settings.homepage.clone()
        }
    }

    fn newtab_url(&self, private: bool) -> String {
        security::page_url(if private { PageName::Privatebrowsing } else { PageName::Home })
    }

    fn close_window(&mut self, win: WindowId, control_flow: &mut ControlFlow) {
        if let Some(w) = self.windows.remove(&win) {
            for id in w.tabs.ids() {
                self.permits.forget(id);
            }
            let was_private = w.private;
            drop(w);
            if was_private && !self.windows.values().any(|w| w.private) {
                self.shared.downloads.purge_private();
            }
        }
        if self.windows.is_empty() {
            *control_flow = ControlFlow::Exit;
        }
        self.sync_policy_hosts();
    }

    fn content_rect(&self, w: &BrowserWindow, settings: &Settings) -> (f64, f64, f64, f64, f64) {
        let size = w.window.inner_size().to_logical::<f64>(w.window.scale_factor());
        let border = if w.custom_titlebar && !w.window.is_maximized() { RESIZE_BORDER } else { 0.0 };
        let ch = chrome_height(settings.show_bookmarks_bar);
        let side = if w.sidebar.is_some() { ui::SIDEBAR_WIDTH } else { 0.0 };
        let x = border + side;
        let width = (size.width - 2.0 * border - side).max(1.0);
        let height = (size.height - ch - border).max(1.0);
        (x, ch, width, height, border)
    }

    fn layout(&mut self, win: WindowId) {
        let settings = self.settings();
        let Some(w) = self.windows.get(&win) else { return };
        let size = w.window.inner_size().to_logical::<f64>(w.window.scale_factor());
        let (x, y, cw, chh, border) = self.content_rect(w, &settings);
        let ch = chrome_height(settings.show_bookmarks_bar);
        let _ = w.chrome.set_bounds(rect(border, 0.0, size.width - 2.0 * border, ch));
        if let Some(sb) = &w.sidebar {
            let _ = sb.set_bounds(rect(border, y, ui::SIDEBAR_WIDTH, chh));
        }
        let active = w.tabs.active_id();
        for (id, v) in &w.views {
            let _ = v.set_bounds(rect(x, y, cw, chh));
            let _ = v.set_visible(Some(*id) == active);
        }
        if let Some(o) = &w.overlay {
            if o.kind.is_some() {
                let (ox, oy, ow, oh) = clamp_popup(o.rect, size.width, size.height);
                let _ = o.view.set_bounds(rect(ox, oy, ow, oh));
            }
        }
    }

    // -------------------------------------------------------------- tabs

    fn new_tab(&mut self, win: WindowId, url: Option<String>, activate: bool, next_to_active: bool) -> Result<Option<TabId>> {
        let private = self.windows.get(&win).map(|w| w.private).unwrap_or(false);
        let url = url.unwrap_or_else(|| self.newtab_url(private));
        let Some(w) = self.windows.get_mut(&win) else { return Ok(None) };
        let Some(id) = w.tabs.open(url, next_to_active, activate) else {
            return Ok(None);
        };
        if activate {
            self.activate(win, id)?;
        }
        self.push_state(win);
        Ok(Some(id))
    }

    /// Make `tab` the visible tab, creating its view lazily.
    fn activate(&mut self, win: WindowId, tab: TabId) -> Result<()> {
        let needs_view = {
            let Some(w) = self.windows.get_mut(&win) else { return Ok(()) };
            w.tabs.select(tab);
            !w.views.contains_key(&tab)
        };
        if needs_view {
            self.create_view(win, tab)?;
        }
        let settings = self.settings();
        if let Some(w) = self.windows.get(&win) {
            let (x, y, cw, ch, _) = self.content_rect(w, &settings);
            for (id, v) in &w.views {
                if *id == tab {
                    let _ = v.set_bounds(rect(x, y, cw, ch));
                    let _ = v.set_visible(true);
                } else {
                    let _ = v.set_visible(false);
                }
            }
            if let Some(t) = w.tabs.get(tab) {
                let title = if t.title.is_empty() { APP_NAME.to_owned() } else { format!("{} — {APP_NAME}", t.title) };
                w.window.set_title(&title);
            }
        }
        self.sync_policy_hosts();
        Ok(())
    }

    fn create_view(&mut self, win: WindowId, tab: TabId) -> Result<()> {
        let settings = self.settings();
        let (private, url, bounds, zoom) = {
            let Some(w) = self.windows.get(&win) else { return Ok(()) };
            let Some(t) = w.tabs.get(tab) else { return Ok(()) };
            let (x, y, cw, ch, _) = self.content_rect(w, &settings);
            let url = if t.url.is_empty() { "about:blank".to_owned() } else { t.url.clone() };
            (w.private, url, rect(x, y, cw, ch), t.zoom)
        };
        if security::is_internal_url(&url) {
            self.permits.grant(tab, &url);
        }
        let id = self.next_view_id(private, "tab");
        let events = self.events.clone();
        let ev_title = self.events.clone();
        let ev_load = self.events.clone();
        let ev_new = self.events.clone();
        let ev_dl = self.events.clone();
        let ev_dl2 = self.events.clone();
        let permits = Arc::clone(&self.permits);
        let downloads = Arc::clone(&self.shared.downloads);
        let downloads2 = Arc::clone(&self.shared.downloads);
        let mut builder = base_builder(&self.shared, self.proxy_port, self.view_autoplay(), Some(&mut self.context), private, &id, bounds)
            .with_url(url)
            .with_initialization_script(content_scripts::init_script(settings.strip_tracking_params))
            .with_hotkeys_zoom(true)
            .with_back_forward_navigation_gestures(true)
            .with_background_color(settings.theme.page_rgba())
            .with_navigation_handler(move |url| {
                let permit = permits.find(tab, &url);
                match security::check_navigation(&url, permit.as_deref()) {
                    NavCheck::Allow => true,
                    NavCheck::Block(reason) => {
                        // May be a sub-frame, so no page is shown; just refuse.
                        log::info!("blocked navigation ({reason}): {}", security::truncate(&url, 200));
                        false
                    }
                }
            })
            .with_new_window_req_handler(move |url, _features| {
                let _ = ev_new.send_event(UserEvent::NewWindowRequest { win, tab, url });
                NewWindowResponse::Deny
            })
            .with_document_title_changed_handler(move |title| {
                let _ = ev_title.send_event(UserEvent::TitleChanged { win, tab, title });
            })
            .with_on_page_load_handler(move |event, url| {
                let finished = matches!(event, PageLoadEvent::Finished);
                let _ = ev_load.send_event(UserEvent::PageLoad { win, tab, finished, url });
            })
            .with_ipc_handler(move |req: wry::http::Request<String>| {
                let origin = req.uri().to_string();
                let _ = events.send_event(UserEvent::Ipc { win, source: IpcSource::Content(tab), body: req.into_body(), origin });
            })
            .with_download_started_handler(move |url, path| {
                let scheme_ok = Url::parse(&url)
                    .map(|u| matches!(u.scheme(), "https" | "http" | "blob" | "data"))
                    .unwrap_or(false);
                if !scheme_ok {
                    return false;
                }
                let suggested = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(str::to_owned)
                    .or_else(|| Url::parse(&url).ok().and_then(|u| u.path_segments().and_then(|mut s| s.next_back().map(str::to_owned))))
                    .unwrap_or_default();
                match downloads.start(&url, &suggested, private) {
                    Some((_, q)) => {
                        *path = q;
                        let _ = ev_dl.send_event(UserEvent::DownloadsChanged);
                        true
                    }
                    None => false,
                }
            })
            .with_download_completed_handler(move |_url, path, success| {
                downloads2.finished(path.as_deref(), success);
                let _ = ev_dl2.send_event(UserEvent::DownloadsChanged);
            });
        if !settings.javascript {
            builder = builder.with_javascript_disabled();
        }
        let view = {
            let Some(w) = self.windows.get(&win) else { return Ok(()) };
            Self::build_view(builder, w)?
        };
        if (zoom - 1.0).abs() > f64::EPSILON {
            let _ = view.zoom(zoom);
        }
        if let Some(w) = self.windows.get_mut(&win) {
            if let Some(t) = w.tabs.get_mut(tab) {
                t.live = true;
                t.loading = true;
            }
            w.views.insert(tab, view);
            if w.overlay.is_some() {
                // Newer child views stack above the overlay; rebuild it on next use.
                w.overlay_stale = true;
            }
        }
        Ok(())
    }

    fn close_tab(&mut self, win: WindowId, tab: TabId, control_flow: &mut ControlFlow) {
        let next = {
            let Some(w) = self.windows.get_mut(&win) else { return };
            w.views.remove(&tab);
            w.readerable.remove(&tab);
            w.reader_on.remove(&tab);
            w.tabs.close(tab);
            w.tabs.active_id()
        };
        self.permits.forget(tab);
        match next {
            Some(n) => {
                if let Err(e) = self.activate(win, n) {
                    log::error!("activate tab: {e:#}");
                }
                self.push_state(win);
            }
            None => self.close_window(win, control_flow),
        }
    }

    fn active_tab(&self, win: WindowId) -> Option<TabId> {
        self.windows.get(&win).and_then(|w| w.tabs.active_id())
    }

    fn view(&self, win: WindowId, tab: TabId) -> Option<&WebView> {
        self.windows.get(&win).and_then(|w| w.views.get(&tab))
    }

    /// Load a URL in a tab (creating the view if the tab is active).
    fn load(&mut self, win: WindowId, tab: TabId, url: &str) {
        if security::is_internal_url(url) {
            self.permits.grant(tab, url);
        }
        let has_view = {
            let Some(w) = self.windows.get_mut(&win) else { return };
            if let Some(t) = w.tabs.get_mut(tab) {
                t.url = url.to_owned();
                t.loading = true;
            }
            w.reader_on.remove(&tab);
            w.views.contains_key(&tab)
        };
        if has_view {
            if let Some(v) = self.view(win, tab) {
                if let Err(e) = v.load_url(url) {
                    log::warn!("load_url failed: {e}");
                }
            }
        } else if self.active_tab(win) == Some(tab) {
            if let Err(e) = self.create_view(win, tab) {
                log::error!("create view: {e:#}");
            }
            self.layout(win);
        }
        self.push_state(win);
    }

    /// Navigate from untrusted text (omnibox, home-page search box).
    fn navigate_input(&mut self, win: WindowId, tab: TabId, input: &str) {
        let settings = self.settings();
        match security::resolve_input(input, settings.search_engine) {
            Resolved::Web(u) => self.navigate_web(win, tab, u),
            Resolved::Page(p) => {
                let private = self.windows.get(&win).map(|w| w.private).unwrap_or(false);
                let page = if p == PageName::Home && private { PageName::Privatebrowsing } else { p };
                self.load(win, tab, &security::page_url(page));
            }
            Resolved::Blank => self.load(win, tab, "about:blank"),
            Resolved::Blocked(code) => self.show_blocked(win, tab, input, code),
        }
    }

    fn navigate_web(&mut self, win: WindowId, tab: TabId, u: Url) {
        let settings = self.settings();
        let policy = Arc::clone(&self.shared.policy);
        match security::main_frame_action(u.as_str(), settings.https_only, |h| policy.is_https_exception(h), settings.strip_tracking_params) {
            MainFrameAction::UpgradeToHttps { https, http } => {
                if let Some(w) = self.windows.get_mut(&win) {
                    if let Some(t) = w.tabs.get_mut(tab) {
                        t.url = http.to_string();
                        t.loading = true;
                    }
                }
                let _ = self.jobs.send(Job::Probe { win, tab, https, http });
                self.push_state(win);
            }
            MainFrameAction::Strip(clean) => self.load(win, tab, clean.as_str()),
            MainFrameAction::Continue => self.load(win, tab, u.as_str()),
        }
    }

    fn show_blocked(&mut self, win: WindowId, tab: TabId, target: &str, code: &str) {
        let mut u = match Url::parse(&security::internal_url("blocked")) {
            Ok(u) => u,
            Err(_) => return,
        };
        u.query_pairs_mut()
            .append_pair("url", security::truncate(target, 2048))
            .append_pair("reason", code);
        self.load(win, tab, u.as_str());
    }

    fn open_page(&mut self, win: WindowId, page: PageName) {
        let url = security::page_url(page);
        let existing = self.windows.get(&win).and_then(|w| {
            w.tabs.tabs().iter().find(|t| security::same_internal_resource(&t.url, &url)).map(|t| t.id)
        });
        if let Some(id) = existing {
            if let Err(e) = self.activate(win, id) {
                log::error!("{e:#}");
            }
            if let Some(v) = self.view(win, id) {
                let _ = v.reload();
            }
            self.push_state(win);
            return;
        }
        let reuse = self.windows.get(&win).and_then(|w| w.tabs.active()).filter(|t| is_blank_page(&t.url)).map(|t| t.id);
        match reuse {
            Some(t) => self.load(win, t, &url),
            None => {
                if let Err(e) = self.new_tab(win, Some(url), true, true) {
                    log::error!("{e:#}");
                }
            }
        }
    }

    fn reload_internal_pages(&mut self, filter: impl Fn(&str) -> bool) {
        for w in self.windows.values() {
            for t in w.tabs.tabs() {
                if security::is_internal_url(&t.url) && filter(&t.url) {
                    if let Some(v) = w.views.get(&t.id) {
                        let _ = v.reload();
                    }
                }
            }
            if let Some(sb) = &w.sidebar {
                let _ = sb.reload();
            }
        }
    }

    fn sync_policy_hosts(&self) {
        let hosts: Vec<String> = self
            .windows
            .values()
            .flat_map(|w| w.tabs.tabs().iter().filter_map(|t| host_of(&t.url)))
            .collect();
        self.shared.policy.set_top_level_hosts(hosts.iter().map(String::as_str));
        let active_host = self
            .windows
            .values()
            .find(|w| w.window.is_focused())
            .or_else(|| self.windows.values().next())
            .and_then(|w| w.tabs.active())
            .and_then(|t| host_of(&t.url));
        self.shared.policy.set_active_host(active_host.as_deref());
    }

    // ------------------------------------------------------------- state

    fn chrome_state(&self, win: WindowId) -> Option<serde_json::Value> {
        let w = self.windows.get(&win)?;
        let settings = self.settings();
        let favicon_of = |url: &str| -> Option<String> {
            let u = Url::parse(url).ok()?;
            (u.scheme() == "https" && settings.load_favicons).then(|| u.host_str().map(str::to_owned)).flatten()
        };
        let internal_icon = |url: &str| -> Option<&'static str> {
            match security::internal_page_of(url)? {
                PageName::Preferences => Some("settings"),
                PageName::History => Some("history"),
                PageName::Downloads => Some("download"),
                PageName::Bookmarks => Some("bookmark"),
                PageName::Addons => Some("addons"),
                PageName::Protections => Some("shield"),
                PageName::Privatebrowsing => Some("private"),
                PageName::Home | PageName::About => Some("info"),
            }
        };
        let tabs: Vec<serde_json::Value> = w
            .tabs
            .tabs()
            .iter()
            .map(|t| {
                let display = security::display_url(&t.url).into_owned();
                let title = if !t.title.is_empty() {
                    t.title.clone()
                } else if is_blank_page(&t.url) {
                    if w.private { "New Private Tab".into() } else { "New Tab".into() }
                } else {
                    display.clone()
                };
                json!({
                    "id": t.id, "title": title, "url": display, "pinned": t.pinned,
                    "loading": t.loading, "favicon": favicon_of(&t.url), "icon": internal_icon(&t.url),
                })
            })
            .collect();
        let active = w.tabs.active();
        let url = active.map(|t| t.url.clone()).unwrap_or_default();
        let parsed = Url::parse(&url).ok();
        let security_kind = match parsed.as_ref().map(|u| u.scheme()) {
            _ if is_blank_page(&url) => "blank",
            _ if security::is_internal_url(&url) => "internal",
            Some("https") => "https",
            Some("http") => "http",
            _ => "blank",
        };
        let host = parsed.as_ref().and_then(|u| u.host_str().map(str::to_owned)).unwrap_or_default();
        let site = security::site_of(&host);
        let editable = security::display_url(&url).into_owned();
        let display = editable.strip_prefix("https://").map(|s| s.trim_end_matches('/').to_owned()).unwrap_or_else(|| editable.clone());
        let bookmarked = matches!(security_kind, "https" | "http") && self.shared.storage.is_bookmarked(&url).unwrap_or(false);
        let bookmarks: Vec<serde_json::Value> = self
            .shared
            .storage
            .bookmarks(60)
            .unwrap_or_default()
            .into_iter()
            .map(|b| json!({"id": b.id, "url": b.url, "title": b.title, "favicon": favicon_of(&b.url)}))
            .collect();
        let downloads = self.shared.downloads.snapshot(w.private);
        let dl_visible = !downloads.is_empty();
        let warning = downloads.iter().any(|d| d.dangerous && d.state == crate::downloads::DlState::AwaitingApproval);
        let active_id = active.map(|t| t.id);
        Some(json!({
            "app": APP_NAME,
            "platform": platform(),
            "private": w.private,
            "theme": if settings.theme == Theme::Light { "light" } else { "dark" },
            "system_titlebar": !w.custom_titlebar,
            "maximized": w.window.is_maximized(),
            "favicons": settings.load_favicons,
            "show_bookmarks": settings.show_bookmarks_bar,
            "sidebar": w.sidebar.is_some(),
            "can_reopen": w.tabs.has_closed(),
            "popup": w.overlay.as_ref().and_then(|o| o.kind).map(popup_kind_name),
            "tabs": tabs,
            "active": active_id,
            "nav": {
                "url": editable,
                "display": display,
                "host": host,
                "can_back": active.map(|t| t.can_back).unwrap_or(false),
                "can_forward": active.map(|t| t.can_forward).unwrap_or(false),
                "loading": active.map(|t| t.loading).unwrap_or(false),
                "security": security_kind,
                "bookmarked": bookmarked,
                "zoom": active.map(|t| t.zoom).unwrap_or(1.0),
                "blocked": self.shared.policy.blocked_for(&site),
                "shield": self.shared.policy.shield_enabled_for(&site) && settings.block_trackers,
                "readerable": active_id.map(|id| w.readerable.contains(&id)).unwrap_or(false),
                "reader": active_id.map(|id| w.reader_on.contains(&id)).unwrap_or(false),
            },
            "bookmarks": bookmarks,
            "downloads": {
                "visible": dl_visible,
                "active": self.shared.downloads.active_count(),
                "attention": self.shared.downloads.unseen().max(self.shared.downloads.awaiting_count()),
                "warning": warning,
                "items": downloads,
            },
        }))
    }

    fn push_state(&mut self, win: WindowId) {
        let Some(state) = self.chrome_state(win) else { return };
        let Some(w) = self.windows.get(&win) else { return };
        if w.chrome_ready {
            let _ = w.chrome.evaluate_script(&js_call("window.ferrum&&window.ferrum.update", &state));
        }
        if let Some(o) = &w.overlay {
            if o.ready {
                if let Some(kind) = o.kind {
                    if matches!(kind, PopupKind::Downloads | PopupKind::AllTabs | PopupKind::Shield) {
                        let _ = o.view.evaluate_script(&format!(
                            "window.ferrumPopup&&window.ferrumPopup.render({},{},{})",
                            json!(popup_kind_name(kind)),
                            state,
                            o.extra
                        ));
                    }
                }
            }
        }
    }

    fn push_all(&mut self) {
        let ids: Vec<WindowId> = self.windows.keys().copied().collect();
        for id in ids {
            self.push_state(id);
        }
    }

    // ------------------------------------------------------------ popups

    fn ensure_overlay(&mut self, win: WindowId) -> Result<()> {
        let (needs, private) = match self.windows.get(&win) {
            Some(w) => (w.overlay.is_none() || w.overlay_stale, w.private),
            None => return Ok(()),
        };
        if !needs {
            return Ok(());
        }
        if let Some(w) = self.windows.get_mut(&win) {
            w.overlay = None;
            w.overlay_stale = false;
        }
        let settings = self.settings();
        let id = self.next_view_id(private, "overlay");
        let events = self.events.clone();
        let builder = base_builder(&self.shared, self.proxy_port, self.view_autoplay(), Some(&mut self.context), private, &id, rect(0.0, 0.0, 10.0, 10.0))
            .with_url(security::internal_url("chrome/popup.html"))
            .with_initialization_script(crate::shortcuts::KEY_FORWARDER_JS)
            .with_visible(false)
            .with_focused(false)
            .with_transparent(true)
            .with_background_color(settings.theme.frame_rgba())
            .with_hotkeys_zoom(false)
            .with_navigation_handler(|url| security::is_chrome_origin(&url))
            .with_new_window_req_handler(|_, _| NewWindowResponse::Deny)
            .with_download_started_handler(|_, _| false)
            .with_ipc_handler(move |req: wry::http::Request<String>| {
                let origin = req.uri().to_string();
                let _ = events.send_event(UserEvent::Ipc { win, source: IpcSource::Overlay, body: req.into_body(), origin });
            });
        let view = {
            let Some(w) = self.windows.get(&win) else { return Ok(()) };
            Self::build_view(builder, w)?
        };
        let _ = view.set_visible(false);
        if let Some(w) = self.windows.get_mut(&win) {
            w.overlay = Some(Overlay { view, ready: false, kind: None, rect: (0.0, 0.0, 0.0, 0.0), extra: json!({}) });
        }
        Ok(())
    }

    fn open_popup(&mut self, win: WindowId, kind: PopupKind, r: (f64, f64, f64, f64), tab: Option<u64>) {
        if let Err(e) = self.ensure_overlay(win) {
            log::error!("overlay: {e:#}");
            return;
        }
        let extra = match kind {
            PopupKind::TabMenu => json!({ "tab": tab }),
            PopupKind::Urlbar => self.urlbar_extra(win),
            _ => json!({}),
        };
        if let Some(w) = self.windows.get_mut(&win) {
            if let Some(o) = w.overlay.as_mut() {
                o.kind = Some(kind);
                o.rect = r;
                o.extra = extra;
            }
        }
        self.render_popup(win);
        self.push_state(win);
    }

    fn render_popup(&mut self, win: WindowId) {
        let state = self.chrome_state(win);
        let Some(w) = self.windows.get(&win) else { return };
        let Some(o) = &w.overlay else { return };
        let (Some(kind), true, Some(state)) = (o.kind, o.ready, state) else { return };
        let size = w.window.inner_size().to_logical::<f64>(w.window.scale_factor());
        let (x, y, pw, ph) = clamp_popup(o.rect, size.width, size.height);
        let _ = o.view.set_bounds(rect(x, y, pw, ph));
        let _ = o.view.evaluate_script(&format!(
            "window.ferrumPopup&&window.ferrumPopup.render({},{},{})",
            json!(popup_kind_name(kind)),
            state,
            o.extra
        ));
        let _ = o.view.set_visible(true);
        if kind != PopupKind::Urlbar {
            let _ = o.view.focus();
        }
    }

    fn close_popup(&mut self, win: WindowId) {
        let Some(w) = self.windows.get_mut(&win) else { return };
        let Some(o) = w.overlay.as_mut() else { return };
        let Some(kind) = o.kind.take() else { return };
        let _ = o.view.set_visible(false);
        let _ = w.chrome.evaluate_script(&format!(
            "window.ferrum&&window.ferrum.popupClosed({})",
            json!(popup_kind_name(kind))
        ));
        // Hand keyboard focus back (a hidden view must never keep it).
        if kind != PopupKind::Urlbar {
            let active = w.tabs.active_id().and_then(|t| w.views.get(&t));
            match active {
                Some(v) => {
                    let _ = v.focus();
                }
                None => {
                    let _ = w.chrome.focus();
                }
            }
        }
        self.push_state(win);
    }

    fn urlbar_extra(&self, win: WindowId) -> serde_json::Value {
        let settings = self.settings();
        let Some(w) = self.windows.get(&win) else { return json!({}) };
        json!({ "query": w.last_query, "engine": settings.search_engine.label(), "suggestions": w.suggestions })
    }

    // --------------------------------------------------------- sidebar

    fn toggle_sidebar(&mut self, win: WindowId) -> Result<()> {
        let (has, private) = match self.windows.get(&win) {
            Some(w) => (w.sidebar.is_some(), w.private),
            None => return Ok(()),
        };
        if has {
            if let Some(w) = self.windows.get_mut(&win) {
                w.sidebar = None;
            }
        } else {
            let id = self.next_view_id(private, "sidebar");
            let url = security::internal_url("sidebar");
            let settings = self.settings();
            let events = self.events.clone();
            let sidebar_url = url.clone();
            let builder = base_builder(&self.shared, self.proxy_port, self.view_autoplay(), Some(&mut self.context), private, &id, rect(0.0, 0.0, ui::SIDEBAR_WIDTH, 100.0))
                .with_url(url)
                .with_background_color(settings.theme.page_rgba())
                .with_navigation_handler(move |u| security::same_internal_resource(&u, &sidebar_url))
                .with_new_window_req_handler(|_, _| NewWindowResponse::Deny)
                .with_download_started_handler(|_, _| false)
                .with_ipc_handler(move |req: wry::http::Request<String>| {
                    let origin = req.uri().to_string();
                    let _ = events.send_event(UserEvent::Ipc { win, source: IpcSource::Sidebar, body: req.into_body(), origin });
                });
            let view = {
                let Some(w) = self.windows.get(&win) else { return Ok(()) };
                Self::build_view(builder, w)?
            };
            if let Some(w) = self.windows.get_mut(&win) {
                w.sidebar = Some(view);
                if w.overlay.is_some() {
                    w.overlay_stale = true;
                }
            }
        }
        self.layout(win);
        self.push_state(win);
        Ok(())
    }

    // ----------------------------------------------------------- actions

    fn run_action(&mut self, target: &EventLoopWindowTarget<UserEvent>, win: WindowId, action: Action, control_flow: &mut ControlFlow) {
        let tab = self.active_tab(win);
        match action {
            Action::NewTab => {
                if let Err(e) = self.new_tab(win, None, true, false) {
                    log::error!("{e:#}");
                }
                self.focus_urlbar(win);
            }
            Action::CloseTab => {
                if let Some(t) = tab {
                    self.close_tab(win, t, control_flow);
                }
            }
            Action::ReopenClosedTab => {
                let id = self.windows.get_mut(&win).and_then(|w| w.tabs.reopen_closed());
                if let Some(id) = id {
                    if let Err(e) = self.activate(win, id) {
                        log::error!("{e:#}");
                    }
                    self.push_state(win);
                }
            }
            Action::FocusUrlbar => self.focus_urlbar(win),
            Action::Reload | Action::ReloadBypassCache => {
                if let Some(t) = tab {
                    self.reload_tab(win, t);
                }
            }
            Action::Stop => {
                if let Some(t) = tab {
                    if let Some(v) = self.view(win, t) {
                        let _ = v.evaluate_script("window.stop()");
                    }
                    if let Some(tt) = self.windows.get_mut(&win).and_then(|w| w.tabs.get_mut(t)) {
                        tt.loading = false;
                    }
                }
                self.close_popup(win);
                self.push_state(win);
            }
            Action::NextTab | Action::PrevTab | Action::SelectTab(_) => {
                let id = self.windows.get_mut(&win).and_then(|w| match action {
                    Action::NextTab => w.tabs.cycle(true),
                    Action::PrevTab => w.tabs.cycle(false),
                    Action::SelectTab(n) => w.tabs.select_index(n),
                    _ => None,
                });
                if let Some(id) = id {
                    if let Err(e) = self.activate(win, id) {
                        log::error!("{e:#}");
                    }
                    self.push_state(win);
                }
            }
            Action::ToggleBookmarksBar => {
                let on = !self.settings().show_bookmarks_bar;
                self.apply_pref(PrefChange::ShowBookmarksBar(on));
            }
            Action::BookmarkPage => self.toggle_bookmark(win),
            Action::History => {
                if let Err(e) = self.toggle_sidebar(win) {
                    log::error!("{e:#}");
                }
            }
            Action::Downloads => self.open_page(win, PageName::Downloads),
            Action::Bookmarks => self.open_page(win, PageName::Bookmarks),
            Action::Preferences => self.open_page(win, PageName::Preferences),
            Action::NewWindow | Action::PrivateWindow => {
                if let Err(e) = self.open_window(target, action == Action::PrivateWindow, None) {
                    log::error!("open window: {e:#}");
                }
            }
            Action::Back | Action::Forward => {
                if let Some(t) = tab {
                    self.grant_tab_history(win, t);
                    if let Some(v) = self.view(win, t) {
                        let _ = if action == Action::Back { v.go_back() } else { v.go_forward() };
                    }
                }
            }
            Action::Home => {
                if let Some(t) = tab {
                    let private = self.windows.get(&win).map(|w| w.private).unwrap_or(false);
                    let url = self.home_url(private, &self.settings());
                    self.load(win, t, &url);
                }
            }
            Action::ZoomIn | Action::ZoomOut | Action::ZoomReset => {
                let delta = match action {
                    Action::ZoomIn => 1,
                    Action::ZoomOut => -1,
                    _ => 0,
                };
                self.zoom(win, delta);
            }
            Action::Quit => {
                let ids: Vec<WindowId> = self.windows.keys().copied().collect();
                for id in ids {
                    self.close_window(id, control_flow);
                }
            }
            Action::Devtools => {
                // wry exposes the inspector only in debug builds; release
                // builds never ship it.
                #[cfg(debug_assertions)]
                if let Some(v) = tab.and_then(|t| self.view(win, t)) {
                    v.open_devtools();
                }
            }
        }
    }

    /// Internal pages visited earlier in a tab stay reachable through its
    /// session history (back/forward/reload).
    fn grant_tab_history(&self, win: WindowId, tab: TabId) {
        if let Some(t) = self.windows.get(&win).and_then(|w| w.tabs.get(tab)) {
            if security::is_internal_url(&t.url) {
                self.permits.grant(tab, &t.url);
            }
        }
    }

    fn reload_tab(&mut self, win: WindowId, tab: TabId) {
        self.grant_tab_history(win, tab);
        let exists = self.view(win, tab).is_some();
        if exists {
            if let Some(v) = self.view(win, tab) {
                let _ = v.reload();
            }
        } else if let Some(url) = self.windows.get(&win).and_then(|w| w.tabs.get(tab)).map(|t| t.url.clone()) {
            self.load(win, tab, &url);
        }
    }

    fn focus_urlbar(&self, win: WindowId) {
        if let Some(w) = self.windows.get(&win) {
            let _ = w.chrome.focus();
            let _ = w.chrome.evaluate_script("window.ferrum&&window.ferrum.focusUrlbar()");
        }
    }

    fn zoom(&mut self, win: WindowId, delta: i32) {
        let Some(tab) = self.active_tab(win) else { return };
        let Some(w) = self.windows.get_mut(&win) else { return };
        let Some(t) = w.tabs.get_mut(tab) else { return };
        let cur = ZOOM_STEPS.iter().position(|z| (z - t.zoom).abs() < 0.01).unwrap_or(5);
        let next = match delta {
            1 => (cur + 1).min(ZOOM_STEPS.len() - 1),
            -1 => cur.saturating_sub(1),
            _ => 5,
        };
        t.zoom = ZOOM_STEPS.get(next).copied().unwrap_or(1.0);
        if let Some(v) = w.views.get(&tab) {
            let _ = v.zoom(t.zoom);
        }
        self.push_state(win);
        self.render_popup(win);
    }

    fn toggle_bookmark(&mut self, win: WindowId) {
        let Some((url, title)) = self
            .windows
            .get(&win)
            .and_then(|w| w.tabs.active())
            .map(|t| (t.url.clone(), t.title.clone()))
        else {
            return;
        };
        if security::safe_href(&url).is_none() {
            return;
        }
        if let Err(e) = self.shared.storage.toggle_bookmark(&url, &title) {
            log::error!("bookmark: {e:#}");
        }
        self.push_all();
        self.reload_internal_pages(|u| security::internal_page_of(u) == Some(PageName::Bookmarks));
    }

    fn set_shield(&mut self, win: WindowId, enabled: bool) {
        let Some(tab) = self.active_tab(win) else { return };
        let Some(host) = self.windows.get(&win).and_then(|w| w.tabs.get(tab)).and_then(|t| host_of(&t.url)) else { return };
        let site = security::site_of(&host);
        if let Err(e) = self.shared.storage.set_shield_exception(&site, !enabled) {
            log::error!("{e:#}");
        }
        self.shared.policy.set_shield_exceptions(self.shared.storage.shield_exceptions().unwrap_or_default());
        self.shared.policy.reset_blocked(&site);
        self.close_popup(win);
        self.reload_tab(win, tab);
    }

    // ------------------------------------------------------- preferences

    fn apply_pref(&mut self, change: PrefChange) {
        let settings = {
            let Ok(mut s) = self.shared.settings.write() else { return };
            match &change {
                PrefChange::Theme(t) => s.theme = *t,
                PrefChange::SearchEngine(e) => s.search_engine = *e,
                PrefChange::Homepage(h) => s.homepage = h.clone(),
                PrefChange::HttpsOnly(b) => s.https_only = *b,
                PrefChange::Doh(d) => s.doh = d.clone(),
                PrefChange::DohStrict(b) => s.doh_strict = *b,
                PrefChange::BlockTrackers(b) => s.block_trackers = *b,
                PrefChange::CosmeticFiltering(b) => s.cosmetic_filtering = *b,
                PrefChange::StripTrackingParams(b) => s.strip_tracking_params = *b,
                PrefChange::TabSuspendMinutes(m) => s.tab_suspend_minutes = *m,
                PrefChange::ShowBookmarksBar(b) => s.show_bookmarks_bar = *b,
                PrefChange::LoadFavicons(b) => s.load_favicons = *b,
                PrefChange::Autoplay(b) => s.autoplay = *b,
                PrefChange::Javascript(b) => s.javascript = *b,
                PrefChange::BlockPopups(b) => s.block_popups = *b,
                PrefChange::AutoUpdateFilters(b) => s.auto_update_filters = *b,
                PrefChange::UseSystemTitlebar(b) => s.use_system_titlebar = *b,
            }
            s.clone()
        };
        if let Err(e) = settings.save(&self.paths.settings) {
            log::error!("saving settings: {e:#}");
        }
        let policy = &self.shared.policy;
        match change {
            PrefChange::HttpsOnly(b) => policy.https_only.store(b, std::sync::atomic::Ordering::Relaxed),
            PrefChange::BlockTrackers(b) => policy.block_trackers.store(b, std::sync::atomic::Ordering::Relaxed),
            PrefChange::Doh(_) | PrefChange::DohStrict(_) => policy.resolver.configure(settings.doh.clone(), settings.doh_strict),
            PrefChange::ShowBookmarksBar(_) => {
                let ids: Vec<WindowId> = self.windows.keys().copied().collect();
                for id in ids {
                    self.layout(id);
                }
            }
            PrefChange::Theme(t) => {
                self.theme_stamp = self.theme_stamp.wrapping_add(1);
                let stamp = self.theme_stamp;
                for w in self.windows.values() {
                    let _ = w.chrome.set_background_color(t.frame_rgba());
                    let _ = w.chrome.evaluate_script(&format!("window.ferrum&&window.ferrum.reloadTheme({stamp})"));
                    if let Some(o) = &w.overlay {
                        let _ = o.view.evaluate_script(&format!("window.ferrumPopup&&window.ferrumPopup.reloadTheme({stamp})"));
                    }
                }
                self.reload_internal_pages(|_| true);
            }
            _ => {}
        }
        self.push_all();
    }

    // ---------------------------------------------------- event handling

    pub fn handle(&mut self, event: Event<'_, UserEvent>, target: &EventLoopWindowTarget<UserEvent>, control_flow: &mut ControlFlow) {
        match event {
            Event::NewEvents(StartCause::ResumeTimeReached { .. }) => self.on_timer(),
            Event::WindowEvent { window_id, event, .. } => match event {
                WindowEvent::CloseRequested => self.close_window(window_id, control_flow),
                WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => {
                    self.layout(window_id);
                    self.push_state(window_id);
                }
                WindowEvent::Focused(true) => self.sync_policy_hosts(),
                _ => {}
            },
            Event::UserEvent(ev) => self.on_user_event(ev, target, control_flow),
            _ => {}
        }
        if *control_flow != ControlFlow::Exit {
            *control_flow = ControlFlow::WaitUntil(self.next_deadline());
        }
    }

    fn next_deadline(&self) -> Instant {
        let mut t = self.next_suspend_check;
        if let Some(s) = self.shield_refresh_at {
            t = t.min(s);
        }
        if self.shared.downloads.active_count() > 0 {
            t = t.min(Instant::now() + PROGRESS_TICK);
        }
        t
    }

    fn on_timer(&mut self) {
        let now = Instant::now();
        if self.shield_refresh_at.is_some_and(|t| t <= now) {
            self.shield_refresh_at = None;
            self.shared.policy.clear_dirty();
            self.push_all();
        }
        if self.shared.downloads.active_count() > 0 {
            self.shared.downloads.refresh_progress();
            self.push_all();
        }
        if self.next_suspend_check <= now {
            self.next_suspend_check = now + SUSPEND_CHECK;
            let minutes = self.settings().tab_suspend_minutes;
            if minutes > 0 {
                let timeout = Duration::from_secs(u64::from(minutes) * 60);
                for w in self.windows.values_mut().filter(|w| !w.private) {
                    for id in w.tabs.suspend_candidates(now, timeout) {
                        if w.views.remove(&id).is_some() {
                            log::info!("suspended inactive tab {}", id.0);
                        }
                        w.readerable.remove(&id);
                        if let Some(t) = w.tabs.get_mut(id) {
                            t.live = false;
                        }
                    }
                }
            }
        }
    }

    fn on_user_event(&mut self, ev: UserEvent, target: &EventLoopWindowTarget<UserEvent>, control_flow: &mut ControlFlow) {
        match ev {
            UserEvent::Ipc { win, source, body, origin } => self.on_ipc(target, win, source, &body, &origin, control_flow),
            UserEvent::PageLoad { win, tab, finished, url } => self.on_page_load(win, tab, finished, url),
            UserEvent::TitleChanged { win, tab, title } => {
                let title = security::truncate(&title, security::MAX_TITLE_LEN).to_owned();
                let mut record = None;
                if let Some(w) = self.windows.get_mut(&win) {
                    let active = w.tabs.active_id() == Some(tab);
                    if let Some(t) = w.tabs.get_mut(tab) {
                        t.title = title.clone();
                        if !w.private && security::safe_href(&t.url).is_some() {
                            record = Some(t.url.clone());
                        }
                    }
                    if active {
                        w.window.set_title(&if title.is_empty() { APP_NAME.to_owned() } else { format!("{title} — {APP_NAME}") });
                    }
                }
                if let Some(url) = record {
                    let _ = self.shared.storage.update_title(&url, &title);
                }
                self.push_state(win);
            }
            UserEvent::NewWindowRequest { win, tab, url } => self.on_new_window_request(win, tab, &url),
            UserEvent::DownloadsChanged => {
                self.push_all();
                self.reload_internal_pages(|u| security::internal_page_of(u) == Some(PageName::Downloads));
            }
            UserEvent::Readerable { win, tab, yes } => {
                if let Some(w) = self.windows.get_mut(&win) {
                    if yes {
                        w.readerable.insert(tab);
                    } else {
                        w.readerable.remove(&tab);
                    }
                }
                self.push_state(win);
            }
            UserEvent::ProbeResult { win, tab, https, http, ok } => {
                let still_wanted = self
                    .windows
                    .get(&win)
                    .and_then(|w| w.tabs.get(tab))
                    .map(|t| t.url == http.as_str())
                    .unwrap_or(false);
                if !still_wanted {
                    return;
                }
                if ok {
                    self.load(win, tab, https.as_str());
                } else if let Ok(mut u) = Url::parse(&security::internal_url("https-only")) {
                    u.query_pairs_mut().append_pair("url", http.as_str());
                    self.load(win, tab, u.as_str());
                }
            }
            UserEvent::FiltersUpdated(result) => {
                match result {
                    Ok(n) => log::info!("filter engine ready with {n} rules"),
                    Err(e) => log::warn!("filter list update failed: {e}"),
                }
                self.reload_internal_pages(|u| {
                    matches!(security::internal_page_of(u), Some(PageName::Protections))
                });
            }
            UserEvent::ShieldChanged => {
                if self.shield_refresh_at.is_none() {
                    self.shield_refresh_at = Some(Instant::now() + SHIELD_REFRESH);
                }
            }
        }
    }

    fn on_page_load(&mut self, win: WindowId, tab: TabId, finished: bool, url: String) {
        if url.len() > security::MAX_URL_LEN {
            return;
        }
        let settings = self.settings();
        let private = {
            let Some(w) = self.windows.get_mut(&win) else { return };
            let Some(t) = w.tabs.get_mut(tab) else { return };
            t.url = url.clone();
            t.loading = !finished;
            if let Some(v) = w.views.get(&tab) {
                t.can_back = v.can_go_back().unwrap_or(false);
                t.can_forward = v.can_go_forward().unwrap_or(false);
            }
            if !finished {
                w.readerable.remove(&tab);
                w.reader_on.remove(&tab);
            }
            w.private
        };
        if !finished {
            let policy = Arc::clone(&self.shared.policy);
            match security::main_frame_action(&url, settings.https_only, |h| policy.is_https_exception(h), settings.strip_tracking_params) {
                MainFrameAction::UpgradeToHttps { https, http } => {
                    let _ = self.jobs.send(Job::Probe { win, tab, https, http });
                }
                MainFrameAction::Strip(clean) => self.load(win, tab, clean.as_str()),
                MainFrameAction::Continue => {
                    if let Some(h) = host_of(&url) {
                        self.shared.policy.reset_blocked(&security::site_of(&h));
                    }
                }
            }
            self.sync_policy_hosts();
        } else {
            if !private && security::safe_href(&url).is_some() {
                let title = self.windows.get(&win).and_then(|w| w.tabs.get(tab)).map(|t| t.title.clone()).unwrap_or_default();
                if let Err(e) = self.shared.storage.record_visit(&url, &title) {
                    log::warn!("history: {e:#}");
                }
            }
            if security::safe_href(&url).is_some() {
                if let Some(v) = self.view(win, tab) {
                    if settings.cosmetic_filtering && settings.block_trackers {
                        let site = host_of(&url).map(|h| security::site_of(&h)).unwrap_or_default();
                        if self.shared.policy.shield_enabled_for(&site) {
                            if let Some(css) = self.shared.policy.filter.cosmetic_css(&url) {
                                let _ = v.evaluate_script(&content_scripts::cosmetic_script(&json!(css).to_string()));
                            }
                        }
                    }
                    let ev = self.events.clone();
                    let _ = v.evaluate_script_with_callback(content_scripts::READERABLE_JS, move |res| {
                        let _ = ev.send_event(UserEvent::Readerable { win, tab, yes: res.trim() == "true" });
                    });
                }
            }
        }
        self.push_state(win);
    }

    fn on_new_window_request(&mut self, win: WindowId, tab: TabId, url: &str) {
        let settings = self.settings();
        let allowed = Url::parse(url).map(|u| matches!(u.scheme(), "http" | "https")).unwrap_or(false);
        if !allowed {
            return;
        }
        if settings.block_popups {
            let Some(t) = self.windows.get_mut(&win).and_then(|w| w.tabs.get_mut(tab)) else { return };
            let now = Instant::now();
            if now.duration_since(t.popups.0) > POPUP_WINDOW {
                t.popups = (now, 0);
            }
            t.popups.1 = t.popups.1.saturating_add(1);
            if t.popups.1 > POPUP_LIMIT {
                log::info!("blocked pop-up: {}", security::truncate(url, 200));
                return;
            }
        }
        let Ok(u) = Url::parse(url) else { return };
        match self.new_tab(win, Some("about:blank".into()), true, true) {
            Ok(Some(new_id)) => self.navigate_web(win, new_id, u),
            Ok(None) => {}
            Err(e) => log::error!("{e:#}"),
        }
    }

    fn rate_limited(&mut self, win: WindowId) -> bool {
        let Some(w) = self.windows.get_mut(&win) else { return true };
        let now = Instant::now();
        if now.duration_since(w.key_window.0) > Duration::from_secs(1) {
            w.key_window = (now, 0);
        }
        w.key_window.1 = w.key_window.1.saturating_add(1);
        w.key_window.1 > KEY_RATE_LIMIT
    }

    fn on_key(&mut self, target: &EventLoopWindowTarget<UserEvent>, win: WindowId, combo: &KeyCombo, control_flow: &mut ControlFlow) {
        if self.rate_limited(win) {
            return;
        }
        if let Some(action) = match_shortcut(combo) {
            self.run_action(target, win, action, control_flow);
        }
    }

    fn on_ipc(&mut self, target: &EventLoopWindowTarget<UserEvent>, win: WindowId, source: IpcSource, body: &str, origin: &str, control_flow: &mut ControlFlow) {
        match source {
            IpcSource::Chrome | IpcSource::Overlay => match security::parse_chrome_msg(body, origin) {
                Ok(msg) => self.on_chrome_msg(target, win, source, msg, control_flow),
                Err(e) => log::warn!("rejected chrome IPC: {e}"),
            },
            IpcSource::Content(tab) => match security::parse_content_msg(body, origin) {
                Ok(msg) => self.on_content_msg(target, win, Some(tab), msg, control_flow),
                Err(e) => log::warn!("rejected content IPC from {}: {e}", security::truncate(origin, 120)),
            },
            IpcSource::Sidebar => match security::parse_content_msg(body, origin) {
                Ok(msg @ (ContentMsg::OpenUrl { .. } | ContentMsg::Key(_))) => self.on_content_msg(target, win, None, msg, control_flow),
                Ok(_) => log::warn!("rejected sidebar IPC: not permitted"),
                Err(e) => log::warn!("rejected sidebar IPC: {e}"),
            },
        }
    }

    fn on_chrome_msg(&mut self, target: &EventLoopWindowTarget<UserEvent>, win: WindowId, source: IpcSource, msg: ChromeMsg, control_flow: &mut ControlFlow) {
        let active = self.active_tab(win);
        let from_popup = source == IpcSource::Overlay;
        match msg {
            ChromeMsg::Ready => {
                if let Some(w) = self.windows.get_mut(&win) {
                    if from_popup {
                        if let Some(o) = w.overlay.as_mut() {
                            o.ready = true;
                        }
                    } else {
                        w.chrome_ready = true;
                    }
                }
                if from_popup {
                    self.render_popup(win);
                } else {
                    self.push_state(win);
                }
            }
            ChromeMsg::NewTab => self.run_action(target, win, Action::NewTab, control_flow),
            ChromeMsg::CloseTab { id } => self.close_tab(win, TabId(id), control_flow),
            ChromeMsg::SelectTab { id } => {
                if let Err(e) = self.activate(win, TabId(id)) {
                    log::error!("{e:#}");
                }
                self.push_state(win);
            }
            ChromeMsg::MoveTab { id, to } => {
                if let Some(w) = self.windows.get_mut(&win) {
                    w.tabs.move_tab(TabId(id), usize::try_from(to).unwrap_or(usize::MAX));
                }
                self.push_state(win);
            }
            ChromeMsg::PinTab { id, pinned } => {
                if let Some(w) = self.windows.get_mut(&win) {
                    w.tabs.set_pinned(TabId(id), pinned);
                }
                self.push_state(win);
            }
            ChromeMsg::DuplicateTab { id } => {
                let url = self.windows.get(&win).and_then(|w| w.tabs.get(TabId(id))).map(|t| t.url.clone());
                if let Some(url) = url {
                    let _ = self.new_tab(win, Some(url), true, true);
                }
            }
            ChromeMsg::ReloadTab { id } => self.reload_tab(win, TabId(id)),
            ChromeMsg::CloseOtherTabs { id } => {
                let others: Vec<TabId> = self
                    .windows
                    .get(&win)
                    .map(|w| w.tabs.tabs().iter().filter(|t| t.id.0 != id && !t.pinned).map(|t| t.id).collect())
                    .unwrap_or_default();
                for t in others {
                    self.close_tab(win, t, control_flow);
                }
            }
            ChromeMsg::Navigate { input } => {
                if let Some(t) = active {
                    self.navigate_input(win, t, &input);
                    if let Some(v) = self.view(win, t) {
                        let _ = v.focus();
                    }
                }
            }
            ChromeMsg::OpenUrl { url, new_tab } => {
                let settings = self.settings();
                if new_tab {
                    if let Ok(Some(t)) = self.new_tab(win, Some("about:blank".into()), true, true) {
                        self.navigate_input(win, t, &url);
                    }
                } else if let Some(t) = active {
                    match security::resolve_input(&url, settings.search_engine) {
                        Resolved::Web(u) => self.navigate_web(win, t, u),
                        _ => self.navigate_input(win, t, &url),
                    }
                }
                if from_popup {
                    self.close_popup(win);
                }
            }
            ChromeMsg::Back => self.run_action(target, win, Action::Back, control_flow),
            ChromeMsg::Forward => self.run_action(target, win, Action::Forward, control_flow),
            ChromeMsg::Reload => self.run_action(target, win, Action::Reload, control_flow),
            ChromeMsg::Stop => self.run_action(target, win, Action::Stop, control_flow),
            ChromeMsg::Home => self.run_action(target, win, Action::Home, control_flow),
            ChromeMsg::ToggleBookmark => self.toggle_bookmark(win),
            ChromeMsg::RemoveBookmark { id } => {
                let _ = self.shared.storage.remove_bookmark(id);
                self.push_all();
            }
            ChromeMsg::ToggleBookmarksBar => self.run_action(target, win, Action::ToggleBookmarksBar, control_flow),
            ChromeMsg::OpenPage { page } => {
                self.close_popup(win);
                self.open_page(win, page);
            }
            ChromeMsg::Suggest { query } => {
                let rows = self.shared.storage.suggest(&query, 8).unwrap_or_default();
                let list: Vec<serde_json::Value> = rows
                    .into_iter()
                    .map(|s| json!({"url": s.url, "title": s.title, "bookmarked": s.bookmarked, "host": host_of(&s.url)}))
                    .collect();
                if let Some(w) = self.windows.get_mut(&win) {
                    let _ = w.chrome.evaluate_script(&js_call("window.ferrum&&window.ferrum.suggestions", &json!(list)));
                    w.suggestions = list;
                    w.last_query = query;
                    let urlbar_open = w.overlay.as_ref().and_then(|o| o.kind) == Some(PopupKind::Urlbar);
                    if urlbar_open {
                        let extra = self.urlbar_extra(win);
                        if let Some(o) = self.windows.get_mut(&win).and_then(|w| w.overlay.as_mut()) {
                            o.extra = extra;
                        }
                        self.render_popup(win);
                    }
                }
            }
            ChromeMsg::PopupOpen { kind, x, y, w, h, tab } => self.open_popup(win, kind, (x, y, w, h), tab),
            ChromeMsg::PopupResize { h } => {
                if let Some(bw) = self.windows.get_mut(&win) {
                    let size = bw.window.inner_size().to_logical::<f64>(bw.window.scale_factor());
                    if let Some(o) = bw.overlay.as_mut() {
                        if o.kind.is_some() {
                            o.rect.3 = h;
                            let (x, y, pw, ph) = clamp_popup(o.rect, size.width, size.height);
                            let _ = o.view.set_bounds(rect(x, y, pw, ph));
                        }
                    }
                }
            }
            ChromeMsg::PopupHighlight { index } => {
                if let Some(o) = self.windows.get(&win).and_then(|w| w.overlay.as_ref()) {
                    let _ = o.view.evaluate_script(&format!("window.ferrumPopup&&window.ferrumPopup.highlight({})", index.clamp(-1, 64)));
                }
            }
            ChromeMsg::PopupClose => self.close_popup(win),
            ChromeMsg::Print => {
                self.close_popup(win);
                if let Some(v) = active.and_then(|t| self.view(win, t)) {
                    let _ = v.print();
                }
            }
            ChromeMsg::ReaderMode => {
                let dark = self.settings().theme == Theme::Dark;
                if let Some(t) = active {
                    let on = self.windows.get(&win).map(|w| w.reader_on.contains(&t)).unwrap_or(false);
                    if let Some(v) = self.view(win, t) {
                        let _ = v.evaluate_script(&content_scripts::reader_toggle_script(dark));
                    }
                    if let Some(w) = self.windows.get_mut(&win) {
                        if on {
                            w.reader_on.remove(&t);
                        } else {
                            w.reader_on.insert(t);
                        }
                    }
                    self.push_state(win);
                }
            }
            ChromeMsg::ToggleSidebar => {
                if let Err(e) = self.toggle_sidebar(win) {
                    log::error!("{e:#}");
                }
            }
            ChromeMsg::DownloadsSeen => {
                self.shared.downloads.mark_seen();
                self.push_state(win);
            }
            ChromeMsg::Window { action } => {
                let Some(w) = self.windows.get(&win) else { return };
                match action {
                    WindowAction::Minimize => w.window.set_minimized(true),
                    WindowAction::Maximize => w.window.set_maximized(!w.window.is_maximized()),
                    WindowAction::Close => self.close_window(win, control_flow),
                    WindowAction::Drag => {
                        let _ = w.window.drag_window();
                    }
                    WindowAction::ResizeTop => {
                        let _ = w.window.drag_resize_window(ResizeDirection::North);
                    }
                    WindowAction::ResizeTopLeft => {
                        let _ = w.window.drag_resize_window(ResizeDirection::NorthWest);
                    }
                    WindowAction::ResizeTopRight => {
                        let _ = w.window.drag_resize_window(ResizeDirection::NorthEast);
                    }
                }
            }
            ChromeMsg::Key(combo) => self.on_key(target, win, &combo, control_flow),
            ChromeMsg::NewWindow { private } => {
                self.close_popup(win);
                if let Err(e) = self.open_window(target, private, None) {
                    log::error!("{e:#}");
                }
            }
            ChromeMsg::Download { id, action } => self.download_action(id, action),
            ChromeMsg::Zoom { delta } => self.zoom(win, delta),
            ChromeMsg::SetShield { enabled } => self.set_shield(win, enabled),
            ChromeMsg::ReopenClosed => {
                self.close_popup(win);
                self.run_action(target, win, Action::ReopenClosedTab, control_flow);
            }
            ChromeMsg::Quit => self.run_action(target, win, Action::Quit, control_flow),
        }
    }

    fn download_action(&mut self, id: u64, action: DownloadAction) {
        let dl = &self.shared.downloads;
        match action {
            DownloadAction::Keep => match dl.keep(id) {
                Ok(p) => log::info!("download saved to {}", p.display()),
                Err(e) => log::warn!("keep download: {e:#}"),
            },
            DownloadAction::Remove => dl.remove(id),
            DownloadAction::Clear => dl.clear_finished(),
        }
        self.push_all();
        self.reload_internal_pages(|u| security::internal_page_of(u) == Some(PageName::Downloads));
    }

    fn on_content_msg(&mut self, target: &EventLoopWindowTarget<UserEvent>, win: WindowId, tab: Option<TabId>, msg: ContentMsg, control_flow: &mut ControlFlow) {
        let tab_or_active = tab.or_else(|| self.active_tab(win));
        match msg {
            ContentMsg::Key(combo) => self.on_key(target, win, &combo, control_flow),
            ContentMsg::Search { query } => {
                if let Some(t) = tab_or_active {
                    self.navigate_input(win, t, &query);
                }
            }
            ContentMsg::SetPref { pref } => {
                let reload_sender = !matches!(pref, PrefChange::Theme(_));
                self.apply_pref(pref);
                if reload_sender {
                    if let Some(t) = tab {
                        let is_prefs = self.windows.get(&win).and_then(|w| w.tabs.get(t)).map(|x| security::internal_page_of(&x.url) == Some(PageName::Preferences)).unwrap_or(true);
                        if !is_prefs {
                            self.reload_tab(win, t);
                        }
                    }
                }
            }
            ContentMsg::ClearHistory => {
                if let Err(e) = self.shared.storage.clear_history() {
                    log::error!("{e:#}");
                }
                self.reload_internal_pages(|u| matches!(security::internal_page_of(u), Some(PageName::History | PageName::Home)));
            }
            ContentMsg::DeleteHistory { id } => {
                let _ = self.shared.storage.delete_history(id);
                if let Some(t) = tab {
                    self.reload_tab(win, t);
                }
            }
            ContentMsg::RemoveBookmark { id } => {
                let _ = self.shared.storage.remove_bookmark(id);
                if let Some(t) = tab {
                    self.reload_tab(win, t);
                }
                self.push_all();
            }
            ContentMsg::ClearSiteData => {
                // The chrome of a normal window shares the profile's context.
                if let Some(w) = self.windows.values().find(|w| !w.private) {
                    if let Err(e) = w.chrome.clear_all_browsing_data() {
                        log::error!("clear browsing data: {e}");
                    }
                }
            }
            ContentMsg::Download { id, action } => self.download_action(id, action),
            ContentMsg::HttpsContinue { url } => {
                if let (Some(t), Some(host)) = (tab, host_of(&url)) {
                    self.shared.policy.add_https_exception(&host);
                    self.load(win, t, &url);
                }
            }
            ContentMsg::OpenPage { page } => self.open_page(win, page),
            ContentMsg::UpdateFilters => {
                let _ = self.jobs.send(Job::UpdateFilters);
            }
            ContentMsg::RemoveTopSite { url } => {
                let _ = self.shared.storage.hide_top_site(&url);
                if let Some(t) = tab {
                    self.reload_tab(win, t);
                }
            }
            ContentMsg::RemoveShieldException { site } => {
                let _ = self.shared.storage.set_shield_exception(&site, false);
                self.shared.policy.set_shield_exceptions(self.shared.storage.shield_exceptions().unwrap_or_default());
                if let Some(t) = tab {
                    self.reload_tab(win, t);
                }
            }
            ContentMsg::OpenUrl { url } => {
                if let (Some(t), Ok(u)) = (self.active_tab(win), Url::parse(&url)) {
                    self.navigate_web(win, t, u);
                }
            }
            ContentMsg::HistorySearch { query } => {
                if let (Some(t), Ok(mut u)) = (tab, Url::parse(&security::page_url(PageName::History))) {
                    if !query.trim().is_empty() {
                        u.query_pairs_mut().append_pair("q", query.trim());
                    }
                    self.load(win, t, u.as_str());
                }
            }
            ContentMsg::Back => {
                if let Some(t) = tab {
                    let can = self.windows.get(&win).and_then(|w| w.tabs.get(t)).map(|x| x.can_back).unwrap_or(false);
                    if can {
                        self.grant_tab_history(win, t);
                        if let Some(v) = self.view(win, t) {
                            let _ = v.go_back();
                        }
                    } else {
                        let private = self.windows.get(&win).map(|w| w.private).unwrap_or(false);
                        let home = self.newtab_url(private);
                        self.load(win, t, &home);
                    }
                }
            }
        }
    }
}

/// Common, hardened builder settings for every view.
fn base_builder<'a>(
    shared: &Arc<Shared>,
    proxy_port: u16,
    autoplay: bool,
    ctx: Option<&'a mut WebContext>,
    private: bool,
    id: &'a str,
    bounds: Rect,
) -> WebViewBuilder<'a> {
    // Windows: private views also use the profile's data folder (WebView2's
    // InPrivate mode keeps nothing from them); without one WebView2 would
    // write next to the exe, and a second folder would need a second
    // browser process. Elsewhere a private view gets its own ephemeral store.
    let use_context = !private || cfg!(windows);
    let register_protocol = match &ctx {
        Some(c) if cfg!(target_os = "linux") && use_context => !c.is_custom_protocol_registered(security::INTERNAL_SCHEME),
        _ => true,
    };
    let mut b = match ctx {
        Some(c) if use_context => WebViewBuilder::new_with_web_context(c),
        _ => WebViewBuilder::new(),
    };
    b = b
        .with_id(id)
        .with_bounds(bounds)
        .with_incognito(private)
        // Always explicit: wry defaults to autoplay on, and on Windows every
        // view must launch WebView2 with the same arguments.
        .with_autoplay(autoplay)
        .with_proxy_config(ProxyConfig::Http(ProxyEndpoint { host: "127.0.0.1".into(), port: proxy_port.to_string() }))
        .with_devtools(cfg!(debug_assertions))
        .with_clipboard(false)
        .with_permission_handler(|_| PermissionResponse::Deny)
        .with_general_autofill_enabled(false);
    if register_protocol {
        let shared = Arc::clone(shared);
        b = b.with_custom_protocol(security::INTERNAL_SCHEME.to_owned(), move |view, req| {
            ui::serve(&shared, view, &req)
        });
    }
    #[cfg(windows)]
    {
        b = b.with_https_scheme(true).with_browser_extensions_enabled(false);
    }
    b
}

fn popup_kind_name(k: PopupKind) -> &'static str {
    match k {
        PopupKind::AppMenu => "app_menu",
        PopupKind::AllTabs => "all_tabs",
        PopupKind::Downloads => "downloads",
        PopupKind::TabMenu => "tab_menu",
        PopupKind::Shield => "shield",
        PopupKind::Urlbar => "urlbar",
    }
}

/// Keep a popup inside the window, whatever the chrome asked for.
fn clamp_popup(r: (f64, f64, f64, f64), win_w: f64, win_h: f64) -> (f64, f64, f64, f64) {
    let (x, y, w, h) = r;
    let w = w.clamp(120.0, (win_w - 8.0).max(120.0));
    let x = x.clamp(4.0, (win_w - w - 4.0).max(4.0));
    let y = y.clamp(0.0, (win_h - 40.0).max(0.0));
    let h = h.clamp(24.0, (win_h - y - 4.0).max(24.0));
    (x, y, w, h)
}

// ---------------------------------------------------------------------------
// Workers
// ---------------------------------------------------------------------------

pub fn spawn_workers(
    count: usize,
    rx: crossbeam_channel::Receiver<Job>,
    events: EventLoopProxy<UserEvent>,
    shared: Arc<Shared>,
    proxy_port: u16,
) -> Result<()> {
    for i in 0..count {
        let rx = rx.clone();
        let events = events.clone();
        let shared = Arc::clone(&shared);
        std::thread::Builder::new()
            .name(format!("ferrum-worker-{i}"))
            .spawn(move || {
                for job in rx.iter() {
                    match job {
                        Job::Probe { win, tab, https, http } => {
                            let ok = crate::net::probe_https(proxy_port, &https);
                            let _ = events.send_event(UserEvent::ProbeResult { win, tab, https, http, ok });
                        }
                        Job::LoadFilters { then_update } => {
                            let r = shared.policy.filter.load_cached().map_err(|e| format!("{e:#}"));
                            let _ = events.send_event(UserEvent::FiltersUpdated(r));
                            if then_update {
                                let r = update_filters(&shared, proxy_port);
                                let _ = events.send_event(UserEvent::FiltersUpdated(r));
                            }
                        }
                        Job::UpdateFilters => {
                            let r = update_filters(&shared, proxy_port);
                            let _ = events.send_event(UserEvent::FiltersUpdated(r));
                        }
                    }
                }
            })
            .context("spawn worker")?;
    }
    Ok(())
}

fn update_filters(shared: &Shared, port: u16) -> std::result::Result<usize, String> {
    let agent = crate::net::proxied_agent(port, Duration::from_secs(60)).map_err(|e| format!("{e:#}"))?;
    shared.policy.filter.update(&agent).map_err(|e| format!("{e:#}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn popup_clamping() {
        assert_eq!(clamp_popup((900.0, 80.0, 340.0, 500.0), 1000.0, 600.0), (656.0, 80.0, 340.0, 500.0));
        let (x, y, w, h) = clamp_popup((-50.0, -10.0, 5000.0, 5000.0), 800.0, 600.0);
        assert!(x >= 4.0 && y >= 0.0 && w <= 792.0 && y + h <= 600.0);
        let (_, _, _, h) = clamp_popup((0.0, 0.0, f64::MAX, -1.0), 800.0, 600.0);
        assert!(h >= 24.0);
    }

    #[test]
    fn permits_are_exact_and_bounded() {
        let p = Permits::default();
        let t = TabId(99_999);
        let prefs = security::page_url(PageName::Preferences);
        p.grant(t, &prefs);
        assert!(p.find(t, &prefs).is_some());
        assert!(p.find(t, &security::page_url(PageName::History)).is_none());
        assert!(p.find(TabId(1), &prefs).is_none());
        for i in 0..100 {
            p.grant(t, &format!("{}?q={i}", security::page_url(PageName::History)));
        }
        assert!(p.find(t, &prefs).is_none(), "old permits are evicted");
        p.forget(t);
        assert!(p.find(t, &format!("{}?q=99", security::page_url(PageName::History))).is_none());
    }
}
