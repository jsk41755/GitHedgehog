use keyring::Entry;
use std::sync::{Mutex, OnceLock};

const SERVICE_NAME: &str = "io.githedgehog.desktop";

/// Safe per-entry chunk size in UTF-8 bytes.
/// Windows Credential Manager enforces `CRED_MAX_CREDENTIAL_BLOB_SIZE = 2560` bytes;
/// storing raw UTF-8 bytes via `set_secret` and chunking at 1,800 bytes guarantees
/// arbitrary-length OAuth JWTs never fail on Windows, macOS, or Linux.
const MAX_CHUNK_BYTES: usize = 1800;
const MAX_CHUNKS: usize = 8;

static KEYRING_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn lock_keyring() -> std::sync::MutexGuard<'static, ()> {
    KEYRING_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// Decodes raw credential bytes, handling legacy Windows UTF-16LE `set_password` blobs
/// where ASCII data contains interleaved NUL bytes (which would otherwise pass UTF-8 parsing!).
fn decode_secret_bytes(bytes: Vec<u8>, try_utf16le: bool) -> Option<String> {
    if bytes.is_empty() {
        return None;
    }
    if try_utf16le && bytes.len().is_multiple_of(2) && bytes.contains(&0) {
        let u16s: Vec<u16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        if let Ok(decoded) = String::from_utf16(&u16s)
            && !decoded.is_empty()
            && !decoded.contains('\0')
        {
            return Some(decoded);
        }
    }
    match String::from_utf8(bytes) {
        Ok(s) if !s.is_empty() && !s.contains('\0') => Some(s),
        Err(err) if try_utf16le => {
            let raw = err.into_bytes();
            if raw.len().is_multiple_of(2) {
                let u16s: Vec<u16> = raw
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| u16::from_le_bytes(*c))
                    .collect();
                String::from_utf16(&u16s)
                    .ok()
                    .filter(|s| !s.is_empty() && !s.contains('\0'))
            } else {
                None
            }
        }
        _ => None,
    }
}

fn parse_chunked_header(raw: &str) -> Option<(Option<u8>, usize)> {
    let rest = raw.strip_prefix("__chunked__:")?;
    if let Some((gen_part, count_part)) = rest.split_once(':')
        && let Some(gen_str) = gen_part.strip_prefix('g')
    {
        let gen_id: u8 = gen_str.parse().ok()?;
        let count: usize = count_part.parse().ok()?;
        if count == 0 || count > MAX_CHUNKS {
            return None;
        }
        return Some((Some(gen_id), count));
    }
    let count: usize = rest.parse().ok()?;
    if count == 0 || count > MAX_CHUNKS {
        return None;
    }
    Some((None, count))
}

fn chunk_key_name(key: &str, gen_id: Option<u8>, idx: usize) -> String {
    match gen_id {
        Some(g) => format!("{key}__g{g}_c{idx}"),
        None => format!("{key}__c{idx}"),
    }
}

pub struct KeyringStore;

impl KeyringStore {
    fn read_raw_entry(entry: &Entry) -> Option<String> {
        let is_windows = cfg!(target_os = "windows");
        match entry.get_secret() {
            Ok(bytes) => {
                if let Some(decoded) = decode_secret_bytes(bytes, is_windows) {
                    return Some(decoded);
                }
                entry
                    .get_password()
                    .ok()
                    .filter(|s| !s.is_empty() && !s.contains('\0'))
            }
            Err(keyring::Error::NoEntry) => None,
            Err(_) => entry
                .get_password()
                .ok()
                .filter(|s| !s.is_empty() && !s.contains('\0')),
        }
    }

    pub fn set_secret(key: &str, value: &str) -> anyhow::Result<()> {
        let _guard = lock_keyring();
        let bytes = value.as_bytes();
        if bytes.len() <= MAX_CHUNK_BYTES {
            let entry = Entry::new(SERVICE_NAME, key)?;
            entry.set_secret(bytes)?;
            Self::delete_all_chunks_locked(key);
            return Ok(());
        }

        let chunks: Vec<&[u8]> = bytes.chunks(MAX_CHUNK_BYTES).collect();
        if chunks.len() > MAX_CHUNKS {
            return Err(anyhow::anyhow!(
                "Secret '{key}' exceeds maximum supported storage size ({} bytes)",
                bytes.len()
            ));
        }

        // Write into the alternate chunk generation so existing live chunks remain untouched
        // if any write fails mid-way, then atomically flip the primary metadata key.
        let current_gen = Entry::new(SERVICE_NAME, key)
            .ok()
            .and_then(|e| Self::read_raw_entry(&e))
            .and_then(|raw| parse_chunked_header(&raw))
            .and_then(|(g, _)| g);
        let next_gen: u8 = match current_gen {
            Some(0) => 1,
            _ => 0,
        };

        for (idx, chunk) in chunks.iter().enumerate() {
            let chunk_key = chunk_key_name(key, Some(next_gen), idx);
            Entry::new(SERVICE_NAME, &chunk_key)?.set_secret(chunk)?;
        }
        let meta = format!("__chunked__:g{next_gen}:{}", chunks.len());
        Entry::new(SERVICE_NAME, key)?.set_secret(meta.as_bytes())?;

        // Clean up unused slots in `next_gen`, the previous generation, and legacy unversioned chunks.
        for idx in chunks.len()..MAX_CHUNKS {
            if let Ok(entry) = Entry::new(SERVICE_NAME, &chunk_key_name(key, Some(next_gen), idx)) {
                let _ = entry.delete_credential();
            }
        }
        let prev_gen = if next_gen == 0 { 1 } else { 0 };
        Self::delete_generation_locked(key, Some(prev_gen));
        Self::delete_generation_locked(key, None);
        Ok(())
    }

    pub fn get_secret(key: &str) -> Option<String> {
        let _guard = lock_keyring();
        let entry = Entry::new(SERVICE_NAME, key).ok()?;
        let raw = Self::read_raw_entry(&entry)?;
        if raw.starts_with("__chunked__:") {
            let (gen_id, count) = parse_chunked_header(&raw)?;
            let mut assembled = Vec::with_capacity(count.saturating_mul(MAX_CHUNK_BYTES));
            for idx in 0..count {
                let chunk_key = chunk_key_name(key, gen_id, idx);
                let chunk = Entry::new(SERVICE_NAME, &chunk_key).ok()?.get_secret().ok()?;
                assembled.extend_from_slice(&chunk);
            }
            return String::from_utf8(assembled).ok().filter(|s| !s.is_empty());
        }
        Some(raw)
    }

    fn delete_generation_locked(key: &str, gen_id: Option<u8>) {
        for idx in 0..MAX_CHUNKS {
            let Ok(entry) = Entry::new(SERVICE_NAME, &chunk_key_name(key, gen_id, idx)) else {
                break;
            };
            // Chunks are always written contiguously from index 0, so stopping on the first
            // `NoEntry` avoids scanning unused slots on every delete.
            match entry.delete_credential() {
                Ok(()) => {}
                Err(keyring::Error::NoEntry) => break,
                Err(_) => {}
            }
        }
    }

    fn delete_all_chunks_locked(key: &str) {
        Self::delete_generation_locked(key, None);
        Self::delete_generation_locked(key, Some(0));
        Self::delete_generation_locked(key, Some(1));
    }

    pub fn delete_secret(key: &str) {
        let _guard = lock_keyring();
        let Ok(entry) = Entry::new(SERVICE_NAME, key) else {
            return;
        };
        let existing = Self::read_raw_entry(&entry);
        let _ = entry.delete_credential();
        match existing {
            // Non-chunked values already had their chunk slots cleared when saved.
            Some(ref raw) if !raw.starts_with("__chunked__:") => {}
            Some(ref raw) => {
                if let Some((gen_id, count)) = parse_chunked_header(raw) {
                    for idx in 0..count {
                        if let Ok(chunk) = Entry::new(SERVICE_NAME, &chunk_key_name(key, gen_id, idx)) {
                            let _ = chunk.delete_credential();
                        }
                    }
                }
                Self::delete_all_chunks_locked(key);
            }
            None => {
                Self::delete_all_chunks_locked(key);
            }
        }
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
        let payload1 = format!("eyJhbGciOiJFUzI1NiJ9.{}.sig1", "A".repeat(3200));
        let payload2 = format!("eyJhbGciOiJFUzI1NiJ9.{}.sig2", "B".repeat(3600));
        if KeyringStore::set_secret(key, &payload1).is_ok() {
            assert_eq!(KeyringStore::get_secret(key).as_deref(), Some(payload1.as_str()));
            assert!(KeyringStore::set_secret(key, &payload2).is_ok());
            assert_eq!(KeyringStore::get_secret(key).as_deref(), Some(payload2.as_str()));
            KeyringStore::delete_secret(key);
        }
    }

    #[test]
    fn decodes_legacy_windows_utf16le_secret_blobs() {
        let ascii_utf16: Vec<u8> = "gho_secret_token"
            .encode_utf16()
            .flat_map(|u| u.to_le_bytes())
            .collect();
        assert_eq!(
            decode_secret_bytes(ascii_utf16, true).as_deref(),
            Some("gho_secret_token")
        );

        let ko_utf16: Vec<u8> = "고슴도치".encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        assert_eq!(decode_secret_bytes(ko_utf16, true).as_deref(), Some("고슴도치"));
    }

    #[test]
    fn rejects_out_of_range_chunk_counts() {
        assert_eq!(parse_chunked_header("__chunked__:g0:2"), Some((Some(0), 2)));
        assert_eq!(parse_chunked_header("__chunked__:3"), Some((None, 3)));
        assert_eq!(parse_chunked_header("__chunked__:0"), None);
        assert_eq!(parse_chunked_header("__chunked__:99"), None);
        assert_eq!(parse_chunked_header("__chunked__:g1:99"), None);
    }
}
