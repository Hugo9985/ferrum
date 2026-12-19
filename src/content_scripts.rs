//! Scripts injected into content views. They run with the page's privileges
//! (no isolated world is available through the WebView APIs), so they are
//! convenience features only — every security decision is made in Rust.

/// Link-hover status pill (bottom-left URL preview) in a closed shadow root,
/// plus tracking-parameter removal on link clicks before the request leaves.
pub fn init_script(strip_params: bool) -> String {
    let params = crate::adblock::tracking_params_js();
    let mut s = String::with_capacity(6000);
    s.push_str(crate::shortcuts::KEY_FORWARDER_JS);
    s.push_str(STATUS_PILL_JS);
    if strip_params {
        s.push_str("(function(P){");
        s.push_str(LINK_CLEANER_JS);
        s.push_str(&format!("}})({params});"));
    }
    s
}

const STATUS_PILL_JS: &str = r#"
(function () {
  if (window.top !== window || window.__ferrumStatus) return;
  Object.defineProperty(window, '__ferrumStatus', { value: true });
  var host, pill, hideTimer;
  function ensure() {
    if (pill) return;
    host = document.createElement('ferrum-status');
    host.style.cssText = 'all:initial;position:fixed;left:0;bottom:0;z-index:2147483647;pointer-events:none;';
    var root = host.attachShadow({ mode: 'closed' });
    pill = document.createElement('div');
    pill.style.cssText = 'max-width:60vw;padding:3px 8px;margin:0;font:12px system-ui,sans-serif;color:#fbfbfe;background:#2b2a33;border:1px solid #52525e;border-left:0;border-bottom:0;border-top-right-radius:4px;white-space:nowrap;overflow:hidden;text-overflow:ellipsis;opacity:0;transition:opacity .1s;';
    root.appendChild(pill);
    (document.documentElement || document).appendChild(host);
  }
  document.addEventListener('mouseover', function (e) {
    var a = e.target && e.target.closest ? e.target.closest('a[href]') : null;
    if (!a) return;
    ensure();
    clearTimeout(hideTimer);
    pill.textContent = String(a.href).slice(0, 2048);
    pill.style.opacity = '1';
  }, true);
  document.addEventListener('mouseout', function (e) {
    var a = e.target && e.target.closest ? e.target.closest('a[href]') : null;
    if (!a || !pill) return;
    hideTimer = setTimeout(function () { pill.style.opacity = '0'; }, 120);
  }, true);
})();
"#;

const LINK_CLEANER_JS: &str = r#"
  if (window.__ferrumClean) return;
  Object.defineProperty(window, '__ferrumClean', { value: true });
  function tracking(name) {
    var n = name.toLowerCase();
    if (P.names.some(function (x) { return x.toLowerCase() === n; })) return true;
    return P.prefixes.some(function (p) { return n.indexOf(p) === 0; });
  }
  function clean(a) {
    try {
      var u = new URL(a.href);
      if (!/^https?:$/.test(u.protocol) || !u.search) return;
      var changed = false;
      Array.from(u.searchParams.keys()).forEach(function (k) {
        if (tracking(k)) { u.searchParams.delete(k); changed = true; }
      });
      if (changed) a.href = u.toString();
    } catch (_) {}
  }
  ['mousedown', 'click', 'auxclick', 'keydown'].forEach(function (t) {
    document.addEventListener(t, function (e) {
      var a = e.target && e.target.closest ? e.target.closest('a[href]') : null;
      if (a) clean(a);
    }, true);
  });
"#;

/// Inject an element-hiding stylesheet. `css_json` is a JSON string literal.
pub fn cosmetic_script(css_json: &str) -> String {
    format!(
        "(function(c){{try{{if(document.getElementById('__ferrum_cosmetic'))return;var s=document.createElement('style');s.id='__ferrum_cosmetic';s.textContent=c;(document.head||document.documentElement).appendChild(s);}}catch(_){{}}}})({css_json});"
    )
}

/// Evaluates to `true` when the page looks like an article.
pub const READERABLE_JS: &str = r#"
(function () {
  try {
    if (!document.body || location.protocol.indexOf('http') !== 0) return false;
    var ps = document.querySelectorAll('article p, main p, [role=main] p, .post p, .entry-content p, #content p');
    var text = 0;
    for (var i = 0; i < ps.length && i < 200; i++) text += (ps[i].textContent || '').length;
    return ps.length >= 4 && text > 1200;
  } catch (_) { return false; }
})()
"#;

/// Toggle a simplified reading view built from the page's main content.
pub fn reader_toggle_script(dark: bool) -> String {
    let (bg, fg, muted) = if dark { ("#1c1b22", "#fbfbfe", "#cfcfd8") } else { ("#f9f9fb", "#15141a", "#5b5b66") };
    format!(
        r#"(function () {{
  var existing = document.getElementById('__ferrum_reader');
  if (existing) {{ existing.remove(); document.documentElement.style.overflow = ''; return false; }}
  var cands = Array.from(document.querySelectorAll('article, main, [role=main], .post, .entry-content, #content'));
  if (!cands.length) cands = [document.body];
  var best = cands.reduce(function (a, b) {{
    return (b.querySelectorAll('p').length > a.querySelectorAll('p').length) ? b : a;
  }});
  var host = document.createElement('div');
  host.id = '__ferrum_reader';
  host.style.cssText = 'all:initial;position:fixed;inset:0;z-index:2147483647;background:{bg};overflow:auto;';
  var root = host.attachShadow({{ mode: 'closed' }});
  var st = document.createElement('style');
  st.textContent = ':host{{all:initial}} .w{{max-width:680px;margin:0 auto;padding:48px 24px 96px;font:20px/1.6 Georgia,serif;color:{fg};}} h1{{font:700 34px/1.25 system-ui,sans-serif;margin:0 0 8px}} .src{{font:14px system-ui,sans-serif;color:{muted};margin-bottom:32px}} h2,h3,h4{{font-family:system-ui,sans-serif}} img{{max-width:100%;height:auto;border-radius:4px}} pre{{white-space:pre-wrap;font-size:15px}} blockquote{{border-left:3px solid {muted};margin-left:0;padding-left:16px;color:{muted}}} a{{color:inherit}}';
  root.appendChild(st);
  var w = document.createElement('div'); w.className = 'w';
  var h = document.createElement('h1'); h.textContent = document.title; w.appendChild(h);
  var src = document.createElement('div'); src.className = 'src'; src.textContent = location.hostname; w.appendChild(src);
  var allowed = {{P:1,H2:1,H3:1,H4:1,UL:1,OL:1,BLOCKQUOTE:1,PRE:1,FIGURE:1,IMG:1}};
  function copy(node, out) {{
    Array.from(node.children).forEach(function (c) {{
      if (allowed[c.tagName]) {{
        var e;
        if (c.tagName === 'IMG') {{
          if (!/^https?:/.test(c.currentSrc || c.src)) return;
          e = document.createElement('img'); e.src = c.currentSrc || c.src; e.alt = c.alt || '';
        }} else if (c.tagName === 'UL' || c.tagName === 'OL') {{
          e = document.createElement(c.tagName);
          Array.from(c.querySelectorAll(':scope > li')).forEach(function (li) {{ var l = document.createElement('li'); l.textContent = li.textContent; e.appendChild(l); }});
        }} else if (c.tagName === 'FIGURE') {{
          e = document.createElement('figure'); copy(c, e);
        }} else {{
          e = document.createElement(c.tagName); e.textContent = c.textContent;
        }}
        out.appendChild(e);
      }} else if (c.children.length) {{ copy(c, out); }}
    }});
  }}
  copy(best, w);
  root.appendChild(w);
  document.documentElement.appendChild(host);
  document.documentElement.style.overflow = 'hidden';
  return true;
}})()"#
    )
}
