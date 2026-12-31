//! Startup after session ownership and compatibility checks. No prompt has
//! been admitted yet. The composition rechecks the held choice at start.
use crate::{
    args::Opts, config::settings::Settings, headless_end::SAVE_FAILURE, headless_output::Output,
};
use sawyer_agent::{
    composition::NameWriteError, native_configuration::NativeModelSettings,
    native_session::OpenedSession,
};
use std::{io::Write, process::ExitCode, sync::Arc};

pub(super) fn open_error(
    error: sawyer_agent::native_session::OpenError,
    output: &mut Output<impl Write, impl Write>,
) -> ExitCode {
    use sawyer_agent::{composition::Error, native_session::OpenError};
    match error {
        OpenError::Execution(Error::Policy | Error::ContextMissing | Error::ContextPolicy) => output.final_error("this session uses execution rules that this version of Sawyer cannot run. Another version of Sawyer or another program made it."),
        OpenError::Execution(Error::Reset) => output.final_error("this session holds an interrupted answer that this version of Sawyer cannot continue. Another version of Sawyer or another program made it."),
        other => output.diagnostic(format_args!("session: {other}")),
    }
    ExitCode::from(2)
}

pub(super) fn admission_error(
    error: sawyer_agent::native_admission::NativeAdmissionError,
    output: &mut Output<impl Write, impl Write>,
) -> ExitCode {
    if error.is_storage_failure() {
        output.final_error(SAVE_FAILURE);
        return ExitCode::from(1);
    }
    output.diagnostic(format_args!("session: {error}"));
    ExitCode::from(2)
}

pub(super) struct RunModel {
    pub(super) settings: NativeModelSettings,
    pub(super) provider: Arc<dyn sawyer_ai::ApiProvider>,
    pub(super) notice: Option<String>,
}

/// The tools of a run, each one registered with its execution mode, async
/// behavior, timeout policy, and delivery policy.
pub(crate) fn bind(
    tools: &[sawyer_tools::native_tool::SelectedTool],
) -> Vec<sawyer_agent::native_configuration::BoundTool> {
    tools
        .iter()
        .cloned()
        .map(|tool| {
            let is_agent = tool.name() == sawyer_subagents::tool_names::AGENT;
            let (bound, mode) = tool.bind(sawyer_agent::ToolExecutionMode::Parallel);
            let reg = sawyer_agent::ToolRegistration::from((bound, mode));
            if is_agent {
                reg.with_delivery(sawyer_agent::JobDelivery::GroupJoin)
            } else {
                reg
            }
        })
        .collect()
}

/// Build a new run from the current interactive or RPC selections. Keep the
/// discovered remote implementations bound to the tools allowed for this run.
#[allow(clippy::too_many_arguments)]
pub(crate) fn live_configuration(
    session: &OpenedSession,
    model: NativeModelSettings,
    system: Arc<str>,
    tools: sawyer_agent::native_configuration::NativeTools,
    job_timeout: std::time::Duration,
    jobs: Option<sawyer_agent::JobSupervisor>,
    compaction: Option<sawyer_agent::CompactionSettings>,
    skills: Option<&sawyer_runtime_host::controller::SkillConfiguration>,
) -> Result<sawyer_runtime_host::controller::Configuration, sawyer_ai::Error> {
    use sawyer_agent::native_configuration::{self, NativeControllerInputs};
    let provider = sawyer_ai::get_api_provider(&model.model.api)
        .ok_or_else(|| sawyer_ai::Error::NoProvider(model.model.api.clone()))?;
    let (clock, delay) = native_configuration::production_timing();
    let configuration = native_configuration::configuration(
        NativeControllerInputs {
            provider,
            model: session.inference_settings(model),
            system,
            tools,
            tool_mode: sawyer_agent::ToolExecutionMode::Parallel,
            job_timeout: Some(job_timeout),
            jobs,
            compaction,
            skills: skills.map(|s| sawyer_runtime_host::controller::SkillConfiguration {
                catalog: s.catalog.clone(),
                max_body_bytes: s.max_body_bytes,
            }),
        },
        clock,
        delay,
    );
    Ok(configuration)
}

/// Report the result of owning the session before using its stored model.
/// A registry refusal must precede the held-input check and any name write.
pub(super) fn prepare(
    session: &mut OpenedSession,
    opts: &Opts,
    models: &[sawyer_ai::Model],
    settings: &Settings,
    output: &mut Output<impl Write, impl Write>,
) -> Result<RunModel, ExitCode> {
    if !matches!(opts.mode, crate::args::Mode::Acp) {
        report_open(session, output);
    }
    let model = resolve_run_model(session, opts, models, settings, false, output)?;
    if matches!(opts.mode, crate::args::Mode::Acp) {
        apply_name(session, opts, output)?;
    } else {
        preflight_and_name(session, opts, output)?;
    }
    Ok(model)
}

/// Interactive startup can show a stored-model fallback and held inputs in
/// the terminal before the person decides what to send.
pub(super) fn resolve_run_model(
    session: &OpenedSession,
    opts: &Opts,
    models: &[sawyer_ai::Model],
    settings: &Settings,
    interactive: bool,
    output: &mut Output<impl Write, impl Write>,
) -> Result<RunModel, ExitCode> {
    let stored = session.settings.model.as_ref().map(|m| m.model_id.as_str());
    let query = opts
        .model
        .as_deref()
        .or(stored)
        .or(settings.default_model.as_deref());
    let selected = crate::resolve_model(models, query).map_err(|error| {
        output.diagnostic(format_args!("{error}"));
        ExitCode::from(2)
    })?;
    if let Some(query) = opts.model.as_deref().filter(|_| selected.notice.is_some()) {
        output.diagnostic(format_args!("--model '{query}' not found"));
        return Err(ExitCode::from(2));
    }
    let notice = if interactive {
        selected.notice
    } else {
        if let Some(notice) = selected.notice {
            output.diagnostic(format_args!("{notice}"));
        }
        None
    };
    let mut model = selected.model;
    if model.api.is_empty() {
        if !interactive {
            output.diagnostic(format_args!(
                "model '{}' has no API protocol; specify --api",
                model.id
            ));
            return Err(ExitCode::from(2));
        }
        model.api = crate::modes::interactive::protocol::prompt_startup(&model.id)
            .map_err(|error| {
                output.diagnostic(format_args!("{error}"));
                ExitCode::from(2)
            })?
            .into();
    }
    let provider = provider(&model.api, output)?;
    Ok(RunModel {
        notice,
        settings: crate::model_settings(
            model,
            opts,
            settings,
            session.settings.thinking_level.as_deref(),
        ),
        provider,
    })
}

/// Resolve the selected wire once, before a prompt is admitted. The same
/// handle supplies the main request and context preparation.
fn provider(
    api: &str,
    output: &mut Output<impl Write, impl Write>,
) -> Result<Arc<dyn sawyer_ai::ApiProvider>, ExitCode> {
    sawyer_ai::get_api_provider(api).ok_or_else(|| {
        let error = sawyer_ai::Error::NoProvider(api.into());
        output.diagnostic(format_args!("{error}"));
        ExitCode::from(2)
    })
}

pub(super) fn report_open(
    session: &mut OpenedSession,
    output: &mut Output<impl Write, impl Write>,
) {
    for error in session.observations.drain(..) {
        output.diagnostic(format_args!(
            "session: {}: {}",
            error.path.display(),
            error.problem
        ));
    }
    for diagnostic in session.cleanup_diagnostics.drain(..) {
        output.diagnostic(format_args!("session: {diagnostic}"));
    }
    for event in std::mem::take(&mut session.recovery).into_recovery_events() {
        output.event(&event);
    }
}

pub(super) fn preflight_and_name(
    session: &OpenedSession,
    opts: &Opts,
    output: &mut Output<impl Write, impl Write>,
) -> Result<(), ExitCode> {
    match session.composition.preflight_held(opts.held) {
        Ok(None) => {}
        Ok(Some(refusal)) => {
            output.held_refusal(&refusal);
            return Err(ExitCode::from(2));
        }
        Err(error) => {
            output.diagnostic(format_args!("session: {error}"));
            return Err(ExitCode::from(2));
        }
    }
    apply_name(session, opts, output)
}

pub(super) fn apply_name(
    session: &OpenedSession,
    opts: &Opts,
    output: &mut Output<impl Write, impl Write>,
) -> Result<(), ExitCode> {
    match session.apply_name(opts.name.as_deref()) {
        Ok(()) => Ok(()),
        Err(NameWriteError::Warning(error)) => {
            output.diagnostic(format_args!("could not set session name: {error}"));
            Ok(())
        }
        Err(NameWriteError::Admission(error)) => {
            output.diagnostic(format_args!("session: {error}"));
            Err(ExitCode::from(2))
        }
        Err(NameWriteError::Save(_)) => {
            output.final_error(SAVE_FAILURE);
            Err(ExitCode::from(1))
        }
    }
}

#[cfg(test)]
mod platform_tests {
    use super::*;
    use crate::args::{parse_args, Parsed};
    use sawyer_agent::{
        native_configuration::NativeRunSettings,
        native_session::{self, SessionMode},
    };
    use sawyer_ai::providers::faux::{register_faux_provider, RegisterFauxProviderOptions};
    use sawyer_runtime_session::location;
    use std::{fs, path::Path};

    #[test]
    fn refusals_from_real_argv_preserve_the_file_and_the_name() {
        let mix = include_bytes!("../tests/fixtures/held/mixed.session");
        let held = include_bytes!("../tests/fixtures/held/held.session");
        let unknown = include_bytes!("../tests/fixtures/held/unknown-held.session");
        let cases = [
            (
                &held[..], None,
                concat!(
                    "this session has held inputs. Use --send-held to send them before ",
                    "the new prompt, or --drop-held to remove them.\n",
                    "[1] prompt\nh0\n[2] prompt\nh1"
                ),
                false,
            ),
            (
                &mix[..], None,
                concat!("this session has held inputs. Use --send-held to send them before the new prompt, or --drop-held to remove them.\n", "[1] prompt\nh0\n[2] follow-up\nh1"),
                false,
            ),
            (
                &unknown[..], Some("--drop-held"),
                concat!(
                    "held inputs cannot be dropped while a tool result is unknown. ",
                    "Use --send-held to continue with the held prompts."
                ),
                true,
            ),
        ];
        let handle = register_faux_provider(RegisterFauxProviderOptions::default());
        for (source, flags, expected, recovery) in cases {
            for mode in ["print", "json"] {
                let temp = tempfile::tempdir().unwrap();
                let root = temp.path();
                let cwd = Path::new("/work");
                let path =
                    location::image_path(&root.join(location::cwd_segment(cwd)), "composition");
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(&path, source).unwrap();
                let mut argv = vec![
                    "--mode",
                    mode,
                    "--resume",
                    "composition",
                    "--name",
                    "must not persist",
                ];
                argv.extend(flags);
                argv.push("new prompt");
                let Parsed::Run(opts) =
                    parse_args(&argv.into_iter().map(str::to_owned).collect::<Vec<_>>())
                else {
                    panic!("valid argv")
                };
                let mut opened = futures::executor::block_on(native_session::open(
                    root,
                    cwd,
                    SessionMode::from(&*opts),
                    &NativeRunSettings::new(20, 3).unwrap(),
                ))
                .unwrap();
                let at_open = fs::read(&path).unwrap();
                let mut stdout = Vec::new();
                let mut stderr = Vec::new();
                let mut out = Output::new(mode == "json", &mut stdout, &mut stderr);
                assert_eq!(
                    prepare(
                        &mut opened,
                        &opts,
                        handle.models(),
                        &Settings::default(),
                        &mut out
                    )
                    .err(),
                    Some(ExitCode::from(2))
                );
                assert_eq!(fs::read(&path).unwrap(), at_open);
                assert!(opened
                    .composition
                    .session_metadata()
                    .unwrap()
                    .0
                    .name
                    .is_none());
                if mode == "json" {
                    let stdout = std::str::from_utf8(&stdout).unwrap();
                    let events = stdout
                        .lines()
                        .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
                        .collect::<Vec<_>>();
                    assert_eq!(events.len(), 1 + usize::from(recovery));
                    if recovery {
                        assert_eq!(events[0]["type"], "tool_recovery_required");
                        assert_eq!(
                            events[0]["reason"],
                            "the previous run has no confirmed result for this call."
                        );
                    }
                    assert_eq!(
                        events.last().unwrap(),
                        &serde_json::json!({"type":"run_error","error":expected})
                    );
                    assert!(stderr.is_empty());
                } else {
                    assert!(stdout.is_empty());
                    let stderr = std::str::from_utf8(&stderr).unwrap();
                    assert_eq!(stderr.contains("[recovery]"), recovery);
                    assert!(
                        stderr.ends_with(&format!("sawyer: {expected}\n")),
                        "{stderr:?}"
                    );
                }
            }
        }
        assert_eq!(handle.call_count(), 0);
        handle.unregister();
    }

    #[test]
    fn discovery_and_cleanup_are_reported_once_before_admission_in_each_mode() {
        for mode in ["print", "json"] {
            let temp = tempfile::tempdir().unwrap();
            let cwd = Path::new("/fixture");
            let root = temp.path();
            let folder = root.join(location::cwd_segment(cwd));
            let limits = NativeRunSettings::new(20, 1).unwrap();
            let initial = futures::executor::block_on(native_session::open(
                root,
                cwd,
                SessionMode::Resume("selected".into()),
                &limits,
            ))
            .unwrap();
            drop(initial);
            let bad = folder.join("unreadable-header.jsonl");
            fs::write(&bad, vec![b'x'; 128 * 1024]).unwrap();
            let argv = ["--mode", mode, "--continue", "prompt"].map(str::to_owned);
            let Parsed::Run(opts) = parse_args(&argv) else {
                panic!("valid argv")
            };
            let mut session = futures::executor::block_on(native_session::open(
                root,
                cwd,
                SessionMode::from(&*opts),
                &limits,
            ))
            .unwrap();
            assert_eq!(session.location.as_ref().unwrap().id, "selected");
            assert_eq!(session.observations.len(), 1);
            assert!(session.cleanup_diagnostics.is_empty());
            // Pure consumer row for the cleanup vector. Native unlink failures
            // are produced independently by the owning repository fixture.
            session
                .cleanup_diagnostics
                .push("synthetic cleanup reason".into());
            let mut stdout = Vec::new();
            let mut stderr = Vec::new();
            let mut output = Output::new(mode == "json", &mut stdout, &mut stderr);
            report_open(&mut session, &mut output);
            report_open(&mut session, &mut output);
            assert!(stdout.is_empty());
            let expected = format!(
                "sawyer: session: {}: legacy session header exceeds its size limit\nsawyer: session: synthetic cleanup reason\n", bad.display()
            );
            assert_eq!(stderr, expected.as_bytes());
        }
    }

    #[test]
    fn stored_model_selects_its_registered_wire_and_explicit_model_overrides_it() {
        let stored = register_faux_provider(RegisterFauxProviderOptions::default());
        let explicit = register_faux_provider(RegisterFauxProviderOptions::default());
        let mut models = [explicit.get_model().clone(), stored.get_model().clone()];
        models[0].id = "explicit".into();
        models[1].id = "stored".into();
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let cwd = Path::new("/fixture");
        let folder = root.join(location::cwd_segment(cwd));
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("old.jsonl"), concat!(
            r#"{"type":"session","version":3,"id":"selected","timestamp":"old","cwd":"/fixture"}"#,
            "\n",
            r#"{"type":"model_change","id":"m","parentId":null,"timestamp":"then","provider":"test","modelId":"stored"}"#,
            "\n",
            r#"{"type":"thinking_level_change","id":"t","parentId":"m","timestamp":"then","thinkingLevel":"high"}"#,
            "\n"
        )).unwrap();
        let settings = Settings {
            default_model: Some("explicit".into()),
            default_thinking_level: Some("low".into()),
            ..Settings::default()
        };
        for (query, expected, expected_api, flag, reasoning) in [
            (
                None,
                "stored",
                stored.api(),
                None,
                Some(sawyer_ai::ThinkingLevel::High),
            ),
            (
                Some("explicit"),
                "explicit",
                explicit.api(),
                Some("minimal"),
                Some(sawyer_ai::ThinkingLevel::Minimal),
            ),
            (
                Some("missing"),
                "explicit",
                explicit.api(),
                Some("off"),
                None,
            ),
        ] {
            let mut argv = vec!["--mode", "json", "--resume", "selected", "--name", expected];
            if let Some(query) = query {
                argv.extend(["-m", query]);
            }
            if let Some(level) = flag {
                argv.extend(["--thinking", level]);
            }
            argv.push("new prompt");
            let Parsed::Run(opts) =
                parse_args(&argv.into_iter().map(str::to_owned).collect::<Vec<_>>())
            else {
                panic!("valid argv")
            };
            let mut opened = futures::executor::block_on(native_session::open(
                root,
                cwd,
                SessionMode::from(&*opts),
                &NativeRunSettings::new(20, 1).unwrap(),
            ))
            .unwrap();
            let mut stdout = Vec::new();
            let mut stderr = Vec::new();
            let mut output = Output::new(true, &mut stdout, &mut stderr);
            let previous_name = opened
                .composition
                .session_metadata()
                .unwrap()
                .0
                .name
                .clone();
            let selection = prepare(&mut opened, &opts, &models, &settings, &mut output);
            if query == Some("missing") {
                assert_eq!(selection.err(), Some(ExitCode::from(2)));
                assert_eq!(stderr, b"sawyer: --model 'missing' not found\n");
                assert_eq!(
                    opened.composition.session_metadata().unwrap().0.name,
                    previous_name
                );
                continue;
            }
            let selected = selection.unwrap();
            assert_eq!(
                (selected.settings.model.id.as_str(), selected.provider.api()),
                (expected, expected_api)
            );
            assert_eq!(selected.settings.reasoning, reasoning);
            assert_eq!(
                opened
                    .composition
                    .session_metadata()
                    .unwrap()
                    .0
                    .name
                    .as_deref(),
                Some(expected)
            );
            assert!(stderr.is_empty());
            assert!(stdout.is_empty());
        }
        assert_eq!((stored.call_count(), explicit.call_count()), (0, 0));
        stored.unregister();
        explicit.unregister();
    }

    #[test]
    fn headless_empty_protocol_names_api_flag() {
        let handle = register_faux_provider(RegisterFauxProviderOptions::default());
        let mut model = handle.get_model().clone();
        model.api.clear();
        let Parsed::Run(opts) =
            parse_args(&["--mode", "print", "--no-session", "prompt"].map(str::to_owned))
        else {
            panic!("valid argv")
        };
        let root = tempfile::tempdir().unwrap();
        let mut opened = futures::executor::block_on(native_session::open(
            root.path(),
            root.path(),
            SessionMode::from(&*opts),
            &NativeRunSettings::new(20, 1).unwrap(),
        ))
        .unwrap();
        let mut stderr = Vec::new();
        let mut output = Output::new(false, Vec::new(), &mut stderr);
        assert_eq!(
            prepare(
                &mut opened,
                &opts,
                &[model],
                &Settings::default(),
                &mut output
            )
            .err(),
            Some(ExitCode::from(2))
        );
        assert!(String::from_utf8(stderr).unwrap().contains("specify --api"));
        assert_eq!(handle.call_count(), 0);
        handle.unregister();
    }

    #[test]
    fn missing_provider_reports_recovery_before_refusing_held_input_and_name() {
        let handle = register_faux_provider(RegisterFauxProviderOptions::default());
        let mut missing = handle.get_model().clone();
        missing.id = "unregistered-model".into();
        missing.api = "missing-headless-check-fixture".into();
        let models = [handle.get_model().clone(), missing];
        for mode in ["print", "json"] {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path();
            let cwd = Path::new("/fixture");
            let path = location::image_path(&root.join(location::cwd_segment(cwd)), "composition");
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(
                &path,
                include_bytes!("../tests/fixtures/held/unknown-held.session"),
            )
            .unwrap();
            let argv = [
                "--mode",
                mode,
                "--resume",
                "composition",
                "-m",
                "unregistered-model",
                "--name",
                "must not persist",
                "new prompt",
            ]
            .map(str::to_owned);
            let Parsed::Run(opts) = parse_args(&argv) else {
                panic!("valid argv")
            };
            let mut opened = futures::executor::block_on(native_session::open(
                root,
                cwd,
                SessionMode::from(&*opts),
                &NativeRunSettings::new(20, 1).unwrap(),
            ))
            .unwrap();
            assert!(opened
                .composition
                .preflight_held(opts.held)
                .unwrap()
                .is_some());
            let at_open = fs::read(&path).unwrap();
            let mut stdout = Vec::new();
            let mut stderr = Vec::new();
            let mut output = Output::new(mode == "json", &mut stdout, &mut stderr);
            assert_eq!(
                prepare(
                    &mut opened,
                    &opts,
                    &models,
                    &Settings {
                        default_model: Some(models[0].id.clone()),
                        ..Settings::default()
                    },
                    &mut output
                )
                .err(),
                Some(ExitCode::from(2))
            );
            let missing =
                "sawyer: no API provider registered for api: missing-headless-check-fixture\n";
            let reason = "the previous run has no confirmed result for this call.";
            if mode == "print" {
                assert_eq!(
                    stderr,
                    format!(
                        "\n[recovery] echo: {reason}\n{}\n{missing}",
                        sawyer_agent::composition::UNKNOWN_RESULT
                    )
                    .as_bytes()
                );
                assert!(stdout.is_empty());
            } else {
                assert_eq!(stderr, missing.as_bytes());
                assert_eq!(
                    serde_json::from_slice::<serde_json::Value>(&stdout).unwrap(),
                    serde_json::json!({"type":"tool_recovery_required","toolCallId":"unknown","toolName":"echo","reason":reason})
                );
            }
            assert_eq!(fs::read(&path).unwrap(), at_open);
            assert!(opened
                .composition
                .session_metadata()
                .unwrap()
                .0
                .name
                .is_none());
        }
        assert_eq!(handle.call_count(), 0);
        handle.unregister();
    }
}

#[cfg(test)]
mod provider_tests {
    use super::*;
    use sawyer_ai::providers::faux::{register_faux_provider, RegisterFauxProviderOptions};

    #[test]
    fn missing_wire_refuses_before_any_provider_call_in_print_and_json() {
        let handle = register_faux_provider(RegisterFauxProviderOptions {
            api: Some("headless-provider-check-fixture".into()),
            ..Default::default()
        });
        for json in [false, true] {
            let mut stdout = Vec::new();
            let mut stderr = Vec::new();
            let mut output = Output::new(json, &mut stdout, &mut stderr);
            let api = handle.api();
            assert_eq!(provider(api, &mut output).unwrap().api(), api);
            let err = provider("missing-headless-check-fixture", &mut output).err();
            assert_eq!(err, Some(ExitCode::from(2)));
            assert_eq!(
                stderr,
                b"sawyer: no API provider registered for api: missing-headless-check-fixture\n"
            );
            assert!(stdout.is_empty());
            assert_eq!(handle.call_count(), 0);
        }
        handle.unregister();
    }
}
