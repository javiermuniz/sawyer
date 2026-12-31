//! `ReadOnlyBash` provides a restricted `bash` tool for read-only agents.
//!
//! Because Sawyer runs tools without an interactive approval prompt, read-only
//! agents cannot expose an unrestricted shell. This tool keeps the `bash` name
//! and rejects mutating commands before execution, including output redirects,
//! writer here-docs, mutating programs, `git` write subcommands, `sed -i`,
//! `find -delete`, and package installers.
//!
//! This filter is best-effort rather than an OS sandbox. Commands hidden inside
//! an interpreter one-liner or quoted redirect can still mutate state. The
//! classifier rejects disallowed commands with an explicit error so the model
//! can adjust.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;

use crate::ExecutionEnv;
use crate::{AgentTool, AgentToolResult, ToolError, ToolProgressSender};
use sawyer_runtime_interfaces::AbortSignal;

use crate::bash::BashTool;

/// Programs that (almost) always mutate the filesystem or system state.
const MUTATING_PROGRAMS: &[&str] = &[
    // coreutils / fs mutators
    "rm",
    "rmdir",
    "mv",
    "cp",
    "dd",
    "mkdir",
    "touch",
    "ln",
    "unlink",
    "chmod",
    "chown",
    "chgrp",
    "truncate",
    "shred",
    "tee",
    "install",
    "mkfifo",
    "mknod",
    "patch",
    "fallocate",
    "rsync",
    "scp",
    // package / environment managers (install/modify)
    "apt",
    "apt-get",
    "aptitude",
    "brew",
    "yum",
    "dnf",
    "pacman",
    "apk",
    "gem",
    "npm",
    "pnpm",
    "yarn",
    "pip",
    "pip3",
    "poetry",
];

/// `git` subcommands that write (refs, the index, the tree, or remotes).
const GIT_WRITE_SUBCOMMANDS: &[&str] = &[
    "commit",
    "add",
    "rm",
    "mv",
    "checkout",
    "switch",
    "restore",
    "reset",
    "merge",
    "rebase",
    "cherry-pick",
    "revert",
    "stash",
    "clean",
    "apply",
    "am",
    "push",
    "pull",
    "fetch",
    "tag",
    "init",
    "clone",
    "gc",
    "prune",
    "worktree",
];

/// Wrapper commands whose *real* program follows them (best-effort skip).
const WRAPPERS: &[&str] = &[
    "env", "sudo", "nice", "nohup", "time", "command", "builtin", "exec",
];

/// Classify a command as read-only. `Err(reason)` if it would (likely) mutate.
pub fn classify_read_only(command: &str) -> Result<(), String> {
    if let Some(redir) = find_write_redirect(command) {
        return Err(format!(
            "read-only agent: output redirection `{redir}` is not allowed"
        ));
    }
    for segment in split_segments(command) {
        check_segment(segment.trim())?;
    }
    Ok(())
}

/// Scan for a file-writing redirect (`>`, `>>`, `2>`, `&>`), ignoring quoted
/// text and fd-dup forms (`>&`, `2>&1`). Returns the matched operator if found.
fn find_write_redirect(command: &str) -> Option<String> {
    let chars: Vec<char> = command.chars().collect();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if escaped {
            escaped = false;
            i += 1;
            continue;
        }
        match c {
            '\\' if !in_single => escaped = true,
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            '>' if !in_single && !in_double => {
                // `>` or `>>` (append); look at the char right after the operator.
                let mut j = i + 1;
                let op = if chars.get(j) == Some(&'>') {
                    j += 1;
                    ">>"
                } else {
                    ">"
                };
                // `>&…` / `2>&1` are fd dups, not file writes — allow.
                if chars.get(j) != Some(&'&') {
                    return Some(op.to_string());
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// Split a command line into simple-command segments on top-level (unquoted)
/// `;`, `\n`, `|`, and `&` (covers `||`, `&&`, pipelines, background).
fn split_segments(command: &str) -> Vec<String> {
    let mut segments = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    for c in command.chars() {
        if escaped {
            cur.push(c);
            escaped = false;
            continue;
        }
        match c {
            '\\' if !in_single => {
                cur.push(c);
                escaped = true;
            }
            '\'' if !in_double => {
                in_single = !in_single;
                cur.push(c);
            }
            '"' if !in_single => {
                in_double = !in_double;
                cur.push(c);
            }
            ';' | '\n' | '|' | '&' if !in_single && !in_double => {
                if !cur.trim().is_empty() {
                    segments.push(std::mem::take(&mut cur));
                } else {
                    cur.clear();
                }
            }
            _ => cur.push(c),
        }
    }
    if !cur.trim().is_empty() {
        segments.push(cur);
    }
    segments
}

/// Whitespace tokens of a segment (quote-aware enough for first-token checks).
fn tokens(segment: &str) -> Vec<String> {
    segment.split_whitespace().map(str::to_string).collect()
}

/// Reject a single simple command if its program is mutating.
fn check_segment(segment: &str) -> Result<(), String> {
    let toks = tokens(segment);
    let Some((prog, rest)) = effective_program(&toks) else {
        return Ok(());
    };

    if MUTATING_PROGRAMS.contains(&prog.as_str()) {
        return Err(format!("read-only agent: `{prog}` modifies state"));
    }
    if prog == "git" {
        if let Some(sub) = git_subcommand(&rest) {
            if GIT_WRITE_SUBCOMMANDS.contains(&sub.as_str()) {
                return Err(format!("read-only agent: `git {sub}` writes"));
            }
            if sub == "diff"
                && rest
                    .iter()
                    .any(|t| t == "--output" || t.starts_with("--output="))
            {
                return Err("read-only agent: `git diff --output` writes a file".to_string());
            }
            if sub == "branch"
                && rest.iter().any(|t| {
                    matches!(
                        t.as_str(),
                        "-d" | "-D" | "--delete" | "-m" | "-M" | "--move" | "-c" | "-C" | "--copy"
                    )
                })
            {
                return Err(
                    "read-only agent: `git branch` mutation flags are not allowed".to_string(),
                );
            }
        }
    }
    if (prog == "sed" || prog == "gsed" || prog == "perl")
        && rest.iter().any(|t| is_inplace_flag(t))
    {
        return Err(format!("read-only agent: `{prog} -i` edits in place"));
    }
    if prog == "find" && rest.iter().any(|t| t == "-delete") {
        return Err("read-only agent: `find -delete` removes files".to_string());
    }
    if prog == "xargs" {
        // Best-effort: check the program xargs would invoke.
        if let Some((wrapped, wrest)) = effective_program(&rest) {
            let mut inner = vec![wrapped];
            inner.extend(wrest);
            return check_segment(&inner.join(" "));
        }
    }
    Ok(())
}

/// The effective program of a token list: skip `VAR=val` assignments and known
/// wrapper commands (`env`/`sudo`/…), returning `(program_basename, remaining)`.
fn effective_program(toks: &[String]) -> Option<(String, Vec<String>)> {
    let mut idx = 0;
    while idx < toks.len() && is_assignment(&toks[idx]) {
        idx += 1;
    }
    loop {
        let tok = toks.get(idx)?;
        let prog = basename(tok);
        if WRAPPERS.contains(&prog.as_str()) {
            idx += 1;
            // For `env`, also skip following VAR=val and flags so the wrapped
            // program is found; for the rest, skip immediate flags.
            while idx < toks.len()
                && (toks[idx].starts_with('-') || (prog == "env" && is_assignment(&toks[idx])))
            {
                idx += 1;
            }
            continue;
        }
        return Some((prog, toks[idx + 1..].to_vec()));
    }
}

/// The first non-flag token after `git`, accounting for global options that take
/// a separate argument (`-C <path>`, `-c <name=value>`, `--git-dir <dir>`, …) so
/// the *subcommand* is identified, not a flag's argument.
fn git_subcommand(rest: &[String]) -> Option<String> {
    const ARG_FLAGS: &[&str] = &[
        "-C",
        "-c",
        "--git-dir",
        "--work-tree",
        "--namespace",
        "--exec-path",
        "--config-env",
    ];
    let mut i = 0;
    while i < rest.len() {
        let tok = &rest[i];
        if tok.starts_with('-') {
            // `--flag=value` carries its own arg; a bare arg-flag consumes the next token.
            if ARG_FLAGS.contains(&tok.as_str()) && !tok.contains('=') {
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        return Some(tok.clone());
    }
    None
}

fn is_assignment(tok: &str) -> bool {
    match tok.find('=') {
        Some(eq) if eq > 0 => {
            let key = &tok[..eq];
            !key.contains('/') && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        }
        _ => false,
    }
}

fn is_inplace_flag(tok: &str) -> bool {
    // `-i`, `-i.bak`, or a combined short flag containing `i` like `-ne -i`.
    tok == "-i"
        || tok.starts_with("-i")
        || (tok.starts_with('-') && !tok.starts_with("--") && tok.contains('i'))
}

fn basename(tok: &str) -> String {
    tok.rsplit(['/', '\\']).next().unwrap_or(tok).to_string()
}

/// A read-only `bash`: classifies the command, then delegates to [`BashTool`].
pub struct ReadOnlyBashTool {
    inner: BashTool,
}

impl ReadOnlyBashTool {
    pub fn new(env: Arc<dyn ExecutionEnv>) -> Self {
        Self {
            inner: BashTool::new(env),
        }
    }
}

#[async_trait]
impl AgentTool for ReadOnlyBashTool {
    fn name(&self) -> &str {
        "bash"
    }

    fn description(&self) -> &str {
        "Execute a READ-ONLY bash command in the current working directory. Returns combined \
         stdout and stderr. For inspection only (ls, cat, grep, find, git status/log/diff): \
         commands that modify files or system state — output redirection (>, >>), rm/mv/cp, \
         git writes, package installs, sed -i, etc. — are rejected. Optionally provide a \
         timeout in seconds."
    }

    fn parameters(&self) -> Value {
        self.inner.parameters()
    }

    fn label_for(&self, args: &Value) -> Option<String> {
        self.inner.label_for(args)
    }

    async fn execute(
        &self,
        tool_call_id: &str,
        args: Value,
        signal: Option<AbortSignal>,
        on_update: Option<ToolProgressSender>,
    ) -> Result<AgentToolResult, ToolError> {
        if let Some(command) = args.get("command").and_then(Value::as_str) {
            classify_read_only(command).map_err(ToolError::new)?;
        }
        self.inner
            .execute(tool_call_id, args, signal, on_update)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(cmd: &str) {
        assert!(
            classify_read_only(cmd).is_ok(),
            "expected ALLOW for `{cmd}`: {:?}",
            classify_read_only(cmd)
        );
    }
    fn reject(cmd: &str) {
        assert!(
            classify_read_only(cmd).is_err(),
            "expected REJECT for `{cmd}`"
        );
    }

    #[test]
    fn allows_read_only_commands() {
        ok("ls -la");
        ok("cat src/main.rs");
        ok("grep -rn TODO crates/");
        ok("git status");
        ok("git log --oneline -20");
        ok("git diff HEAD~1");
        ok("find . -name '*.rs'");
        ok("echo hello");
        ok("cat a.txt | grep needle");
        ok("wc -l < input.txt"); // input redirect is fine
        ok("rg pattern && cat hits.txt"); // both segments read-only
        ok("grep \"a -> b\" file"); // '>' inside quotes
        ok("git branch --show-current");
    }

    #[test]
    fn allows_fd_dup_redirects() {
        ok("make_noise 2>&1");
        ok("cmd >&2");
        ok("build 2>&1 | tail"); // tail is read-only; 2>&1 is a dup
    }

    #[test]
    fn rejects_file_redirects() {
        reject("echo hi > out.txt");
        reject("echo hi >> log");
        reject("cat a > b");
        reject("cmd 2> errors.log");
        reject("cmd &> all.log");
        reject("echo x >/dev/null"); // conservative: any file redirect rejected
        reject("echo a>b"); // no spaces
    }

    #[test]
    fn rejects_mutating_programs() {
        reject("rm -rf build");
        reject("mv a b");
        reject("cp a b");
        reject("mkdir newdir");
        reject("touch f");
        reject("tee out.txt");
        reject("npm install");
        reject("pip3 install requests");
        reject("chmod +x script");
    }

    #[test]
    fn rejects_git_writes_but_allows_reads() {
        reject("git commit -m 'x'");
        reject("git checkout main");
        reject("git reset --hard");
        reject("git push origin main");
        reject("git -C sub add .");
        reject("git diff --output=patch.txt main..HEAD");
        reject("git branch -D feat/old");
        ok("git show HEAD");
        ok("git rev-parse HEAD");
        ok("git diff abc1234..HEAD -- src/lib.rs");
    }

    #[test]
    fn rejects_inplace_edit_and_find_delete() {
        reject("sed -i 's/a/b/' f");
        reject("perl -i -pe 's/a/b/' f");
        reject("find . -name '*.tmp' -delete");
    }

    #[test]
    fn rejects_mutation_in_any_segment_or_wrapper() {
        reject("cat a && rm b");
        reject("ls; mkdir d");
        reject("xargs rm < list");
        reject("sudo rm -rf /tmp/x");
        reject("env FOO=bar rm f");
        reject("nohup cp a b");
    }
}
