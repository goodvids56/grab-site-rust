//! Control files in the crawl directory (DIR/ignores, DIR/delay, DIR/stop, ...),
//! which the user may edit while the crawl runs.
//!
//! They are checked on every URL, so stat results are cached for
//! [`CONTROL_FILE_CACHE`] to keep that cheap.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

pub const CONTROL_FILE_CACHE: Duration = Duration::from_millis(1500);

#[derive(Default)]
pub struct StatCache {
    exists: Mutex<HashMap<PathBuf, (Instant, bool)>>,
    mtimes: Mutex<HashMap<PathBuf, (Instant, Option<SystemTime>)>>,
}

impl StatCache {
    pub fn new() -> StatCache {
        StatCache::default()
    }

    fn cached<T: Copy>(
        map: &Mutex<HashMap<PathBuf, (Instant, T)>>,
        path: &Path,
        compute: impl FnOnce() -> T,
    ) -> T {
        let mut map = map.lock().unwrap();
        if let Some((at, value)) = map.get(path) {
            if at.elapsed() < CONTROL_FILE_CACHE {
                return *value;
            }
        }
        let value = compute();
        map.insert(path.to_path_buf(), (Instant::now(), value));
        value
    }

    /// Whether path exists, as of at most CONTROL_FILE_CACHE ago.
    pub fn exists(&self, path: &Path) -> bool {
        Self::cached(&self.exists, path, || path.exists())
    }

    /// The file's mtime, or None if it cannot be stat'ed (e.g. deleted).
    pub fn mtime(&self, path: &Path) -> Option<SystemTime> {
        Self::cached(&self.mtimes, path, || {
            std::fs::metadata(path).and_then(|m| m.modified()).ok()
        })
    }

    /// Forget every cached result.
    pub fn clear(&self) {
        self.exists.lock().unwrap().clear();
        self.mtimes.lock().unwrap().clear();
    }
}

/// Detects changes to a control file.
///
/// `has_changed()` only reports; the new mtime is recorded by `mark_seen()`,
/// which callers invoke after successfully parsing the file. A failed parse
/// (e.g. a half-written file) is therefore retried on the next poll.
pub struct FileChangedWatcher {
    pub path: PathBuf,
    last_mtime: Option<SystemTime>,
    pending_mtime: Option<SystemTime>,
    last_failure: Option<(Option<SystemTime>, String)>,
}

impl FileChangedWatcher {
    pub fn new(path: PathBuf) -> FileChangedWatcher {
        FileChangedWatcher {
            path,
            last_mtime: None,
            pending_mtime: None,
            last_failure: None,
        }
    }

    pub fn has_changed(&mut self, stats: &StatCache) -> bool {
        match stats.mtime(&self.path) {
            None => {
                // Missing or unreadable file: nothing to parse.
                self.pending_mtime = None;
                false
            }
            Some(now) => {
                self.pending_mtime = Some(now);
                self.last_mtime != Some(now)
            }
        }
    }

    pub fn mark_seen(&mut self) {
        if let Some(pending) = self.pending_mtime.take() {
            self.last_mtime = Some(pending);
            log::info!("Imported {}", self.path.display());
        }
    }

    /// Log a failed parse once per file state; the file is still retried on later polls.
    pub fn report_failure(&mut self, error: &str) {
        let key = (self.pending_mtime, error.to_string());
        if self.last_failure.as_ref() == Some(&key) {
            log::debug!("Still cannot read {}: {}", self.path.display(), error);
            return;
        }
        self.last_failure = Some(key);
        log::error!(
            "Could not read {}; keeping the previous value: {}",
            self.path.display(),
            error
        );
    }

    /// Run apply on the file's contents if it changed since it was last applied.
    /// Returns the applied value, if any.
    pub fn apply_if_changed<T>(
        &mut self,
        stats: &StatCache,
        apply: impl FnOnce(&str) -> Result<T, String>,
    ) -> Option<T> {
        if !self.has_changed(stats) {
            return None;
        }
        let result = std::fs::read_to_string(&self.path)
            .map_err(|e| e.to_string())
            .and_then(|text| apply(&text));
        match result {
            Ok(value) => {
                self.mark_seen();
                Some(value)
            }
            Err(e) => {
                self.report_failure(&e);
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caches_within_window_and_clear_refreshes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f");
        let stats = StatCache::new();
        assert!(!stats.exists(&path));
        std::fs::write(&path, "").unwrap();
        assert!(!stats.exists(&path), "cached value is reused");
        stats.clear();
        assert!(stats.exists(&path));
    }

    #[test]
    fn changed_until_marked_seen_and_retried_after_bad_parse() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("delay");
        std::fs::write(&path, "bad").unwrap();
        let stats = StatCache::new();
        let mut w = FileChangedWatcher::new(path.clone());
        let parse = |t: &str| crate::util::parse_delay(t);
        assert_eq!(w.apply_if_changed(&stats, parse), None);
        // Still changed: the bad parse was not marked seen.
        assert!(w.has_changed(&stats));
        std::fs::write(&path, "5-6").unwrap();
        stats.clear();
        // The rewrite may land in the same mtime tick; force a different one.
        let f = std::fs::File::options().write(true).open(&path).unwrap();
        f.set_modified(SystemTime::now() + Duration::from_secs(5))
            .unwrap();
        stats.clear();
        assert_eq!(w.apply_if_changed(&stats, parse), Some((5, 6)));
        assert_eq!(
            w.apply_if_changed(&stats, parse),
            None,
            "not re-applied after success"
        );
    }

    #[test]
    fn missing_file_is_unchanged_not_error() {
        let dir = tempfile::tempdir().unwrap();
        let stats = StatCache::new();
        let mut w = FileChangedWatcher::new(dir.path().join("missing"));
        assert!(!w.has_changed(&stats));
        assert_eq!(stats.mtime(&dir.path().join("missing")), None);
    }
}
