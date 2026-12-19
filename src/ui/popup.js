// Popup panels (app menu, downloads, all tabs, tab context menu, tracking
// protection, address-bar suggestions) rendered in the overlay view.
'use strict';
(function () {
  const panel = () => document.getElementById('panel');
  const post = (m) => { try { window.ipc.postMessage(JSON.stringify(m)); } catch (_) { /* host gone */ } };
  const icon = (name) => { const s = document.createElement('span'); s.className = 'ico'; s.innerHTML = window.FerrumIcons.get(name); return s; };
  let kind = null;
  let S = null;
  let closing = false;

  function close() {
    if (closing) return;
    closing = true;
    post({ cmd: 'popup_close' });
  }

  function el(tag, cls, text) {
    const e = document.createElement(tag);
    if (cls) e.className = cls;
    if (text !== undefined) e.textContent = text;
    return e;
  }

  function fav(host) {
    if (host && S && S.favicons) {
      const img = document.createElement('img');
      img.alt = '';
      img.referrerPolicy = 'no-referrer';
      img.src = 'https://' + host + '/favicon.ico';
      img.addEventListener('error', () => img.replaceWith(icon('globe')), { once: true });
      return img;
    }
    return icon('globe');
  }

  function item(ic, label, key, msg, opts) {
    const b = el('button', 'p-item');
    b.setAttribute('role', 'menuitem');
    if (ic) b.appendChild(typeof ic === 'string' ? icon(ic) : ic);
    b.appendChild(el('span', 'grow', label));
    if (key) b.appendChild(el('span', 'key', key));
    const fire = () => { post(msg); if (!(opts && opts.keepOpen)) close(); };
    if (kind === 'urlbar') b.addEventListener('mousedown', (e) => { e.preventDefault(); fire(); });
    else b.addEventListener('click', fire);
    return b;
  }

  const sep = () => el('div', 'p-sep');
  const mod = () => (S && S.platform === 'macos' ? '⌘' : 'Ctrl+');

  function appMenu(p) {
    const m = mod();
    p.append(
      item('tab', 'New tab', m + 'T', { cmd: 'new_tab' }),
      item('window', 'New window', m + 'N', { cmd: 'new_window', private: false }),
      item('private', 'New private window', m + 'Shift+P', { cmd: 'new_window', private: true }),
      sep(),
      item('bookmark', 'Bookmarks', m + 'Shift+O', { cmd: 'open_page', page: 'bookmarks' }),
      item('history', 'History', m + 'H', { cmd: 'open_page', page: 'history' }),
      item('download', 'Downloads', m + 'J', { cmd: 'open_page', page: 'downloads' }),
      item('addons', 'Add-ons and themes', m + 'Shift+A', { cmd: 'open_page', page: 'addons' }),
      sep(),
      item('print', 'Print…', m + 'P', { cmd: 'print' }),
      sep()
    );
    const z = el('div', 'p-zoom');
    z.appendChild(el('span', 'grow', 'Zoom'));
    const out = el('button'); out.title = 'Zoom out (' + m + '-)'; out.appendChild(icon('zoom-out'));
    out.addEventListener('click', () => post({ cmd: 'zoom', delta: -1 }));
    const pct = el('button', 'pct', Math.round((S.nav.zoom || 1) * 100) + '%'); pct.title = 'Reset zoom (' + m + '0)';
    pct.addEventListener('click', () => post({ cmd: 'zoom', delta: 0 }));
    const inn = el('button'); inn.title = 'Zoom in (' + m + '+)'; inn.appendChild(icon('zoom-in'));
    inn.addEventListener('click', () => post({ cmd: 'zoom', delta: 1 }));
    z.append(out, pct, inn);
    p.append(
      z,
      sep(),
      item('settings', 'Settings', '', { cmd: 'open_page', page: 'preferences' }),
      item('shield', 'Privacy protections', '', { cmd: 'open_page', page: 'protections' })
    );
    if (S.can_reopen) p.append(item('undo', 'Reopen closed tab', m + 'Shift+T', { cmd: 'reopen_closed' }));
    p.append(
      item('help', 'About ' + S.app, '', { cmd: 'open_page', page: 'about' }),
      sep(),
      item('exit', 'Exit', S.platform === 'macos' ? '⌘Q' : 'Ctrl+Shift+Q', { cmd: 'quit' })
    );
  }

  function allTabs(p) {
    p.appendChild(el('div', 'p-head', 'All tabs (' + S.tabs.length + ')'));
    for (const t of S.tabs) {
      const b = item(t.icon ? t.icon : fav(t.favicon), t.title || t.url || 'New Tab', '', { cmd: 'select_tab', id: t.id });
      if (t.id === S.active) b.classList.add('selected');
      if (t.pinned) b.appendChild(icon('pin'));
      const x = el('button', 'p-small-btn');
      x.title = 'Close Tab';
      x.appendChild(icon('close'));
      x.addEventListener('click', (e) => { e.stopPropagation(); post({ cmd: 'close_tab', id: t.id }); });
      b.appendChild(x);
      p.appendChild(b);
    }
  }

  function tabMenu(p, extra) {
    const t = S.tabs.find((x) => x.id === extra.tab);
    if (!t) { close(); return; }
    const m = mod();
    p.append(
      item('reload', 'Reload Tab', m + 'R', { cmd: 'reload_tab', id: t.id }),
      item('duplicate', 'Duplicate Tab', '', { cmd: 'duplicate_tab', id: t.id }),
      item('pin', t.pinned ? 'Unpin Tab' : 'Pin Tab', '', { cmd: 'pin_tab', id: t.id, pinned: !t.pinned }),
      sep(),
      item('tab', 'New Tab', m + 'T', { cmd: 'new_tab' }),
      item('undo', 'Reopen Closed Tab', m + 'Shift+T', { cmd: 'reopen_closed' }),
      sep(),
      item(null, 'Close Other Tabs', '', { cmd: 'close_other_tabs', id: t.id }),
      item('close', 'Close Tab', m + 'W', { cmd: 'close_tab', id: t.id })
    );
  }

  function fmtBytes(b) {
    if (b < 1024) return b + ' B';
    const u = ['KB', 'MB', 'GB', 'TB'];
    let v = b / 1024; let i = 0;
    while (v >= 1024 && i < u.length - 1) { v /= 1024; i++; }
    return v.toFixed(1) + ' ' + u[i];
  }

  function downloads(p) {
    const items = S.downloads.items || [];
    if (!items.length) p.appendChild(el('div', 'p-empty', 'No downloads for this session.'));
    for (const d of items.slice(0, 8)) {
      const row = el('div', 'p-dl' + (d.dangerous && d.state === 'awaiting_approval' ? ' warning' : ''));
      row.appendChild(icon(d.dangerous ? 'warning' : 'file'));
      const meta = el('div', 'meta');
      meta.appendChild(el('span', 'name', d.name));
      let status = '';
      if (d.state === 'in_progress') status = 'Downloading — ' + fmtBytes(d.bytes);
      else if (d.state === 'awaiting_approval') status = d.deceptive ? 'Deceptive file — may harm your computer' : d.dangerous ? 'This file type can harm your computer' : fmtBytes(d.bytes) + ' — keep this file?';
      else if (d.state === 'completed') status = 'Saved — ' + fmtBytes(d.bytes);
      else if (d.state === 'failed') status = 'Failed';
      meta.appendChild(el('span', 'status', status));
      row.appendChild(meta);
      const acts = el('div', 'acts');
      if (d.state === 'awaiting_approval') {
        const keep = el('button', 'p-btn ' + (d.dangerous ? 'danger' : 'primary'), d.dangerous ? 'Allow' : 'Keep');
        keep.addEventListener('click', () => post({ cmd: 'download', id: d.id, action: 'keep' }));
        const del = el('button', 'p-btn', 'Delete');
        del.addEventListener('click', () => post({ cmd: 'download', id: d.id, action: 'remove' }));
        acts.append(keep, del);
      } else if (d.state !== 'in_progress') {
        const rm = el('button', 'p-small-btn');
        rm.title = 'Remove from list';
        rm.appendChild(icon('close'));
        rm.addEventListener('click', () => post({ cmd: 'download', id: d.id, action: 'remove' }));
        acts.append(rm);
      }
      row.appendChild(acts);
      p.appendChild(row);
    }
    p.append(sep(), item(null, 'Show all downloads', '', { cmd: 'open_page', page: 'downloads' }));
  }

  function shield(p) {
    const n = S.nav;
    const head = el('div', 'p-head');
    head.append(icon(n.shield ? 'shield' : 'shield-off'), el('span', '', 'Protections for ' + (n.host || 'this site')));
    p.appendChild(head);
    const row = el('div', 'p-toggle-row');
    const label = el('span', 'grow', 'Enhanced Tracking Protection is ' + (n.shield ? 'ON' : 'OFF') + ' for this site');
    const sw = el('button', 'switch-btn' + (n.shield ? ' on' : ''));
    sw.title = n.shield ? 'Turn off protections for this site' : 'Turn on protections for this site';
    sw.addEventListener('click', () => post({ cmd: 'set_shield', enabled: !n.shield }));
    row.append(label, sw);
    p.appendChild(row);
    p.appendChild(el('div', 'p-sub', n.shield ? 'Site not working? Turn off protections and the page will reload.' : 'Protections are off. Ads and trackers may follow you.'));
    p.appendChild(sep());
    const stat = el('div', 'p-stat');
    stat.append(el('span', 'num', String(n.blocked)), el('span', '', 'trackers and ads blocked on this site'));
    p.appendChild(stat);
    const sec = el('div', 'p-stat');
    sec.append(icon(n.security === 'https' ? 'lock' : 'lock-broken'), el('span', '', n.security === 'https' ? 'Connection secure (HTTPS)' : 'Connection not secure'));
    p.appendChild(sec);
    p.append(sep(),
      item('settings', 'Protection settings', '', { cmd: 'open_page', page: 'preferences' }),
      item('shield', 'Show report', '', { cmd: 'open_page', page: 'protections' }));
  }

  let urlRows = [];
  function urlbar(p, extra) {
    urlRows = [];
    const q = extra.query || '';
    const searchRow = item('search', '', '', { cmd: 'navigate', input: q });
    const g = searchRow.querySelector('.grow');
    g.textContent = q;
    const dash = el('span', 'sep-dash', ' — Search with ' + (extra.engine || ''));
    g.appendChild(dash);
    p.appendChild(searchRow);
    urlRows.push(searchRow);
    for (const s of extra.suggestions || []) {
      const b = item(s.bookmarked ? 'star-filled' : fav(s.host), '', '', { cmd: 'open_url', url: s.url, new_tab: false });
      const gg = b.querySelector('.grow');
      gg.textContent = s.title || s.url;
      const u = el('span', 'p-url', ' — ' + s.url);
      gg.appendChild(u);
      p.appendChild(b);
      urlRows.push(b);
    }
    highlight(-1);
  }

  function highlight(i) {
    urlRows.forEach((r, idx) => r.classList.toggle('hl', idx === i + 1));
  }

  function render(k, state, extra) {
    kind = k;
    S = state;
    closing = false;
    document.body.className = 'popup kind-' + k + (S.theme === 'light' ? ' theme-light' : '');
    const p = panel();
    p.textContent = '';
    if (k === 'app_menu') appMenu(p);
    else if (k === 'all_tabs') allTabs(p);
    else if (k === 'tab_menu') tabMenu(p, extra || {});
    else if (k === 'downloads') downloads(p);
    else if (k === 'shield') shield(p);
    else if (k === 'urlbar') urlbar(p, extra || {});
    // scrollHeight is the natural content height, independent of the
    // (possibly not yet resized) viewport the panel is clamped to.
    requestAnimationFrame(() => post({ cmd: 'popup_resize', h: Math.ceil(p.scrollHeight) + 2 }));
  }

  const api = {
    render: render,
    highlight: highlight,
    reloadTheme(stamp) { document.getElementById('theme').href = '/theme.css?v=' + encodeURIComponent(String(stamp)); }
  };
  Object.defineProperty(window, 'ferrumPopup', { value: Object.freeze(api), writable: false, configurable: false });

  window.addEventListener('blur', () => { if (kind && kind !== 'urlbar') close(); });
  window.addEventListener('keydown', (e) => { if (e.key === 'Escape') close(); });
  document.addEventListener('contextmenu', (e) => e.preventDefault());
  function start() { post({ cmd: 'ready' }); }
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', start);
  else start();
})();
