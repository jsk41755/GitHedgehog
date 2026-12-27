use notify::event::ModifyKind;
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
const MAX_LINUX_WATCHED_DIRS: usize = 4096;

/// Low-overhead filesystem watcher for automatic repository status/graph refresh.
/// - Uses a lock-free `AtomicBool` flag instead of an unbounded channel so large checkouts
///   never accumulate thousands of queued events.
/// - Ignores read/access/metadata events and noisy internal `.git/` / build artifact writes
///   so `git status` itself never triggers an infinite refresh feedback loop.
/// - On Linux (`inotify`), skips noisy build/dependency directories before registering watches
///   so large repositories never exhaust `fs.inotify.max_user_watches`.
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

        #[cfg(target_os = "linux")]
        {
            watch_linux_filtered(&mut watcher, repo_path)?;
        }
        #[cfg(not(target_os = "linux"))]
        {
            watcher.watch(repo_path, RecursiveMode::Recursive)?;
        }

        Ok(Self {
            _watcher: watcher,
            dirty,
            last_fired: std::sync::Mutex::new(Instant::now()),
        })
    }

    /// Clears pending dirty state and resets cooldown (call after manual refreshes so
    /// our own Git index/HEAD writes do not trigger a redundant second refresh).
    pub fn clear(&self) {
        self.dirty.store(false, Ordering::Release);
        if let Ok(mut last) = self.last_fired.lock() {
            *last = Instant::now();
        }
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
}

#[cfg(target_os = "linux")]
fn watch_linux_filtered(watcher: &mut RecommendedWatcher, root: &Path) -> notify::Result<()> {
    watcher.watch(root, RecursiveMode::NonRecursive)?;
    let mut stack = vec![root.to_path_buf()];
    let mut watched = 1usize;

    while let Some(dir) = stack.pop() {
        if watched >= MAX_LINUX_WATCHED_DIRS {
            break;
        }
        if dir != root && watcher.watch(&dir, RecursiveMode::NonRecursive).is_ok() {
            watched += 1;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if !ft.is_dir() || ft.is_symlink() {
                continue;
            }
            let name = entry.file_name();
            let name_s = name.to_string_lossy();
            if matches!(
                name_s.as_ref(),
                "target" | "node_modules" | "dist" | ".next" | ".venv" | "__pycache__"
            ) {
                continue;
            }
            let child = entry.path();
            if name_s == ".git" {
                // Only watch lightweight Git metadata folders, never `.git/objects` or `.git/logs`
                for sub in [
                    child.clone(),
                    child.join("refs"),
                    child.join("refs/heads"),
                    child.join("refs/remotes"),
                    child.join("refs/tags"),
                ] {
                    if sub.is_dir()
                        && watched < MAX_LINUX_WATCHED_DIRS
                        && watcher.watch(&sub, RecursiveMode::NonRecursive).is_ok()
                    {
                        watched += 1;
                    }
                }
                continue;
            }
            stack.push(child);
        }
    }
    Ok(())
}
