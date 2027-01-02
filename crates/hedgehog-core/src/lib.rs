pub mod diff;
pub mod error;
pub(crate) mod git_cmd;
pub mod git_exec;
pub mod gitflow;
pub mod graph;
pub mod merge;
pub mod models;
pub mod rebase;
pub mod txn;
pub mod undo;
pub mod watcher;

pub use error::{HedgehogError, Result};
pub use git_exec::{DeletedBranchInfo, GitEngine, RepoConfigSnapshot, WorkingTreeAndHead};
pub use gitflow::{GitFlow, GitFlowFinishOutcome};
pub use graph::{CommitGraphRow, PagedCommitHistory};
pub use models::*;
pub use txn::HeadSnapshot;
pub use undo::{UndoActionKind, UndoManager};
pub use watcher::RepoWatcher;

#[cfg(test)]
mod integration_tests {
    use super::*;

    fn file_test_repo() -> GitEngine {
        let dir = std::env::temp_dir().join(format!("hedgehog_files_{}", uuid::Uuid::new_v4()));
        let engine = GitEngine::init_repo(dir, "main").unwrap();
        for (key, value) in [
            ("user.name", "Hedgehog CI"),
            ("user.email", "ci@git-hedgehog.app"),
            ("core.autocrlf", "false"),
            ("core.quotePath", "true"),
            ("commit.gpgSign", "false"),
            ("status.renames", "true"),
        ] {
            engine.run_git(&["config", key, value]).unwrap();
        }
        engine
    }

    #[test]
    fn preview_limits_reject_partial_working_and_commit_patches() {
        let engine = file_test_repo();
        let path = engine.repo_path.join("large");
        std::fs::File::create(&path)
            .unwrap()
            .set_len(16 * 1024 * 1024 + 1)
            .unwrap();
        assert!(engine.file_diff("large", false, true).is_err());
        assert!(engine.read_working_file("large").is_err());
        std::fs::write(&path, "\n".repeat(250_001)).unwrap();
        assert!(engine.file_diff("large", false, true).is_err());
        engine.stage_file("large").unwrap();
        assert!(engine.file_diff("large", true, false).is_err());
        engine.commit("large", false, false).unwrap();
        assert!(engine.commit_diff("HEAD").is_err());
        assert_eq!(std::fs::metadata(path).unwrap().len(), 250_001);
        std::fs::remove_dir_all(engine.repo_path).unwrap();
    }

    #[test]
    fn preview_blame_reuses_metadata_for_noncontiguous_lines() {
        let engine = file_test_repo();
        let path = engine.repo_path.join("test");
        std::fs::write(&path, "a\nb\nc\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("first", false, false).unwrap();
        engine
            .run_git(&["config", "user.name", "Another author"])
            .unwrap();
        std::fs::write(&path, "a\nchanged\nc\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("second", false, false).unwrap();
        let lines = engine.blame_file("test").unwrap();
        assert_eq!(
            lines.iter().map(|l| l.author.as_str()).collect::<Vec<_>>(),
            ["Hedgehog CI", "Another author", "Hedgehog CI"]
        );
        assert_eq!(lines[2].line_no, 3);
        assert_eq!(lines[0].oid, lines[2].oid);
        std::fs::remove_dir_all(engine.repo_path).unwrap();
    }

    #[test]
    fn only_plain_directories_are_candidates_for_git_init() {
        let dir = std::env::temp_dir().join(format!("hedgehog_open_{}", uuid::Uuid::new_v4()));
        assert!(matches!(GitEngine::open(&dir), Err(HedgehogError::Io(_))));
        std::fs::create_dir(&dir).unwrap();
        assert!(matches!(
            GitEngine::open(&dir),
            Err(HedgehogError::NotARepository(_))
        ));
        std::fs::create_dir(dir.join(".git")).unwrap();
        assert!(matches!(
            GitEngine::open(&dir),
            Err(HedgehogError::GitCommandFailed { .. })
        ));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn history_search_accepts_literal_text_author_and_commit_ids() {
        let engine = file_test_repo();
        engine
            .run_git(&["commit", "--allow-empty", "-m", "[fix] one"])
            .unwrap();
        let first = engine.run_git(&["rev-parse", "HEAD"]).unwrap();
        engine.run_git(&["commit", "--allow-empty", "-m", "two"]).unwrap();
        let search = |q| engine.load_commit_graph(500, 0, Some(q)).unwrap();
        assert_eq!(search("[fix")[0].oid, first.trim());
        assert_eq!(search("author:hedgehog ci").len(), 2);
        assert_eq!(search(&first[..9])[0].oid, first.trim());
        assert_eq!(engine.load_commit_graph(1, 1, None).unwrap()[0].oid, first.trim());
        std::fs::remove_dir_all(engine.repo_path).unwrap();
    }

    #[test]
    fn identity_updates_local_config_and_reverts_on_error() {
        let engine = file_test_repo();
        let get = |key| {
            engine
                .run_git(&["config", "--local", "--get", key])
                .unwrap()
                .trim()
                .to_owned()
        };
        assert!(engine.configure_identity("new", "invalid").is_err());
        assert_eq!(get("user.name"), "Hedgehog CI");
        engine
            .configure_identity("홍 길동", "author@example.com")
            .unwrap();
        assert_eq!(get("user.name"), "홍 길동");
        assert_eq!(get("user.email"), "author@example.com");
        engine
            .run_git(&["config", "--local", "--add", "user.email", "other@example.com"])
            .unwrap();
        assert!(engine.configure_identity("changed", "test@example.com").is_err());
        assert_eq!(get("user.name"), "홍 길동");
        std::fs::remove_dir_all(engine.repo_path).unwrap();
    }

    #[test]
    fn remote_preserves_local_paths_and_checks_changes_before_removal() {
        let engine = file_test_repo();
        for (name, url) in [
            ("-f", "path"),
            ("origin", "-f"),
            ("origin", "https://user:pass@example.com/x"),
        ] {
            assert!(engine.add_remote(name, url).is_err());
        }
        let url = "../my git repo (local)";
        engine.add_remote("origin", url).unwrap();
        let remote = engine.list_remotes().unwrap().pop().unwrap();
        assert_eq!(remote.fetch_url, url);
        engine.run_git(&["remote", "set-url", "origin", "moved"]).unwrap();
        assert!(engine.remove_remote(&remote).is_err());
        engine.remove_remote(&engine.list_remotes().unwrap()[0]).unwrap();
        assert!(engine.list_remotes().unwrap().is_empty());
        std::fs::remove_dir_all(engine.repo_path).unwrap();
    }

    #[test]
    fn push_uses_selected_remote_and_preserves_tracking() {
        let engine = file_test_repo();
        engine
            .run_git(&["commit", "--allow-empty", "-m", "first"])
            .unwrap();
        for name in ["backup", "origin"] {
            let path = engine.repo_path.join(name);
            engine.run_git(&["init", "--bare", name]).unwrap();
            engine.add_remote(name, path.to_str().unwrap()).unwrap();
        }
        engine.push_branch("origin", "main", "trunk", true).unwrap();
        let refs = engine.list_refs().unwrap();
        let head = refs.iter().find(|r| r.is_current).unwrap();
        assert_eq!(head.push_remote.as_deref(), Some("origin"));
        assert_eq!(head.push_branch.as_deref(), Some("trunk"));
        assert!(
            engine
                .run_git(&["--git-dir=backup", "rev-parse", "--verify", "refs/heads/trunk"])
                .is_err()
        );
        assert!(engine.push_branch("backup", "main", "other", true).is_err());
        assert!(engine.push_branch("backup", "main", "bad:spec", false).is_err());
        assert!(engine.push_branch("backup", "stale", "other", false).is_err());
        engine.push_branch("backup", "main", "other", false).unwrap();
        assert_eq!(
            engine.run_git(&["config", "branch.main.remote"]).unwrap().trim(),
            "origin"
        );
        engine
            .run_git(&["config", "branch.main.pushRemote", "backup"])
            .unwrap();
        let refs = engine.list_refs().unwrap();
        let head = refs.iter().find(|r| r.is_current).unwrap();
        assert_eq!(head.push_remote.as_deref(), Some("backup"));
        assert_eq!(head.push_branch, None);
        std::fs::remove_dir_all(engine.repo_path).unwrap();
    }

    #[test]
    fn normal_push_does_not_follow_tags_and_push_tag_is_explicit() {
        let engine = file_test_repo();
        engine
            .run_git(&["commit", "--allow-empty", "-m", "initial"])
            .unwrap();
        let origin_path = engine.repo_path.join("origin.git");
        engine
            .run_git(&["init", "--bare", "-b", "main", "origin.git"])
            .unwrap();
        engine
            .add_remote("origin", origin_path.to_str().unwrap())
            .unwrap();
        // Simulate a user whose Git config enables push.followTags globally/locally.
        engine.run_git(&["config", "push.followTags", "true"]).unwrap();
        engine
            .create_tag("v0.1.0", "HEAD", Some("Release v0.1.0"))
            .unwrap();

        // Normal branch push must NOT transmit annotated tags even with push.followTags=true.
        engine.push_branch("origin", "main", "main", true).unwrap();
        assert!(
            engine
                .run_git(&["--git-dir=origin.git", "rev-parse", "--verify", "refs/heads/main"])
                .is_ok()
        );
        assert!(
            engine
                .run_git(&[
                    "--git-dir=origin.git",
                    "rev-parse",
                    "--verify",
                    "refs/tags/v0.1.0"
                ])
                .is_err(),
            "push_branch must pass --no-follow-tags and not push annotated tags"
        );

        // Plain `push()` must also refuse to follow tags.
        engine
            .run_git(&["commit", "--allow-empty", "-m", "second"])
            .unwrap();
        engine
            .create_tag("v0.1.1", "HEAD", Some("Release v0.1.1"))
            .unwrap();
        engine.push(false, false, "origin", Some("main")).unwrap();
        assert!(
            engine
                .run_git(&[
                    "--git-dir=origin.git",
                    "rev-parse",
                    "--verify",
                    "refs/tags/v0.1.1"
                ])
                .is_err(),
            "push() must pass --no-follow-tags and not push annotated tags"
        );

        // Explicit `push_tag` publishes only the requested tag and rejects invalid inputs.
        assert!(engine.push_tag("origin", "does-not-exist").is_err());
        assert!(engine.push_tag("missing-remote", "v0.1.0").is_err());
        assert!(engine.push_tag("origin", "--delete").is_err());
        engine.push_tag("origin", "v0.1.0").unwrap();
        assert!(
            engine
                .run_git(&[
                    "--git-dir=origin.git",
                    "rev-parse",
                    "--verify",
                    "refs/tags/v0.1.0"
                ])
                .is_ok()
        );
        assert!(
            engine
                .run_git(&[
                    "--git-dir=origin.git",
                    "rev-parse",
                    "--verify",
                    "refs/tags/v0.1.1"
                ])
                .is_err(),
            "push_tag must only push the explicitly requested tag"
        );
        std::fs::remove_dir_all(engine.repo_path).unwrap();
    }

    #[test]
    fn force_with_lease_pins_exact_oid_and_tag_push_handles_same_name_and_moves() {
        let engine = file_test_repo();
        engine
            .run_git(&["commit", "--allow-empty", "-m", "base"])
            .unwrap();
        let origin_path = engine.repo_path.join("origin.git");
        engine
            .run_git(&["init", "--bare", "-b", "main", "origin.git"])
            .unwrap();
        engine
            .add_remote("origin", origin_path.to_str().unwrap())
            .unwrap();
        engine.push_branch("origin", "main", "main", true).unwrap();
        let remote_oid_when_opened = engine
            .run_git(&["rev-parse", "refs/remotes/origin/main"])
            .unwrap()
            .trim()
            .to_string();

        // Simulate a collaborator pushing a new commit to origin/main, AND our background fetch
        // updating local refs/remotes/origin/main AFTER the user opened the Push dialog!
        let peer_dir = std::env::temp_dir().join(format!("hedgehog_peer_{}", uuid::Uuid::new_v4()));
        GitEngine::clone_repo(origin_path.to_str().unwrap(), &peer_dir).unwrap();
        let peer = GitEngine::open(&peer_dir).unwrap();
        peer.run_git(&["config", "user.name", "Peer"]).unwrap();
        peer.run_git(&["config", "user.email", "peer@example.com"])
            .unwrap();
        peer.run_git(&["commit", "--allow-empty", "-m", "peer commit"])
            .unwrap();
        peer.push_branch("origin", "main", "main", false).unwrap();
        // Background fetch updates our local remote-tracking ref to peer's commit
        engine.fetch_all().unwrap();

        // Amend locally so we need a force push
        engine
            .run_git(&["commit", "--amend", "--allow-empty", "-m", "rewritten base"])
            .unwrap();
        // Pinned --force-with-lease=refs/heads/main:<remote_oid_when_opened> MUST fail even though
        // refs/remotes/origin/main was updated by background fetch!
        assert!(
            engine
                .push_branch_with_options(
                    "origin",
                    "main",
                    "main",
                    false,
                    true,
                    Some(&remote_oid_when_opened),
                )
                .is_err(),
            "pinned force-with-lease must reject overwriting a newer remote commit"
        );
        // Empty expect (None) for a branch that already exists on remote MUST also fail!
        assert!(
            engine
                .push_branch_with_options("origin", "main", "main", false, true, None)
                .is_err(),
            "force-with-lease with empty expect must not overwrite an existing remote branch"
        );
        // Once the user reopens Push and observes the latest remote OID, force push succeeds.
        let latest_remote_oid = engine
            .run_git(&["rev-parse", "refs/remotes/origin/main"])
            .unwrap()
            .trim()
            .to_string();
        engine
            .push_branch_with_options("origin", "main", "main", false, true, Some(&latest_remote_oid))
            .unwrap();

        // Same-named branch AND tag (`v0.0.0-test`) must list canonical names without `heads/` or `tags/`
        // prefixes, reject moved tags when pushing checked, and push cleanly when OID matches.
        engine.create_branch("v0.0.0-test", None, false).unwrap();
        engine
            .create_tag("v0.0.0-test", "HEAD", Some("Tag v0.0.0-test"))
            .unwrap();
        let refs = engine.list_refs().unwrap();
        let br_ref = refs
            .iter()
            .find(|r| r.kind == RefKind::LocalBranch && r.full_name == "refs/heads/v0.0.0-test")
            .expect("local branch v0.0.0-test");
        let tag_ref = refs
            .iter()
            .find(|r| r.kind == RefKind::Tag && r.full_name == "refs/tags/v0.0.0-test")
            .expect("tag v0.0.0-test");
        assert_eq!(br_ref.name, "v0.0.0-test");
        assert_eq!(tag_ref.name, "v0.0.0-test");
        let pinned_tag_oid = tag_ref.target_ref_oid().to_string();

        // Move the tag to a new commit after dialog opened -> push_tag_checked must refuse!
        engine
            .run_git(&["commit", "--allow-empty", "-m", "later commit"])
            .unwrap();
        engine
            .run_git(&["tag", "-f", "-a", "-m", "Moved tag", "v0.0.0-test", "HEAD"])
            .unwrap();
        assert!(
            engine
                .push_tag_checked("origin", &tag_ref.full_name, &pinned_tag_oid)
                .is_err(),
            "push_tag_checked must fail when tag moved after opening confirmation"
        );

        // Freshly pinned tag OID pushes cleanly to refs/tags/v0.0.0-test (NOT refs/tags/tags/v0.0.0-test)
        let refreshed_tag = engine
            .list_refs()
            .unwrap()
            .into_iter()
            .find(|r| r.kind == RefKind::Tag && r.full_name == "refs/tags/v0.0.0-test")
            .unwrap();
        engine
            .push_tag_checked("origin", &refreshed_tag.full_name, refreshed_tag.target_ref_oid())
            .unwrap();
        assert!(
            engine
                .run_git(&[
                    "--git-dir=origin.git",
                    "rev-parse",
                    "--verify",
                    "refs/tags/v0.0.0-test"
                ])
                .is_ok()
        );
        assert!(
            engine
                .run_git(&[
                    "--git-dir=origin.git",
                    "rev-parse",
                    "--verify",
                    "refs/tags/tags/v0.0.0-test"
                ])
                .is_err()
        );

        std::fs::remove_dir_all(&peer_dir).unwrap();
        std::fs::remove_dir_all(engine.repo_path).unwrap();
    }

    #[test]
    fn unborn_cloud_patch_keeps_all_staged_files_and_partial_staging_keeps_trailing_spaces() {
        // 1. Unborn repo: stage two files, re-edit one -> Cloud Patch must contain BOTH files
        //    and reflect the re-edited working content!
        let unborn = file_test_repo();
        std::fs::write(unborn.repo_path.join("a.txt"), "a-v1\n").unwrap();
        std::fs::write(unborn.repo_path.join("b.txt"), "b-staged\n").unwrap();
        unborn.stage_all().unwrap();
        std::fs::write(unborn.repo_path.join("a.txt"), "a-v2\n").unwrap();
        let patch = unborn.export_wip_patch().unwrap();
        assert!(patch.contains("a.txt"), "missing a.txt in unborn patch");
        assert!(patch.contains("a-v2"), "missing re-edited content of a.txt");
        assert!(patch.contains("b.txt"), "missing staged b.txt in unborn patch");
        assert!(patch.contains("b-staged"), "missing content of b.txt");
        assert_eq!(unborn.head_commit_message().unwrap(), None);
        std::fs::remove_dir_all(unborn.repo_path).unwrap();

        // 2. Partial staging & apply_patch must preserve Markdown trailing spaces even with apply.whitespace=fix
        let engine = file_test_repo();
        engine.run_git(&["config", "apply.whitespace", "fix"]).unwrap();
        let md = engine.repo_path.join("README.md");
        std::fs::write(&md, "title\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("initial\n\nbody text", false, false).unwrap();
        assert_eq!(
            engine.head_commit_message().unwrap(),
            Some(("initial".to_string(), "body text".to_string()))
        );

        std::fs::write(&md, "title\nline with two spaces  \nsecond line  \n").unwrap();
        let diff = engine.file_diff("README.md", false, false).unwrap();
        engine.stage_lines(&diff, 0, &[1]).unwrap();
        let staged_blob = engine.run_git(&["show", ":README.md"]).unwrap();
        assert_eq!(
            staged_blob, "title\nline with two spaces  \n",
            "stage_lines must preserve trailing spaces under apply.whitespace=fix"
        );
        let diff2 = engine.file_diff("README.md", false, false).unwrap();
        engine.stage_hunk(&diff2, 0).unwrap();
        let staged_blob2 = engine.run_git(&["show", ":README.md"]).unwrap();
        assert_eq!(
            staged_blob2, "title\nline with two spaces  \nsecond line  \n",
            "stage_hunk must preserve trailing spaces under apply.whitespace=fix"
        );
        std::fs::remove_dir_all(engine.repo_path).unwrap();
    }

    #[test]
    fn amend_guard_same_name_branch_merge_stage_deleted_dir_pull_merge_and_fork_pr() {
        let engine = file_test_repo();
        let foo = engine.repo_path.join("foo");
        std::fs::write(&foo, "file-foo\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("base commit", false, false).unwrap();
        let base_oid = engine.run_git(&["rev-parse", "HEAD"]).unwrap().trim().to_string();

        // 1. Amend guard: reject amending if branch or HEAD changed since Amend was enabled
        engine.create_branch("other", None, true).unwrap();
        assert!(
            engine
                .commit_with_amend_guard("wrong amend", Some((Some("main"), &base_oid)), false)
                .is_err(),
            "amend guard must fail after switching branch even at same commit OID"
        );
        engine.checkout("main").unwrap();
        engine
            .commit_with_amend_guard("amended base", Some((Some("main"), &base_oid)), false)
            .unwrap();
        assert_eq!(engine.head_commit_message().unwrap().unwrap().0, "amended base");

        // 2. Single-file stage of a deleted file replaced by a same-named directory must NOT stage
        //    files inside that new directory!
        std::fs::remove_file(&foo).unwrap();
        std::fs::create_dir(&foo).unwrap();
        std::fs::write(foo.join("nested.txt"), "untracked inside dir\n").unwrap();
        engine.stage_file("foo").unwrap();
        let status = engine.working_tree_status().unwrap();
        assert!(
            status
                .staged
                .iter()
                .any(|f| f.path == "foo" && f.kind == FileChangeKind::Deleted),
            "deleted file 'foo' should be staged"
        );
        assert!(
            !status.staged.iter().any(|f| f.path.starts_with("foo/")),
            "files inside same-named directory 'foo/' must NOT be staged: {:?}",
            status.staged
        );
        engine.run_git(&["reset", "--hard", "HEAD"]).unwrap();
        let _ = std::fs::remove_dir_all(&foo);

        // 3. Same-named branch & tag merge: branch `v1` has a newer commit than tag `v1`.
        //    Merging `v1` must merge `refs/heads/v1`, NOT `refs/tags/v1`!
        let main_base = engine.run_git(&["rev-parse", "HEAD"]).unwrap().trim().to_string();
        engine.create_branch("v1", None, true).unwrap();
        std::fs::write(engine.repo_path.join("branch_v1.txt"), "from branch\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("branch v1 commit", false, false).unwrap();
        let branch_v1_oid = engine.run_git(&["rev-parse", "HEAD"]).unwrap().trim().to_string();
        // Create tag `v1` pointing to older `main_base` (different from branch `v1`!)
        engine.create_tag("v1", &main_base, Some("tag v1")).unwrap();
        engine.checkout("main").unwrap();
        std::fs::write(engine.repo_path.join("main_side.txt"), "from main\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("main side commit", false, false).unwrap();
        engine.merge("v1", false).unwrap();
        let second_parent = engine
            .run_git(&["rev-parse", "HEAD^2"])
            .unwrap()
            .trim()
            .to_string();
        assert_eq!(
            second_parent, branch_v1_oid,
            "merge must resolve same-named branch refs/heads/v1 instead of refs/tags/v1"
        );
        assert!(engine.repo_path.join("branch_v1.txt").exists());

        // 4. PullMode::Merge must still merge (NOT rebase) when `pull.rebase = true`!
        let origin_path = engine.repo_path.join("origin.git");
        engine
            .run_git(&["init", "--bare", "-b", "main", "origin.git"])
            .unwrap();
        engine
            .add_remote("origin", origin_path.to_str().unwrap())
            .unwrap();
        engine.push_branch("origin", "main", "main", true).unwrap();

        let peer_dir = std::env::temp_dir().join(format!("hedgehog_pull_{}", uuid::Uuid::new_v4()));
        GitEngine::clone_repo(origin_path.to_str().unwrap(), &peer_dir).unwrap();
        let peer = GitEngine::open(&peer_dir).unwrap();
        peer.run_git(&["config", "user.name", "Peer"]).unwrap();
        peer.run_git(&["config", "user.email", "peer@example.com"])
            .unwrap();
        std::fs::write(peer_dir.join("remote_change.txt"), "remote\n").unwrap();
        peer.stage_all().unwrap();
        peer.commit("remote commit", false, false).unwrap();
        peer.push_branch("origin", "main", "main", false).unwrap();

        // Create a divergent local commit AND enable `pull.rebase = true`
        std::fs::write(engine.repo_path.join("local_change.txt"), "local\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("local commit", false, false).unwrap();
        engine.run_git(&["config", "pull.rebase", "true"]).unwrap();
        engine.pull(PullMode::Merge).unwrap();
        let parents = engine
            .run_git(&["rev-list", "--parents", "-n", "1", "HEAD"])
            .unwrap();
        assert_eq!(
            parents.split_whitespace().count(),
            3,
            "PullMode::Merge must create a merge commit even with pull.rebase=true: {parents}"
        );

        // 5. Fork PR checkout via `refs/pull/42/head` must check out `pr/42` at the fork commit
        //    without checking out local `main` or mutating local `main`!
        let local_main_before = engine
            .run_git(&["rev-parse", "refs/heads/main"])
            .unwrap()
            .trim()
            .to_string();
        std::fs::write(peer_dir.join("fork_pr.txt"), "from fork PR\n").unwrap();
        peer.stage_all().unwrap();
        peer.commit("fork pr commit", false, false).unwrap();
        let fork_pr_oid = peer.run_git(&["rev-parse", "HEAD"]).unwrap().trim().to_string();
        peer.run_git(&["push", "origin", "HEAD:refs/pull/42/head"])
            .unwrap();

        let checked_out = engine.checkout_pull_request("origin", 42).unwrap();
        assert_eq!(checked_out, "pr/42");
        assert_eq!(
            engine.run_git(&["rev-parse", "HEAD"]).unwrap().trim(),
            fork_pr_oid
        );
        assert_eq!(
            engine.run_git(&["rev-parse", "refs/heads/main"]).unwrap().trim(),
            local_main_before,
            "local main must remain untouched when checking out fork PR"
        );
        assert!(engine.repo_path.join("fork_pr.txt").exists());

        std::fs::remove_dir_all(&peer_dir).unwrap();
        std::fs::remove_dir_all(engine.repo_path).unwrap();
    }

    #[test]
    fn repeated_deleted_stage_pr_divergence_same_name_amend_git_dir_scrub_and_fast_markers() {
        let engine = file_test_repo();
        let foo = engine.repo_path.join("foo");
        std::fs::write(&foo, "orig\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("initial", false, false).unwrap();

        // 1. Submodule & LFS fast-path markers are false on plain repos and true when present.
        assert!(!engine.has_submodule_markers());
        assert!(!engine.has_lfs_markers());
        std::fs::write(
            engine.repo_path.join(".gitattributes"),
            "*.bin filter=lfs diff=lfs\n",
        )
        .unwrap();
        assert!(engine.has_lfs_markers());
        std::fs::remove_file(engine.repo_path.join(".gitattributes")).unwrap();
        assert!(!engine.has_lfs_markers());

        // 2. Repeated `stage_file("foo")` after deleting `foo` and replacing with directory `foo/sub.txt`
        //    must NEVER add `foo/sub.txt` on the 2nd (or Nth) call!
        std::fs::remove_file(&foo).unwrap();
        std::fs::create_dir(&foo).unwrap();
        std::fs::write(foo.join("sub.txt"), "inside dir\n").unwrap();
        engine.stage_file("foo").unwrap();
        engine.stage_file("foo").unwrap();
        let st = engine.working_tree_status().unwrap();
        assert!(
            st.staged
                .iter()
                .any(|f| f.path == "foo" && f.kind == FileChangeKind::Deleted)
        );
        assert!(
            !st.staged.iter().any(|f| f.path.starts_with("foo/")),
            "repeated stage_file must never add files inside same-named directory: {:?}",
            st.staged
        );
        engine.run_git(&["reset", "--hard", "HEAD"]).unwrap();
        let _ = std::fs::remove_dir_all(&foo);

        // 3. Same-named branch & tag (`v1`): `summary().head_branch` must return `Some("v1")`
        //    (NOT `heads/v1`) and `commit_with_amend_guard` must accept a normal Amend!
        engine.create_branch("v1", None, true).unwrap();
        engine.create_tag("v1", "HEAD", Some("tag v1")).unwrap();
        let summary = engine.summary().unwrap();
        assert_eq!(summary.head_branch.as_deref(), Some("v1"));
        let head_oid = summary.head_oid.as_deref().unwrap();
        engine
            .commit_with_amend_guard(
                "amended on v1",
                Some((summary.head_branch.as_deref(), head_oid)),
                false,
            )
            .unwrap();
        assert_eq!(engine.head_commit_message().unwrap().unwrap().0, "amended on v1");

        // 4. `checkout_pull_request` must refuse to overwrite diverged local commits on `pr/99`,
        //    while allowing pure fast-forward updates cleanly.
        let origin_path = std::env::temp_dir().join(format!("hedgehog_pr_origin_{}", uuid::Uuid::new_v4()));
        engine
            .run_git(&["init", "--bare", "-b", "main", origin_path.to_str().unwrap()])
            .unwrap();
        engine
            .add_remote("origin", origin_path.to_str().unwrap())
            .unwrap();
        engine.checkout("main").unwrap();
        engine.push_branch("origin", "main", "main", true).unwrap();

        let peer_dir = std::env::temp_dir().join(format!("hedgehog_pr_safe_{}", uuid::Uuid::new_v4()));
        GitEngine::clone_repo(origin_path.to_str().unwrap(), &peer_dir).unwrap();
        let peer = GitEngine::open(&peer_dir).unwrap();
        peer.run_git(&["config", "user.name", "Peer"]).unwrap();
        peer.run_git(&["config", "user.email", "peer@example.com"])
            .unwrap();
        std::fs::write(peer_dir.join("pr.txt"), "v1\n").unwrap();
        peer.stage_all().unwrap();
        peer.commit("pr v1", false, false).unwrap();
        peer.run_git(&["push", "origin", "HEAD:refs/pull/99/head"])
            .unwrap();

        // First checkout creates `pr/99`
        assert_eq!(engine.checkout_pull_request("origin", 99).unwrap(), "pr/99");
        // Fast-forward update on remote PR #99 succeeds cleanly
        std::fs::write(peer_dir.join("pr.txt"), "v2\n").unwrap();
        peer.stage_all().unwrap();
        peer.commit("pr v2", false, false).unwrap();
        let pr_v2_oid = peer.run_git(&["rev-parse", "HEAD"]).unwrap().trim().to_string();
        peer.run_git(&["push", "origin", "HEAD:refs/pull/99/head"])
            .unwrap();
        assert_eq!(engine.checkout_pull_request("origin", 99).unwrap(), "pr/99");
        assert_eq!(engine.run_git(&["rev-parse", "HEAD"]).unwrap().trim(), pr_v2_oid);

        // Add a local commit on `pr/99` -> now `pr/99` diverged from a force-pushed PR #99!
        std::fs::write(engine.repo_path.join("my_local_work.txt"), "precious\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("my local commit on pr/99", false, false).unwrap();
        let local_pr_oid = engine.run_git(&["rev-parse", "HEAD"]).unwrap().trim().to_string();

        // Remote PR #99 gets force-pushed to a different commit
        peer.run_git(&["commit", "--amend", "-m", "pr v2 amended"])
            .unwrap();
        peer.run_git(&["push", "-f", "origin", "HEAD:refs/pull/99/head"])
            .unwrap();

        // Checkout while ON `pr/99` must refuse and preserve local commit
        assert!(
            engine.checkout_pull_request("origin", 99).is_err(),
            "must refuse overwriting diverged local pr/99 while checked out"
        );
        assert_eq!(
            engine.run_git(&["rev-parse", "HEAD"]).unwrap().trim(),
            local_pr_oid
        );

        // Checkout while on ANOTHER branch (`main`) must ALSO refuse (no `-B` overwrite!)
        engine.checkout("main").unwrap();
        assert!(
            engine.checkout_pull_request("origin", 99).is_err(),
            "must refuse overwriting diverged local pr/99 from another branch"
        );
        assert_eq!(
            engine.run_git(&["rev-parse", "refs/heads/pr/99"]).unwrap().trim(),
            local_pr_oid,
            "local pr/99 commit must stay intact"
        );

        // 5. `base_command` must explicitly remove inherited `GIT_DIR` / `GIT_INDEX_FILE` / `GIT_WORK_TREE`.
        let cmd = crate::git_exec::base_command(engine.git_binary());
        let removed: Vec<&std::ffi::OsStr> = cmd
            .get_envs()
            .filter_map(|(k, v)| v.is_none().then_some(k))
            .collect();
        for var in [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_INDEX_FILE",
            "GIT_COMMON_DIR",
            "GIT_OBJECT_DIRECTORY",
        ] {
            assert!(
                removed.iter().any(|k| *k == std::ffi::OsStr::new(var)),
                "base_command must remove inherited {var}"
            );
        }

        std::fs::remove_dir_all(&peer_dir).unwrap();
        std::fs::remove_dir_all(&origin_path).unwrap();
        std::fs::remove_dir_all(engine.repo_path).unwrap();
    }

    #[test]
    fn stale_checkout_cannot_restore_a_same_named_working_file() {
        let engine = file_test_repo();
        let path = engine.repo_path.join("topic");
        std::fs::write(&path, "base").unwrap();
        engine.stage_all().unwrap();
        engine.commit("base", false, false).unwrap();
        std::fs::write(&path, "edited").unwrap();
        assert!(engine.checkout("topic").is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"edited");
        engine.create_branch("topic", None, false).unwrap();
        engine.checkout("topic").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"edited");
        assert!(engine.checkout("-f").is_err());
        std::fs::remove_dir_all(engine.repo_path).unwrap();
    }

    #[test]
    fn untracked_discard_is_reversible_and_never_overwrites_a_new_file() {
        let engine = file_test_repo();
        let name = "draft/한글.txt";
        let path = engine.repo_path.join(name);
        std::fs::create_dir(path.parent().unwrap()).unwrap();
        std::fs::write(&path, [0, 255]).unwrap();
        let (id, blob) = engine.discard_file(name, true).unwrap().unwrap();
        let mut history = UndoManager::new();
        history.push(
            "discard",
            UndoActionKind::DiscardUntracked {
                file_path: name.into(),
                recovery_id: id,
                blob,
            },
        );
        assert!(!path.exists());
        std::fs::write(&path, "new").unwrap();
        assert!(history.undo(&engine).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        std::fs::remove_file(&path).unwrap();
        history.undo(&engine).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), [0, 255]);
        std::fs::write(&path, "edited after restore").unwrap();
        assert!(history.redo(&engine).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"edited after restore");
        std::fs::write(&path, [0, 255]).unwrap();
        history.redo(&engine).unwrap();
        assert!(!path.exists());
        history.undo(&engine).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), [0, 255]);
        std::fs::remove_dir_all(&engine.repo_path).unwrap();
    }

    #[test]
    fn file_operations_preserve_unicode_whitespace_and_renames() {
        let engine = file_test_repo();
        let root = &engine.repo_path;
        let src = " 한글 파일.txt";
        let dest = "바꾼 이름.txt";
        std::fs::write(root.join(src), "contents\n").unwrap();
        let status = engine.working_tree_status().unwrap();
        assert_eq!(status.unstaged[0].path, src);
        engine.stage_file(&status.unstaged[0].path).unwrap();
        let diff = engine.file_diff(src, true, false).unwrap();
        assert_eq!(diff.path, src);
        engine.unstage_file(src).unwrap();
        assert!(engine.working_tree_status().unwrap().staged.is_empty());
        engine.stage_file(src).unwrap();
        engine.commit("add", false, false).unwrap();
        std::fs::rename(root.join(src), root.join(dest)).unwrap();
        engine.stage_all().unwrap();
        std::fs::write(root.join(dest), "modified\n").unwrap();
        let status = engine.working_tree_status().unwrap();
        assert_eq!(status.staged[0].path, dest);
        assert_eq!(status.staged[0].old_path.as_deref(), Some(src));
        assert_eq!(status.unstaged[0].path, dest);
        assert_eq!(engine.file_diff(dest, false, false).unwrap().path, dest);
        engine.unstage_file(dest).unwrap();
        assert!(engine.working_tree_status().unwrap().staged.is_empty());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn file_operations_round_trip_hunk_and_lines_without_final_newline() {
        let engine = file_test_repo();
        let name = "한글 파일.txt";
        let path = engine.repo_path.join(name);
        let before = "line 1\r\nbefore";
        let after = "line 1\r\nafter";
        std::fs::write(&path, before).unwrap();
        engine.stage_file(name).unwrap();
        engine.commit("base", false, false).unwrap();
        std::fs::write(&path, after).unwrap();
        let diff = engine.file_diff(name, false, false).unwrap();
        let index_content = || engine.run_git(&["show", &format!(":{name}")]).unwrap();
        engine.stage_hunk(&diff, 0).unwrap();
        assert_eq!(index_content(), after);
        let staged = engine.file_diff(name, true, false).unwrap();
        engine.unstage_lines(&staged, 0, &[1, 2]).unwrap();
        assert_eq!(index_content(), before);
        engine.stage_lines(&diff, 0, &[1, 2]).unwrap();
        assert_eq!(index_content(), after);
        engine.unstage_hunk(&staged, 0).unwrap();
        engine.discard_hunk(&diff, 0).unwrap();
        assert_eq!(std::fs::read_to_string(path).unwrap(), before);
        // The marker must survive even when its line is only context.
        std::fs::write(engine.repo_path.join(name), "added\r\nline 1\r\nbefore").unwrap();
        let diff = engine.file_diff(name, false, false).unwrap();
        engine.stage_lines(&diff, 0, &[0]).unwrap();
        assert_eq!(index_content(), "added\r\nline 1\r\nbefore");
        let staged = engine.file_diff(name, true, false).unwrap();
        engine.unstage_lines(&staged, 0, &[0]).unwrap();
        assert_eq!(index_content(), before);
        std::fs::remove_dir_all(&engine.repo_path).unwrap();
    }

    #[test]
    fn file_operations_reject_binary_edits_unsafe_paths_and_stale_discard() {
        let engine = file_test_repo();
        let root = &engine.repo_path;
        std::fs::create_dir(root.join("folder")).unwrap();
        std::fs::write(root.join("folder/binary"), [0x00, 0xff]).unwrap();
        assert!(engine.file_diff("folder/binary", false, true).unwrap().is_binary);
        assert!(engine.write_working_file("folder/binary", "").is_err());
        for path in ["folder", ".git/config", "folder/../.git/config"] {
            assert!(engine.working_file_path(path).is_err());
            assert!(engine.discard_file(path, true).is_err());
        }
        engine.stage_file("folder/binary").unwrap();
        assert!(engine.discard_file("folder/binary", true).is_err());
        assert_eq!(std::fs::read(root.join("folder/binary")).unwrap(), [0, 255]);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn end_to_end_git_workflow_init_commit_branch_stash_gitflow_undo() {
        let dir = std::env::temp_dir().join(format!("git_hedgehog_test_{}", uuid::Uuid::new_v4()));
        let engine = GitEngine::init_repo(&dir, "main").expect("git init");
        engine.run_git(&["config", "user.name", "Hedgehog CI"]).unwrap();
        engine
            .run_git(&["config", "user.email", "ci@git-hedgehog.app"])
            .unwrap();

        // 1. Create file, check status, stage, commit
        std::fs::write(dir.join("README.md"), "# GitHedgehog\nline 2\n").unwrap();
        let st = engine.working_tree_status().unwrap();
        assert_eq!(st.unstaged.len(), 1);
        engine.stage_all().unwrap();
        engine.commit("Initial commit", false, false).unwrap();

        // 2. Branch, commit, merge, commit graph layout
        engine.create_branch("feature/demo", None, true).unwrap();
        std::fs::write(dir.join("feat.txt"), "hello feature\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("Add feature file", false, false).unwrap();

        let mut undo = UndoManager::new();
        undo.push(
            "Checkout main",
            UndoActionKind::Checkout {
                from_ref: "feature/demo".into(),
                to_ref: "main".into(),
                from_oid: None,
                to_oid: None,
            },
        );
        engine.checkout("main").unwrap();
        assert_eq!(engine.summary().unwrap().head_branch.as_deref(), Some("main"));

        // 3. Undo checkout returns to feature/demo, Redo returns to main
        undo.undo(&engine).unwrap();
        assert_eq!(
            engine.summary().unwrap().head_branch.as_deref(),
            Some("feature/demo")
        );
        undo.redo(&engine).unwrap();
        assert_eq!(engine.summary().unwrap().head_branch.as_deref(), Some("main"));

        engine.merge("feature/demo", true).unwrap();
        let graph = engine.load_commit_graph(50, 0, None).unwrap();
        assert_eq!(graph.len(), 3);

        // 4. Stash push & pop
        std::fs::write(dir.join("README.md"), "# GitHedgehog\nmodified\n").unwrap();
        engine.stash_push(Some("wip stash"), true).unwrap();
        assert_eq!(engine.list_stashes().unwrap().len(), 1);
        engine.stash_pop(0).unwrap();
        assert_eq!(engine.list_stashes().unwrap().len(), 0);

        // 5. GitFlow init & start feature
        engine.discard_file("README.md", false).unwrap();
        GitFlow::init(&engine, &GitFlowConfig::default()).unwrap();
        let gf_br = GitFlow::start_feature(&engine, "payments").unwrap();
        assert_eq!(gf_br, "feature/payments");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn list_refs_excludes_symbolic_remote_head() {
        let base =
            std::env::temp_dir().join(format!("git_hedgehog_remote_head_test_{}", uuid::Uuid::new_v4()));
        let upstream = base.join("upstream");
        let clone_dir = base.join("clone");

        let src = GitEngine::init_repo(&upstream, "main").expect("init upstream");
        src.run_git(&["config", "user.name", "Hedgehog CI"]).unwrap();
        src.run_git(&["config", "user.email", "ci@git-hedgehog.app"])
            .unwrap();
        std::fs::write(upstream.join("README.md"), "# Upstream\n").unwrap();
        src.stage_all().unwrap();
        src.commit("Initial commit", false, false).unwrap();

        let cloned = GitEngine::clone_repo(&upstream.to_string_lossy(), &clone_dir).expect("clone repo");
        // Ensure origin/HEAD symbolic ref exists just like a standard GitHub clone
        let _ = cloned.run_git(&["remote", "set-head", "origin", "main"]);

        let refs = cloned.list_refs().expect("list refs");
        let remote_names: Vec<&str> = refs
            .iter()
            .filter(|r| r.kind == RefKind::RemoteBranch)
            .map(|r| r.name.as_str())
            .collect();

        assert!(
            remote_names.contains(&"origin/main"),
            "expected origin/main in remote branches, got: {remote_names:?}"
        );
        assert!(
            !remote_names.contains(&"origin"),
            "bare remote alias 'origin' (refs/remotes/origin/HEAD) must be excluded: {remote_names:?}"
        );
        assert!(
            !remote_names.iter().any(|n| n.ends_with("/HEAD")),
            "symbolic remote HEAD must be excluded: {remote_names:?}"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn merge_commit_diff_shows_changes_and_continue_is_noninteractive() {
        let engine = file_test_repo();
        std::fs::write(engine.repo_path.join("conflict.txt"), "base\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("base", false, false).unwrap();

        engine.create_branch("feat", None, true).unwrap();
        std::fs::write(engine.repo_path.join("conflict.txt"), "feat change\n").unwrap();
        std::fs::write(engine.repo_path.join("extra.txt"), "extra\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("feat work", false, false).unwrap();

        engine.checkout("main").unwrap();
        std::fs::write(engine.repo_path.join("conflict.txt"), "main change\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("main work", false, false).unwrap();

        assert!(engine.merge("feat", true).is_err());
        assert_eq!(engine.detect_repo_state(), RepoState::Merging);

        // Resolve conflict and continue without interactive editor hanging/failing
        std::fs::write(engine.repo_path.join("conflict.txt"), "resolved\n").unwrap();
        engine.stage_file("conflict.txt").unwrap();
        engine.merge_continue().unwrap();
        assert_eq!(engine.detect_repo_state(), RepoState::Clean);

        let merge_diffs = engine.commit_diff("HEAD").unwrap();
        assert!(
            merge_diffs.iter().any(|d| d.path == "extra.txt"),
            "merge commit_diff must include changes from merged branch, got: {:?}",
            merge_diffs.iter().map(|d| &d.path).collect::<Vec<_>>()
        );

        // Verify stash_diff returns changes cleanly
        std::fs::write(engine.repo_path.join("extra.txt"), "stashed edit\n").unwrap();
        engine.stash_push(Some("test stash"), true).unwrap();
        let stash_diffs = engine.stash_diff(0).unwrap();
        assert!(stash_diffs.iter().any(|d| d.path == "extra.txt"));

        // Verify partial line staging after a file without a trailing newline
        std::fs::write(engine.repo_path.join("no_nl.txt"), "first").unwrap();
        engine.stage_file("no_nl.txt").unwrap();
        engine.commit("add no_nl", false, false).unwrap();
        std::fs::write(engine.repo_path.join("no_nl.txt"), "first\nsecond\n").unwrap();
        let diff = engine.file_diff("no_nl.txt", false, false).unwrap();
        // Stage only `+second` (index 2: -first, +first, +second)
        engine.stage_lines(&diff, 0, &[2]).unwrap();
        assert_eq!(
            engine.run_git(&["show", ":no_nl.txt"]).unwrap(),
            "first\nsecond\n"
        );

        std::fs::remove_dir_all(&engine.repo_path).unwrap();
    }

    #[test]
    fn stash_oid_guard_live_branch_delete_and_lossless_bounded_cloud_patch() {
        let engine = file_test_repo();
        std::fs::write(engine.repo_path.join("a.txt"), "base\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("base", false, false).unwrap();

        // 1. Stash OID guard prevents dropping the wrong stash after indices shift
        std::fs::write(engine.repo_path.join("a.txt"), "first stash\n").unwrap();
        engine.stash_push(Some("stash-one"), false).unwrap();
        let stashes_v1 = engine.list_stashes().unwrap();
        assert_eq!(stashes_v1.len(), 1);
        let first_oid = stashes_v1[0].oid.clone();

        std::fs::write(engine.repo_path.join("a.txt"), "second stash\n").unwrap();
        engine.stash_push(Some("stash-two"), false).unwrap();
        let stashes_v2 = engine.list_stashes().unwrap();
        assert_eq!(stashes_v2.len(), 2);
        // `stash@{0}` is now stash-two, so checked drop with stash-one's OID MUST fail!
        assert!(engine.stash_drop_checked(0, &first_oid).is_err());
        assert_eq!(engine.list_stashes().unwrap().len(), 2);
        // Checked drop at the true index (1) succeeds.
        engine.stash_drop_checked(1, &first_oid).unwrap();
        assert_eq!(engine.list_stashes().unwrap().len(), 1);

        // 2. Branch force-delete returns the live tip OID (not a stale UI snapshot)
        engine.create_branch("feature-live", None, true).unwrap();
        std::fs::write(engine.repo_path.join("a.txt"), "commit 1\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("commit 1", false, false).unwrap();
        std::fs::write(engine.repo_path.join("a.txt"), "commit 2\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("commit 2", false, false).unwrap();
        let latest_tip = engine.run_git(&["rev-parse", "HEAD"]).unwrap().trim().to_string();
        engine.checkout("main").unwrap();
        let deleted_oid = engine.delete_branch_returning_oid("feature-live", true).unwrap();
        assert_eq!(deleted_oid, latest_tip);

        // 3. Non-UTF-8 (CP949/EUC-KR) file round-trips losslessly through export_wip_patch + apply_patch
        let cp949_base: &[u8] = b"\xb0\xa1\xb3\xaa\xb4\xd9\n"; // "가나다\n" in CP949/EUC-KR
        let cp949_edit: &[u8] = b"\xb0\xa1\xb3\xaa\xb4\xd9\n\xb6\xf3\xb8\xb6\xb9\xd9\n"; // + "라마바\n"
        std::fs::write(engine.repo_path.join("cp949.txt"), cp949_base).unwrap();
        engine.stage_file("cp949.txt").unwrap();
        engine.commit("add cp949", false, false).unwrap();

        std::fs::write(engine.repo_path.join("cp949.txt"), cp949_edit).unwrap();
        let exported = engine.export_wip_patch().unwrap();
        assert!(exported.starts_with("HEDGEHOG-RAW-PATCH-BASE64-V1\n"));
        let (preview, was_raw) = crate::git_exec::decode_patch_for_preview(&exported);
        assert!(was_raw && preview.contains("cp949.txt"));

        engine.discard_file("cp949.txt", false).unwrap();
        assert_eq!(
            std::fs::read(engine.repo_path.join("cp949.txt")).unwrap(),
            cp949_base
        );
        engine.apply_patch(&exported).unwrap();
        assert_eq!(
            std::fs::read(engine.repo_path.join("cp949.txt")).unwrap(),
            cp949_edit
        );
        engine.discard_file("cp949.txt", false).unwrap();

        // 4. Streaming 4 MiB ceiling rejects oversized Cloud Patches cleanly
        let big = vec![b'x'; 5 * 1024 * 1024];
        std::fs::write(engine.repo_path.join("a.txt"), &big).unwrap();
        let err = engine.export_wip_patch().unwrap_err();
        assert!(err.to_string().contains("4 MiB"), "got: {err}");

        std::fs::remove_dir_all(&engine.repo_path).unwrap();
    }

    #[test]
    fn pr_checkout_guards_ignored_files_patch_guards_branch_and_preview_bounds_single_line() {
        let engine = file_test_repo();
        std::fs::write(engine.repo_path.join(".gitignore"), ".env\nignored_dir/\n").unwrap();
        std::fs::write(engine.repo_path.join("base.txt"), "base\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("initial", false, false).unwrap();

        let origin_path = std::env::temp_dir().join(format!("hedgehog_ign_origin_{}", uuid::Uuid::new_v4()));
        let peer_dir = std::env::temp_dir().join(format!("hedgehog_ign_peer_{}", uuid::Uuid::new_v4()));
        engine
            .run_git(&["init", "--bare", "-b", "main", origin_path.to_str().unwrap()])
            .unwrap();
        engine
            .add_remote("origin", origin_path.to_str().unwrap())
            .unwrap();
        engine.push_branch("origin", "main", "main", true).unwrap();

        // Peer creates a PR commit that force-adds `.env` (which is ignored locally in `engine`)
        GitEngine::clone_repo(origin_path.to_str().unwrap(), &peer_dir).unwrap();
        let peer = GitEngine::open(&peer_dir).unwrap();
        peer.run_git(&["config", "user.name", "Peer"]).unwrap();
        peer.run_git(&["config", "user.email", "peer@git-hedgehog.app"])
            .unwrap();
        peer.run_git(&["config", "commit.gpgSign", "false"]).unwrap();
        peer.create_branch("pr-branch", None, true).unwrap();
        std::fs::write(peer_dir.join(".env"), "PR_OVERWRITE=1\n").unwrap();
        peer.run_git(&["add", "-f", ".env"]).unwrap();
        peer.commit("commit ignored file in PR", false, false).unwrap();
        peer.run_git(&["push", "origin", "HEAD:refs/pull/77/head"])
            .unwrap();

        // Local repo has an ignored `.env` file with precious local secrets
        std::fs::write(engine.repo_path.join(".env"), "MY_LOCAL_SECRET=keep\n").unwrap();
        let err = engine.checkout_pull_request("origin", 77).unwrap_err();
        assert!(
            err.to_string().contains(".env"),
            "expected ignored-file guard error mentioning .env, got: {err}"
        );
        assert_eq!(
            std::fs::read_to_string(engine.repo_path.join(".env")).unwrap(),
            "MY_LOCAL_SECRET=keep\n",
            "local .gitignore'd file must NEVER be overwritten by PR checkout"
        );
        assert_eq!(engine.current_branch_name().unwrap().as_deref(), Some("main"));

        // 2. apply_patch_for_head rejects applying if branch changed mid-download
        let (branch_before, oid_before) = engine.head_snapshot();
        assert_eq!(branch_before.as_deref(), Some("main"));
        std::fs::write(engine.repo_path.join("base.txt"), "patched\n").unwrap();
        let patch = engine.export_wip_patch().unwrap();
        engine.discard_file("base.txt", false).unwrap();

        engine.create_branch("other", None, true).unwrap();
        let apply_err = engine
            .apply_patch_for_head(&patch, branch_before.as_deref(), oid_before.as_deref())
            .unwrap_err();
        assert!(
            apply_err.to_string().contains("changed"),
            "expected head-changed error, got: {apply_err}"
        );
        assert_eq!(
            std::fs::read_to_string(engine.repo_path.join("base.txt")).unwrap(),
            "base\n",
            "rejected patch must not modify the other branch"
        );

        // Switching back to main allows apply_patch_for_head to succeed
        engine.checkout("main").unwrap();
        engine
            .apply_patch_for_head(&patch, branch_before.as_deref(), oid_before.as_deref())
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(engine.repo_path.join("base.txt")).unwrap(),
            "patched\n"
        );

        // 3. 4 MiB single-line patch preview must truncate rather than cloning 4 MiB
        let single_line = format!("+{}", "A".repeat(4 * 1024 * 1024));
        let preview = crate::git_exec::build_cloud_patch_preview(&single_line, 200);
        assert_eq!(preview.total_lines, 1);
        assert_eq!(preview.lines.len(), 1);
        assert!(preview.truncated);
        assert!(
            preview.lines[0].len() < 1024,
            "single-line preview must be bounded, got {} bytes",
            preview.lines[0].len()
        );

        std::fs::remove_dir_all(&peer_dir).unwrap();
        std::fs::remove_dir_all(&origin_path).unwrap();
        std::fs::remove_dir_all(&engine.repo_path).unwrap();
    }

    #[test]
    fn worktree_ignored_guard_pr_squash_override_status_v2_and_subdir_lfs() {
        let engine = file_test_repo();
        std::fs::write(engine.repo_path.join(".gitignore"), ".env\n").unwrap();
        std::fs::write(engine.repo_path.join("base.txt"), "v1\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("initial", false, false).unwrap();

        // 1. Safe worktree removal must NOT delete `.gitignore`d local files
        let wt_dir = std::env::temp_dir().join(format!("hedgehog_wt_ign_{}", uuid::Uuid::new_v4()));
        engine.add_worktree(&wt_dir, "wt-branch", true).unwrap();
        std::fs::write(wt_dir.join(".env"), "WT_SECRET=1\n").unwrap();
        let wt_err = engine.remove_worktree(&wt_dir, false).unwrap_err();
        assert!(wt_err.to_string().contains(".env"), "got: {wt_err}");
        assert_eq!(
            std::fs::read_to_string(wt_dir.join(".env")).unwrap(),
            "WT_SECRET=1\n",
            "ignored file inside worktree must remain intact after rejected safe removal"
        );
        // Explicit force removal succeeds
        engine.remove_worktree(&wt_dir, true).unwrap();
        assert!(!wt_dir.exists());

        // 2. Normal checkout also protects `.gitignore`d local files
        engine.create_branch("tracks-env", None, true).unwrap();
        std::fs::write(engine.repo_path.join(".env"), "FROM_BRANCH=1\n").unwrap();
        engine.run_git(&["add", "-f", ".env"]).unwrap();
        engine.commit("track .env", false, false).unwrap();
        engine.checkout("main").unwrap();
        std::fs::write(engine.repo_path.join(".env"), "MY_LOCAL=keep\n").unwrap();
        let co_err = engine.checkout("tracks-env").unwrap_err();
        assert!(co_err.to_string().contains(".env"), "got: {co_err}");
        assert_eq!(
            std::fs::read_to_string(engine.repo_path.join(".env")).unwrap(),
            "MY_LOCAL=keep\n"
        );
        std::fs::remove_file(engine.repo_path.join(".env")).unwrap();

        // 3. PR fast-forward update must advance HEAD even if branch mergeoptions has --squash
        let origin_path = std::env::temp_dir().join(format!("hedgehog_sq_origin_{}", uuid::Uuid::new_v4()));
        let peer_dir = std::env::temp_dir().join(format!("hedgehog_sq_peer_{}", uuid::Uuid::new_v4()));
        engine
            .run_git(&["init", "--bare", "-b", "main", origin_path.to_str().unwrap()])
            .unwrap();
        engine
            .add_remote("origin", origin_path.to_str().unwrap())
            .unwrap();
        engine.push_branch("origin", "main", "main", true).unwrap();
        GitEngine::clone_repo(origin_path.to_str().unwrap(), &peer_dir).unwrap();
        let peer = GitEngine::open(&peer_dir).unwrap();
        peer.run_git(&["config", "user.name", "Peer"]).unwrap();
        peer.run_git(&["config", "user.email", "peer@git-hedgehog.app"])
            .unwrap();
        peer.run_git(&["config", "commit.gpgSign", "false"]).unwrap();
        peer.create_branch("pr-sq", None, true).unwrap();
        std::fs::write(peer_dir.join("pr.txt"), "v1\n").unwrap();
        peer.stage_all().unwrap();
        peer.commit("pr commit 1", false, false).unwrap();
        peer.run_git(&["push", "origin", "HEAD:refs/pull/88/head"])
            .unwrap();
        engine.checkout_pull_request("origin", 88).unwrap();
        engine
            .run_git(&["config", "--local", "branch.pr/88.mergeoptions", "--squash"])
            .unwrap();
        std::fs::write(peer_dir.join("pr.txt"), "v2\n").unwrap();
        peer.stage_all().unwrap();
        peer.commit("pr commit 2", false, false).unwrap();
        let pr_v2_oid = peer.run_git(&["rev-parse", "HEAD"]).unwrap().trim().to_string();
        peer.run_git(&["push", "origin", "HEAD:refs/pull/88/head"])
            .unwrap();
        engine.checkout_pull_request("origin", 88).unwrap();
        assert_eq!(
            engine.run_git(&["rev-parse", "HEAD"]).unwrap().trim(),
            pr_v2_oid,
            "PR update must advance HEAD despite --squash mergeoptions"
        );
        assert_eq!(engine.detect_repo_state(), RepoState::Clean);

        // 4. working_tree_status_with_head parses branch, OID, staged, unstaged, rename, untracked in 1 spawn
        engine.checkout("main").unwrap();
        std::fs::write(engine.repo_path.join("base.txt"), "modified\n").unwrap();
        engine.stage_file("base.txt").unwrap();
        std::fs::write(engine.repo_path.join("untracked file.txt"), "hi\n").unwrap();
        let v2 = engine.working_tree_status_with_head().unwrap();
        assert_eq!(v2.head_branch.as_deref(), Some("main"));
        assert_eq!(
            v2.head_oid.as_deref(),
            Some(engine.run_git(&["rev-parse", "HEAD"]).unwrap().trim())
        );
        assert!(v2.status.staged.iter().any(|f| f.path == "base.txt"));
        assert!(
            v2.status
                .unstaged
                .iter()
                .any(|f| f.path == "untracked file.txt" && f.kind == FileChangeKind::Untracked)
        );
        engine.unstage_all().unwrap();
        engine.discard_file("base.txt", false).unwrap();
        std::fs::remove_file(engine.repo_path.join("untracked file.txt")).unwrap();

        // 5. Subdirectory `.gitattributes` with `filter=lfs` is detected by has_lfs_markers
        assert!(!engine.has_lfs_markers());
        std::fs::create_dir_all(engine.repo_path.join("assets/textures")).unwrap();
        std::fs::write(
            engine.repo_path.join("assets/textures/.gitattributes"),
            "*.psd filter=lfs diff=lfs merge=lfs -text\n",
        )
        .unwrap();
        engine.stage_all().unwrap();
        assert!(
            engine.has_lfs_markers(),
            "tracked subdirectory .gitattributes with filter=lfs must be detected"
        );

        std::fs::remove_dir_all(&peer_dir).unwrap();
        std::fs::remove_dir_all(&origin_path).unwrap();
        std::fs::remove_dir_all(&engine.repo_path).unwrap();
    }

    #[test]
    fn checkout_merge_ignored_guard_remote_ref_disambiguation_and_anchored_history() {
        let engine = file_test_repo();
        std::fs::write(engine.repo_path.join(".gitignore"), "secret.env\n").unwrap();
        std::fs::write(engine.repo_path.join("a.txt"), "c1\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("c1", false, false).unwrap();
        let c1_oid = engine.run_git(&["rev-parse", "HEAD"]).unwrap().trim().to_string();

        // Branch `topic` force-adds `secret.env` (which is ignored on `main`).
        engine.create_branch("topic", None, true).unwrap();
        std::fs::write(engine.repo_path.join("secret.env"), "TOPIC_VALUE\n").unwrap();
        engine.run_git(&["add", "-f", "secret.env"]).unwrap();
        engine.commit("topic adds secret.env", false, false).unwrap();
        let topic_oid = engine.run_git(&["rev-parse", "HEAD"]).unwrap().trim().to_string();

        engine.checkout("main").unwrap();
        std::fs::write(engine.repo_path.join("secret.env"), "MY_LOCAL_SECRET\n").unwrap();

        // 1. Both normal checkout AND merge must refuse to overwrite the ignored local file.
        let co_err = engine
            .checkout("topic")
            .expect_err("checkout must refuse to overwrite ignored local file");
        assert!(
            co_err.to_string().contains("secret.env"),
            "unexpected error: {co_err}"
        );
        assert_eq!(
            std::fs::read_to_string(engine.repo_path.join("secret.env")).unwrap(),
            "MY_LOCAL_SECRET\n"
        );

        let merge_err = engine
            .merge("refs/heads/topic", false)
            .expect_err("merge must refuse to overwrite ignored local file");
        assert!(
            merge_err.to_string().contains("secret.env"),
            "unexpected error: {merge_err}"
        );
        assert_eq!(
            std::fs::read_to_string(engine.repo_path.join("secret.env")).unwrap(),
            "MY_LOCAL_SECRET\n"
        );
        std::fs::remove_file(engine.repo_path.join("secret.env")).unwrap();

        // 2. Checkout via canonical `refs/remotes/origin/feat` targets remote commit even when
        // a local branch literally named `origin/feat` exists at a different commit.
        engine
            .run_git(&["update-ref", "refs/remotes/origin/feat", &topic_oid])
            .unwrap();
        engine.run_git(&["branch", "origin/feat", &c1_oid]).unwrap();
        engine.checkout("refs/remotes/origin/feat").unwrap();
        assert_eq!(
            engine.run_git(&["rev-parse", "HEAD"]).unwrap().trim(),
            topic_oid,
            "canonical remote ref checkout must not be hijacked by same-named local branch"
        );
        assert!(
            engine.current_branch_name().unwrap().is_none(),
            "checking out refs/remotes/... must detach at the remote commit rather than attaching to local origin/feat"
        );

        // 3. Anchored commit history loads a target OID and paginates older ancestors via skip.
        engine.checkout("main").unwrap();
        for i in 2..=5 {
            std::fs::write(engine.repo_path.join("a.txt"), format!("c{i}\n")).unwrap();
            engine.stage_all().unwrap();
            engine.commit(&format!("c{i}"), false, false).unwrap();
        }
        let anchored_page1 = engine.load_commit_page_from_rev(&c1_oid, 10, 0, None).unwrap();
        assert_eq!(anchored_page1.len(), 1);
        assert_eq!(anchored_page1[0].oid, c1_oid);

        let head_oid = engine.run_git(&["rev-parse", "HEAD"]).unwrap().trim().to_string();
        let skip_page = engine.load_commit_page_from_rev(&head_oid, 2, 2, None).unwrap();
        assert_eq!(skip_page.len(), 2);
        assert_eq!(skip_page[0].subject, "c3");
        assert_eq!(skip_page[1].subject, "c2");

        std::fs::remove_dir_all(&engine.repo_path).unwrap();
    }

    #[test]
    fn pull_all_modes_and_pr_update_with_changing_gitignore_protect_local_files() {
        let engine = file_test_repo();
        std::fs::write(engine.repo_path.join(".gitignore"), "ignored.local\n").unwrap();
        std::fs::write(engine.repo_path.join("base.txt"), "base\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("base", false, false).unwrap();

        let origin_dir = std::env::temp_dir().join(format!("hedgehog_origin_{}", uuid::Uuid::new_v4()));
        engine
            .run_git(&["init", "--bare", "-b", "main", origin_dir.to_str().unwrap()])
            .unwrap();
        engine.add_remote("origin", origin_dir.to_str().unwrap()).unwrap();
        engine.push_branch("origin", "main", "main", true).unwrap();

        // Peer pushes a commit on `main` that force-adds `ignored.local`.
        let peer_dir = std::env::temp_dir().join(format!("hedgehog_peer_{}", uuid::Uuid::new_v4()));
        GitEngine::clone_repo(origin_dir.to_str().unwrap(), &peer_dir).unwrap();
        let peer = GitEngine::open(&peer_dir).unwrap();
        peer.run_git(&["config", "user.name", "Peer"]).unwrap();
        peer.run_git(&["config", "user.email", "peer@example.com"])
            .unwrap();
        peer.run_git(&["config", "commit.gpgSign", "false"]).unwrap();
        std::fs::write(peer_dir.join("ignored.local"), "REMOTE_OVERWRITE\n").unwrap();
        peer.run_git(&["add", "-f", "ignored.local"]).unwrap();
        peer.commit("remote force adds ignored.local", false, false)
            .unwrap();
        peer.push_branch("origin", "main", "main", false).unwrap();

        // 1. Pull (Merge, FastForwardOnly, Rebase) must ALL refuse to overwrite local `ignored.local`.
        std::fs::write(engine.repo_path.join("ignored.local"), "KEEP_ME\n").unwrap();
        for mode in [PullMode::Merge, PullMode::FastForwardOnly, PullMode::Rebase] {
            let err = engine
                .pull(mode)
                .expect_err("pull must refuse to overwrite ignored local file");
            assert!(
                err.to_string().contains("ignored.local"),
                "mode={mode:?} err={err}"
            );
            assert_eq!(
                std::fs::read_to_string(engine.repo_path.join("ignored.local")).unwrap(),
                "KEEP_ME\n",
                "mode={mode:?} must leave local ignored file intact"
            );
            assert_eq!(engine.detect_repo_state(), RepoState::Clean);
        }
        std::fs::remove_file(engine.repo_path.join("ignored.local")).unwrap();

        // 2. PR update when `.gitignore` differs between `main` (does NOT ignore `env.local`),
        // `pr/99` v1 (adds `env.local` to `.gitignore`), and `pr/99` v2 (force-tracks `env.local`).
        peer.create_branch("pr-src", None, true).unwrap();
        std::fs::write(peer_dir.join(".gitignore"), "ignored.local\nenv.local\n").unwrap();
        peer.stage_all().unwrap();
        peer.commit("pr v1 ignores env.local", false, false).unwrap();
        peer.run_git(&["push", "origin", "HEAD:refs/pull/99/head"])
            .unwrap();

        // Check out PR v1, then return to `main` (whose `.gitignore` does NOT ignore `env.local`).
        engine.checkout_pull_request("origin", 99).unwrap();
        engine.checkout("main").unwrap();
        assert_eq!(engine.current_branch_name().unwrap().as_deref(), Some("main"));

        // Peer updates PR #99 to force-track `env.local`.
        std::fs::write(peer_dir.join("env.local"), "FROM_PR_V2\n").unwrap();
        peer.run_git(&["add", "-f", "env.local"]).unwrap();
        peer.commit("pr v2 force adds env.local", false, false).unwrap();
        peer.run_git(&["push", "-f", "origin", "HEAD:refs/pull/99/head"])
            .unwrap();

        // User creates local untracked `env.local` while on `main`, then updates PR #99.
        std::fs::write(engine.repo_path.join("env.local"), "USER_LOCAL_ENV\n").unwrap();
        let pr_err = engine
            .checkout_pull_request("origin", 99)
            .expect_err("PR update must refuse to overwrite untracked file ignored on PR branch");
        assert!(pr_err.to_string().contains("env.local"), "got: {pr_err}");
        assert_eq!(
            std::fs::read_to_string(engine.repo_path.join("env.local")).unwrap(),
            "USER_LOCAL_ENV\n",
            "local file must be preserved untouched"
        );
        assert_eq!(
            engine.current_branch_name().unwrap().as_deref(),
            Some("main"),
            "HEAD must stay on main when pre-check rejects PR update"
        );

        std::fs::remove_dir_all(&peer_dir).unwrap();
        std::fs::remove_dir_all(&origin_dir).unwrap();
        std::fs::remove_dir_all(&engine.repo_path).unwrap();
    }

    #[test]
    fn case_insensitive_checkout_deleted_remote_pull_and_retracted_pull_rebase() {
        let engine = file_test_repo();
        std::fs::write(engine.repo_path.join(".gitignore"), "*.env\n").unwrap();
        std::fs::write(engine.repo_path.join("a.txt"), "base\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("base", false, false).unwrap();
        let base_oid = engine.run_git(&["rev-parse", "HEAD"]).unwrap().trim().to_string();

        // 1. Windows/case-insensitive checkout: `SECRET.env` on disk vs `secret.env` in target branch.
        #[cfg(target_os = "windows")]
        {
            engine.create_branch("adds-lower", None, true).unwrap();
            std::fs::write(engine.repo_path.join("secret.env"), "TRACKED_LOWER\n").unwrap();
            engine.run_git(&["add", "-f", "secret.env"]).unwrap();
            engine.commit("track secret.env", false, false).unwrap();
            engine.checkout("main").unwrap();

            // Create UPPERCASE local ignored file `SECRET.env` on disk.
            std::fs::write(engine.repo_path.join("SECRET.env"), "KEEP_UPPER_SECRET\n").unwrap();
            let err = engine
                .checkout("adds-lower")
                .expect_err("case-mismatched SECRET.env must block checkout of secret.env");
            assert!(
                err.to_string().to_ascii_lowercase().contains("secret.env"),
                "got: {err}"
            );
            assert_eq!(
                std::fs::read_to_string(engine.repo_path.join("SECRET.env")).unwrap(),
                "KEEP_UPPER_SECRET\n"
            );
            std::fs::remove_file(engine.repo_path.join("SECRET.env")).unwrap();
        }

        // Set up bare origin + peer.
        let origin_dir = std::env::temp_dir().join(format!("hedgehog_origin2_{}", uuid::Uuid::new_v4()));
        engine
            .run_git(&["init", "--bare", "-b", "main", origin_dir.to_str().unwrap()])
            .unwrap();
        engine.add_remote("origin", origin_dir.to_str().unwrap()).unwrap();
        engine.push_branch("origin", "main", "main", true).unwrap();

        let peer_dir = std::env::temp_dir().join(format!("hedgehog_peer2_{}", uuid::Uuid::new_v4()));
        GitEngine::clone_repo(origin_dir.to_str().unwrap(), &peer_dir).unwrap();
        let peer = GitEngine::open(&peer_dir).unwrap();
        for (k, v) in [
            ("user.name", "Peer"),
            ("user.email", "peer@example.com"),
            ("commit.gpgSign", "false"),
        ] {
            peer.run_git(&["config", k, v]).unwrap();
        }

        // 2. Deleted remote branch Pull must fail instead of fast-forwarding to a stale commit!
        engine.create_branch("ephemeral", Some(&base_oid), true).unwrap();
        engine
            .push_branch("origin", "ephemeral", "ephemeral", true)
            .unwrap();
        peer.run_git(&["fetch", "origin"]).unwrap();
        peer.create_branch("ephemeral", Some("refs/remotes/origin/ephemeral"), true)
            .unwrap();
        std::fs::write(peer_dir.join("stale.txt"), "stale\n").unwrap();
        peer.stage_all().unwrap();
        peer.commit("ephemeral v2", false, false).unwrap();
        peer.push_branch("origin", "ephemeral", "ephemeral", false)
            .unwrap();

        // Engine fetches so local `refs/remotes/origin/ephemeral` caches v2, then peer DELETES remote branch.
        engine.run_git(&["fetch", "origin"]).unwrap();
        peer.run_git(&["push", "origin", ":refs/heads/ephemeral"])
            .unwrap();
        assert!(
            engine.pull(PullMode::FastForwardOnly).is_err(),
            "pulling a deleted remote branch must fail rather than fast-forwarding to stale commit"
        );
        assert_eq!(
            engine.run_git(&["rev-parse", "HEAD"]).unwrap().trim(),
            base_oid,
            "HEAD must not advance to a deleted remote branch's stale commit"
        );

        // 3. PullMode::Rebase must NOT resurrect a commit & file retracted on remote (`--fork-point`).
        engine.checkout("main").unwrap();
        peer.checkout("main").unwrap();
        std::fs::write(peer_dir.join("retracted.txt"), "bad commit\n").unwrap();
        peer.stage_all().unwrap();
        peer.commit("retracted commit C", false, false).unwrap();
        peer.push_branch("origin", "main", "main", false).unwrap();

        // Engine pulls C cleanly, then adds local commit D on top of C.
        engine.pull(PullMode::FastForwardOnly).unwrap();
        assert!(engine.repo_path.join("retracted.txt").exists());
        std::fs::write(engine.repo_path.join("local_d.txt"), "keep D\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("local commit D", false, false).unwrap();

        // Peer retracts C by force-pushing `origin/main` back to `base_oid` (plus a replacement commit B2).
        peer.reset(&base_oid, ResetMode::Hard).unwrap();
        std::fs::write(peer_dir.join("replacement.txt"), "good replacement\n").unwrap();
        peer.stage_all().unwrap();
        peer.commit("replacement B2", false, false).unwrap();
        peer.run_git(&["push", "--force", "origin", "main:main"]).unwrap();

        // Engine runs PullMode::Rebase -> must replay ONLY D onto B2, NOT resurrect retracted C!
        engine.pull(PullMode::Rebase).unwrap();
        assert!(engine.repo_path.join("local_d.txt").exists());
        assert!(engine.repo_path.join("replacement.txt").exists());
        assert!(
            !engine.repo_path.join("retracted.txt").exists(),
            "PullMode::Rebase must NOT resurrect retracted commit's file"
        );
        let log_subjects = engine.run_git(&["log", "--format=%s"]).unwrap();
        assert!(
            !log_subjects.contains("retracted commit C"),
            "PullMode::Rebase must NOT resurrect retracted commit C: {log_subjects}"
        );

        std::fs::remove_dir_all(&peer_dir).unwrap();
        std::fs::remove_dir_all(&origin_dir).unwrap();
        std::fs::remove_dir_all(&engine.repo_path).unwrap();
    }

    #[test]
    fn cherry_pick_revert_stash_checkout_dwim_and_relative_worktree_protect_ignored_files() {
        let engine = file_test_repo();
        std::fs::write(engine.repo_path.join(".gitignore"), "secret.env\n").unwrap();
        std::fs::write(engine.repo_path.join("base.txt"), "base\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("init", false, false).unwrap();

        // 1. cherry_pick must refuse to overwrite ignored `secret.env`.
        engine.create_branch("cp-src", None, true).unwrap();
        std::fs::write(engine.repo_path.join("secret.env"), "FROM_CP\n").unwrap();
        engine.run_git(&["add", "-f", "secret.env"]).unwrap();
        engine.commit("force add secret", false, false).unwrap();
        let cp_oid = engine.run_git(&["rev-parse", "HEAD"]).unwrap().trim().to_string();

        // Also prepare a commit that deletes `secret.env` so `revert_commit` would restore it.
        engine.run_git(&["rm", "secret.env"]).unwrap();
        engine.commit("delete secret", false, false).unwrap();
        let del_oid = engine.run_git(&["rev-parse", "HEAD"]).unwrap().trim().to_string();

        engine.checkout("main").unwrap();
        std::fs::write(engine.repo_path.join("secret.env"), "LOCAL_KEEP\n").unwrap();
        assert!(engine.cherry_pick(&cp_oid).is_err());
        assert_eq!(
            std::fs::read_to_string(engine.repo_path.join("secret.env")).unwrap(),
            "LOCAL_KEEP\n"
        );

        // 2. revert_commit must refuse to overwrite ignored `secret.env` when reverting deletion.
        assert!(engine.revert_commit(&del_oid).is_err());
        assert_eq!(
            std::fs::read_to_string(engine.repo_path.join("secret.env")).unwrap(),
            "LOCAL_KEEP\n"
        );

        // 3. stash_apply / stash_pop must refuse to overwrite ignored `secret.env` (and list_stashes works with log.showSignature=true).
        std::fs::remove_file(engine.repo_path.join("secret.env")).unwrap();
        engine.checkout("cp-src").unwrap();
        engine.reset(&cp_oid, ResetMode::Hard).unwrap();
        std::fs::write(engine.repo_path.join("secret.env"), "STASHED_SECRET\n").unwrap();
        engine.stash_push(Some("stash secret"), false).unwrap();
        engine.checkout("main").unwrap();
        std::fs::write(engine.repo_path.join("secret.env"), "LOCAL_KEEP\n").unwrap();

        engine.run_git(&["config", "log.showSignature", "true"]).unwrap();
        let stashes = engine.list_stashes().unwrap();
        assert_eq!(stashes.len(), 1);
        assert!(engine.stash_apply(0).is_err());
        assert!(engine.stash_pop(0).is_err());
        assert_eq!(
            std::fs::read_to_string(engine.repo_path.join("secret.env")).unwrap(),
            "LOCAL_KEEP\n"
        );

        // 4. checkout() DWIM of short remote branch name must guard ignored `secret.env`.
        let origin_dir = std::env::temp_dir().join(format!("hedgehog_dwim_origin_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&origin_dir).unwrap();
        let mut init_bare = std::process::Command::new("git");
        init_bare.current_dir(&origin_dir).args(["init", "--bare"]);
        assert!(init_bare.status().unwrap().success());
        engine.add_remote("origin", origin_dir.to_str().unwrap()).unwrap();
        engine.push_branch("origin", "main", "main", false).unwrap();
        engine
            .run_git(&["push", "origin", &format!("{cp_oid}:refs/heads/remote-secret")])
            .unwrap();
        engine.run_git(&["fetch", "origin"]).unwrap();
        assert!(engine.checkout("remote-secret").is_err());
        assert_eq!(
            std::fs::read_to_string(engine.repo_path.join("secret.env")).unwrap(),
            "LOCAL_KEEP\n"
        );

        // 5. remove_worktree(force=false) with relative path must still guard ignored files.
        let wt_rel = std::path::PathBuf::from(format!("../hedgehog_wt_rel_{}", uuid::Uuid::new_v4()));
        let wt_abs = engine.repo_path.join(&wt_rel);
        engine.add_worktree(&wt_rel, "wt-rel-br", true).unwrap();
        std::fs::write(wt_abs.join("secret.env"), "WT_SECRET\n").unwrap();
        assert!(
            engine.remove_worktree(&wt_rel, false).is_err(),
            "relative worktree path containing ignored files must not bypass guard"
        );
        assert!(wt_abs.join("secret.env").exists());
        engine.remove_worktree(&wt_rel, true).unwrap();

        let _ = std::fs::remove_dir_all(&origin_dir);
        let _ = std::fs::remove_dir_all(&engine.repo_path);
    }

    #[test]
    fn rebase_file_to_dir_history_remote_revert_pull_rebase_and_renamed_hunk_unstage() {
        // 1. Rebase through a file <-> directory transition must NOT delete ignored local files inside that dir.
        let engine = file_test_repo();
        std::fs::write(engine.repo_path.join(".gitignore"), "*.env\n").unwrap();
        std::fs::create_dir_all(engine.repo_path.join("foo")).unwrap();
        std::fs::write(engine.repo_path.join("foo/bar.txt"), "v0\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("c0 dir foo/bar.txt", false, false).unwrap();
        let onto_oid = engine.run_git(&["rev-parse", "HEAD"]).unwrap().trim().to_string();

        // Commit 1: replace directory `foo/` with regular file `foo`.
        std::fs::remove_dir_all(engine.repo_path.join("foo")).unwrap();
        std::fs::write(engine.repo_path.join("foo"), "file foo\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("c1 file foo", false, false).unwrap();

        // Commit 2: replace regular file `foo` back with directory `foo/bar.txt`.
        std::fs::remove_file(engine.repo_path.join("foo")).unwrap();
        std::fs::create_dir_all(engine.repo_path.join("foo")).unwrap();
        std::fs::write(engine.repo_path.join("foo/bar.txt"), "v2\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("c2 dir foo/bar.txt again", false, false).unwrap();

        // Place an ignored local file inside `foo/` and run interactive rebase onto `onto_oid`
        // with plans that actually replay across `c1` (both `[Reword c1, Pick c2]` and
        // `[Pick c1, Reword c2]`) as well as non-interactive rebase onto `onto_oid`.
        std::fs::write(engine.repo_path.join("foo/secret.env"), "KEEP_ME\n").unwrap();
        let base_plan = rebase::plan_interactive_rebase(&engine, &onto_oid).unwrap();
        let mut reword_c1 = base_plan.clone();
        reword_c1[0].action = RebaseAction::Reword;
        reword_c1[0].new_message = Some("c1 file foo reworded".into());
        let rebase_err = rebase::execute_interactive_rebase(&engine, &onto_oid, &reword_c1)
            .expect_err("rewording c1 across file<->dir history must protect ignored foo/secret.env");
        assert!(
            rebase_err.to_string().contains("foo/secret.env"),
            "unexpected error: {rebase_err}"
        );
        let mut reword_c2 = base_plan;
        reword_c2[1].action = RebaseAction::Reword;
        reword_c2[1].new_message = Some("c2 dir foo/bar.txt reworded".into());
        let rebase_err2 = rebase::execute_interactive_rebase(&engine, &onto_oid, &reword_c2)
            .expect_err("rewording c2 (checking out c1) must protect ignored foo/secret.env");
        assert!(
            rebase_err2.to_string().contains("foo/secret.env"),
            "unexpected error: {rebase_err2}"
        );
        assert_eq!(
            std::fs::read_to_string(engine.repo_path.join("foo/secret.env")).unwrap(),
            "KEEP_ME\n"
        );
        std::fs::remove_file(engine.repo_path.join("foo/secret.env")).unwrap();

        // 2. Staged rename (`old.txt` -> `new.txt`) with edits: hunk & line unstage must NOT leave orphan `D old.txt`.
        let lines_v1: Vec<String> = (1..=20).map(|i| format!("line{i}")).collect();
        std::fs::write(
            engine.repo_path.join("old.txt"),
            format!("{}\n", lines_v1.join("\n")),
        )
        .unwrap();
        engine.stage_all().unwrap();
        engine.commit("add old.txt", false, false).unwrap();

        engine.run_git(&["mv", "old.txt", "new.txt"]).unwrap();
        let mut lines_v2 = lines_v1.clone();
        lines_v2[1] = "line2_edited".into();
        lines_v2[18] = "line19_edited".into();
        std::fs::write(
            engine.repo_path.join("new.txt"),
            format!("{}\n", lines_v2.join("\n")),
        )
        .unwrap();
        engine.stage_file("new.txt").unwrap();

        let staged_diff = engine.file_diff("new.txt", true, false).unwrap();
        assert_eq!(staged_diff.old_path.as_deref(), Some("old.txt"));
        assert_eq!(staged_diff.hunks.len(), 2);

        // Unstage hunk 0 (line2_edited): rename old.txt -> new.txt stays intact, hunk 0 moves to unstaged.
        engine.unstage_hunk(&staged_diff, 0).unwrap();
        let staged_diff_after_h0 = engine.file_diff("new.txt", true, false).unwrap();
        assert_eq!(staged_diff_after_h0.old_path.as_deref(), Some("old.txt"));
        assert_eq!(staged_diff_after_h0.hunks.len(), 1);

        // Unstage the remaining hunk via unstage_lines on its changed lines: pure rename stays staged.
        let changed_idx: Vec<usize> = staged_diff_after_h0.hunks[0]
            .lines
            .iter()
            .enumerate()
            .filter_map(|(i, l)| (l.kind != DiffLineKind::Context).then_some(i))
            .collect();
        engine
            .unstage_lines(&staged_diff_after_h0, 0, &changed_idx)
            .unwrap();
        let status = engine.working_tree_status().unwrap();
        assert!(
            status
                .staged
                .iter()
                .any(|f| f.path == "new.txt" && f.kind == FileChangeKind::Renamed),
            "staged rename must remain intact rather than leaving orphan D old.txt: {:?}",
            status.staged
        );
        // Commit the staged pure rename: `new.txt` MUST exist in HEAD and `old.txt` must not.
        engine.commit("pure rename", false, false).unwrap();
        let committed_files = engine.run_git(&["ls-tree", "--name-only", "HEAD"]).unwrap();
        assert!(committed_files.lines().any(|l| l == "new.txt"));
        assert!(!committed_files.lines().any(|l| l == "old.txt"));
        // Restore working tree before next test section.
        engine.run_git(&["checkout", "--", "new.txt"]).unwrap();

        // 3. PullMode::Rebase must NOT re-apply a commit that was reverted on remote,
        //    even when local `origin/main` reflog only had an ancestor prior to the reverted commit.
        let origin_dir =
            std::env::temp_dir().join(format!("hedgehog_revert_origin_{}", uuid::Uuid::new_v4()));
        engine
            .run_git(&["init", "--bare", "-b", "main", origin_dir.to_str().unwrap()])
            .unwrap();
        engine.add_remote("origin", origin_dir.to_str().unwrap()).unwrap();
        engine.push_branch("origin", "main", "main", true).unwrap();

        let peer_dir = std::env::temp_dir().join(format!("hedgehog_revert_peer_{}", uuid::Uuid::new_v4()));
        GitEngine::clone_repo(origin_dir.to_str().unwrap(), &peer_dir).unwrap();
        let peer = GitEngine::open(&peer_dir).unwrap();
        for (k, v) in [
            ("user.name", "Peer"),
            ("user.email", "peer@example.com"),
            ("commit.gpgSign", "false"),
        ] {
            peer.run_git(&["config", k, v]).unwrap();
        }

        // Peer creates commit B, pushes, then reverts B (commit R) and pushes.
        std::fs::write(peer_dir.join("reverted.txt"), "bad feature\n").unwrap();
        peer.stage_all().unwrap();
        peer.commit("commit B bad", false, false).unwrap();
        let b_oid = peer.run_git(&["rev-parse", "HEAD"]).unwrap().trim().to_string();
        peer.push_branch("origin", "main", "main", false).unwrap();
        peer.run_git(&["revert", "--no-edit", &b_oid]).unwrap();
        peer.push_branch("origin", "main", "main", false).unwrap();

        // Engine acquired B directly (e.g. via branch/fetch without advancing `origin/main` reflog past A),
        // then added local commit L on top of B.
        engine.run_git(&["fetch", "origin", &b_oid]).unwrap();
        engine.run_git(&["merge", "--ff-only", "FETCH_HEAD"]).unwrap();
        std::fs::write(engine.repo_path.join("local_l.txt"), "keep L\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("local commit L", false, false).unwrap();

        // Pull Rebase must replay ONLY L onto R, NEVER resurrecting reverted commit B / `reverted.txt`!
        engine.pull(PullMode::Rebase).unwrap();
        assert!(engine.repo_path.join("local_l.txt").exists());
        assert!(
            !engine.repo_path.join("reverted.txt").exists(),
            "PullMode::Rebase must NOT re-apply commit B that was reverted on remote"
        );

        let _ = std::fs::remove_dir_all(&peer_dir);
        let _ = std::fs::remove_dir_all(&origin_dir);
        let _ = std::fs::remove_dir_all(&engine.repo_path);
    }

    #[test]
    fn dir_rename_merge_cherry_pick_atomic_editor_save_and_remote_rollback_pull_rebase() {
        // 1. Directory rename (`old_dir/` -> `new_dir/`) on HEAD while incoming branch/commit
        //    adds `old_dir/secret.env`: BOTH merge and cherry-pick must protect ignored `new_dir/secret.env`.
        let engine = file_test_repo();
        std::fs::write(engine.repo_path.join(".gitignore"), "*.env\n").unwrap();
        std::fs::create_dir_all(engine.repo_path.join("old_dir")).unwrap();
        std::fs::write(engine.repo_path.join("old_dir/a.txt"), "a\n").unwrap();
        std::fs::write(engine.repo_path.join("old_dir/b.txt"), "b\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("base old_dir", false, false).unwrap();

        engine.create_branch("feat-old-dir", None, true).unwrap();
        std::fs::write(engine.repo_path.join("old_dir/secret.env"), "FROM_FEAT\n").unwrap();
        engine.run_git(&["add", "-f", "old_dir/secret.env"]).unwrap();
        engine.commit("add secret in old_dir", false, false).unwrap();
        let feat_oid = engine.run_git(&["rev-parse", "HEAD"]).unwrap().trim().to_string();

        engine.checkout("main").unwrap();
        engine.run_git(&["mv", "old_dir", "new_dir"]).unwrap();
        engine.commit("move old_dir to new_dir", false, false).unwrap();
        std::fs::write(engine.repo_path.join("new_dir/secret.env"), "LOCAL_KEEP\n").unwrap();

        let m_err = engine
            .merge("feat-old-dir", false)
            .expect_err("merge with directory rename must protect ignored new_dir/secret.env");
        assert!(m_err.to_string().contains("new_dir/secret.env"), "got: {m_err}");
        assert_eq!(
            std::fs::read_to_string(engine.repo_path.join("new_dir/secret.env")).unwrap(),
            "LOCAL_KEEP\n"
        );

        let cp_err = engine
            .cherry_pick(&feat_oid)
            .expect_err("cherry-pick with directory rename must protect ignored new_dir/secret.env");
        assert!(cp_err.to_string().contains("new_dir/secret.env"), "got: {cp_err}");
        assert_eq!(
            std::fs::read_to_string(engine.repo_path.join("new_dir/secret.env")).unwrap(),
            "LOCAL_KEEP\n"
        );
        std::fs::remove_file(engine.repo_path.join("new_dir/secret.env")).unwrap();

        // 2. Atomic check-and-write (`save_working_file_if_unchanged`) never clobbers external edits.
        let target = "new_dir/a.txt";
        let orig = engine.read_working_file(target).unwrap();
        assert_eq!(orig, "a\n");
        std::fs::write(engine.repo_path.join(target), "external-edit\n").unwrap();
        let wrote = engine
            .save_working_file_if_unchanged(target, &orig, "editor-edit\n")
            .unwrap();
        assert!(!wrote, "must refuse overwrite when disk changed externally");
        assert_eq!(engine.read_working_file(target).unwrap(), "external-edit\n");
        assert!(
            engine
                .save_working_file_if_unchanged(target, "external-edit\n", "merged-edit\n")
                .unwrap()
        );
        assert_eq!(engine.read_working_file(target).unwrap(), "merged-edit\n");
        engine.run_git(&["checkout", "--", target]).unwrap();

        // 3. Remote branch rolled back directly to an earlier ancestor `A` (no replacement commit):
        //    PullMode::Rebase must drop retracted `B` rather than falsely saying "Already up to date."
        let origin_dir =
            std::env::temp_dir().join(format!("hedgehog_rollback_origin_{}", uuid::Uuid::new_v4()));
        engine
            .run_git(&["init", "--bare", "-b", "main", origin_dir.to_str().unwrap()])
            .unwrap();
        engine.add_remote("origin", origin_dir.to_str().unwrap()).unwrap();
        engine.push_branch("origin", "main", "main", true).unwrap();
        let a_oid = engine.run_git(&["rev-parse", "HEAD"]).unwrap().trim().to_string();

        let peer_dir = std::env::temp_dir().join(format!("hedgehog_rollback_peer_{}", uuid::Uuid::new_v4()));
        GitEngine::clone_repo(origin_dir.to_str().unwrap(), &peer_dir).unwrap();
        let peer = GitEngine::open(&peer_dir).unwrap();
        for (k, v) in [
            ("user.name", "Peer"),
            ("user.email", "peer@example.com"),
            ("commit.gpgSign", "false"),
        ] {
            peer.run_git(&["config", k, v]).unwrap();
        }

        // Peer pushes commit B, engine pulls B and adds local commit L.
        std::fs::write(peer_dir.join("retracted_b.txt"), "bad B\n").unwrap();
        peer.stage_all().unwrap();
        peer.commit("commit B retracted", false, false).unwrap();
        peer.push_branch("origin", "main", "main", false).unwrap();

        engine.pull(PullMode::FastForwardOnly).unwrap();
        assert!(engine.repo_path.join("retracted_b.txt").exists());
        std::fs::write(engine.repo_path.join("local_only.txt"), "keep L\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("local L", false, false).unwrap();

        // Peer rolls remote `main` strictly back to `A` (an ancestor of engine's HEAD!).
        peer.reset(&a_oid, ResetMode::Hard).unwrap();
        peer.run_git(&["push", "--force", "origin", "main:main"]).unwrap();

        engine.pull(PullMode::Rebase).unwrap();
        assert!(engine.repo_path.join("local_only.txt").exists());
        assert!(
            !engine.repo_path.join("retracted_b.txt").exists(),
            "PullMode::Rebase must drop retracted commit B when remote rolled back to ancestor A"
        );

        let _ = std::fs::remove_dir_all(&peer_dir);
        let _ = std::fs::remove_dir_all(&origin_dir);
        let _ = std::fs::remove_dir_all(&engine.repo_path);
    }

    #[test]
    fn dir_rename_stash_pull_rebase_legacy_git_fallback_and_copied_file_diff() {
        // 1. Directory rename + Stash Apply / Stash Pop must protect ignored `new_dir/secret.env`
        //    on BOTH modern Git (2.38+) AND legacy Git (< 2.38 fallback, e.g., Ubuntu 22.04 Git 2.34.1).
        let engine = file_test_repo();
        std::fs::write(engine.repo_path.join(".gitignore"), "*.env\n").unwrap();
        std::fs::create_dir_all(engine.repo_path.join("old_dir")).unwrap();
        std::fs::write(engine.repo_path.join("old_dir/keep.txt"), "keep\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("base old_dir", false, false).unwrap();

        // Create a stash that adds `old_dir/secret.env` on top of the pre-rename commit.
        std::fs::write(engine.repo_path.join("old_dir/secret.env"), "FROM_STASH\n").unwrap();
        engine.run_git(&["add", "-f", "old_dir/secret.env"]).unwrap();
        engine.stash_push(Some("add old_dir/secret.env"), false).unwrap();

        // Rename `old_dir` -> `new_dir` and place an ignored local `new_dir/secret.env`.
        engine.run_git(&["mv", "old_dir", "new_dir"]).unwrap();
        engine.commit("rename old_dir to new_dir", false, false).unwrap();
        std::fs::write(engine.repo_path.join("new_dir/secret.env"), "LOCAL_STASH_KEEP\n").unwrap();

        let legacy_engine = engine.clone().with_legacy_merge_guard_for_test();
        for (label, eng) in [("default", &engine), ("legacy-git-2.34", &legacy_engine)] {
            let err_apply = eng.stash_apply(0).expect_err(&format!(
                "{label}: stash_apply must protect ignored new_dir/secret.env"
            ));
            assert!(
                err_apply.to_string().contains("new_dir/secret.env"),
                "{label} stash_apply error: {err_apply}"
            );
            assert_eq!(
                std::fs::read_to_string(engine.repo_path.join("new_dir/secret.env")).unwrap(),
                "LOCAL_STASH_KEEP\n"
            );

            let err_pop = eng.stash_pop(0).expect_err(&format!(
                "{label}: stash_pop must protect ignored new_dir/secret.env"
            ));
            assert!(
                err_pop.to_string().contains("new_dir/secret.env"),
                "{label} stash_pop error: {err_pop}"
            );
            assert_eq!(
                std::fs::read_to_string(engine.repo_path.join("new_dir/secret.env")).unwrap(),
                "LOCAL_STASH_KEEP\n"
            );
        }
        engine.stash_drop(0).unwrap();

        // 2. Simulated Git < 2.38 fallback MUST also protect merge, cherry-pick, and revert!
        let base_before_rename = engine
            .run_git(&["rev-parse", "HEAD~1"])
            .unwrap()
            .trim()
            .to_string();
        engine
            .create_branch("feat-legacy-guard", Some(&base_before_rename), true)
            .unwrap();
        std::fs::write(engine.repo_path.join("old_dir/secret.env"), "FROM_FEAT\n").unwrap();
        engine.run_git(&["add", "-f", "old_dir/secret.env"]).unwrap();
        engine
            .commit("feat adds old_dir/secret.env", false, false)
            .unwrap();
        let feat_oid = engine.run_git(&["rev-parse", "HEAD"]).unwrap().trim().to_string();

        engine.checkout("main").unwrap();
        assert_eq!(
            std::fs::read_to_string(engine.repo_path.join("new_dir/secret.env")).unwrap(),
            "LOCAL_STASH_KEEP\n"
        );
        let legacy_merge_err = legacy_engine
            .merge("feat-legacy-guard", false)
            .expect_err("legacy Git merge fallback must protect new_dir/secret.env");
        assert!(
            legacy_merge_err.to_string().contains("new_dir/secret.env"),
            "got: {legacy_merge_err}"
        );
        let legacy_cp_err = legacy_engine
            .cherry_pick(&feat_oid)
            .expect_err("legacy Git cherry-pick fallback must protect new_dir/secret.env");
        assert!(
            legacy_cp_err.to_string().contains("new_dir/secret.env"),
            "got: {legacy_cp_err}"
        );
        assert_eq!(
            std::fs::read_to_string(engine.repo_path.join("new_dir/secret.env")).unwrap(),
            "LOCAL_STASH_KEEP\n"
        );

        // 3. Directory rename + PullMode::Rebase (BOTH directions: local renamed + remote added,
        //    AND remote renamed + local added) must protect ignored `new_dir/secret.env` on both
        //    modern Git and legacy Git fallback.
        let origin_dir =
            std::env::temp_dir().join(format!("hedgehog_dir_rebase_origin_{}", uuid::Uuid::new_v4()));
        engine
            .run_git(&["init", "--bare", "-b", "main", origin_dir.to_str().unwrap()])
            .unwrap();
        engine.add_remote("origin", origin_dir.to_str().unwrap()).unwrap();
        // Push pre-rename commit as initial remote `main`.
        engine
            .run_git(&[
                "push",
                "-u",
                "origin",
                &format!("{base_before_rename}:refs/heads/main"),
            ])
            .unwrap();
        engine
            .run_git(&["branch", "--set-upstream-to=origin/main", "main"])
            .unwrap();

        let peer_dir =
            std::env::temp_dir().join(format!("hedgehog_dir_rebase_peer_{}", uuid::Uuid::new_v4()));
        GitEngine::clone_repo(origin_dir.to_str().unwrap(), &peer_dir).unwrap();
        let peer = GitEngine::open(&peer_dir).unwrap();
        for (k, v) in [
            ("user.name", "Peer"),
            ("user.email", "peer@example.com"),
            ("commit.gpgSign", "false"),
        ] {
            peer.run_git(&["config", k, v]).unwrap();
        }
        // Direction A: remote adds `old_dir/secret.env`, local `main` renamed `old_dir -> new_dir`.
        std::fs::write(peer_dir.join("old_dir/secret.env"), "FROM_REMOTE\n").unwrap();
        peer.run_git(&["add", "-f", "old_dir/secret.env"]).unwrap();
        peer.commit("remote adds old_dir/secret.env", false, false)
            .unwrap();
        peer.push_branch("origin", "main", "main", false).unwrap();

        for (label, eng) in [("default", &engine), ("legacy-git-2.34", &legacy_engine)] {
            let err_rb = eng.pull(PullMode::Rebase).expect_err(&format!(
                "{label}: Pull Rebase (local rename) must protect new_dir/secret.env"
            ));
            assert!(
                err_rb.to_string().contains("new_dir/secret.env"),
                "{label} pull rebase dir-A error: {err_rb}"
            );
            assert_eq!(
                std::fs::read_to_string(engine.repo_path.join("new_dir/secret.env")).unwrap(),
                "LOCAL_STASH_KEEP\n"
            );
        }

        // Direction B: remote renamed `old_dir -> new_dir`, local branch added `old_dir/secret.env`,
        // and ignored local `new_dir/secret.env` exists on disk.
        let origin_b =
            std::env::temp_dir().join(format!("hedgehog_dir_rebase_origin_b_{}", uuid::Uuid::new_v4()));
        engine
            .run_git(&["init", "--bare", "-b", "main", origin_b.to_str().unwrap()])
            .unwrap();
        engine.add_remote("origin_b", origin_b.to_str().unwrap()).unwrap();
        // Push local `main` (which renamed `old_dir -> new_dir`) to `origin_b/main`.
        engine
            .run_git(&["push", "origin_b", "main:refs/heads/main"])
            .unwrap();
        // Switch local to `feat-legacy-guard` (which added `old_dir/secret.env`) tracking `origin_b/main`.
        engine.checkout("feat-legacy-guard").unwrap();
        engine
            .run_git(&["branch", "--set-upstream-to=origin_b/main", "feat-legacy-guard"])
            .unwrap();
        std::fs::create_dir_all(engine.repo_path.join("new_dir")).unwrap();
        std::fs::write(engine.repo_path.join("new_dir/secret.env"), "LOCAL_DIR_B_KEEP\n").unwrap();

        for (label, eng) in [("default", &engine), ("legacy-git-2.34", &legacy_engine)] {
            let err_rb_b = eng.pull(PullMode::Rebase).expect_err(&format!(
                "{label}: Pull Rebase (remote rename) must protect new_dir/secret.env"
            ));
            assert!(
                err_rb_b.to_string().contains("new_dir/secret.env"),
                "{label} pull rebase dir-B error: {err_rb_b}"
            );
            assert_eq!(
                std::fs::read_to_string(engine.repo_path.join("new_dir/secret.env")).unwrap(),
                "LOCAL_DIR_B_KEEP\n"
            );
        }
        std::fs::remove_file(engine.repo_path.join("new_dir/secret.env")).unwrap();

        // 4. Copied file staged diff MUST NOT return an empty FileDiff (even with `diff.renames=copies`
        //    and `old_path = Some("orig.txt")` passed to `file_diff_with_old_path`).
        let orig_body = (1..=12)
            .map(|i| format!("orig-line-{i}"))
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        std::fs::write(engine.repo_path.join("orig.txt"), &orig_body).unwrap();
        engine.stage_file("orig.txt").unwrap();
        engine.commit("add orig.txt", false, false).unwrap();

        engine.run_git(&["config", "diff.renames", "copies"]).unwrap();
        engine.run_git(&["config", "status.renames", "copies"]).unwrap();
        std::fs::write(
            engine.repo_path.join("copy.txt"),
            format!("{orig_body}copied-extra-line\n"),
        )
        .unwrap();
        engine.stage_file("copy.txt").unwrap();

        let copy_diff_with_old = engine
            .file_diff_with_old_path("copy.txt", Some("orig.txt"), true, false)
            .unwrap();
        assert_eq!(copy_diff_with_old.path, "copy.txt");
        assert!(
            !copy_diff_with_old.hunks.is_empty() && copy_diff_with_old.additions >= 13,
            "copied file diff with old_path must show full added hunks, got: {copy_diff_with_old:?}"
        );
        let copy_diff_plain = engine.file_diff("copy.txt", true, false).unwrap();
        assert!(
            !copy_diff_plain.hunks.is_empty() && copy_diff_plain.additions >= 13,
            "copied file diff without old_path must show full added hunks, got: {copy_diff_plain:?}"
        );

        let _ = std::fs::remove_dir_all(&origin_b);
        let _ = std::fs::remove_dir_all(&peer_dir);
        let _ = std::fs::remove_dir_all(&origin_dir);
        let _ = std::fs::remove_dir_all(&engine.repo_path);
    }

    #[test]
    fn double_dir_move_stash_legacy_rename_limit_unrelated_rebase_and_linear_scale() {
        // 1. Folder moved TWICE (`dir_a -> dir_b` committed, then `dir_b -> dir_c` staged):
        //    BOTH stash_apply and stash_pop MUST protect ignored `dir_c/secret.env` (default AND legacy Git).
        let engine = file_test_repo();
        std::fs::write(engine.repo_path.join(".gitignore"), "*.env\n").unwrap();
        std::fs::create_dir_all(engine.repo_path.join("dir_a")).unwrap();
        std::fs::write(engine.repo_path.join("dir_a/keep.txt"), "keep-content\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("base dir_a", false, false).unwrap();

        std::fs::write(engine.repo_path.join("dir_a/secret.env"), "FROM_STASH\n").unwrap();
        engine.run_git(&["add", "-f", "dir_a/secret.env"]).unwrap();
        engine.stash_push(Some("stash in dir_a"), false).unwrap();

        // First move: commit `dir_a -> dir_b`
        engine.run_git(&["mv", "dir_a", "dir_b"]).unwrap();
        engine.commit("move dir_a to dir_b", false, false).unwrap();
        // Second move: stage `dir_b -> dir_c` (uncommitted in index!)
        engine.run_git(&["mv", "dir_b", "dir_c"]).unwrap();
        std::fs::write(engine.repo_path.join("dir_c/secret.env"), "LOCAL_DOUBLE_KEEP\n").unwrap();

        let legacy_engine = engine.clone().with_legacy_merge_guard_for_test();
        for (label, eng) in [("default", &engine), ("legacy-git-2.34", &legacy_engine)] {
            let err_a = eng.stash_apply(0).expect_err(&format!(
                "{label}: double-moved stash_apply must protect dir_c/secret.env"
            ));
            assert!(
                err_a.to_string().contains("dir_c/secret.env"),
                "{label} stash_apply err: {err_a}"
            );
            assert_eq!(
                std::fs::read_to_string(engine.repo_path.join("dir_c/secret.env")).unwrap(),
                "LOCAL_DOUBLE_KEEP\n"
            );

            let err_p = eng.stash_pop(0).expect_err(&format!(
                "{label}: double-moved stash_pop must protect dir_c/secret.env"
            ));
            assert!(
                err_p.to_string().contains("dir_c/secret.env"),
                "{label} stash_pop err: {err_p}"
            );
            assert_eq!(
                std::fs::read_to_string(engine.repo_path.join("dir_c/secret.env")).unwrap(),
                "LOCAL_DOUBLE_KEEP\n"
            );
        }
        // Commit the second move (`dir_b -> dir_c`) and confirm double-committed stash apply/pop is also guarded.
        engine.commit("move dir_b to dir_c", false, false).unwrap();
        for (label, eng) in [
            ("default-committed", &engine),
            ("legacy-committed", &legacy_engine),
        ] {
            let err = eng.stash_apply(0).expect_err(&format!(
                "{label}: double-committed stash_apply must protect dir_c/secret.env"
            ));
            assert!(err.to_string().contains("dir_c/secret.env"), "{label}: {err}");
            assert_eq!(
                std::fs::read_to_string(engine.repo_path.join("dir_c/secret.env")).unwrap(),
                "LOCAL_DOUBLE_KEEP\n"
            );
        }
        engine.stash_drop(0).unwrap();
        std::fs::remove_file(engine.repo_path.join("dir_c/secret.env")).unwrap();

        // 2. Legacy Git fallback MUST detect inexact directory renames even when repo has low `diff.renameLimit=1`!
        let rlim_repo = file_test_repo();
        std::fs::write(rlim_repo.repo_path.join(".gitignore"), "*.env\n").unwrap();
        std::fs::create_dir_all(rlim_repo.repo_path.join("old_mod")).unwrap();
        for i in 1..=4 {
            std::fs::write(
                rlim_repo.repo_path.join(format!("old_mod/src_{i}.txt")),
                format!("alpha\nbeta\ngamma\ndelta\nepsilon\nitem_{i}\n"),
            )
            .unwrap();
        }
        rlim_repo.stage_all().unwrap();
        rlim_repo.commit("base old_mod", false, false).unwrap();

        rlim_repo.create_branch("feat-rlim", None, true).unwrap();
        std::fs::write(rlim_repo.repo_path.join("old_mod/secret.env"), "FROM_FEAT\n").unwrap();
        rlim_repo.run_git(&["add", "-f", "old_mod/secret.env"]).unwrap();
        rlim_repo.commit("add secret in old_mod", false, false).unwrap();
        let feat_rlim_oid = rlim_repo
            .run_git(&["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        rlim_repo.checkout("main").unwrap();
        std::fs::create_dir_all(rlim_repo.repo_path.join("new_mod")).unwrap();
        for i in 1..=4 {
            rlim_repo
                .run_git(&[
                    "mv",
                    &format!("old_mod/src_{i}.txt"),
                    &format!("new_mod/dst_{i}.txt"),
                ])
                .unwrap();
            std::fs::write(
                rlim_repo.repo_path.join(format!("new_mod/dst_{i}.txt")),
                format!("alpha\nbeta\ngamma\ndelta\nepsilon\nitem_{i}\nedited\n"),
            )
            .unwrap();
        }
        rlim_repo.stage_all().unwrap();
        rlim_repo
            .commit("move and rename old_mod to new_mod", false, false)
            .unwrap();
        // Force restrictive `diff.renameLimit=1` alongside `merge.renameLimit=100` so real
        // `git merge` DOES perform all 4 inexact renames while naive `git diff -M` misses them.
        rlim_repo.run_git(&["config", "diff.renameLimit", "1"]).unwrap();
        rlim_repo
            .run_git(&["config", "merge.renameLimit", "100"])
            .unwrap();
        std::fs::write(
            rlim_repo.repo_path.join("new_mod/secret.env"),
            "LOCAL_RLIM_KEEP\n",
        )
        .unwrap();

        let legacy_rlim = rlim_repo.clone().with_legacy_merge_guard_for_test();
        let m_err = legacy_rlim.merge("feat-rlim", false).expect_err(
            "legacy Git merge fallback must bypass diff.renameLimit=1 and protect new_mod/secret.env",
        );
        assert!(m_err.to_string().contains("new_mod/secret.env"), "got: {m_err}");
        let cp_err = legacy_rlim
            .cherry_pick(&feat_rlim_oid)
            .expect_err("legacy Git cherry-pick fallback must bypass diff.renameLimit=1");
        assert!(cp_err.to_string().contains("new_mod/secret.env"), "got: {cp_err}");
        assert_eq!(
            std::fs::read_to_string(rlim_repo.repo_path.join("new_mod/secret.env")).unwrap(),
            "LOCAL_RLIM_KEEP\n"
        );
        let _ = std::fs::remove_dir_all(&rlim_repo.repo_path);

        // 3. Unrelated ignored file MUST NOT falsely block Pull Rebase (e.g. moving 1 file `a.txt -> sub/a.txt`
        //    while other files stay at root, and remote adds `unrelated.env` at root while ignored `sub/unrelated.env` exists).
        let un_repo = file_test_repo();
        std::fs::write(un_repo.repo_path.join(".gitignore"), "sub/*.env\n").unwrap();
        std::fs::write(un_repo.repo_path.join("a.txt"), "move me\n").unwrap();
        std::fs::write(un_repo.repo_path.join("stay1.txt"), "stay 1\n").unwrap();
        std::fs::write(un_repo.repo_path.join("stay2.txt"), "stay 2\n").unwrap();
        un_repo.stage_all().unwrap();
        un_repo.commit("base root files", false, false).unwrap();

        let origin_un =
            std::env::temp_dir().join(format!("hedgehog_unrelated_origin_{}", uuid::Uuid::new_v4()));
        un_repo
            .run_git(&["init", "--bare", "-b", "main", origin_un.to_str().unwrap()])
            .unwrap();
        un_repo.add_remote("origin", origin_un.to_str().unwrap()).unwrap();
        un_repo.push_branch("origin", "main", "main", true).unwrap();

        let peer_un = std::env::temp_dir().join(format!("hedgehog_unrelated_peer_{}", uuid::Uuid::new_v4()));
        GitEngine::clone_repo(origin_un.to_str().unwrap(), &peer_un).unwrap();
        let peer = GitEngine::open(&peer_un).unwrap();
        for (k, v) in [
            ("user.name", "Peer"),
            ("user.email", "peer@example.com"),
            ("commit.gpgSign", "false"),
        ] {
            peer.run_git(&["config", k, v]).unwrap();
        }
        std::fs::write(peer_un.join("unrelated.env"), "FROM_REMOTE_ROOT\n").unwrap();
        peer.run_git(&["add", "-f", "unrelated.env"]).unwrap();
        peer.commit("remote adds root unrelated.env", false, false)
            .unwrap();
        peer.push_branch("origin", "main", "main", false).unwrap();

        // Local moves only `a.txt -> sub/a.txt` (leaving stay1/stay2/.gitignore at root) and keeps ignored `sub/unrelated.env`.
        std::fs::create_dir_all(un_repo.repo_path.join("sub")).unwrap();
        un_repo.run_git(&["mv", "a.txt", "sub/a.txt"]).unwrap();
        un_repo.commit("move single file to sub", false, false).unwrap();
        std::fs::write(
            un_repo.repo_path.join("sub/unrelated.env"),
            "LOCAL_UNRELATED_KEEP\n",
        )
        .unwrap();

        un_repo
            .pull(PullMode::Rebase)
            .expect("unrelated ignored sub/unrelated.env must NOT falsely block Pull Rebase");
        assert_eq!(
            std::fs::read_to_string(un_repo.repo_path.join("sub/unrelated.env")).unwrap(),
            "LOCAL_UNRELATED_KEEP\n"
        );
        assert!(un_repo.repo_path.join("unrelated.env").exists());

        // 4. Linear O(N) guard check when moving 160 files into 160 distinct directories (must not blow up N^2!).
        let scale_repo = file_test_repo();
        for i in 0..160 {
            std::fs::write(
                scale_repo.repo_path.join(format!("item_{i:03}.txt")),
                format!("payload for item {i:03}\n"),
            )
            .unwrap();
        }
        scale_repo.stage_all().unwrap();
        scale_repo.commit("add 160 root files", false, false).unwrap();
        let base_oid = scale_repo
            .run_git(&["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        for i in 0..160 {
            let dir = scale_repo.repo_path.join(format!("d_{i:03}"));
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::rename(
                scale_repo.repo_path.join(format!("item_{i:03}.txt")),
                dir.join(format!("item_{i:03}.txt")),
            )
            .unwrap();
        }
        scale_repo.stage_all().unwrap();
        scale_repo
            .commit("move 160 files into 160 dirs", false, false)
            .unwrap();

        let started = std::time::Instant::now();
        scale_repo
            .check_rebase_onto_ignored_file_conflicts(&base_oid, None, false)
            .unwrap();
        let elapsed = started.elapsed();
        assert!(
            elapsed < std::time::Duration::from_secs(15),
            "160-file distinct-dir rebase guard must run in O(N), took {elapsed:?}"
        );

        let _ = std::fs::remove_dir_all(&scale_repo.repo_path);
        let _ = std::fs::remove_dir_all(&peer_un);
        let _ = std::fs::remove_dir_all(&origin_un);
        let _ = std::fs::remove_dir_all(&un_repo.repo_path);
        let _ = std::fs::remove_dir_all(&engine.repo_path);
    }

    #[test]
    fn interactive_rebase_drop_reorder_folder_move_and_split_dir_move_stash_protect_ignored_files() {
        // 1. Interactive Rebase: Dropping or reordering a folder-move commit (`old_dir -> new_dir`)
        //    must NOT overwrite ignored local `old_dir/secret.env` (or `new_dir/secret.env` when
        //    reordered before a commit adding `old_dir/secret.env`) on BOTH Git 2.38+ and legacy Git.
        let repo = file_test_repo();
        std::fs::write(repo.repo_path.join(".gitignore"), "*.env\n").unwrap();
        std::fs::create_dir_all(repo.repo_path.join("old_dir")).unwrap();
        std::fs::write(repo.repo_path.join("old_dir/keep.txt"), "keep\n").unwrap();
        repo.stage_all().unwrap();
        repo.commit("base old_dir", false, false).unwrap();
        let base_oid = repo.run_git(&["rev-parse", "HEAD"]).unwrap().trim().to_string();

        // C1: move `old_dir -> new_dir`
        repo.run_git(&["mv", "old_dir", "new_dir"]).unwrap();
        repo.commit("move old_dir to new_dir", false, false).unwrap();

        // C2: add tracked `new_dir/secret.env`
        std::fs::write(repo.repo_path.join("new_dir/secret.env"), "FROM_C2\n").unwrap();
        repo.run_git(&["add", "-f", "new_dir/secret.env"]).unwrap();
        repo.commit("add new_dir/secret.env", false, false).unwrap();

        // Place ignored local `old_dir/secret.env` on disk.
        std::fs::create_dir_all(repo.repo_path.join("old_dir")).unwrap();
        std::fs::write(repo.repo_path.join("old_dir/secret.env"), "LOCAL_OLD_KEEP\n").unwrap();

        let plan = crate::rebase::plan_interactive_rebase(&repo, &base_oid).unwrap();
        assert_eq!(plan.len(), 2);

        // 1A. Drop C1 (folder move), Pick C2 -> replays C2 onto base (reverse rename new_dir -> old_dir)!
        let mut drop_plan = plan.clone();
        drop_plan[0].action = RebaseAction::Drop;

        // 1B. Reorder [Pick C2, Pick C1] -> replays C2 first onto base (reverse rename new_dir -> old_dir)!
        let reorder_plan = vec![plan[1].clone(), plan[0].clone()];

        let legacy_repo = repo.clone().with_legacy_merge_guard_for_test();
        for (label, eng) in [("default", &repo), ("legacy-git-2.34", &legacy_repo)] {
            let err_drop = crate::rebase::execute_interactive_rebase(eng, &base_oid, &drop_plan).expect_err(
                &format!("{label}: Drop folder-move commit must protect old_dir/secret.env"),
            );
            assert!(
                err_drop.to_string().contains("old_dir/secret.env"),
                "{label} drop err: {err_drop}"
            );
            assert_eq!(
                std::fs::read_to_string(repo.repo_path.join("old_dir/secret.env")).unwrap(),
                "LOCAL_OLD_KEEP\n"
            );

            let err_reord = crate::rebase::execute_interactive_rebase(eng, &base_oid, &reorder_plan)
                .expect_err(&format!(
                    "{label}: Reorder folder-move commit must protect old_dir/secret.env"
                ));
            assert!(
                err_reord.to_string().contains("old_dir/secret.env"),
                "{label} reorder err: {err_reord}"
            );
            assert_eq!(
                std::fs::read_to_string(repo.repo_path.join("old_dir/secret.env")).unwrap(),
                "LOCAL_OLD_KEEP\n"
            );
        }
        let _ = std::fs::remove_dir_all(&repo.repo_path);

        // 1C. Multi-step reorder: [C1: add old_dir/secret.env, C2: rm old_dir/secret.env, C3: mv old_dir -> new_dir]
        //     reordered to [Pick C3, Pick C1, Pick C2] must protect ignored local `new_dir/secret.env`!
        let repo_fwd = file_test_repo();
        std::fs::write(repo_fwd.repo_path.join(".gitignore"), "*.env\n").unwrap();
        std::fs::create_dir_all(repo_fwd.repo_path.join("old_dir")).unwrap();
        std::fs::write(repo_fwd.repo_path.join("old_dir/keep.txt"), "keep\n").unwrap();
        repo_fwd.stage_all().unwrap();
        repo_fwd.commit("base old_dir", false, false).unwrap();
        let base_fwd = repo_fwd
            .run_git(&["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        std::fs::write(repo_fwd.repo_path.join("old_dir/secret.env"), "FROM_C1\n").unwrap();
        repo_fwd.run_git(&["add", "-f", "old_dir/secret.env"]).unwrap();
        repo_fwd
            .commit("c1 add old_dir/secret.env", false, false)
            .unwrap();

        repo_fwd.run_git(&["rm", "old_dir/secret.env"]).unwrap();
        repo_fwd
            .commit("c2 remove old_dir/secret.env", false, false)
            .unwrap();

        repo_fwd.run_git(&["mv", "old_dir", "new_dir"]).unwrap();
        repo_fwd
            .commit("c3 move old_dir to new_dir", false, false)
            .unwrap();

        std::fs::write(repo_fwd.repo_path.join("new_dir/secret.env"), "LOCAL_NEW_KEEP\n").unwrap();

        let plan_fwd = crate::rebase::plan_interactive_rebase(&repo_fwd, &base_fwd).unwrap();
        assert_eq!(plan_fwd.len(), 3);
        let reordered_fwd = vec![plan_fwd[2].clone(), plan_fwd[0].clone(), plan_fwd[1].clone()];
        let legacy_fwd = repo_fwd.clone().with_legacy_merge_guard_for_test();
        for (label, eng) in [("default", &repo_fwd), ("legacy-git-2.34", &legacy_fwd)] {
            let err = crate::rebase::execute_interactive_rebase(eng, &base_fwd, &reordered_fwd).expect_err(
                &format!("{label}: forward-reordered folder-move must protect new_dir/secret.env"),
            );
            assert!(
                err.to_string().contains("new_dir/secret.env"),
                "{label} err: {err}"
            );
            assert_eq!(
                std::fs::read_to_string(repo_fwd.repo_path.join("new_dir/secret.env")).unwrap(),
                "LOCAL_NEW_KEEP\n"
            );
        }
        let _ = std::fs::remove_dir_all(&repo_fwd.repo_path);

        // 2. Split directory move (2 -> d1, 1 -> d2, 1 -> d3: plurality 2 > 1, NOT >50% majority!)
        //    followed by Stash Apply / Stash Pop (BOTH staged AND committed!) must protect ignored `d1/secret.env`.
        let split_repo = file_test_repo();
        std::fs::write(split_repo.repo_path.join(".gitignore"), "*.env\n").unwrap();
        std::fs::create_dir_all(split_repo.repo_path.join("old")).unwrap();
        for i in 1..=4 {
            std::fs::write(
                split_repo.repo_path.join(format!("old/f{i}.txt")),
                format!("content {i}\nline2\nline3\n"),
            )
            .unwrap();
        }
        split_repo.stage_all().unwrap();
        split_repo.commit("base 4 files in old", false, false).unwrap();

        std::fs::write(split_repo.repo_path.join("old/secret.env"), "FROM_STASH\n").unwrap();
        split_repo.run_git(&["add", "-f", "old/secret.env"]).unwrap();
        split_repo.stash_push(Some("add old/secret.env"), false).unwrap();

        for d in ["d1", "d2", "d3"] {
            std::fs::create_dir_all(split_repo.repo_path.join(d)).unwrap();
        }
        // Staged split move: 2 files -> d1, 1 -> d2, 1 -> d3 (total=4, best=2, second=1).
        split_repo.run_git(&["mv", "old/f1.txt", "d1/f1.txt"]).unwrap();
        split_repo.run_git(&["mv", "old/f2.txt", "d1/f2.txt"]).unwrap();
        split_repo.run_git(&["mv", "old/f3.txt", "d2/f3.txt"]).unwrap();
        split_repo.run_git(&["mv", "old/f4.txt", "d3/f4.txt"]).unwrap();
        std::fs::write(split_repo.repo_path.join("d1/secret.env"), "LOCAL_SPLIT_D1\n").unwrap();

        let legacy_split = split_repo.clone().with_legacy_merge_guard_for_test();
        for (label, eng) in [
            ("staged-default", &split_repo),
            ("staged-legacy-2.34", &legacy_split),
        ] {
            let err_a = eng.stash_apply(0).expect_err(&format!(
                "{label}: split-move stash_apply must protect d1/secret.env"
            ));
            assert!(err_a.to_string().contains("d1/secret.env"), "{label}: {err_a}");
            assert_eq!(
                std::fs::read_to_string(split_repo.repo_path.join("d1/secret.env")).unwrap(),
                "LOCAL_SPLIT_D1\n"
            );

            let err_p = eng.stash_pop(0).expect_err(&format!(
                "{label}: split-move stash_pop must protect d1/secret.env"
            ));
            assert!(err_p.to_string().contains("d1/secret.env"), "{label}: {err_p}");
            assert_eq!(
                std::fs::read_to_string(split_repo.repo_path.join("d1/secret.env")).unwrap(),
                "LOCAL_SPLIT_D1\n"
            );
        }

        // Also commit the split move and verify committed split-move stash_apply/stash_pop on both default & legacy Git.
        split_repo
            .commit("commit 2-1-1 split move", false, false)
            .unwrap();
        for (label, eng) in [
            ("committed-default", &split_repo),
            ("committed-legacy-2.34", &legacy_split),
        ] {
            let err_a = eng.stash_apply(0).expect_err(&format!(
                "{label}: committed split-move stash_apply must protect d1/secret.env"
            ));
            assert!(err_a.to_string().contains("d1/secret.env"), "{label}: {err_a}");
            assert_eq!(
                std::fs::read_to_string(split_repo.repo_path.join("d1/secret.env")).unwrap(),
                "LOCAL_SPLIT_D1\n"
            );
        }

        let _ = std::fs::remove_dir_all(&split_repo.repo_path);
    }

    #[test]
    fn stage_unstage_all_preserves_conflicts_and_safe_drop_does_not_false_block() {
        // 1. P1: stage_all() and unstage_all() MUST leave unresolved merge conflicts untouched.
        let repo = file_test_repo();
        std::fs::create_dir_all(repo.repo_path.join("sub")).unwrap();
        std::fs::write(repo.repo_path.join("sub/conf [1].txt"), "base\n").unwrap();
        std::fs::write(repo.repo_path.join("keep.txt"), "keep\n").unwrap();
        std::fs::write(repo.repo_path.join("del.txt"), "del\n").unwrap();
        repo.stage_all().unwrap();
        repo.commit("base conflict test", false, false).unwrap();

        repo.create_branch("feat-conf", None, true).unwrap();
        std::fs::write(repo.repo_path.join("sub/conf [1].txt"), "feat side\n").unwrap();
        repo.stage_all().unwrap();
        repo.commit("feat edit", false, false).unwrap();

        repo.checkout("main").unwrap();
        std::fs::write(repo.repo_path.join("sub/conf [1].txt"), "main side\n").unwrap();
        repo.stage_all().unwrap();
        repo.commit("main edit", false, false).unwrap();

        // Trigger merge conflict on `sub/conf [1].txt`.
        assert!(repo.merge("feat-conf", false).is_err());
        assert_eq!(repo.detect_repo_state(), RepoState::Merging);

        // Create modified, deleted, and untracked files alongside the conflict.
        std::fs::write(repo.repo_path.join("keep.txt"), "keep-mod\n").unwrap();
        std::fs::remove_file(repo.repo_path.join("del.txt")).unwrap();
        std::fs::write(repo.repo_path.join("new.txt"), "untracked\n").unwrap();

        // Stage All must stage keep.txt, del.txt, new.txt while keeping sub/conf [1].txt conflicted!
        repo.stage_all().unwrap();
        let st_after_stage = repo.working_tree_status().unwrap();
        assert_eq!(
            st_after_stage
                .conflicted
                .iter()
                .map(|f| f.path.as_str())
                .collect::<Vec<_>>(),
            vec!["sub/conf [1].txt"],
            "stage_all must NEVER mark unresolved conflicted files as resolved"
        );
        let staged_paths: std::collections::HashSet<&str> =
            st_after_stage.staged.iter().map(|f| f.path.as_str()).collect();
        assert!(staged_paths.contains("keep.txt"));
        assert!(staged_paths.contains("del.txt"));
        assert!(staged_paths.contains("new.txt"));
        assert!(!staged_paths.contains("sub/conf [1].txt"));
        let conf_disk = std::fs::read_to_string(repo.repo_path.join("sub/conf [1].txt")).unwrap();
        assert!(conf_disk.contains("<<<<<<<"));

        // Unstage All must unstage keep.txt, del.txt, new.txt while preserving unmerged stages 1/2/3!
        repo.unstage_all().unwrap();
        let st_after_unstage = repo.working_tree_status().unwrap();
        assert_eq!(
            st_after_unstage
                .conflicted
                .iter()
                .map(|f| f.path.as_str())
                .collect::<Vec<_>>(),
            vec!["sub/conf [1].txt"],
            "unstage_all must preserve unmerged conflict index entries"
        );
        assert!(st_after_unstage.staged.is_empty());
        assert_eq!(
            repo.run_git(&["ls-files", "--unmerged"]).unwrap().lines().count(),
            3
        );
        repo.merge_abort().unwrap();
        let _ = std::fs::remove_dir_all(&repo.repo_path);

        // 2. P2: Dropping commits that added & later removed `temp.env` must NOT falsely block a
        //    safe rebase when ignored local `temp.env` exists on disk.
        let safe_repo = file_test_repo();
        std::fs::write(safe_repo.repo_path.join(".gitignore"), "*.env\n").unwrap();
        std::fs::write(safe_repo.repo_path.join("a.txt"), "v1\n").unwrap();
        safe_repo.stage_all().unwrap();
        safe_repo.commit("base", false, false).unwrap();
        let base_oid = safe_repo
            .run_git(&["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        std::fs::write(safe_repo.repo_path.join("temp.env"), "FROM_C1\n").unwrap();
        safe_repo.run_git(&["add", "-f", "temp.env"]).unwrap();
        safe_repo.commit("c1 add temp.env", false, false).unwrap();

        safe_repo.run_git(&["rm", "temp.env"]).unwrap();
        safe_repo.commit("c2 remove temp.env", false, false).unwrap();

        std::fs::write(safe_repo.repo_path.join("a.txt"), "v2\n").unwrap();
        safe_repo.stage_all().unwrap();
        safe_repo.commit("c3 edit a.txt", false, false).unwrap();

        // Ignored local `temp.env` on disk.
        std::fs::write(safe_repo.repo_path.join("temp.env"), "LOCAL_SAFE_KEEP\n").unwrap();

        let mut plan = crate::rebase::plan_interactive_rebase(&safe_repo, &base_oid).unwrap();
        assert_eq!(plan.len(), 3);
        plan[0].action = RebaseAction::Drop;
        plan[1].action = RebaseAction::Drop;
        // Both legacy pre-check and full default interactive rebase must allow this safe plan!
        let legacy_safe = safe_repo.clone().with_legacy_merge_guard_for_test();
        let orig_oids: Vec<String> = plan.iter().map(|i| i.oid.clone()).collect();
        legacy_safe
            .check_interactive_rebase_plan_ignored_file_conflicts(&base_oid, &orig_oids, &plan)
            .expect("legacy pre-check must not falsely block dropped commits touching temp.env");
        crate::rebase::execute_interactive_rebase(&safe_repo, &base_oid, &plan)
            .expect("safe rebase dropping temp.env commits must succeed");
        assert_eq!(
            std::fs::read_to_string(safe_repo.repo_path.join("temp.env")).unwrap(),
            "LOCAL_SAFE_KEEP\n"
        );
        assert_eq!(
            std::fs::read_to_string(safe_repo.repo_path.join("a.txt")).unwrap(),
            "v2\n"
        );
        let _ = std::fs::remove_dir_all(&safe_repo.repo_path);
    }

    #[test]
    fn stash_worktree_race_rename_limit_and_multi_drop_legacy_and_rebase_toctou_guards() {
        // 1. P0: Stash apply & pop use immutable OID + shifted-slot drop so a concurrent stash
        //    pushed from a linked worktree is NEVER applied or deleted by mistake.
        let main_repo = file_test_repo();
        std::fs::write(main_repo.repo_path.join("app.txt"), "base\n").unwrap();
        main_repo.stage_all().unwrap();
        main_repo.commit("init", false, false).unwrap();

        let wt_path = std::env::temp_dir().join(format!("hedgehog_wt_race_{}", uuid::Uuid::new_v4()));
        main_repo.add_worktree(&wt_path, "wt-branch", true).unwrap();
        let wt_repo = GitEngine::open(&wt_path).unwrap();

        // Main worktree creates stash #1 (`MAIN_WORK`).
        std::fs::write(main_repo.repo_path.join("app.txt"), "MAIN_WORK\n").unwrap();
        main_repo.stash_push(Some("main-stash"), true).unwrap();
        let stashes_before = main_repo.list_stashes().unwrap();
        assert_eq!(stashes_before.len(), 1);
        let main_stash_oid = stashes_before[0].oid.clone();

        // Linked worktree concurrently pushes stash #2 (`WT_WORK`), shifting `main_stash_oid` -> `stash@{1}`!
        std::fs::write(wt_path.join("app.txt"), "WT_WORK\n").unwrap();
        wt_repo.run_git(&["stash", "push", "-m", "wt-stash"]).unwrap();
        let wt_stash_oid = main_repo.list_stashes().unwrap()[0].oid.clone();
        assert_ne!(wt_stash_oid, main_stash_oid);

        // Checked operations at stale index 0 MUST reject cleanly without touching `wt_stash_oid`.
        assert!(main_repo.stash_apply_checked(0, &main_stash_oid).is_err());
        assert!(main_repo.stash_pop_checked(0, &main_stash_oid).is_err());
        assert_eq!(main_repo.list_stashes().unwrap().len(), 2);

        // Checked pop at index 1 applies ONLY `main_stash_oid` and drops ONLY `main_stash_oid`,
        // leaving `wt_stash_oid` intact at `stash@{0}`!
        main_repo.stash_pop_checked(1, &main_stash_oid).unwrap();
        assert_eq!(
            std::fs::read_to_string(main_repo.repo_path.join("app.txt")).unwrap(),
            "MAIN_WORK\n"
        );
        let remaining = main_repo.list_stashes().unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].oid, wt_stash_oid);

        // Also test direct immutable-OID apply + shifted `drop_stash_by_oid` when an external
        // worktree pushes a new stash AFTER OID resolution (simulating the mid-pre-check race)!
        main_repo.discard_file("app.txt", false).unwrap();
        std::fs::write(main_repo.repo_path.join("app.txt"), "TARGET_WORK\n").unwrap();
        main_repo.stash_push(Some("target-stash"), true).unwrap();
        let target_oid = main_repo.list_stashes().unwrap()[0].oid.clone();
        // External worktree pushes right after we resolved `target_oid` at index 0!
        std::fs::write(wt_path.join("app.txt"), "EXTERNAL_WORK\n").unwrap();
        wt_repo
            .run_git(&["stash", "push", "-m", "external-stash"])
            .unwrap();
        let external_oid = main_repo.list_stashes().unwrap()[0].oid.clone();
        // Applying `target_oid` directly still applies `TARGET_WORK`, and `drop_stash_by_oid`
        // finds its shifted slot (`stash@{1}`) and preserves `external_oid`!
        main_repo.run_git(&["stash", "apply", &target_oid]).unwrap();
        main_repo.drop_stash_by_oid(&target_oid, 0).unwrap();
        assert_eq!(
            std::fs::read_to_string(main_repo.repo_path.join("app.txt")).unwrap(),
            "TARGET_WORK\n"
        );
        let after_ext_race: Vec<String> = main_repo
            .list_stashes()
            .unwrap()
            .into_iter()
            .map(|s| s.oid)
            .collect();
        assert!(after_ext_race.contains(&external_oid));
        assert!(after_ext_race.contains(&wt_stash_oid));
        assert!(!after_ext_race.contains(&target_oid));

        let _ = main_repo.remove_worktree(&wt_path, true);
        let _ = std::fs::remove_dir_all(&wt_path);
        let _ = std::fs::remove_dir_all(&main_repo.repo_path);

        // 2. P0: `merge.renameLimit=1` with 2 exact renames (`old -> d1`) + 2 inexact renames
        //    (`old -> d2`): real `git stash apply` skips the 2 inexact renames, sees a 2-0
        //    plurality to `d1`, and would overwrite ignored `d1/secret.env`! Both default (Git
        //    2.38+ `TempObjDir` index `merge-tree`) and legacy fallback MUST block and protect it.
        let rlim_stash = file_test_repo();
        std::fs::write(rlim_stash.repo_path.join(".gitignore"), "*.env\n").unwrap();
        std::fs::create_dir_all(rlim_stash.repo_path.join("old")).unwrap();
        std::fs::write(rlim_stash.repo_path.join("old/e1.txt"), "exact one\n").unwrap();
        std::fs::write(rlim_stash.repo_path.join("old/e2.txt"), "exact two\n").unwrap();
        std::fs::write(
            rlim_stash.repo_path.join("old/a1.txt"),
            "l1\nl2\nl3\nl4\nl5\nbodyA\n",
        )
        .unwrap();
        std::fs::write(
            rlim_stash.repo_path.join("old/a2.txt"),
            "l1\nl2\nl3\nl4\nl5\nbodyB\n",
        )
        .unwrap();
        rlim_stash.stage_all().unwrap();
        rlim_stash.commit("base split renameLimit", false, false).unwrap();

        std::fs::write(rlim_stash.repo_path.join("old/secret.env"), "FROM_STASH\n").unwrap();
        rlim_stash.run_git(&["add", "-f", "old/secret.env"]).unwrap();
        rlim_stash.stash_push(Some("add secret"), false).unwrap();

        std::fs::create_dir_all(rlim_stash.repo_path.join("d1")).unwrap();
        std::fs::create_dir_all(rlim_stash.repo_path.join("d2")).unwrap();
        rlim_stash.run_git(&["mv", "old/e1.txt", "d1/e1.txt"]).unwrap();
        rlim_stash.run_git(&["mv", "old/e2.txt", "d1/e2.txt"]).unwrap();
        rlim_stash.run_git(&["mv", "old/a1.txt", "d2/b1.txt"]).unwrap();
        rlim_stash.run_git(&["mv", "old/a2.txt", "d2/b2.txt"]).unwrap();
        std::fs::write(
            rlim_stash.repo_path.join("d2/b1.txt"),
            "l1\nl2\nl3\nl4\nl5\nbodyA\nMOD\n",
        )
        .unwrap();
        std::fs::write(
            rlim_stash.repo_path.join("d2/b2.txt"),
            "l1\nl2\nl3\nl4\nl5\nbodyB\nMOD\n",
        )
        .unwrap();
        rlim_stash.stage_file("d2/b1.txt").unwrap();
        rlim_stash.stage_file("d2/b2.txt").unwrap();
        rlim_stash.run_git(&["config", "merge.renameLimit", "1"]).unwrap();
        std::fs::write(rlim_stash.repo_path.join("d1/secret.env"), "LOCAL_D1_KEEP\n").unwrap();

        let legacy_rlim_stash = rlim_stash.clone().with_legacy_merge_guard_for_test();
        for (label, eng) in [
            ("staged-default", &rlim_stash),
            ("staged-legacy-2.34", &legacy_rlim_stash),
        ] {
            let err_a = eng.stash_apply(0).expect_err(&format!(
                "{label}: merge.renameLimit=1 stash_apply must protect d1/secret.env"
            ));
            assert!(err_a.to_string().contains("d1/secret.env"), "{label}: {err_a}");
            assert_eq!(
                std::fs::read_to_string(rlim_stash.repo_path.join("d1/secret.env")).unwrap(),
                "LOCAL_D1_KEEP\n"
            );
            let err_p = eng.stash_pop(0).expect_err(&format!(
                "{label}: merge.renameLimit=1 stash_pop must protect d1/secret.env"
            ));
            assert!(err_p.to_string().contains("d1/secret.env"), "{label}: {err_p}");
            assert_eq!(
                std::fs::read_to_string(rlim_stash.repo_path.join("d1/secret.env")).unwrap(),
                "LOCAL_D1_KEEP\n"
            );
        }
        let _ = std::fs::remove_dir_all(&rlim_stash.repo_path);

        // 3. P0: Legacy Git (< 2.38) multi-commit Drop (`C1: +new/extra.txt`, `C2: mv old -> new`,
        //    `C3: +new/secret.env`, plan `[Drop C1, Drop C2, Pick C3]`) AND split delete+add Drop
        //    (`C1: rm old/keep.txt`, `C2: +new/keep.txt`, `C3: +new/secret.env`) MUST protect
        //    ignored `old/secret.env` on BOTH default Git AND legacy fallback!
        let mdrop = file_test_repo();
        std::fs::write(mdrop.repo_path.join(".gitignore"), "*.env\n").unwrap();
        std::fs::create_dir_all(mdrop.repo_path.join("old")).unwrap();
        std::fs::write(mdrop.repo_path.join("old/keep.txt"), "keep content\n").unwrap();
        mdrop.stage_all().unwrap();
        mdrop.commit("base old", false, false).unwrap();
        let base_mdrop = mdrop.run_git(&["rev-parse", "HEAD"]).unwrap().trim().to_string();

        std::fs::create_dir_all(mdrop.repo_path.join("new")).unwrap();
        std::fs::write(mdrop.repo_path.join("new/extra.txt"), "extra\n").unwrap();
        mdrop.stage_all().unwrap();
        mdrop.commit("c1 add new/extra.txt", false, false).unwrap();

        mdrop.run_git(&["mv", "old/keep.txt", "new/keep.txt"]).unwrap();
        mdrop.commit("c2 move old to new", false, false).unwrap();

        std::fs::write(mdrop.repo_path.join("new/secret.env"), "FROM_C3\n").unwrap();
        mdrop.run_git(&["add", "-f", "new/secret.env"]).unwrap();
        mdrop.commit("c3 add new/secret.env", false, false).unwrap();

        std::fs::create_dir_all(mdrop.repo_path.join("old")).unwrap();
        std::fs::write(mdrop.repo_path.join("old/secret.env"), "LOCAL_MULTI_DROP_KEEP\n").unwrap();

        let mut md_plan = crate::rebase::plan_interactive_rebase(&mdrop, &base_mdrop).unwrap();
        assert_eq!(md_plan.len(), 3);
        md_plan[0].action = RebaseAction::Drop;
        md_plan[1].action = RebaseAction::Drop;
        let legacy_mdrop = mdrop.clone().with_legacy_merge_guard_for_test();
        for (label, eng) in [("default", &mdrop), ("legacy-git-2.34", &legacy_mdrop)] {
            let err = crate::rebase::execute_interactive_rebase(eng, &base_mdrop, &md_plan)
                .expect_err(&format!("{label}: multi-commit Drop must protect old/secret.env"));
            assert!(err.to_string().contains("old/secret.env"), "{label} err: {err}");
            assert_eq!(
                std::fs::read_to_string(mdrop.repo_path.join("old/secret.env")).unwrap(),
                "LOCAL_MULTI_DROP_KEEP\n"
            );
        }
        let _ = std::fs::remove_dir_all(&mdrop.repo_path);

        // 3B. Split delete+add across two dropped commits (neither commit alone has an `R` entry!).
        let sdrop = file_test_repo();
        std::fs::write(sdrop.repo_path.join(".gitignore"), "*.env\n").unwrap();
        std::fs::create_dir_all(sdrop.repo_path.join("old")).unwrap();
        std::fs::write(sdrop.repo_path.join("old/keep.txt"), "split keep content\n").unwrap();
        sdrop.stage_all().unwrap();
        sdrop.commit("base split", false, false).unwrap();
        let base_sdrop = sdrop.run_git(&["rev-parse", "HEAD"]).unwrap().trim().to_string();

        sdrop.run_git(&["rm", "old/keep.txt"]).unwrap();
        sdrop.commit("c1 delete old/keep.txt", false, false).unwrap();

        std::fs::create_dir_all(sdrop.repo_path.join("new")).unwrap();
        std::fs::write(sdrop.repo_path.join("new/keep.txt"), "split keep content\n").unwrap();
        sdrop.stage_all().unwrap();
        sdrop.commit("c2 add new/keep.txt", false, false).unwrap();

        std::fs::write(sdrop.repo_path.join("new/secret.env"), "FROM_C3\n").unwrap();
        sdrop.run_git(&["add", "-f", "new/secret.env"]).unwrap();
        sdrop.commit("c3 add new/secret.env", false, false).unwrap();

        std::fs::create_dir_all(sdrop.repo_path.join("old")).unwrap();
        std::fs::write(sdrop.repo_path.join("old/secret.env"), "LOCAL_SPLIT_DROP_KEEP\n").unwrap();

        let mut sd_plan = crate::rebase::plan_interactive_rebase(&sdrop, &base_sdrop).unwrap();
        sd_plan[0].action = RebaseAction::Drop;
        sd_plan[1].action = RebaseAction::Drop;
        let legacy_sdrop = sdrop.clone().with_legacy_merge_guard_for_test();
        for (label, eng) in [("default", &sdrop), ("legacy-git-2.34", &legacy_sdrop)] {
            let err = crate::rebase::execute_interactive_rebase(eng, &base_sdrop, &sd_plan).expect_err(
                &format!("{label}: split delete+add Drop must protect old/secret.env"),
            );
            assert!(err.to_string().contains("old/secret.env"), "{label} err: {err}");
            assert_eq!(
                std::fs::read_to_string(sdrop.repo_path.join("old/secret.env")).unwrap(),
                "LOCAL_SPLIT_DROP_KEEP\n"
            );
        }
        let _ = std::fs::remove_dir_all(&sdrop.repo_path);

        // 4. P0: Branch change TOCTOU during interactive rebase MUST abort cleanly without
        //    rewriting any commit on the other branch (checked both in Rust pre-launch AND inside
        //    `SEQUENCE_EDITOR` before Git detaches HEAD).
        let toctou = file_test_repo();
        std::fs::write(toctou.repo_path.join("f.txt"), "base\n").unwrap();
        toctou.stage_all().unwrap();
        toctou.commit("base", false, false).unwrap();
        let base_t = toctou.run_git(&["rev-parse", "HEAD"]).unwrap().trim().to_string();

        std::fs::write(toctou.repo_path.join("f.txt"), "c1\n").unwrap();
        toctou.stage_all().unwrap();
        toctou.commit("c1", false, false).unwrap();
        std::fs::write(toctou.repo_path.join("f.txt"), "c2\n").unwrap();
        toctou.stage_all().unwrap();
        toctou.commit("c2", false, false).unwrap();
        let (orig_branch, orig_head) = crate::rebase::current_head_ref_and_oid(&toctou).unwrap();
        let mut t_plan = crate::rebase::plan_interactive_rebase(&toctou, &base_t).unwrap();
        t_plan[1].action = RebaseAction::Drop;

        // Create a second branch pointing to the same commit and switch to it.
        toctou.create_branch("other-branch", None, true).unwrap();
        let other_head_before = toctou
            .run_git(&["rev-parse", "refs/heads/other-branch"])
            .unwrap()
            .trim()
            .to_string();

        let err = crate::rebase::execute_interactive_rebase_for_head(
            &toctou,
            &base_t,
            &orig_branch,
            &orig_head,
            &t_plan,
        )
        .expect_err("interactive rebase must refuse when checked-out branch changed");
        assert!(err.to_string().contains("changed"), "got: {err}");
        assert_eq!(toctou.detect_repo_state(), RepoState::Clean);
        assert_eq!(
            toctou.current_branch_name().unwrap().as_deref(),
            Some("other-branch")
        );
        assert_eq!(
            toctou
                .run_git(&["rev-parse", "refs/heads/other-branch"])
                .unwrap()
                .trim(),
            other_head_before
        );
        let _ = std::fs::remove_dir_all(&toctou.repo_path);
    }

    #[test]
    fn multi_stash_concurrent_drop_legacy_rename_config_and_stash_precheck_fsck_clean() {
        // 1. P0: Multi-stash CAS drop preserves every sibling and concurrently pushed external
        //    stash (even when 2+ stashes exist and another worktree pushes concurrently).
        let repo = file_test_repo();
        std::fs::write(repo.repo_path.join("a.txt"), "base\n").unwrap();
        repo.stage_all().unwrap();
        repo.commit("init", false, false).unwrap();

        let wt_path = std::env::temp_dir().join(format!("hedgehog_wt_cas_{}", uuid::Uuid::new_v4()));
        repo.add_worktree(&wt_path, "wt-cas", true).unwrap();
        let wt = GitEngine::open(&wt_path).unwrap();

        std::fs::write(repo.repo_path.join("a.txt"), "s1\n").unwrap();
        repo.stash_push(Some("-leading-dash s1"), false).unwrap();
        std::fs::write(repo.repo_path.join("a.txt"), "s2\n").unwrap();
        repo.stash_push(Some("한글 s2"), false).unwrap();
        std::fs::write(repo.repo_path.join("a.txt"), "s3\n").unwrap();
        repo.stash_push(Some("s3"), false).unwrap();

        let list = repo.list_stashes().unwrap();
        assert_eq!(list.len(), 3);
        let oid_s3 = list[0].oid.clone();
        let oid_s2 = list[1].oid.clone();
        let oid_s1 = list[2].oid.clone();

        // Drop middle stash `oid_s2` while another thread concurrently stores a new stash from
        // the linked worktree. Pre-create the external stash object with `git stash create` so
        // `ext_oid` is exact (never raced on `rev-parse stash@{0}`), and retry `stash store` on
        // transient `refs/stash.lock` contention just like real concurrent Git clients.
        std::fs::write(wt_path.join("a.txt"), "EXT_WT_WORK\n").unwrap();
        let ext_oid = wt
            .run_git(&["stash", "create", "ext-wt-stash"])
            .unwrap()
            .trim()
            .to_string();
        assert!(!ext_oid.is_empty());
        let wt_clone = wt.clone();
        let ext_oid_clone = ext_oid.clone();
        let handle = std::thread::spawn(move || {
            for attempt in 0..10 {
                if wt_clone
                    .run_git(&["stash", "store", "--message=ext-wt-stash", &ext_oid_clone])
                    .is_ok()
                {
                    return;
                }
                if attempt + 1 < 10 {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
            }
            panic!("external worktree stash store failed after retries");
        });
        repo.drop_stash_by_oid(&oid_s2, 1).unwrap();
        handle.join().unwrap();

        let after: Vec<(String, String)> = repo
            .list_stashes()
            .unwrap()
            .into_iter()
            .map(|s| (s.oid, s.message))
            .collect();
        let after_oids: std::collections::HashSet<&str> = after.iter().map(|(o, _)| o.as_str()).collect();
        assert!(
            !after_oids.contains(oid_s2.as_str()),
            "target stash must be dropped"
        );
        assert!(after_oids.contains(oid_s1.as_str()), "sibling s1 must survive");
        assert!(after_oids.contains(oid_s3.as_str()), "sibling s3 must survive");
        assert!(
            after_oids.contains(ext_oid.as_str()),
            "concurrently pushed worktree stash must survive"
        );
        assert!(
            after
                .iter()
                .any(|(o, m)| o == &oid_s1 && m.contains("-leading-dash s1")),
            "exact message with leading dash must be preserved: {after:?}"
        );

        let _ = repo.remove_worktree(&wt_path, true);
        let _ = std::fs::remove_dir_all(&wt_path);
        let _ = std::fs::remove_dir_all(&repo.repo_path);

        // 2. P0: Legacy Git fallback rename config parsing:
        //    - `diff.renames=false` MUST NOT disable merge rename detection!
        //    - `merge.renameLimit=1k` (unit suffix) and `-1` (unlimited) override `diff.renameLimit=1`!
        //    - Valueless `[merge]\n\tdirectoryRenames` overrides earlier `directoryRenames = false`!
        let cfg_repo = file_test_repo();
        std::fs::write(cfg_repo.repo_path.join(".gitignore"), "*.env\n").unwrap();
        std::fs::create_dir_all(cfg_repo.repo_path.join("old_m")).unwrap();
        for i in 1..=4 {
            std::fs::write(
                cfg_repo.repo_path.join(format!("old_m/f_{i}.txt")),
                format!("l1\nl2\nl3\nl4\nl5\nitem_{i}\n"),
            )
            .unwrap();
        }
        cfg_repo.stage_all().unwrap();
        cfg_repo.commit("base cfg", false, false).unwrap();

        cfg_repo.create_branch("feat-cfg", None, true).unwrap();
        std::fs::write(cfg_repo.repo_path.join("old_m/secret.env"), "FROM_FEAT\n").unwrap();
        cfg_repo.run_git(&["add", "-f", "old_m/secret.env"]).unwrap();
        cfg_repo.commit("feat add secret", false, false).unwrap();

        cfg_repo.checkout("main").unwrap();
        std::fs::create_dir_all(cfg_repo.repo_path.join("new_m")).unwrap();
        for i in 1..=4 {
            cfg_repo
                .run_git(&["mv", &format!("old_m/f_{i}.txt"), &format!("new_m/g_{i}.txt")])
                .unwrap();
            std::fs::write(
                cfg_repo.repo_path.join(format!("new_m/g_{i}.txt")),
                format!("l1\nl2\nl3\nl4\nl5\nitem_{i}\nedited\n"),
            )
            .unwrap();
        }
        cfg_repo.stage_all().unwrap();
        cfg_repo.commit("move old_m to new_m", false, false).unwrap();
        std::fs::write(cfg_repo.repo_path.join("new_m/secret.env"), "LOCAL_CFG_KEEP\n").unwrap();

        let legacy_cfg = cfg_repo.clone().with_legacy_merge_guard_for_test();

        // 2A. `diff.renames=false` must NOT disable merge directory-rename protection!
        cfg_repo.run_git(&["config", "diff.renames", "false"]).unwrap();
        let err = legacy_cfg
            .merge("feat-cfg", false)
            .expect_err("legacy fallback must ignore diff.renames=false during merge");
        assert!(err.to_string().contains("new_m/secret.env"), "got: {err}");

        // 2B. `diff.renameLimit=1` + `merge.renameLimit=1k` (unit suffix!) must detect all 4 renames!
        cfg_repo.run_git(&["config", "diff.renameLimit", "1"]).unwrap();
        cfg_repo.run_git(&["config", "merge.renameLimit", "1k"]).unwrap();
        let err_1k = legacy_cfg
            .merge("feat-cfg", false)
            .expect_err("legacy fallback must parse merge.renameLimit=1k as 1024");
        assert!(err_1k.to_string().contains("new_m/secret.env"), "got: {err_1k}");

        // 2C. `diff.renameLimit=1` + `merge.renameLimit=-1` (negative = unlimited!) must detect all 4 renames!
        cfg_repo.run_git(&["config", "merge.renameLimit", "-1"]).unwrap();
        let err_neg = legacy_cfg
            .merge("feat-cfg", false)
            .expect_err("legacy fallback must treat merge.renameLimit=-1 as unlimited");
        assert!(err_neg.to_string().contains("new_m/secret.env"), "got: {err_neg}");

        // 2D. Valueless `[merge] directoryRenames` overriding earlier `directoryRenames = false`!
        let git_cfg_path = cfg_repo.git_dir().join("config");
        let mut cfg_txt = std::fs::read_to_string(&git_cfg_path).unwrap();
        cfg_txt.push_str("\n[merge]\n\tdirectoryRenames = false\n\tdirectoryRenames\n");
        std::fs::write(&git_cfg_path, cfg_txt).unwrap();
        let err_vless = legacy_cfg
            .merge("feat-cfg", false)
            .expect_err("valueless [merge] directoryRenames must re-enable directory rename protection");
        assert!(
            err_vless.to_string().contains("new_m/secret.env"),
            "got: {err_vless}"
        );
        assert_eq!(
            std::fs::read_to_string(cfg_repo.repo_path.join("new_m/secret.env")).unwrap(),
            "LOCAL_CFG_KEEP\n"
        );
        let _ = std::fs::remove_dir_all(&cfg_repo.repo_path);

        // 3. P1: Running stash pre-check with staged subdirectories MUST NOT write temporary tree
        //    OIDs into `.git/index`'s cache-tree (`git fsck --full` must stay 100% clean!).
        let fsck_repo = file_test_repo();
        std::fs::create_dir_all(fsck_repo.repo_path.join("sub")).unwrap();
        std::fs::write(fsck_repo.repo_path.join("sub/a.txt"), "v1\n").unwrap();
        fsck_repo.stage_all().unwrap();
        fsck_repo.commit("init", false, false).unwrap();

        std::fs::write(fsck_repo.repo_path.join("sub/a.txt"), "stashed\n").unwrap();
        fsck_repo.stash_push(Some("s"), false).unwrap();

        std::fs::create_dir_all(fsck_repo.repo_path.join("other/nested")).unwrap();
        std::fs::write(fsck_repo.repo_path.join("other/nested/b.txt"), "staged\n").unwrap();
        fsck_repo.stage_file("other/nested/b.txt").unwrap();

        // Trigger `check_stash_ignored_file_conflicts` via `stash_apply(0)`.
        fsck_repo.stash_apply(0).unwrap();
        // Verify `git fsck --full` stays clean.
        let fsck_out = fsck_repo.run_git(&["fsck", "--full"]).unwrap();
        assert!(
            !fsck_out.contains("invalid sha1 pointer"),
            "stash pre-check must never corrupt .git/index cache-tree: {fsck_out}"
        );
        let _ = std::fs::remove_dir_all(&fsck_repo.repo_path);
    }

    #[test]
    fn stash_drop_preserves_all_siblings_on_lock_failure_and_drops_in_place() {
        let engine = file_test_repo();
        std::fs::write(engine.repo_path.join("a.txt"), "base\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("init", false, false).unwrap();

        for i in 1..=3 {
            std::fs::write(engine.repo_path.join("a.txt"), format!("s{i}\n")).unwrap();
            engine.stash_push(Some(&format!("stash-{i}")), false).unwrap();
        }
        let before = engine.list_stashes().unwrap();
        assert_eq!(before.len(), 3);
        let oids_before: Vec<String> = before.iter().map(|s| s.oid.clone()).collect();

        // Hold `.git/refs/stash.lock` (simulating a failed drop / concurrent lock contention).
        // Dropping the middle stash MUST fail without wiping the 3 existing stashes (never 3 -> 0!).
        let stash_ref_lock = engine.git_common_dir().join("refs").join("stash.lock");
        std::fs::create_dir_all(stash_ref_lock.parent().unwrap()).unwrap();
        std::fs::write(&stash_ref_lock, b"locked").unwrap();
        let err = engine.stash_drop_checked(1, &oids_before[1]);
        let _ = std::fs::remove_file(&stash_ref_lock);
        assert!(err.is_err(), "drop must fail while refs/stash.lock is held");

        let after_fail = engine.list_stashes().unwrap();
        let oids_after_fail: Vec<String> = after_fail.iter().map(|s| s.oid.clone()).collect();
        assert_eq!(
            oids_after_fail, oids_before,
            "failed drop must never wipe sibling stashes (3 -> 0)"
        );

        // Now drop the middle stash cleanly: only `oids_before[1]` disappears; siblings stay intact!
        engine.stash_drop_checked(1, &oids_before[1]).unwrap();
        let after_ok = engine.list_stashes().unwrap();
        let oids_after_ok: Vec<String> = after_ok.iter().map(|s| s.oid.clone()).collect();
        assert_eq!(
            oids_after_ok,
            vec![oids_before[0].clone(), oids_before[2].clone()]
        );

        // Drop remaining 2 one by one (testing both `entries.len() > 1` and `entries.len() == 1` CAS path).
        engine.stash_drop_checked(1, &oids_before[2]).unwrap();
        assert_eq!(engine.list_stashes().unwrap().len(), 1);
        engine.stash_drop_checked(0, &oids_before[0]).unwrap();
        assert!(engine.list_stashes().unwrap().is_empty());

        let _ = std::fs::remove_dir_all(&engine.repo_path);
    }

    #[test]
    fn diff_prefix_and_format_configs_never_stage_discard_or_undo_wrong_file() {
        let engine = file_test_repo();
        std::fs::create_dir_all(engine.repo_path.join("dir")).unwrap();
        std::fs::create_dir_all(engine.repo_path.join("other")).unwrap();
        let base_content = "line1\nline2\nline3\nline4\n";
        std::fs::write(engine.repo_path.join("a.txt"), base_content).unwrap();
        std::fs::write(engine.repo_path.join("dir/a.txt"), base_content).unwrap();
        std::fs::write(engine.repo_path.join("other/a.txt"), base_content).unwrap();
        engine.stage_all().unwrap();
        engine.commit("base identical files", false, false).unwrap();

        // Configure adversarial diff settings that exist in Git 2.45–2.56+ (`diff.srcPrefix`,
        // `diff.dstPrefix`, `diff.noprefix`, `diff.mnemonicPrefix`, `diff.relative`,
        // `diff.suppressBlankEmpty`). Without canonical prefix overrides, `dir/a.txt` diffs
        // strip `dir/` under `git apply -p1` and mutate `a.txt` instead of `dir/a.txt`!
        for (src_pfx, dst_pfx) in [("", ""), ("x/other/", "y/other/")] {
            engine.run_git(&["config", "diff.srcPrefix", src_pfx]).unwrap();
            engine.run_git(&["config", "diff.dstPrefix", dst_pfx]).unwrap();
            engine.run_git(&["config", "diff.noprefix", "true"]).unwrap();
            engine
                .run_git(&["config", "diff.mnemonicPrefix", "true"])
                .unwrap();
            engine.run_git(&["config", "diff.relative", "true"]).unwrap();
            engine
                .run_git(&["config", "diff.suppressBlankEmpty", "true"])
                .unwrap();

            let edited = "line1\nEDITED_DIR_A\nline3\nline4\n";
            std::fs::write(engine.repo_path.join("dir/a.txt"), edited).unwrap();

            // 1. file_diff + stage_hunk + unstage_hunk must target ONLY `dir/a.txt`!
            let diff = engine.file_diff("dir/a.txt", false, false).unwrap();
            assert!(
                diff.header_lines.iter().any(|h| h == "--- a/dir/a.txt"),
                "file_diff must force canonical a/ prefix: {:?}",
                diff.header_lines
            );
            assert!(
                diff.header_lines.iter().any(|h| h == "+++ b/dir/a.txt"),
                "file_diff must force canonical b/ prefix: {:?}",
                diff.header_lines
            );
            engine.stage_hunk(&diff, 0).unwrap();
            let st_staged = engine.working_tree_status().unwrap();
            assert_eq!(st_staged.staged.len(), 1);
            assert_eq!(st_staged.staged[0].path, "dir/a.txt");
            assert!(
                st_staged.staged.iter().all(|f| f.path == "dir/a.txt"),
                "a.txt or other/a.txt must NOT be staged: {:?}",
                st_staged.staged
            );
            let staged_diff = engine.file_diff("dir/a.txt", true, false).unwrap();
            engine.unstage_hunk(&staged_diff, 0).unwrap();
            assert!(engine.working_tree_status().unwrap().staged.is_empty());

            // 2. discard_hunk must revert ONLY `dir/a.txt`, leaving `a.txt` and `other/a.txt` untouched!
            engine.discard_hunk(&diff, 0).unwrap();
            assert_eq!(
                std::fs::read_to_string(engine.repo_path.join("dir/a.txt")).unwrap(),
                base_content
            );
            assert_eq!(
                std::fs::read_to_string(engine.repo_path.join("a.txt")).unwrap(),
                base_content
            );
            assert_eq!(
                std::fs::read_to_string(engine.repo_path.join("other/a.txt")).unwrap(),
                base_content
            );

            // 3. discard_patch + discard_file + UndoManager::undo must restore ONLY `dir/a.txt`!
            std::fs::write(engine.repo_path.join("dir/a.txt"), edited).unwrap();
            let patch = engine.discard_patch("dir/a.txt").unwrap();
            assert!(patch.contains("--- a/dir/a.txt"), "patch: {patch:?}");
            assert!(patch.contains("+++ b/dir/a.txt"), "patch: {patch:?}");
            let (branch, head_oid) = engine.head_snapshot();
            engine.discard_file("dir/a.txt", false).unwrap();
            let mut undo = UndoManager::new();
            undo.push(
                "discard dir/a.txt",
                UndoActionKind::DiscardPatch {
                    file_path: "dir/a.txt".into(),
                    patch,
                    branch,
                    head_oid,
                },
            );
            undo.undo(&engine).unwrap();
            assert_eq!(
                std::fs::read_to_string(engine.repo_path.join("dir/a.txt")).unwrap(),
                edited,
                "Undo must restore dir/a.txt"
            );
            assert_eq!(
                std::fs::read_to_string(engine.repo_path.join("a.txt")).unwrap(),
                base_content,
                "Undo must never touch a.txt"
            );
            assert_eq!(
                std::fs::read_to_string(engine.repo_path.join("other/a.txt")).unwrap(),
                base_content,
                "Undo must never touch other/a.txt"
            );

            // 4. export_wip_patch must also emit canonical `a/dir/a.txt` / `b/dir/a.txt`!
            let wip = engine.export_wip_patch().unwrap();
            assert!(wip.contains("+++ b/dir/a.txt"), "wip: {wip:?}");

            // Reset `dir/a.txt` for next config pair.
            engine.discard_file("dir/a.txt", false).unwrap();
        }

        let _ = std::fs::remove_dir_all(&engine.repo_path);
    }

    #[test]
    fn stage_all_preserves_unmerged_entries_during_file_directory_path_conflicts() {
        let engine = file_test_repo();
        std::fs::create_dir_all(engine.repo_path.join("dir")).unwrap();
        std::fs::write(engine.repo_path.join("dir/sub.txt"), "base\n").unwrap();
        std::fs::write(engine.repo_path.join("item"), "item-base\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("base", false, false).unwrap();

        // Case 1: `dir/sub.txt` is UU-conflicted while directory `dir` is replaced by a regular
        // file `dir` on disk (`? dir` in status). `stage_all()` MUST NOT stage `dir` (which would
        // wipe all 3 unmerged stages of `dir/sub.txt` from `.git/index`), while still staging
        // unrelated `clean.txt`!
        engine.create_branch("other", None, true).unwrap();
        std::fs::write(engine.repo_path.join("dir/sub.txt"), "theirs\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("theirs dir/sub", false, false).unwrap();

        engine.checkout("main").unwrap();
        std::fs::write(engine.repo_path.join("dir/sub.txt"), "ours\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("ours dir/sub", false, false).unwrap();

        let _ = engine.merge("other", false);
        assert_eq!(engine.conflicted_paths().unwrap(), vec!["dir/sub.txt"]);

        std::fs::remove_dir_all(engine.repo_path.join("dir")).unwrap();
        std::fs::write(engine.repo_path.join("dir"), "colliding file\n").unwrap();
        std::fs::write(engine.repo_path.join("clean.txt"), "unrelated\n").unwrap();

        engine.stage_all().unwrap();
        assert_eq!(
            engine.conflicted_paths().unwrap(),
            vec!["dir/sub.txt"],
            "stage_all must NEVER wipe unmerged dir/sub.txt when colliding file `dir` exists"
        );
        let st = engine.working_tree_status().unwrap();
        assert!(
            st.staged.iter().any(|f| f.path == "clean.txt"),
            "unrelated clean.txt should still be staged: {:?}",
            st.staged
        );
        assert!(
            !st.staged.iter().any(|f| f.path == "dir"),
            "colliding file `dir` must not be staged: {:?}",
            st.staged
        );
        // `merge_abort()` must refuse to silently delete the colliding untracked file `dir`
        // while restoring unmerged `dir/sub.txt`, then succeed once `dir` is removed.
        let abort_err = engine
            .merge_abort()
            .expect_err("merge_abort must refuse to overwrite colliding untracked file `dir`");
        assert!(abort_err.to_string().contains("dir"), "got: {abort_err}");
        assert_eq!(
            std::fs::read_to_string(engine.repo_path.join("dir")).unwrap(),
            "colliding file\n"
        );
        std::fs::remove_file(engine.repo_path.join("dir")).unwrap();
        engine.merge_abort().unwrap();

        // Case 2: `item` is UD-conflicted while file `item` is replaced by directory `item/child.txt`.
        engine.create_branch("del-item", None, true).unwrap();
        engine.run_git(&["rm", "item"]).unwrap();
        engine.commit("delete item", false, false).unwrap();

        engine.checkout("main").unwrap();
        std::fs::write(engine.repo_path.join("item"), "ours-mod\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("mod item", false, false).unwrap();

        let _ = engine.merge("del-item", false);
        assert_eq!(engine.conflicted_paths().unwrap(), vec!["item"]);
        std::fs::remove_file(engine.repo_path.join("item")).unwrap();
        std::fs::create_dir_all(engine.repo_path.join("item")).unwrap();
        std::fs::write(engine.repo_path.join("item/child.txt"), "descendant\n").unwrap();
        std::fs::write(engine.repo_path.join("clean2.txt"), "unrelated2\n").unwrap();

        engine.stage_all().unwrap();
        assert_eq!(
            engine.conflicted_paths().unwrap(),
            vec!["item"],
            "stage_all must preserve unmerged `item` when colliding `item/child.txt` exists"
        );
        let st2 = engine.working_tree_status().unwrap();
        assert!(st2.staged.iter().any(|f| f.path == "clean2.txt"));
        assert!(!st2.staged.iter().any(|f| f.path == "item/child.txt"));
        let abort_err2 = engine
            .merge_abort()
            .expect_err("merge_abort must refuse to overwrite colliding untracked `item/child.txt`");
        assert!(
            abort_err2.to_string().contains("item/child.txt"),
            "got: {abort_err2}"
        );
        assert_eq!(
            std::fs::read_to_string(engine.repo_path.join("item/child.txt")).unwrap(),
            "descendant\n"
        );
        std::fs::remove_dir_all(engine.repo_path.join("item")).unwrap();
        engine.merge_abort().unwrap();

        let _ = std::fs::remove_dir_all(&engine.repo_path);
    }

    #[test]
    fn single_stage_file_and_unstage_file_preserve_nested_and_parent_conflict_stages() {
        let engine = file_test_repo();
        std::fs::create_dir_all(engine.repo_path.join("dir")).unwrap();
        std::fs::write(engine.repo_path.join("dir/sub.txt"), "base\n").unwrap();
        std::fs::write(engine.repo_path.join("item"), "item-base\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("base", false, false).unwrap();

        // Case 1: `dir/sub.txt` is UU-conflicted while regular file `dir` sits on disk.
        // Single `stage_file("dir")` MUST refuse instead of wiping `dir/sub.txt`'s conflict stages!
        engine.create_branch("other", None, true).unwrap();
        std::fs::write(engine.repo_path.join("dir/sub.txt"), "theirs\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("theirs", false, false).unwrap();

        engine.checkout("main").unwrap();
        std::fs::write(engine.repo_path.join("dir/sub.txt"), "ours\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("ours", false, false).unwrap();

        let _ = engine.merge("other", false);
        assert_eq!(engine.conflicted_paths().unwrap(), vec!["dir/sub.txt"]);

        std::fs::remove_dir_all(engine.repo_path.join("dir")).unwrap();
        std::fs::write(engine.repo_path.join("dir"), "file colliding with dir/sub.txt\n").unwrap();
        let err_stage = engine
            .stage_file("dir")
            .expect_err("single stage_file('dir') must refuse to wipe nested unmerged dir/sub.txt");
        assert!(err_stage.to_string().contains("dir"), "got: {err_stage}");
        assert_eq!(
            engine.conflicted_paths().unwrap(),
            vec!["dir/sub.txt"],
            "dir/sub.txt conflict stages must remain intact after refused stage_file('dir')"
        );

        // Also test `unstage_file("dir")` when `dir/sub.txt` is unmerged: MUST refuse instead of
        // running `git reset -- dir` (which recursively clears all unmerged entries under `dir/`!).
        let err_unstage = engine
            .unstage_file("dir")
            .expect_err("single unstage_file('dir') must refuse to wipe nested unmerged dir/sub.txt");
        assert!(err_unstage.to_string().contains("dir"), "got: {err_unstage}");
        assert_eq!(
            engine.conflicted_paths().unwrap(),
            vec!["dir/sub.txt"],
            "dir/sub.txt conflict stages must remain intact after refused unstage_file('dir')"
        );

        // Staging the EXACT resolved conflicted file `dir/sub.txt` must STILL work!
        std::fs::remove_file(engine.repo_path.join("dir")).unwrap();
        std::fs::create_dir_all(engine.repo_path.join("dir")).unwrap();
        std::fs::write(engine.repo_path.join("dir/sub.txt"), "resolved\n").unwrap();
        engine
            .stage_file("dir/sub.txt")
            .expect("staging the exact resolved conflicted file must remain allowed");
        assert!(engine.conflicted_paths().unwrap().is_empty());
        engine.merge_abort().unwrap();

        // Case 2: `item` is UD-conflicted while `item/child.txt` exists on disk.
        // Single `stage_file("item/child.txt")` MUST refuse instead of colliding with `item`!
        engine.create_branch("del-item", None, true).unwrap();
        engine.run_git(&["rm", "item"]).unwrap();
        engine.commit("del item", false, false).unwrap();

        engine.checkout("main").unwrap();
        std::fs::write(engine.repo_path.join("item"), "ours-mod\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("mod item", false, false).unwrap();

        let _ = engine.merge("del-item", false);
        assert_eq!(engine.conflicted_paths().unwrap(), vec!["item"]);
        std::fs::remove_file(engine.repo_path.join("item")).unwrap();
        std::fs::create_dir_all(engine.repo_path.join("item")).unwrap();
        std::fs::write(engine.repo_path.join("item/child.txt"), "child\n").unwrap();

        let err_child = engine
            .stage_file("item/child.txt")
            .expect_err("single stage_file('item/child.txt') must refuse while parent 'item' is conflicted");
        assert!(
            err_child.to_string().contains("item/child.txt"),
            "got: {err_child}"
        );
        assert_eq!(engine.conflicted_paths().unwrap(), vec!["item"]);

        std::fs::remove_dir_all(engine.repo_path.join("item")).unwrap();
        engine.merge_abort().unwrap();
        let _ = std::fs::remove_dir_all(&engine.repo_path);
    }

    #[test]
    fn concurrent_worktree_stash_push_during_drop_preserves_order_and_all_unselected_stashes() {
        let engine = file_test_repo();
        std::fs::write(engine.repo_path.join("a.txt"), "base\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("base", false, false).unwrap();

        // Create a linked worktree for concurrent external `git stash push` / `store`.
        let wt_path = std::env::temp_dir().join(format!("hedgehog_wt_stash_{}", uuid::Uuid::new_v4()));
        engine.add_worktree(&wt_path, "wt-branch", true).unwrap();
        let wt_engine = GitEngine::open(&wt_path).unwrap();

        // Create 4 initial stashes: newest-first `[S4, S3, S2, S1]`.
        let mut initial_oids = Vec::new();
        for i in 1..=4 {
            std::fs::write(engine.repo_path.join("a.txt"), format!("init-{i}\n")).unwrap();
            engine.stash_push(Some(&format!("init-{i}")), false).unwrap();
            initial_oids.push(engine.list_stashes().unwrap()[0].oid.clone());
        }
        // `initial_oids` is oldest-first: [S1, S2, S3, S4].
        let (s1, s2, s3, s4) = (
            initial_oids[0].clone(),
            initial_oids[1].clone(),
            initial_oids[2].clone(),
            initial_oids[3].clone(),
        );

        // Concurrent thread in linked worktree pushes 5 new external stashes while main repo
        // drops S2 (middle), S4 (top), and S1 (oldest) — keeping S3 untouched!
        let wt_for_thread = wt_engine.clone();
        let pusher = std::thread::spawn(move || {
            let mut ext_oids = Vec::new();
            for j in 1..=5 {
                std::fs::write(wt_for_thread.repo_path.join("a.txt"), format!("ext-{j}\n")).unwrap();
                let oid = wt_for_thread
                    .run_git(&["stash", "create", &format!("ext-{j}")])
                    .unwrap()
                    .trim()
                    .to_string();
                let mut stored = false;
                for _ in 0..40 {
                    if wt_for_thread
                        .run_git(&["stash", "store", "-m", &format!("ext-{j}"), &oid])
                        .is_ok()
                    {
                        stored = true;
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                assert!(stored, "external worktree stash store {j} must succeed");
                ext_oids.push(oid);
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            ext_oids
        });

        engine.drop_stash_by_oid(&s2, 0).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
        engine.drop_stash_by_oid(&s4, 0).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
        engine.drop_stash_by_oid(&s1, 0).unwrap();

        let ext_oids = pusher.join().unwrap();

        // Final stash list (newest-first) MUST be EXACTLY `[ext_5, ext_4, ext_3, ext_2, ext_1, S3]`:
        // - Zero unselected stashes lost (all 5 external stashes + S3 preserved!)
        // - Strict chronological order preserved (S3 stays oldest, ext_1..ext_5 stay in order!)
        let final_oids: Vec<String> = engine
            .list_stashes()
            .unwrap()
            .into_iter()
            .map(|s| s.oid)
            .collect();
        let mut expected: Vec<String> = ext_oids.into_iter().rev().collect();
        expected.push(s3);
        assert_eq!(
            final_oids, expected,
            "concurrent worktree push + drop must preserve every unselected stash in exact order"
        );

        let fsck = engine.run_git(&["fsck", "--full"]).unwrap();
        assert!(!fsck.contains("error"), "fsck must remain clean: {fsck}");

        let _ = engine.remove_worktree(&wt_path, true);
        let _ = std::fs::remove_dir_all(&wt_path);
        let _ = std::fs::remove_dir_all(&engine.repo_path);
    }

    #[test]
    fn discard_deleted_child_file_refuses_when_parent_path_is_a_file() {
        let engine = file_test_repo();
        std::fs::create_dir_all(engine.repo_path.join("dir/nested")).unwrap();
        std::fs::write(engine.repo_path.join("dir/sub.txt"), "tracked-sub\n").unwrap();
        std::fs::write(engine.repo_path.join("dir/nested/leaf.txt"), "tracked-leaf\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("add nested files", false, false).unwrap();

        // Delete the entire `dir/` tree and create a brand-new untracked file at `dir`.
        std::fs::remove_dir_all(engine.repo_path.join("dir")).unwrap();
        std::fs::write(engine.repo_path.join("dir"), "PRECIOUS_NEW_FILE\n").unwrap();

        // Restoring deleted `dir/sub.txt` or `dir/nested/leaf.txt` MUST fail without unlinking `dir`.
        let err1 = engine
            .discard_file("dir/sub.txt", false)
            .expect_err("discard_file must refuse to unlink parent file `dir`");
        assert!(err1.to_string().contains("dir"), "got: {err1}");
        let err2 = engine
            .discard_file("dir/nested/leaf.txt", false)
            .expect_err("discard_file must refuse to unlink ancestor file `dir`");
        assert!(err2.to_string().contains("dir"), "got: {err2}");
        assert_eq!(
            std::fs::read_to_string(engine.repo_path.join("dir")).unwrap(),
            "PRECIOUS_NEW_FILE\n"
        );
        let _ = std::fs::remove_dir_all(&engine.repo_path);
    }

    #[test]
    fn stash_drop_top_rolls_back_reflog_if_refs_stash_update_fails() {
        let engine = file_test_repo();
        std::fs::write(engine.repo_path.join("f.txt"), "base\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("base", false, false).unwrap();

        for i in 1..=3 {
            std::fs::write(engine.repo_path.join("f.txt"), format!("s{i}\n")).unwrap();
            engine.stash_push(Some(&format!("stash-{i}")), false).unwrap();
        }
        let before_list: Vec<String> = engine
            .list_stashes()
            .unwrap()
            .into_iter()
            .map(|s| s.oid)
            .collect();
        assert_eq!(before_list.len(), 3);
        let before_ref = engine
            .run_git(&["rev-parse", "--verify", "refs/stash"])
            .unwrap()
            .trim()
            .to_string();
        assert_eq!(before_ref, before_list[0]);

        // Simulate a failure while renaming `refs/stash.lock` -> `refs/stash` on top drop.
        let failing_engine = engine.clone().with_failing_stash_ref_rename_for_test();
        let err = failing_engine
            .stash_drop_checked(0, &before_list[0])
            .expect_err("drop must report error when refs/stash rename fails");
        assert!(
            err.to_string().contains("simulated") || err.to_string().contains("denied"),
            "got: {err}"
        );

        // Both `logs/refs/stash` (`git stash list`) AND `refs/stash` MUST remain 100% consistent!
        let after_list: Vec<String> = engine
            .list_stashes()
            .unwrap()
            .into_iter()
            .map(|s| s.oid)
            .collect();
        let after_ref = engine
            .run_git(&["rev-parse", "--verify", "refs/stash"])
            .unwrap()
            .trim()
            .to_string();
        assert_eq!(
            after_list, before_list,
            "failed top stash drop must roll back logs/refs/stash"
        );
        assert_eq!(
            after_ref, before_ref,
            "refs/stash must still match stash@{{0}} after failed drop"
        );
        assert!(
            !engine.git_common_dir().join("refs").join("stash.lock").exists(),
            "refs/stash.lock must be cleaned up on failure"
        );
        assert!(
            !engine
                .git_common_dir()
                .join("logs")
                .join("refs")
                .join("stash.lock")
                .exists(),
            "logs/refs/stash.lock must be cleaned up on failure"
        );
        let _ = std::fs::remove_dir_all(&engine.repo_path);
    }

    #[test]
    fn cp949_repo_amend_preserves_korean_subject_and_body() {
        let engine = file_test_repo();
        engine
            .run_git(&["config", "i18n.commitEncoding", "cp949"])
            .unwrap();
        engine
            .run_git(&["config", "i18n.logOutputEncoding", "cp949"])
            .unwrap();

        std::fs::write(engine.repo_path.join("a.txt"), "v1\n").unwrap();
        engine.stage_all().unwrap();
        // Raw CP949 bytes for "한글 제목\n\n한글 본문\n"
        // 한=C7D1, 글=B1DB, ' '=20, 제=C1A6, 목=B8F1, 본=BABB, 문=B9AE
        let cp949_msg: Vec<u8> = vec![
            0xC7, 0xD1, 0xB1, 0xDB, b' ', 0xC1, 0xA6, 0xB8, 0xF1, b'\n', b'\n', 0xC7, 0xD1, 0xB1, 0xDB, b' ',
            0xBA, 0xBB, 0xB9, 0xAE, b'\n',
        ];
        let msg_path = engine.repo_path.join(".git").join("cp949_msg.bin");
        std::fs::write(&msg_path, &cp949_msg).unwrap();
        let msg_path_str = msg_path.to_string_lossy().into_owned();
        engine.run_git(&["commit", "-F", &msg_path_str]).unwrap();
        let _ = std::fs::remove_file(&msg_path);

        // Reading via `head_commit_message()` and `load_commit_graph_with_refs()` must decode cleanly.
        let (subj, body) = engine.head_commit_message().unwrap().unwrap();
        assert_eq!(subj, "한글 제목");
        assert_eq!(body, "한글 본문");
        let graph = engine.load_commit_graph_with_refs(10, 0, None, None).unwrap();
        assert_eq!(graph[0].subject, "한글 제목");
        assert_eq!(graph[0].body, "한글 본문");

        // Amending with UTF-8 Korean in a CP949 repo must store a valid, uncorrupted commit.
        std::fs::write(engine.repo_path.join("a.txt"), "v2\n").unwrap();
        engine.stage_all().unwrap();
        engine
            .commit("수정된 한글 제목\n\n수정된 한글 본문", true, false)
            .unwrap();

        let (amended_subj, amended_body) = engine.head_commit_message().unwrap().unwrap();
        assert_eq!(amended_subj, "수정된 한글 제목");
        assert_eq!(amended_body, "수정된 한글 본문");
        let raw_utf8 = engine
            .run_git(&["log", "-1", "--encoding=UTF-8", "--format=%s%x1f%b", "HEAD"])
            .unwrap();
        assert_eq!(raw_utf8.trim(), "수정된 한글 제목\x1f수정된 한글 본문");
        let _ = std::fs::remove_dir_all(&engine.repo_path);
    }

    #[test]
    fn discard_hunk_refuses_when_file_externally_edited_and_never_shifts_to_another_block() {
        let engine = file_test_repo();
        let base = [
            "top1", "top2", "top3", "c1", "c2", "c3", "target", "d1", "d2", "d3", "mid1", "mid2", "mid3",
            "c1", "c2", "c3", "target", "d1", "d2", "d3", "bot1",
        ]
        .join("\n")
            + "\n";
        std::fs::write(engine.repo_path.join("dup.txt"), &base).unwrap();
        engine.stage_all().unwrap();
        engine.commit("base", false, false).unwrap();

        // Edit block 1 (`target` -> `edited`) and capture FileDiff (as UI would).
        let edit1 = [
            "top1", "top2", "top3", "c1", "c2", "c3", "edited", "d1", "d2", "d3", "mid1", "mid2", "mid3",
            "c1", "c2", "c3", "target", "d1", "d2", "d3", "bot1",
        ]
        .join("\n")
            + "\n";
        std::fs::write(engine.repo_path.join("dup.txt"), &edit1).unwrap();
        let stale_diff = engine.file_diff("dup.txt", false, false).unwrap();
        assert_eq!(stale_diff.hunks.len(), 1);

        // External editor changes block 1 to `external_keep` AND changes block 2 to `edited`
        // (same 3 lines of context before/after so raw `git apply -R` would shift and wipe block 2!).
        let external_edit = [
            "top1",
            "top2",
            "top3",
            "c1",
            "c2",
            "c3",
            "external_keep",
            "d1",
            "d2",
            "d3",
            "mid1",
            "mid2",
            "mid3",
            "c1",
            "c2",
            "c3",
            "edited",
            "d1",
            "d2",
            "d3",
            "bot1",
        ]
        .join("\n")
            + "\n";
        std::fs::write(engine.repo_path.join("dup.txt"), &external_edit).unwrap();

        let err = engine
            .discard_hunk(&stale_diff, 0)
            .expect_err("discard_hunk must refuse stale diff after external edit");
        assert!(err.to_string().contains("changed on disk"), "got: {err}");
        assert_eq!(
            std::fs::read_to_string(engine.repo_path.join("dup.txt")).unwrap(),
            external_edit,
            "external edits in both blocks must remain completely untouched"
        );

        // Fresh diff discards cleanly at the exact hunk location.
        let fresh_diff = engine.file_diff("dup.txt", false, false).unwrap();
        assert_eq!(fresh_diff.hunks.len(), 2);
        engine.discard_hunk(&fresh_diff, 1).unwrap();
        let after = std::fs::read_to_string(engine.repo_path.join("dup.txt")).unwrap();
        assert!(after.contains("external_keep"));
        assert!(!after.contains("edited"));
        let _ = std::fs::remove_dir_all(&engine.repo_path);
    }

    #[test]
    fn stage_all_batches_15_dir_replaced_tracked_files_preserving_separate_conflict() {
        let engine = file_test_repo();
        std::fs::write(engine.repo_path.join(".gitignore"), "*.ign\n").unwrap();
        std::fs::write(engine.repo_path.join("conflict.txt"), "base\n").unwrap();
        for i in 0..15 {
            std::fs::write(engine.repo_path.join(format!("item_{i:02}")), format!("v{i}\n")).unwrap();
        }
        engine.stage_all().unwrap();
        engine.commit("base", false, false).unwrap();

        engine.create_branch("other", None, true).unwrap();
        std::fs::write(engine.repo_path.join("conflict.txt"), "other\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("other edit", false, false).unwrap();

        engine.checkout("main").unwrap();
        std::fs::write(engine.repo_path.join("conflict.txt"), "main\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("main edit", false, false).unwrap();

        let _ = engine.run_git(&["merge", "other"]);
        assert_eq!(engine.conflicted_paths().unwrap(), vec!["conflict.txt"]);

        // Replace all 15 tracked regular files with directories containing ignored children,
        // plus one normal untracked file.
        for i in 0..15 {
            let name = format!("item_{i:02}");
            std::fs::remove_file(engine.repo_path.join(&name)).unwrap();
            std::fs::create_dir(engine.repo_path.join(&name)).unwrap();
            std::fs::write(
                engine.repo_path.join(&name).join("child.ign"),
                format!("ignored-child-{i}\n"),
            )
            .unwrap();
        }
        std::fs::write(engine.repo_path.join("extra.txt"), "extra\n").unwrap();

        engine.stage_all().unwrap();

        // Separate unmerged conflict MUST remain conflicted!
        assert_eq!(engine.conflicted_paths().unwrap(), vec!["conflict.txt"]);
        let status = engine.working_tree_status().unwrap();
        // All 15 deleted files are staged as Deleted, ignored children stay unstaged, and `extra.txt` is Added.
        for i in 0..15 {
            let name = format!("item_{i:02}");
            assert!(
                status
                    .staged
                    .iter()
                    .any(|f| f.path == name && f.kind == FileChangeKind::Deleted),
                "expected {name} deletion to be staged"
            );
            assert!(
                !status
                    .staged
                    .iter()
                    .any(|f| f.path == format!("{name}/child.ign")),
                "ignored child inside {name}/ must NOT be staged"
            );
        }
        assert!(
            status
                .staged
                .iter()
                .any(|f| f.path == "extra.txt" && f.kind == FileChangeKind::Added)
        );
        let _ = std::fs::remove_dir_all(&engine.repo_path);
    }

    #[test]
    fn rebase_guard_blocks_ignored_file_under_utf16_log_output_encoding_and_rebase_merges_config() {
        let engine = file_test_repo();
        std::fs::write(engine.repo_path.join(".gitignore"), "secret.env\n").unwrap();
        std::fs::write(engine.repo_path.join("base.txt"), "base\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("base", false, false).unwrap();

        // Commit 1 adds secret.env; Commit 2 removes secret.env.
        std::fs::write(engine.repo_path.join("secret.env"), "from-c1\n").unwrap();
        engine.run_git(&["add", "-f", "secret.env"]).unwrap();
        engine.commit("c1 add secret", false, false).unwrap();
        std::fs::remove_file(engine.repo_path.join("secret.env")).unwrap();
        engine.stage_all().unwrap();
        engine.commit("c2 remove secret", false, false).unwrap();

        // Hostile user config: UTF-16 log output + log.showRoot=false + diff.ignoreSubmodules=all.
        engine
            .run_git(&["config", "i18n.logOutputEncoding", "utf-16"])
            .unwrap();
        engine.run_git(&["config", "log.showRoot", "false"]).unwrap();
        engine
            .run_git(&["config", "diff.ignoreSubmodules", "all"])
            .unwrap();

        // Create ignored local `secret.env` on disk.
        std::fs::write(engine.repo_path.join("secret.env"), "LOCAL_SECRET\n").unwrap();

        // Interactive rebase squash must STILL block overwriting `secret.env`!
        let mut items = rebase::plan_interactive_rebase(&engine, "HEAD~2").unwrap();
        items[1].action = RebaseAction::Squash;
        let err = rebase::execute_interactive_rebase(&engine, "HEAD~2", &items)
            .expect_err("UTF-16 logOutputEncoding must never bypass rebase ignored-file guard");
        assert!(err.to_string().contains("secret.env"), "got: {err}");
        assert_eq!(
            std::fs::read_to_string(engine.repo_path.join("secret.env")).unwrap(),
            "LOCAL_SECRET\n"
        );
        let _ = std::fs::remove_dir_all(&engine.repo_path);
    }

    #[test]
    fn pull_rebase_with_rebase_merges_config_blocks_ignored_file_overwrite() {
        let remote_dir =
            std::env::temp_dir().join(format!("hedgehog_pull_rbm_remote_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&remote_dir).unwrap();
        let remote_engine = GitEngine::init_repo(&remote_dir, "main").unwrap();
        for (k, v) in [
            ("user.name", "Hedgehog CI"),
            ("user.email", "ci@git-hedgehog.app"),
            ("commit.gpgSign", "false"),
        ] {
            remote_engine.run_git(&["config", k, v]).unwrap();
        }
        std::fs::write(remote_engine.repo_path.join(".gitignore"), "secret.env\n").unwrap();
        std::fs::write(remote_engine.repo_path.join("base.txt"), "base\n").unwrap();
        remote_engine.stage_all().unwrap();
        remote_engine.commit("base", false, false).unwrap();

        // Clone locally so `main` tracks `origin/main`.
        let local_dir =
            std::env::temp_dir().join(format!("hedgehog_pull_rbm_local_{}", uuid::Uuid::new_v4()));
        let local = GitEngine::clone_repo(&remote_dir.to_string_lossy(), &local_dir).unwrap();
        for (k, v) in [
            ("user.name", "Hedgehog CI"),
            ("user.email", "ci@git-hedgehog.app"),
            ("commit.gpgSign", "false"),
            ("rebase.rebaseMerges", "true"),
            ("rebase.backend", "apply"),
        ] {
            local.run_git(&["config", k, v]).unwrap();
        }

        // Advance remote with a new commit so pull rebase replays local commits.
        std::fs::write(remote_engine.repo_path.join("remote.txt"), "remote\n").unwrap();
        remote_engine.stage_all().unwrap();
        remote_engine.commit("remote advance", false, false).unwrap();

        // Local has a side branch adding `secret.env`, merged into `main`, then `secret.env` deleted.
        local.create_branch("side", None, true).unwrap();
        std::fs::write(local.repo_path.join("secret.env"), "from-side\n").unwrap();
        local.run_git(&["add", "-f", "secret.env"]).unwrap();
        local.commit("side add secret", false, false).unwrap();
        local.checkout("main").unwrap();
        local
            .run_git(&["merge", "--no-ff", "-m", "merge side", "side"])
            .unwrap();
        std::fs::remove_file(local.repo_path.join("secret.env")).unwrap();
        local.stage_all().unwrap();
        local.commit("drop secret", false, false).unwrap();

        // Put ignored `secret.env` on disk and run `pull(PullMode::Rebase)`.
        std::fs::write(local.repo_path.join("secret.env"), "LOCAL_SECRET\n").unwrap();
        let err = local
            .pull(PullMode::Rebase)
            .expect_err("pull(PullMode::Rebase) must block overwriting ignored secret.env");
        assert!(err.to_string().contains("secret.env"), "got: {err}");
        assert_eq!(
            std::fs::read_to_string(local.repo_path.join("secret.env")).unwrap(),
            "LOCAL_SECRET\n"
        );
        let _ = std::fs::remove_dir_all(&local_dir);
        let _ = std::fs::remove_dir_all(&remote_dir);
    }

    #[test]
    fn stage_and_unstage_hunk_reject_stale_diff_and_utf8_write_protects_cp949_tag_and_stash() {
        let repo = file_test_repo();
        let file_path = repo.repo_path.join("lines.txt");
        let base_lines = "a1\na2\na3\na4\na5\na6\na7\na8\na9\na10\n";
        std::fs::write(&file_path, base_lines).unwrap();
        repo.stage_all().unwrap();
        repo.commit("seed lines", false, false).unwrap();

        // 1. Stale `stage_hunk` must be rejected after an external edit shifts the file.
        std::fs::write(&file_path, "a1\nMODIFIED_A2\na3\na4\na5\na6\na7\na8\na9\na10\n").unwrap();
        let stale_unstaged = repo.file_diff("lines.txt", false, false).unwrap();
        assert_eq!(stale_unstaged.hunks.len(), 1);
        std::fs::write(
            &file_path,
            "INSERTED_TOP\na1\nMODIFIED_A2\na3\na4\na5\na6\na7\na8\na9\na10\n",
        )
        .unwrap();
        let err = repo
            .stage_hunk(&stale_unstaged, 0)
            .expect_err("stage_hunk must reject stale diff after external file edit");
        assert!(err.to_string().contains("changed on disk"), "got: {err}");
        assert!(
            repo.run_git(&["diff", "--cached", "--name-only"])
                .unwrap()
                .trim()
                .is_empty(),
            "index must stay clean after rejected stale stage_hunk"
        );

        // 2. Stale `unstage_hunk` must be rejected after an external index modification.
        repo.stage_file("lines.txt").unwrap();
        let stale_staged = repo.file_diff("lines.txt", true, false).unwrap();
        assert_eq!(stale_staged.hunks.len(), 1);
        std::fs::write(
            &file_path,
            "INSERTED_TOP\na1\nSECOND_EDIT\na3\na4\na5\na6\na7\na8\na9\na10\n",
        )
        .unwrap();
        repo.stage_file("lines.txt").unwrap();
        let err = repo
            .unstage_hunk(&stale_staged, 0)
            .expect_err("unstage_hunk must reject stale diff after index changed");
        assert!(err.to_string().contains("changed on disk"), "got: {err}");

        // Reset clean before testing CP949 tag and stash UTF-8 preservation.
        repo.run_git(&["reset", "--hard", "HEAD"]).unwrap();
        repo.run_git(&["config", "--local", "i18n.commitEncoding", "cp949"])
            .unwrap();
        repo.run_git(&["config", "--local", "i18n.logOutputEncoding", "cp949"])
            .unwrap();

        // 3. Annotated tag and stash push must preserve UTF-8 Korean messages cleanly.
        let head = repo.run_git(&["rev-parse", "HEAD"]).unwrap().trim().to_string();
        let tag_msg = "릴리즈 v1.0 한글 태그";
        repo.create_tag("v1.0-ko", &head, Some(tag_msg)).unwrap();
        let raw_tag = repo.run_git(&["cat-file", "-p", "refs/tags/v1.0-ko"]).unwrap();
        assert!(
            raw_tag.contains(tag_msg),
            "annotated tag must store exact UTF-8 Korean message: {raw_tag}"
        );
        let read_tag = repo
            .run_git(&["for-each-ref", "--format=%(contents)", "refs/tags/v1.0-ko"])
            .unwrap();
        assert_eq!(read_tag.trim(), tag_msg);

        std::fs::write(&file_path, "stash-change\n").unwrap();
        let stash_msg = "임시 작업 한글 스태시";
        repo.stash_push(Some(stash_msg), false).unwrap();
        let stashes = repo.list_stashes().unwrap();
        assert!(
            stashes.iter().any(|s| s.message.contains(stash_msg)),
            "stash must preserve UTF-8 Korean message under CP949 config: {stashes:?}"
        );

        let _ = std::fs::remove_dir_all(&repo.repo_path);
    }

    #[test]
    fn hard_reset_merge_abort_untracked_hunk_stage_force_refspec_and_clean_apply_guards() {
        let repo = file_test_repo();

        // 1. Hard Reset must block overwriting an ignored local file tracked in the target commit.
        std::fs::write(repo.repo_path.join("secret.env"), "TRACKED_IN_C1\n").unwrap();
        repo.stage_all().unwrap();
        repo.commit("c1 with secret", false, false).unwrap();
        let c1 = repo.run_git(&["rev-parse", "HEAD"]).unwrap().trim().to_string();

        std::fs::remove_file(repo.repo_path.join("secret.env")).unwrap();
        std::fs::write(repo.repo_path.join(".gitignore"), "secret.env\n").unwrap();
        repo.stage_all().unwrap();
        repo.commit("c2 remove and ignore secret", false, false).unwrap();
        std::fs::write(repo.repo_path.join("secret.env"), "LOCAL_KEYS\n").unwrap();

        let err = repo
            .reset(&c1, ResetMode::Hard)
            .expect_err("Hard reset must block overwriting ignored local secret.env");
        assert!(err.to_string().contains("secret.env"), "got: {err}");
        assert_eq!(
            std::fs::read_to_string(repo.repo_path.join("secret.env")).unwrap(),
            "LOCAL_KEYS\n"
        );
        std::fs::remove_file(repo.repo_path.join("secret.env")).unwrap();

        // 2. Partial hunk/line staging must work on untracked files (and still reject stale edits).
        std::fs::write(repo.repo_path.join("brand_new.txt"), "line1\nline2\nline3\n").unwrap();
        let untracked_diff = repo.file_diff("brand_new.txt", false, true).unwrap();
        repo.stage_lines(&untracked_diff, 0, &[0]).unwrap();
        let staged_new = repo.run_git(&["show", ":brand_new.txt"]).unwrap();
        assert_eq!(staged_new, "line1\n");
        repo.unstage_file("brand_new.txt").unwrap();
        std::fs::remove_file(repo.repo_path.join("brand_new.txt")).unwrap();

        // 3. Normal push must reject `+ref:ref` force-push refspecs.
        let err = repo
            .push(false, false, "origin", Some("+main:main"))
            .expect_err("normal push must reject +ref:ref force refspec");
        assert!(err.to_string().contains("Force-push refspecs"), "got: {err}");

        // 4. `apply_patch` must refuse during active merge, and `merge_abort` must guard ignored
        //    files created during the conflict pause at paths deleted by the incoming merge.
        std::fs::write(repo.repo_path.join("conflict.txt"), "base\n").unwrap();
        std::fs::write(repo.repo_path.join("gone.env"), "tracked-on-main\n").unwrap();
        repo.run_git(&["add", "-f", "conflict.txt", "gone.env"]).unwrap();
        repo.commit("base merge", false, false).unwrap();

        repo.create_branch("incoming", None, true).unwrap();
        std::fs::write(repo.repo_path.join("conflict.txt"), "incoming\n").unwrap();
        std::fs::remove_file(repo.repo_path.join("gone.env")).unwrap();
        std::fs::write(repo.repo_path.join(".gitignore"), "secret.env\ngone.env\n").unwrap();
        repo.stage_all().unwrap();
        repo.commit("incoming deletes gone.env", false, false).unwrap();

        repo.checkout("main").unwrap();
        std::fs::write(repo.repo_path.join("conflict.txt"), "ours\n").unwrap();
        repo.stage_all().unwrap();
        repo.commit("ours edits conflict", false, false).unwrap();

        let _ = repo.merge("incoming", false);
        assert_eq!(repo.detect_repo_state(), RepoState::Merging);
        let err = repo
            .apply_patch("diff --git a/x b/x\n")
            .expect_err("apply_patch must refuse while RepoState::Merging");
        assert!(err.to_string().contains("active Git operation"), "got: {err}");

        std::fs::write(repo.repo_path.join("gone.env"), "LOCAL_DURING_MERGE\n").unwrap();
        let err = repo
            .merge_abort()
            .expect_err("merge_abort must block overwriting ignored local gone.env");
        assert!(err.to_string().contains("gone.env"), "got: {err}");
        assert_eq!(
            std::fs::read_to_string(repo.repo_path.join("gone.env")).unwrap(),
            "LOCAL_DURING_MERGE\n"
        );
        std::fs::remove_file(repo.repo_path.join("gone.env")).unwrap();
        repo.merge_abort().unwrap();
        assert_eq!(repo.detect_repo_state(), RepoState::Clean);

        // 5. `reset --hard HEAD` must protect ignored files at staged-deletion paths AND inside a
        //    directory that replaced a tracked regular file (`foo` -> `foo/secret.env`).
        std::fs::write(repo.repo_path.join("foo"), "regular-tracked-file\n").unwrap();
        repo.stage_all().unwrap();
        repo.commit("track regular file foo", false, false).unwrap();

        std::fs::remove_file(repo.repo_path.join("foo")).unwrap();
        repo.stage_file("foo").unwrap();
        std::fs::create_dir_all(repo.repo_path.join("foo")).unwrap();
        std::fs::write(repo.repo_path.join("foo/secret.env"), "NESTED_LOCAL_SECRET\n").unwrap();
        let err = repo
            .reset("HEAD", ResetMode::Hard)
            .expect_err("reset --hard HEAD must scan directory foo/ replacing tracked file foo");
        assert!(err.to_string().contains("foo/secret.env"), "got: {err}");
        assert_eq!(
            std::fs::read_to_string(repo.repo_path.join("foo/secret.env")).unwrap(),
            "NESTED_LOCAL_SECRET\n"
        );

        // Even WITHOUT staging the deletion of regular file `foo`, a tracked regular file replaced
        // on disk by directory `foo/secret.env` must NOT be mistaken for a `160000` gitlink when
        // resetting to another commit that writes `foo`!
        repo.unstage_file("foo").unwrap();
        std::fs::remove_dir_all(repo.repo_path.join("foo")).unwrap();
        std::fs::write(repo.repo_path.join("foo"), "regular-tracked-file-v2\n").unwrap();
        repo.stage_file("foo").unwrap();
        repo.commit("update regular file foo", false, false).unwrap();
        let prev = repo.run_git(&["rev-parse", "HEAD~1"]).unwrap().trim().to_string();
        std::fs::remove_file(repo.repo_path.join("foo")).unwrap();
        std::fs::create_dir_all(repo.repo_path.join("foo")).unwrap();
        std::fs::write(repo.repo_path.join("foo/secret.env"), "NESTED_LOCAL_SECRET\n").unwrap();
        let err = repo
            .reset(&prev, ResetMode::Hard)
            .expect_err("hard reset must not treat tracked regular file foo as a gitlink directory");
        assert!(err.to_string().contains("foo/secret.env"), "got: {err}");
        assert_eq!(
            std::fs::read_to_string(repo.repo_path.join("foo/secret.env")).unwrap(),
            "NESTED_LOCAL_SECRET\n"
        );
        std::fs::remove_dir_all(repo.repo_path.join("foo")).unwrap();
        repo.reset("HEAD", ResetMode::Hard).unwrap();

        let _ = std::fs::remove_dir_all(&repo.repo_path);
    }

    #[test]
    fn autostash_conflict_abort_skip_unmerged_stage_unstaged_dir_swap_and_alt_odb_quoting() {
        // 1. C-quoting for Windows `;`-containing `GIT_ALTERNATE_OBJECT_DIRECTORIES`.
        assert_eq!(
            crate::git_exec::c_quote_git_alt_odb_path(r"C:\work\a;b\repo\.git\objects", ';'),
            r#""C:\\work\\a;b\\repo\\.git\\objects""#
        );
        assert_eq!(
            crate::git_exec::c_quote_git_alt_odb_path(r"C:\work\plain\repo\.git\objects", ';'),
            r"C:\work\plain\repo\.git\objects"
        );

        let repo = file_test_repo();
        std::fs::write(repo.repo_path.join(".gitignore"), "*.env\n").unwrap();
        std::fs::write(repo.repo_path.join("c.txt"), "base\n").unwrap();
        std::fs::write(repo.repo_path.join("dirty.txt"), "base-dirty\n").unwrap();
        std::fs::write(repo.repo_path.join("foo"), "tracked-foo\n").unwrap();
        repo.stage_all().unwrap();
        repo.commit("base\n\nbody\x1fwith\x1econtrol", false, false)
            .unwrap();

        // 2. Commit body containing `\x1f`/`\x1e` survives NUL-delimited log parsing intact.
        let page = repo.load_commit_page_with_refs(10, 0, None, None).unwrap();
        assert_eq!(page[0].body, "body\x1fwith\x1econtrol");

        // 3. Unstaged replacement of tracked `foo` (`HEAD == index == target`) with `foo/secret.env`
        //    MUST be blocked by `reset --hard HEAD`.
        std::fs::remove_file(repo.repo_path.join("foo")).unwrap();
        std::fs::create_dir_all(repo.repo_path.join("foo")).unwrap();
        std::fs::write(repo.repo_path.join("foo/secret.env"), "UNSTAGED_SWAP\n").unwrap();
        let err = repo
            .reset("HEAD", ResetMode::Hard)
            .expect_err("reset --hard HEAD must block unstaged file->dir swap holding ignored file");
        assert!(err.to_string().contains("foo/secret.env"), "got: {err}");
        assert_eq!(
            std::fs::read_to_string(repo.repo_path.join("foo/secret.env")).unwrap(),
            "UNSTAGED_SWAP\n"
        );
        std::fs::remove_dir_all(repo.repo_path.join("foo")).unwrap();
        repo.reset("HEAD", ResetMode::Hard).unwrap();

        // 4. Unmerged conflict with stage 1/3 ONLY (no stage 0 or stage 2, e.g. DU delete/modify):
        //    local ignored file created during pause MUST be protected by `reset --hard <base>`.
        repo.run_git(&["add", "-f", ".gitignore"]).unwrap();
        std::fs::write(repo.repo_path.join("secret.env"), "tracked-v1\n").unwrap();
        repo.run_git(&["add", "-f", "secret.env"]).unwrap();
        repo.commit("track secret.env", false, false).unwrap();
        let base_with_secret = repo.run_git(&["rev-parse", "HEAD"]).unwrap().trim().to_string();

        repo.create_branch("mod-secret", None, true).unwrap();
        std::fs::write(repo.repo_path.join("secret.env"), "tracked-v2\n").unwrap();
        repo.stage_all().unwrap();
        repo.commit("modify secret.env", false, false).unwrap();

        repo.checkout("main").unwrap();
        repo.run_git(&["rm", "secret.env"]).unwrap();
        repo.commit("delete secret.env on main", false, false).unwrap();
        let _ = repo.merge("mod-secret", false);
        assert!(
            repo.conflicted_paths().unwrap().iter().any(|p| p == "secret.env"),
            "expected DU conflict on secret.env"
        );
        std::fs::write(repo.repo_path.join("secret.env"), "LOCAL_DURING_DU\n").unwrap();
        let err = repo
            .reset(&base_with_secret, ResetMode::Hard)
            .expect_err("stage-1/3-only conflict must not mask local ignored secret.env");
        assert!(err.to_string().contains("secret.env"), "got: {err}");
        assert_eq!(
            std::fs::read_to_string(repo.repo_path.join("secret.env")).unwrap(),
            "LOCAL_DURING_DU\n"
        );
        std::fs::remove_file(repo.repo_path.join("secret.env")).unwrap();
        repo.merge_abort().unwrap();

        // 5. `--autostash` rebase paused on UNRESOLVED conflict: BOTH `rebase_abort` AND
        //    `rebase_skip` must succeed without `git write-tree: needs merge`!
        repo.create_branch("feat-auto", None, true).unwrap();
        std::fs::write(repo.repo_path.join("c.txt"), "feat-change\n").unwrap();
        repo.stage_all().unwrap();
        repo.commit("feat edits c.txt", false, false).unwrap();

        repo.checkout("main").unwrap();
        std::fs::write(repo.repo_path.join("c.txt"), "main-change\n").unwrap();
        repo.stage_all().unwrap();
        repo.commit("main edits c.txt", false, false).unwrap();

        repo.checkout("feat-auto").unwrap();
        std::fs::write(repo.repo_path.join("dirty.txt"), "autostash-wip\n").unwrap();
        let _ = repo.run_git(&["rebase", "--autostash", "main"]);
        assert_eq!(repo.detect_repo_state(), RepoState::Rebasing);
        assert!(!repo.conflicted_paths().unwrap().is_empty());

        crate::rebase::rebase_abort(&repo)
            .expect("rebase_abort must succeed on unresolved --autostash conflict");
        assert_eq!(repo.detect_repo_state(), RepoState::Clean);
        assert_eq!(
            std::fs::read_to_string(repo.repo_path.join("dirty.txt")).unwrap(),
            "autostash-wip\n"
        );

        let _ = repo.run_git(&["rebase", "--autostash", "main"]);
        assert_eq!(repo.detect_repo_state(), RepoState::Rebasing);
        assert!(!repo.conflicted_paths().unwrap().is_empty());
        crate::rebase::rebase_skip(&repo)
            .expect("rebase_skip must succeed on unresolved --autostash conflict");
        assert_eq!(repo.detect_repo_state(), RepoState::Clean);
        assert_eq!(
            std::fs::read_to_string(repo.repo_path.join("dirty.txt")).unwrap(),
            "autostash-wip\n"
        );

        let _ = std::fs::remove_dir_all(&repo.repo_path);
    }

    #[test]
    fn checkout_refs_prefix_branch_packed_sole_stash_and_wip_patch_edge_cases() {
        let dir = std::env::temp_dir().join(format!("hedgehog_edge12_{}", uuid::Uuid::new_v4()));
        let repo = GitEngine::init_repo(&dir, "main").unwrap();
        repo.configure_identity("Tester", "tester@example.com").unwrap();

        std::fs::write(repo.repo_path.join(".gitignore"), "secret.env\n").unwrap();
        std::fs::write(repo.repo_path.join("a.txt"), "v1\n").unwrap();
        repo.stage_all().unwrap();
        repo.commit("init", false, false).unwrap();
        let base_oid = repo.run_git(&["rev-parse", "HEAD"]).unwrap().trim().to_string();

        // 1. Branch literally named `refs/feat` (`refs/heads/refs/feat`) colliding with tag
        //    `refs/tags/refs/feat`: checkout MUST resolve the local branch for ignored-file
        //    protection instead of the tag at HEAD, refusing to overwrite local `secret.env`.
        repo.create_branch("refs/feat", None, true).unwrap();
        std::fs::write(repo.repo_path.join("secret.env"), "TRACKED_ON_REFS_FEAT\n").unwrap();
        repo.run_git(&["add", "-f", "secret.env"]).unwrap();
        repo.commit("add secret.env on refs/feat", false, false).unwrap();

        repo.checkout("main").unwrap();
        repo.run_git(&["tag", "refs/feat", &base_oid]).unwrap();
        std::fs::write(
            repo.repo_path.join("secret.env"),
            "LOCAL_SECRET_DO_NOT_OVERWRITE\n",
        )
        .unwrap();
        let err = repo
            .checkout("refs/feat")
            .expect_err("checkout refs/feat must protect local ignored secret.env despite colliding tag");
        assert!(err.to_string().contains("secret.env"), "got: {err}");
        assert_eq!(
            std::fs::read_to_string(repo.repo_path.join("secret.env")).unwrap(),
            "LOCAL_SECRET_DO_NOT_OVERWRITE\n"
        );
        std::fs::remove_file(repo.repo_path.join("secret.env")).unwrap();

        // 2. Sole-stash drop when `refs/stash` is packed in `packed-refs` MUST cleanly remove
        //    the stash without leaving a stale ref or dropping locks mid-operation.
        std::fs::write(repo.repo_path.join("a.txt"), "stashed-v2\n").unwrap();
        repo.stash_push(Some("sole-packed-stash"), false).unwrap();
        let stashes = repo.list_stashes().unwrap();
        assert_eq!(stashes.len(), 1);
        let sole_oid = stashes[0].oid.clone();
        repo.run_git(&["pack-refs", "--all"]).unwrap();
        repo.stash_drop_checked(0, &sole_oid)
            .expect("dropping packed sole stash must succeed cleanly");
        assert!(repo.list_stashes().unwrap().is_empty());

        // 3. Stash stack with duplicate OIDs (`[oid1, oid2, oid1]`): dropping one matching entry
        //    must NEVER wipe out the other stashes, and dropping the sole remaining entry clears
        //    `refs/stash` atomically under locks.
        std::fs::write(repo.repo_path.join("a.txt"), "stashed-v3\n").unwrap();
        repo.stash_push(Some("first-sole"), false).unwrap();
        let first_oid = repo.list_stashes().unwrap()[0].oid.clone();
        std::fs::write(repo.repo_path.join("a.txt"), "stashed-v4\n").unwrap();
        repo.stash_push(Some("second-distinct"), false).unwrap();
        let second_oid = repo.list_stashes().unwrap()[0].oid.clone();
        assert_ne!(first_oid, second_oid);
        repo.run_git(&["stash", "store", "-m", "concurrent-same-oid", &first_oid])
            .unwrap();
        assert_eq!(repo.list_stashes().unwrap().len(), 3);
        repo.stash_drop_checked(0, &first_oid).unwrap();
        let remaining = repo.list_stashes().unwrap();
        assert_eq!(
            remaining.len(),
            2,
            "dropping top same-OID stash must preserve remaining stashes"
        );
        repo.stash_drop_checked(0, &second_oid).unwrap();
        let sole = repo.list_stashes().unwrap();
        assert_eq!(sole.len(), 1);
        assert_eq!(sole[0].oid, first_oid);
        repo.stash_drop_checked(0, &sole[0].oid).unwrap();
        assert!(repo.list_stashes().unwrap().is_empty());

        // 4. `write_text_file_cas` under concurrent external edit MUST never overwrite new content.
        let cas_path = repo.repo_path.join("cas.txt");
        std::fs::write(&cas_path, "v1\n").unwrap();
        assert!(crate::txn::write_text_file_cas(&cas_path, "v1\n", "v2\n").unwrap());
        assert_eq!(std::fs::read_to_string(&cas_path).unwrap(), "v2\n");
        std::fs::write(&cas_path, "external-v3\n").unwrap();
        assert!(
            !crate::txn::write_text_file_cas(&cas_path, "v2\n", "stale-v2b\n").unwrap(),
            "stale CAS write must be rejected with Ok(false)"
        );
        assert_eq!(std::fs::read_to_string(&cas_path).unwrap(), "external-v3\n");
        std::fs::remove_file(&cas_path).unwrap();

        // 5. `export_wip_patch` with a file literally named `HEAD` in the repository root MUST
        //    succeed without `ambiguous argument 'HEAD'`.
        std::fs::write(repo.repo_path.join("HEAD"), "root-head-v1\n").unwrap();
        repo.stage_file("HEAD").unwrap();
        repo.commit("track file named HEAD", false, false).unwrap();
        std::fs::write(repo.repo_path.join("HEAD"), "root-head-v2\n").unwrap();
        let head_patch = repo
            .export_wip_patch()
            .expect("export_wip_patch must work when a root file is literally named HEAD");
        assert!(head_patch.contains("root-head-v2"), "patch was:\n{head_patch}");
        repo.run_git(&["checkout", "--", "HEAD"]).unwrap();

        // 6. `export_wip_patch` with `diff.ignoreSubmodules=all` MUST still capture submodule
        //    gitlink changes.
        let sub_dir = std::env::temp_dir().join(format!("hedgehog_sub_{}", uuid::Uuid::new_v4()));
        let sub = GitEngine::init_repo(&sub_dir, "main").unwrap();
        sub.configure_identity("Tester", "tester@example.com").unwrap();
        std::fs::write(sub.repo_path.join("lib.txt"), "sub-v1\n").unwrap();
        sub.stage_all().unwrap();
        sub.commit("sub v1", false, false).unwrap();

        repo.run_git(&[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            &sub.repo_path.to_string_lossy(),
            "libs/sub",
        ])
        .unwrap();
        repo.commit("add submodule", false, false).unwrap();

        std::fs::write(sub.repo_path.join("lib.txt"), "sub-v2\n").unwrap();
        sub.stage_all().unwrap();
        sub.commit("sub v2", false, false).unwrap();
        let sub_v2 = sub.run_git(&["rev-parse", "HEAD"]).unwrap().trim().to_string();

        let sub_checkout = GitEngine::open(repo.repo_path.join("libs/sub")).unwrap();
        sub_checkout.run_git(&["fetch", "origin"]).unwrap();
        sub_checkout.run_git(&["checkout", &sub_v2]).unwrap();

        repo.run_git(&["config", "--local", "diff.ignoreSubmodules", "all"])
            .unwrap();
        let sub_patch = repo
            .export_wip_patch()
            .expect("export_wip_patch must include submodule changes under diff.ignoreSubmodules=all");
        assert!(
            sub_patch.contains(&format!("+Subproject commit {sub_v2}")),
            "expected submodule gitlink diff, got:\n{sub_patch}"
        );

        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&sub_dir);
    }
}
