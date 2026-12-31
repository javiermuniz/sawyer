//! Render committed events without writing a second session history.
use crate::{
    compact_json,
    headless_end::{End, Reported, SAVED_BUT_NOT_STARTED},
    held_output, COMPACT_CAP_PRINT,
};
use sawyer_agent::{
    composition::{
        CompletionHandle, DisplayEvents, HeldRefusal, NestedStatus, NestedToolCall, RunEvent,
        RunStream, StartOutcome, UNKNOWN_RESULT,
    },
    native_completion::NativeRunEnd,
    AgentEvent,
};
use sawyer_ai::{AssistantMessageEvent, Message, StopReason};
use std::collections::HashSet;
use std::io::{self, Write};

/// Stop writing to a descriptor after its first write or flush error.
/// A later event can still use the other descriptor.
struct Sink<W> {
    writer: W,
    first_error: Option<io::Error>,
}

impl<W: Write> Sink<W> {
    fn emit(&mut self, f: impl FnOnce(&mut W) -> io::Result<()>) -> bool {
        if self.first_error.is_some() {
            return false;
        }
        self.first_error = f(&mut self.writer).and_then(|()| self.writer.flush()).err();
        self.first_error.is_none()
    }
}

// The draft owns the terminal until the full shell takes over. On failure,
// the caller drops the draft before this buffer, so errors print in cooked mode.
#[derive(Default)]
struct StartupDiagnostics(Vec<String>);

impl Drop for StartupDiagnostics {
    fn drop(&mut self) {
        for message in &self.0 {
            let _ = writeln!(io::stderr(), "sawyer: {message}");
        }
    }
}

pub(super) struct Output<O, E> {
    startup: Option<StartupDiagnostics>,
    json: bool,
    stdout: Sink<O>,
    stderr: Sink<E>,
    reported: Reported,
    surfaces: Option<futures::channel::mpsc::UnboundedReceiver<serde_json::Value>>,
    /// Print output: the nested calls that have the line of a call that
    /// runs.
    nested_lines: HashSet<String>,
}

impl<O: Write, E: Write> Output<O, E> {
    pub(super) fn new(json: bool, stdout: O, stderr: E) -> Self {
        Self {
            startup: None,
            json,
            stdout: Sink {
                writer: stdout,
                first_error: None,
            },
            stderr: Sink {
                writer: stderr,
                first_error: None,
            },
            reported: Reported::default(),
            surfaces: None,
            nested_lines: HashSet::new(),
        }
    }

    pub fn surface_sender(&mut self) -> futures::channel::mpsc::UnboundedSender<serde_json::Value> {
        let (tx, rx) = futures::channel::mpsc::unbounded();
        self.surfaces = Some(rx);
        tx
    }

    pub(super) fn take_surfaces(
        &mut self,
    ) -> Option<futures::channel::mpsc::UnboundedReceiver<serde_json::Value>> {
        self.surfaces.take()
    }

    fn emit_surfaces(&mut self) {
        let Some(rx) = &mut self.surfaces else { return };
        while let Ok(value) = rx.try_recv() {
            if let Some(osc) = canvas_osc(value) {
                self.stdout.emit(|w| w.write_all(osc.as_bytes()));
            }
        }
    }

    /// Finish the acknowledged run even if its output reader has gone away.
    pub(super) async fn finish_run(
        &mut self,
        outcome: &mut StartOutcome,
        children: impl std::future::Future<Output = ()>,
    ) -> End {
        match outcome {
            StartOutcome::AcceptedButNotStarted { .. } => {
                self.final_error(SAVED_BUT_NOT_STARTED);
                End::Failure(Some(SAVED_BUT_NOT_STARTED.into()))
            }
            StartOutcome::Started {
                stream, completion, ..
            } => self.finish_started(stream, completion, children).await,
        }
    }

    /// Finish a successor run started for delivered background job results.
    pub(super) async fn finish_stream(&mut self, stream: &mut RunStream) -> End {
        self.reported = Reported::default();
        let completion = stream.completion();
        self.finish_started(stream, &completion, std::future::ready(()))
            .await
    }

    async fn finish_started(
        &mut self,
        stream: &mut RunStream,
        completion: &CompletionHandle,
        children: impl std::future::Future<Output = ()>,
    ) -> End {
        while let Some(event) = stream.next_display().await {
            self.emit_surfaces();
            match event {
                RunEvent::Agent(event) => self.event(&event),
                RunEvent::Nested(call) => self.nested(&call),
            }
        }
        self.emit_surfaces();
        let status = completion.read().into();
        self.end_stream();
        children.await;
        let counters = stream.diagnostics().read();
        self.report_counters(
            counters.rejected_frames,
            counters.dispatch_mismatches,
            counters.receipt_errors,
        );
        self.finish_output(status)
    }

    fn finish_output(&mut self, status: NativeRunEnd) -> End {
        let end = self.reported.finish(status, true);
        if let End::Failure(Some(reason)) = &end {
            self.final_error(reason);
        }
        if let (Some(error), End::Success | End::TurnLimit) = (&self.stdout.first_error, &end) {
            self.stderr
                .emit(|w| writeln!(w, "sawyer: could not write to stdout: {error}"));
            return End::Failure(None);
        }
        end
    }

    fn report_counters(&mut self, rejected: usize, mismatches: usize, receipts: usize) {
        if rejected != 0 || mismatches != 0 || receipts != 0 {
            self.diagnostic(format_args!(
                "warning: this run had internal errors (rejected stream frames: {rejected}, tool dispatch mismatches: {mismatches}, tool receipt errors: {receipts})"
            ));
        }
    }

    pub(super) fn defer_diagnostics(&mut self) {
        self.startup = Some(StartupDiagnostics::default());
    }

    pub(super) fn take_diagnostics(&mut self) -> Vec<String> {
        self.startup
            .take()
            .map(|mut d| std::mem::take(&mut d.0))
            .unwrap_or_default()
    }

    pub(super) fn diagnostic(&mut self, message: std::fmt::Arguments<'_>) {
        if let Some(diagnostics) = &mut self.startup {
            diagnostics.0.push(message.to_string());
        } else {
            self.stderr.emit(|w| writeln!(w, "sawyer: {message}"));
        }
    }

    pub(super) fn pending_child_results(&mut self, count: usize) {
        match count {
            0 => {}
            1 => self.diagnostic(format_args!("this session has 1 pending subagent result. It goes to the model with this run.")),
            n => self.diagnostic(format_args!("this session has {n} pending subagent results. They go to the model with this run.")),
        }
    }

    pub(super) fn held_refusal(&mut self, refusal: &HeldRefusal) {
        if self.json {
            self.stdout.emit(|w| held_output::write_json(w, refusal));
        } else {
            self.stderr.emit(|w| held_output::write_print(w, refusal));
        }
    }

    /// Native print terminates stdout with one LF for every drained run,
    /// including failure and an empty stream. JSON already terminates each event.
    fn end_stream(&mut self) {
        if !self.json {
            self.stdout.emit(|w| w.write_all(b"\n"));
        }
    }

    pub(super) fn final_error(&mut self, text: &str) {
        if self.json {
            self.stdout.emit(|w| held_output::write_error(w, text));
        } else {
            self.diagnostic(format_args!("{text}"));
        }
    }

    /// A state of a nested call. JSON output has each state, with the id of
    /// the parent call. Print output has one line for a call that runs, and
    /// one line for a call that ends with no result. A run can show a call
    /// first when the call has its result. Such a call gets the line of a
    /// call that runs.
    pub(super) fn nested(&mut self, call: &NestedToolCall) {
        if self.json {
            self.stdout.emit(|w| {
                serde_json::to_writer(&mut *w, call)?;
                w.write_all(b"\n")
            });
            return;
        }
        let state = match call.status {
            NestedStatus::Pending | NestedStatus::Waiting => return,
            NestedStatus::Running | NestedStatus::Completed => {
                if !self.nested_lines.insert(call.tool_call_id.clone()) {
                    return;
                }
                String::new()
            }
            NestedStatus::Failed | NestedStatus::Skipped | NestedStatus::Unknown => {
                format!(": {}", call.state_text())
            }
        };
        self.stderr.emit(|w| {
            writeln!(
                w,
                "  [tool] {} {}{state}",
                call.tool_name,
                crate::modes::interactive::tool_format::call_description(&call.args)
                    .unwrap_or_else(|| compact_json(&call.args, COMPACT_CAP_PRINT)),
            )
        });
    }

    /// Call for open notices as well as run events. Only a rendered error
    /// can suppress a terminal RunFailed diagnostic.
    pub(super) fn event(&mut self, event: &AgentEvent) {
        let written = if self.json {
            self.stdout.emit(|w| {
                serde_json::to_writer(&mut *w, event)?;
                w.write_all(b"\n")
            })
        } else {
            match event {
                AgentEvent::RunBlocked { reason } => self.stderr.emit(|w| writeln!(w, "{reason}")),
                AgentEvent::RunError { error } => {
                    self.stderr.emit(|w| writeln!(w, "\n[error] {error}"))
                }
                AgentEvent::ToolRecoveryRequired {
                    tool_name, reason, ..
                } => self
                    .stderr
                    .emit(|w| writeln!(w, "\n[recovery] {tool_name}: {reason}\n{UNKNOWN_RESULT}")),
                AgentEvent::ToolExecutionStart {
                    tool_name, args, ..
                } => self.stderr.emit(|w| {
                    writeln!(
                        w,
                        "\n[tool] {tool_name} {}",
                        crate::modes::interactive::tool_format::call_description(args)
                            .unwrap_or_else(|| compact_json(args, COMPACT_CAP_PRINT))
                    )
                }),
                AgentEvent::MessageUpdate {
                    assistant_message_event,
                    ..
                } => {
                    if let AssistantMessageEvent::TextDelta { delta, .. } =
                        assistant_message_event.as_ref()
                    {
                        self.stdout.emit(|w| w.write_all(delta.as_bytes()))
                    } else {
                        false
                    }
                }
                AgentEvent::MessageEnd {
                    message: Message::Assistant(a),
                } if matches!(a.stop_reason, StopReason::Error | StopReason::Aborted) => a
                    .error_message
                    .as_deref()
                    .is_some_and(|s| self.stderr.emit(|w| writeln!(w, "\n[error] {s}"))),
                AgentEvent::AgentStart
                | AgentEvent::AgentEnd { .. }
                | AgentEvent::TurnStart
                | AgentEvent::TurnEnd { .. }
                | AgentEvent::MessageStart { .. }
                | AgentEvent::MessageEnd { .. }
                | AgentEvent::ToolExecutionUpdate { .. }
                | AgentEvent::ToolExecutionEnd { .. }
                | AgentEvent::ToolExecutionSkipped { .. }
                | AgentEvent::CompactionStart { .. }
                | AgentEvent::Compaction { .. }
                | AgentEvent::CompactionFailed { .. }
                | AgentEvent::Retry { .. }
                | AgentEvent::MaxTurns { .. }
                | AgentEvent::Truncated { .. } => false,
                _ => false,
            }
        };
        self.reported.observe(event, written);
    }
}

/// Decode the closed surface-v1 envelope received on the launch-selected face.
pub(super) fn canvas_osc(surface: serde_json::Value) -> Option<String> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Surface {
        version: u32,
        event: Canvas,
    }
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Canvas {
        kind: String,
        path: String,
        title: Option<String>,
    }
    let Surface { version, event } = serde_json::from_value(surface).ok()?;
    let path = event.path.trim();
    if version != 1 || event.kind != "canvas" || path.is_empty() {
        return None;
    }
    let mut payload = serde_json::json!({"path":path});
    if let Some(title) = event
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        payload["title"] = serde_json::json!(title);
    }
    let payload = payload.to_string().replace('\u{9c}', "\\u009c");
    Some(format!("\x1b]5379;canvas;{payload}\x1b\\"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::headless_end::End;

    #[test]
    fn canvas_emits_each_supported_envelope_once_through_the_stdout_sink() {
        let event = serde_json::json!({"kind":"canvas","path":" a\u{9c}b ","title":" "});
        let good = serde_json::json!({"version":1,"event":event});
        let mut output = Output::new(false, Vec::new(), Vec::new());
        let tx = output.surface_sender();
        for value in [
            serde_json::json!({"version":2,"event":event}),
            serde_json::json!({"version":1,"event":event,"extra":true}),
            good.clone(),
        ] {
            tx.unbounded_send(value).unwrap();
        }
        output.emit_surfaces();
        output.emit_surfaces();
        assert_eq!(
            output.stdout.writer,
            b"\x1b]5379;canvas;{\"path\":\"a\\u009cb\"}\x1b\\"
        );
        let mut broken = Output::new(true, Broken(0), Vec::new());
        let tx = broken.surface_sender();
        tx.unbounded_send(good.clone()).unwrap();
        tx.unbounded_send(good).unwrap();
        broken.emit_surfaces();
        assert_eq!(broken.stdout.writer.0, 1);
    }

    fn nested(number: usize, tool: &str, status: NestedStatus) -> NestedToolCall {
        NestedToolCall {
            parent_tool_call_id: "tc1".into(),
            tool_call_id: format!("tc1.{number}"),
            tool_name: tool.into(),
            args: serde_json::json!({ "_call_description": format!("{number}.txt") }),
            status,
            cause: (status == NestedStatus::Skipped)
                .then_some(sawyer_runtime_host::SkipCauseCode::PolicyDenied),
        }
    }

    #[test]
    fn json_output_has_each_state_of_a_nested_call_with_its_parent() {
        let mut output = Output::new(true, Vec::new(), Vec::new());
        for status in [NestedStatus::Waiting, NestedStatus::Skipped] {
            output.nested(&nested(1, "read", status));
        }
        let rows: Vec<serde_json::Value> =
            serde_json::Deserializer::from_slice(&output.stdout.writer)
                .into_iter()
                .collect::<Result<_, _>>()
                .unwrap();
        assert_eq!(rows.len(), 2);
        for (row, status) in rows.iter().zip(["waiting", "skipped"]) {
            assert_eq!(row["type"], "nested_tool_call");
            assert_eq!(row["parentToolCallId"], "tc1");
            assert_eq!(row["toolCallId"], "tc1.1");
            assert_eq!(row["toolName"], "read");
            assert_eq!(row["status"], status);
        }
        assert_eq!(rows[1]["cause"], "policy_denied");
        assert!(output.stderr.writer.is_empty());
    }

    #[test]
    fn print_output_has_one_line_for_a_nested_call_that_runs() {
        use NestedStatus::{Completed, Failed, Pending, Running, Skipped, Waiting};
        let mut output = Output::new(false, Vec::new(), Vec::new());
        // Call 1 has each state. The run shows call 2 first with its
        // result. Call 3 does not run. Call 4 runs and fails.
        for (number, status) in [
            (1, Pending),
            (1, Waiting),
            (1, Running),
            (2, Completed),
            (1, Completed),
            (3, Waiting),
            (3, Skipped),
            (4, Running),
            (4, Failed),
        ] {
            output.nested(&nested(number, "read", status));
        }
        assert!(output.stdout.writer.is_empty());
        assert_eq!(
            String::from_utf8(output.stderr.writer).unwrap(),
            "  [tool] read 1.txt\n  [tool] read 2.txt\n  [tool] read 3.txt: skipped (policy_denied)\n  \
             [tool] read 4.txt\n  [tool] read 4.txt: failed\n"
        );
    }

    #[test]
    fn compaction_start_is_a_json_event_only() {
        let event = AgentEvent::CompactionStart { overflow: true };
        let mut print = Output::new(false, Vec::new(), Vec::new());
        print.event(&event);
        assert!(print.stdout.writer.is_empty());
        assert!(print.stderr.writer.is_empty());

        let mut json = Output::new(true, Vec::new(), Vec::new());
        json.event(&event);
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&json.stdout.writer).expect("event"),
            serde_json::json!({"type": "compaction_start", "overflow": true})
        );
        assert!(json.stderr.writer.is_empty());
    }

    #[test]
    fn recovery_rendering_keeps_id_only_in_json() {
        let events = ["a", "b"].map(|id| AgentEvent::ToolRecoveryRequired {
            tool_call_id: id.into(),
            tool_name: "shell".into(),
            reason: "the previous run has no confirmed result for this call.".into(),
        });
        for json in [false, true] {
            let mut output = Output::new(json, Vec::new(), Vec::new());
            for event in &events {
                output.event(event);
            }
            let expected = if json {
                events
                    .iter()
                    .map(|ev| serde_json::to_string(ev).unwrap() + "\n")
                    .collect::<String>()
            } else {
                format!(
                    "\n[recovery] shell: the previous run has no confirmed result for this \
                     call.\n{UNKNOWN_RESULT}\n"
                )
                .repeat(2)
            };
            let (used, other) = if json {
                (output.stdout.writer, output.stderr.writer)
            } else {
                (output.stderr.writer, output.stdout.writer)
            };
            assert_eq!(used, expected.as_bytes());
            assert!(other.is_empty());
        }
    }

    #[test]
    fn print_ends_stdout_on_success_and_failure_while_json_has_only_its_events() {
        for json in [false, true] {
            for failed in [false, true] {
                let mut output = Output::new(json, Vec::new(), Vec::new());
                let error = AgentEvent::RunError {
                    error: "failure".into(),
                };
                if failed {
                    output.event(&error);
                }
                output.end_stream();
                let expected = match (json, failed) {
                    (true, true) => serde_json::to_string(&error).unwrap() + "\n",
                    (true, false) => String::new(),
                    (false, _) => String::from("\n"),
                };
                assert_eq!(output.stdout.writer, expected.as_bytes());
            }
        }
    }

    #[test]
    fn nonzero_run_diagnostics_are_written_once_to_stderr_in_each_mode() {
        for json in [false, true] {
            let mut output = Output::new(json, Vec::new(), Vec::new());
            output.report_counters(0, 0, 0);
            assert!(output.stderr.writer.is_empty());
            output.report_counters(1, 2, 3);
            assert!(output.stdout.writer.is_empty());
            assert_eq!(output.stderr.writer, b"sawyer: warning: this run had internal errors (rejected stream frames: 1, tool dispatch mismatches: 2, tool receipt errors: 3)\n");
        }
    }

    #[derive(Default)]
    struct FailsOnFlush {
        writes: usize,
        flushes: usize,
    }

    impl Write for FailsOnFlush {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.writes += 1;
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            self.flushes += 1;
            Err(io::Error::other("fixture flush failed"))
        }
    }

    #[test]
    fn first_flush_failure_overrides_turn_limit_and_preserves_run_errors() {
        for (status, expected, line) in [
            (
                NativeRunEnd::ModelRounds,
                End::Failure(None),
                "sawyer: could not write to stdout: fixture flush failed\n",
            ),
            (
                NativeRunEnd::RunFailed("provider refused".into()),
                End::Failure(Some("provider refused".into())),
                "sawyer: provider refused\n",
            ),
        ] {
            let mut output = Output::new(false, FailsOnFlush::default(), Vec::new());
            output.end_stream();
            assert!(!output
                .stdout
                .emit(|_| panic!("second write on a failed descriptor")));
            assert_eq!(output.finish_output(status), expected);
            assert_eq!(output.stderr.writer, line.as_bytes());
            assert_eq!(
                (output.stdout.writer.writes, output.stdout.writer.flushes),
                (1, 1)
            );
        }
    }

    struct Broken(usize);
    impl Write for Broken {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            self.0 += 1;
            Err(io::ErrorKind::BrokenPipe.into())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_descriptor_failure_is_reported_once_and_does_not_hide_the_run_error() {
        let mut output = Output::new(true, Broken(0), Vec::new());
        let event = AgentEvent::RunError {
            error: "one".into(),
        };
        output.event(&event);
        output.event(&event);
        assert_eq!(output.stdout.writer.0, 1);
        assert_eq!(
            output
                .reported
                .finish(NativeRunEnd::RunFailed("two".into()), true),
            End::Failure(Some("two".into()))
        );
        let mut printed = Output::new(false, Vec::new(), Broken(0));
        printed.held_refusal(&HeldRefusal::CannotSend);
        assert!(printed.stderr.first_error.is_some());
        assert!(printed.stdout.first_error.is_none());
    }
}
