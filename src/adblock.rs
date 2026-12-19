//! Content blocking: the `adblock` engine (EasyList / EasyPrivacy syntax)
//! and the tracking-parameter stripper.
//!
//! Network requests are matched in the local filtering proxy (see `net.rs`),
//! which every web view is routed through, so blocking applies to every
//! request the engine makes — scripts, images, XHR, iframes — on every
//! platform. Element hiding rules are injected per page as a stylesheet.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime};

use adblock::Engine;
use adblock::lists::{FilterSet, ParseOptions};
use adblock::request::Request;
use anyhow::{Context, Result, bail};
use url::Url;

use crate::config::atomic_write;

/// Query parameters that exist only to track users across sites.
pub const TRACKING_PARAMS: &[&str] = &[
    "fbclid", "gclid", "gclsrc", "dclid", "gbraid", "wbraid", "msclkid", "mc_cid", "mc_eid",
    "yclid", "igshid", "igsh", "twclid", "ttclid", "li_fat_id", "_hsenc", "_hsmi", "__hssc",
    "__hstc", "__hsfp", "hsCtaTracking", "mkt_tok", "oly_anon_id", "oly_enc_id", "vero_id",
    "vero_conv", "rb_clickid", "s_cid", "_openstat", "srsltid", "epik", "sc_cid", "ml_subscriber",
    "ml_subscriber_hash", "wickedid", "irclickid", "ncid", "ref_src", "ref_url",
];

/// Prefixes of tracking parameter families.
pub const TRACKING_PREFIXES: &[&str] = &["utm_", "pk_", "mtm_", "piwik_", "hmb_", "stm_"];

fn is_tracking_param(name: &str) -> bool {
    TRACKING_PARAMS.iter().any(|p| p.eq_ignore_ascii_case(name))
        || TRACKING_PREFIXES.iter().any(|p| {
            name.len() >= p.len()
                && name
                    .get(..p.len())
                    .map(|head| head.eq_ignore_ascii_case(p))
                    .unwrap_or(false)
        })
}

/// Return the URL without tracking parameters, or `None` when nothing was
/// removed (the common case allocates nothing).
pub fn strip_tracking_params(u: &Url) -> Option<Url> {
    let query = u.query()?;
    let has_tracker = query
        .split('&')
        .any(|pair| is_tracking_param(pair.split('=').next().unwrap_or("")));
    if !has_tracker {
        return None;
    }
    let kept: Vec<&str> = query
        .split('&')
        .filter(|pair| !pair.is_empty() && !is_tracking_param(pair.split('=').next().unwrap_or("")))
        .collect();
    let mut clean = u.clone();
    if kept.is_empty() {
        clean.set_query(None);
    } else {
        clean.set_query(Some(&kept.join("&")));
    }
    Some(clean)
}

/// JavaScript array literal of the parameter lists, for the in-page link
/// cleaner (keeps Rust as the single source of truth).
pub fn tracking_params_js() -> String {
    let names = serde_json::to_string(TRACKING_PARAMS).unwrap_or_else(|_| "[]".into());
    let prefixes = serde_json::to_string(TRACKING_PREFIXES).unwrap_or_else(|_| "[]".into());
    format!("{{names:{names},prefixes:{prefixes}}}")
}

/// Compact built-in list so protection is active before the full lists have
/// been downloaded (and if they never can be).
const BUILTIN_RULES: &str = r#"
||doubleclick.net^
||googlesyndication.com^
||googleadservices.com^
||google-analytics.com^
||googletagmanager.com^
||googletagservices.com^
||adservice.google.com^
||analytics.google.com^
||connect.facebook.net^$third-party
||facebook.com/tr^
||pixel.facebook.com^
||ads-twitter.com^
||analytics.twitter.com^
||static.ads-twitter.com^
||amazon-adsystem.com^
||adnxs.com^
||adsrvr.org^
||criteo.com^
||criteo.net^
||taboola.com^
||outbrain.com^
||scorecardresearch.com^
||quantserve.com^
||hotjar.com^
||mouseflow.com^
||fullstory.com^
||segment.io^
||segment.com/analytics^
||mixpanel.com^
||amplitude.com^$third-party
||newrelic.com^$third-party
||nr-data.net^
||chartbeat.com^
||chartbeat.net^
||moatads.com^
||rubiconproject.com^
||pubmatic.com^
||openx.net^
||casalemedia.com^
||smartadserver.com^
||yieldmo.com^
||adform.net^
||bidswitch.net^
||mathtag.com^
||rlcdn.com^
||demdex.net^
||omtrdc.net^
||everesttech.net^
||bluekai.com^
||krxd.net^
||exelator.com^
||tapad.com^
||branch.io^$third-party
||adjust.com^$third-party
||appsflyer.com^$third-party
||clarity.ms^
||bat.bing.com^
||ads.linkedin.com^
||px.ads.linkedin.com^
||snap.licdn.com^
||ads.pinterest.com^
||ct.pinterest.com^
||analytics.tiktok.com^
||ads.yahoo.com^
||yieldmanager.com^
||zedo.com^
||popads.net^
||propellerads.com^
||adcash.com^
##.adsbygoogle
##ins.adsbygoogle
##[id^="google_ads_iframe"]
##.ad-banner
##.sponsored-ad
"#;

pub const LIST_SOURCES: &[(&str, &str)] = &[
    ("easylist.txt", "https://easylist.to/easylist/easylist.txt"),
    ("easyprivacy.txt", "https://easylist.to/easylist/easyprivacy.txt"),
];

const MAX_LIST_BYTES: u64 = 16 * 1024 * 1024;
pub const LIST_MAX_AGE: Duration = Duration::from_secs(4 * 24 * 3600);

pub struct FilterEngine {
    engine: RwLock<Arc<Engine>>,
    rules: AtomicUsize,
    dir: PathBuf,
}

impl FilterEngine {
    /// Start with the built-in list; call [`FilterEngine::load_cached`] from a
    /// worker thread to add the full lists.
    pub fn new(dir: &Path) -> Self {
        let (engine, n) = build_engine(&[BUILTIN_RULES.to_owned()]);
        Self {
            engine: RwLock::new(Arc::new(engine)),
            rules: AtomicUsize::new(n),
            dir: dir.to_path_buf(),
        }
    }

    fn current(&self) -> Option<Arc<Engine>> {
        self.engine.read().ok().map(|g| Arc::clone(&g))
    }

    pub fn rule_count(&self) -> usize {
        self.rules.load(Ordering::Relaxed)
    }

    /// Rebuild from the cached list files (plus the built-in rules).
    pub fn load_cached(&self) -> Result<usize> {
        let mut lists = vec![BUILTIN_RULES.to_owned()];
        for (file, _) in LIST_SOURCES {
            let path = self.dir.join(file);
            match crate::config::read_bounded_large(&path, MAX_LIST_BYTES) {
                Ok(Some(bytes)) => lists.push(String::from_utf8_lossy(&bytes).into_owned()),
                Ok(None) => {}
                Err(e) => log::warn!("ignoring filter list {}: {e:#}", path.display()),
            }
        }
        let (engine, n) = build_engine(&lists);
        let mut guard = self
            .engine
            .write()
            .map_err(|_| anyhow::anyhow!("filter engine lock poisoned"))?;
        *guard = Arc::new(engine);
        self.rules.store(n, Ordering::Relaxed);
        Ok(n)
    }

    /// Oldest modification time among the cached lists.
    pub fn lists_age(&self) -> Option<Duration> {
        LIST_SOURCES
            .iter()
            .map(|(f, _)| {
                fs::metadata(self.dir.join(f))
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| SystemTime::now().duration_since(t).ok())
            })
            .collect::<Option<Vec<_>>>()
            .and_then(|v| v.into_iter().max())
    }

    /// Download fresh lists through `agent` and rebuild.
    pub fn update(&self, agent: &ureq::Agent) -> Result<usize> {
        for (file, url) in LIST_SOURCES {
            let mut resp = agent
                .get(*url)
                .call()
                .with_context(|| format!("download {url}"))?;
            if resp.status().as_u16() != 200 {
                bail!("{url} returned HTTP {}", resp.status());
            }
            let body = resp
                .body_mut()
                .with_config()
                .limit(MAX_LIST_BYTES)
                .read_to_vec()
                .with_context(|| format!("read {url}"))?;
            // Sanity check: an Adblock-syntax list starts with its header.
            if !body.starts_with(b"[Adblock") {
                bail!("{url} is not an Adblock filter list");
            }
            atomic_write(&self.dir.join(file), &body)?;
        }
        self.load_cached()
    }

    /// Should a request to `url`, made from a page on `source`, be blocked?
    pub fn should_block(&self, url: &str, source: &str, request_type: &str) -> bool {
        let Some(engine) = self.current() else {
            return false;
        };
        match Request::new(url, source, request_type, "GET") {
            Ok(req) => engine.check_network_request(&req).should_block(),
            Err(_) => false,
        }
    }

    /// Element-hiding stylesheet for a page, or `None` if no rule applies.
    pub fn cosmetic_css(&self, page_url: &str) -> Option<String> {
        let engine = self.current()?;
        let res = engine.url_cosmetic_resources(page_url);
        let mut selectors: Vec<&str> = res
            .hide_selectors
            .iter()
            .map(String::as_str)
            // Never let a list entry break out of the selector context.
            .filter(|s| !s.is_empty() && s.len() < 1024 && !s.contains(['{', '}', '<', '\\']))
            .collect();
        if selectors.is_empty() {
            return None;
        }
        selectors.sort_unstable();
        let mut css = String::with_capacity(selectors.iter().map(|s| s.len() + 1).sum::<usize>() + 64);
        for chunk in selectors.chunks(256) {
            css.push_str(&chunk.join(","));
            css.push_str("{display:none!important}\n");
        }
        Some(css)
    }
}

fn build_engine(lists: &[String]) -> (Engine, usize) {
    let mut set = FilterSet::new(false);
    let mut n = 0usize;
    for text in lists {
        n = n.saturating_add(
            text.lines()
                .filter(|l| {
                    let l = l.trim();
                    !l.is_empty() && !l.starts_with('!') && !l.starts_with('[')
                })
                .count(),
        );
        set.add_filter_list(text.clone(), ParseOptions::default());
    }
    (Engine::new_with_filter_set(set), n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_tracking_params() {
        let u = Url::parse("https://e.com/p?a=1&utm_source=x&UTM_Medium=y&fbclid=z&b=2#frag").unwrap();
        assert_eq!(strip_tracking_params(&u).unwrap().as_str(), "https://e.com/p?a=1&b=2#frag");
        let u = Url::parse("https://e.com/p?gclid=1").unwrap();
        assert_eq!(strip_tracking_params(&u).unwrap().as_str(), "https://e.com/p");
        let u = Url::parse("https://e.com/p?q=utm_source").unwrap();
        assert!(strip_tracking_params(&u).is_none());
        let u = Url::parse("https://e.com/").unwrap();
        assert!(strip_tracking_params(&u).is_none());
    }

    #[test]
    fn builtin_rules_block_trackers() {
        let dir = std::env::temp_dir();
        let f = FilterEngine::new(&dir);
        assert!(f.should_block("https://www.google-analytics.com/analytics.js", "https://news.example/", "script"));
        assert!(f.should_block("https://securepubads.g.doubleclick.net/x", "https://news.example/", "other"));
        assert!(!f.should_block("https://news.example/app.js", "https://news.example/", "script"));
        assert!(f.rule_count() > 50);
        let css = f.cosmetic_css("https://news.example/").unwrap_or_default();
        assert!(css.is_empty() || css.contains("display:none"));
    }
}
