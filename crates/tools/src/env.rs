//! [`ExecutionEnv`] defines the filesystem and shell capability for tools.
//!
//! Abstracting filesystem and shell calls keeps tools testable and supports
//! local, sandboxed, or remote environments. All methods return [`Result`]
//! with [`EnvError`] rather than panicking on I/O failures.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use sawyer_runtime_interfaces::AbortSignal;

/// Streaming sink for [`ExecOptions::on_data`].
///
/// Called with a snapshot of combined command output so a tool can forward
/// incremental progress. Stored as `Arc<dyn Fn>` so [`ExecOptions`] stays `Clone`.
pub type OnData = Arc<dyn Fn(&str) + Send + Sync>;

/// Kind of a filesystem object (symlinks are not followed).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileKind {
    File,
    Dir,
    Symlink,
    Other,
}

/// Metadata for one filesystem object.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileInfo {
    /// Basename of `path`.
    pub name: String,
    /// Absolute path in the execution environment (symlinks not resolved).
    pub path: PathBuf,
    pub kind: FileKind,
    /// Size in bytes.
    pub size: u64,
    /// Modification time as milliseconds since the Unix epoch.
    pub mtime_ms: i64,
}

/// Options for [`ExecutionEnv::exec`].
#[derive(Clone, Default)]
pub struct ExecOptions {
    /// Working directory (defaults to the env's cwd).
    pub cwd: Option<PathBuf>,
    /// Extra environment variables (override the inherited environment).
    pub env: Vec<(String, String)>,
    /// Timeout in seconds; the command's process group is killed and the
    /// captured partial output returned (with `timed_out` set) if it exceeds
    /// this. `None` = no timeout.
    pub timeout_secs: Option<u64>,
    /// Cooperative cancellation. Checked before spawning and raced against the
    /// running command.
    pub signal: Option<AbortSignal>,
    /// Optional streaming sink, called with the accumulated combined output as
    /// it arrives. `None` disables streaming.
    pub on_data: Option<OnData>,
    /// Signal a successful spawn before the foreground waiter can detach.
    pub on_started: Option<Arc<tokio::sync::Notify>>,
}

/// Result of a finished shell command. A non-zero `exit_code` is a normal
/// result, not an [`EnvError`]; only spawn failures are errors. A command that
/// timed out or was aborted returns its partial output with the corresponding
/// flag set (rather than an error), so callers can surface what ran.
///
/// An env may keep only the tail of a large stream. Then `stdout` or `stderr`
/// holds the last bytes the command wrote, and the matching `*_omitted_bytes`
/// field counts the earlier bytes it did not keep.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExecResult {
    pub stdout: String,
    pub stderr: String,
    /// Bytes of stdout written before the kept tail. 0 when nothing was dropped.
    pub stdout_omitted_bytes: u64,
    /// Bytes of stderr written before the kept tail. 0 when nothing was dropped.
    pub stderr_omitted_bytes: u64,
    /// Process exit code, or `None` if the process was killed by a signal.
    pub exit_code: Option<i32>,
    /// The command was killed because it exceeded `timeout_secs`.
    pub timed_out: bool,
    /// The command was killed because the abort signal fired.
    pub aborted: bool,
}

/// Classification of an [`EnvError`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnvErrorKind {
    NotFound,
    PermissionDenied,
    AlreadyExists,
    NotADirectory,
    IsADirectory,
    Timeout,
    Aborted,
    /// A write started, and it is not complete: the content of the file is
    /// not known. See [`ExecutionEnv::write_file`].
    Incomplete,
    Other,
}

/// A filesystem or shell failure.
#[derive(Clone, Debug, thiserror::Error)]
#[error("{message}")]
pub struct EnvError {
    pub kind: EnvErrorKind,
    pub message: String,
}

impl EnvError {
    pub fn new(kind: EnvErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(EnvErrorKind::NotFound, message)
    }

    pub fn other(message: impl Into<String>) -> Self {
        Self::new(EnvErrorKind::Other, message)
    }

    /// The error of a tool call for a failure of
    /// [`ExecutionEnv::write_file`]. A write that is not complete is an
    /// unknown result: the call started its effect. Each other failure is a
    /// known error: the file is as it was before the call.
    pub fn into_write_error(self) -> crate::ToolError {
        match self.kind {
            EnvErrorKind::Incomplete => crate::ToolError::unknown(self.message),
            _ => crate::ToolError::new(self.message),
        }
    }
}

/// Exclusive session writer ownership.
/// Dropping the handle releases ownership without unlinking the lock sidecar.
#[cfg(feature = "legacy-test-support")]
pub trait SessionLease: Send + Sync {}

/// Legacy JSONL session lease and durability operations.
/// Kept separate from [`ExecutionEnv`] so the core trait keeps one fixed shape.
#[cfg(feature = "legacy-test-support")]
#[async_trait]
pub trait LegacySessionEnv: ExecutionEnv {
    /// Acquire exclusive ownership of a session path before loading or writing.
    /// Hold the returned lease for the writable session lifetime.
    /// Environments without this capability must return an error.
    async fn lease_session(&self, _path: &Path) -> Result<Box<dyn SessionLease>, EnvError> {
        Err(EnvError::other(
            "environment does not support exclusive session ownership",
        ))
    }

    /// Make the session file and its directory entry durable before admitting
    /// a control whose lane derives from that file.
    /// The host declares the anchor durable, and the implementation syncs the
    /// owned directory chain under it on every call.
    async fn sync_session(&self, _path: &Path, _anchor: &Path) -> Result<(), EnvError> {
        Err(EnvError::other(
            "environment does not support durable session binding",
        ))
    }
}

/// A byte reader for a single open file. A pipe can refuse seek operations.
pub trait FileReader: tokio::io::AsyncRead + tokio::io::AsyncSeek + Send + Unpin {}
impl<T: tokio::io::AsyncRead + tokio::io::AsyncSeek + Send + Unpin> FileReader for T {}

/// Filesystem + shell environment a tool executes against.
///
/// Relative paths are resolved against [`ExecutionEnv::cwd`] by the
/// implementation. Symlinks are not followed by metadata operations.
#[async_trait]
pub trait ExecutionEnv: Send + Sync {
    /// Current working directory for relative paths.
    fn cwd(&self) -> &Path;

    /// Read a UTF-8 text file.
    async fn read_text_file(&self, path: &Path) -> Result<String, EnvError>;

    /// Read a file as raw bytes (used for images and other binary content).
    /// Defaults to the UTF-8 bytes of [`ExecutionEnv::read_text_file`]; the
    /// native env overrides this with a true binary read.
    async fn read_file(&self, path: &Path) -> Result<Vec<u8>, EnvError> {
        Ok(self.read_text_file(path).await?.into_bytes())
    }

    /// Open a sequential byte reader. Environments without streaming support use their existing binary read.
    async fn open_reader(&self, path: &Path) -> Result<Box<dyn FileReader>, EnvError> {
        Ok(Box::new(std::io::Cursor::new(self.read_file(path).await?)))
    }

    /// Read at most the first `max_bytes` bytes of a file. A caller uses it to
    /// examine a file before it reads the file whole. `grep` finds a binary
    /// file this way.
    ///
    /// The default reads the whole file and cuts it, for an environment that
    /// has no partial read. The native env overrides this with a read that
    /// stops at `max_bytes`.
    async fn read_file_head(&self, path: &Path, max_bytes: usize) -> Result<Vec<u8>, EnvError> {
        let mut bytes = self.read_file(path).await?;
        bytes.truncate(max_bytes);
        Ok(bytes)
    }

    /// Create or overwrite a file, creating parent directories.
    ///
    /// The error tells the caller if the write started. An error with the
    /// kind [`EnvErrorKind::Incomplete`] means that the old content of the
    /// file is possibly lost, and the new content is possibly not there.
    /// Each other error means that the file is as it was before the call.
    /// An implementation that cannot tell the two cases gives
    /// [`EnvErrorKind::Incomplete`] for each error after its first change.
    ///
    /// The native environment opens and writes the file in one blocking
    /// task. That task runs to its end after a drop of this future, because
    /// a task that stops after the open leaves a file with no content.
    async fn write_file(&self, path: &Path, content: &[u8]) -> Result<(), EnvError>;

    /// Create or append to a file, creating parent directories.
    async fn append_file(&self, path: &Path, content: &[u8]) -> Result<(), EnvError>;

    /// Whether `path` exists. Missing → `Ok(false)`; other failures → `Err`.
    async fn exists(&self, path: &Path) -> Result<bool, EnvError>;

    /// Metadata for `path` (symlinks not followed).
    async fn file_info(&self, path: &Path) -> Result<FileInfo, EnvError>;

    /// Direct children of a directory (symlinks not followed).
    async fn list_dir(&self, path: &Path) -> Result<Vec<FileInfo>, EnvError>;

    /// Create a directory and all missing parents.
    async fn create_dir_all(&self, path: &Path) -> Result<(), EnvError>;

    /// Remove a file or directory (`recursive` for non-empty directories).
    async fn remove(&self, path: &Path, recursive: bool) -> Result<(), EnvError>;

    /// Execute a shell command, returning its captured output.
    async fn exec(&self, command: &str, options: ExecOptions) -> Result<ExecResult, EnvError>;
}
