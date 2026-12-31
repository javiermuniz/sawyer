//! End-to-end tool execution on a real, ephemeral Sawyer session.
use futures::StreamExt;
use sawyer_agent::{
    composition::{Completion, StartOutcome},
    native_admission::{start_native, HeldAction},
    native_configuration::{self, NativeControllerInputs, NativeModelSettings, NativeRunSettings},
    native_session::{open, SessionMode},
    AgentEvent, SessionIds, ToolExecutionMode,
};
use sawyer_ai::{
    providers::faux::{
        faux_assistant_message, faux_text, faux_tool_call, register_faux_provider,
        RegisterFauxProviderOptions,
    },
    InputContent, Message, Model, StopReason, UserContent, UserMessage,
};
use sawyer_subagents::{
    AgentLaunchTool, AgentRegistry, ModelScope, SubagentManager, SubagentManagerConfig,
};
use sawyer_tools::{native_tool::SelectedTool, AgentTool};
use sawyer_tools::{NativeEnv, ReadTool};
use serde_json::json;
use std::{path::Path, sync::Arc};
use tempfile::tempdir;

async fn run(
    cwd: &Path,
    model: &Model,
    system: &str,
    tool: Arc<dyn AgentTool>,
    prompt: &str,
) -> Vec<Message> {
    let limits = NativeRunSettings::new(10, 0).expect("valid fixture limits");
    let session = open(cwd, cwd, SessionMode::Ephemeral, &limits)
        .await
        .expect("ephemeral fixture session");
    let jobs = session
        .composition
        .create_job_supervisor(sawyer_agent::JobLimits {
            expose_manage_job: false,
            ..Default::default()
        });
    let build_config = || {
        let (clock, delay) = native_configuration::production_timing();
        native_configuration::configuration(
            NativeControllerInputs {
                provider: sawyer_ai::get_api_provider(&model.api)
                    .expect("registered fixture provider"),
                model: NativeModelSettings {
                    model: model.clone(),
                    reasoning: None,
                    temperature: None,
                    max_tokens: None,
                    session: SessionIds::default(),
                    subagent_tag: None,
                },
                system: Arc::from(system),
                tools: sawyer_agent::native_configuration::NativeTools::fixed(vec![
                    SelectedTool::Native(tool.clone())
                        .bind(ToolExecutionMode::Parallel)
                        .into(),
                ])
                .expect("a valid tool list"),
                tool_mode: ToolExecutionMode::Parallel,
                job_timeout: Some(std::time::Duration::from_secs(30)),
                jobs: Some(jobs.clone()),
                compaction: None,
                skills: None,
            },
            clock,
            delay,
        )
    };
    let config = build_config();
    let prompt = UserMessage {
        content: UserContent::Text(prompt.into()),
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
    let mut answer = Vec::new();
    while let Some(event) = stream.next().await {
        if let AgentEvent::AgentEnd { messages } = event {
            answer.extend(messages);
        }
    }
    assert_eq!(completion.read(), Completion::CompletedVolatile);
    loop {
        let report = jobs.deliver_pending(true).expect("deliver jobs");
        if report.woke {
            if let Ok(Some(sawyer_agent::composition::PendingStart::Started(mut next))) =
                session.composition.start_after_child(build_config())
            {
                let done = next.completion();
                while let Some(event) = next.next().await {
                    if let AgentEvent::AgentEnd { messages } = event {
                        answer.extend(messages);
                    }
                }
                assert_eq!(done.read(), Completion::CompletedVolatile);
                continue;
            }
        }
        if !jobs.has_pending() {
            break;
        }
        jobs.changed().await;
    }
    let _ = jobs.shutdown().await;
    answer
}

#[tokio::test]
async fn platform_controller_runs_read_tool_end_to_end() {
    let dir = tempdir().unwrap();
    tokio::fs::write(dir.path().join("note.txt"), "secret contents")
        .await
        .unwrap();
    let e = Arc::new(NativeEnv::new(dir.path()));

    let handle = register_faux_provider(RegisterFauxProviderOptions::default());
    handle.set_responses(vec![
        faux_assistant_message(
            vec![faux_tool_call("read", json!({ "path": "note.txt" }), "tc1")],
            StopReason::ToolUse,
        )
        .into(),
        faux_assistant_message(vec![faux_text("done reading")], StopReason::Stop).into(),
    ]);

    let messages = run(
        dir.path(),
        handle.get_model(),
        "you are sawyer",
        Arc::new(ReadTool::new(e)),
        "read note.txt",
    )
    .await;

    let tool_result = messages
        .iter()
        .find_map(|m| match m {
            Message::ToolResult(tr) => Some(tr),
            _ => None,
        })
        .expect("a tool result message");
    let text = tool_result
        .content
        .iter()
        .filter_map(|c| match c {
            InputContent::Text(t) => Some(t.text.clone()),
            _ => None,
        })
        .collect::<String>();
    assert!(text.contains("secret contents"));
    assert_eq!(handle.call_count(), 2);
    handle.unregister();
}

#[tokio::test]
async fn platform_parent_calls_agent_and_gets_child_result_as_content() {
    // Shared faux response queue:
    // 1. parent launches `agent` (AlwaysAsync -> immediate background receipt)
    // 2. parent post-launch finish + child answer (may interleave), then
    //    successor turn wakes parent with the delivered child result.
    let handle = register_faux_provider(RegisterFauxProviderOptions::default());
    handle.set_responses(vec![
        faux_assistant_message(
            vec![faux_tool_call(
                "agent",
                json!({
                    "subagent_type": "general-purpose",
                    "description": "find auth",
                    "prompt": "where is auth handled?"
                }),
                "call-1",
            )],
            StopReason::ToolUse,
        )
        .into(),
        faux_assistant_message(vec![faux_text("auth lives in auth.rs")], StopReason::Stop).into(),
        faux_assistant_message(vec![faux_text("auth lives in auth.rs")], StopReason::Stop).into(),
        faux_assistant_message(
            vec![faux_text("I delegated and got the answer.")],
            StopReason::Stop,
        )
        .into(),
    ]);

    let dir = tempdir().unwrap();
    let model = handle.get_model();
    let mgr = Arc::new(SubagentManager::new(SubagentManagerConfig {
        registry: AgentRegistry::new(true, vec![]),
        env: Arc::new(NativeEnv::new(dir.path())),
        cwd: dir.path().to_path_buf(),
        parent_system_prompt: "PARENT PROMPT".to_string(),
        catalog: vec![model.clone()],
        parent_model: model.clone(),
        grace_turns: 5,
        default_max_turns: None,
        sessions_root: None,
        parent_session_path: None,
        max_concurrent: 4,
        global_skill_roots: Vec::new(),
        user_memory_base: dir.path().join("memory"),
        model_scope: ModelScope::AllowAll,
        system_policy: None,
    }));
    let final_messages = run(
        dir.path(),
        model,
        "you are the parent",
        Arc::new(AgentLaunchTool::new(mgr.clone())),
        "please find auth",
    )
    .await;

    // The immediate `agent` tool result carries the background job receipt, and
    // the delivered background job observation carries the child's answer.
    let tool_result = final_messages
        .iter()
        .find_map(|m| match m {
            Message::ToolResult(r) if r.tool_name == "agent" => Some(r),
            _ => None,
        })
        .expect("agent tool result present");
    assert!(!tool_result.is_error);
    let delivered = final_messages.iter().any(|m| match m {
        Message::User(u) => match &u.content {
            sawyer_ai::UserContent::Text(t) => t.contains("auth lives in auth.rs"),
            sawyer_ai::UserContent::Blocks(blocks) => blocks.iter().any(|b| match b {
                InputContent::Text(t) => t.text.contains("auth lives in auth.rs"),
                _ => false,
            }),
        },
        _ => false,
    });
    assert!(
        delivered,
        "expected child answer in parent observation messages: {final_messages:?}"
    );

    // The child was recorded and completed.
    let records = mgr.records();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].agent_type, "general-purpose");
    assert_eq!(records[0].result.as_deref(), Some("auth lives in auth.rs"));

    handle.unregister();
}
