//! User settings, theme tokens and on-disk configuration.
//!
//! Settings are stored as JSON and always written atomically (write to a
//! temporary file in the same directory, `fsync`, then `rename`), so a crash
//! can never leave a half-written config behind.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

/// Hard cap on the size of any config file we are willing to read.
const MAX_CONFIG_BYTES: u64 = 1024 * 1024;

pub const APP_NAME: &str = "Ferrum";
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

// ---------------------------------------------------------------------------
// Theme tokens (Proton design system)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Theme {
    #[default]
    Dark,
    Light,
}

/// Every colour the UI uses. The CSS custom properties served to the browser
/// chrome and the internal pages are generated from this one table.
pub struct ThemeTokens {
    pub frame: &'static str,
    pub frame_inactive: &'static str,
    pub toolbar: &'static str,
    pub toolbar_text: &'static str,
    pub tab_selected: &'static str,
    pub tab_hover: &'static str,
    pub field: &'static str,
    pub field_focus: &'static str,
    pub field_text: &'static str,
    pub button_hover: &'static str,
    pub button_active: &'static str,
    pub accent: &'static str,
    pub accent_hover: &'static str,
    pub focus_ring: &'static str,
    pub tab_line: &'static str,
    pub text: &'static str,
    pub text_secondary: &'static str,
    pub popup: &'static str,
    pub popup_border: &'static str,
    pub separator: &'static str,
    pub page_bg: &'static str,
    pub card: &'static str,
    pub danger: &'static str,
    pub warning: &'static str,
    pub success: &'static str,
    pub private_frame: &'static str,
    pub private_accent: &'static str,
    pub shadow: &'static str,
}

pub const DARK: ThemeTokens = ThemeTokens {
    frame: "#1c1b22",
    frame_inactive: "#1f1e25",
    toolbar: "#2b2a33",
    toolbar_text: "#fbfbfe",
    tab_selected: "#42414d",
    tab_hover: "rgba(251,251,254,0.08)",
    field: "#1c1b22",
    field_focus: "#42414d",
    field_text: "#fbfbfe",
    button_hover: "rgba(251,251,254,0.14)",
    button_active: "rgba(251,251,254,0.22)",
    accent: "#00ddff",
    accent_hover: "#80ebff",
    focus_ring: "#00ddff",
    tab_line: "#00ddff",
    text: "#fbfbfe",
    text_secondary: "#cfcfd8",
    popup: "#42414d",
    popup_border: "#52525e",
    separator: "rgba(251,251,254,0.12)",
    page_bg: "#2b2a33",
    card: "#42414d",
    danger: "#ff848b",
    warning: "#ffd567",
    success: "#54ffbd",
    private_frame: "#25003e",
    private_accent: "#c689ff",
    shadow: "0 0 4px rgba(0,0,0,0.4)",
};

pub const LIGHT: ThemeTokens = ThemeTokens {
    frame: "#f0f0f4",
    frame_inactive: "#ebebef",
    toolbar: "#f9f9fb",
    toolbar_text: "#15141a",
    tab_selected: "#ffffff",
    tab_hover: "rgba(21,20,26,0.07)",
    field: "#f0f0f4",
    field_focus: "#ffffff",
    field_text: "#15141a",
    button_hover: "rgba(21,20,26,0.09)",
    button_active: "rgba(21,20,26,0.16)",
    accent: "#0061e0",
    accent_hover: "#0250bb",
    focus_ring: "#0061e0",
    tab_line: "#0061e0",
    text: "#15141a",
    text_secondary: "#5b5b66",
    popup: "#ffffff",
    popup_border: "#cfcfd8",
    separator: "rgba(21,20,26,0.12)",
    page_bg: "#f9f9fb",
    card: "#ffffff",
    danger: "#d7264c",
    warning: "#ffa436",
    success: "#017a40",
    private_frame: "#25003e",
    private_accent: "#8000d7",
    shadow: "0 0 4px rgba(0,0,0,0.18)",
};

impl Theme {
    pub fn tokens(self) -> &'static ThemeTokens {
        match self {
            Theme::Dark => &DARK,
            Theme::Light => &LIGHT,
        }
    }

    /// Generate the `:root { --token: value }` stylesheet for this theme.
    pub fn css(self) -> String {
        let t = self.tokens();
        let pairs: [(&str, &str); 28] = [
            ("frame", t.frame),
            ("frame-inactive", t.frame_inactive),
            ("toolbar", t.toolbar),
            ("toolbar-text", t.toolbar_text),
            ("tab-selected", t.tab_selected),
            ("tab-hover", t.tab_hover),
            ("field", t.field),
            ("field-focus", t.field_focus),
            ("field-text", t.field_text),
            ("button-hover", t.button_hover),
            ("button-active", t.button_active),
            ("accent", t.accent),
            ("accent-hover", t.accent_hover),
            ("focus-ring", t.focus_ring),
            ("tab-line", t.tab_line),
            ("text", t.text),
            ("text-secondary", t.text_secondary),
            ("popup", t.popup),
            ("popup-border", t.popup_border),
            ("separator", t.separator),
            ("page-bg", t.page_bg),
            ("card", t.card),
            ("danger", t.danger),
            ("warning", t.warning),
            ("success", t.success),
            ("private-frame", t.private_frame),
            ("private-accent", t.private_accent),
            ("shadow", t.shadow),
        ];
        let mut css = String::with_capacity(1400);
        css.push_str(":root{color-scheme:");
        css.push_str(if self == Theme::Dark { "dark" } else { "light" });
        css.push(';');
        for (k, v) in pairs {
            css.push_str("--");
            css.push_str(k);
            css.push(':');
            css.push_str(v);
            css.push(';');
        }
        css.push('}');
        css
    }

    /// Window background colour (RGBA) used behind the webviews.
    pub fn frame_rgba(self) -> (u8, u8, u8, u8) {
        match self {
            Theme::Dark => (0x1c, 0x1b, 0x22, 0xff),
            Theme::Light => (0xf0, 0xf0, 0xf4, 0xff),
        }
    }

    pub fn page_rgba(self) -> (u8, u8, u8, u8) {
        match self {
            Theme::Dark => (0x2b, 0x2a, 0x33, 0xff),
            Theme::Light => (0xf9, 0xf9, 0xfb, 0xff),
        }
    }
}

// ---------------------------------------------------------------------------
// Search engines & DNS-over-HTTPS
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SearchEngine {
    #[default]
    DuckDuckGo,
    Google,
    Bing,
    Startpage,
    Brave,
}

impl SearchEngine {
    pub const ALL: [SearchEngine; 5] = [
        SearchEngine::DuckDuckGo,
        SearchEngine::Google,
        SearchEngine::Bing,
        SearchEngine::Startpage,
        SearchEngine::Brave,
    ];

    pub fn label(self) -> &'static str {
        match self {
            SearchEngine::DuckDuckGo => "DuckDuckGo",
            SearchEngine::Google => "Google",
            SearchEngine::Bing => "Bing",
            SearchEngine::Startpage => "Startpage",
            SearchEngine::Brave => "Brave Search",
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            SearchEngine::DuckDuckGo => "duck_duck_go",
            SearchEngine::Google => "google",
            SearchEngine::Bing => "bing",
            SearchEngine::Startpage => "startpage",
            SearchEngine::Brave => "brave",
        }
    }


    fn base(self) -> &'static str {
        match self {
            SearchEngine::DuckDuckGo => "https://duckduckgo.com/",
            SearchEngine::Google => "https://www.google.com/search",
            SearchEngine::Bing => "https://www.bing.com/search",
            SearchEngine::Startpage => "https://www.startpage.com/do/search",
            SearchEngine::Brave => "https://search.brave.com/search",
        }
    }

    /// Build a search URL; the query is encoded by `url`, never concatenated.
    pub fn search_url(self, query: &str) -> String {
        match url::Url::parse(self.base()) {
            Ok(mut u) => {
                u.query_pairs_mut().append_pair("q", query);
                u.into()
            }
            // The base URLs are compile-time constants; this is unreachable in
            // practice but we still refuse to panic.
            Err(_) => "about:blank".to_owned(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DohProvider {
    Off,
    #[default]
    Cloudflare,
    Quad9,
}

impl DohProvider {
    pub fn label(&self) -> &'static str {
        match self {
            DohProvider::Off => "Off (use system resolver)",
            DohProvider::Cloudflare => "Cloudflare (1.1.1.1)",
            DohProvider::Quad9 => "Quad9 (9.9.9.9)",
        }
    }

    /// RFC 8484 endpoint. Addressed by IP so no bootstrap DNS lookup is needed;
    /// both providers' certificates carry these IPs as subject alt names.
    pub fn endpoint(&self) -> Option<&'static str> {
        match self {
            DohProvider::Off => None,
            DohProvider::Cloudflare => Some("https://1.1.1.1/dns-query"),
            DohProvider::Quad9 => Some("https://9.9.9.9/dns-query"),
        }
    }
}

// ---------------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub theme: Theme,
    pub search_engine: SearchEngine,
    /// `about:home` or an https:// URL.
    pub homepage: String,
    pub https_only: bool,
    pub doh: DohProvider,
    /// When DoH fails, refuse to fall back to the system resolver.
    pub doh_strict: bool,
    pub block_trackers: bool,
    pub cosmetic_filtering: bool,
    pub strip_tracking_params: bool,
    /// Unload background tabs after this many minutes (0 = never).
    pub tab_suspend_minutes: u32,
    pub show_bookmarks_bar: bool,
    pub load_favicons: bool,
    pub autoplay: bool,
    pub javascript: bool,
    pub block_popups: bool,
    pub auto_update_filters: bool,
    pub use_system_titlebar: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: Theme::Dark,
            search_engine: SearchEngine::DuckDuckGo,
            homepage: "about:home".to_owned(),
            https_only: true,
            doh: DohProvider::Cloudflare,
            doh_strict: false,
            block_trackers: true,
            cosmetic_filtering: true,
            strip_tracking_params: true,
            tab_suspend_minutes: 30,
            show_bookmarks_bar: true,
            load_favicons: true,
            autoplay: false,
            javascript: true,
            block_popups: true,
            auto_update_filters: true,
            use_system_titlebar: false,
        }
    }
}

/// Upper bound for the suspension timeout (one week) to keep arithmetic sane.
pub const MAX_SUSPEND_MINUTES: u32 = 7 * 24 * 60;

impl Settings {
    /// Clamp any value that may have been hand-edited on disk.
    pub fn sanitized(mut self) -> Self {
        if self.tab_suspend_minutes > MAX_SUSPEND_MINUTES {
            self.tab_suspend_minutes = MAX_SUSPEND_MINUTES;
        }
        if !is_valid_homepage(&self.homepage) {
            self.homepage = "about:home".to_owned();
        }
        self
    }

    pub fn load(path: &Path) -> Self {
        match read_bounded(path) {
            Ok(Some(bytes)) => match serde_json::from_slice::<Settings>(&bytes) {
                Ok(s) => s.sanitized(),
                Err(e) => {
                    log::warn!("settings file is invalid ({e}); using defaults");
                    Settings::default()
                }
            },
            Ok(None) => Settings::default(),
            Err(e) => {
                log::warn!("cannot read settings ({e:#}); using defaults");
                Settings::default()
            }
        }
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let json = serde_json::to_vec_pretty(self).context("serialize settings")?;
        atomic_write(path, &json)
    }
}

pub fn is_valid_homepage(s: &str) -> bool {
    if s == "about:home" || s == "about:blank" {
        return true;
    }
    s.len() <= 2048
        && url::Url::parse(s)
            .map(|u| u.scheme() == "https" && u.host_str().is_some())
            .unwrap_or(false)
}

/// Read a file, refusing anything larger than [`MAX_CONFIG_BYTES`].
pub fn read_bounded(path: &Path) -> Result<Option<Vec<u8>>> {
    read_bounded_large(path, MAX_CONFIG_BYTES)
}

/// Read a file, refusing anything larger than `max` bytes.
pub fn read_bounded_large(path: &Path, max: u64) -> Result<Option<Vec<u8>>> {
    let file = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("open {}", path.display())),
    };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    if len > max {
        bail!("{} is too large ({len} bytes)", path.display());
    }
    let mut buf = Vec::with_capacity(usize::try_from(len).unwrap_or(0));
    file.take(max.saturating_add(1)).read_to_end(&mut buf)?;
    if u64::try_from(buf.len()).unwrap_or(u64::MAX) > max {
        bail!("{} grew past the size limit while reading", path.display());
    }
    Ok(Some(buf))
}

/// Crash-safe file replacement: temp file + fsync + rename.
pub fn atomic_write(path: &Path, data: &[u8]) -> Result<()> {
    let dir = path
        .parent()
        .context("config path has no parent directory")?;
    fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .context("config path has no file name")?;
    let tmp = dir.join(format!(".{file_name}.{}.tmp", std::process::id()));
    {
        let mut f = File::create(&tmp).with_context(|| format!("create {}", tmp.display()))?;
        f.write_all(data)?;
        f.sync_all()?;
    }
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(e).with_context(|| format!("rename into {}", path.display()));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Directories
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Paths {
    pub data: PathBuf,
    pub settings: PathBuf,
    pub database: PathBuf,
    pub webdata: PathBuf,
    pub filters: PathBuf,
    pub quarantine: PathBuf,
    pub downloads: PathBuf,
}

impl Paths {
    pub fn discover() -> Result<Self> {
        let dirs = directories::ProjectDirs::from("org", "Ferrum", "Ferrum")
            .context("cannot determine a home directory")?;
        let data = dirs.data_dir().to_path_buf();
        let downloads = directories::UserDirs::new()
            .and_then(|u| u.download_dir().map(Path::to_path_buf))
            .unwrap_or_else(|| data.join("Downloads"));
        let paths = Self {
            settings: dirs.config_dir().join("settings.json"),
            database: data.join("profile.sqlite"),
            webdata: data.join("webdata"),
            filters: data.join("filters"),
            quarantine: data.join("quarantine"),
            downloads,
            data,
        };
        for d in [&paths.data, &paths.webdata, &paths.filters, &paths.quarantine] {
            fs::create_dir_all(d).with_context(|| format!("create {}", d.display()))?;
        }
        Ok(paths)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_url_is_encoded() {
        let u = SearchEngine::DuckDuckGo.search_url("a&b=c <script>");
        assert!(u.starts_with("https://duckduckgo.com/?q="));
        assert!(!u.contains('<'));
        assert!(!u.contains("&b=c"));
    }

    #[test]
    fn homepage_validation() {
        assert!(is_valid_homepage("about:home"));
        assert!(is_valid_homepage("https://example.org/"));
        assert!(!is_valid_homepage("http://example.org/"));
        assert!(!is_valid_homepage("javascript:alert(1)"));
        assert!(!is_valid_homepage("file:///etc/passwd"));
    }

    #[test]
    fn settings_reject_unknown_fields() {
        assert!(serde_json::from_str::<Settings>(r#"{"evil":1}"#).is_err());
        let s: Settings = serde_json::from_str(r#"{"tab_suspend_minutes":4294967295}"#)
            .map(Settings::sanitized)
            .unwrap_or_default();
        assert_eq!(s.tab_suspend_minutes, MAX_SUSPEND_MINUTES);
    }

    #[test]
    fn theme_css_has_tokens() {
        let css = Theme::Dark.css();
        assert!(css.contains("--frame:#1c1b22"));
        assert!(css.contains("--toolbar:#2b2a33"));
    }
}
