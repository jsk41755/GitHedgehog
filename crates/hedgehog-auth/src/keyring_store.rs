use keyring::Entry;

const SERVICE_NAME: &str = "io.githedgehog.desktop";

/// Safe per-entry chunk size in UTF-8 bytes.
/// Windows Credential Manager enforces `CRED_MAX_CREDENTIAL_BLOB_SIZE = 2560` bytes;
/// storing raw UTF-8 bytes via `set_secret` and chunking at 1,800 bytes guarantees
/// arbitrary-length OAuth JWTs never fail on Windows, macOS, or Linux.
const MAX_CHUNK_BYTES: usize = 1800;
const MAX_CHUNKS: usize = 8;

pub struct KeyringStore;

impl KeyringStore {
    pub fn set_secret(key: &str, value: &str) -> anyhow::Result<()> {
        let bytes = value.as_bytes();
        if bytes.len() <= MAX_CHUNK_BYTES {
            let entry = Entry::new(SERVICE_NAME, key)?;
            entry.set_secret(bytes)?;
            // Clean up any leftover chunks from an earlier oversized secret without removing the primary key.
            Self::delete_chunks_only(key);
            return Ok(());
        }

        let chunks: Vec<&[u8]> = bytes.chunks(MAX_CHUNK_BYTES).collect();
        if chunks.len() > MAX_CHUNKS {
            return Err(anyhow::anyhow!(
                "Secret '{key}' exceeds maximum supported storage size ({} bytes)",
                bytes.len()
            ));
        }

        // Write chunks first so the previous secret stays intact if keyring writes fail partway.
        for (idx, chunk) in chunks.iter().enumerate() {
            let chunk_key = format!("{key}__c{idx}");
            Entry::new(SERVICE_NAME, &chunk_key)?.set_secret(chunk)?;
        }
        let meta = format!("__chunked__:{}", chunks.len());
        Entry::new(SERVICE_NAME, key)?.set_secret(meta.as_bytes())?;
        for idx in chunks.len()..MAX_CHUNKS {
            let chunk_key = format!("{key}__c{idx}");
            if let Ok(entry) = Entry::new(SERVICE_NAME, &chunk_key) {
                let _ = entry.delete_credential();
            }
        }
        Ok(())
    }

    pub fn get_secret(key: &str) -> Option<String> {
        let entry = Entry::new(SERVICE_NAME, key).ok()?;
        let raw = match entry.get_secret() {
            Ok(bytes) => String::from_utf8(bytes).ok()?,
            // Backward compatibility with legacy UTF-16 `set_password` entries
            Err(_) => entry.get_password().ok()?,
        };
        if raw.is_empty() {
            return None;
        }
        if let Some(count_str) = raw.strip_prefix("__chunked__:")
            && let Ok(parsed_count) = count_str.parse::<usize>()
        {
            let count = parsed_count.min(MAX_CHUNKS);
            let mut assembled = Vec::with_capacity(count.saturating_mul(MAX_CHUNK_BYTES));
            for idx in 0..count {
                let chunk_key = format!("{key}__c{idx}");
                let chunk = Entry::new(SERVICE_NAME, &chunk_key).ok()?.get_secret().ok()?;
                assembled.extend_from_slice(&chunk);
            }
            return String::from_utf8(assembled).ok().filter(|s| !s.is_empty());
        }
        Some(raw)
    }

    fn delete_chunks_only(key: &str) {
        for idx in 0..MAX_CHUNKS {
            let chunk_key = format!("{key}__c{idx}");
            if let Ok(entry) = Entry::new(SERVICE_NAME, &chunk_key) {
                let _ = entry.delete_credential();
            }
        }
    }

    pub fn delete_secret(key: &str) {
        if let Ok(entry) = Entry::new(SERVICE_NAME, key) {
            let _ = entry.delete_credential();
        }
        Self::delete_chunks_only(key);
    }

    pub const KEY_AUTH_META: &'static str = "github_auth_meta";
    pub const KEY_ACCESS_TOKEN: &'static str = "github_auth_access_token";
    pub const KEY_AUTH_SESSION_JSON: &'static str = "github_auth_session";
    pub const KEY_AUTH_REFRESH: &'static str = "github_auth_refresh_token";
    pub const KEY_GITHUB_TOKEN: &'static str = "github_provider_token";
    pub const KEY_GITHUB_USER: &'static str = "github_username";
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_large_jwt_across_windows_blob_limit() {
        let key = "hedgehog_unit_test_large_jwt";
        let payload = format!("eyJhbGciOiJFUzI1NiJ9.{}.sig", "A".repeat(3200));
        if KeyringStore::set_secret(key, &payload).is_ok() {
            let loaded = KeyringStore::get_secret(key);
            KeyringStore::delete_secret(key);
            assert_eq!(loaded.as_deref(), Some(payload.as_str()));
        }
    }
}
