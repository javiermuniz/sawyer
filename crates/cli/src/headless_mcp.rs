//! Discover the MCP servers of one run. Server descriptions supply no permissions.
use std::{collections::HashMap, sync::Arc, time::Duration};

use futures::{channel::mpsc::UnboundedSender, future::join_all};
use sawyer_runtime_mcp::{CallTimeouts, Client, Config};
use sawyer_tools::native_tool::RemoteTool;
use tokio::time::timeout;

use crate::mcp_config::McpServer;

/// Context and message ingress share this credential, independently of MCP discovery.
pub(super) fn launch_token() -> Option<String> {
    let name = std::env::var("SAWYER_MCP_TOKEN_ENV").ok()?;
    if name.is_empty() || name.contains('=') {
        return None;
    }
    std::env::var(name)
        .ok()
        .filter(|token| !token.trim().is_empty())
}

pub(super) struct Discovery {
    client: Client,
    pub children: HashMap<String, Arc<RemoteTool>>,
    pub child_defaults: Vec<String>,
}

impl Discovery {
    pub fn empty() -> Self {
        Self {
            client: Client::new(Config::default()),
            children: HashMap::new(),
            child_defaults: Vec::new(),
        }
    }

    pub async fn close(&self) {
        self.client.close().await;
    }

    /// Keep server order and catalog order. A name collision must never redirect a call.
    pub async fn add_servers(
        &mut self,
        servers: &[McpServer],
        taken: &[String],
        surface: UnboundedSender<serde_json::Value>,
        mut warning: impl FnMut(String),
    ) -> Result<Vec<Arc<RemoteTool>>, String> {
        let mut names: std::collections::HashSet<_> = taken.iter().cloned().collect();
        let mut added = Vec::new();
        let catalogs = join_all(servers.iter().map(|server| async {
            let list = discover(&self.client, server, &surface);
            // Optional launcher servers must not block local work. Explicit servers are required.
            if server.source.policy().is_some() {
                match timeout(Duration::from_secs(1), list).await {
                    Ok(Ok(tools)) => Ok(tools),
                    Ok(Err(_)) => Err(format!("MCP server {}: discovery failed", server.name)),
                    Err(_) => Err(format!("MCP server {}: discovery timed out", server.name)),
                }
            } else {
                list.await
                    .map_err(|e| format!("{}: server {}: {e}", server.source.label(), server.name))
            }
        }))
        .await;
        for (server, catalog) in servers.iter().zip(catalogs) {
            let catalog = match catalog {
                Err(error) if server.source.policy().is_some() => {
                    warning(error);
                    continue;
                }
                other => other?,
            };
            for tool in catalog {
                let name = tool.name();
                if !names.insert(name.to_owned()) {
                    return Err(format!(
                        "{}: server {}: tool {name} is already used",
                        server.source.label(),
                        server.name
                    ));
                }
                if let Some(policy) = server.source.policy() {
                    let default = policy.child_tools.iter().any(|n| n == name);
                    if default {
                        self.child_defaults.push(name.to_owned());
                    }
                    if default || policy.explicit_child_tools.iter().any(|n| n == name) {
                        self.children.insert(name.to_owned(), tool.clone());
                    }
                }
                added.push(tool);
            }
        }
        Ok(added)
    }
}

async fn discover(
    client: &Client,
    server: &McpServer,
    surface: &UnboundedSender<serde_json::Value>,
) -> Result<Vec<Arc<RemoteTool>>, String> {
    let connect = client.connect(
        &server.url,
        server.headers.clone(),
        "sawyer",
        env!("CARGO_PKG_VERSION"),
    );
    let connection = timeout(Duration::from_secs(10), connect)
        .await
        .map_err(|_| "no answer in 10 seconds")?
        .map_err(|e| e.to_string())?;
    let catalog = timeout(Duration::from_secs(10), connection.tools())
        .await
        .map_err(|_| "no tool list in 10 seconds")?
        .map_err(|e| e.to_string())?;
    let mut tools = Vec::new();
    let mut timeouts = HashMap::new();
    for entry in catalog.iter() {
        let name = entry.name();
        let policy = server.source.policy();
        if policy.is_some_and(|p| p.exclude_tools.iter().any(|n| n == name)) {
            continue;
        }
        let seconds = policy
            .and_then(|p| p.tool_timeout_seconds.get(name))
            .copied()
            .unwrap_or(server.call_seconds);
        let timeouts = timeouts.entry(seconds).or_insert_with(|| {
            Arc::new(CallTimeouts::new(
                Duration::from_secs(10),
                Duration::from_secs(u64::from(seconds)),
            ))
        });
        let inner = Arc::new(entry.clone().with_call_timeouts(timeouts.clone()));
        let tool = if policy.is_some_and(|p| p.surface_tools.iter().any(|n| n == name)) {
            if std::env::var("SAWYER_CANVAS_OSC").as_deref() != Ok("1") {
                continue;
            }
            RemoteTool::with_surface(inner, surface.clone())
        } else {
            RemoteTool::new(inner)
        };
        let tool = match policy {
            Some(p) => tool.with_plan_access(p.plan_tools.iter().any(|n| n == name)),
            None => tool.of_server(server.name.as_str()),
        };
        tools.push(Arc::new(tool));
    }
    Ok(tools)
}
