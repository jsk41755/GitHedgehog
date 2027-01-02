use hedgehog_auth::LocalStore;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, mpsc};

static PREFS_LOCK: Mutex<()> = Mutex::new(());
type PrefsUpdateFn = Box<dyn FnOnce(&mut UserPreferences) + Send + 'static>;
enum PrefsMsg {
    Update(PrefsUpdateFn),
    Flush(mpsc::SyncSender<()>),
}
static PREFS_WRITER: OnceLock<mpsc::Sender<PrefsMsg>> = OnceLock::new();

/// Snapshot of user preferences loaded ONCE at startup to avoid repeated synchronous disk I/O.
#[derive(Debug, Clone)]
pub struct StartupPreferences {
    pub language: AppLanguage,
    pub dark_mode: bool,
    pub open_repo_paths: Option<Vec<PathBuf>>,
    pub active_repo_idx: usize,
}

impl StartupPreferences {
    pub fn load() -> Self {
        let _guard = PREFS_LOCK.lock().ok();
        let prefs = load_prefs_from(&prefs_path());
        let language = if let Ok(env_lang) = std::env::var("HEDGEHOG_LANG") {
            let lower = env_lang.trim().to_ascii_lowercase();
            if lower.starts_with("en") {
                AppLanguage::En
            } else if lower.starts_with("ko") {
                AppLanguage::Ko
            } else {
                prefs.language.unwrap_or_else(AppLanguage::detect_system)
            }
        } else {
            prefs.language.unwrap_or_else(AppLanguage::detect_system)
        };
        let dark_mode = prefs.dark_mode.unwrap_or(false);
        let open_repo_paths = prefs
            .open_repo_paths
            .map(|list| list.into_iter().map(PathBuf::from).collect());
        let active_repo_idx = prefs.active_repo_idx.unwrap_or(0);
        Self {
            language,
            dark_mode,
            open_repo_paths,
            active_repo_idx,
        }
    }
}

/// UI language supported by GitHedgehog (`English` and `한국어`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AppLanguage {
    #[default]
    En,
    Ko,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct UserPreferences {
    language: Option<AppLanguage>,
    #[serde(default)]
    dark_mode: Option<bool>,
    /// Persisted list of open repository roots from the previous session.
    /// `None` means no tab state has been saved yet; `Some([])` means all tabs were closed.
    #[serde(default)]
    open_repo_paths: Option<Vec<String>>,
    #[serde(default)]
    active_repo_idx: Option<usize>,
}

impl AppLanguage {
    /// Zero-allocation bilingual string helper.
    #[inline]
    pub const fn t(self, en: &'static str, ko: &'static str) -> &'static str {
        match self {
            Self::En => en,
            Self::Ko => ko,
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::En => "English",
            Self::Ko => "한국어",
        }
    }

    pub fn save(self) {
        update_prefs_async(move |prefs| {
            prefs.language = Some(self);
        });
    }

    pub fn save_dark_mode(is_dark: bool) {
        update_prefs_async(move |prefs| {
            prefs.dark_mode = Some(is_dark);
        });
    }

    pub fn save_open_repos(paths: &[PathBuf], active_idx: usize) {
        let owned: Vec<String> = paths.iter().map(|p| p.to_string_lossy().to_string()).collect();
        update_prefs_async(move |prefs| {
            prefs.open_repo_paths = Some(owned);
            prefs.active_repo_idx = Some(active_idx);
        });
    }

    fn detect_system() -> Self {
        #[cfg(target_os = "windows")]
        {
            #[link(name = "kernel32")]
            unsafe extern "system" {
                fn GetUserDefaultUILanguage() -> u16;
            }
            // PRIMARYLANGID(LANG_KOREAN) == 0x12
            let lang_id = unsafe { GetUserDefaultUILanguage() };
            if (lang_id & 0x03FF) == 0x12 {
                return Self::Ko;
            }
            Self::En
        }

        #[cfg(not(target_os = "windows"))]
        {
            // Check POSIX/Ubuntu Desktop `LANGUAGE` (colon-separated preference list) first,
            // then `LC_ALL`, `LC_MESSAGES`, `LANG`.
            if let Ok(languages) = std::env::var("LANGUAGE")
                && let Some(first) = languages.split(':').map(str::trim).find(|s| !s.is_empty())
                && first.to_ascii_lowercase().starts_with("ko")
            {
                return Self::Ko;
            }
            let env_loc = ["LC_ALL", "LC_MESSAGES", "LANG"]
                .iter()
                .filter_map(|k| std::env::var(k).ok())
                .find(|v| !v.trim().is_empty())
                .unwrap_or_default()
                .to_ascii_lowercase();
            if env_loc.starts_with("ko") {
                return Self::Ko;
            }
            #[cfg(target_os = "macos")]
            if env_loc.is_empty() || matches!(env_loc.as_str(), "c" | "posix" | "utf-8" | "c.utf-8") {
                // Prefer UI language (`AppleLanguages`) over region/format (`AppleLocale`).
                if let Ok(out) = std::process::Command::new("defaults")
                    .args(["read", "-g", "AppleLanguages"])
                    .output()
                {
                    let stdout = String::from_utf8_lossy(&out.stdout);
                    if let Some(first_lang) = stdout
                        .lines()
                        .map(|line| line.trim().trim_matches(['"', ',', '(', ')']))
                        .find(|s| !s.is_empty())
                    {
                        if first_lang.to_ascii_lowercase().starts_with("ko") {
                            return Self::Ko;
                        }
                        return Self::En;
                    }
                }
                if let Ok(out) = std::process::Command::new("defaults")
                    .args(["read", "-g", "AppleLocale"])
                    .output()
                {
                    let mac_loc = String::from_utf8_lossy(&out.stdout).trim().to_ascii_lowercase();
                    if mac_loc.starts_with("ko") {
                        return Self::Ko;
                    }
                }
            }
            Self::En
        }
    }
}

fn prefs_path() -> PathBuf {
    LocalStore::default_data_dir().join("preferences.json")
}

/// Serializes read-modify-write preferences persistence in strict FIFO order on a single
/// dedicated worker thread so rapid tab/theme updates can never clobber newer state out of order
/// and `sync_all()` never stalls rendering.
fn update_prefs_async(mutate: impl FnOnce(&mut UserPreferences) + Send + 'static) {
    let tx = PREFS_WRITER.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<PrefsMsg>();
        let _ = std::thread::Builder::new()
            .name("prefs-writer".into())
            .spawn(move || {
                let path = prefs_path();
                while let Ok(first) = rx.recv() {
                    let mut updates: Vec<PrefsUpdateFn> = Vec::new();
                    let mut flush_waiters: Vec<mpsc::SyncSender<()>> = Vec::new();
                    match first {
                        PrefsMsg::Update(f) => updates.push(f),
                        PrefsMsg::Flush(done) => flush_waiters.push(done),
                    }
                    // Coalesce queued updates and flush barriers in strict FIFO order.
                    while let Ok(next) = rx.try_recv() {
                        match next {
                            PrefsMsg::Update(f) => updates.push(f),
                            PrefsMsg::Flush(done) => flush_waiters.push(done),
                        }
                    }
                    // Only touch disk when real preference mutations exist; notify flush waiters
                    // STRICTLY AFTER `save_prefs_to` finishes syncing and renaming.
                    if !updates.is_empty() {
                        let _guard = PREFS_LOCK.lock().ok();
                        let mut prefs = load_prefs_from(&path);
                        for apply in updates {
                            apply(&mut prefs);
                        }
                        save_prefs_to(&path, &prefs);
                    }
                    for done in flush_waiters {
                        let _ = done.send(());
                    }
                }
            });
        tx
    });
    let _ = tx.send(PrefsMsg::Update(Box::new(mutate)));
}

/// Blocks briefly until all queued asynchronous preference writes have been synced to disk,
/// without writing to disk when no updates are pending.
pub fn flush_prefs() {
    let Some(tx) = PREFS_WRITER.get() else {
        return;
    };
    let (done_tx, done_rx) = mpsc::sync_channel::<()>(1);
    if tx.send(PrefsMsg::Flush(done_tx)).is_ok() {
        let _ = done_rx.recv_timeout(std::time::Duration::from_secs(2));
    }
}

fn load_prefs_from(path: &Path) -> UserPreferences {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return UserPreferences::default();
    };
    let clean = raw.trim_start_matches('\u{feff}').trim();
    serde_json::from_str(clean).unwrap_or_default()
}

fn save_prefs_to(path: &Path, prefs: &UserPreferences) {
    use std::io::Write as _;
    let Some(parent) = path.parent() else {
        return;
    };
    if let Err(e) = std::fs::create_dir_all(parent) {
        tracing::warn!("Failed to create preferences dir {}: {e}", parent.display());
        return;
    }
    let Ok(json) = serde_json::to_string_pretty(prefs) else {
        return;
    };
    let tmp = parent.join(format!(".preferences.tmp.{}", uuid::Uuid::new_v4()));
    let res = (|| -> std::io::Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        file.write_all(json.as_bytes())?;
        file.sync_all()?;
        drop(file);
        for attempt in 0..8 {
            match std::fs::rename(&tmp, path) {
                Ok(()) => return Ok(()),
                Err(e)
                    if cfg!(target_os = "windows")
                        && (e.kind() == std::io::ErrorKind::PermissionDenied
                            || matches!(e.raw_os_error(), Some(5) | Some(32) | Some(33)))
                        && attempt + 1 < 8 =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(15));
                }
                Err(e) => return Err(e),
            }
        }
        Ok(())
    })();
    if let Err(e) = res {
        let _ = std::fs::remove_file(&tmp);
        tracing::warn!("Failed to save preferences {}: {e}", path.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_language_and_theme_including_utf8_bom() {
        let dir = std::env::temp_dir().join(format!("hedgehog_prefs_test_{}", uuid::Uuid::new_v4()));
        let path = dir.join("preferences.json");

        let p1 = UserPreferences {
            language: Some(AppLanguage::En),
            dark_mode: Some(true),
            open_repo_paths: Some(vec!["/repos/alpha".into(), "/repos/beta".into()]),
            active_repo_idx: Some(1),
        };
        save_prefs_to(&path, &p1);
        let loaded = load_prefs_from(&path);
        assert_eq!(loaded.language, Some(AppLanguage::En));
        assert_eq!(loaded.dark_mode, Some(true));
        assert_eq!(
            loaded.open_repo_paths,
            Some(vec!["/repos/alpha".to_string(), "/repos/beta".to_string()])
        );
        assert_eq!(loaded.active_repo_idx, Some(1));

        // Explicitly closing all tabs persists `Some([])` distinct from `None`
        let p_empty = UserPreferences {
            language: Some(AppLanguage::Ko),
            dark_mode: Some(false),
            open_repo_paths: Some(Vec::new()),
            active_repo_idx: Some(0),
        };
        save_prefs_to(&path, &p_empty);
        let loaded_empty = load_prefs_from(&path);
        assert_eq!(loaded_empty.open_repo_paths, Some(Vec::new()));

        // Ensure legacy UTF-8 BOM files without open_repo_paths still deserialize cleanly
        std::fs::write(&path, "\u{feff}{\"language\":\"en\",\"dark_mode\":false}").unwrap();
        let loaded_bom = load_prefs_from(&path);
        assert_eq!(loaded_bom.language, Some(AppLanguage::En));
        assert_eq!(loaded_bom.dark_mode, Some(false));
        assert_eq!(loaded_bom.open_repo_paths, None);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
