//! A policy that asks the host before named tools run.
//!
//! Sawyer's own policy allows every selected tool (`native_authorization`).
//! A host that drives Sawyer can name tools that need its answer first, for
//! example a shell after the session has read untrusted data. Each call of
//! a named tool waits for the answer. Other tools run at once. The host
//! sees only the call: its id, its tool name, and its arguments.
use crate::native_authorization::{Allowed, Policy};
use futures::future::BoxFuture;
use sawyer_runtime::protocol::EffectClass;
use sawyer_runtime_host::controller::{AuthorizationDecision, AuthorizationRequest, Authorizer};
use serde_json::Value;
use std::collections::BTreeSet;
use std::sync::Arc;

const REVISION: &str = "sawyer-host-approval-v1";

/// A call that waits for the host's answer.
#[derive(Clone, Debug, PartialEq)]
pub struct ApprovalRequest {
    pub tool_call_id: String,
    pub tool_name: String,
    /// The original arguments. `Null` when they do not parse.
    pub arguments: Value,
    /// The id of the call that made this call, for a nested call. A call
    /// of the model has none.
    pub parent: Option<String>,
}

/// The host's answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApprovalAnswer {
    Allow,
    /// The call does not run. The model sees the reason.
    Deny(String),
}

/// Ask the host and wait. A dropped future, for example after an abort,
/// must leave nothing waiting.
pub type AskHost = Arc<dyn Fn(ApprovalRequest) -> BoxFuture<'static, ApprovalAnswer> + Send + Sync>;

struct HostApproval {
    tools: BTreeSet<String>,
    ask: AskHost,
}

impl Authorizer for HostApproval {
    fn decide<'a>(
        &'a self,
        request: AuthorizationRequest<'a>,
    ) -> BoxFuture<'a, AuthorizationDecision> {
        let call = &request.identity.call;
        let asked = self.tools.contains(&call.name).then(|| ApprovalRequest {
            tool_call_id: call.id.0.clone(),
            tool_name: call.name.clone(),
            arguments: call
                .arguments
                .parsed()
                .map_or(Value::Null, |value| value.into_owned()),
            parent: request.identity.parent.as_ref().map(|id| id.0.clone()),
        });
        Box::pin(async move {
            if let Some(asked) = asked {
                if let ApprovalAnswer::Deny(reason) = (self.ask)(asked).await {
                    return AuthorizationDecision::Deny(reason);
                }
            }
            AuthorizationDecision::Allow {
                effect: EffectClass::NonIdempotent,
                parallel: true,
                host: Allowed::marker(REVISION),
            }
        })
    }
}

/// The policy that asks `ask` before each call of a tool in `tools`.
pub fn configuration(tools: BTreeSet<String>, ask: AskHost) -> Policy {
    Policy {
        authorizer: Arc::new(HostApproval { tools, ask }),
        policy_revision: Arc::from(REVISION),
        verify: Arc::new(|grant| Allowed::verify(grant, REVISION)),
    }
}

/// Fixtures for the tests of this policy, in this crate and in each crate
/// that uses the policy.
#[cfg(any(test, feature = "test-support"))]
pub mod fixtures {
    use super::*;
    use sawyer_runtime::protocol::{Arguments, Call, Id, OperationId};
    use sawyer_runtime_host::controller::AuthorizationIdentity;
    use sawyer_runtime_interfaces::ToolCheck;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    /// The questions that a host got.
    pub type Asked = Arc<Mutex<Vec<ApprovalRequest>>>;

    /// The identity of the authorization of one call, in the first round of
    /// the first run. `parent` names the call that made a nested call.
    pub fn identity(
        policy_revision: &str,
        parent: Option<&str>,
        id: &str,
        name: &str,
        arguments: Value,
    ) -> AuthorizationIdentity {
        AuthorizationIdentity {
            operation: OperationId {
                lane: Id("lane".into()),
                owner: 1,
                run: 1,
                sequence: 1,
            },
            policy_revision: policy_revision.into(),
            run: 1,
            round: 1,
            epoch: 0,
            scope: "scope".into(),
            parent: parent.map(|parent| Id(parent.into())),
            call: Call {
                id: Id(id.into()),
                name: name.into(),
                arguments: Arguments::Complete(arguments),
                metadata: Default::default(),
            },
        }
    }

    /// The decision of the policy for the call with this identity. The tool
    /// gives the default check.
    pub async fn decide(
        policy: &Policy,
        identity: &AuthorizationIdentity,
    ) -> AuthorizationDecision {
        let request = AuthorizationRequest {
            identity,
            check: ToolCheck::default(),
        };
        policy.authorizer.decide(request).await
    }

    /// The policy that asks the host before each call of a tool in `tools`,
    /// and the questions that the host got. `answer` gives the answer of the
    /// host.
    pub fn recording<F>(
        tools: &[&str],
        answer: impl Fn(ApprovalRequest) -> F + Send + Sync + 'static,
    ) -> (Asked, Policy)
    where
        F: std::future::Future<Output = ApprovalAnswer> + Send + 'static,
    {
        let asked = Asked::default();
        let seen = asked.clone();
        let policy = configuration(
            tools.iter().map(|name| name.to_string()).collect(),
            Arc::new(move |request: ApprovalRequest| {
                seen.lock().expect("the questions").push(request.clone());
                Box::pin(answer(request))
            }),
        );
        (asked, policy)
    }

    /// Counts a question that ended with no answer.
    struct Dismissed(Arc<AtomicUsize>);
    impl Drop for Dismissed {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// The policy of a host that does not answer. The counter has the number
    /// of questions that the caller dismissed: it dropped the wait.
    pub fn unanswered(tools: &[&str]) -> (Asked, Arc<AtomicUsize>, Policy) {
        let dismissed = Arc::new(AtomicUsize::new(0));
        let ended = dismissed.clone();
        let (asked, policy) = recording(tools, move |_| {
            let question = Dismissed(ended.clone());
            async move {
                let _question = question;
                std::future::pending().await
            }
        });
        (asked, dismissed, policy)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::executor::block_on;
    use sawyer_runtime::protocol::*;
    use sawyer_runtime_host::controller::AuthorizationIdentity;
    use sawyer_runtime_interfaces::{ToolCheck, ToolEffect};
    use serde_json::json;
    use std::sync::Mutex;

    fn identity(name: &str) -> AuthorizationIdentity {
        AuthorizationIdentity {
            operation: OperationId {
                lane: Id("lane".into()),
                owner: 1,
                run: 1,
                sequence: 1,
            },
            policy_revision: REVISION.into(),
            run: 1,
            round: 1,
            epoch: 0,
            scope: "scope".into(),
            parent: None,
            call: Call {
                id: Id(format!("call-{name}")),
                name: name.into(),
                arguments: Arguments::Complete(json!({"command": "ls"})),
                metadata: Default::default(),
            },
        }
    }

    fn decide(config: &Policy, name: &str) -> AuthorizationDecision {
        let identity = identity(name);
        block_on(config.authorizer.decide(AuthorizationRequest {
            identity: &identity,
            check: ToolCheck {
                effect: ToolEffect::ReadOnly,
            },
        }))
    }

    #[test]
    fn named_tools_wait_for_the_host_and_others_run() {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let seen = asked.clone();
        let config = configuration(
            ["bash".to_owned()].into(),
            Arc::new(move |request: ApprovalRequest| {
                seen.lock().unwrap().push(request.clone());
                Box::pin(async move {
                    match request.arguments["command"].as_str() {
                        Some("ls") => ApprovalAnswer::Deny("not now".into()),
                        _ => ApprovalAnswer::Allow,
                    }
                })
            }),
        );
        assert!(matches!(
            decide(&config, "bash"),
            AuthorizationDecision::Deny(reason) if reason == "not now"
        ));
        let AuthorizationDecision::Allow { host, .. } = decide(&config, "read") else {
            panic!("a tool that is not named runs");
        };
        assert_eq!(host, json!({"policy": REVISION}));
        assert_eq!(
            *asked.lock().unwrap(),
            [ApprovalRequest {
                tool_call_id: "call-bash".into(),
                tool_name: "bash".into(),
                arguments: json!({"command": "ls"}),
                parent: None,
            }]
        );
        assert_eq!(&*config.policy_revision, REVISION);
    }
}
