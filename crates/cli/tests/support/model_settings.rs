//! The preserved CLI request with the generated date and cwd removed.
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub fn assert_request(
    wire: &str,
    case: &str,
    path: &str,
    body: &Value,
    headers: &[(String, String)],
) {
    let fixtures: Value =
        serde_json::from_str(include_str!("../fixtures/headless_model_settings.json"))
            .expect("native request fixture parses");
    let identity: BTreeMap<_, _> = headers
        .iter()
        .filter(|(key, _)| {
            matches!(
                key.as_str(),
                "x-sawyer-session-id"
                    | "x-sawyer-parent-session-id"
                    | "x-session-affinity"
                    | "x-sawyer-responses-session"
                    | "x-sawyer-subagent-id"
            )
        })
        .cloned()
        .collect();
    let mut body = body.clone();
    if case == "ephemeral" && matches!(wire, "openai-completions" | "openai-responses") {
        super::server::take_cache_key(&mut body);
    }
    assert_eq!(
        json!({ "path": path, "body": body, "identity": identity }),
        fixtures[wire][case],
        "{wire}/{case}"
    );
}
