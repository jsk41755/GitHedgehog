use keyring::Entry;

const SERVICE_NAME: &str = "io.githedgehog.desktop";

pub struct KeyringStore;

impl KeyringStore {
    pub fn set_secret(key: &str, value: &str) -> anyhow::Result<()> {
        let entry = Entry::new(SERVICE_NAME, key)?;
        entry.set_password(value)?;
        Ok(())
    }

    pub fn get_secret(key: &str) -> Option<String> {
        Entry::new(SERVICE_NAME, key)
            .ok()
            .and_then(|e| e.get_password().ok())
            .filter(|s| !s.is_empty())
    }

    pub fn delete_secret(key: &str) {
        if let Ok(entry) = Entry::new(SERVICE_NAME, key) {
            let _ = entry.delete_credential();
        }
    }

    pub const KEY_AUTH_SESSION_JSON: &'static str = "github_auth_session";
    pub const KEY_AUTH_REFRESH: &'static str = "github_auth_refresh_token";
    pub const KEY_GITHUB_TOKEN: &'static str = "github_provider_token";
    pub const KEY_GITHUB_USER: &'static str = "github_username";
}
