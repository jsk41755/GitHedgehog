pub mod diff;
pub mod error;
pub mod git_exec;
pub mod gitflow;
pub mod graph;
pub mod merge;
pub mod models;
pub mod rebase;
pub mod undo;
pub mod watcher;

pub use error::{HedgehogError, Result};
pub use git_exec::GitEngine;
pub use gitflow::GitFlow;
pub use models::*;
pub use undo::{UndoActionKind, UndoManager};
pub use watcher::RepoWatcher;

#[cfg(test)]
mod integration_tests {
    use super::*;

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

        let cloned =
            GitEngine::clone_repo(&upstream.to_string_lossy(), &clone_dir, None).expect("clone repo");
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
}
