//! Admission around the terminal commit of the real controller. Poll events to
//! the boundary so no scheduler timing or fabricated checkpoint is involved.
use super::*;
use crate::{
    native_admission::{start_native, RunControl},
    test_support::{fixture, host},
};
use futures::{executor::block_on, StreamExt};
use sawyer_ai::{UserContent, UserMessage};

fn prompt(text: &str) -> UserMessage {
    UserMessage {
        content: UserContent::Text(text.into()),
        timestamp: 17,
    }
}

fn user_texts(request: &sawyer_ai::Context) -> Vec<&str> {
    request
        .messages
        .iter()
        .filter_map(|message| match message {
            sawyer_ai::Message::User(UserMessage {
                content: UserContent::Text(text),
                ..
            }) => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

fn start(session: &Composition, provider: &Arc<host::Provider>, text: &str) -> RunStream {
    let outcome = start_native(
        session,
        prompt(text),
        HeldAction::Refuse,
        host::configuration(provider.clone()),
    )
    .unwrap();
    let StartOutcome::Started { stream, .. } = outcome else {
        panic!("expected stream")
    };
    stream
}

fn open() -> Composition {
    let cp = fixture::natural(fixture::Natural::Clean);
    let limits = cp.limits.clone();
    block_on(Composition::ephemeral(cp, limits, Arc::from("local")))
        .unwrap()
        .0
}

#[test]
fn controls_after_terminal_before_agent_end_land_on_the_correct_run() {
    let session = open();
    let provider = Arc::new(host::Provider::default());
    let mut stream = start(&session, &provider, "first");
    loop {
        let event = block_on(stream.next()).expect("terminal boundary");
        assert!(!matches!(event, AgentEvent::AgentEnd { .. }));
        if matches!(
            session.0.runtime.snapshot_shared().unwrap().phase,
            Phase::Terminal(_)
        ) {
            break;
        }
    }
    let run = session.0.runtime.snapshot_shared().unwrap().run;
    assert_eq!(stream.completion().read(), Completion::NotFinished);
    assert!(stream
        .submit_control(RunControl::SteerCurrent(prompt("stale chat steer")))
        .is_err());
    let steer = stream
        .submit_control(RunControl::Steer(prompt("late steer")))
        .unwrap();
    let follow = stream
        .submit_control(RunControl::FollowUp(prompt("late follow-up")))
        .unwrap();
    let cancel = stream.submit_control(RunControl::Abort).unwrap();
    for message in [&steer, &follow] {
        assert_eq!(message.run, run + 1);
        assert_eq!(message.admission_run, run);
        assert!(!message.closed && !message.applied);
    }
    assert!(steer.sequence < follow.sequence && follow.sequence < cancel.sequence);
    assert_eq!(cancel.run, run);
    assert!(cancel.closed && !stream.signal.aborted());
    assert_eq!(stream.pending_message_count().unwrap(), 2);
    let events = block_on(stream.by_ref().collect::<Vec<_>>());
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, AgentEvent::AgentEnd { .. }))
            .count(),
        1
    );
    assert_eq!(stream.completion().read(), Completion::CompletedVolatile);
    assert_eq!(provider.requests.lock().unwrap().len(), 1);

    // An explicit next prompt starts the successor. The finalized stream still
    // exists; a delayed command on that stream must not signal or write to it.
    let mut successor = start(&session, &provider, "next");
    let before = session.0.runtime.snapshot_shared().unwrap();
    assert!(stream.pending_message_count().is_err());
    assert_eq!(successor.pending_message_count().unwrap(), 2);
    assert!(stream.submit_control(RunControl::Abort).is_err());
    assert!(stream
        .submit_control(RunControl::Steer(prompt("stale")))
        .is_err());
    assert!(Arc::ptr_eq(
        &before,
        &session.0.runtime.snapshot_shared().unwrap()
    ));
    assert!(!successor.signal.aborted());
    block_on(successor.by_ref().collect::<Vec<_>>());
    assert_eq!(successor.completion().read(), Completion::CompletedVolatile);
    let cp = session.0.runtime.snapshot_shared().unwrap();
    for message in [steer, follow] {
        let record = cp.controls.iter().find(|c| c.id == message.id).unwrap();
        assert!(record.applied && !record.closed);
        assert_eq!(record.run, run + 1);
    }
    let requests = provider.requests.lock().unwrap();
    let inputs = user_texts(requests.last().unwrap());
    assert_eq!(inputs, ["first", "late steer", "next", "late follow-up"]);
}

#[test]
fn cancel_before_the_terminal_commit_signals_this_run_and_holds_queued_inputs() {
    let session = open();
    let provider = Arc::new(host::Provider::default());
    let mut stream = start(&session, &provider, "first");
    let pending = stream
        .submit_control(RunControl::FollowUp(prompt("still held")))
        .unwrap();
    let cancel = stream.submit_control(RunControl::Abort).unwrap();
    assert_eq!(cancel.admission_run, cancel.run);
    assert!(!cancel.closed && stream.signal.aborted());
    block_on(stream.by_ref().collect::<Vec<_>>());
    assert!(provider.requests.lock().unwrap().is_empty());
    let cp = session.0.runtime.snapshot_shared().unwrap();
    assert_eq!(cp.phase, Phase::Terminal(Terminal::Cancelled));
    let held = cp.controls.iter().find(|c| c.id == pending.id).unwrap();
    assert!(!held.closed && !held.applied);
}

/// `steer_current` after the cancel of its run is admitted: refused, with no
/// record and no fence. An ordinary steer in the same place goes to the next
/// run.
#[test]
fn current_steer_after_a_cancel_request_is_refused_with_no_write_and_no_fence() {
    let session = open();
    let provider = Arc::new(host::Provider::default());
    let mut stream = start(&session, &provider, "first");
    while provider.requests.lock().unwrap().is_empty() {
        block_on(stream.next()).expect("first provider request");
    }
    let cancel = stream.submit_control(RunControl::Abort).unwrap();
    assert!(!cancel.closed && stream.signal.aborted());
    let before = session.0.runtime.snapshot_shared().unwrap();
    // The cancel is a request here: the terminal commit comes with the stream.
    assert!(before.cancel_requested && !matches!(before.phase, Phase::Terminal(_)));

    let refused = stream
        .submit_control(RunControl::SteerCurrent(prompt("too late")))
        .unwrap_err();
    assert!(
        refused.to_string().contains("the run has ended"),
        "{refused}"
    );
    assert!(Arc::ptr_eq(
        &before,
        &session.0.runtime.snapshot_shared().unwrap()
    ));
    assert!(!session.0.runtime.fenced());

    // The process is not fenced: the same stream still admits a control.
    let ordinary = stream
        .submit_control(RunControl::Steer(prompt("for the next run")))
        .unwrap();
    block_on(stream.by_ref().collect::<Vec<_>>());
    let cp = session.0.runtime.snapshot_shared().unwrap();
    assert_eq!(cp.phase, Phase::Terminal(Terminal::Cancelled));
    let kept = cp.controls.iter().find(|c| c.id == ordinary.id).unwrap();
    assert!(!kept.closed && !kept.applied);
    assert_eq!(kept.run, ordinary.admission_run + 1);
    assert_eq!(cp.controls.iter().filter(|c| c.run_bound).count(), 0);
    // With no run, the idle port refuses it too, and writes nothing.
    let idle = session.0.runtime.snapshot_shared().unwrap();
    assert!(session
        .submit_idle_control(RunControl::SteerCurrent(prompt("idle")))
        .is_err());
    assert!(Arc::ptr_eq(
        &idle,
        &session.0.runtime.snapshot_shared().unwrap()
    ));
    assert!(!session.0.runtime.fenced());
}

/// The process ends with a `steer_current` that the run did not apply. The
/// next open cancels that run, which closes the steer. The open must go on:
/// only an input that can move to the next run is a held input.
#[test]
fn reopen_closes_a_pending_current_steer_and_keeps_the_ordinary_one() {
    let session = open();
    let provider = Arc::new(host::Provider::default());
    let mut stream = start(&session, &provider, "first");
    while provider.requests.lock().unwrap().is_empty() {
        block_on(stream.next()).expect("first provider request");
    }
    let bound = stream
        .submit_control(RunControl::SteerCurrent(prompt("only this run")))
        .unwrap();
    let ordinary = stream
        .submit_control(RunControl::Steer(prompt("any run")))
        .unwrap();
    // The image of a process that ends here, with both steers pending.
    let image = (*session.0.runtime.snapshot_shared().unwrap()).clone();
    assert!(!matches!(image.phase, Phase::Terminal(_)));
    let limits = image.limits.clone();
    let (reopened, _) = block_on(Composition::ephemeral(image, limits, Arc::from("local")))
        .expect("the first open after the crash");
    let cp = reopened.0.runtime.snapshot_shared().unwrap();
    assert!(matches!(cp.phase, Phase::Terminal(_)));
    let record = |id: &Id| cp.controls.iter().find(|c| c.id == *id).unwrap();
    let closed = record(&bound.id);
    assert!(closed.closed && !closed.applied);
    assert_eq!(closed.run, bound.admission_run);
    let kept = record(&ordinary.id);
    assert!(!kept.closed && !kept.applied);
    assert_eq!(kept.run, ordinary.admission_run + 1);
    assert_eq!(
        reopened.held_inputs().unwrap().ids,
        std::slice::from_ref(&ordinary.id)
    );
}

#[test]
fn live_follow_up_mode_controls_only_future_reservations() {
    for first_together in [false, true] {
        let pacing = FollowUpPacing::new(first_together);
        let session = open().with_follow_up_pacing(pacing.clone());
        let provider = Arc::new(host::Provider::default());
        let mut run = start(&session, &provider, "first");
        while provider.requests.lock().unwrap().is_empty() {
            block_on(run.next()).expect("first provider request");
        }
        for text in ["a", "b", "c"] {
            run.submit_control(RunControl::FollowUp(prompt(text)))
                .unwrap();
        }
        assert_eq!(run.pending_message_count().unwrap(), 3);
        let queued = session.0.runtime.snapshot_shared().unwrap();
        pacing.set_one_at_a_time(!first_together);
        assert!(Arc::ptr_eq(
            &queued,
            &session.0.runtime.snapshot_shared().unwrap()
        ));

        // Change back after reservation, before delivering the second answer.
        while session.0.runtime.snapshot_shared().unwrap().rounds < 2 {
            block_on(run.next()).expect("second model reservation");
        }
        assert_eq!(
            run.pending_message_count().unwrap(),
            if first_together { 0 } else { 2 }
        );
        pacing.set_one_at_a_time(first_together);
        block_on(run.by_ref().collect::<Vec<_>>());
        assert_eq!(run.completion().read(), Completion::CompletedVolatile);
        let cp = session.0.runtime.snapshot_shared().unwrap();
        assert_eq!(cp.execution_policy().follow_up_batch, None);
        let requests = provider.requests.lock().unwrap();
        let inputs: Vec<_> = requests.iter().map(user_texts).collect();
        let mut expected = vec![vec!["first"]];
        if !first_together {
            expected.push(vec!["first", "a"]);
        }
        expected.push(vec!["first", "a", "b", "c"]);
        assert_eq!(inputs, expected);
    }
}

#[test]
fn idle_commands_cannot_write_or_cancel_after_another_handle_starts() {
    let session = open();
    let caller = session.clone();
    let provider = Arc::new(host::Provider::default());
    let mut run = start(&session, &provider, "first");
    let before = session.0.runtime.snapshot_shared().unwrap();
    for command in [RunControl::Steer(prompt("stale")), RunControl::Abort] {
        assert!(matches!(
            caller.submit_idle_control(command),
            Err(crate::native_admission::NativeAdmissionError::Composition(
                Error::Runtime(sawyer_runtime::protocol::Error::Busy)
            ))
        ));
    }
    assert!(Arc::ptr_eq(
        &before,
        &session.0.runtime.snapshot_shared().unwrap()
    ));
    assert!(!run.signal.aborted());
    block_on(run.by_ref().collect::<Vec<_>>());
    assert_eq!(run.completion().read(), Completion::CompletedVolatile);
}

#[test]
fn idle_admissions_and_explicit_prompt_on_the_shared_lane() {
    let session = open();
    let provider = Arc::new(host::Provider::default());
    let steer = session
        .submit_idle_control(RunControl::Steer(prompt("idle steer")))
        .unwrap()
        .unwrap();
    let follow = session
        .submit_idle_control(RunControl::FollowUp(prompt("idle follow-up")))
        .unwrap()
        .unwrap();
    assert!(provider.requests.lock().unwrap().is_empty());
    let mut run = start(&session, &provider, "new prompt");
    block_on(run.by_ref().collect::<Vec<_>>());
    assert_eq!(run.completion().read(), Completion::CompletedVolatile);
    let requests = provider.requests.lock().unwrap();
    let users: Vec<_> = requests.iter().map(user_texts).collect();
    assert_eq!(
        users,
        [
            vec!["idle steer", "new prompt"],
            vec!["idle steer", "new prompt", "idle follow-up"]
        ]
    );
    let cp = session.0.runtime.snapshot_shared().unwrap();
    for receipt in [steer, follow] {
        let record = cp.controls.iter().find(|c| c.id == receipt.id).unwrap();
        assert!(record.applied && !record.closed);
    }
}

#[path = "acp_control_trace.rs"]
mod trace;

#[test]
fn idle_history_is_stable_across_runs_and_excludes_pending_controls() {
    let session = open();
    let provider = Arc::new(host::Provider::default());
    let initial = session.idle_history().unwrap();
    let mut stream = start(&session, &provider, "first");
    assert!(matches!(
        session.idle_history(),
        Err(Error::Runtime(sawyer_runtime::protocol::Error::Busy))
    ));
    let before_poll = session.committed_history().unwrap();
    while provider.requests.lock().unwrap().is_empty() {
        block_on(stream.next()).expect("first model request");
    }
    let at_request = session.committed_history().unwrap();
    assert_eq!(before_poll.message_count(), 0);
    assert_eq!(
        at_request.messages().next().unwrap().unwrap(),
        sawyer_ai::Message::User(prompt("first"))
    );
    let expected: Vec<_> = at_request
        .messages()
        .map(Result::unwrap)
        .chain(
            block_on(stream.by_ref().collect::<Vec<_>>())
                .into_iter()
                .filter_map(|event| match event {
                    AgentEvent::MessageEnd { message } => Some(message),
                    _ => None,
                }),
        )
        .collect();
    let first = session.idle_history().unwrap();
    session
        .submit_idle_control(RunControl::FollowUp(prompt("queued")))
        .unwrap();
    assert_eq!(
        session
            .idle_history()
            .unwrap()
            .messages()
            .collect::<Result<Vec<_>, _>>()
            .unwrap(),
        expected
    );
    let mut second = start(&session, &provider, "second");
    block_on(second.by_ref().collect::<Vec<_>>());
    assert!(initial.messages().next().is_none());
    assert_eq!(
        first.messages().collect::<Result<Vec<_>, _>>().unwrap(),
        expected
    );
    assert!(session.idle_history().unwrap().messages().count() > expected.len());
}

#[test]
fn explicit_resume_after_stop_uses_existing_receipts_and_paces_follow_ups() {
    let session = open().with_follow_up_pacing(FollowUpPacing::new(true));
    let provider = Arc::new(host::Provider::default());
    let mut run = start(&session, &provider, "original");
    while provider.requests.lock().unwrap().is_empty() {
        block_on(run.next()).expect("first request");
    }
    let scoped = run
        .submit_control(RunControl::SteerCurrent(prompt("only this run")))
        .unwrap();
    for control in [
        RunControl::FollowUp(prompt("follow one")),
        RunControl::Steer(prompt("steer one")),
        RunControl::FollowUp(prompt("follow two")),
        RunControl::Steer(prompt("steer two")),
        RunControl::Abort,
    ] {
        run.submit_control(control).unwrap();
    }
    block_on(run.by_ref().collect::<Vec<_>>());
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
    assert_eq!(session.pending_message_count().unwrap(), 4);
    let before = session.0.runtime.snapshot_shared().unwrap();
    let retired = before.controls.iter().find(|c| c.id == scoped.id).unwrap();
    assert!(retired.closed && !retired.applied);
    assert_eq!(retired.run, scoped.admission_run);
    let PendingStart::Started(mut next) = session
        .start_pending(host::configuration(provider.clone()))
        .unwrap()
    else {
        panic!("explicit resume starts the pending inputs");
    };
    assert_eq!(next.pending_message_count().unwrap(), 4);
    block_on(next.by_ref().collect::<Vec<_>>());
    assert_eq!(next.completion().read(), Completion::CompletedVolatile);
    let after = session.0.runtime.snapshot_shared().unwrap();
    assert!(before
        .controls
        .iter()
        .map(|c| (&c.id, c.sequence))
        .eq(after.controls.iter().map(|c| (&c.id, c.sequence))));
    let requests = provider.requests.lock().unwrap();
    assert_eq!(
        requests.iter().map(user_texts).collect::<Vec<_>>(),
        [
            vec!["original"],
            vec!["original", "steer one", "steer two"],
            vec!["original", "steer one", "steer two", "follow one"],
            vec![
                "original",
                "steer one",
                "steer two",
                "follow one",
                "follow two"
            ]
        ]
    );
    assert!(matches!(
        session
            .start_pending(host::configuration(provider.clone()))
            .unwrap(),
        PendingStart::NotStarted(Completion::NotStarted(SuccessorBlock::NoPendingMessage))
    ));
    assert!(Arc::ptr_eq(
        &after,
        &session.0.runtime.snapshot_shared().unwrap()
    ));
}

#[test]
fn explicit_queue_resume_cannot_release_inputs_captured_at_open() {
    let cp = fixture::natural(fixture::Natural::Held);
    let limits = cp.limits.clone();
    let (session, _) = block_on(Composition::ephemeral(cp, limits, Arc::from("local"))).unwrap();
    let before = session.0.runtime.snapshot_shared().unwrap();
    let provider = Arc::new(host::Provider::default());
    assert!(matches!(
        session.start_pending(host::configuration(provider.clone())),
        Err(Error::Held)
    ));
    assert!(Arc::ptr_eq(
        &before,
        &session.0.runtime.snapshot_shared().unwrap()
    ));
    assert!(provider.requests.lock().unwrap().is_empty());
}

#[path = "pending_trace.rs"]
mod platform_pending_trace;

#[test]
fn shell_job_delivery_during_a_run_uses_one_safe_boundary() {
    let session = open();
    let provider = Arc::new(host::Provider::default());
    session.enable_child_continuations();
    let mut stream = start(&session, &provider, "original");
    while provider.requests.lock().unwrap().is_empty() {
        block_on(stream.next()).unwrap();
    }
    session.register_job("job_one", "shell").unwrap();
    assert!(!session
        .finish_job("foreign", Some("foreign"), true)
        .unwrap());
    assert!(session
        .finish_job("job_one", Some("first result"), true)
        .unwrap());
    assert!(!session
        .finish_job("job_one", Some("duplicate"), true)
        .unwrap());
    block_on(stream.collect::<Vec<_>>());
    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    let body = serde_json::to_string(&requests[1].messages).unwrap();
    assert_eq!(body.matches("first result").count(), 1);
    assert!(!body.contains("duplicate") && !body.contains("foreign"));
    assert!(!session.pending_run_eligible().unwrap());
}

#[test]
fn recovered_jobs_and_stopped_jobs_wait_for_explicit_input() {
    let session = open();
    session.enable_child_continuations();
    let provider = Arc::new(host::Provider::default());
    let stream = start(&session, &provider, "original");
    for id in ["stopped", "lost", "collected"] {
        session.register_job(id, "shell").unwrap();
    }
    block_on(stream.collect::<Vec<_>>());
    assert!(!session
        .finish_job("stopped", Some("after stop"), false)
        .unwrap());
    assert!(!session.finish_job("collected", None, false).unwrap());
    assert!(!session.pending_run_eligible().unwrap());
    let mut cp = session.0.runtime.snapshot().unwrap();
    for _ in 0..2 {
        let limits = cp.limits.clone();
        let (reopened, _) =
            block_on(Composition::ephemeral(cp, limits, Arc::from("local"))).unwrap();
        reopened.enable_child_continuations();
        assert!(!reopened.pending_run_eligible().unwrap());
        assert_eq!(reopened.held_listing().unwrap().count(), 0);
        cp = reopened.0.runtime.snapshot().unwrap();
    }
    let limits = cp.limits.clone();
    let (reopened, _) = block_on(Composition::ephemeral(cp, limits, Arc::from("local"))).unwrap();
    block_on(start(&reopened, &provider, "resume").collect::<Vec<_>>());
    let requests = provider.requests.lock().unwrap();
    let body = serde_json::to_string(&requests.last().unwrap().messages).unwrap();
    assert_eq!(body.matches("after stop").count(), 1);
    assert_eq!(body.matches("lost: supervision was interrupted").count(), 1);
    assert!(!body.contains("collected"));
}

#[test]
fn shell_job_on_an_old_branch_cannot_wake_the_new_branch() {
    let parent = open();
    parent.enable_child_continuations();
    let provider = Arc::new(host::Provider::default());
    let run = start(&parent, &provider, "prompt");
    parent.register_job("old", "shell").unwrap();
    block_on(run.collect::<Vec<_>>());
    parent.clear_history().unwrap();
    assert!(!parent
        .finish_job("old", Some("wrong branch"), true)
        .unwrap());
    assert!(!parent.pending_run_eligible().unwrap());
}

#[test]
fn child_delivery_matches_members_and_only_a_live_receipt_can_wake_the_parent() {
    let session = open();
    let provider = Arc::new(host::Provider::default());
    session.enable_child_continuations();
    for id in ["first", "second"] {
        session.register_background_child(id).unwrap();
    }
    assert!(!session
        .deliver_background_children(&["foreign"], |_| panic!("wrong parent"))
        .unwrap());
    assert!(session
        .deliver_background_children(&["foreign", "first", "first"], |selected| {
            assert_eq!(selected, &[1]);
            "report one".into()
        })
        .unwrap());
    assert!(session
        .deliver_background_children(&["first", "second"], |selected| {
            assert_eq!(selected, &[1]);
            "report two".into()
        })
        .unwrap());
    let cp = session.0.runtime.snapshot_shared().unwrap();
    assert_eq!(
        cp.successor_blocker(),
        Some(SuccessorBlock::NoPendingMessage)
    );
    assert_eq!(cp.controls.len(), 2);
    let Some(PendingStart::Started(stream)) = session
        .start_after_child(host::configuration(provider.clone()))
        .unwrap()
    else {
        panic!("child wake")
    };
    block_on(stream.collect::<Vec<_>>());
    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let printed = serde_json::to_string(&requests[0].messages).unwrap();
    assert!(printed.find("report one").unwrap() < printed.find("report two").unwrap());
    assert!(!session
        .deliver_background_children(&["first", "second"], |_| panic!("duplicate"))
        .unwrap());
    assert!(!session.pending_run_eligible().unwrap());
    let cp = session.0.runtime.snapshot_shared().unwrap();
    assert!(cp.controls.iter().all(|c| c.applied));
}

#[test]
fn child_observation_after_stop_waits_with_the_steer_and_survives_reopen_once() {
    let session = open();
    let provider = Arc::new(host::Provider::default());
    session.enable_child_continuations();
    let mut stream = start(&session, &provider, "original");
    while provider.requests.lock().unwrap().is_empty() {
        block_on(stream.next()).unwrap();
    }
    session.register_background_child("child").unwrap();
    stream
        .submit_control(RunControl::Steer(prompt("queued user")))
        .unwrap();
    stream.submit_control(RunControl::Abort).unwrap();
    assert!(session
        .deliver_background_children(&["child"], |_| "child report".into())
        .unwrap());
    block_on(stream.collect::<Vec<_>>());
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
    assert!(session
        .start_after_child(host::configuration(provider.clone()))
        .unwrap()
        .is_none());
    let cp = session.0.runtime.snapshot().unwrap();
    let limits = cp.limits.clone();
    let (reopened, _) = block_on(Composition::ephemeral(cp, limits, Arc::from("local"))).unwrap();
    reopened.enable_child_continuations();
    assert!(!reopened.pending_run_eligible().unwrap());
    assert!(!reopened
        .deliver_background_children(&["child"], |_| panic!("already received"))
        .unwrap());
    assert!(matches!(
        reopened.start_pending(host::configuration(provider.clone())),
        Err(Error::Held)
    ));
    assert_eq!(reopened.held_listing().unwrap().count(), 1);
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
    let StartOutcome::Started { stream, .. } = start_native(
        &reopened,
        prompt("resume"),
        HeldAction::Send,
        host::configuration(provider.clone()),
    )
    .unwrap() else {
        panic!("explicit resume")
    };
    block_on(stream.collect::<Vec<_>>());
    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    let body = serde_json::to_string(&requests[1].messages).unwrap();
    assert!(body.find("queued user").unwrap() < body.find("child report").unwrap());
    assert!(body.find("child report").unwrap() < body.find("resume").unwrap());
    assert_eq!(body.matches("child report").count(), 1);
}

#[test]
fn child_received_during_an_active_model_turn_runs_at_its_next_safe_boundary_once() {
    let parent = open();
    let provider = Arc::new(host::Provider::default());
    parent.register_background_child("child").unwrap();
    let mut run = start(&parent, &provider, "prompt");
    while provider.requests.lock().unwrap().is_empty() {
        block_on(run.next()).unwrap();
    }
    parent
        .deliver_background_children(&["child"], |_| "child finished".into())
        .unwrap();
    block_on(run.collect::<Vec<_>>());
    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    for (request, count) in requests.iter().zip([0, 1]) {
        assert_eq!(
            serde_json::to_string(&request.messages)
                .unwrap()
                .matches("child finished")
                .count(),
            count
        );
    }
    drop(requests);
    assert!(parent
        .start_after_child(host::configuration(provider))
        .unwrap()
        .is_none());
}

#[test]
fn ordinary_ingress_cannot_mint_child_receipts_or_hide_an_unrelated_held_prompt() {
    let session = open();
    let provider = Arc::new(host::Provider::default());
    let control = || ControlKind::Steer(fixture::user("unrelated"));
    let cp = session.0.runtime.snapshot_shared().unwrap();
    for (id, principal) in [
        ("child-result:reserved", "user"),
        ("input", crate::provenance::CHILD_MANAGER),
    ] {
        let input = AdmittedControl {
            id: Id(id.into()),
            lane: cp.lane.clone(),
            scope: cp.scope.clone(),
            principal: principal.into(),
            kind: control(),
        };
        assert!(matches!(
            session.start(
                input,
                HeldChoice::None,
                host::configuration(provider.clone())
            ),
            Err(Error::Input(_))
        ));
    }
    assert!(session
        .admit_idle_control(Id("child-result:reserved".into()), control())
        .is_err());
    session.register_background_child("actual").unwrap();
    session
        .deliver_background_children(&["actual"], |_| "legitimate report".into())
        .unwrap();
    let receipt = session
        .admit_idle_control(Id("ordinary-input".into()), control())
        .unwrap()
        .unwrap();
    // A downloaded image is data. Even beside a genuine child record, a row
    // pointing at the user's receipt cannot exempt that user from the listing.
    let mut image = session.0.runtime.snapshot().unwrap();
    let mut forged = image.host.inline("sawyer.child.v1:actual").unwrap().clone();
    forged["receipt"] = serde_json::json!(receipt.id.0);
    *image.host.inline_mut("sawyer.child.v1:foreign").unwrap() = forged;
    let limits = image.limits.clone();
    let reopened = block_on(Composition::ephemeral(image, limits, Arc::from("local")))
        .unwrap()
        .0;
    assert_eq!(reopened.held_inputs().unwrap().ids, [receipt.id]);
    assert!(provider.requests.lock().unwrap().is_empty());
}

#[path = "child_trace.rs"]
mod platform_child_trace;

#[path = "quint_steering.rs"]
mod quint_steering;
