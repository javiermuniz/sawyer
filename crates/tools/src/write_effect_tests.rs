//! The two states of an error of `write` and `edit`.
//!
//! Model: `specs/agent-runtime/code_mode_calls.qnt`, the rules
//! `ErrorBeforeEffectIsKnown` and `ErrorAfterEffectIsUnknown`. The open
//! with truncate is the start of the effect.

use std::sync::Arc;

use serde_json::json;
use tempfile::tempdir;

use crate::{AgentTool, EditTool, ExecutionEnv, NativeEnv, WriteTool};

fn env(dir: &std::path::Path) -> Arc<dyn ExecutionEnv> {
    Arc::new(NativeEnv::new(dir))
}

// An error at the open is before the effect: the path is a directory, so
// the open fails, and nothing changed.
#[tokio::test]
async fn an_error_at_the_open_is_a_known_error_and_the_target_does_not_change() {
    let dir = tempdir().unwrap();
    let target = dir.path().join("target");
    std::fs::create_dir(&target).unwrap();
    std::fs::write(target.join("kept.txt"), "kept").unwrap();
    let error = WriteTool::new(env(dir.path()))
        .execute("w", json!({"path": "target", "content": "new"}), None, None)
        .await
        .expect_err("a directory cannot be opened for a write");
    assert!(!error.is_unknown(), "{error}");
    assert_eq!(
        std::fs::read_to_string(target.join("kept.txt")).unwrap(),
        "kept"
    );
}

// An error of `edit` before its write is a known error: the file does not
// exist, or the text is not in it.
#[tokio::test]
async fn an_error_of_edit_before_its_write_is_a_known_error() {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), "one two").unwrap();
    let edit = EditTool::new(env(dir.path()));
    let edits = json!([{"oldText": "three", "newText": "four"}]);
    for path in ["missing.txt", "a.txt"] {
        let error = edit
            .execute("e", json!({"path": path, "edits": edits}), None, None)
            .await
            .expect_err("the edit cannot apply");
        assert!(!error.is_unknown(), "{path}: {error}");
    }
    assert_eq!(
        std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
        "one two"
    );
}

// An error after the open: `/dev/full` opens, and each write to it fails.
// The tool does not know the content of the target, so the result is
// unknown.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn an_error_after_the_open_is_an_unknown_result() {
    let dir = tempdir().unwrap();
    let native = NativeEnv::new(dir.path());
    let error = native
        .write_file(std::path::Path::new("/dev/full"), b"content")
        .await
        .expect_err("the device takes no data");
    assert_eq!(error.kind, crate::EnvErrorKind::Incomplete, "{error}");

    let write = WriteTool::new(env(dir.path()));
    let error = write
        .execute(
            "w",
            json!({"path": "/dev/full", "content": "content"}),
            None,
            None,
        )
        .await
        .expect_err("the device takes no data");
    assert!(error.is_unknown(), "{error}");
    assert!(error.to_string().contains("/dev/full"), "{error}");

    // `edit` writes with the same function. The file has the old text, so
    // the edit applies, and its write fails after the open.
    let edit = EditTool::new(Arc::new(ReadsOneWritesFull(native)));
    let error = edit
        .execute(
            "e",
            json!({"path": "/dev/full", "edits": [{"oldText": "one", "newText": "two"}]}),
            None,
            None,
        )
        .await
        .expect_err("the device takes no data");
    assert!(error.is_unknown(), "{error}");
}

/// The native environment, with one difference: each file has the text
/// "one". Thus `edit` can read a device that gives no text.
#[cfg(target_os = "linux")]
struct ReadsOneWritesFull(NativeEnv);

#[cfg(target_os = "linux")]
#[async_trait::async_trait]
impl ExecutionEnv for ReadsOneWritesFull {
    fn cwd(&self) -> &std::path::Path {
        self.0.cwd()
    }
    async fn read_text_file(&self, _: &std::path::Path) -> Result<String, crate::EnvError> {
        Ok("one".into())
    }
    async fn write_file(
        &self,
        path: &std::path::Path,
        content: &[u8],
    ) -> Result<(), crate::EnvError> {
        self.0.write_file(path, content).await
    }
    async fn append_file(
        &self,
        path: &std::path::Path,
        content: &[u8],
    ) -> Result<(), crate::EnvError> {
        self.0.append_file(path, content).await
    }
    async fn exists(&self, path: &std::path::Path) -> Result<bool, crate::EnvError> {
        self.0.exists(path).await
    }
    async fn file_info(&self, path: &std::path::Path) -> Result<crate::FileInfo, crate::EnvError> {
        self.0.file_info(path).await
    }
    async fn list_dir(
        &self,
        path: &std::path::Path,
    ) -> Result<Vec<crate::FileInfo>, crate::EnvError> {
        self.0.list_dir(path).await
    }
    async fn create_dir_all(&self, path: &std::path::Path) -> Result<(), crate::EnvError> {
        self.0.create_dir_all(path).await
    }
    async fn remove(&self, path: &std::path::Path, recursive: bool) -> Result<(), crate::EnvError> {
        self.0.remove(path, recursive).await
    }
    async fn exec(
        &self,
        command: &str,
        options: crate::ExecOptions,
    ) -> Result<crate::ExecResult, crate::EnvError> {
        self.0.exec(command, options).await
    }
}

// The run cannot end a call of `write` or `edit` by a drop: the adapter
// drops only a tool that permits it. See `NativeTool` in `native_tool.rs`.
#[test]
fn the_adapter_cannot_drop_a_call_of_write_or_edit() {
    let dir = tempdir().unwrap();
    assert!(!WriteTool::new(env(dir.path())).abort_by_drop());
    assert!(!EditTool::new(env(dir.path())).abort_by_drop());
}

// The adapter reads the abort signal one time, before it starts a tool. A
// call of `write` or `edit` with an abort at that time changes no file, and
// its result is a known error. Model: the rule `AbortAtStartHasNoEffect`
// and the fixed run `abortAtStartTest`. Thus a `write` that the runtime
// starts after an unknown result does not change its file, if the stop of
// the run comes before the first poll of the adapter.
#[tokio::test]
async fn a_call_of_write_or_edit_with_an_abort_at_its_start_changes_no_file() {
    use futures::StreamExt;
    use sawyer_runtime_interfaces::{AbortSignal, ToolCompletion, ToolEvent, ToolInvocation};

    let dir = tempdir().unwrap();
    let path = dir.path().join("a.txt");
    std::fs::write(&path, "old").unwrap();
    let edits = json!([{"oldText": "old", "newText": "new"}]);
    let calls: [(Arc<dyn AgentTool>, serde_json::Value); 2] = [
        (
            Arc::new(WriteTool::new(env(dir.path()))),
            json!({"path": "a.txt", "content": "new"}),
        ),
        (
            Arc::new(EditTool::new(env(dir.path()))),
            json!({"path": "a.txt", "edits": edits}),
        ),
    ];
    for (tool, arguments) in calls {
        let name = tool.name().to_owned();
        let (adapter, _) =
            crate::native_tool::adapt_native_tool(tool, crate::ToolExecutionMode::Sequential);
        let signal = AbortSignal::new();
        signal.abort();
        let invocation = ToolInvocation {
            call_id: "call".into(),
            job_id: None,
            arguments,
        };
        let events = adapter
            .execute(invocation, signal)
            .collect::<Vec<_>>()
            .await;
        let known_error = matches!(
            events.as_slice(),
            [ToolEvent::Complete(ToolCompletion::Known {
                error: true,
                ..
            })]
        );
        assert!(known_error, "{name}: the call has one end, a known error");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "old", "{name}");
    }
}

// A drop of the write after its start does not split the open from the
// write: the file gets its full content. The open and the write are one
// blocking task, and a drop of the future does not stop that task.
#[tokio::test]
async fn a_dropped_write_still_writes_the_full_content() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("big.txt");
    std::fs::write(&path, "old").unwrap();
    let content = vec![b'x'; 4 * 1024 * 1024];
    let native = NativeEnv::new(dir.path());
    {
        let mut write = native.write_file(&path, &content);
        // Poll the write until the open: the old content is not there then.
        let opened = async {
            while std::fs::metadata(&path).unwrap().len() == 3 {
                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            }
        };
        // A fast write can end before the test sees the open. The test
        // holds in that case too.
        tokio::select! {
            biased;
            result = &mut write => result.unwrap(),
            () = opened => {}
        }
    }
    // The task runs to its end with no future that waits for it.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let size = std::fs::metadata(&path).unwrap().len();
        if size == content.len() as u64 {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the dropped write stopped at {size} bytes"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(std::fs::read(&path).unwrap() == content);
}
