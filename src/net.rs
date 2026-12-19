//! Network enforcement point: a loopback-only filtering HTTP proxy that every
//! web view is routed through, with a DNS-over-HTTPS resolver.
//!
//! * Every connection (CONNECT tunnel or plain HTTP request) is checked
//!   against the ad/tracker filter engine before any socket is opened.
//! * Host names are resolved over DoH (RFC 8484 wire format), so DNS queries
//!   never leave the machine in clear text unless the user turns DoH off.
//! * Plain-HTTP requests are refused while HTTPS-Only Mode is on, except for
//!   local hosts and hosts the user explicitly allowed.
//! * Public host names that resolve only to loopback addresses are refused
//!   (DNS-rebinding protection).
//!
//! TLS is end-to-end between the engine and the server; the proxy never sees
//! decrypted HTTPS traffic.

use std::collections::{HashMap, HashSet};
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use base64::Engine as _;
use url::Url;

use crate::adblock::FilterEngine;
use crate::config::DohProvider;
use crate::security::{is_local_host, site_of};

const MAX_HEAD: usize = 16 * 1024;
const MAX_CONNECTIONS: usize = 512;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const HEAD_TIMEOUT: Duration = Duration::from_secs(30);
const IDLE_TIMEOUT: Duration = Duration::from_secs(15 * 60);
const DNS_CACHE_MAX: usize = 4096;
const DNS_MIN_TTL: u32 = 30;
const DNS_MAX_TTL: u32 = 3600;

/// Ports browsers refuse to connect to (protocol-confusion attacks).
const RESTRICTED_PORTS: &[u16] = &[
    1, 7, 9, 11, 13, 15, 17, 19, 20, 21, 22, 23, 25, 37, 42, 43, 53, 69, 77, 79, 87, 95, 101,
    102, 103, 104, 109, 110, 111, 113, 115, 117, 119, 123, 135, 137, 139, 143, 161, 179, 389,
    427, 465, 512, 513, 514, 515, 526, 530, 531, 532, 540, 548, 554, 556, 563, 587, 601, 636,
    989, 990, 993, 995, 1719, 1720, 1723, 2049, 3659, 4045, 5060, 5061, 6000, 6566, 6665, 6666,
    6667, 6668, 6669, 6697, 10080,
];

// ---------------------------------------------------------------------------
// DNS over HTTPS
// ---------------------------------------------------------------------------

struct CacheEntry {
    addrs: Vec<IpAddr>,
    expires: Instant,
}

pub struct Resolver {
    provider: RwLock<DohProvider>,
    strict: AtomicBool,
    agent: ureq::Agent,
    cache: Mutex<HashMap<String, CacheEntry>>,
}

impl Resolver {
    pub fn new(provider: DohProvider, strict: bool) -> Self {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .tls_config(platform_tls())
            .timeout_global(Some(Duration::from_secs(5)))
            .http_status_as_error(false)
            .https_only(true)
            .max_redirects(0)
            .proxy(None)
            .user_agent("ferrum-doh")
            .build()
            .into();
        Self {
            provider: RwLock::new(provider),
            strict: AtomicBool::new(strict),
            agent,
            cache: Mutex::new(HashMap::new()),
        }
    }

    pub fn configure(&self, provider: DohProvider, strict: bool) {
        if let Ok(mut p) = self.provider.write() {
            *p = provider;
        }
        self.strict.store(strict, Ordering::Relaxed);
        if let Ok(mut c) = self.cache.lock() {
            c.clear();
        }
    }

    pub fn provider(&self) -> DohProvider {
        self.provider.read().map(|p| p.clone()).unwrap_or_default()
    }

    pub fn resolve(&self, host: &str) -> io::Result<Vec<IpAddr>> {
        let bare = host.trim_matches(['[', ']']);
        if let Ok(ip) = bare.parse::<IpAddr>() {
            return Ok(vec![ip]);
        }
        let key = host.to_ascii_lowercase();
        if let Ok(cache) = self.cache.lock() {
            if let Some(e) = cache.get(&key) {
                if e.expires > Instant::now() {
                    return Ok(e.addrs.clone());
                }
            }
        }
        let endpoint = self.provider().endpoint();
        // Single-label intranet names and .local/.lan etc. need the system resolver.
        let local_name = !key.contains('.') || is_local_host(&key);
        let (addrs, ttl) = match endpoint {
            Some(ep) if !local_name => match self.doh_lookup(ep, &key) {
                Ok(r) if !r.0.is_empty() => r,
                Ok(_) | Err(_) if self.strict.load(Ordering::Relaxed) => {
                    return Err(io::Error::new(io::ErrorKind::NotFound, "DoH lookup failed (strict mode)"));
                }
                Ok(_) | Err(_) => (system_lookup(&key)?, DNS_MIN_TTL),
            },
            _ => (system_lookup(&key)?, DNS_MIN_TTL),
        };
        if let Ok(mut cache) = self.cache.lock() {
            if cache.len() >= DNS_CACHE_MAX {
                let now = Instant::now();
                cache.retain(|_, e| e.expires > now);
                if cache.len() >= DNS_CACHE_MAX {
                    cache.clear();
                }
            }
            cache.insert(
                key,
                CacheEntry {
                    addrs: addrs.clone(),
                    expires: Instant::now() + Duration::from_secs(u64::from(ttl.clamp(DNS_MIN_TTL, DNS_MAX_TTL))),
                },
            );
        }
        Ok(addrs)
    }

    fn doh_lookup(&self, endpoint: &str, host: &str) -> Result<(Vec<IpAddr>, u32)> {
        let mut all = Vec::new();
        let mut ttl = DNS_MAX_TTL;
        for qtype in [1u16, 28u16] {
            let query = build_dns_query(host, qtype).context("invalid host name")?;
            let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&query);
            let mut resp = self
                .agent
                .get(endpoint)
                .query("dns", &encoded)
                .header("accept", "application/dns-message")
                .call()?;
            if resp.status().as_u16() != 200 {
                anyhow::bail!("DoH server returned {}", resp.status());
            }
            let body = resp.body_mut().with_config().limit(64 * 1024).read_to_vec()?;
            let (mut ips, t) = parse_dns_response(&body).context("malformed DNS response")?;
            ttl = ttl.min(t);
            all.append(&mut ips);
            if qtype == 1 && !all.is_empty() {
                // IPv4 answers are enough to connect; skip the AAAA round trip.
                break;
            }
        }
        Ok((all, ttl))
    }
}

fn system_lookup(host: &str) -> io::Result<Vec<IpAddr>> {
    Ok((host, 0u16).to_socket_addrs()?.map(|a| a.ip()).collect())
}

/// Encode an RFC 1035 query (ID 0 as RFC 8484 recommends, RD set).
pub fn build_dns_query(host: &str, qtype: u16) -> Option<Vec<u8>> {
    let host = host.trim_end_matches('.');
    if host.is_empty() || host.len() > 253 {
        return None;
    }
    let mut q = Vec::with_capacity(18 + host.len());
    q.extend_from_slice(&[0, 0, 0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0]);
    for label in host.split('.') {
        let len = u8::try_from(label.len()).ok().filter(|l| (1..=63).contains(l))?;
        if !label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
            return None;
        }
        q.push(len);
        q.extend_from_slice(label.as_bytes());
    }
    q.push(0);
    q.extend_from_slice(&qtype.to_be_bytes());
    q.extend_from_slice(&1u16.to_be_bytes());
    Some(q)
}

fn read_u16(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes([*b.get(at)?, *b.get(at.checked_add(1)?)?]))
}

fn read_u32(b: &[u8], at: usize) -> Option<u32> {
    let s = b.get(at..at.checked_add(4)?)?;
    Some(u32::from_be_bytes([*s.first()?, *s.get(1)?, *s.get(2)?, *s.get(3)?]))
}

/// Skip a (possibly compressed) domain name; returns the offset after it.
fn skip_name(b: &[u8], mut at: usize) -> Option<usize> {
    for _ in 0..128 {
        let len = *b.get(at)?;
        match len {
            0 => return at.checked_add(1),
            l if l & 0xC0 == 0xC0 => return at.checked_add(2).filter(|&e| e <= b.len()),
            l if l & 0xC0 == 0 => at = at.checked_add(1 + usize::from(l))?,
            _ => return None,
        }
    }
    None
}

/// Parse A/AAAA answers with full bounds checking. Returns (addresses, min TTL).
pub fn parse_dns_response(b: &[u8]) -> Option<(Vec<IpAddr>, u32)> {
    let flags = read_u16(b, 2)?;
    if flags & 0x8000 == 0 {
        return None; // not a response
    }
    let rcode = flags & 0x000F;
    if rcode != 0 && rcode != 3 {
        return None;
    }
    let qd = read_u16(b, 4)?;
    let an = read_u16(b, 6)?;
    let mut at = 12usize;
    for _ in 0..qd {
        at = skip_name(b, at)?.checked_add(4)?;
    }
    let mut ips = Vec::new();
    let mut ttl = DNS_MAX_TTL;
    for _ in 0..an.min(64) {
        at = skip_name(b, at)?;
        let rtype = read_u16(b, at)?;
        let class = read_u16(b, at.checked_add(2)?)?;
        let rttl = read_u32(b, at.checked_add(4)?)?;
        let rdlen = usize::from(read_u16(b, at.checked_add(8)?)?);
        let data_start = at.checked_add(10)?;
        let data = b.get(data_start..data_start.checked_add(rdlen)?)?;
        if class == 1 {
            match (rtype, rdlen) {
                (1, 4) => {
                    let a: [u8; 4] = data.try_into().ok()?;
                    ips.push(IpAddr::V4(Ipv4Addr::from(a)));
                    ttl = ttl.min(rttl);
                }
                (28, 16) => {
                    let a: [u8; 16] = data.try_into().ok()?;
                    ips.push(IpAddr::V6(Ipv6Addr::from(a)));
                    ttl = ttl.min(rttl);
                }
                _ => {}
            }
        }
        at = data_start.checked_add(rdlen)?;
    }
    Some((ips, ttl))
}

// ---------------------------------------------------------------------------
// Policy shared by the proxy and the UI thread
// ---------------------------------------------------------------------------

pub struct NetPolicy {
    pub filter: Arc<FilterEngine>,
    pub resolver: Resolver,
    pub block_trackers: AtomicBool,
    pub https_only: AtomicBool,
    https_exceptions: RwLock<HashSet<String>>,
    /// site -> a top-level host currently open in some tab.
    top_level: RwLock<HashMap<String, HashSet<String>>>,
    active_origin: RwLock<String>,
    shield_off: RwLock<HashSet<String>>,
    blocked: Mutex<HashMap<String, u64>>,
    dirty: AtomicBool,
    notify: Mutex<Option<Box<dyn Fn() + Send>>>,
}

pub enum Decision {
    Allow,
    Block,
}

impl NetPolicy {
    pub fn new(filter: Arc<FilterEngine>, resolver: Resolver, block: bool, https_only: bool) -> Self {
        Self {
            filter,
            resolver,
            block_trackers: AtomicBool::new(block),
            https_only: AtomicBool::new(https_only),
            https_exceptions: RwLock::new(HashSet::new()),
            top_level: RwLock::new(HashMap::new()),
            active_origin: RwLock::new(String::new()),
            shield_off: RwLock::new(HashSet::new()),
            blocked: Mutex::new(HashMap::new()),
            dirty: AtomicBool::new(false),
            notify: Mutex::new(None),
        }
    }

    pub fn set_notifier(&self, f: Box<dyn Fn() + Send>) {
        if let Ok(mut n) = self.notify.lock() {
            *n = Some(f);
        }
    }

    /// Called by the UI thread after it has consumed a notification.
    pub fn clear_dirty(&self) {
        self.dirty.store(false, Ordering::Release);
    }

    pub fn add_https_exception(&self, host: &str) {
        if let Ok(mut s) = self.https_exceptions.write() {
            s.insert(host.to_ascii_lowercase());
        }
    }

    pub fn is_https_exception(&self, host: &str) -> bool {
        self.https_exceptions
            .read()
            .map(|s| s.contains(&host.to_ascii_lowercase()))
            .unwrap_or(false)
    }

    pub fn set_top_level_hosts<'a>(&self, hosts: impl Iterator<Item = &'a str>) {
        let mut map: HashMap<String, HashSet<String>> = HashMap::new();
        for h in hosts {
            map.entry(site_of(h)).or_default().insert(h.to_ascii_lowercase());
        }
        if let Ok(mut t) = self.top_level.write() {
            *t = map;
        }
    }

    pub fn set_active_host(&self, host: Option<&str>) {
        if let Ok(mut a) = self.active_origin.write() {
            a.clear();
            if let Some(h) = host {
                a.push_str("https://");
                a.push_str(h);
                a.push('/');
            }
        }
    }

    pub fn set_shield_exceptions(&self, sites: impl IntoIterator<Item = String>) {
        if let Ok(mut s) = self.shield_off.write() {
            *s = sites.into_iter().collect();
        }
    }

    pub fn shield_enabled_for(&self, site: &str) -> bool {
        !self.shield_off.read().map(|s| s.contains(site)).unwrap_or(false)
    }

    pub fn blocked_for(&self, site: &str) -> u64 {
        self.blocked.lock().ok().and_then(|b| b.get(site).copied()).unwrap_or(0)
    }

    pub fn blocked_total(&self) -> u64 {
        self.blocked.lock().map(|b| b.values().sum()).unwrap_or(0)
    }

    pub fn reset_blocked(&self, site: &str) {
        if let Ok(mut b) = self.blocked.lock() {
            b.remove(site);
        }
    }

    /// Decide whether a request for `url` (host `host`) may proceed.
    fn decide(&self, host: &str, url: &str) -> Decision {
        if !self.block_trackers.load(Ordering::Relaxed) {
            return Decision::Allow;
        }
        let host_l = host.to_ascii_lowercase();
        let site = site_of(&host_l);
        let source = {
            let top = self.top_level.read();
            match top.as_ref().ok().and_then(|t| t.get(&site)) {
                // A page the user navigated to is never blocked itself.
                Some(hosts) if hosts.contains(&host_l) => return Decision::Allow,
                Some(_) => format!("https://{host_l}/"),
                None => self
                    .active_origin
                    .read()
                    .map(|a| a.clone())
                    .unwrap_or_default(),
            }
        };
        let source_site = Url::parse(&source)
            .ok()
            .and_then(|u| u.host_str().map(site_of))
            .unwrap_or_default();
        if !source_site.is_empty() && !self.shield_enabled_for(&source_site) {
            return Decision::Allow;
        }
        if self.filter.should_block(url, &source, "other") {
            if let Ok(mut b) = self.blocked.lock() {
                let entry = b.entry(source_site).or_insert(0);
                *entry = entry.saturating_add(1);
            }
            if !self.dirty.swap(true, Ordering::AcqRel) {
                if let Ok(n) = self.notify.lock() {
                    if let Some(f) = n.as_ref() {
                        f();
                    }
                }
            }
            return Decision::Block;
        }
        Decision::Allow
    }
}

// ---------------------------------------------------------------------------
// Proxy server
// ---------------------------------------------------------------------------

pub struct ProxyServer {
    pub port: u16,
}

impl ProxyServer {
    pub fn start(policy: Arc<NetPolicy>) -> Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).context("bind proxy")?;
        let port = listener.local_addr()?.port();
        let active = Arc::new(AtomicUsize::new(0));
        thread::Builder::new()
            .name("ferrum-proxy".into())
            .spawn(move || {
                for conn in listener.incoming() {
                    let Ok(stream) = conn else { continue };
                    // Defence in depth: only accept loopback peers.
                    match stream.peer_addr() {
                        Ok(a) if a.ip().is_loopback() => {}
                        _ => continue,
                    }
                    if active.fetch_add(1, Ordering::AcqRel) >= MAX_CONNECTIONS {
                        active.fetch_sub(1, Ordering::AcqRel);
                        let mut s = stream;
                        let _ = s.write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                        continue;
                    }
                    let policy = Arc::clone(&policy);
                    let active2 = Arc::clone(&active);
                    let spawned = thread::Builder::new()
                        .name("ferrum-conn".into())
                        .stack_size(1024 * 1024)
                        .spawn(move || {
                            if let Err(e) = handle_client(stream, &policy) {
                                log::trace!("proxy connection ended: {e}");
                            }
                            active2.fetch_sub(1, Ordering::AcqRel);
                        });
                    if spawned.is_err() {
                        active.fetch_sub(1, Ordering::AcqRel);
                    }
                }
            })
            .context("spawn proxy thread")?;
        log::info!("filtering proxy listening on 127.0.0.1:{port}");
        Ok(Self { port })
    }
}

fn respond(stream: &mut TcpStream, status: &str, body: &str) -> io::Result<()> {
    let msg = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(msg.as_bytes())
}

fn find_head_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n").map(|p| p + 4)
}

fn handle_client(mut client: TcpStream, policy: &NetPolicy) -> io::Result<()> {
    client.set_read_timeout(Some(HEAD_TIMEOUT))?;
    client.set_nodelay(true)?;
    let mut buf = Vec::with_capacity(4096);
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        let n = client.read(&mut chunk)?;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(chunk.get(..n).unwrap_or(&[]));
        if let Some(end) = find_head_end(&buf) {
            break end;
        }
        if buf.len() > MAX_HEAD {
            return respond(&mut client, "431 Request Header Fields Too Large", "");
        }
    };
    let head = std::str::from_utf8(buf.get(..head_end).unwrap_or(&[]))
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "non-UTF-8 request head"))?;
    let leftover = buf.get(head_end..).unwrap_or(&[]).to_vec();
    let mut lines = head.split("\r\n");
    let request_line = lines.next().unwrap_or("");
    let mut parts = request_line.split(' ');
    let (Some(method), Some(target), Some(version)) = (parts.next(), parts.next(), parts.next()) else {
        return respond(&mut client, "400 Bad Request", "");
    };
    if !version.starts_with("HTTP/1.") || method.is_empty() || !method.bytes().all(|b| b.is_ascii_uppercase()) {
        return respond(&mut client, "400 Bad Request", "");
    }

    if method == "CONNECT" {
        let Some((host, port)) = split_host_port(target) else {
            return respond(&mut client, "400 Bad Request", "");
        };
        if RESTRICTED_PORTS.contains(&port) {
            return respond(&mut client, "403 Forbidden", "Port not allowed");
        }
        let url = if port == 443 { format!("https://{host}/") } else { format!("https://{host}:{port}/") };
        if let Decision::Block = policy.decide(host, &url) {
            return respond(&mut client, "403 Forbidden", "Blocked by Ferrum Tracking Protection");
        }
        let upstream = match connect(policy, host, port) {
            Ok(s) => s,
            Err(e) => return respond(&mut client, "502 Bad Gateway", &e.to_string()),
        };
        client.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")?;
        let mut up = upstream;
        if !leftover.is_empty() {
            up.write_all(&leftover)?;
        }
        return tunnel(client, up);
    }

    // Plain HTTP: absolute-form target.
    let Ok(url) = Url::parse(target) else {
        return respond(&mut client, "400 Bad Request", "");
    };
    if url.scheme() != "http" {
        return respond(&mut client, "400 Bad Request", "");
    }
    let Some(host) = url.host_str().map(str::to_owned) else {
        return respond(&mut client, "400 Bad Request", "");
    };
    let port = url.port_or_known_default().unwrap_or(80);
    if RESTRICTED_PORTS.contains(&port) {
        return respond(&mut client, "403 Forbidden", "Port not allowed");
    }
    if policy.https_only.load(Ordering::Relaxed) && !is_local_host(&host) && !policy.is_https_exception(&host) {
        return respond(&mut client, "403 Forbidden", "Blocked by HTTPS-Only Mode");
    }
    if let Decision::Block = policy.decide(&host, url.as_str()) {
        return respond(&mut client, "403 Forbidden", "Blocked by Ferrum Tracking Protection");
    }

    let mut path = url.path().to_owned();
    if let Some(q) = url.query() {
        path.push('?');
        path.push_str(q);
    }
    let mut out = String::with_capacity(head.len());
    out.push_str(method);
    out.push(' ');
    out.push_str(&path);
    out.push_str(" HTTP/1.1\r\n");
    let mut upgrade = false;
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let name = line.split(':').next().unwrap_or("").trim().to_ascii_lowercase();
        match name.as_str() {
            "proxy-connection" | "proxy-authorization" | "connection" | "keep-alive" | "te" | "trailer" => {}
            "upgrade" => {
                upgrade = true;
                out.push_str(line);
                out.push_str("\r\n");
            }
            _ => {
                out.push_str(line);
                out.push_str("\r\n");
            }
        }
    }
    out.push_str(if upgrade { "Connection: Upgrade\r\n\r\n" } else { "Connection: close\r\n\r\n" });

    let mut upstream = match connect(policy, &host, port) {
        Ok(s) => s,
        Err(e) => return respond(&mut client, "502 Bad Gateway", &e.to_string()),
    };
    upstream.write_all(out.as_bytes())?;
    if !leftover.is_empty() {
        upstream.write_all(&leftover)?;
    }
    tunnel(client, upstream)
}

fn split_host_port(target: &str) -> Option<(&str, u16)> {
    let (host, port) = target.rsplit_once(':')?;
    let port: u16 = port.parse().ok().filter(|&p| p != 0)?;
    let host = host.trim_matches(['[', ']']);
    let valid = !host.is_empty()
        && host.len() <= 253
        && host.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b':'));
    valid.then_some((host, port))
}

fn connect(policy: &NetPolicy, host: &str, port: u16) -> io::Result<TcpStream> {
    let ips = policy.resolver.resolve(host)?;
    let is_name = host.trim_matches(['[', ']']).parse::<IpAddr>().is_err();
    if is_name && !is_local_host(host) && !ips.is_empty() && ips.iter().all(|ip| ip.is_loopback() || ip.is_unspecified()) {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "public name resolved to a loopback address"));
    }
    let mut last = io::Error::new(io::ErrorKind::NotFound, "no addresses");
    for ip in ips {
        match TcpStream::connect_timeout(&SocketAddr::new(ip, port), CONNECT_TIMEOUT) {
            Ok(s) => {
                s.set_nodelay(true)?;
                return Ok(s);
            }
            Err(e) => last = e,
        }
    }
    Err(last)
}

fn tunnel(client: TcpStream, upstream: TcpStream) -> io::Result<()> {
    client.set_read_timeout(Some(IDLE_TIMEOUT))?;
    upstream.set_read_timeout(Some(IDLE_TIMEOUT))?;
    let mut c_read = client.try_clone()?;
    let mut u_write = upstream.try_clone()?;
    let up = thread::Builder::new()
        .name("ferrum-pipe".into())
        .stack_size(256 * 1024)
        .spawn(move || {
            let _ = io::copy(&mut c_read, &mut u_write);
            let _ = u_write.shutdown(Shutdown::Write);
        })?;
    let mut u_read = upstream;
    let mut c_write = client;
    let _ = io::copy(&mut u_read, &mut c_write);
    let _ = c_write.shutdown(Shutdown::Write);
    let _ = up.join();
    Ok(())
}

// ---------------------------------------------------------------------------
// Helpers used by background jobs
// ---------------------------------------------------------------------------

/// TLS settings for every ureq agent: trust the operating system's roots,
/// exactly like the WebView does, so Ferrum's own requests and the engine
/// agree on which certificates are valid. ureq's bundled WebPki roots are
/// compiled out, so an agent without this would panic on its first request.
pub fn platform_tls() -> ureq::tls::TlsConfig {
    ureq::tls::TlsConfig::builder()
        .root_certs(ureq::tls::RootCerts::PlatformVerifier)
        .build()
}

/// An HTTP client that goes through our own proxy (so DoH and filtering
/// apply to the browser's own requests too).
pub fn proxied_agent(port: u16, timeout: Duration) -> Result<ureq::Agent> {
    let proxy = ureq::Proxy::new(&format!("http://127.0.0.1:{port}"))?;
    Ok(ureq::Agent::config_builder()
        .tls_config(platform_tls())
        .proxy(Some(proxy))
        .timeout_global(Some(timeout))
        .http_status_as_error(false)
        .user_agent(concat!("Ferrum/", env!("CARGO_PKG_VERSION")))
        .build()
        .into())
}

/// Can `url` be reached over HTTPS? Any HTTP response (even 4xx/5xx) proves a
/// working TLS endpoint; connection or certificate errors do not.
pub fn probe_https(port: u16, url: &Url) -> bool {
    let Ok(agent) = proxied_agent(port, Duration::from_secs(8)) else {
        return false;
    };
    agent.head(url.as_str()).call().is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every agent must carry an explicit root store: ureq panics (and the
    /// release build aborts) when a TLS handshake reaches its compiled-out
    /// WebPki default. A local listener that accepts and hangs up drives the
    /// agents into TLS setup without touching the network.
    #[test]
    fn agents_have_root_store() {
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        std::thread::spawn(move || {
            for conn in listener.incoming().take(2) {
                drop(conn);
            }
        });
        let url = format!("https://localhost:{port}/");
        let resolver = Resolver::new(DohProvider::Cloudflare, true);
        assert!(resolver.agent.get(&url).call().is_err());
        let direct: ureq::Agent = ureq::Agent::config_builder()
            .tls_config(platform_tls())
            .timeout_global(Some(Duration::from_secs(2)))
            .build()
            .into();
        assert!(direct.head(&url).call().is_err());
    }

    #[test]
    fn dns_query_encoding() {
        let q = build_dns_query("example.com", 1).unwrap();
        assert_eq!(q.get(12..), Some(&b"\x07example\x03com\x00\x00\x01\x00\x01"[..]));
        assert!(build_dns_query("bad..name", 1).is_none());
        assert!(build_dns_query(&"a".repeat(64), 1).is_none());
        assert!(build_dns_query("evil\x00.com", 1).is_none());
    }

    #[test]
    fn dns_response_parsing() {
        let mut r = build_dns_query("example.com", 1).unwrap();
        r[2] = 0x81;
        r[3] = 0x80;
        r[7] = 1; // ANCOUNT = 1
        r.extend_from_slice(&[0xC0, 0x0C, 0, 1, 0, 1, 0, 0, 0x0E, 0x10, 0, 4, 93, 184, 215, 14]);
        let (ips, ttl) = parse_dns_response(&r).unwrap();
        assert_eq!(ips, vec![IpAddr::V4(Ipv4Addr::new(93, 184, 215, 14))]);
        assert_eq!(ttl, 3600);
        // Truncated packets and pointer loops must not panic.
        for cut in 0..r.len() {
            let _ = parse_dns_response(&r[..cut]);
        }
        let mut lie = r.clone();
        let n = lie.len();
        lie[n - 5] = 200; // rdlen past the end
        assert!(parse_dns_response(&lie).is_none());
    }

    #[test]
    fn host_port_parsing() {
        assert_eq!(split_host_port("example.com:443"), Some(("example.com", 443)));
        assert_eq!(split_host_port("[::1]:8080"), Some(("::1", 8080)));
        assert_eq!(split_host_port("example.com:0"), None);
        assert_eq!(split_host_port("exa mple.com:443"), None);
        assert_eq!(split_host_port("example.com"), None);
    }
}
