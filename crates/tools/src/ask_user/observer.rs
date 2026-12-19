//! Optional host observation of questions. Only the broker can resolve one.
use std::path::Path;
use std::sync::OnceLock;
use std::time::Duration;

use serde::Serialize;
use serde_json::Value;
use tokio::sync::mpsc;

use super::ResolvedAskArgs;

#[derive(Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
enum Event {
    Raised {
        tool_call_id: String,
        cwd: String,
        kind: &'static str,
        questions: Value,
    },
    Closed {
        tool_call_id: String,
    },
}

#[derive(Serialize)]
struct Report<'a> {
    observer: &'a str,
    #[serde(flatten)]
    event: Event,
}

pub(super) struct Observer {
    url: String,
    worker: OnceLock<mpsc::UnboundedSender<Event>>,
}

impl Observer {
    pub(super) fn new(url: String) -> Self {
        Self {
            url,
            worker: OnceLock::new(),
        }
    }

    pub(super) fn raise(&self, id: &str, cwd: &Path, args: &ResolvedAskArgs) -> Pending<'_> {
        let tx = self.worker.get_or_init(|| {
            let (tx, mut rx) = mpsc::unbounded_channel();
            let url = self.url.clone();
            tokio::spawn(async move {
                let Ok(client) = reqwest::Client::builder()
                    .connect_timeout(Duration::from_millis(700))
                    .timeout(Duration::from_millis(1500))
                    .redirect(reqwest::redirect::Policy::none())
                    .build()
                else {
                    return;
                };
                let observer = uuid::Uuid::new_v4().to_string();
                while let Some(event) = rx.recv().await {
                    let _ = client
                        .post(&url)
                        .json(&Report {
                            observer: &observer,
                            event,
                        })
                        .send()
                        .await;
                }
            });
            tx
        });
        let approval = args
            .questions
            .iter()
            .any(|q| q.danger() || q.confirm_token().is_some());
        let _ = tx.send(Event::Raised {
            tool_call_id: id.to_owned(),
            cwd: cwd.to_string_lossy().into_owned(),
            kind: if approval { "approval" } else { "input" },
            questions: serde_json::to_value(args).unwrap_or(Value::Null),
        });
        Pending {
            tx,
            tool_call_id: id.to_owned(),
        }
    }
}

/// Also closes the report if the controller drops a waiting tool future.
pub(super) struct Pending<'a> {
    tx: &'a mpsc::UnboundedSender<Event>,
    tool_call_id: String,
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        let _ = self.tx.send(Event::Closed {
            tool_call_id: std::mem::take(&mut self.tool_call_id),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ask_user::{AskBroker, AskUserTool};
    use crate::{AgentTool, NativeEnv};
    use std::sync::Arc;

    #[tokio::test]
    async fn dropping_a_waiting_ask_closes_the_observation_and_the_local_question() {
        let broker = Arc::new(AskBroker::new());
        broker.attach();
        let (sender, mut events) = mpsc::unbounded_channel();
        let observer = Observer::new(String::new());
        assert!(observer.worker.set(sender).is_ok());
        let mut tool = AskUserTool::local(
            broker.clone(),
            Arc::new(NativeEnv::new(std::env::temp_dir())),
        );
        tool.observer = Some(observer);
        let args =
            serde_json::json!({"questions":[{"id":"reason","kind":"text","prompt":"Reason?"}]});
        let mut ask = tool.execute("call-1", args, None, None);
        assert!(futures::poll!(&mut ask).is_pending());
        assert!(broker.has_pending("call-1"));
        assert!(
            matches!(events.try_recv(), Ok(Event::Raised { tool_call_id, kind:"input", .. }) if tool_call_id == "call-1")
        );
        drop(ask);
        assert!(
            matches!(events.try_recv(), Ok(Event::Closed { tool_call_id }) if tool_call_id == "call-1")
        );
        assert!(events.try_recv().is_err());
        assert!(!broker.has_pending("call-1"));
    }
}
