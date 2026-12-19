// Behaviour for internal about: pages. Every action becomes a typed IPC
// message that Rust validates against the page's origin.
'use strict';
(function () {
  const post = (m) => { try { window.ipc.postMessage(JSON.stringify(m)); } catch (_) { /* host gone */ } };

  function prefValue(el) {
    if (el.type === 'checkbox') return el.checked;
    if (el.dataset.type === 'number') return Number(el.value);
    if (el.dataset.empty !== undefined && el.value.trim() === '') return el.dataset.empty;
    return el.value.trim();
  }

  document.addEventListener('change', (e) => {
    const el = e.target;
    if (el && el.dataset && el.dataset.pref) {
      post({ cmd: 'set_pref', pref: { key: el.dataset.pref, value: prefValue(el) } });
    }
  });

  document.addEventListener('keydown', (e) => {
    const el = e.target;
    if (e.key === 'Enter' && el && el.dataset && el.dataset.pref && el.type === 'url') {
      e.preventDefault();
      el.blur();
    }
  });

  document.addEventListener('submit', (e) => {
    e.preventDefault();
    const form = e.target;
    const q = form.querySelector('input[name="q"]');
    const value = q ? q.value : '';
    if (form.dataset.action === 'search') { if (value.trim()) post({ cmd: 'search', query: value.slice(0, 2048) }); }
    else if (form.dataset.action === 'history_search') post({ cmd: 'history_search', query: value.slice(0, 256) });
  });

  document.addEventListener('click', (e) => {
    const open = e.target.closest('a[data-open]');
    if (open) { e.preventDefault(); post({ cmd: 'open_url', url: open.dataset.open }); return; }
    const b = e.target.closest('[data-action]');
    if (!b || b.tagName === 'FORM') return;
    e.preventDefault();
    if (b.dataset.confirm && !window.confirm(b.dataset.confirm)) return;
    const d = b.dataset;
    switch (d.action) {
      case 'open_page': post({ cmd: 'open_page', page: d.page }); break;
      case 'clear_history': post({ cmd: 'clear_history' }); break;
      case 'clear_site_data': post({ cmd: 'clear_site_data' }); break;
      case 'delete_history': post({ cmd: 'delete_history', id: Number(d.id) }); break;
      case 'remove_bookmark': post({ cmd: 'remove_bookmark', id: Number(d.id) }); break;
      case 'remove_top_site': post({ cmd: 'remove_top_site', url: d.url }); break;
      case 'download': post({ cmd: 'download', id: Number(d.id), action: d.dl }); break;
      case 'https_continue': post({ cmd: 'https_continue', url: d.url }); break;
      case 'update_filters': b.disabled = true; b.textContent = 'Updating…'; post({ cmd: 'update_filters' }); break;
      case 'remove_shield_exception': post({ cmd: 'remove_shield_exception', site: d.site }); break;
      case 'set_pref': post({ cmd: 'set_pref', pref: { key: d.key, value: d.value } }); break;
      case 'back': post({ cmd: 'back' }); break;
      default: break;
    }
  });

  function fallbacks() {
    document.querySelectorAll('img[data-fallback]').forEach((img) => {
      img.addEventListener('error', () => {
        const letter = img.parentElement && img.parentElement.querySelector('.letter');
        if (letter) { letter.hidden = false; img.remove(); return; }
        const s = document.createElement('span');
        s.className = 'icon';
        s.setAttribute('data-icon', 'globe');
        img.replaceWith(s);
        if (window.FerrumIcons) window.FerrumIcons.fill(s.parentElement);
      }, { once: true });
    });
  }
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', fallbacks);
  else fallbacks();
})();
