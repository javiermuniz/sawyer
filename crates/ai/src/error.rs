//! Errors returned by the dispatch layer.
//!
//! Runtime failures (HTTP errors and aborts) arrive in the event stream as an
//! `Error` event with an [`crate::types::AssistantMessage`] whose `stop_reason`
//! is `Error` or `Aborted`. They are not returned as `Err`.
//! Runtime retry metadata lives in `AssistantMessage::failure`.
//! Display strings alone never authorize a retry.
//! This type covers only synchronous setup failures from `stream()` or client construction.

use thiserror::Error;

#[derive(Debug, Error)]
pub enum Error {
    /// No provider has been registered for the model's `api`.
    #[error("no API provider registered for api: {0}")]
    NoProvider(String),
    /// Failed to construct an HTTP client.
    #[error("failed to build HTTP client: {0}")]
    HttpClient(#[from] reqwest::Error),
    /// The configured direct API credential is not a valid HTTP header value.
    #[error("providerProfile.apiKeyEnv contains an invalid HTTP credential.")]
    InvalidCredential,
}

/// Convenience alias for fallible dispatch operations.
pub type Result<T> = std::result::Result<T, Error>;

/// Whether an error string looks like a context-overflow (handled by compaction,
/// not retry).
pub fn is_context_overflow(err_lower: &str) -> bool {
    const PATTERNS: &[&str] = &[
        "context length",
        "context_length",
        "context window",
        "maximum context",
        "too many tokens",
        "prompt is too long",
        "input is too long",
        "exceeds the maximum",
        "reduce the length",
    ];
    PATTERNS.iter().any(|p| err_lower.contains(p))
}

/// Check a lowercase provider reason for a veto on transient retries.
pub fn prevents_retry(err_lower: &str) -> bool {
    // Auth, billing/quota, and provider usage limits are not retryable.
    const NON_RETRYABLE: &[&str] = &[
        "gousagelimiterror",
        "freeusagelimiterror",
        "monthly usage limit reached",
        "available balance",
        "insufficient_quota",
        "out of budget",
        "quota exceeded",
        "billing",
        "unauthorized",
        "forbidden",
        "invalid api key",
        "invalid_api_key",
        "authentication",
        "permission denied",
        "invalid request",
        "invalid_request",
        "refusal",
        "content policy",
    ];
    NON_RETRYABLE.iter().any(|p| err_lower.contains(p))
}
