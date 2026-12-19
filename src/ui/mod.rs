//! The browser chrome and the internal `about:` pages.
//!
//! Everything is served from the `ferrum://` custom protocol by
//! [`serve`]; nothing is loaded from disk at runtime. Every response carries
//! a strict Content-Security-Policy (no inline script, no remote script, no
//! framing), `nosniff`, and a same-origin resource policy.

pub mod pages;

use std::borrow::Cow;
use std::sync::{Arc, RwLock};

use wry::http::{Request, Response, StatusCode, header};

use crate::config::Settings;
use crate::downloads::DownloadList;
use crate::net::NetPolicy;
use crate::storage::Storage;

pub const GLASS_CSS: &str = include_str!("glass.css");
const CHROME_HTML: &str = include_str!("chrome.html");
pub const CHROME_CSS: &str = include_str!("chrome.css");
pub const CHROME_JS: &str = include_str!("chrome.js");
pub const POPUP_HTML: &str = include_str!("popup.html");
pub const POPUP_JS: &str = include_str!("popup.js");
pub const ICONS_JS: &str = include_str!("icons.js");
pub const PAGES_CSS: &str = include_str!("pages.css");
pub const PAGES_JS: &str = include_str!("pages.js");

/// Height of the tab strip, navigation toolbar and bookmarks toolbar (CSS px).
pub const TABSTRIP_HEIGHT: f64 = 44.0;
pub const NAVBAR_HEIGHT: f64 = 40.0;
pub const BOOKMARKS_HEIGHT: f64 = 30.0;
pub const SIDEBAR_WIDTH: f64 = 280.0;

pub fn chrome_height(show_bookmarks: bool) -> f64 {
    TABSTRIP_HEIGHT + NAVBAR_HEIGHT + if show_bookmarks { BOOKMARKS_HEIGHT } else { 0.0 }
}

/// State the protocol handler needs to render internal pages. Shared with
/// the UI thread; the handler only ever reads it.
pub struct Shared {
    pub settings: RwLock<Settings>,
    pub storage: Arc<Storage>,
    pub downloads: Arc<DownloadList>,
    pub policy: Arc<NetPolicy>,
}

/// Web view ids encode whether the view belongs to a private window, so the
/// handler can render the right home page without trusting the page.
pub fn view_id(private: bool, kind: &str, n: u64) -> String {
    format!("{}-{kind}-{n}", if private { "p" } else { "n" })
}

fn is_private_view(id: &str) -> bool {
    id.starts_with("p-")
}

const CSP_CHROME: &str = "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self' data: https:; font-src 'self'; connect-src 'none'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'; object-src 'none'";
const CSP_CHROME_NO_REMOTE: &str = "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self' data:; font-src 'self'; connect-src 'none'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'; object-src 'none'";

fn respond(status: StatusCode, mime: &str, body: Cow<'static, [u8]>, csp: &str) -> Response<Cow<'static, [u8]>> {
    let built = Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, mime)
        .header(header::CONTENT_SECURITY_POLICY, csp)
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::X_FRAME_OPTIONS, "DENY")
        .header(header::REFERRER_POLICY, "no-referrer")
        .header(header::CACHE_CONTROL, "no-store")
        .header("Cross-Origin-Resource-Policy", "same-origin")
        .header("Cross-Origin-Opener-Policy", "same-origin")
        .header("Permissions-Policy", "camera=(), microphone=(), geolocation=(), usb=(), payment=()")
        .body(body);
    match built {
        Ok(r) => r,
        Err(_) => Response::new(Cow::Borrowed(&b""[..])),
    }
}

fn not_found() -> Response<Cow<'static, [u8]>> {
    respond(StatusCode::NOT_FOUND, "text/plain", Cow::Borrowed(b"Not found"), CSP_CHROME_NO_REMOTE)
}

/// The custom-protocol handler. Runs on an engine thread; must not block.
pub fn serve(shared: &Shared, view: &str, req: &Request<Vec<u8>>) -> Response<Cow<'static, [u8]>> {
    if req.method() != wry::http::Method::GET {
        return respond(StatusCode::METHOD_NOT_ALLOWED, "text/plain", Cow::Borrowed(b""), CSP_CHROME_NO_REMOTE);
    }
    let uri = req.uri();
    let path = uri.path().trim_start_matches('/');
    let query = uri.query().unwrap_or("");
    let (favicons, theme) = shared
        .settings
        .read()
        .map(|s| (s.load_favicons, s.theme))
        .unwrap_or((false, crate::config::Theme::Dark));
    let csp = if favicons { CSP_CHROME } else { CSP_CHROME_NO_REMOTE };
    let html = "text/html; charset=utf-8";
    let css = "text/css; charset=utf-8";
    let js = "text/javascript; charset=utf-8";
    let private = is_private_view(view);

    let static_asset = |body: &'static str, mime: &str| respond(StatusCode::OK, mime, Cow::Borrowed(body.as_bytes()), csp);
    match path {
        "chrome/index.html" => static_asset(CHROME_HTML, html),
        "chrome/popup.html" => static_asset(POPUP_HTML, html),
        "chrome/chrome.css" => static_asset(CHROME_CSS, css),
        "chrome/chrome.js" => static_asset(CHROME_JS, js),
        "chrome/popup.js" => static_asset(POPUP_JS, js),
        "chrome/icons.js" | "icons.js" => static_asset(ICONS_JS, js),
        "pages.css" => static_asset(PAGES_CSS, css),
        "pages.js" => static_asset(PAGES_JS, js),
        "theme.css" => respond(StatusCode::OK, css, Cow::Owned((theme.css() + GLASS_CSS).into_bytes()), csp),
        _ => match pages::render(shared, path, query, private) {
            Some(body) => respond(StatusCode::OK, html, Cow::Owned(body.into_bytes()), csp),
            None => not_found(),
        },
    }
}
