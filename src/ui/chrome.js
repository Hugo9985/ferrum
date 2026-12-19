// Browser chrome controller. Renders state pushed from Rust and turns user
// gestures into typed IPC messages. All text is inserted with textContent;
// innerHTML is used only for the constant SVG icons.
'use strict';
(function () {
  const $ = (id) => document.getElementById(id);
  const post = (m) => { try { window.ipc.postMessage(JSON.stringify(m)); } catch (_) { /* host gone */ } };
  const icon = (name) => { const s = document.createElement('span'); s.className = 'ico'; s.innerHTML = window.FerrumIcons.get(name); return s; };
  const setIcon = (el, name) => { const i = el.querySelector('.ico'); if (i && i.dataset.cur !== name) { i.innerHTML = window.FerrumIcons.get(name); i.dataset.cur = name; } };

  let S = null;
  const tabEls = new Map();
  let urlFocused = false;
  let userTyped = false;
  let suggestions = [];
  let selIdx = -1;
  let typedValue = '';
  let lastClosed = { kind: null, at: 0 };
  let dragId = null;

  // ------------------------------------------------------------------ tabs
  function faviconEl(t) {
    const wrap = document.createElement('span');
    wrap.className = 'tab-icon';
    fillFavicon(wrap, t);
    return wrap;
  }

  function fillFavicon(wrap, t) {
    const key = (t.icon || '') + '|' + (t.favicon || '');
    if (wrap.dataset.key === key) return;
    wrap.dataset.key = key;
    wrap.textContent = '';
    if (t.icon) { wrap.appendChild(icon(t.icon)); return; }
    if (t.favicon && S && S.favicons) {
      const img = document.createElement('img');
      img.alt = '';
      img.referrerPolicy = 'no-referrer';
      img.src = 'https://' + t.favicon + '/favicon.ico';
      img.addEventListener('error', () => { wrap.textContent = ''; wrap.appendChild(icon('globe')); }, { once: true });
      wrap.appendChild(img);
      return;
    }
    wrap.appendChild(icon('globe'));
  }

  function makeTab(t) {
    const el = document.createElement('div');
    el.className = 'tab';
    el.setAttribute('role', 'tab');
    el.draggable = true;
    el.dataset.id = String(t.id);
    el.appendChild(faviconEl(t));
    const title = document.createElement('span');
    title.className = 'tab-title';
    el.appendChild(title);
    const close = document.createElement('button');
    close.className = 'tab-close';
    close.title = 'Close Tab';
    close.appendChild(icon('close'));
    close.addEventListener('mousedown', (e) => e.stopPropagation());
    close.addEventListener('click', (e) => { e.stopPropagation(); post({ cmd: 'close_tab', id: t.id }); });
    el.appendChild(close);
    el.addEventListener('mousedown', (e) => { if (e.button === 0) post({ cmd: 'select_tab', id: Number(el.dataset.id) }); });
    el.addEventListener('auxclick', (e) => { if (e.button === 1) { e.preventDefault(); post({ cmd: 'close_tab', id: Number(el.dataset.id) }); } });
    el.addEventListener('contextmenu', (e) => {
      e.preventDefault();
      openPopup('tab_menu', e.clientX, e.clientY, 290, 300, Number(el.dataset.id));
    });
    el.addEventListener('dragstart', (e) => { dragId = Number(el.dataset.id); e.dataTransfer.effectAllowed = 'move'; e.dataTransfer.setData('text/plain', ''); });
    el.addEventListener('dragover', (e) => {
      if (dragId === null) return;
      e.preventDefault();
      const r = el.getBoundingClientRect();
      const after = e.clientX > r.left + r.width / 2;
      el.classList.toggle('drop-after', after);
      el.classList.toggle('drop-before', !after);
    });
    el.addEventListener('dragleave', () => el.classList.remove('drop-after', 'drop-before'));
    el.addEventListener('drop', (e) => {
      e.preventDefault();
      el.classList.remove('drop-after', 'drop-before');
      if (dragId === null || !S) return;
      const r = el.getBoundingClientRect();
      const after = e.clientX > r.left + r.width / 2;
      let to = S.tabs.findIndex((x) => x.id === Number(el.dataset.id));
      const from = S.tabs.findIndex((x) => x.id === dragId);
      if (to < 0 || from < 0) return;
      if (after) to += 1;
      if (from < to) to -= 1;
      post({ cmd: 'move_tab', id: dragId, to: Math.max(0, to) });
      dragId = null;
    });
    el.addEventListener('dragend', () => { dragId = null; });
    return el;
  }

  function renderTabs() {
    const box = $('tabs');
    const seen = new Set();
    S.tabs.forEach((t, i) => {
      let el = tabEls.get(t.id);
      if (!el) { el = makeTab(t); tabEls.set(t.id, el); }
      seen.add(t.id);
      el.classList.toggle('selected', t.id === S.active);
      el.classList.toggle('pinned', t.pinned);
      el.classList.toggle('loading', t.loading);
      el.setAttribute('aria-selected', t.id === S.active ? 'true' : 'false');
      const title = t.title || t.url || 'New Tab';
      const tt = el.querySelector('.tab-title');
      if (tt.textContent !== title) tt.textContent = title;
      el.title = title;
      fillFavicon(el.querySelector('.tab-icon'), t);
      if (box.children[i] !== el) box.insertBefore(el, box.children[i] || null);
    });
    for (const [id, el] of tabEls) {
      if (!seen.has(id)) { el.remove(); tabEls.delete(id); }
    }
    layoutTabs();
  }

  function layoutTabs() {
    if (!S) return;
    const strip = $('tabstrip');
    const scroll = $('tabs-scroll');
    let fixed = 0;
    for (const id of ['traffic-light-space', 'private-indicator', 'all-tabs', 'window-controls', 'new-tab']) {
      const e = $(id);
      if (e && e.offsetParent !== null) fixed += e.offsetWidth + 4;
    }
    const pinned = S.tabs.filter((t) => t.pinned).length;
    const normal = S.tabs.length - pinned;
    const avail = strip.clientWidth - fixed - 40 - pinned * 40;
    const w = normal ? Math.max(76, Math.min(225, Math.floor(avail / normal) - 4)) : 225;
    $('tabs').style.setProperty('--tab-w', w + 'px');
    $('tabs').classList.add('tabs-shrink');
    const overflow = scroll.scrollWidth > scroll.clientWidth + 1;
    $('scroll-left').hidden = !overflow;
    $('scroll-right').hidden = !overflow;
    const sel = tabEls.get(S.active);
    if (sel && overflow) {
      const r = sel.getBoundingClientRect();
      const sr = scroll.getBoundingClientRect();
      if (r.left < sr.left || r.right > sr.right) sel.scrollIntoView({ block: 'nearest', inline: 'nearest' });
    }
  }

  // ---------------------------------------------------------------- urlbar
  function renderNav() {
    const n = S.nav;
    $('back').disabled = !n.can_back;
    $('forward').disabled = !n.can_forward;
    const rl = $('reload');
    setIcon(rl, n.loading ? 'stop' : 'reload');
    rl.title = n.loading ? 'Stop loading this page (Esc)' : 'Reload current page (Ctrl+R)';
    if (!urlFocused || !userTyped) {
      const input = $('urlbar-input');
      const v = urlFocused ? n.url : n.display;
      if (input.value !== v) input.value = v;
    }
    const site = $('site-icon');
    site.classList.toggle('insecure', n.security === 'http');
    const map = { https: ['lock', 'Connection secure'], http: ['lock-broken', 'Connection not secure'], internal: ['info', 'This is a secure ' + S.app + ' page'], blank: ['search', ''] };
    const [ic, tip] = map[n.security] || map.blank;
    setIcon(site, ic);
    site.title = tip;
    const sh = $('shield');
    sh.hidden = n.security !== 'https' && n.security !== 'http';
    sh.classList.toggle('off', !n.shield);
    sh.classList.toggle('active', n.shield && n.blocked > 0);
    setIcon(sh, n.shield ? 'shield' : 'shield-off');
    sh.title = n.shield ? (n.blocked + ' trackers blocked on this site') : 'Tracking protection is OFF for this site';
    const star = $('star');
    star.hidden = !(n.security === 'https' || n.security === 'http');
    star.classList.toggle('starred', n.bookmarked);
    setIcon(star, n.bookmarked ? 'star-filled' : 'star');
    star.title = n.bookmarked ? 'Edit this bookmark (Ctrl+D)' : 'Bookmark this page (Ctrl+D)';
    $('reader').hidden = !n.readerable;
    $('reader').classList.toggle('active', !!n.reader);
  }

  function renderChromeBits() {
    document.body.classList.toggle('private', S.private);
    document.body.classList.toggle('no-bookmarks', !S.show_bookmarks);
    document.body.classList.toggle('theme-light', S.theme === 'light');
    document.body.classList.toggle('system-titlebar', S.system_titlebar);
    document.body.className = document.body.className.replace(/platform-\w+/g, '').trim() + ' platform-' + S.platform;
    $('private-indicator').hidden = !S.private;
    setIcon($('wc-max'), S.maximized ? 'restore' : 'maximize');
    $('wc-max').title = S.maximized ? 'Restore Down' : 'Maximize';
    const dl = $('downloads');
    dl.hidden = !S.downloads.visible;
    dl.classList.toggle('active', S.downloads.active > 0);
    dl.classList.toggle('attention', S.downloads.attention > 0);
    dl.classList.toggle('warning', S.downloads.warning);
    dl.title = S.downloads.active > 0 ? ('Downloads — ' + S.downloads.active + ' in progress') : 'Downloads';
    const badge = $('blocked-badge');
    badge.hidden = !(S.nav.blocked > 0 && S.nav.shield);
    badge.textContent = S.nav.blocked > 99 ? '99+' : String(S.nav.blocked);
    for (const [id, kind] of [['menu', 'app_menu'], ['downloads', 'downloads'], ['all-tabs', 'all_tabs'], ['shield', 'shield']]) {
      $(id).classList.toggle('open', S.popup === kind);
    }
    $('sidebar-btn').classList.toggle('open', S.sidebar);
  }

  function renderBookmarks() {
    const bar = $('bookmarks-bar');
    const key = JSON.stringify(S.bookmarks) + S.favicons;
    if (bar.dataset.key === key) return;
    bar.dataset.key = key;
    bar.textContent = '';
    if (!S.bookmarks.length) {
      const e = document.createElement('span');
      e.className = 'bm-empty';
      e.textContent = 'For quick access, place your bookmarks here on the bookmarks toolbar.';
      bar.appendChild(e);
      return;
    }
    for (const b of S.bookmarks) {
      const btn = document.createElement('button');
      btn.className = 'bm';
      btn.title = b.title ? b.title + '\n' + b.url : b.url;
      const ic = document.createElement('span');
      ic.className = 'tab-icon';
      fillFavicon(ic, { favicon: b.favicon });
      btn.appendChild(ic);
      const l = document.createElement('span');
      l.className = 'label';
      l.textContent = b.title || b.url;
      btn.appendChild(l);
      btn.addEventListener('click', () => post({ cmd: 'open_url', url: b.url, new_tab: false }));
      btn.addEventListener('auxclick', (e) => { if (e.button === 1) post({ cmd: 'open_url', url: b.url, new_tab: true }); });
      bar.appendChild(btn);
    }
  }

  // ---------------------------------------------------------------- popups
  function openPopup(kind, x, y, w, h, tab) {
    if (lastClosed.kind === kind && Date.now() - lastClosed.at < 250) return; // click toggled it closed
    post({ cmd: 'popup_open', kind: kind, x: Math.round(x), y: Math.round(y), w: Math.round(w), h: Math.round(h), tab: tab === undefined ? null : tab });
  }

  function anchorRight(btn, kind, w, h) {
    const r = btn.getBoundingClientRect();
    openPopup(kind, Math.max(4, r.right - w + 6), r.bottom + 2, w, h);
  }

  function urlbarPopup() {
    const r = $('urlbar').getBoundingClientRect();
    openPopup('urlbar', r.left, r.bottom + 2, r.width, 360);
  }

  // ------------------------------------------------------------ bindings
  function bind() {
    const input = $('urlbar-input');
    input.addEventListener('focus', () => {
      urlFocused = true;
      userTyped = false;
      $('urlbar').classList.add('focused');
      if (S) input.value = S.nav.url;
      requestAnimationFrame(() => input.select());
    });
    input.addEventListener('blur', () => {
      urlFocused = false;
      userTyped = false;
      $('urlbar').classList.remove('focused');
      selIdx = -1;
      setTimeout(() => { if (!urlFocused) post({ cmd: 'popup_close' }); }, 150);
      if (S) renderNav();
    });
    input.addEventListener('input', () => {
      userTyped = true;
      typedValue = input.value;
      selIdx = -1;
      if (input.value.trim()) {
        post({ cmd: 'suggest', query: input.value.slice(0, 512) });
        urlbarPopup();
      } else {
        post({ cmd: 'popup_close' });
      }
    });
    input.addEventListener('keydown', (e) => {
      if (e.key === 'Enter') {
        e.preventDefault();
        const v = selIdx >= 0 && suggestions[selIdx] ? suggestions[selIdx].url : input.value;
        post({ cmd: 'popup_close' });
        if (e.altKey || (e.ctrlKey && e.shiftKey)) post({ cmd: 'open_url', url: v, new_tab: true });
        else post({ cmd: 'navigate', input: v });
        userTyped = false;
        input.blur();
      } else if (e.key === 'Escape') {
        e.preventDefault();
        post({ cmd: 'popup_close' });
        userTyped = false;
        if (S) input.value = S.nav.url;
        input.select();
      } else if ((e.key === 'ArrowDown' || e.key === 'ArrowUp') && suggestions.length) {
        e.preventDefault();
        const n = suggestions.length + 1; // +1: the "search for" row at index -1
        let i = selIdx + 1;
        i = (i + (e.key === 'ArrowDown' ? 1 : -1) + n) % n;
        selIdx = i - 1;
        input.value = selIdx >= 0 ? suggestions[selIdx].url : typedValue;
        post({ cmd: 'popup_highlight', index: selIdx });
      }
    });

    $('back').addEventListener('click', () => post({ cmd: 'back' }));
    $('forward').addEventListener('click', () => post({ cmd: 'forward' }));
    $('reload').addEventListener('click', () => post({ cmd: S && S.nav.loading ? 'stop' : 'reload' }));
    $('home').addEventListener('click', () => post({ cmd: 'home' }));
    $('new-tab').addEventListener('click', () => post({ cmd: 'new_tab' }));
    $('star').addEventListener('click', () => post({ cmd: 'toggle_bookmark' }));
    $('reader').addEventListener('click', () => post({ cmd: 'reader_mode' }));
    $('sidebar-btn').addEventListener('click', () => post({ cmd: 'toggle_sidebar' }));
    $('addons').addEventListener('click', () => post({ cmd: 'open_page', page: 'addons' }));
    $('menu').addEventListener('click', () => anchorRight($('menu'), 'app_menu', 340, 560));
    $('downloads').addEventListener('click', () => { post({ cmd: 'downloads_seen' }); anchorRight($('downloads'), 'downloads', 380, 420); });
    $('all-tabs').addEventListener('click', () => anchorRight($('all-tabs'), 'all_tabs', 360, 480));
    $('shield').addEventListener('click', () => {
      const r = $('shield').getBoundingClientRect();
      openPopup('shield', r.left - 4, r.bottom + 6, 360, 330);
    });
    $('scroll-left').addEventListener('click', () => { $('tabs-scroll').scrollLeft -= 200; });
    $('scroll-right').addEventListener('click', () => { $('tabs-scroll').scrollLeft += 200; });
    $('tabs-scroll').addEventListener('wheel', (e) => { $('tabs-scroll').scrollLeft += e.deltaY || e.deltaX; e.preventDefault(); }, { passive: false });

    $('wc-min').addEventListener('click', () => post({ cmd: 'window', action: 'minimize' }));
    $('wc-max').addEventListener('click', () => post({ cmd: 'window', action: 'maximize' }));
    $('wc-close').addEventListener('click', () => post({ cmd: 'window', action: 'close' }));

    // Window dragging from empty tab-strip space; double-click maximises.
    const dragTargets = new Set(['tabstrip', 'drag-space', 'tabs', 'tabs-scroll', 'titlebar', 'traffic-light-space']);
    $('titlebar').addEventListener('mousedown', (e) => {
      if (e.button !== 0 || !dragTargets.has(e.target.id)) return;
      if (S && !S.maximized && e.clientY <= 4) {
        const w = window.innerWidth;
        post({ cmd: 'window', action: e.clientX < 8 ? 'resize_top_left' : e.clientX > w - 8 ? 'resize_top_right' : 'resize_top' });
        return;
      }
      if (e.detail === 2) post({ cmd: 'window', action: 'maximize' });
      else post({ cmd: 'window', action: 'drag' });
    });
    $('titlebar').addEventListener('mousemove', (e) => {
      const edge = S && !S.maximized && e.clientY <= 4 && dragTargets.has(e.target.id);
      $('titlebar').style.cursor = edge ? (e.clientX < 8 ? 'nw-resize' : e.clientX > window.innerWidth - 8 ? 'ne-resize' : 'n-resize') : '';
    });
    $('tabs-scroll').addEventListener('dblclick', (e) => { if (e.target.id === 'tabs' || e.target.id === 'tabs-scroll') post({ cmd: 'new_tab' }); });

    window.addEventListener('resize', layoutTabs);
    window.addEventListener('focus', () => document.body.classList.add('focused'));
    window.addEventListener('blur', () => document.body.classList.remove('focused'));
    document.addEventListener('contextmenu', (e) => { if (e.target !== input) e.preventDefault(); });
    document.addEventListener('dragover', (e) => e.preventDefault());
    document.addEventListener('drop', (e) => e.preventDefault());
  }

  // --------------------------------------------------------------- API
  const api = {
    update(state) {
      S = state;
      renderChromeBits();
      renderTabs();
      renderNav();
      renderBookmarks();
    },
    focusUrlbar() {
      const input = $('urlbar-input');
      input.focus();
      input.select();
    },
    suggestions(list) {
      suggestions = Array.isArray(list) ? list.slice(0, 12) : [];
      selIdx = -1;
    },
    popupClosed(kind) { lastClosed = { kind: kind, at: Date.now() }; },
    reloadTheme(stamp) { $('theme').href = '/theme.css?v=' + encodeURIComponent(String(stamp)); }
  };
  Object.defineProperty(window, 'ferrum', { value: Object.freeze(api), writable: false, configurable: false });

  function start() {
    window.FerrumIcons.fill();
    bind();
    document.body.classList.add('focused');
    post({ cmd: 'ready' });
  }
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', start);
  else start();
})();
