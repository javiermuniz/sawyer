//! `sawyer --help` and `sawyer -h` print the usage and exit 0 with no side
//! effect: no daemon call, no settings read, and no session file.
//!
//! `HOME` points at an empty temp folder, and `SAWYER_MODEL_CATALOG_URL` at a port
//! where nothing listens. A run that starts a session writes under `HOME`.

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[test]
fn platform_help_flags_print_the_usage() {
    for flag in ["--help", "-h"] {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).expect("make home");
        let mut child = Command::new(env!("CARGO_BIN_EXE_sawyer"))
            .arg(flag)
            .current_dir(tmp.path())
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("SAWYER_MODEL_CATALOG_URL", "http://127.0.0.1:2297")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start sawyer");
        let start = Instant::now();
        while child.try_wait().expect("wait").is_none() {
            if start.elapsed() > Duration::from_secs(30) {
                let _ = child.kill();
                panic!("sawyer {flag} did not exit");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let output = child.wait_with_output().expect("output");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success(), "sawyer {flag}: {output:?}");
        assert!(stdout.starts_with("sawyer — "), "sawyer {flag}: {stdout}");
        assert!(stdout.contains("--model-catalog-url"));
        assert!(stdout.contains("SAWYER_MODEL_CATALOG_URL"));
        assert!(stdout.contains("sawyer [OPTIONS] [--] [@FILE...] [PROMPT]"));
        assert!(
            stdout.contains("End option parsing; all remaining arguments are literal prompt text")
        );
        assert!(stdout
            .contains("Use -- before a prompt that starts with a dash: sawyer -- \"- item\"."));
        assert!(!stdout.contains("--url <URL>"), "sawyer {flag}: {stdout}");
        assert!(output.stderr.is_empty(), "sawyer {flag}: {output:?}");
        let entries = std::fs::read_dir(&home).expect("read home").count();
        assert_eq!(entries, 0, "sawyer {flag} wrote to home");
    }
}
