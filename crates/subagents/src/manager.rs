//! [`SubagentManager`] owns sub-agent records and runs child spawns.
//!
//! Foreground spawns execute through [`SubagentManager::spawn_and_wait`].
//! Background spawns execute through [`SubagentManager::spawn_background`] on
//! `tokio::spawn` tasks up to `max_concurrent`, with excess runs queued FIFO.
//! Both paths share [`SubagentManager::prepare`].
//!
//! Waiters ([`SubagentManager::wait_for`] and [`SubagentManager::wait_for_all`])
//! sleep on a [`tokio::sync::Notify`] instead of polling. External callbacks
//! never run while any manager mutex is held.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sawyer_agent::native_session::{ChildHistory, OpenedSession};
use sawyer_ai::{AbortSignal, Message, Model, ThinkingLevel, UserContent, UserMessage};
use sawyer_skills::PreloadedSkill;
use sawyer_tools::native_tool::{RemoteTool, SelectedTool};
use sawyer_tools::{ExecutionEnv, LocalToolMode, NativeEnv, ToolProgressSender};
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::Notify;

use crate::config::{AgentConfig, IsolationMode, JoinMode, MemoryScope, ModelTier};
use crate::context::{build_parent_context, context_from_turns, DEFAULT_PARENT_CONTEXT_TOKENS};
use crate::env::detect_env;
use crate::error::SubagentError;
use crate::group_join::{spawn_joiner, JoinMsg};
use crate::invocation::{resolve_invocation, SpawnParams};
use crate::memory::{build_memory_block, build_read_only_memory_block};
use crate::model_resolve::{resolve_fast_model, resolve_model};
use crate::model_scope::ModelScope;
use crate::progress::progress_result;
use crate::prompts::build_agent_system_prompt;
use crate::record::{AgentActivity, AgentInvocation, SubagentRecord, SubagentStatus};
use crate::registry::AgentRegistry;
use crate::runner::{child_limits, run_subagent, RecordSink, RunSpec};
use crate::scope::{is_read_only, scoped_child_tools};
use crate::worktree::{create_managed, finalize_worktree, prune_orphans, Checkout};

/// Completion callback fired with a non-empty batch of terminal records.
///
/// Under [`JoinMode::Async`] each call carries one record. Under
/// [`JoinMode::Smart`] the group-join task consolidates parallel completions.
pub type OnComplete = Box<dyn Fn(Vec<SubagentRecord>) + Send + Sync>;

/// Live-progress callback fired with a record snapshot on each background advance.
pub type OnProgress = Box<dyn Fn(SubagentRecord) + Send + Sync>;

/// Supplies the parent conversation branch for `inherit_context`.
pub type ParentContextProvider = Box<dyn Fn() -> Vec<Message> + Send + Sync>;

/// Configuration for creating a [`SubagentManager`].
pub struct SubagentManagerConfig {
    pub registry: AgentRegistry,
    pub env: Arc<dyn ExecutionEnv>,
    pub cwd: PathBuf,
    pub parent_system_prompt: String,
    pub catalog: Vec<Model>,
    pub parent_model: Model,
    pub grace_turns: usize,
    pub default_max_turns: Option<usize>,
    pub sessions_root: Option<PathBuf>,
    pub parent_session_path: Option<String>,
    pub max_concurrent: usize,
    pub global_skill_roots: Vec<PathBuf>,
    pub user_memory_base: PathBuf,
    pub model_scope: ModelScope,
    pub system_policy: Option<Arc<str>>,
}

#[derive(Clone)]
enum CompletionSink {
    None,
    Smart(UnboundedSender<JoinMsg>),
    Async(Arc<dyn Fn(Vec<SubagentRecord>) + Send + Sync>),
}

type SharedProgressCallback = Arc<dyn Fn(SubagentRecord) + Send + Sync>;

enum ParentHistory {
    Messages(ParentContextProvider),
    Session(sawyer_agent::composition::Composition),
}

impl ParentHistory {
    fn prefix(&self) -> Result<String, SubagentError> {
        match self {
            Self::Messages(provider) => {
                let messages = provider();
                Ok(if messages.is_empty() {
                    String::new()
                } else {
                    build_parent_context(&messages)
                })
            }
            Self::Session(session) => {
                let history = session
                    .committed_history()
                    .map_err(|e| SubagentError::Session(e.to_string()))?;
                if history.message_count() == 0 {
                    return Ok(String::new());
                }
                context_from_turns(history.messages(), DEFAULT_PARENT_CONTEXT_TOKENS)
                    .map_err(SubagentError::Session)
            }
        }
    }
}

/// Live control handles for one child: its abort signal and steering queue.
struct ChildHandle {
    signal: AbortSignal,
    steering: UnboundedSender<UserMessage>,
}

/// Background run waiting on the concurrency limit.
struct PendingRun {
    spec: RunSpec,
    session: OpenedSession,
    worktree: Option<Checkout>,
}

/// Owns the registry, runtime wiring, and live records for one parent session.
pub struct SubagentManager {
    remote_tools: HashMap<String, Arc<RemoteTool>>,
    /// When set, caps every spawned child to a subset of the parent's permitted
    /// tool names so a read-only parent cannot spawn a write-capable child.
    parent_tool_cap: Option<Vec<String>>,
    local_mode: LocalToolMode,
    excluded_env: Option<String>,
    registry: AgentRegistry,
    env: Arc<dyn ExecutionEnv>,
    cwd: PathBuf,
    parent_system_prompt: String,
    system_policy: Option<Arc<str>>,
    grace_turns: usize,
    /// Default soft turn limit when neither config nor params specify one.
    default_max_turns: Option<usize>,
    /// Maximum number of background runs that can execute at once.
    max_concurrent: usize,
    /// Directory for persisted child sessions (`None` disables persistence).
    sessions_root: Option<PathBuf>,
    /// Global skill-preload roots appended after project roots.
    global_skill_roots: Vec<PathBuf>,
    /// Base directory for user-scope persistent agent memory.
    user_memory_base: PathBuf,
    /// Allow-set for caller-supplied sub-agent model overrides.
    model_scope: ModelScope,
    /// Completion sink or group-join sender for background runs.
    on_complete: Mutex<CompletionSink>,
    /// Live-progress callback for background runs.
    on_progress: Mutex<Option<SharedProgressCallback>>,
    /// Broadcast signal for `wait_for` and `wait_for_all` state transitions.
    notify: Notify,
    state: Mutex<State>,
}

#[derive(Clone)]
struct FinishedChild {
    session: ChildHistory,
    /// Message offset where this invocation began.
    prior_messages: usize,
}

struct State {
    catalog: Vec<Model>,
    parent_model: Model,
    parent: ParentBinding,
    /// Live and completed records stored by value to avoid nested locks.
    records: HashMap<String, SubagentRecord>,
    /// Per-id abort signal and steering queue.
    handles: HashMap<String, ChildHandle>,
    /// Captured child histories for resume and verbose inspection.
    histories: HashMap<String, FinishedChild>,
    /// Background runs over the concurrency limit, by id (FIFO).
    queue: VecDeque<String>,
    /// Ready-to-launch payloads for queued runs.
    pending: HashMap<String, PendingRun>,
    /// Count of background runs currently executing.
    running: usize,
}

/// Captured together before spawn can yield so parent switches stay atomic.
#[derive(Clone)]
struct ParentBinding {
    folder: Option<PathBuf>,
    path: Option<String>,
    id: Option<String>,
    history: Option<Arc<ParentHistory>>,
}

impl ParentBinding {
    fn task_prompt(&self, inherit: bool, task: &str) -> Result<String, SubagentError> {
        if inherit {
            if let Some(source) = &self.history {
                let mut prefix = source.prefix()?;
                prefix.push_str(task);
                return Ok(prefix);
            }
        }
        Ok(task.to_owned())
    }
}

/// Resolved spawn metadata computed before any worktree or filesystem walk.
struct ResolvedSpawn {
    config: AgentConfig,
    model: Model,
    reasoning: Option<ThinkingLevel>,
    soft_max_turns: Option<usize>,
    invocation_snapshot: AgentInvocation,
    parent: ParentBinding,
    memory: Option<MemoryScope>,
}

/// Fully assembled spawn inputs for resume and unit tests.
struct Assembly {
    model: Model,
    tools: Vec<SelectedTool>,
    system_prompt: String,
    reasoning: Option<ThinkingLevel>,
    soft_max_turns: Option<usize>,
    invocation_snapshot: AgentInvocation,
}

/// Spawn prepared up to launch: id, opened session, run spec, and worktree.
struct Prepared {
    id: String,
    session: OpenedSession,
    spec: RunSpec,
    worktree: Option<Checkout>,
}

struct ForegroundRecordSink<'a> {
    manager: &'a SubagentManager,
    id: String,
    on_update: Option<ToolProgressSender>,
}

impl RecordSink for ForegroundRecordSink<'_> {
    fn record_id(&self) -> &str {
        &self.id
    }

    fn update(&mut self, notify: bool, f: impl FnOnce(&mut SubagentRecord)) {
        let snapshot = {
            let mut state = self.manager.lock_state();
            match state.records.get_mut(&self.id) {
                Some(rec) => {
                    f(rec);
                    notify.then(|| rec.clone())
                }
                None => None,
            }
        };
        if let Some(snap) = snapshot {
            if let Some(tx) = &self.on_update {
                let _ = tx.unbounded_send(progress_result(&snap));
            }
            self.manager.fire_on_progress(snap);
        }
    }
}

struct BackgroundRecordSink {
    manager: Arc<SubagentManager>,
    id: String,
}

impl RecordSink for BackgroundRecordSink {
    fn record_id(&self) -> &str {
        &self.id
    }

    fn update(&mut self, notify: bool, f: impl FnOnce(&mut SubagentRecord)) {
        let snapshot = {
            let mut state = self.manager.lock_state();
            match state.records.get_mut(&self.id) {
                Some(rec) => {
                    f(rec);
                    notify.then(|| rec.clone())
                }
                None => None,
            }
        };
        if let Some(snap) = snapshot {
            self.manager.fire_on_progress(snap);
        }
    }
}

impl SubagentManager {
    pub fn with_launch_tools(mut self, tools: HashMap<String, Arc<RemoteTool>>) -> Self {
        self.remote_tools = tools;
        self
    }

    /// Restrict every child agent to a subset of the parent's permitted tools.
    pub fn with_parent_tool_cap(mut self, allowed: Vec<String>) -> Self {
        self.parent_tool_cap = Some(allowed);
        self
    }

    /// Apply the parent's tool selection and Bash restrictions to child sessions.
    pub fn with_local_mode(mut self, mode: LocalToolMode) -> Self {
        self.local_mode = mode;
        self
    }

    /// Configure standalone local tools with the parent credential policy.
    pub fn with_local_tools(mut self, key_env: Option<&str>) -> Self {
        self.remote_tools.clear();
        self.excluded_env = key_env.map(str::to_owned);
        self
    }

    /// Create a manager from [`SubagentManagerConfig`].
    ///
    /// A `max_concurrent` value of 0 is normalized to 1.
    pub fn new(config: SubagentManagerConfig) -> Self {
        Self {
            registry: config.registry,
            remote_tools: HashMap::new(),
            parent_tool_cap: None,
            local_mode: LocalToolMode::Default,
            excluded_env: None,
            env: config.env,
            cwd: config.cwd,
            parent_system_prompt: config.parent_system_prompt,
            system_policy: config.system_policy,
            grace_turns: config.grace_turns,
            default_max_turns: config.default_max_turns,
            max_concurrent: config.max_concurrent.max(1),
            sessions_root: config.sessions_root,
            global_skill_roots: config.global_skill_roots,
            user_memory_base: config.user_memory_base,
            model_scope: config.model_scope,
            on_complete: Mutex::new(CompletionSink::None),
            on_progress: Mutex::new(None),
            notify: Notify::new(),
            state: Mutex::new(State {
                catalog: config.catalog,
                parent_model: config.parent_model,
                parent: ParentBinding {
                    folder: None,
                    path: config.parent_session_path,
                    id: None,
                    history: None,
                },
                records: HashMap::new(),
                handles: HashMap::new(),
                histories: HashMap::new(),
                queue: VecDeque::new(),
                pending: HashMap::new(),
                running: 0,
            }),
        }
    }

    /// Preload the agent's named skills off the async reactor.
    ///
    /// Project roots (`<cwd>/.sawyer/skills`, `<cwd>/.agents/skills`,
    /// `<cwd>/.claude/skills`) take precedence over global roots.
    /// `isolated` suppresses preload and returns an empty list.
    async fn preload_skills_for(
        &self,
        config: &AgentConfig,
        cwd: &Path,
        isolated: bool,
    ) -> Result<Vec<PreloadedSkill>, SubagentError> {
        if isolated {
            return Ok(Vec::new());
        }
        let Some(names) = config.skills.as_deref() else {
            return Ok(Vec::new());
        };
        if names.is_empty() {
            return Ok(Vec::new());
        }
        let names = names.to_vec();
        let mut roots = vec![
            cwd.join(".sawyer").join("skills"),
            cwd.join(".agents").join("skills"),
            // Compatibility root with lowest project precedence.
            cwd.join(".claude").join("skills"),
        ];
        roots.extend(self.global_skill_roots.iter().cloned());
        run_blocking(move || sawyer_skills::preload_skills(&names, &roots)).await
    }

    /// Build the `# Agent Memory` block off the async reactor.
    ///
    /// Project and local scopes resolve against `memory_cwd`, which is always
    /// the project cwd so memory survives ephemeral worktree teardown.
    async fn memory_block_for(
        &self,
        config: &AgentConfig,
        memory: Option<MemoryScope>,
        read_only: bool,
        memory_cwd: &Path,
    ) -> Result<Option<String>, SubagentError> {
        let Some(scope) = memory else {
            return Ok(None);
        };
        let user_base = self.user_memory_base.clone();
        let memory_cwd = memory_cwd.to_path_buf();
        let agent_name = config.name.clone();
        let block = run_blocking(move || {
            if read_only {
                build_read_only_memory_block(&user_base, &memory_cwd, scope, &agent_name)
            } else {
                build_memory_block(&user_base, &memory_cwd, scope, &agent_name)
            }
        })
        .await??;
        Ok(Some(block))
    }

    /// Lock the manager state using the unified poison-recovery policy.
    fn lock_state(&self) -> MutexGuard<'_, State> {
        lock_unpoisoned(&self.state)
    }

    /// Install the completion sink for background runs.
    ///
    /// Under [`JoinMode::Smart`] a spawned joiner task batches parallel
    /// completions. Under [`JoinMode::Async`] the callback fires per child.
    pub fn set_on_complete(
        &self,
        join_mode: JoinMode,
        group_timeout: Duration,
        on_complete: OnComplete,
    ) {
        let sink = match join_mode {
            JoinMode::Smart => CompletionSink::Smart(spawn_joiner(on_complete, group_timeout)),
            JoinMode::Async => CompletionSink::Async(Arc::from(on_complete)),
        };
        *lock_unpoisoned(&self.on_complete) = sink;
    }

    /// Install the live-progress sink for background runs.
    pub fn set_on_progress(&self, on_progress: OnProgress) {
        *lock_unpoisoned(&self.on_progress) = Some(Arc::from(on_progress));
    }

    /// Install the parent-context provider for `inherit_context`.
    pub fn set_parent_context_provider(&self, provider: ParentContextProvider) {
        self.lock_state().parent.history = Some(Arc::new(ParentHistory::Messages(provider)));
    }

    /// Switch the source for registrations, inherited context, and request
    /// identity in one step. Already prepared children keep their own parent.
    pub fn bind_parent_session(&self, session: &OpenedSession) {
        session.composition.enable_child_continuations();
        self.lock_state().parent = ParentBinding {
            folder: session.location.as_ref().map(|l| l.folder.clone()),
            path: session
                .location
                .as_ref()
                .map(|l| l.path.to_string_lossy().into_owned()),
            id: session.location.as_ref().map(|l| l.id.clone()),
            history: Some(Arc::new(ParentHistory::Session(
                session.composition.clone(),
            ))),
        };
    }

    /// Update the parent's current model so later spawns inherit it.
    pub fn set_parent_model(&self, model: Model) {
        self.lock_state().parent_model = model;
    }

    /// Update the parent session id sent on new child requests.
    pub fn set_parent_session_id(&self, id: Option<String>) {
        self.lock_state().parent.id = id;
    }

    fn parent_session_id(&self) -> Option<String> {
        self.lock_state().parent.id.clone()
    }

    /// Replace the live model catalog.
    pub fn set_catalog(&self, catalog: Vec<Model>) {
        self.lock_state().catalog = catalog;
    }

    /// Return a snapshot of the record for `id`, if it exists.
    pub fn get_record(&self, id: &str) -> Option<SubagentRecord> {
        self.lock_state().records.get(id).cloned()
    }

    /// Return snapshots of all records, most recent first.
    pub fn records(&self) -> Vec<SubagentRecord> {
        let s = self.lock_state();
        let mut out: Vec<SubagentRecord> = s.records.values().cloned().collect();
        out.sort_by_key(|r| std::cmp::Reverse(r.started_at));
        out
    }

    /// Return available agent type names for the `Agent` tool listing.
    pub fn available_types(&self) -> Vec<String> {
        self.registry
            .available_types()
            .into_iter()
            .map(str::to_string)
            .collect()
    }

    /// Spawn a sub-agent in the foreground and wait for its terminal record.
    pub async fn spawn_and_wait(
        &self,
        agent_type: &str,
        description: &str,
        prompt: &str,
        params: SpawnParams,
        signal: Option<AbortSignal>,
    ) -> Result<SubagentRecord, SubagentError> {
        self.run_spawn(agent_type, description, prompt, params, signal, None)
            .await
    }

    /// Like [`Self::spawn_and_wait`], streaming live progress to `on_update`.
    pub async fn spawn_and_wait_streaming(
        &self,
        agent_type: &str,
        description: &str,
        prompt: &str,
        params: SpawnParams,
        signal: Option<AbortSignal>,
        on_update: ToolProgressSender,
    ) -> Result<SubagentRecord, SubagentError> {
        self.run_spawn(
            agent_type,
            description,
            prompt,
            params,
            signal,
            Some(on_update),
        )
        .await
    }

    /// Spawn a sub-agent under a runtime-allocated job ID and run to completion,
    /// streaming progress updates to both `on_update` and `on_progress`.
    #[allow(clippy::too_many_arguments)]
    pub async fn spawn_for_job(
        &self,
        job_id: Option<&str>,
        agent_type: &str,
        description: &str,
        prompt: &str,
        params: SpawnParams,
        signal: Option<AbortSignal>,
        on_update: Option<ToolProgressSender>,
    ) -> Result<SubagentRecord, SubagentError> {
        self.run_spawn_with_id(
            job_id,
            agent_type,
            description,
            prompt,
            params,
            signal,
            on_update,
        )
        .await
    }

    /// Return `(name, description)` pairs for all available agent types.
    pub fn type_listing(&self) -> Vec<(String, String)> {
        self.registry
            .available_types()
            .into_iter()
            .filter_map(|name| {
                self.registry
                    .resolve(name)
                    .map(|c| (name.to_string(), c.description.clone()))
            })
            .collect()
    }

    async fn run_spawn(
        &self,
        agent_type: &str,
        description: &str,
        prompt: &str,
        params: SpawnParams,
        signal: Option<AbortSignal>,
        on_update: Option<ToolProgressSender>,
    ) -> Result<SubagentRecord, SubagentError> {
        self.run_spawn_with_id(
            None,
            agent_type,
            description,
            prompt,
            params,
            signal,
            on_update,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_spawn_with_id(
        &self,
        preferred_id: Option<&str>,
        agent_type: &str,
        description: &str,
        prompt: &str,
        params: SpawnParams,
        signal: Option<AbortSignal>,
        on_update: Option<ToolProgressSender>,
    ) -> Result<SubagentRecord, SubagentError> {
        let Prepared {
            id,
            session,
            spec,
            worktree,
        } = self
            .prepare_with_id(
                preferred_id,
                agent_type,
                description,
                prompt,
                params,
                signal,
                false,
            )
            .await?;

        if let Some(snap) = self.get_record_snapshot(&id) {
            self.fire_on_progress(snap);
        }
        let mut sink = ForegroundRecordSink {
            manager: self,
            id: id.clone(),
            on_update,
        };
        run_subagent(spec, &mut sink, &session).await;
        self.finalize_isolation(&id, &worktree, None).await;
        self.close_child(&id, session, 0);

        let final_rec = self
            .get_record_snapshot(&id)
            .ok_or_else(|| SubagentError::NotFound(id.clone()))?;
        self.fire_on_progress(final_rec.clone());
        Ok(final_rec)
    }

    /// Spawn a sub-agent in the background and return its id immediately.
    ///
    /// Runs execute up to `max_concurrent`. Excess runs enter the FIFO queue.
    pub async fn spawn_background(
        self: &Arc<Self>,
        agent_type: &str,
        description: &str,
        prompt: &str,
        params: SpawnParams,
        parent_signal: Option<AbortSignal>,
    ) -> Result<String, SubagentError> {
        let Prepared {
            id,
            session,
            spec,
            worktree,
        } = self
            .prepare(agent_type, description, prompt, params, parent_signal, true)
            .await?;

        // Announce to the group-join task before launch or queue so `Register`
        // always precedes `Completed`.
        self.register_with_joiner(&id);

        enum Dispatch {
            Launch(Box<PendingRun>),
            Queued(Option<Box<SubagentRecord>>),
        }

        // Decide launch vs queue under one lock so a finishing child cannot miss
        // a newly queued run.
        let dispatch = {
            let mut s = self.lock_state();
            if s.running < self.max_concurrent {
                s.running += 1;
                Dispatch::Launch(Box::new(PendingRun {
                    spec,
                    session,
                    worktree,
                }))
            } else {
                let snap = s.records.get_mut(&id).map(|rec| {
                    rec.status = SubagentStatus::Queued;
                    Box::new(rec.clone())
                });
                s.pending.insert(
                    id.clone(),
                    PendingRun {
                        spec,
                        session,
                        worktree,
                    },
                );
                s.queue.push_back(id.clone());
                Dispatch::Queued(snap)
            }
        };

        match dispatch {
            Dispatch::Launch(job) => {
                self.launch(id.clone(), job.spec, job.session, job.worktree);
            }
            Dispatch::Queued(Some(snap)) => {
                self.fire_on_progress(*snap);
            }
            Dispatch::Queued(None) => {}
        }
        Ok(id)
    }

    /// Resolve a type name, falling back to `general-purpose` when unknown.
    fn resolve_config(&self, agent_type: &str) -> Option<AgentConfig> {
        self.registry
            .resolve(agent_type)
            .or_else(|| self.registry.resolve("general-purpose"))
            .cloned()
    }

    /// Resolve config, invocation, model, and scope without touching the filesystem.
    fn resolve_spawn(
        &self,
        agent_type: &str,
        params: &SpawnParams,
    ) -> Result<ResolvedSpawn, SubagentError> {
        let (catalog, parent_model, parent) = {
            let s = self.lock_state();
            (s.catalog.clone(), s.parent_model.clone(), s.parent.clone())
        };

        let config = self
            .resolve_config(agent_type)
            .ok_or_else(|| SubagentError::UnknownAgentType(agent_type.to_string()))?;
        let invocation = resolve_invocation(&config, params);

        // Model resolution order:
        // 1. Explicit frontmatter or caller model (`invocation.model_input`).
        //    A caller model fails hard on miss. A frontmatter model falls back
        //    to the parent model on miss.
        // 2. Agent `model_tier`, which picks an allowed lower-cost model.
        // 3. Inherit the parent model.
        let model = match &invocation.model_input {
            Some(input) => match resolve_model(input, &catalog) {
                Ok(m) => m,
                Err(e) if invocation.model_from_params => {
                    return Err(SubagentError::ModelNotFound(e));
                }
                Err(_) => parent_model.clone(),
            },
            None => match config.model_tier {
                ModelTier::Fast => resolve_fast_model(&parent_model, &catalog, &self.model_scope)
                    .unwrap_or_else(|| parent_model.clone()),
                ModelTier::Inherit => parent_model.clone(),
            },
        };

        if invocation.model_from_params && !self.model_scope.allows(&model) {
            let sources = self.model_scope.pattern_sources();
            let detail = if sources.is_empty() {
                "the enabledModels allow-set is empty or misconfigured, so no \
                 caller-supplied model is permitted"
                    .to_string()
            } else {
                format!("allowed (enabledModels): {}", sources.join(", "))
            };
            return Err(SubagentError::ModelNotPermitted {
                provider: model.provider,
                id: model.id,
                detail,
            });
        }

        let soft_max_turns = normalize_turns(invocation.max_turns.or(self.default_max_turns));
        let model_name = (model.id != parent_model.id).then(|| short_model_label(&model));

        let invocation_snapshot = AgentInvocation {
            model_name,
            thinking: invocation.thinking,
            max_turns: soft_max_turns,
            isolated: invocation.isolated,
            inherit_context: invocation.inherit_context,
            run_in_background: invocation.run_in_background,
            isolation: invocation.isolation,
        };

        Ok(ResolvedSpawn {
            config,
            model,
            reasoning: invocation.thinking,
            soft_max_turns,
            invocation_snapshot,
            parent,
            memory: invocation.memory,
        })
    }

    /// Build scoped tools, environment metadata, preloaded skills, memory block,
    /// and system prompt once against the final run directory.
    async fn build_environment(
        &self,
        resolved: &ResolvedSpawn,
        run_cwd: &Path,
        child_env: Arc<dyn ExecutionEnv>,
    ) -> Result<(Vec<SelectedTool>, String), SubagentError> {
        let tool_names = self.registry.tools_for_config(&resolved.config);
        let disallowed = resolved.config.disallowed_tools.clone().unwrap_or_default();
        let mut tools = scoped_child_tools(
            &tool_names,
            &disallowed,
            self.parent_tool_cap.as_deref(),
            self.local_mode == LocalToolMode::ReadOnlyBash,
            child_env.clone(),
            &self.remote_tools,
        );

        let env_info = detect_env(run_cwd, child_env.as_ref()).await;
        let skill_blocks = self
            .preload_skills_for(
                &resolved.config,
                run_cwd,
                resolved.invocation_snapshot.isolated,
            )
            .await?;
        // Read-only iff the scoped tool set has neither `write` nor `edit`.
        let read_only = !tools
            .iter()
            .any(|t| t.name() == "write" || t.name() == "edit");
        if !read_only && resolved.config.builtin_tool_names.is_none() {
            self.local_mode.take_plan_search(&mut tools);
        }
        // Memory resolves against the project cwd so it persists after worktree teardown.
        let memory_block = self
            .memory_block_for(&resolved.config, resolved.memory, read_only, &self.cwd)
            .await?;
        let system_prompt = build_agent_system_prompt(
            &resolved.config,
            run_cwd,
            &env_info,
            &self.parent_system_prompt,
            memory_block.as_deref(),
            &skill_blocks,
            self.system_policy.as_deref(),
        );
        Ok((tools, system_prompt))
    }

    /// Assemble spawn inputs against the manager's default cwd and env.
    async fn assemble(
        &self,
        agent_type: &str,
        params: &SpawnParams,
    ) -> Result<Assembly, SubagentError> {
        let resolved = self.resolve_spawn(agent_type, params)?;
        let (tools, system_prompt) = self
            .build_environment(&resolved, &self.cwd, self.env.clone())
            .await?;
        Ok(Assembly {
            model: resolved.model,
            tools,
            system_prompt,
            reasoning: resolved.reasoning,
            soft_max_turns: resolved.soft_max_turns,
            invocation_snapshot: resolved.invocation_snapshot,
        })
    }

    /// Prepare a spawn up to launch.
    ///
    /// Worktree creation runs before building tools, environment metadata,
    /// preloaded skills, memory, and the system prompt so those steps execute once.
    async fn prepare(
        &self,
        agent_type: &str,
        description: &str,
        prompt: &str,
        params: SpawnParams,
        signal: Option<AbortSignal>,
        background: bool,
    ) -> Result<Prepared, SubagentError> {
        self.prepare_with_id(
            None,
            agent_type,
            description,
            prompt,
            params,
            signal,
            background,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn prepare_with_id(
        &self,
        preferred_id: Option<&str>,
        agent_type: &str,
        description: &str,
        prompt: &str,
        params: SpawnParams,
        signal: Option<AbortSignal>,
        background: bool,
    ) -> Result<Prepared, SubagentError> {
        let resolved = self.resolve_spawn(agent_type, &params)?;

        // Fail before creating a worktree, child session, or manager record if
        // the requested parent history cannot be read.
        let prompt = resolved
            .parent
            .task_prompt(resolved.invocation_snapshot.inherit_context, prompt)?;

        let limits = child_limits(resolved.soft_max_turns, self.grace_turns)?;
        let id = preferred_id.map(str::to_owned).unwrap_or_else(new_id);

        // Create any isolation worktree before computing tools and prompt so
        // everything builds once against the final run directory.
        let (run_cwd, child_env, worktree) =
            if resolved.invocation_snapshot.isolation == Some(IsolationMode::Worktree) {
                if self.parent_tool_cap.as_deref().is_some_and(is_read_only) {
                    return Err(SubagentError::Worktree(
                        "read-only parent cannot spawn a worktree-isolated subagent".into(),
                    ));
                }
                let checkout = create_managed(&self.env, &self.cwd, &id).await?;
                let path = checkout.path.clone();
                let child_env: Arc<dyn ExecutionEnv> =
                    Arc::new(NativeEnv::new(&path).without_env(self.excluded_env.as_deref()));
                (path, child_env, Some(checkout))
            } else {
                (self.cwd.clone(), self.env.clone(), None)
            };

        let (tools, system_prompt) =
            match self.build_environment(&resolved, &run_cwd, child_env).await {
                Ok(built) => built,
                Err(error) => {
                    if let Some(checkout) = &worktree {
                        return Err(crate::worktree::rollback_unstarted(
                            &self.env,
                            &self.cwd,
                            &checkout.path,
                            &id,
                            error,
                        )
                        .await);
                    }
                    return Err(error);
                }
            };

        let ResolvedSpawn {
            config,
            model,
            reasoning,
            soft_max_turns,
            invocation_snapshot,
            parent,
            memory: _,
        } = resolved;

        let display_name = config
            .display_name
            .clone()
            .unwrap_or_else(|| config.name.clone());
        let mut record = SubagentRecord::new(
            id.clone(),
            config.name.clone(),
            display_name,
            description.to_string(),
            SubagentStatus::Running,
            invocation_snapshot,
            now_ms(),
        );

        let opened = sawyer_agent::native_session::create_child(
            self.sessions_root.as_deref(),
            &self.cwd,
            &id,
            parent.id.as_deref(),
            parent.path.as_deref(),
            parent.folder.as_deref(),
            &limits,
        )
        .await;
        let session = match opened {
            Ok(session) => session,
            Err(error) => {
                self.finalize_isolation(&id, &worktree, None).await;
                return Err(SubagentError::Session(format!(
                    "could not create subagent session: {error}"
                )));
            }
        };
        if background {
            if let Some(ParentHistory::Session(parent)) = parent.history.as_deref() {
                let registered = parent.register_named_child(
                    &id,
                    &record.display_name,
                    &record.agent_type,
                    &record.description,
                    soft_max_turns,
                );
                if let Err(error) = registered {
                    self.finalize_isolation(&id, &worktree, None).await;
                    return Err(SubagentError::Session(error.to_string()));
                }
            }
        }
        record.session_path = session
            .location
            .as_ref()
            .map(|l| l.path.display().to_string());
        let child_signal = AbortSignal::new();
        let (sender, steering) = tokio::sync::mpsc::unbounded_channel();
        {
            let mut s = self.lock_state();
            s.records.insert(id.clone(), record);
            s.handles.insert(
                id.clone(),
                ChildHandle {
                    signal: child_signal.clone(),
                    steering: sender,
                },
            );
        }

        let spec = RunSpec {
            system_prompt,
            tools,
            model,
            reasoning,
            temperature: None,
            max_tokens: None,
            soft_max_turns,
            grace_turns: self.grace_turns,
            prompt,
            signal: child_signal,
            parent_signal: signal,
            steering,
            parent_session_id: parent.id,
        };

        Ok(Prepared {
            id,
            session,
            spec,
            worktree,
        })
    }

    /// Run a prepared background job on a `tokio::spawn` task.
    fn launch(
        self: &Arc<Self>,
        id: String,
        spec: RunSpec,
        session: OpenedSession,
        worktree: Option<Checkout>,
    ) {
        let this = self.clone();
        tokio::spawn(async move {
            if let Some(snap) = this.get_record_snapshot(&id) {
                this.fire_on_progress(snap);
            }
            let mut sink = BackgroundRecordSink {
                manager: this.clone(),
                id: id.clone(),
            };
            run_subagent(spec, &mut sink, &session).await;
            this.finalize_isolation(&id, &worktree, Some(&session))
                .await;

            this.close_child(&id, session, 0);
            if let Some(snapshot) = this.get_record_snapshot(&id) {
                this.fire_on_complete(snapshot);
            }
            this.release_slot_and_drain();
        });
    }

    fn close_child(&self, id: &str, session: OpenedSession, prior_messages: usize) {
        let history = ChildHistory::capture(&session);
        drop(session);
        {
            let mut state = self.lock_state();
            state.handles.remove(id);
            match history {
                Ok(session) => {
                    state.histories.insert(
                        id.into(),
                        FinishedChild {
                            session,
                            prior_messages,
                        },
                    );
                }
                Err(error) => {
                    state.histories.remove(id);
                    if let Some(rec) = state.records.get_mut(id) {
                        rec.status = SubagentStatus::Error;
                        rec.error = Some(error.to_string());
                    }
                }
            }
        }
        self.notify.notify_waiters();
    }

    /// Release one running slot and promote queued jobs up to `max_concurrent`.
    fn release_slot_and_drain(self: &Arc<Self>) {
        let mut started = Vec::new();
        {
            let mut s = self.lock_state();
            s.running = s.running.saturating_sub(1);
            while s.running < self.max_concurrent {
                let Some(id) = s.queue.pop_front() else {
                    break;
                };
                let Some(job) = s.pending.remove(&id) else {
                    continue;
                };
                s.running += 1;
                if let Some(rec) = s.records.get_mut(&id) {
                    rec.status = SubagentStatus::Running;
                }
                started.push((id, job));
            }
        }
        for (id, job) in started {
            self.launch(id, job.spec, job.session, job.worktree);
        }
        self.notify.notify_waiters();
    }

    /// Fire the completion sink without holding any mutex guard.
    fn fire_on_complete(&self, record: SubagentRecord) {
        let sink = lock_unpoisoned(&self.on_complete).clone();
        match sink {
            CompletionSink::None => {}
            CompletionSink::Smart(tx) => {
                let _ = tx.send(JoinMsg::Completed(Box::new(record)));
            }
            CompletionSink::Async(cb) => cb(vec![record]),
        }
    }

    /// Announce a background spawn to the group-join task when in smart mode.
    fn register_with_joiner(&self, id: &str) {
        let tx = match &*lock_unpoisoned(&self.on_complete) {
            CompletionSink::Smart(tx) => Some(tx.clone()),
            CompletionSink::None | CompletionSink::Async(_) => None,
        };
        if let Some(tx) = tx {
            let _ = tx.send(JoinMsg::Register(id.to_string()));
        }
    }

    /// Fire the live-progress sink without holding any mutex guard.
    fn fire_on_progress(&self, record: SubagentRecord) {
        let cb = lock_unpoisoned(&self.on_progress).clone();
        if let Some(cb) = cb {
            cb(record);
        }
    }

    /// Finalize an isolation worktree and append any branch note to the record.
    async fn finalize_isolation(
        &self,
        id: &str,
        worktree: &Option<Checkout>,
        background: Option<&OpenedSession>,
    ) {
        let Some(checkout) = worktree else { return };
        let note = match finalize_worktree(&self.env, &self.cwd, &checkout.path, id).await {
            Ok(Some(note)) => note,
            Ok(None) => return,
            Err(e) => {
                tracing::warn!("sub-agent worktree finalize failed: {e}");
                format!("(worktree cleanup failed: {e})")
            }
        };
        {
            let mut s = self.lock_state();
            if let Some(rec) = s.records.get_mut(id) {
                append_result_note(rec, &note);
            }
        }
        if let Some(child) = background {
            if let Err(error) = child.composition.record_child_worktree_note(&note) {
                let mut s = self.lock_state();
                if let Some(rec) = s.records.get_mut(id) {
                    rec.status = SubagentStatus::Error;
                    rec.error = Some(error.to_string());
                }
            }
        }
    }

    /// Prune orphaned sub-agent worktrees left by a prior crashed run.
    pub async fn dispose(&self) {
        if let Err(e) = prune_orphans(&self.env, &self.cwd).await {
            tracing::warn!("could not prune orphaned sub-agent worktrees: {e}");
        }
    }

    /// Abort one child. Idempotent and safe on unknown ids.
    pub fn abort(&self, id: &str) {
        {
            let mut s = self.lock_state();
            if let Some(handle) = s.handles.get(id) {
                handle.signal.abort();
            }
            if let Some(pos) = s.queue.iter().position(|q| q == id) {
                s.queue.remove(pos);
                if let Some(pending) = s.pending.remove(id) {
                    if let Ok(session) = ChildHistory::capture(&pending.session) {
                        s.histories.insert(
                            id.into(),
                            FinishedChild {
                                session,
                                prior_messages: 0,
                            },
                        );
                    }
                    s.handles.remove(id);
                }
            }
            if let Some(record) = s.records.get_mut(id) {
                mark_stopped(record);
            }
        }
        self.notify.notify_waiters();
    }

    /// Abort every running child and clear the pending queue.
    pub fn abort_all(&self) {
        {
            let mut s = self.lock_state();
            for handle in s.handles.values() {
                handle.signal.abort();
            }
            s.queue.clear();
            for (id, pending) in std::mem::take(&mut s.pending) {
                if let Ok(session) = ChildHistory::capture(&pending.session) {
                    s.histories.insert(
                        id.clone(),
                        FinishedChild {
                            session,
                            prior_messages: 0,
                        },
                    );
                }
                s.handles.remove(&id);
            }
            for record in s.records.values_mut() {
                mark_stopped(record);
            }
        }
        self.notify.notify_waiters();
    }

    /// Push a steering message onto a running or queued child's queue.
    pub fn steer(&self, id: &str, message: &str) -> Result<(), SubagentError> {
        let steering = {
            let s = self.lock_state();
            s.handles
                .get(id)
                .map(|handle| handle.steering.clone())
                .ok_or_else(|| SubagentError::NotFound(id.to_string()))?
        };
        steering
            .send(UserMessage {
                content: UserContent::Text(message.to_string()),
                timestamp: now_ms(),
            })
            .map_err(|_| SubagentError::NotRunning(id.to_string()))
    }

    /// Resume a finished child with a new prompt and wait until it completes.
    pub async fn resume(
        self: &Arc<Self>,
        id: &str,
        prompt: &str,
        params: SpawnParams,
    ) -> Result<SubagentRecord, SubagentError> {
        let agent_type = self
            .lock_state()
            .records
            .get(id)
            .map(|r| r.agent_type.clone())
            .ok_or_else(|| SubagentError::NotFound(id.to_string()))?;

        let Assembly {
            model,
            tools,
            system_prompt,
            reasoning,
            soft_max_turns,
            invocation_snapshot,
        } = self.assemble(&agent_type, &params).await?;

        // Reserve the record before awaiting the lease so overlapping resumes
        // cannot open this child twice.
        let limits = child_limits(soft_max_turns, self.grace_turns)?;
        let signal = AbortSignal::new();
        let (sender, steering) = tokio::sync::mpsc::unbounded_channel();
        let (history, prior_status) = {
            let mut state = self.lock_state();
            if state.handles.contains_key(id) {
                return Err(SubagentError::AlreadyRunning(id.to_string()));
            }
            let history = state
                .histories
                .get(id)
                .ok_or_else(|| SubagentError::NoCompletedSession(id.to_string()))?
                .session
                .clone();
            let rec = state
                .records
                .get_mut(id)
                .ok_or_else(|| SubagentError::NotFound(id.to_string()))?;
            let prior = rec.status;
            rec.status = SubagentStatus::Running;
            state.handles.insert(
                id.into(),
                ChildHandle {
                    signal: signal.clone(),
                    steering: sender,
                },
            );
            (history, prior)
        };
        let opened = async {
            let session = history
                .resume(self.sessions_root.as_deref(), &self.cwd, &limits)
                .await
                .map_err(SubagentError::Session)?;
            let header = session
                .composition
                .session_metadata()
                .map_err(|e| SubagentError::Session(e.to_string()))?
                .0;
            if header.id != id || header.parent_id != self.parent_session_id() {
                return Err(SubagentError::WrongParent);
            }
            let prior_messages = session
                .composition
                .idle_history()
                .map_err(|e| SubagentError::Session(e.to_string()))?
                .message_count();
            Ok((session, header.parent_id, prior_messages))
        }
        .await;
        let (session, parent_session_id, prior_messages) = match opened {
            Ok(values) => values,
            Err(error) => {
                {
                    let mut state = self.lock_state();
                    state.handles.remove(id);
                    if let Some(rec) = state.records.get_mut(id) {
                        if rec.status != SubagentStatus::Stopped {
                            rec.status = prior_status;
                        }
                    }
                }
                self.notify.notify_waiters();
                return Err(error);
            }
        };
        {
            let mut state = self.lock_state();
            if let Some(rec) = state.records.get_mut(id) {
                rec.completed_at = None;
                rec.result = None;
                rec.error = None;
                rec.result_consumed = false;
                rec.truncated = false;
                rec.invocation = invocation_snapshot;
                rec.activity = AgentActivity {
                    max_turns: soft_max_turns,
                    ..Default::default()
                };
            }
        }
        let spec = RunSpec {
            system_prompt,
            tools,
            model,
            reasoning,
            temperature: None,
            max_tokens: None,
            soft_max_turns,
            grace_turns: self.grace_turns,
            prompt: prompt.to_string(),
            signal,
            parent_signal: None,
            steering,
            parent_session_id,
        };
        let mut sink = ForegroundRecordSink {
            manager: self,
            id: id.to_string(),
            on_update: None,
        };
        run_subagent(spec, &mut sink, &session).await;
        self.close_child(id, session, prior_messages);

        self.get_record_snapshot(id)
            .ok_or_else(|| SubagentError::NotFound(id.to_string()))
    }

    /// Return a cloned snapshot of `id`, if it exists.
    pub fn get_record_snapshot(&self, id: &str) -> Option<SubagentRecord> {
        self.get_record(id)
    }

    /// Return the messages from the latest invocation of `id`.
    pub fn messages_for(&self, id: &str) -> Result<Vec<Message>, SubagentError> {
        let entry = self.lock_state().histories.get(id).cloned();
        let Some(entry) = entry else {
            return Ok(Vec::new());
        };
        let history = entry.session.history().map_err(SubagentError::Session)?;
        history
            .messages()
            .skip(entry.prior_messages)
            .collect::<Result<Vec<_>, _>>()
            .map_err(SubagentError::Session)
    }

    /// Mark a run's result as consumed by the parent.
    pub fn mark_result_consumed(&self, id: &str) {
        if let Some(rec) = self.lock_state().records.get_mut(id) {
            rec.result_consumed = true;
        }
    }

    /// Await one child until it reaches a terminal state and releases its handle.
    ///
    /// Returns `None` if `id` is unknown.
    pub async fn wait_for(&self, id: &str) -> Option<SubagentRecord> {
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            // Register before reading state so a concurrent notification cannot be lost.
            notified.as_mut().enable();
            {
                let s = self.lock_state();
                let record = s.records.get(id)?;
                if record.status.is_terminal() && !s.handles.contains_key(id) {
                    return Some(record.clone());
                }
            }
            notified.await;
        }
    }

    /// Await every running and queued background child.
    pub async fn wait_for_all(&self) {
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            // Register before reading state so a concurrent notification cannot be lost.
            notified.as_mut().enable();
            {
                let s = self.lock_state();
                if s.running == 0 && s.queue.is_empty() {
                    return;
                }
            }
            notified.await;
        }
    }
}

/// Acquire a mutex, recovering the inner value if a previous holder panicked.
fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Run a blocking operation on Tokio's blocking pool when inside a Tokio runtime.
///
/// Falls back to inline execution when called from a synchronous test executor.
async fn run_blocking<F, T>(work: F) -> Result<T, SubagentError>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    match tokio::runtime::Handle::try_current() {
        Ok(handle) => handle
            .spawn_blocking(work)
            .await
            .map_err(|e| SubagentError::BlockingTask(e.to_string())),
        Err(_) => Ok(work()),
    }
}

/// Normalize turn count: `None` or `Some(0)` means unlimited.
fn normalize_turns(n: Option<usize>) -> Option<usize> {
    match n {
        None | Some(0) => None,
        Some(n) => Some(n.max(1)),
    }
}

/// Mark a non-terminal record `Stopped`. Terminal records remain unchanged.
fn mark_stopped(record: &mut SubagentRecord) {
    if !record.status.is_terminal() {
        record.status = SubagentStatus::Stopped;
        record.completed_at.get_or_insert_with(now_ms);
        record.activity.active_tools.clear();
    }
}

/// Append a note to a record's result, preserving any existing text.
fn append_result_note(record: &mut SubagentRecord, note: &str) {
    record.result = Some(match record.result.take() {
        Some(body) if !body.trim().is_empty() => format!("{body}\n\n{note}"),
        _ => note.to_string(),
    });
}

/// Short model label with any trailing `-YYYYMMDD` date stripped.
fn short_model_label(model: &Model) -> String {
    strip_date_suffix(&model.id).to_string()
}

fn strip_date_suffix(id: &str) -> &str {
    if let Some(idx) = id.rfind('-') {
        let tail = &id[idx + 1..];
        if tail.len() == 8 && tail.chars().all(|c| c.is_ascii_digit()) {
            return &id[..idx];
        }
    }
    id
}

fn new_id() -> String {
    let s = uuid::Uuid::new_v4().simple().to_string();
    s[..12].to_string()
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
#[path = "manager_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "manager_parent_tests.rs"]
mod platform_parent_tests;
