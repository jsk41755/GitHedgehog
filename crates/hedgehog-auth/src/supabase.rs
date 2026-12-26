use crate::keyring_store::KeyringStore;
use crate::supabase_config::{AppBackendConfig, OAUTH_LOOPBACK_PORT};
use anyhow::{Context, anyhow};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use url::Url;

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
}

impl AuthSession {
    pub fn offline_local() -> Self {
        Self {
            user_id: "local-hedgehog-user".into(),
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
    pub patch_content: String,
    pub created_at: i64,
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
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct LocalFallbackDb {
    workspaces: Vec<WorkspaceRecord>,
    cloud_patches: Vec<CloudPatchRecord>,
}

/// Cloud Auth & Sync Client (GitHub OAuth 2.0 PKCE Only).
pub struct CloudClient {
    config: AppBackendConfig,
    http: reqwest::Client,
}

impl CloudClient {
    pub fn new(config: AppBackendConfig) -> Self {
        Self {
            config,
            http: reqwest::Client::new(),
        }
    }

    pub fn config(&self) -> &AppBackendConfig {
        &self.config
    }

    /// Restores a previously saved GitHub OAuth session from OS Keyring,
    /// refreshing expired cloud JWTs while preserving the stored GitHub `provider_token`.
    pub async fn restore_session(&self) -> Option<AuthSession> {
        let mut session = self.load_persisted_session()?;
        if session.is_offline_local {
            return Some(session);
        }
        if session.provider != "github" {
            self.sign_out();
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
                session = refreshed;
                let _ = self.persist_session(&session);
            } else {
                return None;
            }
        } else if session.github_provider_token.is_none() {
            session.github_provider_token = saved_gh_token;
        }
        Some(session)
    }

    fn load_persisted_session(&self) -> Option<AuthSession> {
        if let Some(meta_raw) = KeyringStore::get_secret(KeyringStore::KEY_AUTH_META)
            && let Ok(meta) = serde_json::from_str::<PersistedSessionMeta>(&meta_raw)
        {
            return Some(AuthSession {
                user_id: meta.user_id,
                github_username: meta.github_username,
                email: meta.email,
                display_name: meta.display_name,
                avatar_url: meta.avatar_url,
                access_token: KeyringStore::get_secret(KeyringStore::KEY_ACCESS_TOKEN)
                    .unwrap_or_default(),
                refresh_token: KeyringStore::get_secret(KeyringStore::KEY_AUTH_REFRESH)
                    .unwrap_or_default(),
                github_provider_token: KeyringStore::get_secret(KeyringStore::KEY_GITHUB_TOKEN),
                expires_at: meta.expires_at,
                provider: meta.provider,
                is_offline_local: meta.is_offline_local,
            });
        }
        // Fallback for legacy single-entry sessions
        let raw = KeyringStore::get_secret(KeyringStore::KEY_AUTH_SESSION_JSON)?;
        serde_json::from_str(&raw).ok()
    }

    /// Signs in strictly via **GitHub OAuth 2.0 PKCE (S256)** with `repo read:user user:email` scopes.
    /// Returns both cloud session tokens and the GitHub `provider_token` for Private Repository access.
    pub async fn sign_in_github_only(&self) -> anyhow::Result<AuthSession> {
        self.sign_in_github_only_with_focus(None).await
    }

    /// Signs in via GitHub OAuth 2.0 PKCE and keeps a short-lived `/focus` endpoint alive
    /// so clicking **"GitHedgehog 앱으로 이동하기"** on the callback web page immediately brings
    /// the desktop app back to the foreground alongside the `githedgehog://` deep link.
    pub async fn sign_in_github_only_with_focus(
        &self,
        on_focus: Option<std::sync::Arc<dyn Fn() + Send + Sync>>,
    ) -> anyhow::Result<AuthSession> {
        if !self.config.is_backend_configured() {
            return Err(anyhow!("Authentication service is not configured."));
        }

        let listener = match TcpListener::bind(("127.0.0.1", OAUTH_LOOPBACK_PORT)).await {
            Ok(l) => l,
            Err(_) => TcpListener::bind("127.0.0.1:0")
                .await
                .context("Failed to start local OAuth callback listener")?,
        };
        let port = listener.local_addr()?.port();
        let redirect_to = format!("http://127.0.0.1:{port}/callback");

        let (verifier, challenge) = generate_pkce();

        // Provider hardcoded strictly to `github` with `repo` scope for Private Repos
        let mut auth_url = Url::parse(&format!("{}/auth/v1/authorize", self.config.supabase_url))?;
        auth_url
            .query_pairs_mut()
            .append_pair("provider", "github")
            .append_pair("scopes", "repo read:user user:email")
            .append_pair("redirect_to", &redirect_to)
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "s256");

        open::that(auth_url.as_str()).context("Failed to open browser for GitHub sign-in")?;

        let (auth_code, listener) = tokio::time::timeout(
            std::time::Duration::from_secs(180),
            wait_for_oauth_callback(listener),
        )
        .await
        .map_err(|_| anyhow!("GitHub sign-in timed out (3 minutes)"))??;

        // Keep the loopback listener briefly alive for 90s to serve `/focus` button clicks from the callback page
        if let Some(focus_cb) = on_focus {
            tokio::spawn(async move {
                let _ = tokio::time::timeout(
                    std::time::Duration::from_secs(90),
                    serve_focus_requests(listener, focus_cb),
                )
                .await;
            });
        }

        let token_url = format!("{}/auth/v1/token?grant_type=pkce", self.config.supabase_url);
        let resp = self
            .http
            .post(&token_url)
            .header("apikey", &self.config.supabase_anon_key)
            .header("Content-Type", "application/json")
            .json(&json!({
                "auth_code": auth_code,
                "code_verifier": verifier,
            }))
            .send()
            .await
            .context("Failed contacting authentication server")?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(anyhow!("GitHub sign-in failed ({status}): {body}"));
        }

        let session = parse_auth_response(resp.json().await?)?;
        if session.provider != "github" {
            return Err(anyhow!(
                "Only GitHub OAuth sign-in is permitted (detected: {}).",
                session.provider
            ));
        }

        if let Err(err) = self.persist_session(&session) {
            tracing::warn!("Failed to persist session to OS Keyring (continuing in memory): {err}");
        }
        let _ = self.upsert_profile(&session).await;
        Ok(session)
    }

    pub async fn refresh_session(&self, session: &AuthSession) -> anyhow::Result<AuthSession> {
        let token_url = format!(
            "{}/auth/v1/token?grant_type=refresh_token",
            self.config.supabase_url
        );
        let resp = self
            .http
            .post(&token_url)
            .header("apikey", &self.config.supabase_anon_key)
            .header("Content-Type", "application/json")
            .json(&json!({ "refresh_token": session.refresh_token }))
            .send()
            .await?;

        if !resp.status().is_success() {
            return Err(anyhow!("Session refresh failed: {}", resp.status()));
        }
        parse_auth_response(resp.json().await?)
    }

    pub fn persist_session(&self, session: &AuthSession) -> anyhow::Result<()> {
        let meta = PersistedSessionMeta {
            user_id: session.user_id.clone(),
            github_username: session.github_username.clone(),
            email: session.email.clone(),
            display_name: session.display_name.clone(),
            avatar_url: session.avatar_url.clone(),
            expires_at: session.expires_at,
            provider: session.provider.clone(),
            is_offline_local: session.is_offline_local,
        };
        let meta_raw = serde_json::to_string(&meta)?;
        KeyringStore::set_secret(KeyringStore::KEY_AUTH_META, &meta_raw)?;
        if !session.access_token.is_empty() {
            KeyringStore::set_secret(KeyringStore::KEY_ACCESS_TOKEN, &session.access_token)?;
        }
        if !session.refresh_token.is_empty() {
            KeyringStore::set_secret(KeyringStore::KEY_AUTH_REFRESH, &session.refresh_token)?;
        }
        if let Some(ref gh_tok) = session.github_provider_token
            && !gh_tok.is_empty()
        {
            KeyringStore::set_secret(KeyringStore::KEY_GITHUB_TOKEN, gh_tok)?;
        }
        if !session.github_username.is_empty() {
            let _ = KeyringStore::set_secret(KeyringStore::KEY_GITHUB_USER, &session.github_username);
        }
        // Clean up legacy monolithic entry if present
        KeyringStore::delete_secret(KeyringStore::KEY_AUTH_SESSION_JSON);
        Ok(())
    }

    pub fn sign_out(&self) {
        KeyringStore::delete_secret(KeyringStore::KEY_AUTH_META);
        KeyringStore::delete_secret(KeyringStore::KEY_ACCESS_TOKEN);
        KeyringStore::delete_secret(KeyringStore::KEY_AUTH_SESSION_JSON);
        KeyringStore::delete_secret(KeyringStore::KEY_AUTH_REFRESH);
        KeyringStore::delete_secret(KeyringStore::KEY_GITHUB_TOKEN);
        KeyringStore::delete_secret(KeyringStore::KEY_GITHUB_USER);
    }

    // --- Cloud Sync DB Operations ---

    pub async fn upsert_profile(&self, session: &AuthSession) -> anyhow::Result<()> {
        if session.is_offline_local || !self.config.is_backend_configured() {
            return Ok(());
        }
        let url = format!("{}/rest/v1/profiles", self.config.supabase_url);
        let _ = self
            .http
            .post(&url)
            .header("apikey", &self.config.supabase_anon_key)
            .bearer_auth(&session.access_token)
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
        Ok(())
    }

    pub async fn list_workspaces(&self, session: &AuthSession) -> anyhow::Result<Vec<WorkspaceRecord>> {
        if session.is_offline_local || !self.config.is_backend_configured() {
            return Ok(load_local_db().workspaces);
        }
        let url = format!(
            "{}/rest/v1/workspaces?user_id=eq.{}&order=updated_at.desc",
            self.config.supabase_url, session.user_id
        );
        let resp = self
            .http
            .get(&url)
            .header("apikey", &self.config.supabase_anon_key)
            .bearer_auth(&session.access_token)
            .send()
            .await?;
        if !resp.status().is_success() {
            return Ok(load_local_db().workspaces);
        }
        Ok(resp.json().await.unwrap_or_else(|_| load_local_db().workspaces))
    }

    pub async fn save_workspace(
        &self,
        session: &AuthSession,
        ws: &WorkspaceRecord,
    ) -> anyhow::Result<()> {
        let mut db = load_local_db();
        if let Some(existing) = db.workspaces.iter_mut().find(|w| w.id == ws.id) {
            *existing = ws.clone();
        } else {
            db.workspaces.insert(0, ws.clone());
        }
        save_local_db(&db)?;

        if session.is_offline_local || !self.config.is_backend_configured() {
            return Ok(());
        }
        let url = format!("{}/rest/v1/workspaces", self.config.supabase_url);
        let resp = self
            .http
            .post(&url)
            .header("apikey", &self.config.supabase_anon_key)
            .bearer_auth(&session.access_token)
            .header("Prefer", "resolution=merge-duplicates")
            .json(ws)
            .send()
            .await?;
        if !resp.status().is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(anyhow!("Failed to save workspace: {body}"));
        }
        Ok(())
    }

    pub async fn list_cloud_patches(&self, session: &AuthSession) -> anyhow::Result<Vec<CloudPatchRecord>> {
        if session.is_offline_local || !self.config.is_backend_configured() {
            return Ok(load_local_db().cloud_patches);
        }
        let url = format!(
            "{}/rest/v1/cloud_patches?order=created_at.desc&limit=50",
            self.config.supabase_url
        );
        let resp = self
            .http
            .get(&url)
            .header("apikey", &self.config.supabase_anon_key)
            .bearer_auth(&session.access_token)
            .send()
            .await?;
        if !resp.status().is_success() {
            return Ok(load_local_db().cloud_patches);
        }
        Ok(resp.json().await.unwrap_or_else(|_| load_local_db().cloud_patches))
    }

    pub async fn create_cloud_patch(
        &self,
        session: &AuthSession,
        patch: &CloudPatchRecord,
    ) -> anyhow::Result<()> {
        let mut db = load_local_db();
        db.cloud_patches.insert(0, patch.clone());
        save_local_db(&db)?;

        if session.is_offline_local || !self.config.is_backend_configured() {
            return Ok(());
        }
        let url = format!("{}/rest/v1/cloud_patches", self.config.supabase_url);
        let resp = self
            .http
            .post(&url)
            .header("apikey", &self.config.supabase_anon_key)
            .bearer_auth(&session.access_token)
            .header("Prefer", "return=minimal")
            .json(patch)
            .send()
            .await?;
        if !resp.status().is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(anyhow!("Failed to publish cloud patch: {body}"));
        }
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

async fn wait_for_oauth_callback(listener: TcpListener) -> anyhow::Result<(String, TcpListener)> {
    loop {
        let (mut socket, _) = listener.accept().await?;
        let mut buf = [0u8; 4096];
        let n = socket.read(&mut buf).await?;
        if n == 0 {
            continue;
        }
        let req = String::from_utf8_lossy(&buf[..n]);
        let first_line = req.lines().next().unwrap_or("");
        let path = first_line.split_whitespace().nth(1).unwrap_or("/");

        if !path.starts_with("/callback") {
            let _ = socket
                .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n")
                .await;
            continue;
        }

        let parsed = Url::parse(&format!("http://127.0.0.1{path}"))?;
        let mut code: Option<String> = None;
        let mut error_desc: Option<String> = None;

        for (k, v) in parsed.query_pairs() {
            match k.as_ref() {
                "code" => code = Some(v.into_owned()),
                "error_description" | "error" => error_desc = Some(v.into_owned()),
                _ => {}
            }
        }

        if let Some(err) = error_desc {
            let html = format!(
                "<!doctype html><html lang='ko'><head><meta charset='utf-8'><title>GitHedgehog</title></head>\
                <body style='background:#0F1724;color:#F1F5F9;font-family:-apple-system,BlinkMacSystemFont,Segoe UI,sans-serif;display:flex;align-items:center;justify-content:center;min-height:100vh;margin:0'>\
                <div style='background:#152033;border:1px solid #EF4444;border-radius:16px;padding:36px 44px;max-width:440px;text-align:center'>\
                <h2 style='margin:0 0 10px'>GitHedgehog Sign-In Failed</h2>\
                <p style='color:#CBD5E1;font-size:14px;line-height:1.6'>{err}</p>\
                <a href='githedgehog://open' style='display:inline-block;margin-top:18px;padding:10px 20px;border-radius:8px;background:#1D6FE8;color:#fff;text-decoration:none;font-weight:600;font-size:14px'>GitHedgehog 앱으로 돌아가기</a>\
                </div></body></html>"
            );
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                html.len(),
                html
            );
            let _ = socket.write_all(resp.as_bytes()).await;
            return Err(anyhow!("GitHub sign-in error: {err}"));
        }

        let Some(auth_code) = code else {
            let html = "<!doctype html><html lang='ko'><head><meta charset='utf-8'><title>GitHedgehog</title></head>\
                <body style='background:#0F1724;color:#F1F5F9;font-family:-apple-system,BlinkMacSystemFont,Segoe UI,sans-serif;display:flex;align-items:center;justify-content:center;min-height:100vh;margin:0'>\
                <div style='background:#152033;border:1px solid #263854;border-radius:16px;padding:36px 44px;max-width:440px;text-align:center'>\
                <h2 style='margin:0 0 10px'>GitHedgehog Sign-In Incomplete</h2>\
                <p style='color:#94A3B8;font-size:14px;line-height:1.6'>No authorization code was received. Please try signing in again from GitHedgehog.</p>\
                <a href='githedgehog://open' style='display:inline-block;margin-top:18px;padding:10px 20px;border-radius:8px;background:#1D6FE8;color:#fff;text-decoration:none;font-weight:600;font-size:14px'>GitHedgehog 앱으로 돌아가기</a>\
                </div></body></html>";
            let resp = format!(
                "HTTP/1.1 400 Bad Request\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                html.len(),
                html
            );
            let _ = socket.write_all(resp.as_bytes()).await;
            return Err(anyhow!("No authorization code returned"));
        };

        let html = r##"<!doctype html>
<html lang="ko">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1" />
  <title>GitHedgehog — Signed In</title>
  <style>
    * { box-sizing: border-box; }
    body {
      margin: 0;
      min-height: 100vh;
      display: flex;
      align-items: center;
      justify-content: center;
      background: #0F1724;
      color: #F1F5F9;
      font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", "Malgun Gothic", sans-serif;
    }
    .card {
      width: 100%;
      max-width: 440px;
      margin: 24px;
      padding: 36px 32px;
      background: #152033;
      border: 1px solid #263854;
      border-radius: 16px;
      text-align: center;
      box-shadow: 0 20px 50px rgba(0, 0, 0, 0.35);
    }
    .badge {
      width: 56px;
      height: 56px;
      margin: 0 auto 18px;
      border-radius: 14px;
      background: rgba(16, 185, 129, 0.14);
      border: 1px solid rgba(16, 185, 129, 0.35);
      display: flex;
      align-items: center;
      justify-content: center;
    }
    h1 {
      margin: 0 0 8px;
      font-size: 20px;
      font-weight: 700;
      color: #F8FAFC;
    }
    p {
      margin: 0 0 24px;
      font-size: 13.5px;
      line-height: 1.65;
      color: #94A3B8;
    }
    .actions {
      display: flex;
      flex-direction: column;
      gap: 10px;
    }
    .btn-primary {
      display: inline-flex;
      align-items: center;
      justify-content: center;
      width: 100%;
      padding: 12px 18px;
      border-radius: 10px;
      border: none;
      background: #1D6FE8;
      color: #FFFFFF;
      font-size: 14px;
      font-weight: 600;
      text-decoration: none;
      cursor: pointer;
      transition: background 0.15s ease;
    }
    .btn-primary:hover { background: #165CC4; }
    .btn-secondary {
      display: inline-flex;
      align-items: center;
      justify-content: center;
      width: 100%;
      padding: 10px 16px;
      border-radius: 10px;
      border: 1px solid #263854;
      background: #1B2940;
      color: #CBD5E1;
      font-size: 13px;
      font-weight: 500;
      cursor: pointer;
    }
    .btn-secondary:hover { background: #233450; }
    .hint {
      margin-top: 16px;
      font-size: 12px;
      color: #64748B;
    }
  </style>
</head>
<body>
  <div class="card">
    <div class="badge">
      <svg width="28" height="28" viewBox="0 0 24 24" fill="none" stroke="#34D399" stroke-width="2.5" stroke-linecap="round" stroke-linejoin="round">
        <polyline points="20 6 9 17 4 12"></polyline>
      </svg>
    </div>
    <h1>GitHedgehog 로그인 완료</h1>
    <p>
      GitHub 인증이 완료되었습니다.<br />
      아래 버튼을 누르면 <strong>GitHedgehog</strong> 앱으로 바로 이동합니다.<br />
      <span style="font-size:12px;color:#64748B">GitHub sign-in succeeded. Click below to return to GitHedgehog.</span>
    </p>
    <div class="actions">
      <a id="open-app" class="btn-primary" href="githedgehog://auth-complete" onclick="return openApp(event)">
        GitHedgehog 앱으로 이동하기 (Open App)
      </a>
      <button class="btn-secondary" type="button" onclick="window.close()">
        이 탭 닫기 (Close Tab)
      </button>
    </div>
    <div id="status" class="hint">자동으로 앱으로 전환되지 않으면 위 파란 버튼을 눌러 주세요.</div>
  </div>
  <script>
    function triggerFocus() {
      try {
        fetch('/focus', { method: 'POST', keepalive: true }).catch(function () {});
      } catch (_) {}
    }
    function openApp(e) {
      if (e) e.preventDefault();
      triggerFocus();
      window.location.href = 'githedgehog://auth-complete';
      var st = document.getElementById('status');
      if (st) st.textContent = 'GitHedgehog 앱을 앞으로 가져오는 중입니다...';
      return false;
    }
    window.addEventListener('load', function () {
      setTimeout(function () {
        triggerFocus();
        window.location.href = 'githedgehog://auth-complete';
      }, 350);
    });
  </script>
</body>
</html>"##;
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            html.len(),
            html
        );
        let _ = socket.write_all(resp.as_bytes()).await;

        return Ok((auth_code, listener));
    }
}

async fn serve_focus_requests(
    listener: TcpListener,
    on_focus: std::sync::Arc<dyn Fn() + Send + Sync>,
) {
    while let Ok((mut socket, _)) = listener.accept().await {
        let mut buf = [0u8; 1024];
        let Ok(n) = socket.read(&mut buf).await else {
            continue;
        };
        if n == 0 {
            continue;
        }
        let req = String::from_utf8_lossy(&buf[..n]);
        let first_line = req.lines().next().unwrap_or("");
        if first_line.contains("/focus") {
            on_focus();
            let _ = socket
                .write_all(b"HTTP/1.1 204 No Content\r\nAccess-Control-Allow-Origin: *\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await;
        } else {
            let _ = socket
                .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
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
    let expires_in = val
        .get("expires_in")
        .and_then(|v| v.as_i64())
        .unwrap_or(3600);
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
    let provider = user
        .get("app_metadata")
        .and_then(|m| m.get("provider"))
        .and_then(|p| p.as_str())
        .unwrap_or("github")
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
    })
}

fn local_db_path() -> PathBuf {
    AppBackendConfig::data_dir().join("local_db.json")
}

fn load_local_db() -> LocalFallbackDb {
    std::fs::read_to_string(local_db_path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_local_db(db: &LocalFallbackDb) -> anyhow::Result<()> {
    let dir = AppBackendConfig::data_dir();
    std::fs::create_dir_all(&dir)?;
    std::fs::write(local_db_path(), serde_json::to_string_pretty(db)?)?;
    Ok(())
}
