//! Tab model: ordering, pinning, selection, lazy loading, suspension and the
//! undo-close stack. Pure data — web views are owned by the window, keyed by
//! [`TabId`], and may be absent (not yet loaded or suspended).

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde::Serialize;

const MAX_CLOSED: usize = 25;
pub const MAX_TABS: usize = 500;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(transparent)]
pub struct TabId(pub u64);

static NEXT_TAB: AtomicU64 = AtomicU64::new(1);

impl TabId {
    fn fresh() -> Self {
        TabId(NEXT_TAB.fetch_add(1, Ordering::Relaxed))
    }
}

#[derive(Debug, Clone)]
pub struct Tab {
    pub id: TabId,
    /// The URL the view shows (or will show once loaded).
    pub url: String,
    pub title: String,
    pub pinned: bool,
    pub loading: bool,
    pub can_back: bool,
    pub can_forward: bool,
    pub zoom: f64,
    pub last_active: Instant,
    /// Whether a web view currently exists for this tab.
    pub live: bool,
    /// Popup-blocker accounting: (window start, count).
    pub popups: (Instant, u32),
}

impl Tab {
    fn new(url: String, pinned: bool) -> Self {
        Self {
            id: TabId::fresh(),
            url,
            title: String::new(),
            pinned,
            loading: false,
            can_back: false,
            can_forward: false,
            zoom: 1.0,
            last_active: Instant::now(),
            live: false,
            popups: (Instant::now(), 0),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ClosedTab {
    pub url: String,
    pub title: String,
    pub pinned: bool,
    pub index: usize,
}

#[derive(Debug, Default)]
pub struct TabManager {
    tabs: Vec<Tab>,
    active: Option<TabId>,
    closed: Vec<ClosedTab>,
}

impl TabManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn tabs(&self) -> &[Tab] {
        &self.tabs
    }

    pub fn active_id(&self) -> Option<TabId> {
        self.active
    }

    pub fn active(&self) -> Option<&Tab> {
        self.active.and_then(|id| self.get(id))
    }

    pub fn get(&self, id: TabId) -> Option<&Tab> {
        self.tabs.iter().find(|t| t.id == id)
    }

    pub fn get_mut(&mut self, id: TabId) -> Option<&mut Tab> {
        self.tabs.iter_mut().find(|t| t.id == id)
    }

    pub fn index_of(&self, id: TabId) -> Option<usize> {
        self.tabs.iter().position(|t| t.id == id)
    }

    fn pinned_count(&self) -> usize {
        self.tabs.iter().take_while(|t| t.pinned).count()
    }

    /// Open a tab. New tabs go right after the active one (Firefox opens
    /// link tabs next to their opener) or at the end. Returns `None` when the
    /// tab limit is reached.
    pub fn open(&mut self, url: String, next_to_active: bool, activate: bool) -> Option<TabId> {
        if self.tabs.len() >= MAX_TABS {
            return None;
        }
        let tab = Tab::new(url, false);
        let id = tab.id;
        let pinned = self.pinned_count();
        let index = if next_to_active {
            self.active
                .and_then(|a| self.index_of(a))
                .map(|i| i + 1)
                .unwrap_or(self.tabs.len())
                .max(pinned)
        } else {
            self.tabs.len()
        };
        self.tabs.insert(index.min(self.tabs.len()), tab);
        if activate || self.active.is_none() {
            self.select(id);
        }
        Some(id)
    }

    pub fn select(&mut self, id: TabId) -> bool {
        let Some(tab) = self.get_mut(id) else {
            return false;
        };
        tab.last_active = Instant::now();
        if let Some(prev) = self.active.filter(|p| *p != id) {
            if let Some(p) = self.get_mut(prev) {
                p.last_active = Instant::now();
            }
        }
        self.active = Some(id);
        true
    }

    /// Close a tab, remembering it for Ctrl+Shift+T. Returns the closed tab;
    /// if it was active, a neighbour is selected (Firefox picks the tab to
    /// the right, else the left).
    pub fn close(&mut self, id: TabId) -> Option<Tab> {
        let index = self.index_of(id)?;
        let tab = self.tabs.remove(index);
        if !is_blank_page(&tab.url) {
            self.closed.push(ClosedTab {
                url: tab.url.clone(),
                title: tab.title.clone(),
                pinned: tab.pinned,
                index,
            });
            if self.closed.len() > MAX_CLOSED {
                self.closed.remove(0);
            }
        }
        if self.active == Some(id) {
            self.active = None;
            let next = self
                .tabs
                .get(index)
                .or_else(|| index.checked_sub(1).and_then(|i| self.tabs.get(i)))
                .map(|t| t.id);
            if let Some(n) = next {
                self.select(n);
            }
        }
        Some(tab)
    }

    pub fn reopen_closed(&mut self) -> Option<TabId> {
        let closed = self.closed.pop()?;
        if self.tabs.len() >= MAX_TABS {
            self.closed.push(closed);
            return None;
        }
        let mut tab = Tab::new(closed.url, closed.pinned);
        tab.title = closed.title;
        let id = tab.id;
        let pinned = self.pinned_count();
        let index = if closed.pinned {
            closed.index.min(pinned)
        } else {
            closed.index.clamp(pinned, self.tabs.len())
        };
        self.tabs.insert(index.min(self.tabs.len()), tab);
        self.select(id);
        Some(id)
    }

    pub fn has_closed(&self) -> bool {
        !self.closed.is_empty()
    }

    /// Pinned tabs always stay in a contiguous block at the start.
    pub fn set_pinned(&mut self, id: TabId, pinned: bool) {
        let Some(index) = self.index_of(id) else { return };
        let mut tab = self.tabs.remove(index);
        tab.pinned = pinned;
        let pinned_count = self.pinned_count();
        self.tabs.insert(pinned_count.min(self.tabs.len()), tab);
    }

    pub fn move_tab(&mut self, id: TabId, to: usize) {
        let Some(from) = self.index_of(id) else { return };
        let tab = self.tabs.remove(from);
        let pinned_count = self.pinned_count();
        let to = if tab.pinned {
            to.min(pinned_count)
        } else {
            to.clamp(pinned_count, self.tabs.len())
        };
        self.tabs.insert(to.min(self.tabs.len()), tab);
    }

    pub fn cycle(&mut self, forward: bool) -> Option<TabId> {
        let n = self.tabs.len();
        if n == 0 {
            return None;
        }
        let cur = self.active.and_then(|a| self.index_of(a)).unwrap_or(0);
        let next = if forward { (cur + 1) % n } else { (cur + n - 1) % n };
        let id = self.tabs.get(next)?.id;
        self.select(id);
        Some(id)
    }

    /// Ctrl+1..8 select by position, Ctrl+9 selects the last tab.
    pub fn select_index(&mut self, n: usize) -> Option<TabId> {
        let id = if n == 9 {
            self.tabs.last()?.id
        } else {
            self.tabs.get(n.checked_sub(1)?)?.id
        };
        self.select(id);
        Some(id)
    }

    /// Live background tabs idle for longer than `timeout` (pinned and
    /// loading tabs are kept).
    pub fn suspend_candidates(&self, now: Instant, timeout: Duration) -> Vec<TabId> {
        self.tabs
            .iter()
            .filter(|t| {
                Some(t.id) != self.active
                    && t.live
                    && !t.pinned
                    && !t.loading
                    && now.saturating_duration_since(t.last_active) >= timeout
            })
            .map(|t| t.id)
            .collect()
    }

    pub fn ids(&self) -> Vec<TabId> {
        self.tabs.iter().map(|t| t.id).collect()
    }
}

pub fn is_blank_page(url: &str) -> bool {
    url.is_empty()
        || url == "about:blank"
        || crate::security::internal_page_of(url) == Some(crate::security::PageName::Home)
        || crate::security::internal_page_of(url) == Some(crate::security::PageName::Privatebrowsing)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn urls(m: &TabManager) -> Vec<&str> {
        m.tabs().iter().map(|t| t.url.as_str()).collect()
    }

    #[test]
    fn open_close_reopen() {
        let mut m = TabManager::new();
        let a = m.open("https://a/".into(), false, true).unwrap();
        let b = m.open("https://b/".into(), false, true).unwrap();
        let c = m.open("https://c/".into(), false, false).unwrap();
        assert_eq!(m.active_id(), Some(b));
        m.close(b);
        assert_eq!(m.active_id(), Some(c), "right neighbour becomes active");
        m.close(c);
        assert_eq!(m.active_id(), Some(a));
        let r = m.reopen_closed().unwrap();
        assert_eq!(m.get(r).unwrap().url, "https://c/");
        let r2 = m.reopen_closed().unwrap();
        assert_eq!(m.get(r2).unwrap().url, "https://b/");
        assert_eq!(urls(&m), vec!["https://a/", "https://b/", "https://c/"]);
        assert!(m.reopen_closed().is_none());
    }

    #[test]
    fn pinning_and_moving() {
        let mut m = TabManager::new();
        let a = m.open("https://a/".into(), false, true).unwrap();
        let b = m.open("https://b/".into(), false, true).unwrap();
        let c = m.open("https://c/".into(), false, true).unwrap();
        m.set_pinned(c, true);
        assert_eq!(urls(&m), vec!["https://c/", "https://a/", "https://b/"]);
        m.move_tab(a, 0);
        assert_eq!(urls(&m), vec!["https://c/", "https://a/", "https://b/"], "unpinned cannot pass pinned");
        m.move_tab(b, 1);
        assert_eq!(urls(&m), vec!["https://c/", "https://b/", "https://a/"]);
        let d = m.open("https://d/".into(), true, true).unwrap();
        assert_eq!(m.index_of(d), Some(1), "opens next to the active tab, after pinned tabs");
    }

    #[test]
    fn cycling_and_index() {
        let mut m = TabManager::new();
        let a = m.open("1".into(), false, true).unwrap();
        let _b = m.open("2".into(), false, false).unwrap();
        let c = m.open("3".into(), false, false).unwrap();
        assert_eq!(m.cycle(false), Some(c));
        assert_eq!(m.cycle(true), Some(a));
        assert_eq!(m.select_index(9), Some(c));
        assert_eq!(m.select_index(1), Some(a));
        assert_eq!(m.select_index(7), None);
    }

    #[test]
    fn suspension_candidates() {
        let mut m = TabManager::new();
        let a = m.open("https://a/".into(), false, true).unwrap();
        let b = m.open("https://b/".into(), false, false).unwrap();
        for t in [a, b] {
            if let Some(t) = m.get_mut(t) {
                t.live = true;
            }
        }
        let later = Instant::now() + Duration::from_secs(3600);
        assert_eq!(m.suspend_candidates(later, Duration::from_secs(60)), vec![b]);
        m.set_pinned(b, true);
        assert!(m.suspend_candidates(later, Duration::from_secs(60)).is_empty());
    }
}
