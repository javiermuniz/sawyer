//! Top-level dispatch resolves a [`Model`]'s provider from the registry and calls it.
//!
//! `stream` and `stream_simple` return the event stream.
//! `complete` and `complete_simple` drain the stream and return the final [`AssistantMessage`].
//! Options pass through unchanged to the registered provider.

use crate::error::{Error, Result};
use crate::options::{SimpleStreamOptions, StreamOptions};
use crate::registry::get_api_provider;
use crate::stream::AssistantMessageEventStream;
use crate::types::{AssistantMessage, Context, Model};

/// Stream a response for `model` using the registered provider for its `api`.
pub fn stream(
    model: &Model,
    context: &Context,
    options: StreamOptions,
) -> Result<AssistantMessageEventStream> {
    let provider =
        get_api_provider(&model.api).ok_or_else(|| Error::NoProvider(model.api.clone()))?;
    Ok(provider.stream(model, context, options))
}

/// Stream with unified reasoning options (`stream_simple`).
pub fn stream_simple(
    model: &Model,
    context: &Context,
    options: SimpleStreamOptions,
) -> Result<AssistantMessageEventStream> {
    let provider =
        get_api_provider(&model.api).ok_or_else(|| Error::NoProvider(model.api.clone()))?;
    Ok(provider.stream_simple(model, context, options))
}

/// One-shot: stream and return only the final [`AssistantMessage`].
pub async fn complete(
    model: &Model,
    context: Context,
    options: StreamOptions,
) -> Result<AssistantMessage> {
    let stream = stream(model, &context, options)?;
    drop(context);
    Ok(stream.into_message().await)
}

/// One-shot variant of [`stream_simple`].
pub async fn complete_simple(
    model: &Model,
    context: Context,
    options: SimpleStreamOptions,
) -> Result<AssistantMessage> {
    let stream = stream_simple(model, &context, options)?;
    drop(context);
    Ok(stream.into_message().await)
}
