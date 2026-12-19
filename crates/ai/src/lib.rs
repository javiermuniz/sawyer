//! `sawyer-ai` provides the LLM provider abstraction for Sawyer.
//!
//! This crate re-exports the shared message, content, tool, and event types.
//! It also provides the [`ApiProvider`] registry, dispatch helpers, identity
//! headers, and HTTP provider wrappers.

pub mod dispatch;
pub mod error;
pub mod identity;
pub mod providers;
pub mod registry;

pub use sawyer_runtime_interfaces::options;
pub use sawyer_runtime_messages::{
    call_description, event, json_partial, stream, types, validation,
};

// Re-export the core types at the crate root for ergonomic downstream use.
pub use types::{
    api, provider, Api, AssistantContent, AssistantMessage, AssistantMessageDiagnostic,
    CacheRetention, Context, Cost, DiagnosticErrorInfo, ImageContent, InputContent, Message,
    Modality, Model, ModelCompat, ModelCost, ModelThinkingLevel, Provider, StopReason, TextContent,
    ThinkingBudgets, ThinkingContent, ThinkingLevel, ThinkingLevelMap, Tool, ToolCall,
    ToolResultMessage, Transport, Usage, UserContent, UserMessage,
};

// Streaming + dispatch surface.
pub use dispatch::{complete, complete_simple, stream, stream_simple};
pub use error::{Error, Result};
pub use event::{AssistantMessageEvent, PartialAccumulator};
pub use options::{AbortSignal, ProviderResponse, SimpleStreamOptions, StreamOptions};
pub use providers::openai_completions::OpenAiCompletionsProvider;
pub use registry::{
    clear_api_providers, get_api_provider, register_api_provider,
    register_api_provider_with_source, unregister_api_providers, ApiProvider,
};
pub use stream::{AssistantMessageEventStream, BoxEventStream};
pub use validation::{validate_tool_arguments, validate_tool_call, ToolValidationError};

/// Crate version, sourced from Cargo metadata.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(test)]
mod stream_tests;
