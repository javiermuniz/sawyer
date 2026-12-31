//! One prompt in a real run of the controller, in process, with a
//! `exec` call. The end-to-end tests of code mode and the tests of the
//! failure report in the CLI crate use this file.
use futures::StreamExt;
use sawyer_agent::{
    composition::{Completion, NestedToolCall, StartOutcome},
    host_approval::ApprovalRequest,
    native_admission::{start_native, HeldAction, RunControl},
    native_authorization::Policy,
    native_configuration::{
        self, NativeControllerInputs, NativeModelSettings, NativeRunSettings, NativeTools,
    },
    native_session::{open, SessionMode},
    AgentEvent, SessionIds, ToolExecutionMode,
};
use sawyer_ai::{
    providers::faux::{
        faux_assistant_message, faux_text, faux_tool_call, register_faux_provider,
        RegisterFauxProviderOptions,
    },
    InputContent, Message, StopReason, UserContent, UserMessage,
};
use sawyer_codemode::EXEC;
use sawyer_runtime_interfaces::Tool;
use sawyer_tools::native_tool::SelectedTool;
use serde_json::json;
use std::path::Path;
use std::sync::{Arc, Mutex};

/// The messages and the end of one in-process run of the real controller.
pub struct Finished {
    pub messages: Vec<Message>,
    pub completion: Completion,
    /// The number of requests that the provider got.
    pub provider_calls: usize,
    /// The nested calls that the session keeps with the result of the
    /// `exec` call: the list of the kernel.
    pub nested: Vec<NestedToolCall>,
}

impl Finished {
    /// Each tool result of the run, in the order of the messages: its text,
    /// and if it is an error. The nested calls add no messages.
    pub fn script_results(&self) -> Vec<(String, bool)> {
        let results = self.messages.iter().filter_map(|message| match message {
            Message::ToolResult(result) => Some(result),
            _ => None,
        });
        results
            .map(|result| {
                let text = result
                    .content
                    .iter()
                    .filter_map(|block| match block {
                        InputContent::Text(text) => Some(text.text.as_str()),
                        _ => None,
                    })
                    .collect::<String>();
                (text, result.is_error)
            })
            .collect()
    }

    /// The one tool result of the run: its text, and if it is an error.
    pub fn script_result(&self) -> (String, bool) {
        let mut results = self.script_results();
        // One tool result for the script.
        assert_eq!(results.len(), 1);
        results.remove(0)
    }
}

/// Run one prompt in process, in a session in `dir`. `tools` are the tools
/// of the run, with its `exec` tool. The fake provider asks for one
/// `exec` call with `script`, and then it answers with text.
///
/// `policy` is the authorization of the run. `None` is the policy of print
/// mode. With `cancel_when_asked`, the run gets an abort when that list of
/// host questions is not empty.
///
/// The run needs no connection to `exec`: each call of a script is a
/// nested call of the runtime, with the authorization of the run.
pub async fn run_with(
    dir: &Path,
    tools: Vec<SelectedTool>,
    script: &str,
    policy: Option<Policy>,
    cancel_when_asked: Option<Arc<Mutex<Vec<ApprovalRequest>>>>,
) -> Finished {
    let tools = tools
        .into_iter()
        .map(|tool| tool.bind(ToolExecutionMode::Parallel))
        .collect();
    run_bound(dir, tools, script, policy, cancel_when_asked).await
}

/// As [`run_with`], for tools that are bound already. A test uses this to
/// give the run a tool of the runtime, for example one with an unknown
/// result.
///
/// `messages` is empty if the run ends with no `AgentEnd` event.
pub async fn run_bound(
    dir: &Path,
    tools: Vec<(Arc<dyn Tool>, ToolExecutionMode)>,
    script: &str,
    policy: Option<Policy>,
    cancel_when_asked: Option<Arc<Mutex<Vec<ApprovalRequest>>>>,
) -> Finished {
    run_scripts(dir, tools, &[script], policy, cancel_when_asked).await
}

/// As [`run_bound`], for a provider that asks for one `exec` call for
/// each script of `scripts`, all in one answer. The id of the call of
/// script `n` is `tc<n>`, and the first script has the number 1.
pub async fn run_scripts(
    dir: &Path,
    tools: Vec<(Arc<dyn Tool>, ToolExecutionMode)>,
    scripts: &[&str],
    policy: Option<Policy>,
    cancel_when_asked: Option<Arc<Mutex<Vec<ApprovalRequest>>>>,
) -> Finished {
    run_scripts_in(
        dir,
        tools,
        scripts,
        policy,
        cancel_when_asked,
        EXEC,
        SessionMode::Ephemeral,
    )
    .await
}

/// Use a specific session and the tool name of its version of Sawyer.
pub async fn run_scripts_in(
    dir: &Path,
    tools: Vec<(Arc<dyn Tool>, ToolExecutionMode)>,
    scripts: &[&str],
    policy: Option<Policy>,
    mut cancel_when_asked: Option<Arc<Mutex<Vec<ApprovalRequest>>>>,
    name: &str,
    mode: SessionMode,
) -> Finished {
    let handle = register_faux_provider(RegisterFauxProviderOptions::default());
    let calls = scripts.iter().enumerate().map(|(index, script)| {
        let id = format!("tc{}", index + 1);
        faux_tool_call(name, json!({ "code": script }), id)
    });
    handle.set_responses(vec![
        faux_assistant_message(calls.collect(), StopReason::ToolUse).into(),
        faux_assistant_message(vec![faux_text("done")], StopReason::Stop).into(),
    ]);
    let model = handle.get_model();

    let limits = NativeRunSettings::new(10, 0).expect("valid fixture limits");
    let session = open(dir, dir, mode, &limits)
        .await
        .expect("fixture session");
    let (clock, delay) = native_configuration::production_timing();
    let policy = policy.unwrap_or_else(sawyer_agent::native_authorization::configuration);
    let config = native_configuration::configuration(
        NativeControllerInputs {
            provider: sawyer_ai::get_api_provider(&model.api).expect("registered fixture provider"),
            model: NativeModelSettings {
                model: model.clone(),
                reasoning: None,
                temperature: None,
                max_tokens: None,
                session: SessionIds::default(),
                subagent_tag: None,
            },
            system: Arc::from("you are sawyer"),
            tools: NativeTools::fixed_with(policy, tools.into_iter().map(Into::into).collect())
                .expect("a valid tool list"),
            tool_mode: ToolExecutionMode::Parallel,
            job_timeout: None,
            jobs: None,
            compaction: None,
            skills: None,
        },
        clock,
        delay,
    );
    let prompt = UserMessage {
        content: UserContent::Text("summarize the text files".into()),
        timestamp: 0,
    };
    let StartOutcome::Started {
        mut stream,
        completion,
        ..
    } = start_native(&session.composition, prompt, HeldAction::Refuse, config)
        .expect("admit prompt")
    else {
        panic!("prompt did not start")
    };
    let mut answer = None;
    let mut tick = tokio::time::interval(std::time::Duration::from_millis(5));
    loop {
        tokio::select! {
            event = stream.next() => match event {
                Some(AgentEvent::AgentEnd { messages }) => {
                    assert!(answer.replace(messages).is_none());
                }
                Some(_) => {}
                None => break,
            },
            _ = tick.tick(), if cancel_when_asked.is_some() => {
                let asked = cancel_when_asked
                    .as_ref()
                    .is_some_and(|asked| !asked.lock().expect("the questions").is_empty());
                if asked {
                    cancel_when_asked = None;
                    stream
                        .submit_control(RunControl::Abort)
                        .expect("abort the run");
                }
            }
        }
    }
    let provider_calls = handle.call_count();
    handle.unregister();
    let history = session
        .composition
        .committed_history()
        .expect("the history of the session");
    let nested = history
        .messages_with_nested()
        .map(|entry| entry.expect("a message with its nested calls"))
        .find_map(|(message, nested)| matches!(message, Message::ToolResult(_)).then_some(nested))
        .unwrap_or_default();
    Finished {
        messages: answer.unwrap_or_default(),
        completion: completion.read(),
        provider_calls,
        nested,
    }
}
