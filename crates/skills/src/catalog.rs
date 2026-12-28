//! Capture a filesystem selection for one controller. Sawyer owns traversal
//! and warnings. The runtime owns loading, parsing and name precedence.
use std::{
    collections::{BTreeMap, BTreeSet},
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    task::{Context, Poll, Waker},
};

use futures::future::BoxFuture;
use sawyer_runtime_interfaces::{AbortSignal, SkillDocument, SkillSource as RuntimeSkillSource};
use sawyer_runtime_skills::{Catalog, Diagnostic, DiagnosticKind, SkillKey, SkillLoadError};
use sawyer_runtime_skills_fs::{FileInput, FileSource};

use crate::{
    loader::{self, Entry, WalkWarning},
    roots::warn_duplicate,
    SkillRoot, SkillSource,
};

enum Visit {
    File { key: SkillKey, path: PathBuf },
    Warning(WalkWarning),
}

/// Explicit paths precede the supplied roots. Each occurrence is a distinct
/// candidate even if two explicit arguments point to the same path.
///
/// Filesystem traversal runs on a dedicated blocking thread so the caller's
/// async executor stays free.
pub async fn load_skill_catalog<'a>(
    explicit_paths: impl IntoIterator<Item = &'a Path>,
    roots: &[SkillRoot],
) -> Result<Catalog, SkillLoadError> {
    let explicit_paths: Vec<PathBuf> = explicit_paths.into_iter().map(Path::to_path_buf).collect();
    let roots: Vec<SkillRoot> = roots.to_vec();
    let (walk, visits) = offload_walk(move || walk_skill_sources(&explicit_paths, &roots)).await;
    let keys = visits.iter().filter_map(|visit| match visit {
        Visit::File { key, .. } => Some(key.clone()),
        Visit::Warning(_) => None,
    });
    let source = Arc::new(CommandOnlySource {
        inner: FileSource::new(walk.files),
        command_only: walk.command_only,
        loading: AtomicBool::new(true),
    });
    let loaded = Catalog::load(source.clone(), keys, Default::default()).await;
    // After the load, opens must return the bytes on disk.
    source.loading.store(false, Ordering::Release);
    let (catalog, diagnostics) = loaded?;
    emit_diagnostics(visits, diagnostics);
    Ok(catalog)
}

/// The files to load, and the keys that come from command-only roots.
struct Walk {
    files: BTreeMap<SkillKey, FileInput>,
    command_only: BTreeSet<SkillKey>,
}

/// Wrap the file source to force command-only metadata.
///
/// The runtime catalog reads `disable-model-invocation` only from the
/// frontmatter. It has no hook to override it. While `loading` is `true`, this
/// source gives the parser a rewritten frontmatter for each command-only key.
/// After the load, every read returns the file text without change. Thus a
/// slash command gets the real skill text.
struct CommandOnlySource {
    inner: FileSource,
    command_only: BTreeSet<SkillKey>,
    loading: AtomicBool,
}

impl RuntimeSkillSource for CommandOnlySource {
    fn load(
        &self,
        key: SkillKey,
        signal: AbortSignal,
    ) -> BoxFuture<'_, Result<SkillDocument, SkillLoadError>> {
        let force = self.loading.load(Ordering::Acquire) && self.command_only.contains(&key);
        let loaded = self.inner.load(key, signal);
        if !force {
            return loaded;
        }
        Box::pin(async move {
            let mut doc = loaded.await?;
            if let Some(text) = command_only_text(&doc.text, &doc.fallback_name) {
                doc.text = text;
            }
            Ok(doc)
        })
    }
}

/// Return a frontmatter with the same name and description as `text`, plus
/// `disable-model-invocation: true`. Return `None` if `text` does not parse.
/// Then the catalog parses the original text and reports the same error.
fn command_only_text(text: &str, fallback_name: &str) -> Option<String> {
    let parsed = sawyer_runtime_skills::parse_metadata(text, fallback_name).ok()?;
    Some(format!(
        "---\nname: {}\ndescription: {}\ndisable-model-invocation: true\n---\n",
        yaml_quote(&parsed.metadata.name),
        yaml_quote(&parsed.metadata.description),
    ))
}

/// Write `value` as a YAML double-quoted scalar.
fn yaml_quote(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if c.is_control() || matches!(c, '\u{FEFF}' | '\u{FFFE}' | '\u{FFFF}') => {
                out.push_str(&format!("\\u{:04X}", u32::from(c)));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn walk_skill_sources(explicit_paths: &[PathBuf], roots: &[SkillRoot]) -> (Walk, Vec<Visit>) {
    let mut files = BTreeMap::new();
    let mut command_only = BTreeSet::new();
    let mut visits = Vec::new();
    let mut collect = |entry, forced: bool| match entry {
        Entry::File { path, fallback, .. } => {
            let key = SkillKey(files.len().to_string());
            if forced {
                command_only.insert(key.clone());
            }
            files.insert(
                key.clone(),
                FileInput {
                    display_location: Some(path.to_string_lossy().into_owned()),
                    path: path.clone(),
                    fallback_name: fallback,
                },
            );
            visits.push(Visit::File { key, path });
        }
        Entry::Warning(warning) => visits.push(Visit::Warning(warning)),
    };
    for path in explicit_paths {
        loader::visit_path(path, SkillSource::Cli, &mut |entry| collect(entry, false));
    }
    for root in roots {
        loader::visit_dir(
            &root.dir,
            root.source,
            root.include_root_files,
            &mut |entry| collect(entry, root.command_only),
        );
    }
    (
        Walk {
            files,
            command_only,
        },
        visits,
    )
}

enum WalkState<T> {
    Pending(Option<Waker>),
    Ready(std::thread::Result<T>),
}

struct WalkFuture<T> {
    state: Arc<Mutex<WalkState<T>>>,
}

impl<T> Future for WalkFuture<T> {
    type Output = T;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match std::mem::replace(&mut *guard, WalkState::Pending(None)) {
            WalkState::Pending(_) => {
                *guard = WalkState::Pending(Some(cx.waker().clone()));
                Poll::Pending
            }
            WalkState::Ready(Ok(value)) => Poll::Ready(value),
            WalkState::Ready(Err(payload)) => std::panic::resume_unwind(payload),
        }
    }
}

/// Run a blocking directory walk on a dedicated OS thread.
///
/// Falls back to inline execution if thread creation fails.
async fn offload_walk<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    let state = Arc::new(Mutex::new(WalkState::<T>::Pending(None)));
    let work_slot = Arc::new(Mutex::new(Some(work)));
    let worker_state = Arc::clone(&state);
    let worker_slot = Arc::clone(&work_slot);
    let spawned = std::thread::Builder::new()
        .name("sawyer-skills-walk".to_string())
        .spawn(move || {
            let Some(work) = worker_slot
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take()
            else {
                return;
            };
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work));
            let waker = {
                let mut guard = worker_state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                match std::mem::replace(&mut *guard, WalkState::Ready(result)) {
                    WalkState::Pending(waker) => waker,
                    WalkState::Ready(_) => None,
                }
            };
            if let Some(waker) = waker {
                waker.wake();
            }
        });
    if spawned.is_err() {
        let inline = work_slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(work) = inline {
            return work();
        }
    }
    WalkFuture { state }.await
}

/// Open the captured source of a person-invoked slash command, including a
/// skill hidden from the model. The display location is never used for lookup.
pub async fn open_command_skill(
    catalog: &Catalog,
    key: &SkillKey,
) -> Result<String, SkillLoadError> {
    let opened = catalog
        .open(key, sawyer_runtime_skills::Access::Host, Default::default())
        .await?;
    Ok(opened.text)
}

fn emit_diagnostics(visits: Vec<Visit>, diagnostics: Vec<Diagnostic>) {
    let mut diagnostics = diagnostics.into_iter().peekable();
    let mut duplicates = Vec::new();
    for visit in visits {
        match visit {
            Visit::Warning(warning) => warning.emit(),
            Visit::File { key, path } => {
                while let Some(diagnostic) = diagnostics.next_if(|d| d.key == key) {
                    match diagnostic.kind {
                        DiagnosticKind::Load(SkillLoadError::Source(error)) => {
                            loader::warn_skipped(&path, error)
                        }
                        DiagnosticKind::Load(error) => loader::warn_skipped(&path, error),
                        DiagnosticKind::Parse(error) => loader::warn_skipped(&path, error),
                        DiagnosticKind::Warning(warning) => loader::warn_metadata(&path, warning),
                        DiagnosticKind::DuplicateName(name) => {
                            duplicates.push((name, path.clone()))
                        }
                        // Each occurrence has a unique key even for a repeated path.
                        DiagnosticKind::DuplicateKey => {
                            loader::warn_skipped(&path, "duplicate discovery key")
                        }
                        other => loader::warn_skipped(&path, format!("{other:?}")),
                    }
                }
            }
        }
    }
    debug_assert!(diagnostics.next().is_none(), "unmatched skill diagnostic");
    for (name, path) in duplicates {
        warn_duplicate(&name, &path);
    }
}

#[cfg(test)]
mod platform_tests {
    use super::*;
    use futures::executor::block_on;
    use sawyer_runtime_skills::Access;
    use std::fs;

    #[test]
    fn child_prompt_and_hidden_collision_follow_native_discovery() {
        let dir = tempfile::tempdir().unwrap();
        let explicit = dir.path().join("chosen.md");
        fs::write(
            &explicit,
            "---\nname: both\ndescription: hidden\ndisable-model-invocation: true\n---\nsecret",
        )
        .unwrap();
        let root = dir.path().join("project");
        fs::create_dir(&root).unwrap();
        fs::write(
            root.join("later.md"),
            "---\nname: both\ndescription: shadowed\n---\nbody",
        )
        .unwrap();
        fs::write(
            root.join("visible.md"),
            "---\ndescription: a & b\n---\ntext",
        )
        .unwrap();
        let roots = [SkillRoot::new(root.clone(), SkillSource::Project, true)];
        let mut earlier = crate::load_skill_path(&explicit, SkillSource::Cli);
        earlier.extend(crate::load_skills_from_dir(
            &root,
            SkillSource::Project,
            true,
        ));
        let expected = crate::format_skills_for_prompt(&crate::dedupe_keep_first(earlier));
        let catalog = block_on(load_skill_catalog(
            [explicit.as_path(), explicit.as_path()],
            &roots,
        ))
        .unwrap();
        assert_eq!(crate::format_catalog_for_native_prompt(&catalog), expected);
        assert_eq!(catalog.entries().len(), 2);
        let hidden = &catalog.entries()[0];
        assert_eq!(hidden.metadata.name, "both");
        assert!(hidden.metadata.disable_model_invocation);
        assert!(matches!(
            block_on(catalog.open(&hidden.key, Access::Model, Default::default())),
            Err(SkillLoadError::NotFound(_))
        ));
        assert!(
            block_on(catalog.open(&hidden.key, Access::Host, Default::default()))
                .unwrap()
                .text
                .ends_with("secret")
        );
    }

    fn write_skill_dir(root: &Path, name: &str, text: &str) {
        let dir = root.join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("SKILL.md"), text).unwrap();
    }

    #[test]
    fn command_only_root_hides_skills_from_model_but_not_from_commands() {
        let dir = tempfile::tempdir().unwrap();
        let sawyer = dir.path().join("sawyer");
        let agents = dir.path().join("agents");
        let claude = dir.path().join("claude");
        let explicit = dir.path().join("explicit.md");
        fs::write(
            &explicit,
            "---\nname: cli\ndescription: from cli\n---\ncli body",
        )
        .unwrap();
        fs::create_dir_all(&sawyer).unwrap();
        fs::write(
            sawyer.join("own.md"),
            "---\nname: own\ndescription: sawyer skill\n---\nown body",
        )
        .unwrap();
        write_skill_dir(
            &agents,
            "shared",
            "---\nname: shared\ndescription: agents skill\n---\nshared body",
        );
        // Quotes, a backslash, a newline and an explicit `false` must survive
        // the rewrite. The file text must not change for a slash command.
        let claude_text =
            "---\nname: pull-request\ndescription: \"say \\\"hi\\\" \\\\ ok\\nnext\"\n\
                           disable-model-invocation: false\n---\nclaude only body\n";
        write_skill_dir(&claude, "pull-request", claude_text);
        write_skill_dir(
            &claude,
            "nameless",
            "---\ndescription: falls back to the dir name\n---\nbody",
        );
        let roots = [
            SkillRoot::new(&sawyer, SkillSource::Project, true),
            SkillRoot::new(&agents, SkillSource::Project, false),
            SkillRoot::new(&claude, SkillSource::Project, false).command_only(),
        ];
        let catalog = block_on(load_skill_catalog([explicit.as_path()], &roots)).unwrap();
        let entries = catalog.entries();
        let names: Vec<_> = entries.iter().map(|e| e.metadata.name.as_str()).collect();
        assert_eq!(names, ["cli", "own", "shared", "nameless", "pull-request"]);

        let prompt = crate::format_catalog_for_native_prompt(&catalog).unwrap();
        for visible in ["cli", "own", "shared"] {
            assert!(
                prompt.contains(&format!("<name>{visible}</name>")),
                "{prompt}"
            );
        }
        assert!(!prompt.contains("pull-request"), "{prompt}");
        assert!(!prompt.contains("nameless"), "{prompt}");

        for entry in &entries[..3] {
            assert!(!entry.metadata.disable_model_invocation);
            assert!(block_on(catalog.open(&entry.key, Access::Model, Default::default())).is_ok());
        }
        let pr = &entries[4];
        assert!(pr.metadata.disable_model_invocation);
        assert_eq!(pr.metadata.description, "say \"hi\" \\ ok\nnext");
        for entry in &entries[3..] {
            assert!(entry.metadata.disable_model_invocation);
            assert!(matches!(
                block_on(catalog.open(&entry.key, Access::Model, Default::default())),
                Err(SkillLoadError::NotFound(_))
            ));
        }
        assert_eq!(
            block_on(open_command_skill(&catalog, &pr.key)).unwrap(),
            claude_text
        );
    }

    #[test]
    fn command_only_root_keeps_parse_errors() {
        let dir = tempfile::tempdir().unwrap();
        write_skill_dir(
            dir.path(),
            "broken",
            "---\nname: broken\n---\nno description",
        );
        let roots = [SkillRoot::new(dir.path(), SkillSource::Global, false).command_only()];
        let catalog = block_on(load_skill_catalog([], &roots)).unwrap();
        assert!(catalog.entries().is_empty());
    }

    #[test]
    fn repeated_open_reads_current_bytes_from_only_the_bound_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("original.md");
        let first = "---\nname: stable\ndescription: old\n---\n  first\n";
        fs::write(&path, first).unwrap();
        let catalog = block_on(load_skill_catalog([path.as_path()], &[])).unwrap();
        let entry = &catalog.entries()[0];
        assert_eq!(
            block_on(catalog.open(&entry.key, Access::Model, Default::default()))
                .unwrap()
                .text,
            first
        );
        let second = "---\nname: renamed\ndescription: new\n---\n  second\n";
        fs::write(&path, second).unwrap();
        assert_eq!(
            block_on(catalog.open(&entry.key, Access::Model, Default::default()))
                .unwrap()
                .text,
            second
        );
        assert_eq!(
            (
                entry.metadata.name.as_str(),
                entry.metadata.description.as_str()
            ),
            ("stable", "old")
        );
        let path_key = SkillKey(path.to_string_lossy().into_owned());
        assert!(matches!(
            block_on(catalog.open(&path_key, Access::Model, Default::default())),
            Err(SkillLoadError::NotFound(_))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn opening_uses_original_os_path_and_refuses_a_replaced_symlink() {
        use std::os::unix::{ffi::OsStrExt, fs::symlink};
        let dir = tempfile::tempdir().unwrap();
        // APFS rejects ill-formed UTF-8 at file creation. Exercise the same
        // bound-path and symlink checks there with a valid non-ASCII name.
        let name = if cfg!(target_vendor = "apple") {
            std::ffi::OsStr::new("odd-λ.md")
        } else {
            std::ffi::OsStr::from_bytes(b"odd-\xff.md")
        };
        let path = dir.path().join(name);
        let replacement = dir.path().join("other.md");
        fs::write(
            &path,
            "---\nname: listed\ndescription: original\n---\nfirst",
        )
        .unwrap();
        fs::write(&replacement, "other file").unwrap();
        let catalog = block_on(load_skill_catalog([path.as_path()], &[])).unwrap();
        let entry = &catalog.entries()[0];
        assert!(
            block_on(catalog.open(&entry.key, Access::Model, Default::default()))
                .unwrap()
                .text
                .ends_with("first")
        );
        fs::remove_file(&path).unwrap();
        symlink(replacement, &path).unwrap();
        assert!(matches!(
            block_on(catalog.open(&entry.key, Access::Model, Default::default())),
            Err(SkillLoadError::Source(_))
        ));
    }
}
