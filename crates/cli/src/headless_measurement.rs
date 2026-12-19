//! Test-only entry into the real private CLI caller. One child process owns
//! stdout/stderr redirection and the process-wide allocation window. No other
//! CLI test reads or resets counters. Unix only; no release-binary hook.

#![cfg(unix)]

mod alloc_counter {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
    use std::sync::Mutex;

    static LIVE: AtomicUsize = AtomicUsize::new(0);
    static PEAK: AtomicUsize = AtomicUsize::new(0);
    static TOTAL: AtomicUsize = AtomicUsize::new(0);
    static CALLS: AtomicUsize = AtomicUsize::new(0);
    static MEASURING: Mutex<()> = Mutex::new(());

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub(super) struct CounterSnapshot {
        pub(super) live_bytes: usize,
        pub(super) peak_bytes: usize,
        pub(super) total_bytes: usize,
        pub(super) calls: usize,
    }

    pub(super) fn counters() -> CounterSnapshot {
        CounterSnapshot {
            live_bytes: LIVE.load(Relaxed),
            peak_bytes: PEAK.load(Relaxed),
            total_bytes: TOTAL.load(Relaxed),
            calls: CALLS.load(Relaxed),
        }
    }

    pub(super) struct CountingAlloc;

    fn on_alloc(size: usize) {
        record_thread_allocation(size, 0);
        let now = LIVE.fetch_add(size, Relaxed).wrapping_add(size);
        PEAK.fetch_max(now, Relaxed);
        TOTAL.fetch_add(size, Relaxed);
        CALLS.fetch_add(1, Relaxed);
    }

    fn on_dealloc(size: usize) {
        record_thread_allocation(0, size);
        LIVE.fetch_sub(size, Relaxed);
    }

    // SAFETY: Every method forwards to `System` with the caller arguments
    // unchanged. The counters never touch the returned memory.
    unsafe impl GlobalAlloc for CountingAlloc {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            let ptr = System.alloc(layout);
            if !ptr.is_null() {
                on_alloc(layout.size());
            }
            ptr
        }

        unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
            let ptr = System.alloc_zeroed(layout);
            if !ptr.is_null() {
                on_alloc(layout.size());
            }
            ptr
        }

        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            System.dealloc(ptr, layout);
            on_dealloc(layout.size());
        }

        unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
            let new_ptr = System.realloc(ptr, layout, new_size);
            if !new_ptr.is_null() {
                on_dealloc(layout.size());
                on_alloc(new_size);
            }
            new_ptr
        }
    }

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub(super) struct AllocStats {
        pub(super) total_bytes: usize,
        pub(super) calls: usize,
        pub(super) peak_bytes: usize,
        pub(super) retained_bytes: usize,
    }

    pub(super) fn measure<T>(work: impl FnOnce() -> T) -> (T, AllocStats) {
        let _guard = MEASURING.lock().unwrap_or_else(|e| e.into_inner());
        let live_before = LIVE.load(Relaxed);
        let total_before = TOTAL.load(Relaxed);
        let calls_before = CALLS.load(Relaxed);
        PEAK.store(live_before, Relaxed);
        let value = work();
        let stats = AllocStats {
            total_bytes: TOTAL.load(Relaxed).wrapping_sub(total_before),
            calls: CALLS.load(Relaxed).wrapping_sub(calls_before),
            peak_bytes: PEAK.load(Relaxed).saturating_sub(live_before),
            retained_bytes: LIVE.load(Relaxed).saturating_sub(live_before),
        };
        (value, stats)
    }

    #[derive(Clone, Copy, Default)]
    struct ThreadSample {
        live_delta: isize,
        stats: AllocStats,
    }

    thread_local! {
        static THREAD_SAMPLE: Cell<Option<ThreadSample>> = const { Cell::new(None) };
    }

    fn record_thread_allocation(allocated: usize, freed: usize) {
        let _ = THREAD_SAMPLE.try_with(|slot| {
            if let Some(mut sample) = slot.get() {
                sample.live_delta += allocated as isize - freed as isize;
                let live = sample.live_delta.max(0) as usize;
                sample.stats.retained_bytes = live;
                sample.stats.peak_bytes = sample.stats.peak_bytes.max(live);
                sample.stats.total_bytes += allocated;
                sample.stats.calls += usize::from(allocated != 0);
                slot.set(Some(sample));
            }
        });
    }

    pub(super) fn measure_thread<T>(work: impl FnOnce() -> T) -> (T, AllocStats) {
        struct Window;
        impl Drop for Window {
            fn drop(&mut self) {
                THREAD_SAMPLE.set(None);
            }
        }
        assert!(THREAD_SAMPLE.get().is_none(), "nested thread measurement");
        THREAD_SAMPLE.set(Some(ThreadSample::default()));
        let _window = Window;
        let result = work();
        (result, THREAD_SAMPLE.get().expect("active window").stats)
    }
}

#[global_allocator]
static MEASUREMENT_ALLOCATOR: alloc_counter::CountingAlloc = alloc_counter::CountingAlloc;

use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::OwnedFd;
use std::path::Path;
use std::process::{Command, ExitCode, Stdio};
use std::thread::{self, JoinHandle};

use alloc_counter::{counters, measure, measure_thread, CounterSnapshot};
use serde::{Deserialize, Serialize};

const CHILD: &str = "SAWYER_HEADLESS_MEASUREMENT_CASE";
const EXACT: &str = "platform_headless_measurement::real_caller_measurement";
const PREFIX: usize = 4096;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Case {
    args: Vec<String>,
    report: std::path::PathBuf,
    json: bool,
    #[serde(default)]
    unwind_probe: bool,
    #[serde(default)]
    expected_exit: u8,
}

#[derive(Debug, Default)]
struct Output {
    bytes: usize,
    lines: usize,
    unclassified: usize,
    // First MessageEnd and AgentEnd only. Observed after writing, not exact
    // producer boundaries. Fixed storage, including for huge final messages.
    observed: [Option<CounterSnapshot>; 2],
}

// The parser sees at most PREFIX bytes. Capturing the top-level tag before
// returning lets a truncated large record be classified without joining it.
// A nested `type` is never mistaken for the outer event. Failure before the
// tag (including a large earlier field) leaves the line unclassified.
fn event_kind(prefix: &[u8]) -> Option<usize> {
    struct Tag<'a>(&'a mut Option<usize>);
    impl<'de> serde::de::Visitor<'de> for Tag<'_> {
        type Value = ();
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("an event object")
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
            while let Some(key) = map.next_key::<&str>()? {
                if key == "type" {
                    *self.0 = match map.next_value::<&str>()? {
                        "message_end" => Some(0),
                        "agent_end" => Some(1),
                        _ => Some(2),
                    };
                    return Ok(());
                }
                map.next_value::<serde::de::IgnoredAny>()?;
            }
            Ok(())
        }
    }
    let mut kind = None;
    let mut decoder = serde_json::Deserializer::from_slice(prefix);
    // end_map may refuse the unconsumed remainder; the tag observation is
    // already taken. The producer's serializer, not this reader, owns validity.
    let _ = serde::Deserializer::deserialize_map(&mut decoder, Tag(&mut kind));
    kind
}

fn drain(mut file: impl Read, json: bool) -> io::Result<Output> {
    let mut output = Output::default();
    let mut chunk = [0; 8192];
    let mut prefix = [0; PREFIX];
    let mut used = 0;
    let mut line_bytes = 0;
    loop {
        let n = file.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        output.bytes += n;
        for &byte in &chunk[..n] {
            if byte == b'\n' {
                output.lines += 1;
                if json {
                    match event_kind(&prefix[..used]) {
                        Some(index @ 0..=1) if output.observed[index].is_none() => {
                            output.observed[index] = Some(counters());
                        }
                        Some(_) => {}
                        None => output.unclassified += 1,
                    }
                }
                used = 0;
                line_bytes = 0;
            } else {
                line_bytes += 1;
                if used < PREFIX {
                    prefix[used] = byte;
                    used += 1;
                }
            }
        }
    }
    if line_bytes != 0 {
        output.lines += 1;
        if json {
            output.unclassified += 1;
        }
    }
    Ok(output)
}

struct Redirect {
    stdout: OwnedFd,
    stderr: OwnedFd,
    readers: Vec<JoinHandle<io::Result<Output>>>,
    restored: bool,
}

impl Redirect {
    fn start(json: bool) -> io::Result<Self> {
        io::stdout().flush()?;
        io::stderr().flush()?;
        let mut guard = Self {
            stdout: rustix::io::dup(io::stdout())?,
            stderr: rustix::io::dup(io::stderr())?,
            readers: Vec::with_capacity(2),
            restored: false,
        };
        for is_stdout in [true, false] {
            let (read, write) = rustix::pipe::pipe()?;
            let (ready, started) = std::sync::mpsc::channel();
            guard.readers.push(thread::spawn(move || {
                let _ = ready.send(());
                drain(File::from(read), json && is_stdout)
            }));
            if is_stdout {
                rustix::stdio::dup2_stdout(&write)?;
            } else {
                rustix::stdio::dup2_stderr(&write)?;
            }
            started
                .recv()
                .map_err(|_| io::Error::other("output reader did not start"))?;
        }
        Ok(guard)
    }

    fn restore(&mut self) -> io::Result<()> {
        if self.restored {
            return Ok(());
        }
        // Attempt both restores even when a flush/restore fails. Do not join a
        // reader whose write descriptor may still be open after such an error.
        let flush_out = io::stdout().flush();
        let flush_err = io::stderr().flush();
        let out = rustix::stdio::dup2_stdout(&self.stdout);
        let err = rustix::stdio::dup2_stderr(&self.stderr);
        self.restored = out.is_ok() && err.is_ok();
        out?;
        err?;
        flush_out?;
        flush_err
    }

    fn finish(mut self) -> io::Result<Vec<Output>> {
        self.restore()?;
        self.readers
            .drain(..)
            .map(|reader| {
                reader
                    .join()
                    .map_err(|_| io::Error::other("output reader panicked"))?
            })
            .collect()
    }
}

impl Drop for Redirect {
    fn drop(&mut self) {
        if let Err(error) = self.restore() {
            // A diagnostic, not a second panic during unwinding. Never wait on
            // a pipe whose writer could not be restored/closed.
            if let Ok(fd) = rustix::io::dup(&self.stderr) {
                let _ = writeln!(File::from(fd), "output restore: {error}");
            }
        }
        if self.restored {
            for reader in self.readers.drain(..) {
                let _ = reader.join();
            }
        }
    }
}

fn snapshot(value: CounterSnapshot) -> serde_json::Value {
    serde_json::json!({"live":value.live_bytes,"peak":value.peak_bytes,
        "total":value.total_bytes,"calls":value.calls})
}

fn child(path: &Path) {
    let case: Case = serde_json::from_reader(File::open(path).unwrap()).unwrap();
    if case.unwind_probe {
        assert!(std::panic::catch_unwind(|| {
            let _redirect = Redirect::start(false).unwrap();
            println!("inside redirected panic");
            panic!("intentional restoration probe");
        })
        .is_err());
        println!("stdout restored after panic");
        eprintln!("stderr restored after panic");
        return;
    }
    let super::Parsed::Run(opts) = super::parse_args(&case.args) else {
        panic!("fixture must parse as a run")
    };
    drop(case.args);
    sawyer_tools::malloc::fix_mmap_threshold();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let redirect = Redirect::start(case.json).unwrap();
    let ((exit, before, after), stats) = measure(|| {
        let before = counters();
        let exit = runtime.block_on(super::run(*opts, None));
        let after = counters();
        (exit, before, after)
    });
    let output = redirect.finish().unwrap();
    let report = serde_json::json!({
        "quantity":"whole run(opts) peak and live after return; output snapshots are diagnosis only",
        "success":exit == ExitCode::SUCCESS,
        "before":snapshot(before),"after_return":snapshot(after),
        "peak_above_start":stats.peak_bytes,"retained_above_start":stats.retained_bytes,
        "allocated":stats.total_bytes,"calls":stats.calls,
        "output":output.iter().map(|o|serde_json::json!({"bytes":o.bytes,"lines":o.lines,
            "unclassified":o.unclassified,"message_end_observed":o.observed[0].map(snapshot),
            "agent_end_observed":o.observed[1].map(snapshot)})).collect::<Vec<_>>()
    });
    std::fs::write(case.report, serde_json::to_vec_pretty(&report).unwrap()).unwrap();
    assert_eq!(exit, ExitCode::from(case.expected_exit));
}

fn spawn_case(home: &Path, case: &Case) -> std::process::Output {
    let fixture = home.join("case.json");
    std::fs::write(&fixture, serde_json::to_vec(case).unwrap()).unwrap();
    Command::new(std::env::current_exe().unwrap())
        .args([EXACT, "--exact", "--nocapture", "--test-threads=1"])
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("SAWYER_CONFIG_DIR", home.join("config"))
        .env(CHILD, fixture)
        .current_dir(home)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

#[path = "headless_measurement_server.rs"]
mod server;

#[test]
fn real_caller_measurement() {
    if let Some(path) = std::env::var_os(CHILD) {
        child(Path::new(&path));
        return;
    }
    let server = server::Server::start();
    for mode in ["print", "json"] {
        let home = tempfile::tempdir().unwrap();
        let report = home.path().join("report.json");
        let args = [
            "--model-catalog-url",
            &format!("{}/agent/model-catalog", server.url()),
            "--mode",
            mode,
            "--no-session",
            "--no-tools",
            "--no-skills",
            "--no-context-files",
            "--system-prompt",
            "SYNTHETIC SYSTEM",
            "--thinking",
            "off",
            "SYNTHETIC INPUT",
        ]
        .map(str::to_owned)
        .to_vec();
        let output = spawn_case(
            home.path(),
            &Case {
                args,
                report: report.clone(),
                json: mode == "json",
                unwind_probe: false,
                expected_exit: 0,
            },
        );
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let row: serde_json::Value = serde_json::from_reader(File::open(report).unwrap()).unwrap();
        assert_eq!(row["success"], true);
        assert!(row["peak_above_start"].as_u64().unwrap() > 0);
        if mode == "json" {
            assert_eq!(row["output"][0]["unclassified"], 0);
            assert!(row["output"][0]["agent_end_observed"].is_object());
        }
    }
    assert_eq!(server.calls(), 2);
}

#[test]
fn redirect_restores_both_descriptors_on_unwind() {
    let home = tempfile::tempdir().unwrap();
    let output = spawn_case(
        home.path(),
        &Case {
            args: vec![],
            report: home.path().join("unused"),
            json: false,
            unwind_probe: true,
            expected_exit: 0,
        },
    );
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("stdout restored after panic"));
    assert!(String::from_utf8_lossy(&output.stderr).contains("stderr restored after panic"));
    assert!(!String::from_utf8_lossy(&output.stdout).contains("inside redirected panic"));
}

#[test]
fn bounded_prefix_reads_only_the_outer_tag() {
    assert_eq!(event_kind(br#"{"type":"agent_end","messages":["#), Some(1));
    assert_eq!(
        event_kind(br#"{"other":{"type":"agent_end"},"type":"message_end","message":{}}"#),
        Some(0)
    );
    assert_eq!(event_kind(br#"{"other":{"type":"agent_end"}}"#), None);
    assert_eq!(event_kind(br#"{"other":"unterminated"#), None);
    let serialized =
        serde_json::to_vec(&sawyer_agent::AgentEvent::AgentEnd { messages: vec![] }).unwrap();
    assert_eq!(event_kind(&serialized), Some(1));
}

proptest::proptest! {
    #[test]
    fn prop_bounded_tag_matches_the_serialized_outer_kind(
        text in ".{0,8192}", tag_first in proptest::bool::ANY,
        message in proptest::bool::ANY,
    ) {
        let tag = if message { "message_end" } else { "agent_end" };
        let text = serde_json::to_string(&text).unwrap();
        let before = format!("{{\"nested\":{{\"type\":\"agent_end\",\"text\":{text}}},");
        let wire = if tag_first {
            format!("{{\"type\":\"{tag}\",\"text\":{text}}}")
        } else {
            format!("{before}\"type\":\"{tag}\"}}")
        };
        let prefix = &wire.as_bytes()[..wire.len().min(PREFIX)];
        let found = event_kind(prefix);
        let expected = usize::from(!message);
        proptest::prop_assert!(found.is_none() || found == Some(expected));
        if tag_first || wire.len() <= PREFIX {
            proptest::prop_assert_eq!(found, Some(expected));
        }
    }
}

#[test]
fn large_output_is_drained_without_joining_the_line() {
    // This generator holds the input outside the reader; drain has only its
    // fixed chunk/prefix and two observations regardless of the line length.
    let mut bytes = br#"{"type":"agent_end","messages":[""#.to_vec();
    bytes.resize(1024 * 1024, b'x');
    bytes.extend_from_slice(b"\"]}\n");
    let length = bytes.len();
    let output = drain(std::io::Cursor::new(bytes), true).unwrap();
    assert_eq!(output.bytes, length);
    assert_eq!(output.lines, 1);
    assert_eq!(output.unclassified, 0);
    assert!(output.observed[1].is_some());
}

/// Keep the counting window in its own process, away from other CLI tests.
#[test]
fn held_json_listing_allocates_only_the_control_index() {
    const CHILD: &str = "SAWYER_MEASURE_HELD_LISTING_CHILD";
    const EXACT: &str =
        "platform_headless_measurement::held_json_listing_allocates_only_the_control_index";
    if std::env::var_os(CHILD).is_none() {
        let output = Command::new(std::env::current_exe().unwrap())
            .args([EXACT, "--exact", "--test-threads=1", "--nocapture"])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed; 0 failed"));
        return;
    }
    use sawyer_agent::composition::{Composition, HeldAction};
    let mut fixture: serde_json::Value =
        serde_json::from_str(include_str!("../tests/fixtures/held_inputs.json")).unwrap();
    let steer = fixture["controls"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|c| c["id"] == "steer")
        .unwrap();
    steer["kind"]["Steer"]["content"][0]["Text"] = "x".repeat(1 << 20).into();
    let (session, _) = futures::executor::block_on(Composition::ephemeral(
        serde_json::from_value(fixture).unwrap(),
        Default::default(),
        "local".into(),
    ))
    .unwrap();
    // Preflight first locks the new composition gate. On macOS std::sync::Mutex
    // allocates its pthread mutex on first lock and keeps it until drop.
    let cold_mutex = std::sync::Mutex::new(());
    let (_, first_lock) = measure_thread(|| drop(cold_mutex.lock().unwrap()));
    for expected_retained in [first_lock.retained_bytes, 0] {
        let (_, stats) = measure_thread(|| {
            let refusal = session.preflight_held(HeldAction::Refuse).unwrap().unwrap();
            crate::held_output::write_json(&mut io::sink(), &refusal).unwrap();
        });
        assert!(stats.peak_bytes <= 8192, "peak {} B", stats.peak_bytes);
        assert_eq!(stats.retained_bytes, expected_retained, "{stats:?}");
    }
}
