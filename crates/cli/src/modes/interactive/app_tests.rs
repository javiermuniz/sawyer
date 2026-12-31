use super::*;
use ratatui::crossterm::event::KeyModifiers;
use sawyer_agent::AgentToolResult;
use sawyer_ai::{
    Api, AssistantMessage, ModelCost, Provider, TextContent, ThinkingContent, ToolResultMessage,
};

#[test]
fn run_error_preserves_visible_text_and_closes_live_buffers() {
    let mut app = app();
    app.active_turn = Some(ActiveTurn {
        text: Some("text already shown".into()),
        thinking: Some("thinking already shown".into()),
        ..ActiveTurn::unclocked()
    });
    app.on_agent_event(&AgentEvent::RunError {
        error: "session requires reopen".into(),
    });
    let turn = app.active_turn.as_ref().unwrap();
    assert!(turn.text.is_none());
    assert!(turn.thinking.is_none());
    assert!(turn.tool_output.is_none());
    assert_eq!(app.last_reply.as_deref(), Some("text already shown"));
    assert!(app
        .items
        .iter()
        .any(|item| matches!(item,Item::Error(error) if error=="session requires reopen")));
}

fn model(id: &str) -> Model {
    Model {
        id: id.to_string(),
        name: id.to_string(),
        api: Api::from("sawyer"),
        provider: Provider::from("local"),
        base_url: String::new(),
        reasoning: false,
        thinking_level_map: None,
        input: Vec::new(),
        cost: ModelCost::default(),
        context_window: 8192,
        max_tokens: 4096,
        headers: None,
        compat: None,
    }
}

fn app() -> App {
    let models = vec![
        model("qwen3.6-27b-mtp"),
        model("claude-opus-4-8"),
        model("gpt-5.5"),
    ];
    App::new(AppInit {
        models: models.clone(),
        model: models[0].clone(),
        thinking: None,
        cwd: "/work".into(),
        cwd_path: std::path::PathBuf::from("/work"),
        source_label: "direct (local)".into(),
        git_branch: None,
        session_name: None,
        initial_messages: &[],
        skills: &[],
        enable_skill_commands: true,
    })
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn ctrl(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::CONTROL)
}

fn alt(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::ALT)
}

fn typ(app: &mut App, s: &str) {
    for c in s.chars() {
        app.on_key(key(KeyCode::Char(c)));
    }
}

#[test]
fn startup_draft_preserves_edits_and_restarts_completion_with_the_live_index() {
    let mut draft = app();
    draft.items.clear();
    draft.model = model("provisional");
    typ(&mut draft, "文 ");
    assert!(matches!(draft.on_paste("@src"), Action::LoadFileIndex));
    draft.pending_images.push(ImageContent {
        data: "fixture".into(),
        mime_type: "image/png".into(),
    });
    let mut live = app();
    let original = live.model.id.clone();
    assert!(matches!(live.adopt_draft(draft), Action::LoadFileIndex));
    assert_eq!(live.model.id, original);
    assert_eq!(live.pending_images.len(), 1);
    live.set_file_index(vec!["src/main.rs".into()]);
    assert!(live.mention_open());
    live.on_key(ctrl(KeyCode::Char('z')));
    assert_eq!(live.editor.text(), "文 ");
    live.on_key(ctrl(KeyCode::Char('r')));
    assert_eq!(live.editor.text(), "文 @src");
}

// --- S3: skill slash commands ---

fn skill(name: &str, desc: &str, disabled: bool) -> sawyer_skills::Skill {
    sawyer_skills::Skill {
        name: name.to_string(),
        description: desc.to_string(),
        file_path: PathBuf::from(format!("/skills/{name}/SKILL.md")),
        base_dir: PathBuf::from(format!("/skills/{name}")),
        source: sawyer_skills::SkillSource::Project,
        disable_model_invocation: disabled,
    }
}

fn app_with_skills(skills: &[sawyer_skills::Skill], enable: bool) -> App {
    let m = model("opus-4-8");
    let skill_pairs = skills
        .iter()
        .map(|s| (s.name.as_str(), s.description.as_str()))
        .collect::<Vec<_>>();
    App::new(AppInit {
        models: vec![m.clone()],
        model: m,
        thinking: None,
        cwd: "/work".into(),
        cwd_path: PathBuf::from("/work"),
        source_label: "direct (local)".into(),
        git_branch: None,
        session_name: None,
        initial_messages: &[],
        skills: &skill_pairs,
        enable_skill_commands: enable,
    })
}

fn submit_line(app: &mut App, line: &str) -> Action {
    app.editor.set_text(line);
    app.submit()
}

#[test]
fn launch_header_precedes_history_and_omits_absent_details() {
    let fresh = app();
    let [Item::Header(header)] = fresh.items.as_slice() else {
        panic!("expected only the launch header");
    };
    assert_eq!(header.source, "direct (local)");
    assert_eq!(header.model, fresh.model.id);
    assert_eq!(header.directory, "/work");

    let resumed = app_with_messages(&[Message::User(UserMessage {
        content: UserContent::Text("previous turn".into()),
        timestamp: 1,
    })]);
    assert!(
        matches!(resumed.items.as_slice(), [Item::Header(_), Item::User(text)] if text == "previous turn")
    );
}

#[test]
fn seed_prompt_waits_for_admission_before_display() {
    // Embedder-seeded launch (`sawyer -i "<prompt>"`): the prompt is
    // recorded as the first user turn and returned as a SendPrompt to run.
    let mut app = app_with_skills(&[], true);
    let action = app.seed_prompt("kick off the work".to_string());
    assert!(matches!(&action, Action::SendPrompt(t) if t == "kick off the work"));
    assert!(!app.items.iter().any(|i| matches!(i, Item::User(_))));

    // A whitespace-only seed is a no-op: no turn starts, nothing is recorded.
    let mut idle = app_with_skills(&[], true);
    assert!(matches!(idle.seed_prompt("   ".to_string()), Action::None));
    assert!(!idle.items.iter().any(|i| matches!(i, Item::User(_))));
}

#[test]
fn skill_command_dispatches_with_and_without_args() {
    let mut app = app_with_skills(&[skill("pdf-tools", "Work with PDFs", false)], true);
    match submit_line(&mut app, "/pdf-tools extract foo") {
        Action::RunSkill { name, args } => {
            assert_eq!(name, "pdf-tools");
            assert_eq!(args.as_deref(), Some("extract foo"));
        }
        other => panic!("expected RunSkill, got {other:?}"),
    }
    match submit_line(&mut app, "/pdf-tools") {
        Action::RunSkill { name, args } => {
            assert_eq!(name, "pdf-tools");
            assert_eq!(args, None);
        }
        other => panic!("expected RunSkill, got {other:?}"),
    }
}

#[test]
fn disabled_gate_makes_skill_an_unknown_command() {
    let mut app = app_with_skills(&[skill("pdf-tools", "d", false)], false);
    let action = submit_line(&mut app, "/pdf-tools");
    assert!(matches!(action, Action::None));
    assert!(matches!(app.items.last(), Some(Item::Error(e)) if e.contains("unknown command")));
}

#[test]
fn builtins_win_collisions_and_skill_is_dropped() {
    // Skills named like built-ins must not shadow them or appear twice.
    let mut app = app_with_skills(
        &[
            skill("model", "should not shadow", false),
            skill("deploy", "Deploy", false),
        ],
        true,
    );
    let model_entries = app
        .command_matches("/model")
        .into_iter()
        .filter(|(n, _)| n == "/model")
        .count();
    assert_eq!(
        model_entries, 1,
        "the built-in /model is not duplicated by a skill"
    );
    // The non-colliding skill is invocable; the colliding one falls through to
    // the built-in (opens the model picker, not RunSkill).
    assert!(matches!(
        submit_line(&mut app, "/deploy"),
        Action::RunSkill { .. }
    ));
    assert!(!matches!(
        submit_line(&mut app, "/model"),
        Action::RunSkill { .. }
    ));
}

#[test]
fn autocomplete_lists_skills_after_builtins() {
    let app = app_with_skills(&[skill("deploy", "Deploy the app", false)], true);
    let matches = app.command_matches("/dep");
    assert!(matches.iter().any(|(n, _)| n == "/deploy"));
    // With the gate off, skills don't appear.
    let off = app_with_skills(&[skill("deploy", "Deploy the app", false)], false);
    assert!(off.command_matches("/dep").is_empty());
}

#[test]
fn hidden_skill_is_invocable_via_command() {
    // `disable-model-invocation` hides a skill from the model, but the command
    // surface is exactly how a user reaches it.
    let mut app = app_with_skills(&[skill("secret", "hidden", true)], true);
    assert!(matches!(
        submit_line(&mut app, "/secret"),
        Action::RunSkill { .. }
    ));
}

#[test]
fn help_lists_skills_section() {
    let mut app = app_with_skills(&[skill("deploy", "Deploy the app", false)], true);
    submit_line(&mut app, "/help");
    assert!(app
        .items
        .iter()
        .any(|i| matches!(i, Item::System(s) if s.contains("/deploy"))));
}

#[test]
fn pageup_pagedown_are_noops() {
    // Transcript history lives in native scrollback now; PageUp/PageDown no
    // longer scroll the app and must not perturb the editor.
    let mut app = app();
    assert!(matches!(app.on_key(key(KeyCode::PageUp)), Action::None));
    assert!(matches!(app.on_key(key(KeyCode::PageDown)), Action::None));
    assert!(app.editor.text().is_empty());
}

#[test]
fn slash_model_with_arg_emits_switch_model() {
    // The direct switch is now refresh-then-resolve in the shell, so the
    // reducer just emits the query; resolution is covered separately below.
    let mut app = app();
    typ(&mut app, "/model opus");
    let action = app.on_key(key(KeyCode::Enter));
    match action {
        Action::SwitchModel(q) => assert_eq!(q, "opus"),
        other => panic!("expected SwitchModel, got {other:?}"),
    }
}

#[test]
fn protocol_switch_requires_choice_and_escape_keeps_current_model() {
    let mut app = app();
    let original = app.model.id.clone();
    let mut candidate = model("no-hint");
    candidate.api.clear();
    for decision in [KeyCode::Esc, KeyCode::Char('2')] {
        assert!(matches!(app.apply_model(candidate.clone()), Action::None));
        assert!(matches!(app.mode, Mode::ProtocolPicker(_)));
        assert!(matches!(app.on_key(key(KeyCode::Enter)), Action::None));
        assert_eq!(app.model.id, original);
        let action = app.on_key(key(decision));
        assert!(app.mode.is_normal());
        if decision == KeyCode::Esc {
            assert!(matches!(action, Action::None));
            assert_eq!(app.model.id, original);
        } else {
            assert!(
                matches!(action, Action::SetModel(m) if m.id == "no-hint" && m.api == "openai-responses")
            );
            assert_eq!(app.model.api, "openai-responses");
        }
    }
}

#[test]
fn resolve_model_exact_then_substring_then_none() {
    let app = app();
    assert_eq!(
        app.resolve_model("gpt-5.5").map(|m| m.id),
        Some("gpt-5.5".to_string())
    );
    assert_eq!(
        app.resolve_model("opus").map(|m| m.id),
        Some("claude-opus-4-8".to_string())
    );
    assert!(app.resolve_model("nonexistent-zzz").is_none());
}

#[test]
fn slash_model_no_arg_opens_picker_filtered_by_query() {
    let mut app = app();
    typ(&mut app, "/model");
    app.on_key(key(KeyCode::Enter));
    assert!(matches!(app.mode, Mode::ModelPicker));
    assert_eq!(app.picker_matches().len(), 3);
    typ(&mut app, "gpt");
    let matches = app.picker_matches();
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].id, "gpt-5.5");
    let action = app.on_key(key(KeyCode::Enter));
    assert!(matches!(action, Action::SetModel(m) if m.id == "gpt-5.5"));
    assert!(app.mode.is_normal());
}

#[test]
fn model_picker_selection_clamps_after_query_narrows() {
    let mut app = app();
    typ(&mut app, "/model");
    app.on_key(key(KeyCode::Enter)); // open the picker
                                     // Move the highlight down, then narrow the query to a single match.
    app.on_key(key(KeyCode::Down));
    app.on_key(key(KeyCode::Down));
    typ(&mut app, "gpt");
    let matches = app.picker_matches();
    assert_eq!(matches.len(), 1);
    // The clamped selection falls onto the only remaining row…
    assert_eq!(app.model_pick.selected_index(matches.len()), 0);
    // …and Enter chooses it.
    let action = app.on_key(key(KeyCode::Enter));
    assert!(matches!(action, Action::SetModel(m) if m.id == "gpt-5.5"));
}

#[test]
fn replace_models_preserving_highlight_pins_highlighted_id() {
    let mut app = app();
    typ(&mut app, "/model");
    app.on_key(key(KeyCode::Enter)); // open the picker (highlight = active model)
                                     // Highlight the second model.
    app.on_key(key(KeyCode::Down));
    let highlighted = {
        let m = app.picker_matches();
        m[app.model_pick.selected_index(m.len())].id.clone()
    };
    assert_eq!(highlighted, "claude-opus-4-8");
    // A background refresh delivers a reordered list; the highlight follows the
    // id, not the row index.
    let fresh = vec![
        model("gpt-5.5"),
        model("qwen3.6-27b-mtp"),
        model("claude-opus-4-8"),
    ];
    app.replace_models_preserving_highlight(fresh);
    let m = app.picker_matches();
    assert_eq!(
        m[app.model_pick.selected_index(m.len())].id,
        "claude-opus-4-8"
    );
}

#[test]
fn ctrl_p_cycles_model() {
    let mut app = app();
    let action = app.on_key(ctrl(KeyCode::Char('p')));
    assert!(matches!(action, Action::SetModel(m) if m.id == "claude-opus-4-8"));
}

#[test]
fn unknown_command_is_an_error_line_not_a_prompt() {
    let mut app = app();
    typ(&mut app, "/bogus");
    let action = app.on_key(key(KeyCode::Enter));
    assert!(matches!(action, Action::None));
    assert!(matches!(app.items.last(), Some(Item::Error(_))));
}

#[test]
fn plain_text_submits_without_echoing_an_unacknowledged_prompt() {
    let mut app = app();
    typ(&mut app, "hello");
    let action = app.on_key(key(KeyCode::Enter));
    assert!(matches!(action, Action::SendPrompt(t) if t == "hello"));
    assert!(!app.items.iter().any(|i| matches!(i, Item::User(_))));
}

#[test]
fn clear_during_a_run_keeps_the_transcript_drafts_and_active_turn() {
    let mut app = app();
    app.items.push(Item::User("first prompt".into()));
    app.last_usage = Some(Usage::default());
    app.last_reply = Some("last reply".into());
    app.queued.push("later".into());
    app.active_turn = Some(ActiveTurn {
        text: Some("partial".into()),
        ..ActiveTurn::unclocked()
    });

    typ(&mut app, "/clear");
    assert!(matches!(app.on_key(key(KeyCode::Enter)), Action::None));
    assert!(matches!(app.items.last(), Some(Item::Error(t)) if t.contains("stop the current run")));
    assert!(app
        .items
        .iter()
        .any(|item| matches!(item, Item::User(text) if text == "first prompt")));
    assert!(app.last_usage.is_some());
    assert_eq!(app.last_reply.as_deref(), Some("last reply"));
    assert_eq!(
        app.active_turn.as_ref().and_then(|t| t.text.as_deref()),
        Some("partial")
    );
    assert!(app.is_streaming());
    assert_eq!(app.queued, ["later"]);
}

#[test]
fn clear_resets_context_not_just_the_screen() {
    let mut app = app();
    app.items.push(Item::User("hello".into()));
    app.last_usage = Some(Usage::default());
    typ(&mut app, "/clear");
    let action = app.on_key(key(KeyCode::Enter));
    assert!(matches!(action, Action::ClearContext));
    assert!(app.last_usage.is_some());
    assert!(app
        .items
        .iter()
        .any(|item| matches!(item, Item::User(t) if t == "hello")));
    app.context_cleared(None);
    assert!(app.last_usage.is_none());
    assert!(matches!(app.items.last(), Some(Item::System(t)) if t == "context cleared"));
    assert!(!app
        .items
        .iter()
        .any(|i| matches!(i, Item::User(t) if t == "hello")));
}

#[test]
fn thinking_command_sets_level() {
    let mut app = app();
    typ(&mut app, "/thinking high");
    let action = app.on_key(key(KeyCode::Enter));
    assert!(matches!(
        action,
        Action::SetThinking(Some(ThinkingLevel::High))
    ));
    assert_eq!(app.thinking, Some(ThinkingLevel::High));
}

#[test]
fn command_popup_opens_while_typing_slash() {
    let mut app = app();
    typ(&mut app, "/mo");
    assert!(app.popup_open());
    typ(&mut app, "del x"); // a space ends the command-name prefix
    assert!(!app.popup_open());
}

#[test]
fn recalling_a_command_from_history_does_not_trap_arrows_in_the_popup() {
    let mut app = app();
    typ(&mut app, "hello there");
    app.on_key(key(KeyCode::Enter));
    typ(&mut app, "/clear");
    app.on_key(key(KeyCode::Enter));

    app.on_key(key(KeyCode::Up));
    assert_eq!(app.editor.text(), "/clear");
    assert!(!app.popup_open());

    app.on_key(key(KeyCode::Up));
    assert_eq!(app.editor.text(), "hello there");

    app.on_key(key(KeyCode::Down)); // forward to "/clear"
    assert_eq!(app.editor.text(), "/clear");
    assert!(!app.popup_open());
    app.on_key(key(KeyCode::Backspace)); // edit -> "/clea", still a command prefix
    assert!(app.popup_open());
}

#[test]
fn streaming_then_finalize_renders_assistant() {
    let mut app = app();
    app.on_agent_event(&AgentEvent::MessageUpdate {
        assistant_message_event: Box::new(AssistantMessageEvent::TextDelta {
            delta: "# Hi".into(),
            content_index: 0,
        }),
    });
    assert_eq!(
        app.active_turn.as_ref().and_then(|t| t.text.as_deref()),
        Some("# Hi")
    );
    let msg = Message::Assistant(AssistantMessage {
        content: vec![AssistantContent::Text(TextContent {
            text: "# Hi".into(),
            text_signature: None,
        })],
        stop_reason: StopReason::Stop,
        ..Default::default()
    });
    app.on_agent_event(&AgentEvent::MessageEnd { message: msg });
    assert!(app.active_turn.as_ref().is_none_or(|t| t.text.is_none()));
    assert!(matches!(app.items.last(), Some(Item::Assistant { .. })));
    assert_eq!(app.last_reply.as_deref(), Some("# Hi"));
}

#[test]
fn contiguous_assistant_blocks_show_one_marker() {
    // push_assistant marks only the first block of a run; the follow-on
    // blocks (a single reply split at markdown boundaries during streaming)
    // are suppressed, so a multi-block answer shows exactly one `⏺` glyph.
    let mut app = app();
    app.items.push(Item::User("go".into()));
    app.push_assistant(markdown::render("first paragraph"));
    app.push_assistant(markdown::render("second paragraph"));
    app.push_assistant(markdown::render("third paragraph"));
    let markers: Vec<bool> = app
        .items
        .iter()
        .filter_map(|it| match it {
            Item::Assistant { marker, .. } => Some(*marker),
            _ => None,
        })
        .collect();
    assert_eq!(markers, vec![true, false, false]);

    // A tool call between replies breaks the run, so the marker re-shows.
    app.items.push(Item::Tool {
        label: "bash echo hi".into(),
    });
    app.push_assistant(markdown::render("after the tool"));
    assert!(matches!(
        app.items.last(),
        Some(Item::Assistant { marker: true, .. })
    ));
}

/// All `Item::Assistant` text in the transcript, joined — for asserting what
/// reached scrollback.
fn assistant_text_in_items(app: &App) -> String {
    app.items
        .iter()
        .filter_map(|it| match it {
            Item::Assistant { lines, .. } => Some(
                lines
                    .iter()
                    .map(|l| {
                        l.spans
                            .iter()
                            .map(|s| s.content.as_ref())
                            .collect::<String>()
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn streaming_stays_live_until_message_end_then_finalizes_once() {
    let mut app = app();
    // Two complete blocks + an in-progress third.
    app.active_turn = Some(ActiveTurn {
        text: Some("alpha\n\nbeta\n\ngamma".into()),
        ..ActiveTurn::unclocked()
    });

    assert!(assistant_text_in_items(&app).is_empty());
    assert_eq!(
        app.active_turn.as_ref().and_then(|t| t.text.as_deref()),
        Some("alpha\n\nbeta\n\ngamma")
    );

    // Finalize with the same full text.
    let msg = Message::Assistant(AssistantMessage {
        content: vec![AssistantContent::Text(TextContent {
            text: "alpha\n\nbeta\n\ngamma".into(),
            text_signature: None,
        })],
        stop_reason: StopReason::Stop,
        ..Default::default()
    });
    app.on_agent_event(&AgentEvent::MessageEnd { message: msg });

    // The complete message is committed exactly once.
    let full = assistant_text_in_items(&app);
    assert_eq!(full.matches("alpha").count(), 1, "no duplication: {full:?}");
    assert_eq!(full.matches("beta").count(), 1);
    assert_eq!(full.matches("gamma").count(), 1);
    assert!(app.active_turn.as_ref().is_none_or(|t| t.text.is_none()));
}

#[test]
fn edit_tool_event_becomes_a_diff_item() {
    let mut app = app();
    app.on_agent_event(&AgentEvent::ToolExecutionStart {
        tool_call_id: "1".into(),
        tool_name: "edit".into(),
        args: serde_json::json!({
            "path": "a.rs",
            "edits": [{ "oldText": "fn old()", "newText": "fn new()" }],
        }),
    });
    match app.items.last() {
        Some(Item::Diff { path, old, new, .. }) => {
            assert_eq!(path, "a.rs");
            assert!(old.contains("fn old()"));
            assert!(new.contains("fn new()"));
        }
        _ => panic!("expected a Diff item"),
    }
}

#[test]
fn diff_path_is_relative_to_cwd() {
    let base = Path::new("/repo");
    // An absolute path under the cwd renders relative.
    let (path, ..) = diff_from_args(
        "write",
        &serde_json::json!({ "path": "/repo/src/main.rs", "content": "x" }),
        base,
    )
    .unwrap();
    assert_eq!(path, "src/main.rs");
    // A path outside the cwd keeps its absolute form.
    let (path, ..) = diff_from_args(
        "write",
        &serde_json::json!({ "path": "/etc/hosts", "content": "x" }),
        base,
    )
    .unwrap();
    assert_eq!(path, "/etc/hosts");
}

#[test]
fn tool_calls_format_readably_not_as_json() {
    let base = Path::new("/repo");
    let fc = |name: &str, args: serde_json::Value| format_tool_call(name, &args, base);
    assert_eq!(
        fc("read", serde_json::json!({ "path": "src/lex.rs" })),
        "read src/lex.rs"
    );
    assert_eq!(
        fc("bash", serde_json::json!({ "command": "cargo  test\n" })),
        "bash cargo test"
    );
    // With a `description`, that (not the command) is the label; whitespace
    // is collapsed to one line.
    assert_eq!(
        fc(
            "bash",
            serde_json::json!({ "command": "cargo test", "description": "run the\n suite" })
        ),
        "bash run the suite"
    );
    // An empty description degrades to the command.
    assert_eq!(
        fc(
            "bash",
            serde_json::json!({ "command": "cargo test", "description": "  " })
        ),
        "bash cargo test"
    );
    // Tool details are shown in full (no 80-char clip) — they wrap in
    // scrollback. Bash keeps its whole description; a long path keeps its tail.
    let long = "run the full workspace gate: fmt check, clippy with -D warnings across all targets, then build and test the entire workspace";
    assert_eq!(
        fc("bash", serde_json::json!({ "description": long })),
        format!("bash {long}")
    );
    let long_path = "a/".repeat(60);
    assert_eq!(
        fc("read", serde_json::json!({ "path": &long_path })),
        format!("read {long_path}")
    );
    // An absolute path under the session cwd is shown relative.
    assert_eq!(
        fc("read", serde_json::json!({ "path": "/repo/src/lex.rs" })),
        "read src/lex.rs"
    );
    assert_eq!(
        fc(
            "grep",
            serde_json::json!({ "pattern": "TODO", "path": "/repo/crates" })
        ),
        "grep TODO in crates"
    );
    // A path outside the cwd keeps its absolute form.
    assert_eq!(
        fc("read", serde_json::json!({ "path": "/etc/hosts" })),
        "read /etc/hosts"
    );
    assert_eq!(
        fc(
            "grep",
            serde_json::json!({ "pattern": "TODO", "path": "crates/" })
        ),
        "grep TODO in crates/"
    );
    assert_eq!(fc("ls", serde_json::json!({})), "ls .");
    assert_eq!(fc("mystery", serde_json::json!({ "x": 1 })), "mystery x=1");
}

// --- new behavior ---

#[test]
fn paste_with_newlines_does_not_submit() {
    let mut app = app();
    app.on_paste("line one\nline two");
    // Still a draft (multi-line), no User item pushed, no submit happened.
    assert_eq!(app.editor.text(), "line one\nline two");
    assert!(!app.items.iter().any(|i| matches!(i, Item::User(_))));
}

#[test]
fn ctrl_d_quits_only_when_empty_else_deletes_forward() {
    let mut app = app();
    typ(&mut app, "abc");
    app.on_key(key(KeyCode::Home));
    // Non-empty: Ctrl-D deletes forward, does not quit.
    let action = app.on_key(ctrl(KeyCode::Char('d')));
    assert!(matches!(action, Action::None));
    assert_eq!(app.editor.text(), "bc");
    // Empty: Ctrl-D quits.
    app.editor.clear();
    assert!(matches!(app.on_key(ctrl(KeyCode::Char('d'))), Action::Quit));
}

#[test]
fn ctrl_c_clears_draft_then_quits_on_second_press() {
    let mut app = app();
    typ(&mut app, "draft");
    // First Ctrl-C clears the draft.
    assert!(matches!(app.on_key(ctrl(KeyCode::Char('c'))), Action::None));
    assert!(app.editor.is_empty());
    // Now empty: first Ctrl-C arms, second quits.
    assert!(matches!(app.on_key(ctrl(KeyCode::Char('c'))), Action::None));
    assert!(matches!(app.on_key(ctrl(KeyCode::Char('c'))), Action::Quit));
}

#[test]
fn ctrl_c_disarmed_by_other_keys() {
    let mut app = app();
    assert!(matches!(app.on_key(ctrl(KeyCode::Char('c'))), Action::None)); // arm
    typ(&mut app, "x"); // any key disarms
    app.editor.clear();
    // Armed flag cleared -> this Ctrl-C re-arms rather than quits.
    assert!(matches!(app.on_key(ctrl(KeyCode::Char('c'))), Action::None));
}

#[test]
fn ctrl_c_aborts_when_streaming() {
    let mut app = app();
    app.start_turn();
    assert!(matches!(
        app.on_key(ctrl(KeyCode::Char('c'))),
        Action::Abort
    ));
}

#[test]
fn ctrl_c_never_quits_when_disabled() {
    let mut app = app();
    app.disable_ctrl_c_quit = true;
    // Empty editor: repeated Ctrl-C never quits (it would without the flag).
    assert!(matches!(app.on_key(ctrl(KeyCode::Char('c'))), Action::None));
    assert!(matches!(app.on_key(ctrl(KeyCode::Char('c'))), Action::None));
    assert!(matches!(app.on_key(ctrl(KeyCode::Char('c'))), Action::None));
    // The hint is shown once, not per press.
    let hints = app
        .items
        .iter()
        .filter(|i| matches!(i, Item::System(t) if t.contains("Ctrl-C won't exit")))
        .count();
    assert_eq!(hints, 1);
    // Ctrl-D is still the deliberate quit; Ctrl-C still aborts a turn.
    assert!(matches!(app.on_key(ctrl(KeyCode::Char('d'))), Action::Quit));
    app.start_turn();
    assert!(matches!(
        app.on_key(ctrl(KeyCode::Char('c'))),
        Action::Abort
    ));
}

#[test]
fn aborted_turn_preserves_partial_and_marks_interrupted() {
    let mut app = app();
    app.active_turn = Some(ActiveTurn {
        text: Some("partial answer so far".to_string()),
        ..ActiveTurn::unclocked()
    });
    // The aborted message carries no content (mirrors the provider's
    // abort event); the partial lived in the streaming buffer.
    let aborted = AssistantMessage {
        stop_reason: sawyer_ai::StopReason::Aborted,
        ..Default::default()
    };
    app.on_agent_event(&AgentEvent::MessageEnd {
        message: Message::Assistant(aborted),
    });
    // Partial output is preserved as a normal assistant item…
    assert!(app
        .items
        .iter()
        .any(|i| matches!(i, Item::Assistant { .. })));
    // …followed by a calm interrupted marker (not a red error)…
    assert!(app
        .items
        .iter()
        .any(|i| matches!(i, Item::System(t) if t.contains("interrupted"))));
    assert!(!app.items.iter().any(|i| matches!(i, Item::Error(_))));
    // …and the live region is cleared.
    assert!(app.active_turn.as_ref().is_none_or(|t| t.text.is_none()));
}

#[test]
fn ctrl_o_toggles_expand() {
    let mut app = app();
    assert!(!app.expand_tools);
    app.on_key(ctrl(KeyCode::Char('o')));
    assert!(app.expand_tools);
    app.on_key(ctrl(KeyCode::Char('o')));
    assert!(!app.expand_tools);
}

#[test]
fn shift_tab_toggles_plan_mode() {
    let mut app = app();
    assert_eq!(app.agent_mode, AgentMode::Normal);
    let action = app.on_key(key(KeyCode::BackTab));
    assert_eq!(app.agent_mode, AgentMode::Plan);
    // The shell gives the session the tool list of the new mode.
    assert!(matches!(action, Action::ApplyAgentMode));
    // A confirmation notice is left in the transcript.
    assert!(app
        .items
        .iter()
        .any(|i| matches!(i, Item::Notice { text, .. } if text.contains("plan mode"))));
    // Toggling again returns to normal (full tools).
    let action = app.on_key(key(KeyCode::BackTab));
    assert_eq!(app.agent_mode, AgentMode::Normal);
    assert!(matches!(action, Action::ApplyAgentMode));
}

#[test]
fn slash_plan_toggles_plan_mode() {
    let mut app = app();
    let action = app.run_command(Command::Plan, "/plan");
    assert_eq!(app.agent_mode, AgentMode::Plan);
    assert!(matches!(action, Action::ApplyAgentMode));
}

#[test]
fn a_refused_mode_change_keeps_the_mode_before_it() {
    let mut app = app();
    app.on_key(key(KeyCode::BackTab));
    assert_eq!(app.agent_mode, AgentMode::Plan);
    // The session did not take the list of plan mode.
    app.agent_mode_refused("the session is not available");
    assert_eq!(app.agent_mode, AgentMode::Normal);
    assert!(app
        .items
        .iter()
        .any(|i| matches!(i, Item::Error(text) if text.contains("the session is not available"))));
    // The last notice names the mode that stays.
    let last = app.items.iter().rev().find_map(|i| match i {
        Item::Notice { text, .. } => Some(text.as_str()),
        _ => None,
    });
    assert!(last.is_some_and(|text| text.contains("build mode")));
}

#[test]
fn tool_execution_end_renders_output_and_errors() {
    let mut app = app();
    app.on_agent_event(&AgentEvent::ToolExecutionEnd {
        tool_call_id: "1".into(),
        tool_name: "bash".into(),
        result: AgentToolResult::text("hello from tool"),
        is_error: false,
    });
    assert!(matches!(
        app.items.last(),
        Some(Item::ToolResult { output, is_error: false, .. }) if output.contains("hello from tool")
    ));

    app.on_agent_event(&AgentEvent::ToolExecutionEnd {
        tool_call_id: "2".into(),
        tool_name: "bash".into(),
        result: AgentToolResult::text("boom"),
        is_error: true,
    });
    assert!(matches!(
        app.items.last(),
        Some(Item::ToolResult { is_error: true, .. })
    ));
}

#[test]
fn tool_execution_skipped_renders_reason_and_records_ledger() {
    let mut app = app();
    app.on_agent_event(&AgentEvent::ToolExecutionSkipped {
        tool_call_id: "skip-1".into(),
        tool_name: "bash".into(),
        cause: sawyer_runtime_host::SkipCauseCode::ControlSteer,
        reason: "skipped by steering".into(),
        is_error: false,
    });
    assert!(matches!(
        app.items.last(),
        Some(Item::ToolResult { output, is_error: false, .. }) if output == "skipped by steering"
    ));

    app.on_agent_event(&AgentEvent::ToolExecutionSkipped {
        tool_call_id: "skip-2".into(),
        tool_name: "write".into(),
        cause: sawyer_runtime_host::SkipCauseCode::PolicyDenied,
        reason: "denied by policy".into(),
        is_error: true,
    });
    assert!(matches!(
        app.items.last(),
        Some(Item::ToolResult { output, is_error: true, .. }) if output == "denied by policy"
    ));
    assert_eq!(app.ledger.len(), 2);
    assert!(!app.ledger[0].is_error);
    assert!(app.ledger[1].is_error);
}

#[test]
fn live_tool_keeps_start_metadata_until_matching_completion_or_cancel() {
    let mut app = app();
    let args = serde_json::json!({"command": "cargo test", "description": "run tests"});
    app.on_agent_event(&AgentEvent::ToolExecutionStart {
        tool_call_id: "current".into(),
        tool_name: "bash".into(),
        args: args.clone(),
    });
    assert!(
        matches!(app.live_tool_item(), Some(Item::ToolResult { collapsed: Some(label), command: Some(command), summary: None, .. }) if label.contains("run tests") && command == "cargo test")
    );
    app.on_agent_event(&AgentEvent::ToolExecutionUpdate {
        tool_call_id: "current".into(),
        tool_name: "bash".into(),
        args: args.clone(),
        partial_result: AgentToolResult::text("current output"),
    });
    app.on_agent_event(&AgentEvent::ToolExecutionUpdate {
        tool_call_id: "older".into(),
        tool_name: "bash".into(),
        args,
        partial_result: AgentToolResult::text("stale output"),
    });
    app.on_agent_event(&AgentEvent::ToolExecutionEnd {
        tool_call_id: "older".into(),
        tool_name: "bash".into(),
        result: AgentToolResult::text("old result"),
        is_error: false,
    });
    assert_eq!(
        app.active_turn
            .as_ref()
            .and_then(|t| t.tool_output.as_deref()),
        Some("current output")
    );
    assert_eq!(
        app.active_turn
            .as_ref()
            .and_then(|t| t.live_tool.as_ref())
            .unwrap()
            .call_id,
        "current"
    );
    app.reset_streaming();
    assert!(app
        .active_turn
        .as_ref()
        .is_none_or(|t| t.live_tool.is_none()));
    assert!(app.live_tool_item().is_none());
}

#[test]
fn special_tool_success_widgets_do_not_gain_generic_live_result_blocks() {
    let mut app = app();
    for (name, args) in [
        (
            "write",
            serde_json::json!({"path": "x.rs", "content": "hello"}),
        ),
        (
            "edit",
            serde_json::json!({"path": "x.rs", "oldText": "a", "newText": "b"}),
        ),
        ("present_plan", serde_json::json!({"plan": "A plan"})),
    ] {
        app.on_agent_event(&AgentEvent::ToolExecutionStart {
            tool_call_id: name.into(),
            tool_name: name.into(),
            args: args.clone(),
        });
        app.on_agent_event(&AgentEvent::ToolExecutionUpdate {
            tool_call_id: name.into(),
            tool_name: name.into(),
            args,
            partial_result: AgentToolResult::text("progress"),
        });
        assert!(
            app.live_tool_item().is_none(),
            "{name} retains its special display"
        );
        app.on_agent_event(&AgentEvent::ToolExecutionEnd {
            tool_call_id: name.into(),
            tool_name: name.into(),
            result: AgentToolResult::text("done"),
            is_error: false,
        });
        assert!(app
            .active_turn
            .as_ref()
            .is_none_or(|t| t.live_tool.is_none()));
    }
}

#[test]
fn live_and_final_tool_command_echo_strip_terminal_controls() {
    let mut app = app();
    app.on_agent_event(&AgentEvent::ToolExecutionStart {
        tool_call_id: "safe".into(),
        tool_name: "bash".into(),
        args: serde_json::json!({"command": "printf \u{1b}[31mred\u{1b}[0m"}),
    });
    assert!(
        matches!(app.live_tool_item(), Some(Item::ToolResult { command: Some(command), .. }) if command == "printf red")
    );
    app.on_agent_event(&AgentEvent::ToolExecutionEnd {
        tool_call_id: "safe".into(),
        tool_name: "bash".into(),
        result: AgentToolResult::text("red"),
        is_error: false,
    });
    assert!(
        matches!(app.items.last(), Some(Item::ToolResult { command: Some(command), .. }) if command == "printf red")
    );
}

#[test]
fn read_collapses_to_one_line_and_suppresses_call_line() {
    // A read's `⏺ read` call line is suppressed at Start; End folds the whole
    // thing into one collapsed `ToolResult` carrying the `name args` label.
    let mut app = app();
    app.on_agent_event(&AgentEvent::ToolExecutionStart {
        tool_call_id: "1".into(),
        tool_name: "read".into(),
        args: serde_json::json!({ "path": "src/x.rs" }),
    });
    assert!(
        !app.items.iter().any(|i| matches!(i, Item::Tool { .. })),
        "no ⏺ call line for a collapsible tool"
    );
    app.on_agent_event(&AgentEvent::ToolExecutionEnd {
        tool_call_id: "1".into(),
        tool_name: "read".into(),
        result: AgentToolResult::text("a\nb\nc"),
        is_error: false,
    });
    assert!(matches!(
        app.items.last(),
        Some(Item::ToolResult { collapsed: Some(label), summary: Some(s), is_error: false, .. })
            if label == "read src/x.rs" && s == "3 lines"
    ));
}

#[test]
fn ranged_read_appends_git_style_range_to_stat() {
    let mut app = app();
    app.on_agent_event(&AgentEvent::ToolExecutionStart {
        tool_call_id: "1".into(),
        tool_name: "read".into(),
        args: serde_json::json!({ "path": "src/x.rs", "offset": 45, "limit": 75 }),
    });
    app.on_agent_event(&AgentEvent::ToolExecutionEnd {
        tool_call_id: "1".into(),
        tool_name: "read".into(),
        result: AgentToolResult::text("one\ntwo"),
        is_error: false,
    });
    assert!(
        matches!(
            app.items.last(),
            Some(Item::ToolResult { summary: Some(s), .. }) if s == "2 lines · L45-L119"
        ),
        "ranged read shows both count and git-style range"
    );
    // The pending tool map is drained (no leak for the next call).
    assert!(app.pending_tools.is_empty());
}

#[test]
fn empty_grep_and_bash_both_collapse_to_one_line() {
    // A collapsible tool with empty output still surfaces its one-liner
    // (`0 matches`); bash collapses the same way, keyed on its `description`,
    // suppressing its `⏺` call line at Start.
    let mut app = app();
    app.on_agent_event(&AgentEvent::ToolExecutionStart {
        tool_call_id: "1".into(),
        tool_name: "grep".into(),
        args: serde_json::json!({ "pattern": "zzz" }),
    });
    app.on_agent_event(&AgentEvent::ToolExecutionEnd {
        tool_call_id: "1".into(),
        tool_name: "grep".into(),
        result: AgentToolResult::text(""),
        is_error: false,
    });
    assert!(matches!(
        app.items.last(),
        Some(Item::ToolResult { collapsed: Some(_), summary: Some(s), .. }) if s == "0 matches"
    ));
    let items_before_bash = app.items.len();

    app.on_agent_event(&AgentEvent::ToolExecutionStart {
        tool_call_id: "2".into(),
        tool_name: "bash".into(),
        args: serde_json::json!({ "command": "echo hi", "description": "greet the user" }),
    });
    assert_eq!(
        app.items.len(),
        items_before_bash,
        "bash suppresses its ⏺ call line at Start (collapsible)"
    );
    app.on_agent_event(&AgentEvent::ToolExecutionEnd {
        tool_call_id: "2".into(),
        tool_name: "bash".into(),
        result: AgentToolResult::text("hi"),
        is_error: false,
    });
    // The collapsed label is the caller `description` (not the command), the
    // stat is `done`, and the command is stashed for the expanded echo.
    assert!(matches!(
        app.items.last(),
        Some(Item::ToolResult {
            collapsed: Some(label),
            summary: Some(s),
            command: Some(cmd),
            is_error: false,
            ..
        }) if label == "bash greet the user" && s == "1 line" && cmd == "echo hi"
    ));
}

// --- present_plan → plan card + pending_plan ---

fn plan_start(id: &str, args: serde_json::Value) -> AgentEvent {
    AgentEvent::ToolExecutionStart {
        tool_call_id: id.into(),
        tool_name: "present_plan".into(),
        args,
    }
}

#[test]
fn present_plan_start_stashes_pending_and_renders_card() {
    let mut app = app();
    app.on_agent_event(&plan_start(
        "1",
        serde_json::json!({ "title": "migrate cache", "plan": "1. do it\n2. test it" }),
    ));
    let pending = app.staged_plan.as_ref().expect("plan stashed");
    assert_eq!(pending.title.as_deref(), Some("migrate cache"));
    assert_eq!(pending.plan, "1. do it\n2. test it", "plan kept verbatim");
    assert!(!pending.edited);
    assert!(
        matches!(app.items.last(), Some(Item::Plan { title: Some(t), edited: false, .. }) if t == "migrate cache"),
        "plan card pushed"
    );
    assert!(
        !app.items.iter().any(|i| matches!(i, Item::Tool { .. })),
        "no generic tool line for a parseable present_plan call"
    );

    // A second presentation supersedes the first.
    app.on_agent_event(&plan_start("2", serde_json::json!({ "plan": "revised" })));
    let pending = app.staged_plan.as_ref().expect("still pending");
    assert_eq!(pending.plan, "revised");
    assert_eq!(pending.title, None);
}

#[test]
fn present_plan_bad_args_fall_back_to_generic_tool_line() {
    let mut app = app();
    app.on_agent_event(&plan_start("1", serde_json::json!({ "plan": "  " })));
    assert!(app.staged_plan.is_none(), "nothing stashed");
    assert!(
        matches!(app.items.last(), Some(Item::Tool { .. })),
        "generic tool line renders instead"
    );
}

// --- the ask_user panel (Mode::Ask) ---

fn ask_start(id: &str, args: serde_json::Value) -> AgentEvent {
    AgentEvent::ToolExecutionStart {
        tool_call_id: id.into(),
        tool_name: "ask_user".into(),
        args,
    }
}

fn ask_single() -> serde_json::Value {
    serde_json::json!({ "questions": [{
        "id": "scope", "kind": "single", "prompt": "which rows?",
        "options": [
            { "value": "visible", "label": "Filtered", "recommended": true },
            { "value": "all", "label": "Every row" }
        ]
    }]})
}

fn app_with_ask_broker() -> (App, std::sync::Arc<sawyer_tools::AskBroker>) {
    let mut app = app();
    let broker = std::sync::Arc::new(sawyer_tools::AskBroker::new());
    broker.attach();
    app.ask_broker = Some(broker.clone());
    (app, broker)
}

#[test]
fn ask_user_start_raises_panel() {
    let (mut app, _broker) = app_with_ask_broker();
    app.on_agent_event(&ask_start("1", ask_single()));
    assert!(app.mode.is_ask());
    let state = app.mode.ask().expect("ask stashed");
    assert_eq!(state.tool_call_id, "1");
    assert_eq!(state.args.questions.len(), 1);
    assert!(
        !app.items.iter().any(|i| matches!(i, Item::Tool { .. })),
        "no generic tool line for a parseable ask_user call"
    );
}

/// The answer a host pastes back can arrive as keystrokes (Windows ConPTY
/// strips the paste markers): from the U+200B sentinel on, keys are
/// swallowed into a buffer, and the ask resolves once it parses.
#[cfg(windows)]
#[test]
fn ask_answer_typed_as_keystrokes_resolves_the_ask() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let (mut app, _broker) = app_with_ask_broker();
    app.on_agent_event(&ask_start("c9", ask_single()));
    assert!(app.mode.is_ask());

    let payload = format!(
        "{}{}",
        crate::modes::interactive::ask::ANSWER_SENTINEL,
        r#"{"tool_call_id":"c9","answers":[{"id":"scope","value":"all","label":"Every row"}]}"#
    );
    for c in payload.chars() {
        app.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
    }
    assert!(!app.mode.is_ask(), "the ask resolved");
    assert!(app.items.iter().any(|i| matches!(
        i,
        Item::AskReceipt { pairs } if pairs.iter().any(|(_, ans)| ans == "Every row")
    )));
}

/// The capture is not sticky: a U+200B that is not followed by the sentinel
/// (a zero-width space inside ordinary pasted text) releases the panel on
/// the first divergent key, and that key is handled normally.
#[cfg(windows)]
#[test]
fn ask_capture_releases_on_a_divergent_prefix() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let (mut app, _broker) = app_with_ask_broker();
    app.on_agent_event(&ask_start("c9", ask_single()));
    app.on_key(KeyEvent::new(KeyCode::Char('\u{200b}'), KeyModifiers::NONE));
    assert!(
        app.mode.ask().unwrap().capture.is_some(),
        "armed by the sentinel's first char"
    );
    let next = crate::modes::interactive::ask::ANSWER_SENTINEL
        .chars()
        .nth(1)
        .unwrap();
    app.on_key(KeyEvent::new(KeyCode::Char(next), KeyModifiers::NONE));
    assert!(
        app.mode.ask().unwrap().capture.is_some(),
        "still a prefix of the sentinel"
    );
    app.on_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
    assert!(
        app.mode.ask().unwrap().capture.is_none(),
        "diverged: capture released"
    );
    assert!(app.mode.is_ask(), "the panel is still up and usable");
}

/// Esc (or any non-character key) while capturing hands control back to the
/// panel instead of being swallowed.
#[cfg(windows)]
#[test]
fn ask_capture_releases_on_a_non_character_key() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let (mut app, _broker) = app_with_ask_broker();
    app.on_agent_event(&ask_start("c9", ask_single()));
    app.on_key(KeyEvent::new(KeyCode::Char('\u{200b}'), KeyModifiers::NONE));
    assert!(app.mode.ask().unwrap().capture.is_some());
    app.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(app.mode.is_normal(), "Esc dismisses the panel");
}

/// A payload for a different ask is dropped without answering this one.
#[cfg(windows)]
#[test]
fn ask_capture_ignores_a_payload_for_another_ask() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let (mut app, _broker) = app_with_ask_broker();
    app.on_agent_event(&ask_start("c9", ask_single()));
    let payload = format!(
        "{}{}",
        crate::modes::interactive::ask::ANSWER_SENTINEL,
        r#"{"tool_call_id":"other","answers":[{"id":"scope","value":"all","label":"Every row"}]}"#
    );
    for c in payload.chars() {
        app.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
    }
    assert!(
        app.mode.ask().unwrap().capture.is_none(),
        "buffer released once parsed"
    );
    assert!(app.mode.is_ask(), "the ask is still pending");
}

#[test]
fn ask_user_start_without_broker_falls_back_to_tool_line() {
    let mut app = app();
    app.on_agent_event(&ask_start("1", ask_single()));
    assert!(app.mode.is_normal(), "no panel without a broker");
    assert!(matches!(app.items.last(), Some(Item::Tool { .. })));
}

#[test]
fn ask_user_bad_args_fall_back_to_tool_line() {
    let (mut app, _broker) = app_with_ask_broker();
    app.on_agent_event(&ask_start("1", serde_json::json!({ "questions": [] })));
    assert!(app.mode.is_normal());
    assert!(matches!(app.items.last(), Some(Item::Tool { .. })));
}

#[test]
fn ask_user_submit_resolves_and_closes() {
    let (mut app, _broker) = app_with_ask_broker();
    app.on_agent_event(&ask_start("1", ask_single()));
    // Enter accepts the preselected recommended option and submits.
    app.on_key(key(KeyCode::Enter));
    assert!(app.mode.is_normal(), "panel closed after submit");
    assert!(app.items.iter().any(|i| matches!(
        i,
        Item::AskReceipt { pairs } if pairs.len() == 1 && pairs[0].1 == "Filtered"
    )));
}

#[test]
fn ask_user_esc_dismisses() {
    let (mut app, _broker) = app_with_ask_broker();
    app.on_agent_event(&ask_start("1", ask_single()));
    app.on_key(key(KeyCode::Esc));
    assert!(app.mode.is_normal());
    assert!(app
        .items
        .iter()
        .any(|i| matches!(i, Item::System(t) if t.contains("dismissed"))));
}

#[test]
fn present_plan_end_is_quiet_on_success_loud_on_error() {
    let mut app = app();
    app.on_agent_event(&plan_start("1", serde_json::json!({ "plan": "x" })));
    let items_before = app.items.len();
    app.on_agent_event(&AgentEvent::ToolExecutionEnd {
        tool_call_id: "1".into(),
        tool_name: "present_plan".into(),
        result: AgentToolResult::text("Plan presented"),
        is_error: false,
    });
    assert_eq!(app.items.len(), items_before, "no ToolResult on success");
    assert_eq!(app.ledger.len(), 1, "still audited");

    app.on_agent_event(&AgentEvent::ToolExecutionEnd {
        tool_call_id: "2".into(),
        tool_name: "present_plan".into(),
        result: AgentToolResult::text("invalid present_plan arguments"),
        is_error: true,
    });
    assert!(
        matches!(
            app.items.last(),
            Some(Item::ToolResult { is_error: true, .. })
        ),
        "errors surface"
    );
}

#[test]
fn pending_plan_cleared_by_clear_new_and_mode_toggle() {
    let seed = |app: &mut App| {
        app.on_agent_event(&plan_start("1", serde_json::json!({ "plan": "x" })));
        app.end_turn();
        assert!(app.staged_plan.is_some());
    };

    let mut app = self::app();
    seed(&mut app);
    typ(&mut app, "/clear");
    assert!(matches!(
        app.on_key(key(KeyCode::Enter)),
        Action::ClearContext
    ));
    assert!(app.staged_plan.is_some());
    app.context_cleared(None);
    assert!(app.staged_plan.is_none(), "/clear drops the plan");

    let mut app = self::app();
    seed(&mut app);
    typ(&mut app, "/new");
    assert!(matches!(
        app.on_key(key(KeyCode::Enter)),
        Action::NewSession
    ));
    assert!(
        app.staged_plan.is_some(),
        "keep the previous session until open succeeds"
    );
    app.new_session_opened(None);
    assert!(app.staged_plan.is_none(), "/new drops the plan");

    let mut app = self::app();
    app.on_key(key(KeyCode::BackTab)); // enter plan mode
    seed(&mut app);
    app.on_key(key(KeyCode::BackTab)); // leave plan mode
    app.agent_mode_applied(); // the session took the list of build mode
    assert!(app.staged_plan.is_none(), "leaving plan mode drops it");
}

#[test]
fn a_refused_change_to_build_mode_keeps_the_staged_plan() {
    let mut app = app();
    app.on_key(key(KeyCode::BackTab)); // enter plan mode
    app.agent_mode_applied();
    app.on_agent_event(&plan_start("1", serde_json::json!({ "plan": "x" })));
    app.end_turn();
    assert!(app.staged_plan.is_some());
    // The session did not take the list of build mode.
    app.on_key(key(KeyCode::BackTab));
    app.agent_mode_refused("the session is not available");
    assert_eq!(app.agent_mode, AgentMode::Plan);
    assert!(app.staged_plan.is_some(), "plan mode stays, with its plan");
}

// --- the plan gate (Mode::PlanGate) ---

/// An app in plan mode with a presented plan, as it looks the moment the
/// presenting run ends (just before `PromptDone` is processed).
fn app_with_presented_plan() -> App {
    let mut app = app();
    app.on_key(key(KeyCode::BackTab)); // enter plan mode
    app.on_agent_event(&plan_start(
        "1",
        serde_json::json!({ "title": "migrate cache", "plan": "1. do it" }),
    ));
    app.end_turn();
    app
}

#[test]
fn prompt_done_opens_the_gate() {
    let mut app = app_with_presented_plan();
    assert!(app.on_prompt_done_plan_gate(), "gate opens");
    assert!(app.mode.is_plan_gate());
    assert!(app.mode.plan_gate().is_some(), "plan carried into the gate");
    assert!(app.staged_plan.is_none(), "staged slot moved into Mode");
}

#[test]
fn abort_and_mode_switch_suppress_the_gate() {
    let mut app = app_with_presented_plan();
    app.turn_aborted = true;
    assert!(!app.on_prompt_done_plan_gate(), "aborted run never gates");
    assert!(app.staged_plan.is_none(), "stale plan consumed");
    assert!(app.mode.is_normal());

    let mut app = app_with_presented_plan();
    app.agent_mode = AgentMode::Normal; // user toggled out mid-run
    assert!(!app.on_prompt_done_plan_gate());
    assert!(app.staged_plan.is_none());
}

#[test]
fn open_overlay_suppresses_the_gate_with_a_notice() {
    let mut app = app_with_presented_plan();
    app.mode = Mode::Ledger;
    assert!(!app.on_prompt_done_plan_gate(), "never hijack an overlay");
    assert!(matches!(app.mode, Mode::Ledger), "overlay untouched");
    assert!(app.staged_plan.is_none());
    assert!(
        matches!(app.items.last(), Some(Item::Notice { text, .. }) if text.contains("plan ready")),
        "manual path pointed at"
    );
}

#[test]
fn gate_holds_queued_chips_and_no_pending_is_a_noop() {
    let mut app = app_with_presented_plan();
    app.queued.push("follow-up".to_string());
    assert!(app.on_prompt_done_plan_gate());
    assert!(app.queued_held, "chips held under the gate");
    assert_eq!(app.queued.len(), 1, "chips intact");

    let mut app = self::app();
    assert!(!app.on_prompt_done_plan_gate(), "no pending plan, no gate");
    assert!(app.mode.is_normal());
}

#[test]
fn approve_flips_both_modes_and_returns_the_prompt() {
    let mut app = app_with_presented_plan();
    assert!(app.on_prompt_done_plan_gate());
    let action = app.on_key(key(KeyCode::Char('1')));
    let Action::ApprovePlan(prompt) = action else {
        panic!("expected ApprovePlan, got {action:?}");
    };
    assert!(prompt.contains("approved"));
    assert!(
        !prompt.contains("1. do it"),
        "unedited plan is NOT duplicated (already in history): {prompt}"
    );
    assert!(app.mode.is_normal());
    assert_eq!(app.agent_mode, AgentMode::Normal, "footer pill clears");
    assert!(app.staged_plan.is_none());
    assert!(!app.queued_held, "approve releases held chips");
    assert!(
        matches!(app.items.last(), Some(Item::Notice { text, .. }) if text.contains("approved"))
    );
}

#[test]
fn a_refused_approval_keeps_plan_mode() {
    let mut app = app_with_presented_plan();
    assert!(app.on_prompt_done_plan_gate());
    let action = app.on_key(key(KeyCode::Char('1')));
    assert!(matches!(action, Action::ApprovePlan(_)));
    assert_eq!(app.agent_mode, AgentMode::Normal);
    // The session did not take the list of build mode. The shell then
    // starts no run, and the terminal shows the mode of the session.
    app.agent_mode_refused("the session is not available");
    assert_eq!(app.agent_mode, AgentMode::Plan);
    assert!(app
        .items
        .iter()
        .any(|i| matches!(i, Item::Error(text) if text.contains("the mode did not change"))));
    assert!(
        matches!(app.items.last(), Some(Item::Notice { text, .. }) if text.contains("plan mode"))
    );
}

#[test]
fn approve_carries_edited_plan_verbatim() {
    let mut app = app_with_presented_plan();
    assert!(app.on_prompt_done_plan_gate());
    if let Some(plan) = app.mode.plan_gate_mut() {
        plan.plan = "REVISED: 1. do it differently".to_string();
        plan.edited = true;
    }
    let Action::ApprovePlan(prompt) = app.on_key(key(KeyCode::Char('1'))) else {
        panic!("expected ApprovePlan");
    };
    assert!(prompt.contains("WITH EDITS"));
    assert!(
        prompt.contains("REVISED: 1. do it differently"),
        "edited plan embedded verbatim: {prompt}"
    );
}

#[test]
fn dismiss_keeps_plan_mode_from_every_key() {
    for dismiss_key in [
        key(KeyCode::Char('3')),
        key(KeyCode::Esc),
        KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
    ] {
        let mut app = app_with_presented_plan();
        assert!(app.on_prompt_done_plan_gate());
        let action = app.on_key(dismiss_key);
        assert!(
            matches!(action, Action::PlanGateDismissed),
            "expected PlanGateDismissed, got {action:?}"
        );
        assert!(app.mode.is_normal(), "chooser closed");
        assert_eq!(app.agent_mode, AgentMode::Plan, "still planning");
        assert!(app.staged_plan.is_none());
        assert!(!app.should_quit, "ctrl-c in the gate never quits");
    }
}

#[test]
fn gate_ignores_other_keys_and_streaming_approve_is_a_noop() {
    let mut app = app_with_presented_plan();
    assert!(app.on_prompt_done_plan_gate());
    // Random typing does nothing — the gate is modal.
    for k in [
        key(KeyCode::Char('x')),
        key(KeyCode::Enter),
        key(KeyCode::Tab),
    ] {
        assert!(matches!(app.on_key(k), Action::None));
        assert!(app.mode.is_plan_gate());
    }
    // Defensive: approve never races a live run.
    app.start_turn();
    assert!(matches!(app.on_key(key(KeyCode::Char('1'))), Action::None));
    assert!(app.mode.is_plan_gate(), "plan kept for a real decision");
}

#[test]
fn edit_key_flags_the_editor_detour_and_keeps_the_gate() {
    for edit_key in [
        key(KeyCode::Char('2')),
        KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL),
    ] {
        let mut app = app_with_presented_plan();
        assert!(app.on_prompt_done_plan_gate());
        assert!(
            matches!(app.on_key(edit_key), Action::EditPlan),
            "shell receives Action::EditPlan"
        );
        assert!(app.mode.is_plan_gate(), "gate stays up");
    }
}

/// Shorthand for building an `App` seeded from a resumed message list
/// (fixed cwd, single model) — used by the `seed_message` replay tests
/// below.
fn app_with_messages(messages: &[Message]) -> App {
    let seeded: Vec<SeedMessage> = messages
        .iter()
        .map(|message| (message.clone(), Vec::new()))
        .collect();
    app_with_seed(&seeded)
}

/// An `App` of a resumed session: each message, with the nested calls of a
/// tool result.
fn app_with_seed(messages: &[SeedMessage]) -> App {
    let models = vec![model("m")];
    App::new(AppInit {
        models: models.clone(),
        model: models[0].clone(),
        thinking: None,
        cwd: "/work".into(),
        cwd_path: std::path::PathBuf::from("/work"),
        source_label: "direct (local)".into(),
        git_branch: None,
        session_name: None,
        initial_messages: messages,
        skills: &[],
        enable_skill_commands: true,
    })
}

fn assistant_tool_call(id: &str, name: &str, args: serde_json::Value) -> Message {
    Message::Assistant(AssistantMessage {
        content: vec![AssistantContent::ToolCall(sawyer_ai::ToolCall {
            id: id.to_string(),
            name: name.to_string(),
            arguments: args,
            thought_signature: None,
        })],
        stop_reason: StopReason::ToolUse,
        ..Default::default()
    })
}

fn tool_result(id: &str, name: &str, text: &str, is_error: bool) -> Message {
    Message::ToolResult(ToolResultMessage {
        tool_call_id: id.to_string(),
        tool_name: name.to_string(),
        content: vec![InputContent::Text(TextContent {
            text: text.to_string(),
            text_signature: None,
        })],
        details: None,
        is_error,
        timestamp: 0,
    })
}

/// An old session can hold calls of the removed `todo` tool. A call has no
/// widget, so it shows as a plain tool line with its result.
#[test]
fn resume_replays_an_old_todo_call_as_a_plain_tool_line() {
    let messages = vec![
        assistant_tool_call(
            "call-todo",
            "todo",
            serde_json::json!({ "tasks": [
                { "label": "old", "status": "done" },
                { "label": "new", "status": "active" },
            ]}),
        ),
        tool_result("call-todo", "todo", "tasks 1/2 · ▶ new", false),
    ];
    let app = app_with_messages(&messages);

    assert!(
        matches!(
            app.items.iter().find(|i| matches!(i, Item::Tool { .. })),
            Some(Item::Tool { label }) if label.starts_with("todo ")
        ),
        "the call shows as a generic tool line: {} items",
        app.items.len()
    );
    assert!(
        matches!(
            app.items.iter().find(|i| matches!(i, Item::ToolResult { .. })),
            Some(Item::ToolResult { output, is_error: false, .. }) if output.contains("tasks 1/2")
        ),
        "the result shows as a plain result line"
    );
}

#[test]
fn resume_replays_thinking_and_a_diff_from_a_pure_tool_turn() {
    // Before the fix, an assistant message with a `Thinking` block and a
    // tool call but no prose vanished entirely (`assistant_text` returned
    // "", so the whole message — thinking and tool call included — was
    // dropped by the old `_ => {}` arm).
    let messages = vec![
        Message::Assistant(AssistantMessage {
            content: vec![
                AssistantContent::Thinking(ThinkingContent {
                    thinking: "considering the fix".into(),
                    thinking_signature: None,
                    redacted: None,
                }),
                AssistantContent::ToolCall(sawyer_ai::ToolCall {
                    id: "call-1".into(),
                    name: "edit".into(),
                    arguments: serde_json::json!({
                        "path": "/work/src/lib.rs",
                        "edits": [{ "oldText": "old", "newText": "new" }],
                    }),
                    thought_signature: None,
                }),
            ],
            stop_reason: StopReason::ToolUse,
            ..Default::default()
        }),
        tool_result("call-1", "edit", "ok", false),
    ];
    let app = app_with_messages(&messages);

    assert!(
        app.items.iter().any(|i| matches!(i, Item::Thinking { .. })),
        "thinking content must survive resume"
    );
    assert!(matches!(
        app.items.iter().find(|i| matches!(i, Item::Diff { .. })),
        Some(Item::Diff { path, old, new, .. })
            if path == "src/lib.rs" && old == "old\n" && new == "new\n"
    ));
    // A successful edit is quiet — no separate `ToolResult` line.
    assert!(!app
        .items
        .iter()
        .any(|i| matches!(i, Item::ToolResult { .. })));
}

#[test]
fn resume_replays_a_collapsible_tool_call_as_a_single_result_line() {
    let messages = vec![
        assistant_tool_call(
            "call-2",
            "read",
            serde_json::json!({ "path": "/work/src/lib.rs" }),
        ),
        tool_result("call-2", "read", "line one\nline two", false),
    ];
    let app = app_with_messages(&messages);

    assert!(
        !app.items.iter().any(|i| matches!(i, Item::Tool { .. })),
        "a collapsible tool suppresses its own call line"
    );
    assert!(matches!(
        app.items.last(),
        Some(Item::ToolResult { collapsed: Some(label), summary: Some(s), is_error: false, .. })
            if label == "read src/lib.rs" && s == "2 lines"
    ));
}

#[test]
fn resume_pairs_a_bash_tool_call_with_its_command_and_result() {
    let messages = vec![
        assistant_tool_call(
            "call-3",
            "bash",
            serde_json::json!({ "command": "cargo test", "description": "run tests" }),
        ),
        tool_result("call-3", "bash", "test result: ok. 3 passed", false),
    ];
    let app = app_with_messages(&messages);

    assert!(matches!(
        app.items.last(),
        Some(Item::ToolResult { collapsed: Some(label), command: Some(cmd), summary: Some(s), .. })
            if label == "bash run tests" && cmd == "cargo test" && s == "3 passed"
    ));
}

#[test]
fn resume_replays_a_generic_tool_call_with_no_prose_and_its_result() {
    // Same "pure tool call, no text" gap as the thinking/diff test above,
    // but for a plain (non-collapsible, non-diff) tool — which used to vanish
    // along with its result.
    let messages = vec![
        assistant_tool_call(
            "call-4",
            "custom_tool",
            serde_json::json!({ "prompt": "investigate the crash" }),
        ),
        tool_result(
            "call-4",
            "custom_tool",
            "investigation complete: root cause found",
            false,
        ),
    ];
    let app = app_with_messages(&messages);

    assert!(matches!(
        app.items.iter().find(|i| matches!(i, Item::Tool { .. })),
        Some(Item::Tool { label }) if label.starts_with("custom_tool")
    ));
    assert!(matches!(
        app.items.last(),
        Some(Item::ToolResult { output, is_error: false, .. })
            if output == "investigation complete: root cause found"
    ));
}

#[test]
fn resume_does_not_replay_present_plan_as_the_live_widget_or_rearm_the_gate() {
    // A resumed session must never re-raise the plan-approval gate — the
    // plan text already lives in history (see `PendingPlan`'s doc
    // comment). Seeding `present_plan` specially, the way the live
    // `ToolExecutionStart` handler does, would repopulate `pending_plan`;
    // guard against that regression explicitly.
    let messages = vec![
        assistant_tool_call(
            "call-5",
            "present_plan",
            serde_json::json!({ "plan": "1. do the thing" }),
        ),
        tool_result("call-5", "present_plan", "", false),
    ];
    let app = app_with_messages(&messages);

    assert!(app.staged_plan.is_none());
    assert!(app.mode.is_normal());
    assert!(!app.items.iter().any(|i| matches!(i, Item::Plan { .. })));
}

#[test]
fn resume_replays_a_user_prompt_with_image_blocks_by_its_text() {
    // Mirrors the live behavior: only the text is shown (images are
    // invisible in the transcript either way) — previously the whole
    // message was dropped because only `UserContent::Text` was matched.
    let messages = vec![Message::User(UserMessage {
        content: UserContent::Blocks(vec![
            InputContent::Text(TextContent {
                text: "what's in this screenshot?".into(),
                text_signature: None,
            }),
            InputContent::Image(ImageContent {
                data: "AAAA".into(),
                mime_type: "image/png".into(),
            }),
        ]),
        timestamp: 0,
    })];
    let app = app_with_messages(&messages);

    assert!(matches!(
        app.items.last(),
        Some(Item::User(t)) if t == "what's in this screenshot?"
    ));
}

#[test]
fn result_summary_reports_bash_exit_status_and_counts() {
    // Success parses test counts, else line counts, else "done" when empty.
    assert_eq!(
        result_summary("bash", "test result: ok. 12 passed", false),
        Some("12 passed".to_string())
    );
    assert_eq!(
        result_summary("bash", "line one\nline two", false),
        Some("2 lines".to_string())
    );
    assert_eq!(result_summary("bash", "", false), Some("done".to_string()));
    // Failure parses the status line the bash tool appends to the output.
    assert_eq!(
        result_summary("bash", "error output\n\nCommand exited with code 101", true),
        Some("exited with code 101".to_string())
    );
    assert_eq!(
        result_summary("bash", "early\n\nCommand timed out after 30 seconds", true),
        Some("timed out after 30s".to_string())
    );
    assert_eq!(
        result_summary("bash", "partial\n\nCommand aborted", true),
        Some("aborted".to_string())
    );
    // An error with no recognizable status line falls back gracefully.
    assert_eq!(
        result_summary("bash", "just some error text", true),
        Some("exited error".to_string())
    );
    // grep counts real `path:line:` matches and distinct files.
    assert_eq!(
        result_summary("grep", "a.rs:1: hit\n\nb.rs:2: hit\nc.rs:3: hit", false),
        Some("3 matches in 3 files".to_string())
    );
    assert_eq!(
        result_summary("grep", "only.rs:1: hit", false),
        Some("1 match in 1 file".to_string())
    );
    // read reports a line count; unknown/edit have no summary on success.
    assert_eq!(
        result_summary("read", "line one\nline two", false),
        Some("2 lines".to_string())
    );
    assert_eq!(result_summary("edit", "anything", false), None);
    assert_eq!(result_summary("mystery", "anything", false), None);
}

#[test]
fn bash_is_collapsible() {
    assert!(is_collapsible_tool("bash"));
    assert!(is_collapsible_tool("read"));
    assert!(!is_collapsible_tool("edit"));
    assert!(!is_collapsible_tool("write"));
}

#[test]
fn strip_bash_status_drops_only_the_trailing_status() {
    // The appended status (and its blank separator) is removed.
    assert_eq!(
        strip_bash_status("boom\n\nCommand exited with code 1"),
        "boom"
    );
    assert_eq!(
        strip_bash_status("slow\n\nCommand timed out after 5 seconds"),
        "slow"
    );
    // A status-looking line the command itself printed earlier is kept when
    // it isn't the final line.
    assert_eq!(
        strip_bash_status("Command aborted\nmore real output\n\nCommand exited with code 2"),
        "Command aborted\nmore real output"
    );
    // No recognizable status: returned as-is (trailing newlines trimmed).
    assert_eq!(strip_bash_status("plain output\n"), "plain output");
}

#[test]
fn read_range_derives_github_style_anchors() {
    let r = |v: serde_json::Value| read_range(&v);
    // Whole-file read: no range.
    assert_eq!(r(serde_json::json!({ "path": "x" })), None);
    // offset + limit: closed anchor range.
    assert_eq!(
        r(serde_json::json!({ "offset": 45, "limit": 75 })),
        Some("L45-L119".to_string())
    );
    // offset only: runs to end of file.
    assert_eq!(
        r(serde_json::json!({ "offset": 45 })),
        Some("L45-end".to_string())
    );
    // limit only: starts at line 1.
    assert_eq!(
        r(serde_json::json!({ "limit": 20 })),
        Some("L1-L20".to_string())
    );
    // Degenerate zero limit is ignored.
    assert_eq!(r(serde_json::json!({ "limit": 0 })), None);
}

#[test]
fn thinking_stream_collects_and_finalizes() {
    let mut app = app();
    app.on_agent_event(&AgentEvent::MessageUpdate {
        assistant_message_event: Box::new(AssistantMessageEvent::ThinkingDelta {
            delta: "pondering".into(),
            content_index: 0,
        }),
    });
    assert_eq!(
        app.active_turn.as_ref().and_then(|t| t.thinking.as_deref()),
        Some("pondering")
    );
    let msg = Message::Assistant(AssistantMessage {
        content: vec![
            AssistantContent::Thinking(sawyer_ai::ThinkingContent {
                thinking: "pondering".into(),
                ..Default::default()
            }),
            AssistantContent::Text(TextContent {
                text: "answer".into(),
                text_signature: None,
            }),
        ],
        stop_reason: StopReason::Stop,
        ..Default::default()
    });
    app.on_agent_event(&AgentEvent::MessageEnd { message: msg });
    assert!(app
        .active_turn
        .as_ref()
        .is_none_or(|t| t.thinking.is_none()));
    assert!(app.items.iter().any(|i| matches!(i, Item::Thinking { .. })));
}

#[test]
fn at_file_autocomplete_completes_on_tab() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(dir.path().join("src/lexer.rs"), "").unwrap();
    let models = vec![model("m")];
    let mut app = App::new(AppInit {
        models: models.clone(),
        model: models[0].clone(),
        thinking: None,
        cwd: "/work".into(),
        cwd_path: dir.path().to_path_buf(),
        source_label: "direct (local)".into(),
        git_branch: None,
        session_name: None,
        initial_messages: &[],
        skills: &[],
        enable_skill_commands: true,
    });
    typ(&mut app, "see ");
    assert!(matches!(
        app.on_key(key(KeyCode::Char('@'))),
        Action::LoadFileIndex
    ));
    app.set_file_index(super::super::file_complete::collect_paths(dir.path()));
    typ(&mut app, "lex");
    assert!(app.mention_open(), "mention popup should be open");
    app.on_key(key(KeyCode::Tab));
    assert_eq!(app.editor.text(), "see @src/lexer.rs ");
    assert!(!app.mention_open());
}

#[test]
fn mention_matches_carry_highlight_positions() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(dir.path().join("src/lexer.rs"), "").unwrap();
    let models = vec![model("m")];
    let mut app = App::new(AppInit {
        models: models.clone(),
        model: models[0].clone(),
        thinking: None,
        cwd: "/work".into(),
        cwd_path: dir.path().to_path_buf(),
        source_label: "direct (local)".into(),
        git_branch: None,
        session_name: None,
        initial_messages: &[],
        skills: &[],
        enable_skill_commands: true,
    });
    app.set_file_index(super::super::file_complete::collect_paths(dir.path()));
    typ(&mut app, "see @lex");
    assert!(app.mention_open());
    // The top match records the matched char indices for highlighting…
    let first = &app.mention.as_ref().unwrap().matches[0];
    assert!(
        !first.positions.is_empty(),
        "matched chars are recorded for the highlight"
    );
    // …and Tab still inserts exactly the completed path (highlight is render-only).
    app.on_key(key(KeyCode::Tab));
    assert_eq!(app.editor.text(), "see @src/lexer.rs ");
}

#[test]
fn copy_command_returns_last_reply() {
    let mut app = app();
    app.last_reply = Some("the answer".to_string());
    typ(&mut app, "/copy");
    let action = app.on_key(key(KeyCode::Enter));
    assert!(matches!(action, Action::CopyLast(t) if t == "the answer"));
}

#[test]
fn name_command_waits_for_the_session_write() {
    let mut app = app();
    typ(&mut app, "/name My Work");
    let action = app.on_key(key(KeyCode::Enter));
    assert!(matches!(action, Action::SetName(n) if n == "My Work"));
    assert!(app.session_name.is_none());
}

#[test]
fn yank_after_kill_via_keys() {
    let mut app = app();
    typ(&mut app, "hello");
    app.on_key(ctrl(KeyCode::Char('u'))); // kill to start -> editor empty, ring has "hello"
    assert!(app.editor.is_empty());
    app.on_key(ctrl(KeyCode::Char('y'))); // yank
    assert_eq!(app.editor.text(), "hello");
}

#[test]
fn alt_backspace_kills_previous_word() {
    let mut app = app();
    typ(&mut app, "hello world");
    let action = app.on_key(alt(KeyCode::Backspace));
    assert!(matches!(action, Action::None));
    assert_eq!(app.editor.text(), "hello ");
    // The killed word landed on the kill ring, so Ctrl-Y restores it.
    app.on_key(ctrl(KeyCode::Char('y')));
    assert_eq!(app.editor.text(), "hello world");
}

#[test]
fn home_and_end_move_to_line_edges() {
    let mut app = app();
    typ(&mut app, "hello world");
    app.on_key(key(KeyCode::Home));
    assert_eq!(app.editor.cursor(), (0, 0));
    app.on_key(key(KeyCode::End));
    assert_eq!(app.editor.cursor(), (0, 11));
}

#[test]
fn mentions_in_extracts_tokens() {
    let m = App::mentions_in("look at @src/a.rs and @b.rs please");
    assert_eq!(m, vec!["src/a.rs".to_string(), "b.rs".to_string()]);
}

#[test]
fn take_user_content_attaches_pending_images() {
    let mut app = app();
    app.pending_images.push(ImageContent {
        data: "AAAA".into(),
        mime_type: "image/png".into(),
    });
    let content = app.take_user_content("look".into());
    match content {
        UserContent::Blocks(blocks) => {
            assert_eq!(blocks.len(), 2);
            assert!(matches!(blocks[0], InputContent::Text(_)));
            assert!(matches!(blocks[1], InputContent::Image(_)));
        }
        _ => panic!("expected Blocks"),
    }
    assert!(app.pending_images.is_empty());
}

// --- sub-agent reducer (S5) ---

use sawyer_subagents::AgentInvocation;

/// Build a `ToolExecutionUpdate` carrying a `kind:"subagent"` details payload
/// (the shape `sawyer_subagents::progress` emits).
fn subagent_update(id: &str, status: &str, turns: u64, tokens: u64) -> AgentEvent {
    let mut result = AgentToolResult::text("");
    result.details = serde_json::json!({
        "kind": "subagent",
        "id": id,
        "type": "Explore",
        "displayName": "Explore",
        "description": "find auth files",
        "status": status,
        "turns": turns,
        "maxTurns": 30,
        "toolUses": 2,
        "tokens": tokens,
        "activeTools": ["grep"],
        "durationMs": 0,
        "sessionPath": null,
    });
    AgentEvent::ToolExecutionUpdate {
        tool_call_id: format!("tc-{id}"),
        tool_name: "Agent".into(),
        args: serde_json::json!({}),
        partial_result: result,
    }
}

#[test]
fn subagent_details_upsert_a_view_not_streaming_tool() {
    let mut app = app();
    app.on_agent_event(&subagent_update("a1", "running", 3, 1234));
    // The single-slot `tool_output` is untouched; the view lives in the
    // concurrent reducer state instead.
    assert!(app
        .active_turn
        .as_ref()
        .is_none_or(|t| t.tool_output.is_none()));
    assert_eq!(app.subagents.len(), 1);
    let v = &app.subagents[0];
    assert_eq!(v.id, "a1");
    assert_eq!(v.agent_type, "Explore");
    assert_eq!(v.description, "find auth files");
    assert_eq!(v.status, SubagentStatus::Running);
    assert_eq!(v.turns, 3);
    assert_eq!(v.max_turns, Some(30));
    assert_eq!(v.tool_uses, 2);
    assert_eq!(v.tokens, 1234);
    assert_eq!(v.active_tools, vec!["grep".to_string()]);
    assert!(app.has_active_subagents());

    // A second update for the same id upserts in place (no duplicate row).
    app.on_agent_event(&subagent_update("a1", "running", 4, 2000));
    assert_eq!(app.subagents.len(), 1);
    assert_eq!(app.subagents[0].turns, 4);
    assert_eq!(app.subagents[0].tokens, 2000);
}

#[test]
fn two_ids_produce_two_concurrent_views() {
    // Proves the single-slot `streaming_tool` bug is fixed: two distinct
    // sub-agents are tracked side by side.
    let mut app = app();
    app.on_agent_event(&subagent_update("a1", "running", 1, 100));
    app.on_agent_event(&subagent_update("a2", "running", 1, 200));
    assert_eq!(app.subagents.len(), 2);
    let ids: Vec<&str> = app.subagents.iter().map(|v| v.id.as_str()).collect();
    assert_eq!(ids, vec!["a1", "a2"]);
}

#[test]
fn terminal_details_update_removes_the_foreground_view() {
    // The foreground `Agent` tool streams a final progress update carrying a
    // terminal status (runner.rs fires `progress()` after the run finishes).
    // That update must prune the live view — not upsert it — so a completed
    // foreground sub-agent doesn't leak into `subagents` or render as a
    // spinning ghost row when another sub-agent is still active (§10).
    let mut app = app();
    app.on_agent_event(&subagent_update("a1", "running", 3, 1234));
    assert_eq!(app.subagents.len(), 1);
    assert!(app.has_active_subagents());

    // A concurrent sibling keeps the widget alive while `a1` finishes first.
    app.on_agent_event(&subagent_update("a2", "running", 1, 500));
    assert_eq!(app.subagents.len(), 2);

    // `a1`'s terminal update drops only its view; `a2` keeps running.
    app.on_agent_event(&subagent_update("a1", "completed", 5, 4000));
    let ids: Vec<&str> = app.subagents.iter().map(|v| v.id.as_str()).collect();
    assert_eq!(ids, vec!["a2"], "the completed foreground view is pruned");
    assert!(app.has_active_subagents());

    // The remaining sibling's terminal update empties the state entirely.
    app.on_agent_event(&subagent_update("a2", "error", 2, 600));
    assert!(app.subagents.is_empty());
    assert!(!app.has_active_subagents());
}

#[test]
fn non_subagent_tool_update_still_feeds_streaming_tool() {
    // Guard: a plain tool's text update keeps the existing preview behavior.
    let mut app = app();
    app.on_agent_event(&AgentEvent::ToolExecutionUpdate {
        tool_call_id: "1".into(),
        tool_name: "bash".into(),
        args: serde_json::json!({}),
        partial_result: AgentToolResult::text("building…"),
    });
    assert_eq!(
        app.active_turn
            .as_ref()
            .and_then(|t| t.tool_output.as_deref()),
        Some("building…")
    );
    assert!(app.subagents.is_empty());
}

#[test]
fn complete_subagent_removes_view_and_pushes_notification() {
    let mut app = app();
    app.on_agent_event(&subagent_update("a1", "running", 3, 1234));
    assert!(app.has_active_subagents());

    let mut record = SubagentRecord::new(
        "a1".into(),
        "Explore".into(),
        "Explore".into(),
        "find auth files".into(),
        SubagentStatus::Completed,
        AgentInvocation::default(),
        0,
    );
    record.result = Some("found it in auth.rs".into());
    record.completed_at = Some(4100);
    app.complete_subagent(&record);

    // The live view is gone…
    assert!(app.subagents.is_empty());
    assert!(!app.has_active_subagents());
    // …and a themed notification Item was pushed.
    match app.items.last() {
        Some(Item::SubagentNotification {
            display_name,
            status,
            result_preview,
            ..
        }) => {
            assert_eq!(display_name, "Explore");
            assert_eq!(*status, SubagentStatus::Completed);
            assert_eq!(result_preview.as_deref(), Some("found it in auth.rs"));
        }
        other => panic!(
            "expected SubagentNotification, got {}",
            if other.is_some() {
                "another item"
            } else {
                "nothing"
            }
        ),
    }
}

#[test]
fn has_active_subagents_tracks_queued_and_removal() {
    let mut app = app();
    assert!(!app.has_active_subagents());
    app.on_agent_event(&subagent_update("q1", "queued", 0, 0));
    assert!(app.has_active_subagents(), "queued counts as active");
    app.remove_subagent("q1");
    assert!(!app.has_active_subagents());
}

#[test]
fn ctrl_a_cycles_focus_across_running_then_back_to_parent() {
    // a1 running, a2 queued, a3 running. Ctrl-A cycles across the *running* pair
    // only (skipping queued a2), then wraps back to the parent (None) before
    // restarting at a1.
    let mut app = app();
    app.on_agent_event(&subagent_update("a1", "running", 1, 100));
    app.on_agent_event(&subagent_update("a2", "queued", 0, 0));
    app.on_agent_event(&subagent_update("a3", "running", 1, 300));

    app.on_key(ctrl(KeyCode::Char('a')));
    assert_eq!(app.focused_subagent.as_deref(), Some("a1"));
    app.on_key(ctrl(KeyCode::Char('a')));
    assert_eq!(
        app.focused_subagent.as_deref(),
        Some("a3"),
        "skips queued a2"
    );
    app.on_key(ctrl(KeyCode::Char('a')));
    assert_eq!(
        app.focused_subagent, None,
        "after the last running agent, focus returns to the parent"
    );
    app.on_key(ctrl(KeyCode::Char('a')));
    assert_eq!(
        app.focused_subagent.as_deref(),
        Some("a1"),
        "then restarts at the first running agent"
    );
    // The queued sub-agent is never a focus target at any step.
    assert_ne!(app.focused_subagent.as_deref(), Some("a2"));
}

#[test]
fn entered_agent_enter_steers_that_child_not_the_parent() {
    // Entering a running sub-agent (Ctrl-A) reroutes Enter to steer *it*.
    let mut app = app();
    app.on_agent_event(&subagent_update("a1", "running", 1, 100));
    app.on_key(ctrl(KeyCode::Char('a')));
    assert_eq!(app.focused_subagent.as_deref(), Some("a1"));

    typ(&mut app, "look at the manager");
    let action = app.on_key(key(KeyCode::Enter));
    match action {
        Action::SteerSubagent { id, text } => {
            assert_eq!(id, "a1");
            assert_eq!(text, "look at the manager");
        }
        other => panic!("expected SteerSubagent, got {other:?}"),
    }
    // The steer is echoed into the transcript (attributed to the child).
    assert!(matches!(app.items.last(), Some(Item::User(t)) if t.contains("look at the manager")));
}

#[test]
fn esc_exits_entered_focus_back_to_parent() {
    let mut app = app();
    app.on_agent_event(&subagent_update("a1", "running", 1, 100));
    app.on_key(ctrl(KeyCode::Char('a')));
    assert_eq!(app.focused_subagent.as_deref(), Some("a1"));
    app.on_key(key(KeyCode::Esc));
    assert_eq!(app.focused_subagent, None, "Esc returns to the parent");
}

#[test]
fn ctrl_a_skips_terminal_and_is_noop_when_none_running() {
    // No running sub-agent (only a queued one): Ctrl-A falls through to the
    // emacs beginning-of-line binding and leaves focus untouched.
    let mut app = app();
    app.on_agent_event(&subagent_update("q1", "queued", 0, 0));
    typ(&mut app, "abc");
    app.on_key(ctrl(KeyCode::Char('a')));
    assert_eq!(
        app.focused_subagent, None,
        "no focus target while none running"
    );
}

#[test]
fn focus_survives_reordering_upsert() {
    // Focus is stored by id, so vec reordering and in-place upserts don't
    // move it off the intended sub-agent.
    let mut app = app();
    app.on_agent_event(&subagent_update("a1", "running", 1, 100));
    app.on_agent_event(&subagent_update("a2", "running", 1, 200));
    app.on_key(ctrl(KeyCode::Char('a')));
    app.on_key(ctrl(KeyCode::Char('a')));
    assert_eq!(app.focused_subagent.as_deref(), Some("a2"));

    // Reorder the backing vec: focus (by id) is unaffected.
    app.subagents.reverse();
    assert_eq!(app.focused_subagent.as_deref(), Some("a2"));
    assert_eq!(app.focused_subagent_view().unwrap().id, "a2");

    // A progress upsert for the *other* agent likewise doesn't disturb focus.
    app.on_agent_event(&subagent_update("a1", "running", 5, 999));
    assert_eq!(app.focused_subagent.as_deref(), Some("a2"));
}

#[test]
fn focus_advances_then_clears_on_removal() {
    // Removing the focused agent advances to the next running one, then to
    // None once the fleet empties — via both direct removal and a terminal
    // details update (which routes through `remove_subagent`).
    let mut app = app();
    app.on_agent_event(&subagent_update("a1", "running", 1, 100));
    app.on_agent_event(&subagent_update("a2", "running", 1, 200));
    app.on_key(ctrl(KeyCode::Char('a')));
    assert_eq!(app.focused_subagent.as_deref(), Some("a1"));

    app.remove_subagent("a1");
    assert_eq!(app.focused_subagent.as_deref(), Some("a2"), "advances");
    app.remove_subagent("a2");
    assert_eq!(app.focused_subagent, None, "clears when empty");

    // A terminal-status details update for the focused agent advances the
    // same way (it prunes the view through `remove_subagent`).
    app.on_agent_event(&subagent_update("b1", "running", 1, 100));
    app.on_agent_event(&subagent_update("b2", "running", 1, 200));
    app.on_key(ctrl(KeyCode::Char('a')));
    assert_eq!(app.focused_subagent.as_deref(), Some("b1"));
    app.on_agent_event(&subagent_update("b1", "completed", 2, 300));
    assert_eq!(app.focused_subagent.as_deref(), Some("b2"));
}

#[test]
fn parent_retry_surfaces_warn_notice_and_max_turns_system() {
    let mut app = app();
    app.on_agent_event(&AgentEvent::Retry {
        attempt: 2,
        max_attempts: 5,
        delay_ms: 750,
        error_message: "timeout".into(),
    });
    match app.items.last() {
        Some(Item::Notice { text, tone }) => {
            assert!(matches!(tone, NoticeTone::Warn));
            assert!(text.contains("retrying"));
            assert!(text.contains('2'));
            assert!(text.contains('5'));
            assert!(text.contains("750"));
        }
        other => panic!(
            "expected a Warn Notice, got {}",
            if other.is_some() {
                "another item"
            } else {
                "no item"
            }
        ),
    }
    app.on_agent_event(&AgentEvent::MaxTurns { max_turns: 100 });
    assert!(matches!(app.items.last(), Some(Item::System(t)) if t.contains("turn limit")));
}

/// A cut-off reply must be visibly cut off. Silence here is what let a
/// truncated answer pass for a finished one.
#[test]
fn truncated_turn_surfaces_a_warn_notice() {
    let mut app = app();
    app.on_agent_event(&AgentEvent::Truncated {
        max_tokens: Some(8192),
        has_text: true,
    });
    match app.items.last() {
        Some(Item::Notice { text, tone }) => {
            assert!(matches!(tone, NoticeTone::Warn));
            assert!(text.contains("output limit"), "{text}");
            assert!(text.contains("8192"), "{text}");
            assert!(text.contains("incomplete"), "{text}");
        }
        _ => panic!("expected a Warn Notice"),
    }

    // No text at all is the severe case and reads differently.
    app.on_agent_event(&AgentEvent::Truncated {
        max_tokens: None,
        has_text: false,
    });
    match app.items.last() {
        Some(Item::Notice { text, .. }) => {
            assert!(text.contains("before writing an answer"), "{text}");
            // No cap was set, so none is quoted.
            assert!(!text.contains('('), "{text}");
        }
        _ => panic!("expected a Warn Notice"),
    }
}

#[test]
fn automatic_compaction_preserves_its_clock_and_interrupts_the_turn() {
    let mut app = app();
    app.start_turn();
    let turn_start = app.active_turn.as_ref().expect("turn").started;
    app.on_agent_event(&AgentEvent::CompactionStart { overflow: false });
    let status = app
        .active_turn
        .as_mut()
        .expect("turn")
        .compaction
        .as_mut()
        .expect("status");
    assert!(!status.overflow);
    status.started -= std::time::Duration::from_secs(3);
    let started = status.started;
    app.on_agent_event(&AgentEvent::CompactionStart { overflow: true });
    let turn = app.active_turn.as_ref().expect("turn");
    assert_eq!(turn.started, turn_start);
    let status = turn.compaction.as_ref().expect("status");
    assert_eq!(status.started, started);
    assert!(status.overflow);
    assert!(!app.is_compacting());
    assert!(matches!(app.on_key(key(KeyCode::Esc)), Action::Abort));
    app.end_turn();
    app.start_turn();
    assert!(app
        .active_turn
        .as_ref()
        .expect("next turn")
        .compaction
        .is_none());
}

#[test]
fn automatic_compaction_ends_on_result_error_or_resumed_output() {
    for event in [
        AgentEvent::Compaction {
            tokens_before: 1200,
            tokens_after: 800,
            omitted_messages: 0,
            truncated_items: 0,
        },
        AgentEvent::CompactionFailed {
            error: "unavailable".into(),
        },
        AgentEvent::MessageStart {
            message: Message::Assistant(AssistantMessage::default()),
        },
        AgentEvent::MessageUpdate {
            assistant_message_event: Box::new(AssistantMessageEvent::TextDelta {
                delta: "answer".into(),
                content_index: 0,
            }),
        },
        AgentEvent::ToolExecutionStart {
            tool_call_id: "1".into(),
            tool_name: "read".into(),
            args: serde_json::json!({"path":"a.rs"}),
        },
        AgentEvent::RunError {
            error: "failed".into(),
        },
    ] {
        let mut app = app();
        app.start_turn();
        app.on_agent_event(&AgentEvent::CompactionStart { overflow: false });
        app.on_agent_event(&event);
        assert!(
            app.active_turn.as_ref().expect("turn").compaction.is_none(),
            "{event:?}"
        );
    }
}

#[test]
fn compact_clears_the_composer_and_popup_before_dispatch() {
    let mut app = app();
    let count = app.items.len();
    typ(&mut app, "/compact");
    assert!(app.popup_open());
    assert!(matches!(
        app.on_key(key(KeyCode::Enter)),
        Action::Compact(None)
    ));
    assert!(app.editor.is_empty());
    assert!(!app.popup_open());
    assert!(!app.is_compacting());
    assert!(
        matches!(submit_line(&mut app, "/compact keep paths"), Action::Compact(Some(s)) if s == "keep paths")
    );
    assert_eq!(app.items.len(), count, "no static progress line");

    app.start_turn();
    assert!(matches!(
        submit_line(&mut app, "/compact now"),
        Action::None
    ));
    assert!(
        matches!(app.items.last(), Some(Item::Error(text)) if text == "stop the current run before using /compact")
    );
}

#[test]
fn manual_compaction_defers_drafts_until_completion() {
    let mut app = app();
    app.start_manual_compaction();
    assert!(app.is_compacting());
    assert!(!app.is_streaming());
    typ(&mut app, "first");
    assert!(matches!(app.on_key(key(KeyCode::Enter)), Action::None));
    typ(&mut app, "second");
    assert!(matches!(app.on_key(key(KeyCode::Tab)), Action::None));
    assert!(app.editor.is_empty());
    assert!(matches!(app.on_key(key(KeyCode::Enter)), Action::None));
    assert_eq!(app.queued, ["first", "second"]);
    app.on_key(key(KeyCode::Backspace));
    assert_eq!(app.editor.text(), "second");
    assert_eq!(app.queued, ["first"]);
    assert!(matches!(
        app.on_key(ctrl(KeyCode::Char('c'))),
        Action::CancelCompaction
    ));
    assert!(
        app.is_compacting(),
        "wait for the worker before admitting input"
    );
    super::super::ManualCompactionOutcome::Cancelled.apply(&mut app);
    assert!(!app.is_compacting());
    assert!(!app.turn_aborted);
    assert!(app.queued_held);
    assert_eq!(app.queued, ["first"]);
    assert_eq!(app.editor.text(), "second");
    assert!(
        matches!(app.items.last(), Some(Item::Notice { text, tone: NoticeTone::Calm }) if text == "compaction cancelled — full context kept")
    );
    app.editor.clear();
    assert!(matches!(
        app.on_key(key(KeyCode::Enter)),
        Action::FlushQueued
    ));
}

#[test]
fn manual_compaction_esc_closes_completion_and_focus_before_cancelling() {
    let mut app = app();
    app.start_manual_compaction();
    typ(&mut app, "/co");
    assert!(app.popup_open());
    assert!(matches!(app.on_key(key(KeyCode::Esc)), Action::None));
    assert!(!app.popup_open());
    app.editor.clear();
    app.set_file_index(vec!["foo.rs".into()]);
    typ(&mut app, "@fo");
    assert!(app.mention_open());
    assert!(matches!(app.on_key(key(KeyCode::Esc)), Action::None));
    assert!(!app.mention_open());
    app.focused_subagent = Some("child".into());
    assert!(matches!(app.on_key(key(KeyCode::Esc)), Action::None));
    assert!(app.focused_subagent.is_none());
    assert!(matches!(
        app.on_key(key(KeyCode::Esc)),
        Action::CancelCompaction
    ));
    assert_eq!(app.editor.text(), "@fo");
    app.mode = Mode::Ledger;
    assert!(matches!(
        app.on_key(ctrl(KeyCode::Char('c'))),
        Action::CancelCompaction
    ));
    assert!(app.mode.is_normal());
    super::super::ManualCompactionOutcome::Cancelled.apply(&mut app);
    assert!(!app.queued_held);
}

#[test]
fn manual_compaction_blocks_session_writes_but_allows_read_only_commands() {
    let mut app = app_with_skills(&[skill("fix", "fix", false)], true);
    app.start_manual_compaction();
    for command in [
        "/compact more",
        "/clear",
        "/new",
        "/resume",
        "/fork",
        "/name other",
        "/thinking off",
        "/model other",
        "/plan",
        "/fix",
    ] {
        assert!(matches!(submit_line(&mut app, command), Action::None));
        assert!(
            matches!(app.items.pop(), Some(Item::Error(text)) if text == "wait for compaction to finish or press Esc to cancel"),
            "{command}"
        );
    }
    assert!(matches!(
        submit_line(&mut app, "/session"),
        Action::SessionInfo
    ));
    assert!(matches!(submit_line(&mut app, "/context"), Action::None));
    assert!(matches!(app.items.last(), Some(Item::Context(_))));
    assert!(app.queued.is_empty());
    assert!(app.is_compacting());
}

#[test]
fn compaction_event_renders_calm_notice_with_reclaimed() {
    let mut app = app();
    app.on_agent_event(&AgentEvent::Compaction {
        tokens_before: 1200,
        tokens_after: 800,
        omitted_messages: 0,
        truncated_items: 0,
    });
    match app.items.last() {
        Some(Item::Notice { text, tone }) => {
            assert!(matches!(tone, NoticeTone::Calm));
            assert!(text.contains("1200"));
            assert!(text.contains("800"));
            assert!(text.contains("400"), "reclaimed delta shown: {text}");
        }
        _ => panic!("expected a calm Notice"),
    }
}

#[test]
fn compaction_omission_and_failure_render_warn_notices() {
    let mut app = app();
    app.on_agent_event(&AgentEvent::Compaction {
        tokens_before: 1200,
        tokens_after: 800,
        omitted_messages: 3,
        truncated_items: 2,
    });
    match app.items.last() {
        Some(Item::Notice { text, tone }) => {
            assert!(matches!(tone, NoticeTone::Warn));
            assert!(text.contains("3 messages left out"), "{text}");
        }
        _ => panic!("expected a Warn Notice"),
    }
    app.on_agent_event(&AgentEvent::CompactionFailed {
        error: "model returned an empty summary".to_string(),
    });
    match app.items.last() {
        Some(Item::Notice { text, tone }) => {
            assert!(matches!(tone, NoticeTone::Warn));
            assert!(text.contains("full context kept"), "{text}");
        }
        _ => panic!("expected a Warn Notice"),
    }
}

#[test]
fn context_estimator_buckets_by_category_and_reports_headroom() {
    let items = vec![
        Item::User("x".repeat(40)), // 40/4 = 10
        Item::Assistant {
            lines: vec![Line::from("y".repeat(80))],
            marker: true,
        }, // 80/4 = 20
        Item::Thinking {
            rendered: vec![Line::from("z".repeat(16))],
            secs: None,
            count: 1,
        }, // 16/4 = 4
        Item::ToolResult {
            output: "w".repeat(24), // 24/4 = 6
            is_error: false,
            summary: None,
            collapsed: None,
            command: None,
            detail: ToolDetail::Plain,
        },
        Item::System("ignored".into()),
    ];
    let est = estimate_context(&items, 1000, 250);
    assert_eq!(est.user, 10);
    assert_eq!(est.assistant, 20);
    assert_eq!(est.thinking, 4);
    assert_eq!(est.tool, 6);
    assert_eq!(est.total, 40);
    assert_eq!(est.context_window, 1000);
    assert_eq!(est.percent, 25);
    assert_eq!(est.headroom, 750);
}

#[test]
fn context_command_pushes_context_item() {
    let mut app = app();
    assert!(matches!(submit_line(&mut app, "/context"), Action::None));
    assert!(matches!(app.items.last(), Some(Item::Context(_))));
}

// --- M2: status-line phase + token counter ---

#[test]
fn tool_phase_verb_formats_gerund_verbs() {
    assert_eq!(
        tool_phase_verb("read", &serde_json::json!({ "path": "src/lex.rs" })),
        "reading lex.rs"
    );
    assert_eq!(
        tool_phase_verb("edit", &serde_json::json!({ "path": "crates/cli/view.rs" })),
        "editing view.rs"
    );
    assert_eq!(
        tool_phase_verb("bash", &serde_json::json!({ "command": "cargo test" })),
        "running bash"
    );
    assert_eq!(
        tool_phase_verb("grep", &serde_json::json!({ "pattern": "TODO" })),
        "searching"
    );
    assert_eq!(
        tool_phase_verb("mystery", &serde_json::json!({})),
        "running mystery"
    );
}

#[test]
fn tool_start_sets_active_tool_cleared_on_end() {
    let mut app = app();
    app.on_agent_event(&AgentEvent::ToolExecutionStart {
        tool_call_id: "1".into(),
        tool_name: "edit".into(),
        args: serde_json::json!({
            "path": "a.rs",
            "edits": [{ "oldText": "x", "newText": "y" }],
        }),
    });
    assert_eq!(
        app.active_turn
            .as_ref()
            .and_then(|t| t.active_tool.as_deref()),
        Some("editing a.rs")
    );
    app.on_agent_event(&AgentEvent::ToolExecutionEnd {
        tool_call_id: "1".into(),
        tool_name: "edit".into(),
        result: AgentToolResult::text(""),
        is_error: false,
    });
    assert!(app
        .active_turn
        .as_ref()
        .is_none_or(|t| t.active_tool.is_none()));
}

#[test]
fn turn_token_counter_accumulates_across_deltas() {
    let mut app = app();
    // `started` is None, so no sampling occurs and `turn_chars`
    // accumulates deterministically (the sparkline stays empty).
    for _ in 0..3 {
        app.on_agent_event(&AgentEvent::MessageUpdate {
            assistant_message_event: Box::new(AssistantMessageEvent::TextDelta {
                delta: "abcdefgh".into(),
                content_index: 0,
            }),
        });
    }
    let turn = app.active_turn.as_ref().unwrap();
    assert_eq!(turn.turn_chars, 24);
    assert_eq!(turn.turn_chars / 4, 6);
    assert!(turn.rate_samples.is_empty());
}

// --- M7: tool ledger overlay ---

#[test]
fn ledger_records_one_entry_per_tool_end_with_is_error() {
    // Every `ToolExecutionEnd` records a ledger entry, even with no preceding
    // Start (the label then falls back to the tool name).
    let mut app = app();
    app.on_agent_event(&AgentEvent::ToolExecutionEnd {
        tool_call_id: "1".into(),
        tool_name: "bash".into(),
        result: AgentToolResult::text("out"),
        is_error: false,
    });
    app.on_agent_event(&AgentEvent::ToolExecutionEnd {
        tool_call_id: "2".into(),
        tool_name: "bash".into(),
        result: AgentToolResult::text("boom"),
        is_error: true,
    });
    assert_eq!(app.ledger.len(), 2);
    assert!(!app.ledger[0].is_error);
    assert!(app.ledger[1].is_error);
    // No Start seen → the label is the bare tool name.
    assert_eq!(app.ledger[0].label, "bash");
}

#[test]
fn ledger_start_end_uses_format_tool_call_label() {
    let mut app = app();
    app.on_agent_event(&AgentEvent::ToolExecutionStart {
        tool_call_id: "1".into(),
        tool_name: "read".into(),
        args: serde_json::json!({ "path": "src/x" }),
    });
    app.on_agent_event(&AgentEvent::ToolExecutionEnd {
        tool_call_id: "1".into(),
        tool_name: "read".into(),
        result: AgentToolResult::text("a\nb"),
        is_error: false,
    });
    assert_eq!(app.ledger.len(), 1);
    // The rich `format_tool_call` one-liner was stashed at Start and drained.
    assert_eq!(app.ledger[0].label, "read src/x");
}

#[test]
fn ledger_fail_only_filter_yields_only_errors() {
    let mut app = app();
    app.on_agent_event(&AgentEvent::ToolExecutionEnd {
        tool_call_id: "1".into(),
        tool_name: "bash".into(),
        result: AgentToolResult::text("out"),
        is_error: false,
    });
    app.on_agent_event(&AgentEvent::ToolExecutionEnd {
        tool_call_id: "2".into(),
        tool_name: "bash".into(),
        result: AgentToolResult::text("boom"),
        is_error: true,
    });
    assert_eq!(app.ledger_matches().len(), 2);
    app.ledger_fail_only = true;
    let matches = app.ledger_matches();
    assert_eq!(matches.len(), 1);
    assert!(matches.iter().all(|e| e.is_error));
}

#[test]
fn slash_ledger_opens_ledger_mode() {
    let mut app = app();
    typ(&mut app, "/ledger");
    let action = app.on_key(key(KeyCode::Enter));
    assert!(matches!(action, Action::None));
    assert!(matches!(app.mode, Mode::Ledger));
}

#[test]
fn ledger_esc_returns_to_normal() {
    let mut app = app();
    app.mode = Mode::Ledger;
    app.on_key(key(KeyCode::Esc));
    assert!(app.mode.is_normal());
}

#[test]
fn ledger_enter_copies_label_and_closes() {
    let mut app = app();
    app.on_agent_event(&AgentEvent::ToolExecutionStart {
        tool_call_id: "1".into(),
        tool_name: "read".into(),
        args: serde_json::json!({ "path": "src/x" }),
    });
    app.on_agent_event(&AgentEvent::ToolExecutionEnd {
        tool_call_id: "1".into(),
        tool_name: "read".into(),
        result: AgentToolResult::text("a\nb"),
        is_error: false,
    });
    app.mode = Mode::Ledger;
    app.on_key(key(KeyCode::Enter));
    assert_eq!(app.editor.text(), "read src/x");
    assert!(app.mode.is_normal());
}

// --- M9: steer-vs-queue follow-up chips ---

#[test]
fn tab_while_streaming_queues_draft_fifo() {
    let mut app = app();
    app.start_turn();
    typ(&mut app, "first");
    assert!(matches!(app.on_key(key(KeyCode::Tab)), Action::None));
    assert_eq!(app.queued, vec!["first".to_string()]);
    assert!(app.editor.is_empty(), "editor clears after queueing");
    typ(&mut app, "second");
    assert!(matches!(app.on_key(key(KeyCode::Tab)), Action::None));
    assert_eq!(
        app.queued,
        vec!["first".to_string(), "second".to_string()],
        "chips accumulate FIFO"
    );
    assert!(app.editor.is_empty());
}

#[test]
fn tab_with_command_popup_completes_not_queues() {
    let mut app = app();
    app.start_turn();
    typ(&mut app, "/mo");
    assert!(app.popup_open(), "the command popup is open");
    app.on_key(key(KeyCode::Tab));
    assert_eq!(
        app.editor.text(),
        "/model ",
        "completion wins over queueing"
    );
    assert!(app.queued.is_empty(), "nothing was queued");
}

#[test]
fn tab_with_mention_popup_completes_not_queues() {
    let mut app = app();
    app.start_turn();
    typ(&mut app, "@fo");
    // Force a deterministic mention popup (no reliance on the on-disk index).
    app.mention = Some(Mention {
        at_col: 0,
        matches: vec![MentionMatch {
            path: "foo.rs".into(),
            positions: vec![],
        }],
        selected: 0,
    });
    app.mention_dismissed = false;
    assert!(app.mention_open(), "the @file popup is open");
    app.on_key(key(KeyCode::Tab));
    assert!(
        app.editor.text().contains("foo.rs"),
        "@file completion wins: {:?}",
        app.editor.text()
    );
    assert!(app.queued.is_empty(), "nothing was queued");
}

#[test]
fn backspace_on_empty_pops_last_chip() {
    let mut app = app();
    app.queued = vec!["draft one".into(), "draft two".into()];
    assert!(app.editor.is_empty());
    app.on_key(key(KeyCode::Backspace));
    assert_eq!(app.editor.text(), "draft two", "most-recent chip returns");
    assert_eq!(app.queued, vec!["draft one".to_string()]);
}

#[test]
fn alt_backspace_on_empty_pops_last_chip() {
    // The chip-pop arm wins over the Alt+Backspace kill-word arm on an
    // empty editor, so Option+Delete restores a queued chip just like
    // plain Backspace.
    let mut app = app();
    app.queued = vec!["draft one".into(), "draft two".into()];
    assert!(app.editor.is_empty());
    app.on_key(alt(KeyCode::Backspace));
    assert_eq!(app.editor.text(), "draft two", "most-recent chip returns");
    assert_eq!(app.queued, vec!["draft one".to_string()]);
}

#[test]
fn enter_while_streaming_still_steers() {
    let mut app = app();
    app.start_turn();
    app.editor.set_text("keep going");
    let action = app.on_key(key(KeyCode::Enter));
    assert!(matches!(action, Action::Steer(s) if s == "keep going"));
    assert!(!app.items.iter().any(|i| matches!(i, Item::User(_))));
}

#[test]
fn enter_not_streaming_still_submits_prompt() {
    let mut app = app();
    app.end_turn();
    app.editor.set_text("hello");
    let action = app.on_key(key(KeyCode::Enter));
    assert!(matches!(action, Action::SendPrompt(s) if s == "hello"));
}

#[test]
fn chip_receipt_removes_only_the_admitted_input() {
    let mut app = app();
    app.queued = vec!["one".into(), "two".into()];
    app.chip_admitted();
    assert_eq!(app.queued, ["two"]);
    assert!(matches!(app.items.last(), Some(Item::User(t)) if t == "one"));
}

#[test]
fn enter_empty_with_chips_idle_flushes_queue() {
    // After an aborted turn, chips stay banked; Enter on an empty composer
    // sends them (Action::FlushQueued). With no chips it stays a no-op.
    let mut app = app();
    app.end_turn();
    assert!(app.editor.is_empty());
    assert!(matches!(app.on_key(key(KeyCode::Enter)), Action::None));
    app.queued = vec!["run the tests".into()];
    assert!(matches!(
        app.on_key(key(KeyCode::Enter)),
        Action::FlushQueued
    ));
}

#[test]
fn esc_and_ctrl_c_while_streaming_set_turn_aborted() {
    // Aborting a streaming turn latches turn_aborted so the IO shell keeps the
    // banked chips instead of auto-running them.
    {
        let mut app = app();
        app.start_turn();
        assert!(matches!(app.on_key(key(KeyCode::Esc)), Action::Abort));
        assert!(app.turn_aborted, "Esc-abort latches turn_aborted");
    }
    {
        let mut app = app();
        app.start_turn();
        assert!(matches!(
            app.on_key(ctrl(KeyCode::Char('c'))),
            Action::Abort
        ));
        assert!(app.turn_aborted, "Ctrl-C-abort latches turn_aborted");
    }
}

#[test]
fn compaction_notice_omits_reclaimed_when_no_shrink() {
    let shrank = compaction_notice(100, 40);
    assert!(matches!(&shrank, Item::Notice { text, .. } if text.contains("−60 reclaimed")));
    let flat = compaction_notice(100, 100);
    assert!(
        matches!(&flat, Item::Notice { text, .. } if !text.contains("reclaimed")),
        "a non-shrinking compaction doesn't claim −0 reclaimed"
    );
}

#[test]
fn modal_pastes_leave_hidden_composer_unchanged() {
    let ask_args = ask_single();
    let parsed_ask = sawyer_tools::ask_user::parse_questions(&ask_args).unwrap();
    let modes = [
        Mode::ModelPicker,
        Mode::Ledger,
        Mode::PlanGate(PendingPlan {
            title: None,
            plan: "plan".into(),
            edited: false,
        }),
        Mode::Ask(Box::new(AskState::from_args(
            "ask-1".into(),
            parsed_ask,
            ask_args,
        ))),
    ];
    for mode in modes {
        let mut app = app();
        app.editor.set_text("keep this draft");
        app.mode = mode;
        app.on_paste("unrelated\nclipboard text");
        assert_eq!(app.editor.text(), "keep this draft");
    }
}

#[test]
fn ctrl_c_interrupts_streaming_through_read_only_overlays() {
    for mode in [Mode::ModelPicker, Mode::Ledger] {
        let mut app = app();
        app.editor.set_text("keep this draft");
        app.start_turn();
        app.mode = mode;
        assert!(matches!(
            app.on_key(ctrl(KeyCode::Char('c'))),
            Action::Abort
        ));
        assert!(app.turn_aborted);
        assert!(app.mode.is_normal());
        assert_eq!(app.editor.text(), "keep this draft");
    }
}

#[test]
fn wrapped_draft_navigation_reaches_history_only_at_display_edges() {
    let mut app = app();
    app.composer_width = 4;
    app.editor.push_history("old".into());
    app.editor.set_text("abcdefgh");
    assert_eq!(app.editor.cursor_visual(4), (2, 0));
    app.on_key(key(KeyCode::Up));
    assert_eq!(app.editor.text(), "abcdefgh");
    assert_eq!(app.editor.cursor_visual(4), (1, 0));
    app.on_key(key(KeyCode::Up));
    assert_eq!(app.editor.cursor_visual(4), (0, 0));
    app.on_key(key(KeyCode::Up));
    assert_eq!(app.editor.text(), "old");
    app.on_key(key(KeyCode::Down));
    assert_eq!(app.editor.text(), "abcdefgh");
    assert_eq!(app.editor.cursor_visual(4), (2, 0));
}

#[test]
fn streamed_markdown_commits_as_one_document_at_every_utf8_split() {
    let source = "See [café][guide].\n\n- first\n\n- second\n\n[guide]: https://example.com\n\n```rust\nfn main() {}\n```";
    let expected = markdown::render(source);
    for split in source
        .char_indices()
        .map(|(i, _)| i)
        .chain(std::iter::once(source.len()))
    {
        let mut app = app();
        let baseline = app.items.len();
        for delta in [&source[..split], &source[split..]] {
            app.on_agent_event(&AgentEvent::MessageUpdate {
                assistant_message_event: Box::new(AssistantMessageEvent::TextDelta {
                    delta: delta.into(),
                    content_index: 0,
                }),
            });
        }
        app.on_agent_event(&AgentEvent::MessageEnd {
            message: Message::Assistant(AssistantMessage {
                content: vec![AssistantContent::Text(TextContent {
                    text: source.into(),
                    text_signature: None,
                })],
                stop_reason: StopReason::Stop,
                ..Default::default()
            }),
        });
        let mut combined: Vec<Line<'static>> = Vec::new();
        for item in &app.items[baseline..] {
            let Item::Assistant { lines, .. } = item else {
                panic!("expected assistant item");
            };
            if !combined.is_empty() {
                combined.push(Line::default());
            }
            combined.extend(lines.iter().cloned());
        }
        assert_eq!(combined, expected, "split at byte {split}");
        assert_eq!(app.last_reply.as_deref(), Some(source));
        assert!(app.active_turn.as_ref().is_none_or(|t| t.text.is_none()));
    }
}

#[test]
fn streamed_blocks_commit_incrementally_and_abort_never_duplicates() {
    let mut app = app();
    let baseline = app.items.len();

    // Stream thinking first, then paragraph 1 + paragraph 2 start.
    app.on_agent_event(&AgentEvent::MessageUpdate {
        assistant_message_event: Box::new(AssistantMessageEvent::ThinkingDelta {
            delta: "plan it out".into(),
            content_index: 0,
        }),
    });
    app.on_agent_event(&AgentEvent::MessageUpdate {
        assistant_message_event: Box::new(AssistantMessageEvent::TextDelta {
            delta: "First paragraph.\n\nSecond".into(),
            content_index: 1,
        }),
    });
    // Thinking and first paragraph committed before MessageEnd!
    assert_eq!(app.items.len(), baseline + 2);
    assert!(matches!(&app.items[baseline], Item::Thinking { .. }));
    assert!(matches!(
        &app.items[baseline + 1],
        Item::Assistant { marker: true, .. }
    ));
    assert_eq!(
        app.active_turn.as_ref().and_then(|t| t.text.as_deref()),
        Some("Second")
    );

    // Abort mid-stream: only the uncommitted tail commits before interrupted notice.
    app.on_agent_event(&AgentEvent::MessageEnd {
        message: Message::Assistant(AssistantMessage {
            stop_reason: StopReason::Aborted,
            ..Default::default()
        }),
    });
    assert_eq!(app.items.len(), baseline + 4);
    assert!(matches!(
        &app.items[baseline + 2],
        Item::Assistant { marker: false, .. }
    ));
    assert!(matches!(&app.items[baseline + 3], Item::System(t) if t.contains("interrupted")));
    let joined = assistant_text_in_items(&app);
    assert_eq!(joined.matches("First paragraph.").count(), 1);
    assert_eq!(joined.matches("Second").count(), 1);
    assert_eq!(
        app.last_reply.as_deref(),
        Some("First paragraph.\n\nSecond")
    );
}

#[test]
fn abort_commits_whole_partial_reasoning_then_answer_once() {
    let mut app = app();
    let baseline = app.items.len();
    app.active_turn = Some(ActiveTurn {
        thinking: Some("first thought\n\nsecond thought".into()),
        text: Some("first paragraph\n\nunfinished café".into()),
        ..ActiveTurn::unclocked()
    });
    assert_eq!(app.items.len(), baseline);
    app.on_agent_event(&AgentEvent::MessageEnd {
        message: Message::Assistant(AssistantMessage {
            stop_reason: StopReason::Aborted,
            ..Default::default()
        }),
    });
    assert_eq!(app.items.len(), baseline + 3);
    assert!(matches!(
        &app.items[baseline],
        Item::Thinking { count: 2, .. }
    ));
    assert!(matches!(&app.items[baseline + 1], Item::Assistant { .. }));
    assert!(matches!(&app.items[baseline + 2], Item::System(text) if text.contains("interrupted")));
    let text = assistant_text_in_items(&app);
    assert_eq!(text.matches("first paragraph").count(), 1);
    assert_eq!(text.matches("unfinished café").count(), 1);
    let turn = app.active_turn.as_ref().unwrap();
    assert!(turn.text.is_none() && turn.thinking.is_none());
}

#[test]
fn provider_error_keeps_streamed_reasoning_and_answer_before_error() {
    let mut app = app();
    let baseline = app.items.len();
    app.active_turn = Some(ActiveTurn {
        thinking: Some("partial thought".into()),
        text: Some("first paragraph\n\nunfinished café".into()),
        ..ActiveTurn::unclocked()
    });
    app.on_agent_event(&AgentEvent::MessageEnd {
        message: Message::Assistant(AssistantMessage {
            stop_reason: StopReason::Error,
            error_message: Some("connection lost".into()),
            ..Default::default()
        }),
    });
    assert_eq!(app.items.len(), baseline + 3);
    assert!(matches!(
        &app.items[baseline],
        Item::Thinking { count: 1, .. }
    ));
    assert!(matches!(&app.items[baseline + 1], Item::Assistant { .. }));
    assert!(matches!(&app.items[baseline + 2], Item::Error(text) if text == "connection lost"));
    let text = assistant_text_in_items(&app);
    assert_eq!(text.matches("first paragraph").count(), 1);
    assert_eq!(text.matches("unfinished café").count(), 1);
    let turn = app.active_turn.as_ref().unwrap();
    assert!(turn.text.is_none() && turn.thinking.is_none());
}

#[test]
fn provider_error_without_streamed_content_is_error_only() {
    let mut app = app();
    let baseline = app.items.len();
    app.on_agent_event(&AgentEvent::MessageEnd {
        message: Message::Assistant(AssistantMessage {
            stop_reason: StopReason::Error,
            error_message: Some("connection lost".into()),
            ..Default::default()
        }),
    });
    assert_eq!(app.items.len(), baseline + 1);
    assert!(matches!(&app.items[baseline], Item::Error(text) if text == "connection lost"));
}

#[test]
fn refused_prompt_restores_the_draft_and_only_its_pasted_images() {
    let mut app = app();
    let image = |data: &str| ImageContent {
        data: data.into(),
        mime_type: "image/png".into(),
    };
    app.pending_images.push(image("paste"));
    let attached = app.pending_images.len();
    app.pending_images.push(image("from-file"));
    let content = app.take_user_content("request with expanded files".into());
    app.restore_prompt("request @file", content, attached);
    assert_eq!(app.editor.text(), "request @file");
    assert_eq!(app.pending_images, [image("paste")]);
    assert!(!app.items.iter().any(|i| matches!(i, Item::User(_))));
}

#[test]
fn builtin_tools_format_without_raw_json_and_preserve_call_description_first() {
    let base = Path::new("/repo");
    let fc = |name: &str, args: serde_json::Value| format_tool_call(name, &args, base);
    // _call_description always wins first.
    assert_eq!(
        fc(
            "read",
            serde_json::json!({ "_call_description": "inspect theme tokens", "path": "/repo/a.rs" })
        ),
        "read inspect theme tokens"
    );
    // Built-in fallbacks produce zero raw JSON.
    let cases = [
        (
            "open_skill",
            serde_json::json!({ "name": "rust-refactor" }),
            "open_skill rust-refactor",
        ),
        (
            "Agent",
            serde_json::json!({ "subagent_type": "Explore", "description": "audit color tokens", "prompt": "check" }),
            "Agent Explore: audit color tokens",
        ),
        (
            "get_subagent_result",
            serde_json::json!({ "agent_id": "sub-1", "wait": true }),
            "get_subagent_result sub-1 (wait)",
        ),
        (
            "steer_subagent",
            serde_json::json!({ "agent_id": "sub-1", "message": "focus on view.rs" }),
            "steer_subagent sub-1 — focus on view.rs",
        ),
        (
            "present_plan",
            serde_json::json!({ "title": "TUI overhaul", "plan": "1. colors" }),
            "present_plan TUI overhaul",
        ),
        (
            "ask_user",
            serde_json::json!({ "reason": "Pick defaults", "questions": [{ "id": "q1", "prompt": "Theme?" }] }),
            "ask_user Pick defaults",
        ),
        (
            "code_map",
            serde_json::json!({ "mode": "impact", "symbol": "ToolFrame" }),
            "code_map impact ToolFrame",
        ),
        (
            "canvas_show",
            serde_json::json!({ "path": "/repo/mock.html" }),
            "canvas_show mock.html",
        ),
        (
            "fetch_url",
            serde_json::json!({ "url": "https://example.com/docs" }),
            "fetch_url https://example.com/docs",
        ),
        (
            "research",
            serde_json::json!({ "query": "ratatui inline viewport" }),
            "research ratatui inline viewport",
        ),
        (
            "brief_update",
            serde_json::json!({ "summary": "Completed color system" }),
            "brief_update Completed color system",
        ),
        (
            "mcp_search",
            serde_json::json!({ "query": "github issues" }),
            "mcp_search github issues",
        ),
        (
            "mcp_call",
            serde_json::json!({ "server": "github", "tool": "list_prs", "arguments": { "state": "open" } }),
            "mcp_call github/list_prs state=open",
        ),
    ];
    for (name, args, expected) in cases {
        let formatted = fc(name, args);
        assert_eq!(formatted, expected, "tool {name}");
        assert!(
            !formatted.contains('{'),
            "no raw JSON for {name}: {formatted}"
        );
    }
    // Unknown MCP tool formats flat args as key=value omitting _call_description.
    let mcp = fc(
        "github_list_issues",
        serde_json::json!({ "_call_description": "", "repo": "sawyer", "limit": 10 }),
    );
    assert!(mcp.contains("repo=sawyer") && mcp.contains("limit=10"));
    assert!(!mcp.contains("_call_description"));
    assert!(!mcp.contains('{'));

    // Phase verbs cover all built-ins.
    assert_eq!(
        tool_phase_verb("open_skill", &serde_json::json!({ "name": "release" })),
        "opening skill release"
    );
    assert_eq!(
        tool_phase_verb("Agent", &serde_json::json!({ "subagent_type": "Explore" })),
        "running Explore agent"
    );
    assert_eq!(
        tool_phase_verb("code_map", &serde_json::json!({})),
        "querying code map"
    );
    assert_eq!(
        tool_phase_verb("fetch_url", &serde_json::json!({})),
        "fetching url"
    );
}

#[test]
fn exec_label_shows_the_script_size_and_its_first_line_of_code() {
    let base = Path::new("/repo");
    let fc = |args: serde_json::Value| format_tool_call("exec", &args, base);
    assert_eq!(
        fc(serde_json::json!({
            "code": "// Find the manifests.\n\nconst files = await tools.find({ pattern: \"*.toml\" });\nfiles.length"
        })),
        "exec script (3 lines): const files = await tools.find({ pattern: \"*.tom…"
    );
    assert_eq!(
        fc(serde_json::json!({ "code": "1 + 1" })),
        "exec script (1 line): 1 + 1"
    );
    // A label from the model still wins.
    assert_eq!(
        fc(serde_json::json!({ "_call_description": "count manifests", "code": "1" })),
        "exec count manifests"
    );
    assert_eq!(
        tool_phase_verb("exec", &serde_json::json!({ "code": "1" })),
        "running script"
    );
}

#[test]
fn honest_summaries_cover_empty_images_grep_read_agent_and_errors() {
    assert_eq!(
        result_summary("grep", "No matches found.", false),
        Some("0 matches".to_string())
    );
    assert_eq!(
        result_summary("find", "No matches found.", false),
        Some("0 results".to_string())
    );
    assert_eq!(
        result_summary("ls", "(empty directory)", false),
        Some("empty".to_string())
    );
    assert_eq!(
        result_summary("read", "Read image file [image/png]", false),
        Some("image/png".to_string())
    );
    // grep counts only path:line: hits and distinct files, ignoring - context and --.
    let grep_out = "src/a.rs-9-before\nsrc/a.rs:10:hit one\nsrc/a.rs:12:hit two\n--\nsrc/b.rs:4:hit three\n\n[Some lines truncated]";
    assert_eq!(
        result_summary("grep", grep_out, false),
        Some("3 matches in 2 files".to_string())
    );
    // read excludes [Showing lines ...] and [N more lines ...] notices.
    let read_showing = "a\nb\nc\n\n[Showing lines 1-3 of 10. Use offset=4 to continue.]";
    assert_eq!(
        result_summary("read", read_showing, false),
        Some("3 lines (+7 more)".to_string())
    );
    let read_more = "a\nb\n\n[15 more lines in file. Use offset=3 to continue.]";
    assert_eq!(
        result_summary("read", read_more, false),
        Some("2 lines (+15 more)".to_string())
    );
    // Error summaries never say "0 lines" or "1 line".
    assert_eq!(
        result_summary("read", "No such file or directory", true),
        Some("not found".to_string())
    );
    assert_eq!(
        result_summary("read", "File is too large", true),
        Some("too large".to_string())
    );
    assert_eq!(
        result_summary("open_skill", "Unknown skill: nope", true),
        Some("not found".to_string())
    );
    // Foreground Agent reads SubagentProgressDetails from result.details.
    let details = serde_json::json!({
        "kind": "subagent",
        "id": "sub-1",
        "type": "Explore",
        "displayName": "Explorer",
        "description": "scan",
        "status": "completed",
        "turns": 4,
        "toolUses": 7,
        "tokens": 12400,
        "durationMs": 8200
    });
    assert_eq!(
        result_summary_with_details("Agent", "Done", &[], Some(&details), false),
        Some("4 turns · 7 tools · 12k tok · 8.2s".to_string())
    );
}

#[test]
fn open_skill_strips_frontmatter_and_falls_back_to_init_skills() {
    let raw = "---\nname: demo\ndescription: Run release checks.\n---\n# Title\nBody line";
    let (desc, body) = parse_skill_output(raw, Some("fallback"));
    assert_eq!(desc.as_deref(), Some("Run release checks."));
    assert_eq!(body, "# Title\nBody line");

    let no_fm = "# Plain Skill\nStep one";
    let (desc2, body2) = parse_skill_output(no_fm, Some("from init"));
    assert_eq!(desc2.as_deref(), Some("from init"));
    assert_eq!(body2, "# Plain Skill\nStep one");
}

#[test]
fn streamed_references_resolve_across_blocks_in_either_order() {
    let refs = "Stable[^1], see [2], [Guide][] and [details][guide].";
    let defs = "[^1]: https://example.com/stability\n[2]: https://example.com/docs\n[guide]: https://example.com/guide";
    for source in [
        format!("{refs}\n\nSecond paragraph.\n\n{defs}\n"),
        format!("{defs}\n\nSecond paragraph.\n\n{refs}\n\n{refs}"),
    ] {
        let mut app = app();
        let baseline = app.items.len();
        for ch in source.chars() {
            app.on_agent_event(&AgentEvent::MessageUpdate {
                assistant_message_event: Box::new(AssistantMessageEvent::TextDelta {
                    delta: ch.to_string(),
                    content_index: 0,
                }),
            });
        }
        app.on_message_end(&Message::Assistant(AssistantMessage::default()));
        let mut combined = Vec::new();
        for item in &app.items[baseline..] {
            let Item::Assistant { lines, .. } = item else {
                panic!("expected assistant")
            };
            assert!(!lines.is_empty());
            if !combined.is_empty() {
                combined.push(Line::default());
            }
            combined.extend(lines.iter().cloned());
        }
        assert_eq!(combined, markdown::render(&source));
        assert_eq!(app.last_reply.as_deref(), Some(source.as_str()));
    }
}

#[test]
fn bash_success_does_not_claim_passing_tests_after_failures() {
    for output in [
        "test result: FAILED. 2 passed; 1 failed",
        "1 failed, 2 passed in 0.12s",
        "Tests: 1 failed, 7 passed, 8 total",
        "test result: ok. 5 passed\ntest result: FAILED. 2 passed; 1 failed",
        "test result: FAILED\ntest result: ok. 5 passed",
        "1 failed\na\nb\nc\nd\ne\nf\ng\nh\n9 passed",
    ] {
        assert_eq!(
            result_summary("bash", output, false),
            Some(count_summary(output, "line", "lines"))
        );
    }
    assert_eq!(
        bash_success_summary(
            "test result: ok. 3 passed; 0 failed\ntest result: ok. 4 passed; 0 failed"
        ),
        "7 passed"
    );
    assert_eq!(bash_success_summary("0 failed, 2 passed"), "2 passed");
}

#[test]
fn grep_context_with_timestamps_does_not_inflate_counts() {
    let output = "src/a.rs-9-started at 12:30:00 today\nsrc/a.rs:10:hit\nsrc/a.rs-11-host:80: up\ndocs/2024-12-01-notes.md-4-before\ndocs/2024-12-01-notes.md:5:hit";
    assert_eq!(grep_summary(output), "2 matches in 2 files");
}

#[test]
fn messages_send_and_team_list_have_dedicated_verbs_and_headers() {
    let base = Path::new("/repo");
    let fc = |name: &str, args: serde_json::Value| format_tool_call(name, &args, base);

    assert_eq!(
        tool_phase_verb(
            "messages_send",
            &serde_json::json!({ "to": "feat/api-claude" })
        ),
        "sending message to feat/api-claude"
    );
    assert_eq!(
        tool_phase_verb("messages_send", &serde_json::json!({})),
        "sending message"
    );
    assert_eq!(
        tool_phase_verb(
            "mcp__sawyer__messages_send",
            &serde_json::json!({ "to": "#project" })
        ),
        "sending message to #project"
    );
    assert_eq!(
        tool_phase_verb("team_list", &serde_json::json!({})),
        "listing agents"
    );
    assert_eq!(
        tool_phase_verb(
            "mcp__sawyer__team_list",
            &serde_json::json!({ "scope": "repo" })
        ),
        "listing agents"
    );

    assert_eq!(
        fc(
            "messages_send",
            serde_json::json!({
                "to": "feat/api-claude",
                "text": "Renamed ExportRow to CsvRow"
            })
        ),
        "messages_send → feat/api-claude — Renamed ExportRow to CsvRow"
    );
    assert_eq!(
        fc(
            "messages_send",
            serde_json::json!({
                "to": "feat/api-claude",
                "reply_to": 14,
                "text": "Updated all call sites"
            })
        ),
        "messages_send → feat/api-claude (re #14) — Updated all call sites"
    );
    assert_eq!(
        fc("team_list", serde_json::json!({ "scope": "repo" })),
        "team_list (repo)"
    );
    assert_eq!(fc("team_list", serde_json::json!({})), "team_list");
    assert_eq!(
        fc(
            "mcp__sawyer__messages_send",
            serde_json::json!({ "to": "#branch", "message": "Tests green" })
        ),
        "mcp__sawyer__messages_send → #branch — Tests green"
    );
}

#[test]
fn host_message_queue_preserves_editor_draft_subagent_focus_and_human_chips() {
    use super::super::ingress::{coalesce_messages, HostMessage};

    let mut app = app();
    app.editor.set_text("human draft in progress");
    app.subagents.push(SubagentView {
        id: "child-1".into(),
        agent_type: "Explore".into(),
        display_name: "explore-auth".into(),
        description: "scan auth".into(),
        status: SubagentStatus::Running,
        turns: 1,
        max_turns: None,
        tool_uses: 0,
        tokens: 0,
        active_tools: Vec::new(),
        started_at: Instant::now(),
    });
    app.focused_subagent = Some("child-1".into());

    let m1 = HostMessage {
        id: "14".into(),
        from: "feat/api-claude".into(),
        reply_to: None,
        target: None,
        remote: None,
        text: "First update.".into(),
        failed: false,
        steer: false,
    };
    let m2 = HostMessage {
        id: "15".into(),
        from: "feat/db-codex".into(),
        reply_to: Some("14".into()),
        target: None,
        remote: None,
        text: "Urgent steer.".into(),
        failed: false,
        steer: true,
    };

    assert!(app.enqueue_host_message(m1).is_ok());
    assert!(!app.has_steer_host_message());
    assert!(app.enqueue_host_message(m2).is_ok());
    assert!(app.has_steer_host_message());

    // Human editor draft and Ctrl-A sub-agent focus are untouched.
    assert_eq!(app.editor.text(), "human draft in progress");
    assert_eq!(app.focused_subagent.as_deref(), Some("child-1"));

    // Clearing the editor and pressing Backspace does not pop host messages.
    app.editor.clear();
    let _ = app.on_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
    assert_eq!(app.queued_messages.len(), 2);
    assert!(app.editor.is_empty());

    // Draining coalesces both messages cleanly.
    let batch = app.take_queued_host_messages();
    let coalesced = coalesce_messages(&batch);
    assert!(coalesced.contains("[msg #14 from feat/api-claude] First update."));
    assert!(coalesced.contains("[msg #15 from feat/db-codex re #14] Urgent steer."));

    // Admitting records structured transcript items and counts toward context estimate.
    app.push_host_messages(batch);
    let est = estimate_context(&app.items, 1000, 100);
    assert!(est.user > 0);
}

#[test]
fn host_message_queue_rejects_empty_and_held_gate() {
    use super::super::ingress::HostMessage;

    let mut app = app();
    let empty = HostMessage {
        id: "20".into(),
        from: "feat/api".into(),
        reply_to: None,
        target: None,
        remote: None,
        text: "   ".into(),
        failed: false,
        steer: false,
    };
    let err = app.enqueue_host_message(empty).unwrap_err();
    assert_eq!(err.0, "20");
    assert_eq!(err.1, "empty message");

    app.has_held_inputs = true;
    let valid = HostMessage {
        id: "21".into(),
        from: "feat/api".into(),
        reply_to: None,
        target: None,
        remote: None,
        text: "hello".into(),
        failed: false,
        steer: false,
    };
    let err = app.enqueue_host_message(valid).unwrap_err();
    assert_eq!(err.0, "21");
    assert_eq!(err.1, "held inputs require user resolution");
    assert!(app.queued_messages.is_empty());
}

fn nested(id: &str, path: &str, status: NestedStatus) -> NestedToolCall {
    NestedToolCall {
        parent_tool_call_id: id.split_once('.').expect("a nested id").0.into(),
        tool_call_id: id.into(),
        tool_name: "read".into(),
        args: serde_json::json!({ "path": path }),
        status,
        cause: (status == NestedStatus::Skipped)
            .then_some(sawyer_runtime_host::SkipCauseCode::PolicyDenied),
    }
}

/// The states in plain text of the child rows in `item`.
fn nested_states(item: Option<&Item>) -> Vec<(&str, &str)> {
    match item {
        Some(Item::NestedCalls { calls, .. }) => calls
            .iter()
            .map(|call| (call.id.as_str(), call.state.as_str()))
            .collect(),
        _ => Vec::new(),
    }
}

/// The label at the head of the group of child rows in `item`.
fn nested_parent(item: Option<&Item>) -> Option<&str> {
    match item {
        Some(Item::NestedCalls { parent, .. }) => parent.as_deref(),
        _ => None,
    }
}

fn start_script(app: &mut App, id: &str, code: &str) {
    app.on_agent_event(&AgentEvent::ToolExecutionStart {
        tool_call_id: id.into(),
        tool_name: "exec".into(),
        args: serde_json::json!({ "code": code }),
    });
}

fn end_script(app: &mut App, id: &str) {
    app.on_agent_event(&AgentEvent::ToolExecutionEnd {
        tool_call_id: id.into(),
        tool_name: "exec".into(),
        result: AgentToolResult::text("5"),
        is_error: false,
    });
}

const SCRIPT_CODE: &str = "const a = await tools.read({ path: 'a.txt' });\na.length";

#[test]
fn the_calls_of_a_script_are_child_rows_under_its_row() {
    let mut app = app();
    app.on_agent_event(&AgentEvent::ToolExecutionStart {
        tool_call_id: "tc1".into(),
        tool_name: "exec".into(),
        args: serde_json::json!({ "code": SCRIPT_CODE }),
    });
    // The row of the script keeps the complete script.
    assert!(matches!(
        app.items.last(),
        Some(Item::Script { label, code }) if label.starts_with("exec") && code == SCRIPT_CODE
    ));
    assert!(app.live_nested_items().is_empty());

    // Each new state of a call replaces the state in its row.
    app.on_nested_call(&nested("tc1.1", "a.txt", NestedStatus::Pending));
    app.on_nested_call(&nested("tc1.2", "b.txt", NestedStatus::Waiting));
    app.on_nested_call(&nested("tc1.1", "a.txt", NestedStatus::Running));
    let live = app.live_nested_items();
    assert_eq!(live.len(), 1);
    assert_eq!(
        nested_states(live.first()),
        [("tc1.1", "running"), ("tc1.2", "waiting for approval")]
    );
    // The rows are directly under the row of the script.
    assert_eq!(nested_parent(live.first()), None);
    // A call of a different parent call adds no row here.
    app.on_nested_call(&nested("other.1", "c.txt", NestedStatus::Running));
    let live = app.live_nested_items();
    assert_eq!(live.len(), 1);
    assert_eq!(nested_states(live.first()).len(), 2);

    app.on_nested_call(&nested("tc1.1", "a.txt", NestedStatus::Completed));
    app.on_nested_call(&nested("tc1.2", "b.txt", NestedStatus::Skipped));
    let before = app.items.len();
    app.on_agent_event(&AgentEvent::ToolExecutionEnd {
        tool_call_id: "tc1".into(),
        tool_name: "exec".into(),
        result: AgentToolResult::text("5"),
        is_error: false,
    });
    // The child rows go into the transcript, between the row of the script
    // and the row of its result.
    assert_eq!(
        nested_states(app.items.get(before)),
        [("tc1.1", "completed"), ("tc1.2", "skipped (policy_denied)")]
    );
    assert_eq!(nested_parent(app.items.get(before)), None);
    assert!(matches!(
        app.items.get(before + 1),
        Some(Item::ToolResult { output, is_error: false, .. }) if output.contains('5')
    ));
    assert!(app.live_nested_items().is_empty());
}

// Two scripts run at the same time. The rows of each script are one group,
// with the label of the script: a group is not always under the row of its
// script.
#[test]
fn the_calls_of_two_scripts_are_two_groups_with_their_labels() {
    let mut app = app();
    start_script(&mut app, "tc1", "first()");
    start_script(&mut app, "tc2", "second()");
    app.on_nested_call(&nested("tc2.1", "b.txt", NestedStatus::Running));
    app.on_nested_call(&nested("tc1.1", "a.txt", NestedStatus::Running));
    let live = app.live_nested_items();
    assert_eq!(live.len(), 2);
    assert_eq!(nested_states(live.first()), [("tc1.1", "running")]);
    assert_eq!(nested_states(live.get(1)), [("tc2.1", "running")]);
    let first = nested_parent(live.first()).expect("the label of the first script");
    let second = nested_parent(live.get(1)).expect("the label of the second script");
    assert!(first.contains("first()"), "{first}");
    assert!(second.contains("second()"), "{second}");

    // The first script ends. The last row of the transcript is the row of
    // the second script, so the group of the first one has its label.
    app.on_nested_call(&nested("tc1.1", "a.txt", NestedStatus::Completed));
    let before = app.items.len();
    end_script(&mut app, "tc1");
    assert_eq!(
        nested_states(app.items.get(before)),
        [("tc1.1", "completed")]
    );
    assert_eq!(nested_parent(app.items.get(before)), Some(first));
    // The group of the second script is the only one now. It is not under
    // the row of its script, so it keeps its label.
    let live = app.live_nested_items();
    assert_eq!(live.len(), 1);
    assert_eq!(nested_parent(live.first()), Some(second));
}

// A cancel stops the run before the end event of the script. The child
// rows stay in the transcript.
#[test]
fn the_calls_of_a_script_stay_when_the_run_stops_before_its_end() {
    let mut app = app();
    app.start_turn();
    start_script(&mut app, "tc1", SCRIPT_CODE);
    app.on_nested_call(&nested("tc1.1", "a.txt", NestedStatus::Completed));
    app.on_nested_call(&nested("tc1.2", "b.txt", NestedStatus::Running));
    // A run error clears the buffers of the turn. The rows stay live.
    app.reset_streaming();
    assert_eq!(app.live_nested_items().len(), 1);
    // The run gives the last state of a call after its last event.
    app.on_nested_call(&nested("tc1.2", "b.txt", NestedStatus::Unknown));
    let before = app.items.len();
    app.end_turn();
    assert_eq!(
        nested_states(app.items.get(before)),
        [("tc1.1", "completed"), ("tc1.2", "result unknown")]
    );
    assert_eq!(app.items.len(), before + 1);
    assert!(app.pending_tools.is_empty());
    assert!(app.live_nested_items().is_empty());
}

#[test]
fn a_resumed_session_shows_the_script_and_its_calls() {
    let name = "exec";
    let report = "Script error: failed\n\n[tool calls]\nread a.txt completed\nread b.txt failed";
    let app = app_with_seed(&[
        (
            assistant_tool_call("tc1", name, serde_json::json!({ "code": SCRIPT_CODE })),
            Vec::new(),
        ),
        (
            tool_result("tc1", name, report, true),
            vec![
                nested("tc1.1", "a.txt", NestedStatus::Completed),
                nested("tc1.2", "b.txt", NestedStatus::Failed),
            ],
        ),
    ]);
    check_stored_script(&app, name, SCRIPT_CODE, report);
}

#[tokio::test]
async fn platform_a_resumed_session_keeps_the_old_script_name_and_failure_report() {
    use sawyer_agent::{
        native_configuration::NativeRunSettings,
        native_session::{open, SessionMode},
    };
    use sawyer_codemode::{fixtures::RecordedTool, ExecTool};
    use sawyer_tools::{native_tool::SelectedTool, NativeEnv, ToolExecutionMode};
    use std::sync::Arc;

    let name = sawyer_codemode::STORED_SCRIPT_NAME;
    let code = "await tools.read({path: 'a.txt'}); await tools.read({path: 'missing.txt'});";
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path();
    std::fs::write(path.join("a.txt"), "text").unwrap();
    let mut tools: Vec<_> = sawyer_tools::local_tools(Arc::new(NativeEnv::new(path)))
        .into_iter()
        .map(SelectedTool::Native)
        .collect();
    let script = ExecTool::from_selection(&tools).unwrap();
    let old = RecordedTool::new(Arc::new(script), |_, _| {}).with_name(name);
    tools.push(SelectedTool::Native(Arc::new(old)));
    let tools = tools
        .into_iter()
        .map(|tool| tool.bind(ToolExecutionMode::Parallel))
        .collect();
    let mode = || SessionMode::Resume("stored-script".into());
    let run = crate::tools::run_scripts_in(path, tools, &[code], None, None, name, mode()).await;
    let (report, failed) = run.script_result();
    assert!(failed && report.contains("[tool calls]"), "{report}");

    let limits = NativeRunSettings::new(10, 0).unwrap();
    let session = open(path, path, mode(), &limits).await.unwrap();
    let history = session.composition.idle_history().unwrap();
    let messages = history
        .messages_with_nested()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    check_stored_script(&app_with_seed(&messages), name, code, &report);
}

fn check_stored_script(app: &App, name: &str, source: &str, report: &str) {
    let script = app
        .items
        .iter()
        .position(|item| matches!(item, Item::Script { label, code } if code == source && label.starts_with(&format!("{name} script"))))
        .expect("the row of the script");
    assert_eq!(
        nested_states(app.items.get(script + 1)),
        [("tc1.1", "completed"), ("tc1.2", "failed")]
    );
    assert!(matches!(
        app.items.get(script + 2),
        Some(Item::ToolResult { output, is_error: true, .. }) if output.contains(report)
    ));
}

#[test]
fn background_bash_handoff_uses_description_and_clean_summary() {
    let mut app = app();
    app.on_agent_event(&AgentEvent::ToolExecutionStart {
        tool_call_id: "tc-bg-1".into(),
        tool_name: "bash".into(),
        args: serde_json::json!({
            "command": "cargo test --workspace",
            "run_in_background": true,
            "_call_description": "Run workspace unit tests"
        }),
    });
    assert_eq!(
        app.job_description("tc-bg-1", "cargo test --workspace"),
        "Run workspace unit tests"
    );
    assert_eq!(app.job_description("tc-unknown", "echo hi"), "echo hi");

    let mut result = sawyer_tools::AgentToolResult::text(
        "Started background job job_1234. This is not the exit result. Do not poll.",
    );
    result.details = serde_json::json!({
        "kind": "shell_job",
        "id": "job_1234",
        "short_id": "bg-1",
        "status": "running",
    });
    app.on_agent_event(&AgentEvent::ToolExecutionEnd {
        tool_call_id: "tc-bg-1".into(),
        tool_name: "bash".into(),
        result,
        is_error: false,
    });

    assert!(matches!(
        app.items.last(),
        Some(Item::ToolResult {
            summary: Some(summary),
            output,
            detail: ToolDetail::BashBackground,
            ..
        }) if summary == "running in background (bg-1)"
            && output.contains("/tasks bg-1")
            && !output.contains("Do not poll")
    ));
}

#[test]
fn tasks_workbench_keys_navigate_cancel_inspect_and_close() {
    let mut app = app();
    app.running_jobs = vec![
        JobView {
            id: "job_1".into(),
            short_id: "bg-1".into(),
            description: "First job".into(),
            command: "sleep 10".into(),
            started_at: Instant::now(),
            output_tail: String::new(),
        },
        JobView {
            id: "job_2".into(),
            short_id: "bg-2".into(),
            description: "Second job".into(),
            command: "sleep 20".into(),
            started_at: Instant::now(),
            output_tail: String::new(),
        },
    ];
    app.mode = Mode::Tasks;

    let _ = app.on_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    let cancel = app.on_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
    assert!(matches!(
        cancel,
        Action::CancelTask { ref id, is_subagent: false } if id == "bg-2"
    ));

    let _ = app.on_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
    let inspect = app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(matches!(
        inspect,
        Action::InspectTask { ref id, is_subagent: false } if id == "bg-1"
    ));
    assert!(app.mode.is_normal());

    app.mode = Mode::Tasks;
    let _ = app.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(app.mode.is_normal());
}

#[test]
fn async_ask_stays_open_across_turn_end_and_queues_second_question() {
    let mut app = app_with_messages(&[]);
    let broker = std::sync::Arc::new(sawyer_tools::AskBroker::new());
    broker.attach();
    app.ask_broker = Some(broker);

    let make = |id: &str, prompt: &str| {
        let raw = serde_json::json!({
            "questions": [{
                "id": id,
                "kind": "single",
                "prompt": prompt,
                "options": [
                    { "value": "a", "label": "A", "recommended": true },
                    { "value": "b", "label": "B" }
                ]
            }]
        });
        let resolved = sawyer_tools::ask_user::parse_questions(&raw)
            .unwrap()
            .into_resolved();
        (resolved, raw)
    };

    let (r1, raw1) = make("q1", "First question?");
    let (r2, raw2) = make("q2", "Second question?");

    app.start_turn();
    app.on_ask_opened("ask-1".into(), r1, raw1);
    assert_eq!(
        app.mode.ask().map(|s| s.tool_call_id.as_str()),
        Some("ask-1")
    );

    // A second async question queues behind the open card instead of replacing it.
    app.on_ask_opened("ask-2".into(), r2, raw2);
    assert_eq!(
        app.mode.ask().map(|s| s.tool_call_id.as_str()),
        Some("ask-1")
    );
    assert_eq!(app.pending_asks.len(), 1);

    // Ending the turn must keep both the active question and queued question visible.
    app.end_turn();
    assert_eq!(
        app.mode.ask().map(|s| s.tool_call_id.as_str()),
        Some("ask-1")
    );
    assert_eq!(app.pending_asks.len(), 1);

    // Answering the first promotes the second into Mode::Ask automatically.
    let _ = app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(
        app.mode.ask().map(|s| s.tool_call_id.as_str()),
        Some("ask-2")
    );
    assert!(app.pending_asks.is_empty());

    // Cancelling the active question clears Mode::Ask back to Normal.
    app.on_ask_cancelled("ask-2");
    assert!(app.mode.is_normal());
}
