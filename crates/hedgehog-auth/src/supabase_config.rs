use std::path::PathBuf;

/// ============================================================================
/// In-Code Backend Configuration (GitHub OAuth2 PKCE + Cloud Sync)
/// ============================================================================
pub const DEFAULT_SUPABASE_URL: &str = "https://dvfdlxyocseaulcttani.supabase.co";
pub const DEFAULT_SUPABASE_ANON_KEY: &str = "sb_publishable_0QWVZIqvod5N3ie1ns43Xw_FQKD63xW";

/// Primary loopback port for GitHub OAuth2 PKCE redirect (`http://127.0.0.1:54329/callback`).
pub const OAUTH_LOOPBACK_PORT: u16 = 54329;

#[derive(Debug, Clone)]
pub struct AppBackendConfig {
    pub supabase_url: String,
    pub supabase_anon_key: String,
    pub allow_offline_local: bool,
}

impl AppBackendConfig {
    pub fn load_from_code() -> Self {
        let _ = dotenvy::dotenv();

        let supabase_url = option_env!("SUPABASE_URL")
            .map(str::to_string)
            .or_else(|| std::env::var("SUPABASE_URL").ok())
            .unwrap_or_else(|| DEFAULT_SUPABASE_URL.to_string())
            .trim()
            .trim_end_matches('/')
            .to_string();

        let supabase_anon_key = option_env!("SUPABASE_ANON_KEY")
            .map(str::to_string)
            .or_else(|| std::env::var("SUPABASE_ANON_KEY").ok())
            .unwrap_or_else(|| DEFAULT_SUPABASE_ANON_KEY.to_string())
            .trim()
            .to_string();

        let allow_offline_local = std::env::var("HEDGEHOG_ALLOW_OFFLINE")
            .map(|v| v.eq_ignore_ascii_case("true") || v == "1")
            .unwrap_or(true);

        Self {
            supabase_url,
            supabase_anon_key,
            allow_offline_local,
        }
    }

    pub fn is_backend_configured(&self) -> bool {
        !self.supabase_url.is_empty()
            && !self.supabase_url.contains("your-project-ref")
            && !self.supabase_anon_key.is_empty()
            && !self.supabase_anon_key.contains("your-supabase")
    }

    pub fn data_dir() -> PathBuf {
        directories::ProjectDirs::from("io", "githedgehog", "GitHedgehog")
            .map(|d| d.data_local_dir().to_path_buf())
            .unwrap_or_else(|| PathBuf::from(".git-hedgehog"))
    }
}
