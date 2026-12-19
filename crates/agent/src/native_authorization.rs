//! Sawyer's existing native-tool policy, selected explicitly by a caller.
//! Preflight and exact dispatch binding remain in the shared controller; tool
//! bodies still own any interactive approval. This factory owns no run state.
use futures::future::BoxFuture;
use sawyer_runtime::protocol::EffectClass;
use sawyer_runtime_host::controller::{
    AuthorizationConfiguration, AuthorizationDecision, AuthorizationRequest, Authorizer,
    VerifyGrant,
};
use serde_json::json;
use std::sync::Arc;

const REVISION: &str = "sawyer-native-v1";

pub(crate) fn revision() -> Arc<str> {
    Arc::from(REVISION)
}

/// A policy of Sawyer, with the text that names it in the policy revision of
/// a session. The tool lists of a session start their revision with that
/// text: see `NativeTools` of `native_configuration`.
pub struct Policy {
    pub authorizer: Arc<dyn Authorizer>,
    pub policy_revision: Arc<str>,
    pub verify: VerifyGrant,
}

impl Policy {
    /// The part of the policy that the controller of a run gets.
    pub(crate) fn authorization(&self) -> AuthorizationConfiguration {
        AuthorizationConfiguration {
            authorizer: self.authorizer.clone(),
            verify: self.verify.clone(),
        }
    }
}

/// The host data of a grant that a Sawyer policy gave: only its revision.
pub(crate) struct Allowed;

impl Allowed {
    pub(crate) fn marker(revision: &str) -> serde_json::Value {
        json!({ "policy": revision })
    }

    /// Whether `grant` is exactly what the policy of `revision` gives.
    pub(crate) fn verify(grant: &sawyer_runtime::protocol::Grant, revision: &str) -> bool {
        grant.effect == EffectClass::NonIdempotent
            && grant.host.as_object().is_some_and(|marker| {
                marker.len() == 1
                    && marker.get("policy").and_then(|value| value.as_str()) == Some(revision)
            })
    }
}

struct NativePolicy;
impl Authorizer for NativePolicy {
    fn decide<'a>(&'a self, _: AuthorizationRequest<'a>) -> BoxFuture<'a, AuthorizationDecision> {
        Box::pin(async {
            AuthorizationDecision::Allow {
                effect: EffectClass::NonIdempotent,
                parallel: true,
                host: Allowed::marker(REVISION),
            }
        })
    }
}

/// Allow selected, preflight-checked native tools under the versioned policy.
/// Change the revision if the marker or authorization contract changes. The
/// controller clamps parallel permission to the tool's actual execution mode
/// and independently verifies the grant's complete operation identity.
pub fn configuration() -> Policy {
    Policy {
        authorizer: Arc::new(NativePolicy),
        policy_revision: revision(),
        verify: Arc::new(|grant| Allowed::verify(grant, REVISION)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::executor::block_on;
    use sawyer_runtime::protocol::*;
    use sawyer_runtime_host::controller::AuthorizationIdentity;
    use sawyer_runtime_interfaces::{ToolCheck, ToolEffect};

    #[test]
    fn revision_marker_and_effect_have_one_source_and_exact_shape() {
        let config = configuration();
        let identity = AuthorizationIdentity {
            operation: OperationId {
                lane: Id("lane".into()),
                owner: 1,
                run: 1,
                sequence: 1,
            },
            policy_revision: config.policy_revision.to_string(),
            run: 1,
            round: 1,
            epoch: 0,
            scope: "scope".into(),
            parent: None,
            call: Call {
                id: Id("call".into()),
                name: "native".into(),
                arguments: Arguments::Complete(json!({})),
                metadata: Default::default(),
            },
        };
        let AuthorizationDecision::Allow {
            effect,
            parallel,
            host,
        } = block_on(config.authorizer.decide(AuthorizationRequest {
            identity: &identity,
            check: ToolCheck {
                effect: ToolEffect::ReadOnly,
            },
        }))
        else {
            panic!("native policy allows checked calls")
        };
        assert_eq!(
            host["policy"].as_str(),
            Some(config.policy_revision.as_ref())
        );
        assert_eq!(effect, EffectClass::NonIdempotent);
        assert!(parallel);
        let mut grant = Grant {
            authorization: identity.operation,
            policy_revision: identity.policy_revision,
            run: identity.run,
            round: identity.round,
            epoch: identity.epoch,
            scope: identity.scope,
            call: identity.call,
            effect,
            parallel,
            host,
        };
        assert!((config.verify)(&grant));
        for malformed in [
            json!(null),
            json!({}),
            json!(REVISION),
            json!({"policy":1}),
            json!({"policy":"foreign"}),
            json!({"policy":REVISION,"extra":true}),
        ] {
            grant.host = malformed;
            assert!(!(config.verify)(&grant));
        }
        grant.host = json!({"policy":REVISION});
        for effect in [
            EffectClass::ReadOnly,
            EffectClass::Idempotent { key: "key".into() },
        ] {
            grant.effect = effect;
            assert!(!(config.verify)(&grant));
        }
    }
}
