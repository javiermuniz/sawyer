//! [`NativeEnv`] implements [`ExecutionEnv`] on the local filesystem and shell
//! using `tokio::fs` and `tokio::process`.
//!
//! On Unix, `exec` runs through `bash` when available and falls back to `sh`.
//! On Windows, `exec` runs through `cmd /D /S /C`.
//! Combined output streams to [`ExecOptions::on_data`] as it arrives.
//! On timeout or abort, the whole process tree is terminated (`kill(-pgid)` on
//! Unix, `taskkill /T` on Windows) and partial output is returned with the
//! matching flag set.
//!
//! `exec` keeps a bounded tail of each stream while the command runs (see
//! [`CAPTURE_TAIL_BYTES`]) and reports how many earlier bytes were dropped.

use std::collections::{BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, UNIX_EPOCH};

use async_trait::async_trait;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tokio::sync::Notify;
use tokio::task::JoinHandle;

use crate::{
    EnvError, EnvErrorKind, ExecOptions, ExecResult, ExecutionEnv, FileInfo, FileKind, OnData,
};

use crate::truncate::format_size;

/// Read chunk size for draining the child's pipes.
const READ_BUF: usize = 64 * 1024;
/// Cap on the bytes of each stream (stdout, stderr) that `exec` keeps while the
/// command runs. Earlier bytes are dropped as new bytes arrive, so one command
/// holds at most 2 × this in memory however much it writes. The result reports
/// the dropped bytes in `ExecResult::{stdout,stderr}_omitted_bytes`. 1 MiB is
/// far above the 50 KiB the bash tool shows, and leaves room for callers that
/// parse the output (git plumbing, the RPC `bash` command).
const CAPTURE_TAIL_BYTES: usize = 1024 * 1024;
/// Cap on the bytes of each stream decoded for each streaming snapshot (the
/// tail is what a UI shows), so streaming stays O(output) rather than
/// O(output²).
const SNAPSHOT_TAIL_BYTES: usize = 64 * 1024;
/// Minimum spacing between streaming `on_data` callbacks.
const UPDATE_THROTTLE: Duration = Duration::from_millis(100);
/// Idle grace period after child exit before stopping stdout/stderr drains.
///
/// A backgrounded descendant can inherit the pipes and keep them open without
/// sending EOF. Re-arming this timer on every chunk preserves flushing output
/// without blocking forever on an idle orphan.
const EXIT_STDIO_GRACE: Duration = Duration::from_millis(100);

// Each CLI run has its own process. Worktree agents and helpers in that
// process share the exclusions. Store names only, never their values.
static TOOL_ENV: Mutex<Option<BTreeSet<String>>> = Mutex::new(None);

/// Enable filtering inside a run. The ACP supervisor and codebench must
/// pass credentials to Sawyer itself before the run starts.
pub fn enable_tool_env_filter() {
    lock(&TOOL_ENV).get_or_insert_with(BTreeSet::new);
}

pub use exclude_tool_env as exclude_mcp_env;

/// Exclude a credential variable from all subsequent tools in this run.
pub fn exclude_tool_env(name: &str) {
    lock(&TOOL_ENV)
        .get_or_insert_with(BTreeSet::new)
        .insert(name.to_owned());
}

fn filter_tool_env(command: &mut std::process::Command, active: Option<&str>, shell: bool) {
    if let Some(name) = active {
        command.env_remove(name);
    }
    let names = lock(&TOOL_ENV);
    if !shell && active.is_none() && names.is_none() {
        return;
    }
    for name in [
        "OPENAI_API_KEY",
        "OPENROUTER_API_KEY",
        "ANTHROPIC_API_KEY",
        "XAI_API_KEY",
    ] {
        command.env_remove(name);
    }
    if let Ok(name) = std::env::var("SAWYER_MCP_TOKEN_ENV") {
        if !name.is_empty() && !name.contains('=') {
            command.env_remove(name);
        }
    }
    if let Some(names) = names.as_ref() {
        for name in names {
            command.env_remove(name);
        }
    }
}

/// Build a helper process with the same credential exclusion as the shell tool.
pub fn subprocess_command(
    program: impl AsRef<std::ffi::OsStr>,
    excluded_env: Option<&str>,
) -> std::process::Command {
    let mut command = std::process::Command::new(program);
    filter_tool_env(&mut command, excluded_env, false);
    command
}

/// Filesystem + shell backed by the local machine.
pub struct NativeEnv {
    excluded_env: Option<String>,
    cwd: PathBuf,
}

impl NativeEnv {
    /// Create an env rooted at `cwd`.
    pub fn new(cwd: impl Into<PathBuf>) -> Self {
        Self {
            cwd: cwd.into(),
            excluded_env: None,
        }
    }

    /// Keep a provider credential out of processes launched through this environment.
    pub fn without_env(mut self, name: Option<&str>) -> Self {
        self.excluded_env = name.map(str::to_owned);
        self
    }

    /// Create an env rooted at the process's current directory.
    pub fn current_dir() -> std::io::Result<Self> {
        Ok(Self::new(std::env::current_dir()?))
    }

    fn resolve(&self, path: &Path) -> PathBuf {
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.cwd.join(path)
        }
    }
}

#[cfg(feature = "legacy-test-support")]
struct NativeSessionLease(std::fs::File);
#[cfg(feature = "legacy-test-support")]
impl crate::env::SessionLease for NativeSessionLease {}
#[cfg(feature = "legacy-test-support")]
impl Drop for NativeSessionLease {
    fn drop(&mut self) {
        // Explicit unlock also releases a lock temporarily inherited by a
        // child between fork and exec. Never unlink the stable sidecar.
        let _ = self.0.unlock();
    }
}

fn map_io(error: std::io::Error) -> EnvError {
    use std::io::ErrorKind;
    let kind = match error.kind() {
        ErrorKind::NotFound => EnvErrorKind::NotFound,
        ErrorKind::PermissionDenied => EnvErrorKind::PermissionDenied,
        ErrorKind::AlreadyExists => EnvErrorKind::AlreadyExists,
        _ => EnvErrorKind::Other,
    };
    EnvError::new(kind, error.to_string())
}

/// Replace the content of the file `path`.
///
/// The open with truncate is the start of the effect. An error at the open
/// leaves the file as it was. An error after the open leaves a file whose
/// content is not known: the kind of that error is
/// [`EnvErrorKind::Incomplete`].
fn write_whole(path: &Path, content: &[u8]) -> Result<(), EnvError> {
    use std::io::Write;
    // The effect starts here. This write is not atomic: the file is empty
    // between the open and the write.
    let mut file = std::fs::File::create(path).map_err(map_io)?;
    file.write_all(content).map_err(|error| {
        EnvError::new(
            EnvErrorKind::Incomplete,
            format!(
                "the write to {} started and did not complete: {error}. \
                 The content of the file is not known.",
                path.display()
            ),
        )
    })
}

fn file_info_from(path: PathBuf, meta: &std::fs::Metadata) -> FileInfo {
    let file_type = meta.file_type();
    let kind = if file_type.is_symlink() {
        FileKind::Symlink
    } else if file_type.is_dir() {
        FileKind::Dir
    } else if file_type.is_file() {
        FileKind::File
    } else {
        FileKind::Other
    };
    let name = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mtime_ms = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    FileInfo {
        name,
        path,
        kind,
        size: meta.len(),
        mtime_ms,
    }
}

/// Lock a mutex, recovering the guard if a holder panicked (we never leave the
/// data in a torn state, so a poisoned lock is still usable).
fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The tail of one output stream, kept within a fixed byte cap. Bytes past the
/// cap are dropped from the front as new bytes arrive, so a command that writes
/// gigabytes holds at most `cap` bytes in memory. `omitted` counts the dropped
/// bytes so the result can report them.
struct TailBuffer {
    buf: VecDeque<u8>,
    cap: usize,
    omitted: u64,
}

impl TailBuffer {
    fn new(cap: usize) -> Self {
        Self {
            buf: VecDeque::new(),
            cap,
            omitted: 0,
        }
    }

    fn push(&mut self, chunk: &[u8]) {
        if chunk.len() >= self.cap {
            // The chunk alone fills the cap: keep only its last `cap` bytes.
            let skip = chunk.len() - self.cap;
            self.omitted += (self.buf.len() + skip) as u64;
            self.buf.clear();
            self.buf.extend(&chunk[skip..]);
            return;
        }
        let overflow = (self.buf.len() + chunk.len()).saturating_sub(self.cap);
        self.buf.drain(..overflow);
        self.omitted += overflow as u64;
        self.buf.extend(chunk);
    }

    /// The last `max` kept bytes, and how many bytes the stream wrote before
    /// them (the dropped bytes plus the kept bytes before the window).
    fn tail(&self, max: usize) -> (Vec<u8>, u64) {
        let start = self.buf.len().saturating_sub(max);
        let bytes: Vec<u8> = self.buf.range(start..).copied().collect();
        (bytes, self.omitted + start as u64)
    }
}

/// Lossily decode a byte window of a stream.
///
/// If the window does not start at the stream start (`cut_head`), the leading
/// UTF-8 continuation bytes of a split character are skipped. If `partial_end`
/// is set, an incomplete character at the end (a read that split it) is held
/// back. Both avoid a U+FFFD that the command never wrote. Returns the text and
/// the count of bytes skipped at the head.
fn decode_window(bytes: &[u8], cut_head: bool, partial_end: bool) -> (String, usize) {
    let mut start = 0;
    if cut_head {
        while start < bytes.len().min(3) && (bytes[start] & 0b1100_0000) == 0b1000_0000 {
            start += 1;
        }
    }
    let mut body = &bytes[start..];
    if partial_end {
        if let Err(e) = std::str::from_utf8(body) {
            if e.error_len().is_none() {
                body = &body[..e.valid_up_to()];
            }
        }
    }
    (String::from_utf8_lossy(body).into_owned(), start)
}

/// The marker line a progress snapshot puts ahead of a stream it shows only
/// the tail of.
fn omitted_marker(stream: &str, omitted: u64) -> String {
    format!(
        "[{} of earlier {stream} omitted]\n",
        format_size(usize::try_from(omitted).unwrap_or(usize::MAX))
    )
}

/// Shared buffers and emit throttle timestamp guarded by one mutex.
struct StreamState {
    out: TailBuffer,
    err: TailBuffer,
    last_emit: Instant,
}

/// Captures a child's stdout and stderr in bounded [`TailBuffer`]s and forwards
/// throttled snapshots of the combined output to an optional [`OnData`] sink.
struct OutputStreamer {
    state: Mutex<StreamState>,
    on_data: Option<OnData>,
    /// Pulsed on every chunk appended so [`drain_after_exit`] resets its idle timer.
    activity: Notify,
}

/// The decoded output of one stream: the kept tail and the bytes before it.
struct StreamOutput {
    text: String,
    omitted_bytes: u64,
}

fn decode_tail((bytes, before): (Vec<u8>, u64), partial_end: bool) -> StreamOutput {
    let (text, skipped) = decode_window(&bytes, before > 0, partial_end);
    StreamOutput {
        text,
        omitted_bytes: before + skipped as u64,
    }
}

/// Format combined stdout and stderr tail snapshots outside the mutex.
fn format_snapshot(out: (Vec<u8>, u64), err: (Vec<u8>, u64)) -> String {
    let out = decode_tail(out, true);
    let err = decode_tail(err, true);
    let mut s = String::new();
    if out.omitted_bytes > 0 {
        s.push_str(&omitted_marker("stdout", out.omitted_bytes));
    }
    s.push_str(&out.text);
    if !err.text.is_empty() || err.omitted_bytes > 0 {
        if !s.is_empty() && !s.ends_with('\n') {
            s.push('\n');
        }
        if err.omitted_bytes > 0 {
            s.push_str(&omitted_marker("stderr", err.omitted_bytes));
        }
        s.push_str(&err.text);
    }
    s
}

impl OutputStreamer {
    fn new(on_data: Option<OnData>) -> Self {
        Self::with_cap(on_data, CAPTURE_TAIL_BYTES)
    }

    fn with_cap(on_data: Option<OnData>, cap: usize) -> Self {
        // Bias the first emit so it can fire immediately.
        let primed = Instant::now()
            .checked_sub(UPDATE_THROTTLE)
            .unwrap_or_else(Instant::now);
        Self {
            state: Mutex::new(StreamState {
                out: TailBuffer::new(cap),
                err: TailBuffer::new(cap),
                last_emit: primed,
            }),
            on_data,
            activity: Notify::new(),
        }
    }

    fn append(&self, is_err: bool, chunk: &[u8]) {
        let raw_snapshot = {
            let mut state = lock(&self.state);
            if is_err {
                state.err.push(chunk);
            } else {
                state.out.push(chunk);
            }
            if self.on_data.is_some() && state.last_emit.elapsed() >= UPDATE_THROTTLE {
                state.last_emit = Instant::now();
                Some((
                    state.out.tail(SNAPSHOT_TAIL_BYTES),
                    state.err.tail(SNAPSHOT_TAIL_BYTES),
                ))
            } else {
                None
            }
        };
        self.activity.notify_one();
        if let (Some(cb), Some((out, err))) = (&self.on_data, raw_snapshot) {
            cb(&format_snapshot(out, err));
        }
    }

    fn maybe_emit(&self, force: bool) {
        let Some(cb) = &self.on_data else {
            return;
        };
        let (out, err) = {
            let mut state = lock(&self.state);
            if !force && state.last_emit.elapsed() < UPDATE_THROTTLE {
                return;
            }
            state.last_emit = Instant::now();
            (
                state.out.tail(SNAPSHOT_TAIL_BYTES),
                state.err.tail(SNAPSHOT_TAIL_BYTES),
            )
        };
        cb(&format_snapshot(out, err));
    }

    /// Return a combined tail snapshot of stdout and stderr, decoded outside the mutex.
    #[cfg(test)]
    fn snapshot(&self) -> String {
        let (out, err) = {
            let state = lock(&self.state);
            (
                state.out.tail(SNAPSHOT_TAIL_BYTES),
                state.err.tail(SNAPSHOT_TAIL_BYTES),
            )
        };
        format_snapshot(out, err)
    }

    /// Return the kept stdout and stderr tails, decoded outside the mutex.
    fn parts(&self) -> (StreamOutput, StreamOutput) {
        let (out, err) = {
            let state = lock(&self.state);
            (state.out.tail(usize::MAX), state.err.tail(usize::MAX))
        };
        (decode_tail(out, false), decode_tail(err, false))
    }
}

/// Drain a child pipe into the streamer until EOF (or a read error).
async fn pump<R: AsyncRead + Unpin>(mut reader: R, is_err: bool, streamer: Arc<OutputStreamer>) {
    let mut buf = [0u8; READ_BUF];
    loop {
        match reader.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => streamer.append(is_err, &buf[..n]),
        }
    }
}

/// Wait for stdout and stderr pumps after child exit without blocking on pipes
/// held open by a detached descendant.
///
/// A short-lived shell can exit while a backgrounded daemon or GUI still holds
/// the inherited pipe open. Waiting for EOF unconditionally would hang `exec`
/// after the timeout and abort arms stop running. Instead, wait for EOF with
/// an idle grace timer that resets on every chunk. Active descendants flush
/// their output without truncation, and idle orphans release once the pipes
/// stay quiet for [`EXIT_STDIO_GRACE`]. Abort the pumps to free the file
/// descriptors without killing the detached descendant.
async fn drain_after_exit(
    out_task: Option<JoinHandle<()>>,
    err_task: Option<JoinHandle<()>>,
    activity: &Notify,
) {
    let pumps: Vec<JoinHandle<()>> = [out_task, err_task].into_iter().flatten().collect();
    if pumps.is_empty() {
        return;
    }
    // Owned handles so the idle branch can stop the pumps without first awaiting
    // them (they'd be moved into `drain` below).
    let aborts: Vec<_> = pumps.iter().map(JoinHandle::abort_handle).collect();
    let drain = async {
        for t in pumps {
            let _ = t.await;
        }
    };
    tokio::pin!(drain);
    loop {
        tokio::select! {
            biased;
            // Common case: both pipes reached EOF (the child and every fd it
            // shared are gone). Return with the full output.
            _ = &mut drain => return,
            // Output is still arriving past exit — loop to re-arm the grace window.
            _ = activity.notified() => {}
            // The pipes have sat idle since exit: a detached descendant is holding
            // them open. Stop reading and return the output captured so far.
            _ = tokio::time::sleep(EXIT_STDIO_GRACE) => {
                for a in &aborts {
                    a.abort();
                }
                // Let the aborted pumps unwind so they release the pipe read ends.
                let _ = (&mut drain).await;
                return;
            }
        }
    }
}

/// Pick the shell to run commands through: `bash` when present, else `sh`.
/// (Windows execs through `cmd /D /C` instead — see `exec`.)
#[cfg(not(windows))]
fn preferred_shell() -> String {
    for candidate in [
        "/bin/bash",
        "/usr/bin/bash",
        "/usr/local/bin/bash",
        "/opt/homebrew/bin/bash",
    ] {
        if Path::new(candidate).exists() {
            return candidate.to_string();
        }
    }
    "sh".to_string()
}

/// Validate a child PID before signaling its process group.
///
/// Rejects `0` (the caller's process group), `1` (all user processes), and
/// values that do not fit in `libc::pid_t`.
#[cfg(unix)]
fn process_group_id(pid: Option<u32>) -> Option<libc::pid_t> {
    let pgid = libc::pid_t::try_from(pid?).ok()?;
    (pgid > 1).then_some(pgid)
}

/// Kill the child process group (the child is its own group leader, so PGID
/// equals PID).
#[cfg(unix)]
fn kill_process_group(pid: Option<u32>, _excluded_env: Option<&str>) {
    if let Some(pgid) = process_group_id(pid) {
        // SAFETY: `kill` takes no pointers and is async-signal-safe. `pgid > 1`
        // prevents signaling group 0 or all user processes (-1).
        unsafe {
            libc::kill(-pgid, libc::SIGKILL);
        }
    }
}

/// Windows: `cmd` runs the real command as *its* child, so killing only the
/// direct child (`child.start_kill()`) orphans the actual workload — a hung
/// build or server keeps running and keeps the stdout pipe open. `taskkill /T`
/// terminates the whole tree rooted at the pid. (A Job Object with
/// kill-on-close is the faithful analogue if per-descendant control ever
/// matters — same note as telemetry's session attribution.)
#[cfg(windows)]
fn kill_process_group(pid: Option<u32>, _excluded_env: Option<&str>) {
    if let Some(pid) = pid {
        // Fire-and-forget: on a stale/invalid pid taskkill just errors out.
        let _ = subprocess_command("taskkill", _excluded_env)
            .args(["/T", "/F", "/PID", &pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
}

#[cfg(not(any(unix, windows)))]
fn kill_process_group(_pid: Option<u32>, _excluded_env: Option<&str>) {}

/// While the shell is running, dropping its execution future must also stop
/// the workload it launched. A shell that exits normally may deliberately
/// leave a background program running.
struct RunningProcessGroup<'a> {
    pid: Option<u32>,
    excluded_env: Option<&'a str>,
}

impl RunningProcessGroup<'_> {
    fn terminate(&mut self) {
        kill_process_group(self.pid.take(), self.excluded_env);
    }
}

impl Drop for RunningProcessGroup<'_> {
    fn drop(&mut self) {
        self.terminate();
    }
}

#[cfg(feature = "legacy-test-support")]
#[async_trait]
impl crate::env::LegacySessionEnv for NativeEnv {
    async fn sync_session(&self, path: &Path, anchor: &Path) -> Result<(), EnvError> {
        let path = self.resolve(path);
        let anchor = self.resolve(anchor);
        tokio::task::spawn_blocking(move || {
            use sawyer_runtime::durable_file::{self, Directory};
            let concrete_anchor = std::fs::canonicalize(&anchor).map_err(map_io)?;
            let concrete_file = std::fs::canonicalize(&path).map_err(map_io)?;
            if !concrete_file.starts_with(&concrete_anchor) {
                return Err(EnvError::other("session file leaves its durability anchor"));
            }
            let parent = path
                .parent()
                .ok_or_else(|| EnvError::other("session has no parent"))?;
            let relative = parent
                .strip_prefix(&anchor)
                .or_else(|_| parent.strip_prefix(&concrete_anchor))
                .map_err(|_| EnvError::other("session spelling leaves its durability anchor"))?;
            let spelling = Directory::prepare(&concrete_anchor, relative).map_err(map_io)?;
            spelling.sync().map_err(map_io)?;
            let target_parent = concrete_file
                .parent()
                .ok_or_else(|| EnvError::other("session has no parent"))?;
            if target_parent != spelling.path() {
                let target = Directory::prepare(
                    &concrete_anchor,
                    target_parent
                        .strip_prefix(&concrete_anchor)
                        .map_err(|e| EnvError::other(e.to_string()))?,
                )
                .map_err(map_io)?;
                target.sync().map_err(map_io)?;
            }
            durable_file::sync_file_and_name(&concrete_file).map_err(map_io)
        })
        .await
        .map_err(|error| EnvError::other(error.to_string()))?
    }

    async fn lease_session(
        &self,
        path: &Path,
    ) -> Result<Box<dyn crate::env::SessionLease>, EnvError> {
        let path = self.resolve(path);
        tokio::task::spawn_blocking(move || {
            // Normalize directory aliases before choosing the stable sidecar.
            let path = if path.exists() {
                std::fs::canonicalize(&path).map_err(map_io)?
            } else {
                let parent = path
                    .parent()
                    .ok_or_else(|| EnvError::other("session has no parent"))?;
                std::fs::create_dir_all(parent).map_err(map_io)?;
                std::fs::canonicalize(parent).map_err(map_io)?.join(
                    path.file_name()
                        .ok_or_else(|| EnvError::other("session has no name"))?,
                )
            };
            let mut lock = path.as_os_str().to_os_string();
            lock.push(".owner.lock");
            let file = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(PathBuf::from(lock))
                .map_err(map_io)?;
            file.try_lock().map_err(|e| match e {
                std::fs::TryLockError::WouldBlock => {
                    EnvError::other("session is open in another process")
                }
                std::fs::TryLockError::Error(e) => map_io(e),
            })?;
            Ok(Box::new(NativeSessionLease(file)) as Box<dyn crate::env::SessionLease>)
        })
        .await
        .map_err(|e| EnvError::other(e.to_string()))?
    }
}

#[async_trait]
impl ExecutionEnv for NativeEnv {
    fn cwd(&self) -> &Path {
        &self.cwd
    }

    async fn read_text_file(&self, path: &Path) -> Result<String, EnvError> {
        tokio::fs::read_to_string(self.resolve(path))
            .await
            .map_err(map_io)
    }

    async fn read_file(&self, path: &Path) -> Result<Vec<u8>, EnvError> {
        tokio::fs::read(self.resolve(path)).await.map_err(map_io)
    }

    async fn open_reader(&self, path: &Path) -> Result<Box<dyn crate::env::FileReader>, EnvError> {
        Ok(Box::new(
            tokio::fs::File::open(self.resolve(path))
                .await
                .map_err(map_io)?,
        ))
    }

    async fn read_file_head(&self, path: &Path, max_bytes: usize) -> Result<Vec<u8>, EnvError> {
        let abs = self.resolve(path);
        // One blocking task for the open and the read. `tokio::fs::File`
        // would use one task for each.
        tokio::task::spawn_blocking(move || {
            use std::io::Read;
            let mut head = Vec::new();
            std::fs::File::open(abs)?
                .take(max_bytes as u64)
                .read_to_end(&mut head)?;
            Ok::<_, std::io::Error>(head)
        })
        .await
        .map_err(|e| EnvError::other(format!("read task failed: {e}")))?
        .map_err(map_io)
    }

    async fn write_file(&self, path: &Path, content: &[u8]) -> Result<(), EnvError> {
        let abs = self.resolve(path);
        if let Some(parent) = abs.parent() {
            if !parent.as_os_str().is_empty() {
                tokio::fs::create_dir_all(parent).await.map_err(map_io)?;
            }
        }
        let content = content.to_vec();
        // One blocking task for the open and the write. A drop of this
        // future does not stop the task. Thus a drop cannot leave a file
        // that was opened and not written.
        tokio::task::spawn_blocking(move || write_whole(&abs, &content))
            .await
            .unwrap_or_else(|error| {
                Err(EnvError::new(
                    EnvErrorKind::Incomplete,
                    format!("the write task stopped before its end: {error}"),
                ))
            })
    }

    async fn append_file(&self, path: &Path, content: &[u8]) -> Result<(), EnvError> {
        use tokio::io::AsyncWriteExt;
        let abs = self.resolve(path);
        if let Some(parent) = abs.parent() {
            if !parent.as_os_str().is_empty() {
                tokio::fs::create_dir_all(parent).await.map_err(map_io)?;
            }
        }
        let mut file = tokio::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&abs)
            .await
            .map_err(map_io)?;
        file.write_all(content).await.map_err(map_io)?;
        file.flush().await.map_err(map_io)
    }

    async fn exists(&self, path: &Path) -> Result<bool, EnvError> {
        tokio::fs::try_exists(self.resolve(path))
            .await
            .map_err(map_io)
    }

    async fn file_info(&self, path: &Path) -> Result<FileInfo, EnvError> {
        let abs = self.resolve(path);
        let meta = tokio::fs::symlink_metadata(&abs).await.map_err(map_io)?;
        Ok(file_info_from(abs, &meta))
    }

    async fn list_dir(&self, path: &Path) -> Result<Vec<FileInfo>, EnvError> {
        let abs = self.resolve(path);
        let mut reader = tokio::fs::read_dir(&abs).await.map_err(map_io)?;
        let mut entries = Vec::new();
        while let Some(entry) = reader.next_entry().await.map_err(map_io)? {
            let entry_path = entry.path();
            let meta = tokio::fs::symlink_metadata(&entry_path)
                .await
                .map_err(map_io)?;
            entries.push(file_info_from(entry_path, &meta));
        }
        Ok(entries)
    }

    async fn create_dir_all(&self, path: &Path) -> Result<(), EnvError> {
        tokio::fs::create_dir_all(self.resolve(path))
            .await
            .map_err(map_io)
    }

    async fn remove(&self, path: &Path, recursive: bool) -> Result<(), EnvError> {
        let abs = self.resolve(path);
        let meta = tokio::fs::symlink_metadata(&abs).await.map_err(map_io)?;
        if meta.is_dir() {
            if recursive {
                tokio::fs::remove_dir_all(&abs).await.map_err(map_io)
            } else {
                tokio::fs::remove_dir(&abs).await.map_err(map_io)
            }
        } else {
            tokio::fs::remove_file(&abs).await.map_err(map_io)
        }
    }

    async fn exec(&self, command: &str, options: ExecOptions) -> Result<ExecResult, EnvError> {
        if options.signal.as_ref().is_some_and(|s| s.aborted()) {
            return Err(EnvError::new(EnvErrorKind::Aborted, "Operation aborted"));
        }

        let cwd = options.cwd.clone().unwrap_or_else(|| self.cwd.clone());
        // Windows: /D skips the registry AutoRun (e.g. a user's doskey setup) —
        // a plain `cmd /C` runs it first and its output leaks into OUR captured
        // stdout, corrupting anything parsed from it (git worktree/status
        // plumbing saw phantom output on such machines). The command text must
        // go through `raw_arg`: `.arg()` re-quotes MSVCRT-style, which cmd does
        // not parse — embedded quotes reach the program literally.
        #[cfg(windows)]
        let mut cmd = {
            use std::os::windows::process::CommandExt as _;
            let mut c = std::process::Command::new("cmd");
            // /S + wrapping the command in one outer quote pair forces cmd's
            // deterministic "strip exactly the first and last quote" rule.
            // Without /S, a command *starting* with a quoted path and
            // containing any further quote (a routine agent emission, e.g.
            // `"C:\dir with space\tool.exe" /Q "arg"`) loses its outer quotes
            // and cmd executes `C:\dir`. Same incantation Node's child_process
            // uses for shell:true on Windows.
            c.raw_arg("/D /S /C");
            c.raw_arg(format!("\"{command}\""));
            Command::from(c)
        };
        #[cfg(not(windows))]
        let mut cmd = {
            let mut c = Command::new(preferred_shell());
            c.arg("-c").arg(command);
            c
        };
        cmd.current_dir(&cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        // Detach the child into its own session with `setsid` so PGID == PID.
        // This prevents a launched GUI from seizing the controlling terminal
        // while letting timeout/abort kill the whole group via `kill(-PID)`.
        // Plain `process_group(0)` leaves the child in our session.
        #[cfg(unix)]
        // SAFETY: `setsid` takes no arguments, touches no shared process state,
        // and is async-signal-safe — the only constraints on a post-`fork`,
        // pre-`exec` hook. A new child is never already a group leader, so the
        // call cannot fail with EPERM here.
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        for (key, value) in &options.env {
            cmd.env(key, value);
        }

        filter_tool_env(cmd.as_std_mut(), self.excluded_env.as_deref(), true);
        let mut child = cmd
            .spawn()
            .map_err(|e| EnvError::other(format!("failed to spawn command: {e}")))?;
        let mut group = RunningProcessGroup {
            pid: child.id(),
            excluded_env: self.excluded_env.as_deref(),
        };

        if let Some(started) = &options.on_started {
            started.notify_one();
        }
        let streamer = Arc::new(OutputStreamer::new(options.on_data.clone()));
        let out_task = child
            .stdout
            .take()
            .map(|s| tokio::spawn(pump(s, false, streamer.clone())));
        let err_task = child
            .stderr
            .take()
            .map(|s| tokio::spawn(pump(s, true, streamer.clone())));

        let deadline = options
            .timeout_secs
            .filter(|s| *s > 0)
            .map(|s| tokio::time::Instant::now() + Duration::from_secs(s));
        let signal = options.signal.clone();
        let mut timed_out = false;
        let mut aborted = false;

        let status = loop {
            tokio::select! {
                biased;
                result = child.wait() => break result.map_err(map_io)?,
                _ = async {
                    match deadline {
                        Some(d) => tokio::time::sleep_until(d).await,
                        None => std::future::pending::<()>().await,
                    }
                }, if !timed_out && !aborted => {
                    timed_out = true;
                    group.terminate();
                    let _ = child.start_kill();
                }
                _ = async {
                    match &signal {
                        Some(s) => s.wait().await,
                        None => std::future::pending::<()>().await,
                    }
                }, if !timed_out && !aborted => {
                    aborted = true;
                    group.terminate();
                    let _ = child.start_kill();
                }
            }
        };

        group.pid = None;
        // The child has exited (on its own, or because we killed its group).
        // Drain what's still buffered in the pipes, but never block on an EOF a
        // detached descendant may withhold forever (see `drain_after_exit`).
        drain_after_exit(out_task, err_task, &streamer.activity).await;
        streamer.maybe_emit(true);
        let (stdout, stderr) = streamer.parts();

        Ok(ExecResult {
            stdout: stdout.text,
            stderr: stderr.text,
            stdout_omitted_bytes: stdout.omitted_bytes,
            stderr_omitted_bytes: stderr.omitted_bytes,
            exit_code: status.code(),
            timed_out,
            aborted,
        })
    }
}

#[cfg(all(test, unix))]
mod platform_tests {
    use super::*;
    use crate::ExecOptions;

    #[tokio::test]
    async fn run_filter_covers_new_helpers_and_worktrees() {
        let name = "SAWYER_TEST_CUSTOM_PROVIDER_KEY";
        exclude_tool_env(name);
        let helper = subprocess_command("git", None);
        assert!(helper
            .get_envs()
            .any(|(key, value)| key == name && value.is_none()));
        let dir = tempfile::tempdir().unwrap();
        let env = NativeEnv::new(dir.path());
        let mut opts = ExecOptions::default();
        opts.env.push((name.into(), "override".into()));
        let result = env
            .exec("test -z \"${SAWYER_TEST_CUSTOM_PROVIDER_KEY+x}\"", opts)
            .await
            .unwrap();
        assert_eq!(result.exit_code, Some(0));
    }

    #[tokio::test]
    async fn excluded_environment_name_wins_over_exec_options() {
        let dir = tempfile::tempdir().unwrap();
        let env = NativeEnv::new(dir.path()).without_env(Some("SAWYER_TEST_REMOVED"));
        let mut opts = ExecOptions::default();
        opts.env
            .push(("SAWYER_TEST_REMOVED".into(), "override".into()));
        let result = env
            .exec("test -z \"${SAWYER_TEST_REMOVED+x}\"", opts)
            .await
            .unwrap();
        assert_eq!(result.exit_code, Some(0));
    }

    /// Verify that [`NativeEnv::exec`] places the child in its own session via
    /// `setsid`. Plain `process_group(0)` would leave the child in our session,
    /// where a launched GUI could seize the controlling terminal and wedge the
    /// interactive input reader.
    // (The enclosing mod is `cfg(all(test, unix))` — every test here pins
    // unix session/process-group semantics; Windows exec coverage lives in
    // the un-gated BashTool tests in tests.rs.)
    #[tokio::test]
    async fn exec_detaches_child_into_its_own_session() {
        let dir = tempfile::tempdir().unwrap();
        let pidfile = dir.path().join("child.pid");
        let env = NativeEnv::new(dir.path());

        // The shell records its own PID, then lingers so the parent can read its
        // session id while it's still alive. `timeout_secs` is a backstop in case
        // the explicit kill below is somehow missed.
        let cmd = format!("echo $$ > {}; sleep 5", pidfile.display());
        let opts = ExecOptions {
            timeout_secs: Some(20),
            ..Default::default()
        };
        let task = tokio::spawn(async move { env.exec(&cmd, opts).await });

        // Wait (bounded) for the child to publish its PID.
        let mut child_pid = None;
        for _ in 0..200 {
            if let Ok(pid) = std::fs::read_to_string(&pidfile)
                .map_err(|_| ())
                .and_then(|s| s.trim().parse::<i32>().map_err(|_| ()))
            {
                child_pid = Some(pid);
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let child_pid = child_pid.expect("child never wrote its pid");

        // SAFETY: `getsid` takes no pointers; reading a same-user process's
        // session id is permitted on Linux and macOS.
        let (child_sid, my_sid) = unsafe { (libc::getsid(child_pid), libc::getsid(0)) };

        // SAFETY: reap the lingering child's whole group (it leads its own group,
        // pgid == pid after setsid) so the spawned task completes promptly.
        unsafe {
            libc::kill(-child_pid, libc::SIGKILL);
        }
        let _ = task.await;

        assert_eq!(
            child_sid, child_pid,
            "child must be its own session leader (setsid ran)"
        );
        assert_ne!(
            child_sid, my_sid,
            "child must not share the parent's session"
        );
    }

    /// Verify that a backgrounded descendant holding inherited stdout/stderr
    /// pipes does not hang `exec`. The foreground shell exits immediately while
    /// the descendant keeps the write end open. The idle-grace drain must
    /// release `exec` promptly with the foreground output intact while leaving
    /// the descendant running.
    #[tokio::test]
    async fn exec_returns_when_detached_descendant_holds_pipe_open() {
        let dir = tempfile::tempdir().unwrap();
        let pidfile = dir.path().join("daemon.pid");
        let env = NativeEnv::new(dir.path());

        // Background a `sleep` that inherits (and keeps open) the shell's stdout
        // pipe, record its PID, print a marker, then let the shell exit 0. With
        // no timeout set, only the post-exit drain can release us.
        let cmd = format!("sleep 30 & echo $! > {}; echo ready", pidfile.display());

        // With the fix, `exec` returns ~one grace window after the shell exits.
        // Without it, it would block for the full 30s `sleep`; the 5s cap turns
        // that regression into a test failure instead of a hang.
        let result = tokio::time::timeout(
            Duration::from_secs(5),
            env.exec(&cmd, ExecOptions::default()),
        )
        .await
        .expect("exec hung: a detached descendant kept the pipe open (the dev-daemon wedge)")
        .expect("exec returned an error");

        // Reap the lingering background `sleep` (its own group leader after the
        // shell's setsid; pgid == pid).
        if let Ok(pid) = std::fs::read_to_string(&pidfile)
            .map_err(|_| ())
            .and_then(|s| s.trim().parse::<i32>().map_err(|_| ()))
        {
            // SAFETY: `kill` takes no pointers; signaling a stale group is a
            // harmless error we ignore.
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
            }
        }

        assert!(
            result.stdout.contains("ready"),
            "foreground output must survive the early drain, got {:?}",
            result.stdout
        );
        assert_eq!(result.exit_code, Some(0), "the foreground shell exits 0");
        assert!(!result.timed_out, "no timeout was set");
        assert!(!result.aborted, "no abort was signaled");
    }

    /// A real command that writes megabytes to both streams: the result keeps
    /// at most the cap of each, ends with the last lines, and counts the rest.
    #[tokio::test]
    async fn exec_bounds_large_stdout_and_stderr() {
        let dir = tempfile::tempdir().unwrap();
        let env = NativeEnv::new(dir.path());
        let size = 3 * CAPTURE_TAIL_BYTES;
        let command = format!(
            "(yes out | head -c {size}) & (yes err | head -c {size} >&2); wait; \
             echo END; echo ERREND >&2"
        );
        let snapshots = Arc::new(Mutex::new(Vec::<usize>::new()));
        let sink = snapshots.clone();
        let result = env
            .exec(
                &command,
                ExecOptions {
                    on_data: Some(Arc::new(move |s: &str| lock(&sink).push(s.len()))),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(result.exit_code, Some(0));
        assert_eq!(result.stdout.len(), CAPTURE_TAIL_BYTES);
        assert_eq!(result.stderr.len(), CAPTURE_TAIL_BYTES);
        assert!(result.stdout.ends_with("out\nEND\n"));
        assert!(result.stderr.ends_with("ERREND\n"));
        let total = (size + "END\n".len()) as u64;
        assert_eq!(
            result.stdout_omitted_bytes + result.stdout.len() as u64,
            total
        );
        let total = (size + "ERREND\n".len()) as u64;
        assert_eq!(
            result.stderr_omitted_bytes + result.stderr.len() as u64,
            total
        );
        let snapshots = lock(&snapshots);
        assert!(!snapshots.is_empty());
        assert!(snapshots
            .iter()
            .all(|n| *n <= 2 * SNAPSHOT_TAIL_BYTES + 200));
    }

    #[test]
    fn kill_process_group_rejects_zero_one_and_overflow() {
        assert_eq!(process_group_id(None), None);
        assert_eq!(process_group_id(Some(0)), None);
        assert_eq!(process_group_id(Some(1)), None);
        assert_eq!(process_group_id(Some(u32::MAX)), None);
        assert_eq!(process_group_id(Some(2)), Some(2));
        // These calls must do nothing instead of signaling group 0 or all user processes.
        kill_process_group(None, None);
        kill_process_group(Some(0), None);
        kill_process_group(Some(1), None);
        kill_process_group(Some(u32::MAX), None);
    }
}

#[cfg(test)]
mod platform_capture_tests {
    use std::sync::Mutex as StdMutex;

    use super::*;

    /// Every snapshot a streamer emitted, in order.
    fn recording_sink() -> (OnData, Arc<StdMutex<Vec<String>>>) {
        let seen = Arc::new(StdMutex::new(Vec::new()));
        let sink = seen.clone();
        let on_data: OnData = Arc::new(move |s: &str| sink.lock().unwrap().push(s.to_string()));
        (on_data, seen)
    }

    fn kept_lens(streamer: &OutputStreamer) -> (usize, usize) {
        let state = lock(&streamer.state);
        (state.out.buf.len(), state.err.buf.len())
    }

    #[test]
    fn tail_buffer_stays_within_cap_and_counts_dropped_bytes() {
        let cap = 1000;
        let mut tail = TailBuffer::new(cap);
        let mut written = Vec::new();
        // Chunks below, at, and above the cap, so every arm of `push` runs.
        for (i, size) in [1, 999, 1000, 1001, 5000, 7, 0, 333]
            .iter()
            .cycle()
            .take(200)
            .enumerate()
        {
            let chunk: Vec<u8> = (0..*size).map(|j| ((i + j) % 251) as u8).collect();
            tail.push(&chunk);
            written.extend_from_slice(&chunk);
            assert!(
                tail.buf.len() <= cap,
                "kept {} bytes over a {cap} cap",
                tail.buf.len()
            );
            assert!(tail.buf.capacity() <= 2 * cap.next_power_of_two());
            assert_eq!(tail.omitted + tail.buf.len() as u64, written.len() as u64);
        }
        let (bytes, before) = tail.tail(usize::MAX);
        assert_eq!(bytes, written[written.len() - cap..]);
        assert_eq!(before, (written.len() - cap) as u64);
    }

    #[test]
    fn short_output_is_kept_whole_with_no_omission() {
        let streamer = OutputStreamer::new(None);
        streamer.append(false, b"hello\n");
        streamer.append(true, b"warn\n");
        let (out, err) = streamer.parts();
        assert_eq!(out.text, "hello\n");
        assert_eq!(err.text, "warn\n");
        assert_eq!((out.omitted_bytes, err.omitted_bytes), (0, 0));
        assert_eq!(streamer.snapshot(), "hello\nwarn\n");
    }

    /// Interleaved stdout and stderr far past the cap: each stream keeps its own
    /// bounded tail, the counts add up, and every progress snapshot is bounded
    /// and names the omitted output.
    #[test]
    fn mixed_streams_keep_bounded_tails_and_bounded_snapshots() {
        let cap = 4096;
        let (on_data, seen) = recording_sink();
        let streamer = OutputStreamer::with_cap(Some(on_data), cap);
        let (mut out_total, mut err_total) = (0u64, 0u64);
        for i in 0..2000 {
            let line = format!("out line {i}\n");
            streamer.append(false, line.as_bytes());
            out_total += line.len() as u64;
            if i % 3 == 0 {
                let line = format!("err line {i}\n");
                streamer.append(true, line.as_bytes());
                err_total += line.len() as u64;
            }
            let (out_len, err_len) = kept_lens(&streamer);
            assert!(out_len <= cap);
            assert!(err_len <= cap);
            if i % 500 == 0 {
                streamer.maybe_emit(true);
            }
        }
        streamer.maybe_emit(true);

        let (out, err) = streamer.parts();
        assert!(out.text.len() <= cap && err.text.len() <= cap);
        assert!(out.text.ends_with("out line 1999\n"));
        assert!(err.text.ends_with("err line 1998\n"));
        assert_eq!(out.omitted_bytes + out.text.len() as u64, out_total);
        assert_eq!(err.omitted_bytes + err.text.len() as u64, err_total);

        let seen = seen.lock().unwrap();
        assert!(
            seen.len() >= 2,
            "expected forced snapshots, got {}",
            seen.len()
        );
        for snap in seen.iter() {
            assert!(
                snap.len() <= 2 * cap + 200,
                "snapshot of {} bytes",
                snap.len()
            );
        }
        let last = seen.last().unwrap();
        let out_marker = omitted_marker("stdout", out.omitted_bytes);
        let err_marker = omitted_marker("stderr", err.omitted_bytes);
        assert!(last.starts_with(&out_marker), "{last:.120}");
        assert!(last.contains(&format!("out line 1999\n{err_marker}")));
        assert!(last.ends_with("err line 1998\n"));
    }

    /// The pump path itself: a reader that yields far more than the cap leaves
    /// the stored buffer at the cap.
    #[tokio::test]
    async fn pump_of_a_huge_stream_stores_only_the_cap() {
        let total: u64 = 32 * 1024 * 1024;
        let cap = 64 * 1024;
        let streamer = Arc::new(OutputStreamer::with_cap(None, cap));
        let reader = tokio::io::repeat(b'x').take(total);
        pump(reader, true, streamer.clone()).await;
        assert_eq!(kept_lens(&streamer).1, cap);
        assert!(lock(&streamer.state).err.buf.capacity() <= 2 * cap);
        let (out, err) = streamer.parts();
        assert!(out.text.is_empty());
        assert_eq!(err.text.len(), cap);
        assert_eq!(err.omitted_bytes, total - cap as u64);
    }

    /// A cut that lands inside a multi-byte character, and a read that splits
    /// one, never put a U+FFFD the command did not write into the text.
    #[test]
    fn utf8_cuts_and_split_reads_decode_cleanly() {
        // "é" is 2 bytes and "€" is 3, so a 1001-byte cap splits a character.
        let cap = 1001;
        let streamer = OutputStreamer::with_cap(None, cap);
        for _ in 0..500 {
            streamer.append(false, "é€".as_bytes());
        }
        let (out, _) = streamer.parts();
        assert!(!out.text.contains('\u{FFFD}'), "{:?}", &out.text[..8]);
        assert!(out.text.ends_with("é€"));
        assert_eq!(out.omitted_bytes + out.text.len() as u64, 500 * 5);

        // A read that ends inside "€": the snapshot holds the partial byte
        // back, then shows the character once the rest arrives.
        let streamer = OutputStreamer::new(None);
        let euro = "€".as_bytes();
        streamer.append(false, b"cost: ");
        streamer.append(false, &euro[..2]);
        assert_eq!(streamer.snapshot(), "cost: ");
        streamer.append(false, &euro[2..]);
        assert_eq!(streamer.snapshot(), "cost: €");

        // Bytes that are not UTF-8 at all still decode lossily.
        let (text, skipped) = decode_window(&[0x80, 0x80, 0x80, 0x80, b'a'], true, false);
        assert_eq!(skipped, 3);
        assert_eq!(text, "\u{FFFD}a");
    }
}
