//! Map command-line selection to a session mode and display picker rows.
//! The JSONL selector below supplies historical reference fixtures.

#[cfg(test)]
use std::path::Path;
use std::path::PathBuf;
#[cfg(test)]
use std::sync::Arc;

#[cfg(test)]
use sawyer_agent::Session;
#[cfg(test)]
use sawyer_tools::env::LegacySessionEnv;

#[cfg(test)]
use crate::{config::paths, legacy_guard::LegacyGuard};

pub use sawyer_agent::native_session::SessionMode;

impl From<&crate::args::Opts> for SessionMode {
    /// An exact embedder identity persists even with --no-session. Only the
    /// interactive bare-resume picker is handled outside this choice.
    fn from(opts: &crate::args::Opts) -> Self {
        if let Some(id) = &opts.resume_id {
            Self::Resume(id.clone())
        } else if opts.no_session {
            Self::Ephemeral
        } else if let Some(spec) = &opts.session {
            Self::Open(spec.clone())
        } else if opts.continue_recent || opts.resume {
            Self::Continue
        } else {
            Self::New
        }
    }
}

/// Resolve `mode` into an open [`Session`], or `None` when ephemeral.
#[cfg(test)]
pub async fn resolve_session(
    env: Arc<dyn LegacySessionEnv>,
    cwd: &Path,
    sessions_root: &Path,
    mode: SessionMode,
    guard: Option<&LegacyGuard<'_>>,
) -> Result<Option<Session>, String> {
    if let Some(guard) = guard {
        guard.selection(&mode)?;
    }
    match mode {
        SessionMode::Ephemeral => Ok(None),
        SessionMode::New => create_new(env, cwd, sessions_root).await.map(Some),
        SessionMode::Continue => {
            let dir = paths::session_dir_for_cwd(sessions_root, cwd);
            match newest_session_file(&dir) {
                Some(path) => open(env, &path, guard).await.map(Some),
                None => create_new(env, cwd, sessions_root).await.map(Some),
            }
        }
        SessionMode::Open(spec) => {
            let path = resolve_spec(&spec, cwd, sessions_root)?;
            open(env, &path, guard).await.map(Some)
        }
        SessionMode::Resume(id) => {
            let dir = paths::session_dir_for_cwd(sessions_root, cwd);
            match session_file_with_id(&dir, &id) {
                Some(path) => open(env, &path, guard).await.map(Some),
                None => create_with_id(env, cwd, sessions_root, &id).await.map(Some),
            }
        }
    }
}

#[cfg(test)]
async fn create_new(
    env: Arc<dyn LegacySessionEnv>,
    cwd: &Path,
    sessions_root: &Path,
) -> Result<Session, String> {
    let dir = paths::session_dir_for_cwd(sessions_root, cwd);
    Session::create_in_dir(env, &dir, cwd.to_string_lossy().into_owned(), None)
        .await
        .map_err(|e| e.to_string())
}

/// Create a fresh session in this cwd's dir with a caller-supplied `id`.
#[cfg(test)]
async fn create_with_id(
    env: Arc<dyn LegacySessionEnv>,
    cwd: &Path,
    sessions_root: &Path,
    id: &str,
) -> Result<Session, String> {
    let dir = paths::session_dir_for_cwd(sessions_root, cwd);
    Session::create_in_dir_with_id(env, &dir, cwd.to_string_lossy().into_owned(), id, None)
        .await
        .map_err(|e| e.to_string())
}

/// The picker opens its selected path without following the recovery chain.
#[cfg(test)]
pub(super) async fn open_selected(
    env: Arc<dyn LegacySessionEnv>,
    path: &Path,
    guard: Option<&LegacyGuard<'_>>,
) -> Result<Session, String> {
    if let Some(guard) = guard {
        guard.path(path)?;
    }
    Session::open(env, path).await.map_err(|e| e.to_string())
}

#[cfg(test)]
async fn open(
    env: Arc<dyn LegacySessionEnv>,
    path: &Path,
    guard: Option<&LegacyGuard<'_>>,
) -> Result<Session, String> {
    let mut source = path.to_path_buf();
    loop {
        let mut session = open_selected(env.clone(), &source, guard).await?;
        let Some(report) = session.recovery_report().map(str::to_owned) else {
            return Ok(session);
        };
        // Stable sibling names let explicit opens of the original follow the
        // recovery chain too, rather than repeatedly forking stale history.
        let filename = source.file_name().ok_or("session path has no filename")?;
        let mut recovered_name = std::ffi::OsString::from("recovered-");
        recovered_name.push(filename);
        let destination = source.with_file_name(recovered_name);
        if env.exists(&destination).await.map_err(|e| e.to_string())? {
            eprintln!(
                "Session recovery: {report}; using existing copy {}",
                destination.display()
            );
            source = destination;
            continue;
        }
        session
            .recover_to(&destination)
            .await
            .map_err(|e| e.to_string())?;
        eprintln!(
            "Session recovery: {report}; continuing in {}",
            destination.display()
        );
        return Ok(session);
    }
}

/// The most recently modified `*.jsonl` in `dir`, if any.
#[cfg(test)]
fn newest_session_file(dir: &Path) -> Option<PathBuf> {
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let path = entry.path();
        if path.extension().and_then(|x| x.to_str()) != Some("jsonl") {
            continue;
        }
        let Ok(mtime) = entry.metadata().and_then(|m| m.modified()) else {
            continue;
        };
        if best
            .as_ref()
            .is_none_or(|best| (&mtime, &path) > (&best.0, &best.1))
        {
            best = Some((mtime, path));
        }
    }
    best.map(|(_, path)| path)
}

/// A `--session` argument is a path if it looks like one, else an id prefix
/// searched under the sessions root (this cwd's dir first, then all dirs).
#[cfg(test)]
fn resolve_spec(spec: &str, cwd: &Path, sessions_root: &Path) -> Result<PathBuf, String> {
    if spec.contains('/') || spec.contains('\\') || spec.ends_with(".jsonl") {
        let path = PathBuf::from(spec);
        return Ok(if path.is_absolute() {
            path
        } else {
            cwd.join(path)
        });
    }

    let cwd_dir = paths::session_dir_for_cwd(sessions_root, cwd);
    if let Some(path) = find_by_id_prefix(&cwd_dir, spec) {
        return Ok(path);
    }
    // Fall back to every per-cwd dir under the root.
    if let Ok(entries) = std::fs::read_dir(sessions_root) {
        for entry in entries.flatten() {
            if entry.path().is_dir() {
                if let Some(path) = find_by_id_prefix(&entry.path(), spec) {
                    return Ok(path);
                }
            }
        }
    }
    Err(format!(
        "no session matching '{spec}' under {}",
        sessions_root.display()
    ))
}

/// Find a `<ts>_<id>.jsonl` in `dir` whose id part starts with `prefix`.
#[cfg(test)]
fn find_by_id_prefix(dir: &Path, prefix: &str) -> Option<PathBuf> {
    find_by_id(dir, |id| id.starts_with(prefix))
}

/// Find a `<ts>_<id>.jsonl` in `dir` whose id part equals `id` exactly. Used to
/// reopen a session by the precise id an embedder supplied (`--resume <id>`).
#[cfg(test)]
fn session_file_with_id(dir: &Path, id: &str) -> Option<PathBuf> {
    find_by_id(dir, |found| found == id)
}

/// Shared scan: the first `<ts>_<id>.jsonl` in `dir` whose id part satisfies
/// `pred`. The id is the filename stem after the final `_`.
#[cfg(test)]
fn find_by_id(dir: &Path, pred: impl Fn(&str) -> bool) -> Option<PathBuf> {
    // Recovery preserves the original file with the same session id. Prefer
    // the newest copy deterministically, including when mtimes tie.
    let mut candidates: Vec<_> = std::fs::read_dir(dir).ok()?.flatten().collect();
    candidates.sort_by_key(|entry| {
        (
            entry.metadata().and_then(|m| m.modified()).ok(),
            entry.path(),
        )
    });
    for entry in candidates.into_iter().rev() {
        let path = entry.path();
        if path.extension().and_then(|x| x.to_str()) != Some("jsonl") {
            continue;
        }
        let id = path
            .file_stem()
            .and_then(|s| s.to_str())
            .and_then(|stem| stem.rsplit('_').next());
        if id.is_some_and(&pred) {
            return Some(path);
        }
    }
    None
}

/// A one-line summary of a stored session, for the resume picker.
pub struct SessionSummary {
    pub path: PathBuf,
    pub id: String,
    pub created_at: String,
    pub preview: String,
}

/// List the sessions recorded for `cwd`, most recent first. Sessions that fail
/// to open are skipped.
#[cfg(test)]
pub async fn list_sessions(
    env: Arc<dyn LegacySessionEnv>,
    cwd: &Path,
    sessions_root: &Path,
) -> Vec<SessionSummary> {
    let dir = paths::session_dir_for_cwd(sessions_root, cwd);
    let mut paths: Vec<PathBuf> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|x| x.to_str()) == Some("jsonl") {
                paths.push(path);
            }
        }
    }

    // The preserved source and its recovery copies share an id. Show the
    // newest history once, without creating recovery files during discovery.
    paths.sort_by_cached_key(|path| {
        (
            std::fs::metadata(path).and_then(|m| m.modified()).ok(),
            path.clone(),
        )
    });
    let mut seen = std::collections::HashSet::new();
    let mut summaries: Vec<SessionSummary> = Vec::new();
    for path in paths.into_iter().rev() {
        let Ok(session) = sawyer_agent::ReadOnlySession::open(env.clone(), path.clone()).await
        else {
            continue;
        };
        if !seen.insert(session.metadata().id.clone()) {
            continue;
        }
        let preview = session_preview(&session);
        summaries.push(SessionSummary {
            path,
            id: session.metadata().id.clone(),
            created_at: session.metadata().created_at.clone(),
            preview,
        });
    }
    // ISO-8601 timestamps sort lexically by time; newest first.
    summaries.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    summaries
}

/// A human label for a session: its name, else its first user message.
#[cfg(test)]
fn session_preview(session: &Session) -> String {
    if let Some(name) = session.session_name() {
        return name.to_string();
    }
    let messages = session
        .build_context()
        .map(|c| c.messages)
        .unwrap_or_default();
    for message in &messages {
        if let sawyer_ai::Message::User(sawyer_ai::UserMessage {
            content: sawyer_ai::UserContent::Text(text),
            ..
        }) = message
        {
            let line = text.trim().lines().next().unwrap_or("").trim();
            if !line.is_empty() {
                return truncate_preview(line, 60);
            }
        }
    }
    "(no messages)".to_string()
}

#[cfg(test)]
fn truncate_preview(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        let head: String = text.chars().take(max).collect();
        format!("{head}…")
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn session_mode_preserves_cli_flag_precedence() {
        use super::SessionMode;
        use crate::args::{parse_args, Parsed};
        for (args, expected) in [
            (
                vec![
                    "--resume",
                    "exact",
                    "--no-session",
                    "--session",
                    "path",
                    "--continue",
                ],
                SessionMode::Resume("exact".into()),
            ),
            (
                vec!["--no-session", "--session", "path", "--continue"],
                SessionMode::Ephemeral,
            ),
            (
                vec!["--continue", "--session", "path"],
                SessionMode::Open("path".into()),
            ),
            (vec!["--resume", "--no-session"], SessionMode::Ephemeral),
            (vec!["--resume"], SessionMode::Continue),
            (vec!["--continue"], SessionMode::Continue),
            (vec![], SessionMode::New),
        ] {
            let words = args
                .iter()
                .map(|word| (*word).to_owned())
                .collect::<Vec<_>>();
            let Parsed::Run(opts) = parse_args(&words) else {
                panic!("failed to parse {args:?}")
            };
            assert_eq!(SessionMode::from(opts.as_ref()), expected, "{args:?}");
        }
    }

    #[test]
    fn platform_real_options_select_volatile_or_exact_shared_session() {
        use crate::args::{parse_args, Parsed};
        use sawyer_agent::{native_configuration::NativeRunSettings, native_session};

        let temp = tempdir().unwrap();
        let sessions = temp.path().join("sessions");
        let cwd = temp.path().join("project");
        let run_settings = NativeRunSettings::new(2, 1).unwrap();
        for (args, expected) in [
            (vec!["--mode", "json", "--no-session", "test"], None),
            (
                vec![
                    "--print",
                    "--resume",
                    "exact",
                    "--no-session",
                    "--name",
                    "selected",
                    "test",
                ],
                Some("exact"),
            ),
        ] {
            let words = args.into_iter().map(str::to_owned).collect::<Vec<_>>();
            let Parsed::Run(opts) = parse_args(&words) else {
                panic!("valid args");
            };
            let opened = futures::executor::block_on(native_session::open(
                &sessions,
                &cwd,
                SessionMode::from(opts.as_ref()),
                &run_settings,
            ))
            .unwrap();
            assert_eq!(
                opened
                    .location
                    .as_ref()
                    .map(|reference| reference.id.as_str()),
                expected
            );
            opened.apply_name(opts.name.as_deref()).unwrap();
            if let Some(location) = opened.location {
                assert!(location.path.is_file());
                assert_eq!(
                    opened.composition.session_metadata().unwrap().0.name,
                    opts.name
                );
            } else {
                assert!(!sessions.exists());
            }
        }
    }

    #[test]
    fn platform_blank_argv_names_skip_the_write_in_both_headless_modes() {
        use crate::args::{parse_args, Parsed};
        use sawyer_agent::{native_configuration::NativeRunSettings, native_session};
        let temp = tempdir().unwrap();
        let root = temp.path().join("sessions");
        let cwd = temp.path().join("work");
        let settings = NativeRunSettings::new(2, 1).unwrap();
        for mode in ["print", "json"] {
            for name in ["", "  "] {
                let args =
                    ["--mode", mode, "--resume", "id", "--name", name, "prompt"].map(str::to_owned);
                let Parsed::Run(opts) = parse_args(&args) else {
                    panic!("valid args")
                };
                let opened = futures::executor::block_on(native_session::open(
                    &root,
                    &cwd,
                    SessionMode::from(opts.as_ref()),
                    &settings,
                ))
                .unwrap();
                let path = &opened.location.as_ref().unwrap().path;
                let before = std::fs::read(path).unwrap();
                opened.apply_name(opts.name.as_deref()).unwrap();
                assert_eq!(std::fs::read(path).unwrap(), before);
                assert!(opened
                    .composition
                    .session_metadata()
                    .unwrap()
                    .0
                    .name
                    .is_none());
            }
        }
    }

    use super::*;
    use sawyer_tools::NativeEnv;
    use tempfile::tempdir;

    fn count_jsonl(dir: &Path) -> usize {
        std::fs::read_dir(dir)
            .map(|rd| {
                rd.flatten()
                    .filter(|e| e.path().extension().and_then(|x| x.to_str()) == Some("jsonl"))
                    .count()
            })
            .unwrap_or(0)
    }

    #[tokio::test]
    async fn jsonl_recovery_and_resume_preserve_committed_entries() {
        let root = tempdir().unwrap();
        let cwd = tempdir().unwrap();
        let env: Arc<dyn LegacySessionEnv> = Arc::new(NativeEnv::new(cwd.path()));
        let mut session = create_with_id(env.clone(), cwd.path(), root.path(), "recovery-test")
            .await
            .unwrap();
        session.append_session_name("committed").await.unwrap();
        let original = session.metadata().path.clone();
        let saved_entries = session.entries().to_vec();
        drop(session);
        let clean = std::fs::read(&original).unwrap();
        let mut damaged = clean.clone();
        damaged.extend_from_slice(b"{\"type\":\"message\",\"id\":\"");
        std::fs::write(&original, &damaged).unwrap();
        let mut loaded = Session::open(env.clone(), &original).await.unwrap();
        assert_eq!(loaded.entries(), saved_entries);
        assert!(loaded.recovery_report().unwrap().contains("line 3"));
        assert!(loaded.append_session_name("blocked").await.is_err());
        assert_eq!(std::fs::read(&original).unwrap(), damaged);
        assert!(loaded.recover_to(&original).await.is_err());
        assert_eq!(std::fs::read(&original).unwrap(), damaged);
        drop(loaded);
        let mut resumed = open(env.clone(), &original, None).await.unwrap();
        let recovered_path = resumed.metadata().path.clone();
        assert_ne!(recovered_path, original);
        assert_eq!(std::fs::read(&recovered_path).unwrap(), clean);
        resumed.append_session_name("resumed").await.unwrap();
        drop(resumed);
        let resumed = resolve_session(
            env.clone(),
            cwd.path(),
            root.path(),
            SessionMode::Resume("recovery-test".into()),
            None,
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(resumed.metadata().path, recovered_path);
        assert_eq!(resumed.entries().len(), 2);
        assert_eq!(resumed.session_name(), Some("resumed"));
        let resumed_entries = resumed.entries().to_vec();
        drop(resumed);
        let explicit = open(env.clone(), &original, None).await.unwrap();
        assert_eq!(explicit.metadata().path, recovered_path);
        assert_eq!(explicit.entries(), resumed_entries);
        let listed = list_sessions(env.clone(), cwd.path(), root.path()).await;
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].path, recovered_path);
        assert_eq!(listed[0].preview, "resumed");
        assert_eq!(count_jsonl(original.parent().unwrap()), 2);
        assert_eq!(std::fs::read(&original).unwrap(), damaged);
    }

    #[tokio::test]
    async fn jsonl_recovers_every_byte_boundary_of_a_torn_record() {
        let root = tempdir().unwrap();
        let env: Arc<dyn LegacySessionEnv> = Arc::new(NativeEnv::new(root.path()));
        let mut session = create_with_id(env.clone(), root.path(), root.path(), "cuts")
            .await
            .unwrap();
        let first = session.append_session_name("committed").await.unwrap();
        let path = session.metadata().path.clone();
        let prefix = std::fs::read(&path).unwrap();
        session
            .append_session_name("Unicode café 🦀")
            .await
            .unwrap();
        let complete = std::fs::read(&path).unwrap();
        let saved_entries = session.entries().to_vec();
        drop(session);
        for cut in prefix.len() + 1..complete.len() - 1 {
            std::fs::write(&path, &complete[..cut]).unwrap();
            let loaded = Session::open(env.clone(), &path)
                .await
                .unwrap_or_else(|error| panic!("cut {cut}: {error}"));
            assert_eq!(loaded.entries().len(), 1, "cut {cut}");
            assert_eq!(loaded.leaf_id(), Some(first.as_str()));
            assert!(loaded.recovery_report().is_some(), "cut {cut}");
        }
        std::fs::write(&path, &complete).unwrap();
        let mut loaded = Session::open(env.clone(), &path).await.unwrap();
        assert_eq!(loaded.entries(), saved_entries);
        loaded.move_to(Some(&first)).await.unwrap();
        loaded.append_session_name("branch").await.unwrap();
        let reopened = sawyer_agent::ReadOnlySession::open(env, &path)
            .await
            .unwrap();
        assert_eq!(reopened.entries(), loaded.entries());
        assert_eq!(reopened.branch(None).unwrap().len(), 2);
    }

    #[tokio::test]
    async fn jsonl_missing_newline_retains_valid_final_record() {
        let root = tempdir().unwrap();
        let env: Arc<dyn LegacySessionEnv> = Arc::new(NativeEnv::new(root.path()));
        let mut session = create_with_id(env.clone(), root.path(), root.path(), "newline")
            .await
            .unwrap();
        session.append_session_name("first").await.unwrap();
        let path = session.metadata().path.clone();
        let saved_entries = session.entries().to_vec();
        drop(session);
        let mut bytes = std::fs::read(&path).unwrap();
        bytes.pop();
        std::fs::write(&path, &bytes).unwrap();
        let mut loaded = Session::open(env.clone(), &path).await.unwrap();
        assert!(loaded.recovery_report().is_none());
        assert_eq!(loaded.entries(), saved_entries);
        loaded.append_session_name("second").await.unwrap();
        drop(loaded);
        let loaded = Session::open(env, &path).await.unwrap();
        assert_eq!(loaded.entries().len(), 2);
        assert_eq!(loaded.session_name(), Some("second"));
    }

    #[tokio::test]
    async fn jsonl_corruption_is_never_silently_discarded() {
        let root = tempdir().unwrap();
        let env: Arc<dyn LegacySessionEnv> = Arc::new(NativeEnv::new(root.path()));
        let session = create_with_id(env.clone(), root.path(), root.path(), "invalid")
            .await
            .unwrap();
        let path = session.metadata().path.clone();
        let header = std::fs::read_to_string(&path).unwrap();
        drop(session);
        let entry =
            r#"{"type":"session_info","id":"one","parentId":null,"timestamp":"t","name":"ok"}"#;
        let broken = r#"{"type":"session_info","id":"two","parentId":"missing","timestamp":"t"}"#;
        let self_parent = r#"{"type":"session_info","id":"two","parentId":"two","timestamp":"t"}"#;
        let leaf =
            r#"{"type":"leaf","id":"two","parentId":null,"timestamp":"t","targetId":"missing"}"#;
        for tail in [
            format!("{{bad}}\n{entry}\n{{"),
            "{bad}".into(),
            r#"{"type":"session_info","id":"incomplete-schema"}"#.into(),
            "{\n".into(),
            format!("{entry}\n{entry}\n{{"),
            format!("{entry}\n{broken}\n{{"),
            format!("{self_parent}\n"),
            format!("{leaf}\n"),
            format!("\n{entry}\n"),
        ] {
            let bytes = format!("{header}{tail}");
            std::fs::write(&path, &bytes).unwrap();
            let error = Session::open(env.clone(), &path)
                .await
                .err()
                .expect("corruption must fail");
            assert!(error.to_string().contains("line "), "{error}");
            assert_eq!(std::fs::read_to_string(&path).unwrap(), bytes);
        }
    }

    #[tokio::test]
    async fn resume_creates_then_reopens_the_same_session() {
        // The Lattis contract: `--resume <id>` creates the session on first
        // launch and reopens the very same file thereafter — never a duplicate,
        // no discovery. This is what lets Lattis mint one id and reuse it.
        let root = tempdir().unwrap();
        let cwd = tempdir().unwrap();
        let env: Arc<dyn LegacySessionEnv> = Arc::new(NativeEnv::new(cwd.path()));
        let id = "11111111-2222-4333-8444-555555555555";

        let first = resolve_session(
            env.clone(),
            cwd.path(),
            root.path(),
            SessionMode::Resume(id.to_string()),
            Some(&LegacyGuard::new(root.path(), cwd.path())),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(first.metadata().id, id);

        let dir = paths::session_dir_for_cwd(root.path(), cwd.path());
        assert_eq!(count_jsonl(&dir), 1);
        let first_path = first.metadata().path.clone();
        drop(first);

        let second = resolve_session(
            env.clone(),
            cwd.path(),
            root.path(),
            SessionMode::Resume(id.to_string()),
            Some(&LegacyGuard::new(root.path(), cwd.path())),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(second.metadata().id, id);
        assert_eq!(second.metadata().path, first_path, "reopened the same file");
        assert_eq!(count_jsonl(&dir), 1, "no duplicate session file created");
    }
}

#[cfg(test)]
mod platform_resolution_characterization {
    use super::*;
    use std::{
        fs::{self, File, FileTimes},
        time::{Duration, UNIX_EPOCH},
    };

    fn put(path: &Path, seconds: u64) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, b"{}\n").unwrap();
        File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_times(FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_secs(seconds)))
            .unwrap();
    }

    #[test]
    fn id_prefix_ties_use_mtime_then_descending_path_and_current_folder_first() {
        let root = tempfile::tempdir().unwrap();
        let cwd = Path::new("/project");
        let folder = paths::session_dir_for_cwd(root.path(), cwd);
        let older = folder.join("old_abc1.jsonl");
        let newest = folder.join("new_abc2.jsonl");
        let recovered = folder.join("recovered-new_abc2.jsonl");
        put(&older, 100);
        put(&newest, 200);
        put(&recovered, 200);
        assert_eq!(find_by_id_prefix(&folder, "abc"), Some(recovered.clone()));
        assert_eq!(
            session_file_with_id(&folder, "abc2"),
            Some(recovered.clone())
        );
        assert_eq!(newest_session_file(&folder), Some(recovered.clone()));
        let elsewhere = root.path().join("other/other_abc3.jsonl");
        put(&elsewhere, 300);
        assert_eq!(resolve_spec("abc", cwd, root.path()).unwrap(), recovered);
        assert_eq!(resolve_spec("abc3", cwd, root.path()).unwrap(), elsewhere);
        // Neither the old implementation nor the filesystem promises a
        // stable order between two matching fallback folders.
        let first = root.path().join("first/one_xyz1.jsonl");
        let second = root.path().join("second/two_xyz2.jsonl");
        put(&first, 100);
        put(&second, 200);
        let found = resolve_spec("xyz", cwd, root.path()).unwrap();
        assert!(found == first || found == second);
    }
}
