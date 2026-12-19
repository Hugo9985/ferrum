//! Keyboard shortcuts (Firefox parity).
//!
//! Key events reach Rust from three places — the chrome view, content views
//! (via a capture-phase listener) and the native window — and all of them go
//! through [`match_shortcut`], so the mapping lives in exactly one place.
//! Web pages can only send *key combinations*, never actions.

use crate::security::KeyCombo;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    NewTab,
    CloseTab,
    ReopenClosedTab,
    FocusUrlbar,
    Reload,
    ReloadBypassCache,
    Stop,
    NextTab,
    PrevTab,
    SelectTab(usize),
    ToggleBookmarksBar,
    BookmarkPage,
    History,
    Downloads,
    Bookmarks,
    NewWindow,
    PrivateWindow,
    Back,
    Forward,
    Home,
    ZoomIn,
    ZoomOut,
    ZoomReset,
    Preferences,
    Quit,
    Devtools,
}

/// Map a key combination to an action. `primary` is Ctrl (Cmd on macOS).
pub fn match_shortcut(k: &KeyCombo) -> Option<Action> {
    let primary = if cfg!(target_os = "macos") { k.meta } else { k.ctrl };
    let key = k.key.as_str();
    let lower = if key.chars().count() == 1 { key.to_ascii_lowercase() } else { key.to_owned() };
    use Action::*;
    let action = match (primary, k.shift, k.alt, lower.as_str()) {
        (true, false, false, "t") => NewTab,
        (true, false, false, "w") | (true, false, false, "f4") => CloseTab,
        (true, true, false, "t") => ReopenClosedTab,
        (true, false, false, "l") | (true, false, false, "k") => FocusUrlbar,
        (false, false, true, "d") => FocusUrlbar,
        (false, false, false, "F6") => FocusUrlbar,
        (true, false, false, "r") | (false, false, false, "F5") => Reload,
        (true, true, false, "r") | (true, false, false, "F5") => ReloadBypassCache,
        (false, false, false, "Escape") => Stop,
        (true, false, false, "Tab") | (true, false, false, "PageDown") => NextTab,
        (true, true, false, "Tab") | (true, false, false, "PageUp") => PrevTab,
        (true, true, false, "b") => ToggleBookmarksBar,
        (true, false, false, "d") => BookmarkPage,
        (true, false, false, "h") => History,
        (true, false, false, "j") => Downloads,
        (true, true, false, "y") if !cfg!(target_os = "macos") => Downloads,
        (true, true, false, "o") => Bookmarks,
        (true, false, false, "n") => NewWindow,
        (true, true, false, "p") => PrivateWindow,
        (false, false, true, "ArrowLeft") => Back,
        (false, false, true, "ArrowRight") => Forward,
        (true, false, false, "[") if cfg!(target_os = "macos") => Back,
        (true, false, false, "]") if cfg!(target_os = "macos") => Forward,
        (false, false, true, "Home") => Home,
        (true, _, false, "+") | (true, _, false, "=") => ZoomIn,
        (true, false, false, "-") => ZoomOut,
        (true, false, false, "0") => ZoomReset,
        (true, false, false, ",") if cfg!(target_os = "macos") => Preferences,
        (true, true, false, "q") if !cfg!(target_os = "macos") => Quit,
        (true, false, false, "q") if cfg!(target_os = "macos") => Quit,
        (false, false, false, "F12") if cfg!(debug_assertions) => Devtools,
        (true, false, false, d) if d.len() == 1 => {
            let n = d.chars().next().and_then(|c| c.to_digit(10))?;
            if (1..=9).contains(&n) {
                SelectTab(usize::try_from(n).ok()?)
            } else {
                return None;
            }
        }
        (false, false, true, d) if d.len() == 1 && !cfg!(target_os = "macos") => {
            let n = d.chars().next().and_then(|c| c.to_digit(10))?;
            if (1..=9).contains(&n) {
                SelectTab(usize::try_from(n).ok()?)
            } else {
                return None;
            }
        }
        _ => return None,
    };
    Some(action)
}

/// The capture-phase listener injected into every content frame and the
/// chrome. It forwards only combinations that *could* be shortcuts, so
/// ordinary typing never crosses the IPC boundary.
pub const KEY_FORWARDER_JS: &str = r#"
(function () {
  if (window.__ferrumKeys) return;
  Object.defineProperty(window, '__ferrumKeys', { value: true });
  var post = window.ipc && window.ipc.postMessage ? window.ipc.postMessage.bind(window.ipc) : null;
  if (!post) return;
  var F = { F5: 1, F6: 1, F12: 1, Escape: 0 };
  window.addEventListener('keydown', function (e) {
    if (!e.isTrusted) return;
    var mod = e.ctrlKey || e.metaKey;
    var interesting = mod || (e.altKey && /^(ArrowLeft|ArrowRight|Home|d|[1-9])$/.test(e.key)) || F[e.key] === 1;
    if (!interesting) return;
    if (mod && !e.shiftKey && !e.altKey && /^[acvxzy]$/i.test(e.key)) return; // clipboard & undo stay with the page
    if (mod && /^(f|g|p|s|o|u|a|e|i)$/i.test(e.key) && !e.shiftKey) return;
    post(JSON.stringify({ cmd: 'key', key: String(e.key).slice(0, 32), ctrl: e.ctrlKey, shift: e.shiftKey, alt: e.altKey, meta: e.metaKey }));
    if (mod && /^(t|w|l|k|r|n|d|h|j|b|Tab|PageUp|PageDown|[0-9]|\+|=|-)$/i.test(e.key)) e.preventDefault();
    if (e.key === 'F5' || (e.altKey && /^(ArrowLeft|ArrowRight)$/.test(e.key))) e.preventDefault();
  }, true);
})();
"#;

#[cfg(test)]
mod tests {
    use super::*;

    fn k(key: &str, ctrl: bool, shift: bool, alt: bool) -> KeyCombo {
        let (ctrl, meta) = if cfg!(target_os = "macos") { (false, ctrl) } else { (ctrl, false) };
        KeyCombo { key: key.into(), ctrl, shift, alt, meta }
    }

    #[test]
    fn firefox_parity() {
        assert_eq!(match_shortcut(&k("t", true, false, false)), Some(Action::NewTab));
        assert_eq!(match_shortcut(&k("T", true, true, false)), Some(Action::ReopenClosedTab));
        assert_eq!(match_shortcut(&k("w", true, false, false)), Some(Action::CloseTab));
        assert_eq!(match_shortcut(&k("l", true, false, false)), Some(Action::FocusUrlbar));
        assert_eq!(match_shortcut(&k("r", true, false, false)), Some(Action::Reload));
        assert_eq!(match_shortcut(&k("F5", false, false, false)), Some(Action::Reload));
        assert_eq!(match_shortcut(&k("Tab", true, false, false)), Some(Action::NextTab));
        assert_eq!(match_shortcut(&k("Tab", true, true, false)), Some(Action::PrevTab));
        assert_eq!(match_shortcut(&k("B", true, true, false)), Some(Action::ToggleBookmarksBar));
        assert_eq!(match_shortcut(&k("d", true, false, false)), Some(Action::BookmarkPage));
        assert_eq!(match_shortcut(&k("h", true, false, false)), Some(Action::History));
        assert_eq!(match_shortcut(&k("j", true, false, false)), Some(Action::Downloads));
        assert_eq!(match_shortcut(&k("P", true, true, false)), Some(Action::PrivateWindow));
        assert_eq!(match_shortcut(&k("3", true, false, false)), Some(Action::SelectTab(3)));
        assert_eq!(match_shortcut(&k("x", false, false, false)), None);
        assert_eq!(match_shortcut(&k("c", true, false, false)), None);
    }
}
