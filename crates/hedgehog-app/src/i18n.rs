use hedgehog_auth::AppBackendConfig;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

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

        if let Some(saved) = Self::load_saved() {
            return saved;
        }

        Self::detect_system()
    }

    fn prefs_path() -> PathBuf {
        AppBackendConfig::data_dir().join("preferences.json")
    }

    fn load_saved() -> Option<Self> {
        let raw = std::fs::read_to_string(Self::prefs_path()).ok()?;
        let prefs: UserPreferences = serde_json::from_str(&raw).ok()?;
        prefs.language
    }

    pub fn save(self) {
        let dir = AppBackendConfig::data_dir();
        if std::fs::create_dir_all(&dir).is_ok() {
            let prefs = UserPreferences {
                language: Some(self),
            };
            if let Ok(json) = serde_json::to_string_pretty(&prefs) {
                let _ = std::fs::write(Self::prefs_path(), json);
            }
        }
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
            return Self::En;
        }

        #[cfg(not(target_os = "windows"))]
        {
            let loc = std::env::var("LC_ALL")
                .or_else(|_| std::env::var("LC_MESSAGES"))
                .or_else(|_| std::env::var("LANG"))
                .unwrap_or_default()
                .to_ascii_lowercase();
            if loc.starts_with("ko") {
                Self::Ko
            } else {
                Self::En
            }
        }
    }
}
