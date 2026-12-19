//! Each approval ticket owns one wait. Provider tool IDs are for display only.
use futures::channel::oneshot;
use sawyer_agent::host_approval::{ApprovalAnswer, ApprovalRequest, AskHost};
use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex, MutexGuard};
use tokio::sync::mpsc;

/// The reason a call gets when its wait ends with no answer.
const NO_ANSWER: &str = "the run stopped before the host answered";

/// The calls that wait, and the events that ask for them.
pub(super) struct Approvals {
    tools: BTreeSet<String>,
    waiting: Arc<Mutex<Waiting>>,
    events: mpsc::UnboundedSender<Pending>,
}

pub(super) struct Pending {
    pub id: String,
    pub request: ApprovalRequest,
}

impl Approvals {
    /// Create the approval broker and the stream of pending approval requests.
    pub(super) fn new(tools: BTreeSet<String>) -> (Self, mpsc::UnboundedReceiver<Pending>) {
        let (events, rx) = mpsc::unbounded_channel();
        let approvals = Self {
            tools,
            waiting: Arc::default(),
            events,
        };
        (approvals, rx)
    }

    pub(super) fn active(&self) -> bool {
        !self.tools.is_empty()
    }

    pub(super) fn tools(&self) -> BTreeSet<String> {
        self.tools.clone()
    }

    /// Return the callback that the policy runs for each named tool call.
    pub(super) fn ask(&self) -> AskHost {
        let waiting = self.waiting.clone();
        let events = self.events.clone();
        Arc::new(move |request: ApprovalRequest| {
            let (tx, rx) = oneshot::channel();
            let id = uuid::Uuid::new_v4().to_string();
            lock(&waiting).insert(id.clone(), tx);
            let _ = events.send(Pending {
                id: id.clone(),
                request,
            });
            let mut guard = Forget {
                waiting: waiting.clone(),
                id,
                rx,
            };
            Box::pin(async move {
                (&mut guard.rx)
                    .await
                    .unwrap_or_else(|_| ApprovalAnswer::Deny(NO_ANSWER.into()))
            })
        })
    }

    pub(super) fn is_waiting(&self, ticket: &str) -> bool {
        lock(&self.waiting).contains_key(ticket)
    }

    /// Deliver the host answer. Returns false if no call waits with that ticket.
    pub(super) fn answer(&self, ticket: &str, answer: ApprovalAnswer) -> bool {
        match lock(&self.waiting).remove(ticket) {
            Some(tx) => tx.send(answer).is_ok(),
            None => false,
        }
    }

    /// End every pending wait with a refusal, for example when stdin closes.
    pub(super) fn refuse_all(&self) {
        for (_, tx) in lock(&self.waiting).drain() {
            let _ = tx.send(ApprovalAnswer::Deny(NO_ANSWER.into()));
        }
    }
}

type Waiting = HashMap<String, oneshot::Sender<ApprovalAnswer>>;

/// Recover the map if a previous lock holder panicked.
fn lock(waiting: &Mutex<Waiting>) -> MutexGuard<'_, Waiting> {
    waiting
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Remove a wait whose future dropped, if this guard still owns the active channel.
struct Forget {
    waiting: Arc<Mutex<Waiting>>,
    id: String,
    rx: oneshot::Receiver<ApprovalAnswer>,
}

impl Drop for Forget {
    fn drop(&mut self) {
        let mut waiting = lock(&self.waiting);
        if waiting
            .get(&self.id)
            .is_some_and(|tx| tx.is_connected_to(&self.rx))
        {
            waiting.remove(&self.id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn an_answer_ends_the_wait_and_a_dropped_wait_is_forgotten() {
        let (approvals, mut events) = Approvals::new(["bash".to_owned()].into());
        let ask = approvals.ask();
        let request = |id: &str| ApprovalRequest {
            tool_call_id: id.into(),
            tool_name: "bash".into(),
            arguments: json!({"command": "ls"}),
            parent: None,
        };
        let waiting = tokio::spawn(ask(request("one")));
        let event = events.recv().await.expect("an event");
        assert_eq!(event.request, request("one"));
        assert!(!approvals.answer("other", ApprovalAnswer::Allow));
        assert!(approvals.answer(&event.id, ApprovalAnswer::Deny("no".into())));
        assert_eq!(
            waiting.await.expect("the wait ends"),
            ApprovalAnswer::Deny("no".into())
        );

        let dropped = ask(request("two"));
        let ticket = events.recv().await.unwrap().id;
        drop(dropped);
        assert!(!approvals.answer(&ticket, ApprovalAnswer::Allow));

        let waiting = tokio::spawn(ask(request("three")));
        events.recv().await.expect("an event");
        approvals.refuse_all();
        assert_eq!(
            waiting.await.expect("the wait ends"),
            ApprovalAnswer::Deny(NO_ANSWER.into())
        );
    }

    #[tokio::test]
    async fn dropping_a_stale_wait_keeps_a_newer_approval_with_the_same_id() {
        let (approvals, mut events) = Approvals::new(["bash".to_owned()].into());
        let ask = approvals.ask();
        let request = || ApprovalRequest {
            tool_call_id: "reused".into(),
            tool_name: "bash".into(),
            arguments: json!({"command": "pwd"}),
            parent: None,
        };

        let stale = ask(request());
        let current = tokio::spawn(ask(request()));
        let old = events.recv().await.unwrap();
        let new = events.recv().await.unwrap();
        assert_eq!(old.request, new.request);
        assert_ne!(old.id, new.id);

        drop(stale);
        assert!(!approvals.answer(&old.id, ApprovalAnswer::Allow));
        assert!(approvals.answer(&new.id, ApprovalAnswer::Allow));
        assert_eq!(
            current.await.expect("current wait resolves"),
            ApprovalAnswer::Allow
        );
    }
}
