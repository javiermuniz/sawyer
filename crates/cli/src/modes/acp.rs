//! ACP session worker. The native runtime owns admission, durability, and tool execution.

mod active;
mod approval;
mod held;
pub(crate) mod login;
mod protocol;
pub(crate) mod server;
pub(crate) mod stdio_mcp;
use active::ActivePrompt;
use sawyer_agent::native_admission::RunControl;

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
use tokio::sync::mpsc;

use sawyer_agent::host_approval::ApprovalAnswer;
use sawyer_agent::{
    composition::{
        DisplayEvents, FollowUpPacing, NestedStatus, NestedToolCall, RunEvent, StartOutcome,
    },
    native_admission::{start_native, HeldAction},
    native_configuration::NativeModelSettings,
    native_session::OpenedSession,
    AgentEvent, CompactionSettings,
};
use sawyer_ai::{
    ImageContent, InputContent, Model, TextContent, ThinkingLevel, UserContent, UserMessage,
};
use sawyer_tools::ask_user::{AskAnswer, AskBroker, AskEvent, AskOutcome};
use sawyer_tools::native_tool::SelectedTool;

use crate::{
    headless_end::{End, Reported},
    headless_mcp::Discovery,
};
use sawyer_runtime_host::controller::SkillConfiguration;
use std::collections::HashMap;

/// Session dependencies from the CLI.
pub struct SessionOptions {
    pub jobs: sawyer_agent::JobSupervisor,
    pub job_timeout: std::time::Duration,
    pub cwd: PathBuf,
    pub setup: server::Setup,
    pub tools: Vec<SelectedTool>,
    pub system_prompt: String,
    pub models: Vec<Model>,
    pub model: Model,
    pub reasoning: Option<ThinkingLevel>,
    pub temperature: Option<f64>,
    pub max_tokens: Option<u64>,
    pub session: OpenedSession,
    pub skills: Option<SkillConfiguration>,
    pub remote: Option<Discovery>,
    /// Shared sub-agent manager. Aborted + pruned on shutdown (stdin close) so
    /// background sub-agents and their worktrees don't leak.
    pub subagent_manager: Arc<sawyer_subagents::SubagentManager>,
    /// Forms and chat replies resolve pending questions here.
    pub ask_broker: Arc<AskBroker>,
    /// Each call of these tools requires a `session/request_permission` reply.
    pub approve_tools: std::collections::BTreeSet<String>,
    /// The `/compact` prompt uses these settings without the automatic trigger.
    pub compaction_settings: CompactionSettings,
}
struct Envelope {
    id: Option<Value>,
    body: Control,
}
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Control {
    Prompt {
        #[serde(default, rename = "heldInputs")]
        held_inputs: HeldChoice,
        message: String,
        #[serde(default)]
        images: Option<Vec<ImageContent>>,
    },
    SteerCurrent {
        message: String,
        #[serde(default)]
        images: Option<Vec<ImageContent>>,
    },
    FollowUp {
        message: String,
        #[serde(default)]
        images: Option<Vec<ImageContent>>,
    },
    Abort,
    #[serde(rename_all = "camelCase")]
    SetModel {
        #[serde(default)]
        provider: Option<String>,
        model_id: String,
    },
    SetMode {
        mode: String,
    },
    SetThinkingLevel {
        level: String,
    },

    SetAutoCompaction {
        enabled: bool,
    },
    /// Drop answers after the last input and answer it again.
    /// The old answers stay in the session as a kept branch.
    Regenerate,
    /// Start a new context in the same session.
    /// The old messages stay in the session as a kept branch.
    ClearContext,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
enum HeldChoice {
    #[default]
    #[serde(skip)]
    Refuse,
    Send,
    Drop,
}

impl HeldChoice {
    fn action(self) -> HeldAction {
        match self {
            Self::Send => HeldAction::Send,
            Self::Drop => HeldAction::Drop,
            Self::Refuse => HeldAction::Refuse,
        }
    }
}

pub async fn run(opts: SessionOptions) -> ExitCode {
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    tokio::spawn(async move {
        let mut lines = tokio::io::BufReader::new(tokio::io::stdin()).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            if tx.send(line).is_err() {
                break;
            }
        }
    });

    let subagent_manager = opts.subagent_manager;

    let (approvals, approval_events) = approval::Approvals::new(opts.approve_tools);
    let ask_events = opts.ask_broker.subscribe();
    let mut session = Session {
        jobs: opts.jobs,
        job_timeout: opts.job_timeout,
        cwd: opts.cwd,
        setup: opts.setup,
        run_id: None,
        request_id: None,
        steering_ids: Vec::new(),
        callbacks: HashMap::new(),
        open_tools: Vec::new(),
        unknown_tools: Vec::new(),
        stop: "end_turn",
        mode: "agent".into(),
        title_set: opts
            .session
            .composition
            .session_metadata()
            .is_ok_and(|(h, _)| h.name.is_some()),
        questions: HashMap::new(),
        tools: opts.tools,
        system_prompt: opts.system_prompt,
        models: opts.models,
        model: opts.model,
        reasoning: opts.reasoning,
        temperature: opts.temperature,
        max_tokens: opts.max_tokens,
        skills: opts.skills,
        remote: opts.remote,
        session: opts.session,
        follow_up: FollowUpPacing::new(true),
        auto_compaction: true,
        compaction_settings: opts.compaction_settings,
        out: tokio::io::stdout(),
        out_buf: Vec::new(),
        streaming: false,
        stdin_closed: false,
        woke_group: false,
        ask_broker: opts.ask_broker,
        ask_events,
        approvals,
        approval_events,
    };

    session.ask_broker.attach_with_updates();
    // Only the connection process reads this barrier.
    println!("ready");
    if let Err(e) = session.open().await {
        let id = session.setup.id.clone();
        session.respond_err(Some(&id), "open", &e).await;
    } else {
        while !session.stdin_closed {
            let line = tokio::select! {
                line = rx.recv() => match line { Some(line) => line, None => break },
                _ = session.jobs.changed() => { let _ = session.report_jobs(false).await; continue; }
                Some(ask) = session.ask_events.recv() => { session.handle_ask_event(ask).await; continue; }
            };
            if let Some(envelope) = session.decode(&line).await {
                session.handle_idle(envelope, &mut rx).await;
            }
        }
    }
    session.ask_broker.dismiss_all();
    crate::jobs::shutdown(&session.jobs).await;
    subagent_manager.abort_all();
    subagent_manager.dispose().await;
    if let Some(discovery) = session.remote {
        discovery.close().await;
    }

    ExitCode::SUCCESS
}

struct Session<W = tokio::io::Stdout> {
    jobs: sawyer_agent::JobSupervisor,
    job_timeout: std::time::Duration,
    cwd: PathBuf,
    setup: server::Setup,
    run_id: Option<Value>,
    request_id: Option<Value>,
    steering_ids: Vec<Value>,
    callbacks: HashMap<String, protocol::Callback>,
    /// The open calls: each one has a `tool_call` and no final
    /// `tool_call_update`. The list has the id and the arguments of each
    /// call, in the order of the `tool_call` messages. A call id can name a
    /// later call after the final update, and that call gets a `tool_call`
    /// of its own.
    open_tools: Vec<(String, Value)>,
    /// The open calls of the model with an unknown result in this turn:
    /// the run gave a recovery event for each one. The end of the turn
    /// gives each one its final update, with the text of an unknown result.
    unknown_tools: Vec<String>,
    questions: HashMap<String, Value>,
    mode: String,
    title_set: bool,
    stop: &'static str,
    tools: Vec<SelectedTool>,
    system_prompt: String,
    models: Vec<Model>,
    model: Model,
    reasoning: Option<ThinkingLevel>,
    temperature: Option<f64>,
    max_tokens: Option<u64>,
    session: OpenedSession,
    skills: Option<SkillConfiguration>,
    remote: Option<Discovery>,
    follow_up: FollowUpPacing,
    /// Whether in-loop auto-compaction is enabled (set_auto_compaction).
    auto_compaction: bool,
    /// Thresholds for auto- and manual compaction.
    compaction_settings: CompactionSettings,
    out: W,
    /// Reusable line buffer for single-pass JSON serialization.
    out_buf: Vec<u8>,
    streaming: bool,
    stdin_closed: bool,
    woke_group: bool,
    /// Forms and chat replies resolve pending questions here.
    ask_broker: Arc<AskBroker>,
    /// Lifecycle events for foreground and background `ask_user` calls.
    ask_events: mpsc::UnboundedReceiver<AskEvent>,
    /// Tool calls that need a permission reply.
    approvals: approval::Approvals,
    /// Pending approval requests emitted by the host authorization policy.
    approval_events: mpsc::UnboundedReceiver<approval::Pending>,
}

impl<W: tokio::io::AsyncWrite + Unpin> Session<W> {
    async fn report_jobs(&mut self, allow_wake: bool) -> bool {
        match crate::jobs::deliver(&self.jobs, allow_wake) {
            Ok(report) => {
                for event in report.events {
                    self.host_event(json!({
                        "type": "background_job",
                        "jobId": event.id,
                        "toolName": event.tool_name,
                        "status": event.status,
                        "summary": event.summary,
                    }))
                    .await;
                }
                report.woke
            }
            Err(error) => {
                self.warn(format!("job delivery: {error}")).await;
                false
            }
        }
    }

    /// Wait for pending `GroupJoin` jobs (such as `agent` sub-agents) and wake
    /// successor turns within the active ACP prompt before returning `end_turn`.
    async fn drain_group_jobs(
        &mut self,
        rx: &mut mpsc::UnboundedReceiver<String>,
        reported: &mut Reported,
        completion: &mut sawyer_agent::composition::CompletionHandle,
    ) {
        while self.stop == "end_turn" && !self.stdin_closed {
            let allow_wake = self.jobs.has_pending_group();
            let woke = self.report_jobs(allow_wake).await || std::mem::take(&mut self.woke_group);
            if woke {
                let configuration = match self.configuration() {
                    Ok(config) => config,
                    Err(error) => {
                        self.warn(format!("session: {error}")).await;
                        break;
                    }
                };
                let session = self
                    .session
                    .composition
                    .clone()
                    .with_follow_up_pacing(self.follow_up.clone());
                match session.start_after_child(configuration) {
                    Ok(Some(sawyer_agent::composition::PendingStart::Started(mut next_stream))) => {
                        let next_completion = next_stream.completion();
                        let next_reported = self.drive(&mut next_stream, rx).await;
                        *reported = next_reported;
                        *completion = next_completion;
                        continue;
                    }
                    Ok(Some(sawyer_agent::composition::PendingStart::NotStarted(reason))) => {
                        self.warn(format!("could not resume after background job: {reason:?}"))
                            .await;
                        break;
                    }
                    Ok(None) => break,
                    Err(error) => {
                        self.warn(format!("session: {error}")).await;
                        break;
                    }
                }
            }
            if !self.jobs.has_pending_group() {
                break;
            }
            tokio::select! {
                _ = self.jobs.changed() => {}
                Some(ask) = self.ask_events.recv() => self.handle_ask_event(ask).await,
                Some(request) = self.approval_events.recv() => self.permission(request).await,
                line = rx.recv() => match line {
                    Some(line) => {
                        if let Some(Envelope { id, body }) = self.decode(&line).await {
                            match body {
                                Control::Abort => {
                                    self.cancel_callbacks();
                                    self.jobs.suppress_wakes();
                                    self.respond_ok(id.as_ref(), "abort", None).await;
                                    break;
                                }
                                other => {
                                    self.respond_err(
                                        id.as_ref(),
                                        command_name(&other),
                                        "busy: a prompt is streaming",
                                    )
                                    .await;
                                }
                            }
                        }
                    }
                    None => {
                        self.stdin_closed = true;
                        self.cancel_callbacks();
                        self.jobs.suppress_wakes();
                        break;
                    }
                },
            }
        }
    }

    async fn handle_ask_event(&mut self, event: AskEvent) {
        match event {
            AskEvent::Opened {
                id,
                tool_call_id,
                resolved,
                ..
            } => {
                if self.questions.contains_key(&id) {
                    return;
                }
                if let Ok(batch) = serde_json::to_value(&resolved) {
                    self.question(&tool_call_id, &id, &batch).await;
                }
            }
            AskEvent::Cancelled { id } => {
                self.questions.remove(&id);
                self.callbacks
                    .retain(|_, cb| !matches!(cb, protocol::Callback::Question(k) if k == &id));
            }
        }
    }

    async fn report_open(&mut self) {
        for error in std::mem::take(&mut self.session.observations) {
            self.warn(format!(
                "session: {}: {}",
                error.path.display(),
                error.problem
            ))
            .await;
        }
        for error in std::mem::take(&mut self.session.cleanup_diagnostics) {
            self.warn(format!("session: {error}")).await;
        }
        for event in std::mem::take(&mut self.session.recovery).into_recovery_events() {
            self.publish(&event).await;
        }
    }

    /// Stream events and accept live controls until the runtime releases the prompt.
    async fn run_prompt(
        &mut self,
        id: Option<Value>,
        message: String,
        images: Option<Vec<ImageContent>>,
        held: HeldAction,
        rx: &mut mpsc::UnboundedReceiver<String>,
    ) {
        match self.session.composition.preflight_held(held) {
            Ok(None) => {}
            Ok(Some(reason)) => {
                self.respond_err(id.as_ref(), "prompt", held::refusal(&reason))
                    .await;
                return;
            }
            Err(error) => {
                self.respond_err(id.as_ref(), "prompt", &error.to_string())
                    .await;
                return;
            }
        }
        let configuration = match self.configuration() {
            Ok(configuration) => configuration,
            Err(error) => {
                self.respond_err(id.as_ref(), "prompt", &error).await;
                return;
            }
        };
        let session = self
            .session
            .composition
            .clone()
            .with_follow_up_pacing(self.follow_up.clone());
        let title = (!self.title_set).then(|| {
            message
                .lines()
                .next()
                .unwrap_or_default()
                .chars()
                .take(72)
                .collect::<String>()
        });
        let outcome =
            match start_native(&session, user_message(message, images), held, configuration) {
                Ok(outcome) => outcome,
                Err(error) => {
                    self.respond_err(id.as_ref(), "prompt", &error.to_string())
                        .await;
                    return;
                }
            };
        match outcome {
            StartOutcome::AcceptedButNotStarted { .. } => {
                self.respond_err(
                    id.as_ref(),
                    "prompt",
                    crate::headless_end::SAVED_BUT_NOT_STARTED,
                )
                .await
            }
            StartOutcome::Started {
                mut stream,
                mut completion,
                ..
            } => {
                self.request_id = id;
                self.run_id = Some(json!(uuid::Uuid::new_v4().to_string()));
                let mut reported = self.drive(&mut stream, rx).await;
                if let Some(title) = title.filter(|s| !s.is_empty()) {
                    if self.session.apply_name(Some(&title)).is_ok() {
                        self.title_set = true;
                        self.update(json!({"sessionUpdate":"session_info_update","title":title}))
                            .await;
                    }
                }
                if matches!(
                    completion.read(),
                    sawyer_agent::composition::Completion::CompletedStored
                        | sawyer_agent::composition::Completion::CompletedVolatile
                ) {
                    self.drain_group_jobs(rx, &mut reported, &mut completion)
                        .await;
                }
                self.finish_turn(reported.finish(completion.read().into(), true))
                    .await;
            }
        }
    }

    /// The configuration of a new run, from the current model and tools.
    fn configuration(&self) -> Result<sawyer_runtime_host::controller::Configuration, String> {
        use sawyer_agent::native_configuration::{BUILD_LIST, CHAT_LIST};
        // The tools of the mode at the start of the run: chat mode has none.
        // Each list has its label, so the serial of a stored session
        // continues.
        let (label, tools) = if self.mode == "chat" {
            (CHAT_LIST, Vec::new())
        } else {
            (BUILD_LIST, crate::headless_setup::bind(&self.tools))
        };
        let policy = if self.approvals.active() {
            sawyer_agent::host_approval::configuration(self.approvals.tools(), self.approvals.ask())
        } else {
            sawyer_agent::native_authorization::configuration()
        };
        let tools = self
            .session
            .composition
            .fixed_tools(policy, label, tools)
            .map_err(|error| error.to_string())?;
        crate::headless_setup::live_configuration(
            &self.session,
            NativeModelSettings {
                model: self.model.clone(),
                reasoning: self.reasoning,
                temperature: self.temperature,
                max_tokens: self.max_tokens,
                session: sawyer_agent::SessionIds::default(),
                subagent_tag: None,
            },
            Arc::from(self.system_prompt.as_str()),
            tools,
            self.job_timeout,
            (self.mode != "chat").then(|| self.jobs.clone()),
            self.auto_compaction.then_some(self.compaction_settings),
            self.skills.as_ref().filter(|_| self.mode != "chat"),
        )
        .map_err(|error| error.to_string())
    }

    /// Answer the last input again. As with a prompt, the response comes after release.
    async fn run_regenerate(
        &mut self,
        id: Option<Value>,
        rx: &mut mpsc::UnboundedReceiver<String>,
    ) {
        let configuration = match self.configuration() {
            Ok(configuration) => configuration,
            Err(error) => {
                self.respond_err(id.as_ref(), "regenerate", &error).await;
                return;
            }
        };
        let settings = json!({
            "model": self.model.id,
            "provider": self.model.provider,
            "thinkingLevel": thinking_to_str(self.reasoning),
        });
        let session = self
            .session
            .composition
            .clone()
            .with_follow_up_pacing(self.follow_up.clone());
        // Do not cancel work as a side effect of a refused retry. Never admit
        // its completion into a replacement run on another branch.
        let _ = self.report_jobs(false).await;
        if self.jobs.has_pending() {
            self.respond_err(
                id.as_ref(),
                "regenerate",
                "Wait for background commands or stop them before regenerating.",
            )
            .await;
            return;
        }
        let mut stream = match session.regenerate(settings, configuration) {
            Ok(sawyer_agent::composition::PendingStart::Started(stream)) => stream,
            Ok(sawyer_agent::composition::PendingStart::NotStarted(_)) => {
                self.respond_err(
                    id.as_ref(),
                    "regenerate",
                    "the retry was saved, but the run could not start. Reopen the session to continue.",
                )
                .await;
                return;
            }
            Err(error) => {
                self.respond_err(id.as_ref(), "regenerate", &error.to_string())
                    .await;
                return;
            }
        };
        self.request_id = id;
        self.run_id = Some(json!(uuid::Uuid::new_v4().to_string()));
        let mut completion = stream.completion();
        let mut reported = self.drive(&mut stream, rx).await;
        if matches!(
            completion.read(),
            sawyer_agent::composition::Completion::CompletedStored
                | sawyer_agent::composition::Completion::CompletedVolatile
        ) {
            self.drain_group_jobs(rx, &mut reported, &mut completion)
                .await;
        }
        self.finish_turn(reported.finish(completion.read().into(), true))
            .await;
    }

    async fn drive(
        &mut self,
        prompt: &mut impl ActivePrompt,
        rx: &mut mpsc::UnboundedReceiver<String>,
    ) -> Reported {
        self.streaming = true;
        self.stop = "end_turn";
        self.woke_group = false;
        let mut reported = Reported::default();
        loop {
            tokio::select! {
                _ = self.jobs.changed() => {
                    let allow_wake = self.jobs.has_pending_group();
                    self.woke_group |= self.report_jobs(allow_wake).await;
                },
                Some(ask) = self.ask_events.recv() => self.handle_ask_event(ask).await,
                event = prompt.events().next_display() => match event {
                    Some(RunEvent::Agent(event)) => {
                        // A reader can submit its next command as soon as it sees
                        // AgentEnd. Leave that command queued until release finishes.
                        if matches!(event, AgentEvent::AgentEnd { .. }) {
                            self.streaming = false;
                        }
                        reported.observe(&event, true);
                        self.publish(&event).await;
                    }
                    Some(RunEvent::Nested(call)) => self.publish_nested(&call).await,
                    None => break,
                },
                Some(request) = self.approval_events.recv() => {
                    self.permission(request).await;
                }
                line = rx.recv(), if self.streaming && !self.stdin_closed => match line {
                    Some(line) => self.handle_during_stream(&line, prompt).await,
                    None => {
                        // A closed channel is always ready. Submit one abort and
                        // keep draining the owner to completion. No answer can
                        // come now, so no call may keep the run waiting.
                        self.stdin_closed = true;
                        self.cancel_callbacks();
                        if let Err(error) = prompt.submit(RunControl::Abort) {
                            self.warn(error).await;
                        }
                    }
                },
            }
        }
        self.streaming = false;
        reported
    }

    async fn handle_during_stream(&mut self, line: &str, prompt: &mut impl ActivePrompt) {
        if let Some(Envelope { id, body }) = self.decode(line).await {
            match body {
                Control::Prompt {
                    message, images, ..
                } => {
                    let result =
                        prompt.submit(RunControl::SteerCurrent(user_message(message, images)));
                    match result {
                        Ok(()) => self.steering_ids.extend(id),
                        Err(error) => self.respond_err(id.as_ref(), "prompt", &error).await,
                    }
                }
                Control::Abort => {
                    self.cancel_callbacks();
                    self.control_response(id.as_ref(), "abort", prompt.submit(RunControl::Abort))
                        .await;
                }
                // Steering and follow-up enqueue live during streaming.
                Control::SteerCurrent { message, images } => {
                    let result =
                        prompt.submit(RunControl::SteerCurrent(user_message(message, images)));
                    self.control_response(id.as_ref(), "steer_current", result)
                        .await;
                }
                Control::FollowUp { message, images } => {
                    let result = prompt.submit(RunControl::FollowUp(user_message(message, images)));
                    self.control_response(id.as_ref(), "follow_up", result)
                        .await;
                }
                Control::SetMode { mode } => self.set_mode(id.as_ref(), &mode).await,
                Control::SetAutoCompaction { enabled } => {
                    self.cmd_set_auto_compaction(id.as_ref(), enabled).await
                }
                other => {
                    self.respond_err(
                        id.as_ref(),
                        command_name(&other),
                        "busy: a prompt is streaming",
                    )
                    .await
                }
            }
        }
    }

    async fn control_response(
        &mut self,
        id: Option<&Value>,
        command: &str,
        result: Result<(), String>,
    ) {
        match result {
            Ok(()) => self.respond_ok(id, command, None).await,
            Err(error) => self.respond_err(id, command, &error).await,
        }
    }

    /// Dispatch a parsed command while idle.
    async fn handle_idle(&mut self, envelope: Envelope, rx: &mut mpsc::UnboundedReceiver<String>) {
        let Envelope { id, body } = envelope;
        match body {
            Control::Prompt {
                message,
                images,
                held_inputs,
            } => {
                self.run_prompt(id, message, images, held_inputs.action(), rx)
                    .await
            }
            Control::Regenerate => self.run_regenerate(id, rx).await,
            Control::ClearContext => self.cmd_clear_context(id.as_ref()).await,
            Control::SteerCurrent { .. } => {
                self.respond_err(id.as_ref(), "steer_current", "the run has ended")
                    .await;
            }
            Control::FollowUp { message, images } => {
                let result = self
                    .session
                    .composition
                    .submit_idle_control(RunControl::FollowUp(user_message(message, images)))
                    .map(|_| ())
                    .map_err(|e| e.to_string());
                self.control_response(id.as_ref(), "follow_up", result)
                    .await;
            }
            Control::Abort => {
                let result = self
                    .session
                    .composition
                    .submit_idle_control(RunControl::Abort)
                    .map(|_| ())
                    .map_err(|error| error.to_string());
                self.control_response(id.as_ref(), "abort", result).await;
            }
            Control::SetModel { provider, model_id } => {
                self.cmd_set_model(id.as_ref(), provider.as_deref(), &model_id)
                    .await
            }
            Control::SetMode { mode } => self.set_mode(id.as_ref(), &mode).await,
            Control::SetThinkingLevel { level } => {
                self.cmd_set_thinking_level(id.as_ref(), &level).await
            }

            Control::SetAutoCompaction { enabled } => {
                self.cmd_set_auto_compaction(id.as_ref(), enabled).await
            }
        }
    }

    fn cancel_callbacks(&mut self) {
        self.stop = "cancelled";
        self.approvals.refuse_all();
        self.callbacks.clear();
        self.ask_broker.dismiss_all();
        self.questions.clear();
    }

    async fn cmd_set_auto_compaction(&mut self, id: Option<&Value>, enabled: bool) {
        self.auto_compaction = enabled;
        self.respond_ok(id, "set_auto_compaction", None).await;
    }

    async fn cmd_set_model(&mut self, id: Option<&Value>, provider: Option<&str>, model_id: &str) {
        let found = self
            .models
            .iter()
            .find(|m| m.id == model_id && provider.is_none_or(|p| m.provider == p));
        match found.cloned() {
            Some(model) => {
                self.model = model.clone();
                self.persist_model_change(&model).await;
                self.respond_ok(id, "set_model", Some(json!(model))).await;
            }
            None => {
                self.respond_err(id, "set_model", &format!("model not found: {model_id}"))
                    .await
            }
        }
    }

    async fn cmd_set_thinking_level(&mut self, id: Option<&Value>, level: &str) {
        match thinking_from_str(level) {
            Ok(reasoning) => {
                self.reasoning = reasoning;
                self.persist_thinking_change(reasoning).await;
                self.respond_ok(id, "set_thinking_level", None).await;
            }
            Err(e) => self.respond_err(id, "set_thinking_level", &e).await,
        }
    }

    async fn persist_model_change(&mut self, model: &Model) {
        if let Err(e) = self
            .session
            .composition
            .write_model_change(&model.provider, &model.id)
        {
            self.warn(format!("session record failed: {e}")).await;
        }
    }

    /// Thinking-level counterpart of [`Self::persist_model_change`].
    async fn persist_thinking_change(&mut self, level: Option<ThinkingLevel>) {
        let label = thinking_to_str(level);
        if let Err(e) = self.session.composition.write_thinking_level_change(label) {
            self.warn(format!("session record failed: {e}")).await;
        }
    }

    async fn cmd_clear_context(&mut self, id: Option<&Value>) {
        if let Err(error) = self.session.composition.clear_history() {
            self.respond_err(id, "clear_context", &error.to_string())
                .await;
            return;
        }
        self.ask_broker.dismiss_all();
        self.questions.clear();
        self.callbacks.clear();
        crate::jobs::shutdown(&self.jobs).await;
        let count = match self.session.composition.idle_history() {
            Ok(history) => history.message_count(),
            Err(error) => {
                self.respond_err(id, "clear_context", &error.to_string())
                    .await;
                return;
            }
        };
        let data = json!({ "messageCount": count });
        self.respond_ok(id, "clear_context", Some(data)).await;
    }

    // --- output ---

    async fn respond_ok(&mut self, id: Option<&Value>, command: &str, data: Option<Value>) {
        if let Some(id) = id {
            let value = match command {
                "set_model" | "set_thinking_level" => {
                    json!({"configOptions":self.config_options()})
                }
                _ => data.unwrap_or_else(|| json!({})),
            };
            self.send(server::result(id, value)).await;
        }
    }
    async fn respond_err(&mut self, id: Option<&Value>, _command: &str, message: &str) {
        if let Some(id) = id {
            self.send(server::error(id, -32603, message)).await;
        }
    }
    async fn warn(&mut self, message: String) {
        self.host_event(json!({"type":"warning","message":message}))
            .await;
        self.chat(&message).await;
    }
    async fn send(&mut self, value: impl Serialize) {
        self.out_buf.clear();
        if serde_json::to_writer(&mut self.out_buf, &value).is_err() {
            return;
        }
        self.out_buf.push(b'\n');
        let _ = self.out.write_all(&self.out_buf).await;
        let _ = self.out.flush().await;
    }
}

fn command_name(command: &Control) -> &'static str {
    match command {
        Control::Prompt { .. } => "prompt",
        Control::SteerCurrent { .. } => "steer_current",
        Control::FollowUp { .. } => "follow_up",
        Control::Abort => "abort",
        Control::SetModel { .. } => "set_model",
        Control::SetMode { .. } => "set_mode",
        Control::SetThinkingLevel { .. } => "set_thinking_level",
        Control::SetAutoCompaction { .. } => "set_auto_compaction",
        Control::Regenerate => "regenerate",
        Control::ClearContext => "clear_context",
    }
}

fn thinking_to_str(level: Option<ThinkingLevel>) -> &'static str {
    match level {
        None => "off",
        Some(ThinkingLevel::Minimal) => "minimal",
        Some(ThinkingLevel::Low) => "low",
        Some(ThinkingLevel::Medium) => "medium",
        Some(ThinkingLevel::High) => "high",
        Some(ThinkingLevel::Xhigh) => "xhigh",
        Some(_) => "off",
    }
}

fn thinking_from_str(level: &str) -> Result<Option<ThinkingLevel>, String> {
    match level.trim().to_ascii_lowercase().as_str() {
        "off" => Ok(None),
        "minimal" => Ok(Some(ThinkingLevel::Minimal)),
        "low" => Ok(Some(ThinkingLevel::Low)),
        "medium" => Ok(Some(ThinkingLevel::Medium)),
        "high" => Ok(Some(ThinkingLevel::High)),
        "xhigh" => Ok(Some(ThinkingLevel::Xhigh)),
        other => Err(format!("unknown thinking level: {other}")),
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Build a user message from text plus optional image attachments: a bare
/// string when there are no images, else a text+image block list.
fn user_message(text: String, images: Option<Vec<ImageContent>>) -> UserMessage {
    let images = images.unwrap_or_default();
    let content = if images.is_empty() {
        UserContent::Text(text)
    } else {
        let mut blocks: Vec<InputContent> = Vec::new();
        if !text.is_empty() {
            blocks.push(InputContent::Text(TextContent {
                text,
                ..Default::default()
            }));
        }
        for image in images {
            blocks.push(InputContent::Image(image));
        }
        UserContent::Blocks(blocks)
    };
    UserMessage {
        content,
        timestamp: now_ms(),
    }
}
