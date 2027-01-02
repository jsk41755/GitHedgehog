use crate::error::{HedgehogError, Result};
use crate::git_cmd::GitExecProfile;
use crate::git_exec::GitEngine;
use crate::models::{GitFlowConfig, RepoState};
use crate::txn::GitConfigTxn;

/// Native GitFlow implementation (does not require external `git-flow` plugin).
pub struct GitFlow;

/// Result of finishing a GitFlow branch, distinguishing merge/tag success from optional
/// branch-deletion cleanup errors (e.g. when the branch is checked out in a linked worktree).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitFlowFinishOutcome {
    pub branch: String,
    pub tag: Option<String>,
    pub branch_deleted: bool,
    pub cleanup_warning: Option<String>,
}

fn branch_exists(engine: &GitEngine, name: &str) -> Result<bool> {
    engine
        .git_cmd()
        .args(["show-ref", "--verify", "--quiet", &format!("refs/heads/{name}")])
        .run_bool_exit0_or_1()
}

fn tag_exists(engine: &GitEngine, name: &str) -> Result<bool> {
    engine
        .git_cmd()
        .args(["show-ref", "--verify", "--quiet", &format!("refs/tags/{name}")])
        .run_bool_exit0_or_1()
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
        let effective_master = if branch_exists(engine, &cfg.master_branch)? {
            cfg.master_branch.clone()
        } else if cfg.master_branch == "main" && branch_exists(engine, "master")? {
            "master".to_string()
        } else if cfg.master_branch == "master" && branch_exists(engine, "main")? {
            "main".to_string()
        } else {
            return Err(HedgehogError::InvalidOperation(format!(
                "Production branch '{}' does not exist (create an initial commit first)",
                cfg.master_branch
            )));
        };

        // Write `gitflow.*` config inside an uncommitted `GitConfigTxn` FIRST so if any config key
        // fails, `develop` is never created; and if creating/checking out `develop` fails, dropping
        // `txn` automatically rolls back all 6 config keys!
        let mut txn = GitConfigTxn::begin(engine);
        txn.set_local("gitflow.branch.master", &effective_master)?;
        txn.set_local("gitflow.branch.develop", &cfg.develop_branch)?;
        txn.set_local("gitflow.prefix.feature", &cfg.feature_prefix)?;
        txn.set_local("gitflow.prefix.release", &cfg.release_prefix)?;
        txn.set_local("gitflow.prefix.hotfix", &cfg.hotfix_prefix)?;
        txn.set_local("gitflow.prefix.versiontag", &cfg.version_tag_prefix)?;

        if !branch_exists(engine, &cfg.develop_branch)? {
            let master_ref = format!("refs/heads/{effective_master}");
            engine.create_branch(&cfg.develop_branch, Some(&master_ref), true)?;
        }

        txn.commit();
        Ok(())
    }

    pub fn read_config(engine: &GitEngine) -> GitFlowConfig {
        Self::read_config_checked(engine).unwrap_or_default()
    }

    fn read_config_checked(engine: &GitEngine) -> Result<GitFlowConfig> {
        let mut cfg = GitFlowConfig::default();
        if let Some(raw) = engine
            .git_cmd()
            .profile(GitExecProfile::RawConfig)
            .args(["config", "--null", "--get-regexp", "^gitflow\\."])
            .run_optional_exit0_or_1()?
        {
            for rec in raw.split('\0').filter(|r| !r.is_empty()) {
                let (key, val) = match rec.split_once('\n') {
                    Some((k, v)) => (k, v.trim()),
                    // Match `GitEngine::read_repo_config`: valueless keys treat prefix as `""`.
                    None => (rec, ""),
                };
                match key {
                    "gitflow.branch.master" => {
                        if val.is_empty() {
                            cfg.master_branch = GitFlowConfig::default().master_branch;
                        } else {
                            cfg.master_branch = val.to_string();
                        }
                    }
                    "gitflow.branch.develop" => {
                        if val.is_empty() {
                            cfg.develop_branch = GitFlowConfig::default().develop_branch;
                        } else {
                            cfg.develop_branch = val.to_string();
                        }
                    }
                    "gitflow.prefix.feature" => cfg.feature_prefix = val.to_string(),
                    "gitflow.prefix.release" => cfg.release_prefix = val.to_string(),
                    "gitflow.prefix.hotfix" => cfg.hotfix_prefix = val.to_string(),
                    "gitflow.prefix.versiontag" => cfg.version_tag_prefix = val.to_string(),
                    _ => {}
                }
            }
        }
        Ok(cfg)
    }

    pub fn start_feature(engine: &GitEngine, name: &str) -> Result<String> {
        if engine.detect_repo_state() != RepoState::Clean {
            return Err(HedgehogError::InvalidOperation(
                "Finish or abort the current Git operation first".into(),
            ));
        }
        let cfg = Self::read_config_checked(engine)?;
        let clean = strip_prefix_trimmed(name, &cfg.feature_prefix);
        if clean.is_empty() {
            return Err(HedgehogError::InvalidOperation(
                "Feature name cannot be empty".into(),
            ));
        }
        if !branch_exists(engine, &cfg.develop_branch)? {
            return Err(HedgehogError::InvalidOperation(format!(
                "Develop branch '{}' does not exist",
                cfg.develop_branch
            )));
        }
        let branch = format!("{}{}", cfg.feature_prefix, clean);
        let develop_ref = format!("refs/heads/{}", cfg.develop_branch);
        engine.create_branch(&branch, Some(&develop_ref), true)?;
        Ok(branch)
    }

    pub fn finish_feature(
        engine: &GitEngine,
        name: &str,
        delete_branch: bool,
    ) -> Result<GitFlowFinishOutcome> {
        ensure_clean_worktree(engine)?;
        let cfg = Self::read_config_checked(engine)?;
        let clean = strip_prefix_trimmed(name, &cfg.feature_prefix);
        if clean.is_empty() {
            return Err(HedgehogError::InvalidOperation(
                "Feature name cannot be empty".into(),
            ));
        }
        let branch = format!("{}{}", cfg.feature_prefix, clean);
        if !branch_exists(engine, &branch)? {
            return Err(HedgehogError::InvalidOperation(format!(
                "Feature branch '{branch}' does not exist"
            )));
        }
        if !branch_exists(engine, &cfg.develop_branch)? {
            return Err(HedgehogError::InvalidOperation(format!(
                "Develop branch '{}' does not exist",
                cfg.develop_branch
            )));
        }
        engine.checkout(&cfg.develop_branch)?;
        engine.merge(&format!("refs/heads/{branch}"), true)?;
        let _ = verify_completed_gitflow_merge(engine, &branch, &cfg.develop_branch)?;
        let (branch_deleted, cleanup_warning) = if delete_branch {
            match engine.delete_branch(&branch, false) {
                Ok(()) => (true, None),
                Err(e) => (
                    false,
                    Some(format!(
                        "Merged '{branch}' into '{}', but could not delete branch '{branch}': {e}",
                        cfg.develop_branch
                    )),
                ),
            }
        } else {
            (false, None)
        };
        Ok(GitFlowFinishOutcome {
            branch,
            tag: None,
            branch_deleted,
            cleanup_warning,
        })
    }

    pub fn start_release(engine: &GitEngine, version: &str) -> Result<String> {
        if engine.detect_repo_state() != RepoState::Clean {
            return Err(HedgehogError::InvalidOperation(
                "Finish or abort the current Git operation first".into(),
            ));
        }
        let cfg = Self::read_config_checked(engine)?;
        let clean = strip_prefix_trimmed(version, &cfg.release_prefix);
        if clean.is_empty() {
            return Err(HedgehogError::InvalidOperation(
                "Release version cannot be empty".into(),
            ));
        }
        if !branch_exists(engine, &cfg.develop_branch)? {
            return Err(HedgehogError::InvalidOperation(format!(
                "Develop branch '{}' does not exist",
                cfg.develop_branch
            )));
        }
        let branch = format!("{}{}", cfg.release_prefix, clean);
        let develop_ref = format!("refs/heads/{}", cfg.develop_branch);
        engine.create_branch(&branch, Some(&develop_ref), true)?;
        Ok(branch)
    }

    pub fn finish_release(engine: &GitEngine, version: &str) -> Result<GitFlowFinishOutcome> {
        ensure_clean_worktree(engine)?;
        let cfg = Self::read_config_checked(engine)?;
        let clean = strip_prefix_trimmed(version, &cfg.release_prefix);
        if clean.is_empty() {
            return Err(HedgehogError::InvalidOperation(
                "Release version cannot be empty".into(),
            ));
        }
        let branch = format!("{}{}", cfg.release_prefix, clean);
        let tag = format!("{}{}", cfg.version_tag_prefix, clean);
        if !branch_exists(engine, &branch)? {
            return Err(HedgehogError::InvalidOperation(format!(
                "Release branch '{branch}' does not exist"
            )));
        }
        if !branch_exists(engine, &cfg.master_branch)? || !branch_exists(engine, &cfg.develop_branch)? {
            return Err(HedgehogError::InvalidOperation(format!(
                "Branches '{}' and '{}' must both exist",
                cfg.master_branch, cfg.develop_branch
            )));
        }
        if tag_exists(engine, &tag)? {
            return Err(HedgehogError::InvalidOperation(format!(
                "Tag '{tag}' already exists"
            )));
        }

        let branch_ref = format!("refs/heads/{branch}");
        engine.checkout(&cfg.master_branch)?;
        engine.merge(&branch_ref, true)?;
        let master_merged_oid = verify_completed_gitflow_merge(engine, &branch, &cfg.master_branch)?;

        // Merge back into develop BEFORE creating the release tag so a failed finish never leaves
        // a premature release tag behind, and pin the tag explicitly to `master_merged_oid`.
        engine.checkout(&cfg.develop_branch)?;
        engine.merge(&branch_ref, true)?;
        let _ = verify_completed_gitflow_merge(engine, &branch, &cfg.develop_branch)?;

        engine.create_tag(&tag, &master_merged_oid, Some(&format!("Release {tag}")))?;
        let (branch_deleted, cleanup_warning) = match engine.delete_branch(&branch, false) {
            Ok(()) => (true, None),
            Err(e) => (
                false,
                Some(format!(
                    "Merged and tagged '{tag}', but could not delete release branch '{branch}': {e}"
                )),
            ),
        };
        Ok(GitFlowFinishOutcome {
            branch,
            tag: Some(tag),
            branch_deleted,
            cleanup_warning,
        })
    }

    pub fn start_hotfix(engine: &GitEngine, version: &str) -> Result<String> {
        if engine.detect_repo_state() != RepoState::Clean {
            return Err(HedgehogError::InvalidOperation(
                "Finish or abort the current Git operation first".into(),
            ));
        }
        let cfg = Self::read_config_checked(engine)?;
        let clean = strip_prefix_trimmed(version, &cfg.hotfix_prefix);
        if clean.is_empty() {
            return Err(HedgehogError::InvalidOperation(
                "Hotfix version cannot be empty".into(),
            ));
        }
        if !branch_exists(engine, &cfg.master_branch)? {
            return Err(HedgehogError::InvalidOperation(format!(
                "Production branch '{}' does not exist",
                cfg.master_branch
            )));
        }
        let branch = format!("{}{}", cfg.hotfix_prefix, clean);
        let master_ref = format!("refs/heads/{}", cfg.master_branch);
        engine.create_branch(&branch, Some(&master_ref), true)?;
        Ok(branch)
    }

    pub fn finish_hotfix(engine: &GitEngine, version: &str) -> Result<GitFlowFinishOutcome> {
        ensure_clean_worktree(engine)?;
        let cfg = Self::read_config_checked(engine)?;
        let clean = strip_prefix_trimmed(version, &cfg.hotfix_prefix);
        if clean.is_empty() {
            return Err(HedgehogError::InvalidOperation(
                "Hotfix version cannot be empty".into(),
            ));
        }
        let branch = format!("{}{}", cfg.hotfix_prefix, clean);
        let tag = format!("{}{}", cfg.version_tag_prefix, clean);
        if !branch_exists(engine, &branch)? {
            return Err(HedgehogError::InvalidOperation(format!(
                "Hotfix branch '{branch}' does not exist"
            )));
        }
        if !branch_exists(engine, &cfg.master_branch)? || !branch_exists(engine, &cfg.develop_branch)? {
            return Err(HedgehogError::InvalidOperation(format!(
                "Branches '{}' and '{}' must both exist",
                cfg.master_branch, cfg.develop_branch
            )));
        }
        if tag_exists(engine, &tag)? {
            return Err(HedgehogError::InvalidOperation(format!(
                "Tag '{tag}' already exists"
            )));
        }

        let branch_ref = format!("refs/heads/{branch}");
        engine.checkout(&cfg.master_branch)?;
        engine.merge(&branch_ref, true)?;
        let master_merged_oid = verify_completed_gitflow_merge(engine, &branch, &cfg.master_branch)?;

        // Merge back into develop BEFORE creating the hotfix tag so a failed finish never leaves
        // a premature release/hotfix tag behind, and pin the tag explicitly to `master_merged_oid`.
        engine.checkout(&cfg.develop_branch)?;
        engine.merge(&branch_ref, true)?;
        let _ = verify_completed_gitflow_merge(engine, &branch, &cfg.develop_branch)?;

        engine.create_tag(&tag, &master_merged_oid, Some(&format!("Hotfix {tag}")))?;
        let (branch_deleted, cleanup_warning) = match engine.delete_branch(&branch, false) {
            Ok(()) => (true, None),
            Err(e) => (
                false,
                Some(format!(
                    "Merged and tagged '{tag}', but could not delete hotfix branch '{branch}': {e}"
                )),
            ),
        };
        Ok(GitFlowFinishOutcome {
            branch,
            tag: Some(tag),
            branch_deleted,
            cleanup_warning,
        })
    }
}

fn verify_completed_gitflow_merge(
    engine: &GitEngine,
    source_branch: &str,
    target_branch: &str,
) -> Result<String> {
    if engine.detect_repo_state() != RepoState::Clean {
        return Err(HedgehogError::InvalidOperation(format!(
            "Merge of '{source_branch}' into '{target_branch}' did not finish cleanly; resolve or abort before retrying."
        )));
    }
    if engine.current_branch_name()?.as_deref() != Some(target_branch) {
        return Err(HedgehogError::InvalidOperation(format!(
            "Expected checked-out branch '{target_branch}' after merging '{source_branch}'."
        )));
    }
    let head_oid = engine
        .run_git(&["rev-parse", "--verify", "HEAD"])?
        .trim()
        .to_string();
    let source_ref = format!("refs/heads/{source_branch}");
    if !engine
        .git_cmd()
        .args(["merge-base", "--is-ancestor", &source_ref, &head_oid])
        .run_bool_exit0_or_1()?
    {
        return Err(HedgehogError::InvalidOperation(format!(
            "Branch '{source_branch}' was not merged into '{target_branch}'."
        )));
    }
    Ok(head_oid)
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

    #[test]
    fn finish_release_overrides_no_commit_mergeoptions_and_never_tags_on_failure() {
        let dir = std::env::temp_dir().join(format!("hedgehog_gf_rel_{}", uuid::Uuid::new_v4()));
        let engine = GitEngine::init_repo(&dir, "main").unwrap();
        engine.run_git(&["config", "user.name", "Hedgehog CI"]).unwrap();
        engine
            .run_git(&["config", "user.email", "ci@git-hedgehog.app"])
            .unwrap();
        engine.run_git(&["config", "commit.gpgSign", "false"]).unwrap();

        std::fs::write(dir.join("app.txt"), "v0\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("initial", false, false).unwrap();
        let prev_main_oid = engine.run_git(&["rev-parse", "main"]).unwrap().trim().to_string();

        GitFlow::init(&engine, &GitFlowConfig::default()).unwrap();

        // Case 1: branch.main.mergeoptions = --no-commit must NOT leave release tag on previous commit!
        engine
            .run_git(&["config", "--local", "branch.main.mergeoptions", "--no-commit"])
            .unwrap();
        GitFlow::start_release(&engine, "1.0.0").unwrap();
        std::fs::write(dir.join("app.txt"), "v1.0.0\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("bump 1.0.0", false, false).unwrap();
        let rel_oid = engine.run_git(&["rev-parse", "HEAD"]).unwrap().trim().to_string();

        GitFlow::finish_release(&engine, "1.0.0").unwrap();
        assert_eq!(engine.detect_repo_state(), RepoState::Clean);
        let tag_oid = engine
            .run_git(&["rev-parse", "v1.0.0^{commit}"])
            .unwrap()
            .trim()
            .to_string();
        assert_ne!(
            tag_oid, prev_main_oid,
            "release tag must never point at the pre-release commit"
        );
        assert!(
            engine
                .run_git(&["merge-base", "--is-ancestor", &rel_oid, &tag_oid])
                .is_ok(),
            "release tag must include the release branch commit"
        );

        // Case 2: Conflict when merging release back into develop must NOT create the release tag!
        GitFlow::start_release(&engine, "2.0.0").unwrap();
        std::fs::write(dir.join("conflict.txt"), "release-2\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("release 2 change", false, false).unwrap();

        engine.checkout("develop").unwrap();
        std::fs::write(dir.join("conflict.txt"), "develop-diverged\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("develop conflict", false, false).unwrap();

        assert!(
            GitFlow::finish_release(&engine, "2.0.0").is_err(),
            "conflicting develop merge must fail finish_release"
        );
        assert!(
            engine
                .run_git(&["show-ref", "--verify", "--quiet", "refs/tags/v2.0.0"])
                .is_err(),
            "failed finish_release must NOT create tag v2.0.0"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn init_and_branch_flows_disambiguate_same_named_tags() {
        let dir = std::env::temp_dir().join(format!("hedgehog_gf_tag_{}", uuid::Uuid::new_v4()));
        let engine = GitEngine::init_repo(&dir, "main").unwrap();
        engine.run_git(&["config", "user.name", "Hedgehog CI"]).unwrap();
        engine
            .run_git(&["config", "user.email", "ci@git-hedgehog.app"])
            .unwrap();
        engine.run_git(&["config", "commit.gpgSign", "false"]).unwrap();

        std::fs::write(dir.join("v.txt"), "old\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("older commit", false, false).unwrap();
        let older_oid = engine.run_git(&["rev-parse", "HEAD"]).unwrap().trim().to_string();
        // Create tags with the EXACT names `main` and `develop` pointing at the older commit!
        engine.create_tag("main", &older_oid, None).unwrap();
        engine.create_tag("develop", &older_oid, None).unwrap();

        std::fs::write(dir.join("v.txt"), "latest\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("latest main commit", false, false).unwrap();
        let latest_main_oid = engine
            .run_git(&["rev-parse", "refs/heads/main"])
            .unwrap()
            .trim()
            .to_string();

        GitFlow::init(&engine, &GitFlowConfig::default()).unwrap();
        assert_eq!(
            engine
                .run_git(&["rev-parse", "refs/heads/develop"])
                .unwrap()
                .trim(),
            latest_main_oid,
            "GitFlow init must create develop from refs/heads/main, not refs/tags/main"
        );
        assert_eq!(engine.current_branch_name().unwrap().as_deref(), Some("develop"));

        // Finishing a feature must stay attached to refs/heads/develop even when refs/tags/develop exists.
        GitFlow::start_feature(&engine, "tag-safe").unwrap();
        std::fs::write(dir.join("feat.txt"), "ok\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("feature commit", false, false).unwrap();
        GitFlow::finish_feature(&engine, "tag-safe", true).unwrap();
        assert_eq!(engine.current_branch_name().unwrap().as_deref(), Some("develop"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
