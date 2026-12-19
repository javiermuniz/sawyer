//! [`EnvInfo`] and [`detect_env`] gather environment facts for a sub-agent's
//! `# Environment` system-prompt block.
//!
//! Best-effort and side-effect-free except for an optional `git` invocation for
//! the branch name (empty on any failure / non-repo).

use sawyer_tools::{ExecOptions, ExecutionEnv};
use std::path::Path;

/// Environment facts shown to a sub-agent.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EnvInfo {
    pub is_git_repo: bool,
    /// Current branch (empty when unknown / not a repo).
    pub branch: String,
    /// OS name (`std::env::consts::OS`): `macos`, `linux`, `windows`, …
    pub platform: String,
}

/// Detect the environment for `cwd`: whether it's inside a git work tree, the
/// current branch, and the platform.
pub async fn detect_env(cwd: &Path, env: &dyn ExecutionEnv) -> EnvInfo {
    let is_git_repo = sawyer_gitdir::has_dot_git_above(cwd);
    let branch = if is_git_repo {
        let options = ExecOptions {
            cwd: Some(cwd.to_owned()),
            env: vec![("GIT_OPTIONAL_LOCKS".into(), "0".into())],
            ..Default::default()
        };
        env.exec("git rev-parse --abbrev-ref HEAD", options)
            .await
            .ok()
            .filter(|result| result.exit_code == Some(0))
            .map(|result| result.stdout.trim().to_owned())
            .filter(|branch| branch != "HEAD")
            .unwrap_or_default()
    } else {
        String::new()
    };
    EnvInfo {
        is_git_repo,
        branch,
        platform: std::env::consts::OS.to_string(),
    }
}

#[cfg(test)]
mod platform_tests {
    use super::*;
    use tempfile::tempdir;

    #[tokio::test]
    async fn non_git_dir_reports_no_repo() {
        let dir = tempdir().unwrap();
        let env = detect_env(dir.path(), &sawyer_tools::NativeEnv::new(dir.path())).await;
        assert!(!env.is_git_repo);
        assert!(env.branch.is_empty());
        assert_eq!(env.platform, std::env::consts::OS);
    }

    #[tokio::test]
    async fn branch_lookup_preserves_git_abbreviation_in_a_subdirectory() {
        let home = tempdir().unwrap();
        sawyer_gitdir::fixture::seed_repository(home.path()).unwrap();
        let nested = home.path().join("nested dir");
        std::fs::create_dir(&nested).unwrap();
        let env = sawyer_tools::NativeEnv::new(&nested);
        assert_eq!(detect_env(&nested, &env).await.branch, "main");
        crate::worktree::inspect(home.path(), &["tag", "main", "HEAD"]).await;
        assert_eq!(detect_env(&nested, &env).await.branch, "heads/main");
        crate::worktree::inspect(home.path(), &["checkout", "--detach", "HEAD"]).await;
        let detached = detect_env(&nested, &env).await;
        assert!(detached.is_git_repo);
        assert!(detached.branch.is_empty());
    }
}
