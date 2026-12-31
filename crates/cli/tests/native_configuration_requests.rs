//! Request bodies, paths and identity headers captured from the native loop.
use futures::{future, FutureExt, StreamExt};
use sawyer_agent::{
    composition::{Completion, Composition, StartOutcome},
    native_admission::{start_native, HeldAction},
    native_configuration::{
        configuration, NativeControllerInputs, NativeModelSettings, NativeRunSettings,
    },
    AgentEvent, CompactionSettings, SessionIds, ToolExecutionMode,
};
use sawyer_ai::{UserContent, UserMessage};
use serde_json::{json, Value};
use std::sync::Arc;

#[path = "support/headless_provider.rs"]
mod server;

fn history(summary: bool) -> Vec<u8> {
    let mut lines = vec![
        json!({"type":"session","version":3,"id":"fixture","timestamp":"2026-01-01T00:00:00Z","cwd":"/fixture"}),
    ];
    if summary {
        lines.push(json!({"type":"message","id":"old","parentId":null,"timestamp":"2026-01-01T00:00:00Z","message":{"role":"user","content":"old context ".repeat(2000),"timestamp":0}}));
        lines.push(json!({"type":"message","id":"answer","parentId":"old","timestamp":"2026-01-01T00:00:00Z","message":{"role":"assistant","content":[{"type":"text","text":"old answer"}],"api":"fixture","provider":"fixture","model":"fixture","stopReason":"stop","usage":sawyer_ai::Usage { input:8000, total_tokens:8000, ..Default::default() },"timestamp":0}}));
    }
    lines
        .into_iter()
        .map(|line| format!("{line}\n"))
        .collect::<String>()
        .into_bytes()
}

type CapturedRequest = (String, Value, Vec<(String, String)>);

fn snapshot(server: &server::Server) -> Vec<CapturedRequest> {
    server
        .requests
        .lock()
        .expect("captured request lock")
        .iter()
        .map(|request| {
            let mut identity: Vec<_> = request
                .headers
                .iter()
                .filter(|(name, _)| {
                    matches!(
                        name.as_str(),
                        "x-sawyer-session-id"
                            | "x-sawyer-parent-session-id"
                            | "x-sawyer-subagent-id"
                            | "x-session-affinity"
                            | "x-sawyer-responses-session"
                    )
                })
                .cloned()
                .collect();
            identity.sort();
            (request.path.clone(), request.body.clone(), identity)
        })
        .collect()
}

#[tokio::test]
async fn platform_responses_cutoff_retries_only_the_summary() {
    const WIRE: &str = "openai-responses";
    let server = server::Server::with_sse(WIRE, "gpt-5.5", |round| {
        Some(if round == 1 {
            let cutoff = json!({"type":"response.incomplete","response":{"incomplete_details":{"reason":"max_output_tokens"}}});
            format!("data: {cutoff}\n\n")
        } else {
            server::response(WIRE, true)
        })
    });
    let catalog: Value = reqwest::get(format!("{}/agent/model-catalog", server.url()))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let model = serde_json::from_value(catalog["models"][0].clone()).unwrap();
    let settings = NativeRunSettings::new(10, 0).unwrap();
    let doc =
        sawyer_runtime_session::session::legacy::LegacyDocument::decode(&history(true), "fixture")
            .unwrap();
    let cp = sawyer_runtime_session::runtime_import::convert(&doc, "fixture", settings.limits())
        .unwrap();
    let config = configuration(
        NativeControllerInputs {
            provider: Arc::new(
                sawyer_ai::providers::openai_responses::OpenAiResponsesProvider::new(server.url())
                    .unwrap(),
            ),
            model: NativeModelSettings {
                model,
                reasoning: Some(sawyer_ai::ThinkingLevel::High),
                temperature: None,
                max_tokens: Some(137),
                session: SessionIds::default(),
                subagent_tag: None,
            },
            system: Arc::from("main system"),
            tools: sawyer_agent::native_configuration::NativeTools::none(),
            tool_mode: ToolExecutionMode::Parallel,
            job_timeout: None,
            jobs: None,
            compaction: Some(CompactionSettings {
                threshold_percent: 1,
                reserve_tokens: 128,
                keep_recent_tokens: 64,
                ..Default::default()
            }),
            skills: None,
        },
        Arc::new(|| 71),
        Arc::new(|_| future::ready(()).boxed()),
    );
    let session = Composition::ephemeral(cp, settings.limits(), config.tools.lists.revision())
        .await
        .unwrap()
        .0;
    let prompt = UserMessage {
        content: UserContent::Text("new question".into()),
        timestamp: 71,
    };
    let StartOutcome::Started {
        stream, completion, ..
    } = start_native(&session, prompt, HeldAction::Refuse, config).unwrap()
    else {
        panic!("not started")
    };
    let events = stream.collect::<Vec<_>>().await;
    assert_eq!(completion.read(), Completion::CompletedVolatile);
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, AgentEvent::CompactionStart { overflow: false }))
            .count(),
        1
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, AgentEvent::Compaction { .. }))
            .count(),
        1
    );
    assert!(!events.iter().any(|e| matches!(
        e,
        AgentEvent::CompactionFailed { .. } | AgentEvent::Retry { .. }
    )));
    let requests = snapshot(&server);
    assert_eq!(requests.len(), 3);
    for ((_, body, _), (cap, effort)) in
        requests
            .iter()
            .zip([(102, "low"), (128, "low"), (137, "high")])
    {
        assert_eq!(body["max_output_tokens"], cap);
        assert_eq!(body["reasoning"]["effort"], effort);
    }
    assert!(requests[1].1["input"]
        .to_string()
        .contains("Use at most 25 words"));
    assert!(!requests[2].1["input"].to_string().contains("old context"));
}

#[tokio::test]
async fn platform_native_configuration_matches_three_wires_main_summary_identity_and_empty_system()
{
    // One test owns registration of the real API names in this binary.
    let reference: Value = serde_json::from_str(
        &include_str!("fixtures/native_configuration_requests.json")
            .replace("__FIXTURE_OLD_CONTEXT__", &"old context ".repeat(2000)),
    )
    .unwrap();
    for wire in [
        "anthropic-messages",
        "openai-completions",
        "openai-responses",
    ] {
        let server = server::Server::new(wire, true);
        let messages = Arc::new(sawyer_ai::providers::anthropic::AnthropicProvider::new(
            &server.url(),
            sawyer_ai::identity::client().unwrap(),
        ));
        let completions =
            Arc::new(sawyer_ai::OpenAiCompletionsProvider::new(server.url()).unwrap());
        let responses = Arc::new(
            sawyer_ai::providers::openai_responses::OpenAiResponsesProvider::new(server.url())
                .unwrap(),
        );
        sawyer_ai::register_api_provider(messages);
        sawyer_ai::register_api_provider(completions);
        sawyer_ai::register_api_provider(responses);
        let response: Value = reqwest::get(format!("{}/agent/model-catalog", server.url()))
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let mut catalog_model: sawyer_ai::Model =
            serde_json::from_value(response["models"][0].clone()).unwrap();
        catalog_model.base_url = server.url();
        let provider = sawyer_ai::get_api_provider(&catalog_model.api)
            .expect("every catalog API is registered");
        assert_eq!(provider.api(), catalog_model.api);
        for (case, summary, tagged, system, reasoning) in [
            ("empty_system", false, false, "", false),
            ("tagged", false, true, "main system", true),
            ("summary", true, true, "main system", false),
            ("summary_reasoning", true, true, "main system", true),
        ] {
            let source = history(summary);
            let doc =
                sawyer_runtime_session::session::legacy::LegacyDocument::decode(&source, "fixture")
                    .unwrap();
            let settings = NativeRunSettings::new(10, 0).unwrap();
            let checkpoint =
                sawyer_runtime_session::runtime_import::convert(&doc, "fixture", settings.limits())
                    .unwrap();
            // Import owns context initialization; run construction must not repair it.
            assert_eq!(
                checkpoint.context.as_ref().unwrap().overflow_retries,
                sawyer_runtime_session::execution_policy::CONTEXT_OVERFLOW_RETRIES
            );
            let mut model = catalog_model.clone();
            model.reasoning = reasoning;
            model.context_window = if summary { 16_384 } else { 100_000 };
            let ids = SessionIds {
                session_id: tagged.then(|| "session".into()),
                parent_session_id: tagged.then(|| "parent".into()),
            };
            let tag = tagged.then(|| "child".into());
            let compaction = summary.then_some(CompactionSettings {
                enabled: true,
                threshold_percent: 20,
                reserve_tokens: 128,
                keep_recent_tokens: 64,
            });
            let prompt = UserMessage {
                content: UserContent::Text("new question".into()),
                timestamp: 71,
            };
            server.requests.lock().unwrap().clear();
            let expected: Vec<CapturedRequest> =
                serde_json::from_value(reference[wire][case].clone()).unwrap();
            let config = configuration(
                NativeControllerInputs {
                    provider: provider.clone(),
                    model: NativeModelSettings {
                        model,
                        reasoning: Some(sawyer_ai::ThinkingLevel::High),
                        temperature: Some(0.25),
                        max_tokens: Some(137),
                        session: ids,
                        subagent_tag: tag,
                    },
                    system: Arc::from(system),
                    tools: sawyer_agent::native_configuration::NativeTools::none(),
                    tool_mode: ToolExecutionMode::Parallel,
                    job_timeout: None,
                    jobs: None,
                    compaction,
                    skills: None,
                },
                Arc::new(|| 71),
                Arc::new(|_| future::ready(()).boxed()),
            );
            let session = Composition::ephemeral(
                checkpoint,
                settings.limits(),
                config.tools.lists.revision(),
            )
            .await
            .unwrap()
            .0;
            let StartOutcome::Started {
                stream, completion, ..
            } = start_native(&session, prompt, HeldAction::Refuse, config).unwrap()
            else {
                panic!("started")
            };
            let events = stream.collect::<Vec<_>>().await;
            assert_eq!(
                completion.read(),
                Completion::CompletedVolatile,
                "{events:?}"
            );
            assert!(
                !events.iter().any(|e| matches!(
                    e,
                    AgentEvent::CompactionFailed { .. } | AgentEvent::RunError { .. }
                )),
                "{events:?}"
            );
            assert_eq!(
                snapshot(&server),
                expected,
                "{wire}: summary={summary} tagged={tagged} reasoning={reasoning}"
            );
        }
    }
}
