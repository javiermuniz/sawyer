//! Run-local MCP discovery for the print and JSON controller. The launcher supplies
//! the two addresses separately so a connector result has no presentation authority.
use std::{collections::HashMap, sync::Arc, time::Duration};

use futures::channel::mpsc::UnboundedSender;
use sawyer_runtime_mcp::{CallTimeouts, Client, Config, HeaderMap};
use sawyer_tools::native_tool::RemoteTool;
use tokio::time::{timeout_at, Instant};

const CONNECTORS: &[&str] = &["mcp_search", "mcp_call"];
const FACES: &[&str] = &[
    "canvas_show",
    "code_map",
    "research",
    "fetch_url",
    "brief_update",
];

/// The host names the environment variable that holds its launch credential.
pub(super) fn launch_token() -> Option<String> {
    let name = std::env::var("SAWYER_MCP_TOKEN_ENV").ok()?;
    if name.is_empty() || name.contains('=') {
        return None;
    }
    std::env::var(name)
        .ok()
        .filter(|token| !token.trim().is_empty())
}

/// Launch order and call budgets. Tool definitions and authority come from discovery.
pub(super) fn launch_tools() -> (Vec<(String, u32)>, bool) {
    match std::env::var("SAWYER_LAUNCH_TOOLS") {
        Ok(value) => parse_launch_tools(&value),
        Err(std::env::VarError::NotPresent) => (vec![], false),
        Err(std::env::VarError::NotUnicode(_)) => (vec![], true),
    }
}

fn parse_launch_tools(value: &str) -> (Vec<(String, u32)>, bool) {
    let Ok(rows) = serde_json::from_str::<Vec<serde_json::Value>>(value) else {
        return (vec![], true);
    };
    let mut names = std::collections::HashSet::new();
    let mut duplicates = std::collections::HashSet::new();
    let mut tools = vec![];
    let mut invalid = false;
    for row in rows {
        if let Some(name) = row.get(0).and_then(|v| v.as_str()) {
            if !names.insert(name.to_owned()) {
                duplicates.insert(name.to_owned());
                invalid = true;
                continue;
            }
        }
        let Ok((name, seconds)) = serde_json::from_value::<(String, u32)>(row) else {
            invalid = true;
            continue;
        };
        if name.trim().is_empty()
            || !(1..=620).contains(&seconds)
            || CONNECTORS.contains(&name.as_str())
            || FACES.contains(&name.as_str())
            || matches!(name.as_str(), "Agent" | "ask_user" | "open_skill")
        {
            invalid = true;
        } else {
            tools.push((name, seconds));
        }
    }
    tools.retain(|(name, _)| !duplicates.contains(name));
    (tools, invalid)
}

struct Endpoint<'a> {
    address_env: &'static str,
    names: &'static [&'static str],
    launch_tools: &'a [(String, u32)],
    surface: Option<UnboundedSender<serde_json::Value>>,
}

impl Endpoint<'_> {
    fn allows(&self, name: &str) -> bool {
        self.names.contains(&name) || self.launch_tools.iter().any(|(tool, _)| tool == name)
    }
}

pub(super) struct Discovery {
    client: Client,
    pub tools: HashMap<String, Arc<RemoteTool>>,
}

impl Discovery {
    pub async fn open(
        selected: &[String],
        token: &str,
        surface: UnboundedSender<serde_json::Value>,
        launch_tools: &[(String, u32)],
    ) -> Self {
        let client = Client::new(Config::default());
        // The legacy connector, research, and fetch HTTP callers share these limits.
        let standard = Arc::new(CallTimeouts::new(
            Duration::from_secs(10),
            Duration::from_secs(35),
        ));
        let deadline = Instant::now() + Duration::from_secs(1);
        let (connectors, faces) = tokio::join!(
            timeout_at(
                deadline,
                list(
                    &client,
                    selected,
                    token,
                    &standard,
                    Endpoint {
                        names: CONNECTORS,
                        address_env: "SAWYER_CONNECTOR_MCP_URL",
                        launch_tools: &[],
                        surface: None
                    }
                )
            ),
            timeout_at(
                deadline,
                list(
                    &client,
                    selected,
                    token,
                    &standard,
                    Endpoint {
                        names: FACES,
                        address_env: "SAWYER_SURFACE_MCP_URL",
                        launch_tools,
                        surface: Some(surface)
                    }
                )
            )
        );
        let tools = [connectors, faces]
            .into_iter()
            .filter_map(|res| res.ok().flatten())
            .flatten()
            .map(|tool| (tool.name().to_owned(), Arc::new(tool)))
            .collect();
        Self { client, tools }
    }
    pub async fn close(&self) {
        self.client.close().await;
    }

    /// A discovery with no launch endpoint, for the servers of `--mcp-config`.
    pub fn empty() -> Self {
        Self {
            client: Client::new(Config::default()),
            tools: HashMap::new(),
        }
    }

    /// Connect each configured server and add every tool that it lists, in
    /// server and catalog order. `taken` holds the names that the run uses
    /// already. A server that fails, or a name that is used twice, is an
    /// error: the host named these servers, so the run depends on them.
    pub async fn add_servers(
        &mut self,
        servers: &[crate::mcp_config::McpServer],
        taken: &[String],
    ) -> Result<Vec<Arc<RemoteTool>>, String> {
        let mut added = Vec::new();
        for server in servers {
            let fault = |e: &dyn std::fmt::Display| format!("server {}: {e}", server.name);
            let connect = self.client.connect(
                &server.url,
                server.headers.clone(),
                "sawyer",
                env!("CARGO_PKG_VERSION"),
            );
            let connection = tokio::time::timeout(Duration::from_secs(10), connect)
                .await
                .map_err(|_| fault(&"no answer in 10 seconds"))?
                .map_err(|e| fault(&e))?;
            // This list is the list of the server at the launch. The run does
            // not read it again, and it does not read a `list_changed`
            // notice of the server.
            let catalog = tokio::time::timeout(Duration::from_secs(10), connection.tools())
                .await
                .map_err(|_| fault(&"no tool list in 10 seconds"))?
                .map_err(|e| fault(&e))?;
            let timeouts = Arc::new(CallTimeouts::new(
                Duration::from_secs(10),
                Duration::from_secs(u64::from(server.call_seconds)),
            ));
            for entry in catalog.iter() {
                let name = entry.name();
                if taken.iter().any(|used| used == name) || self.tools.contains_key(name) {
                    return Err(fault(&format_args!("tool {name} is already used")));
                }
                let tool = Arc::new(
                    RemoteTool::new(Arc::new(entry.clone().with_call_timeouts(timeouts.clone())))
                        .of_server(server.name.as_str()),
                );
                self.tools.insert(name.to_owned(), tool.clone());
                added.push(tool);
            }
        }
        Ok(added)
    }
}

async fn list(
    client: &Client,
    selected: &[String],
    token: &str,
    standard: &Arc<CallTimeouts>,
    endpoint: Endpoint<'_>,
) -> Option<Vec<RemoteTool>> {
    if !selected.iter().any(|n| endpoint.allows(n)) {
        return None;
    }
    let address = std::env::var(endpoint.address_env)
        .ok()
        .filter(|url| !url.is_empty())?;
    let mut headers = HeaderMap::new();
    let mut auth = reqwest::header::HeaderValue::from_str(&format!("Bearer {token}")).ok()?;
    auth.set_sensitive(true);
    headers.insert("authorization", auth);
    if endpoint.surface.is_none() {
        headers.insert("lattis-mcp-view", "sawyer-connectors-v1".parse().ok()?);
    }
    if !endpoint.launch_tools.is_empty() {
        headers.insert("sawyer-launch-tools", "1".parse().ok()?);
    }
    let connection = client
        .connect(&address, headers, "sawyer", env!("CARGO_PKG_VERSION"))
        .await
        .ok()?;
    let catalog = connection.tools().await.ok()?;
    let mut launch_timeouts = HashMap::new();
    let mut tools = Vec::new();
    for entry in catalog.iter() {
        let name = entry.name();
        // The MCP reader already rejects duplicate names across pages.
        if !endpoint.allows(name) {
            if !endpoint.launch_tools.is_empty() {
                // A launch can select a subset of the marked surface.
                continue;
            }
            return None;
        }
        if !selected.iter().any(|n| n == name) {
            continue;
        }
        let tool = if name == "canvas_show" {
            match endpoint.surface.clone() {
                Some(surface) => RemoteTool::with_surface(Arc::new(entry.clone()), surface),
                None => RemoteTool::new(Arc::new(entry.clone())),
            }
        } else {
            let seconds = if name == "code_map" {
                Some(300)
            } else {
                endpoint
                    .launch_tools
                    .iter()
                    .find(|(tool, _)| tool == name)
                    .map(|(_, seconds)| *seconds)
            };
            let timeouts = match seconds {
                Some(seconds) => launch_timeouts.entry(seconds).or_insert_with(|| {
                    Arc::new(CallTimeouts::new(
                        Duration::from_secs(5),
                        Duration::from_secs(u64::from(seconds)),
                    ))
                }),
                None => standard,
            };
            RemoteTool::new(Arc::new(entry.clone().with_call_timeouts(timeouts.clone())))
        };
        tools.push(tool);
    }
    Some(tools)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_launch_slots_leave_only_unambiguous_valid_names() {
        for raw in ["", "null", "{}", "not JSON"] {
            assert_eq!(parse_launch_tools(raw), (vec![], true));
        }
        assert_eq!(parse_launch_tools("[]"), (vec![], false));
        let (tools, invalid) = parse_launch_tools(
            r#"[
            ["valid",1], ["dup",15], ["",15], ["dup",30], ["above",621],
            ["wrong","15"], ["zero",0], false, ["mcp_search",10], ["limit",620]
        ]"#,
        );
        assert!(invalid);
        assert_eq!(tools, [("valid".into(), 1), ("limit".into(), 620)]);
    }

    proptest::proptest! {
        #[test]
        fn prop_only_unique_well_formed_launch_slots_keep_their_order(
            slots in proptest::collection::vec((0u8..10, 0u16..625, proptest::bool::ANY), 1..45)
        ) {
            let name = |i| match i {
                0 => "ask_user".to_owned(),
                1 => "mcp_search".to_owned(),
                _ => format!("slot-{i}"),
            };
            let rows: Vec<_> = slots.iter().map(|&(i, seconds, malformed)| {
                if malformed { serde_json::json!([name(i)]) } else { serde_json::json!([name(i), seconds]) }
            }).collect();
            let expected: Vec<_> = slots.iter()
                .filter(|&&(i, seconds, malformed)| i > 1 && !malformed && (1..=620).contains(&seconds)
                    && slots.iter().filter(|slot| slot.0 == i).count() == 1)
                .map(|&(i, seconds, _)| (name(i), u32::from(seconds))).collect();
            let invalid = expected.len() != slots.len();
            proptest::prop_assert_eq!(parse_launch_tools(&serde_json::to_string(&rows).unwrap()), (expected, invalid));
        }
    }
}
