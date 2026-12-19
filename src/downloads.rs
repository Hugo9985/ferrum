//! Safe downloads.
//!
//! Nothing is ever written silently into the user's Downloads folder. The
//! engine saves into a private quarantine directory under a numeric name;
//! when the transfer completes the user must explicitly choose **Keep**
//! (with a prominent warning for executable or deceptive names) before the
//! file is moved, under its sanitised name, without overwriting anything.

use std::fs::{self, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::RwLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use anyhow::{Context, Result, anyhow, bail};
use serde::Serialize;

use crate::security::{SafeFilename, sanitize_filename};
use crate::storage::now_secs;

const MAX_ENTRIES: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DlState {
    InProgress,
    AwaitingApproval,
    Completed,
    Failed,
}

#[derive(Debug, Clone, Serialize)]
pub struct Download {
    pub id: u64,
    pub url: String,
    pub name: String,
    pub state: DlState,
    pub dangerous: bool,
    pub deceptive: bool,
    pub bytes: u64,
    pub started: i64,
    #[serde(skip)]
    pub private: bool,
    #[serde(skip)]
    pub quarantine: PathBuf,
    #[serde(skip)]
    pub final_path: Option<PathBuf>,
}

pub struct DownloadList {
    items: RwLock<Vec<Download>>,
    next: AtomicU64,
    unseen: AtomicUsize,
    quarantine_dir: PathBuf,
    downloads_dir: PathBuf,
}

impl DownloadList {
    pub fn new(quarantine_dir: &Path, downloads_dir: &Path) -> Self {
        // Anything left in quarantine from a previous run was never approved.
        if let Ok(entries) = fs::read_dir(quarantine_dir) {
            for e in entries.flatten() {
                let _ = fs::remove_file(e.path());
            }
        }
        Self {
            items: RwLock::new(Vec::new()),
            next: AtomicU64::new(1),
            unseen: AtomicUsize::new(0),
            quarantine_dir: quarantine_dir.to_path_buf(),
            downloads_dir: downloads_dir.to_path_buf(),
        }
    }

    pub fn downloads_dir(&self) -> &Path {
        &self.downloads_dir
    }

    /// Register a download the engine is starting; returns the quarantine
    /// path the engine must write to.
    pub fn start(&self, url: &str, suggested: &str, private: bool) -> Option<(u64, PathBuf)> {
        let SafeFilename { name, dangerous, deceptive } = sanitize_filename(suggested);
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let quarantine = self.quarantine_dir.join(format!("{id}.download"));
        let mut items = self.items.write().ok()?;
        if items.len() >= MAX_ENTRIES {
            let pos = items
                .iter()
                .position(|d| d.state != DlState::InProgress && d.state != DlState::AwaitingApproval)?;
            items.remove(pos);
        }
        items.insert(
            0,
            Download {
                id,
                url: crate::security::truncate(url, 2048).to_owned(),
                name,
                state: DlState::InProgress,
                dangerous,
                deceptive,
                bytes: 0,
                started: now_secs(),
                private,
                quarantine: quarantine.clone(),
                final_path: None,
            },
        );
        Some((id, quarantine))
    }

    /// The engine reports completion by path; match it to our record.
    pub fn finished(&self, path: Option<&Path>, success: bool) -> Option<u64> {
        let mut items = self.items.write().ok()?;
        let d = items.iter_mut().find(|d| {
            d.state == DlState::InProgress && path.map(|p| p == d.quarantine).unwrap_or(true)
        })?;
        d.bytes = fs::metadata(&d.quarantine).map(|m| m.len()).unwrap_or(d.bytes);
        d.state = if success { DlState::AwaitingApproval } else { DlState::Failed };
        if !success {
            let _ = fs::remove_file(&d.quarantine);
        }
        self.unseen.fetch_add(1, Ordering::Relaxed);
        Some(d.id)
    }

    /// Update byte counters of running transfers. Returns whether any are
    /// still running.
    pub fn refresh_progress(&self) -> bool {
        let Ok(mut items) = self.items.write() else { return false };
        let mut any = false;
        for d in items.iter_mut().filter(|d| d.state == DlState::InProgress) {
            any = true;
            if let Ok(m) = fs::metadata(&d.quarantine) {
                d.bytes = m.len();
            }
        }
        any
    }

    pub fn keep(&self, id: u64) -> Result<PathBuf> {
        let mut items = self.items.write().map_err(|_| anyhow!("download list lock poisoned"))?;
        let d = items.iter_mut().find(|d| d.id == id).context("unknown download")?;
        if d.state != DlState::AwaitingApproval {
            bail!("download is not awaiting approval");
        }
        fs::create_dir_all(&self.downloads_dir)?;
        let dest = move_unique(&d.quarantine, &self.downloads_dir, &d.name)?;
        d.state = DlState::Completed;
        d.final_path = Some(dest.clone());
        Ok(dest)
    }

    pub fn remove(&self, id: u64) {
        let Ok(mut items) = self.items.write() else { return };
        if let Some(pos) = items.iter().position(|d| d.id == id) {
            if let Some(d) = items.get(pos) {
                if matches!(d.state, DlState::AwaitingApproval | DlState::InProgress | DlState::Failed) {
                    let _ = fs::remove_file(&d.quarantine);
                }
            }
            items.remove(pos);
        }
    }

    pub fn clear_finished(&self) {
        if let Ok(mut items) = self.items.write() {
            items.retain(|d| matches!(d.state, DlState::InProgress | DlState::AwaitingApproval));
        }
    }

    /// Forget everything a private window downloaded (files that were kept
    /// stay where the user put them).
    pub fn purge_private(&self) {
        if let Ok(mut items) = self.items.write() {
            items.retain(|d| {
                if d.private && d.state != DlState::Completed {
                    let _ = fs::remove_file(&d.quarantine);
                }
                !d.private
            });
        }
    }

    pub fn mark_seen(&self) {
        self.unseen.store(0, Ordering::Relaxed);
    }

    pub fn unseen(&self) -> usize {
        self.unseen.load(Ordering::Relaxed)
    }

    pub fn snapshot(&self, include_private: bool) -> Vec<Download> {
        self.items
            .read()
            .map(|v| v.iter().filter(|d| include_private || !d.private).cloned().collect())
            .unwrap_or_default()
    }

    pub fn active_count(&self) -> usize {
        self.items
            .read()
            .map(|v| v.iter().filter(|d| d.state == DlState::InProgress).count())
            .unwrap_or(0)
    }

    pub fn awaiting_count(&self) -> usize {
        self.items
            .read()
            .map(|v| v.iter().filter(|d| d.state == DlState::AwaitingApproval).count())
            .unwrap_or(0)
    }
}

/// Move `src` into `dir` as `name`, or `name (n).ext` if taken. Never
/// overwrites: the destination is created with `create_new`.
fn move_unique(src: &Path, dir: &Path, name: &str) -> Result<PathBuf> {
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, Some(e)),
        _ => (name, None),
    };
    for n in 0u32..1000 {
        let candidate = match (n, ext) {
            (0, _) => name.to_owned(),
            (n, Some(e)) => format!("{stem} ({n}).{e}"),
            (n, None) => format!("{stem} ({n})"),
        };
        let dest = dir.join(&candidate);
        // Reserve the name atomically.
        match OpenOptions::new().write(true).create_new(true).open(&dest) {
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e).with_context(|| format!("create {}", dest.display())),
        }
        if fs::rename(src, &dest).is_err() {
            // Different filesystem: copy into the reserved file, then delete.
            if let Err(e) = fs::copy(src, &dest) {
                let _ = fs::remove_file(&dest);
                return Err(e).context("copy download");
            }
            let _ = fs::remove_file(src);
        }
        return Ok(dest);
    }
    bail!("could not find a free file name for {name}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quarantine_then_keep() {
        let base = std::env::temp_dir().join(format!("ferrum-dl-test-{}", std::process::id()));
        let q = base.join("q");
        let d = base.join("d");
        fs::create_dir_all(&q).unwrap();
        let list = DownloadList::new(&q, &d);
        let (id, path) = list.start("https://e.com/f", "../../evil.pdf.exe", false).unwrap();
        assert!(path.starts_with(&q));
        fs::write(&path, b"MZ").unwrap();
        assert!(list.keep(id).is_err(), "cannot keep before completion");
        assert_eq!(list.finished(Some(&path), true), Some(id));
        let snap = list.snapshot(false);
        let item = snap.first().unwrap();
        assert_eq!(item.name, "evil.pdf.exe");
        assert!(item.dangerous && item.deceptive);
        let dest = list.keep(id).unwrap();
        assert_eq!(dest, d.join("evil.pdf.exe"));
        // Second download with the same name never overwrites.
        let (id2, p2) = list.start("https://e.com/f", "evil.pdf.exe", false).unwrap();
        fs::write(&p2, b"MZ2").unwrap();
        list.finished(Some(&p2), true);
        assert_eq!(list.keep(id2).unwrap(), d.join("evil.pdf (1).exe"));
        let _ = fs::remove_dir_all(&base);
    }
}
