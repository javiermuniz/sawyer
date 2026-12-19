//! Canonical store inventory and list-preview measurements.
use sawyer_agent::runtime_adapter::encode;
use sawyer_ai::{Message, UserContent, UserMessage};
use sawyer_membench::{measure, CountingAlloc};
use sawyer_runtime::{
    checkpoint::Checkpoint,
    conformance::canonical,
    durable_file::CountingTrace,
    protocol::{Id, Limits},
    repository::native::TracingFs,
};
use std::{path::Path, sync::Arc, time::Instant};
#[global_allocator]
static ALLOC: CountingAlloc = CountingAlloc;

fn user(text: String) -> Message {
    Message::User(UserMessage {
        content: UserContent::Text(text),
        timestamp: 0,
    })
}

struct Case<'a> {
    kind: &'a str,
    shape: &'a str,
    bytes: usize,
    tools: usize,
    sample: usize,
    smoke: bool,
}

fn sample<T>(
    case: &Case<'_>,
    phase: &str,
    turn: usize,
    directory: &Path,
    trace_fs: &TracingFs<CountingTrace>,
    work: impl FnOnce() -> T,
) -> T {
    let file_bytes_before = trace_fs.file_bytes();
    let io_before = trace_fs.trace.snapshot();
    let start = Instant::now();
    let (value, stats) = measure(work);
    let elapsed = start.elapsed().as_nanos();
    let file_bytes_after = trace_fs.file_bytes();
    let io_after = trace_fs.trace.snapshot();
    // Sample zero is the discarded warm-up, separately for every case/kind.
    if case.sample != 0 {
        println!(
            "{}",
            serde_json::json!({
                "baseline":"s4-adapter-v2", "smoke":case.smoke,
                "kind":case.kind, "shape":case.shape, "phase":phase,
                "history_bytes":case.bytes, "tools":case.tools, "sample":case.sample, "turn":turn,
                "elapsed_ns":elapsed, "total_bytes":stats.total_bytes, "peak_bytes":stats.peak_bytes,
                "retained_growth_bytes":stats.retained_bytes, "allocation_calls":stats.calls,
                "checkpoint_bytes":std::fs::metadata(directory.join("lane/.runtime/kernel.session")).map_or(0, |m| m.len()),
                "jsonl_bytes":std::fs::metadata(directory.join("session.jsonl")).map_or(0, |m| m.len()),
                "store_payload_bytes_written":file_bytes_after-file_bytes_before,
                "file_flushes":io_after.file_flushes-io_before.file_flushes,
                "directory_flushes":io_after.directory_flushes-io_before.directory_flushes,
                "checkpoint_durability":if case.kind.starts_with("file") { "sync_each_commit" } else if case.kind == "legacy" { "no_checkpoint" } else { "volatile" },
                "jsonl_durability":if case.kind.ends_with("-bare") || case.kind == "file-inventory" { "no_projection" } else { "append_without_sync" },
                "controller_binding_and_projection_sync_included":false,
            })
        );
    }
    value
}

fn root() -> std::path::PathBuf {
    std::fs::canonicalize(
        std::env::var_os("SAWYER_BASELINE_DIR")
            .expect("set SAWYER_BASELINE_DIR to a real local filesystem directory"),
    )
    .expect("baseline directory")
}

fn samples() -> (usize, bool) {
    let smoke = std::env::var_os("SAWYER_BASELINE_SMOKE").is_some();
    let samples = std::env::var("SAWYER_BASELINE_SAMPLES")
        .ok()
        .map(|s| s.parse().expect("sample count"))
        .unwrap_or(if smoke { 1 } else { 11 });
    assert!(
        samples >= if smoke { 1 } else { 11 },
        "at least eleven measured samples"
    );
    (samples, smoke)
}

// This is cold Runtime/lease construction over canonical repository images,
// with warm OS page cache. It is the 20-lane storage lower bound, not the
// unimplemented NativeRepository's manifest/full-inventory overhead.
#[test]
#[ignore = "manual 20-lane native canonical repository inventory baseline"]
fn platform_checkpoint_inventory_baseline() {
    let root = root();
    let (samples, smoke) = samples();
    let directory = tempfile::tempdir_in(root).expect("inventory directory");
    let seed = |index, bytes| {
        Checkpoint::new(
            Id(format!("inventory-{index:02}")),
            "inventory-scope".into(),
            vec![encode(Id("history".into()), &user("x".repeat(bytes))).expect("encode image")],
            Limits::default(),
        )
    };
    let relative = |index| std::path::PathBuf::from(format!("v1/session/lanes/{index:02}"));
    let overhead = serde_json::to_vec(&seed(0, 0)).expect("empty image").len();
    let bytes = (2_097_152 - overhead) / 2;
    for index in 0..20 {
        let runtime =
            canonical::open_beneath(directory.path(), &relative(index), seed(index, bytes))
                .expect("seed lane");
        drop(runtime);
        let size = std::fs::metadata(
            directory
                .path()
                .join(relative(index))
                .join(".runtime/kernel.session"),
        )
        .expect("image size")
        .len();
        assert!((2_097_140..=2_097_164).contains(&size), "{size}");
    }
    let trace_fs = Arc::new(TracingFs::new(CountingTrace::default()));
    for index in 0..=samples {
        let case = Case {
            kind: "file-inventory",
            shape: "20-lanes",
            bytes: 2_097_152,
            tools: 0,
            sample: index,
            smoke,
        };
        let handles = sample(&case, "reopen", 0, directory.path(), &trace_fs, || {
            (0..20)
                .map(|lane| {
                    canonical::repository_with_fs(
                        directory.path(),
                        &relative(lane),
                        seed(lane, 0),
                        trace_fs.clone(),
                    )
                    .expect("reopen lane")
                    .runtime()
                    .expect("open lane runtime")
                })
                .collect::<Vec<_>>()
        });
        assert_eq!(handles.len(), 20);
        drop(handles);
    }
}

/// U3b preview observation versus ordinary frame encoding. Fixture construction
/// and the initial snapshot are outside each measurement. No I/O in this test.
#[test]
#[ignore = "manual U3b preview cost; release --nocapture --test-threads=1"]
fn u3b_preview_cost() {
    use sawyer_agent::{
        runtime_import,
        runtime_profile::{ListHeader, SawyerProfile},
        session::legacy::LegacyDocument,
    };
    use sawyer_runtime::repository::{
        envelope::{Body, Envelope, Live, SCHEMA},
        file_codec, Profile,
    };
    let profile = SawyerProfile::new("scope".into(), Limits::default());
    let doc = LegacyDocument::decode(b"{\"type\":\"session\",\"version\":3,\"id\":\"cost\",\"timestamp\":\"then\",\"cwd\":\"work\"}\n", "cost").unwrap();
    for (kind, n) in [
        ("text_bytes", 10 * 1024 * 1024),
        ("text_bytes", 50 * 1024 * 1024),
        ("image_messages", 1000),
        ("image_messages", 10000),
        ("image_messages", 100000),
        ("tool_messages", 1000),
        ("tool_messages", 10000),
        ("tool_messages", 100000),
    ] {
        let mut cp = runtime_import::convert(&doc, "scope", Limits::default()).unwrap();
        let count = if kind == "text_bytes" { 1 } else { n };
        for i in 0..count {
            let message = match kind {
                "text_bytes" => user("x".repeat(n)),
                "image_messages" => Message::User(UserMessage {
                    content: UserContent::Blocks(vec![sawyer_ai::InputContent::Image(
                        sawyer_ai::ImageContent {
                            data: "a".into(),
                            mime_type: "image/png".into(),
                        },
                    )]),
                    timestamp: 0,
                }),
                _ => Message::ToolResult(sawyer_ai::ToolResultMessage {
                    tool_call_id: format!("c{i}"),
                    tool_name: "echo".into(),
                    content: vec![],
                    details: None,
                    is_error: false,
                    timestamp: 0,
                }),
            };
            cp.messages
                .push(encode(Id(format!("m{i}")), &message).unwrap());
        }
        let display = profile.metadata(&cp).unwrap();
        let before = Envelope {
            changed_secs: 0,
            schema: SCHEMA,
            profile: profile.format(),
            identity: "cost".into(),
            revision: 1,
            body: Body::Live(Box::new(Live {
                display,
                checkpoint: cp.clone().into(),
            })),
        };
        let snapshot = before.encode(&profile).unwrap();
        let position = file_codec::Position {
            revision: 1,
            snapshot_bytes: snapshot.len(),
            valid_bytes: snapshot.len(),
        };
        let mut after = before.clone();
        after.revision = 2;
        let Body::Live(live) = &mut after.body else {
            unreachable!()
        };
        live.checkpoint
            .host
            .inline_mut(runtime_import::HEADER)
            .unwrap()["updated_at"] = serde_json::json!("later");
        for sample in 0..=10 {
            let start = Instant::now();
            let (projection, stats) =
                measure(|| ListHeader::project(std::hint::black_box(&cp)).unwrap());
            let elapsed = start.elapsed().as_nanos();
            std::hint::black_box(&projection);
            if sample > 0 {
                println!(
                    "{}",
                    serde_json::json!({"measurement":"u3b-preview","kind":kind,"size":n,"sample":sample,"phase":"projection","elapsed_ns":elapsed,"total_bytes":stats.total_bytes,"peak_bytes":stats.peak_bytes,"allocation_calls":stats.calls})
                );
            }
            let start = Instant::now();
            let (frame, stats) =
                measure(|| file_codec::append(&before, &after, position, &profile).unwrap());
            let elapsed = start.elapsed().as_nanos();
            if sample > 0 {
                println!(
                    "{}",
                    serde_json::json!({"measurement":"u3b-preview","kind":kind,"size":n,"sample":sample,"phase":"append_encode","elapsed_ns":elapsed,"total_bytes":stats.total_bytes,"peak_bytes":stats.peak_bytes,"allocation_calls":stats.calls,"frame_bytes":frame.len()})
                );
            }
        }
    }
}
