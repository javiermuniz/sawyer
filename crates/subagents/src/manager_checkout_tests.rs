#[cfg(unix)]
use super::*;

#[cfg(unix)]
#[tokio::test]
async fn platform_child_setup_error_after_checkout_releases_its_worktree() {
    use std::os::unix::fs::PermissionsExt;
    let provider = register_faux_provider(RegisterFauxProviderOptions::default());
    let repo = tempdir().unwrap();
    init_git_repo(repo.path());
    let mut manager = manager_in(provider.get_model().clone(), repo.path(), None, 4);
    let mut config = manager.registry.resolve("general-purpose").unwrap().clone();
    config.memory = Some(MemoryScope::User);
    manager.registry = AgentRegistry::new(true, vec![config]);
    let hooks = repo.path().join(".git/hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    manager.user_memory_base = hooks.join("memory");
    // At checkout the hook creates a file at the memory base path so the
    // post-checkout memory directory creation fails. Preparation must unwind.
    let hook = hooks.join("post-checkout");
    std::fs::write(
        &hook,
        "#!/bin/sh\nset -eu\ncd \"$(dirname \"$0\")\"\n: >memory\n",
    )
    .unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    let before = crate::worktree::inspect(repo.path(), &["worktree", "list", "--porcelain"]).await;
    let error = manager
        .spawn_and_wait(
            "general-purpose",
            "fixture",
            "go",
            SpawnParams {
                isolation: Some(IsolationMode::Worktree),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("Failed to create memory directory"),
        "{error}"
    );
    assert!(manager.records().is_empty());
    assert_eq!(provider.call_count(), 0);
    assert_eq!(
        crate::worktree::inspect(repo.path(), &["worktree", "list", "--porcelain"]).await,
        before
    );
    assert!(!branch_exists(repo.path(), "sawyer-agent-*").await);
    provider.unregister();
}
