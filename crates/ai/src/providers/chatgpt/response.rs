use super::{Failure, ENDPOINT, INVALID, NAMESPACE};
use crate::types::ResponsesReplay;
use crate::{
    api, AssistantContent as C, AssistantMessage, AssistantMessageEvent as E, Model,
    PartialAccumulator, StopReason, TextContent, ThinkingContent, ToolCall,
};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};

pub(super) fn project(items: &[Value]) -> Option<Vec<C>> {
    let mut blocks = Vec::new();
    let mut ids = HashSet::new();
    for item in items {
        if !item["status"].is_null() && item["status"] != "completed" {
            return None;
        }
        match item["type"].as_str()? {
            "message" => {
                for part in item["content"].as_array()? {
                    let text = match part["type"].as_str()? {
                        "output_text" => part["text"].as_str()?,
                        "refusal" => part["refusal"].as_str()?,
                        _ => return None,
                    };
                    blocks.push(C::Text(TextContent {
                        text: text.into(),
                        ..Default::default()
                    }));
                }
            }
            "reasoning" => {
                if let Some(summary) = item["summary"].as_array() {
                    for part in summary {
                        blocks.push(C::Thinking(ThinkingContent {
                            thinking: part["text"].as_str()?.into(),
                            ..Default::default()
                        }));
                    }
                }
            }
            "function_call" => {
                let id = item["call_id"].as_str()?;
                let name = item["name"].as_str()?;
                let arguments: Value = serde_json::from_str(item["arguments"].as_str()?).ok()?;
                if id.is_empty()
                    || !ids.insert(id)
                    || name.is_empty()
                    || !arguments.is_object()
                    || item["namespace"] != NAMESPACE
                {
                    return None;
                }
                blocks.push(C::ToolCall(ToolCall {
                    id: id.into(),
                    name: name.into(),
                    arguments,
                    thought_signature: None,
                }));
            }
            _ => return None,
        }
    }
    Some(blocks)
}

pub(super) struct Response {
    pub(super) header: AssistantMessage,
    partial: PartialAccumulator,
    indices: BTreeMap<(u64, u64), usize>,
    calls_started: bool,
    tools: HashSet<String>,
}

impl Response {
    pub(super) fn new(model: &Model, context: &crate::Context) -> Self {
        Self {
            header: AssistantMessage {
                api: api::OPENAI_RESPONSES.into(),
                provider: model.provider.clone(),
                model: model.id.clone(),
                ..Default::default()
            },
            partial: PartialAccumulator::new(),
            indices: BTreeMap::new(),
            calls_started: false,
            tools: context
                .tools
                .iter()
                .flatten()
                .map(|tool| tool.name.clone())
                .collect(),
        }
    }

    pub(super) fn start(&self) -> E {
        E::Start {
            partial: self.header.clone(),
        }
    }

    pub(super) fn apply(&mut self, event: Value) -> Result<Vec<E>, Failure> {
        let response = &event["response"];
        if let Some(usage) = response.get("usage").filter(|u| u.is_object()) {
            self.record_usage(usage);
        }
        let kind = event["type"].as_str().ok_or(INVALID)?;
        match kind {
            "response.failed" | "response.cancelled" => {
                return Err(Failure::provider(response, None))
            }
            "response.incomplete"
                if response["incomplete_details"]["reason"] == "max_output_tokens" =>
            {
                return Err(Failure {
                    class: super::FailureClass::OutputLimit,
                    ..Failure::permanent("ChatGPT response reached the output token limit")
                })
            }
            "response.incomplete" => return Err(Failure::permanent("Incomplete ChatGPT response")),
            "error" => return Err(Failure::provider(&event, None)),
            "response.completed" => return self.complete(response),
            // Subsequent blocks need the final indices of the withheld calls.
            "response.output_item.added" | "response.output_item.done"
                if event["item"]["type"] == "function_call" =>
            {
                self.calls_started = true
            }
            "response.output_text.delta"
            | "response.refusal.delta"
            | "response.reasoning_summary_text.delta"
                if !self.calls_started =>
            {
                let thinking = kind == "response.reasoning_summary_text.delta";
                let part = if thinking {
                    "summary_index"
                } else {
                    "content_index"
                };
                let key = (
                    event["output_index"].as_u64().unwrap_or_default(),
                    event[part].as_u64().unwrap_or_default(),
                );
                let mut events = Vec::new();
                let next = self.indices.len();
                let content_index = *self.indices.entry(key).or_insert_with(|| {
                    events.push(if thinking {
                        E::ThinkingStart {
                            content_index: next,
                        }
                    } else {
                        E::TextStart {
                            content_index: next,
                        }
                    });
                    next
                });
                let delta = event["delta"].as_str().ok_or(INVALID)?.into();
                events.push(if thinking {
                    E::ThinkingDelta {
                        content_index,
                        delta,
                    }
                } else {
                    E::TextDelta {
                        content_index,
                        delta,
                    }
                });
                for event in &events {
                    self.partial.apply(event);
                }
                return Ok(events);
            }
            _ => {}
        }
        Ok(Vec::new())
    }

    fn complete(&mut self, response: &Value) -> Result<Vec<E>, Failure> {
        if !response["error"].is_null()
            || (!response["status"].is_null() && response["status"] != "completed")
        {
            return Err(Failure::provider(response, None));
        }
        // Only the terminal snapshot can authorize tools. Never infer calls from argument deltas.
        let items = response["output"].as_array().ok_or(INVALID)?;
        let content = project(items).ok_or(INVALID)?;
        let streamed = &self.partial.message().content;
        if streamed.len() > content.len() {
            return Err(INVALID);
        }
        let mut events = Vec::new();
        let mut reason = StopReason::Stop;
        for (content_index, block) in content.iter().enumerate() {
            let prior = streamed.get(content_index);
            match block {
                C::ToolCall(call) if prior.is_none() && self.tools.contains(&call.name) => {
                    reason = StopReason::ToolUse;
                    events.push(E::ToolcallStart {
                        content_index,
                        id: call.id.clone(),
                        name: call.name.clone(),
                    });
                    events.push(E::ToolcallDelta {
                        content_index,
                        delta: call.arguments.to_string(),
                    });
                    events.push(E::ToolcallEnd {
                        content_index,
                        tool_call: call.clone(),
                    });
                }
                C::ToolCall(_) => return Err(INVALID),
                C::Text(t) => {
                    let prefix = match prior {
                        Some(C::Text(p)) => &p.text[..],
                        None => {
                            events.push(E::TextStart { content_index });
                            ""
                        }
                        _ => return Err(INVALID),
                    };
                    let suffix = t.text.strip_prefix(prefix).ok_or(INVALID)?;
                    if !suffix.is_empty() {
                        events.push(E::TextDelta {
                            content_index,
                            delta: suffix.into(),
                        });
                    }
                    events.push(E::TextEnd {
                        content_index,
                        content: t.text.clone(),
                    });
                }
                C::Thinking(t) => {
                    let prefix = match prior {
                        Some(C::Thinking(p)) => &p.thinking[..],
                        None => {
                            events.push(E::ThinkingStart { content_index });
                            ""
                        }
                        _ => return Err(INVALID),
                    };
                    let suffix = t.thinking.strip_prefix(prefix).ok_or(INVALID)?;
                    if !suffix.is_empty() {
                        events.push(E::ThinkingDelta {
                            content_index,
                            delta: suffix.into(),
                        });
                    }
                    events.push(E::ThinkingEnd {
                        content_index,
                        content: t.thinking.clone(),
                    });
                }
                _ => return Err(INVALID),
            }
        }
        let mut message = self.header.clone();
        message.stop_reason = reason;
        message.content = content;
        message.response_id = response["id"].as_str().map(String::from);
        message.response_model = response["model"]
            .as_str()
            .filter(|m| *m != message.model)
            .map(String::from);
        message.responses_replay = Some(Box::new(ResponsesReplay {
            version: 1,
            endpoint: ENDPOINT.into(),
            items: items.clone(),
        }));
        events.push(E::Done { reason, message });
        Ok(events)
    }

    fn record_usage(&mut self, usage: &Value) {
        let message = &mut self.header;
        let input = usage["input_tokens"].as_u64().unwrap_or_default();
        message.usage.cache_read = usage["input_tokens_details"]["cached_tokens"]
            .as_u64()
            .unwrap_or_default();
        message.usage.cache_write = usage["input_tokens_details"]["cache_write_tokens"]
            .as_u64()
            .or_else(|| usage["cache_creation_input_tokens"].as_u64())
            .unwrap_or_default();
        message.usage.input = input
            .saturating_sub(message.usage.cache_read)
            .saturating_sub(message.usage.cache_write);
        message.usage.output = usage["output_tokens"].as_u64().unwrap_or_default();
        message.usage.total_tokens = usage["total_tokens"]
            .as_u64()
            .unwrap_or_else(|| input.saturating_add(message.usage.output));
    }
}
