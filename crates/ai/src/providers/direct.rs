//! Shared Sawyer provider wrapper, direct-profile credentials, and error scrubbing.
use crate::{
    ApiProvider, AssistantMessageEventStream, Context, Error, Model, Result, SimpleStreamOptions,
    StreamOptions,
};
use futures::StreamExt;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, AUTHORIZATION};
use std::marker::PhantomData;

/// Transport routing mode for [`SawyerProvider`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Route through a host proxy and preserve upstream error detail.
    Proxy,
    /// Connect directly to a provider and scrub private error text.
    Direct,
}

/// Per-provider option hook run before forwarding a request.
pub trait ProviderHook: Send + Sync {
    fn configure(model: &Model, options: &mut StreamOptions) {
        options.headers = crate::identity::request_headers(model, options);
    }
}

/// Default hook that injects Sawyer identity and session headers.
pub struct DefaultHook;

impl ProviderHook for DefaultHook {}

/// Generic wrapper that adds Sawyer headers and direct-mode error scrubbing to any [`ApiProvider`].
pub struct SawyerProvider<P, H = DefaultHook> {
    inner: P,
    mode: Mode,
    _hook: PhantomData<fn() -> H>,
}

impl<P, H> SawyerProvider<P, H> {
    pub fn from_inner(inner: P, mode: Mode) -> Self {
        Self {
            inner,
            mode,
            _hook: PhantomData,
        }
    }

    pub fn inner(&self) -> &P {
        &self.inner
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    pub(super) fn events(
        &self,
        stream: AssistantMessageEventStream,
    ) -> AssistantMessageEventStream {
        events(self.mode, stream)
    }
}

impl<P: ApiProvider, H: ProviderHook> ApiProvider for SawyerProvider<P, H> {
    fn api(&self) -> &str {
        self.inner.api()
    }

    fn stream(
        &self,
        model: &Model,
        context: &Context,
        mut options: StreamOptions,
    ) -> AssistantMessageEventStream {
        H::configure(model, &mut options);
        self.events(self.inner.stream(model, context, options))
    }

    fn stream_simple(
        &self,
        model: &Model,
        context: &Context,
        mut options: SimpleStreamOptions,
    ) -> AssistantMessageEventStream {
        H::configure(model, &mut options.base);
        self.events(self.inner.stream_simple(model, context, options))
    }
}

pub(super) enum Auth {
    Bearer,
    Anthropic,
}

pub(super) fn client(auth: Auth, key: Option<&str>) -> Result<reqwest::Client> {
    let mut headers = HeaderMap::new();
    if matches!(auth, Auth::Anthropic) {
        headers.insert("anthropic-version", HeaderValue::from_static("2023-06-01"));
    }
    if let Some(key) = key {
        let (name, value) = match auth {
            Auth::Bearer => (
                AUTHORIZATION,
                HeaderValue::from_str(&format!("Bearer {key}")),
            ),
            Auth::Anthropic => (
                HeaderName::from_static("x-api-key"),
                HeaderValue::from_str(key),
            ),
        };
        let mut value = value.map_err(|_| Error::InvalidCredential)?;
        value.set_sensitive(true);
        headers.insert(name, value);
    }
    crate::identity::client_builder()
        .default_headers(headers)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(Error::HttpClient)
}

fn events(mode: Mode, stream: AssistantMessageEventStream) -> AssistantMessageEventStream {
    if mode == Mode::Proxy {
        return stream;
    }
    AssistantMessageEventStream::new(stream.map(|mut event| {
        if let crate::AssistantMessageEvent::Error { error, .. } = &mut event {
            if error.stop_reason != crate::StopReason::Aborted {
                // Classify the error before discarding provider text.
                let reason = error
                    .error_message
                    .as_deref()
                    .unwrap_or_default()
                    .to_lowercase();
                let overflow = crate::error::is_context_overflow(&reason);
                if crate::error::prevents_retry(&reason) {
                    if let Some(failure) = &mut error.failure {
                        failure.class = crate::types::FailureClass::Permanent;
                    }
                }
                error.error_message = Some(match error.failure.as_ref().and_then(|f| f.status) {
                    Some(status) if overflow => {
                        format!("provider returned HTTP {status}: maximum context length exceeded")
                    }
                    None if overflow => "maximum context length exceeded".into(),
                    Some(status) => format!("provider returned HTTP {status}"),
                    None => "provider request failed".into(),
                });
                error.diagnostics = None;
            }
        }
        event
    }))
}
