// Monochrome 16x16 icons in the Proton visual weight (1.5px strokes,
// rounded joins). Constants only: never built from untrusted data.
'use strict';
(function () {
  const S = (d, extra) => '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"' + (extra || '') + '>' + d + '</svg>';
  const F = (d) => '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" width="16" height="16" fill="currentColor" aria-hidden="true">' + d + '</svg>';
  const ICONS = {
    back: S('<path d="M13.5 8h-11M7 3.5 2.5 8 7 12.5"/>'),
    forward: S('<path d="M2.5 8h11M9 3.5 13.5 8 9 12.5"/>'),
    reload: S('<path d="M13.25 8A5.25 5.25 0 1 1 11.7 4.3"/><path d="M13.4 1.9v3.2h-3.2"/>'),
    stop: S('<path d="m3.5 3.5 9 9m0-9-9 9"/>'),
    home: S('<path d="M2 7.2 8 2l6 5.2"/><path d="M3.5 6v7.5h3.2V10h2.6v3.5h3.2V6"/>'),
    search: S('<circle cx="6.8" cy="6.8" r="4.6"/><path d="m10.2 10.2 4 4"/>'),
    globe: S('<circle cx="8" cy="8" r="6.2"/><path d="M1.8 8h12.4M8 1.8c1.8 1.8 2.6 3.9 2.6 6.2S9.8 12.4 8 14.2C6.2 12.4 5.4 10.3 5.4 8S6.2 3.6 8 1.8z"/>'),
    lock: S('<rect x="3" y="7" width="10" height="7.5" rx="1.5"/><path d="M5.2 7V5a2.8 2.8 0 0 1 5.6 0v2"/>'),
    'lock-broken': S('<rect x="3" y="7" width="10" height="7.5" rx="1.5"/><path d="M5.2 7V5a2.8 2.8 0 0 1 5.3-1.3"/><path d="m2 2 12 12"/>'),
    info: S('<circle cx="8" cy="8" r="6.2"/><path d="M8 7.2v4M8 4.8v.1"/>'),
    shield: S('<path d="M8 1.6 2.6 3.4v4.2c0 3.3 2.3 5.9 5.4 6.8 3.1-.9 5.4-3.5 5.4-6.8V3.4z"/><path d="M8 1.6v12.8" stroke-opacity=".55"/>'),
    'shield-off': S('<path d="M8 1.6 2.6 3.4v4.2c0 3.3 2.3 5.9 5.4 6.8 3.1-.9 5.4-3.5 5.4-6.8V3.4z"/><path d="m2 2 12 12"/>'),
    star: S('<path d="m8 1.8 1.9 3.9 4.3.6-3.1 3 .7 4.3L8 11.6l-3.8 2 .7-4.3-3.1-3 4.3-.6z"/>'),
    'star-filled': F('<path d="m8 1.2 2.1 4.3 4.7.7-3.4 3.3.8 4.7L8 12l-4.2 2.2.8-4.7L1.2 6.2l4.7-.7z"/>'),
    reader: S('<rect x="2" y="2.5" width="12" height="11" rx="1.5"/><path d="M5 6h6M5 8.5h6M5 11h4"/>'),
    download: S('<path d="M8 2v8.5M4.5 7 8 10.5 11.5 7"/><path d="M2.5 13.5h11"/>'),
    menu: S('<path d="M2.5 4h11M2.5 8h11M2.5 12h11"/>'),
    sidebar: S('<rect x="1.8" y="2.5" width="12.4" height="11" rx="1.5"/><path d="M6 2.5v11"/>'),
    addons: S('<path d="M6 2.5h4v2.2a1.3 1.3 0 1 0 2.6 0V2.5H14v4h-1.4a1.3 1.3 0 1 0 0 2.6H14V14H9.9v-1.4a1.3 1.3 0 1 0-2.6 0V14H2V9.1h1.4a1.3 1.3 0 1 0 0-2.6H2v-4h4z"/>'),
    close: S('<path d="m4 4 8 8m0-8-8 8"/>'),
    plus: S('<path d="M8 2.8v10.4M2.8 8h10.4"/>'),
    'chevron-down': S('<path d="m3.5 6 4.5 4.5L12.5 6"/>'),
    'chevron-left': S('<path d="M10 3.5 5.5 8l4.5 4.5"/>'),
    'chevron-right': S('<path d="M6 3.5 10.5 8 6 12.5"/>'),
    minimize: S('<path d="M3.5 8h9"/>'),
    maximize: S('<rect x="3.5" y="3.5" width="9" height="9" rx="1"/>'),
    restore: S('<rect x="3.5" y="5.5" width="7" height="7" rx="1"/><path d="M5.5 3.5h6a1 1 0 0 1 1 1v6"/>'),
    'win-close': S('<path d="m3.5 3.5 9 9m0-9-9 9"/>'),
    settings: S('<circle cx="8" cy="8" r="2.2"/><path d="M8 1.5v1.8M8 12.7v1.8M14.5 8h-1.8M3.3 8H1.5M12.6 3.4l-1.3 1.3M4.7 11.3l-1.3 1.3M12.6 12.6l-1.3-1.3M4.7 4.7 3.4 3.4"/>'),
    history: S('<circle cx="8" cy="8" r="6.2"/><path d="M8 4.5V8l2.4 1.6"/>'),
    bookmark: S('<path d="M4 2h8v12l-4-3-4 3z"/>'),
    private: S('<path d="M1.5 6.5c1.9-1.7 4-2.5 6.5-2.5s4.6.8 6.5 2.5c-.4 2.8-2.1 4.5-4.3 4.5-1 0-1.6-.6-2.2-1.2-.6.6-1.2 1.2-2.2 1.2-2.2 0-3.9-1.7-4.3-4.5z"/><circle cx="5.3" cy="7.3" r=".9" fill="currentColor"/><circle cx="10.7" cy="7.3" r=".9" fill="currentColor"/>'),
    window: S('<rect x="1.8" y="2.5" width="12.4" height="11" rx="1.5"/><path d="M1.8 5.5h12.4"/>'),
    tab: S('<path d="M1.5 13.5h13M3 13.5V5a1.5 1.5 0 0 1 1.5-1.5h7A1.5 1.5 0 0 1 13 5v8.5"/>'),
    print: S('<path d="M4.5 6V2h7v4M4.5 11.5h-2a1 1 0 0 1-1-1V7a1 1 0 0 1 1-1h11a1 1 0 0 1 1 1v3.5a1 1 0 0 1-1 1h-2"/><rect x="4.5" y="9" width="7" height="5"/>'),
    'zoom-in': S('<path d="M8 3v10M3 8h10"/>'),
    'zoom-out': S('<path d="M3 8h10"/>'),
    fullscreen: S('<path d="M2.5 6V2.5H6M10 2.5h3.5V6M13.5 10v3.5H10M6 13.5H2.5V10"/>'),
    exit: S('<path d="M6 2.5H3a1 1 0 0 0-1 1v9a1 1 0 0 0 1 1h3M10.5 5 13.5 8l-3 3M13.5 8H6"/>'),
    help: S('<circle cx="8" cy="8" r="6.2"/><path d="M6.2 6.2a1.9 1.9 0 1 1 2.6 1.7c-.5.3-.8.7-.8 1.3v.3M8 11.4v.1"/>'),
    pin: S('<path d="M9.8 2 14 6.2l-2 .8-2.5 2.5L9 12.3 3.7 7l2.8-.5L9 4z"/><path d="m6.3 9.7-4 4"/>'),
    duplicate: S('<rect x="5" y="5" width="9" height="9" rx="1.5"/><path d="M11 5V3.5A1.5 1.5 0 0 0 9.5 2h-6A1.5 1.5 0 0 0 2 3.5v6A1.5 1.5 0 0 0 3.5 11H5"/>'),
    undo: S('<path d="M5 3.5 2 6.5l3 3"/><path d="M2 6.5h7.5a4 4 0 0 1 0 8H7"/>'),
    file: S('<path d="M9 1.8H4.2a1.2 1.2 0 0 0-1.2 1.2v10a1.2 1.2 0 0 0 1.2 1.2h7.6A1.2 1.2 0 0 0 13 13V5.8z"/><path d="M9 1.8v4h4"/>'),
    warning: S('<path d="M7.1 2.4 1.6 12.3a1 1 0 0 0 .9 1.5h11a1 1 0 0 0 .9-1.5L8.9 2.4a1 1 0 0 0-1.8 0z"/><path d="M8 6.2v3.3M8 11.6v.1"/>'),
    link: S('<path d="M6.8 9.2a3 3 0 0 0 4.3 0l2-2a3 3 0 0 0-4.3-4.3l-.9.9"/><path d="M9.2 6.8a3 3 0 0 0-4.3 0l-2 2a3 3 0 0 0 4.3 4.3l.9-.9"/>'),
    check: S('<path d="m3 8.5 3.2 3L13 4.5"/>'),
    'warning-big': '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64" width="64" height="64" fill="none" stroke="currentColor" stroke-width="3" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M28.5 9.6 6.4 49.2A4 4 0 0 0 9.9 55h44.2a4 4 0 0 0 3.5-5.8L35.5 9.6a4 4 0 0 0-7 0z"/><path d="M32 24v13M32 45v.2"/></svg>',
    'blocked-big': '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64" width="64" height="64" fill="none" stroke="currentColor" stroke-width="3" stroke-linecap="round" aria-hidden="true"><circle cx="32" cy="32" r="24"/><path d="m15 15 34 34"/></svg>',
    logo: '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64" width="64" height="64" aria-hidden="true"><defs><linearGradient id="feg" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="#00ddff"/><stop offset=".55" stop-color="#0061e0"/><stop offset="1" stop-color="#592acb"/></linearGradient></defs><path d="M32 3.5 56.7 17.75v28.5L32 60.5 7.3 46.25v-28.5z" fill="url(#feg)" stroke="#fbfbfe" stroke-opacity=".25" stroke-width="1.5" stroke-linejoin="round"/><path d="M24 18h18v6.5H31v5.5h9v6.5h-9V46h-7z" fill="#fbfbfe"/></svg>'
  };
  // Fill <span data-icon="..."> placeholders.
  function fill(root) {
    (root || document).querySelectorAll('[data-icon]').forEach((el) => {
      const svg = ICONS[el.getAttribute('data-icon')];
      if (svg && !el.firstChild) el.innerHTML = svg;
    });
  }
  window.FerrumIcons = Object.freeze({ icons: Object.freeze(ICONS), fill: fill, get: (n) => ICONS[n] || '' });
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', () => fill());
  else fill();
})();
