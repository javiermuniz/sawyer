//! A loopback MCP server over HTTP, and the command of the real binary with
//! an MCP configuration. Never a live server.
// The one load of this file in a test that uses the MCP server: such a
// test takes the model provider from here.
#[allow(dead_code)]
#[path = "headless_provider.rs"]
pub mod http;
use serde_json::{json, Value};
use std::{
    io::Write,
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

/// A recorded MCP request: its method, its authorization header, its params.
pub type Seen = Arc<Mutex<Vec<(String, Option<String>, Value)>>>;

fn reply(socket: &mut TcpStream, status: &str, body: &str) {
    write!(socket, "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).expect("reply to fixture request");
}

/// An MCP server that lists `tools`.
pub struct Server {
    pub url: String,
    pub seen: Seen,
    stop: Arc<AtomicBool>,
}

impl Server {
    /// A server that answers each call with its text.
    pub fn start(tools: &'static [&'static str]) -> Self {
        Self::start_with(tools, true, None)
    }

    /// A server that takes each call and never answers it. It keeps the
    /// connection of the call open.
    pub fn silent(tools: &'static [&'static str]) -> Self {
        Self::start_with(tools, false, None)
    }

    /// A silent server that writes the empty file `marker` when it gets a
    /// call. A test waits for that file, and not for a time.
    pub fn silent_with_marker(tools: &'static [&'static str], marker: PathBuf) -> Self {
        Self::start_with(tools, false, Some(marker))
    }

    /// Write the marker on dispatch. Keep the call open while the script exits.
    pub fn slow_with_marker(tools: &'static [&'static str], marker: PathBuf) -> Self {
        Self::start_with(tools, true, Some(marker))
    }

    fn start_with(tools: &'static [&'static str], answers: bool, marker: Option<PathBuf>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("MCP fixture");
        let url = format!("http://{}/mcp", listener.local_addr().expect("MCP fixture"));
        listener.set_nonblocking(true).expect("MCP fixture");
        let seen: Seen = Arc::default();
        let stop = Arc::new(AtomicBool::new(false));
        let (record, stopping) = (seen.clone(), stop.clone());
        std::thread::spawn(move || {
            // The connections of the calls that get no answer.
            let mut held = Vec::new();
            while !stopping.load(Ordering::SeqCst) {
                let Ok((mut socket, _)) = listener.accept() else {
                    std::thread::sleep(Duration::from_millis(2));
                    continue;
                };
                socket.set_nonblocking(false).expect("MCP fixture");
                socket
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .expect("MCP fixture");
                let request = http::read(&mut socket);
                let method = request.body["method"].as_str().unwrap_or("").to_owned();
                let auth = request
                    .headers
                    .iter()
                    .find(|(k, _)| k == "authorization")
                    .map(|(_, v)| v.clone());
                record.lock().expect("MCP fixture").push((
                    method.clone(),
                    auth,
                    request.body["params"].clone(),
                ));
                let result = match method.as_str() {
                    // A notice has no answer with a result.
                    notice if notice.starts_with("notifications/") => {
                        reply(&mut socket, "202 Accepted", "");
                        continue;
                    }
                    "initialize" => {
                        json!({"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"host","version":"1"}})
                    }
                    "tools/list" => json!({"tools": tools
                        .iter()
                        .map(|name| json!({"name":name,"description":"host tool","inputSchema":{"type":"object"}}))
                        .collect::<Vec<_>>()}),
                    "tools/call" => {
                        if let Some(marker) = &marker {
                            std::fs::write(marker, "").expect("MCP fixture");
                        }
                        if !answers {
                            held.push(socket);
                            continue;
                        }
                        if marker.is_some() {
                            std::thread::sleep(Duration::from_millis(500));
                        }
                        json!({"content":[{"type":"text","text":"host says hello"}],"isError":false})
                    }
                    // The client ends a call that got no answer.
                    _ if !answers => {
                        reply(&mut socket, "202 Accepted", "");
                        continue;
                    }
                    other => panic!("unexpected MCP method {other}"),
                };
                reply(
                    &mut socket,
                    "200 OK",
                    &json!({"jsonrpc":"2.0","id":request.body["id"],"result":result}).to_string(),
                );
            }
        });
        Self { url, seen, stop }
    }

    pub fn methods(&self) -> Vec<String> {
        self.seen
            .lock()
            .expect("MCP fixture")
            .iter()
            .map(|s| s.0.clone())
            .collect()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

/// The secret that [`headless`] gives the binary in the environment
/// variable `HOST_TOKEN`.
pub const HOST_TOKEN: &str = "from-the-environment";

/// The command of the `sawyer` binary for one headless run with the MCP
/// configuration `config`. It has a clean environment, the home directory
/// `home`, and the model catalog of the provider at `model`. The caller adds
/// its options and the prompt.
pub fn headless(home: &Path, model: &str, config: &Value) -> Command {
    let path = home.join("mcp.json");
    std::fs::write(&path, config.to_string()).expect("MCP fixture");
    let mut command = Command::new(env!("CARGO_BIN_EXE_sawyer"));
    command
        .env_clear()
        .envs(std::env::var_os("SystemRoot").map(|root| ("SystemRoot", root)))
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("SAWYER_CONFIG_DIR", home)
        .env("HOST_TOKEN", HOST_TOKEN)
        .current_dir(home)
        .stdin(Stdio::null())
        .args([
            "--model-catalog-url",
            &format!("{model}/agent/model-catalog"),
            "--no-session",
            "--no-context-files",
            "--no-skills",
            "--mcp-config",
            path.to_str().expect("MCP fixture"),
        ]);
    command
}
