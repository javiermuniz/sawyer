//! Resolve a native session choice, then transfer its only owning handle to
//! the composition. Discovery observations never authorize a new history.
use std::path::{Path, PathBuf};

#[path = "child_recovery.rs"]
mod child_recovery;
#[cfg(test)]
pub(crate) use child_recovery::reconcile as reconcile_child_reports;

use sawyer_runtime_session::{
    discovery::{self, DiscoveryError, ObservationError, Selection, Source},
    location,
    owned::{Initial, ServiceError, SessionService},
    runtime_import::Settings,
    runtime_profile::SawyerProfile,
};

use super::{
    composition::{self, Composition, OpenReport},
    native_authorization,
    native_configuration::{NativeModelSettings, NativeRunSettings},
    session,
};

/// How a run treats session persistence.
#[derive(Debug, PartialEq, Eq)]
pub enum SessionMode {
    /// No persistence (`--no-session`).
    Ephemeral,
    /// Start a fresh session in this cwd's session dir (the default).
    New,
    /// Continue the most recent session for this cwd; fresh if none (`-c`/`-r`).
    Continue,
    /// Open a specific session by file path or id prefix (`--session`).
    Open(String),
    /// Open the session with this exact id in this cwd's dir, creating it if
    /// absent (`--resume <id>`). An embedding host can mint the id once and
    /// reuse it across launches so a new task creates the session and later
    /// launches resume it.
    Resume(String),
}

#[derive(Debug, thiserror::Error)]
pub enum OpenError {
    #[error(transparent)]
    Discovery(#[from] DiscoveryError),
    #[error(transparent)]
    Session(#[from] ServiceError),
    #[error(transparent)]
    Execution(#[from] composition::Error),
}

/// Location of the one persistent image opened for this invocation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionLocation {
    pub id: String,
    /// Folder under the configured root, including subagents when selected.
    pub folder: PathBuf,
    /// Path of the canonical image in the configured storage layout.
    pub path: PathBuf,
}

pub struct OpenedSession {
    /// The checkpoint identifies the conversation even when it has no file.
    id: String,
    pub composition: Composition,
    pub recovery: OpenReport,
    pub settings: Settings,
    pub location: Option<SessionLocation>,
    /// Other entries that discovery could not read while selecting a match.
    pub observations: Vec<ObservationError>,
    /// Best-effort cleanup diagnostics of the owning open, consumed once.
    pub cleanup_diagnostics: Vec<String>,
}

impl OpenedSession {
    /// Bind a request to this conversation without changing the catalog or child settings.
    pub fn inference_settings(&self, mut settings: NativeModelSettings) -> NativeModelSettings {
        use sawyer_ai::api;
        if self.location.is_none() {
            if !matches!(
                settings.model.api.as_str(),
                api::OPENAI_RESPONSES | api::OPENAI_COMPLETIONS
            ) {
                settings.session.session_id = None;
                return settings;
            }
            // The runtime also uses the cache key for headers and WebSocket selection.
            // Temporary sessions need only the key in the request body.
            if let Some(compat) = &mut settings.model.compat {
                compat.send_session_id_header = Some(false);
                compat.send_session_affinity_headers = Some(false);
                compat.supports_responses_websocket = Some(false);
            }
        }
        settings.session.session_id = Some(self.id.clone());
        settings
    }

    /// Restore a path selected by a long-lived caller. Keep the current lease
    /// until the destination has opened and its settings have been decoded.
    /// The caller serializes session switches with prompt execution.
    pub async fn switch_path(
        &mut self,
        root: &Path,
        cwd: &Path,
        path: &Path,
        run: &NativeRunSettings,
    ) -> Result<composition::SessionHistory, OpenError> {
        let folder = PathBuf::from(location::cwd_segment(cwd));
        let selected = discovery::resolve_path(root, &folder, &cwd.join(path))?;
        if selected.source == Source::Canonical
            && self.location.as_ref().is_some_and(|current| {
                current.id == selected.identity
                    && current.path.canonicalize().ok().as_ref() == Some(&selected.path)
            })
        {
            let history = self.composition.idle_history()?;
            self.settings = self.composition.session_metadata()?.1;
            return Ok(history);
        }
        let plan = SelectedPlan::from_selection(selected, true, folder, Vec::new());
        let next = plan.open(root, cwd, run).await?;
        let history = next.composition.idle_history()?;
        *self = next;
        Ok(history)
    }

    /// Apply an explicit, nonblank name to a persistent session. The headless
    /// caller checks held-input choices before this step and admits its new
    /// prompt afterward.
    pub fn apply_name(&self, name: Option<&str>) -> Result<(), composition::NameWriteError> {
        let Some(name) = name.map(str::trim).filter(|name| !name.is_empty()) else {
            return Ok(());
        };
        if self.location.is_some() {
            self.composition.write_name_classified(name)?;
        }
        Ok(())
    }
}

enum PersistentOpen {
    Create,
    Resume { id: String, legacy: Option<PathBuf> },
    Existing { id: String, legacy: Option<PathBuf> },
    Import(PathBuf),
}

struct SelectedPlan {
    /// None is an explicitly volatile session.
    action: Option<PersistentOpen>,
    folder: PathBuf,
    observations: Vec<ObservationError>,
}

fn legacy_path(selection: Selection) -> Option<PathBuf> {
    (selection.source == Source::Legacy).then_some(selection.path)
}

impl SelectedPlan {
    fn select(
        root: &Path,
        cwd: &Path,
        mode: SessionMode,
        profile: &SawyerProfile,
    ) -> Result<Self, DiscoveryError> {
        let folder = PathBuf::from(location::cwd_segment(cwd));
        let mut observations = Vec::new();
        let action = match mode {
            SessionMode::Ephemeral => None,
            SessionMode::New => Some(PersistentOpen::Create),
            SessionMode::Resume(id) => {
                let found = discovery::select(root, &folder, profile, &id, true)?;
                observations = found.errors;
                Some(PersistentOpen::Resume {
                    id,
                    legacy: found.selection.and_then(legacy_path),
                })
            }
            SessionMode::Continue => {
                let found = discovery::newest(root, &folder, profile)?;
                observations = found.errors;
                Some(
                    found
                        .selection
                        .map_or(PersistentOpen::Create, PersistentOpen::existing),
                )
            }
            SessionMode::Open(spec) => {
                let found = discovery::resolve_spec(root, &folder, cwd, &spec, profile)?;
                return Ok(Self::from_selection(
                    found.selection,
                    found.explicit_path,
                    folder,
                    found.errors,
                ));
            }
        };
        Ok(Self {
            action,
            folder,
            observations,
        })
    }

    fn from_selection(
        selected: Selection,
        explicit_path: bool,
        current_folder: PathBuf,
        observations: Vec<ObservationError>,
    ) -> Self {
        let (action, folder) = if explicit_path && selected.source == Source::Legacy {
            // Import rechecks containment and returns the actual destination folder.
            (PersistentOpen::Import(selected.path), current_folder)
        } else {
            let folder = selected.folder.clone();
            (PersistentOpen::existing(selected), folder)
        };
        Self {
            action: Some(action),
            folder,
            observations,
        }
    }

    async fn open(
        self,
        root: &Path,
        cwd: &Path,
        run: &NativeRunSettings,
    ) -> Result<OpenedSession, OpenError> {
        self.open_with(root, run, || initial(cwd), session::generate_session_id)
            .await
    }

    async fn open_with(
        self,
        root: &Path,
        run: &NativeRunSettings,
        new_header: impl FnOnce() -> Initial,
        new_id: impl FnOnce() -> String,
    ) -> Result<OpenedSession, OpenError> {
        self.open_with_fs(
            root,
            run,
            new_header,
            new_id,
            sawyer_runtime::repository::native::NativeFs,
        )
        .await
    }

    async fn open_with_fs<F: sawyer_runtime::repository::native::FsOps>(
        self,
        root: &Path,
        run: &NativeRunSettings,
        new_header: impl FnOnce() -> Initial,
        new_id: impl FnOnce() -> String,
        fs: F,
    ) -> Result<OpenedSession, OpenError> {
        let service = SessionService::native(root.into(), self.folder.clone(), run.limits());
        let limits = run.limits();
        let revision = native_authorization::revision();
        let mut folder = self.folder;
        let (opened, folder, cleanup_diagnostics) = if let Some(action) = self.action {
            let repo = match action {
                PersistentOpen::Create => {
                    service.create_with_fs(&new_id(), &new_header(), None, fs)?
                }
                PersistentOpen::Existing { id, legacy } => {
                    service.open_existing_with_fs(&id, legacy.as_deref(), fs)?
                }
                PersistentOpen::Resume { id, legacy } => {
                    service.resume_with_fs(&id, &new_header(), legacy.as_deref(), fs)?
                }
                PersistentOpen::Import(source) => {
                    let (repo, actual_folder) =
                        service.open_explicit_legacy_with_folder_and_fs(&source, fs)?;
                    folder = actual_folder;
                    repo
                }
            };
            let diagnostics = repo.take_diagnostics().map_err(ServiceError::from)?;
            (
                Composition::open(repo, limits, revision).await?,
                Some(folder),
                diagnostics,
            )
        } else {
            let cp = service.initial_checkpoint(&new_id(), &new_header())?;
            (
                Composition::ephemeral(cp, limits, revision).await?,
                None,
                Vec::new(),
            )
        };
        let (composition, mut recovery) = opened;
        let (header, settings) = composition.session_metadata()?;
        let location = folder.map(|folder| SessionLocation {
            path: location::image_path(&root.join(&folder), &header.id),
            id: header.id.clone(),
            folder,
        });
        if let Some(location) = &location {
            let _ = child_recovery::reconcile(root, location, &composition, run)?;
            recovery.pending_child_result_count =
                composition.idle_history()?.pending_child_reports().count();
        }
        Ok(OpenedSession {
            id: header.id,
            composition,
            recovery,
            settings,
            location,
            observations: self.observations,
            cleanup_diagnostics,
        })
    }
}

impl PersistentOpen {
    fn existing(selection: Selection) -> Self {
        Self::Existing {
            id: selection.identity.clone(),
            legacy: legacy_path(selection),
        }
    }
}

fn initial(cwd: &Path) -> Initial {
    Initial {
        created_at: session::iso8601_now(),
        cwd: cwd.to_string_lossy().into_owned(),
        name: None,
        parent_id: None,
        parent_session_path: None,
        settings: Settings {
            model: None,
            thinking_level: None,
            active_tool_names: None,
        },
    }
}

/// Select using the configured root. Recheck the selected source under its
/// identity lease, then return the settled session and its startup metadata.
pub async fn open(
    root: &Path,
    cwd: &Path,
    mode: SessionMode,
    run: &NativeRunSettings,
) -> Result<OpenedSession, OpenError> {
    let profile = SawyerProfile::new(String::new(), run.limits());
    SelectedPlan::select(root, cwd, mode, &profile)?
        .open(root, cwd, run)
        .await
}

#[cfg(test)]
pub(crate) async fn open_with_fs<F: sawyer_runtime::repository::native::FsOps>(
    root: &Path,
    cwd: &Path,
    mode: SessionMode,
    run: &NativeRunSettings,
    fs: F,
) -> Result<OpenedSession, OpenError> {
    let profile = SawyerProfile::new(String::new(), run.limits());
    SelectedPlan::select(root, cwd, mode, &profile)?
        .open_with_fs(root, run, || initial(cwd), session::generate_session_id, fs)
        .await
}

/// Reserve the manager-generated child identity in the subagent folder.
pub async fn create_child(
    root: Option<&Path>,
    cwd: &Path,
    id: &str,
    parent_id: Option<&str>,
    parent_path: Option<&str>,
    parent_folder: Option<&Path>,
    run: &NativeRunSettings,
) -> Result<OpenedSession, OpenError> {
    let plan = SelectedPlan {
        action: root.map(|_| PersistentOpen::Create),
        folder: location::child_folder(
            parent_folder.unwrap_or(Path::new(&location::cwd_segment(cwd))),
        ),
        observations: Vec::new(),
    };
    plan.open_with(
        root.unwrap_or(cwd),
        run,
        || Initial {
            parent_id: parent_id.map(str::to_owned),
            parent_session_path: parent_path.map(str::to_owned),
            ..initial(cwd)
        },
        || id.to_owned(),
    )
    .await
}

/// A finished child releases its repository lease. Persistent children only
/// retain their location in the manager. Volatile children keep one image.
#[derive(Clone)]
pub enum ChildHistory {
    Stored(SessionLocation),
    Volatile(composition::SessionHistory),
}

impl ChildHistory {
    pub fn capture(session: &OpenedSession) -> Result<Self, composition::Error> {
        match &session.location {
            Some(location) => Ok(Self::Stored(location.clone())),
            None => Ok(Self::Volatile(session.composition.idle_history()?)),
        }
    }

    pub fn history(&self) -> Result<composition::SessionHistory, String> {
        match self {
            Self::Volatile(history) => Ok(history.clone()),
            Self::Stored(location) => {
                let profile = SawyerProfile::new(String::new(), Default::default());
                let view = sawyer_runtime_session::read_only::read_canonical(
                    &location.path,
                    &location.id,
                    &profile,
                )
                .map_err(|error| error.to_string())?;
                Ok(composition::SessionHistory(
                    view.checkpoint.as_arc().clone(),
                ))
            }
        }
    }

    pub async fn resume(
        &self,
        root: Option<&Path>,
        cwd: &Path,
        run: &NativeRunSettings,
    ) -> Result<OpenedSession, String> {
        match self {
            Self::Stored(location) => {
                let root = root.ok_or("missing child session root")?;
                let plan = SelectedPlan {
                    action: Some(PersistentOpen::Existing {
                        id: location.id.clone(),
                        legacy: None,
                    }),
                    folder: location.folder.clone(),
                    observations: Vec::new(),
                };
                plan.open(root, cwd, run).await.map_err(|e| e.to_string())
            }
            Self::Volatile(history) => {
                let (composition, recovery) = Composition::ephemeral(
                    (*history.0).clone(),
                    run.limits(),
                    native_authorization::revision(),
                )
                .await
                .map_err(|e| e.to_string())?;
                let (header, settings) =
                    composition.session_metadata().map_err(|e| e.to_string())?;
                Ok(OpenedSession {
                    id: header.id,
                    composition,
                    recovery,
                    settings,
                    location: None,
                    observations: Vec::new(),
                    cleanup_diagnostics: Vec::new(),
                })
            }
        }
    }
}

/// Open the exact path returned by a read-only picker. Keep the path in its
/// native OS representation and recheck it through the owning session service.
pub async fn open_path(
    root: &Path,
    cwd: &Path,
    path: &Path,
    run: &NativeRunSettings,
) -> Result<OpenedSession, OpenError> {
    let folder = PathBuf::from(location::cwd_segment(cwd));
    let selected = discovery::resolve_path(root, &folder, &cwd.join(path))?;
    SelectedPlan::from_selection(selected, true, folder, Vec::new())
        .open(root, cwd, run)
        .await
}

#[cfg(test)]
#[path = "native_session_tests.rs"]
mod platform_tests;
