//! Map ACP operations to native controls. Only correlated client replies can release an approval.
use super::*;
use base64::Engine;
use sawyer_agent::composition::UNKNOWN_RESULT;

pub(super) enum Callback {
    Permission(String),
    Question(String),
}
fn text(s: &str) -> Value {
    json!({"type":"text","text":s})
}
fn chunk(kind: &str, content: Value) -> Value {
    json!({"sessionUpdate":kind,"content":content})
}
fn contents(v: &Value) -> Vec<Value> {
    v.as_array()
        .into_iter()
        .flatten()
        .map(|c| json!({"type":"content","content":c}))
        .collect()
}
/// The key of the id of the parent call, in the `_meta` of a nested call.
const PARENT: &str = "dev.sawyer/parentToolCallId";
/// The `tool_call` of a call. `parent` is the call that made a nested call.
fn tool(id: &Value, name: &str, args: &Value, parent: Option<&str>) -> Value {
    let kind = match name {
        "edit" | "write" => "edit",
        "read" => "read",
        "grep" | "find" | "ls" => "search",
        "bash" => "execute",
        _ => "other",
    };
    let title = args["_call_description"]
        .as_str()
        .or(args["command"].as_str())
        .or(args["path"].as_str())
        .unwrap_or(name);
    let mut call = json!({"sessionUpdate":"tool_call","toolCallId":id,"title":title,"kind":kind,"status":"pending","rawInput":args});
    if let Some(parent) = parent {
        call["_meta"] = json!({ PARENT: parent });
    }
    call
}
/// The final `tool_call_update` of a call that got no result.
fn closed(id: &str, why: &str) -> Value {
    json!({"sessionUpdate":"tool_call_update","toolCallId":id,"status":"failed","content":[{"type":"content","content":text(why)}]})
}
fn history_updates(m: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    let role = m["role"].as_str().unwrap_or_default();
    let kind = if role == "user" {
        "user_message_chunk"
    } else {
        "agent_message_chunk"
    };
    if role == "toolResult" {
        out.push(json!({"sessionUpdate":"tool_call_update","toolCallId":m["toolCallId"],"status":if m["isError"]==true{"failed"}else{"completed"},"content":contents(&m["content"])}));
        return out;
    }
    if let Some(s) = m["content"].as_str() {
        out.push(chunk(kind, text(s)))
    }
    for c in m["content"].as_array().into_iter().flatten() {
        match c["type"].as_str() {
            Some("text" | "image") => out.push(chunk(kind, c.clone())),
            Some("thinking") => out.push(chunk(
                "agent_thought_chunk",
                text(c["thinking"].as_str().unwrap_or_default()),
            )),
            Some("toolCall") => out.push(tool(
                &c["id"],
                c["name"].as_str().unwrap_or_default(),
                &c["arguments"],
                None,
            )),
            _ => (),
        }
    }
    out
}
fn input(p: &Value) -> Result<(String, Option<Vec<ImageContent>>), String> {
    let mut parts = Vec::new();
    let mut images = Vec::new();
    for c in p["prompt"]
        .as_array()
        .ok_or("expected prompt content array")?
    {
        match c["type"].as_str() {
            Some("text") => parts.push(c["text"].as_str().ok_or("invalid text")?.to_owned()),
            Some("image") => {
                images.push(serde_json::from_value(c.clone()).map_err(|e| e.to_string())?)
            }
            Some("resource_link") => {
                parts.push(c["uri"].as_str().ok_or("missing resource URI")?.to_owned())
            }
            Some("resource") => {
                let r = &c["resource"];
                let uri = r["uri"].as_str().ok_or("missing resource URI")?;
                if let Some(t) = r["text"].as_str() {
                    parts.push(format!("{uri}\n{t}"));
                } else {
                    let data = r["blob"].as_str().ok_or("missing resource content")?;
                    let mime = r["mimeType"].as_str().unwrap_or("application/octet-stream");
                    if mime.starts_with("image/") {
                        images.push(ImageContent {
                            data: data.into(),
                            mime_type: mime.into(),
                        });
                    } else {
                        let bytes = base64::engine::general_purpose::STANDARD
                            .decode(data)
                            .map_err(|_| "invalid resource encoding")?;
                        parts.push(format!(
                            "{uri}\n{}",
                            String::from_utf8(bytes).map_err(|_| "unsupported binary resource")?
                        ));
                    }
                }
            }
            _ => return Err("unsupported prompt content".into()),
        }
    }
    Ok((parts.join("\n"), (!images.is_empty()).then_some(images)))
}
impl<W: tokio::io::AsyncWrite + Unpin> Session<W> {
    fn host(&self) -> bool {
        self.setup.capabilities["_meta"][server::HOST] == 1
    }
    pub(super) fn config_options(&self) -> Value {
        json!([
            {"type":"select","id":"model","name":"Model","category":"model","currentValue":self.model.id,"options":self.models.iter().map(|m|json!({"value":m.id,"name":m.name})).collect::<Vec<_>>()},
            {"type":"select","id":"thinking","name":"Thinking level","category":"thought_level","currentValue":thinking_to_str(self.reasoning),"options":(["off","minimal","low","medium","high","xhigh"].map(|v|json!({"value":v,"name":v})))}
        ])
    }
    pub(super) async fn open(&mut self) -> Result<(), String> {
        if self.setup.method == "session/load" {
            let history = self
                .session
                .composition
                .idle_history()
                .map_err(|e| e.to_string())?;
            for message in history.messages_with_nested() {
                let (message, nested) = message?;
                // The nested calls of a call come before its result, as in
                // a run.
                for call in &nested {
                    self.show_nested(call).await;
                }
                for u in history_updates(&json!(message)) {
                    // A call is open from its `tool_call` to its result, as
                    // in a run. Thus a later call with the same id gets a
                    // `tool_call` of its own, and so do its nested calls.
                    let id = u["toolCallId"].as_str().unwrap_or_default();
                    match u["sessionUpdate"].as_str() {
                        Some("tool_call") if !self.is_open(id) => {
                            self.open_tools.push((id.to_owned(), Value::Null));
                        }
                        Some("tool_call_update") => {
                            self.close(id);
                        }
                        _ => {}
                    }
                    self.update(u).await;
                }
            }
            // A stored call with no result has no final update.
            self.open_tools.clear();
        }
        let mut data = json!({"modes":{"currentModeId":self.mode,"availableModes":[{"id":"agent","name":"Agent"},{"id":"chat","name":"Chat without tools"}]},"configOptions":self.config_options()});
        if matches!(self.setup.method.as_str(), "session/new" | "session/fork") {
            data["sessionId"] = json!(self.setup.session);
        }
        self.send(server::result(&self.setup.id, data)).await;
        self.update(json!({"sessionUpdate":"available_commands_update","availableCommands":[{"name":"clear","description":"Clear the context and retain the previous branch"},{"name":"compact","description":"Summarize older messages","input":{"hint":"Optional summary instructions"}},{"name":"regenerate","description":"Answer the last input again"},{"name":"send-held","description":"Send recovered inputs before a new prompt","input":{"hint":"New prompt"}},{"name":"drop-held","description":"Drop recovered inputs and send a new prompt","input":{"hint":"New prompt"}}]})).await;
        self.report_open().await;
        Ok(())
    }
    pub(super) async fn set_mode(&mut self, id: Option<&Value>, mode: &str) {
        if matches!(mode, "chat" | "agent") {
            self.mode = mode.into();
            self.update(json!({"sessionUpdate":"current_mode_update","currentModeId":mode}))
                .await;
            self.respond_ok(id, "set_mode", None).await;
        } else {
            self.respond_err(id, "set_mode", "unknown mode").await;
        }
    }
    pub(super) async fn update(&mut self, u: Value) {
        self.send(json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":self.setup.session,"update":u}})).await;
    }
    pub(super) async fn chat(&mut self, s: &str) {
        self.update(chunk("agent_message_chunk", text(s))).await;
    }
    pub(super) async fn host_event(&mut self, event: impl Serialize) {
        if self.host() {
            self.send(json!({"jsonrpc":"2.0","method":"_dev.sawyer/event","params":{"sessionId":self.setup.session,"runId":self.run_id,"requestId":self.request_id,"event":event}})).await;
        }
    }
    pub(super) async fn finish_turn(&mut self, end: End) {
        let failure = match end {
            End::Success => None,
            End::TurnLimit => {
                self.stop = "max_turn_requests";
                None
            }
            End::Failure(why) => Some(why.map_or_else(|| "run failed".into(), |s| s.into_owned())),
            End::Refused(s) => Some(s.into()),
            End::MissingPrompt => Some("run is blocked".into()),
        };
        if let Some(reason) = &failure {
            self.host_event(json!({"type":"run_error","error":reason}))
                .await;
        }
        // Each call that the client has gets a final update before the
        // answer to the prompt.
        let why = if self.stop == "cancelled" {
            "Cancelled"
        } else {
            "The run ended before this call"
        };
        // A call with an unknown result is not a call that did not run. Its
        // final update has the text of an unknown result.
        //
        // Model: `specs/agent-runtime/code_mode_display.qnt`, the rule
        // `UnknownIsTold`.
        let unknown = std::mem::take(&mut self.unknown_tools);
        // The last call that the client got closes first. Thus a nested
        // call closes before its parent call.
        for (id, _) in std::mem::take(&mut self.open_tools).into_iter().rev() {
            let why = if unknown.contains(&id) {
                UNKNOWN_RESULT
            } else {
                why
            };
            self.update(closed(&id, why)).await;
        }
        self.callbacks
            .retain(|_, cb| matches!(cb, Callback::Question(_)));
        self.questions
            .retain(|ticket, _| self.ask_broker.has_pending(ticket));
        let mut ids = std::mem::take(&mut self.steering_ids);
        self.run_id = None;
        ids.extend(self.request_id.take());
        for id in ids {
            if let Some(e) = failure.as_ref().filter(|_| self.stop != "cancelled") {
                self.respond_err(Some(&id), "prompt", e).await;
            } else {
                self.send(server::result(&id, json!({"stopReason":self.stop})))
                    .await;
            }
        }
    }
    /// The client has the `tool_call` of the call with this id, and no
    /// final update for it.
    fn is_open(&self, id: &str) -> bool {
        self.open_tools.iter().any(|(open, _)| open == id)
    }
    /// The call gets its final update now. Returns its arguments.
    fn close(&mut self, id: &str) -> Option<Value> {
        let at = self.open_tools.iter().position(|(open, _)| open == id)?;
        // A later call with the same id is a different call.
        self.unknown_tools.retain(|unknown| unknown != id);
        Some(self.open_tools.remove(at).1)
    }
    /// Send the `tool_call` of a call. An open call has one `tool_call`: the
    /// events of a run and the approval requests come on two channels, and
    /// each one can be the first to name a call. After the final update of
    /// a call, its id can name a later call: the model can use one call id
    /// in more than one round. That call gets a `tool_call` of its own.
    async fn announce(&mut self, id: &str, name: &str, args: &Value, parent: Option<&str>) {
        if self.is_open(id) {
            return;
        }
        self.open_tools.push((id.to_owned(), args.clone()));
        self.update(tool(&json!(id), name, args, parent)).await;
    }
    /// Send the `tool_call` of a nested call, after the `tool_call` of its
    /// parent call.
    async fn announce_nested(&mut self, parent: &str, id: &str, name: &str, args: &Value) {
        if !self.is_open(parent) {
            // An approval request came before the start event of the parent.
            let (parent_name, parent_args) = self
                .session
                .composition
                .tool_call(parent)
                .unwrap_or_else(|| (parent.to_owned(), Value::Null));
            self.announce(parent, &parent_name, &parent_args, None)
                .await;
        }
        self.announce(id, name, args, Some(parent)).await;
    }
    /// Send a state of a nested call: its `tool_call` one time, and a
    /// `tool_call_update` when it runs and when it ends.
    async fn show_nested(&mut self, call: &NestedToolCall) {
        let id = call.tool_call_id.as_str();
        self.announce_nested(&call.parent_tool_call_id, id, &call.tool_name, &call.args)
            .await;
        match call.status {
            NestedStatus::Pending | NestedStatus::Waiting => {}
            NestedStatus::Running => {
                self.update(
                    json!({"sessionUpdate":"tool_call_update","toolCallId":id,"status":"in_progress"}),
                )
                .await
            }
            NestedStatus::Completed => {
                self.close(id);
                self.update(
                    json!({"sessionUpdate":"tool_call_update","toolCallId":id,"status":"completed"}),
                )
                .await
            }
            NestedStatus::Failed | NestedStatus::Skipped => {
                self.close(id);
                self.update(closed(id, &call.state_text())).await
            }
            // The call started, and no result came.
            NestedStatus::Unknown => {
                self.close(id);
                self.update(closed(id, UNKNOWN_RESULT)).await
            }
        }
    }
    pub(super) async fn publish_nested(&mut self, call: &NestedToolCall) {
        self.host_event(call).await;
        self.show_nested(call).await;
    }
    pub(super) async fn publish(&mut self, event: &AgentEvent) {
        use sawyer_ai::{AssistantMessageEvent as Delta, Message};
        let publish_host = match event {
            AgentEvent::AgentEnd { .. } => {
                self.host_event(json!({"type":"agent_end"})).await;
                return;
            }
            AgentEvent::TurnStart
            | AgentEvent::TurnEnd { .. }
            | AgentEvent::MessageStart { .. }
            | AgentEvent::Retry { .. }
            | AgentEvent::MaxTurns { .. } => return,
            AgentEvent::MessageUpdate {
                assistant_message_event,
            } => match assistant_message_event.as_ref() {
                Delta::TextDelta { .. } | Delta::ThinkingDelta { .. } => true,
                _ => return,
            },
            AgentEvent::MessageEnd {
                message: Message::Assistant(_),
            } => true,
            AgentEvent::MessageEnd { .. } => return,
            AgentEvent::Truncated { .. } | AgentEvent::ToolExecutionUpdate { .. } => false,
            AgentEvent::AgentStart
            | AgentEvent::ToolExecutionStart { .. }
            | AgentEvent::ToolExecutionEnd { .. }
            | AgentEvent::ToolExecutionSkipped { .. }
            | AgentEvent::ToolRecoveryRequired { .. }
            | AgentEvent::CompactionStart { .. }
            | AgentEvent::Compaction { .. }
            | AgentEvent::CompactionFailed { .. }
            | AgentEvent::RunBlocked { .. }
            | AgentEvent::RunError { .. } => true,
            _ => return,
        };
        let e = json!(event);
        if publish_host {
            self.host_event(&e).await;
        }
        let id = &e["toolCallId"];
        let key = id.as_str().unwrap_or_default();
        match e["type"].as_str() {
            Some("message_update") => {
                let m = &e["assistantMessageEvent"];
                if let Some(s) = m["delta"].as_str() {
                    match m["type"].as_str() {
                        Some("text_delta") => self.chat(s).await,
                        Some("thinking_delta") => {
                            self.update(chunk("agent_thought_chunk", text(s))).await
                        }
                        _ => (),
                    }
                }
            }
            Some("tool_execution_start") => {
                self.announce(
                    key,
                    e["toolName"].as_str().unwrap_or_default(),
                    &e["args"],
                    None,
                )
                .await;
            }
            Some("tool_execution_update") => {
                let r = &e["partialResult"];
                if let (Some(batch), Some(ticket)) = (
                    r.pointer("/details/questionsReady"),
                    r.pointer("/details/questionTicket").and_then(Value::as_str),
                ) {
                    self.question(key, ticket, batch).await;
                } else {
                    self.update(json!({"sessionUpdate":"tool_call_update","toolCallId":id,"status":"in_progress","content":contents(&r["content"])})).await;
                }
            }
            Some("tool_execution_end") => {
                let args = self.close(key).unwrap_or_default();
                self.questions
                    .retain(|ticket, _| self.ask_broker.has_pending(ticket));
                let r = &e["result"];
                let mut content = contents(&r["content"]);
                if e["isError"] != true && e["toolName"] == "edit" {
                    if let Some(path) = args["path"].as_str() {
                        for edit in args["edits"].as_array().into_iter().flatten() {
                            content.push(json!({"type":"diff","path":self.cwd.join(path),"oldText":edit["oldText"],"newText":edit["newText"]}));
                        }
                    }
                }
                self.update(json!({"sessionUpdate":"tool_call_update","toolCallId":id,"status":if e["isError"]==true{"failed"}else{"completed"},"content":content,"rawOutput":r})).await;
            }
            Some("tool_execution_skipped") => {
                if self.close(key).is_some() {
                    self.update(closed(key, e["reason"].as_str().unwrap_or("Skipped")))
                        .await;
                }
            }
            Some("tool_recovery_required") => {
                // The call stays open. The run stops, and the end of the
                // turn gives the call its final update, after the last
                // states of its nested calls. That update has the text of
                // an unknown result.
                if self.is_open(key) && !self.unknown_tools.iter().any(|id| id == key) {
                    self.unknown_tools.push(key.to_owned());
                }
                self.chat(e["reason"].as_str().unwrap_or("Tool result unknown"))
                    .await;
            }
            Some("run_blocked") => {
                self.chat(e["reason"].as_str().unwrap_or("Run blocked"))
                    .await
            }
            Some("truncated") => self.stop = "max_tokens",
            Some("message_end") if e["message"]["stopReason"] == "aborted" => {
                self.stop = "cancelled"
            }
            _ => (),
        }
    }
    pub(super) async fn permission(
        &mut self,
        approval::Pending { id, request: r }: approval::Pending,
    ) {
        if self.stop == "cancelled" || !self.streaming {
            self.approvals
                .answer(&id, ApprovalAnswer::Deny("run ended".into()));
            return;
        }
        if !self.approvals.is_waiting(&id) {
            return;
        }
        // The client gets the `tool_call` of a nested call before the
        // question about it.
        if let Some(parent) = &r.parent {
            self.announce_nested(parent, &r.tool_call_id, &r.tool_name, &r.arguments)
                .await;
        }
        let mut call = tool(
            &json!(r.tool_call_id),
            &r.tool_name,
            &r.arguments,
            r.parent.as_deref(),
        );
        if let Some(obj) = call.as_object_mut() {
            obj.remove("sessionUpdate");
        }
        self.callbacks
            .insert(id.clone(), Callback::Permission(id.clone()));
        self.send(json!({"jsonrpc":"2.0","id":id,"method":"session/request_permission","params":{"sessionId":self.setup.session,"toolCall":call,"options":[{"optionId":"allow","name":"Allow once","kind":"allow_once"},{"optionId":"deny","name":"Deny","kind":"reject_once"}]}})).await;
    }
    pub(super) async fn question(&mut self, call: &str, key: &str, batch: &Value) {
        if self.stop == "cancelled" || self.stdin_closed {
            self.ask_broker.resolve(key, AskOutcome::Dismissed);
            return;
        }
        if !self.ask_broker.has_pending(key) || self.questions.contains_key(key) {
            return;
        }
        let qs = batch["questions"].as_array().cloned().unwrap_or_default();
        self.questions.insert(key.into(), batch.clone());
        let mut properties = serde_json::Map::new();
        let mut required = Vec::new();
        let mut labels = Vec::new();
        for q in qs {
            let Some(k) = q["id"].as_str() else { continue };
            let label = q["prompt"].as_str().unwrap_or(k);
            let mut prop = json!({"type":"string","title":label});
            let items = q["options"]
                .as_array()
                .map(|v| v.iter().map(|o| o["value"].clone()).collect::<Vec<_>>())
                .unwrap_or_default();
            if !items.is_empty() && q["allow_freeform"] != true {
                if q["kind"] == "multi" {
                    prop["type"] = json!("array");
                    prop["items"] = json!({"type":"string","enum":items});
                } else {
                    prop["enum"] = json!(items);
                }
            }
            if let Some(token) = q["confirm_token"].as_str() {
                let hint=format!("{label}. Type the option value followed by {token} to confirm a non-recommended choice.");
                prop = json!({"type":"string","title":hint});
                labels.push(hint);
            }
            properties.insert(k.into(), prop);
            if q["optional"] != true {
                required.push(k.to_owned());
            }
            labels.push(format!("{k}: {label} {items:?}"));
        }
        if self
            .setup
            .capabilities
            .pointer("/elicitation/form")
            .is_some_and(Value::is_object)
        {
            let id = uuid::Uuid::new_v4().to_string();
            self.callbacks
                .insert(id.clone(), Callback::Question(key.into()));
            self.send(json!({"jsonrpc":"2.0","id":id,"method":"elicitation/create","params":{"sessionId":self.setup.session,"toolCallId":call,"mode":"form","message":batch["reason"].as_str().unwrap_or("Sawyer has a question"),"requestedSchema":{"type":"object","properties":properties,"required":required}}})).await;
        } else {
            self.chat(&format!("{}\nReply in chat. For multiple questions, reply with a JSON object keyed by question ID.",labels.join("\n"))).await;
        }
    }
    fn answer(&mut self, key: &str, content: &Value) {
        let Some(batch) = self.questions.remove(key) else {
            return;
        };
        let mut answers = Vec::new();
        for q in batch["questions"].as_array().into_iter().flatten() {
            let id = q["id"].as_str().unwrap_or_default();
            let v = &content[id];
            if v.is_null() && q["optional"] == true {
                continue;
            }
            let options = q["options"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_default();
            let answer = match q["kind"].as_str() {
                Some("text") => v
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(|s| (Value::Null, None, Some(s.into()))),
                Some("multi") => v
                    .as_array()
                    .filter(|vs| vs.iter().all(|s| options.iter().any(|o| &o["value"] == s)))
                    .map(|_| (v.clone(), None, None)),
                _ => options
                    .iter()
                    .find(|o| {
                        if let Some(token) = q["confirm_token"]
                            .as_str()
                            .filter(|_| o["recommended"] != true)
                        {
                            v.as_str()
                                == Some(
                                    format!("{} {token}", o["value"].as_str().unwrap_or_default())
                                        .as_str(),
                                )
                        } else {
                            &o["value"] == v
                        }
                    })
                    .map(|o| {
                        (
                            o["value"].clone(),
                            o["label"].as_str().map(str::to_owned),
                            None,
                        )
                    })
                    .or_else(|| {
                        (q["allow_freeform"] == true && q["confirm_token"].is_null())
                            .then(|| v.as_str().map(|s| (Value::Null, None, Some(s.into()))))
                            .flatten()
                    }),
            };
            let Some((value, label, freeform)) = answer else {
                self.ask_broker.resolve(key, AskOutcome::Dismissed);
                return;
            };
            answers.push(AskAnswer {
                id: id.into(),
                value,
                label,
                freeform,
            });
        }
        self.ask_broker.resolve(key, AskOutcome::Answered(answers));
    }
    pub(super) async fn decode(&mut self, line: &str) -> Option<Envelope> {
        let v: Value = serde_json::from_str(line).ok()?;
        let id = v.get("id").cloned();
        if v.get("method").is_none() {
            if let Some(cb) = id
                .as_ref()
                .and_then(Value::as_str)
                .and_then(|i| self.callbacks.remove(i))
            {
                let r = if v.get("error").is_none() {
                    &v["result"]
                } else {
                    &Value::Null
                };
                match cb {
                    Callback::Permission(key) => {
                        let approved = r
                            .pointer("/outcome/outcome")
                            .is_some_and(|s| s == "selected")
                            && r.pointer("/outcome/optionId").is_some_and(|s| s == "allow");
                        let answer = if approved {
                            ApprovalAnswer::Allow
                        } else {
                            ApprovalAnswer::Deny("the host refused this call".into())
                        };
                        self.approvals.answer(&key, answer);
                    }
                    Callback::Question(key) => {
                        if r["action"] == "accept" {
                            self.answer(&key, &r["content"]);
                        } else {
                            self.questions.remove(&key);
                            self.ask_broker.resolve(&key, AskOutcome::Dismissed);
                        }
                    }
                }
            }
            return None;
        }
        let method = v["method"].as_str()?;
        let p = &v["params"];
        let mut code = -32602;
        let control = (|| -> Result<Control, String> {
            match method {
                "session/cancel" => Ok(Control::Abort),
                "session/set_mode" => Ok(Control::SetMode {
                    mode: p["modeId"].as_str().ok_or("missing modeId")?.into(),
                }),
                "session/set_config_option" => {
                    let v = p["value"].as_str().ok_or("missing option value")?.into();
                    match p["configId"].as_str() {
                        Some("model") => Ok(Control::SetModel {
                            provider: None,
                            model_id: v,
                        }),
                        Some("thinking") => Ok(Control::SetThinkingLevel { level: v }),
                        _ => Err("unknown option".into()),
                    }
                }
                "session/prompt" => {
                    let (message, images) = input(p)?;
                    let held_inputs = if self.host() {
                        p["_meta"]
                            .get("dev.sawyer/heldInputs")
                            .map(|v| serde_json::from_value(v.clone()).map_err(|e| e.to_string()))
                            .transpose()?
                            .unwrap_or_default()
                    } else {
                        HeldChoice::Refuse
                    };
                    Ok(Control::Prompt {
                        message,
                        images,
                        held_inputs,
                    })
                }
                _ => {
                    let name = server::host_method(method).filter(|_| self.host());
                    match name {
                        Some("steer_current")
                            if self.run_id.is_none() || self.run_id.as_ref() != p.get("runId") =>
                        {
                            Err("the run has ended".into())
                        }
                        Some(n) => {
                            let mut v = p.clone();
                            v["type"] = json!(n);
                            serde_json::from_value(v).map_err(|e| e.to_string())
                        }
                        _ => {
                            code = -32601;
                            Err("Method not found".into())
                        }
                    }
                }
            }
        })();
        match control {
            Ok(Control::Prompt {
                message,
                images,
                held_inputs,
            }) => {
                self.questions
                    .retain(|ticket, _| self.ask_broker.has_pending(ticket));
                if !self.questions.is_empty()
                    && images.is_none()
                    && !self
                        .setup
                        .capabilities
                        .pointer("/elicitation/form")
                        .is_some_and(Value::is_object)
                {
                    let key = self.questions.keys().min()?.clone();
                    let qs = self.questions[&key]["questions"].as_array()?;
                    let answer = if qs.len() == 1 {
                        let value = if qs[0]["kind"] == "multi" {
                            json!(message.split(',').map(str::trim).collect::<Vec<_>>())
                        } else {
                            json!(message)
                        };
                        json!({(qs[0]["id"].as_str()?):value})
                    } else {
                        match serde_json::from_str(&message) {
                            Ok(v) => v,
                            Err(_) => {
                                self.respond_err(
                                    id.as_ref(),
                                    "prompt",
                                    "expected an object with question IDs",
                                )
                                .await;
                                return None;
                            }
                        }
                    };
                    self.answer(&key, &answer);
                    if self.streaming {
                        self.steering_ids.extend(id);
                    } else if let Some(id) = id {
                        self.send(server::result(&id, json!({"stopReason":"end_turn"})))
                            .await;
                    }
                    return None;
                }
                if !self.streaming && images.is_none() {
                    let (slash, arg) = message.split_once(' ').unwrap_or((&message, ""));
                    match slash {
                        "/send-held" | "/drop-held" => {
                            if arg.trim().is_empty() {
                                self.respond_err(
                                    id.as_ref(),
                                    "prompt",
                                    "Supply a new prompt after the command",
                                )
                                .await;
                                return None;
                            }
                            return Some(Envelope {
                                id,
                                body: Control::Prompt {
                                    message: arg.into(),
                                    images,
                                    held_inputs: if slash == "/send-held" {
                                        HeldChoice::Send
                                    } else {
                                        HeldChoice::Drop
                                    },
                                },
                            });
                        }
                        "/regenerate" => {
                            return Some(Envelope {
                                id,
                                body: Control::Regenerate,
                            })
                        }
                        "/clear" | "/compact" => {
                            self.slash(id.as_ref(), slash, arg).await;
                            return None;
                        }
                        _ => (),
                    }
                }
                Some(Envelope {
                    id,
                    body: Control::Prompt {
                        message,
                        images,
                        held_inputs,
                    },
                })
            }
            Ok(body) => Some(Envelope { id, body }),
            Err(e) => {
                if let Some(id) = id {
                    self.send(server::error(&id, code, e)).await;
                }
                None
            }
        }
    }
    async fn slash(&mut self, id: Option<&Value>, name: &str, arg: &str) {
        let result = if name == "/clear" {
            self.session
                .composition
                .clear_history()
                .map(|_| "Context cleared.")
                .map_err(|e| e.to_string())
        } else {
            self.session
                .composition
                .compact_idle(
                    &self.model,
                    &self.compaction_settings,
                    (!arg.is_empty()).then_some(arg),
                )
                .await
                .map(|r| {
                    if r.is_some() {
                        "Context compacted."
                    } else {
                        "No compaction needed."
                    }
                })
                .map_err(|e| e.to_string())
        };
        match result {
            Ok(msg) => {
                self.chat(msg).await;
                if let Some(id) = id {
                    self.send(server::result(id, json!({"stopReason":"end_turn"})))
                        .await;
                }
            }
            Err(e) => self.respond_err(id, "prompt", &e).await,
        }
    }
}
