use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProviderKind {
    GitHub,
    GitLab,
    Bitbucket,
    Jira,
    Trello,
}

impl ProviderKind {
    pub fn label(&self) -> &'static str {
        match self {
            Self::GitHub => "GitHub",
            Self::GitLab => "GitLab",
            Self::Bitbucket => "Bitbucket",
            Self::Jira => "Jira",
            Self::Trello => "Trello",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LaunchpadItem {
    pub id: String,
    pub provider: ProviderKind,
    pub is_pr: bool,
    pub repo_full_name: String,
    pub number: String,
    pub title: String,
    pub author: String,
    pub status: String,
    pub head_branch: Option<String>,
    pub base_branch: Option<String>,
    pub web_url: String,
    pub updated_at: String,
}

impl LaunchpadItem {
    /// Suggests a clean branch name from an Issue (e.g. `issue/42-fix-login-crash`).
    pub fn suggested_branch_name(&self) -> String {
        let slug: String = self
            .title
            .to_lowercase()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        let compact: String = slug
            .split('-')
            .filter(|s| !s.is_empty())
            .take(5)
            .collect::<Vec<_>>()
            .join("-");
        format!("issue/{}-{}", self.number.trim_start_matches('#'), compact)
    }
}
