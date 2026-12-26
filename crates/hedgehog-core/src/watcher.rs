use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};
use std::path::Path;
use std::sync::mpsc::{self, Receiver};

/// Low-overhead filesystem watcher for automatic repository status/graph refresh.
/// Ignores noisy `.git/objects` and `.git/logs` writes to conserve CPU and memory.
pub struct RepoWatcher {
    _watcher: RecommendedWatcher,
    rx: Receiver<()>,
}

impl RepoWatcher {
    pub fn watch(repo_path: &Path) -> notify::Result<Self> {
        let (tx, rx) = mpsc::channel();
        let mut watcher = notify::recommended_watcher(move |res: notify::Result<Event>| {
            if let Ok(event) = res {
                let is_noisy = event.paths.iter().all(|p| {
                    let s = p.to_string_lossy();
                    s.contains(".git/objects")
                        || s.contains(".git\\objects")
                        || s.contains(".git/logs")
                        || s.contains(".git\\logs")
                        || s.ends_with(".lock")
                });
                if !is_noisy {
                    let _ = tx.send(());
                }
            }
        })?;

        watcher.watch(repo_path, RecursiveMode::Recursive)?;
        Ok(Self {
            _watcher: watcher,
            rx,
        })
    }

    /// Drains any pending change notifications, returning true if at least one relevant FS change occurred.
    pub fn poll_changed(&self) -> bool {
        let mut changed = false;
        while self.rx.try_recv().is_ok() {
            changed = true;
        }
        changed
    }
}
