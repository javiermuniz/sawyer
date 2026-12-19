//! Real argv-to-provider boundary, with an isolated home and a fake model.
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Command, Stdio};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use std::time::{Duration, Instant};

fn request(stream: &mut TcpStream) -> (String, Vec<u8>) {
    stream.set_nonblocking(false).expect("blocking HTTP reader");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("set fake request timeout");
    let mut bytes = Vec::new();
    let end = loop {
        let mut buf = [0; 4096];
        let n = stream.read(&mut buf).expect("read fake request header");
        assert_ne!(n, 0, "incomplete request header");
        bytes.extend_from_slice(&buf[..n]);
        if let Some(i) = bytes.windows(4).position(|x| x == b"\r\n\r\n") {
            break i + 4;
        }
    };
    let header = String::from_utf8(bytes[..end].to_vec()).expect("UTF-8 request header");
    let len: usize = header
        .lines()
        .find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse().expect("integer content length"))
        })
        .unwrap_or(0);
    while bytes.len() < end + len {
        let mut buf = [0; 4096];
        let n = stream.read(&mut buf).expect("read fake request body");
        assert_ne!(n, 0, "incomplete request body");
        bytes.extend_from_slice(&buf[..n]);
    }
    (
        header
            .lines()
            .next()
            .expect("request line")
            .split_whitespace()
            .nth(1)
            .expect("request target")
            .into(),
        bytes[end..end + len].to_vec(),
    )
}

struct FakeModel {
    address: std::net::SocketAddr,
    stop: Arc<AtomicBool>,
    requests: Arc<Mutex<Vec<serde_json::Value>>>,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl FakeModel {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind fake model");
        let address = listener.local_addr().expect("fake model address");
        listener
            .set_nonblocking(true)
            .expect("nonblocking fake listener");
        let stop = Arc::new(AtomicBool::new(false));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stopped = stop.clone();
        let captured = requests.clone();
        let thread = std::thread::spawn(move || {
            while !stopped.load(Ordering::SeqCst) {
                let (mut stream, _) = match listener.accept() {
                    Ok(s) => s,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(2));
                        continue;
                    }
                    Err(e) => panic!("accept: {e}"),
                };
                let (path, body) = request(&mut stream);
                let (content, reply) = match path.as_str() {
                    "/agent/model-catalog" => (
                        "application/json",
                        r#"{"version":1,"models":[{"id":"fixture","name":"fixture","api":"openai-completions","provider":"openai","baseUrl":"http://unreachable.invalid","reasoning":false,"input":["text"],"cost":{"input":0,"output":0,"cacheRead":0,"cacheWrite":0},"contextWindow":100000,"maxTokens":8192,"compat":{"sendSessionIdHeader":true,"sendSessionAffinityHeaders":true}}]}"#,
                    ),
                    "/v1/chat/completions" | "/chat/completions" => {
                        captured
                            .lock()
                            .expect("lock captured requests")
                            .push(serde_json::from_slice(&body).expect("decode model request"));
                        ("text/event-stream", "data: {\"id\":\"fixture\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"ok\"},\"finish_reason\":null}]}\n\ndata: {\"id\":\"fixture\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n")
                    }
                    other => panic!("unexpected request {other}"),
                };
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: {content}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",reply.len()).expect("send fake model response");
            }
        });
        Self {
            address,
            stop,
            requests,
            thread: Some(thread),
        }
    }
}
impl Drop for FakeModel {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let result = self.thread.take().expect("join handle exists").join();
        if !std::thread::panicking() {
            result.expect("fake model thread");
        }
    }
}

fn headless_command(fake: &FakeModel, root: &std::path::Path, mode: &str) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_sawyer"));
    cmd.env_clear()
        .env("HOME", root)
        .env("USERPROFILE", root)
        .env("SAWYER_CONFIG_DIR", root.join("config"));
    for key in ["PATH", "SystemRoot"] {
        if let Some(value) = std::env::var_os(key) {
            cmd.env(key, value);
        }
    }
    cmd.current_dir(root)
        .args([
            "--model-catalog-url",
            &format!("http://{}/agent/model-catalog", fake.address),
            "--no-tools",
            "--no-context-files",
            "--no-skills",
            "--thinking",
            "off",
            "--mode",
            mode,
            "--session-dir",
        ])
        .arg(root.join("sessions"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd
}

fn bounded_output(cmd: &mut Command, stdin: Option<&[u8]>) -> std::process::Output {
    if stdin.is_some() {
        cmd.stdin(Stdio::piped());
    }
    let mut child = cmd.spawn().expect("start headless fixture");
    if let Some(input) = stdin {
        child
            .stdin
            .take()
            .expect("piped fixture stdin")
            .write_all(input)
            .expect("write fixture stdin");
    }
    let start = Instant::now();
    while child.try_wait().expect("poll headless fixture").is_none() {
        if start.elapsed() > Duration::from_secs(20) {
            let _ = child.kill();
            let _ = child.wait();
            panic!("headless fixture timed out");
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    child
        .wait_with_output()
        .expect("collect headless fixture output")
}

fn assert_input_error(stderr: &[u8], root: &std::path::Path, missing_file: bool) {
    let text = std::str::from_utf8(stderr).expect("UTF-8 input error");
    if missing_file {
        let path = text
            .strip_prefix("sawyer: file not found: ")
            .and_then(|line| line.strip_suffix('\n'))
            .expect("exact file-error prefix and trailing newline");
        assert!(!path.contains(['\n', '\r']), "one error line");
        let path = std::path::Path::new(path);
        assert_eq!(
            path.file_name(),
            Some(std::ffi::OsStr::new("missing-file.txt"))
        );
        // getcwd may resolve /var to /private/var on macOS. Compare the
        // existing parents, not a spelling that also gains \\?\ on Windows.
        assert_eq!(
            path.parent()
                .expect("error path parent")
                .canonicalize()
                .expect("canonical error parent"),
            root.canonicalize().expect("canonical fixture root")
        );
    } else {
        assert_eq!(text, "sawyer: no prompt provided. Pass a prompt, @file, or pipe one on stdin.\nRun `sawyer --help`.\n");
    }
}

#[test]
fn platform_headless_missing_prompt_refuses_before_session_selection() {
    let fake = FakeModel::start();
    for mode in ["print", "json"] {
        for missing_file in [false, true] {
            for selection in [
                "fresh",
                "ephemeral",
                "exact",
                "exact-ephemeral",
                "continue",
                "explicit",
                "bad-model",
                "bad-session",
            ] {
                let tmp = tempfile::tempdir().unwrap();
                let kept = tmp.path().join("kept.jsonl");
                let bytes = b"{\"type\":\"session\",\"version\":3,\"id\":\"kept\",\"timestamp\":\"2026-11-19T00:00:00Z\",\"cwd\":\"fixture\"}\n";
                std::fs::write(&kept, bytes).unwrap();
                let mut cmd = headless_command(&fake, tmp.path(), mode);
                match selection {
                    "ephemeral" => {
                        cmd.arg("--no-session");
                    }
                    "exact" => {
                        cmd.args(["--resume", "exact-missing-prompt"]);
                    }
                    "exact-ephemeral" => {
                        cmd.args(["--resume", "exact-missing-prompt", "--no-session"]);
                    }
                    "continue" => {
                        cmd.arg("--continue");
                    }
                    "explicit" => {
                        cmd.arg("--session").arg(&kept);
                    }
                    "bad-model" => {
                        cmd.args(["--model", "missing-model"]);
                    }
                    "bad-session" => {
                        cmd.args(["--session", "missing-session"]);
                    }
                    "fresh" => {}
                    _ => unreachable!(),
                }
                if missing_file {
                    cmd.arg("@missing-file.txt");
                }
                let output = bounded_output(&mut cmd, None);
                assert_eq!(
                    output.status.code(),
                    Some(2),
                    "{mode}/{selection}/{missing_file}: {output:?}"
                );
                assert!(
                    !tmp.path().join("sessions").exists(),
                    "{mode}/{selection}: missing input created session storage"
                );
                assert_eq!(std::fs::read(&kept).unwrap(), bytes);
                assert!(output.stdout.is_empty());
                assert_input_error(&output.stderr, tmp.path(), missing_file);
            }
        }
        let tmp = tempfile::tempdir().unwrap();
        let output = bounded_output(
            &mut headless_command(&fake, tmp.path(), mode),
            Some(b" \t\n"),
        );
        assert_eq!(output.status.code(), Some(2));
        assert_input_error(&output.stderr, tmp.path(), false);
        assert!(output.stdout.is_empty());
        assert!(!tmp.path().join("sessions").exists());
    }
    assert!(fake.requests.lock().unwrap().is_empty());
}

fn directory_bytes(
    root: &std::path::Path,
) -> std::collections::BTreeMap<std::path::PathBuf, Option<Vec<u8>>> {
    fn walk(
        root: &std::path::Path,
        path: &std::path::Path,
        out: &mut std::collections::BTreeMap<std::path::PathBuf, Option<Vec<u8>>>,
    ) {
        for entry in std::fs::read_dir(path).expect("list fixture session directory") {
            let entry = entry.expect("read fixture directory entry");
            let path = entry.path();
            let bytes = if entry.file_type().expect("read fixture entry type").is_dir() {
                walk(root, &path, out);
                None
            } else {
                Some(std::fs::read(&path).expect("read fixture session bytes"))
            };
            out.insert(
                path.strip_prefix(root)
                    .expect("entry stays within fixture root")
                    .into(),
                bytes,
            );
        }
    }
    let mut out = std::collections::BTreeMap::new();
    walk(root, root, &mut out);
    out
}

#[test]
fn platform_headless_invalid_input_preserves_existing_session_directory_and_bytes() {
    let fake = FakeModel::start();
    for mode in ["print", "json"] {
        let tmp = tempfile::tempdir().unwrap();
        let mut seed = headless_command(&fake, tmp.path(), mode);
        seed.args(["--resume", "existing-id", "SEED INPUT"]);
        assert!(bounded_output(&mut seed, None).status.success());
        let root = tmp.path().join("sessions");
        let before = directory_bytes(&root);
        assert!(before.values().any(Option::is_some));
        let model_count = fake.requests.lock().unwrap().len();
        for selection in ["continue", "exact"] {
            for missing_file in [false, true] {
                let mut cmd = headless_command(&fake, tmp.path(), mode);
                if selection == "continue" {
                    cmd.arg("--continue");
                } else {
                    cmd.args(["--resume", "existing-id"]);
                }
                if missing_file {
                    cmd.arg("@missing-file.txt");
                }
                let output = bounded_output(&mut cmd, None);
                assert_eq!(output.status.code(), Some(2));
                assert!(output.stdout.is_empty());
                assert_input_error(&output.stderr, tmp.path(), missing_file);
                assert_eq!(
                    directory_bytes(&root),
                    before,
                    "{mode}/{selection}/{missing_file}"
                );
                assert_eq!(fake.requests.lock().unwrap().len(), model_count);
            }
        }
    }
}

#[test]
fn platform_headless_prompt_sources_still_reach_the_provider() {
    let fake = FakeModel::start();
    for mode in ["print", "json"] {
        for source in ["argument", "stdin", "file", "image"] {
            let tmp = tempfile::tempdir().unwrap();
            let mut cmd = headless_command(&fake, tmp.path(), mode);
            cmd.arg("--no-session");
            let stdin = match source {
                "argument" => {
                    cmd.arg("ARGUMENT INPUT");
                    None
                }
                "stdin" => Some(b"STDIN INPUT".as_slice()),
                "file" => {
                    std::fs::write(tmp.path().join("input.txt"), "FILE INPUT").unwrap();
                    cmd.arg("@input.txt");
                    None
                }
                "image" => {
                    // Same MIME-only PNG fixture as input::process_mentions_attaches_images.
                    let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
                    png.extend_from_slice(&[0u8; 16]);
                    std::fs::write(tmp.path().join("input.png"), png).unwrap();
                    cmd.arg("@input.png");
                    None
                }
                _ => unreachable!(),
            };
            let before = fake.requests.lock().unwrap().len();
            let output = bounded_output(&mut cmd, stdin);
            assert!(output.status.success(), "{mode}/{source}: {output:?}");
            assert!(!tmp.path().join("sessions").exists());
            let requests = fake.requests.lock().unwrap();
            assert_eq!(requests.len(), before + 1);
            let last = requests.last().unwrap()["messages"]
                .as_array()
                .unwrap()
                .last()
                .unwrap();
            assert_eq!(last["role"], "user");
            let text = last["content"].to_string();
            assert!(
                text.contains(match source {
                    "argument" => "ARGUMENT INPUT",
                    "stdin" => "STDIN INPUT",
                    "file" => "FILE INPUT",
                    "image" => "data:image/png;base64,",
                    _ => unreachable!(),
                }),
                "{mode}/{source}: {last}"
            );
        }
    }
}

#[test]
fn platform_binary_policy_reaches_default_prompt_but_not_custom_body() {
    let fake = FakeModel::start();
    let tmp = tempfile::tempdir().unwrap();
    let config = tmp.path().join("config");
    std::fs::create_dir(&config).unwrap();
    std::fs::write(config.join("settings.json"), r#"{"expertise":"expert"}"#).unwrap();
    let policy = "SYNTHETIC POLICY {style} {env_block}\n\"literal\" 🦀\\";
    for custom in [false, true] {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_sawyer"));
        cmd.env_clear()
            .env("HOME", tmp.path())
            .env("USERPROFILE", tmp.path())
            .env("SAWYER_CONFIG_DIR", &config)
            .env("SAWYER_EXPERTISE", "beginner");
        for key in ["PATH", "SystemRoot"] {
            if let Some(value) = std::env::var_os(key) {
                cmd.env(key, value);
            }
        }
        cmd.current_dir(tmp.path()).args([
            "--model-catalog-url",
            &format!("http://{}/agent/model-catalog", fake.address),
            "--no-tools",
            "--no-session",
            "--no-context-files",
            "--no-skills",
            "--thinking",
            "off",
            "--system-policy",
            policy,
            "--append-system-prompt",
            "APPEND AFTER POLICY",
            "-p",
        ]);
        if custom {
            cmd.args(["--system-prompt", "CUSTOM BODY"]);
        }
        cmd.arg("FIXTURE INPUT")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().expect("start headless fixture");
        let start = Instant::now();
        while child.try_wait().expect("poll headless fixture").is_none() {
            if start.elapsed() > Duration::from_secs(20) {
                let _ = child.kill();
                let _ = child.wait();
                panic!("Sawyer did not finish");
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let output = child
            .wait_with_output()
            .expect("collect headless fixture output");
        assert!(output.status.success(), "{output:?}");
        let request = fake.requests.lock().unwrap().last().cloned().unwrap();
        let text = request["messages"][0]["content"].as_str().unwrap();
        assert_eq!(text.matches(policy).count(), usize::from(!custom));
        let authorization = "the routine steps necessary to complete them within scope";
        assert_eq!(text.contains(authorization), !custom);
        if custom {
            assert!(text.starts_with("CUSTOM BODY"));
            assert!(!text.contains("Authorization:"));
        } else {
            assert!(
                text.find("The user is a working developer.").unwrap()
                    < text.find(authorization).unwrap()
            );
            assert!(text.find(authorization).unwrap() < text.find(policy).unwrap());
            assert!(!text.contains("Operating level:"));
            assert!(text.find(policy).unwrap() < text.find("APPEND AFTER POLICY").unwrap());
        }
    }
    assert_eq!(fake.requests.lock().unwrap().len(), 2);
}
