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
    http: reqwest::Client,
}

impl Default for GitHubClient {
    fn default() -> Self {
        Self::new()
    }
}

impl GitHubClient {
    pub fn new() -> Self {
        let http = reqwest::Client::builder()
            .user_agent("GitHedgehog/0.1 (Rust GPUI Desktop)")
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self { http }
    }

    pub async fn get_authenticated_user(&self, token: &str) -> anyhow::Result<GitHubUser> {
        let resp = self
            .http
            .get("https://api.github.com/user")
            .bearer_auth(token)
            .header("Accept", "application/vnd.github+json")
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(anyhow!("GitHub /user failed: {}", resp.status()));
        }
        Ok(resp.json().await?)
    }

    /// Lists all accessible repositories including **private** repositories.
    pub async fn list_repositories(&self, token: &str) -> anyhow::Result<Vec<GitHubRepo>> {
        let resp = self
            .http
            .get("https://api.github.com/user/repos?visibility=all&affiliation=owner,collaborator,organization_member&sort=updated&per_page=100")
            .bearer_auth(token)
            .header("Accept", "application/vnd.github+json")
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(anyhow!("GitHub list_repositories failed: {}", resp.status()));
        }
        Ok(resp.json().await?)
    }

    pub async fn list_pull_requests(
        &self,
        token: &str,
        owner: &str,
        repo: &str,
    ) -> anyhow::Result<Vec<GitHubPullRequest>> {
        let url = format!("https://api.github.com/repos/{owner}/{repo}/pulls?state=open&per_page=50");
        let resp = self
            .http
            .get(&url)
            .bearer_auth(token)
            .header("Accept", "application/vnd.github+json")
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(anyhow!("GitHub list_pull_requests failed: {}", resp.status()));
        }
        Ok(resp.json().await?)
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
        let url = format!("https://api.github.com/repos/{owner}/{repo}/pulls");
        let resp = self
            .http
            .post(&url)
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
            let txt = resp.text().await.unwrap_or_default();
            return Err(anyhow!("Failed to create PR: {txt}"));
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
        let url = format!("https://api.github.com/repos/{owner}/{repo}/pulls/{pr_number}/merge");
        let resp = self
            .http
            .put(&url)
            .bearer_auth(token)
            .header("Accept", "application/vnd.github+json")
            .json(&json!({ "merge_method": merge_method }))
            .send()
            .await?;
        if !resp.status().is_success() {
            let txt = resp.text().await.unwrap_or_default();
            return Err(anyhow!("Failed to merge PR #{pr_number}: {txt}"));
        }
        Ok(())
    }

    pub async fn list_issues(
        &self,
        token: &str,
        owner: &str,
        repo: &str,
    ) -> anyhow::Result<Vec<GitHubIssue>> {
        let url = format!("https://api.github.com/repos/{owner}/{repo}/issues?state=open&per_page=50");
        let resp = self
            .http
            .get(&url)
            .bearer_auth(token)
            .header("Accept", "application/vnd.github+json")
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(anyhow!("GitHub list_issues failed: {}", resp.status()));
        }
        let all: Vec<GitHubIssue> = resp.json().await?;
        Ok(all.into_iter().filter(|i| i.pull_request.is_none()).collect())
    }
}

/// Extracts `(owner, repo)` from HTTPS or SSH GitHub remote URLs.
pub fn parse_github_owner_repo(remote_url: &str) -> Option<(String, String)> {
    let trimmed = remote_url.trim().trim_end_matches(".git");
    if let Some(rest) = trimmed.strip_prefix("git@github.com:") {
        let (o, r) = rest.split_once('/')?;
        return Some((o.to_string(), r.to_string()));
    }
    if let Ok(url) = url::Url::parse(trimmed)
        && url
            .host_str()
            .is_some_and(|h| h.eq_ignore_ascii_case("github.com"))
    {
        let mut segs = url.path_segments()?;
        let o = segs.next()?.to_string();
        let r = segs.next()?.to_string();
        if !o.is_empty() && !r.is_empty() {
            return Some((o, r));
        }
    }
    None
}
