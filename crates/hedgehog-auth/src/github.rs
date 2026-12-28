use anyhow::anyhow;
use serde::{Deserialize, Serialize};
use serde_json::json;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitHubUser {
    pub login: String,
    pub name: Option<String>,
    pub email: Option<String>,
    pub avatar_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitHubRepo {
    pub id: u64,
    pub full_name: String,
    pub name: String,
    pub private: bool,
    pub clone_url: String,
    pub ssh_url: String,
    pub default_branch: String,
    pub description: Option<String>,
    pub updated_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitHubPullRequest {
    pub number: u64,
    pub title: String,
    pub state: String,
    pub html_url: String,
    pub draft: Option<bool>,
    pub user: GitHubActor,
    pub head: GitHubBranchRef,
    pub base: GitHubBranchRef,
    pub body: Option<String>,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitHubActor {
    pub login: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitHubBranchRef {
    #[serde(rename = "ref")]
    pub branch_name: String,
    pub sha: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitHubIssue {
    pub number: u64,
    pub title: String,
    pub state: String,
    pub html_url: String,
    pub user: GitHubActor,
    pub body: Option<String>,
    pub updated_at: String,
    #[serde(default)]
    pub pull_request: Option<serde_json::Value>,
}

/// GitHub Private & Public Repository REST API Client powered by the unified GitHub OAuth token.
pub struct GitHubClient {
    http: std::sync::OnceLock<std::result::Result<reqwest::Client, String>>,
}

impl Default for GitHubClient {
    fn default() -> Self {
        Self::new()
    }
}

impl GitHubClient {
    pub fn new() -> Self {
        Self {
            http: std::sync::OnceLock::new(),
        }
    }

    fn http(&self) -> anyhow::Result<&reqwest::Client> {
        self.http
            .get_or_init(|| {
                reqwest::Client::builder()
                    .user_agent("GitHedgehog/0.1 (Rust GPUI Desktop)")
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

    async fn format_github_error(label: &str, resp: reqwest::Response) -> anyhow::Error {
        let status = resp.status();
        let remaining = resp
            .headers()
            .get("x-ratelimit-remaining")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let retry_after = resp
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let sso_header = resp
            .headers()
            .get("x-github-sso")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let body = resp.text().await.unwrap_or_default();
        let detail = serde_json::from_str::<serde_json::Value>(&body)
            .ok()
            .and_then(|v| v.get("message").and_then(|m| m.as_str()).map(str::to_string))
            .filter(|m| !m.is_empty())
            .unwrap_or_else(|| body.trim().chars().take(200).collect());

        if let Some(sso) = sso_header {
            return anyhow!("{label} ({status}): SAML SSO authorization required ({sso})");
        }
        if status.as_u16() == 429 || remaining.as_deref() == Some("0") {
            let wait = retry_after
                .map(|r| format!("; retry after {r}s"))
                .unwrap_or_default();
            return anyhow!("{label} ({status}): GitHub API rate limit exceeded{wait}");
        }
        if detail.is_empty() {
            anyhow!("{label} failed ({status})")
        } else {
            anyhow!("{label} failed ({status}): {detail}")
        }
    }

    async fn fetch_paginated<T: serde::de::DeserializeOwned>(
        &self,
        label: &str,
        token: &str,
        first_url: url::Url,
        max_pages: usize,
    ) -> anyhow::Result<Vec<T>> {
        let mut all = Vec::new();
        let mut next_url = Some(first_url);
        for _ in 0..max_pages {
            let Some(url) = next_url.take() else {
                break;
            };
            let resp = self
                .http()?
                .get(url)
                .bearer_auth(token)
                .header("Accept", "application/vnd.github+json")
                .send()
                .await?;
            if !resp.status().is_success() {
                return Err(Self::format_github_error(label, resp).await);
            }
            next_url = parse_next_link(
                resp.headers()
                    .get(reqwest::header::LINK)
                    .and_then(|v| v.to_str().ok()),
            );
            let mut page: Vec<T> = resp.json().await?;
            if page.is_empty() {
                break;
            }
            all.append(&mut page);
        }
        Ok(all)
    }

    fn repo_api_url(
        owner: &str,
        repo: &str,
        segments: &[&str],
        query: &[(&str, &str)],
    ) -> anyhow::Result<url::Url> {
        let mut url = url::Url::parse("https://api.github.com")?;
        {
            let mut path = url
                .path_segments_mut()
                .map_err(|_| anyhow!("Invalid GitHub API base URL"))?;
            path.push("repos").push(owner).push(repo);
            for seg in segments {
                path.push(seg);
            }
        }
        if !query.is_empty() {
            let mut pairs = url.query_pairs_mut();
            for (k, v) in query {
                pairs.append_pair(k, v);
            }
        }
        Ok(url)
    }

    pub async fn get_authenticated_user(&self, token: &str) -> anyhow::Result<GitHubUser> {
        let resp = self
            .http()?
            .get("https://api.github.com/user")
            .bearer_auth(token)
            .header("Accept", "application/vnd.github+json")
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(Self::format_github_error("GitHub /user", resp).await);
        }
        Ok(resp.json().await?)
    }

    /// Lists accessible repositories including **private** repositories across up to 5 pages (500 repos).
    pub async fn list_repositories(&self, token: &str) -> anyhow::Result<Vec<GitHubRepo>> {
        let url = url::Url::parse(
            "https://api.github.com/user/repos?visibility=all&affiliation=owner,collaborator,organization_member&sort=updated&per_page=100",
        )?;
        self.fetch_paginated("GitHub list_repositories", token, url, 5)
            .await
    }

    pub async fn list_pull_requests(
        &self,
        token: &str,
        owner: &str,
        repo: &str,
    ) -> anyhow::Result<Vec<GitHubPullRequest>> {
        let url = Self::repo_api_url(owner, repo, &["pulls"], &[("state", "open"), ("per_page", "50")])?;
        self.fetch_paginated("GitHub list_pull_requests", token, url, 4)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn create_pull_request(
        &self,
        token: &str,
        owner: &str,
        repo: &str,
        title: &str,
        body: &str,
        head: &str,
        base: &str,
    ) -> anyhow::Result<GitHubPullRequest> {
        let url = Self::repo_api_url(owner, repo, &["pulls"], &[])?;
        let resp = self
            .http()?
            .post(url)
            .bearer_auth(token)
            .header("Accept", "application/vnd.github+json")
            .json(&json!({
                "title": title,
                "body": body,
                "head": head,
                "base": base,
            }))
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(Self::format_github_error("Failed to create PR", resp).await);
        }
        Ok(resp.json().await?)
    }

    pub async fn merge_pull_request(
        &self,
        token: &str,
        owner: &str,
        repo: &str,
        pr_number: u64,
        merge_method: &str,
    ) -> anyhow::Result<()> {
        let pr_str = pr_number.to_string();
        let url = Self::repo_api_url(owner, repo, &["pulls", &pr_str, "merge"], &[])?;
        let resp = self
            .http()?
            .put(url)
            .bearer_auth(token)
            .header("Accept", "application/vnd.github+json")
            .json(&json!({ "merge_method": merge_method }))
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(Self::format_github_error(&format!("Failed to merge PR #{pr_number}"), resp).await);
        }
        Ok(())
    }

    /// Lists open issues (excluding PRs) with pagination so PR-heavy repos still return real issues.
    pub async fn list_issues(
        &self,
        token: &str,
        owner: &str,
        repo: &str,
    ) -> anyhow::Result<Vec<GitHubIssue>> {
        let url = Self::repo_api_url(
            owner,
            repo,
            &["issues"],
            &[("state", "open"), ("per_page", "100")],
        )?;
        let all: Vec<GitHubIssue> = self.fetch_paginated("GitHub list_issues", token, url, 5).await?;
        Ok(all.into_iter().filter(|i| i.pull_request.is_none()).collect())
    }
}

fn parse_next_link(link_header: Option<&str>) -> Option<url::Url> {
    let header = link_header?;
    let mut rest = header;
    while let Some(lt) = rest.find('<') {
        rest = &rest[lt + 1..];
        let gt = rest.find('>')?;
        let url_str = rest[..gt].trim();
        rest = &rest[gt + 1..];

        // Scan parameters up to the next unquoted comma (RFC 8288).
        let mut in_quotes = false;
        let mut escaped = false;
        let mut split_at = rest.len();
        for (idx, ch) in rest.char_indices() {
            if escaped {
                escaped = false;
                continue;
            }
            match ch {
                '\\' if in_quotes => escaped = true,
                '"' => in_quotes = !in_quotes,
                ',' if !in_quotes => {
                    split_at = idx;
                    break;
                }
                _ => {}
            }
        }
        let params = &rest[..split_at];
        rest = if split_at < rest.len() {
            &rest[split_at + 1..]
        } else {
            ""
        };

        let is_next = params.split(';').any(|p| {
            let p = p.trim();
            p.eq_ignore_ascii_case("rel=\"next\"") || p.eq_ignore_ascii_case("rel=next")
        });
        if is_next
            && let Ok(parsed) = url::Url::parse(url_str)
            && parsed.scheme() == "https"
            && parsed.port().is_none()
            && parsed.username().is_empty()
            && parsed.password().is_none()
            && parsed
                .host_str()
                .is_some_and(|h| h.eq_ignore_ascii_case("api.github.com"))
        {
            return Some(parsed);
        }
    }
    None
}

/// Extracts `(owner, repo)` from HTTPS or SSH GitHub remote URLs.
pub fn parse_github_owner_repo(remote_url: &str) -> Option<(String, String)> {
    let trimmed = remote_url.trim().trim_end_matches('/');
    let stripped = trimmed.strip_suffix(".git").unwrap_or(trimmed);
    if let Some((prefix, rest)) = stripped.split_once(':')
        && prefix.eq_ignore_ascii_case("git@github.com")
    {
        let mut parts = rest.trim_start_matches('/').split('/');
        let o = parts.next()?.trim();
        let r = parts.next()?.trim();
        if parts.next().is_some() || o.is_empty() || r.is_empty() {
            return None;
        }
        return Some((o.to_string(), r.to_string()));
    }
    if let Ok(url) = url::Url::parse(stripped)
        && url
            .host_str()
            .is_some_and(|h| h.eq_ignore_ascii_case("github.com"))
    {
        let segs: Vec<&str> = url.path_segments()?.filter(|s| !s.is_empty()).collect();
        if segs.len() == 2 {
            let o = segs[0];
            let r = segs[1].strip_suffix(".git").unwrap_or(segs[1]);
            if !o.is_empty() && !r.is_empty() {
                return Some((o.to_string(), r.to_string()));
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_next_link_requires_https_and_handles_commas() {
        assert_eq!(
            parse_next_link(Some(r#"<http://api.github.com/user/repos?page=2>; rel="next""#)),
            None
        );
        assert_eq!(
            parse_next_link(Some(
                r#"<https://evil.example.com/user/repos?page=2>; rel="next""#
            )),
            None
        );
        let ok = parse_next_link(Some(
            r#"<https://api.github.com/user/repos?affiliation=owner,collaborator&page=2>; rel="next", <https://api.github.com/user/repos?page=5>; rel="last""#,
        ));
        assert_eq!(
            ok.as_ref().map(|u| u.as_str()),
            Some("https://api.github.com/user/repos?affiliation=owner,collaborator&page=2")
        );
    }
}
