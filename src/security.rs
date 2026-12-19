//! Security policy: scheme allowlist, internal-page origins, HTTPS-Only
//! decisions, IPC validation and download filename sanitising.
//!
//! Everything in this module is pure (no I/O) so it can be unit-tested and
//! reasoned about in isolation.

use std::borrow::Cow;
use std::net::IpAddr;

use serde::Deserialize;
use thiserror::Error;
use url::Url;

use crate::config::{DohProvider, SearchEngine, Theme};

/// Maximum length of any URL we accept from the user, a page or the engine.
pub const MAX_URL_LEN: usize = 8 * 1024;
/// Maximum size of a single IPC message.
pub const MAX_IPC_LEN: usize = 16 * 1024;
/// Maximum length of a title we store or display.
pub const MAX_TITLE_LEN: usize = 1024;

pub const INTERNAL_SCHEME: &str = "ferrum";

// ---------------------------------------------------------------------------
// Internal pages
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PageName {
    Home,
    Preferences,
    Downloads,
    History,
    Bookmarks,
    Addons,
    Protections,
    Privatebrowsing,
    About,
}

impl PageName {
    pub fn path(self) -> &'static str {
        match self {
            PageName::Home => "home",
            PageName::Preferences => "preferences",
            PageName::Downloads => "downloads",
            PageName::History => "history",
            PageName::Bookmarks => "bookmarks",
            PageName::Addons => "addons",
            PageName::Protections => "protections",
            PageName::Privatebrowsing => "privatebrowsing",
            PageName::About => "about",
        }
    }

    pub fn from_path(p: &str) -> Option<Self> {
        Some(match p {
            "home" | "newtab" => PageName::Home,
            "preferences" | "settings" => PageName::Preferences,
            "downloads" => PageName::Downloads,
            "history" => PageName::History,
            "bookmarks" => PageName::Bookmarks,
            "addons" => PageName::Addons,
            "protections" => PageName::Protections,
            "privatebrowsing" => PageName::Privatebrowsing,
            "about" | "ferrum" => PageName::About,
            _ => return None,
        })
    }
}

/// Origin under which the internal scheme is served on this platform.
///
/// WebView2 cannot serve real custom schemes, so wry maps them to
/// `https://<scheme>.localhost`; everywhere else the scheme is used directly.
pub fn internal_base() -> &'static str {
    if cfg!(windows) {
        "https://ferrum.localhost/"
    } else {
        "ferrum://localhost/"
    }
}

pub fn internal_url(path: &str) -> String {
    let mut s = String::with_capacity(internal_base().len() + path.len());
    s.push_str(internal_base());
    s.push_str(path.trim_start_matches('/'));
    s
}

pub fn page_url(page: PageName) -> String {
    internal_url(page.path())
}

pub fn is_internal_url(raw: &str) -> bool {
    Url::parse(raw).map(|u| is_internal(&u)).unwrap_or(false)
}

pub fn is_internal(u: &Url) -> bool {
    match (u.scheme(), u.host_str()) {
        (INTERNAL_SCHEME, Some("localhost")) => true,
        ("https", Some("ferrum.localhost")) => cfg!(windows),
        _ => false,
    }
}

/// The browser chrome (tab strip, toolbar, popups) lives under `/chrome/`.
pub fn is_chrome_origin(raw: &str) -> bool {
    Url::parse(raw)
        .map(|u| is_internal(&u) && u.path().starts_with("/chrome/"))
        .unwrap_or(false)
}

/// Is `raw` an internal *page* (not the chrome)? Returns its name.
pub fn internal_page_of(raw: &str) -> Option<PageName> {
    let u = Url::parse(raw).ok()?;
    if !is_internal(&u) {
        return None;
    }
    PageName::from_path(u.path().trim_start_matches('/'))
        .or_else(|| match u.path() {
            "/https-only" | "/blocked" => Some(PageName::About),
            _ => None,
        })
}

/// Convert an engine URL to what the omnibox shows (`about:` for internal).
pub fn display_url(raw: &str) -> Cow<'_, str> {
    if let Ok(u) = Url::parse(raw) {
        if is_internal(&u) {
            let path = u.path().trim_start_matches('/');
            return match path {
                "https-only" | "blocked" => {
                    let target = u
                        .query_pairs()
                        .find(|(k, _)| k == "url")
                        .map(|(_, v)| v.into_owned())
                        .unwrap_or_default();
                    Cow::Owned(target)
                }
                "home" => Cow::Borrowed(""),
                "privatebrowsing" => Cow::Borrowed(""),
                p => Cow::Owned(format!("about:{p}")),
            };
        }
    }
    Cow::Borrowed(raw)
}

// ---------------------------------------------------------------------------
// URL classification
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolved {
    /// A web URL that may be loaded (after HTTPS-Only checks).
    Web(Url),
    /// An internal `about:` page.
    Page(PageName),
    /// `about:blank`.
    Blank,
    /// Refused; the code selects the explanation on the blocked page
    /// (`toolong`, `unknown`, `scheme`, `internal`).
    Blocked(&'static str),
}

/// Resolve what the user typed in the omnibox into something loadable.
pub fn resolve_input(input: &str, engine: SearchEngine) -> Resolved {
    let input = input.trim();
    if input.is_empty() {
        return Resolved::Page(PageName::Home);
    }
    if input.len() > MAX_URL_LEN {
        return Resolved::Blocked("toolong");
    }
    let lower = input.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("about:") {
        if rest == "blank" {
            return Resolved::Blank;
        }
        return match PageName::from_path(rest) {
            Some(p) => Resolved::Page(p),
            None => Resolved::Blocked("unknown"),
        };
    }

    // Explicit scheme?
    if let Some(colon) = input.find(':') {
        let scheme = lower.get(..colon).unwrap_or("");
        let looks_like_scheme = !scheme.is_empty()
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '-' || c == '.');
        let rest = input.get(colon + 1..).unwrap_or("");
        // `localhost:8080` and `example.com:443/x` are host:port, not schemes.
        let host_port = rest.split('/').next().unwrap_or("").chars().all(|c| c.is_ascii_digit())
            && !rest.is_empty()
            && !rest.starts_with("//");
        if looks_like_scheme && !host_port {
            return match scheme {
                "http" | "https" => match Url::parse(input) {
                    Ok(u) if u.host_str().is_some() => Resolved::Web(u),
                    _ => search_url(input, engine),
                },
                "javascript" | "file" | "data" => Resolved::Blocked("scheme"),
                INTERNAL_SCHEME => Resolved::Blocked("internal"),
                _ if input.contains(' ') => search_url(input, engine),
                _ => Resolved::Blocked("scheme"),
            };
        }
    }

    if !input.contains(' ') && looks_like_host(input) {
        let candidate = format!("https://{input}");
        if let Ok(u) = Url::parse(&candidate) {
            if u.host_str().is_some() {
                return Resolved::Web(u);
            }
        }
    }
    search_url(input, engine)
}

fn search_url(q: &str, engine: SearchEngine) -> Resolved {
    match Url::parse(&engine.search_url(q)) {
        Ok(u) => Resolved::Web(u),
        Err(_) => Resolved::Blocked("scheme"),
    }
}

fn looks_like_host(s: &str) -> bool {
    let host = s.split(['/', '?', '#']).next().unwrap_or("");
    let host_no_port = match host.rsplit_once(':') {
        Some((h, p)) if !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()) => h,
        _ => host,
    };
    if host_no_port.eq_ignore_ascii_case("localhost") {
        return true;
    }
    if host_no_port.parse::<IpAddr>().is_ok()
        || host_no_port.trim_matches(['[', ']']).parse::<IpAddr>().is_ok()
    {
        return true;
    }
    let mut labels = host_no_port.split('.');
    let count = host_no_port.split('.').count();
    count >= 2
        && labels.all(|l| {
            !l.is_empty() && l.chars().all(|c| c.is_alphanumeric() || c == '-')
        })
        && host_no_port
            .rsplit('.')
            .next()
            .map(|tld| tld.len() >= 2 && !tld.chars().all(|c| c.is_ascii_digit()))
            .unwrap_or(false)
}

/// Decision for a navigation the engine is about to perform (any frame).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NavCheck {
    Allow,
    Block(&'static str),
}

/// Synchronous navigation gate used by the engine's navigation callback.
///
/// This may be called for sub-frames, so it only *allows* or *blocks*; it
/// never redirects. `internal_permit` is the internal URL Rust itself just
/// asked this view to load (if any).
pub fn check_navigation(raw: &str, internal_permit: Option<&str>) -> NavCheck {
    if raw.len() > MAX_URL_LEN {
        return NavCheck::Block("URL too long");
    }
    let Ok(u) = Url::parse(raw) else {
        return NavCheck::Block("malformed URL");
    };
    match u.scheme() {
        "https" | "http" if !is_internal(&u) => NavCheck::Allow,
        "about" if matches!(u.path(), "blank" | "srcdoc") => NavCheck::Allow,
        "blob" => NavCheck::Allow,
        _ if is_internal(&u) => match internal_permit {
            Some(p) if same_internal_resource(p, raw) => NavCheck::Allow,
            _ => NavCheck::Block("internal page requested by content"),
        },
        "javascript" => NavCheck::Block("javascript: navigation"),
        "file" => NavCheck::Block("file: navigation"),
        "data" => NavCheck::Block("data: navigation"),
        _ => NavCheck::Block("scheme not allowed"),
    }
}

pub fn same_internal_resource(a: &str, b: &str) -> bool {
    // Engines may normalise a trailing slash or the query encoding.
    match (Url::parse(a), Url::parse(b)) {
        (Ok(x), Ok(y)) => x.path() == y.path() && x.query() == y.query(),
        _ => false,
    }
}

/// What to do once the *main frame* has committed to loading `url`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MainFrameAction {
    Continue,
    /// HTTPS-Only: probe the https:// variant, then load it or show the
    /// interstitial.
    UpgradeToHttps { https: Url, http: Url },
    /// Reload without tracking parameters.
    Strip(Url),
}

pub fn main_frame_action(
    raw: &str,
    https_only: bool,
    is_exception: impl Fn(&str) -> bool,
    strip: bool,
) -> MainFrameAction {
    let Ok(parsed) = Url::parse(raw) else {
        return MainFrameAction::Continue;
    };
    // Strip first, so the upgraded request never carries tracking parameters.
    let stripped = if strip && matches!(parsed.scheme(), "http" | "https") {
        crate::adblock::strip_tracking_params(&parsed)
    } else {
        None
    };
    let u = stripped.clone().unwrap_or(parsed);
    if u.scheme() == "http" && https_only {
        if let Some(host) = u.host_str() {
            if !is_local_host(host) && !is_exception(host) {
                let mut https = u.clone();
                if https.set_scheme("https").is_ok() {
                    if https.port() == Some(80) {
                        let _ = https.set_port(None);
                    }
                    return MainFrameAction::UpgradeToHttps { https, http: u };
                }
            }
        }
    }
    if let Some(clean) = stripped {
        return MainFrameAction::Strip(clean);
    }
    MainFrameAction::Continue
}

/// Hosts exempt from HTTPS-Only (loopback, private networks, `.local`…).
pub fn is_local_host(host: &str) -> bool {
    let h = host.trim_matches(['[', ']']).to_ascii_lowercase();
    if h == "localhost" || h.ends_with(".localhost") {
        return true;
    }
    for suffix in [".local", ".lan", ".home.arpa", ".internal", ".test"] {
        if h.ends_with(suffix) {
            return true;
        }
    }
    match h.parse::<IpAddr>() {
        Ok(IpAddr::V4(v4)) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
        Ok(IpAddr::V6(v6)) => {
            v6.is_loopback()
                || (v6.segments().first().copied().unwrap_or(0) & 0xfe00) == 0xfc00
                || (v6.segments().first().copied().unwrap_or(0) & 0xffc0) == 0xfe80
        }
        Err(_) => false,
    }
}

/// Registrable-ish site key used for first-party grouping and shield
/// exceptions. Uses the last two labels (three for common 2nd-level ccTLDs).
pub fn site_of(host: &str) -> String {
    let h = host.trim_end_matches('.').to_ascii_lowercase();
    if h.parse::<IpAddr>().is_ok() || h.starts_with('[') {
        return h;
    }
    let labels: Vec<&str> = h.split('.').collect();
    let n = labels.len();
    if n <= 2 {
        return h;
    }
    let second = labels.get(n - 2).copied().unwrap_or("");
    let take = if matches!(second, "co" | "com" | "org" | "net" | "ac" | "gov" | "edu" | "ne" | "or")
        && labels.get(n - 1).map(|t| t.len() == 2).unwrap_or(false)
    {
        3
    } else {
        2
    };
    labels
        .get(n.saturating_sub(take)..)
        .map(|s| s.join("."))
        .unwrap_or(h)
}

// ---------------------------------------------------------------------------
// IPC
// ---------------------------------------------------------------------------

#[derive(Debug, Error, PartialEq, Eq)]
pub enum IpcError {
    #[error("message exceeds {MAX_IPC_LEN} bytes")]
    TooLarge,
    #[error("malformed or unknown message: {0}")]
    Malformed(String),
    #[error("field `{0}` failed validation")]
    Invalid(&'static str),
    #[error("message not permitted from this origin")]
    Forbidden,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PopupKind {
    AppMenu,
    AllTabs,
    Downloads,
    TabMenu,
    Shield,
    Urlbar,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowAction {
    Minimize,
    Maximize,
    Close,
    Drag,
    ResizeTop,
    ResizeTopLeft,
    ResizeTopRight,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadAction {
    Keep,
    Remove,
    Clear,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeyCombo {
    pub key: String,
    #[serde(default)]
    pub ctrl: bool,
    #[serde(default)]
    pub shift: bool,
    #[serde(default)]
    pub alt: bool,
    #[serde(default)]
    pub meta: bool,
}

/// Messages the privileged chrome (tab strip / toolbar / popups) may send.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case", deny_unknown_fields)]
pub enum ChromeMsg {
    Ready,
    NewTab,
    CloseTab { id: u64 },
    SelectTab { id: u64 },
    MoveTab { id: u64, to: u32 },
    PinTab { id: u64, pinned: bool },
    DuplicateTab { id: u64 },
    ReloadTab { id: u64 },
    CloseOtherTabs { id: u64 },
    Navigate { input: String },
    OpenUrl { url: String, new_tab: bool },
    Back,
    Forward,
    Reload,
    Stop,
    Home,
    ToggleBookmark,
    RemoveBookmark { id: i64 },
    ToggleBookmarksBar,
    OpenPage { page: PageName },
    Suggest { query: String },
    PopupOpen { kind: PopupKind, x: f64, y: f64, w: f64, h: f64, tab: Option<u64> },
    PopupResize { h: f64 },
    PopupHighlight { index: i32 },
    PopupClose,
    Print,
    ReaderMode,
    ToggleSidebar,
    DownloadsSeen,
    Window { action: WindowAction },
    Key(KeyCombo),
    NewWindow { private: bool },
    Download { id: u64, action: DownloadAction },
    Zoom { delta: i32 },
    SetShield { enabled: bool },
    ReopenClosed,
    Quit,
}

/// Preference changes the `about:preferences` page may request.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "key", content = "value", rename_all = "snake_case", deny_unknown_fields)]
pub enum PrefChange {
    Theme(Theme),
    SearchEngine(SearchEngine),
    Homepage(String),
    HttpsOnly(bool),
    Doh(DohProvider),
    DohStrict(bool),
    BlockTrackers(bool),
    CosmeticFiltering(bool),
    StripTrackingParams(bool),
    TabSuspendMinutes(u32),
    ShowBookmarksBar(bool),
    LoadFavicons(bool),
    Autoplay(bool),
    Javascript(bool),
    BlockPopups(bool),
    AutoUpdateFilters(bool),
    UseSystemTitlebar(bool),
}

/// Messages a content view may send. Only `Key` is accepted from web pages;
/// everything else requires the view to be showing an internal page.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case", deny_unknown_fields)]
pub enum ContentMsg {
    Key(KeyCombo),
    Search { query: String },
    SetPref { pref: PrefChange },
    ClearHistory,
    DeleteHistory { id: i64 },
    RemoveBookmark { id: i64 },
    ClearSiteData,
    Download { id: u64, action: DownloadAction },
    HttpsContinue { url: String },
    OpenPage { page: PageName },
    UpdateFilters,
    RemoveTopSite { url: String },
    RemoveShieldException { site: String },
    OpenUrl { url: String },
    HistorySearch { query: String },
    Back,
}

fn check_len(s: &str, max: usize, field: &'static str) -> Result<(), IpcError> {
    if s.len() > max || s.chars().any(|c| c == '\0') {
        Err(IpcError::Invalid(field))
    } else {
        Ok(())
    }
}

fn finite(v: f64, field: &'static str) -> Result<(), IpcError> {
    if v.is_finite() && (-100_000.0..=100_000.0).contains(&v) {
        Ok(())
    } else {
        Err(IpcError::Invalid(field))
    }
}

fn check_key(k: &KeyCombo) -> Result<(), IpcError> {
    check_len(&k.key, 32, "key")
}

pub fn parse_chrome_msg(raw: &str, origin: &str) -> Result<ChromeMsg, IpcError> {
    if raw.len() > MAX_IPC_LEN {
        return Err(IpcError::TooLarge);
    }
    if !is_chrome_origin(origin) {
        return Err(IpcError::Forbidden);
    }
    let msg: ChromeMsg =
        serde_json::from_str(raw).map_err(|e| IpcError::Malformed(e.to_string()))?;
    match &msg {
        ChromeMsg::Navigate { input } => check_len(input, MAX_URL_LEN, "input")?,
        ChromeMsg::OpenUrl { url, .. } => check_len(url, MAX_URL_LEN, "url")?,
        ChromeMsg::Suggest { query } => check_len(query, 512, "query")?,
        ChromeMsg::PopupOpen { x, y, w, h, .. } => {
            finite(*x, "x")?;
            finite(*y, "y")?;
            finite(*w, "w")?;
            finite(*h, "h")?;
        }
        ChromeMsg::PopupResize { h } => finite(*h, "h")?,
        ChromeMsg::Key(k) => check_key(k)?,
        ChromeMsg::Zoom { delta } if !(-1..=1).contains(delta) => {
            return Err(IpcError::Invalid("delta"));
        }
        _ => {}
    }
    Ok(msg)
}

pub fn parse_content_msg(raw: &str, origin: &str) -> Result<ContentMsg, IpcError> {
    if raw.len() > MAX_IPC_LEN {
        return Err(IpcError::TooLarge);
    }
    let msg: ContentMsg =
        serde_json::from_str(raw).map_err(|e| IpcError::Malformed(e.to_string()))?;
    let internal = Url::parse(origin).map(|u| is_internal(&u)).unwrap_or(false)
        && !is_chrome_origin(origin);
    match &msg {
        ContentMsg::Key(k) => check_key(k)?,
        _ if !internal => return Err(IpcError::Forbidden),
        ContentMsg::Search { query } => check_len(query, 2048, "query")?,
        ContentMsg::SetPref { pref: PrefChange::Homepage(h) } => {
            if !crate::config::is_valid_homepage(h) {
                return Err(IpcError::Invalid("homepage"));
            }
        }
        ContentMsg::SetPref { pref: PrefChange::TabSuspendMinutes(m) } => {
            if *m > crate::config::MAX_SUSPEND_MINUTES {
                return Err(IpcError::Invalid("tab_suspend_minutes"));
            }
        }
        ContentMsg::HttpsContinue { url } => {
            // Only the HTTPS-Only interstitial may ask to continue over HTTP,
            // and only for the URL it was shown for.
            check_len(url, MAX_URL_LEN, "url")?;
            let page = Url::parse(origin).map_err(|_| IpcError::Forbidden)?;
            if page.path() != "/https-only" {
                return Err(IpcError::Forbidden);
            }
            let shown = page
                .query_pairs()
                .find(|(k, _)| k == "url")
                .map(|(_, v)| v.into_owned());
            if shown.as_deref() != Some(url.as_str()) {
                return Err(IpcError::Forbidden);
            }
            let target = Url::parse(url).map_err(|_| IpcError::Invalid("url"))?;
            if target.scheme() != "http" || target.host_str().is_none() {
                return Err(IpcError::Invalid("url"));
            }
        }
        ContentMsg::RemoveTopSite { url } => check_len(url, MAX_URL_LEN, "url")?,
        ContentMsg::RemoveShieldException { site } => check_len(site, 253, "site")?,
        ContentMsg::HistorySearch { query } => check_len(query, 256, "query")?,
        ContentMsg::OpenUrl { url } => {
            check_len(url, MAX_URL_LEN, "url")?;
            if safe_href(url).is_none() {
                return Err(IpcError::Invalid("url"));
            }
        }
        _ => {}
    }
    Ok(msg)
}

// ---------------------------------------------------------------------------
// Downloads
// ---------------------------------------------------------------------------

const DANGEROUS_EXTENSIONS: &[&str] = &[
    "exe", "msi", "msix", "msp", "com", "scr", "pif", "bat", "cmd", "ps1", "psm1", "vbs", "vbe",
    "js", "jse", "wsf", "wsh", "hta", "cpl", "reg", "lnk", "inf", "jar", "sh", "bash", "zsh",
    "command", "run", "bin", "app", "dmg", "pkg", "deb", "rpm", "appimage", "apk", "py", "pl",
    "rb", "iso", "img", "vhd", "vhdx", "docm", "xlsm", "pptm", "scf", "url", "msc", "gadget",
    "application", "appref-ms", "dll", "sys", "drv", "elf", "xpi", "crx", "desktop",
];

const DOCUMENT_EXTENSIONS: &[&str] = &[
    "pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "txt", "jpg", "jpeg", "png", "gif", "mp3",
    "mp4", "zip", "csv", "rtf", "odt", "html", "htm", "webp", "svg", "mov",
];

const WINDOWS_RESERVED: &[&str] = &[
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

const MAX_FILENAME_BYTES: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SafeFilename {
    pub name: String,
    /// Executable / script / installer type.
    pub dangerous: bool,
    /// Looks like a document but is really executable (`invoice.pdf.exe`).
    pub deceptive: bool,
}

fn is_bidi_or_invisible(c: char) -> bool {
    matches!(c,
        '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
        | '\u{FEFF}' | '\u{061C}' | '\u{180E}')
}

/// Turn an untrusted, server-suggested filename into a safe leaf name.
///
/// * strips any directory component (`../`, `C:\`, `/etc/`) — no traversal;
/// * removes control, bidi-override and zero-width characters (RTLO spoofing);
/// * replaces characters reserved on Windows/macOS/Linux;
/// * avoids reserved device names and hidden/dot files;
/// * truncates to a safe byte length while keeping the extension;
/// * flags dangerous and double-extension names.
pub fn sanitize_filename(untrusted: &str) -> SafeFilename {
    let leaf = untrusted
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("");
    let mut cleaned = String::with_capacity(leaf.len());
    for c in leaf.chars() {
        if c.is_control() || is_bidi_or_invisible(c) {
            continue;
        }
        let c = match c {
            '<' | '>' | ':' | '"' | '|' | '?' | '*' => '_',
            c if c.is_whitespace() => ' ',
            c => c,
        };
        cleaned.push(c);
    }
    let mut name = cleaned
        .trim()
        .trim_start_matches('.')
        .trim_end_matches(['.', ' '])
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if name.is_empty() {
        name = "download".to_owned();
    }

    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() && !e.is_empty() && e.len() <= 16 => {
            (s.to_owned(), Some(e.to_ascii_lowercase()))
        }
        _ => (name.clone(), None),
    };
    let base_stem = stem.split('.').next().unwrap_or("").to_ascii_lowercase();
    let stem = if WINDOWS_RESERVED.contains(&base_stem.as_str()) {
        format!("_{stem}")
    } else {
        stem
    };

    let dangerous = ext
        .as_deref()
        .map(|e| DANGEROUS_EXTENSIONS.contains(&e))
        .unwrap_or(false);
    let inner_ext = stem.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase());
    let deceptive = dangerous
        && inner_ext
            .as_deref()
            .map(|e| DOCUMENT_EXTENSIONS.contains(&e))
            .unwrap_or(false);

    // Truncate on a char boundary, preserving the extension.
    let ext_len = ext.as_ref().map(|e| e.len() + 1).unwrap_or(0);
    let budget = MAX_FILENAME_BYTES.saturating_sub(ext_len).max(1);
    let mut stem_trunc = String::with_capacity(budget.min(stem.len()));
    for c in stem.chars() {
        if stem_trunc.len() + c.len_utf8() > budget {
            break;
        }
        stem_trunc.push(c);
    }
    let name = match ext {
        Some(e) => format!("{stem_trunc}.{e}"),
        None => stem_trunc,
    };
    SafeFilename { name, dangerous, deceptive }
}

// ---------------------------------------------------------------------------
// HTML escaping for internal pages
// ---------------------------------------------------------------------------

/// Escape text for HTML element *and* attribute contexts.
pub fn escape_html(s: &str) -> Cow<'_, str> {
    if !s.contains(['&', '<', '>', '"', '\'']) {
        return Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len() + 16);
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    Cow::Owned(out)
}

/// Only http(s) URLs may become clickable links on internal pages.
pub fn safe_href(raw: &str) -> Option<&str> {
    let u = Url::parse(raw).ok()?;
    matches!(u.scheme(), "http" | "https").then_some(raw)
}

/// Truncate a string to at most `max` bytes on a char boundary.
pub fn truncate(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s.get(..end).unwrap_or("")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_hosts_and_searches() {
        let e = SearchEngine::DuckDuckGo;
        assert_eq!(
            resolve_input("example.com", e),
            Resolved::Web(Url::parse("https://example.com/").unwrap())
        );
        assert_eq!(
            resolve_input("localhost:8080", e),
            Resolved::Web(Url::parse("https://localhost:8080/").unwrap())
        );
        assert!(matches!(resolve_input("rust borrow checker", e), Resolved::Web(u) if u.host_str() == Some("duckduckgo.com")));
        assert_eq!(resolve_input("about:preferences", e), Resolved::Page(PageName::Preferences));
        assert!(matches!(resolve_input("javascript:alert(1)", e), Resolved::Blocked(_)));
        assert!(matches!(resolve_input("file:///etc/passwd", e), Resolved::Blocked(_)));
        assert!(matches!(resolve_input("ferrum://localhost/preferences", e), Resolved::Blocked(_)));
        assert!(matches!(resolve_input("data:text/html,hi", e), Resolved::Blocked(_)));
    }

    #[test]
    fn navigation_gate() {
        assert_eq!(check_navigation("https://a.example/", None), NavCheck::Allow);
        assert_eq!(check_navigation("about:blank", None), NavCheck::Allow);
        assert!(matches!(check_navigation("javascript:alert(1)", None), NavCheck::Block(_)));
        assert!(matches!(check_navigation("file:///etc/passwd", None), NavCheck::Block(_)));
        assert!(matches!(check_navigation("ms-settings:", None), NavCheck::Block(_)));
        let p = page_url(PageName::Preferences);
        assert!(matches!(check_navigation(&p, None), NavCheck::Block(_)));
        assert_eq!(check_navigation(&p, Some(&p)), NavCheck::Allow);
        let h = page_url(PageName::History);
        assert!(matches!(check_navigation(&h, Some(&p)), NavCheck::Block(_)));
    }

    #[test]
    fn https_only_upgrade() {
        let a = main_frame_action("http://example.com/x", true, |_| false, true);
        assert!(matches!(a, MainFrameAction::UpgradeToHttps { ref https, .. } if https.as_str() == "https://example.com/x"));
        assert_eq!(main_frame_action("http://192.168.1.1/", true, |_| false, true), MainFrameAction::Continue);
        assert_eq!(main_frame_action("http://example.com/", true, |h| h == "example.com", true), MainFrameAction::Continue);
        assert_eq!(main_frame_action("http://example.com/", false, |_| false, true), MainFrameAction::Continue);
        assert!(matches!(
            main_frame_action("https://e.com/?utm_source=x&id=1", true, |_| false, true),
            MainFrameAction::Strip(u) if u.as_str() == "https://e.com/?id=1"
        ));
        assert!(matches!(
            main_frame_action("http://e.com/?fbclid=1&id=2", true, |_| false, true),
            MainFrameAction::UpgradeToHttps { https, .. } if https.as_str() == "https://e.com/?id=2"
        ));
    }

    #[test]
    fn chrome_ipc_validation() {
        let chrome = internal_url("chrome/index.html");
        assert!(parse_chrome_msg(r#"{"cmd":"new_tab"}"#, &chrome).is_ok());
        assert_eq!(parse_chrome_msg(r#"{"cmd":"new_tab"}"#, "https://evil.example/"), Err(IpcError::Forbidden));
        assert!(matches!(parse_chrome_msg(r#"{"cmd":"exec","arg":"rm -rf /"}"#, &chrome), Err(IpcError::Malformed(_))));
        assert!(matches!(parse_chrome_msg(r#"{"cmd":"close_tab","id":1,"x":2}"#, &chrome), Err(IpcError::Malformed(_))));
        assert!(matches!(parse_chrome_msg(r#"{"cmd":"close_tab","id":-1}"#, &chrome), Err(IpcError::Malformed(_))));
        let big = format!(r#"{{"cmd":"navigate","input":"{}"}}"#, "a".repeat(MAX_IPC_LEN));
        assert_eq!(parse_chrome_msg(&big, &chrome), Err(IpcError::TooLarge));
        assert!(parse_chrome_msg(r#"{"cmd":"zoom","delta":5}"#, &chrome).is_err());
        assert!(parse_chrome_msg(r#"{"cmd":"popup_open","kind":"app_menu","x":1e309,"y":0,"w":1,"h":1,"tab":null}"#, &chrome).is_err());
    }

    #[test]
    fn content_ipc_validation() {
        let web = "https://evil.example/";
        let prefs = page_url(PageName::Preferences);
        assert!(parse_content_msg(r#"{"cmd":"key","key":"t","ctrl":true}"#, web).is_ok());
        assert_eq!(parse_content_msg(r#"{"cmd":"clear_history"}"#, web), Err(IpcError::Forbidden));
        assert!(parse_content_msg(r#"{"cmd":"clear_history"}"#, &prefs).is_ok());
        assert!(parse_content_msg(r#"{"cmd":"set_pref","pref":{"key":"https_only","value":false}}"#, &prefs).is_ok());
        assert!(parse_content_msg(r#"{"cmd":"set_pref","pref":{"key":"homepage","value":"javascript:x"}}"#, &prefs).is_err());
        // HTTPS continue only from the interstitial, only for its own URL.
        let target = "http://example.com/";
        let mut inter = Url::parse(&internal_url("https-only")).unwrap();
        inter.query_pairs_mut().append_pair("url", target);
        let ok = format!(r#"{{"cmd":"https_continue","url":"{target}"}}"#);
        assert!(parse_content_msg(&ok, inter.as_str()).is_ok());
        assert_eq!(parse_content_msg(&ok, &prefs), Err(IpcError::Forbidden));
        let other = r#"{"cmd":"https_continue","url":"http://other.example/"}"#;
        assert_eq!(parse_content_msg(other, inter.as_str()), Err(IpcError::Forbidden));
        // The chrome origin is not a content page.
        let chrome = internal_url("chrome/index.html");
        assert_eq!(parse_content_msg(r#"{"cmd":"clear_history"}"#, &chrome), Err(IpcError::Forbidden));
    }

    #[test]
    fn filename_sanitizer() {
        assert_eq!(sanitize_filename("../../etc/passwd").name, "passwd");
        assert_eq!(sanitize_filename("..\\..\\Windows\\evil.dll").name, "evil.dll");
        assert!(sanitize_filename("..\\..\\Windows\\evil.dll").dangerous);
        assert_eq!(sanitize_filename(".bashrc").name, "bashrc");
        assert_eq!(sanitize_filename("").name, "download");
        assert_eq!(sanitize_filename("...").name, "download");
        assert_eq!(sanitize_filename("CON.txt").name, "_CON.txt");
        assert_eq!(sanitize_filename("a<b>c:d.txt").name, "a_b_c_d.txt");
        let rtlo = sanitize_filename("invoice\u{202E}fdp.exe");
        assert_eq!(rtlo.name, "invoicefdp.exe");
        assert!(rtlo.dangerous);
        let dbl = sanitize_filename("invoice.pdf.exe");
        assert!(dbl.dangerous && dbl.deceptive);
        assert!(!sanitize_filename("report.pdf").dangerous);
        assert!(sanitize_filename("setup.SH").dangerous);
        let long = sanitize_filename(&format!("{}.zip", "é".repeat(400)));
        assert!(long.name.len() <= MAX_FILENAME_BYTES && long.name.ends_with(".zip"));
    }

    #[test]
    fn escaping_and_display() {
        assert_eq!(escape_html("<a href=\"x\">'&"), "&lt;a href=&quot;x&quot;&gt;&#39;&amp;");
        assert_eq!(display_url(&page_url(PageName::Preferences)), "about:preferences");
        assert_eq!(display_url("https://example.com/"), "https://example.com/");
        assert_eq!(safe_href("javascript:alert(1)"), None);
        assert_eq!(truncate("héllo", 2), "h");
    }

    #[test]
    fn sites_and_local_hosts() {
        assert_eq!(site_of("www.bbc.co.uk"), "bbc.co.uk");
        assert_eq!(site_of("a.b.example.com"), "example.com");
        assert!(is_local_host("127.0.0.1"));
        assert!(is_local_host("printer.local"));
        assert!(is_local_host("[::1]"));
        assert!(!is_local_host("example.com"));
    }
}
