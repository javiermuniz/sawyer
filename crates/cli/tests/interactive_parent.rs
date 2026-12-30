//! The terminal uses a pseudo-terminal owned by the test process.
#[cfg(unix)]
#[test]
fn platform_startup_draft_waits_for_session_readiness() {
    let home = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let result = std::process::Command::new("python3")
        .arg("-B")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/support/startup_editor.py"
        ))
        .arg(env!("CARGO_BIN_EXE_sawyer"))
        .arg(home.path().canonicalize().unwrap())
        .output()
        .expect("run the startup PTY fixture");
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}

#[cfg(target_os = "linux")]
#[test]
fn platform_interactive_parent_reopens_through_json() {
    use sawyer_agent::{
        native_configuration::NativeRunSettings,
        native_session::{open, SessionMode},
    };
    let temp = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let cwd = temp.path().canonicalize().unwrap();
    for (id, count) in [
        ("pty-parent", 1),
        ("print-parent", 1),
        ("json-parent", 2),
        ("acp-parent", 2),
    ] {
        let session = futures::executor::block_on(open(
            &cwd.join("sessions"),
            &cwd,
            SessionMode::Resume(id.into()),
            &NativeRunSettings::new(4, 1).unwrap(),
        ))
        .unwrap();
        for index in 0..count {
            let child = format!("child-{index}");
            session
                .composition
                .register_background_child(&child)
                .unwrap();
            session
                .composition
                .deliver_background_children(&[&child], |_| format!("queued-{index}\x1b-report"))
                .unwrap();
        }
    }
    let result = std::process::Command::new("python3")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/support/interactive_parent.py"
        ))
        .arg(env!("CARGO_BIN_EXE_sawyer"))
        .arg(&cwd)
        .output()
        .expect("run the isolated pseudo-terminal");
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    for (id, pending) in [("acp-parent", 2), ("crash-parent", 0)] {
        let session = futures::executor::block_on(open(
            &cwd.join("sessions"),
            &cwd,
            SessionMode::Resume(id.into()),
            &NativeRunSettings::new(4, 1).unwrap(),
        ))
        .unwrap();
        let held = session.composition.held_listing().unwrap();
        assert_eq!(held.count(), 0);
        assert_eq!(held.pending_child_result_count(), pending);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn platform_held_input_dialog_runs_only_the_selected_action() {
    use sawyer_agent::{
        native_admission::RunControl,
        native_configuration::NativeRunSettings,
        native_session::{open, SessionMode},
    };
    use sawyer_ai::{UserContent, UserMessage};
    let temp = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let cwd = temp.path().canonicalize().unwrap();
    for id in ["send", "drop", "send-only"] {
        let parent = futures::executor::block_on(open(
            &cwd.join("sessions"),
            &cwd,
            SessionMode::Resume(id.into()),
            &NativeRunSettings::new(4, 1).unwrap(),
        ))
        .unwrap();
        let prompt = |s: &str| UserMessage {
            content: UserContent::Text(s.into()),
            timestamp: 1,
        };
        parent
            .composition
            .submit_idle_control(RunControl::FollowUp(prompt("held-first\u{1b}")))
            .unwrap();
        parent
            .composition
            .submit_idle_control(if id == "send-only" {
                RunControl::FollowUp(prompt("held-second"))
            } else {
                RunControl::Steer(prompt("held-second"))
            })
            .unwrap();
    }
    // The mail/retry image is a revision-one canonical snapshot of the
    // existing held_inputs.json. Its Retry came from a foreign kernel Retract.
    for (root, bytes) in [
        (
            "mixed-store",
            include_bytes!("fixtures/held/mail-retry.session").as_slice(),
        ),
        (
            "unknown-store",
            include_bytes!("fixtures/held/unknown-held.session").as_slice(),
        ),
    ] {
        let folder = cwd
            .join(root)
            .join(sawyer_runtime_session::location::cwd_segment(&cwd))
            .join(".runtime");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("composition.session"), bytes).unwrap();
    }
    let result = std::process::Command::new("python3")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/support/held_dialog.py"
        ))
        .arg(env!("CARGO_BIN_EXE_sawyer"))
        .arg(&cwd)
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}

#[cfg(target_os = "linux")]
#[test]
fn platform_terminal_edits_and_save_failure_survive_reopen() {
    terminal_actions("edits");
}

#[cfg(target_os = "linux")]
#[test]
fn platform_terminal_foreground_abort_and_background_child_delivery() {
    terminal_actions("children");
}

/// A change of the mode applies at once to a live run.
#[cfg(target_os = "linux")]
#[test]
fn platform_terminal_mode_change_applies_to_a_live_run() {
    terminal_actions("modes");
}

#[cfg(target_os = "linux")]
fn terminal_actions(scenarios: &str) {
    let temp = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR"))
        .expect("create terminal fixture directory");
    if scenarios == "edits" {
        let cwd = temp.path().canonicalize().expect("resolve fixture cwd");
        let limits = sawyer_agent::native_configuration::NativeRunSettings::new(4, 1)
            .expect("fixture limits")
            .limits();
        let service = sawyer_runtime_session::owned::SessionService::native(
            cwd.join("refused-store"),
            sawyer_runtime_session::location::cwd_segment(&cwd).into(),
            limits,
        );
        let repo = service
            .create(
                "refused-control",
                &sawyer_runtime_session::owned::Initial {
                    cwd: cwd.display().to_string(),
                    created_at: "2026-01-01T00:00:00Z".into(),
                    name: None,
                    parent_id: None,
                    parent_session_path: None,
                    settings: sawyer_runtime_session::runtime_import::Settings {
                        model: None,
                        thinking_level: None,
                        active_tool_names: None,
                    },
                },
                None,
            )
            .expect("create a session near its control counter limit");
        // The starting prompt can commit. Its next live steer cannot.
        repo.runtime()
            .expect("open fixture runtime")
            .transaction(|cp| {
                cp.next_control = u64::MAX - 2;
                Ok(())
            })
            .expect("save the valid near-exhausted counter");
    }
    let result = std::process::Command::new("python3")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/support/interactive_actions.py"
        ))
        .arg(env!("CARGO_BIN_EXE_sawyer"))
        .arg(
            temp.path()
                .canonicalize()
                .expect("resolve terminal fixture directory"),
        )
        .arg(scenarios)
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .output()
        .expect("run terminal fixture");
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    if scenarios == "edits" {
        use sawyer_agent::{
            composition::HeldEntry,
            native_configuration::NativeRunSettings,
            native_session::{open, SessionMode},
        };
        let cwd = temp
            .path()
            .canonicalize()
            .expect("resolve fixture directory");
        for (store, id, expected) in [
            ("sessions", "refused-live-steer", vec![]),
            ("refused-store", "refused-control", vec![]),
            (
                "sessions",
                "partial-chip-flush",
                vec!["accepted-first-chip"],
            ),
        ] {
            let session = futures::executor::block_on(open(
                &cwd.join(store),
                &cwd,
                SessionMode::Resume(id.into()),
                &NativeRunSettings::new(4, 1).expect("valid run settings"),
            ))
            .expect("open stored session");
            let held = session
                .composition
                .held_listing()
                .expect("read held inputs");
            let texts: Vec<_> = held
                .entries()
                .map(|entry| match entry {
                    HeldEntry::Prompt(msg) | HeldEntry::FollowUp(msg) => {
                        msg.text_blocks().collect::<String>()
                    }
                    _ => panic!("unexpected held input for {id}"),
                })
                .collect();
            assert_eq!(texts, expected, "{id}");
        }
    }
}
