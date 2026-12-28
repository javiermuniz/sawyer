#![allow(dead_code)]
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdin, ChildStdout, Command},
    time::timeout,
};

/// The command of the `sawyer` binary in ACP mode. It has a clean
/// environment, the home directory `home`, the model catalog of the provider
/// at `url`, and the options `extra`.
pub fn command(home: &Path, url: &str, extra: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_sawyer"));
    command
        .env_clear()
        // Winsock needs the system directory in an otherwise clean environment.
        .envs(std::env::var_os("SystemRoot").map(|root| ("SystemRoot", root)))
        .current_dir(home)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("SAWYER_CONFIG_DIR", home)
        .args([
            "acp",
            "--model-catalog-url",
            &format!("{url}/agent/model-catalog"),
            "--no-context-files",
            "--no-skills",
        ])
        .args(extra);
    command
}

/// The path of the Python program of this machine, for an MCP server of a
/// test that is a script.
pub fn python() -> String {
    let found = std::process::Command::new("python3")
        .args(["-c", "import sys; print(sys.executable)"])
        .output()
        .expect("start python3");
    assert!(found.status.success(), "python3 failed");
    String::from_utf8(found.stdout)
        .expect("the path of python3")
        .trim()
        .to_owned()
}

/// The answer of the client to the permission request `asked`: the option
/// of the kind `kind`.
pub fn select(asked: &Value, kind: &str) -> Value {
    let options = asked["params"]["options"]
        .as_array()
        .expect("the options of the request");
    let option = options
        .iter()
        .find(|option| option["kind"] == kind)
        .expect("an option of this kind")["optionId"]
        .clone();
    json!({"jsonrpc":"2.0","id":asked["id"],"result":{"outcome":{"outcome":"selected","optionId":option}}})
}

pub struct Client {
    input: ChildStdin,
    output: Lines<BufReader<ChildStdout>>,
    pub session: Value,
    cwd: PathBuf,
    /// Each message that the client read, in the order of the messages.
    pub log: Vec<Value>,
}

impl Client {
    pub async fn start(command: &mut Command, cwd: &Path, host: bool) -> (Child, Self) {
        let capabilities = if host {
            json!({"_meta":{"dev.sawyer/host":1}})
        } else {
            json!({})
        };
        let (child, mut client, init) = Self::initialize(command, cwd, capabilities).await;
        if host {
            assert_eq!(init["agentCapabilities"]["_meta"]["dev.sawyer/host"], 1);
        }
        client.open("session/new", None).await;
        (child, client)
    }
    pub async fn initialize(
        command: &mut Command,
        cwd: &Path,
        capabilities: Value,
    ) -> (Child, Self, Value) {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .expect("start ACP fixture");
        let mut client = Self {
            input: child.stdin.take().expect("ACP stdin"),
            output: BufReader::new(child.stdout.take().expect("ACP stdout")).lines(),
            session: Value::Null,
            cwd: cwd.to_owned(),
            log: Vec::new(),
        };
        let init = client
            .call(
                "initialize",
                json!({"protocolVersion":1,"clientCapabilities":capabilities}),
            )
            .await;
        assert_eq!(init["protocolVersion"], 1);
        (child, client, init)
    }
    pub async fn write(&mut self, row: Value) {
        self.input
            .write_all(format!("{row}\n").as_bytes())
            .await
            .expect("write ACP message");
    }
    pub async fn read(&mut self) -> Value {
        let line = timeout(Duration::from_secs(10), self.output.next_line())
            .await
            .expect("ACP deadline")
            .expect("read ACP message")
            .expect("unexpected EOF");
        let row: Value =
            serde_json::from_str(&line).expect("ACP stdout must contain only protocol messages");
        assert_eq!(row["jsonrpc"], "2.0", "{row}");
        if row["method"] == "_dev.sawyer/event" {
            let event = &row["params"]["event"];
            match event["type"].as_str() {
                Some("message_update") => assert!(
                    matches!(
                        event["assistantMessageEvent"]["type"].as_str(),
                        Some("text_delta" | "thinking_delta")
                    ),
                    "{event}"
                ),
                Some("message_end") => assert_eq!(event["message"]["role"], "assistant", "{event}"),
                Some("agent_end") => assert_eq!(event, &json!({"type":"agent_end"})),
                Some("compaction_start") => assert!(event["overflow"].is_boolean(), "{event}"),
                Some(
                    "agent_start"
                    | "background_job"
                    | "tool_execution_start"
                    | "nested_tool_call"
                    | "tool_execution_end"
                    | "tool_execution_skipped"
                    | "tool_recovery_required"
                    | "compaction"
                    | "compaction_failed"
                    | "run_blocked"
                    | "run_error"
                    | "warning",
                ) => {}
                _ => panic!("unexpected host event: {event}"),
            }
        }
        self.log.push(row.clone());
        row
    }
    /// The position in the log of the first message for which `test` is
    /// true.
    pub fn position(&self, what: &str, test: impl Fn(&Value) -> bool) -> usize {
        self.log
            .iter()
            .position(test)
            .unwrap_or_else(|| panic!("no message: {what}\n{:#?}", self.log))
    }
    /// The positions in the log of the session updates of the kind `kind`
    /// for the call `id` with the status `status`.
    pub fn update_positions(&self, kind: &str, id: &str, status: &str) -> Vec<usize> {
        let found = |row: &Value| {
            let update = &row["params"]["update"];
            row["method"] == "session/update"
                && update["sessionUpdate"] == kind
                && update["toolCallId"] == id
                && update["status"] == status
        };
        let rows = self.log.iter().enumerate();
        rows.filter(|(_, row)| found(row))
            .map(|(at, _)| at)
            .collect()
    }
    /// The position in the log of the first session update of the kind
    /// `kind` for the call `id` with the status `status`.
    pub fn update_position(&self, kind: &str, id: &str, status: &str) -> usize {
        let first = self.update_positions(kind, id, status).first().copied();
        first.unwrap_or_else(|| panic!("no message: {kind} {id} {status}\n{:#?}", self.log))
    }
    /// The number of `tool_call` updates for the call `id`.
    pub fn announcements(&self, id: &str) -> usize {
        self.log
            .iter()
            .filter(|row| {
                let update = &row["params"]["update"];
                update["sessionUpdate"] == "tool_call" && update["toolCallId"] == id
            })
            .count()
    }
    pub async fn send(&mut self, id: Value, method: &str, params: Value) {
        self.write(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
            .await;
    }
    pub async fn response(&mut self, id: Value) -> Value {
        loop {
            let row = self.read().await;
            if row.get("id").is_some() {
                assert_eq!(row["id"], id, "{row}");
                return row;
            }
            if row["method"] == "_dev.sawyer/event" {
                assert!(row["params"]["runId"].is_null(), "{row}");
                assert!(row["params"]["event"]["type"].is_string(), "{row}");
            } else {
                assert_eq!(row["method"], "session/update", "{row}");
            }
        }
    }
    pub async fn call(&mut self, method: &str, params: Value) -> Value {
        let id = json!(method);
        self.send(id.clone(), method, params).await;
        let r = self.response(id).await;
        r.get("result").unwrap_or_else(|| panic!("{r}")).clone()
    }
    pub async fn open(&mut self, method: &str, id: Option<Value>) -> Value {
        if !self.session.is_null() {
            self.call("session/close", json!({"sessionId":self.session}))
                .await;
        }
        let mut params = json!({"cwd":self.cwd,"mcpServers":[]});
        if let Some(id) = &id {
            params["sessionId"] = id.clone();
        }
        let r = self.call(method, params).await;
        self.session = id.unwrap_or_else(|| r["sessionId"].clone());
        assert!(self.session.is_string());
        r
    }
    pub async fn host_send(&mut self, id: Value, name: &str, mut params: Value) {
        params["sessionId"] = self.session.clone();
        self.send(id, &format!("_dev.sawyer/{name}"), params).await;
    }
    pub async fn host(&mut self, name: &str, params: Value) -> Value {
        self.host_send(json!(name), name, params).await;
        let r = self.response(json!(name)).await;
        r.get("result").unwrap_or_else(|| panic!("{r}")).clone()
    }
    pub async fn prompt(&mut self, id: Value, text: &str, choice: Option<Value>) {
        let mut params = json!({"sessionId":self.session,"prompt":[{"type":"text","text":text}]});
        if let Some(choice) = choice {
            params["_meta"] = json!({"dev.sawyer/heldInputs":choice});
        }
        self.send(id, "session/prompt", params).await;
    }
    pub async fn cancel(&mut self) {
        self.write(
            json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":self.session}}),
        )
        .await;
    }
    pub async fn next_host_row(&mut self, run: &Value) -> Value {
        loop {
            let row = self.read().await;
            match row["method"].as_str() {
                Some("session/update") => {
                    assert_eq!(row["params"]["sessionId"], self.session);
                }
                Some("_dev.sawyer/event") => {
                    let p = &row["params"];
                    assert_eq!(p["sessionId"], self.session);
                    assert_eq!(&p["requestId"], run);
                    assert!(p["runId"].is_string());
                    return p["event"].clone();
                }
                _ => return row,
            }
        }
    }
    /// Read to the next permission request. Each other message must be a
    /// session update.
    pub async fn next_permission(&mut self) -> Value {
        let row = self.next_host_row(&Value::Null).await;
        assert_eq!(row["method"], "session/request_permission", "{row}");
        assert_eq!(row["params"]["sessionId"], self.session, "{row}");
        row
    }
    /// Read to the response of the prompt `id`. Each other message must be a
    /// session update or an event of that prompt. The answer has the events.
    pub async fn finish(&mut self, id: Value, reason: &str) -> Vec<Value> {
        let mut events = Vec::new();
        loop {
            let row = self.next_host_row(&id).await;
            if row.get("jsonrpc").is_some() {
                assert_eq!(row["id"], id, "{row}");
                assert_eq!(row["result"]["stopReason"], reason, "{row}");
                return events;
            }
            events.push(row);
        }
    }
}
