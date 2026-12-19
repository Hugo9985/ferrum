//! Profile persistence (history, bookmarks, downloads) in SQLite.
//!
//! Every statement is a prepared, parameterised query — user data is never
//! interpolated into SQL text. Inputs are length-capped before storage.
//! Private windows never call the write paths for history or downloads.

use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow};
use rusqlite::{Connection, params};
#[cfg(test)]
use rusqlite::OptionalExtension;
use serde::Serialize;

use crate::security::{MAX_TITLE_LEN, MAX_URL_LEN, truncate};

pub struct Storage {
    conn: Mutex<Connection>,
}

#[derive(Debug, Clone, Serialize)]
pub struct HistoryEntry {
    pub id: i64,
    pub url: String,
    pub title: String,
    pub visits: i64,
    pub last_visit: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Bookmark {
    pub id: i64,
    pub url: String,
    pub title: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct TopSite {
    pub url: String,
    pub title: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Suggestion {
    pub url: String,
    pub title: String,
    pub bookmarked: bool,
}

pub fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

const SCHEMA: &str = "
PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;
PRAGMA foreign_keys = ON;
PRAGMA secure_delete = ON;
CREATE TABLE IF NOT EXISTS history (
    id         INTEGER PRIMARY KEY,
    url        TEXT NOT NULL UNIQUE,
    title      TEXT NOT NULL DEFAULT '',
    visits     INTEGER NOT NULL DEFAULT 1,
    last_visit INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS history_last_visit ON history(last_visit DESC);
CREATE TABLE IF NOT EXISTS bookmarks (
    id      INTEGER PRIMARY KEY,
    url     TEXT NOT NULL UNIQUE,
    title   TEXT NOT NULL DEFAULT '',
    created INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS hidden_top_sites (
    url TEXT PRIMARY KEY
);
CREATE TABLE IF NOT EXISTS shield_exceptions (
    site TEXT PRIMARY KEY
);
";

/// Default shortcuts for a fresh profile's Firefox Home grid.
const DEFAULT_TOP_SITES: &[(&str, &str)] = &[
    ("https://www.wikipedia.org/", "Wikipedia"),
    ("https://www.youtube.com/", "YouTube"),
    ("https://github.com/", "GitHub"),
    ("https://www.reddit.com/", "Reddit"),
    ("https://developer.mozilla.org/", "MDN Web Docs"),
    ("https://news.ycombinator.com/", "Hacker News"),
    ("https://duckduckgo.com/", "DuckDuckGo"),
    ("https://www.rust-lang.org/", "Rust"),
];

impl Storage {
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open(path).with_context(|| format!("open {}", path.display()))?;
        Self::init(conn)
    }

    #[cfg(test)]
    pub fn open_in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.execute_batch(SCHEMA).context("initialise schema")?;
        Ok(Self { conn: Mutex::new(conn) })
    }

    fn db(&self) -> Result<MutexGuard<'_, Connection>> {
        self.conn.lock().map_err(|_| anyhow!("database lock poisoned"))
    }

    // ----- history ---------------------------------------------------------

    pub fn record_visit(&self, url: &str, title: &str) -> Result<()> {
        if url.len() > MAX_URL_LEN {
            return Ok(());
        }
        let title = truncate(title, MAX_TITLE_LEN);
        self.db()?.execute(
            "INSERT INTO history (url, title, visits, last_visit) VALUES (?1, ?2, 1, ?3)
             ON CONFLICT(url) DO UPDATE SET visits = visits + 1, last_visit = excluded.last_visit,
                 title = CASE WHEN excluded.title = '' THEN title ELSE excluded.title END",
            params![url, title, now_secs()],
        )?;
        Ok(())
    }

    pub fn update_title(&self, url: &str, title: &str) -> Result<()> {
        let title = truncate(title, MAX_TITLE_LEN);
        self.db()?.execute(
            "UPDATE history SET title = ?2 WHERE url = ?1",
            params![url, title],
        )?;
        Ok(())
    }

    pub fn history(&self, limit: u32, search: Option<&str>) -> Result<Vec<HistoryEntry>> {
        let db = self.db()?;
        let mut stmt = db.prepare_cached(
            "SELECT id, url, title, visits, last_visit FROM history
             WHERE ?1 IS NULL OR url LIKE ?1 ESCAPE '\\' OR title LIKE ?1 ESCAPE '\\'
             ORDER BY last_visit DESC LIMIT ?2",
        )?;
        let pattern = search.map(like_pattern);
        let rows = stmt.query_map(params![pattern, limit], |r| {
            Ok(HistoryEntry {
                id: r.get(0)?,
                url: r.get(1)?,
                title: r.get(2)?,
                visits: r.get(3)?,
                last_visit: r.get(4)?,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(Into::into)
    }

    pub fn delete_history(&self, id: i64) -> Result<()> {
        self.db()?.execute("DELETE FROM history WHERE id = ?1", params![id])?;
        Ok(())
    }

    pub fn clear_history(&self) -> Result<()> {
        let db = self.db()?;
        db.execute("DELETE FROM history", [])?;
        db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); VACUUM;")?;
        Ok(())
    }

    /// Omnibox suggestions: bookmarks first, then frecent history.
    pub fn suggest(&self, query: &str, limit: u32) -> Result<Vec<Suggestion>> {
        let db = self.db()?;
        let pattern = like_pattern(query);
        let mut stmt = db.prepare_cached(
            "SELECT url, title, 1 AS bm, 1000000 AS score FROM bookmarks
               WHERE url LIKE ?1 ESCAPE '\\' OR title LIKE ?1 ESCAPE '\\'
             UNION ALL
             SELECT url, title, 0, visits * 10 + last_visit / 86400 FROM history
               WHERE (url LIKE ?1 ESCAPE '\\' OR title LIKE ?1 ESCAPE '\\')
                 AND url NOT IN (SELECT url FROM bookmarks)
             ORDER BY 4 DESC LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![pattern, limit], |r| {
            Ok(Suggestion {
                url: r.get(0)?,
                title: r.get(1)?,
                bookmarked: r.get::<_, i64>(2)? == 1,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(Into::into)
    }

    pub fn top_sites(&self, limit: u32) -> Result<Vec<TopSite>> {
        let db = self.db()?;
        let mut stmt = db.prepare_cached(
            "SELECT url, title FROM history
             WHERE url NOT IN (SELECT url FROM hidden_top_sites)
               AND (url LIKE 'https://%' OR url LIKE 'http://%')
             ORDER BY visits DESC, last_visit DESC LIMIT ?1",
        )?;
        let mut sites: Vec<TopSite> = stmt
            .query_map(params![limit], |r| Ok(TopSite { url: r.get(0)?, title: r.get(1)? }))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        // Collapse to one entry per host, then pad with defaults.
        let mut seen = std::collections::HashSet::new();
        sites.retain(|s| {
            url::Url::parse(&s.url)
                .ok()
                .and_then(|u| u.host_str().map(str::to_owned))
                .map(|h| seen.insert(h))
                .unwrap_or(false)
        });
        let mut hidden = db.prepare_cached("SELECT 1 FROM hidden_top_sites WHERE url = ?1")?;
        for (url, title) in DEFAULT_TOP_SITES {
            if sites.len() >= usize::try_from(limit).unwrap_or(usize::MAX) {
                break;
            }
            let host = url::Url::parse(url).ok().and_then(|u| u.host_str().map(str::to_owned));
            let is_hidden = hidden.exists(params![url])?;
            if !is_hidden && host.map(|h| seen.insert(h)).unwrap_or(false) {
                sites.push(TopSite { url: (*url).to_owned(), title: (*title).to_owned() });
            }
        }
        Ok(sites)
    }

    pub fn hide_top_site(&self, url: &str) -> Result<()> {
        self.db()?.execute(
            "INSERT OR IGNORE INTO hidden_top_sites (url) VALUES (?1)",
            params![truncate(url, MAX_URL_LEN)],
        )?;
        Ok(())
    }

    // ----- bookmarks -------------------------------------------------------

    pub fn is_bookmarked(&self, url: &str) -> Result<bool> {
        let db = self.db()?;
        let mut stmt = db.prepare_cached("SELECT 1 FROM bookmarks WHERE url = ?1")?;
        Ok(stmt.exists(params![url])?)
    }

    /// Toggle; returns `true` if the page is now bookmarked.
    pub fn toggle_bookmark(&self, url: &str, title: &str) -> Result<bool> {
        if url.len() > MAX_URL_LEN {
            return Ok(false);
        }
        let db = self.db()?;
        let removed = db.execute("DELETE FROM bookmarks WHERE url = ?1", params![url])?;
        if removed > 0 {
            return Ok(false);
        }
        db.execute(
            "INSERT INTO bookmarks (url, title, created) VALUES (?1, ?2, ?3)",
            params![url, truncate(title, MAX_TITLE_LEN), now_secs()],
        )?;
        Ok(true)
    }

    pub fn remove_bookmark(&self, id: i64) -> Result<()> {
        self.db()?.execute("DELETE FROM bookmarks WHERE id = ?1", params![id])?;
        Ok(())
    }

    pub fn bookmarks(&self, limit: u32) -> Result<Vec<Bookmark>> {
        let db = self.db()?;
        let mut stmt =
            db.prepare_cached("SELECT id, url, title FROM bookmarks ORDER BY created ASC LIMIT ?1")?;
        let rows = stmt.query_map(params![limit], |r| {
            Ok(Bookmark { id: r.get(0)?, url: r.get(1)?, title: r.get(2)? })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(Into::into)
    }

    // ----- tracking-protection exceptions ----------------------------------

    pub fn shield_exceptions(&self) -> Result<Vec<String>> {
        let db = self.db()?;
        let mut stmt = db.prepare_cached("SELECT site FROM shield_exceptions ORDER BY site")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(Into::into)
    }

    pub fn set_shield_exception(&self, site: &str, exception: bool) -> Result<()> {
        let db = self.db()?;
        if exception {
            db.execute(
                "INSERT OR IGNORE INTO shield_exceptions (site) VALUES (?1)",
                params![truncate(site, 253)],
            )?;
        } else {
            db.execute("DELETE FROM shield_exceptions WHERE site = ?1", params![site])?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub fn history_count(&self) -> Result<i64> {
        let db = self.db()?;
        Ok(db
            .query_row("SELECT COUNT(*) FROM history", [], |r| r.get(0))
            .optional()?
            .unwrap_or(0))
    }
}

/// Build a LIKE pattern with `%`, `_` and `\` escaped (used with ESCAPE '\').
fn like_pattern(q: &str) -> String {
    let q = truncate(q, 512);
    let mut p = String::with_capacity(q.len() + 2);
    p.push('%');
    for c in q.chars() {
        if matches!(c, '%' | '_' | '\\') {
            p.push('\\');
        }
        p.push(c);
    }
    p.push('%');
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_and_bookmarks_roundtrip() {
        let s = Storage::open_in_memory().unwrap();
        s.record_visit("https://a.example/", "A").unwrap();
        s.record_visit("https://a.example/", "").unwrap();
        s.record_visit("https://b.example/x", "B'); DROP TABLE history;--").unwrap();
        let h = s.history(10, None).unwrap();
        assert_eq!(h.len(), 2);
        assert!(h.iter().any(|e| e.url == "https://a.example/" && e.visits == 2 && e.title == "A"));
        assert_eq!(s.history(10, Some("DROP")).unwrap().len(), 1);
        assert_eq!(s.history(10, Some("%")).unwrap().len(), 0, "LIKE wildcards are escaped");

        assert!(s.toggle_bookmark("https://a.example/", "A").unwrap());
        assert!(s.is_bookmarked("https://a.example/").unwrap());
        let sug = s.suggest("a.ex", 5).unwrap();
        assert!(sug.first().map(|x| x.bookmarked).unwrap_or(false));
        assert!(!s.toggle_bookmark("https://a.example/", "A").unwrap());

        let top = s.top_sites(8).unwrap();
        assert_eq!(top.len(), 8);
        s.hide_top_site("https://a.example/").unwrap();
        assert!(!s.top_sites(8).unwrap().iter().any(|t| t.url == "https://a.example/"));

        s.clear_history().unwrap();
        assert_eq!(s.history_count().unwrap(), 0);
    }
}
