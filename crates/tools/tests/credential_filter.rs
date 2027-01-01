use sawyer_tools::native_env::{enable_tool_env_filter, exclude_mcp_env, subprocess_command};
use sawyer_tools::{ExecOptions, ExecutionEnv, NativeEnv};

#[tokio::test]
async fn platform_tool_helpers_and_shell_overrides_exclude_credentials() {
    let keys = [
        "OPENAI_API_KEY",
        "OPENROUTER_API_KEY",
        "ANTHROPIC_API_KEY",
        "XAI_API_KEY",
        "FIXTURE_ACTIVE_KEY",
        "FIXTURE_HEADER_KEY",
    ];
    // The supervisor launches Sawyer before a run enables the filter.
    assert_eq!(subprocess_command("sawyer", None).get_envs().count(), 0);
    enable_tool_env_filter();
    let helper = subprocess_command("editor", None);
    for name in &keys[..4] {
        assert!(helper
            .get_envs()
            .any(|(key, value)| key == *name && value.is_none()));
    }
    exclude_mcp_env("FIXTURE_HEADER_KEY");
    let helper = subprocess_command("editor", Some("FIXTURE_ACTIVE_KEY"));
    let mut opts = ExecOptions::default();
    for name in keys {
        assert!(helper
            .get_envs()
            .any(|(key, value)| key == name && value.is_none()));
        opts.env.push((name.into(), "fixture-value".into()));
    }
    opts.env.push(("KEEP_ME".into(), "visible-marker".into()));
    let dir = tempfile::tempdir().unwrap();
    let env = NativeEnv::new(dir.path()).without_env(Some("FIXTURE_ACTIVE_KEY"));
    let mut command = String::from("echo KEEP_ME=");
    for name in std::iter::once("KEEP_ME").chain(keys) {
        if cfg!(windows) {
            command.push_str(&format!("%{name}%"));
        } else {
            command.push_str(&format!("\"${{{name}}}\""));
        }
    }
    let result = env.exec(&command, opts).await.unwrap();
    assert_eq!(result.exit_code, Some(0));
    assert!(result.stdout.contains("KEEP_ME=visible-marker"));
    assert!(!result.stdout.contains("fixture-value"));
}
