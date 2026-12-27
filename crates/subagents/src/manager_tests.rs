use super::*;
use futures::executor::block_on;
use sawyer_ai::providers::faux::{
    faux_assistant_message, faux_text, faux_tool_call, register_faux_provider, FauxResponseStep,
    RegisterFauxProviderOptions,
};
use sawyer_ai::{Context, StopReason};
use sawyer_tools::NativeEnv;
use serde_json::json;
use tempfile::tempdir;

fn manager(model: Model) -> SubagentManager {
    manager_in(model, std::env::temp_dir(), None, 4)
}

fn manager_in(
    model: Model,
    cwd: impl AsRef<Path>,
    session_dir: Option<PathBuf>,
    max_concurrent: usize,
) -> SubagentManager {
    manager_scoped(
        model,
        cwd,
        session_dir,
        max_concurrent,
        ModelScope::AllowAll,
    )
}

fn manager_scoped(
    model: Model,
    cwd: impl AsRef<Path>,
    session_dir: Option<PathBuf>,
    max_concurrent: usize,
    model_scope: ModelScope,
) -> SubagentManager {
    let env: Arc<dyn ExecutionEnv> = Arc::new(NativeEnv::new(cwd.as_ref()));
    SubagentManager::new(SubagentManagerConfig {
        registry: AgentRegistry::new(true, vec![]),
        env,
        cwd: cwd.as_ref().to_path_buf(),
        parent_system_prompt: "PARENT PROMPT".to_string(),
        catalog: vec![model.clone()],
        parent_model: model,
        grace_turns: 5,
        default_max_turns: None,
        sessions_root: session_dir,
        parent_session_path: Some("/parent/session.jsonl".to_string()),
        max_concurrent,
        global_skill_roots: Vec::new(),
        user_memory_base: std::env::temp_dir().join("sawyer-test-agent-memory"),
        model_scope,
        system_policy: None,
    })
}

/// An `Arc` manager with a given concurrency limit (background paths need it).
fn manager_arc(model: Model, max_concurrent: usize) -> Arc<SubagentManager> {
    Arc::new(manager_in(
        model,
        std::env::temp_dir(),
        None,
        max_concurrent,
    ))
}

fn done(text: &str) -> FauxResponseStep {
    faux_assistant_message(vec![faux_text(text)], StopReason::Stop).into()
}

#[test]
fn preload_skills_for_resolves_named_project_skill_and_gates() {
    let handle = register_faux_provider(RegisterFauxProviderOptions::default());
    let dir = tempdir().unwrap();
    let cwd = dir.path();
    // A project skill under <cwd>/.sawyer/skills/<name>/SKILL.md …
    let skill_dir = cwd.join(".sawyer").join("skills").join("writing-go");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(skill_dir.join("SKILL.md"), "# Writing Go\nUse gofmt.").unwrap();
    // … and a custom agent that preloads it by name.
    let agents_dir = cwd.join(".sawyer").join("agents");
    std::fs::create_dir_all(&agents_dir).unwrap();
    std::fs::write(
        agents_dir.join("gopher.md"),
        "---\nskills: writing-go\n---\nBe terse.",
    )
    .unwrap();
    let mut configs = crate::custom::load_custom_agents(None, &agents_dir);
    let config = configs.pop().unwrap();
    assert_eq!(
        config.skills.as_deref(),
        Some(&["writing-go".to_string()][..])
    );

    let mgr = manager_in(handle.get_model().clone(), cwd, None, 4);

    // Resolves to the skill's full content.
    let blocks = block_on(mgr.preload_skills_for(&config, cwd, false)).unwrap();
    assert_eq!(blocks.len(), 1);
    assert_eq!(blocks[0].name, "writing-go");
    assert!(blocks[0].content.contains("Use gofmt."));

    // `isolated` suppresses preload.
    assert!(block_on(mgr.preload_skills_for(&config, cwd, true))
        .unwrap()
        .is_empty());

    // An agent with no `skills:` preloads nothing.
    std::fs::write(agents_dir.join("plain.md"), "Just a body.").unwrap();
    let plain = crate::custom::load_custom_agents(None, &agents_dir)
        .into_iter()
        .find(|c| c.name == "plain")
        .unwrap();
    assert!(block_on(mgr.preload_skills_for(&plain, cwd, false))
        .unwrap()
        .is_empty());
}

#[test]
fn foreground_spawn_runs_and_records_result() {
    let handle = register_faux_provider(RegisterFauxProviderOptions::default());
    handle.set_responses(vec![faux_assistant_message(
        vec![faux_text("found it")],
        StopReason::Stop,
    )
    .into()]);
    let mgr = manager(handle.get_model().clone());
    let rec = block_on(mgr.spawn_and_wait(
        "Explore",
        "find auth",
        "where is auth handled?",
        SpawnParams::default(),
        None,
    ))
    .unwrap();
    assert_eq!(rec.agent_type, "Explore");
    assert_eq!(rec.display_name, "Explore");
    assert_eq!(rec.status, SubagentStatus::Completed);
    assert_eq!(rec.result.as_deref(), Some("found it"));
    // Recorded + retrievable.
    assert!(mgr.get_record(&rec.id).is_some());
    assert_eq!(mgr.records().len(), 1);
    handle.unregister();
}

#[tokio::test]
async fn manager_passes_explicit_policy_to_replace_but_not_custom_append() {
    let handle = register_faux_provider(RegisterFauxProviderOptions::default());
    let mut mgr = manager(handle.get_model().clone());
    mgr.system_policy = Some(Arc::from("MANAGER POLICY {env_block}"));
    let replace = mgr
        .assemble("Explore", &SpawnParams::default())
        .await
        .unwrap();
    assert_eq!(
        replace
            .system_prompt
            .matches("MANAGER POLICY {env_block}")
            .count(),
        1
    );
    let append = mgr
        .assemble("general-purpose", &SpawnParams::default())
        .await
        .unwrap();
    assert!(append.system_prompt.starts_with("PARENT PROMPT"));
    assert!(!append.system_prompt.contains("MANAGER POLICY"));
    handle.unregister();
}

#[test]
fn unknown_type_falls_back_to_general_purpose() {
    let handle = register_faux_provider(RegisterFauxProviderOptions::default());
    handle.set_responses(vec![faux_assistant_message(
        vec![faux_text("ok")],
        StopReason::Stop,
    )
    .into()]);
    let mgr = manager(handle.get_model().clone());
    let rec =
        block_on(mgr.spawn_and_wait("nope", "d", "do it", SpawnParams::default(), None)).unwrap();
    assert_eq!(rec.agent_type, "general-purpose");
    handle.unregister();
}

#[test]
fn caller_model_that_does_not_resolve_is_a_hard_error() {
    let handle = register_faux_provider(RegisterFauxProviderOptions::default());
    let mgr = manager(handle.get_model().clone());
    let err = block_on(mgr.spawn_and_wait(
        "general-purpose",
        "d",
        "go",
        SpawnParams {
            model: Some("no-such-model".to_string()),
            ..Default::default()
        },
        None,
    ))
    .unwrap_err();
    assert!(err.to_string().contains("Model not found"));
    handle.unregister();
}

#[test]
fn caller_model_out_of_scope_is_a_hard_error() {
    // The caller names a model that resolves fine (faux/faux-1) but falls
    // outside the `enabledModels` allow-set → hard error to the orchestrator.
    let handle = register_faux_provider(RegisterFauxProviderOptions::default());
    let (scope, warnings) = ModelScope::from_patterns(Some(&["anthropic/*".to_string()]));
    assert!(warnings.is_empty());
    let mgr = manager_scoped(
        handle.get_model().clone(),
        std::env::temp_dir(),
        None,
        4,
        scope,
    );
    let err = block_on(mgr.spawn_and_wait(
        "general-purpose",
        "d",
        "go",
        SpawnParams {
            model: Some("faux-1".to_string()),
            ..Default::default()
        },
        None,
    ))
    .unwrap_err();
    assert!(err.to_string().contains("not permitted"), "got: {err}");
    assert!(
        err.to_string().contains("anthropic/*"),
        "lists the allow-set: {err}"
    );
    handle.unregister();
}

#[test]
fn caller_model_in_scope_is_allowed() {
    let handle = register_faux_provider(RegisterFauxProviderOptions::default());
    handle.set_responses(vec![done("done")]);
    let (scope, _) = ModelScope::from_patterns(Some(&["faux/*".to_string()]));
    let mgr = manager_scoped(
        handle.get_model().clone(),
        std::env::temp_dir(),
        None,
        4,
        scope,
    );
    let rec = block_on(mgr.spawn_and_wait(
        "general-purpose",
        "d",
        "go",
        SpawnParams {
            model: Some("faux-1".to_string()),
            ..Default::default()
        },
        None,
    ))
    .unwrap();
    assert_eq!(rec.status, SubagentStatus::Completed);
    handle.unregister();
}

#[test]
fn inherited_model_is_exempt_from_scope() {
    // No caller model → inherits the parent model. Even a scope that would
    // reject that model must not fire, since it isn't caller-supplied.
    let handle = register_faux_provider(RegisterFauxProviderOptions::default());
    handle.set_responses(vec![done("done")]);
    let (scope, _) = ModelScope::from_patterns(Some(&["anthropic/*".to_string()]));
    let mgr = manager_scoped(
        handle.get_model().clone(),
        std::env::temp_dir(),
        None,
        4,
        scope,
    );
    let rec =
        block_on(mgr.spawn_and_wait("general-purpose", "d", "go", SpawnParams::default(), None))
            .unwrap();
    assert_eq!(rec.status, SubagentStatus::Completed);
    handle.unregister();
}

#[test]
fn deny_all_scope_blocks_caller_model_but_inherited_still_runs() {
    // A configured-but-empty allow-set fails closed (DenyAll): a caller-supplied
    // model is rejected, but a spawn with no model inherits the parent and runs
    // — fail-closed never stops a sub-agent, only a caller's model override.
    let handle = register_faux_provider(RegisterFauxProviderOptions::default());
    handle.set_responses(vec![done("done")]);
    let (scope, warnings) = ModelScope::from_patterns(Some(&["  ".to_string()]));
    assert!(matches!(scope, ModelScope::DenyAll));
    assert!(!warnings.is_empty());
    let mgr = manager_scoped(
        handle.get_model().clone(),
        std::env::temp_dir(),
        None,
        4,
        scope,
    );

    // Caller-supplied model → hard error.
    let err = block_on(mgr.spawn_and_wait(
        "general-purpose",
        "d",
        "go",
        SpawnParams {
            model: Some("faux-1".to_string()),
            ..Default::default()
        },
        None,
    ))
    .unwrap_err();
    assert!(err.to_string().contains("not permitted"), "got: {err}");

    // No caller model → inherits the parent and still runs.
    let rec =
        block_on(mgr.spawn_and_wait("general-purpose", "d", "go", SpawnParams::default(), None))
            .unwrap();
    assert_eq!(rec.status, SubagentStatus::Completed);
    handle.unregister();
}

#[test]
fn explore_config_model_unresolved_falls_back_to_parent() {
    // Explore uses fast-tier selection. When no fast model exists in the faux
    // catalog, it inherits the parent model and still runs.
    let handle = register_faux_provider(RegisterFauxProviderOptions::default());
    handle.set_responses(vec![faux_assistant_message(
        vec![faux_text("done")],
        StopReason::Stop,
    )
    .into()]);
    let mgr = manager(handle.get_model().clone());
    let rec =
        block_on(mgr.spawn_and_wait("Explore", "d", "go", SpawnParams::default(), None)).unwrap();
    assert_eq!(rec.status, SubagentStatus::Completed);
    handle.unregister();
}

#[test]
fn strip_date_suffix_works() {
    assert_eq!(
        strip_date_suffix("claude-haiku-4-5-20251001"),
        "claude-haiku-4-5"
    );
    assert_eq!(strip_date_suffix("gpt-5.5"), "gpt-5.5");
    assert_eq!(strip_date_suffix("claude-sonnet-4-6"), "claude-sonnet-4-6");
}

#[tokio::test]
async fn foreground_spawn_persists_a_child_session() {
    let handle = register_faux_provider(RegisterFauxProviderOptions::default());
    handle.set_responses(vec![faux_assistant_message(
        vec![faux_text("done")],
        StopReason::Stop,
    )
    .into()]);
    let cwd = tempdir().unwrap();
    let sessions = tempdir().unwrap();
    let mgr = manager_in(
        handle.get_model().clone(),
        cwd.path(),
        Some(sessions.path().to_path_buf()),
        4,
    );
    let rec = mgr
        .spawn_and_wait("general-purpose", "d", "go", SpawnParams::default(), None)
        .await
        .unwrap();

    let path = rec.session_path.expect("session path recorded");
    assert!(Path::new(&path).exists(), "child session file written");
    let reopened = sawyer_agent::native_session::open_path(
        sessions.path(),
        cwd.path(),
        Path::new(&path),
        &child_limits(None, 5).unwrap(),
    )
    .await
    .unwrap();
    let header = reopened.composition.session_metadata().unwrap().0;
    assert_eq!(
        header.parent_session_path.as_deref(),
        Some("/parent/session.jsonl")
    );
    assert_eq!(header.id, rec.id);
    let messages = reopened
        .composition
        .idle_history()
        .unwrap()
        .messages()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    let text = serde_json::to_string(&messages).unwrap();
    assert_eq!(messages.len(), 2);
    assert!(text.contains("go") && text.contains("done"));
    handle.unregister();
}

#[tokio::test]
async fn default_search_is_for_restricted_children() {
    let handle = register_faux_provider(RegisterFauxProviderOptions::default());
    let mgr = manager(handle.get_model().clone());
    for agent in ["general-purpose", "Plan", "Explore"] {
        let child = mgr.assemble(agent, &SpawnParams::default()).await.unwrap();
        for name in ["ls", "find", "grep"] {
            assert_eq!(
                child.tools.iter().any(|t| t.name() == name),
                agent != "general-purpose"
            );
        }
    }
    handle.unregister();
}

#[tokio::test]
async fn child_honors_parent_search_and_shell_selection() {
    let handle = register_faux_provider(RegisterFauxProviderOptions::default());
    for mode in [LocalToolMode::Explicit, LocalToolMode::ReadOnlyBash] {
        let mgr = manager(handle.get_model().clone())
            .with_parent_tool_cap(["read", "edit", "grep", "bash"].map(String::from).to_vec())
            .with_local_mode(mode);
        let child = mgr
            .assemble("general-purpose", &SpawnParams::default())
            .await
            .unwrap();
        let names: Vec<_> = child.tools.iter().map(|t| t.name()).collect();
        assert_eq!(names, ["read", "grep", "edit", "bash"]);
        let bash = child.tools.iter().find(|t| t.name() == "bash").unwrap();
        assert_eq!(
            matches!(bash, SelectedTool::Native(tool) if tool.description().contains("READ-ONLY")),
            mode == LocalToolMode::ReadOnlyBash
        );
    }
    handle.unregister();
}

/// A file read forces another turn.
fn read_call(n: usize) -> FauxResponseStep {
    faux_assistant_message(
        vec![faux_tool_call(
            "read",
            json!({ "path": "input.txt" }),
            format!("read-{n}"),
        )],
        StopReason::ToolUse,
    )
    .into()
}

#[tokio::test]
async fn background_spawn_returns_id_immediately_and_fires_sink() {
    let handle = register_faux_provider(RegisterFauxProviderOptions::default());
    handle.set_responses(vec![done("bg answer")]);
    let mgr = manager_arc(handle.get_model().clone(), 4);

    let fired: Arc<Mutex<Vec<SubagentRecord>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = fired.clone();
    // Async join: the sink fires once per completion (batch of one).
    mgr.set_on_complete(
        JoinMode::Async,
        crate::group_join::DEFAULT_GROUP_TIMEOUT,
        Box::new(move |batch| {
            if let Ok(mut g) = sink.lock() {
                g.extend(batch);
            }
        }),
    );

    let id = mgr
        .spawn_background("general-purpose", "d", "go", SpawnParams::default(), None)
        .await
        .unwrap();
    // The id is live the instant spawn_background returns.
    assert!(mgr.get_record(&id).is_some());

    mgr.wait_for_all().await;

    let fired = fired.lock().unwrap();
    assert_eq!(fired.len(), 1, "sink fires once on completion");
    assert_eq!(fired[0].id, id);
    assert_eq!(fired[0].status, SubagentStatus::Completed);
    assert_eq!(fired[0].result.as_deref(), Some("bg answer"));
    handle.unregister();
}

#[tokio::test]
async fn background_spawn_fires_progress_sink_start_and_advance() {
    let handle = register_faux_provider(RegisterFauxProviderOptions::default());
    handle.set_responses(vec![done("bg answer")]);
    let mgr = manager_arc(handle.get_model().clone(), 4);

    // Background runs must feed the live widget through the progress sink.
    let seen: Arc<Mutex<Vec<SubagentRecord>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    mgr.set_on_progress(Box::new(move |rec| {
        if let Ok(mut g) = sink.lock() {
            g.push(rec);
        }
    }));

    let id = mgr
        .spawn_background("general-purpose", "d", "go", SpawnParams::default(), None)
        .await
        .unwrap();
    mgr.wait_for_all().await;

    let seen = seen.lock().unwrap();
    assert!(
        !seen.is_empty(),
        "progress sink must fire at least once for a background run"
    );
    assert!(
        seen.iter().all(|r| r.id == id),
        "every snapshot is for the spawned run"
    );
    // First snapshot announces the run (the shell turns it into `SubagentStarted`);
    // the last reflects the terminal state.
    assert_eq!(seen.first().unwrap().status, SubagentStatus::Running);
    assert_eq!(seen.last().unwrap().status, SubagentStatus::Completed);
    handle.unregister();
}

#[tokio::test]
async fn queued_background_run_emits_a_progress_snapshot() {
    let handle = register_faux_provider(RegisterFauxProviderOptions::default());
    handle.set_responses(vec![done("a"), done("b")]);
    // Concurrency 1: the second spawn queues, and must still surface to the widget.
    let mgr = manager_arc(handle.get_model().clone(), 1);

    let saw_queued: Arc<Mutex<bool>> = Arc::new(Mutex::new(false));
    let sink = saw_queued.clone();
    mgr.set_on_progress(Box::new(move |rec| {
        if rec.status == SubagentStatus::Queued {
            if let Ok(mut g) = sink.lock() {
                *g = true;
            }
        }
    }));

    mgr.spawn_background("general-purpose", "t1", "go", SpawnParams::default(), None)
        .await
        .unwrap();
    mgr.spawn_background("general-purpose", "t2", "go", SpawnParams::default(), None)
        .await
        .unwrap();

    assert!(
        *saw_queued.lock().unwrap(),
        "a run queued over the concurrency limit fires a Queued progress snapshot"
    );

    mgr.wait_for_all().await;
    handle.unregister();
}

#[tokio::test]
async fn smart_join_batches_a_parallel_spawn_into_one_delivery() {
    let handle = register_faux_provider(RegisterFauxProviderOptions::default());
    handle.set_responses(vec![done("a"), done("b")]);
    let mgr = manager_arc(handle.get_model().clone(), 4);

    // Smart join: the group-join task consolidates the batch's completions.
    let batches: Arc<Mutex<Vec<Vec<String>>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = batches.clone();
    mgr.set_on_complete(
        JoinMode::Smart,
        crate::group_join::DEFAULT_GROUP_TIMEOUT,
        Box::new(move |batch| {
            if let Ok(mut g) = sink.lock() {
                g.push(batch.into_iter().map(|r| r.id).collect());
            }
        }),
    );

    // Two background spawns in quick succession = one parallel batch.
    for d in ["t1", "t2"] {
        mgr.spawn_background("general-purpose", d, "go", SpawnParams::default(), None)
            .await
            .unwrap();
    }

    mgr.wait_for_all().await;
    // The forming window seals on a real timer, and the joiner delivers after
    // it. Wait for the delivery instead of a fixed margin: a slow runner can
    // take longer than the window plus a few milliseconds. Then wait one more
    // window, so a second (split) delivery would still be seen.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while batches.lock().unwrap().is_empty() && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(crate::group_join::GROUP_FORM_WINDOW).await;

    let batches = batches.lock().unwrap();
    assert_eq!(batches.len(), 1, "one consolidated delivery for the batch");
    assert_eq!(
        batches[0].len(),
        2,
        "both agents in the single notification"
    );
    handle.unregister();
}

#[tokio::test]
async fn concurrency_limit_queues_third_and_drains() {
    let handle = register_faux_provider(RegisterFauxProviderOptions::default());
    handle.set_responses(vec![done("a"), done("b"), done("c")]);
    let mgr = manager_arc(handle.get_model().clone(), 2);

    let mut ids = Vec::new();
    for d in ["t1", "t2", "t3"] {
        ids.push(
            mgr.spawn_background("general-purpose", d, "go", SpawnParams::default(), None)
                .await
                .unwrap(),
        );
    }

    // Current-thread runtime: spawned tasks haven't been polled yet, so the
    // limit is visible — two Running, one Queued.
    let recs = mgr.records();
    let running = recs
        .iter()
        .filter(|r| r.status == SubagentStatus::Running)
        .count();
    let queued = recs
        .iter()
        .filter(|r| r.status == SubagentStatus::Queued)
        .count();
    assert_eq!(running, 2, "two run at the concurrency limit");
    assert_eq!(queued, 1, "the third waits in the queue");

    mgr.wait_for_all().await;
    let recs = mgr.records();
    assert_eq!(recs.len(), 3);
    assert!(
        recs.iter().all(|r| r.status == SubagentStatus::Completed),
        "the queue drains to completion as slots free up"
    );
    handle.unregister();
}

#[tokio::test]
async fn abort_marks_a_child_stopped() {
    let handle = register_faux_provider(RegisterFauxProviderOptions::default());
    handle.set_responses(vec![done("never surfaced")]);
    let mgr = manager_arc(handle.get_model().clone(), 4);
    let id = mgr
        .spawn_background("general-purpose", "d", "go", SpawnParams::default(), None)
        .await
        .unwrap();

    // Abort before the task is polled: status flips synchronously.
    mgr.abort(&id);
    assert_eq!(
        mgr.get_record_snapshot(&id).unwrap().status,
        SubagentStatus::Stopped
    );

    // Draining the now-aborted task preserves Stopped (the runner won't
    // overwrite it).
    mgr.wait_for_all().await;
    assert_eq!(
        mgr.get_record_snapshot(&id).unwrap().status,
        SubagentStatus::Stopped
    );
    handle.unregister();
}

#[tokio::test]
async fn abort_all_clears_running_and_queued() {
    let handle = register_faux_provider(RegisterFauxProviderOptions::default());
    handle.set_responses(vec![done("a"), done("b"), done("c")]);
    let mgr = manager_arc(handle.get_model().clone(), 2);

    let mut ids = Vec::new();
    for d in ["t1", "t2", "t3"] {
        ids.push(
            mgr.spawn_background("general-purpose", d, "go", SpawnParams::default(), None)
                .await
                .unwrap(),
        );
    }

    mgr.abort_all();
    for id in &ids {
        assert_eq!(
            mgr.get_record_snapshot(id).unwrap().status,
            SubagentStatus::Stopped,
            "every running + queued child is Stopped"
        );
    }

    // The two launched tasks unwind cleanly; nothing is left running/queued.
    mgr.wait_for_all().await;
    assert!(mgr
        .records()
        .iter()
        .all(|r| r.status == SubagentStatus::Stopped));
    handle.unregister();
}

#[tokio::test]
async fn resume_honors_max_turns() {
    let handle = register_faux_provider(RegisterFauxProviderOptions::default());
    handle.set_responses(vec![done("first")]);
    let cwd = tempdir().unwrap();
    let mgr = Arc::new(manager_in(handle.get_model().clone(), cwd.path(), None, 4));

    let rec = mgr
        .spawn_and_wait("general-purpose", "d", "go", SpawnParams::default(), None)
        .await
        .unwrap();
    assert_eq!(rec.status, SubagentStatus::Completed);

    std::fs::write(cwd.path().join("input.txt"), "fixture").unwrap();
    // Resume into a run that keeps calling `read`. With `max_turns = 1` and
    // `grace = 5`, the hard cap (6) triggers `Aborted`. Resumed runs must still
    // enforce `max_turns`.
    handle.set_responses((0..8).map(read_call).collect());
    let resumed = mgr
        .resume(
            &rec.id,
            "keep going",
            SpawnParams {
                max_turns: Some(1),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(
        resumed.status,
        SubagentStatus::Aborted,
        "a resumed agent that loops forever still hits the cap"
    );
    handle.unregister();
}

#[tokio::test]
async fn steer_before_run_start_is_replayed() {
    let handle = register_faux_provider(RegisterFauxProviderOptions::default());
    // Turn 1 reads a file. The second turn reports whether
    // the steered message reached the child's context.
    let saw_factory = FauxResponseStep::Factory(Box::new(|_call, ctx: &Context| {
        let saw = format!("{:?}", ctx.messages).contains("STEER-MARKER");
        faux_assistant_message(
            vec![faux_text(if saw { "saw-steer" } else { "no-steer" })],
            StopReason::Stop,
        )
    }));
    let first = FauxResponseStep::Factory(Box::new(|_, ctx| {
        assert!(
            !format!("{:?}", ctx.messages).contains("STEER-MARKER"),
            "queued steer leaked into launch request"
        );
        faux_assistant_message(
            vec![faux_tool_call("read", json!({"path":"input.txt"}), "first")],
            StopReason::ToolUse,
        )
    }));
    handle.set_responses(vec![first, saw_factory]);
    let cwd = tempdir().unwrap();
    std::fs::write(cwd.path().join("input.txt"), "fixture").unwrap();
    let mgr = Arc::new(manager_in(handle.get_model().clone(), cwd.path(), None, 4));

    let id = mgr
        .spawn_background("general-purpose", "d", "go", SpawnParams::default(), None)
        .await
        .unwrap();
    // Steer before the spawned task is polled: the message buffers on the
    // child's steering queue (minted at spawn) and replays at the first turn
    // boundary.
    mgr.steer(&id, "STEER-MARKER").unwrap();

    mgr.wait_for_all().await;
    let rec = mgr.get_record_snapshot(&id).unwrap();
    assert_eq!(
        rec.result.as_deref(),
        Some("saw-steer"),
        "a steer enqueued before the run starts is replayed into it"
    );
    handle.unregister();
}

// ---- inherit_context and isolated -------------------------------------

/// Returns a small parent conversation for `inherit_context` tests, including
/// an assistant reply with plain-text content that must flatten without panic.
fn parent_msgs() -> Vec<Message> {
    use sawyer_ai::{AssistantContent, AssistantMessage, TextContent};
    vec![
        Message::User(UserMessage {
            content: UserContent::Text("the auth module is in src/auth.rs".into()),
            timestamp: 0,
        }),
        Message::Assistant(AssistantMessage {
            content: vec![AssistantContent::Text(TextContent {
                text: "noted, auth lives in src/auth.rs".into(),
                text_signature: None,
            })],
            ..Default::default()
        }),
    ]
}

#[test]
fn inherit_context_prepends_parent_blob_to_child_prompt() {
    let handle = register_faux_provider(RegisterFauxProviderOptions::default());
    // The factory inspects the child's first message: with inherit_context it
    // must carry the parent-context header plus both known parent lines,
    // prepended to the task prompt.
    let factory = FauxResponseStep::Factory(Box::new(|_call, ctx: &Context| {
        let dump = format!("{:?}", ctx.messages);
        let ok = dump.contains("# Parent Conversation Context")
            && dump.contains("the auth module is in src/auth.rs")
            && dump.contains("noted, auth lives in src/auth.rs")
            && dump.contains("--- # Your Task")
            && dump.contains("summarize the auth design");
        faux_assistant_message(
            vec![faux_text(if ok { "inherited" } else { "missing" })],
            StopReason::Stop,
        )
    }));
    handle.set_responses(vec![factory]);
    let mgr = manager(handle.get_model().clone());
    mgr.set_parent_context_provider(Box::new(parent_msgs));

    let rec = block_on(mgr.spawn_and_wait(
        "general-purpose",
        "d",
        "summarize the auth design",
        SpawnParams {
            inherit_context: Some(true),
            ..Default::default()
        },
        None,
    ))
    .unwrap();
    assert_eq!(
        rec.result.as_deref(),
        Some("inherited"),
        "the child saw the prepended parent context blob"
    );
    assert!(rec.invocation.inherit_context);
    handle.unregister();
}

#[test]
fn inherit_context_off_leaves_the_prompt_untouched() {
    let handle = register_faux_provider(RegisterFauxProviderOptions::default());
    let factory = FauxResponseStep::Factory(Box::new(|_call, ctx: &Context| {
        let dump = format!("{:?}", ctx.messages);
        let leaked = dump.contains("# Parent Conversation Context");
        faux_assistant_message(
            vec![faux_text(if leaked { "leaked" } else { "clean" })],
            StopReason::Stop,
        )
    }));
    handle.set_responses(vec![factory]);
    let mgr = manager(handle.get_model().clone());
    mgr.set_parent_context_provider(Box::new(parent_msgs));

    // Provider installed, but inherit_context not requested ⇒ no prefix.
    let rec = block_on(mgr.spawn_and_wait(
        "general-purpose",
        "d",
        "do the thing",
        SpawnParams::default(),
        None,
    ))
    .unwrap();
    assert_eq!(rec.result.as_deref(), Some("clean"));
    handle.unregister();
}

#[tokio::test]
async fn isolated_still_yields_builtin_tools() {
    // Isolation keeps built-in tools and records the isolation flag.
    let handle = register_faux_provider(RegisterFauxProviderOptions::default());
    handle.set_responses(vec![read_call(0), done("read")]);
    let cwd = tempdir().unwrap();
    std::fs::write(cwd.path().join("input.txt"), "fixture").unwrap();
    let mgr = manager_in(handle.get_model().clone(), cwd.path(), None, 4);

    let rec = mgr
        .spawn_and_wait(
            "general-purpose",
            "d",
            "read input.txt",
            SpawnParams {
                isolated: Some(true),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(rec.status, SubagentStatus::Completed);
    assert_eq!(
        rec.activity.tool_uses, 1,
        "the built-in read was available under isolated"
    );
    assert!(rec.invocation.isolated, "the isolated flag round-trips");
    handle.unregister();
}

// ---- worktree isolation -----------------------------------------------

/// A `write` tool-call response (creates a file in the child's cwd), then a
/// stop. With a worktree-rooted env the write lands inside the worktree.
fn write_call(path: &str, content: &str) -> FauxResponseStep {
    faux_assistant_message(
        vec![faux_tool_call(
            "write",
            json!({ "path": path, "content": content }),
            "w1",
        )],
        StopReason::ToolUse,
    )
    .into()
}

/// Initialize a temp git repo with one commit + a configured identity.
fn init_git_repo(dir: &Path) {
    sawyer_gitdir::fixture::seed_repository(dir).expect("seed fixture repository");
}

/// Whether `git branch --list <name>` reports the branch (empty when absent).
async fn branch_exists(dir: &Path, name: &str) -> bool {
    !crate::worktree::inspect(dir, &["branch", "--list", name])
        .await
        .trim()
        .is_empty()
}

#[tokio::test]
async fn worktree_run_with_no_changes_leaves_nothing_behind() {
    let handle = register_faux_provider(RegisterFauxProviderOptions::default());
    handle.set_responses(vec![done("looked around, no edits")]);
    let repo = tempdir().unwrap();
    init_git_repo(repo.path());
    let mgr = manager_in(handle.get_model().clone(), repo.path(), None, 4);

    let rec = mgr
        .spawn_and_wait(
            "general-purpose",
            "d",
            "go",
            SpawnParams {
                isolation: Some(IsolationMode::Worktree),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(rec.status, SubagentStatus::Completed);
    // No changes ⇒ no branch note appended to the result.
    assert_eq!(rec.result.as_deref(), Some("looked around, no edits"));
    // The branch was created then deleted; nothing is left behind.
    assert!(
        !branch_exists(repo.path(), &format!("sawyer-agent-{}", rec.id)).await,
        "an empty worktree's branch is deleted"
    );
    handle.unregister();
}

#[tokio::test]
async fn child_storage_refusal_releases_isolation_before_foreground_or_background_start() {
    let provider = register_faux_provider(RegisterFauxProviderOptions::default());
    let repo = tempdir().unwrap();
    init_git_repo(repo.path());
    let bad_root = tempfile::NamedTempFile::new().unwrap();
    let manager = Arc::new(manager_in(
        provider.get_model().clone(),
        repo.path(),
        Some(bad_root.path().to_path_buf()),
        4,
    ));
    let before = crate::worktree::inspect(repo.path(), &["worktree", "list", "--porcelain"]).await;
    for background in [false, true] {
        let params = SpawnParams {
            isolation: Some(IsolationMode::Worktree),
            ..Default::default()
        };
        let error = if background {
            manager
                .spawn_background("general-purpose", "fixture", "do nothing", params, None)
                .await
                .unwrap_err()
        } else {
            manager
                .spawn_and_wait("general-purpose", "fixture", "do nothing", params, None)
                .await
                .unwrap_err()
        };
        assert!(
            error
                .to_string()
                .starts_with("could not create subagent session:"),
            "{error}"
        );
        assert!(manager.records().is_empty());
        assert_eq!(provider.call_count(), 0);
        assert_eq!(
            crate::worktree::inspect(repo.path(), &["worktree", "list", "--porcelain"]).await,
            before
        );
        assert!(!branch_exists(repo.path(), "sawyer-agent-*").await);
    }
    provider.unregister();
}

#[tokio::test]
async fn worktree_run_with_changes_commits_to_branch_and_notes_it() {
    let handle = register_faux_provider(RegisterFauxProviderOptions::default());
    // Write a file in the worktree, then finish.
    handle.set_responses(vec![
        write_call("agent-output.txt", "produced by the sub-agent"),
        done("wrote the file"),
    ]);
    let repo = tempdir().unwrap();
    init_git_repo(repo.path());
    let mgr = manager_in(handle.get_model().clone(), repo.path(), None, 4);

    let rec = mgr
        .spawn_and_wait(
            "general-purpose",
            "d",
            "go",
            SpawnParams {
                isolation: Some(IsolationMode::Worktree),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();

    let branch = format!("sawyer-agent-{}", rec.id);
    // The result keeps the agent's answer and gains a branch note.
    let result = rec.result.expect("a result");
    assert!(
        result.contains("wrote the file"),
        "answer preserved: {result}"
    );
    assert!(result.contains(&branch), "note names the branch: {result}");
    assert!(
        result.contains("git merge"),
        "note explains the merge: {result}"
    );
    // The branch persists with the committed file; nothing landed on the
    // parent's working tree.
    assert!(
        branch_exists(repo.path(), &branch).await,
        "changes committed to branch"
    );
    assert!(
        !repo.path().join("agent-output.txt").exists(),
        "the parent work tree is untouched"
    );
    let show = crate::worktree::inspect(
        repo.path(),
        &["show", &format!("{branch}:agent-output.txt")],
    )
    .await;
    assert_eq!(show.trim_end(), "produced by the sub-agent");
    handle.unregister();
}

#[tokio::test]
async fn worktree_requested_in_non_git_dir_errors_and_child_does_not_run() {
    let handle = register_faux_provider(RegisterFauxProviderOptions::default());
    handle.set_responses(vec![done("should never run")]);
    let plain = tempdir().unwrap(); // not a git repo
    let mgr = manager_in(handle.get_model().clone(), plain.path(), None, 4);

    let err = mgr
        .spawn_and_wait(
            "general-purpose",
            "d",
            "go",
            SpawnParams {
                isolation: Some(IsolationMode::Worktree),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("did not run"),
        "clear strict error: {err}"
    );
    // The child never ran unisolated: no record was created.
    assert!(
        mgr.records().is_empty(),
        "no dangling record when isolation setup fails"
    );
    handle.unregister();
}

#[tokio::test]
async fn read_only_parent_tool_cap_restricts_children_and_blocks_worktree_isolation() {
    let handle = register_faux_provider(RegisterFauxProviderOptions::default());
    let factory = FauxResponseStep::Factory(Box::new(|_call, ctx: &Context| {
        let tools = ctx.tools.as_deref().unwrap_or(&[]);
        let names: Vec<&str> = tools.iter().map(|t| t.name.as_str()).collect();
        let has_write = names.contains(&"write") || names.contains(&"edit");
        let bash_ro = tools
            .iter()
            .find(|t| t.name == "bash")
            .is_some_and(|t| t.description.contains("READ-ONLY"));
        let verdict = if !has_write && bash_ro && names.contains(&"read") {
            "read-only-ok"
        } else {
            "escaped"
        };
        faux_assistant_message(vec![faux_text(verdict)], StopReason::Stop)
    }));
    handle.set_responses(vec![factory]);
    let cwd = tempdir().unwrap();
    let mgr = manager_in(handle.get_model().clone(), cwd.path(), None, 4).with_parent_tool_cap(
        ["read", "ls", "find", "grep", "bash"]
            .iter()
            .map(|s| s.to_string())
            .collect(),
    );

    let rec = mgr
        .spawn_and_wait(
            "general-purpose",
            "review module",
            "inspect src/lib.rs",
            SpawnParams::default(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(rec.result.as_deref(), Some("read-only-ok"));

    let err = mgr
        .spawn_and_wait(
            "general-purpose",
            "worktree attempt",
            "try worktree",
            SpawnParams {
                isolation: Some(IsolationMode::Worktree),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("read-only parent"), "{err}");
    handle.unregister();
}

fn catalog_model(base: &Model, provider: &str, id: &str) -> Model {
    let mut m = base.clone();
    m.provider = provider.to_string();
    m.id = id.to_string();
    m.name = id.to_string();
    m
}

#[tokio::test]
async fn explore_uses_fast_tier_model_from_live_catalog() {
    let handle = register_faux_provider(RegisterFauxProviderOptions::default());
    let base = handle.get_model();
    let parent = catalog_model(base, "sawyer", "gpt-6.2-astra");
    let luna = catalog_model(base, "sawyer", "gpt-6-luna");
    let sol = catalog_model(base, "sawyer", "gpt-6-sol");

    let env: Arc<dyn ExecutionEnv> = Arc::new(NativeEnv::new(std::env::temp_dir()));
    let mgr = SubagentManager::new(SubagentManagerConfig {
        registry: AgentRegistry::new(true, vec![]),
        env,
        cwd: std::env::temp_dir(),
        parent_system_prompt: "PARENT PROMPT".to_string(),
        catalog: vec![parent.clone(), sol.clone(), luna.clone()],
        parent_model: parent.clone(),
        grace_turns: 5,
        default_max_turns: None,
        sessions_root: None,
        parent_session_path: None,
        max_concurrent: 4,
        global_skill_roots: Vec::new(),
        user_memory_base: std::env::temp_dir().join("sawyer-test-agent-memory"),
        model_scope: ModelScope::AllowAll,
        system_policy: None,
    });

    let assembled = mgr
        .assemble("Explore", &SpawnParams::default())
        .await
        .unwrap();
    assert_eq!(assembled.model.id, "gpt-6-luna");
    assert_eq!(
        assembled.invocation_snapshot.model_name.as_deref(),
        Some("gpt-6-luna")
    );

    // general-purpose still inherits the parent model by default.
    let gp = mgr
        .assemble("general-purpose", &SpawnParams::default())
        .await
        .unwrap();
    assert_eq!(gp.model.id, "gpt-6.2-astra");
    assert!(gp.invocation_snapshot.model_name.is_none());
    handle.unregister();
}

#[tokio::test]
async fn explore_respects_explicit_caller_model_override_and_scope() {
    let handle = register_faux_provider(RegisterFauxProviderOptions::default());
    let base = handle.get_model();
    let parent = catalog_model(base, "openai", "gpt-6.2-astra");
    let luna = catalog_model(base, "openai", "gpt-6-luna");
    let sol = catalog_model(base, "openai", "gpt-6-sol");

    let (scope, _) = ModelScope::from_patterns(Some(&["openai/gpt-6-sol".to_string()]));
    let env: Arc<dyn ExecutionEnv> = Arc::new(NativeEnv::new(std::env::temp_dir()));
    let mgr = SubagentManager::new(SubagentManagerConfig {
        registry: AgentRegistry::new(true, vec![]),
        env,
        cwd: std::env::temp_dir(),
        parent_system_prompt: "PARENT PROMPT".to_string(),
        catalog: vec![parent.clone(), luna, sol],
        parent_model: parent,
        grace_turns: 5,
        default_max_turns: None,
        sessions_root: None,
        parent_session_path: None,
        max_concurrent: 4,
        global_skill_roots: Vec::new(),
        user_memory_base: std::env::temp_dir().join("sawyer-test-agent-memory"),
        model_scope: scope,
        system_policy: None,
    });

    // Caller override allowed by scope wins over Explore's fast tier.
    let allowed = mgr
        .assemble(
            "Explore",
            &SpawnParams {
                model: Some("openai/gpt-6-sol".to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(allowed.model.id, "gpt-6-sol");

    // Caller override outside scope is still a hard error.
    let err = mgr
        .assemble(
            "Explore",
            &SpawnParams {
                model: Some("openai/gpt-6-luna".to_string()),
                ..Default::default()
            },
        )
        .await
        .err()
        .expect("out-of-scope caller override must fail");
    assert!(err.to_string().contains("not permitted"), "{err}");
    handle.unregister();
}

#[tokio::test]
async fn parent_tool_cap_does_not_leak_remote_tools_into_default_builtin_children() {
    struct FakeLaunchTool;
    #[async_trait::async_trait]
    impl sawyer_tools::AgentTool for FakeLaunchTool {
        fn name(&self) -> &str {
            "start_worktree"
        }
        fn description(&self) -> &str {
            "Start worktree"
        }
        fn parameters(&self) -> serde_json::Value {
            serde_json::json!({"type": "object"})
        }
        async fn execute(
            &self,
            _id: &str,
            _params: serde_json::Value,
            _signal: Option<AbortSignal>,
            _on_update: Option<sawyer_tools::ToolProgressSender>,
        ) -> Result<sawyer_tools::AgentToolResult, sawyer_tools::ToolError> {
            Ok(sawyer_tools::AgentToolResult::text("ok"))
        }
    }

    let handle = register_faux_provider(RegisterFauxProviderOptions::default());
    let factory = FauxResponseStep::Factory(Box::new(|_call, ctx: &Context| {
        let tools = ctx.tools.as_deref().unwrap_or(&[]);
        let names: Vec<&str> = tools.iter().map(|t| t.name.as_str()).collect();
        let verdict = if names.contains(&"read") && !names.contains(&"start_worktree") {
            "no-remote-leak"
        } else {
            "leaked"
        };
        faux_assistant_message(vec![faux_text(verdict)], StopReason::Stop)
    }));
    handle.set_responses(vec![factory]);
    let cwd = tempdir().unwrap();
    let (adapted, _) = sawyer_tools::native_tool::adapt_native_tool(
        Arc::new(FakeLaunchTool),
        sawyer_tools::ToolExecutionMode::Sequential,
    );
    let mut remote = std::collections::HashMap::new();
    remote.insert(
        "start_worktree".to_string(),
        Arc::new(sawyer_tools::native_tool::RemoteTool::new(adapted)),
    );
    let mgr = manager_in(handle.get_model().clone(), cwd.path(), None, 4)
        .with_launch_tools(remote)
        .with_parent_tool_cap(
            ["read", "grep", "start_worktree"]
                .iter()
                .map(|s| s.to_string())
                .collect(),
        );

    let rec = mgr
        .spawn_and_wait(
            "general-purpose",
            "review module",
            "inspect src/lib.rs",
            SpawnParams::default(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(rec.result.as_deref(), Some("no-remote-leak"));
    handle.unregister();
}

#[tokio::test]
async fn explore_custom_frontmatter_model_is_authoritative() {
    let handle = register_faux_provider(RegisterFauxProviderOptions::default());
    let base = handle.get_model();
    let parent = catalog_model(base, "openai", "gpt-6.2-astra");
    let luna = catalog_model(base, "openai", "gpt-6-luna");
    let sonnet = catalog_model(base, "anthropic", "claude-sonnet-5");

    let dir = tempdir().unwrap();
    let agents_dir = dir.path().join(".sawyer").join("agents");
    std::fs::create_dir_all(&agents_dir).unwrap();
    std::fs::write(
        agents_dir.join("Explore.md"),
        "---\nmodel: anthropic/claude-sonnet-5\ntools: read, grep\n---\nCustom explore.",
    )
    .unwrap();
    let custom = crate::custom::load_custom_agents(None, &agents_dir);

    let env: Arc<dyn ExecutionEnv> = Arc::new(NativeEnv::new(dir.path()));
    let mgr = SubagentManager::new(SubagentManagerConfig {
        registry: AgentRegistry::new(true, custom),
        env,
        cwd: dir.path().to_path_buf(),
        parent_system_prompt: "PARENT PROMPT".to_string(),
        catalog: vec![parent.clone(), luna, sonnet],
        parent_model: parent,
        grace_turns: 5,
        default_max_turns: None,
        sessions_root: None,
        parent_session_path: None,
        max_concurrent: 4,
        global_skill_roots: Vec::new(),
        user_memory_base: dir.path().join("memory"),
        model_scope: ModelScope::AllowAll,
        system_policy: None,
    });

    // Custom Explore frontmatter wins over both fast tiering and caller params.
    let assembled = mgr
        .assemble(
            "Explore",
            &SpawnParams {
                model: Some("openai/gpt-6-luna".to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(assembled.model.id, "claude-sonnet-5");
    handle.unregister();
}

#[tokio::test]
async fn explore_fast_tier_respects_model_scope_and_falls_back_to_parent() {
    let handle = register_faux_provider(RegisterFauxProviderOptions::default());
    let base = handle.get_model();
    let parent = catalog_model(base, "openai", "gpt-6.2-astra");
    let luna = catalog_model(base, "openai", "gpt-6-luna");
    let sol = catalog_model(base, "openai", "gpt-6-sol");

    let (sol_only, _) = ModelScope::from_patterns(Some(&["openai/gpt-6-sol".to_string()]));
    let env: Arc<dyn ExecutionEnv> = Arc::new(NativeEnv::new(std::env::temp_dir()));
    let mgr_restricted = SubagentManager::new(SubagentManagerConfig {
        registry: AgentRegistry::new(true, vec![]),
        env: env.clone(),
        cwd: std::env::temp_dir(),
        parent_system_prompt: "PARENT PROMPT".to_string(),
        catalog: vec![parent.clone(), luna.clone(), sol.clone()],
        parent_model: parent.clone(),
        grace_turns: 5,
        default_max_turns: None,
        sessions_root: None,
        parent_session_path: None,
        max_concurrent: 4,
        global_skill_roots: Vec::new(),
        user_memory_base: std::env::temp_dir().join("sawyer-test-agent-memory"),
        model_scope: sol_only,
        system_policy: None,
    });
    let picked = mgr_restricted
        .assemble("Explore", &SpawnParams::default())
        .await
        .unwrap();
    assert_eq!(picked.model.id, "gpt-6-sol");

    // DenyAll blocks automatic tiering candidates, so Explore falls back to the parent.
    let mgr_deny = SubagentManager::new(SubagentManagerConfig {
        registry: AgentRegistry::new(true, vec![]),
        env,
        cwd: std::env::temp_dir(),
        parent_system_prompt: "PARENT PROMPT".to_string(),
        catalog: vec![parent.clone(), luna, sol],
        parent_model: parent,
        grace_turns: 5,
        default_max_turns: None,
        sessions_root: None,
        parent_session_path: None,
        max_concurrent: 4,
        global_skill_roots: Vec::new(),
        user_memory_base: std::env::temp_dir().join("sawyer-test-agent-memory"),
        model_scope: ModelScope::DenyAll,
        system_policy: None,
    });
    let fallback = mgr_deny
        .assemble("Explore", &SpawnParams::default())
        .await
        .unwrap();
    assert_eq!(fallback.model.id, "gpt-6.2-astra");
    handle.unregister();
}

#[tokio::test]
async fn general_purpose_strips_parent_available_skills_while_skilled_agent_keeps_preloads() {
    let handle = register_faux_provider(RegisterFauxProviderOptions::default());
    let dir = tempdir().unwrap();
    let cwd = dir.path();

    let skill_dir = cwd.join(".sawyer").join("skills").join("writing-go");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(skill_dir.join("SKILL.md"), "# Writing Go\nUse gofmt.").unwrap();

    let agents_dir = cwd.join(".sawyer").join("agents");
    std::fs::create_dir_all(&agents_dir).unwrap();
    std::fs::write(
        agents_dir.join("gopher.md"),
        "---\nprompt_mode: append\nskills: writing-go\n---\nFollow Go rules.",
    )
    .unwrap();
    let custom = crate::custom::load_custom_agents(None, &agents_dir);

    let parent_prompt = "PARENT BODY\n\n<available_skills>\nUse the read tool to load a skill.\n  <skill><name>writing-go</name></skill>\n</available_skills>\nCurrent date: 2026-12-07";
    let env: Arc<dyn ExecutionEnv> = Arc::new(NativeEnv::new(cwd));
    let mgr = SubagentManager::new(SubagentManagerConfig {
        registry: AgentRegistry::new(true, custom),
        env,
        cwd: cwd.to_path_buf(),
        parent_system_prompt: parent_prompt.to_string(),
        catalog: vec![handle.get_model().clone()],
        parent_model: handle.get_model().clone(),
        grace_turns: 5,
        default_max_turns: None,
        sessions_root: None,
        parent_session_path: None,
        max_concurrent: 4,
        global_skill_roots: Vec::new(),
        user_memory_base: cwd.join("memory"),
        model_scope: ModelScope::AllowAll,
        system_policy: None,
    });

    let gp = mgr
        .assemble("general-purpose", &SpawnParams::default())
        .await
        .unwrap();
    assert!(!gp.system_prompt.contains("<available_skills>"));
    assert!(!gp.system_prompt.contains("<name>writing-go</name>"));
    assert!(gp
        .system_prompt
        .starts_with("PARENT BODY\nCurrent date: 2026-12-07"));

    let gopher = mgr
        .assemble("gopher", &SpawnParams::default())
        .await
        .unwrap();
    assert!(gopher.system_prompt.contains("<available_skills>"));
    assert!(gopher
        .system_prompt
        .contains("# Preloaded Skill: writing-go\n# Writing Go\nUse gofmt."));
    handle.unregister();
}

#[tokio::test]
async fn callbacks_can_reenter_manager_without_deadlock() {
    let handle = register_faux_provider(RegisterFauxProviderOptions::default());
    handle.set_responses(vec![done("reentrant ok")]);
    let mgr = manager_arc(handle.get_model().clone(), 2);

    let progress_calls = Arc::new(Mutex::new(0usize));
    let complete_calls = Arc::new(Mutex::new(0usize));

    {
        let mgr_ref = Arc::clone(&mgr);
        let calls = Arc::clone(&progress_calls);
        mgr.set_on_progress(Box::new(move |rec| {
            // Re-entering manager state and callback setters must not deadlock.
            assert!(mgr_ref.get_record_snapshot(&rec.id).is_some());
            let _ = mgr_ref.records();
            let mut count = calls.lock().unwrap();
            *count += 1;
            if *count == 1 {
                mgr_ref.set_on_progress(Box::new(|_| {}));
            }
        }));
    }
    {
        let mgr_ref = Arc::clone(&mgr);
        let calls = Arc::clone(&complete_calls);
        mgr.set_on_complete(
            JoinMode::Async,
            Duration::from_secs(1),
            Box::new(move |batch| {
                assert_eq!(batch.len(), 1);
                assert!(mgr_ref.get_record_snapshot(&batch[0].id).is_some());
                let _ = mgr_ref.records();
                *calls.lock().unwrap() += 1;
                mgr_ref.set_on_complete(JoinMode::Async, Duration::from_secs(1), Box::new(|_| {}));
            }),
        );
    }

    let id = mgr
        .spawn_background("general-purpose", "d", "go", SpawnParams::default(), None)
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), mgr.wait_for_all())
        .await
        .expect("re-entrant callbacks must not deadlock");
    assert_eq!(
        mgr.get_record_snapshot(&id).unwrap().status,
        SubagentStatus::Completed
    );
    assert!(*progress_calls.lock().unwrap() >= 1);
    assert_eq!(*complete_calls.lock().unwrap(), 1);
    handle.unregister();
}

#[tokio::test]
async fn wait_for_wakes_when_queued_child_is_aborted() {
    let handle = register_faux_provider(RegisterFauxProviderOptions::default());
    handle.set_responses(vec![done("first"), done("second")]);
    let mgr = manager_arc(handle.get_model().clone(), 1);

    let first = mgr
        .spawn_background("general-purpose", "one", "go", SpawnParams::default(), None)
        .await
        .unwrap();
    let second = mgr
        .spawn_background("general-purpose", "two", "go", SpawnParams::default(), None)
        .await
        .unwrap();
    assert_eq!(
        mgr.get_record_snapshot(&second).unwrap().status,
        SubagentStatus::Queued
    );

    let waiter = mgr.wait_for(&second);
    futures::pin_mut!(waiter);
    assert!(futures::poll!(&mut waiter).is_pending());

    mgr.abort(&second);
    let rec = tokio::time::timeout(Duration::from_secs(5), waiter)
        .await
        .expect("wait_for must wake on abort")
        .unwrap();
    assert_eq!(rec.status, SubagentStatus::Stopped);

    tokio::time::timeout(Duration::from_secs(5), mgr.wait_for_all())
        .await
        .expect("wait_for_all must complete");
    assert_eq!(
        mgr.get_record_snapshot(&first).unwrap().status,
        SubagentStatus::Completed
    );
    handle.unregister();
}

#[path = "manager_checkout_tests.rs"]
mod platform_tests;
