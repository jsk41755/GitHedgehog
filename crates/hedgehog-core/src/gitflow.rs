use crate::error::Result;
use crate::git_exec::GitEngine;
use crate::models::GitFlowConfig;

/// Native GitFlow implementation (does not require external `git-flow` plugin).
pub struct GitFlow;

impl GitFlow {
    pub fn init(engine: &GitEngine, cfg: &GitFlowConfig) -> Result<()> {
        engine.run_git(&["config", "gitflow.branch.master", &cfg.master_branch])?;
        engine.run_git(&["config", "gitflow.branch.develop", &cfg.develop_branch])?;
        engine.run_git(&["config", "gitflow.prefix.feature", &cfg.feature_prefix])?;
        engine.run_git(&["config", "gitflow.prefix.release", &cfg.release_prefix])?;
        engine.run_git(&["config", "gitflow.prefix.hotfix", &cfg.hotfix_prefix])?;
        engine.run_git(&["config", "gitflow.prefix.versiontag", &cfg.version_tag_prefix])?;

        // Ensure develop branch exists
        let develop_ref = format!("refs/heads/{}", cfg.develop_branch);
        if engine
            .run_git(&["show-ref", "--verify", "--quiet", &develop_ref])
            .is_err()
        {
            engine.create_branch(&cfg.develop_branch, None, true)?;
        }
        Ok(())
    }

    pub fn read_config(engine: &GitEngine) -> GitFlowConfig {
        let mut cfg = GitFlowConfig::default();
        if let Ok(out) = engine.run_git(&["config", "--get-regexp", "^gitflow\\."]) {
            for line in out.lines() {
                if let Some((key, val)) = line.split_once(' ') {
                    let v = val.trim();
                    match key {
                        "gitflow.branch.master" if !v.is_empty() => cfg.master_branch = v.to_string(),
                        "gitflow.branch.develop" if !v.is_empty() => cfg.develop_branch = v.to_string(),
                        "gitflow.prefix.feature" => cfg.feature_prefix = v.to_string(),
                        "gitflow.prefix.release" => cfg.release_prefix = v.to_string(),
                        "gitflow.prefix.hotfix" => cfg.hotfix_prefix = v.to_string(),
                        "gitflow.prefix.versiontag" => cfg.version_tag_prefix = v.to_string(),
                        _ => {}
                    }
                }
            }
        }
        cfg
    }

    pub fn start_feature(engine: &GitEngine, name: &str) -> Result<String> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(crate::HedgehogError::InvalidOperation(
                "Feature name cannot be empty".into(),
            ));
        }
        let cfg = Self::read_config(engine);
        let branch = format!("{}{}", cfg.feature_prefix, trimmed);
        engine.create_branch(&branch, Some(&cfg.develop_branch), true)?;
        Ok(branch)
    }

    pub fn finish_feature(engine: &GitEngine, name: &str, delete_branch: bool) -> Result<()> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(crate::HedgehogError::InvalidOperation(
                "Feature name cannot be empty".into(),
            ));
        }
        let cfg = Self::read_config(engine);
        let branch = if trimmed.starts_with(&cfg.feature_prefix) {
            trimmed.to_string()
        } else {
            format!("{}{}", cfg.feature_prefix, trimmed)
        };
        engine.checkout(&cfg.develop_branch)?;
        engine.merge(&branch, true)?;
        if delete_branch {
            engine.delete_branch(&branch, false)?;
        }
        Ok(())
    }

    pub fn start_release(engine: &GitEngine, version: &str) -> Result<String> {
        let trimmed = version.trim();
        if trimmed.is_empty() {
            return Err(crate::HedgehogError::InvalidOperation(
                "Release version cannot be empty".into(),
            ));
        }
        let cfg = Self::read_config(engine);
        let branch = format!("{}{}", cfg.release_prefix, trimmed);
        engine.create_branch(&branch, Some(&cfg.develop_branch), true)?;
        Ok(branch)
    }

    pub fn finish_release(engine: &GitEngine, version: &str) -> Result<()> {
        let cfg = Self::read_config(engine);
        let clean = version
            .trim()
            .strip_prefix(&cfg.release_prefix)
            .unwrap_or(version.trim())
            .trim();
        if clean.is_empty() {
            return Err(crate::HedgehogError::InvalidOperation(
                "Release version cannot be empty".into(),
            ));
        }
        let branch = format!("{}{}", cfg.release_prefix, clean);
        let tag = format!("{}{}", cfg.version_tag_prefix, clean);

        engine.checkout(&cfg.master_branch)?;
        engine.merge(&branch, true)?;
        engine.create_tag(&tag, "HEAD", Some(&format!("Release {tag}")))?;
        engine.checkout(&cfg.develop_branch)?;
        engine.merge(&branch, true)?;
        engine.delete_branch(&branch, false)?;
        Ok(())
    }

    pub fn start_hotfix(engine: &GitEngine, version: &str) -> Result<String> {
        let trimmed = version.trim();
        if trimmed.is_empty() {
            return Err(crate::HedgehogError::InvalidOperation(
                "Hotfix version cannot be empty".into(),
            ));
        }
        let cfg = Self::read_config(engine);
        let branch = format!("{}{}", cfg.hotfix_prefix, trimmed);
        engine.create_branch(&branch, Some(&cfg.master_branch), true)?;
        Ok(branch)
    }

    pub fn finish_hotfix(engine: &GitEngine, version: &str) -> Result<()> {
        let cfg = Self::read_config(engine);
        let clean = version
            .trim()
            .strip_prefix(&cfg.hotfix_prefix)
            .unwrap_or(version.trim())
            .trim();
        if clean.is_empty() {
            return Err(crate::HedgehogError::InvalidOperation(
                "Hotfix version cannot be empty".into(),
            ));
        }
        let branch = format!("{}{}", cfg.hotfix_prefix, clean);
        let tag = format!("{}{}", cfg.version_tag_prefix, clean);

        engine.checkout(&cfg.master_branch)?;
        engine.merge(&branch, true)?;
        engine.create_tag(&tag, "HEAD", Some(&format!("Hotfix {tag}")))?;
        engine.checkout(&cfg.develop_branch)?;
        engine.merge(&branch, true)?;
        engine.delete_branch(&branch, false)?;
        Ok(())
    }
}
