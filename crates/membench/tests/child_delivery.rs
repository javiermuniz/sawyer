//! Run this diagnostic explicitly, in its own process. The file length includes
//! the store journal. The host section length measures the current registrations.
use futures::executor::block_on;
use sawyer_agent::{
    composition::Composition,
    native_configuration::NativeRunSettings,
    native_session::{open, SessionMode},
};
use sawyer_membench::{counters, CountingAlloc};

#[global_allocator]
static ALLOC: CountingAlloc = CountingAlloc;

fn host_bytes(parent: &Composition) -> usize {
    let view = parent.held_inputs().expect("read stored parent");
    serde_json::to_vec(&view.checkpoint.host)
        .expect("encode host section")
        .len()
}

#[test]
#[ignore = "explicit child-result retention measurement"]
fn platform_registration_and_group_delivery() {
    let run = NativeRunSettings::new(4, 1).unwrap();
    for n in [64, 1000] {
        let dir = tempfile::tempdir().unwrap();
        let opened = block_on(open(
            dir.path(),
            dir.path(),
            SessionMode::Resume("parent".into()),
            &run,
        ))
        .unwrap();
        let path = opened.location.unwrap().path;
        let ids: Vec<_> = (0..n).map(|i| format!("{i:012x}")).collect();
        let members: Vec<_> = ids.iter().map(String::as_str).collect();
        let parent = opened.composition;
        let usage = || {
            (
                counters().live_bytes,
                host_bytes(&parent),
                path.metadata().unwrap().len(),
            )
        };
        let (base_heap, base_host, base_file) = usage();
        for id in &ids {
            parent.register_background_child(id).unwrap();
        }
        let (reg_heap, reg_host, reg_file) = usage();
        assert!(parent
            .deliver_background_children(&members, |selection| {
                assert_eq!(selection.len(), n);
                "finished group".into()
            })
            .unwrap());
        let (end_heap, end_host, end_file) = usage();
        assert_eq!(
            parent
                .held_inputs()
                .expect("read stored parent")
                .checkpoint
                .controls
                .len(),
            1
        );
        assert_eq!(parent.held_listing().unwrap().count(), 0);
        assert!(!parent
            .deliver_background_children(&members, |_| panic!("duplicate"))
            .unwrap());
        println!("members={n} baseline_heap={base_heap} register_heap_delta={} linked_heap_delta={} register_host_delta={} linked_host_delta={} file_bytes={base_file},{reg_file},{end_file}",
            reg_heap-base_heap, end_heap-base_heap, reg_host-base_host, end_host-base_host);
    }
}

/// One isolated process. Each transcript has a 1 MiB prompt and a short answer.
/// Capture read/pread64 under strace -yy between the printed markers for I/O.
#[test]
#[ignore = "explicit crash recovery measurement"]
fn platform_recover_64_child_transcripts() {
    use futures::StreamExt;
    use sawyer_agent::{
        composition::{Completion, StartOutcome},
        native_admission::{start_native, HeldAction},
        native_configuration::{self, NativeControllerInputs, NativeModelSettings},
        native_session::create_child,
        SessionIds, ToolExecutionMode,
    };
    use sawyer_ai::{
        providers::faux::{faux_assistant_message, faux_text, register_faux_provider},
        StopReason, UserContent, UserMessage,
    };
    let run = NativeRunSettings::new(4, 1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let open_parent = || {
        block_on(open(
            dir.path(),
            dir.path(),
            SessionMode::Resume("parent".into()),
            &run,
        ))
        .unwrap()
    };
    let parent = open_parent();
    let handle = register_faux_provider(Default::default());
    let model = handle.get_model().clone();
    let location = parent.location.as_ref().unwrap();
    let mut child_file_bytes = 0;
    for i in 0..64 {
        let id = format!("{i:012x}");
        let child = block_on(create_child(
            Some(dir.path()),
            dir.path(),
            &id,
            Some("parent"),
            location.path.to_str(),
            Some(&location.folder),
            &run,
        ))
        .unwrap();
        parent
            .composition
            .register_named_child(&id, "Scout", "Explore", "read the input", None)
            .unwrap();
        handle.set_responses(vec![faux_assistant_message(
            vec![faux_text("finished")],
            StopReason::Stop,
        )
        .into()]);
        let (clock, delay) = native_configuration::production_timing();
        let config = native_configuration::configuration(
            NativeControllerInputs {
                provider: sawyer_ai::get_api_provider(&model.api).unwrap(),
                model: NativeModelSettings {
                    model: model.clone(),
                    reasoning: None,
                    temperature: None,
                    max_tokens: None,
                    session: SessionIds {
                        session_id: Some(id.clone()),
                        parent_session_id: Some("parent".into()),
                    },
                    subagent_tag: Some(id),
                },
                tools: sawyer_agent::native_configuration::NativeTools::none(),
                system: "fixture".into(),
                skills: None,
                tool_mode: ToolExecutionMode::Parallel,
                job_timeout: None,
                jobs: None,
                compaction: None,
            },
            clock,
            delay,
        );
        let prompt = UserMessage {
            content: UserContent::Text("p".repeat(1 << 20)),
            timestamp: 7,
        };
        let StartOutcome::Started {
            stream, completion, ..
        } = start_native(&child.composition, prompt, HeldAction::Refuse, config).unwrap()
        else {
            panic!("start")
        };
        block_on(stream.for_each(|_| futures::future::ready(())));
        assert_eq!(completion.read(), Completion::CompletedStored);
        child_file_bytes += child.location.unwrap().path.metadata().unwrap().len();
    }
    drop(parent);
    handle.unregister();
    eprintln!("BEGIN_FIRST_CHILD_RECOVERY");
    let start = std::time::Instant::now();
    let (parent, first) = sawyer_membench::measure(open_parent);
    let first_time = start.elapsed();
    eprintln!("END_FIRST_CHILD_RECOVERY");
    assert_eq!(parent.recovery.pending_child_result_count, 1);
    let history = parent.composition.idle_history().unwrap();
    let report = history.pending_child_reports().next().unwrap();
    assert_eq!(report.matches("result:\nfinished\n").count(), 64);
    let report_bytes = report.len();
    drop(history);
    drop(parent);
    eprintln!("BEGIN_SECOND_CHILD_RECOVERY");
    let start = std::time::Instant::now();
    let (parent, second) = sawyer_membench::measure(open_parent);
    let second_time = start.elapsed();
    eprintln!("END_SECOND_CHILD_RECOVERY");
    assert_eq!(parent.recovery.pending_child_result_count, 1);
    println!("members=64 child_files={child_file_bytes} report={report_bytes} first={first:?} second={second:?} first_open={first_time:?} second_open={second_time:?}");
}
