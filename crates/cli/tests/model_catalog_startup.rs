//! Exercise catalog discovery at the binary boundary, including a pipe whose writer stays open.
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::process::Command;

struct Endpoint {
    address: std::net::SocketAddr,
    requests: Arc<Mutex<Vec<String>>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Endpoint {
    fn new(status: u16, body: &str) -> Self {
        let body = body.to_owned();
        Self::responding(move |_| (status, None, body.clone()))
    }

    fn responding(
        mut reply: impl FnMut(&str) -> (u16, Option<String>, String) + Send + 'static,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind local catalog");
        let address = listener.local_addr().expect("address of fixture listener");
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = requests.clone();
        let thread = std::thread::spawn(move || {
            for socket in listener.incoming() {
                let mut stream = socket.expect("accept catalog request");
                stream
                    .set_read_timeout(Some(Duration::from_secs(10)))
                    .expect("set catalog read timeout");
                let mut lines = BufReader::new(&stream).lines();
                let Some(first) = lines.next() else { break };
                let first = first.expect("read request line");
                let (status, location, body) = reply(&first);
                seen.lock()
                    .expect("lock recorded catalog requests")
                    .push(first);
                for line in lines {
                    if line.expect("read HTTP header").is_empty() {
                        break;
                    }
                }
                write!(stream, "HTTP/1.1 {status} Fixture\r\n").expect("write HTTP status");
                if let Some(location) = location {
                    write!(stream, "Location: {location}\r\n").expect("write redirect location");
                }
                write!(stream, "Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).expect("write HTTP body");
            }
        });
        Self {
            address,
            requests,
            thread: Some(thread),
        }
    }

    fn url(&self) -> String {
        format!("http://{}/relay/a%2Fb/agent/model-catalog", self.address)
    }
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        drop(TcpStream::connect(self.address).expect("wake catalog listener"));
        self.thread
            .take()
            .expect("catalog listener handle")
            .join()
            .expect("join catalog listener");
    }
}

fn command(home: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_sawyer"));
    cmd.env_clear();
    for key in ["PATH", "SystemRoot", "TMP", "TEMP"] {
        if let Some(value) = std::env::var_os(key) {
            cmd.env(key, value);
        }
    }
    cmd.env("HOME", home)
        .env("USERPROFILE", home)
        .env("SAWYER_CONFIG_DIR", home.join("config"))
        .current_dir(home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    cmd
}

async fn invoke(cmd: &mut Command) -> (i32, String, String) {
    let mut process = cmd.spawn().expect("start Sawyer");
    let _held_pipe = process.stdin.take().expect("hold input open");
    let out = tokio::time::timeout(Duration::from_secs(20), process.wait_with_output())
        .await
        .expect("catalog outcome must precede a blocking stdin read")
        .expect("wait for Sawyer");
    (
        out.status.code().expect("CLI exit status"),
        String::from_utf8(out.stdout).expect("UTF-8 stdout"),
        String::from_utf8(out.stderr).expect("UTF-8 stderr"),
    )
}

#[tokio::test]
async fn platform_catalog_errors_precede_reading_stdin_and_redact_url_credentials() {
    let home = tempfile::tempdir().unwrap();
    let legacy = Endpoint::new(200, "{}");
    let absent = (
        2,
        String::new(),
        "sawyer: no model source configured. Run `sawyer login` in a terminal, set providerProfile in your user settings or pass --model-catalog-url <url>.\n".to_owned(),
    );
    assert_eq!(
        invoke(command(home.path()).args(["--url", &legacy.url()])).await,
        (
            2,
            String::new(),
            "sawyer: unknown option: --url\nRun `sawyer --help`.\n".to_owned()
        )
    );
    assert_eq!(
        invoke(command(home.path()).env("TEST_DAEMON_URL", legacy.url())).await,
        absent
    );
    assert_eq!(
        invoke(command(home.path()).env("SAWYER_MODEL_CATALOG_URL", "")).await,
        absent
    );
    for url in [
        "invalid address",
        "file:///private/path",
        "ftp://private.example/",
    ] {
        let actual = invoke(command(home.path()).args(["--model-catalog-url", url])).await;
        assert_eq!(
            actual,
            (
                2,
                String::new(),
                "sawyer: invalid model catalog URL\n".into()
            )
        );
    }
    let config = home.path().join("config");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(
        config.join("settings.json"),
        serde_json::json!({"daemonUrl": legacy.url()}).to_string(),
    )
    .unwrap();
    assert_eq!(invoke(&mut command(home.path())).await, absent);
    assert_eq!(
        invoke(command(home.path()).env("SAWYER_STATE_OSC", "1")).await,
        (2, String::new(), "sawyer: no model source configured. Set providerProfile in your user settings or pass --model-catalog-url <url>.\n".to_owned())
    );
    assert!(legacy.requests.lock().unwrap().is_empty());

    for (status, body, expected) in [
        (401, "", "model catalog request returned HTTP 401."),
        (404, "", "model catalog request returned HTTP 404."),
        (503, "", "model catalog request returned HTTP 503."),
        (200, "{", "invalid model catalog"),
        (
            200,
            r#"{"version":2,"entries":[]}"#,
            "unsupported model catalog version: 2",
        ),
        (200, r#"{"version":1,"models":[]}"#, ""),
    ] {
        let source = Endpoint::new(status, body);
        let url = source.url();
        let credentialed =
            url.replace("http://", "http://user:fixture-secret@") + "?key=test#fragment";
        let expected = if expected.is_empty() {
            format!("the model catalog at {url} returned no models.")
        } else {
            expected.to_owned()
        };
        let actual = invoke(
            command(home.path())
                .arg("--json")
                .env("SAWYER_MODEL_CATALOG_URL", credentialed),
        )
        .await;
        assert_eq!(actual, (2, String::new(), format!("sawyer: {expected}\n")));
        assert_eq!(
            *source.requests.lock().unwrap(),
            ["GET /relay/a%2Fb/agent/model-catalog?key=test HTTP/1.1"]
        );
    }
    let unreachable = legacy.url();
    drop(legacy);
    let actual = invoke(command(home.path()).args(["--model-catalog-url", &unreachable])).await;
    assert_eq!(
        actual,
        (
            2,
            String::new(),
            format!("sawyer: could not reach the model catalog at {unreachable}.\n")
        )
    );
}

#[tokio::test]
async fn platform_catalog_path_refusal_precedes_network_access() {
    let home = tempfile::tempdir().unwrap();
    let endpoint = Endpoint::new(200, "{}");
    for mode in ["print", "json"] {
        for path in ["/models", "/agent/model-catalog/", "/agent/model%2Dcatalog"] {
            let url = format!("http://{}{path}", endpoint.address);
            let actual =
                invoke(command(home.path()).args(["--mode", mode, "--model-catalog-url", &url]))
                    .await;
            assert_eq!(
                actual,
                (
                    2,
                    String::new(),
                    "sawyer: the model catalog URL must end in /agent/model-catalog.\n".into()
                )
            );
        }
    }
    assert!(endpoint.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn platform_catalog_listing_uses_explicit_address_before_launcher_and_tool_settings() {
    let home = tempfile::tempdir().unwrap();
    let fixture: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/model_catalog.json")).unwrap();
    let catalog = &fixture["expected"];
    let source = Endpoint::new(200, &catalog.to_string());
    let unused = Endpoint::new(503, "");
    let config = home.path().join("config");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(
        config.join("settings.json"),
        serde_json::json!({"daemonUrl": unused.url()}).to_string(),
    )
    .unwrap();
    let actual = invoke(
        command(home.path())
            .env("SAWYER_MODEL_CATALOG_URL", unused.url())
            .args(["--model-catalog-url", &source.url(), "--list-models"]),
    )
    .await;
    let expected = catalog["models"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| {
            format!(
                "{}\t{}\n",
                m["id"].as_str().unwrap(),
                m["name"].as_str().unwrap()
            )
        })
        .collect::<String>();
    assert_eq!(actual, (0, expected, String::new()));
    assert_eq!(
        *source.requests.lock().unwrap(),
        ["GET /relay/a%2Fb/agent/model-catalog HTTP/1.1"]
    );
    assert!(unused.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn platform_unknown_api_is_not_registered_for_a_new_run() {
    let home = tempfile::tempdir().unwrap();
    let mut fixture: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/model_catalog.json")).unwrap();
    let mut model = fixture["expected"]["models"][0].take();
    model["id"] = "legacy".into();
    model["api"] = "test-unknown".into();
    let body = serde_json::json!({"version":1,"models":[model]});
    let source = Endpoint::new(200, &body.to_string());
    let config = home.path().join("config");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(config.join("settings.json"), r#"{"branchBrief":false}"#).unwrap();
    let out = tokio::time::timeout(
        Duration::from_secs(20),
        command(home.path())
            .args([
                "--model-catalog-url",
                &source.url(),
                "--mode",
                "print",
                "--no-session",
                "--no-tools",
                "--no-skills",
                "--model",
                "legacy",
                "hello",
            ])
            .stdin(Stdio::null())
            .output(),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
    assert!(String::from_utf8(out.stderr)
        .unwrap()
        .lines()
        .any(|line| line == "sawyer: no API provider registered for api: test-unknown"));
    assert_eq!(
        *source.requests.lock().unwrap(),
        ["GET /relay/a%2Fb/agent/model-catalog HTTP/1.1"]
    );
}

#[tokio::test]
async fn platform_credentialed_catalog_follows_relative_redirects_up_to_ten_times() {
    let home = tempfile::tempdir().unwrap();
    let golden: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/model_catalog.json")).unwrap();
    let mut model = golden["expected"]["models"][0].clone();
    model["id"] = "selected".into();
    model["name"] = "Selected".into();
    let body = serde_json::json!({"version":1,"models":[model]}).to_string();
    for redirects in [1, 10, 11] {
        let mut count = 0;
        let catalog = body.clone();
        let endpoint = Endpoint::responding(move |_| {
            count += 1;
            if count <= redirects {
                (302, Some(format!("catalog-{count}")), String::new())
            } else {
                (200, None, catalog.clone())
            }
        });
        let configured = endpoint.url();
        let credentialed = configured.replacen("http://", "http://fixture:example@", 1);
        let actual = invoke(command(home.path()).args([
            "--model-catalog-url",
            &credentialed,
            "--list-models",
        ]))
        .await;
        let expected = if redirects <= 10 {
            (0, "selected\tSelected\n".to_owned(), String::new())
        } else {
            (
                2,
                String::new(),
                format!("sawyer: could not reach the model catalog at {configured}.\n"),
            )
        };
        assert_eq!(actual, expected);
        let mut requests = vec!["GET /relay/a%2Fb/agent/model-catalog HTTP/1.1".to_owned()];
        requests.extend(
            (1..=redirects.min(10)).map(|i| format!("GET /relay/a%2Fb/agent/catalog-{i} HTTP/1.1")),
        );
        assert_eq!(*endpoint.requests.lock().unwrap(), requests);
    }
}

#[tokio::test]
async fn platform_credentialed_catalog_redirect_without_location_reports_status() {
    let home = tempfile::tempdir().unwrap();
    let endpoint = Endpoint::new(302, "");
    let url = endpoint
        .url()
        .replacen("http://", "http://fixture:example@", 1);
    let result =
        invoke(command(home.path()).args(["--model-catalog-url", &url, "--list-models"])).await;
    assert_eq!(
        result,
        (
            2,
            String::new(),
            "sawyer: model catalog request returned HTTP 302.\n".into()
        )
    );
    assert_eq!(endpoint.requests.lock().unwrap().len(), 1);
}
