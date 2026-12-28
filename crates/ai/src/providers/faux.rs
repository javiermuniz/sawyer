//! `faux` is a deterministic, in-memory [`ApiProvider`] for offline tests.
//!
//! It keeps test behavior deterministic with two rules:
//! - Chunking uses a fixed size (`min_token_size * 4` chars) without random timing.
//! - Default timestamps are `0` unless callers set them explicitly.
//!
//! Callers queue [`AssistantMessage`] values or factories on the handle.
//! Each `stream` or `stream_simple` call pops one item and emits delta events
//! while honoring [`AbortSignal`].
//! Usage is estimated from the serialized context, with optional `session_id`
//! prompt-cache accounting.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use futures::Stream;

use crate::event::AssistantMessageEvent;
use crate::event::AssistantMessageEvent as E;
use crate::options::{AbortSignal, SimpleStreamOptions, StreamOptions};
use crate::registry::{register_api_provider_with_source, unregister_api_providers, ApiProvider};
use crate::stream::AssistantMessageEventStream;
use crate::types::{
    AssistantContent, AssistantMessage, CacheRetention, Context, Cost, InputContent, Message,
    Modality, Model, ModelCost, StopReason, TextContent, ThinkingContent, ToolCall,
    ToolResultMessage, Usage, UserContent,
};

const DEFAULT_API: &str = "faux";
const DEFAULT_PROVIDER: &str = "faux";
const DEFAULT_MODEL_ID: &str = "faux-1";
const DEFAULT_MODEL_NAME: &str = "Faux Model";
const DEFAULT_BASE_URL: &str = "http://localhost:0";
const DEFAULT_MIN_TOKEN_SIZE: usize = 3;

fn next_id(prefix: &str) -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    format!("{prefix}-{n}")
}

// --- content/message constructors (faux* helpers) ----------------------------

pub fn faux_text(text: impl Into<String>) -> AssistantContent {
    AssistantContent::Text(TextContent {
        text: text.into(),
        text_signature: None,
    })
}

pub fn faux_thinking(thinking: impl Into<String>) -> AssistantContent {
    AssistantContent::Thinking(ThinkingContent {
        thinking: thinking.into(),
        ..Default::default()
    })
}

pub fn faux_tool_call(
    name: impl Into<String>,
    arguments: serde_json::Value,
    id: impl Into<String>,
) -> AssistantContent {
    AssistantContent::ToolCall(ToolCall {
        id: id.into(),
        name: name.into(),
        arguments,
        thought_signature: None,
    })
}

/// Build a faux assistant message from content blocks and a stop reason.
pub fn faux_assistant_message(
    content: Vec<AssistantContent>,
    stop_reason: StopReason,
) -> AssistantMessage {
    AssistantMessage {
        content,
        api: DEFAULT_API.to_string(),
        provider: DEFAULT_PROVIDER.to_string(),
        model: DEFAULT_MODEL_ID.to_string(),
        stop_reason,
        ..Default::default()
    }
}

// --- response queue ----------------------------------------------------------

/// A factory invoked per call: `(call_count, context) -> message`.
pub type FauxResponseFactory = Box<dyn Fn(usize, &Context) -> AssistantMessage + Send + Sync>;

/// A queued faux response: a fixed message or a per-call factory.
pub enum FauxResponseStep {
    Message(Box<AssistantMessage>),
    Factory(FauxResponseFactory),
}

impl From<AssistantMessage> for FauxResponseStep {
    fn from(message: AssistantMessage) -> Self {
        FauxResponseStep::Message(Box::new(message))
    }
}

// --- model definitions -------------------------------------------------------

#[derive(Clone, Debug)]
pub struct FauxModelDefinition {
    pub id: String,
    pub name: Option<String>,
    pub reasoning: Option<bool>,
    pub input: Option<Vec<Modality>>,
    pub cost: Option<ModelCost>,
    pub context_window: Option<u64>,
    pub max_tokens: Option<u64>,
}

impl FauxModelDefinition {
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            name: None,
            reasoning: None,
            input: None,
            cost: None,
            context_window: None,
            max_tokens: None,
        }
    }

    fn default_model() -> Self {
        Self {
            id: DEFAULT_MODEL_ID.to_string(),
            name: Some(DEFAULT_MODEL_NAME.to_string()),
            reasoning: Some(false),
            input: Some(vec![Modality::Text, Modality::Image]),
            cost: Some(ModelCost::default()),
            context_window: Some(128_000),
            max_tokens: Some(16_384),
        }
    }
}

#[derive(Default)]
pub struct RegisterFauxProviderOptions {
    pub api: Option<String>,
    pub provider: Option<String>,
    pub models: Vec<FauxModelDefinition>,
    /// `(min, max)` token size; only `min` is used (deterministic chunking).
    pub token_size: Option<(usize, usize)>,
}

// --- provider ----------------------------------------------------------------

struct FauxState {
    pending: VecDeque<FauxResponseStep>,
    call_count: usize,
    prompt_cache: HashMap<String, String>,
}

pub struct FauxProvider {
    api: String,
    provider: String,
    models: Vec<Model>,
    min_token_size: usize,
    state: Mutex<FauxState>,
}

impl FauxProvider {
    fn lock(&self) -> std::sync::MutexGuard<'_, FauxState> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }
}

impl ApiProvider for FauxProvider {
    fn api(&self) -> &str {
        &self.api
    }

    fn stream(
        &self,
        model: &Model,
        context: &Context,
        options: StreamOptions,
    ) -> AssistantMessageEventStream {
        let message_or_err = {
            let mut state = self.lock();
            state.call_count += 1;
            match state.pending.pop_front() {
                None => {
                    let err = error_message(
                        "No more faux responses queued",
                        &self.api,
                        &self.provider,
                        &model.id,
                    );
                    let err = with_usage_estimate(err, context, &options, &mut state.prompt_cache);
                    Err(err)
                }
                Some(step) => {
                    let call_count = state.call_count;
                    let resolved = match step {
                        FauxResponseStep::Message(message) => *message,
                        FauxResponseStep::Factory(factory) => factory(call_count, context),
                    };
                    let cloned = AssistantMessage {
                        api: self.api.clone(),
                        provider: self.provider.clone(),
                        model: model.id.clone(),
                        ..resolved
                    };
                    let message =
                        with_usage_estimate(cloned, context, &options, &mut state.prompt_cache);
                    Ok(message)
                }
            }
        };

        let chunk_chars = self.min_token_size.max(1) * 4;
        match message_or_err {
            Ok(message) => AssistantMessageEventStream::new(stream_with_deltas(
                message,
                chunk_chars,
                options.signal,
            )),
            Err(message) => AssistantMessageEventStream::new(error_only_stream(message)),
        }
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

/// A handle to a registered faux provider: queue responses, inspect state, and
/// unregister when done.
pub struct FauxProviderHandle {
    provider: Arc<FauxProvider>,
    source_id: String,
}

impl FauxProviderHandle {
    pub fn api(&self) -> &str {
        &self.provider.api
    }

    pub fn models(&self) -> &[Model] {
        &self.provider.models
    }

    /// The first model (the default).
    pub fn get_model(&self) -> &Model {
        &self.provider.models[0]
    }

    pub fn get_model_by_id(&self, id: &str) -> Option<&Model> {
        self.provider.models.iter().find(|m| m.id == id)
    }

    pub fn call_count(&self) -> usize {
        self.provider.lock().call_count
    }

    pub fn set_responses(&self, responses: Vec<FauxResponseStep>) {
        self.provider.lock().pending = responses.into();
    }

    pub fn append_responses(&self, responses: Vec<FauxResponseStep>) {
        self.provider.lock().pending.extend(responses);
    }

    pub fn pending_response_count(&self) -> usize {
        self.provider.lock().pending.len()
    }

    pub fn unregister(&self) {
        unregister_api_providers(&self.source_id);
    }
}

impl Drop for FauxProviderHandle {
    fn drop(&mut self) {
        self.unregister();
    }
}

/// Register a faux provider and return its handle. The provider is registered
/// under a unique `api` (unless one is supplied) so multiple faux providers can
/// coexist in one test run.
pub fn register_faux_provider(options: RegisterFauxProviderOptions) -> FauxProviderHandle {
    let api = options.api.unwrap_or_else(|| next_id(DEFAULT_API));
    let provider_name = options
        .provider
        .unwrap_or_else(|| DEFAULT_PROVIDER.to_string());
    let source_id = next_id("faux-provider");
    let min_token_size = options
        .token_size
        .map(|(min, _)| min.max(1))
        .unwrap_or(DEFAULT_MIN_TOKEN_SIZE);

    let model_defs = if options.models.is_empty() {
        vec![FauxModelDefinition::default_model()]
    } else {
        options.models
    };
    let models: Vec<Model> = model_defs
        .into_iter()
        .map(|definition| {
            let id = definition.id;
            Model {
                id: id.clone(),
                name: definition.name.unwrap_or(id),
                api: api.clone(),
                provider: provider_name.clone(),
                base_url: DEFAULT_BASE_URL.to_string(),
                reasoning: definition.reasoning.unwrap_or(false),
                thinking_level_map: None,
                input: definition
                    .input
                    .unwrap_or_else(|| vec![Modality::Text, Modality::Image]),
                cost: definition.cost.unwrap_or_default(),
                context_window: definition.context_window.unwrap_or(128_000),
                max_tokens: definition.max_tokens.unwrap_or(16_384),
                headers: None,
                compat: None,
            }
        })
        .collect();

    let provider = Arc::new(FauxProvider {
        api,
        provider: provider_name,
        models,
        min_token_size,
        state: Mutex::new(FauxState {
            pending: VecDeque::new(),
            call_count: 0,
            prompt_cache: HashMap::new(),
        }),
    });

    register_api_provider_with_source(provider.clone(), Some(source_id.clone()));
    FauxProviderHandle {
        provider,
        source_id,
    }
}

// --- streaming ---------------------------------------------------------------

fn is_aborted(signal: &Option<AbortSignal>) -> bool {
    signal.as_ref().is_some_and(|s| s.aborted())
}

fn aborted_message(partial: &AssistantMessage) -> AssistantMessage {
    AssistantMessage {
        stop_reason: StopReason::Aborted,
        error_message: Some("Request was aborted".to_string()),
        ..partial.clone()
    }
}

fn error_message(text: &str, api: &str, provider: &str, model_id: &str) -> AssistantMessage {
    AssistantMessage {
        api: api.to_string(),
        provider: provider.to_string(),
        model: model_id.to_string(),
        stop_reason: StopReason::Error,
        error_message: Some(text.to_string()),
        ..Default::default()
    }
}

fn split_chunks(text: &str, chunk_chars: usize) -> Vec<String> {
    if text.is_empty() {
        return vec![String::new()];
    }
    let chars: Vec<char> = text.chars().collect();
    let size = chunk_chars.max(1);
    chars.chunks(size).map(|c| c.iter().collect()).collect()
}

fn error_only_stream(
    message: AssistantMessage,
) -> impl Stream<Item = AssistantMessageEvent> + Send {
    async_stream::stream! {
        let reason = message.stop_reason;
        yield E::Error { reason, error: message };
    }
}

fn stream_with_deltas(
    message: AssistantMessage,
    chunk_chars: usize,
    signal: Option<AbortSignal>,
) -> impl Stream<Item = AssistantMessageEvent> + Send {
    async_stream::stream! {
        let mut partial = AssistantMessage { content: Vec::new(), ..message.clone() };

        if is_aborted(&signal) {
            yield E::Error { reason: StopReason::Aborted, error: aborted_message(&partial) };
            return;
        }

        yield E::Start { partial: partial.clone() };

        for (index, block) in message.content.iter().enumerate() {
            if is_aborted(&signal) {
                yield E::Error { reason: StopReason::Aborted, error: aborted_message(&partial) };
                return;
            }

            match block {
                AssistantContent::Thinking(thinking) => {
                    partial.content.push(AssistantContent::Thinking(ThinkingContent::default()));
                    yield E::ThinkingStart { content_index: index };
                    for chunk in split_chunks(&thinking.thinking, chunk_chars) {
                        if is_aborted(&signal) {
                            yield E::Error { reason: StopReason::Aborted, error: aborted_message(&partial) };
                            return;
                        }
                        if let Some(AssistantContent::Thinking(p)) = partial.content.get_mut(index) {
                            p.thinking.push_str(&chunk);
                        }
                        yield E::ThinkingDelta { content_index: index, delta: chunk };
                    }
                    yield E::ThinkingEnd { content_index: index, content: thinking.thinking.clone() };
                }
                AssistantContent::Text(text) => {
                    partial.content.push(AssistantContent::Text(TextContent::default()));
                    yield E::TextStart { content_index: index };
                    for chunk in split_chunks(&text.text, chunk_chars) {
                        if is_aborted(&signal) {
                            yield E::Error { reason: StopReason::Aborted, error: aborted_message(&partial) };
                            return;
                        }
                        if let Some(AssistantContent::Text(p)) = partial.content.get_mut(index) {
                            p.text.push_str(&chunk);
                        }
                        yield E::TextDelta { content_index: index, delta: chunk };
                    }
                    yield E::TextEnd { content_index: index, content: text.text.clone() };
                }
                AssistantContent::ToolCall(tool_call) => {
                    partial.content.push(AssistantContent::ToolCall(ToolCall {
                        id: tool_call.id.clone(),
                        name: tool_call.name.clone(),
                        arguments: serde_json::json!({}),
                        thought_signature: None,
                    }));
                    yield E::ToolcallStart { content_index: index, id: tool_call.id.clone(), name: tool_call.name.clone() };
                    let args = serde_json::to_string(&tool_call.arguments).unwrap_or_default();
                    for chunk in split_chunks(&args, chunk_chars) {
                        if is_aborted(&signal) {
                            yield E::Error { reason: StopReason::Aborted, error: aborted_message(&partial) };
                            return;
                        }
                        yield E::ToolcallDelta { content_index: index, delta: chunk };
                    }
                    if let Some(AssistantContent::ToolCall(p)) = partial.content.get_mut(index) {
                        p.arguments = tool_call.arguments.clone();
                    }
                    yield E::ToolcallEnd { content_index: index, tool_call: tool_call.clone() };
                }
                _ => {}
            }
        }

        if matches!(message.stop_reason, StopReason::Error | StopReason::Aborted) {
            let reason = message.stop_reason;
            yield E::Error { reason, error: message };
            return;
        }

        let reason = message.stop_reason;
        yield E::Done { reason, message };
    }
}

// --- usage estimation --------------------------------------------------------

fn estimate_tokens(text: &str) -> u64 {
    // ceil(chars / 4)
    (text.chars().count() as u64).div_ceil(4)
}

fn common_prefix_len_chars(a: &str, b: &str) -> usize {
    a.chars().zip(b.chars()).take_while(|(x, y)| x == y).count()
}

fn take_chars(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

fn skip_chars(s: &str, n: usize) -> String {
    s.chars().skip(n).collect()
}

fn input_block_to_text(block: &InputContent) -> String {
    match block {
        InputContent::Text(t) => t.text.clone(),
        InputContent::Image(i) => format!("[image:{}:{}]", i.mime_type, i.data.len()),
        _ => String::new(),
    }
}

fn user_content_to_text(content: &UserContent) -> String {
    match content {
        UserContent::Text(s) => s.clone(),
        UserContent::Blocks(blocks) => blocks
            .iter()
            .map(input_block_to_text)
            .collect::<Vec<_>>()
            .join("\n"),
    }
}

fn assistant_content_to_text(content: &[AssistantContent]) -> String {
    content
        .iter()
        .map(|block| match block {
            AssistantContent::Text(t) => t.text.clone(),
            AssistantContent::Thinking(t) => t.thinking.clone(),
            AssistantContent::ToolCall(tc) => {
                format!(
                    "{}:{}",
                    tc.name,
                    serde_json::to_string(&tc.arguments).unwrap_or_default()
                )
            }
            _ => String::new(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn tool_result_to_text(message: &ToolResultMessage) -> String {
    let mut parts = vec![message.tool_name.clone()];
    parts.extend(message.content.iter().map(input_block_to_text));
    parts.join("\n")
}

fn message_to_text(message: &Message) -> String {
    match message {
        Message::User(u) => user_content_to_text(&u.content),
        Message::Assistant(a) => assistant_content_to_text(&a.content),
        Message::ToolResult(t) => tool_result_to_text(t),
        _ => String::new(),
    }
}

fn role_str(message: &Message) -> &'static str {
    match message {
        Message::User(_) => "user",
        Message::Assistant(_) => "assistant",
        Message::ToolResult(_) => "toolResult",
        _ => "unknown",
    }
}

fn serialize_context(context: &Context) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(system) = &context.system_prompt {
        parts.push(format!("system:{system}"));
    }
    for message in &context.messages {
        parts.push(format!(
            "{}:{}",
            role_str(message),
            message_to_text(message)
        ));
    }
    if let Some(tools) = &context.tools {
        if !tools.is_empty() {
            parts.push(format!(
                "tools:{}",
                serde_json::to_string(tools).unwrap_or_default()
            ));
        }
    }
    parts.join("\n\n")
}

fn with_usage_estimate(
    message: AssistantMessage,
    context: &Context,
    options: &StreamOptions,
    prompt_cache: &mut HashMap<String, String>,
) -> AssistantMessage {
    let prompt_text = serialize_context(context);
    let prompt_tokens = estimate_tokens(&prompt_text);
    let output_tokens = estimate_tokens(&assistant_content_to_text(&message.content));

    let mut input = prompt_tokens;
    let mut cache_read = 0;
    let mut cache_write = 0;

    if let Some(session_id) = &options.session_id {
        if options.cache_retention != Some(CacheRetention::None) {
            if let Some(previous) = prompt_cache.get(session_id) {
                let cached_chars = common_prefix_len_chars(previous, &prompt_text);
                cache_read = estimate_tokens(&take_chars(previous, cached_chars));
                cache_write = estimate_tokens(&skip_chars(&prompt_text, cached_chars));
                input = prompt_tokens.saturating_sub(cache_read);
            } else {
                cache_write = prompt_tokens;
            }
            prompt_cache.insert(session_id.clone(), prompt_text.clone());
        }
    }

    AssistantMessage {
        usage: Usage {
            input,
            output: output_tokens,
            cache_read,
            cache_write,
            cache_write1h: None,
            total_tokens: input + output_tokens + cache_read + cache_write,
            cost: Cost::default(),
        },
        ..message
    }
}
