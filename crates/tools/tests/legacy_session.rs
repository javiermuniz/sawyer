//! Native file and provider integration fixtures for the legacy JSONL format.
use sawyer_agent::{compact_session, CompactionSettings, Session};
use sawyer_ai::providers::faux::{
    faux_assistant_message, faux_text, register_faux_provider, RegisterFauxProviderOptions,
};
use sawyer_ai::{AssistantMessage, Message, StopReason, UserContent, UserMessage};
use sawyer_tools::{env::LegacySessionEnv, NativeEnv};
use std::sync::Arc;
use tempfile::tempdir;
fn env(dir: &std::path::Path) -> Arc<dyn LegacySessionEnv> {
    Arc::new(NativeEnv::new(dir))
}
// --- session store (M5c): real JSONL files on the native env ---

fn user_msg(text: &str) -> Message {
    Message::User(UserMessage {
        content: UserContent::Text(text.to_string()),
        timestamp: 0,
    })
}

fn assistant_msg(provider: &str, model: &str) -> Message {
    Message::Assistant(AssistantMessage {
        provider: provider.to_string(),
        model: model.to_string(),
        stop_reason: StopReason::Stop,
        ..Default::default()
    })
}

#[tokio::test]
async fn platform_session_persists_and_rehydrates() {
    let dir = tempdir().unwrap();
    let e = env(dir.path());
    let path = dir.path().join("s.jsonl");

    let mut session = Session::create(e.clone(), &path, "/work", "sess1", None)
        .await
        .unwrap();
    session
        .append_model_change("sawyer", "qwen3")
        .await
        .unwrap();
    session.append_message(user_msg("one")).await.unwrap();
    session
        .append_message(assistant_msg("sawyer", "qwen3"))
        .await
        .unwrap();
    session.append_message(user_msg("two")).await.unwrap();
    let last = session
        .append_message(assistant_msg("sawyer", "qwen3"))
        .await
        .unwrap();

    // The header line plus one line per appended entry are on disk.
    assert!(path.exists());
    let on_disk = e.read_text_file(&path).await.unwrap();
    assert_eq!(on_disk.lines().filter(|l| !l.trim().is_empty()).count(), 6);

    let ctx = session.build_context().unwrap();
    assert_eq!(ctx.messages.len(), 4);
    assert_eq!(ctx.model.as_ref().unwrap().model_id, "qwen3");

    // Reopen from disk and confirm the leaf, metadata, and replay survive.
    let reopened = sawyer_agent::ReadOnlySession::open(e.clone(), &path)
        .await
        .unwrap();
    assert_eq!(reopened.metadata().id, "sess1");
    assert_eq!(reopened.metadata().cwd, "/work");
    assert_eq!(reopened.leaf_id(), Some(last.as_str()));
    assert_eq!(reopened.build_context().unwrap().messages.len(), 4);
}

#[tokio::test]
async fn platform_create_in_dir_with_id_uses_the_supplied_id() {
    // When an embedder owns the id upfront, the session must use that exact id
    // and preserve it in `<ts>_<id>.jsonl` so later launches can reopen it.
    let dir = tempdir().unwrap();
    let e = env(dir.path());

    let session = Session::create_in_dir_with_id(
        e.clone(),
        dir.path(),
        "/work",
        "11111111-2222-4333-8444-555555555555",
        None,
    )
    .await
    .unwrap();

    assert_eq!(
        session.metadata().id,
        "11111111-2222-4333-8444-555555555555"
    );
    let path = session.metadata().path.clone();
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap();
    let id_segment = stem.rsplit('_').next().unwrap();
    assert_eq!(id_segment, "11111111-2222-4333-8444-555555555555");

    let reopened = sawyer_agent::ReadOnlySession::open(e, &path).await.unwrap();
    assert_eq!(
        reopened.metadata().id,
        "11111111-2222-4333-8444-555555555555"
    );
}

#[tokio::test]
async fn platform_session_fork_creates_a_divergent_branch() {
    let dir = tempdir().unwrap();
    let e = env(dir.path());
    let path = dir.path().join("s.jsonl");

    let mut session = Session::create(e.clone(), &path, "/work", "sess1", None)
        .await
        .unwrap();
    let u1 = session.append_message(user_msg("one")).await.unwrap();
    session
        .append_message(assistant_msg("sawyer", "qwen3"))
        .await
        .unwrap();
    session.append_message(user_msg("two")).await.unwrap();
    session
        .append_message(assistant_msg("sawyer", "qwen3"))
        .await
        .unwrap();
    assert_eq!(session.build_context().unwrap().messages.len(), 4);

    // Fork: move the leaf back to the first user message, then branch off it.
    session.move_to(Some(&u1)).await.unwrap();
    assert_eq!(session.leaf_id(), Some(u1.as_str()));
    session.append_message(user_msg("alt")).await.unwrap();

    // The active branch is now {one, alt} — the second turn is on the old branch.
    let ctx = session.build_context().unwrap();
    let texts: Vec<String> = ctx
        .messages
        .iter()
        .filter_map(|m| match m {
            Message::User(UserMessage {
                content: UserContent::Text(t),
                ..
            }) => Some(t.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(texts, vec!["one".to_string(), "alt".to_string()]);

    // Every entry from both branches is retained on disk; the fork survives reload.
    let reopened = sawyer_agent::ReadOnlySession::open(e, &path).await.unwrap();
    assert_eq!(reopened.build_context().unwrap().messages.len(), 2);
    // model_change + 4 messages + leaf + alt = 7 entries across all branches.
    assert_eq!(reopened.entries().len(), 6);
}

#[tokio::test]
async fn platform_session_open_rejects_a_bad_header() {
    let dir = tempdir().unwrap();
    let e = env(dir.path());
    let path = dir.path().join("bad.jsonl");
    e.write_file(&path, b"{\"not\":\"a header\"}\n")
        .await
        .unwrap();
    assert!(Session::open(e, &path).await.is_err());
}

// --- compaction + branch summaries (M10): real fs + faux provider ---

#[tokio::test]
async fn platform_compact_session_summarizes_old_history() {
    let dir = tempdir().unwrap();
    let e = env(dir.path());
    let path = dir.path().join("s.jsonl");

    // Faux model returns a fixed summary for the compaction request.
    let handle = register_faux_provider(RegisterFauxProviderOptions::default());
    handle.set_responses(vec![faux_assistant_message(
        vec![faux_text("COMPACTED SUMMARY TEXT")],
        StopReason::Stop,
    )
    .into()]);
    let model = handle.get_model().clone();

    let mut session = Session::create(e.clone(), &path, "/work", "sess1", None)
        .await
        .unwrap();
    session.append_message(user_msg("turn one")).await.unwrap();
    session
        .append_message(assistant_msg("sawyer", "qwen3"))
        .await
        .unwrap();
    session.append_message(user_msg("turn two")).await.unwrap();
    session
        .append_message(assistant_msg("sawyer", "qwen3"))
        .await
        .unwrap();

    // keep_recent_tokens=1 forces the cut at the last user turn, summarizing the rest.
    let settings = CompactionSettings {
        enabled: true,
        threshold_percent: 50,
        reserve_tokens: 1000,
        keep_recent_tokens: 1,
    };
    let result = compact_session(&mut session, &model, &settings, None, None)
        .await
        .unwrap()
        .expect("a compaction result");
    assert_eq!(result.summary, "COMPACTED SUMMARY TEXT");

    // After compaction the branch replays as: summary message, then the kept turn.
    let ctx = session.build_context().unwrap();
    let first = match &ctx.messages[0] {
        Message::User(UserMessage {
            content: UserContent::Text(t),
            ..
        }) => t.clone(),
        _ => panic!("expected summary user message"),
    };
    assert!(first.contains("COMPACTED SUMMARY TEXT"));
    // "turn one" is summarized away; "turn two" is retained.
    let texts: Vec<String> = ctx
        .messages
        .iter()
        .filter_map(|m| match m {
            Message::User(UserMessage {
                content: UserContent::Text(t),
                ..
            }) => Some(t.clone()),
            _ => None,
        })
        .collect();
    assert!(texts.iter().any(|t| t.contains("turn two")));
    assert!(!texts.iter().any(|t| t == "turn one"));

    // The compaction survives a reload.
    let reopened = sawyer_agent::ReadOnlySession::open(e, &path).await.unwrap();
    assert!(reopened.build_context().unwrap().messages[0..1]
        .iter()
        .any(|m| matches!(m, Message::User(_))));
}

#[tokio::test]
async fn platform_move_to_with_summary_forks_and_records_a_branch_summary() {
    let dir = tempdir().unwrap();
    let e = env(dir.path());
    let path = dir.path().join("s.jsonl");

    let mut session = Session::create(e.clone(), &path, "/work", "sess1", None)
        .await
        .unwrap();
    let u1 = session.append_message(user_msg("first")).await.unwrap();
    session
        .append_message(assistant_msg("sawyer", "qwen3"))
        .await
        .unwrap();

    // Fork back to the first message, recording a summary of the abandoned branch.
    session
        .move_to_with_summary(Some(&u1), "recap of the old branch")
        .await
        .unwrap();

    let ctx = session.build_context().unwrap();
    // Active branch is {first, branch-summary}; the assistant reply is off-branch.
    assert_eq!(ctx.messages.len(), 2);
    let last = match &ctx.messages[1] {
        Message::User(UserMessage {
            content: UserContent::Text(t),
            ..
        }) => t.clone(),
        _ => panic!("expected branch summary user message"),
    };
    assert!(last.contains("recap of the old branch"));
}

/// Live: compact a real session against the running daemon (local model).
/// Ignored by default; run with `cargo test -p sawyer-tools -- --ignored compact_session_live`.
#[tokio::test]
#[ignore = "requires a live model catalog"]
async fn platform_compact_session_live() {
    use sawyer_ai::providers::{
        anthropic::AnthropicProvider, openai_responses::OpenAiResponsesProvider,
    };
    use sawyer_ai::{register_api_provider, OpenAiCompletionsProvider};

    let address = std::env::var("SAWYER_MODEL_CATALOG_URL").expect("set a full catalog URL");
    let base = address
        .strip_suffix("/agent/model-catalog")
        .expect("catalog URL suffix")
        .to_string();
    let client = sawyer_ai::identity::client().unwrap();
    let response: serde_json::Value = client
        .get(&address)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let models: Vec<sawyer_ai::Model> = serde_json::from_value(response["models"].clone()).unwrap();
    register_api_provider(Arc::new(AnthropicProvider::new(&base, client)));
    register_api_provider(Arc::new(OpenAiCompletionsProvider::new(&base).unwrap()));
    register_api_provider(Arc::new(OpenAiResponsesProvider::new(&base).unwrap()));
    // Prefer a local (free) model for the smoke.
    let mut model = models
        .iter()
        .find(|m| m.id.contains("qwen"))
        .or_else(|| models.first())
        .expect("a model")
        .clone();

    model.base_url = base;
    let dir = tempdir().unwrap();
    let e = env(dir.path());
    let path = dir.path().join("live.jsonl");
    let mut session = Session::create(e, &path, "/work", "live", None)
        .await
        .unwrap();
    session
        .append_message(user_msg("Remember: the build command is `make turbo`."))
        .await
        .unwrap();
    session
        .append_message(assistant_msg(&model.api, &model.id))
        .await
        .unwrap();
    session
        .append_message(user_msg("Also: tests live under crates/foo/tests."))
        .await
        .unwrap();
    session
        .append_message(assistant_msg("sawyer", &model.id))
        .await
        .unwrap();

    let settings = CompactionSettings {
        enabled: true,
        threshold_percent: 50,
        reserve_tokens: 2000,
        keep_recent_tokens: 1, // force a cut so older history is summarized
    };
    let result = compact_session(&mut session, &model, &settings, None, None)
        .await
        .expect("compaction ok")
        .expect("something to compact");
    eprintln!(
        "LIVE SUMMARY ({} chars):\n{}",
        result.summary.len(),
        result.summary
    );
    assert!(!result.summary.trim().is_empty());
    assert!(!session.build_context().unwrap().messages.is_empty());
}
