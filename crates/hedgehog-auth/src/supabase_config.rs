use std::path::PathBuf;

/// ============================================================================
/// Optional Self-Hosted Sync Configuration (Disabled by Default)
/// ============================================================================
/// Official GitHedgehog builds ship with NO central backend configured and run
/// 100% locally on the user's device. Self-hosters may optionally configure
/// `SUPABASE_URL` and `SUPABASE_ANON_KEY` via build-time or runtime env vars.
pub const DEFAULT_SUPABASE_URL: &str = "";
pub const DEFAULT_SUPABASE_ANON_KEY: &str = "";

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
        // Only inspect a local `.env` in debug builds, without mutating process `environ`
        // (avoids multi-threaded `setenv` UB and untrusted-repo `.env` env-injection RCE).
        #[cfg(debug_assertions)]
        let debug_env = read_debug_dotenv_allowlist();
        #[cfg(not(debug_assertions))]
        let debug_env = std::collections::HashMap::<String, String>::new();

        let lookup =
            |key: &str| -> Option<String> { std::env::var(key).ok().or_else(|| debug_env.get(key).cloned()) };

        let supabase_url = option_env!("SUPABASE_URL")
            .map(str::to_string)
            .or_else(|| lookup("SUPABASE_URL"))
            .unwrap_or_else(|| DEFAULT_SUPABASE_URL.to_string())
            .trim()
            .trim_end_matches('/')
            .to_string();

        let supabase_anon_key = option_env!("SUPABASE_ANON_KEY")
            .map(str::to_string)
            .or_else(|| lookup("SUPABASE_ANON_KEY"))
            .unwrap_or_else(|| DEFAULT_SUPABASE_ANON_KEY.to_string())
            .trim()
            .to_string();

        let allow_offline_local = lookup("HEDGEHOG_ALLOW_OFFLINE")
            .map(|v| v.eq_ignore_ascii_case("true") || v == "1")
            .unwrap_or(true);

        Self {
            supabase_url,
            supabase_anon_key,
            allow_offline_local,
        }
    }

    pub fn is_backend_configured(&self) -> bool {
        if self.supabase_url.is_empty()
            || self.supabase_url.contains("your-project-ref")
            || self.supabase_anon_key.is_empty()
            || self.supabase_anon_key.contains("your-supabase")
        {
            return false;
        }
        let Ok(parsed) = url::Url::parse(&self.supabase_url) else {
            return false;
        };
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return false;
        }
        if parsed.scheme() == "https" && parsed.host_str().is_some() {
            return true;
        }
        #[cfg(any(debug_assertions, test))]
        if parsed.scheme() == "http" && matches!(parsed.host_str(), Some("127.0.0.1" | "localhost")) {
            return true;
        }
        false
    }

    pub fn data_dir() -> PathBuf {
        directories::ProjectDirs::from("io", "githedgehog", "GitHedgehog")
            .map(|d| d.data_local_dir().to_path_buf())
            .unwrap_or_else(|| PathBuf::from(".git-hedgehog"))
    }
}

#[cfg(debug_assertions)]
fn read_debug_dotenv_allowlist() -> std::collections::HashMap<String, String> {
    let mut map = std::collections::HashMap::new();
    let Ok(iter) = dotenvy::from_path_iter(".env") else {
        return map;
    };
    for item in iter.flatten() {
        if matches!(
            item.0.as_str(),
            "SUPABASE_URL" | "SUPABASE_ANON_KEY" | "HEDGEHOG_ALLOW_OFFLINE"
        ) {
            map.insert(item.0, item.1);
        }
    }
    map
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn official_defaults_have_no_hardcoded_central_backend() {
        assert!(DEFAULT_SUPABASE_URL.is_empty());
        assert!(DEFAULT_SUPABASE_ANON_KEY.is_empty());
        let cfg = AppBackendConfig {
            supabase_url: DEFAULT_SUPABASE_URL.into(),
            supabase_anon_key: DEFAULT_SUPABASE_ANON_KEY.into(),
            allow_offline_local: true,
        };
        assert!(!cfg.is_backend_configured());
    }
}
