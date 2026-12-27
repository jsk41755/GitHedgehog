use hedgehog_auth::AppBackendConfig;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

static PREFS_LOCK: Mutex<()> = Mutex::new(());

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

    /// Loads saved language preference, with `HEDGEHOG_LANG` override and OS locale fallback.
    pub fn load_or_detect() -> Self {
        if let Ok(env_lang) = std::env::var("HEDGEHOG_LANG") {
            let lower = env_lang.trim().to_ascii_lowercase();
            if lower.starts_with("en") {
                return Self::En;
            }
            if lower.starts_with("ko") {
                return Self::Ko;
            }
        }

        if let Some(saved) = load_prefs_from(&prefs_path()).language {
            return saved;
        }

        Self::detect_system()
    }

    pub fn save(self) {
        update_prefs_async(move |prefs| {
            prefs.language = Some(self);
        });
    }

    pub fn load_dark_mode() -> bool {
        let _guard = PREFS_LOCK.lock().ok();
        load_prefs_from(&prefs_path()).dark_mode.unwrap_or(false)
    }

    pub fn save_dark_mode(is_dark: bool) {
        update_prefs_async(move |prefs| {
            prefs.dark_mode = Some(is_dark);
        });
    }

    pub fn load_open_repos() -> (Option<Vec<PathBuf>>, usize) {
        let _guard = PREFS_LOCK.lock().ok();
        let prefs = load_prefs_from(&prefs_path());
        let paths = prefs
            .open_repo_paths
            .map(|list| list.into_iter().map(PathBuf::from).collect());
        let active_idx = prefs.active_repo_idx.unwrap_or(0);
        (paths, active_idx)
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
                    && let Some(first_lang) = String::from_utf8_lossy(&out.stdout)
                        .lines()
                        .map(|line| {
                            line.trim()
                                .trim_matches(|c| c == '"' || c == ',' || c == '(' || c == ')')
                        })
                        .find(|s| !s.is_empty())
                {
                    if first_lang.to_ascii_lowercase().starts_with("ko") {
                        return Self::Ko;
                    }
                    return Self::En;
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
    AppBackendConfig::data_dir().join("preferences.json")
}

/// Serializes read-modify-write preferences persistence off the UI thread so `sync_all()` never stalls rendering.
fn update_prefs_async(mutate: impl FnOnce(&mut UserPreferences) + Send + 'static) {
    let path = prefs_path();
    let _ = std::thread::Builder::new()
        .name("prefs-writer".into())
        .spawn(move || {
            let _guard = PREFS_LOCK.lock().ok();
            let mut prefs = load_prefs_from(&path);
            mutate(&mut prefs);
            save_prefs_to(&path, &prefs);
        });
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
        std::fs::rename(&tmp, path)?;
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
