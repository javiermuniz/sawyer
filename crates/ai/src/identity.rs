//! Request identity and session headers sent by Sawyer.
//!
//! Sawyer adds client identity and optional session headers to provider requests:
//!
//! - Every request carries `User-Agent: sawyer/<version>` ([`USER_AGENT`]).
//! - When [`ModelCompat::send_session_id_header`] is true, Sawyer adds
//!   `x-sawyer-session-id` (and `x-sawyer-parent-session-id` for subagents).
//! - When [`ModelCompat::send_session_affinity_headers`] is true, Sawyer also
//!   adds `x-session-affinity` to support prompt-cache routing.
//!
//! [`ModelCompat::send_session_id_header`]: crate::types::ModelCompat::send_session_id_header
//! [`ModelCompat::send_session_affinity_headers`]: crate::types::ModelCompat::send_session_affinity_headers

use std::collections::BTreeMap;

use crate::options::StreamOptions;
use crate::types::Model;

/// The `User-Agent` on every Sawyer model request.
pub const USER_AGENT: &str = concat!("sawyer/", env!("CARGO_PKG_VERSION"));
/// Session header sent when `ModelCompat::send_session_id_header` is true.
pub const SESSION_HEADER: &str = "x-sawyer-session-id";
/// Parent session header sent by subagents.
pub const PARENT_SESSION_HEADER: &str = "x-sawyer-parent-session-id";
/// Cache-affinity header sent for prompt-cache routing.
pub const AFFINITY_HEADER: &str = "x-session-affinity";

/// Shared Sawyer HTTP defaults for callers with their own redirect policy.
pub fn client_builder() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .connect_timeout(std::time::Duration::from_secs(10))
}

/// Build an HTTP client that sends [`USER_AGENT`].
pub fn client() -> crate::Result<reqwest::Client> {
    client_builder().build().map_err(crate::Error::HttpClient)
}

/// The request headers for one call: the caller's own headers plus the
/// session headers that `model` asks for. A header the caller already set
/// wins. `None` when there are no headers at all.
pub fn request_headers(model: &Model, options: &StreamOptions) -> Option<BTreeMap<String, String>> {
    let mut headers = options.headers.clone().unwrap_or_default();
    let compat = model.compat.as_ref();
    let flag = |f: Option<bool>| f == Some(true);
    if let Some(session) = options.session_id.as_deref().filter(|s| !s.is_empty()) {
        if compat.is_some_and(|c| flag(c.send_session_id_header)) {
            headers
                .entry(SESSION_HEADER.to_string())
                .or_insert_with(|| session.to_string());
            if let Some(parent) = options
                .parent_session_id
                .as_deref()
                .filter(|p| !p.is_empty())
            {
                headers
                    .entry(PARENT_SESSION_HEADER.to_string())
                    .or_insert_with(|| parent.to_string());
            }
        }
        if compat.is_some_and(|c| flag(c.send_session_affinity_headers)) {
            headers
                .entry(AFFINITY_HEADER.to_string())
                .or_insert_with(|| session.to_string());
        }
    }
    (!headers.is_empty()).then_some(headers)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::ModelCompat;

    fn model(compat: Option<ModelCompat>) -> Model {
        Model {
            id: "m".into(),
            name: "m".into(),
            api: "lattis".into(),
            provider: "lattis".into(),
            base_url: "http://127.0.0.1:5288".into(),
            reasoning: false,
            thinking_level_map: None,
            input: vec![],
            cost: Default::default(),
            context_window: 0,
            max_tokens: 0,
            headers: None,
            compat,
        }
    }

    fn on() -> Option<ModelCompat> {
        Some(ModelCompat {
            send_session_id_header: Some(true),
            send_session_affinity_headers: Some(true),
            ..Default::default()
        })
    }

    #[test]
    fn the_flags_add_the_session_headers() {
        let options = StreamOptions {
            session_id: Some("s1".into()),
            ..Default::default()
        };
        let h = request_headers(&model(on()), &options).expect("headers");
        assert_eq!(h.get(SESSION_HEADER).map(String::as_str), Some("s1"));
        assert_eq!(h.get("x-sawyer-session-id").map(String::as_str), Some("s1"));
        assert_eq!(h.get(AFFINITY_HEADER).map(String::as_str), Some("s1"));
        assert!(!h.contains_key(PARENT_SESSION_HEADER));
    }

    #[test]
    fn a_subagent_also_names_its_parent() {
        let options = StreamOptions {
            session_id: Some("child".into()),
            parent_session_id: Some("parent".into()),
            ..Default::default()
        };
        let h = request_headers(&model(on()), &options).expect("headers");
        assert_eq!(
            h.get(PARENT_SESSION_HEADER).map(String::as_str),
            Some("parent")
        );
        assert_eq!(
            h.get("x-sawyer-parent-session-id").map(String::as_str),
            Some("parent")
        );
    }

    #[test]
    fn no_flags_or_no_session_means_no_session_headers() {
        let with_session = StreamOptions {
            session_id: Some("s1".into()),
            ..Default::default()
        };
        assert_eq!(request_headers(&model(None), &with_session), None);
        assert_eq!(
            request_headers(&model(on()), &StreamOptions::default()),
            None
        );
    }

    #[test]
    fn caller_headers_survive_and_win() {
        let mut caller = BTreeMap::new();
        caller.insert("x-lattis-subagent-id".to_string(), "sub".to_string());
        caller.insert(SESSION_HEADER.to_string(), "pinned".to_string());
        let options = StreamOptions {
            session_id: Some("s1".into()),
            headers: Some(caller),
            ..Default::default()
        };
        let h = request_headers(&model(on()), &options).expect("headers");
        assert_eq!(
            h.get("x-lattis-subagent-id").map(String::as_str),
            Some("sub")
        );
        assert_eq!(h.get(SESSION_HEADER).map(String::as_str), Some("pinned"));
    }

    #[test]
    fn the_user_agent_names_sawyer() {
        assert!(USER_AGENT.starts_with("sawyer/"));
    }
}
