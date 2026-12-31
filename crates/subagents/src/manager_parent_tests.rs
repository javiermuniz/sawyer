//! C13 component boundary only: the parent path is opaque, not a live canonical
//! Repository. Real print/JSON parent ownership remains a caller fixture.
use super::*;
use sawyer_ai::providers::faux::{
    faux_assistant_message, faux_text, register_faux_provider, FauxProviderHandle,
    RegisterFauxProviderOptions,
};
use sawyer_ai::registry::{
    register_api_provider_with_source, unregister_api_providers, ApiProvider,
};
use sawyer_ai::{
    AssistantMessage, AssistantMessageEvent, AssistantMessageEventStream, Context,
    SimpleStreamOptions, StopReason, StreamOptions,
};
use sawyer_tools::NativeEnv;
use serde_json::json;
use tokio::sync::{mpsc, oneshot};

const NATIVE_PROMPT: &str =
    "NATIVE PARENT\nEXPLICIT POLICY\nUse read to open the selected SKILL.md files.";

struct Request {
    context: Context,
    options: StreamOptions,
    reply: oneshot::Sender<AssistantMessage>,
}

struct Provider {
    api: String,
    requests: mpsc::UnboundedSender<Request>,
}
impl ApiProvider for Provider {
    fn api(&self) -> &str {
        &self.api
    }
    fn stream(
        &self,
        _: &Model,
        context: &Context,
        options: StreamOptions,
    ) -> AssistantMessageEventStream {
        let (reply, receive) = oneshot::channel();
        self.requests
            .send(Request {
                context: context.clone(),
                options,
                reply,
            })
            .unwrap();
        AssistantMessageEventStream::new(futures::stream::once(async move {
            let message = receive
                .await
                .expect("fixture must release the request barrier");
            AssistantMessageEvent::Done {
                reason: message.stop_reason,
                message,
            }
        }))
    }
    fn stream_simple(
        &self,
        model: &Model,
        context: &Context,
        options: SimpleStreamOptions,
    ) -> AssistantMessageEventStream {
        self.stream(model, context, options.base)
    }
}

struct Fixture {
    faux: FauxProviderHandle,
    requests: mpsc::UnboundedReceiver<Request>,
    source: String,
}
impl Fixture {
    fn new() -> Self {
        // Use the faux registry's unique model/api identity, then install a
        // request barrier. No queue position chooses an answer.
        let faux = register_faux_provider(RegisterFauxProviderOptions::default());
        let source = format!("{}-parent-fixture", faux.api());
        let (send, requests) = mpsc::unbounded_channel();
        register_api_provider_with_source(
            Arc::new(Provider {
                api: faux.api().into(),
                requests: send,
            }),
            Some(source.clone()),
        );
        Self {
            faux,
            requests,
            source,
        }
    }
    async fn request(&mut self) -> Request {
        bounded(self.requests.recv())
            .await
            .expect("native child made a request")
    }
    fn answer(&self, request: Request, expected_id: &str, text: &str) {
        assert_eq!(request.options.session_id.as_deref(), Some(expected_id));
        let mut message = faux_assistant_message(vec![faux_text(text)], StopReason::Stop);
        let model = self.faux.get_model();
        message.api = model.api.clone();
        message.provider = model.provider.clone();
        message.model = model.id.clone();
        request
            .reply
            .send(message)
            .expect("child is waiting at its request barrier");
    }
    fn manager(
        &self,
        root: &Path,
        parent: Option<&Path>,
        parent_id: Option<&str>,
    ) -> Arc<SubagentManager> {
        let model = self.faux.get_model().clone();
        let manager = Arc::new(SubagentManager::new(SubagentManagerConfig {
            registry: AgentRegistry::new(
                true,
                crate::load_custom_agents(None, &root.join(".sawyer/agents")),
            ),
            env: Arc::new(NativeEnv::new(root)),
            cwd: root.to_path_buf(),
            parent_system_prompt: NATIVE_PROMPT.to_string(),
            catalog: vec![model.clone()],
            parent_model: model,
            grace_turns: 5,
            default_max_turns: None,
            sessions_root: Some(root.join("sessions")),
            parent_session_path: parent.map(|p| p.to_string_lossy().into_owned()),
            max_concurrent: 4,
            global_skill_roots: Vec::new(),
            user_memory_base: root.join("memory"),
            model_scope: ModelScope::AllowAll,
            system_policy: Some(Arc::from("EXPLICIT POLICY")),
        }));
        manager.set_parent_session_id(parent_id.map(str::to_owned));
        manager
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        unregister_api_providers(&self.source);
        self.faux.unregister();
    }
}

async fn bounded<T>(future: impl std::future::Future<Output = T>) -> T {
    // Expiry fails; it never selects an answer or establishes completion.
    tokio::time::timeout(Duration::from_secs(10), future)
        .await
        .expect("fixture barrier timed out")
}

fn task(request: &Request) -> &str {
    let Some(Message::User(message)) = request.context.messages.last() else {
        panic!("last input is user")
    };
    let UserContent::Text(text) = &message.content else {
        panic!("text task")
    };
    text
}

async fn assert_child_file(root: &Path, record: &SubagentRecord, parent: Option<&Path>) {
    let path = Path::new(record.session_path.as_deref().expect("child file"));
    assert!(path.ends_with(format!("subagents/.runtime/{}.session", record.id)));
    let reopened = sawyer_agent::native_session::open_path(
        &root.join("sessions"),
        root,
        path,
        &child_limits(None, 5).unwrap(),
    )
    .await
    .unwrap();
    let header = reopened.composition.session_metadata().unwrap().0;
    assert_eq!(header.id, record.id);
    assert_eq!(
        header.parent_session_path.as_deref(),
        parent.and_then(Path::to_str)
    );
}

#[tokio::test]
async fn opaque_canonical_parent_survives_child_reopen_and_stored_resume() {
    let mut fixture = Fixture::new();
    let root = tempfile::tempdir().unwrap();
    let parent = root.path().join("parent with spaces 🦀.session");
    let sentinel = b"not JSONL\0\xff";
    std::fs::write(&parent, sentinel).unwrap();
    std::fs::write(root.path().join("input.txt"), "fixture").unwrap();
    let manager = fixture.manager(root.path(), Some(&parent), Some("canonical-parent"));
    let child = manager.clone();
    let run = tokio::spawn(async move {
        child
            .spawn_and_wait(
                "general-purpose",
                "fixture",
                "first task",
                SpawnParams {
                    inherit_context: Some(true),
                    ..Default::default()
                },
                None,
            )
            .await
            .unwrap()
    });
    let request = fixture.request().await;
    let id = request.options.session_id.clone().unwrap();
    assert_eq!(
        request.options.parent_session_id.as_deref(),
        Some("canonical-parent")
    );
    assert_eq!(task(&request), "first task"); // Headless has no context provider.
    assert!(request
        .context
        .system_prompt
        .as_deref()
        .unwrap()
        .starts_with(NATIVE_PROMPT));
    let tools = request.context.tools.as_ref().unwrap();
    assert!(tools.iter().any(|t| t.name == "read"));
    assert!(tools
        .iter()
        .all(|t| t.parameters["properties"]["_call_description"]["type"] == "string"));
    request
        .reply
        .send(faux_assistant_message(
            vec![sawyer_ai::providers::faux::faux_tool_call(
                "read",
                json!({"path":"input.txt", "_call_description":"Reading the test fixture"}),
                "read",
            )],
            StopReason::ToolUse,
        ))
        .unwrap();
    let request = fixture.request().await;
    assert!(
        matches!(request.context.messages.last(), Some(Message::ToolResult(result)) if !result.is_error)
    );
    fixture.answer(request, &id, "first child answer");
    let record = bounded(run).await.unwrap();
    assert_eq!(record.result.as_deref(), Some("first child answer"));
    assert_eq!(std::fs::read(&parent).unwrap(), sentinel);
    assert_child_file(root.path(), &record, Some(&parent)).await;

    std::fs::remove_file(&parent).unwrap();
    let child = manager.clone();
    let resumed_id = id.clone();
    let run = tokio::spawn(async move {
        child
            .resume(&resumed_id, "second task", SpawnParams::default())
            .await
            .unwrap()
    });
    let request = fixture.request().await;
    assert_eq!(
        request.options.parent_session_id.as_deref(),
        Some("canonical-parent")
    );
    assert_eq!(task(&request), "second task");
    assert!(serde_json::to_string(&request.context.messages)
        .unwrap()
        .contains("first child answer"));
    // The provider is blocked inside the first resume. Another caller cannot
    // acquire this child's file or replace the live control handle.
    let competing = bounded(manager.resume(&id, "overlapping task", SpawnParams::default())).await;
    assert_eq!(
        competing.unwrap_err().to_string(),
        format!("sub-agent {id} is already running")
    );
    assert!(fixture.requests.try_recv().is_err());
    assert!(sawyer_agent::native_session::open_path(
        &root.path().join("sessions"),
        root.path(),
        Path::new(record.session_path.as_deref().unwrap()),
        &child_limits(None, 5).unwrap(),
    )
    .await
    .is_err());
    fixture.answer(request, &id, "resumed child answer");
    let resumed = bounded(run).await.unwrap();
    assert_eq!(resumed.result.as_deref(), Some("resumed child answer"));
    assert_eq!(manager.records().len(), 1);
    assert_child_file(root.path(), &record, Some(&parent)).await;
    let stored = manager.get_record(&id).unwrap();
    assert_eq!(stored.status, crate::SubagentStatus::Completed);
    assert_eq!(stored.result.as_deref(), Some("resumed child answer"));
    assert!(!parent.exists());
}

#[tokio::test]
async fn parent_abort_releases_a_foreground_child_worktree_before_returning() {
    let mut fixture = Fixture::new();
    let root = tempfile::tempdir().unwrap();
    sawyer_gitdir::fixture::seed_repository(root.path()).unwrap();
    let manager = fixture.manager(root.path(), None, None);
    let signal = AbortSignal::new();
    let cancel = signal.clone();
    let run = tokio::spawn(async move {
        manager
            .spawn_and_wait(
                "general-purpose",
                "isolated",
                "wait for abort",
                SpawnParams {
                    isolation: Some(IsolationMode::Worktree),
                    ..Default::default()
                },
                Some(signal),
            )
            .await
            .unwrap()
    });
    let request = fixture.request().await;
    let id = request.options.session_id.clone().unwrap();
    let branch = format!("sawyer-agent-{id}");
    let worktrees = || crate::worktree::inspect(root.path(), &["worktree", "list", "--porcelain"]);
    assert!(worktrees().await.contains(&branch));
    cancel.abort();
    let stopped = bounded(run).await.unwrap();
    assert_eq!(stopped.status, SubagentStatus::Stopped);
    assert!(request.reply.is_closed());
    assert!(!worktrees().await.contains(&branch));
    assert!(
        crate::worktree::inspect(root.path(), &["branch", "--list", &branch])
            .await
            .trim()
            .is_empty()
    );
    assert_child_file(root.path(), &stopped, None).await;
}

#[tokio::test]
async fn background_children_route_by_identity_and_wait_for_both_barriers() {
    let mut fixture = Fixture::new();
    let root = tempfile::tempdir().unwrap();
    let parent = root.path().join("absent.session");
    let manager = fixture.manager(root.path(), Some(&parent), Some("parent"));
    let first = manager
        .spawn_background(
            "general-purpose",
            "one",
            "task one",
            SpawnParams::default(),
            None,
        )
        .await
        .unwrap();
    let second = manager
        .spawn_background(
            "general-purpose",
            "two",
            "task two",
            SpawnParams::default(),
            None,
        )
        .await
        .unwrap();
    let mut requests = HashMap::new();
    for _ in 0..2 {
        let request = fixture.request().await;
        assert_eq!(request.options.parent_session_id.as_deref(), Some("parent"));
        assert!(requests
            .insert(request.options.session_id.clone().unwrap(), request)
            .is_none());
    }
    let waiting = manager.wait_for_all();
    futures::pin_mut!(waiting);
    assert!(futures::poll!(&mut waiting).is_pending());
    let request = requests.remove(&second).unwrap();
    assert_eq!(task(&request), "task two");
    fixture.answer(request, &second, "answer two");
    let second_record = bounded(manager.wait_for(&second)).await.unwrap();
    assert_eq!(second_record.result.as_deref(), Some("answer two"));
    assert!(futures::poll!(&mut waiting).is_pending());
    let request = requests.remove(&first).unwrap();
    assert_eq!(task(&request), "task one");
    fixture.answer(request, &first, "answer one");
    bounded(waiting).await;
    assert_eq!(
        manager
            .get_record_snapshot(&first)
            .unwrap()
            .result
            .as_deref(),
        Some("answer one")
    );
    for record in manager.records() {
        assert_child_file(root.path(), &record, Some(&parent)).await;
    }
    assert!(!parent.exists());
}

#[tokio::test]
async fn ephemeral_parent_still_allows_a_persisted_native_child() {
    let mut fixture = Fixture::new();
    let root = tempfile::tempdir().unwrap();
    let manager = fixture.manager(root.path(), None, None);
    let child = manager.clone();
    let run = tokio::spawn(async move {
        child
            .spawn_and_wait(
                "Explore",
                "fixture",
                "ephemeral parent task",
                SpawnParams::default(),
                None,
            )
            .await
            .unwrap()
    });
    let request = fixture.request().await;
    assert!(request.options.parent_session_id.is_none());
    let id = request.options.session_id.clone().unwrap();
    fixture.answer(request, &id, "persisted child answer");
    let record = bounded(run).await.unwrap();
    assert_child_file(root.path(), &record, None).await;
    assert_eq!(
        std::fs::read_dir(
            Path::new(record.session_path.as_ref().unwrap())
                .parent()
                .unwrap()
        )
        .unwrap()
        .filter_map(Result::ok)
        .filter(|p| p.path().extension().is_some_and(|e| e == "session"))
        .count(),
        1
    );
}

#[tokio::test]
async fn custom_append_and_replace_keep_native_tools_and_preload_rules() {
    let mut fixture = Fixture::new();
    let root = tempfile::tempdir().unwrap();
    let agents = root.path().join(".sawyer/agents");
    let skill = root.path().join(".sawyer/skills/selected");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(skill.join("SKILL.md"), "SELECTED SKILL BODY").unwrap();
    for mode in ["append", "replace"] {
        std::fs::write(
            agents.join(format!("{mode}.md")),
            format!(
                "---\nprompt_mode: {mode}\ntools: read\nskills: selected\n---\nCUSTOM {mode} BODY"
            ),
        )
        .unwrap();
    }
    let manager = fixture.manager(root.path(), None, None);
    for mode in ["append", "replace"] {
        for isolated in [false, true] {
            let child = manager.clone();
            let run = tokio::spawn(async move {
                child
                    .spawn_and_wait(
                        mode,
                        "prompt scope",
                        "task",
                        SpawnParams {
                            isolated: Some(isolated),
                            ..Default::default()
                        },
                        None,
                    )
                    .await
                    .unwrap()
            });
            let request = fixture.request().await;
            let system = request.context.system_prompt.as_deref().unwrap();
            assert_eq!(system.starts_with(NATIVE_PROMPT), mode == "append");
            assert_eq!(system.matches("EXPLICIT POLICY").count(), 1);
            assert_eq!(
                system.matches("SELECTED SKILL BODY").count(),
                usize::from(!isolated)
            );
            assert!(system.contains(&format!("CUSTOM {mode} BODY")));
            assert!(!system.contains("open_skill"));
            assert_eq!(
                request
                    .context
                    .tools
                    .as_ref()
                    .unwrap()
                    .iter()
                    .map(|t| t.name.as_str())
                    .collect::<Vec<_>>(),
                ["read"]
            );
            let id = request.options.session_id.clone().unwrap();
            fixture.answer(request, &id, "scoped child answer");
            assert_eq!(
                bounded(run).await.unwrap().result.as_deref(),
                Some("scoped child answer")
            );
        }
    }
}

#[tokio::test]
async fn inheriting_child_reads_the_selected_parent_and_switch_drops_its_old_lease() {
    use sawyer_agent::{
        native_configuration::NativeRunSettings,
        native_session::{self, SessionMode},
    };
    let fixture = Fixture::new();
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("sessions");
    let cwd = temp.path().join("work");
    let limits = NativeRunSettings::new(4, 1).unwrap();
    let source = temp.path().join("old.jsonl");
    let header =
        json!({"type":"session","version":3,"id":"parent-old","timestamp":"old","cwd":"/work"});
    let entry = json!({"type":"message","id":"m","parentId":null,"timestamp":"old",
        "message":{"role":"user","content":"committed parent text","timestamp":1}});
    std::fs::write(&source, format!("{header}\n{entry}\n")).unwrap();
    let prior = native_session::open(
        &root,
        &cwd,
        SessionMode::Open(source.display().to_string()),
        &limits,
    )
    .await
    .unwrap();
    let manager = fixture.manager(&root, None, None);
    manager.bind_parent_session(&prior);
    let prior_path = prior.location.unwrap().path;
    drop(prior.composition);
    let captured = manager.lock_state().parent.clone();
    let prefix = captured.task_prompt(true, "task").unwrap();
    assert_eq!(
        prefix,
        "# Parent Conversation Context\n\n[User]: committed parent text\n\n--- # Your Task\n\ntask"
    );
    assert_eq!(captured.task_prompt(false, "task").unwrap(), "task");
    let current = native_session::open(&root, &cwd, SessionMode::New, &limits)
        .await
        .unwrap();
    manager.bind_parent_session(&current);
    assert_eq!(captured.id.as_deref(), Some("parent-old"));
    assert_eq!(captured.path.as_deref(), prior_path.to_str());
    assert_eq!(captured.task_prompt(true, "task").unwrap(), prefix);
    drop(captured);
    assert_eq!(
        manager
            .lock_state()
            .parent
            .task_prompt(true, "task")
            .unwrap(),
        "task"
    );
    assert!(native_session::open(
        &root,
        &cwd,
        SessionMode::Open(prior_path.display().to_string()),
        &limits
    )
    .await
    .is_ok());
}

/// The parent's committed tool result is also what a fresh process uses to
/// decide whether a finished child's notification is still owed.
#[tokio::test]
async fn child_status_poll_keeps_delivery_and_reopen_consumes_only_a_terminal_read() {
    use futures::StreamExt;
    use sawyer_agent::{
        composition::StartOutcome,
        native_admission::{start_native, HeldAction},
        native_configuration::{self, NativeControllerInputs, NativeModelSettings},
        native_session::{open, SessionMode},
        SessionIds, ToolExecutionMode,
    };
    use sawyer_ai::providers::faux::faux_tool_call;

    for terminal_read in [false, true] {
        let mut fixture = Fixture::new();
        let root = tempfile::tempdir().unwrap();
        let sessions = root.path().join("sessions");
        let limits = child_limits(None, 5).unwrap();
        let open_parent = || {
            open(
                &sessions,
                root.path(),
                SessionMode::Resume("parent".into()),
                &limits,
            )
        };
        let parent = open_parent().await.unwrap();
        let manager = fixture.manager(root.path(), None, None);
        manager.bind_parent_session(&parent);
        let (tx, _batches) = mpsc::unbounded_channel();
        manager.set_on_complete(
            JoinMode::Smart,
            Duration::from_millis(5),
            Box::new(move |rows| {
                tx.send(rows).unwrap();
            }),
        );
        let model = fixture.faux.get_model().clone();
        let mode = ToolExecutionMode::Parallel;
        let jobs = parent
            .composition
            .create_job_supervisor(sawyer_agent::JobLimits::default());
        let (clock, delay) = native_configuration::production_timing();
        let config = native_configuration::configuration(
            NativeControllerInputs {
                provider: sawyer_ai::get_api_provider(&model.api).unwrap(),
                model: NativeModelSettings {
                    model,
                    reasoning: None,
                    temperature: None,
                    max_tokens: None,
                    session: SessionIds {
                        session_id: Some("parent".into()),
                        parent_session_id: None,
                    },
                    subagent_tag: None,
                },
                system: "test parent".into(),
                tools: native_configuration::NativeTools::fixed(vec![
                    sawyer_tools::native_tool::adapt_native_tool(
                        Arc::new(crate::AgentLaunchTool::new(manager.clone())),
                        mode,
                    )
                    .into(),
                ])
                .expect("a valid tool list"),
                tool_mode: mode,
                job_timeout: Some(Duration::from_secs(30)),
                jobs: Some(jobs.clone()),
                compaction: None,
                skills: None,
            },
            clock,
            delay,
        );
        let prompt = UserMessage {
            content: UserContent::Text("check child".into()),
            timestamp: 1,
        };
        let StartOutcome::Started { stream, .. } =
            start_native(&parent.composition, prompt, HeldAction::Refuse, config).unwrap()
        else {
            panic!("parent did not start")
        };
        let drain = tokio::spawn(stream.collect::<Vec<_>>());
        let mut req = fixture.request().await;
        let tools = req.context.tools.as_ref().unwrap();
        let agent = tools.iter().find(|t| t.name == "agent").unwrap();
        assert_eq!(
            agent.parameters["properties"]["description"]["type"],
            "string"
        );
        assert!(agent.parameters["properties"]
            .get("run_in_background")
            .is_none());
        assert!(tools.iter().any(|t| t.name == "manage_job"));
        assert!(tools
            .iter()
            .all(|t| t.parameters["properties"]["_call_description"]["type"] == "string"));
        req.reply
            .send(faux_assistant_message(
                vec![faux_tool_call(
                    "agent",
                    json!({
                        "prompt":"child task",
                        "description":"Task title",
                        "subagent_type":"general-purpose",
                        "_call_description":"Ask a child to inspect the project"
                    }),
                    "launch",
                )],
                StopReason::ToolUse,
            ))
            .unwrap();
        let first = fixture.request().await;
        let second = fixture.request().await;
        let child;
        (req, child) = if first.options.session_id.as_deref() == Some("parent") {
            (first, second)
        } else {
            (second, first)
        };
        let id = child.options.session_id.clone().unwrap();
        assert_eq!(manager.get_record(&id).unwrap().description, "Task title");
        let mut child_request = Some(child);
        if terminal_read {
            fixture.answer(child_request.take().unwrap(), &id, "child final");
            bounded(manager.wait_for(&id)).await.unwrap();
            // Wait for JobSupervisor to observe task completion.
            while jobs
                .job_output(&id)
                .map(|o| o.status == "running" || o.status == "queued")
                .unwrap_or(true)
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
        for n in 0..if terminal_read { 2 } else { 1 } {
            let msg = faux_assistant_message(
                vec![faux_tool_call(
                    "manage_job",
                    json!({
                        "action": "output",
                        "job_id": id,
                        "_call_description": "Check child status"
                    }),
                    format!("call-{n}"),
                )],
                StopReason::ToolUse,
            );
            req.reply.send(msg).unwrap();
            req = fixture.request().await;
            let Some(Message::ToolResult(result)) = req.context.messages.last() else {
                panic!("expected paired tool result")
            };
            let [sawyer_ai::InputContent::Text(text)] = result.content.as_slice() else {
                panic!("expected tool text")
            };
            let expected = if terminal_read {
                "child final"
            } else {
                "running"
            };
            assert!(text.text.contains(expected), "{}", text.text);
        }
        fixture.answer(req, "parent", "done");
        bounded(drain).await.unwrap();
        if let Some(request) = child_request {
            fixture.answer(request, &id, "child final");
            bounded(manager.wait_for(&id)).await.unwrap();
            while jobs
                .job_output(&id)
                .map(|o| o.status == "running" || o.status == "queued")
                .unwrap_or(true)
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
        if terminal_read {
            // Deliver consumed job completion so its durable job state closes.
            let _ = jobs.deliver_pending(false).unwrap();
        }
        drop(jobs);
        drop(manager);
        drop(parent);
        for _ in 0..2 {
            let reopened = open_parent().await.unwrap();
            let history = reopened.composition.idle_history().unwrap();
            let reports: Vec<_> = history.pending_child_reports().collect();
            assert_eq!(reports.len(), usize::from(!terminal_read));
            if !terminal_read {
                assert!(reports[0].contains("child final"));
            }
        }
    }
}
