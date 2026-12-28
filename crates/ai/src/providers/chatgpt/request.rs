use super::{response::project, ENDPOINT, NAMESPACE};
use crate::{
    api, AssistantContent, Context, InputContent, Message, Model, ModelThinkingLevel, StopReason,
    ThinkingLevel, UserContent,
};
use serde_json::{json, Value};
use std::collections::BTreeSet;

pub(super) fn body(model: &Model, context: &Context, reasoning: Option<ThinkingLevel>) -> Value {
    let mut body = json!({"model":model.id,"input":history(model,context),"store":false,"stream":true,"include":["reasoning.encrypted_content"]});
    if let Some(prompt) = context.system_prompt.as_ref().filter(|s| !s.is_empty()) {
        body["instructions"] = json!(prompt);
    }
    if let Some(tools) = context.tools.as_ref().filter(|tools| !tools.is_empty()) {
        let functions:Vec<_> = tools.iter().map(|tool| json!({"type":"function","name":tool.name,"description":tool.description,"parameters":tool.parameters,"strict":false})).collect();
        body["tools"] = json!([{"type":"namespace","name":NAMESPACE,"description":"Local Sawyer tools","tools":functions}]);
    }
    if let Some(level) = reasoning.filter(|_| {
        model.reasoning
            && model
                .compat
                .as_ref()
                .and_then(|c| c.supports_reasoning_effort)
                != Some(false)
    }) {
        let key = match level {
            ThinkingLevel::Minimal => Some(ModelThinkingLevel::Minimal),
            ThinkingLevel::Low => Some(ModelThinkingLevel::Low),
            ThinkingLevel::Medium => Some(ModelThinkingLevel::Medium),
            ThinkingLevel::High => Some(ModelThinkingLevel::High),
            ThinkingLevel::Xhigh => Some(ModelThinkingLevel::Xhigh),
            _ => None,
        };
        let effort = key
            .and_then(|key| model.thinking_level_map.as_ref()?.get(&key))
            .map_or_else(|| json!(level), |mapped| json!(mapped));
        if !effort.is_null() {
            body["reasoning"] = json!({"effort":effort,"summary":"auto"});
        }
    }
    body
}

fn part(content: &InputContent) -> Option<Value> {
    match content {
        InputContent::Text(t) => Some(json!({"type":"input_text","text":t.text})),
        InputContent::Image(i) => Some(
            json!({"type":"input_image","image_url":format!("data:{};base64,{}",i.mime_type,i.data)}),
        ),
        _ => None,
    }
}

fn history(model: &Model, context: &Context) -> Vec<Value> {
    let mut input = Vec::new();
    let mut pending = BTreeSet::new();
    // Close unresolved calls before each new turn. Ignore duplicate and orphan results.
    let flush = |input: &mut Vec<Value>, pending: &mut BTreeSet<&str>| {
        for id in std::mem::take(pending) {
            input.push(json!({"type":"function_call_output","call_id":id,"output":"Tool result unavailable"}));
        }
    };
    for message in &context.messages {
        match message {
            Message::ToolResult(result) => {
                if pending.remove(result.tool_call_id.as_str()) {
                    let output: Vec<_> = result.content.iter().filter_map(part).collect();
                    input.push(json!({"type":"function_call_output","call_id":result.tool_call_id,"output":output}));
                }
            }
            Message::User(user) => {
                flush(&mut input, &mut pending);
                let content = match &user.content {
                    UserContent::Text(s) => json!(s),
                    UserContent::Blocks(parts) => {
                        Value::Array(parts.iter().filter_map(part).collect())
                    }
                };
                input.push(json!({"role":"user","content":content}));
            }
            Message::Assistant(a) => {
                flush(&mut input, &mut pending);
                if matches!(a.stop_reason, StopReason::Error | StopReason::Aborted) {
                    continue;
                }
                for block in &a.content {
                    if let AssistantContent::ToolCall(call) = block {
                        pending.insert(call.id.as_str());
                    }
                }
                if let Some(replay) = a.responses_replay.as_ref().filter(|r| {
                    r.version == 1
                        && r.endpoint == ENDPOINT
                        && a.api == api::OPENAI_RESPONSES
                        && a.provider == model.provider
                        && a.model == model.id
                        && project(&r.items).is_some_and(|content| content == a.content)
                }) {
                    input.extend(replay.items.iter().cloned());
                    continue;
                }
                for block in &a.content {
                    match block {
                        AssistantContent::Text(t) => input.push(json!({"role":"assistant","content":t.text})),
                        AssistantContent::ToolCall(t) => input.push(json!({"type":"function_call","namespace":NAMESPACE,"call_id":t.id,"name":t.name,"arguments":t.arguments.to_string()})),
                        AssistantContent::Thinking(_) => {}
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    flush(&mut input, &mut pending);
    input
}
