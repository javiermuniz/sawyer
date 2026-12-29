//! System prompt construction: tools list, deduplicated guidelines,
//! `<project_context>` files, appended sections, date, and cwd.
//! Supports a custom-prompt override.

use std::collections::HashSet;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

/// Inputs to [`build_system_prompt`].
pub struct SystemPromptOptions<'a> {
    /// Replaces the default prompt body entirely when set.
    pub custom_prompt: Option<&'a str>,
    /// Literal caller-owned policy; custom bodies suppress it.
    pub system_policy: Option<&'a str>,
    /// Extra sections appended after the body (blank entries skipped).
    pub append: &'a [String],
    /// Working directory, shown to the model.
    pub cwd: &'a Path,
    /// Active tool names, used to build the tools list + guidelines.
    pub tool_names: &'a [String],
    /// Pre-loaded project context files as `(display_path, content)`.
    pub context_files: &'a [(String, String)],
    /// Pre-rendered `<available_skills>` block (from
    /// `sawyer_skills::format_skills_for_prompt`), or `None` when there are no
    /// model-invocable skills. Appended after `<project_context>`. Kept
    /// pre-rendered so this module stays decoupled from `sawyer-skills`.
    pub skills_block: Option<&'a str>,
    /// True if `exec` in `tool_names` is the code mode tool of Sawyer.
    /// A configured MCP tool can have the same name. It gets no entry and
    /// no guideline.
    pub code_mode: bool,
}

/// Default prompt body from `crates/cli/prompts/body.md`.
/// Placeholders: `{tools_list}`, `{guidelines}`, and `{style}`.
const BODY: &str = include_str!("../prompts/body.md");

/// Always-on guideline bullets, one per line.
const ALWAYS_ON_GUIDELINES: &str = include_str!("../prompts/tool-guidelines/always-on.md");

/// Bullet that replaces search tools when only `bash` is active.
const BASH_FALLBACK_GUIDELINE: &str = include_str!("../prompts/tool-guidelines/bash-fallback.md");

/// One-line description for a built-in tool, or `None` for unknown tools.
/// Unknown tools are omitted from the visible list.
fn tool_snippet(name: &str) -> Option<&'static str> {
    Some(match name {
        "read" => "read a file (optionally a line range)",
        "write" => "create or overwrite a file",
        "edit" => "apply exact-match edits to a file",
        "bash" => "run a shell command",
        "manage_job" => "list, inspect, or cancel background shell commands. Continue independent work or end your turn after launch. Completed commands return their output automatically. Do not poll or start duplicate copies.",
        "grep" => "search file contents by regex",
        "find" => "find files by glob",
        "ls" => "list a directory",
        "canvas_show" => "show an HTML mockup or URL on the host canvas (the in-app webview)",
        "show_plan" => "show your HTML plan in the host canvas before you ask for approval",
        "request_approval" => "wait for the user to approve your plan or ask for changes",
        "brief_update" => "update the branch brief",
        "report_finding" => "report one code-review finding to the host reviewer, validated live",
        "update_finding" => {
            "revise one finding in the host reviewer's queue: text, severity, or dismissed"
        }
        "dismiss_finding" => "dismiss one finding from the host reviewer's queue, with the reason",
        "list_findings" => "the host reviewer's queue as it stands now, one line per finding",
        "model_validate" => "parse a model and its config with the host checker",
        "model_check" => "model check a model with the host checker, with a trace",
        "model_replay" => "replay a scenario step by step against a model",
        "code_map" => "query the code map: how the code connects, without reading whole files",
        "Agent" => "launch a subagent for an isolated or explicitly requested task",
        "get_subagent_result" => "fetch the result/status of a background subagent",
        "steer_subagent" => "send a course-correcting message to a running subagent",
        "exec" => "run a JavaScript script that calls other tools and returns only its result",
        _ => return None,
    })
}

/// Per-tool prompt guidelines folded into the active guidelines list.
///
/// Duplicates against the always-on bullets are removed. Each CLI-owned tool has
/// one file under `crates/cli/prompts/tool-guidelines/` with one guideline per
/// line. A tool with no guidelines returns an empty string.
fn tool_guidelines(name: &str) -> &'static str {
    match name {
        "read" => include_str!("../prompts/tool-guidelines/read.md"),
        "write" => include_str!("../prompts/tool-guidelines/write.md"),
        "edit" => include_str!("../prompts/tool-guidelines/edit.md"),
        // Work directly by default. Delegate on explicit request or when one
        // Explore child can replace many reads.
        "Agent" => sawyer_subagents::AGENT_TOOL_GUIDELINE,
        // Asking is a first-class move, not a failure: for consequential forks,
        // put the decision to the user with concrete options rather than
        // guessing.
        "ask_user" => {
            include_str!("../prompts/tool-guidelines/ask-user.md")
        }
        // The host canvas is an in-app webview. If the user wants to see
        // something, show it there instead of only describing it.
        "canvas_show" => {
            include_str!("../prompts/tool-guidelines/canvas-show.md")
        }
        // The Assist reporter closes the loop on review passes: one call per
        // finding, the moment it is confirmed, with the validator's feedback
        // treated as authoritative.
        "report_finding" => {
            include_str!("../prompts/tool-guidelines/report-finding.md")
        }
        // The discussion's edit tools: the queue is the reviewer's, so every
        // change is announced, and a dismissal carries its reason.
        "update_finding" => {
            include_str!("../prompts/tool-guidelines/update-finding.md")
        }
        "dismiss_finding" => {
            include_str!("../prompts/tool-guidelines/dismiss-finding.md")
        }
        // Worktree starts are for work that stands alone, and the approval is
        // inside the tool — so the model must not ask for permission first, and
        // must write a brief that reads cold.
        "start_worktree" => {
            include_str!("../prompts/tool-guidelines/start-worktree.md")
        }
        // The code map answers structure questions for a fraction of the
        // tokens a read costs, so it comes before search and read.
        "code_map" => {
            include_str!("../prompts/tool-guidelines/code-map.md")
        }
        // Code mode costs more on a single action, so the direct tools stay
        // the default. A script pays off on many calls or on large output.
        "exec" => {
            include_str!("../prompts/tool-guidelines/exec.md")
        }
        _ => "",
    }
}

/// The non-blank lines of a guidelines file, one guideline each.
fn guideline_lines(block: &str) -> impl Iterator<Item = &str> {
    block.lines().map(str::trim_end).filter(|l| !l.is_empty())
}

/// Append `guideline` to `out` if it is not already present.
fn push_unique(out: &mut Vec<String>, seen: &mut HashSet<String>, guideline: &str) {
    if seen.insert(guideline.to_string()) {
        out.push(guideline.to_string());
    }
}

/// Build the system prompt. See [`SystemPromptOptions`].
pub fn build_system_prompt(opts: &SystemPromptOptions) -> String {
    build_system_prompt_on(opts, &current_date())
}

fn build_system_prompt_on(opts: &SystemPromptOptions, date: &str) -> String {
    let cwd = opts.cwd.to_string_lossy().replace('\\', "/");

    let mut prompt = match opts.custom_prompt {
        Some(custom) => custom.to_string(),
        None => default_body(opts.tool_names, opts.system_policy, opts.code_mode),
    };

    for extra in opts.append {
        let extra = extra.trim();
        if !extra.is_empty() {
            prompt.push_str("\n\n");
            prompt.push_str(extra);
        }
    }

    if !opts.context_files.is_empty() {
        prompt
            .push_str("\n\n<project_context>\n\nProject-specific instructions and guidelines:\n\n");
        for (path, content) in opts.context_files {
            prompt.push_str(&format!(
                "<project_instructions path=\"{path}\">\n{content}\n</project_instructions>\n\n"
            ));
        }
        prompt.push_str("</project_context>\n");
    }

    // Available skills (names + descriptions + locations only — the model reads a
    // skill's file on demand). Placed after project context, before the footer.
    if let Some(block) = opts.skills_block {
        prompt.push_str("\n\n");
        prompt.push_str(block);
    }

    prompt.push_str(&format!("\nCurrent date: {date}"));
    prompt.push_str(&format!("\nCurrent working directory: {cwd}"));
    prompt
}

fn default_body(tool_names: &[String], policy: Option<&str>, code_mode: bool) -> String {
    // The `exec` text describes the code mode tool only.
    let described = |name: &&String| code_mode || name.as_str() != "exec";
    let visible: Vec<String> = tool_names
        .iter()
        .filter(described)
        .filter_map(|name| tool_snippet(name).map(|s| format!("- {name}: {s}")))
        .collect();
    let tools_list = if tool_names.is_empty() {
        "(none)".to_string()
    } else if visible.is_empty() {
        // Keep untrusted server text in the tool definitions, outside the system prompt.
        "(see tool definitions)".to_string()
    } else {
        visible.join("\n")
    };

    let has = |name: &str| tool_names.iter().any(|t| t == name);
    let mut guidelines: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    if has("bash") && !has("grep") && !has("find") && !has("ls") {
        push_unique(
            &mut guidelines,
            &mut seen,
            BASH_FALLBACK_GUIDELINE.trim_end(),
        );
    }
    // Per-tool guidelines (read/write/edit), in the order the tools appear.
    for name in tool_names.iter().filter(described) {
        for guideline in guideline_lines(tool_guidelines(name)) {
            push_unique(&mut guidelines, &mut seen, guideline);
        }
    }
    for guideline in guideline_lines(ALWAYS_ON_GUIDELINES) {
        push_unique(&mut guidelines, &mut seen, guideline);
    }
    let guidelines = guidelines
        .iter()
        .map(|g| format!("- {g}"))
        .collect::<Vec<_>>()
        .join("\n");

    let body = BODY
        .replace("{tools_list}", &tools_list)
        .replace("{guidelines}", &guidelines);
    match policy.filter(|text| !text.is_empty()) {
        Some(text) => body.replace("{style}", text),
        None => body.replace("\n\n{style}", ""),
    }
}

fn current_date() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    date_from_epoch_secs(secs)
}

fn date_from_epoch_secs(secs: i64) -> String {
    let (year, month, day) = sawyer_agent::session::civil_from_days(secs.div_euclid(86_400));
    format!("{year:04}-{month:02}-{day:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts<'a>(
        custom: Option<&'a str>,
        append: &'a [String],
        tools: &'a [String],
        ctx: &'a [(String, String)],
    ) -> SystemPromptOptions<'a> {
        SystemPromptOptions {
            custom_prompt: custom,
            system_policy: None,
            append,
            cwd: Path::new("/work/app"),
            tool_names: tools,
            context_files: ctx,
            skills_block: None,
            code_mode: false,
        }
    }

    #[test]
    fn date_from_epoch_is_correct() {
        assert_eq!(date_from_epoch_secs(0), "1970-01-01");
        assert_eq!(date_from_epoch_secs(1_609_459_200), "2021-01-01");
    }

    #[test]
    fn default_prompt_lists_tools_and_cwd() {
        let tools = vec!["read".to_string(), "bash".to_string()];
        let p = build_system_prompt(&opts(None, &[], &tools, &[]));
        assert!(p.contains("You are sawyer"));
        assert!(p.contains("- read: read a file"));
        assert!(p.contains("- bash: run a shell command"));
        assert!(p.contains("Current working directory: /work/app"));
        assert!(p.contains("Current date: "));
    }

    #[test]
    fn a_remote_only_run_does_not_claim_that_no_tools_are_available() {
        let tools = vec!["new_remote_tool".to_string()];
        let prompt = build_system_prompt(&opts(None, &[], &tools, &[]));
        assert!(!prompt.contains("(none)"));
        assert!(!prompt.contains("new_remote_tool"));
        assert!(build_system_prompt(&opts(None, &[], &[], &[])).contains("(none)"));
    }

    #[test]
    fn custom_prompt_replaces_body_but_keeps_footer() {
        let p = build_system_prompt(&opts(Some("CUSTOM BODY"), &[], &[], &[]));
        assert!(p.starts_with("CUSTOM BODY"));
        assert!(!p.contains("You are sawyer"));
        assert!(p.contains("Current working directory: /work/app"));
    }

    #[test]
    fn append_and_context_are_included() {
        let append = vec!["EXTRA RULE".to_string(), "  ".to_string()];
        let ctx = vec![("AGENTS.md".to_string(), "be nice".to_string())];
        let tools = vec!["read".to_string()];
        let p = build_system_prompt(&opts(None, &append, &tools, &ctx));
        assert!(p.contains("EXTRA RULE"));
        assert!(p.contains("<project_instructions path=\"AGENTS.md\">"));
        assert!(p.contains("be nice"));
    }

    #[test]
    fn bash_only_adds_file_ops_guideline() {
        let tools = vec!["bash".to_string()];
        let p = build_system_prompt(&opts(None, &[], &tools, &[]));
        assert!(p.contains("Use bash for file operations"));
    }

    #[test]
    fn per_tool_guidelines_included_for_active_tools() {
        let tools = vec!["read".to_string(), "write".to_string(), "edit".to_string()];
        let p = build_system_prompt(&opts(None, &[], &tools, &[]));
        assert!(p.contains("Use read to examine files instead of cat or sed."));
        assert!(p.contains("Use write only for new files or complete rewrites."));
        assert!(p.contains("use one edit call per file with all replacements in edits[]"));
        assert!(p.contains("edits[].oldText must match exactly once in the original file"));
        assert!(p.contains("Keep it short and unique."));
        assert!(p.contains("Merge nearby changes. Do not overlap or nest edits."));
    }

    #[test]
    fn guidelines_absent_for_inactive_tools() {
        let tools = vec!["bash".to_string()];
        let p = build_system_prompt(&opts(None, &[], &tools, &[]));
        assert!(!p.contains("Use read to examine files"));
        assert!(!p.contains("edits[].oldText"));
    }

    #[test]
    fn subagent_tools_listed_and_delegation_guidance_when_agent_active() {
        let tools = vec![
            "read".to_string(),
            "Agent".to_string(),
            "get_subagent_result".to_string(),
            "steer_subagent".to_string(),
        ];
        let p = build_system_prompt(&opts(None, &[], &tools, &[]));
        assert!(p.contains("- Agent: launch a subagent"));
        assert!(p.contains("- get_subagent_result: fetch the result"));
        assert!(p.contains("- steer_subagent: send a course-correcting"));
        for rule in [
            "Work directly by default on single-feature implementation",
            "Do not spawn a child for a small script, benchmark, or localized verification",
            "Multiple files alone do not justify a child",
            "do not fan out parallel `general-purpose` writers on shared types, contracts, or APIs",
            "explicitly requests delegation",
            "Use one Explore child",
            "replace many reads",
            "answered independently",
            "pass a smaller `model` when one is available",
            "For follow-ups to a background agent, pass the returned agent ID to `resume`",
            "Inherit conversation history only",
        ] {
            assert!(p.contains(rule), "missing delegation rule: {rule}");
        }
        assert!(!p.contains("Delegate by default"));
    }

    #[test]
    fn exec_entry_and_guideline_show_only_when_the_tool_is_active() {
        let direct = vec!["read".to_string(), "grep".to_string(), "bash".to_string()];
        let mut with_code = direct.clone();
        with_code.push("exec".to_string());
        let entry = "- exec: run a JavaScript script that calls other tools";
        let guidelines = [
            "- Use exec for many related tool calls, or to filter large tool output in a script.",
            "- Use the direct tools for a single action.",
        ];

        let off = build_system_prompt_on(&opts(None, &[], &direct, &[]), "2026-12-12");
        assert!(!off.contains("- exec:"), "{off}");

        // An MCP tool with the same name gets no code mode text.
        let same_name = build_system_prompt_on(&opts(None, &[], &with_code, &[]), "2026-12-12");
        assert_eq!(same_name, off);

        let mut code_mode = opts(None, &[], &with_code, &[]);
        code_mode.code_mode = true;
        let on = build_system_prompt_on(&code_mode, "2026-12-12");
        assert_eq!(on.matches(entry).count(), 1);
        for guideline in guidelines {
            assert_eq!(on.matches(guideline).count(), 1, "{guideline}");
        }
        // The direct tools stay in the list.
        for tool in ["- read: ", "- grep: ", "- bash: "] {
            assert!(on.contains(tool), "{tool}");
        }
        // The prompt with code mode off is the same prompt minus these lines.
        let stripped: Vec<&str> = on
            .lines()
            .filter(|line| !line.starts_with(entry) && !guidelines.contains(line))
            .collect();
        assert_eq!(stripped, off.lines().collect::<Vec<_>>());
    }

    #[test]
    fn no_subagent_guidance_when_agent_inactive() {
        let tools = vec!["read".to_string(), "bash".to_string()];
        let p = build_system_prompt(&opts(None, &[], &tools, &[]));
        assert!(!p.contains("- Agent: launch a subagent"));
        assert!(!p.contains("Work directly by default"));
        assert!(!p.contains("Use one Explore child"));
    }

    #[test]
    fn skills_block_appended_after_context_before_footer() {
        let ctx = vec![("AGENTS.md".to_string(), "rules".to_string())];
        let tools = vec!["read".to_string()];
        let mut o = opts(None, &[], &tools, &ctx);
        o.skills_block =
            Some("<available_skills>\n  <skill><name>x</name></skill>\n</available_skills>");
        let p = build_system_prompt(&o);
        let ctx_idx = p.find("</project_context>").unwrap();
        let skills_idx = p.find("<available_skills>").unwrap();
        let date_idx = p.find("Current date:").unwrap();
        assert!(ctx_idx < skills_idx, "skills come after project context");
        assert!(skills_idx < date_idx, "skills come before the date footer");
    }

    #[test]
    fn no_skills_block_when_none() {
        let p = build_system_prompt(&opts(None, &[], &["read".to_string()], &[]));
        assert!(!p.contains("<available_skills>"));
    }

    #[test]
    fn default_prompt_keeps_working_developer_guidance() {
        let p = build_system_prompt(&opts(None, &[], &[], &[]));
        for rule in [
            "The user is a working developer.",
            "Be concise.",
            "Use standard technical vocabulary and do not define it.",
            "Proceed without a question on routine, reversible actions",
            "Skip routine narration.",
            "If you disagree, explain why once. Then follow the user's decision.",
            "Follow project instructions and repository rules.",
        ] {
            assert!(p.contains(rule), "missing default guidance: {rule}");
        }
        assert!(!p.contains("Operating level:"));
    }

    #[test]
    fn default_prompt_respects_direct_authorization_and_required_approvals() {
        let tools = ["bash".to_string(), "ask_user".to_string()];
        let p = build_system_prompt(&opts(None, &[], &tools, &[]));
        assert_eq!(p.matches("Authorization:").count(), 1);
        assert!(!p.contains("Autonomy:"));
        for rule in [
            "Stay within the authorized workspace and scope.",
            "The request authorizes named actions and the routine steps necessary to complete them within scope.",
            "Resolve routine choices from repository settings and task context.",
            "For an unclear material choice, use ask_user only for that choice.",
            "Include options and a recommendation.",
            "Use ask_user before you expand scope.",
            "Always ask for separate confirmation before destructive or hard-to-reverse actions",
            "a force push or deletion of a remote branch",
            "State the risk in one sentence.",
            "Honor explicit waivers of rules the user controls.",
            "For other blocking rules, explain the conflict and ask how to proceed.",
            "If the runtime requires approval, use its approval flow without a duplicate question.",
            "Never bypass tool approvals, denials or access controls. Do not switch tools to bypass them.",
            "If asked to commit, push and open a PR, do all three when the target is clear.",
            "Return the PR URL. For a commit alone, stop after the commit.",
            "A PR request authorizes pushing the intended source branch if necessary, not merging.",
        ] {
            assert!(p.contains(rule), "missing authorization rule: {rule}");
        }
        // Include the active tool guidelines. A second, blanket instruction
        // there can contradict the authorization rule in the body.
        let external_approvals: Vec<_> = p
            .lines()
            .filter(|line| {
                let line = line.to_lowercase();
                (line.contains("external") || line.contains("outside this project"))
                    && ["ask", "confirm", "approval"]
                        .iter()
                        .any(|word| line.contains(word))
            })
            .collect();
        assert_eq!(
            external_approvals,
            ["- Do not ask for approval again solely because an authorized action writes to an external service."]
        );
    }

    #[test]
    fn default_prompt_continues_past_milestones() {
        let p = build_system_prompt(&opts(None, &[], &[], &[]));
        assert!(
            p.contains("Continue past milestones until you complete and check the requested goal")
        );
        assert!(p.contains("or a blocker prevents further authorized work."));
        assert!(p.contains("Stop if the user asks you to stop."));
        assert!(p.contains("Do not end a turn just to report a milestone."));
        assert!(p.contains("Continue after progress updates."));
        assert!(p.contains("Report blockers and completed steps."));
        assert!(p.contains("State failed tests, skipped steps and partial work plainly."));
    }

    #[test]
    fn default_coding_prompt_stays_compact() {
        let tools = ["read", "bash", "edit", "write", "ls", "find", "grep"].map(String::from);
        let prompt = build_system_prompt_on(&opts(None, &[], &tools, &[]), "2026-12-25");
        assert!(
            prompt.len() <= 3000,
            "default prompt: {} bytes",
            prompt.len()
        );
    }

    #[test]
    fn default_guidance_precedes_append_and_context() {
        let append = vec!["EXTRA RULE".to_string()];
        let ctx = vec![("AGENTS.md".to_string(), "rules".to_string())];
        let p = build_system_prompt(&opts(None, &append, &[], &ctx));
        let guidance_idx = p.find("Authorization:").unwrap();
        let append_idx = p.find("EXTRA RULE").unwrap();
        let ctx_idx = p.find("<project_context>").unwrap();
        assert!(guidance_idx < append_idx, "guidance before append sections");
        assert!(append_idx < ctx_idx, "append before project context");
    }

    #[test]
    fn conciseness_bullet_removed_from_shared_guidelines() {
        let p = build_system_prompt(&opts(None, &[], &["read".to_string()], &[]));
        assert!(!p.contains("Be concise in your responses"));
    }

    #[test]
    fn policy_follows_default_guidance() {
        let append = vec!["EXTRA RULE".to_string()];
        let mut o = opts(None, &append, &[], &[]);
        o.system_policy = Some("SYNTHETIC POLICY");
        let p = build_system_prompt(&o);
        let guidance_idx = p.find("Authorization:").unwrap();
        let policy_idx = p.find("SYNTHETIC POLICY").unwrap();
        let append_idx = p.find("EXTRA RULE").unwrap();
        assert!(guidance_idx < policy_idx, "policy after default guidance");
        assert!(policy_idx < append_idx, "policy before append sections");
    }

    #[test]
    fn custom_prompt_suppresses_policy_and_default_guidance() {
        for policy in [None, Some("SYNTHETIC POLICY")] {
            let mut o = opts(Some("CUSTOM BODY"), &[], &[], &[]);
            o.system_policy = policy;
            let p = build_system_prompt(&o);
            assert!(!p.contains("SYNTHETIC POLICY"));
            assert!(!p.contains("Authorization:"));
            assert!(p.starts_with("CUSTOM BODY"));
        }
    }

    #[test]
    fn explicit_date_changes_only_the_prompt_footer() {
        let o = opts(None, &[], &[], &[]);
        let before = build_system_prompt_on(&o, "2026-11-22");
        let after = build_system_prompt_on(&o, "2026-11-23");
        assert_ne!(before, after);
        assert_eq!(
            before.replace("Current date: 2026-11-22", "Current date: 2026-11-23"),
            after
        );
    }

    #[test]
    fn supplied_policy_is_literal_and_absence_has_no_empty_section() {
        let mut o = opts(None, &[], &[], &[]);
        let absent = build_system_prompt_on(&o, "2026-11-23");
        o.system_policy = Some("");
        assert_eq!(build_system_prompt_on(&o, "2026-11-23"), absent);
        assert!(!absent.contains("{style}"));
        let text = "POLICY {style} {level} {env_block}\n\"literal\" 🦀";
        o.system_policy = Some(text);
        let supplied = build_system_prompt_on(&o, "2026-11-23");
        assert_eq!(supplied.matches(text).count(), 1);
        assert_eq!(supplied.replace(&format!("\n\n{text}"), ""), absent);
    }

    proptest::proptest! {
        #![proptest_config(proptest::test_runner::Config::with_cases(128))]
        #[test]
        fn prop_policy_keeps_arbitrary_text_and_custom_body_is_independent(
            text in proptest::collection::vec(proptest::char::any(), 1..512),
        ) {
            let text: String = text.into_iter().collect();
            let marker = "UNIQUE_POLICY_SLOT_FOR_ORACLE";
            let template = default_body(&[], Some(marker), false);
            let (prefix, suffix) = template.split_once(marker).unwrap();
            let expected = format!("{prefix}{text}{suffix}");
            proptest::prop_assert_eq!(default_body(&[], Some(&text), false), expected);
            let mut custom = opts(Some("CUSTOM BODY"), &[], &[], &[]);
            let without = build_system_prompt_on(&custom, "2026-11-23");
            custom.system_policy = Some(&text);
            proptest::prop_assert_eq!(build_system_prompt_on(&custom, "2026-11-23"), without);
        }
    }

    /// Check for mechanical STE violations in the default body.
    /// `what` names the subject in failure messages.
    fn assert_obeys_style_rules(what: &str, text: &str) {
        let lower = text.to_lowercase();

        assert!(!text.contains(';'), "{what}: semicolon (Rule 8.1)");

        // Banned modals (Rule 3.2 / the modal ladder). Checked with padding so
        // "maybe" or "shoulder" cannot produce a false hit.
        for modal in ["should", "would", "may", "might", "could"] {
            for pattern in [
                format!(" {modal} "),
                format!(" {modal},"),
                format!(" {modal}."),
            ] {
                assert!(
                    !lower.contains(&pattern),
                    "{what}: banned modal \"{modal}\""
                );
            }
        }

        // Present perfect (Rule 3.4).
        assert!(
            !lower.contains("has been") && !lower.contains("have been"),
            "{what}: present perfect"
        );

        // Contractions (Rule 4.2). Possessive "user's" is legal, so only verb
        // contractions are listed.
        for contraction in [
            "don't", "doesn't", "isn't", "aren't", "won't", "can't", "it's", "you're", "we'll",
            "you'll", "they're",
        ] {
            assert!(
                !lower.contains(contraction),
                "{what}: contraction \"{contraction}\""
            );
        }

        // Participial clauses hung off a comma (Rule 3.5): ", making it easy
        // to..." and friends.
        for tail in text.split(", ").skip(1) {
            let first = tail.split([' ', '.', ',']).next().unwrap_or("");
            assert!(
                !(first.len() > 4 && first.ends_with("ing")),
                "{what}: \"-ing\" clause after a comma: \", {first}\""
            );
        }
    }

    /// Every tool's guidelines, plus the always-on bullets and the fixed body
    /// text, now obey the rules. Linting the whole generated body (minus
    /// the supplied policy, which must name the banned modals in
    /// order to ban them) is the strongest available guard: a new guideline
    /// written in default LLM prose fails here without anyone remembering to
    /// register it.
    #[test]
    fn whole_default_body_obeys_the_style_rules() {
        let tools: Vec<String> = [
            "read",
            "write",
            "edit",
            "bash",
            "grep",
            "find",
            "ls",
            "canvas_show",
            "report_finding",
            "update_finding",
            "dismiss_finding",
            "list_findings",
            "Agent",
            "get_subagent_result",
            "steer_subagent",
            "ask_user",
            "exec",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();

        let body = default_body(&tools, None, true);
        assert_obeys_style_rules("default body", &body);
    }

    /// `bash` is gated behind the "no grep/find/ls" branch, so the sweep above
    /// never reaches its bullet. Lint it on its own.
    #[test]
    fn bash_only_file_ops_bullet_obeys_the_style_rules() {
        let body = default_body(&["bash".to_string()], None, false);
        assert_obeys_style_rules("bash-only body", &body);
    }
}
