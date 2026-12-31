//! Effect-free assembly of selected native settings for the shared controller.
//! Selection, admission, validation and scheduling remain with their owners.
use std::{collections::BTreeMap, sync::Arc, time::Duration};

use sawyer_ai::{
    AbortSignal, ApiProvider, AssistantMessage, Model, SimpleStreamOptions, StreamOptions,
    ThinkingLevel,
};
use sawyer_runtime::protocol::Limits;
use sawyer_runtime_host::controller::{
    Clock, Configuration, ContextConfiguration, Delay, FailureKind, JobSupervisor,
    ModelConfiguration, SkillConfiguration, SummaryPrompts, ToolConfiguration, ToolList,
    ToolListError, ToolLists, ToolRegistration, TruncatedCalls, DEFAULT_SYNC_GRACE,
};

use crate::{native_authorization::Policy, CompactionSettings, SessionIds, ToolExecutionMode};

/// A tool of a run, with its execution mode, async behavior, and delivery policy.
pub type BoundTool = ToolRegistration;

/// The labels of the tool lists of a session, in its policy revision. Each
/// mode of the binary that opens a stored session gives its list a label.
/// Thus the serial of the stored policy revision continues from one process
/// to the next, and no revision of a session names two lists.
///
/// The list with the full tools: build mode of the terminal, print mode,
/// agent mode of ACP, and a child.
pub const BUILD_LIST: &str = "build";
/// The read-only view of plan mode.
pub const PLAN_LIST: &str = "plan";
/// The list of chat mode of ACP: it has no tool.
pub const CHAT_LIST: &str = "chat";

/// The tool lists of a session, with the policy that decides each call. The
/// policy revision of the session names the policy and the list, so the two
/// stay together. A copy has the same lists: a caller keeps one to change
/// the list of a live run with `Composition::change_tool_list`.
#[derive(Clone)]
pub struct NativeTools {
    pub(crate) lists: ToolLists,
    pub(crate) policy: Arc<Policy>,
}

impl NativeTools {
    /// One list that does not change, with the native policy. The list has
    /// no label, so this is for a session with no stored list: a fixture. A
    /// mode of the binary uses [`Composition::fixed_tools`].
    ///
    /// [`Composition::fixed_tools`]: crate::composition::Composition::fixed_tools
    pub fn fixed(tools: Vec<BoundTool>) -> Result<Self, ToolListError> {
        Self::fixed_with(crate::native_authorization::configuration(), tools)
    }

    /// A run with no tool, with the native policy.
    pub fn none() -> Self {
        Self::fixed(Vec::new()).expect("a list with no tool is a valid list")
    }

    /// One list that does not change, with `policy`. The policy revision of
    /// the session is the revision of the policy.
    pub fn fixed_with(policy: Policy, tools: Vec<BoundTool>) -> Result<Self, ToolListError> {
        Ok(Self {
            lists: ToolLists::new(&policy.policy_revision, ToolList::unlabeled(tools))?,
            policy: Arc::new(policy),
        })
    }

    /// The lists of a stored session whose list can change, with `policy`.
    /// `list` is the list of the session now, and it has a label.
    pub(crate) fn resume(
        policy: Policy,
        list: ToolList,
        checkpoint: &sawyer_runtime::checkpoint::Checkpoint,
    ) -> Result<Self, ToolListError> {
        Ok(Self {
            lists: ToolLists::resume(&policy.policy_revision, list, checkpoint)?,
            policy: Arc::new(policy),
        })
    }

    /// The policy revision that names the list of the session now.
    pub fn revision(&self) -> Arc<str> {
        self.lists.revision()
    }
}

#[derive(Clone)]
pub struct NativeModelSettings {
    pub model: Model,
    pub reasoning: Option<ThinkingLevel>,
    pub temperature: Option<f64>,
    pub max_tokens: Option<u64>,
    pub session: SessionIds,
    pub subagent_tag: Option<String>,
}

pub struct NativeControllerInputs {
    pub provider: Arc<dyn ApiProvider>,
    pub model: NativeModelSettings,
    pub system: Arc<str>,
    pub tools: NativeTools,
    pub tool_mode: ToolExecutionMode,
    pub job_timeout: Option<Duration>,
    pub jobs: Option<JobSupervisor>,
    pub compaction: Option<CompactionSettings>,
    pub skills: Option<SkillConfiguration>,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum NativeSettingsError {
    #[error("round limit cannot be represented in an event")]
    RoundLabel,
    #[error("retry limit cannot be represented in an event")]
    RetryLabel,
}

/// One explicit local allowance for the service and every successor run.
/// CLI cap normalization is a caller decision, never a default here.
pub struct NativeRunSettings {
    limits: Limits,
}
impl NativeRunSettings {
    pub fn new(rounds: u64, model_retries: u32) -> Result<Self, NativeSettingsError> {
        usize::try_from(rounds).map_err(|_| NativeSettingsError::RoundLabel)?;
        usize::try_from(model_retries).map_err(|_| NativeSettingsError::RetryLabel)?;
        Ok(Self {
            limits: Limits {
                rounds,
                model_retries,
                tools: u64::MAX,
                parallel: usize::MAX,
                // The limit of the runtime for the nested calls of one
                // tool call: the calls of one code mode script. It bounds
                // the session records of a script that repeats a call that
                // the policy denies. The script has a lower limit of its own.
                nested: Limits::default().nested,
            },
        })
    }

    pub fn limits(&self) -> Limits {
        self.limits.clone()
    }
}

fn headers(tag: Option<&str>) -> Option<BTreeMap<String, String>> {
    tag.map(|tag| [(crate::config::SUBAGENT_ID_HEADER.into(), tag.into())].into())
}

/// Retry only structured transient failures. Legacy text can veto a retry
/// (billing and context errors may arrive behind a generic service status),
/// but text alone never authorizes one.
pub(crate) fn is_transient_error(message: &AssistantMessage) -> bool {
    if message.stop_reason != sawyer_ai::StopReason::Error {
        return false;
    }
    let err = message
        .error_message
        .as_deref()
        .unwrap_or_default()
        .to_lowercase();

    // Context overflow is handled by compaction, not retry.
    if sawyer_ai::error::is_context_overflow(&err) {
        return false;
    }
    if sawyer_ai::error::prevents_retry(&err) {
        return false;
    }
    use sawyer_ai::types::FailureClass as C;
    message.failure.as_ref().is_some_and(|failure| {
        if failure
            .status
            .is_some_and(|status| (400..500).contains(&status) && status != 429)
        {
            return false;
        }
        matches!(
            failure.class,
            C::Transport | C::Timeout | C::RateLimit | C::Service
        )
    })
}

fn classify_failure(message: &AssistantMessage) -> FailureKind {
    FailureKind {
        transient: is_transient_error(message),
        overflow: sawyer_ai::error::is_context_overflow(
            &message
                .error_message
                .as_deref()
                .unwrap_or_default()
                .to_lowercase(),
        ),
    }
}

/// Build values only. Controller::new performs validation before a claim.
pub fn configuration(inputs: NativeControllerInputs, clock: Clock, delay: Delay) -> Configuration {
    let NativeControllerInputs {
        provider,
        model,
        system,
        tools,
        tool_mode,
        job_timeout,
        jobs,
        compaction,
        skills,
    } = inputs;
    // Exhaustive and independent: a new request option needs a source decision.
    let main = StreamOptions {
        temperature: model.temperature,
        max_tokens: model.max_tokens,
        signal: None,
        api_key: None,
        transport: None,
        cache_retention: None,
        session_id: model.session.session_id.clone(),
        parent_session_id: model.session.parent_session_id.clone(),
        timeout_ms: None,
        websocket_connect_timeout_ms: None,
        max_retries: None,
        max_retry_delay_ms: None,
        headers: headers(model.subagent_tag.as_deref()),
        metadata: None,
        env: None,
    };
    let summary = StreamOptions {
        temperature: None,
        max_tokens: None,
        signal: None,
        api_key: None,
        transport: None,
        cache_retention: None,
        session_id: model.session.session_id,
        parent_session_id: model.session.parent_session_id,
        timeout_ms: None,
        websocket_connect_timeout_ms: None,
        max_retries: None,
        max_retry_delay_ms: None,
        headers: headers(model.subagent_tag.as_deref()),
        metadata: None,
        env: None,
    };
    let prompts = crate::compaction::prompts();
    let summary_reasoning = compaction.as_ref().and_then(|settings| {
        crate::compaction::summary_reasoning(&model.model, settings.reserve_tokens)
    });
    Configuration {
        model: ModelConfiguration {
            provider,
            model: model.model,
            system,
            options: SimpleStreamOptions {
                base: main,
                reasoning: model.reasoning,
                thinking_budgets: None,
            },
            truncated_calls: TruncatedCalls::Allow,
            classify_failure,
        },
        tools: ToolConfiguration {
            lists: tools.lists,
            mode: tool_mode,
            signal: AbortSignal::new(),
            job_timeout,
            sync_grace: DEFAULT_SYNC_GRACE,
            jobs,
        },
        authorization: tools.policy.authorization(),
        context: ContextConfiguration {
            settings: compaction,
            options: summary,
            reasoning: summary_reasoning,
            prompts: Arc::new(SummaryPrompts {
                system: Arc::from(prompts.system),
                summarize: Arc::from(prompts.summarize),
                update: Arc::from(prompts.update),
                retry: Arc::from(prompts.retry),
                omitted: Arc::from(prompts.omitted),
                summary_prefix: Arc::from(prompts.summary_prefix),
                summary_suffix: Arc::from(prompts.summary_suffix),
            }),
            extract_file_operations: crate::compaction::extract_file_ops_from_message,
        },
        skills,
        clock,
        delay,
    }
}

pub(crate) fn now_ms() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Native wall clock and Tokio retry timer. Construction does not start a
/// timer. Dropping a polled delay cancels the sleep immediately.
pub fn production_timing() -> (Clock, Delay) {
    (
        Arc::new(now_ms),
        Arc::new(|ms| {
            Box::pin(async move {
                if ms > 0 {
                    tokio::time::sleep(Duration::from_millis(ms)).await;
                }
            })
        }),
    )
}

/// Fixtures for the tests that run the real controller, in this crate and in
/// each crate that uses it.
#[cfg(any(test, feature = "test-support"))]
pub mod fixtures {
    use super::*;
    use crate::composition::{RunStream, StartOutcome};
    use crate::native_admission::{start_native, HeldAction};
    use crate::native_session::{open, OpenedSession, SessionMode};
    use sawyer_ai::{UserContent, UserMessage};
    use std::path::Path;

    /// The path of a model in `specs/agent-runtime` of this repository, for
    /// a trace test. Such a model can import a model of sawyer-runtime with
    /// a path that is relative to the specifications.
    /// `specs/agent-runtime/check.sh` makes a directory with both, and it
    /// gives that directory in `SAWYER_SPECS_DIR`.
    fn model_path(name: &str) -> String {
        let specs = std::env::var("SAWYER_SPECS_DIR")
            .unwrap_or_else(|_| concat!(env!("CARGO_MANIFEST_DIR"), "/../../specs").to_owned());
        format!("{specs}/agent-runtime/{name}")
    }

    /// Replay one fixed trace `replay<test>Test` of module `main` in `file`.
    fn replay_fixed_trace<D: quint_connect::Driver>(
        file: &str,
        main: &str,
        test: &str,
        driver: D,
    ) -> quint_connect::Result {
        use quint_connect::runner::{run_test, Config, TestConfig};
        run_test(
            driver,
            Config {
                test_name: format!("{main}/{test}"),
                gen_config: TestConfig {
                    spec: model_path(file),
                    main: Some(main.into()),
                    test: format!("replay{test}Test"),
                    max_samples: Some(1),
                    seed: "1".into(),
                },
            },
        )
    }

    /// Replay 50 random traces of at most `steps` steps from `traceInit` with
    /// `Step` for `seed`. The Quint tool holds each trace of one command in
    /// memory, so callers split 200 random traces across four seeds.
    fn replay_random_trace<D: quint_connect::Driver>(
        file: &str,
        main: &str,
        seed: &str,
        steps: usize,
        driver: D,
    ) -> quint_connect::Result {
        use quint_connect::runner::{run_test, Config, RunConfig};
        run_test(
            driver,
            Config {
                test_name: format!("{main}/random-{seed}"),
                gen_config: RunConfig {
                    spec: model_path(file),
                    main: Some(main.into()),
                    init: Some("traceInit".into()),
                    step: Some("Step".into()),
                    max_samples: Some(50),
                    max_steps: Some(steps),
                    seed: seed.into(),
                },
            },
        )
    }

    /// Replay one fixed trace of `code_mode_calls_trace.qnt` for module `main`.
    pub fn replay_code_mode_fixed<D: quint_connect::Driver>(
        main: &str,
        test: &str,
        driver: D,
    ) -> quint_connect::Result {
        replay_fixed_trace("code_mode_calls_trace.qnt", main, test, driver)
    }

    /// Replay one random seed of `code_mode_calls_trace.qnt` for module `main`.
    pub fn replay_code_mode_random<D: quint_connect::Driver>(
        main: &str,
        seed: &str,
        driver: D,
    ) -> quint_connect::Result {
        replay_random_trace("code_mode_calls_trace.qnt", main, seed, 110, driver)
    }

    /// Replay one fixed trace of `plan_mode_api_trace.qnt`.
    pub fn replay_plan_mode_fixed<D: quint_connect::Driver>(
        test: &str,
        driver: D,
    ) -> quint_connect::Result {
        replay_fixed_trace(
            "plan_mode_api_trace.qnt",
            "plan_mode_api_trace",
            test,
            driver,
        )
    }

    /// Replay one random seed of `plan_mode_api_trace.qnt`.
    pub fn replay_plan_mode_random<D: quint_connect::Driver>(
        seed: &str,
        driver: D,
    ) -> quint_connect::Result {
        replay_random_trace(
            "plan_mode_api_trace.qnt",
            "plan_mode_api_trace",
            seed,
            80,
            driver,
        )
    }

    /// The time that [`settle`] waits for the next event of a run. The
    /// clock of [`paused_runtime`] is paused: a sleep ends only when no
    /// task of the run can continue. Thus this time is not a real wait. It
    /// is the sign that the run has no more work.
    pub const IDLE: std::time::Duration = std::time::Duration::from_millis(50);

    /// A runtime for a replay, with a paused clock: see [`IDLE`].
    pub fn paused_runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .start_paused(true)
            .build()
            .expect("a runtime")
    }

    /// Poll a run until it has no more work, and give each event of its
    /// display stream to `see`. At the end of the stream, `stream` becomes
    /// `None`. Call this function on [`paused_runtime`]. A replay does not
    /// wait for a fact that its model expects: it compares the facts after
    /// the run did all that it can do.
    pub async fn settle(
        stream: &mut Option<RunStream>,
        mut see: impl FnMut(&crate::composition::RunEvent),
    ) {
        use crate::composition::DisplayEvents;
        loop {
            let Some(run) = stream else {
                return tokio::time::sleep(IDLE).await;
            };
            match tokio::time::timeout(IDLE, run.next_display()).await {
                Ok(Some(event)) => see(&event),
                Ok(None) => *stream = None,
                Err(_) => return,
            }
        }
    }

    /// A new ephemeral session in `directory`, for the runs of a test.
    pub async fn open_session(directory: &Path) -> OpenedSession {
        let limits = NativeRunSettings::new(10, 0).expect("valid limits");
        open(directory, directory, SessionMode::Ephemeral, &limits)
            .await
            .expect("an ephemeral session")
    }

    /// Start one run of the real controller in `session`: the first run, or
    /// the next run after the end of the run before it. The run has the
    /// model of a registered provider, the tools `tools`, and the prompt
    /// `prompt`. `policy` is the policy of the run. `None` is the native
    /// policy of print mode. Keep the session until the run ends.
    pub fn start_run(
        session: &OpenedSession,
        model: &Model,
        tools: Vec<BoundTool>,
        policy: Option<Policy>,
        prompt: &str,
    ) -> RunStream {
        let policy = policy.unwrap_or_else(crate::native_authorization::configuration);
        let tools = NativeTools::fixed_with(policy, tools).expect("a valid tool list");
        start_run_with(session, model, tools, prompt)
    }

    /// As [`start_run`], with the tool lists of a session. A test that
    /// changes the list of a live run keeps a copy of `tools`.
    pub fn start_run_with(
        session: &OpenedSession,
        model: &Model,
        tools: NativeTools,
        prompt: &str,
    ) -> RunStream {
        let (clock, delay) = production_timing();
        let configuration = configuration(
            NativeControllerInputs {
                provider: sawyer_ai::get_api_provider(&model.api).expect("the provider"),
                model: NativeModelSettings {
                    model: model.clone(),
                    reasoning: None,
                    temperature: None,
                    max_tokens: None,
                    session: SessionIds::default(),
                    subagent_tag: None,
                },
                system: Arc::from("you are sawyer"),
                tools,
                tool_mode: ToolExecutionMode::Parallel,
                job_timeout: Some(sawyer_runtime_host::controller::DEFAULT_JOB_TIMEOUT),
                jobs: None,
                compaction: None,
                skills: None,
            },
            clock,
            delay,
        );
        let prompt = UserMessage {
            content: UserContent::Text(prompt.into()),
            timestamp: 0,
        };
        let StartOutcome::Started { stream, .. } = start_native(
            &session.composition,
            prompt,
            HeldAction::Refuse,
            configuration,
        )
        .expect("the prompt is admitted") else {
            panic!("the prompt did not start")
        };
        stream
    }
}

#[cfg(any(test, feature = "test-support"))]
/// Define one ignored test per fixed trace and random seed of
/// `code_mode_calls_trace.qnt`.
#[macro_export]
macro_rules! code_mode_trace_tests {
    ($module:ident, $main:literal, $driver:expr $(, only_package = $pkg:literal)?) => {
        mod $module {
            use super::*;

            fn run_fixed(test: &str) -> quint_connect::Result {
                $(
                    if option_env!("CARGO_PKG_NAME") != Some($pkg) {
                        return Ok(());
                    }
                )?
                $crate::native_configuration::fixtures::replay_code_mode_fixed(
                    $main,
                    test,
                    ($driver)(),
                )
            }

            fn run_random(seed: &str) -> quint_connect::Result {
                $(
                    if option_env!("CARGO_PKG_NAME") != Some($pkg) {
                        return Ok(());
                    }
                )?
                $crate::native_configuration::fixtures::replay_code_mode_random(
                    $main,
                    seed,
                    ($driver)(),
                )
            }

            macro_rules! fixed_case {
                ($name:ident, $case:literal) => {
                    #[test]
                    #[ignore = "needs the quint CLI; run by ci.yml"]
                    fn $name() -> quint_connect::Result {
                        run_fixed($case)
                    }
                };
            }

            macro_rules! random_case {
                ($name:ident, $seed:literal) => {
                    #[test]
                    #[ignore = "needs the quint CLI; run by ci.yml"]
                    fn $name() -> quint_connect::Result {
                        run_random($seed)
                    }
                };
            }

            fixed_case!(decide, "Decide");
            fixed_case!(end_early, "EndEarly");
            fixed_case!(report, "Report");
            fixed_case!(late_answer, "LateAnswer");
            fixed_case!(cancel, "Cancel");
            fixed_case!(cancel_order, "CancelOrder");
            fixed_case!(steer, "Steer");
            fixed_case!(api, "Api");
            fixed_case!(round, "Round");
            fixed_case!(prompt, "Prompt");
            fixed_case!(writers, "Writers");
            fixed_case!(unknown_writer, "UnknownWriter");
            fixed_case!(write_error, "WriteError");
            fixed_case!(remote_return, "RemoteReturn");
            fixed_case!(remote_exception, "RemoteException");
            fixed_case!(remote_cancel, "RemoteCancel");
            fixed_case!(remote_wait_limit, "RemoteWaitLimit");
            fixed_case!(remote_limit, "RemoteLimit");
            fixed_case!(write_waits, "WriteWaits");

            random_case!(random_0x51a7, "0x51a7");
            random_case!(random_0x51a8, "0x51a8");
            random_case!(random_0x51a9, "0x51a9");
            random_case!(random_0x51aa, "0x51aa");
        }
    };
}

#[cfg(any(test, feature = "test-support"))]
/// Define one ignored test per fixed trace and random seed of
/// `plan_mode_api_trace.qnt`.
#[macro_export]
macro_rules! plan_mode_trace_tests {
    ($module:ident, $driver:expr) => {
        mod $module {
            use super::*;

            fn run_fixed(test: &str) -> quint_connect::Result {
                $crate::native_configuration::fixtures::replay_plan_mode_fixed(test, ($driver)())
            }

            fn run_random(seed: &str) -> quint_connect::Result {
                $crate::native_configuration::fixtures::replay_plan_mode_random(seed, ($driver)())
            }

            macro_rules! fixed_case {
                ($name:ident, $case:literal) => {
                    #[test]
                    #[ignore = "needs the quint CLI; run by ci.yml"]
                    fn $name() -> quint_connect::Result {
                        run_fixed($case)
                    }
                };
            }

            macro_rules! random_case {
                ($name:ident, $seed:literal) => {
                    #[test]
                    #[ignore = "needs the quint CLI; run by ci.yml"]
                    fn $name() -> quint_connect::Result {
                        run_random($seed)
                    }
                };
            }

            fixed_case!(plan_in_script, "PlanInScript");
            fixed_case!(limited_in_script, "LimitedInScript");
            fixed_case!(agent_in_script, "AgentInScript");
            fixed_case!(plan_in_run, "PlanInRun");
            fixed_case!(agent_in_run, "AgentInRun");
            fixed_case!(request, "Request");
            fixed_case!(there_and_back, "ThereAndBack");
            fixed_case!(plan, "Plan");

            random_case!(random_0x51a7, "0x51a7");
            random_case!(random_0x51a8, "0x51a8");
            random_case!(random_0x51a9, "0x51a9");
            random_case!(random_0x51aa, "0x51aa");
        }
    };
}

#[cfg(test)]
mod tests;
