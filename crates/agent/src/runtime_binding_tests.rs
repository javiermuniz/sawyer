use super::*;
use proptest::prelude::*;
use serde_json::json;

fn entry(index: usize, kind: u8, runtime: bool, text: &str) -> SessionEntry {
    let id = if runtime {
        format!("runtime:{index}")
    } else {
        format!("legacy-{index}")
    };
    let mut value = json!({"id":id,"parentId":null,"timestamp":"t"});
    let fields = match kind {
        0 => json!({"type":"message","message":{"role":"user","content":text,"timestamp":0}}),
        1 => json!({"type":"thinking_level_change","thinkingLevel":text}),
        2 => json!({"type":"model_change","provider":text,"modelId":"m"}),
        3 => json!({"type":"active_tools_change","activeToolNames":[text]}),
        4 => {
            json!({"type":"compaction","summary":text,"firstKeptEntryId":"legacy-0","tokensBefore":1})
        }
        5 => json!({"type":"branch_summary","summary":text,"fromId":"legacy-0"}),
        6 => json!({"type":"custom","customType":"opaque","data":{"value":text}}),
        7 => json!({"type":"custom_message","customType":"opaque","content":text,"display":false}),
        8 => json!({"type":"label","targetId":"legacy-0","label":text}),
        9 => json!({"type":"session_info","name":text}),
        _ => json!({"type":"leaf","targetId":null}),
    };
    value
        .as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
    serde_json::from_value(value).unwrap()
}
fn quiet(identity: &Identity) -> LaneSummary {
    LaneSummary {
        lane: identity.lane.clone(),
        terminal: true,
        pending: false,
        owner: false,
        unresolved: false,
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]
    #[test]
    fn prop_marker_tracks_context_replay_and_explicit_leaf_changes(
        session in ".{0,32}", text in ".{0,32}", kinds in prop::collection::vec((0_u8..11,any::<bool>()),0..60)
    ) {
        let entries=kinds.iter().enumerate().map(|(i,(kind,runtime))|entry(i,*kind,*runtime,&text)).collect::<Vec<_>>();
        // Independent semantic oracle: the existing session replay, including
        // its special compaction range pass, plus explicit branch movement.
        let expected=entries.iter().rev().find(|e| !e.id().starts_with("runtime:") &&
            (matches!(e,SessionEntry::Leaf{..}) || !crate::build_session_context(std::slice::from_ref(e)).messages.is_empty()))
            .map(|e| e.id().to_owned());
        let identity=Identity::from_entries(&session,&entries);
        prop_assert_eq!(&identity.marker,&expected);
        let tuple: (u32,String,Option<String>)=serde_json::from_str(identity.lane.0.strip_prefix("sawyer:").unwrap()).unwrap();
        prop_assert_eq!(tuple,(1,session,expected));
    }
    #[test]
    fn prop_gate_requires_quiescence_and_keeps_admission_closed_until_sync(
        terminal in any::<bool>(),pending in any::<bool>(),owner in any::<bool>(),unresolved in any::<bool>()
    ) {
        let old=Identity::new("session",None);
        let summary=LaneSummary {lane:old.lane.clone(),terminal,pending,owner,unresolved};
        let mut gate=Gate::reopen(old.clone(),std::slice::from_ref(&summary),false);
        prop_assert!(gate.admit(&old.lane).is_err());
        gate.synced().unwrap();
        let result=gate.begin_branch(&summary);
        if !terminal || pending || owner || unresolved {
            prop_assert_eq!(result,Err(Error::PendingWork));
            prop_assert_eq!(gate.phase(),&Phase::Ready);
        } else {
            result.unwrap();
            prop_assert!(gate.admit(&old.lane).is_err());
            let next=Identity::new("session",Some("new-branch"));
            gate.appended(next.clone()).unwrap();
            prop_assert!(gate.admit(&next.lane).is_err());
            gate.synced().unwrap();
            prop_assert_eq!(gate.admit(&old.lane),Err(Error::StaleLane));
            prop_assert!(gate.admit(&next.lane).is_ok());
            gate.fence();
            prop_assert!(gate.admit(&next.lane).is_err());
        }
    }
}

#[test]
fn binding_identity_is_stable_and_distinguishes_root_from_marker_text() {
    assert_eq!(
        Identity::new("session", None).lane.0,
        "sawyer:[1,\"session\",null]"
    );
    assert_ne!(
        Identity::new("a:b", Some("c")),
        Identity::new("a", Some("b:c"))
    );
    assert_ne!(Identity::new("a", None), Identity::new("a", Some("null")));
    // A leaf points back to an older entry; append order, not that target or
    // active-branch traversal, identifies the new binding.
    let entries = vec![
        entry(0, 0, false, "old"),
        entry(1, 10, false, ""),
        entry(2, 9, false, "renamed"),
    ];
    assert_eq!(
        Identity::from_entries("a", &entries).marker.as_deref(),
        Some("legacy-1")
    );
}

#[test]
fn foreign_inventory_conflict_remains_visible_after_an_unknown_write() {
    let old = Identity::new("session", None);
    let next = Identity::new("session", Some("legacy-append"));
    let mut pending = quiet(&old);
    pending.pending = true;
    let mut gate = Gate::reopen(next.clone(), &[pending], false);
    assert!(matches!(gate.phase(), Phase::Conflict(_)));
    gate.fence();
    assert!(gate.conflicts().contains(&old.lane));
    assert!(gate.admit(&next.lane).is_err());
    let mut reopened = Gate::reopen(next.clone(), &[quiet(&old)], false);
    assert!(reopened.admit(&next.lane).is_err());
    reopened.synced().unwrap();
    assert!(reopened.admit(&next.lane).is_ok());
}
