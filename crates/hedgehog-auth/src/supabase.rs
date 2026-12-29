use crate::keyring_store::KeyringStore;
use crate::supabase_config::{AppBackendConfig, OAUTH_LOOPBACK_PORT};
use anyhow::{Context, anyhow, ensure};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::net::SocketAddr;
use std::path::Path;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{Mutex as AsyncMutex, oneshot};
use url::Url;

struct ActiveOAuthServer {
    shutdown_tx: Option<oneshot::Sender<()>>,
    handle: tokio::task::JoinHandle<()>,
}

static ACTIVE_OAUTH_SERVER: OnceLock<AsyncMutex<Option<ActiveOAuthServer>>> = OnceLock::new();
static SESSION_REFRESH_LOCK: OnceLock<AsyncMutex<()>> = OnceLock::new();
static SESSION_PERSIST_LOCK: OnceLock<AsyncMutex<()>> = OnceLock::new();
static OAUTH_FLOW_GEN: AtomicU64 = AtomicU64::new(0);

fn active_oauth_slot() -> &'static AsyncMutex<Option<ActiveOAuthServer>> {
    ACTIVE_OAUTH_SERVER.get_or_init(|| AsyncMutex::new(None))
}

fn session_refresh_lock() -> &'static AsyncMutex<()> {
    SESSION_REFRESH_LOCK.get_or_init(|| AsyncMutex::new(()))
}

fn session_persist_lock() -> &'static AsyncMutex<()> {
    SESSION_PERSIST_LOCK.get_or_init(|| AsyncMutex::new(()))
}

async fn stop_active_oauth_server() {
    let prev = {
        let mut guard = active_oauth_slot().lock().await;
        guard.take()
    };
    if let Some(mut srv) = prev {
        if let Some(tx) = srv.shutdown_tx.take() {
            let _ = tx.send(());
        }
        let _ = tokio::time::timeout(std::time::Duration::from_millis(600), srv.handle).await;
    }
}

async fn bind_loopback_port(port: u16) -> anyhow::Result<TcpListener> {
    let primary = SocketAddr::from(([127, 0, 0, 1], port));
    let mut last_err = None;
    for attempt in 0..10 {
        match TcpListener::bind(primary).await {
            Ok(l) => return Ok(l),
            Err(e) => {
                last_err = Some(e);
                if attempt < 9 {
                    tokio::time::sleep(std::time::Duration::from_millis(60)).await;
                }
            }
        }
    }
    let fallback = SocketAddr::from(([127, 0, 0, 1], 0));
    TcpListener::bind(fallback).await.with_context(|| {
        format!(
            "Failed to start local OAuth callback listener (port {} error: {:?})",
            port, last_err
        )
    })
}

async fn bind_oauth_listener() -> anyhow::Result<TcpListener> {
    bind_loopback_port(OAUTH_LOOPBACK_PORT).await
}

/// Unified authenticated session powered solely by GitHub OAuth 2.0 (PKCE).
/// Grants both Cloud Sync (Workspaces / Cloud Patches) and GitHub Private Repo (`repo`) access in one sign-in.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthSession {
    pub user_id: String,
    pub github_username: String,
    pub email: String,
    pub display_name: String,
    pub avatar_url: Option<String>,
    pub access_token: String,
    pub refresh_token: String,
    /// GitHub OAuth access token returned by OAuth (`scopes=repo read:user user:email`) for Private Repos, PRs & Issues.
    pub github_provider_token: Option<String>,
    pub expires_at: i64,
    pub provider: String,
    pub is_offline_local: bool,
    /// Generation stamped when this session was authenticated/restored so late refreshes after sign-out are rejected.
    #[serde(skip)]
    pub session_gen: Option<u64>,
}

const OFFLINE_USER_ID: &str = "local-hedgehog-user";

impl AuthSession {
    pub fn offline_local() -> Self {
        Self {
            user_id: OFFLINE_USER_ID.into(),
            github_username: String::new(),
            email: "local@git-hedgehog.app".into(),
            display_name: "Local Mode".into(),
            avatar_url: None,
            access_token: String::new(),
            refresh_token: String::new(),
            github_provider_token: None,
            expires_at: i64::MAX,
            provider: "local".into(),
            is_offline_local: true,
            session_gen: None,
        }
    }

    pub fn is_expired(&self) -> bool {
        if self.is_offline_local {
            return false;
        }
        chrono::Utc::now().timestamp() >= self.expires_at.saturating_sub(60)
    }
}

/// Multi-repo Workspace synced to cloud DB (`public.workspaces`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceRecord {
    pub id: String,
    pub user_id: String,
    pub name: String,
    pub description: String,
    pub repo_paths: Vec<String>,
    pub updated_at: i64,
}

/// Cloud Patch synced to cloud DB (`public.cloud_patches`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloudPatchRecord {
    pub id: String,
    pub share_code: String,
    pub title: String,
    pub description: String,
    pub repo_name: String,
    pub base_branch: String,
    pub author_id: String,
    pub author_email: String,
    /// Omitted during list queries (fetched lazily on preview/apply to avoid bulk downloads at login).
    #[serde(default)]
    pub patch_content: String,
    pub created_at: i64,
}

/// Keyset cursor for Saved Patches pagination (`created_at DESC, id DESC`) so deletions in
/// another app instance never cause skipped or duplicated rows across pages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatchPageCursor {
    pub created_at: i64,
    pub id: String,
}

impl PatchPageCursor {
    pub fn from_record(record: &CloudPatchRecord) -> Self {
        Self {
            created_at: record.created_at,
            id: record.id.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedSessionMeta {
    user_id: String,
    github_username: String,
    email: String,
    display_name: String,
    avatar_url: Option<String>,
    expires_at: i64,
    provider: String,
    is_offline_local: bool,
    /// Normalized backend server URL that issued this session so switching self-hosted
    /// servers never reuses tokens belonging to an earlier server.
    #[serde(default)]
    backend_url: String,
}

fn normalized_backend_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    match Url::parse(trimmed) {
        Ok(mut parsed) => {
            // RFC 3986: scheme and host are case-insensitive (`Url::parse` lowercases them
            // and normalizes default ports), while the URL path is case-sensitive (`/TeamA` != `/teama`).
            let trimmed_path = parsed.path().trim_end_matches('/').to_string();
            parsed.set_path(&trimmed_path);
            parsed.set_fragment(None);
            parsed.as_str().trim_end_matches('/').to_string()
        }
        Err(_) => trimmed.trim_end_matches('/').to_string(),
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct OfflineDb {
    workspaces: Vec<WorkspaceRecord>,
    cloud_patches: Vec<CloudPatchRecord>,
}

/// UI & behavior options for the local OAuth callback web page so it matches
/// the desktop app's active theme, language, and mascot branding.
#[derive(Clone, Default)]
pub struct OAuthCallbackUiOptions {
    pub is_dark: bool,
    pub is_korean: bool,
    pub logo_png_bytes: Option<&'static [u8]>,
    pub on_focus: Option<std::sync::Arc<dyn Fn() + Send + Sync>>,
}

/// Cloud Auth & Sync Client (GitHub OAuth 2.0 PKCE Only).
pub struct CloudClient {
    config: AppBackendConfig,
    http: OnceLock<std::result::Result<reqwest::Client, String>>,
}

impl CloudClient {
    pub fn new(config: AppBackendConfig) -> Self {
        Self {
            config,
            http: OnceLock::new(),
        }
    }

    #[cfg(test)]
    fn with_http(config: AppBackendConfig, http: reqwest::Client) -> Self {
        let cell = OnceLock::new();
        let _ = cell.set(Ok(http));
        Self { config, http: cell }
    }

    fn http(&self) -> anyhow::Result<&reqwest::Client> {
        self.http
            .get_or_init(|| {
                reqwest::Client::builder()
                    .connect_timeout(std::time::Duration::from_secs(10))
                    .timeout(std::time::Duration::from_secs(30))
                    .build()
                    .map_err(|e| {
                        format!(
                            "Failed to initialize HTTPS client (ensure system CA certificates such as ca-certificates are installed): {e}"
                        )
                    })
            })
            .as_ref()
            .map_err(|e| anyhow!("{e}"))
    }

    pub fn config(&self) -> &AppBackendConfig {
        &self.config
    }

    fn meta_matches_backend(&self, meta: &PersistedSessionMeta) -> bool {
        if meta.is_offline_local {
            return true;
        }
        let expected = normalized_backend_url(&self.config.supabase_url);
        let stored = normalized_backend_url(&meta.backend_url);
        !expected.is_empty() && !stored.is_empty() && stored == expected
    }

    /// Restores a previously saved session from OS Keyring, refreshing expired cloud JWTs
    /// while preserving the stored GitHub `provider_token`. When no optional self-hosted
    /// backend is configured, automatically activates local offline mode without remote calls.
    pub async fn restore_session(&self) -> Option<AuthSession> {
        if !self.config.is_backend_configured() {
            return self.config.allow_offline_local.then(AuthSession::offline_local);
        }
        let flow_gen = OAUTH_FLOW_GEN.load(Ordering::Acquire);
        let Some(mut session) = self.load_persisted_session() else {
            // If an incompatible session from a different self-hosted server or legacy
            // unverified entry exists in Keyring, clear it so stale tokens are not retained.
            let has_stale_keyring_entry = KeyringStore::get_secret(KeyringStore::KEY_AUTH_META).is_some()
                || KeyringStore::get_secret(KeyringStore::KEY_AUTH_SESSION_JSON).is_some();
            if has_stale_keyring_entry {
                let _guard = session_persist_lock().lock().await;
                if OAUTH_FLOW_GEN.load(Ordering::Acquire) == flow_gen {
                    let cfg = self.config.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        if OAUTH_FLOW_GEN.load(Ordering::Acquire) == flow_gen {
                            CloudClient::new(cfg).clear_keyring_entries();
                        }
                    })
                    .await;
                }
            }
            return None;
        };
        if session.is_offline_local {
            return Some(session);
        }
        if session.provider != "github" {
            let _guard = session_persist_lock().lock().await;
            if OAUTH_FLOW_GEN.load(Ordering::Acquire) == flow_gen {
                let cfg = self.config.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    if OAUTH_FLOW_GEN.load(Ordering::Acquire) == flow_gen {
                        CloudClient::new(cfg).clear_keyring_entries();
                    }
                })
                .await;
            }
            return None;
        }
        // Preserve GitHub provider token from OS keyring
        let saved_gh_token = session
            .github_provider_token
            .clone()
            .or_else(|| KeyringStore::get_secret(KeyringStore::KEY_GITHUB_TOKEN));

        if session.access_token.is_empty() || session.is_expired() {
            if !session.refresh_token.is_empty()
                && let Ok(mut refreshed) = self.refresh_session(&session).await
            {
                if refreshed.github_provider_token.is_none() {
                    refreshed.github_provider_token = saved_gh_token;
                }
                refreshed.session_gen = Some(flow_gen);
                if !self
                    .persist_refreshed_session_if_current(&refreshed, flow_gen)
                    .await
                {
                    return None;
                }
                session = refreshed;
            } else {
                return None;
            }
        } else if session.github_provider_token.is_none() {
            session.github_provider_token = saved_gh_token;
        }
        if OAUTH_FLOW_GEN.load(Ordering::Acquire) != flow_gen {
            return None;
        }
        session.session_gen = Some(flow_gen);
        Some(session)
    }

    pub fn load_persisted_session(&self) -> Option<AuthSession> {
        if let Some(meta_raw) = KeyringStore::get_secret(KeyringStore::KEY_AUTH_META)
            && let Ok(meta) = serde_json::from_str::<PersistedSessionMeta>(&meta_raw)
        {
            if !self.meta_matches_backend(&meta) {
                return None;
            }
            return Some(AuthSession {
                user_id: meta.user_id,
                github_username: meta.github_username,
                email: meta.email,
                display_name: meta.display_name,
                avatar_url: meta.avatar_url,
                access_token: KeyringStore::get_secret(KeyringStore::KEY_ACCESS_TOKEN).unwrap_or_default(),
                refresh_token: KeyringStore::get_secret(KeyringStore::KEY_AUTH_REFRESH).unwrap_or_default(),
                github_provider_token: KeyringStore::get_secret(KeyringStore::KEY_GITHUB_TOKEN),
                expires_at: meta.expires_at,
                provider: meta.provider,
                is_offline_local: meta.is_offline_local,
                session_gen: None,
            });
        }
        // Fallback for legacy single-entry sessions: only allow local offline sessions
        // because legacy entries carry no `backend_url` binding to verify server identity.
        let raw = KeyringStore::get_secret(KeyringStore::KEY_AUTH_SESSION_JSON)?;
        let legacy: AuthSession = serde_json::from_str(&raw).ok()?;
        legacy.is_offline_local.then_some(legacy)
    }

    /// Signs in strictly via **GitHub OAuth 2.0 PKCE (S256)** with `repo read:user user:email` scopes.
    /// Returns both cloud session tokens and the GitHub `provider_token` for Private Repository access.
    pub async fn sign_in_github_only(&self) -> anyhow::Result<AuthSession> {
        self.sign_in_github_only_with_options(OAuthCallbackUiOptions::default())
            .await
    }

    /// Synchronously invalidates any in-flight OAuth sign-in flow and returns the new generation.
    /// Call on the UI thread immediately when cancelling sign-in, signing out, or switching modes.
    pub fn bump_oauth_generation() -> u64 {
        OAUTH_FLOW_GEN.fetch_add(1, Ordering::AcqRel) + 1
    }

    /// Cancels any active OAuth callback or post-login `/focus` loopback server so port 54329 is freed immediately.
    pub async fn cancel_active_oauth() {
        Self::bump_oauth_generation();
        stop_active_oauth_server().await;
    }

    /// Stops any active OAuth server and serializes Keyring cleanup/restoration under
    /// `SESSION_PERSIST_LOCK` on a blocking worker thread so the UI thread never stalls on OS Keyring I/O
    /// and a cancelled sign-in can never overwrite OS Keyring and survive restart.
    pub async fn cancel_oauth_and_sync_keyring(
        &self,
        expected_gen: u64,
        restore_session: Option<AuthSession>,
    ) {
        stop_active_oauth_server().await;
        let _guard = session_persist_lock().lock().await;
        if OAUTH_FLOW_GEN.load(Ordering::Acquire) != expected_gen {
            return;
        }
        let cfg = self.config.clone();
        let _ = tokio::task::spawn_blocking(move || {
            if OAUTH_FLOW_GEN.load(Ordering::Acquire) != expected_gen {
                return;
            }
            let client = CloudClient::new(cfg);
            match restore_session {
                Some(session) => {
                    let _ = client.persist_session(&session);
                }
                None => {
                    client.clear_keyring_entries();
                }
            }
        })
        .await;
    }

    /// Performs complete off-thread sign-out: stops active OAuth servers, reads any rotated
    /// access token from OS Keyring, clears local Keyring entries under `SESSION_PERSIST_LOCK`
    /// only if `expected_gen` is still current, and revokes the remote session (`scope=local`).
    pub async fn sign_out_and_revoke_for_gen(&self, expected_gen: u64, fallback_token: Option<String>) {
        stop_active_oauth_server().await;
        let token_to_revoke = {
            let _guard = session_persist_lock().lock().await;
            if OAUTH_FLOW_GEN.load(Ordering::Acquire) != expected_gen {
                fallback_token
            } else {
                let cfg = self.config.clone();
                tokio::task::spawn_blocking(move || {
                    if OAUTH_FLOW_GEN.load(Ordering::Acquire) != expected_gen {
                        return fallback_token;
                    }
                    let client = CloudClient::new(cfg);
                    let token = client
                        .load_persisted_session()
                        .filter(|s| !s.is_offline_local && !s.access_token.is_empty())
                        .map(|s| s.access_token)
                        .or(fallback_token);
                    client.clear_keyring_entries();
                    token
                })
                .await
                .unwrap_or(None)
            }
        };
        self.revoke_remote_session(token_to_revoke.as_deref()).await;
    }

    /// Signs in via GitHub OAuth 2.0 PKCE without persisting to OS Keyring yet.
    /// Call [`Self::commit_oauth_session_if_current`] once post-login initialization succeeds so
    /// cancelling during post-login sync never leaves a stale session in OS Keyring.
    pub async fn sign_in_github_only_checked(
        &self,
        ui: OAuthCallbackUiOptions,
    ) -> anyhow::Result<(AuthSession, u64)> {
        if !self.config.is_backend_configured() {
            return Err(anyhow!("Authentication service is not configured."));
        }
        let http = self.http()?.clone();

        let flow_gen = Self::bump_oauth_generation();
        // Release any previous OAuth callback or post-login `/focus` listener on port 54329 first.
        stop_active_oauth_server().await;

        let listener = bind_oauth_listener().await?;
        let port = listener.local_addr()?.port();
        let redirect_to = format!("http://127.0.0.1:{port}/callback");

        let (verifier, challenge) = generate_pkce();
        let focus_token = generate_random_token();

        // Provider hardcoded strictly to `github` with `repo` scope for Private Repos
        let mut auth_url = Url::parse(&format!("{}/auth/v1/authorize", self.config.supabase_url))?;
        auth_url
            .query_pairs_mut()
            .append_pair("provider", "github")
            .append_pair("scopes", "repo read:user user:email")
            .append_pair("redirect_to", &redirect_to)
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "s256");

        let (session_tx, session_rx) = oneshot::channel::<anyhow::Result<AuthSession>>();
        let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();
        let ui_task = ui.clone();
        let backend_url = self.config.supabase_url.clone();
        let backend_key = self.config.supabase_anon_key.clone();
        let focus_token_task = focus_token.clone();

        let handle = tokio::spawn(async move {
            let outcome = tokio::select! {
                _ = &mut shutdown_rx => {
                    let _ = session_tx.send(Err(anyhow!("GitHub sign-in cancelled")));
                    return;
                }
                res = tokio::time::timeout(
                    std::time::Duration::from_secs(180),
                    wait_for_oauth_callback_and_exchange(
                        listener,
                        &ui_task,
                        &http,
                        &backend_url,
                        &backend_key,
                        &verifier,
                        &focus_token_task,
                    ),
                ) => res,
            };

            match outcome {
                Ok(Ok((session, listener))) => {
                    let _ = session_tx.send(Ok(session));
                    // Keep `/focus` alive briefly for browser button clicks, but stop immediately on shutdown signal
                    if let Some(focus_cb) = ui_task.on_focus {
                        tokio::select! {
                            _ = &mut shutdown_rx => {}
                            _ = tokio::time::timeout(
                                std::time::Duration::from_secs(90),
                                serve_focus_requests(listener, focus_cb, focus_token_task),
                            ) => {}
                        }
                    }
                }
                Ok(Err(e)) => {
                    let _ = session_tx.send(Err(e));
                }
                Err(_) => {
                    let _ = session_tx.send(Err(anyhow!("GitHub sign-in timed out (3 minutes)")));
                }
            }
        });

        // Register server handle BEFORE opening the browser so cancellation immediately releases port 54329.
        {
            let mut guard = active_oauth_slot().lock().await;
            *guard = Some(ActiveOAuthServer {
                shutdown_tx: Some(shutdown_tx),
                handle,
            });
        }

        if let Err(err) = open::that(auth_url.as_str()).context("Failed to open browser for GitHub sign-in") {
            stop_active_oauth_server().await;
            return Err(err);
        }

        let mut session = session_rx
            .await
            .map_err(|_| anyhow!("GitHub sign-in cancelled"))??;

        if OAUTH_FLOW_GEN.load(Ordering::Acquire) != flow_gen {
            return Err(anyhow!("GitHub sign-in cancelled"));
        }
        session.session_gen = Some(flow_gen);

        Ok((session, flow_gen))
    }

    /// Atomically verifies `flow_gen` is still active under `SESSION_PERSIST_LOCK` before
    /// persisting `session` to OS Keyring and syncing the profile.
    pub async fn commit_oauth_session_if_current(
        &self,
        session: &AuthSession,
        flow_gen: u64,
    ) -> anyhow::Result<bool> {
        {
            let _guard = session_persist_lock().lock().await;
            if OAUTH_FLOW_GEN.load(Ordering::Acquire) != flow_gen {
                return Ok(false);
            }
            let cfg = self.config.clone();
            let session_clone = session.clone();
            let _ = tokio::task::spawn_blocking(move || {
                if OAUTH_FLOW_GEN.load(Ordering::Acquire) != flow_gen {
                    return;
                }
                if let Err(err) = CloudClient::new(cfg).persist_session(&session_clone) {
                    tracing::warn!("Failed to persist session to OS Keyring (continuing in memory): {err}");
                }
            })
            .await;
        }
        if OAUTH_FLOW_GEN.load(Ordering::Acquire) != flow_gen {
            return Ok(false);
        }
        if let Err(err) = self.upsert_profile(session).await {
            tracing::warn!("Failed to sync user profile: {err}");
        }
        Ok(OAUTH_FLOW_GEN.load(Ordering::Acquire) == flow_gen)
    }

    /// Signs in via GitHub OAuth 2.0 PKCE using callback page styling synced with the desktop app's
    /// active theme, language, and mascot icon, while keeping a short-lived `/focus` endpoint alive.
    pub async fn sign_in_github_only_with_options(
        &self,
        ui: OAuthCallbackUiOptions,
    ) -> anyhow::Result<AuthSession> {
        let (session, flow_gen) = self.sign_in_github_only_checked(ui).await?;
        if !self.commit_oauth_session_if_current(&session, flow_gen).await? {
            return Err(anyhow!("GitHub sign-in cancelled"));
        }
        Ok(session)
    }

    pub async fn refresh_session(&self, session: &AuthSession) -> anyhow::Result<AuthSession> {
        let token_url = format!(
            "{}/auth/v1/token?grant_type=refresh_token",
            self.config.supabase_url
        );
        let resp = self
            .http()?
            .post(&token_url)
            .header("apikey", &self.config.supabase_anon_key)
            .header("Content-Type", "application/json")
            .json(&json!({ "refresh_token": session.refresh_token }))
            .send()
            .await?;

        if !resp.status().is_success() {
            return Err(anyhow!("Session refresh failed: {}", resp.status()));
        }
        let refreshed = parse_auth_response(resp.json().await?)?;
        ensure!(
            refreshed.provider == "github",
            "Refreshed session provider mismatch (expected github, got '{}')",
            refreshed.provider
        );
        Ok(refreshed)
    }

    async fn persist_refreshed_session_if_current(&self, refreshed: &AuthSession, expected_gen: u64) -> bool {
        let _guard = session_persist_lock().lock().await;
        if OAUTH_FLOW_GEN.load(Ordering::Acquire) != expected_gen {
            return false;
        }
        let cfg = self.config.clone();
        let session_clone = refreshed.clone();
        tokio::task::spawn_blocking(move || {
            if OAUTH_FLOW_GEN.load(Ordering::Acquire) != expected_gen {
                return false;
            }
            let _ = CloudClient::new(cfg).persist_session(&session_clone);
            OAUTH_FLOW_GEN.load(Ordering::Acquire) == expected_gen
        })
        .await
        .unwrap_or(false)
    }

    pub fn persist_session(&self, session: &AuthSession) -> anyhow::Result<()> {
        // Write secret tokens BEFORE committing metadata so a partial failure never leaves
        // updated user metadata paired with an earlier account's tokens.
        if !session.access_token.is_empty() {
            KeyringStore::set_secret(KeyringStore::KEY_ACCESS_TOKEN, &session.access_token)?;
        } else {
            KeyringStore::delete_secret(KeyringStore::KEY_ACCESS_TOKEN);
        }
        if !session.refresh_token.is_empty() {
            KeyringStore::set_secret(KeyringStore::KEY_AUTH_REFRESH, &session.refresh_token)?;
        } else {
            KeyringStore::delete_secret(KeyringStore::KEY_AUTH_REFRESH);
        }
        if let Some(ref gh_tok) = session.github_provider_token
            && !gh_tok.is_empty()
        {
            KeyringStore::set_secret(KeyringStore::KEY_GITHUB_TOKEN, gh_tok)?;
        } else {
            KeyringStore::delete_secret(KeyringStore::KEY_GITHUB_TOKEN);
        }
        if !session.github_username.is_empty() {
            let _ = KeyringStore::set_secret(KeyringStore::KEY_GITHUB_USER, &session.github_username);
        } else {
            KeyringStore::delete_secret(KeyringStore::KEY_GITHUB_USER);
        }
        let meta = PersistedSessionMeta {
            user_id: session.user_id.clone(),
            github_username: session.github_username.clone(),
            email: session.email.clone(),
            display_name: session.display_name.clone(),
            avatar_url: session.avatar_url.clone(),
            expires_at: session.expires_at,
            provider: session.provider.clone(),
            is_offline_local: session.is_offline_local,
            backend_url: if session.is_offline_local {
                String::new()
            } else {
                normalized_backend_url(&self.config.supabase_url)
            },
        };
        let meta_raw = serde_json::to_string(&meta)?;
        KeyringStore::set_secret(KeyringStore::KEY_AUTH_META, &meta_raw)?;
        // Clean up legacy monolithic entry if present
        KeyringStore::delete_secret(KeyringStore::KEY_AUTH_SESSION_JSON);
        Ok(())
    }

    fn clear_keyring_entries(&self) {
        KeyringStore::delete_secret(KeyringStore::KEY_AUTH_META);
        KeyringStore::delete_secret(KeyringStore::KEY_ACCESS_TOKEN);
        KeyringStore::delete_secret(KeyringStore::KEY_AUTH_SESSION_JSON);
        KeyringStore::delete_secret(KeyringStore::KEY_AUTH_REFRESH);
        KeyringStore::delete_secret(KeyringStore::KEY_GITHUB_TOKEN);
        KeyringStore::delete_secret(KeyringStore::KEY_GITHUB_USER);
    }

    pub fn sign_out(&self) {
        Self::bump_oauth_generation();
        self.clear_keyring_entries();
    }

    /// Revokes ONLY the current device's remote session (`scope=local`) without touching
    /// local keyring state or any newly-started OAuth listener (call `sign_out()` synchronously first).
    pub async fn revoke_remote_session(&self, access_token: Option<&str>) {
        if let Some(tok) = access_token.filter(|t| !t.is_empty())
            && self.config.is_backend_configured()
            && let Ok(http) = self.http()
        {
            let url = format!("{}/auth/v1/logout?scope=local", self.config.supabase_url);
            let _ = http
                .post(&url)
                .header("apikey", &self.config.supabase_anon_key)
                .bearer_auth(tok)
                .send()
                .await;
        }
    }

    /// Best-effort local keyring cleanup followed by remote `scope=local` token revocation.
    pub async fn sign_out_with_revoke(&self, access_token: Option<&str>) {
        let flow_gen = Self::bump_oauth_generation();
        self.sign_out_and_revoke_for_gen(flow_gen, access_token.map(str::to_string))
            .await;
    }

    /// Ensures a valid, non-expired `AuthSession`, serializing refreshes across concurrent
    /// callers so GoTrue refresh-token reuse detection is never triggered and verifying
    /// `OAUTH_FLOW_GEN` so late refresh responses after sign-out are never re-persisted.
    pub async fn ensure_fresh_session(&self, session: &AuthSession) -> anyhow::Result<AuthSession> {
        if session.is_offline_local {
            return Ok(session.clone());
        }
        let flow_gen = session
            .session_gen
            .unwrap_or_else(|| OAUTH_FLOW_GEN.load(Ordering::Acquire));
        ensure!(
            OAUTH_FLOW_GEN.load(Ordering::Acquire) == flow_gen,
            "Session was signed out"
        );
        if !session.is_expired() && !session.access_token.is_empty() {
            return Ok(session.clone());
        }

        let _refresh_guard = session_refresh_lock().lock().await;
        ensure!(
            OAUTH_FLOW_GEN.load(Ordering::Acquire) == flow_gen,
            "Session was signed out"
        );
        // Re-check OS Keyring first: a sibling task or earlier request may have already rotated tokens.
        if let Some(mut persisted) = self.load_persisted_session()
            && !persisted.is_offline_local
            && persisted.user_id == session.user_id
            && persisted.provider == "github"
            && !persisted.is_expired()
            && !persisted.access_token.is_empty()
        {
            ensure!(
                OAUTH_FLOW_GEN.load(Ordering::Acquire) == flow_gen,
                "Session was signed out"
            );
            persisted.session_gen = Some(flow_gen);
            return Ok(persisted);
        }

        let source = self
            .load_persisted_session()
            .filter(|p| !p.is_offline_local && p.user_id == session.user_id && !p.refresh_token.is_empty())
            .unwrap_or_else(|| session.clone());
        ensure!(
            !source.refresh_token.is_empty(),
            "Session expired and cannot be refreshed. Please sign in with GitHub again."
        );
        let mut refreshed = self.refresh_session(&source).await?;
        if refreshed.github_provider_token.is_none() {
            refreshed.github_provider_token = source
                .github_provider_token
                .clone()
                .or_else(|| session.github_provider_token.clone());
        }
        refreshed.session_gen = Some(flow_gen);
        ensure!(
            self.persist_refreshed_session_if_current(&refreshed, flow_gen)
                .await,
            "Session was signed out during token refresh"
        );
        Ok(refreshed)
    }

    /// Resolves a fresh cloud access token, transparently refreshing expired JWTs (>1 hour).
    async fn resolve_access_token(&self, session: &AuthSession) -> anyhow::Result<String> {
        Ok(self.ensure_fresh_session(session).await?.access_token)
    }

    // --- Cloud Sync DB Operations ---

    pub async fn upsert_profile(&self, session: &AuthSession) -> anyhow::Result<()> {
        if session.is_offline_local || !self.config.is_backend_configured() {
            return Ok(());
        }
        let token = self.resolve_access_token(session).await?;
        let url = format!("{}/rest/v1/profiles", self.config.supabase_url);
        let resp = self
            .http()?
            .post(&url)
            .header("apikey", &self.config.supabase_anon_key)
            .bearer_auth(&token)
            .header("Prefer", "resolution=merge-duplicates")
            .json(&json!({
                "id": session.user_id,
                "github_username": session.github_username,
                "email": session.email,
                "display_name": session.display_name,
                "avatar_url": session.avatar_url,
                "auth_provider": "github",
                "last_login_at": chrono::Utc::now().timestamp()
            }))
            .send()
            .await?;
        ensure!(
            resp.status().is_success(),
            "Failed to sync profile ({})",
            resp.status()
        );
        Ok(())
    }

    // Never use a local cache in place of an authenticated cloud request.
    fn is_local(&self, session: &AuthSession) -> anyhow::Result<bool> {
        if session.is_offline_local {
            ensure!(session.user_id == OFFLINE_USER_ID, "Invalid offline account");
            return Ok(true);
        }
        ensure!(
            self.config.is_backend_configured(),
            "Cloud sync is not configured"
        );
        ensure!(
            session.provider == "github"
                && !session.user_id.is_empty()
                && session.user_id != OFFLINE_USER_ID
                && !session.access_token.is_empty(),
            "Missing GitHub cloud session"
        );
        Ok(false)
    }

    pub async fn list_workspaces(&self, session: &AuthSession) -> anyhow::Result<Vec<WorkspaceRecord>> {
        if self.is_local(session)? {
            let dir = AppBackendConfig::data_dir();
            return tokio::task::spawn_blocking(move || Ok(OfflineDb::load(&dir)?.workspaces))
                .await
                .map_err(|e| anyhow!("Offline workspace load failed: {e}"))?;
        }
        let token = self.resolve_access_token(session).await?;
        let mut url = Url::parse(&format!("{}/rest/v1/workspaces", self.config.supabase_url))?;
        url.query_pairs_mut()
            .append_pair("user_id", &format!("eq.{}", session.user_id))
            .append_pair("order", "updated_at.desc");
        let mut workspaces: Vec<WorkspaceRecord> = self
            .http()?
            .get(url)
            .header("apikey", &self.config.supabase_anon_key)
            .bearer_auth(&token)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        workspaces.retain(|ws| ws.user_id == session.user_id);
        Ok(workspaces)
    }

    pub async fn save_workspace(&self, session: &AuthSession, ws: &WorkspaceRecord) -> anyhow::Result<()> {
        ensure!(ws.user_id == session.user_id, "Workspace owner mismatch");
        if self.is_local(session)? {
            let dir = AppBackendConfig::data_dir();
            let ws_owned = ws.clone();
            return tokio::task::spawn_blocking(move || {
                OfflineDb::update(&dir, |db| {
                    db.workspaces.retain(|w| w.id != ws_owned.id);
                    db.workspaces.insert(0, ws_owned);
                })
            })
            .await
            .map_err(|e| anyhow!("Offline workspace save failed: {e}"))?;
        }
        let token = self.resolve_access_token(session).await?;
        let url = format!("{}/rest/v1/workspaces", self.config.supabase_url);
        let resp = self
            .http()?
            .post(&url)
            .header("apikey", &self.config.supabase_anon_key)
            .bearer_auth(&token)
            .header("Prefer", "resolution=merge-duplicates")
            .json(ws)
            .send()
            .await?;
        ensure!(
            resp.status().is_success(),
            "Failed to save workspace ({})",
            resp.status()
        );
        Ok(())
    }

    pub async fn delete_workspace(&self, session: &AuthSession, workspace_id: &str) -> anyhow::Result<()> {
        if self.is_local(session)? {
            let dir = AppBackendConfig::data_dir();
            let id = workspace_id.to_string();
            return tokio::task::spawn_blocking(move || {
                OfflineDb::update(&dir, |db| {
                    db.workspaces.retain(|w| w.id != id);
                })
            })
            .await
            .map_err(|e| anyhow!("Offline workspace delete failed: {e}"))?;
        }
        let token = self.resolve_access_token(session).await?;
        let mut url = Url::parse(&format!("{}/rest/v1/workspaces", self.config.supabase_url))?;
        url.query_pairs_mut()
            .append_pair("id", &format!("eq.{workspace_id}"))
            .append_pair("user_id", &format!("eq.{}", session.user_id));
        let resp = self
            .http()?
            .delete(url)
            .header("apikey", &self.config.supabase_anon_key)
            .bearer_auth(&token)
            .send()
            .await?;
        ensure!(
            resp.status().is_success(),
            "Failed to delete workspace ({})",
            resp.status()
        );
        Ok(())
    }

    fn load_offline_patches_after(
        dir: &Path,
        page_size: usize,
        cursor: Option<&PatchPageCursor>,
    ) -> anyhow::Result<(Vec<CloudPatchRecord>, bool)> {
        let mut all = OfflineDb::load(dir)?.cloud_patches;
        all.sort_by(|a, b| b.created_at.cmp(&a.created_at).then_with(|| b.id.cmp(&a.id)));
        let mut patches: Vec<CloudPatchRecord> = all
            .into_iter()
            .filter(|p| match cursor {
                None => true,
                Some(cur) => {
                    p.created_at < cur.created_at
                        || (p.created_at == cur.created_at && p.id.as_str() < cur.id.as_str())
                }
            })
            .take(page_size + 1)
            .collect();
        let has_more = patches.len() > page_size;
        if has_more {
            patches.truncate(page_size);
        }
        for p in &mut patches {
            p.patch_content.clear();
        }
        Ok((patches, has_more))
    }

    /// Lists a page of Saved Patches with metadata only using keyset cursor pagination
    /// (`created_at DESC, id DESC`) so deletions on another device never skip rows.
    /// Returns `(patches, has_more)` using a `limit + 1` probe.
    pub async fn list_cloud_patches_after(
        &self,
        session: &AuthSession,
        limit: usize,
        cursor: Option<&PatchPageCursor>,
    ) -> anyhow::Result<(Vec<CloudPatchRecord>, bool)> {
        let page_size = limit.clamp(1, 200);
        if self.is_local(session)? {
            let dir = AppBackendConfig::data_dir();
            let cursor_owned = cursor.cloned();
            return tokio::task::spawn_blocking(move || {
                Self::load_offline_patches_after(&dir, page_size, cursor_owned.as_ref())
            })
            .await
            .map_err(|e| anyhow!("Offline patches load failed: {e}"))?;
        }
        let token = self.resolve_access_token(session).await?;
        let mut url = Url::parse(&format!(
            "{}/rest/v1/private_cloud_patches",
            self.config.supabase_url
        ))?;
        let fetch_limit = page_size + 1;
        {
            let mut pairs = url.query_pairs_mut();
            pairs
                .append_pair(
                    "select",
                    "id,share_code,title,description,repo_name,base_branch,author_id,author_email,created_at",
                )
                .append_pair("author_id", &format!("eq.{}", session.user_id))
                .append_pair("order", "created_at.desc,id.desc")
                .append_pair("limit", &fetch_limit.to_string());
            if let Some(cur) = cursor {
                let escaped_id = cur.id.replace('\\', "\\\\").replace('"', "\\\"");
                pairs.append_pair(
                    "or",
                    &format!(
                        "(created_at.lt.{},and(created_at.eq.{},id.lt.\"{}\"))",
                        cur.created_at, cur.created_at, escaped_id
                    ),
                );
            }
        }
        let mut patches: Vec<CloudPatchRecord> = self
            .http()?
            .get(url)
            .header("apikey", &self.config.supabase_anon_key)
            .bearer_auth(&token)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let has_more = patches.len() > page_size;
        if has_more {
            patches.truncate(page_size);
        }
        patches.retain(|patch| patch.author_id == session.user_id);
        Ok((patches, has_more))
    }

    /// Lists up to 50 Saved Patches with metadata only (omitting `patch_content` so login never
    /// downloads tens or hundreds of megabytes of patch bodies eagerly).
    pub async fn list_cloud_patches(&self, session: &AuthSession) -> anyhow::Result<Vec<CloudPatchRecord>> {
        Ok(self.list_cloud_patches_after(session, 50, None).await?.0)
    }

    /// Lazily fetches the `patch_content` of a single Cloud Patch when previewed or applied.
    pub async fn get_cloud_patch_content(
        &self,
        session: &AuthSession,
        patch_id: &str,
    ) -> anyhow::Result<String> {
        if self.is_local(session)? {
            let dir = AppBackendConfig::data_dir();
            let id = patch_id.to_string();
            return tokio::task::spawn_blocking(move || OfflineDb::read_patch_body(&dir, &id))
                .await
                .map_err(|e| anyhow!("Offline patch fetch failed: {e}"))?;
        }
        #[derive(Deserialize)]
        struct PatchBodyRow {
            #[serde(default)]
            patch_content: String,
        }
        let token = self.resolve_access_token(session).await?;
        let mut url = Url::parse(&format!(
            "{}/rest/v1/private_cloud_patches",
            self.config.supabase_url
        ))?;
        url.query_pairs_mut()
            .append_pair("select", "patch_content")
            .append_pair("id", &format!("eq.{patch_id}"))
            .append_pair("author_id", &format!("eq.{}", session.user_id))
            .append_pair("limit", "1");
        let rows: Vec<PatchBodyRow> = self
            .http()?
            .get(url)
            .header("apikey", &self.config.supabase_anon_key)
            .bearer_auth(&token)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        rows.into_iter()
            .next()
            .map(|r| r.patch_content)
            .ok_or_else(|| anyhow!("Cloud patch not found"))
    }

    pub async fn create_cloud_patch(
        &self,
        session: &AuthSession,
        patch: &CloudPatchRecord,
    ) -> anyhow::Result<()> {
        ensure!(patch.author_id == session.user_id, "Patch owner mismatch");
        if self.is_local(session)? {
            let dir = AppBackendConfig::data_dir();
            let patch_owned = patch.clone();
            return tokio::task::spawn_blocking(move || OfflineDb::insert_patch(&dir, patch_owned))
                .await
                .map_err(|e| anyhow!("Offline patch save failed: {e}"))?;
        }
        let token = self.resolve_access_token(session).await?;
        let url = format!("{}/rest/v1/private_cloud_patches", self.config.supabase_url);
        let resp = self
            .http()?
            .post(&url)
            .header("apikey", &self.config.supabase_anon_key)
            .bearer_auth(&token)
            .header("Prefer", "return=minimal")
            .json(patch)
            .send()
            .await?;
        ensure!(
            resp.status().is_success(),
            "Failed to save private patch ({})",
            resp.status()
        );
        Ok(())
    }

    pub async fn delete_cloud_patch(&self, session: &AuthSession, patch_id: &str) -> anyhow::Result<()> {
        if self.is_local(session)? {
            let dir = AppBackendConfig::data_dir();
            let id = patch_id.to_string();
            return tokio::task::spawn_blocking(move || OfflineDb::delete_patch(&dir, &id))
                .await
                .map_err(|e| anyhow!("Offline patch delete failed: {e}"))?;
        }
        let token = self.resolve_access_token(session).await?;
        let mut url = Url::parse(&format!(
            "{}/rest/v1/private_cloud_patches",
            self.config.supabase_url
        ))?;
        url.query_pairs_mut()
            .append_pair("id", &format!("eq.{patch_id}"))
            .append_pair("author_id", &format!("eq.{}", session.user_id));
        let resp = self
            .http()?
            .delete(url)
            .header("apikey", &self.config.supabase_anon_key)
            .bearer_auth(&token)
            .send()
            .await?;
        ensure!(
            resp.status().is_success(),
            "Failed to delete private patch ({})",
            resp.status()
        );
        Ok(())
    }
}

fn generate_pkce() -> (String, String) {
    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    let verifier = URL_SAFE_NO_PAD.encode(bytes);
    let digest = Sha256::digest(verifier.as_bytes());
    let challenge = URL_SAFE_NO_PAD.encode(digest);
    (verifier, challenge)
}

fn generate_random_token() -> String {
    let mut bytes = [0u8; 24];
    rand::rng().fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

async fn read_http_head(socket: &mut tokio::net::TcpStream) -> Option<String> {
    let mut buf = Vec::with_capacity(2048);
    let mut chunk = [0u8; 2048];
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    while buf.len() < 16_384 {
        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
        if rem.is_zero() {
            break;
        }
        match tokio::time::timeout(rem, socket.read(&mut chunk)).await {
            Ok(Ok(0)) => break,
            Ok(Ok(n)) => {
                buf.extend_from_slice(&chunk[..n]);
                if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            _ => break,
        }
    }
    if buf.is_empty() {
        None
    } else {
        Some(String::from_utf8_lossy(&buf).into_owned())
    }
}

async fn write_html_response(socket: &mut tokio::net::TcpStream, status: &str, html: &str) {
    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        html.len(),
        html
    );
    let _ = socket.write_all(resp.as_bytes()).await;
    let _ = socket.flush().await;
}

/// Waits for the GitHub OAuth loopback callback and completes the PKCE token exchange
/// BEFORE sending the browser confirmation page so "GitHub Connected" only displays
/// once the desktop session is actually authenticated and ready.
async fn wait_for_oauth_callback_and_exchange(
    listener: TcpListener,
    ui: &OAuthCallbackUiOptions,
    http: &reqwest::Client,
    backend_url: &str,
    backend_key: &str,
    verifier: &str,
    focus_token: &str,
) -> anyhow::Result<(AuthSession, TcpListener)> {
    loop {
        let (mut socket, _) = listener.accept().await?;
        let Some(req) = read_http_head(&mut socket).await else {
            continue;
        };
        let first_line = req.lines().next().unwrap_or("");
        let mut req_parts = first_line.split_whitespace();
        let method = req_parts.next().unwrap_or("");
        let path = req_parts.next().unwrap_or("/");

        if method != "GET" {
            let _ = socket
                .write_all(
                    b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await;
            continue;
        }

        if path != "/callback" && !path.starts_with("/callback?") {
            let _ = socket
                .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await;
            continue;
        }

        let Ok(parsed) = Url::parse(&format!("http://127.0.0.1{path}")) else {
            let _ = socket
                .write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await;
            continue;
        };
        let mut code: Option<String> = None;
        let mut error_description: Option<String> = None;
        let mut error_code: Option<String> = None;

        for (k, v) in parsed.query_pairs() {
            match k.as_ref() {
                "code" => code = Some(v.into_owned()),
                "error_description" => error_description = Some(v.into_owned()),
                "error" => error_code = Some(v.into_owned()),
                _ => {}
            }
        }

        if let Some(err) = error_description.or(error_code) {
            let html = render_callback_html(ui, Some(&err), None);
            write_html_response(&mut socket, "200 OK", &html).await;
            return Err(anyhow!("GitHub sign-in error: {err}"));
        }

        let Some(auth_code) = code.filter(|c| !c.trim().is_empty()) else {
            // Ignore stray empty `/callback` probes so a local browser pre-fetch cannot DoS an active login.
            let _ = socket
                .write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await;
            continue;
        };

        // Perform PKCE token exchange before replying to browser so UI & browser stay synchronized.
        let token_url = format!("{backend_url}/auth/v1/token?grant_type=pkce");
        let exchange = http
            .post(&token_url)
            .header("apikey", backend_key)
            .header("Content-Type", "application/json")
            .json(&json!({
                "auth_code": auth_code,
                "code_verifier": verifier,
            }))
            .send()
            .await;

        let resp = match exchange {
            Ok(r) => r,
            Err(e) => {
                let msg = format!("Failed contacting authentication server: {e}");
                let html = render_callback_html(ui, Some(&msg), None);
                write_html_response(&mut socket, "502 Bad Gateway", &html).await;
                return Err(anyhow!(msg));
            }
        };

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            let msg = format!("GitHub sign-in failed ({status}): {body}");
            let html = render_callback_html(ui, Some(&msg), None);
            write_html_response(&mut socket, "401 Unauthorized", &html).await;
            return Err(anyhow!(msg));
        }

        let parsed_session = resp
            .json::<Value>()
            .await
            .map_err(anyhow::Error::from)
            .and_then(parse_auth_response);

        let session = match parsed_session {
            Ok(s) if s.provider == "github" => s,
            Ok(s) => {
                let msg = format!(
                    "Only GitHub OAuth sign-in is permitted (detected: {}).",
                    if s.provider.is_empty() {
                        "unknown"
                    } else {
                        &s.provider
                    }
                );
                let html = render_callback_html(ui, Some(&msg), None);
                write_html_response(&mut socket, "403 Forbidden", &html).await;
                return Err(anyhow!(msg));
            }
            Err(e) => {
                let msg = format!("Authentication response error: {e}");
                let html = render_callback_html(ui, Some(&msg), None);
                write_html_response(&mut socket, "500 Internal Server Error", &html).await;
                return Err(e);
            }
        };

        let html = render_callback_html(ui, None, Some(focus_token));
        write_html_response(&mut socket, "200 OK", &html).await;

        return Ok((session, listener));
    }
}

fn render_callback_html(
    ui: &OAuthCallbackUiOptions,
    error: Option<&str>,
    focus_token: Option<&str>,
) -> String {
    let logo_data_uri = ui.logo_png_bytes.map(|bytes| {
        format!(
            "data:image/png;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(bytes)
        )
    });

    // Exact GitHedgehog desktop palette tokens (Crisp Light / Midnight Dark)
    let (
        bg_page,
        bg_bar,
        bg_card,
        bg_sec,
        bg_sec_hover,
        border,
        text_pri,
        text_sec,
        text_mut,
        accent,
        accent_hover,
        card_shadow,
    ) = if ui.is_dark {
        (
            "#0F1724",
            "#131E30",
            "#152033",
            "#1B2940",
            "#233450",
            "#263854",
            "#F1F5F9",
            "#CBD5E1",
            "#8296B3",
            "#3B82F6",
            "#2563EB",
            "0 18px 42px rgba(0, 0, 0, 0.42)",
        )
    } else {
        (
            "#F6F8FC",
            "#FFFFFF",
            "#FFFFFF",
            "#F1F5FA",
            "#E6ECF5",
            "#DCE3EE",
            "#13223D",
            "#3B4D6B",
            "#64748B",
            "#1D6FE8",
            "#165CC4",
            "0 10px 30px rgba(19, 34, 61, 0.08)",
        )
    };

    let (badge_bg, badge_fg, badge_border, badge_text) = if error.is_some() {
        (
            if ui.is_dark {
                "rgba(248, 113, 113, 0.16)"
            } else {
                "rgba(239, 68, 68, 0.10)"
            },
            if ui.is_dark { "#F87171" } else { "#DC2626" },
            if ui.is_dark {
                "rgba(248, 113, 113, 0.35)"
            } else {
                "rgba(239, 68, 68, 0.28)"
            },
            if ui.is_korean {
                "인증 실패"
            } else {
                "Sign-In Failed"
            },
        )
    } else {
        (
            if ui.is_dark {
                "rgba(52, 211, 153, 0.15)"
            } else {
                "rgba(16, 185, 129, 0.12)"
            },
            if ui.is_dark { "#34D399" } else { "#059669" },
            if ui.is_dark {
                "rgba(52, 211, 153, 0.35)"
            } else {
                "rgba(16, 185, 129, 0.28)"
            },
            if ui.is_korean {
                "✓ GitHub 연결 완료"
            } else {
                "✓ GitHub Connected"
            },
        )
    };

    let html_lang = if ui.is_korean { "ko" } else { "en" };
    let heading = match (error.is_some(), ui.is_korean) {
        (true, true) => "GitHedgehog 로그인 실패",
        (true, false) => "GitHedgehog Sign-In Failed",
        (false, true) => "GitHedgehog에 로그인되었습니다",
        (false, false) => "Signed in to GitHedgehog",
    };
    let body_msg = if let Some(err) = error {
        err.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    } else if ui.is_korean {
        "GitHub 계정 인증이 완료되었습니다.<br /><strong>GitHedgehog</strong> 앱으로 자동 전환되며, 이제 이 브라우저 탭을 닫으셔도 됩니다.".to_string()
    } else {
        "Your GitHub account is connected.<br /><strong>GitHedgehog</strong> has been brought to the front. You can close this browser tab.".to_string()
    };
    let btn_open = if ui.is_korean {
        "GitHedgehog 창 앞으로 가져오기"
    } else {
        "Focus GitHedgehog Window"
    };
    let btn_close = if ui.is_korean {
        "이 탭 닫기"
    } else {
        "Close This Tab"
    };
    let hint_default = if ui.is_korean {
        "앱 창이 자동으로 앞으로 오지 않았다면 위 버튼을 눌러 주세요."
    } else {
        "If the app window did not come to the front, click the button above."
    };
    let hint_opening = if ui.is_korean {
        "GitHedgehog 창을 앞으로 가져왔습니다."
    } else {
        "Brought GitHedgehog window to the front."
    };

    let favicon_tag = logo_data_uri
        .as_ref()
        .map(|u| format!(r#"<link rel="icon" type="image/png" href="{u}" />"#))
        .unwrap_or_default();
    let bar_logo_img = logo_data_uri
        .as_ref()
        .map(|u| format!(r#"<img src="{u}" alt="GitHedgehog" width="22" height="22" style="border-radius:5px;display:block" />"#))
        .unwrap_or_default();
    let hero_logo_img = logo_data_uri
        .as_ref()
        .map(|u| format!(r#"<img class="logo" src="{u}" alt="GitHedgehog" width="76" height="76" />"#))
        .unwrap_or_default();
    let has_focus = error.is_none() && focus_token.is_some();
    let focus_token_js = focus_token.unwrap_or("");
    let focus_button_html = if has_focus {
        format!(
            r#"<button id="open-app" class="btn-primary" type="button" onclick="openApp()">{btn_open}</button>"#
        )
    } else {
        String::new()
    };
    let hint_html = if has_focus {
        format!(r#"<div id="status" class="hint">{hint_default}</div>"#)
    } else {
        String::new()
    };
    let auto_script = if has_focus {
        "window.addEventListener('load', function () { triggerFocus(); });"
    } else {
        ""
    };

    format!(
        r##"<!doctype html>
<html lang="{html_lang}">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1" />
  <title>GitHedgehog</title>
  {favicon_tag}
  <style>
    * {{ box-sizing: border-box; }}
    body {{
      margin: 0;
      min-height: 100vh;
      display: flex;
      flex-direction: column;
      background: {bg_page};
      color: {text_pri};
      font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", "Malgun Gothic", sans-serif;
    }}
    .topbar {{
      height: 44px;
      padding: 0 18px;
      background: {bg_bar};
      border-bottom: 1px solid {border};
      display: flex;
      align-items: center;
      gap: 10px;
      font-size: 13px;
      font-weight: 700;
      color: {text_pri};
    }}
    .main {{
      flex: 1;
      display: flex;
      align-items: center;
      justify-content: center;
      padding: 24px;
    }}
    .card {{
      width: 100%;
      max-width: 440px;
      padding: 32px 28px;
      background: {bg_card};
      border: 1px solid {border};
      border-radius: 14px;
      text-align: center;
      box-shadow: {card_shadow};
    }}
    .logo {{
      display: block;
      margin: 0 auto 14px;
      border-radius: 17px;
    }}
    .pill {{
      display: inline-flex;
      align-items: center;
      padding: 4px 11px;
      margin-bottom: 14px;
      border-radius: 999px;
      background: {badge_bg};
      border: 1px solid {badge_border};
      color: {badge_fg};
      font-size: 12px;
      font-weight: 600;
    }}
    h1 {{
      margin: 0 0 8px;
      font-size: 20px;
      font-weight: 700;
      color: {text_pri};
      letter-spacing: -0.01em;
    }}
    p {{
      margin: 0 0 22px;
      font-size: 13px;
      line-height: 1.65;
      color: {text_mut};
    }}
    p strong {{ color: {text_sec}; }}
    .actions {{
      display: flex;
      flex-direction: column;
      gap: 8px;
    }}
    .btn-primary {{
      display: inline-flex;
      align-items: center;
      justify-content: center;
      width: 100%;
      height: 38px;
      padding: 0 16px;
      border-radius: 8px;
      border: none;
      background: {accent};
      color: #FFFFFF;
      font-size: 13.5px;
      font-weight: 600;
      text-decoration: none;
      cursor: pointer;
      transition: background 0.14s ease;
    }}
    .btn-primary:hover {{ background: {accent_hover}; }}
    .btn-secondary {{
      display: inline-flex;
      align-items: center;
      justify-content: center;
      width: 100%;
      height: 36px;
      padding: 0 16px;
      border-radius: 8px;
      border: 1px solid {border};
      background: {bg_sec};
      color: {text_sec};
      font-size: 13px;
      font-weight: 500;
      cursor: pointer;
      transition: background 0.14s ease;
    }}
    .btn-secondary:hover {{ background: {bg_sec_hover}; }}
    .hint {{
      margin-top: 14px;
      font-size: 11.5px;
      color: {text_mut};
    }}
  </style>
</head>
<body>
  <header class="topbar">
    {bar_logo_img}
    <span>GitHedgehog</span>
  </header>
  <main class="main">
    <section class="card">
      {hero_logo_img}
      <div class="pill">{badge_text}</div>
      <h1>{heading}</h1>
      <p>{body_msg}</p>
      <div class="actions">
        {focus_button_html}
        <button class="btn-secondary" type="button" onclick="window.close()">{btn_close}</button>
      </div>
      {hint_html}
    </section>
  </main>
  <script>
    function triggerFocus() {{
      try {{
        fetch('/focus', {{
          method: 'POST',
          headers: {{ 'X-Hedgehog-Focus': '{focus_token_js}' }},
          keepalive: true
        }}).catch(function () {{}});
      }} catch (_) {{}}
    }}
    function openApp() {{
      triggerFocus();
      var st = document.getElementById('status');
      if (st) st.textContent = '{hint_opening}';
    }}
    {auto_script}
  </script>
</body>
</html>"##
    )
}

async fn serve_focus_requests(
    listener: TcpListener,
    on_focus: std::sync::Arc<dyn Fn() + Send + Sync>,
    expected_token: String,
) {
    while let Ok((mut socket, _)) = listener.accept().await {
        let Some(req) = read_http_head(&mut socket).await else {
            continue;
        };
        let mut lines = req.lines();
        let first_line = lines.next().unwrap_or("");
        let mut parts = first_line.split_whitespace();
        let method = parts.next().unwrap_or("");
        let path = parts.next().unwrap_or("");
        let token_matches = lines.any(|line| {
            line.split_once(':').is_some_and(|(k, v)| {
                k.trim().eq_ignore_ascii_case("x-hedgehog-focus") && v.trim() == expected_token
            })
        });
        if method == "POST" && path == "/focus" && token_matches {
            on_focus();
            let _ = socket
                .write_all(b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await;
        } else {
            let _ = socket
                .write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await;
        }
    }
}

fn parse_auth_response(val: Value) -> anyhow::Result<AuthSession> {
    let access_token = val
        .get("access_token")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("Missing access_token in auth response"))?
        .to_string();
    let refresh_token = val
        .get("refresh_token")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let github_provider_token = val
        .get("provider_token")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let expires_in = val.get("expires_in").and_then(|v| v.as_i64()).unwrap_or(3600);
    let expires_at = val
        .get("expires_at")
        .and_then(|v| v.as_i64())
        .unwrap_or_else(|| chrono::Utc::now().timestamp() + expires_in);

    let user = val
        .get("user")
        .ok_or_else(|| anyhow!("Missing user object in auth response"))?;
    let user_id = user
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let email = user
        .get("email")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    // Fail closed if `app_metadata.provider` is missing or not explicitly `"github"`.
    let provider = user
        .get("app_metadata")
        .and_then(|m| m.get("provider"))
        .and_then(|p| p.as_str())
        .unwrap_or_default()
        .to_string();

    let meta = user.get("user_metadata");
    let github_username = meta
        .and_then(|m| {
            m.get("user_name")
                .or_else(|| m.get("preferred_username"))
                .or_else(|| m.get("login"))
        })
        .and_then(|s| s.as_str())
        .map(str::to_string)
        .unwrap_or_else(|| email.split('@').next().unwrap_or("github-user").to_string());
    let display_name = meta
        .and_then(|m| m.get("full_name").or_else(|| m.get("name")))
        .and_then(|s| s.as_str())
        .map(str::to_string)
        .unwrap_or_else(|| github_username.clone());
    let avatar_url = meta
        .and_then(|m| m.get("avatar_url"))
        .and_then(|s| s.as_str())
        .map(str::to_string);

    Ok(AuthSession {
        user_id,
        github_username,
        email,
        display_name,
        avatar_url,
        access_token,
        refresh_token,
        github_provider_token,
        expires_at,
        provider,
        is_offline_local: false,
        session_gen: None,
    })
}

impl OfflineDb {
    fn validate_patch_id(patch_id: &str) -> anyhow::Result<()> {
        ensure!(
            !patch_id.is_empty()
                && !patch_id.contains("..")
                && !patch_id.contains('/')
                && !patch_id.contains('\\')
                && !patch_id.contains('\0'),
            "Invalid offline patch ID"
        );
        Ok(())
    }

    fn sidecar_filename(patch_id: &str) -> anyhow::Result<String> {
        Self::validate_patch_id(patch_id)?;
        // Keep canonical lowercase ASCII IDs (such as UUIDs) human-readable and collision-free
        // even on case-insensitive filesystems; hash any uppercase or non-ASCII/special-char ID.
        if patch_id.len() <= 128
            && patch_id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
        {
            Ok(format!("{patch_id}.patch"))
        } else {
            let digest = Sha256::digest(patch_id.as_bytes());
            let mut hex = String::with_capacity(64);
            for b in digest {
                use std::fmt::Write as _;
                let _ = write!(&mut hex, "{b:02x}");
            }
            Ok(format!("h_{hex}.patch"))
        }
    }

    /// Backwards-compatible sidecar filename for mixed-case ASCII IDs written by earlier builds.
    fn legacy_sidecar_filename(patch_id: &str) -> Option<String> {
        if !patch_id.is_empty()
            && patch_id.len() <= 128
            && patch_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            && patch_id.bytes().any(|b| b.is_ascii_uppercase())
        {
            Some(format!("{patch_id}.patch"))
        } else {
            None
        }
    }

    fn patch_body_path(dir: &Path, patch_id: &str) -> anyhow::Result<std::path::PathBuf> {
        Ok(dir
            .join("offline_patches")
            .join(Self::sidecar_filename(patch_id)?))
    }

    /// Stores a single offline patch body in its own sidecar file so `offline_db.json`
    /// only holds lightweight metadata and reading one patch never parses all patches.
    fn write_patch_body(dir: &Path, patch_id: &str, content: &str) -> anyhow::Result<std::path::PathBuf> {
        use std::fs::{self, OpenOptions};
        use std::io::Write as _;
        let target = Self::patch_body_path(dir, patch_id)?;
        let patches_dir = target.parent().expect("patch parent dir");
        fs::create_dir_all(patches_dir)?;
        let tmp = patches_dir.join(format!(".patch-{}.tmp", rand::random::<u64>()));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let result = (|| -> anyhow::Result<()> {
            let mut f = options.open(&tmp)?;
            f.write_all(content.as_bytes())?;
            f.sync_all()?;
            drop(f);
            fs::rename(&tmp, &target)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        result.map(|()| target)
    }

    fn load_file(path: &Path) -> anyhow::Result<Option<Self>> {
        match std::fs::read(path) {
            Ok(bytes) => {
                let mut db: Self = serde_json::from_slice(&bytes)?;
                db.workspaces.retain(|ws| ws.user_id == OFFLINE_USER_ID);
                db.cloud_patches
                    .retain(|patch| patch.author_id == OFFLINE_USER_ID);
                Ok(Some(db))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// Checks whether a directory entry with the EXACT case-sensitive filename exists on disk
    /// (preventing `ABC.patch` from matching `abc.patch` on Windows/macOS case-insensitive filesystems).
    fn exact_filename_exists_in_dir(dir: &Path, expected_name: &str) -> bool {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return false;
        };
        let expected = std::ffi::OsStr::new(expected_name);
        entries.flatten().any(|entry| entry.file_name() == expected)
    }

    /// Reads a single offline patch body directly from its sidecar file without parsing
    /// `offline_db.json`, falling back to legacy inline JSON entries (and recovering from
    /// `local_db.json` if a restored metadata-only `offline_db.json` is missing its sidecar).
    fn read_patch_body(dir: &Path, patch_id: &str) -> anyhow::Result<String> {
        let target = Self::patch_body_path(dir, patch_id)?;
        match std::fs::read_to_string(&target) {
            Ok(content) if !content.is_empty() => return Ok(content),
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        if let Some(legacy_name) = Self::legacy_sidecar_filename(patch_id) {
            let patches_dir = dir.join("offline_patches");
            if Self::exact_filename_exists_in_dir(&patches_dir, &legacy_name) {
                let legacy_target = patches_dir.join(legacy_name);
                if let Ok(content) = std::fs::read_to_string(&legacy_target)
                    && !content.is_empty()
                {
                    return Ok(content);
                }
            }
        }
        // Backwards-compatible fallback for legacy inline JSON rows.
        let db = Self::load(dir)?;
        let Some(row) = db.cloud_patches.into_iter().find(|p| p.id == patch_id) else {
            return Err(anyhow!("Patch not found locally"));
        };
        if !row.patch_content.is_empty() {
            return Ok(row.patch_content);
        }
        // If `offline_db.json` has the metadata row but its sidecar was lost during a manual restore,
        // try recovering the body from the untouched legacy `local_db.json` backup if present.
        if let Ok(Some(legacy_db)) = Self::load_file(&dir.join("local_db.json"))
            && let Some(legacy_row) = legacy_db
                .cloud_patches
                .into_iter()
                .find(|p| p.id == patch_id && !p.patch_content.is_empty())
        {
            let _ = Self::write_patch_body(dir, patch_id, &legacy_row.patch_content);
            return Ok(legacy_row.patch_content);
        }
        Err(anyhow!("Offline patch content is missing for '{patch_id}'"))
    }

    /// Stages all existing sidecars belonging strictly to `patch_id` by renaming them to
    /// temporary `.del-*.tmp` paths BEFORE committing `offline_db.json`. On Windows, renaming
    /// a locked file fails immediately while `offline_db.json` is still untouched, preventing
    /// metadata/body drift. For legacy mixed-case IDs (e.g. `ABC`), verifies BOTH exact on-disk
    /// filename casing AND absence of any case-colliding active patch (`abc`) so deleting `ABC`
    /// can never delete `abc.patch`.
    fn stage_delete_patch_sidecars(
        dir: &Path,
        patch_id: &str,
        remaining_patches: &[CloudPatchRecord],
    ) -> anyhow::Result<Vec<(std::path::PathBuf, std::path::PathBuf)>> {
        let patches_dir = dir.join("offline_patches");
        let active_lower: std::collections::HashSet<String> = remaining_patches
            .iter()
            .filter_map(|p| Self::sidecar_filename(&p.id).ok())
            .map(|name| name.to_ascii_lowercase())
            .collect();
        let mut candidates = Vec::with_capacity(2);
        if let Ok(canonical_name) = Self::sidecar_filename(patch_id)
            && Self::exact_filename_exists_in_dir(&patches_dir, &canonical_name)
        {
            candidates.push(patches_dir.join(canonical_name));
        }
        if let Some(legacy_name) = Self::legacy_sidecar_filename(patch_id)
            && !active_lower.contains(&legacy_name.to_ascii_lowercase())
            && Self::exact_filename_exists_in_dir(&patches_dir, &legacy_name)
        {
            candidates.push(patches_dir.join(legacy_name));
        }
        let mut staged: Vec<(std::path::PathBuf, std::path::PathBuf)> = Vec::new();
        for orig in candidates {
            let parent = orig.parent().expect("patch parent dir");
            let temp = parent.join(format!(".del-{}.tmp", rand::random::<u64>()));
            match std::fs::rename(&orig, &temp) {
                Ok(()) => staged.push((orig, temp)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    for (prev_orig, prev_temp) in staged {
                        let _ = std::fs::rename(prev_temp, prev_orig);
                    }
                    return Err(e.into());
                }
            }
        }
        Ok(staged)
    }

    fn insert_patch(dir: &Path, patch: CloudPatchRecord) -> anyhow::Result<()> {
        Self::validate_patch_id(&patch.id)?;
        ensure!(!patch.patch_content.is_empty(), "Offline patch content is empty");
        Self::update(dir, |db| {
            db.cloud_patches.retain(|existing| existing.id != patch.id);
            db.cloud_patches.insert(0, patch);
        })
    }

    fn delete_patch(dir: &Path, patch_id: &str) -> anyhow::Result<()> {
        Self::validate_patch_id(patch_id)?;
        Self::update_inner(dir, Some(patch_id), |db| {
            db.cloud_patches.retain(|p| p.id != patch_id);
        })
    }

    fn load(dir: &Path) -> anyhow::Result<Self> {
        // Legacy caches mixed offline data with copies of authenticated users' drafts.
        // Import local rows only, leaving the original file intact for manual recovery.
        for name in ["offline_db.json", "local_db.json"] {
            if let Some(db) = Self::load_file(&dir.join(name))? {
                return Ok(db);
            }
        }
        Ok(Self::default())
    }

    fn update(dir: &Path, change: impl FnOnce(&mut Self)) -> anyhow::Result<()> {
        Self::update_inner(dir, None, change)
    }

    fn update_inner(
        dir: &Path,
        deleted_patch_id: Option<&str>,
        change: impl FnOnce(&mut Self),
    ) -> anyhow::Result<()> {
        use std::fs::{self, OpenOptions};
        use std::io::{BufWriter, Write as _};
        fs::create_dir_all(dir)?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(dir.join("offline_db.lock"))?;
        lock.lock()?;
        // Load BEFORE writing any sidecar so a corrupt `offline_db.json` never leaves orphan files.
        let mut db = Self::load(dir)?;
        change(&mut db);

        // Write newly inserted or legacy inline patch bodies into per-file sidecars while holding
        // `offline_db.lock`. Track newly created sidecars so we roll them back if committing JSON fails.
        let mut newly_created_sidecars: Vec<std::path::PathBuf> = Vec::new();
        for p in &mut db.cloud_patches {
            if !p.patch_content.is_empty() {
                let target = Self::patch_body_path(dir, &p.id)?;
                let existed = target.exists();
                match Self::write_patch_body(dir, &p.id, &p.patch_content) {
                    Ok(written) => {
                        if !existed {
                            newly_created_sidecars.push(written);
                        }
                        p.patch_content.clear();
                    }
                    Err(e) => {
                        for path in newly_created_sidecars {
                            let _ = fs::remove_file(path);
                        }
                        return Err(e);
                    }
                }
            }
        }

        // Stage deletion of the target sidecar(s) BEFORE committing `offline_db.json` so a
        // locked sidecar on Windows aborts cleanly without leaving metadata and disk out of sync.
        let staged_deletes = if let Some(del_id) = deleted_patch_id {
            match Self::stage_delete_patch_sidecars(dir, del_id, &db.cloud_patches) {
                Ok(staged) => staged,
                Err(e) => {
                    for path in newly_created_sidecars {
                        let _ = fs::remove_file(path);
                    }
                    return Err(e);
                }
            }
        } else {
            Vec::new()
        };

        let tmp = dir.join(format!(".offline_db-{}.tmp", rand::random::<u64>()));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let result = (|| -> anyhow::Result<()> {
            let mut file = BufWriter::new(options.open(&tmp)?);
            serde_json::to_writer(&mut file, &db)?;
            file.flush()?;
            file.get_ref().sync_all()?;
            drop(file);
            fs::rename(&tmp, dir.join("offline_db.json"))?;
            Ok(())
        })();
        if let Err(e) = result {
            let _ = fs::remove_file(&tmp);
            for (orig, temp) in staged_deletes {
                let _ = fs::rename(temp, orig);
            }
            for path in newly_created_sidecars {
                let _ = fs::remove_file(path);
            }
            return Err(e);
        }

        // Remove ONLY the staged `.del-*.tmp` files after `offline_db.json` is safely committed.
        // Never sweep unreferenced `.patch` sidecars so restoring an older `offline_db.json`
        // backup cannot silently delete newer `.patch` files.
        for (_orig, temp) in staged_deletes {
            let _ = fs::remove_file(temp);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn patch(owner: &str) -> CloudPatchRecord {
        CloudPatchRecord {
            id: "id".into(),
            share_code: "CODE".into(),
            title: "WIP".into(),
            description: String::new(),
            repo_name: "repo".into(),
            base_branch: "main".into(),
            author_id: owner.into(),
            author_email: "test@example.org".into(),
            patch_content: format!("content for {owner}"),
            created_at: 0,
        }
    }

    #[test]
    fn offline_mode_imports_only_local_rows_and_does_not_overwrite_corrupt_data() {
        let dir = std::env::temp_dir().join(format!("hedgehog-db-{}", rand::random::<u64>()));
        std::fs::create_dir(&dir).unwrap();
        let legacy = OfflineDb {
            workspaces: ["alice", OFFLINE_USER_ID]
                .iter()
                .map(|owner| WorkspaceRecord {
                    id: owner.to_string(),
                    user_id: owner.to_string(),
                    name: owner.to_string(),
                    description: String::new(),
                    repo_paths: vec![],
                    updated_at: 0,
                })
                .collect(),
            cloud_patches: vec![patch("alice"), patch(OFFLINE_USER_ID)],
        };
        let original = serde_json::to_vec(&legacy).unwrap();
        std::fs::write(dir.join("local_db.json"), &original).unwrap();
        let db = OfflineDb::load(&dir).unwrap();
        assert_eq!(db.cloud_patches.len(), 1);
        assert_eq!(db.cloud_patches[0].author_id, OFFLINE_USER_ID);
        assert_eq!(db.workspaces.len(), 1);
        assert_eq!(db.workspaces[0].user_id, OFFLINE_USER_ID);

        OfflineDb::update(&dir, |db| db.workspaces.clear()).unwrap();
        OfflineDb::update(&dir, |_| {}).unwrap();
        assert!(OfflineDb::load(&dir).unwrap().workspaces.is_empty());
        let path = dir.join("offline_db.json");
        assert!(!std::fs::read_to_string(&path).unwrap().contains("alice"));
        assert_eq!(std::fs::read(dir.join("local_db.json")).unwrap(), original);
        std::fs::write(&path, "{").unwrap();
        assert!(OfflineDb::update(&dir, |_| {}).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn cloud_sync_requires_owner_and_a_migrated_backend() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut client = CloudClient::with_http(
            AppBackendConfig {
                supabase_url: format!("http://{}", listener.local_addr().unwrap()),
                supabase_anon_key: "test".into(),
                allow_offline_local: true,
            },
            reqwest::Client::builder().no_proxy().build().unwrap(),
        );
        let session = AuthSession {
            user_id: "alice".into(),
            access_token: "test".into(),
            provider: "github".into(),
            is_offline_local: false,
            ..AuthSession::offline_local()
        };
        let responder = tokio::spawn(async move {
            let meta_body = serde_json::json!([
                {
                    "id": "p-alice",
                    "share_code": "HGH-1",
                    "title": "t",
                    "description": "",
                    "repo_name": "repo",
                    "base_branch": "main",
                    "author_id": "alice",
                    "author_email": "",
                    "created_at": 1
                },
                {
                    "id": "p-bob",
                    "share_code": "HGH-2",
                    "title": "t",
                    "description": "",
                    "repo_name": "repo",
                    "base_branch": "main",
                    "author_id": "bob",
                    "author_email": "",
                    "created_at": 1
                }
            ])
            .to_string();
            let content_body = serde_json::json!([{"patch_content": "diff --git a/x b/x\n"}]).to_string();
            for (status, body, method, expect_patch_content_col) in [
                ("200 OK", meta_body.as_str(), "GET", false),
                ("200 OK", content_body.as_str(), "GET", true),
                ("404 Not Found", "", "POST", false),
            ] {
                let (mut socket, _) = listener.accept().await.unwrap();
                use tokio::io::{AsyncBufReadExt, BufReader};
                let mut reader = BufReader::new(&mut socket);
                let mut request = String::new();
                reader.read_line(&mut request).await.unwrap();
                assert!(request.starts_with(&format!("{method} /rest/v1/private_cloud_patches")));
                if method == "GET" {
                    assert!(request.contains("author_id=eq.alice"));
                    assert_eq!(
                        request.contains("patch_content"),
                        expect_patch_content_col,
                        "unexpected select clause in {request}"
                    );
                }
                let mut content_len = 0;
                loop {
                    let mut line = String::new();
                    assert_ne!(reader.read_line(&mut line).await.unwrap(), 0);
                    if line == "\r\n" {
                        break;
                    }
                    if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        content_len = value.trim().parse::<usize>().unwrap();
                    }
                }
                reader.read_exact(&mut vec![0; content_len]).await.unwrap();
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(response.as_bytes()).await.unwrap();
            }
        });
        assert!(client.create_cloud_patch(&session, &patch("bob")).await.is_err());
        let records = client.list_cloud_patches(&session).await.unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].author_id, "alice");
        assert!(
            records[0].patch_content.is_empty(),
            "list_cloud_patches must not download patch bodies eagerly"
        );
        let body = client
            .get_cloud_patch_content(&session, &records[0].id)
            .await
            .unwrap();
        assert_eq!(body, "diff --git a/x b/x\n");
        assert!(
            client
                .create_cloud_patch(&session, &patch("alice"))
                .await
                .is_err()
        );
        responder.await.unwrap();

        // Cancelled OAuth flow generation must refuse to persist to OS Keyring.
        let stale_gen = CloudClient::bump_oauth_generation();
        let _newer_gen = CloudClient::bump_oauth_generation();
        assert!(
            !client
                .commit_oauth_session_if_current(&session, stale_gen)
                .await
                .unwrap(),
            "cancelled OAuth flow must never commit session to keyring"
        );
        client.config.supabase_url.clear();
        assert!(client.list_workspaces(&session).await.is_err());
        assert!(client.list_cloud_patches(&session).await.is_err());
        assert!(
            client
                .create_cloud_patch(&session, &patch("alice"))
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn rebinds_oauth_loopback_port_cleanly_after_cancel() {
        stop_active_oauth_server().await;
        // Bind via the production helper (falls back cleanly if 54329 is momentarily in use
        // by host ephemeral sockets on Linux CI) and verify stop_active_oauth_server() frees
        // that exact bound port so re-binding succeeds immediately on the same port.
        let first = bind_oauth_listener().await.expect("first bind");
        let port = first.local_addr().unwrap().port();
        assert_ne!(port, 0);

        let (tx, mut rx) = oneshot::channel::<()>();
        let handle = tokio::spawn(async move {
            tokio::select! {
                _ = &mut rx => {}
                _ = first.accept() => {}
            }
        });
        {
            let mut guard = active_oauth_slot().lock().await;
            *guard = Some(ActiveOAuthServer {
                shutdown_tx: Some(tx),
                handle,
            });
        }

        // Stopping active server must immediately free the bound port for instant re-login
        stop_active_oauth_server().await;
        let second = bind_loopback_port(port).await.expect("second bind after cancel");
        assert_eq!(second.local_addr().unwrap().port(), port);
    }

    #[test]
    fn offline_patch_bodies_are_stored_per_file_without_parsing_full_json() {
        let dir = std::env::temp_dir().join(format!("hedgehog_offline_patch_{}", rand::random::<u64>()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut p = patch(OFFLINE_USER_ID);
        p.id = "patch-123".into();
        p.patch_content = "diff --git a/a.txt b/a.txt\n+hello sidecar\n".into();

        // Store via update -> migrates body out of offline_db.json into offline_patches/patch-123.patch
        OfflineDb::update(&dir, |db| db.cloud_patches.push(p)).unwrap();
        let raw_json = std::fs::read_to_string(dir.join("offline_db.json")).unwrap();
        assert!(
            !raw_json.contains("hello sidecar"),
            "offline_db.json must store metadata only, not patch bodies"
        );
        // Corrupt offline_db.json temporarily to prove read_patch_body reads strictly the sidecar file!
        std::fs::write(dir.join("offline_db.json"), "{corrupt").unwrap();
        let body = OfflineDb::read_patch_body(&dir, "patch-123").unwrap();
        assert_eq!(body, "diff --git a/a.txt b/a.txt\n+hello sidecar\n");

        // Path traversal IDs are rejected
        assert!(OfflineDb::read_patch_body(&dir, "../evil").is_err());

        // Restore a valid offline_db.json and verify delete_patch cleans up the sidecar under lock
        let mut p2 = patch(OFFLINE_USER_ID);
        p2.id = "Patch.Legacy:1".into();
        p2.patch_content = "diff --git a/b.txt b/b.txt\n+special id body\n".into();
        let saved_db = OfflineDb {
            workspaces: Vec::new(),
            cloud_patches: vec![
                CloudPatchRecord {
                    id: "patch-123".into(),
                    patch_content: String::new(),
                    ..patch(OFFLINE_USER_ID)
                },
                p2,
            ],
        };
        std::fs::write(
            dir.join("offline_db.json"),
            serde_json::to_vec(&saved_db).unwrap(),
        )
        .unwrap();
        // Legacy/non-alphanumeric patch ID still reads its inline body cleanly
        assert_eq!(
            OfflineDb::read_patch_body(&dir, "Patch.Legacy:1").unwrap(),
            "diff --git a/b.txt b/b.txt\n+special id body\n"
        );
        // Deleting patch-123 migrates Patch.Legacy:1 into its hashed sidecar AND deletes patch-123.patch
        OfflineDb::delete_patch(&dir, "patch-123").unwrap();
        assert!(!dir.join("offline_patches").join("patch-123.patch").exists());
        assert_eq!(
            OfflineDb::read_patch_body(&dir, "Patch.Legacy:1").unwrap(),
            "diff --git a/b.txt b/b.txt\n+special id body\n"
        );

        // Missing sidecar with empty inline content recovers from local_db.json if present,
        // and NEVER returns Ok("") when body is truly absent.
        let legacy_backup = OfflineDb {
            workspaces: Vec::new(),
            cloud_patches: vec![CloudPatchRecord {
                id: "Patch.Legacy:1".into(),
                patch_content: "diff --git a/b.txt b/b.txt\n+recovered from local_db\n".into(),
                ..patch(OFFLINE_USER_ID)
            }],
        };
        std::fs::write(
            dir.join("local_db.json"),
            serde_json::to_vec(&legacy_backup).unwrap(),
        )
        .unwrap();
        let hashed = OfflineDb::patch_body_path(&dir, "Patch.Legacy:1").unwrap();
        std::fs::remove_file(&hashed).unwrap();
        assert_eq!(
            OfflineDb::read_patch_body(&dir, "Patch.Legacy:1").unwrap(),
            "diff --git a/b.txt b/b.txt\n+recovered from local_db\n"
        );
        // Removing both sidecar and local_db.json returns Err instead of empty string
        std::fs::remove_file(&hashed).unwrap();
        std::fs::remove_file(dir.join("local_db.json")).unwrap();
        assert!(OfflineDb::read_patch_body(&dir, "Patch.Legacy:1").is_err());

        // Failed insert_patch against corrupt offline_db.json must NOT leave an orphan sidecar behind
        std::fs::write(dir.join("offline_db.json"), "{corrupt").unwrap();
        let mut p3 = patch(OFFLINE_USER_ID);
        p3.id = "orphan-check".into();
        p3.patch_content = "diff --git a/c.txt b/c.txt\n+c\n".into();
        assert!(OfflineDb::insert_patch(&dir, p3).is_err());
        assert!(!dir.join("offline_patches").join("orphan-check.patch").exists());

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn restoring_older_offline_backup_preserves_newer_patch_sidecars_and_paginates() {
        let dir = std::env::temp_dir().join(format!("hedgehog_backup_keep_{}", rand::random::<u64>()));
        std::fs::create_dir_all(&dir).unwrap();

        let mut old_patch = patch(OFFLINE_USER_ID);
        old_patch.id = "patch-old".into();
        old_patch.patch_content = "diff --git a/old b/old\n+old\n".into();
        OfflineDb::insert_patch(&dir, old_patch).unwrap();
        let older_backup = std::fs::read(dir.join("offline_db.json")).unwrap();

        let mut newer_patch = patch(OFFLINE_USER_ID);
        newer_patch.id = "patch-newer".into();
        newer_patch.patch_content = "diff --git a/new b/new\n+newer\n".into();
        OfflineDb::insert_patch(&dir, newer_patch).unwrap();
        let newer_sidecar = dir.join("offline_patches").join("patch-newer.patch");
        assert!(newer_sidecar.exists());

        // User restores the older `offline_db.json` backup, then performs an unrelated DB update.
        std::fs::write(dir.join("offline_db.json"), &older_backup).unwrap();
        OfflineDb::update(&dir, |db| {
            db.workspaces.push(WorkspaceRecord {
                id: "ws-1".into(),
                user_id: OFFLINE_USER_ID.into(),
                name: "Backup Test".into(),
                description: String::new(),
                repo_paths: vec![],
                updated_at: 1,
            });
        })
        .unwrap();

        // Newer patch sidecar must still exist untouched for recovery!
        assert!(
            newer_sidecar.exists(),
            "restoring an older offline_db.json backup must not delete newer .patch sidecars"
        );
        assert_eq!(
            OfflineDb::read_patch_body(&dir, "patch-newer").unwrap(),
            "diff --git a/new b/new\n+newer\n"
        );

        // Verify offline keyset pagination past 50 items AND resilience to concurrent deletion.
        for i in 0..55usize {
            let mut p = patch(OFFLINE_USER_ID);
            p.id = format!("page-patch-{i:03}");
            p.created_at = 100 + i as i64;
            p.patch_content = format!("diff --git a/f{i} b/f{i}\n+{i}\n");
            OfflineDb::insert_patch(&dir, p).unwrap();
        }
        let (page1, has_more1) = CloudClient::load_offline_patches_after(&dir, 50, None).unwrap();
        assert_eq!(page1.len(), 50);
        assert!(has_more1);
        assert!(page1.iter().all(|p| p.patch_content.is_empty()));
        let cursor1 = PatchPageCursor::from_record(page1.last().unwrap());

        // Delete a patch from page 1 as if another instance deleted it mid-pagination.
        OfflineDb::delete_patch(&dir, &page1[0].id).unwrap();

        let (page2, has_more2) = CloudClient::load_offline_patches_after(&dir, 50, Some(&cursor1)).unwrap();
        // All 6 remaining older patches (5 from loop + patch-old) must still appear with zero skips!
        assert_eq!(page2.len(), 6);
        assert!(!has_more2);
        assert!(page2.iter().any(|p| p.id == "page-patch-004"));
        assert!(page2.iter().any(|p| p.id == "patch-old"));

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn late_refresh_response_after_sign_out_is_rejected_without_persisting() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let client = CloudClient::with_http(
            AppBackendConfig {
                supabase_url: format!("http://{addr}"),
                supabase_anon_key: "test".into(),
                allow_offline_local: true,
            },
            reqwest::Client::builder().no_proxy().build().unwrap(),
        );
        let initial_gen = CloudClient::bump_oauth_generation();
        let (req_seen_tx, req_seen_rx) = oneshot::channel::<()>();
        let (release_tx, release_rx) = oneshot::channel::<()>();

        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let _ = read_http_head(&mut socket).await;
            let _ = req_seen_tx.send(());
            let _ = release_rx.await;
            let body = serde_json::json!({
                "access_token": "late-rotated-token",
                "refresh_token": "late-rotated-refresh",
                "expires_in": 3600,
                "user": {
                    "id": "alice",
                    "email": "alice@example.org",
                    "app_metadata": { "provider": "github" },
                    "user_metadata": { "user_name": "alice" }
                }
            })
            .to_string();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(resp.as_bytes()).await;
        });

        let expired_session = AuthSession {
            user_id: "alice".into(),
            access_token: "old-token".into(),
            refresh_token: "old-refresh".into(),
            expires_at: 1, // expired
            provider: "github".into(),
            is_offline_local: false,
            session_gen: Some(initial_gen),
            ..AuthSession::offline_local()
        };

        let refresh_task = tokio::spawn(async move { client.ensure_fresh_session(&expired_session).await });
        // Wait until the refresh HTTP request is in flight, then simulate Sign Out bumping generation.
        req_seen_rx.await.unwrap();
        let _signed_out_gen = CloudClient::bump_oauth_generation();
        let _ = release_tx.send(());

        let err = refresh_task
            .await
            .unwrap()
            .expect_err("late refresh arriving after sign-out must fail instead of re-persisting");
        assert!(err.to_string().contains("signed out"), "unexpected error: {err}");
        server.await.unwrap();
    }

    #[test]
    fn persisted_session_meta_rejects_different_or_unverified_backend_url() {
        let client_a = CloudClient::new(AppBackendConfig {
            supabase_url: "https://server-a.example.org/".into(),
            supabase_anon_key: "key-a".into(),
            allow_offline_local: true,
        });
        let client_b = CloudClient::new(AppBackendConfig {
            supabase_url: "https://server-b.example.org".into(),
            supabase_anon_key: "key-b".into(),
            allow_offline_local: true,
        });

        let meta_a = PersistedSessionMeta {
            user_id: "u1".into(),
            github_username: "alice".into(),
            email: "alice@example.org".into(),
            display_name: "Alice".into(),
            avatar_url: None,
            expires_at: 9_999_999_999,
            provider: "github".into(),
            is_offline_local: false,
            backend_url: normalized_backend_url("https://SERVER-A.example.org"),
        };
        assert!(client_a.meta_matches_backend(&meta_a));
        assert!(
            !client_b.meta_matches_backend(&meta_a),
            "switching self-hosted server must reject tokens minted for server A"
        );

        let unverified = PersistedSessionMeta {
            backend_url: String::new(),
            ..meta_a.clone()
        };
        assert!(
            !client_a.meta_matches_backend(&unverified),
            "non-offline metadata without backend_url binding must be rejected"
        );

        let offline = PersistedSessionMeta {
            is_offline_local: true,
            backend_url: String::new(),
            ..meta_a.clone()
        };
        assert!(client_b.meta_matches_backend(&offline));

        // RFC 3986: URL scheme/host are case-insensitive, while path case MUST be preserved!
        let client_path_upper = CloudClient::new(AppBackendConfig {
            supabase_url: "https://selfhost.example.org/TeamA/".into(),
            supabase_anon_key: "k".into(),
            allow_offline_local: true,
        });
        let client_path_lower = CloudClient::new(AppBackendConfig {
            supabase_url: "https://selfhost.example.org/teama".into(),
            supabase_anon_key: "k".into(),
            allow_offline_local: true,
        });
        let meta_path_upper = PersistedSessionMeta {
            backend_url: normalized_backend_url("HTTPS://SELFHOST.EXAMPLE.ORG/TeamA"),
            ..meta_a
        };
        assert!(client_path_upper.meta_matches_backend(&meta_path_upper));
        assert!(
            !client_path_lower.meta_matches_backend(&meta_path_upper),
            "different URL path casing (/TeamA vs /teama) must NOT reuse previous server session"
        );
    }

    #[test]
    fn deleting_mixed_case_patch_never_deletes_case_colliding_lowercase_patch_body() {
        let dir = std::env::temp_dir().join(format!("hedgehog_legacy_del_{}", rand::random::<u64>()));
        std::fs::create_dir_all(&dir).unwrap();

        let mut lower = patch(OFFLINE_USER_ID);
        lower.id = "abc".into();
        lower.patch_content = "diff --git a/lower b/lower\n+lower body\n".into();
        OfflineDb::insert_patch(&dir, lower).unwrap();

        let mut upper = patch(OFFLINE_USER_ID);
        upper.id = "ABC".into();
        upper.patch_content = "diff --git a/upper b/upper\n+upper body\n".into();
        OfflineDb::insert_patch(&dir, upper).unwrap();

        // Deleting `ABC` (whose legacy filename is `ABC.patch`) must NEVER touch `abc.patch`!
        OfflineDb::delete_patch(&dir, "ABC").unwrap();
        assert!(dir.join("offline_patches").join("abc.patch").exists());
        assert_eq!(
            OfflineDb::read_patch_body(&dir, "abc").unwrap(),
            "diff --git a/lower b/lower\n+lower body\n"
        );
        assert!(
            OfflineDb::read_patch_body(&dir, "ABC").is_err(),
            "deleted ABC must not read abc.patch on case-insensitive filesystems"
        );

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn locked_sidecar_delete_failure_preserves_metadata_and_body_consistency() {
        use std::os::windows::fs::OpenOptionsExt;

        let dir = std::env::temp_dir().join(format!("hedgehog_locked_del_{}", rand::random::<u64>()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut p = patch(OFFLINE_USER_ID);
        p.id = "locked-patch".into();
        p.patch_content = "diff --git a/x b/x\n+important\n".into();
        OfflineDb::insert_patch(&dir, p).unwrap();

        let sidecar = OfflineDb::patch_body_path(&dir, "locked-patch").unwrap();
        // Hold an exclusive handle with share_mode(0) so rename/delete fails on Windows.
        let lock_handle = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&sidecar)
            .unwrap();

        assert!(
            OfflineDb::delete_patch(&dir, "locked-patch").is_err(),
            "deleting a locked sidecar must fail"
        );
        // Metadata must STILL exist in offline_db.json so UI/DB/disk never diverge.
        let db = OfflineDb::load(&dir).unwrap();
        assert!(
            db.cloud_patches.iter().any(|row| row.id == "locked-patch"),
            "offline_db.json metadata must remain intact when sidecar deletion fails"
        );

        drop(lock_handle);
        assert_eq!(
            OfflineDb::read_patch_body(&dir, "locked-patch").unwrap(),
            "diff --git a/x b/x\n+important\n"
        );

        // Once unlocked, deletion succeeds cleanly and removes both metadata and sidecar.
        OfflineDb::delete_patch(&dir, "locked-patch").unwrap();
        assert!(OfflineDb::load(&dir).unwrap().cloud_patches.is_empty());
        assert!(!sidecar.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
