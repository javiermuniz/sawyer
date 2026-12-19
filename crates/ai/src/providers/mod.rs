//! Sawyer configures the shared Anthropic Messages, OpenAI Completions, and Responses clients.
//! The faux provider serves offline fixtures under `test-support`.

pub mod anthropic;
pub mod chatgpt;
mod direct;
#[cfg(any(test, feature = "test-support"))]
pub mod faux;
pub mod openai_completions;
pub mod openai_responses;

pub use direct::{DefaultHook, Mode, ProviderHook, SawyerProvider};

#[cfg(test)]
mod platform_characterization;
