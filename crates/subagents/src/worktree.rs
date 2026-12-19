//! `isolation: "worktree"` creates, finalizes, and prunes temporary git
//! worktrees for isolated sub-agents. It runs `git` through the shared
//! [`ExecutionEnv`], so git executes where the agent tools run (host, sandbox,
//! or remote machine).
//!
//! **Lifecycle.** Before an isolated run the manager calls [`create_worktree`],
//! which `git worktree add`s a fresh directory on a new branch
//! `sawyer-agent-<id>` off the current `HEAD`; the child then runs with its tools
//! and prompt rooted at that directory. After the run [`finalize_worktree`]
//! decides the fate of the working tree:
//!
//! - **no changes** → `git worktree remove` + delete the empty branch (nothing is
//!   left behind);
//! - **changes** → stage + `git commit --no-verify` onto `sawyer-agent-<id>`
//!   (local-only, never pushed — pre-push/server hooks still apply later), remove
//!   the working tree, and return a "changes saved to branch X" note the manager
//!   appends to the run's result so the orchestrator can `git merge` it.
//!
//! **Strict guarantee.** [`create_worktree`] returns `Err` if `git worktree add`
//! fails (not a git repo, no commits) — the manager propagates that out of the
//! spawn path so the `Agent` tool surfaces a clear error and the child **never
//! silently runs unisolated**.
//!
//! The manager holds a checkout lease while its child is queued or running.
//! [`prune_orphans`] can reclaim a clean checkout after an owner crashes.

use std::path::{Path, PathBuf};

use std::sync::Arc;

#[path = "worktree_lease.rs"]
mod lease;
pub(crate) use lease::Checkout;

use sawyer_tools::{ExecOptions, ExecResult, ExecutionEnv};

use crate::error::SubagentError;

/// Branch the isolated run's changes land on (and that the note tells the user to
/// merge). One per child id so concurrent isolated spawns don't collide.
fn branch_name(child_id: &str) -> String {
    format!("sawyer-agent-{child_id}")
}

/// Location used by the public create/finalize helpers. Their caller owns the
/// checkout. The manager uses a separate directory for leased checkouts.
fn worktree_root() -> PathBuf {
    std::env::temp_dir().join("sawyer-worktrees")
}

/// This child's worktree path: `<temp>/sawyer-worktrees/<id>`.
fn worktree_dir(child_id: &str) -> PathBuf {
    worktree_root().join(child_id)
}

/// Create a fresh worktree for `child_id` off the current `HEAD`, on a new branch
/// `sawyer-agent-<id>`. Returns the worktree path, or a clear error if the base
/// is not a usable git repo (no `.git`, or no commits so `HEAD` is unresolvable) —
/// the caller turns this into a hard spawn error so the child never runs
/// unisolated.
pub async fn create_worktree(
    env: &Arc<dyn ExecutionEnv>,
    base_cwd: &Path,
    child_id: &str,
) -> Result<PathBuf, SubagentError> {
    create_at(env, base_cwd, child_id, worktree_dir(child_id)).await
}

pub(crate) async fn create_managed(
    env: &Arc<dyn ExecutionEnv>,
    base_cwd: &Path,
    child_id: &str,
) -> Result<Checkout, SubagentError> {
    let checkout = Checkout::reserve(child_id).map_err(|error| {
        SubagentError::Worktree(format!(
            "could not reserve the isolated worktree: {error}. The agent did not run."
        ))
    })?;
    create_at(env, base_cwd, child_id, checkout.path.clone()).await?;
    Ok(checkout)
}

async fn create_at(
    env: &Arc<dyn ExecutionEnv>,
    base_cwd: &Path,
    child_id: &str,
    path: PathBuf,
) -> Result<PathBuf, SubagentError> {
    let branch = branch_name(child_id);

    // `git worktree add` creates the leaf dir but not intermediate parents; make
    // the shared root first (idempotent).
    if let Some(parent) = path.parent() {
        if let Err(e) = env.create_dir_all(parent).await {
            return Err(SubagentError::Worktree(format!(
                "could not prepare the worktree directory for isolation: {e}. The agent did not run."
            )));
        }
    }

    let path_str = path.to_string_lossy().into_owned();
    // Owning the freshly created branch lets us distinguish our failed
    // checkout from another live child that already owns this id.
    let reserved = git(env, base_cwd, &["branch", &branch, "HEAD"]).await?;
    let refusal = |detail: String| {
        SubagentError::Worktree(format!(
            "could not create an isolated git worktree (isolation: \"worktree\"): {detail}. \
         The agent did not run — check that {} is a git repository with at least one commit.",
            base_cwd.display(),
        ))
    };
    if reserved.exit_code != Some(0) {
        return Err(refusal(first_line(&combined(&reserved))));
    }
    let cause = match git(env, base_cwd, &["worktree", "add", &path_str, &branch]).await {
        Ok(result) if result.exit_code == Some(0) => return Ok(path),
        Ok(result) => first_line(&combined(&result)),
        Err(error) => error.to_string(),
    };
    Err(rollback_unstarted(env, base_cwd, &path, child_id, refusal(cause)).await)
}

pub(crate) async fn rollback_unstarted(
    env: &Arc<dyn ExecutionEnv>,
    base_cwd: &Path,
    path: &Path,
    child_id: &str,
    error: SubagentError,
) -> SubagentError {
    let branch = branch_name(child_id);
    match undo_failed_checkout(env, base_cwd, &path.to_string_lossy(), &branch).await {
        Ok(()) => error,
        Err(cleanup) => SubagentError::Worktree(format!(
            "{error} Check {} and branch {branch}: {cleanup}",
            path.display()
        )),
    }
}

// A failing post-checkout hook can leave a registered checkout behind. Git
// refuses an unforced removal when the hook left changes, and -d preserves
// an unmerged commit or a branch checked out by another worktree.
async fn undo_failed_checkout(
    env: &Arc<dyn ExecutionEnv>,
    base_cwd: &Path,
    path: &str,
    branch: &str,
) -> Result<(), SubagentError> {
    let head = git(
        env,
        base_cwd,
        &["-C", path, "symbolic-ref", "--quiet", "HEAD"],
    )
    .await?;
    if head.exit_code == Some(0) && head.stdout.trim_end() == format!("refs/heads/{branch}") {
        let removal = git(env, base_cwd, &["worktree", "remove", path]).await?;
        if removal.exit_code != Some(0) {
            return Err(SubagentError::Worktree(first_line(&combined(&removal))));
        }
    }
    let deleted = git(env, base_cwd, &["branch", "-d", branch]).await?;
    if deleted.exit_code != Some(0) {
        return Err(SubagentError::Worktree(first_line(&combined(&deleted))));
    }
    Ok(())
}

/// Wind down a finished isolated run's worktree. With **no changes** the worktree
/// is removed and its (empty) branch deleted, leaving nothing behind (`Ok(None)`).
/// With **changes** they are committed onto `sawyer-agent-<id>` with `--no-verify`
/// (never pushed), the working tree is removed, and a note pointing at the branch
/// is returned (`Ok(Some(note))`) for the manager to append to the result.
pub async fn finalize_worktree(
    env: &Arc<dyn ExecutionEnv>,
    base_cwd: &Path,
    worktree_path: &Path,
    child_id: &str,
) -> Result<Option<String>, SubagentError> {
    let branch = branch_name(child_id);
    let path_str = worktree_path.to_string_lossy().into_owned();

    // Detect changes (tracked + untracked) in the worktree itself.
    let status = git(env, worktree_path, &["status", "--porcelain"]).await?;
    let has_changes = !status.stdout.trim().is_empty();

    if !has_changes {
        // Nothing was produced: drop the working tree and the now-empty branch so
        // no `sawyer-agent-*` ref is left behind.
        let _ = git(env, base_cwd, &["worktree", "remove", "--force", &path_str]).await;
        let _ = git(env, base_cwd, &["branch", "-D", &branch]).await;
        return Ok(None);
    }

    // Stage everything and commit onto the agent branch. Use an explicit identity
    // only when the repo/global config has none, so we never clobber the user's.
    let add = git(env, worktree_path, &["add", "-A"]).await?;
    if add.exit_code != Some(0) {
        return Err(SubagentError::Worktree(format!(
            "git add failed in the worktree: {}",
            first_line(&combined(&add))
        )));
    }

    let message = format!("sawyer sub-agent {child_id} changes");
    let mut commit_args: Vec<String> = Vec::new();
    if !has_identity(env, worktree_path).await {
        commit_args.extend([
            "-c".to_string(),
            "user.name=sawyer-agent".to_string(),
            "-c".to_string(),
            "user.email=sawyer-agent@localhost".to_string(),
        ]);
    }
    commit_args.extend([
        "commit".to_string(),
        "--no-verify".to_string(),
        "-m".to_string(),
        message,
    ]);
    let commit_args: Vec<&str> = commit_args.iter().map(String::as_str).collect();
    let commit = git(env, worktree_path, &commit_args).await?;
    if commit.exit_code != Some(0) {
        return Err(SubagentError::Worktree(format!(
            "git commit failed in the worktree: {}",
            first_line(&combined(&commit))
        )));
    }

    // The commit lives on the branch ref now; the working tree is disposable.
    let _ = git(env, base_cwd, &["worktree", "remove", "--force", &path_str]).await;

    Ok(Some(format!(
        "Changes saved to branch {branch}; merge with `git merge {branch}`."
    )))
}

/// Reclaim a crashed manager's checkout only after acquiring its lease. Older
/// checkouts and checkouts made with the low-level create function have no
/// ownership evidence. Their owners can finalize them explicitly.
pub async fn prune_orphans(
    env: &Arc<dyn ExecutionEnv>,
    base_cwd: &Path,
) -> Result<(), SubagentError> {
    let _ = git(env, base_cwd, &["worktree", "prune"]).await;
    let list = git(env, base_cwd, &["worktree", "list", "--porcelain"]).await?;
    for path in parse_worktree_paths(&list.stdout) {
        if let Some(_checkout) = Checkout::claim_orphan(Path::new(&path)) {
            let _ = git(env, base_cwd, &["worktree", "remove", &path]).await;
        }
    }
    Ok(())
}

/// Whether `git` reports a configured commit identity (name + email) at `cwd`.
async fn has_identity(env: &Arc<dyn ExecutionEnv>, cwd: &Path) -> bool {
    let name = git(env, cwd, &["config", "user.name"]).await;
    let email = git(env, cwd, &["config", "user.email"]).await;
    let ok = |r: Result<ExecResult, SubagentError>| {
        r.map(|o| !o.stdout.trim().is_empty()).unwrap_or(false)
    };
    ok(name) && ok(email)
}

/// Runs `git <args>` at `cwd` through `env` and returns the captured result.
/// Only a spawn failure returns `Err`. A non-zero exit returns `Ok(ExecResult)`
/// for the caller to inspect.
///
/// This function runs git through `ExecutionEnv` instead of spawning a host
/// process directly, so it works inside sandboxes and on remote machines.
async fn git(
    env: &Arc<dyn ExecutionEnv>,
    cwd: &Path,
    args: &[&str],
) -> Result<ExecResult, SubagentError> {
    let mut command = String::from("git");
    for arg in args {
        command.push(' ');
        command.push_str(&sh_quote(arg));
    }
    let options = ExecOptions {
        cwd: Some(cwd.to_path_buf()),
        ..Default::default()
    };
    env.exec(&command, options)
        .await
        .map_err(|e| SubagentError::Worktree(format!("could not run `{command}`: {e}")))
}

// Quote one argument for the shell the env runs commands through: single
// quotes for POSIX `bash -c`, double quotes for Windows `cmd /D /S /C` (a
// single quote is a literal there — git would see `'worktree'` as the
// subcommand). The Windows arm follows MSVCRT argv rules: backslash runs
// before a quote (embedded or closing) are doubled, embedded quotes escaped.
//
// CONTRACT: inputs are internal — branch names this module mints, `HEAD`,
// and temp paths. A value containing `"` still desyncs *cmd's* own quote
// tracking (exposing `& | ^ < >` splicing) even though git parses it
// correctly, and `%VAR%` expansion inside cmd double quotes is not defended.
// Do not route model-supplied strings through here without revisiting.
#[cfg(not(windows))]
fn sh_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for ch in s.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

#[cfg(windows)]
fn sh_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in s.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                // Backslashes before a quote are doubled, plus one to escape
                // the quote itself.
                out.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                backslashes = 0;
                out.push('"');
            }
            other => {
                out.extend(std::iter::repeat_n('\\', backslashes));
                backslashes = 0;
                out.push(other);
            }
        }
    }
    // Backslashes before the closing quote are doubled so it stays a closer
    // (a trailing `\` would otherwise merge the next argv token).
    out.extend(std::iter::repeat_n('\\', backslashes * 2));
    out.push('"');
    out
}

/// Combined stdout+stderr of a git result (for error context).
fn combined(res: &ExecResult) -> String {
    let mut s = res.stdout.trim().to_string();
    let err = res.stderr.trim();
    if !err.is_empty() {
        if !s.is_empty() {
            s.push('\n');
        }
        s.push_str(err);
    }
    s
}

/// The first non-empty line of `s` (git errors are usually one line worth showing).
fn first_line(s: &str) -> String {
    s.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
        .to_string()
}

/// Extract the `worktree <path>` paths from `git worktree list --porcelain`.
fn parse_worktree_paths(porcelain: &str) -> Vec<String> {
    porcelain
        .lines()
        .filter_map(|l| l.strip_prefix("worktree ").map(|p| p.trim().to_string()))
        .collect()
}

/// Inspect a fixture through the same execution environment as its worktree.
#[cfg(test)]
pub(crate) async fn inspect(dir: &Path, args: &[&str]) -> String {
    let env: Arc<dyn ExecutionEnv> = Arc::new(sawyer_tools::NativeEnv::new(dir));
    let result = git(&env, dir, args).await.expect("run git in fixture");
    assert_eq!(result.exit_code, Some(0), "{args:?}: {}", result.stderr);
    result.stdout
}

#[cfg(test)]
mod platform_tests {
    use super::*;
    use sawyer_tools::NativeEnv;
    use tempfile::tempdir;

    /// A temp git repo with one commit and a configured identity.
    fn init_repo() -> tempfile::TempDir {
        let dir = tempdir().unwrap();
        sawyer_gitdir::fixture::seed_repository(dir.path()).expect("seed fixture repository");
        dir
    }

    fn env_for(path: &Path) -> Arc<dyn ExecutionEnv> {
        Arc::new(NativeEnv::new(path))
    }

    /// A process+time-unique child id, so a test that leaves a worktree behind on
    /// failure can't collide with the next run on the shared (global) temp root.
    fn uid(prefix: &str) -> String {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        format!("{prefix}-{}-{nanos}", std::process::id())
    }

    /// `git branch --list <name>` output (empty when the branch is gone).
    async fn branch_list(dir: &Path, name: &str) -> String {
        inspect(dir, &["branch", "--list", name]).await
    }

    #[tokio::test]
    async fn create_then_finalize_no_changes_removes_everything() {
        let repo = init_repo();
        let env = env_for(repo.path());
        let id = uid("noop");
        let branch = format!("sawyer-agent-{id}");
        let path = create_worktree(&env, repo.path(), &id).await.unwrap();
        assert!(path.exists(), "worktree dir created");
        assert!(!branch_list(repo.path(), &branch).await.trim().is_empty());

        let note = finalize_worktree(&env, repo.path(), &path, &id)
            .await
            .unwrap();
        assert!(note.is_none(), "no changes ⇒ no note");
        assert!(!path.exists(), "worktree dir removed");
        assert!(
            branch_list(repo.path(), &branch).await.trim().is_empty(),
            "empty branch deleted — nothing left behind"
        );
    }

    #[tokio::test]
    async fn finalize_with_changes_commits_to_branch_and_returns_note() {
        let repo = init_repo();
        let env = env_for(repo.path());
        let id = uid("work");
        let branch = format!("sawyer-agent-{id}");
        let path = create_worktree(&env, repo.path(), &id).await.unwrap();
        // Produce a change inside the worktree.
        std::fs::write(path.join("created.txt"), "hello from the agent").unwrap();

        let note = finalize_worktree(&env, repo.path(), &path, &id)
            .await
            .unwrap()
            .expect("changes ⇒ a note pointing at the branch");
        assert!(note.contains(&branch), "note names the branch: {note}");
        assert!(
            note.contains("git merge"),
            "note explains how to merge: {note}"
        );

        // Branch persists with the commit (initial + the agent's).
        assert!(!branch_list(repo.path(), &branch).await.trim().is_empty());
        let log = inspect(repo.path(), &["log", "--oneline", &branch]).await;
        assert_eq!(
            log.lines().count(),
            2,
            "init + sub-agent commit on the branch"
        );
        // The working tree itself is gone, but the file lives on the branch.
        assert!(!path.exists(), "worktree dir removed after commit");
        let show = inspect(repo.path(), &["show", &format!("{branch}:created.txt")]).await;
        assert_eq!(show.trim_end(), "hello from the agent");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn platform_failed_checkout_removes_only_its_own_clean_worktree() {
        use std::os::unix::fs::PermissionsExt;
        let repo = init_repo();
        let env = env_for(repo.path());
        let hooks = repo.path().join(".git/hooks");
        std::fs::create_dir_all(&hooks).unwrap();
        let hook = hooks.join("post-checkout");
        std::fs::write(&hook, "#!/bin/sh\nexit 17\n").unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();

        let id = uid("rejected-checkout");
        let err = create_worktree(&env, repo.path(), &id).await.unwrap_err();
        assert!(err.to_string().contains("did not run"), "{err}");
        assert!(
            !worktree_dir(&id).exists(),
            "a rejected checkout remained registered"
        );
        assert!(branch_list(repo.path(), &branch_name(&id)).await.is_empty());

        std::fs::write(
            &hook,
            "#!/bin/sh\nprintf preserved > hook-output\nexit 17\n",
        )
        .unwrap();
        let err = create_worktree(&env, repo.path(), &id).await.unwrap_err();
        let path = worktree_dir(&id);
        assert!(
            err.to_string().contains(&path.display().to_string()),
            "{err}"
        );
        assert_eq!(
            std::fs::read_to_string(path.join("hook-output")).unwrap(),
            "preserved"
        );
        prune_orphans(&env, repo.path()).await.unwrap();
        assert!(
            path.join("hook-output").exists(),
            "shutdown lost the hook's output"
        );
        // A second create with the same id cannot claim the first checkout.
        assert!(create_worktree(&env, repo.path(), &id).await.is_err());
        assert!(path.join("hook-output").exists());
        std::fs::remove_file(path.join("hook-output")).unwrap();
        finalize_worktree(&env, repo.path(), &path, &id)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn create_in_non_git_dir_is_a_clear_error() {
        let plain = tempdir().unwrap();
        let env = env_for(plain.path());
        let err = create_worktree(&env, plain.path(), &uid("x"))
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("did not run"),
            "error makes clear the agent did not run: {err}"
        );
        assert!(
            err.to_string().contains("worktree"),
            "error names the isolation mode: {err}"
        );
    }

    #[tokio::test]
    async fn prune_orphans_removes_leftover_worktrees() {
        let repo = init_repo();
        let env = env_for(repo.path());
        let live = create_managed(&env, repo.path(), &uid("live"))
            .await
            .unwrap();
        let orphan = create_managed(&env, repo.path(), &uid("orphan"))
            .await
            .unwrap();
        let path = orphan.path.clone();
        drop(orphan);
        prune_orphans(&env, repo.path()).await.unwrap();
        assert!(live.path.join(sawyer_gitdir::DOT_GIT).is_file());
        assert!(!path.exists());
        assert!(!path.with_extension("lease").exists());

        let live_path = live.path.clone();
        std::fs::write(live_path.join("unfinished"), "keep my work").unwrap();
        drop(live);
        prune_orphans(&env, repo.path()).await.unwrap();
        assert_eq!(
            std::fs::read_to_string(live_path.join("unfinished")).unwrap(),
            "keep my work"
        );
        std::fs::remove_file(live_path.join("unfinished")).unwrap();
        prune_orphans(&env, repo.path()).await.unwrap();
        assert!(!live_path.exists());
    }

    #[cfg(not(windows))]
    #[test]
    fn sh_quote_escapes_single_quotes() {
        assert_eq!(sh_quote("HEAD"), "'HEAD'");
        assert_eq!(sh_quote("a'b"), "'a'\\''b'");
    }

    #[cfg(windows)]
    #[test]
    fn sh_quote_double_quotes_for_cmd() {
        assert_eq!(sh_quote("HEAD"), "\"HEAD\"");
        // A single quote is a literal character on cmd — passed through.
        assert_eq!(sh_quote("a'b"), "\"a'b\"");
        // Interior backslashes (paths) pass through un-doubled.
        assert_eq!(sh_quote(r"C:\tmp\wt"), r#""C:\tmp\wt""#);
        // MSVCRT rules: backslash run before an embedded quote is doubled +1…
        assert_eq!(sh_quote(r#"a"b"#), r#""a\"b""#);
        assert_eq!(sh_quote(r#"a\"b"#), r#""a\\\"b""#);
        // …and a trailing backslash is doubled so the closing quote survives.
        assert_eq!(sh_quote(r"a\"), r#""a\\""#);
    }
}
