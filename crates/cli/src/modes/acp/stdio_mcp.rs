//! The launcher approves server definitions. Tool approval is separate from permission to start a process.
use crate::args::Opts;
use futures::{stream, StreamExt};
use rmcp::{
    model::CallToolRequestParams, service::RunningService, RoleClient, ServiceError, ServiceExt,
};
use sawyer_runtime_interfaces::{
    AbortSignal, Tool, ToolCompletion, ToolDefinition, ToolEvent, ToolEventStream, ToolInvocation,
    ToolOutput,
};
use sawyer_tools::native_tool::{RemoteTool, SelectedTool};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{collections::HashSet, path::Path, process::Stdio, sync::Arc, time::Duration};
use tokio::process::{Child, Command};

#[derive(Deserialize)]
struct Variable {
    name: String,
    value: String,
}
#[derive(Deserialize)]
struct Definition {
    name: String,
    command: String,
    args: Vec<String>,
    env: Vec<Variable>,
}
fn definitions(p: &Value, opts: &Opts) -> Result<Vec<Definition>, String> {
    let mut list = Vec::new();
    let mut names = HashSet::new();
    for raw in p["mcpServers"]
        .as_array()
        .ok_or("expected mcpServers array")?
    {
        let name = raw["name"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .ok_or("invalid MCP server name")?;
        if !names.insert(name) {
            return Err("duplicate MCP server name".into());
        }
        if raw["type"] == "http" {
            continue;
        }
        if !(raw["type"].is_null() || raw["type"] == "stdio") {
            return Err("unsupported MCP transport".into());
        }
        if opts.read_only_bash || !opts.trusted_mcp.contains(raw) {
            return Err("MCP process not authorized by launcher".into());
        }
        let d: Definition =
            serde_json::from_value(raw.clone()).map_err(|_| "invalid stdio MCP definition")?;
        if !Path::new(&d.command).is_absolute()
            || d.command.contains('\0')
            || d.args.iter().any(|a| a.contains('\0'))
            || d.env.iter().any(|v| {
                v.name.is_empty() || v.name.contains(['=', '\0']) || v.value.contains('\0')
            })
        {
            return Err("invalid MCP process arguments".into());
        }
        list.push(d);
    }
    Ok(list)
}
pub(super) fn check(p: &Value, opts: &Opts) -> Result<(), String> {
    definitions(p, opts).map(drop)
}
struct Connection {
    peer: RunningService<RoleClient, ()>,
    _child: Child,
}
struct Bound {
    definition: ToolDefinition,
    connection: Arc<Connection>,
}
impl Tool for Bound {
    fn definition(&self) -> ToolDefinition {
        self.definition.clone()
    }
    fn execute(&self, call: ToolInvocation, signal: AbortSignal) -> ToolEventStream<'_> {
        stream::once(async move {
            let mut req = CallToolRequestParams::new(self.definition.name.clone());
            req.arguments = call.arguments.as_object().cloned();
            let request = self.connection.peer.call_tool(req);
            let answer = tokio::select! {
                r = tokio::time::timeout(Duration::from_secs(300), request) => r.ok(),
                // The server gets no `notifications/cancelled`.
                () = signal.wait() => None,
            };
            let completion = match answer {
                Some(Ok(r)) => {
                    let mut output = ToolOutput::text("");
                    output.content.clear();
                    for c in r.content {
                        let value = json!(c);
                        let content = serde_json::from_value(value.clone()).unwrap_or_else(|_| {
                            sawyer_ai::InputContent::Text(sawyer_ai::TextContent {
                                text: value.to_string(),
                                ..Default::default()
                            })
                        });
                        output.content.push(content);
                    }
                    if output.content.is_empty() {
                        if let Some(value) = r.structured_content {
                            output = ToolOutput::text(value.to_string());
                        }
                    }
                    ToolCompletion::Known {
                        output,
                        error: r.is_error.unwrap_or(false),
                    }
                }
                // Use the same text as `projection::rpc_error` in sawyer-runtime-mcp.
                Some(Err(ServiceError::McpError(error))) => ToolCompletion::Known {
                    output: ToolOutput::text(error.message.into_owned()),
                    error: true,
                },
                _ => ToolCompletion::Uncertain {
                    reason: "MCP call ended without a known result".into(),
                },
            };
            ToolEvent::Complete(completion)
        })
        .boxed()
    }
}
pub(crate) async fn discover(
    params: &Value,
    opts: &Opts,
    cwd: &Path,
    key: Option<&str>,
    taken: &[String],
) -> Result<Vec<SelectedTool>, String> {
    let mut names = taken.iter().cloned().collect::<HashSet<_>>();
    let mut tools = Vec::new();
    for d in definitions(params, opts)? {
        let mut cmd = Command::from(sawyer_tools::native_env::subprocess_command(
            &d.command, key,
        ));
        cmd.current_dir(cwd).args(d.args).env_clear();
        for k in ["PATH", "SystemRoot", "LANG"] {
            if let Some(v) = std::env::var_os(k) {
                cmd.env(k, v);
            }
        }
        for v in d.env {
            cmd.env(v.name, v.value);
        }
        if let Some(k) = key {
            cmd.env_remove(k);
        }
        if let Ok(k) = std::env::var("SAWYER_MCP_TOKEN_ENV") {
            cmd.env_remove(k);
        }
        let mut child = cmd
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|e| format!("MCP server {}: {e}", d.name))?;
        let io = (
            child.stdout.take().ok_or("missing MCP stdout")?,
            child.stdin.take().ok_or("missing MCP stdin")?,
        );
        let peer = tokio::time::timeout(Duration::from_secs(10), ().serve(io))
            .await
            .map_err(|_| "MCP initialization timed out")?
            .map_err(|_| "MCP initialization failed")?;
        // This list is the list of the server at the launch. The run does
        // not read it again.
        let entries = tokio::time::timeout(Duration::from_secs(10), peer.list_all_tools())
            .await
            .map_err(|_| "MCP discovery timed out")?
            .map_err(|_| "MCP discovery failed")?;
        let connection = Arc::new(Connection {
            peer,
            _child: child,
        });
        for t in entries {
            let name = t.name.into_owned();
            if !names.insert(name.clone()) {
                return Err(format!("duplicate MCP tool: {name}"));
            }
            let definition = ToolDefinition {
                label: name.clone(),
                name,
                description: t.description.map(|s| s.into_owned()).unwrap_or_default(),
                parameters: json!(t.input_schema),
            };
            tools.push(SelectedTool::Bound(Arc::new(
                RemoteTool::new(Arc::new(Bound {
                    definition,
                    connection: connection.clone(),
                }))
                .of_server(d.name.as_str()),
            )));
        }
    }
    Ok(tools)
}
