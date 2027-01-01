use std::path::Path;
use std::process::{Command, Output, Stdio};

fn run(dir: &Path, args: &[&str], extra: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_sawyer"));
    cmd.current_dir(dir)
        .env_clear()
        .env("SAWYER_CONFIG_DIR", dir.join("user"))
        .env("HOME", dir)
        .stdin(Stdio::null())
        .args(args);
    for name in ["PATH", "SystemRoot", "TMP", "TEMP"] {
        if let Some(value) = std::env::var_os(name) {
            cmd.env(name, value);
        }
    }
    for (k, v) in extra {
        cmd.env(k, v);
    }
    let output = cmd.output().expect("run Sawyer under a clean environment");
    for bytes in [&output.stdout, &output.stderr] {
        assert!(!String::from_utf8_lossy(bytes).contains("synthetic-private-value"));
    }
    output
}
#[test]
fn platform_offline_diagnostics_do_not_send_prompts_or_modify_accounts() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let missing = run(dir, &["doctor"], &[]);
    assert_eq!(missing.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&missing.stderr).contains("sawyer login"));
    for cmd in ["login", "auth", "logout", "doctor"] {
        let help = run(dir, &[cmd, "--help"], &[]);
        assert!(help.status.success(), "{help:?}");
        assert!(String::from_utf8_lossy(&help.stdout).contains("sawyer doctor"));
    }
    assert!(!dir.join("user").exists());
    let key = [("OPENROUTER_API_KEY", "synthetic-private-value")];
    assert!(run(dir, &["login", "openrouter", "work", "--env"], &key)
        .status
        .success());
    let index = dir.join("user/accounts/accounts.json");
    let before = std::fs::read(&index).unwrap();
    let no_key = run(dir, &["doctor"], &[]);
    assert_eq!(no_key.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&no_key.stderr).contains("missing or empty"));
    let ready = run(dir, &["doctor"], &key);
    assert!(ready.status.success(), "{ready:?}");
    assert!(ready.stdout.is_empty());
    assert!(String::from_utf8_lossy(&ready.stderr).contains("OpenRouter API credits"));
    let profile = dir.join("user/settings.json");
    std::fs::write(&profile, r#"{"providerProfile":{"api":"openai-completions","baseUrl":"http://127.0.0.1:1","model":"synthetic-private-value","contextWindow":8192,"maxTokens":512}}"#).unwrap();
    let direct = run(dir, &["doctor"], &[]);
    assert!(direct.status.success(), "{direct:?}");
    let report = String::from_utf8_lossy(&direct.stderr);
    assert!(report.contains("providerProfile") && !report.contains("127.0.0.1"));
    assert!(!report.contains("OpenRouter"));
    for cmd in ["update", "uninstall"] {
        let blocked = run(dir, &[cmd], &[]);
        assert_eq!(blocked.status.code(), Some(2));
        assert!(blocked.stdout.is_empty());
        assert!(String::from_utf8_lossy(&blocked.stderr).contains("No files changed"));
    }
    let managed = run(dir, &["doctor"], &[("SAWYER_STATE_OSC", "1")]);
    assert_eq!(managed.status.code(), Some(2));
    assert!(!String::from_utf8_lossy(&managed.stderr).contains("providerProfile"));
    std::fs::write(&profile, "{synthetic-private-value").unwrap();
    assert_eq!(run(dir, &["doctor"], &[]).status.code(), Some(2));
    assert_eq!(std::fs::read(index).unwrap(), before);
    assert!(!dir.join("user/sessions").exists());
}

#[test]
fn platform_named_accounts_never_store_environment_values_or_overrule_host_or_profile() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    for (kind, name, key) in [
        ("openrouter", "one", "OPENROUTER_API_KEY"),
        ("openai", "two", "OPENAI_API_KEY"),
        ("xai", "three", "XAI_API_KEY"),
    ] {
        let login = run(
            dir,
            &["login", kind, name, "--env"],
            &[(key, "synthetic-private-value")],
        );
        assert!(login.status.success(), "{login:?}");
        assert!(login.stdout.is_empty());
    }
    let index = dir.join("user/accounts/accounts.json");
    let data = std::fs::read_to_string(&index).unwrap();
    assert!(!data.contains("synthetic-private-value"));
    assert!(run(dir, &["auth", "use", "one"], &[]).status.success());
    let status = run(dir, &["auth", "status"], &[]);
    assert!(String::from_utf8_lossy(&status.stderr).contains("* one"));
    let bad = run(dir, &["--api", "anthropic-messages", "--list-models"], &[]);
    assert_eq!(bad.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&bad.stderr).contains("protocol"));
    let missing = run(dir, &["--json", "ping"], &[]);
    assert_eq!(missing.status.code(), Some(2));
    assert!(missing.stdout.is_empty());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("OPENROUTER_API_KEY"));
    let host = run(
        dir,
        &["--list-models"],
        &[("SAWYER_MODEL_CATALOG_URL", "invalid")],
    );
    assert!(String::from_utf8_lossy(&host.stderr).contains("catalog URL"));
    let explicit = run(dir, &["--direct-provider", "--list-models"], &[]);
    assert!(String::from_utf8_lossy(&explicit.stderr).contains("requires providerProfile"));
    std::fs::write(dir.join("user/settings.json"),r#"{"providerProfile":{"api":"openai-responses","model":"local","baseUrl":"http://127.0.0.1:1234","contextWindow":23,"maxTokens":1}}"#).unwrap();
    assert!(String::from_utf8_lossy(&run(dir, &["--list-models"], &[]).stdout).contains("local"));
    assert!(run(dir, &["logout", "one"], &[]).status.success());
    let status = run(dir, &["auth", "status"], &[]);
    let text = String::from_utf8_lossy(&status.stderr);
    assert!(text.contains("two"));
    assert!(!text.contains("one"));
}
#[cfg(target_os = "linux")]
#[test]
fn platform_first_use_and_second_launch() {
    let status = Command::new("python3")
        .args(["-I", "-B"])
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/support/standalone_login.py"
        ))
        .arg(env!("CARGO_BIN_EXE_sawyer"))
        .status()
        .expect("drive a Linux PTY");
    assert!(status.success());
}
#[test]
fn platform_browser_login_requires_an_explicit_standalone_terminal() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    for args in [
        &["login", "openrouter", "--browser"][..],
        &["login"],
        &["login", "chatgpt"],
        &["login", "grok"],
        &["login", "anthropic"],
        &["login", "xai"],
        &["login", "openrouter", "--remote"],
        &["login", "chatgpt", "test", "--remote"],
        &["login", "grok", "test", "--remote"],
    ] {
        let output = run(dir, args, &[]);
        assert!(output.stdout.is_empty());
        assert_eq!(output.status.code(), Some(2));
        assert!(String::from_utf8_lossy(&output.stderr).contains("terminal"));
    }
    for args in [
        &["login", "--remote"][..],
        &["login", "anthropic", "--remote"],
        &["login", "xai", "--remote"],
        &["login", "openrouter", "--env", "--remote"],
        &["login", "openrouter", "--remote", "--browser"],
    ] {
        let out = run(dir, args, &[]);
        assert_eq!(out.status.code(), Some(2));
        assert!(String::from_utf8_lossy(&out.stderr).contains("Use `sawyer login"));
        assert!(out.stdout.is_empty());
    }
    let hosted = run(
        dir,
        &["login", "openrouter", "--env"],
        &[
            ("SAWYER_MCP_TOKEN_ENV", "HOST"),
            ("OPENROUTER_API_KEY", "synthetic-private-value"),
        ],
    );
    assert_eq!(hosted.status.code(), Some(2));
    assert!(!dir.join("user/accounts").exists());
}
