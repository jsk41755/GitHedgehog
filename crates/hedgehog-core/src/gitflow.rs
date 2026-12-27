use crate::error::{HedgehogError, Result};
use crate::git_exec::GitEngine;
use crate::models::{GitFlowConfig, RepoState};

/// Native GitFlow implementation (does not require external `git-flow` plugin).
pub struct GitFlow;

fn branch_exists(engine: &GitEngine, name: &str) -> bool {
    engine
        .run_git(&["show-ref", "--verify", "--quiet", &format!("refs/heads/{name}")])
        .is_ok()
}

fn tag_exists(engine: &GitEngine, name: &str) -> bool {
    engine
        .run_git(&["show-ref", "--verify", "--quiet", &format!("refs/tags/{name}")])
        .is_ok()
}

fn ensure_clean_worktree(engine: &GitEngine) -> Result<()> {
    if engine.detect_repo_state() != RepoState::Clean {
        return Err(HedgehogError::InvalidOperation(
            "Finish or abort the current Git operation first".into(),
        ));
    }
    let status = engine.working_tree_status()?;
    if status.total_changes() > 0 {
        return Err(HedgehogError::InvalidOperation(
            "Commit or stash your working tree changes before finishing a GitFlow branch".into(),
        ));
    }
    Ok(())
}

fn strip_prefix_trimmed<'a>(input: &'a str, prefix: &str) -> &'a str {
    let trimmed = input.trim();
    if !prefix.is_empty()
        && let Some(rest) = trimmed.strip_prefix(prefix)
    {
        return rest.trim();
    }
    trimmed
}

impl GitFlow {
    pub fn init(engine: &GitEngine, cfg: &GitFlowConfig) -> Result<()> {
        if engine.detect_repo_state() != RepoState::Clean {
            return Err(HedgehogError::InvalidOperation(
                "Finish the current Git operation before initializing GitFlow".into(),
            ));
        }

        // Resolve production branch BEFORE persisting any gitflow.* config keys.
        let effective_master = if branch_exists(engine, &cfg.master_branch) {
            cfg.master_branch.clone()
        } else if cfg.master_branch == "main" && branch_exists(engine, "master") {
            "master".to_string()
        } else if cfg.master_branch == "master" && branch_exists(engine, "main") {
            "main".to_string()
        } else {
            return Err(HedgehogError::InvalidOperation(format!(
                "Production branch '{}' does not exist (create an initial commit first)",
                cfg.master_branch
            )));
        };

        // Ensure develop branch exists from the production branch before writing config,
        // so failures never leave half-initialized gitflow.* config behind.
        if !branch_exists(engine, &cfg.develop_branch) {
            engine.create_branch(&cfg.develop_branch, Some(&effective_master), true)?;
        }

        engine.run_git(&["config", "--local", "gitflow.branch.master", &effective_master])?;
        engine.run_git(&["config", "--local", "gitflow.branch.develop", &cfg.develop_branch])?;
        engine.run_git(&["config", "--local", "gitflow.prefix.feature", &cfg.feature_prefix])?;
        engine.run_git(&["config", "--local", "gitflow.prefix.release", &cfg.release_prefix])?;
        engine.run_git(&["config", "--local", "gitflow.prefix.hotfix", &cfg.hotfix_prefix])?;
        engine.run_git(&[
            "config",
            "--local",
            "gitflow.prefix.versiontag",
            &cfg.version_tag_prefix,
        ])?;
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
        let cfg = Self::read_config(engine);
        let clean = strip_prefix_trimmed(name, &cfg.feature_prefix);
        if clean.is_empty() {
            return Err(HedgehogError::InvalidOperation(
                "Feature name cannot be empty".into(),
            ));
        }
        if !branch_exists(engine, &cfg.develop_branch) {
            return Err(HedgehogError::InvalidOperation(format!(
                "Develop branch '{}' does not exist",
                cfg.develop_branch
            )));
        }
        let branch = format!("{}{}", cfg.feature_prefix, clean);
        engine.create_branch(&branch, Some(&cfg.develop_branch), true)?;
        Ok(branch)
    }

    pub fn finish_feature(engine: &GitEngine, name: &str, delete_branch: bool) -> Result<()> {
        ensure_clean_worktree(engine)?;
        let cfg = Self::read_config(engine);
        let clean = strip_prefix_trimmed(name, &cfg.feature_prefix);
        if clean.is_empty() {
            return Err(HedgehogError::InvalidOperation(
                "Feature name cannot be empty".into(),
            ));
        }
        let branch = format!("{}{}", cfg.feature_prefix, clean);
        if !branch_exists(engine, &branch) {
            return Err(HedgehogError::InvalidOperation(format!(
                "Feature branch '{branch}' does not exist"
            )));
        }
        if !branch_exists(engine, &cfg.develop_branch) {
            return Err(HedgehogError::InvalidOperation(format!(
                "Develop branch '{}' does not exist",
                cfg.develop_branch
            )));
        }
        engine.checkout(&cfg.develop_branch)?;
        engine.merge(&branch, true)?;
        if delete_branch {
            engine.delete_branch(&branch, false)?;
        }
        Ok(())
    }

    pub fn start_release(engine: &GitEngine, version: &str) -> Result<String> {
        let cfg = Self::read_config(engine);
        let clean = strip_prefix_trimmed(version, &cfg.release_prefix);
        if clean.is_empty() {
            return Err(HedgehogError::InvalidOperation(
                "Release version cannot be empty".into(),
            ));
        }
        if !branch_exists(engine, &cfg.develop_branch) {
            return Err(HedgehogError::InvalidOperation(format!(
                "Develop branch '{}' does not exist",
                cfg.develop_branch
            )));
        }
        let branch = format!("{}{}", cfg.release_prefix, clean);
        engine.create_branch(&branch, Some(&cfg.develop_branch), true)?;
        Ok(branch)
    }

    pub fn finish_release(engine: &GitEngine, version: &str) -> Result<()> {
        ensure_clean_worktree(engine)?;
        let cfg = Self::read_config(engine);
        let clean = strip_prefix_trimmed(version, &cfg.release_prefix);
        if clean.is_empty() {
            return Err(HedgehogError::InvalidOperation(
                "Release version cannot be empty".into(),
            ));
        }
        let branch = format!("{}{}", cfg.release_prefix, clean);
        let tag = format!("{}{}", cfg.version_tag_prefix, clean);
        if !branch_exists(engine, &branch) {
            return Err(HedgehogError::InvalidOperation(format!(
                "Release branch '{branch}' does not exist"
            )));
        }
        if !branch_exists(engine, &cfg.master_branch) || !branch_exists(engine, &cfg.develop_branch) {
            return Err(HedgehogError::InvalidOperation(format!(
                "Branches '{}' and '{}' must both exist",
                cfg.master_branch, cfg.develop_branch
            )));
        }
        if tag_exists(engine, &tag) {
            return Err(HedgehogError::InvalidOperation(format!(
                "Tag '{tag}' already exists"
            )));
        }

        engine.checkout(&cfg.master_branch)?;
        engine.merge(&branch, true)?;
        engine.create_tag(&tag, "HEAD", Some(&format!("Release {tag}")))?;
        engine.checkout(&cfg.develop_branch)?;
        engine.merge(&branch, true)?;
        engine.delete_branch(&branch, false)?;
        Ok(())
    }

    pub fn start_hotfix(engine: &GitEngine, version: &str) -> Result<String> {
        let cfg = Self::read_config(engine);
        let clean = strip_prefix_trimmed(version, &cfg.hotfix_prefix);
        if clean.is_empty() {
            return Err(HedgehogError::InvalidOperation(
                "Hotfix version cannot be empty".into(),
            ));
        }
        if !branch_exists(engine, &cfg.master_branch) {
            return Err(HedgehogError::InvalidOperation(format!(
                "Production branch '{}' does not exist",
                cfg.master_branch
            )));
        }
        let branch = format!("{}{}", cfg.hotfix_prefix, clean);
        engine.create_branch(&branch, Some(&cfg.master_branch), true)?;
        Ok(branch)
    }

    pub fn finish_hotfix(engine: &GitEngine, version: &str) -> Result<()> {
        ensure_clean_worktree(engine)?;
        let cfg = Self::read_config(engine);
        let clean = strip_prefix_trimmed(version, &cfg.hotfix_prefix);
        if clean.is_empty() {
            return Err(HedgehogError::InvalidOperation(
                "Hotfix version cannot be empty".into(),
            ));
        }
        let branch = format!("{}{}", cfg.hotfix_prefix, clean);
        let tag = format!("{}{}", cfg.version_tag_prefix, clean);
        if !branch_exists(engine, &branch) {
            return Err(HedgehogError::InvalidOperation(format!(
                "Hotfix branch '{branch}' does not exist"
            )));
        }
        if !branch_exists(engine, &cfg.master_branch) || !branch_exists(engine, &cfg.develop_branch) {
            return Err(HedgehogError::InvalidOperation(format!(
                "Branches '{}' and '{}' must both exist",
                cfg.master_branch, cfg.develop_branch
            )));
        }
        if tag_exists(engine, &tag) {
            return Err(HedgehogError::InvalidOperation(format!(
                "Tag '{tag}' already exists"
            )));
        }

        engine.checkout(&cfg.master_branch)?;
        engine.merge(&branch, true)?;
        engine.create_tag(&tag, "HEAD", Some(&format!("Hotfix {tag}")))?;
        engine.checkout(&cfg.develop_branch)?;
        engine.merge(&branch, true)?;
        engine.delete_branch(&branch, false)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn init_does_not_write_config_on_unborn_repo_and_finish_checks_preconditions() {
        let dir = std::env::temp_dir().join(format!("hedgehog_gf_{}", uuid::Uuid::new_v4()));
        let engine = GitEngine::init_repo(&dir, "main").unwrap();
        engine.run_git(&["config", "user.name", "Hedgehog CI"]).unwrap();
        engine
            .run_git(&["config", "user.email", "ci@git-hedgehog.app"])
            .unwrap();
        engine.run_git(&["config", "commit.gpgSign", "false"]).unwrap();

        // Unborn repo has no main branch yet -> init fails without writing gitflow.* config
        assert!(GitFlow::init(&engine, &GitFlowConfig::default()).is_err());
        assert!(!engine.summary().unwrap().gitflow_initialized);

        std::fs::write(dir.join("README.md"), "init\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("initial", false, false).unwrap();

        GitFlow::init(&engine, &GitFlowConfig::default()).unwrap();
        assert!(engine.summary().unwrap().gitflow_initialized);

        // Prefix stripping works in start_feature too
        let br = GitFlow::start_feature(&engine, "feature/auth").unwrap();
        assert_eq!(br, "feature/auth");

        // Dirty worktree blocks finish_feature before any checkout
        std::fs::write(dir.join("dirty.txt"), "wip\n").unwrap();
        assert!(GitFlow::finish_feature(&engine, "auth", true).is_err());
        assert_eq!(
            engine.summary().unwrap().head_branch.as_deref(),
            Some("feature/auth")
        );

        engine.stage_all().unwrap();
        engine.commit("add auth", false, false).unwrap();
        GitFlow::finish_feature(&engine, "auth", true).unwrap();
        assert_eq!(engine.summary().unwrap().head_branch.as_deref(), Some("develop"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
