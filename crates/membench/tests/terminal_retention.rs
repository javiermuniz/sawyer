//! One-test process: exact retained allocations after terminal owner release.
//! The retained-owner control demonstrates the payload duplication this bounds.
use sawyer_membench::{measure, CountingAlloc};
use sawyer_runtime::{
    checkpoint::{Checkpoint, Effect},
    protocol::*,
    store::{MemoryStore, Owner, Runtime},
};
use serde_json::json;
#[global_allocator]
static ALLOC: CountingAlloc = CountingAlloc;
fn session(size: usize, release: bool) -> (Runtime, Option<Owner>) {
    let runtime = Runtime::open(
        Checkpoint::new(
            Id("retained".into()),
            "scope".into(),
            vec![],
            Limits::default(),
        ),
        Box::new(MemoryStore),
    )
    .expect("open fixture runtime");
    let owner = runtime.claim().expect("claim fixture owner");
    let Effect::Model { operation, .. } = owner.advance().expect("reserve model") else {
        panic!("model")
    };
    runtime
        .transaction(|cp| {
            cp.model_result(
                &operation,
                ModelResult {
                    message: Message {
                        id: Id("answer".into()),
                        role: Role::Assistant,
                        content: vec![Content::ToolCall(Call {
                            id: Id("call".into()),
                            name: "tool".into(),
                            arguments: Arguments::Complete(json!({"text":"a".repeat(size)})),
                            metadata: Default::default(),
                        })],
                        metadata: Default::default(),
                    },
                    truncated: false,
                    usage: json!({}),
                },
            )
        })
        .expect("commit model answer");
    let Effect::Authorize {
        operation,
        policy_revision,
        run,
        round,
        epoch,
        scope,
        call,
    } = owner.advance().expect("reserve authorization")
    else {
        panic!("authorize")
    };
    runtime
        .transaction(|cp| {
            cp.authorize(Grant {
                authorization: operation,
                policy_revision,
                run,
                round,
                epoch,
                scope,
                call,
                effect: EffectClass::NonIdempotent,
                parallel: false,
                host: Default::default(),
            })
        })
        .expect("commit grant");
    let Effect::Execute(dispatch) = owner.advance().expect("reserve execution") else {
        panic!("execute")
    };
    runtime
        .transaction(|cp| {
            cp.tool_result(
                &dispatch,
                ToolOutcome::Completed {
                    value: json!("b".repeat(size)),
                    error: false,
                    terminate: false,
                },
            )?;
            cp.pair_tools(owner.token())?;
            cp.admit(
                AdmittedControl {
                    id: Id("stop".into()),
                    lane: cp.lane.clone(),
                    scope: cp.scope.clone(),
                    principal: "person".into(),
                    kind: ControlKind::Cancel,
                },
                Durability::Volatile,
            )?;
            Ok(())
        })
        .expect("commit result and cancel");
    assert!(matches!(
        owner.advance().expect("finish cancelled run"),
        Effect::Finished(_)
    ));
    let owner = if release {
        drop(owner);
        None
    } else {
        Some(owner)
    };
    (runtime, owner)
}
#[test]
fn released_terminal_retains_message_payload_once_with_fixed_overhead() {
    for size in [1 << 20, 8 << 20] {
        let (retained, red) = measure(|| session(size, false));
        let limit = 2 * size + 32 * 1024;
        assert!(
            red.retained_bytes > limit,
            "retained-owner control must expose duplicate payload"
        );
        drop(retained);
        let ((runtime, owner), green) = measure(|| session(size, true));
        assert!(owner.is_none());
        let cp = runtime
            .snapshot_shared()
            .expect("observe released checkpoint");
        assert!(cp.tools.is_empty());
        assert_eq!(cp.messages.len(), 2);
        assert!(
            green.retained_bytes <= limit,
            "payload retained twice: {green:?}, limit {limit}"
        );
        println!(
            "{size}: retained-owner {}, released {}, limit {limit}",
            red.retained_bytes, green.retained_bytes
        );
    }
}
