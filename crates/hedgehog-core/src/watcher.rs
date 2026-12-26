use notify::event::ModifyKind;
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Low-overhead filesystem watcher for automatic repository status/graph refresh.
/// - Uses a lock-free `AtomicBool` flag instead of an unbounded channel so large checkouts
///   never accumulate thousands of queued events.
/// - Ignores read/access/metadata events and noisy internal `.git/` / build artifact writes
///   so `git status` itself never triggers an infinite refresh feedback loop.
pub struct RepoWatcher {
    _watcher: RecommendedWatcher,
    dirty: Arc<AtomicBool>,
    last_fired: std::sync::Mutex<Instant>,
}

impl RepoWatcher {
    pub fn watch(repo_path: &Path) -> notify::Result<Self> {
        let dirty = Arc::new(AtomicBool::new(false));
        let dirty_cb = Arc::clone(&dirty);

        let mut watcher = notify::recommended_watcher(move |res: notify::Result<Event>| {
            let Ok(event) = res else {
                return;
            };
            // Ignore read/open/access and metadata-only events (such as `git status` stat checks)
            let is_content_change = matches!(
                event.kind,
                EventKind::Create(_)
                    | EventKind::Remove(_)
                    | EventKind::Modify(ModifyKind::Data(_) | ModifyKind::Name(_) | ModifyKind::Any)
            );
            if !is_content_change {
                return;
            }

            let is_noisy = event.paths.iter().all(|p| {
                let s = p.to_string_lossy();
                s.contains(".git/objects")
                    || s.contains(".git\\objects")
                    || s.contains(".git/logs")
                    || s.contains(".git\\logs")
                    || s.ends_with(".git/index")
                    || s.ends_with(".git\\index")
                    || s.ends_with(".git/FETCH_HEAD")
                    || s.ends_with(".git\\FETCH_HEAD")
                    || s.ends_with(".git/ORIG_HEAD")
                    || s.ends_with(".git\\ORIG_HEAD")
                    || s.ends_with(".lock")
                    || s.contains("/target/")
                    || s.contains("\\target\\")
                    || s.contains("/node_modules/")
                    || s.contains("\\node_modules\\")
            });
            if !is_noisy {
                dirty_cb.store(true, Ordering::Relaxed);
            }
        })?;

        watcher.watch(repo_path, RecursiveMode::Recursive)?;
        Ok(Self {
            _watcher: watcher,
            dirty,
            last_fired: std::sync::Mutex::new(Instant::now()),
        })
    }

    /// Returns `true` if at least one relevant FS mutation occurred and the cooldown elapsed.
    pub fn poll_changed(&self) -> bool {
        if !self.dirty.load(Ordering::Relaxed) {
            return false;
        }
        if let Ok(mut last) = self.last_fired.lock() {
            if last.elapsed() < Duration::from_millis(1200) {
                return false;
            }
            *last = Instant::now();
        }
        self.dirty.swap(false, Ordering::AcqRel)
    }

    /// Clears pending FS notifications triggered by our own internal Git commands/refreshes.
    pub fn clear(&self) {
        self.dirty.store(false, Ordering::Release);
        if let Ok(mut last) = self.last_fired.lock() {
            *last = Instant::now();
        }
    }
}
