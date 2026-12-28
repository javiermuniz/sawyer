//! JSONL session store and conversation tree.
//!
//! A session is an append-only JSONL file with a [`SessionHeader`] on line 1
//! followed by one [`SessionEntry`] per line. Entries form a tree through
//! `parent_id`, and the active branch runs from the current leaf to the root.
//! Forking moves the leaf to an earlier entry and appends from there. See
//! [`Session::move_to`]. Entries are never overwritten, so the file retains
//! every explored branch.
//!
//! Loading keeps a valid final record without a trailing newline. Only an EOF
//! parse error in an unterminated final record is recoverable. Earlier lines
//! and tree references must be valid. Loading never rewrites the source file.
//! [`Session::recover_to`] copies the valid prefix before appending.
//! Session paths require exclusive writer ownership. Native appends flush
//! before returning to recover from process interruption without promising
//! power-loss fsync durability.
//!
//! [`build_session_context`] replays one branch into a [`SessionContext`] with
//! messages and active model, thinking, and tool state.
//!
//! During replay, `compaction`, `branch_summary`, and `custom_message` entries
//! convert directly to wrapped `user` messages via
//! [`crate::compaction::entry_to_message`]. `custom`, `label`, `session_info`,
//! and `leaf` entries do not contribute messages to context.

#[cfg(test)]
use super::iso8601_from_millis;
use super::{generate_session_id, iso8601_now, short_uuid};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;

use sawyer_ai::Message;

use crate::env::{EnvError, LegacySessionEnv};

use super::{
    build_session_context, SessionContext, SessionEntry, SessionMetadata, SESSION_VERSION,
};
use sawyer_runtime_session::session::{
    header_to_metadata, leaf_id_after_entry, validate_entry, SessionHeader,
};
fn parse_header(line: &str, path: &Path) -> Result<SessionHeader, SessionError> {
    sawyer_runtime_session::session::parse_header(line, path).map_err(Into::into)
}
impl From<sawyer_runtime_session::session::ReadError> for SessionError {
    fn from(error: sawyer_runtime_session::session::ReadError) -> Self {
        match error {
            sawyer_runtime_session::session::ReadError::NotFound(id) => Self::NotFound(id),
            sawyer_runtime_session::session::ReadError::InvalidSession { path, message } => {
                Self::InvalidSession { path, message }
            }
            sawyer_runtime_session::session::ReadError::Serde(message) => Self::Serde(message),
            other => Self::Serde(other.to_string()),
        }
    }
}

/// A failure reading, parsing, or persisting a session.
#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    /// A referenced entry id does not exist in the tree.
    #[error("session entry {0} not found")]
    NotFound(String),
    /// The file is not a valid session (bad header, bad entry line, broken
    /// parent chain, …).
    #[error("invalid session file {path}: {message}")]
    InvalidSession { path: String, message: String },
    /// The underlying filesystem failed.
    #[error(transparent)]
    Env(#[from] EnvError),
    /// An entry could not be (de)serialized.
    #[error("session serialization error: {0}")]
    Serde(String),
}

impl SessionError {
    fn invalid(path: &Path, message: impl Into<String>) -> Self {
        Self::InvalidSession {
            path: path.display().to_string(),
            message: message.into(),
        }
    }
}

/// Fold a `label` entry into the label cache.
fn update_label_cache(labels: &mut HashMap<String, String>, entry: &SessionEntry) {
    if let SessionEntry::Label {
        target_id, label, ..
    } = entry
    {
        match label.as_ref().map(|l| l.trim()).filter(|l| !l.is_empty()) {
            Some(text) => {
                labels.insert(target_id.clone(), text.to_string());
            }
            None => {
                labels.remove(target_id);
            }
        }
    }
}

/// A JSONL-backed session combining append-only storage with the tree API.
///
/// Persistence runs through [`LegacySessionEnv`] so sessions work across local
/// or custom environments.
pub struct Session {
    env: Arc<dyn LegacySessionEnv>,
    path: PathBuf,
    metadata: SessionMetadata,
    /// The one copy of each entry, in append order.
    entries: Vec<SessionEntry>,
    /// Entry id to its index in `entries`.
    by_id: HashMap<String, usize>,
    labels_by_id: HashMap<String, String>,
    leaf_id: Option<String>,
    // The exact valid prefix is retained only when explicit recovery is needed.
    recovery_prefix: Option<Vec<u8>>,
    recovery_report: Option<String>,
    needs_newline: bool,
    append_failed: bool,
    writer_lease: Option<Box<dyn crate::env::SessionLease>>,
}

/// A session snapshot with no mutation or promotion API. Opening a preview
/// does not contend with a writer, and does not create a lock or recovery file.
///
/// ```compile_fail
/// async fn append(mut preview: sawyer_agent::ReadOnlySession) {
///     preview.append_session_name("not writable").await.unwrap();
/// }
/// ```
pub struct ReadOnlySession(Session);
impl std::ops::Deref for ReadOnlySession {
    type Target = Session;
    fn deref(&self) -> &Session {
        &self.0
    }
}
impl ReadOnlySession {
    pub async fn open(
        env: Arc<dyn LegacySessionEnv>,
        path: impl Into<PathBuf>,
    ) -> Result<Self, SessionError> {
        Session::load(env, path.into(), None).await.map(Self)
    }
}

impl Session {
    /// The runtime binding controller calls this at every open and branch, under
    /// its admission gate. Unknown completion (including cancellation) blocks
    /// further appends until reopen. This does not itself open the host gate.
    pub async fn sync_binding(&mut self, anchor: &Path) -> Result<(), SessionError> {
        if self.writer_lease.is_none() || self.recovery_prefix.is_some() || self.append_failed {
            return Err(SessionError::invalid(
                &self.path,
                "session binding requires a writable, recovered handle",
            ));
        }
        self.append_failed = true;
        self.env.sync_session(&self.path, anchor).await?;
        self.append_failed = false;
        Ok(())
    }
    /// Create a fresh session file at `path`, writing the header line. Any
    /// existing file at `path` is overwritten.
    pub async fn create(
        env: Arc<dyn LegacySessionEnv>,
        path: impl Into<PathBuf>,
        cwd: impl Into<String>,
        session_id: impl Into<String>,
        parent_session_path: Option<String>,
    ) -> Result<Self, SessionError> {
        let path = path.into();
        let writer_lease = env.lease_session(&path).await?;
        let header = SessionHeader {
            kind: "session".to_string(),
            version: SESSION_VERSION,
            id: session_id.into(),
            timestamp: iso8601_now(),
            cwd: cwd.into(),
            parent_session: parent_session_path,
        };
        let line =
            serde_json::to_string(&header).map_err(|e| SessionError::Serde(e.to_string()))?;
        let bytes = format!("{line}\n");
        env.write_file(&path, bytes.as_bytes()).await?;
        let metadata = header_to_metadata(&header, &path);
        Ok(Self {
            env,
            path,
            metadata,
            entries: Vec::new(),
            by_id: HashMap::new(),
            labels_by_id: HashMap::new(),
            leaf_id: None,
            recovery_prefix: None,
            recovery_report: None,
            needs_newline: false,
            append_failed: false,
            writer_lease: Some(writer_lease),
        })
    }

    /// Create a new session inside `dir` with a generated id and a timestamped
    /// `<iso>_<id>.jsonl` filename (filesystem-safe). The file path is available
    /// afterwards via [`Session::metadata`]`().path`.
    pub async fn create_in_dir(
        env: Arc<dyn LegacySessionEnv>,
        dir: impl AsRef<Path>,
        cwd: impl Into<String>,
        parent_session_path: Option<String>,
    ) -> Result<Self, SessionError> {
        Self::create_in_dir_with_id(env, dir, cwd, generate_session_id(), parent_session_path).await
    }

    /// Create a new session in `dir` with a caller-supplied session `id`.
    ///
    /// An embedding host can assign the id upfront so the session can be
    /// reopened deterministically without post-spawn discovery. The filename
    /// stays `<iso>_<id>.jsonl`.
    pub async fn create_in_dir_with_id(
        env: Arc<dyn LegacySessionEnv>,
        dir: impl AsRef<Path>,
        cwd: impl Into<String>,
        id: impl Into<String>,
        parent_session_path: Option<String>,
    ) -> Result<Self, SessionError> {
        let id = id.into();
        let safe_timestamp = iso8601_now().replace([':', '.'], "-");
        let filename = format!("{safe_timestamp}_{id}.jsonl");
        let path = dir.as_ref().join(filename);
        Self::create(env, path, cwd, id, parent_session_path).await
    }

    /// Open and rehydrate an existing session file.
    pub async fn open(
        env: Arc<dyn LegacySessionEnv>,
        path: impl Into<PathBuf>,
    ) -> Result<Self, SessionError> {
        let path = path.into();
        let lease = env.lease_session(&path).await?;
        Self::load(env, path, Some(lease)).await
    }

    async fn load(
        env: Arc<dyn LegacySessionEnv>,
        path: PathBuf,
        writer_lease: Option<Box<dyn crate::env::SessionLease>>,
    ) -> Result<Self, SessionError> {
        let content = env.read_file(&path).await?;
        let mut lines = content.split_inclusive(|b| *b == b'\n').enumerate();
        let (_, first) = lines
            .next()
            .ok_or_else(|| SessionError::invalid(&path, "missing session header"))?;
        let first = std::str::from_utf8(first)
            .map_err(|e| SessionError::invalid(&path, format!("header: {e}")))?;
        let header = parse_header(first, &path)?;
        let mut offset = first.len();
        let mut recovery_prefix = None;
        let mut recovery_report = None;
        let mut entries = Vec::new();
        let mut by_id = HashMap::new();
        let mut labels_by_id = HashMap::new();
        let mut leaf_id = None;
        for (idx, line) in lines {
            let entry: SessionEntry = match serde_json::from_slice(line) {
                Ok(entry) => entry,
                Err(e) => {
                    // Only an EOF in the final, unterminated JSON value is a
                    // torn write. Syntax/schema errors and committed lines fail.
                    if !line.ends_with(b"\n") && e.is_eof() {
                        recovery_prefix = Some(content[..offset].to_vec());
                        recovery_report = Some(format!(
                            "ignored incomplete final record at line {} ({} bytes); original preserved",
                            idx + 1, line.len()
                        ));
                        break;
                    }
                    return Err(SessionError::invalid(
                        &path,
                        format!("line {}: {e}", idx + 1),
                    ));
                }
            };
            validate_entry(&entry, &by_id).map_err(|message| {
                SessionError::invalid(&path, format!("line {}: {message}", idx + 1))
            })?;
            leaf_id = leaf_id_after_entry(&entry);
            update_label_cache(&mut labels_by_id, &entry);
            by_id.insert(entry.id().to_string(), entries.len());
            entries.push(entry);
            offset += line.len();
        }
        let needs_newline = !content.ends_with(b"\n");

        let metadata = header_to_metadata(&header, &path);
        Ok(Self {
            env,
            path,
            metadata,
            entries,
            by_id,
            labels_by_id,
            leaf_id,
            recovery_prefix,
            recovery_report,
            needs_newline,
            append_failed: false,
            writer_lease,
        })
    }

    /// Describes a torn final record recovered during loading. Opening never
    /// modifies the source; appending requires an explicit recovery destination.
    pub fn recovery_report(&self) -> Option<&str> {
        self.recovery_report.as_deref()
    }

    /// Whether a torn tail still requires a source-preserving recovery copy.
    /// recovery_report remains available for display after that copy succeeds.
    pub fn requires_recovery_copy(&self) -> bool {
        self.recovery_prefix.is_some()
    }

    /// Copy the valid prefix to a new destination and switch future appends to
    /// it. The source is preserved byte for byte. Use a unique destination;
    /// callers must exclusively own session paths (as for all session writes).
    pub async fn recover_to(
        &mut self,
        destination: impl Into<PathBuf>,
    ) -> Result<(), SessionError> {
        let destination = destination.into();
        let Some(prefix) = self.recovery_prefix.as_ref() else {
            return Err(SessionError::invalid(
                &self.path,
                "no incomplete tail to recover",
            ));
        };
        let lease = self.env.lease_session(&destination).await?;
        if self.env.exists(&destination).await? {
            return Err(SessionError::invalid(
                &destination,
                "recovery destination already exists",
            ));
        }
        self.env.write_file(&destination, prefix).await?;
        self.writer_lease = Some(lease);
        self.path = destination.clone();
        self.metadata.path = destination;
        self.needs_newline = !prefix.ends_with(b"\n");
        self.recovery_prefix = None;
        Ok(())
    }

    /// Session metadata (id, cwd, path, …).
    pub fn metadata(&self) -> &SessionMetadata {
        &self.metadata
    }

    /// The current leaf entry id, or `None` for an empty/root session.
    pub fn leaf_id(&self) -> Option<&str> {
        self.leaf_id.as_deref()
    }

    /// All entries in append order (every branch, not just the active one).
    pub fn entries(&self) -> &[SessionEntry] {
        &self.entries
    }

    /// Look up an entry by id.
    pub fn get_entry(&self, id: &str) -> Option<&SessionEntry> {
        self.by_id
            .get(id)
            .and_then(|&index| self.entries.get(index))
    }

    /// The effective label for an entry, if any.
    pub fn get_label(&self, id: &str) -> Option<&str> {
        self.labels_by_id.get(id).map(String::as_str)
    }

    /// Walk from `leaf` to the root and return the branch in root-to-leaf order.
    ///
    /// Returns an empty vector when `leaf` is `None`.
    pub fn path_to_root(&self, leaf: Option<&str>) -> Result<Vec<SessionEntry>, SessionError> {
        Ok(self.path_refs(leaf)?.into_iter().cloned().collect())
    }

    /// [`Session::path_to_root`] with no copy of the entries.
    pub fn path_refs(&self, leaf: Option<&str>) -> Result<Vec<&SessionEntry>, SessionError> {
        let Some(leaf) = leaf else {
            return Ok(Vec::new());
        };
        let mut path = Vec::new();
        let mut current = self
            .get_entry(leaf)
            .ok_or_else(|| SessionError::NotFound(leaf.to_string()))?;
        loop {
            path.push(current);
            match current.parent_id() {
                None => break,
                Some(parent_id) => {
                    current = self.get_entry(parent_id).ok_or_else(|| {
                        SessionError::invalid(&self.path, format!("entry {parent_id} not found"))
                    })?;
                }
            }
        }
        path.reverse();
        Ok(path)
    }

    /// The active branch (root → current leaf), or root → `from_id` if given.
    pub fn branch(&self, from_id: Option<&str>) -> Result<Vec<SessionEntry>, SessionError> {
        let leaf = from_id.or(self.leaf_id());
        self.path_to_root(leaf)
    }

    /// Replay the active branch into a [`SessionContext`].
    pub fn build_context(&self) -> Result<SessionContext, SessionError> {
        Ok(build_session_context(&self.path_refs(self.leaf_id())?))
    }

    /// The most recent session name, if one was set.
    pub fn session_name(&self) -> Option<&str> {
        self.entries.iter().rev().find_map(|entry| match entry {
            SessionEntry::SessionInfo { name, .. } => {
                name.as_ref().map(|n| n.trim()).filter(|n| !n.is_empty())
            }
            _ => None,
        })
    }

    /// Append a conversation message; returns the new entry id.
    pub async fn append_message(&mut self, message: Message) -> Result<String, SessionError> {
        let (id, parent_id, timestamp) = self.next_entry_fields();
        self.append_entry(SessionEntry::Message {
            id,
            parent_id,
            timestamp,
            message: Box::new(message),
        })
        .await
    }

    /// Record a thinking-level change.
    pub async fn append_thinking_level_change(
        &mut self,
        thinking_level: impl Into<String>,
    ) -> Result<String, SessionError> {
        let (id, parent_id, timestamp) = self.next_entry_fields();
        self.append_entry(SessionEntry::ThinkingLevelChange {
            id,
            parent_id,
            timestamp,
            thinking_level: thinking_level.into(),
        })
        .await
    }

    /// Record a model change.
    pub async fn append_model_change(
        &mut self,
        provider: impl Into<String>,
        model_id: impl Into<String>,
    ) -> Result<String, SessionError> {
        let (id, parent_id, timestamp) = self.next_entry_fields();
        self.append_entry(SessionEntry::ModelChange {
            id,
            parent_id,
            timestamp,
            provider: provider.into(),
            model_id: model_id.into(),
        })
        .await
    }

    /// Record a change to the set of active tools.
    pub async fn append_active_tools_change(
        &mut self,
        active_tool_names: Vec<String>,
    ) -> Result<String, SessionError> {
        let (id, parent_id, timestamp) = self.next_entry_fields();
        self.append_entry(SessionEntry::ActiveToolsChange {
            id,
            parent_id,
            timestamp,
            active_tool_names,
        })
        .await
    }

    /// Attach (or, with an empty label, clear) a label on `target_id`.
    pub async fn append_label(
        &mut self,
        target_id: impl Into<String>,
        label: Option<String>,
    ) -> Result<String, SessionError> {
        let target_id = target_id.into();
        if !self.by_id.contains_key(&target_id) {
            return Err(SessionError::NotFound(target_id));
        }
        let (id, parent_id, timestamp) = self.next_entry_fields();
        self.append_entry(SessionEntry::Label {
            id,
            parent_id,
            timestamp,
            target_id,
            label,
        })
        .await
    }

    /// Set the session name.
    pub async fn append_session_name(
        &mut self,
        name: impl Into<String>,
    ) -> Result<String, SessionError> {
        let (id, parent_id, timestamp) = self.next_entry_fields();
        self.append_entry(SessionEntry::SessionInfo {
            id,
            parent_id,
            timestamp,
            name: Some(name.into().trim().to_string()),
        })
        .await
    }

    /// Record a compaction: a summary that replaces history before
    /// `first_kept_entry_id` (see [`build_session_context`]). Produced by
    /// [`crate::compaction::compact_session`].
    pub async fn append_compaction(
        &mut self,
        summary: impl Into<String>,
        first_kept_entry_id: impl Into<String>,
        tokens_before: i64,
    ) -> Result<String, SessionError> {
        self.append_compaction_with_details(summary, first_kept_entry_id, tokens_before, None)
            .await
    }

    /// Like [`Session::append_compaction`], but also persists implementation
    /// `details` (e.g. the compacted range's read/modified file lists) on the
    /// entry, so a later compaction can carry them forward.
    pub async fn append_compaction_with_details(
        &mut self,
        summary: impl Into<String>,
        first_kept_entry_id: impl Into<String>,
        tokens_before: i64,
        details: Option<Value>,
    ) -> Result<String, SessionError> {
        let (id, parent_id, timestamp) = self.next_entry_fields();
        self.append_entry(SessionEntry::Compaction {
            id,
            parent_id,
            timestamp,
            summary: summary.into(),
            first_kept_entry_id: first_kept_entry_id.into(),
            tokens_before,
            details,
            from_hook: None,
        })
        .await
    }

    /// Move the leaf to `entry_id` (or the root when `None`) so later appends
    /// branch from that point. Use [`Session::move_to_with_summary`] to also
    /// attach a branch summary.
    pub async fn move_to(&mut self, entry_id: Option<&str>) -> Result<(), SessionError> {
        if let Some(id) = entry_id {
            if !self.by_id.contains_key(id) {
                return Err(SessionError::NotFound(id.to_string()));
            }
        }
        self.set_leaf_id(entry_id).await
    }

    /// Move the leaf to `entry_id` and record a summary of the previous branch.
    ///
    /// The summary re-enters context as a wrapped `user` message. Returns the
    /// new branch-summary entry id.
    pub async fn move_to_with_summary(
        &mut self,
        entry_id: Option<&str>,
        summary: impl Into<String>,
    ) -> Result<String, SessionError> {
        self.move_to(entry_id).await?;
        let from_id = entry_id
            .map(str::to_string)
            .unwrap_or_else(|| "root".to_string());
        let (id, parent_id, timestamp) = self.next_entry_fields();
        self.append_entry(SessionEntry::BranchSummary {
            id,
            parent_id,
            timestamp,
            from_id,
            summary: summary.into(),
            details: None,
            from_hook: None,
        })
        .await
    }

    /// Persist a `leaf` entry that records the active leaf.
    pub async fn set_leaf_id(&mut self, leaf: Option<&str>) -> Result<(), SessionError> {
        if let Some(id) = leaf {
            if !self.by_id.contains_key(id) {
                return Err(SessionError::NotFound(id.to_string()));
            }
        }
        let (id, parent_id, timestamp) = self.next_entry_fields();
        self.append_entry(SessionEntry::Leaf {
            id,
            parent_id,
            timestamp,
            target_id: leaf.map(str::to_string),
        })
        .await?;
        Ok(())
    }

    /// Base fields (`id`, `parent_id` = current leaf, `timestamp`) for a new
    /// entry.
    fn next_entry_fields(&self) -> (String, Option<String>, String) {
        (
            self.generate_entry_id(),
            self.leaf_id.clone(),
            iso8601_now(),
        )
    }

    /// Generate a fresh entry id and retry on collision.
    fn generate_entry_id(&self) -> String {
        for _ in 0..100 {
            let id = short_uuid();
            if !self.by_id.contains_key(&id) {
                return id;
            }
        }
        uuid::Uuid::now_v7().simple().to_string()
    }

    /// Append an entry: write the JSONL line, then update the in-memory index,
    /// label cache, and leaf. Returns the entry id.
    async fn append_entry(&mut self, entry: SessionEntry) -> Result<String, SessionError> {
        if self.writer_lease.is_none() {
            return Err(SessionError::invalid(&self.path, "read-only session"));
        }
        if self.recovery_prefix.is_some() || self.append_failed {
            return Err(SessionError::invalid(
                &self.path,
                "append blocked: recover to a new file or reopen after a failed write",
            ));
        }
        validate_entry(&entry, &self.by_id)
            .map_err(|message| SessionError::invalid(&self.path, message))?;
        let line = serde_json::to_string(&entry).map_err(|e| SessionError::Serde(e.to_string()))?;
        let separator = if self.needs_newline { "\n" } else { "" };
        let bytes = format!("{separator}{line}\n");
        // A failed/cancelled append may have written a partial line. Do not
        // permit another append until the file has been reopened and checked.
        self.append_failed = true;
        self.env.append_file(&self.path, bytes.as_bytes()).await?;
        self.append_failed = false;
        self.needs_newline = false;
        let id = entry.id().to_string();
        self.leaf_id = leaf_id_after_entry(&entry);
        update_label_cache(&mut self.labels_by_id, &entry);
        self.by_id.insert(id.clone(), self.entries.len());
        self.entries.push(entry);
        Ok(id)
    }
}

#[cfg(test)]
#[path = "runtime_binding_trace.rs"]
mod platform_binding_trace;

#[cfg(test)]
mod platform_tests {
    use super::*;
    use crate::env::ExecutionEnv;
    use sawyer_ai::{AssistantMessage, UserContent, UserMessage};

    fn user(text: &str) -> Message {
        Message::User(UserMessage {
            content: UserContent::Text(text.to_string()),
            timestamp: 0,
        })
    }

    #[derive(Default)]
    struct ReplaySessionEnv(std::sync::Mutex<Vec<u8>>, crate::env::MemorySessionLeases);

    #[async_trait::async_trait]
    impl crate::env::LegacySessionEnv for ReplaySessionEnv {
        async fn lease_session(
            &self,
            path: &Path,
        ) -> Result<Box<dyn crate::env::SessionLease>, EnvError> {
            self.1.acquire(path)
        }
    }

    #[async_trait::async_trait]
    impl crate::env::ExecutionEnv for ReplaySessionEnv {
        fn cwd(&self) -> &Path {
            Path::new("/replay-test")
        }
        async fn read_text_file(&self, _: &Path) -> Result<String, EnvError> {
            Ok(String::from_utf8(self.0.lock().unwrap().clone()).unwrap())
        }
        async fn write_file(&self, _: &Path, content: &[u8]) -> Result<(), EnvError> {
            *self.0.lock().unwrap() = content.to_vec();
            Ok(())
        }
        async fn append_file(&self, _: &Path, content: &[u8]) -> Result<(), EnvError> {
            self.0.lock().unwrap().extend_from_slice(content);
            Ok(())
        }
        async fn exists(&self, _: &Path) -> Result<bool, EnvError> {
            Ok(true)
        }
        async fn file_info(&self, _: &Path) -> Result<crate::env::FileInfo, EnvError> {
            unreachable!()
        }
        async fn list_dir(&self, _: &Path) -> Result<Vec<crate::env::FileInfo>, EnvError> {
            unreachable!()
        }
        async fn create_dir_all(&self, _: &Path) -> Result<(), EnvError> {
            unreachable!()
        }
        async fn remove(&self, _: &Path, _: bool) -> Result<(), EnvError> {
            unreachable!()
        }
        async fn exec(
            &self,
            _: &str,
            _: crate::env::ExecOptions,
        ) -> Result<crate::env::ExecResult, EnvError> {
            unreachable!()
        }
    }

    /// An env with no partial read gets the head from the whole read.
    #[test]
    fn read_file_head_default_cuts_the_whole_read() {
        futures::executor::block_on(async {
            let env = ReplaySessionEnv::default();
            let path = Path::new("/replay-test/f");
            env.write_file(path, b"0123456789").await.unwrap();
            assert_eq!(env.read_file_head(path, 4).await.unwrap(), b"0123");
            assert_eq!(env.read_file_head(path, 64).await.unwrap(), b"0123456789");
        });
    }

    #[test]
    fn responses_replay_survives_session_save_resume_and_compaction() {
        futures::executor::block_on(async {
            let env = Arc::new(ReplaySessionEnv::default());
            let path = PathBuf::from("/replay-test/session.jsonl");
            let message = Message::Assistant(AssistantMessage {
                api: "openai-responses".into(),
                provider: "openai".into(),
                model: "requested-model".into(),
                responses_replay: Some(Box::new(sawyer_ai::types::ResponsesReplay {
                    version: 1,
                    endpoint: "https://example.test/v1/responses".into(),
                    items: vec![
                        serde_json::json!({"type": "reasoning", "id": "rs_1", "summary": [],
                            "encrypted_content": "opaque+/=\\\"\n密文"}),
                        serde_json::json!({"type": "message", "id": "msg_1", "phase": "commentary",
                            "content": [{"type": "output_text", "text": "Reading"}]}),
                        serde_json::json!({"type": "function_call", "id": "fc_1", "call_id": "call_1",
                            "name": "read", "arguments": "{\"path\":\"a.txt\"}"}),
                        serde_json::json!({"type": "message", "phase": "final_answer", "unknown": [null, true, 42]}),
                    ],
                })),
                ..Default::default()
            });
            let mut session =
                Session::create(env.clone(), path.clone(), "/replay-test", "test", None)
                    .await
                    .unwrap();
            session.append_message(user("old")).await.unwrap();
            let kept = session.append_message(message.clone()).await.unwrap();
            drop(session);
            let mut resumed = Session::open(env.clone(), path.clone()).await.unwrap();
            assert_eq!(
                resumed.build_context().unwrap().messages,
                vec![user("old"), message.clone()]
            );
            resumed
                .append_compaction("summary", kept, 100)
                .await
                .unwrap();
            drop(resumed);
            let compacted = Session::open(env.clone(), path).await.unwrap();
            let context = compacted.build_context().unwrap();
            assert_eq!(context.messages.len(), 2);
            assert_eq!(context.messages[1], message);
            let persisted = env.read_text_file(Path::new("ignored")).await.unwrap();
            assert!(persisted.contains("responsesReplay"));
            assert_eq!(compacted.entries().len(), 3);
        });
    }

    #[test]
    fn iso8601_epoch_formats_as_expected() {
        assert_eq!(iso8601_from_millis(0), "1970-01-01T00:00:00.000Z");
        // 2021-01-01T00:00:00.000Z = 1_609_459_200_000 ms.
        assert_eq!(
            iso8601_from_millis(1_609_459_200_000),
            "2021-01-01T00:00:00.000Z"
        );
        assert_eq!(
            iso8601_from_millis(1_609_459_200_123),
            "2021-01-01T00:00:00.123Z"
        );
    }
}
