//! Server-side rendering of the internal `about:` pages.
//!
//! All dynamic values are HTML-escaped with [`escape_html`]; only http(s)
//! URLs become links ([`safe_href`]). Pages contain no inline script — the
//! behaviour lives in `pages.js`, allowed by `script-src 'self'`.

use std::fmt::Write as _;
use std::time::Duration;

use url::Url;

use super::Shared;
use crate::config::{APP_NAME, APP_VERSION, DohProvider, SearchEngine, Settings, Theme};
use crate::downloads::DlState;
use crate::security::{escape_html as esc, safe_href};
use crate::storage::now_secs;

fn shell(title: &str, body_class: &str, body: &str) -> String {
    let mut s = String::with_capacity(body.len() + 600);
    let _ = write!(
        s,
        "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
<meta name=\"referrer\" content=\"no-referrer\">\
<title>{}</title><link rel=\"stylesheet\" href=\"/theme.css\"><link rel=\"stylesheet\" href=\"/pages.css\">\
<script src=\"/icons.js\" defer></script><script src=\"/pages.js\" defer></script></head>\
<body class=\"{}\">{}</body></html>",
        esc(title),
        esc(body_class),
        body
    );
    s
}

fn icon(name: &str) -> String {
    format!("<span class=\"icon\" data-icon=\"{}\"></span>", esc(name))
}

fn favicon_img(url: &str, enabled: bool) -> String {
    let host = Url::parse(url).ok().and_then(|u| {
        (u.scheme() == "https").then(|| u.host_str().map(str::to_owned)).flatten()
    });
    match host {
        Some(h) if enabled => format!(
            "<img class=\"favicon\" alt=\"\" referrerpolicy=\"no-referrer\" src=\"https://{}/favicon.ico\" data-fallback=\"1\">",
            esc(&h)
        ),
        _ => icon("globe"),
    }
}

fn letter_of(title: &str, url: &str) -> String {
    let host = Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.trim_start_matches("www.").to_owned()))
        .unwrap_or_default();
    host.chars()
        .next()
        .or_else(|| title.chars().next())
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_else(|| "?".into())
}

fn host_label(url: &str) -> String {
    Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.trim_start_matches("www.").to_owned()))
        .unwrap_or_else(|| url.to_owned())
}

fn ago(ts: i64) -> String {
    let d = now_secs().saturating_sub(ts).max(0);
    match d {
        0..=59 => "just now".into(),
        60..=3599 => format!("{} min ago", d / 60),
        3600..=86_399 => format!("{} h ago", d / 3600),
        _ => format!("{} days ago", d / 86_400),
    }
}

fn human_bytes(b: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = b as f64;
    let mut i = 0usize;
    while v >= 1024.0 && i + 1 < UNITS.len() {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{b} B")
    } else {
        format!("{v:.1} {}", UNITS.get(i).copied().unwrap_or("B"))
    }
}

fn query_param(query: &str, key: &str) -> Option<String> {
    url::form_urlencoded::parse(query.as_bytes())
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.into_owned())
}

pub fn render(shared: &Shared, path: &str, query: &str, private: bool) -> Option<String> {
    let settings = shared.settings.read().map(|s| s.clone()).unwrap_or_default();
    Some(match path {
        "home" | "newtab" if private => private_home(&settings),
        "privatebrowsing" => private_home(&settings),
        "home" | "newtab" => home(shared, &settings),
        "preferences" | "settings" => preferences(&settings),
        "downloads" => downloads(shared, private),
        "history" => history(shared, &settings, query_param(query, "q").as_deref()),
        "bookmarks" => bookmarks(shared, &settings),
        "addons" => addons(&settings),
        "protections" => protections(shared, &settings),
        "about" | "ferrum" => about(),
        "sidebar" => sidebar(shared, &settings),
        "https-only" => https_only(&query_param(query, "url").unwrap_or_default()),
        "blocked" => blocked(
            &query_param(query, "url").unwrap_or_default(),
            &query_param(query, "reason").unwrap_or_default(),
        ),
        _ => return None,
    })
}

// ---------------------------------------------------------------------------

fn search_box(settings: &Settings, private: bool) -> String {
    format!(
        "<form class=\"search\" data-action=\"search\" autocomplete=\"off\">{}\
<input name=\"q\" type=\"search\" maxlength=\"2048\" placeholder=\"Search with {} or enter address\" aria-label=\"Search\" autofocus>\
</form>",
        icon(if private { "private" } else { "search" }),
        esc(settings.search_engine.label())
    )
}

fn home(shared: &Shared, settings: &Settings) -> String {
    let sites = shared.storage.top_sites(8).unwrap_or_default();
    let mut tiles = String::new();
    for s in &sites {
        let Some(href) = safe_href(&s.url) else { continue };
        let label = if s.title.is_empty() { host_label(&s.url) } else { s.title.clone() };
        let inner = if settings.load_favicons && href.starts_with("https://") {
            format!(
                "<img alt=\"\" referrerpolicy=\"no-referrer\" src=\"https://{}/favicon.ico\" data-fallback=\"1\"><span class=\"letter\" hidden>{}</span>",
                esc(&Url::parse(href).ok().and_then(|u| u.host_str().map(str::to_owned)).unwrap_or_default()),
                esc(&letter_of(&s.title, &s.url))
            )
        } else {
            format!("<span class=\"letter\">{}</span>", esc(&letter_of(&s.title, &s.url)))
        };
        let _ = write!(
            tiles,
            "<div class=\"tile\"><a href=\"{href}\" title=\"{title}\"><span class=\"tile-icon\">{inner}</span>\
<span class=\"tile-title\">{label}</span></a>\
<button class=\"tile-remove\" data-action=\"remove_top_site\" data-url=\"{href}\" title=\"Dismiss\">{x}</button></div>",
            href = esc(href),
            title = esc(&s.title),
            label = esc(&host_label_or(&label)),
            x = icon("close"),
        );
    }
    let body = format!(
        "<main class=\"home\"><div class=\"brand\">{logo}<span>{APP_NAME}</span></div>{search}\
<section class=\"topsites\" aria-label=\"Shortcuts\">{tiles}</section>\
<p class=\"home-foot\"><button class=\"link\" data-action=\"open_page\" data-page=\"protections\">{shield} {blocked} trackers blocked this session</button></p></main>",
        logo = icon("logo"),
        search = search_box(settings, false),
        shield = icon("shield"),
        blocked = shared.policy.blocked_total(),
    );
    shell("New Tab", "page-home", &body)
}

fn host_label_or(label: &str) -> String {
    crate::security::truncate(label, 40).to_owned()
}

fn private_home(settings: &Settings) -> String {
    let body = format!(
        "<main class=\"home private\"><div class=\"brand\">{mask}<span>Private browsing</span></div>{search}\
<section class=\"card private-card\"><h2>You’re in a Private Window</h2>\
<p>{APP_NAME} clears your search and browsing history when you close all private windows. Cookies, site data and cache live only in memory and never touch the disk.</p>\
<p class=\"muted\">This doesn’t make you anonymous to websites or your internet service provider.</p></section></main>",
        mask = icon("private"),
        search = search_box(settings, true),
    );
    shell("New Private Tab", "page-home private", &body)
}

fn nav(active: &str) -> String {
    let items = [
        ("preferences", "settings", "General"),
        ("protections", "shield", "Privacy & Security"),
        ("addons", "addons", "Extensions & Themes"),
        ("history", "history", "History"),
        ("bookmarks", "bookmark", "Bookmarks"),
        ("downloads", "download", "Downloads"),
        ("about", "info", "About"),
    ];
    let mut s = String::from("<nav class=\"categories\">");
    for (page, ico, label) in items {
        let _ = write!(
            s,
            "<button class=\"category{}\" data-action=\"open_page\" data-page=\"{page}\">{}<span>{label}</span></button>",
            if page == active { " selected" } else { "" },
            icon(ico)
        );
    }
    s.push_str("</nav>");
    s
}

fn toggle(key: &str, on: bool, label: &str, desc: &str) -> String {
    format!(
        "<label class=\"row toggle\"><input type=\"checkbox\" data-pref=\"{key}\"{checked}><span class=\"switch\"></span>\
<span class=\"text\"><span class=\"label\">{label}</span><span class=\"desc\">{desc}</span></span></label>",
        checked = if on { " checked" } else { "" },
        label = esc(label),
        desc = esc(desc),
    )
}

fn select<T: PartialEq>(key: &str, label: &str, current: &T, opts: &[(T, &str, &str)], numeric: bool) -> String {
    let mut s = format!(
        "<label class=\"row select\"><span class=\"label\">{}</span><select data-pref=\"{key}\"{}>",
        esc(label),
        if numeric { " data-type=\"number\"" } else { "" }
    );
    for (v, id, text) in opts {
        let _ = write!(
            s,
            "<option value=\"{}\"{}>{}</option>",
            esc(id),
            if v == current { " selected" } else { "" },
            esc(text)
        );
    }
    s.push_str("</select></label>");
    s
}

fn preferences(st: &Settings) -> String {
    let engines: Vec<(SearchEngine, &str, &str)> =
        SearchEngine::ALL.iter().map(|e| (*e, e.id(), e.label())).collect();
    let dohs = [
        (DohProvider::Cloudflare, "cloudflare", DohProvider::Cloudflare.label()),
        (DohProvider::Quad9, "quad9", DohProvider::Quad9.label()),
        (DohProvider::Off, "off", DohProvider::Off.label()),
    ];
    let suspend = [
        (0u32, "0", "Never"),
        (5, "5", "After 5 minutes"),
        (15, "15", "After 15 minutes"),
        (30, "30", "After 30 minutes"),
        (60, "60", "After 1 hour"),
        (240, "240", "After 4 hours"),
    ];
    let suspend_cur = if suspend.iter().any(|(v, _, _)| *v == st.tab_suspend_minutes) { st.tab_suspend_minutes } else { 30 };
    let themes = [(Theme::Dark, "dark", "Dark"), (Theme::Light, "light", "Light")];
    let homepage_val = if st.homepage == "about:home" { String::new() } else { st.homepage.clone() };
    let body = format!(
        "<div class=\"layout\">{nav}<main class=\"content\">\
<h1>General</h1>\
<section class=\"group\"><h2>Startup &amp; Home</h2>\
<label class=\"row text-input\"><span class=\"label\">Homepage and new windows</span>\
<input type=\"url\" data-pref=\"homepage\" data-empty=\"about:home\" placeholder=\"{APP_NAME} Home (default)\" value=\"{homepage}\" maxlength=\"2048\"></label>\
{appearance}</section>\
<section class=\"group\"><h2>Tabs</h2>{suspend}{bm}{titlebar}</section>\
<section class=\"group\"><h2>Search</h2>{engine}</section>\
<section class=\"group\"><h2>Privacy &amp; Security</h2>\
{https}{trackers}{cosmetic}{strip}{popups}{favicons}</section>\
<section class=\"group\"><h2>DNS over HTTPS</h2>{doh}{strict}</section>\
<section class=\"group\"><h2>Content</h2>{js}{autoplay}{filters}</section>\
<section class=\"group\"><h2>Cookies and Site Data</h2>\
<div class=\"row\"><span class=\"text\"><span class=\"label\">Clear cookies, cache and site data</span><span class=\"desc\">Signs you out of websites in all normal windows.</span></span>\
<button class=\"danger\" data-action=\"clear_site_data\" data-confirm=\"Clear all cookies and site data?\">Clear Data…</button></div>\
<div class=\"row\"><span class=\"text\"><span class=\"label\">Clear browsing history</span></span>\
<button data-action=\"clear_history\" data-confirm=\"Clear all browsing history?\">Clear History…</button></div></section>\
</main></div>",
        nav = nav("preferences"),
        homepage = esc(&homepage_val),
        appearance = select("theme", "Website appearance & browser theme", &st.theme, &themes, false),
        suspend = select("tab_suspend_minutes", "Unload inactive tabs to save memory", &suspend_cur, &suspend, true),
        bm = toggle("show_bookmarks_bar", st.show_bookmarks_bar, "Show bookmarks toolbar", "Ctrl+Shift+B toggles it at any time."),
        titlebar = toggle("use_system_titlebar", st.use_system_titlebar, "Use system title bar", "Applies to new windows."),
        engine = select("search_engine", "Default search engine", &st.search_engine, &engines, false),
        https = toggle("https_only", st.https_only, "HTTPS-Only Mode", "Upgrade every connection to HTTPS and warn before falling back to an insecure site."),
        trackers = toggle("block_trackers", st.block_trackers, "Enhanced Tracking Protection", "Block ads, trackers, cryptominers and fingerprinters (EasyList + EasyPrivacy)."),
        cosmetic = toggle("cosmetic_filtering", st.cosmetic_filtering, "Hide ad placeholders", "Apply element-hiding rules from the filter lists."),
        strip = toggle("strip_tracking_params", st.strip_tracking_params, "Strip tracking parameters", "Remove utm_*, fbclid, gclid and similar from links."),
        popups = toggle("block_popups", st.block_popups, "Block pop-up windows", "Limits how many new tabs a page can open on its own."),
        favicons = toggle("load_favicons", st.load_favicons, "Load site icons", "Fetch favicons for tabs, bookmarks and shortcuts."),
        doh = select("doh", "Provider", &st.doh, &dohs, false),
        strict = toggle("doh_strict", st.doh_strict, "Max Protection", "Never fall back to your system resolver if secure DNS fails."),
        js = toggle("javascript", st.javascript, "Enable JavaScript", "Applies to newly loaded tabs."),
        autoplay = toggle("autoplay", st.autoplay, "Allow media autoplay", if cfg!(windows) { "Applies after restarting Ferrum." } else { "Applies to newly loaded tabs." }),
        filters = toggle("auto_update_filters", st.auto_update_filters, "Update filter lists automatically", "Every 4 days, downloaded through secure DNS."),
    );
    shell("Settings", "page-prefs", &body)
}

fn downloads(shared: &Shared, private: bool) -> String {
    shared.downloads.mark_seen();
    let items = shared.downloads.snapshot(private);
    let mut list = String::new();
    for d in &items {
        let (status, actions) = match d.state {
            DlState::InProgress => (format!("Downloading — {}", human_bytes(d.bytes)), String::new()),
            DlState::AwaitingApproval if d.dangerous => (
                if d.deceptive {
                    "This file disguises itself as a document but is a program. It may harm your computer.".to_owned()
                } else {
                    "This file type can harm your computer.".to_owned()
                },
                format!(
                    "<button class=\"danger\" data-action=\"download\" data-id=\"{id}\" data-dl=\"keep\" data-confirm=\"Allow this potentially harmful file to be saved?\">Allow download</button>\
<button class=\"primary\" data-action=\"download\" data-id=\"{id}\" data-dl=\"remove\">Delete</button>",
                    id = d.id
                ),
            ),
            DlState::AwaitingApproval => (
                format!("{} — waiting for your approval", human_bytes(d.bytes)),
                format!(
                    "<button class=\"primary\" data-action=\"download\" data-id=\"{id}\" data-dl=\"keep\">Keep</button>\
<button data-action=\"download\" data-id=\"{id}\" data-dl=\"remove\">Delete</button>",
                    id = d.id
                ),
            ),
            DlState::Completed => (
                format!("{} — saved to {}", human_bytes(d.bytes), shared.downloads.downloads_dir().display()),
                format!("<button data-action=\"download\" data-id=\"{}\" data-dl=\"remove\">Remove from history</button>", d.id),
            ),
            DlState::Failed => ("Failed".to_owned(), format!("<button data-action=\"download\" data-id=\"{}\" data-dl=\"remove\">Remove</button>", d.id)),
        };
        let _ = write!(
            list,
            "<li class=\"download{warn}\">{ico}<div class=\"dl-text\"><span class=\"dl-name\">{name}</span>\
<span class=\"dl-status\">{status}</span><span class=\"dl-src\">{src} · {when}</span></div><div class=\"dl-actions\">{actions}</div></li>",
            warn = if d.dangerous && d.state == DlState::AwaitingApproval { " warning" } else { "" },
            ico = icon(if d.dangerous { "warning" } else { "file" }),
            name = esc(&d.name),
            status = esc(&status),
            src = esc(&host_label(&d.url)),
            when = esc(&ago(d.started)),
        );
    }
    if list.is_empty() {
        list = "<li class=\"empty\">There are no downloads.</li>".into();
    }
    let body = format!(
        "<div class=\"layout\">{nav}<main class=\"content\"><div class=\"title-row\"><h1>Downloads</h1>\
<button data-action=\"download\" data-id=\"0\" data-dl=\"clear\">Clear Downloads</button></div>\
<p class=\"muted\">Files are held in a private quarantine folder until you choose to keep them. Nothing is ever saved automatically.</p>\
<ul class=\"list downloads\">{list}</ul></main></div>",
        nav = nav("downloads")
    );
    shell("Downloads", "page-downloads", &body)
}

fn history(shared: &Shared, st: &Settings, q: Option<&str>) -> String {
    let entries = shared.storage.history(500, q.filter(|s| !s.is_empty())).unwrap_or_default();
    let mut list = String::new();
    for e in &entries {
        let Some(href) = safe_href(&e.url) else { continue };
        let title = if e.title.is_empty() { &e.url } else { &e.title };
        let _ = write!(
            list,
            "<li>{fav}<a href=\"{href}\" title=\"{url}\">{title}</a><span class=\"host\">{host}</span><span class=\"when\">{when}</span>\
<button class=\"icon-btn\" data-action=\"delete_history\" data-id=\"{id}\" title=\"Delete\">{x}</button></li>",
            fav = favicon_img(href, st.load_favicons),
            href = esc(href),
            url = esc(&e.url),
            title = esc(title),
            host = esc(&host_label(&e.url)),
            when = esc(&ago(e.last_visit)),
            id = e.id,
            x = icon("close"),
        );
    }
    if list.is_empty() {
        list = "<li class=\"empty\">No history.</li>".into();
    }
    let body = format!(
        "<div class=\"layout\">{nav}<main class=\"content\"><div class=\"title-row\"><h1>History</h1>\
<button class=\"danger\" data-action=\"clear_history\" data-confirm=\"Clear all browsing history?\">Clear History…</button></div>\
<form class=\"search small\" data-action=\"history_search\">{ico}<input name=\"q\" type=\"search\" maxlength=\"256\" placeholder=\"Search history\" value=\"{q}\"></form>\
<ul class=\"list history\">{list}</ul></main></div>",
        nav = nav("history"),
        ico = icon("search"),
        q = esc(q.unwrap_or("")),
    );
    shell("History", "page-history", &body)
}

fn bookmarks(shared: &Shared, st: &Settings) -> String {
    let marks = shared.storage.bookmarks(1000).unwrap_or_default();
    let mut list = String::new();
    for b in &marks {
        let Some(href) = safe_href(&b.url) else { continue };
        let _ = write!(
            list,
            "<li>{fav}<a href=\"{href}\">{title}</a><span class=\"host\">{host}</span>\
<button class=\"icon-btn\" data-action=\"remove_bookmark\" data-id=\"{id}\" title=\"Delete\">{x}</button></li>",
            fav = favicon_img(href, st.load_favicons),
            href = esc(href),
            title = esc(if b.title.is_empty() { &b.url } else { &b.title }),
            host = esc(&host_label(&b.url)),
            id = b.id,
            x = icon("close"),
        );
    }
    if list.is_empty() {
        list = "<li class=\"empty\">No bookmarks yet. Press Ctrl+D to bookmark the current page.</li>".into();
    }
    let body = format!(
        "<div class=\"layout\">{nav}<main class=\"content\"><h1>Bookmarks</h1><ul class=\"list\">{list}</ul></main></div>",
        nav = nav("bookmarks")
    );
    shell("Bookmarks", "page-bookmarks", &body)
}

fn addons(st: &Settings) -> String {
    let theme_card = |t: Theme, name: &str, desc: &str| {
        let active = st.theme == t;
        format!(
            "<div class=\"addon-card{}\"><div class=\"theme-swatch {}\"></div><div class=\"addon-text\"><h3>{}</h3><p>{}</p></div>{}</div>",
            if active { " active" } else { "" },
            if t == Theme::Dark { "dark" } else { "light" },
            esc(name),
            esc(desc),
            if active {
                "<span class=\"badge\">Enabled</span>".to_owned()
            } else {
                format!(
                    "<button class=\"primary\" data-action=\"set_pref\" data-key=\"theme\" data-value=\"{}\">Enable</button>",
                    if t == Theme::Dark { "dark" } else { "light" }
                )
            }
        )
    };
    let body = format!(
        "<div class=\"layout\">{nav}<main class=\"content\"><h1>Extensions</h1>\
<div class=\"addon-card\">{shield}<div class=\"addon-text\"><h3>{APP_NAME} Shield</h3><p>Built-in content blocker using EasyList and EasyPrivacy. Blocks requests at the network layer for every page.</p></div>\
<label class=\"toggle\"><input type=\"checkbox\" data-pref=\"block_trackers\"{c1}><span class=\"switch\"></span></label></div>\
<div class=\"addon-card\">{link}<div class=\"addon-text\"><h3>Link Cleaner (built-in)</h3><p>Removes tracking parameters such as utm_source, fbclid and gclid from links.</p></div>\
<label class=\"toggle\"><input type=\"checkbox\" data-pref=\"strip_tracking_params\"{c2}><span class=\"switch\"></span></label></div>\
<p class=\"muted\">Third-party extensions are not supported: they would widen the trusted code base of the browser.</p>\
<h1>Themes</h1>{dark}{light}</main></div>",
        nav = nav("addons"),
        shield = icon("shield"),
        link = icon("link"),
        c1 = if st.block_trackers { " checked" } else { "" },
        c2 = if st.strip_tracking_params { " checked" } else { "" },
        dark = theme_card(Theme::Dark, "Dark", "Proton dark theme for menus, toolbars and pages."),
        light = theme_card(Theme::Light, "Light", "Proton light theme for menus, toolbars and pages."),
    );
    shell("Add-ons Manager", "page-addons", &body)
}

fn protections(shared: &Shared, st: &Settings) -> String {
    let total = shared.policy.blocked_total();
    let rules = shared.policy.filter.rule_count();
    let age = shared
        .policy
        .filter
        .lists_age()
        .map(fmt_age)
        .unwrap_or_else(|| "never (built-in list only)".into());
    let exceptions = shared.storage.shield_exceptions().unwrap_or_default();
    let mut exc = String::new();
    for site in &exceptions {
        let _ = write!(
            exc,
            "<li>{}<span class=\"grow\">{}</span><button data-action=\"remove_shield_exception\" data-site=\"{}\">Turn protection back on</button></li>",
            icon("shield-off"),
            esc(site),
            esc(site)
        );
    }
    if exc.is_empty() {
        exc = "<li class=\"empty\">Protection is on for every site.</li>".into();
    }
    let on_off = |b: bool| if b { "<span class=\"pill on\">On</span>" } else { "<span class=\"pill off\">Off</span>" };
    let body = format!(
        "<div class=\"layout\">{nav}<main class=\"content\"><h1>Privacy Protections</h1>\
<div class=\"stats\"><div class=\"stat\"><span class=\"num\">{total}</span><span>trackers and ads blocked this session</span></div>\
<div class=\"stat\"><span class=\"num\">{rules}</span><span>filter rules active</span></div></div>\
<section class=\"group\"><h2>Status</h2>\
<div class=\"row\"><span class=\"label\">Enhanced Tracking Protection</span>{etp}</div>\
<div class=\"row\"><span class=\"label\">HTTPS-Only Mode</span>{https}</div>\
<div class=\"row\"><span class=\"label\">DNS over HTTPS — {doh}</span>{dohs}</div>\
<div class=\"row\"><span class=\"label\">Tracking parameter stripping</span>{strip}</div></section>\
<section class=\"group\"><h2>Filter lists</h2>\
<div class=\"row\"><span class=\"text\"><span class=\"label\">EasyList + EasyPrivacy</span><span class=\"desc\">Last updated: {age}</span></span>\
<button class=\"primary\" data-action=\"update_filters\">Update now</button></div></section>\
<section class=\"group\"><h2>Sites with protection turned off</h2><ul class=\"list\">{exc}</ul></section>\
<p><button class=\"link\" data-action=\"open_page\" data-page=\"preferences\">Manage protection settings</button></p></main></div>",
        nav = nav("protections"),
        etp = on_off(st.block_trackers),
        https = on_off(st.https_only),
        doh = esc(shared.policy.resolver.provider().label()),
        dohs = on_off(st.doh != DohProvider::Off),
        strip = on_off(st.strip_tracking_params),
        age = esc(&age),
    );
    shell("Privacy Protections", "page-protections", &body)
}

fn fmt_age(d: Duration) -> String {
    let s = d.as_secs();
    match s {
        0..=3599 => "less than an hour ago".into(),
        3600..=86_399 => format!("{} hours ago", s / 3600),
        _ => format!("{} days ago", s / 86_400),
    }
}

fn about() -> String {
    let body = format!(
        "<div class=\"layout\">{nav}<main class=\"content\"><div class=\"about\">{logo}<h1>{APP_NAME}</h1>\
<p class=\"muted\">Version {APP_VERSION}</p>\
<p>A lightweight, hardened browser shell written in Rust. Web content is rendered by your operating system’s WebView engine in separate, sandboxed processes; the browser itself is memory-safe Rust with no <code>unsafe</code> code.</p>\
<p class=\"muted\">Interface inspired by the Proton design language.</p></div></main></div>",
        nav = nav("about"),
        logo = icon("logo"),
    );
    shell(&format!("About {APP_NAME}"), "page-about", &body)
}

fn sidebar(shared: &Shared, st: &Settings) -> String {
    let marks = shared.storage.bookmarks(200).unwrap_or_default();
    let hist = shared.storage.history(60, None).unwrap_or_default();
    let mut s = String::from("<div class=\"sidebar\"><h3>Bookmarks</h3><ul>");
    for b in &marks {
        let Some(href) = safe_href(&b.url) else { continue };
        let _ = write!(s, "<li><a href=\"#\" data-open=\"{}\">{}<span>{}</span></a></li>", esc(href), favicon_img(href, st.load_favicons), esc(if b.title.is_empty() { &b.url } else { &b.title }));
    }
    if marks.is_empty() {
        s.push_str("<li class=\"empty\">No bookmarks</li>");
    }
    s.push_str("</ul><h3>Recent history</h3><ul>");
    for h in &hist {
        let Some(href) = safe_href(&h.url) else { continue };
        let _ = write!(s, "<li><a href=\"#\" data-open=\"{}\">{}<span>{}</span></a></li>", esc(href), favicon_img(href, st.load_favicons), esc(if h.title.is_empty() { &h.url } else { &h.title }));
    }
    s.push_str("</ul></div>");
    shell("Sidebar", "page-sidebar", &s)
}

fn https_only(target: &str) -> String {
    let host = host_label(target);
    let body = format!(
        "<main class=\"interstitial\">{ico}<h1>Secure Site Not Available</h1>\
<p>You’ve enabled HTTPS-Only Mode for enhanced security, and a HTTPS version of <strong>{host}</strong> is not available.</p>\
<details><summary>What could be causing this?</summary><p>Most likely, the website simply does not support HTTPS. It’s also possible that an attacker is involved. If you decide to visit the website, you should not enter any sensitive information like passwords, emails, or credit card details.</p></details>\
<p>If you continue, HTTPS-Only Mode will be turned off temporarily for this site.</p>\
<div class=\"buttons\"><button class=\"primary\" data-action=\"back\">Go Back</button>\
<button data-action=\"https_continue\" data-url=\"{url}\">Continue to HTTP Site</button></div></main>",
        ico = icon("warning-big"),
        host = esc(&host),
        url = esc(target),
    );
    shell("Secure Site Not Available", "page-interstitial", &body)
}

fn blocked(target: &str, reason: &str) -> String {
    let msg = match reason {
        "scheme" => "This address uses a protocol that is blocked for your security (for example file:, javascript: or an application-specific scheme).",
        "toolong" => "The address is too long to be handled safely.",
        "internal" => "Web pages are not allowed to open internal browser pages.",
        "unknown" => "This internal page does not exist.",
        _ => "This address was blocked by your security settings.",
    };
    let body = format!(
        "<main class=\"interstitial\">{ico}<h1>This page was blocked</h1><p>{msg}</p>\
<p class=\"mono\">{url}</p><div class=\"buttons\"><button class=\"primary\" data-action=\"back\">Go Back</button></div></main>",
        ico = icon("blocked-big"),
        url = esc(crate::security::truncate(target, 512)),
    );
    shell("Blocked Page", "page-interstitial", &body)
}
