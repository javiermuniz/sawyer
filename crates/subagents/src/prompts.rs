//! [`build_agent_system_prompt`] assembles a sub-agent system prompt from its
//! config, cwd, env, and the parent prompt.
//!
//! In `append` mode, the parent prompt comes first without a wrapper. When the
//! sub-agent does not declare `skills`, the parent's `<available_skills>` block
//! is stripped. Sub-agents carry a different tool schema than the parent, so
//! turn-1 parent-child KV cache sharing does not occur and unused skill
//! listings waste tokens. Dynamic blocks (`# Agent Memory` and preloaded
//! skills) stay at the tail so later turns in the same child keep prefix cache
//! hits. In `replace` mode, `<active_agent>` comes first.
//!
//! The caller-supplied policy block reaches both modes by two routes. `append`
//! inherits it inside the parent body, and `replace` injects it into the header
//! below.

use std::borrow::Cow;
use std::path::Path;

use sawyer_skills::PreloadedSkill;

use crate::config::{AgentConfig, PromptMode};
use crate::env::EnvInfo;

/// Sub-agent operating instructions injected in `append` mode.
const SUB_AGENT_CONTEXT: &str = include_str!("../prompts/context.md");

/// Fallback identity for `append` mode when there is no parent prompt.
const GENERIC_BASE: &str = include_str!("../prompts/generic-base.md");

/// Identity header injected in `replace` mode (`crates/subagents/prompts/replace-header.md`).
/// Placeholders: `{style}` and `{env_block}`.
const REPLACE_HEADER: &str = include_str!("../prompts/replace-header.md");

/// Builds the final system-prompt string for a sub-agent. `skill_blocks` are
/// appended at the end as `# Preloaded Skill: <name>` sections in both prompt
/// modes. If `memory_block` is present, it is appended after the body and
/// before preloaded skills so dynamic blocks stay at the tail.
pub fn build_agent_system_prompt(
    config: &AgentConfig,
    cwd: &Path,
    env: &EnvInfo,
    parent_prompt: &str,
    memory_block: Option<&str>,
    skill_blocks: &[PreloadedSkill],
    system_policy: Option<&str>,
) -> String {
    // `<active_agent name="…"/>` includes its trailing blank line. Escape XML
    // attribute characters so `name` cannot break tag parsing.
    let active_agent_tag = format!(
        "<active_agent name=\"{}\"/>\n\n",
        escape_xml_attr(&config.name)
    );
    let env_block = env_block(cwd, env);

    let mut prompt = match config.prompt_mode {
        PromptMode::Append => {
            let declares_skills = config
                .skills
                .as_deref()
                .is_some_and(|skills| !skills.is_empty());
            let identity = if parent_prompt.is_empty() {
                Cow::Borrowed(GENERIC_BASE)
            } else if declares_skills {
                Cow::Borrowed(parent_prompt)
            } else {
                let stripped = strip_available_skills_block(parent_prompt);
                if stripped.trim().is_empty() {
                    Cow::Borrowed(GENERIC_BASE)
                } else {
                    stripped
                }
            };
            let custom_section = if config.system_prompt.trim().is_empty() {
                String::new()
            } else {
                format!(
                    "\n\n<agent_instructions>\n{}\n</agent_instructions>",
                    config.system_prompt
                )
            };
            format!(
                "{identity}\n\n{SUB_AGENT_CONTEXT}\n\n{active_agent_tag}{env_block}{custom_section}"
            )
        }
        PromptMode::Replace => {
            // Replace mode drops the parent body, so it uses the explicit
            // policy. Append inherits only what its parent actually contains.
            let (head, rest) = REPLACE_HEADER
                .trim_end()
                .split_once("{style}")
                .expect("owned header has a policy slot");
            let (separator, tail) = rest
                .split_once("{env_block}")
                .expect("owned header has an environment slot");
            let replace_header = match system_policy.filter(|text| !text.is_empty()) {
                Some(text) => format!("{head}{text}{separator}{env_block}{tail}"),
                None => format!("{head}{env_block}{tail}"),
            };
            format!(
                "{active_agent_tag}{replace_header}\n\n{}",
                config.system_prompt
            )
        }
    };

    append_memory_block(&mut prompt, memory_block);
    append_skill_blocks(&mut prompt, skill_blocks);
    prompt
}

/// Appends the `# Agent Memory` block as a trailing section. Does nothing when
/// the agent declares no `memory:` scope.
fn append_memory_block(prompt: &mut String, memory_block: Option<&str>) {
    if let Some(block) = memory_block {
        prompt.push_str("\n\n");
        prompt.push_str(block);
    }
}

/// Appends preloaded skills as `# Preloaded Skill: <name>` sections at the end
/// of the prompt. Each section uses `\n# Preloaded Skill: name\ncontent`,
/// joined by `\n` after a blank line. Does nothing when `skill_blocks` is
/// empty.
fn append_skill_blocks(prompt: &mut String, skill_blocks: &[PreloadedSkill]) {
    if skill_blocks.is_empty() {
        return;
    }
    let sections: Vec<String> = skill_blocks
        .iter()
        .map(|s| format!("\n# Preloaded Skill: {}\n{}", s.name, s.content))
        .collect();
    prompt.push_str("\n\n");
    prompt.push_str(&sections.join("\n"));
}

/// The `# Environment` block.
fn env_block(cwd: &Path, env: &EnvInfo) -> String {
    let git = if env.is_git_repo {
        format!("Git repository: yes\nBranch: {}", env.branch)
    } else {
        "Not a git repository".to_string()
    };
    format!(
        "# Environment\nWorking directory: {}\n{git}\nPlatform: {}",
        cwd.display(),
        env.platform
    )
}

/// Strip `<available_skills>...</available_skills>` blocks that appear after
/// `<project_context>` (or anywhere when no project context is present).
fn strip_available_skills_block(prompt: &str) -> Cow<'_, str> {
    let search_start = prompt
        .rfind("</project_context>")
        .map_or(0, |idx| idx + "</project_context>".len());
    let Some(first) = find_available_skills_span(prompt, search_start) else {
        return Cow::Borrowed(prompt);
    };

    let mut result = remove_span_cleanly(prompt, first.0, first.1);
    let mut cursor = search_start.min(result.len());
    while let Some((start, end)) = find_available_skills_span(&result, cursor) {
        result = remove_span_cleanly(&result, start, end);
        cursor = search_start.min(result.len());
    }
    Cow::Owned(result)
}

/// Find the byte span `(start, end)` of the first standalone
/// `<available_skills>...</available_skills>` block at or after `from`.
fn find_available_skills_span(text: &str, from: usize) -> Option<(usize, usize)> {
    let mut offset = from;
    let mut block_start: Option<usize> = None;

    for raw_line in text[from..].split_inclusive('\n') {
        let line_start = offset;
        let line_no_lf = raw_line.strip_suffix('\n').unwrap_or(raw_line);
        let line = line_no_lf.strip_suffix('\r').unwrap_or(line_no_lf);
        let line_content_end = line_start + line_no_lf.len();
        offset += raw_line.len();

        match block_start {
            None => {
                if line == "<available_skills>" {
                    block_start = Some(line_start);
                } else if line.starts_with("<available_skills>")
                    && line.ends_with("</available_skills>")
                {
                    return Some((line_start, line_content_end));
                }
            }
            Some(start) => {
                if line == "</available_skills>" {
                    return Some((start, line_content_end));
                }
            }
        }
    }

    None
}

/// Remove `text[start..end]` and collapse the separator blank line left behind.
fn remove_span_cleanly(text: &str, start: usize, end: usize) -> String {
    let mut prefix = &text[..start];
    let mut suffix = &text[end..];

    if let Some(trimmed) = prefix.strip_suffix("\n\n") {
        if suffix.is_empty() || suffix.starts_with('\n') {
            prefix = trimmed;
        }
    } else if let Some(trimmed) = prefix.strip_suffix('\n') {
        if suffix.is_empty() || suffix.starts_with('\n') {
            prefix = trimmed;
        }
    } else if prefix.is_empty() {
        if let Some(trimmed) = suffix.strip_prefix("\n\n") {
            suffix = trimmed;
        } else if let Some(trimmed) = suffix.strip_prefix('\n') {
            suffix = trimmed;
        }
    }

    let mut out = String::with_capacity(prefix.len() + suffix.len());
    out.push_str(prefix);
    out.push_str(suffix);
    out
}

/// Escape the five XML attribute special characters.
fn escape_xml_attr(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{AgentConfig, AgentSource, ModelTier};
    use std::path::PathBuf;

    fn cfg(name: &str, mode: PromptMode, body: &str) -> AgentConfig {
        AgentConfig {
            name: name.to_string(),
            display_name: None,
            description: "d".to_string(),
            builtin_tool_names: None,
            disallowed_tools: None,
            model: None,
            model_tier: ModelTier::Inherit,
            thinking: None,
            max_turns: None,
            system_prompt: body.to_string(),
            prompt_mode: mode,
            inherit_context: None,
            run_in_background: None,
            isolated: None,
            isolation: None,
            memory: None,
            skills: None,
            enabled: true,
            source: AgentSource::Default,
            is_default: true,
        }
    }

    fn env() -> EnvInfo {
        EnvInfo {
            is_git_repo: false,
            branch: String::new(),
            platform: "testos".to_string(),
        }
    }

    #[test]
    fn replace_mode_prepends_active_agent_then_body() {
        let p = build_agent_system_prompt(
            &cfg("Explore", PromptMode::Replace, "BODY"),
            &PathBuf::from("/work"),
            &env(),
            "PARENT PROMPT (ignored in replace)",
            None,
            &[],
            None,
        );
        assert!(p.starts_with("<active_agent name=\"Explore\"/>"));
        assert!(p.contains("sawyer coding agent sub-agent"));
        assert!(p.contains("# Environment"));
        assert!(p.contains("Working directory: /work"));
        assert!(p.trim_end().ends_with("BODY"));
        // Replace mode drops the parent identity entirely.
        assert!(!p.contains("PARENT PROMPT"));
    }

    #[test]
    fn append_mode_is_a_parent_twin_with_verbatim_parent_prefix() {
        let p = build_agent_system_prompt(
            &cfg("general-purpose", PromptMode::Append, ""),
            &PathBuf::from("/work"),
            &env(),
            "PARENT SYSTEM PROMPT",
            None,
            &[],
            None,
        );
        // Parent prompt comes first without a wrapper.
        assert!(p.starts_with("PARENT SYSTEM PROMPT\n\n<sub_agent_context>"));
        assert!(p.contains("<active_agent name=\"general-purpose\"/>"));
        // Empty body ⇒ no <agent_instructions> section.
        assert!(!p.contains("<agent_instructions>"));
    }

    #[test]
    fn append_mode_no_parent_uses_generic_base_and_wraps_body() {
        let p = build_agent_system_prompt(
            &cfg("custom", PromptMode::Append, "EXTRA RULES"),
            &PathBuf::from("/work"),
            &env(),
            "",
            None,
            &[],
            None,
        );
        assert!(p.starts_with("# Role\n"));
        assert!(p.contains("<agent_instructions>\nEXTRA RULES\n</agent_instructions>"));
    }

    #[test]
    fn agent_name_is_escaped_in_the_tag() {
        let p = build_agent_system_prompt(
            &cfg("a\"<b>", PromptMode::Replace, "x"),
            &PathBuf::from("/w"),
            &env(),
            "",
            None,
            &[],
            None,
        );
        assert!(p.contains("<active_agent name=\"a&quot;&lt;b&gt;\"/>"));
    }

    #[test]
    fn git_repo_env_block() {
        let e = EnvInfo {
            is_git_repo: true,
            branch: "main".to_string(),
            platform: "macos".to_string(),
        };
        let p = build_agent_system_prompt(
            &cfg("x", PromptMode::Replace, "y"),
            &PathBuf::from("/repo"),
            &e,
            "",
            None,
            &[],
            None,
        );
        assert!(p.contains("Git repository: yes\nBranch: main"));
        assert!(p.contains("Platform: macos"));
    }

    #[test]
    fn preloaded_skills_appended_at_end_in_both_modes() {
        let blocks = vec![
            PreloadedSkill {
                name: "writing-go".to_string(),
                content: "# Writing Go\nUse gofmt.".to_string(),
            },
            PreloadedSkill {
                name: "api".to_string(),
                content: "rules".to_string(),
            },
        ];
        // Replace mode: body then the skill sections.
        let p = build_agent_system_prompt(
            &cfg("x", PromptMode::Replace, "BODY"),
            &PathBuf::from("/w"),
            &env(),
            "",
            None,
            &blocks,
            None,
        );
        assert!(p.contains("# Preloaded Skill: writing-go\n# Writing Go\nUse gofmt."));
        assert!(p.contains("# Preloaded Skill: api\nrules"));
        let body_idx = p.find("BODY").unwrap();
        let skill_idx = p.find("# Preloaded Skill: writing-go").unwrap();
        assert!(body_idx < skill_idx, "skills come after the body");

        // Append mode: appended after the parent-twin content too.
        let p2 = build_agent_system_prompt(
            &cfg("x", PromptMode::Append, ""),
            &PathBuf::from("/w"),
            &env(),
            "PARENT",
            None,
            &blocks,
            None,
        );
        assert!(p2.trim_end().ends_with("# Preloaded Skill: api\nrules"));
    }

    #[test]
    fn no_skill_section_when_none() {
        let p = build_agent_system_prompt(
            &cfg("x", PromptMode::Replace, "BODY"),
            &PathBuf::from("/w"),
            &env(),
            "",
            None,
            &[],
            None,
        );
        assert!(!p.contains("# Preloaded Skill"));
    }

    #[test]
    fn memory_block_injected_after_body_before_skills() {
        let blocks = vec![PreloadedSkill {
            name: "api".to_string(),
            content: "rules".to_string(),
        }];
        let p = build_agent_system_prompt(
            &cfg("x", PromptMode::Replace, "BODY"),
            &PathBuf::from("/w"),
            &env(),
            "",
            Some("# Agent Memory\nMEM"),
            &blocks,
            None,
        );
        assert!(p.contains("# Agent Memory\nMEM"));
        let body_idx = p.find("BODY").unwrap();
        let mem_idx = p.find("# Agent Memory").unwrap();
        let skill_idx = p.find("# Preloaded Skill: api").unwrap();
        assert!(body_idx < mem_idx, "memory comes after the body");
        assert!(mem_idx < skill_idx, "memory comes before skills");
    }

    #[test]
    fn no_memory_block_when_none() {
        let p = build_agent_system_prompt(
            &cfg("x", PromptMode::Replace, "BODY"),
            &PathBuf::from("/w"),
            &env(),
            "",
            None,
            &[],
            None,
        );
        assert!(!p.contains("# Agent Memory"));
    }

    #[test]
    fn replace_mode_carries_writing_style() {
        let p = build_agent_system_prompt(
            &cfg("Explore", PromptMode::Replace, "BODY"),
            &PathBuf::from("/w"),
            &env(),
            // Replace drops the parent, so the block cannot arrive that way.
            "PARENT PROMPT",
            None,
            &[],
            Some("SYNTHETIC POLICY"),
        );
        assert_eq!(p.matches("SYNTHETIC POLICY").count(), 1);
        // Header first, then env, then the agent's own body.
        let style_idx = p.find("SYNTHETIC POLICY").unwrap();
        let env_idx = p.find("# Environment").unwrap();
        let body_idx = p.find("BODY").unwrap();
        assert!(style_idx < env_idx, "style block before the env block");
        assert!(env_idx < body_idx, "env block before the agent body");
        // The header comes from `crates/subagents/prompts/replace-header.md`
        // and both of its placeholders are filled.
        assert!(
            p.contains("You are a sawyer coding agent sub-agent.\nYou have been invoked to handle a specific task autonomously.\n\n"),
            "{p}"
        );
        assert!(!p.contains("{style}"), "{p}");
        assert!(!p.contains("{env_block}"), "{p}");
    }

    #[test]
    fn append_mode_inherits_writing_style_from_parent() {
        // The parent body already carries the block, so append mode must not
        // inject a second copy.
        let parent = "PARENT PROMPT\n\nSYNTHETIC POLICY".to_string();
        let p = build_agent_system_prompt(
            &cfg("general-purpose", PromptMode::Append, ""),
            &PathBuf::from("/w"),
            &env(),
            &parent,
            None,
            &[],
            Some("SYNTHETIC POLICY"),
        );
        assert!(p.starts_with(&parent), "parent prefix stays verbatim");
        assert_eq!(
            p.matches("SYNTHETIC POLICY").count(),
            1,
            "append mode must not duplicate the style block"
        );
    }

    #[test]
    fn explicit_policy_survives_prompt_generations_without_recursive_tools() {
        let policy: std::sync::Arc<str> = "POLICY {env_block} {style} 🦀".into();
        let inherited = policy.clone();
        assert!(std::sync::Arc::ptr_eq(&policy, &inherited));
        let append = cfg("child", PromptMode::Append, "");
        let replace = cfg("grandchild", PromptMode::Replace, "BODY");
        for parent in ["", "CUSTOM BODY"] {
            let first = build_agent_system_prompt(
                &append,
                Path::new("/work"),
                &env(),
                parent,
                None,
                &[],
                Some(&policy),
            );
            assert!(!first.contains(policy.as_ref()));
            if parent.is_empty() {
                assert!(first.starts_with(GENERIC_BASE));
            } else {
                assert!(first.starts_with(parent));
            }
            let second = build_agent_system_prompt(
                &replace,
                Path::new("/work/{style}"),
                &env(),
                &first,
                None,
                &[],
                Some(&inherited),
            );
            assert_eq!(second.matches(policy.as_ref()).count(), 1);
            assert!(second.contains("/work/{style}"));
            let third = build_agent_system_prompt(
                &append,
                Path::new("/work"),
                &env(),
                &second,
                None,
                &[],
                Some(&inherited),
            );
            assert!(third.starts_with(&second));
            assert_eq!(third.matches(policy.as_ref()).count(), 1);
        }
        let absent =
            build_agent_system_prompt(&replace, Path::new("/work"), &env(), "", None, &[], None);
        let empty = build_agent_system_prompt(
            &replace,
            Path::new("/work"),
            &env(),
            "",
            None,
            &[],
            Some(""),
        );
        assert_eq!(absent, empty);
        assert!(!absent.contains("{style}"));
        assert!(!absent.contains("\n\n\n\n"));
    }

    #[test]
    fn append_mode_strips_available_skills_when_no_skills_declared() {
        let parent_with_context = "HEADER\n\n<project_context>\nrules\n</project_context>\n\n\n\
            <available_skills>\nUse the read tool to load a skill.\n  <skill><name>foo</name></skill>\n</available_skills>\n\
            Current date: 2026-12-07\nCurrent working directory: /work";
        let prompt = build_agent_system_prompt(
            &cfg("general-purpose", PromptMode::Append, ""),
            &PathBuf::from("/work"),
            &env(),
            parent_with_context,
            None,
            &[],
            None,
        );
        assert!(!prompt.contains("<available_skills>"), "{prompt}");
        assert!(!prompt.contains("</available_skills>"), "{prompt}");
        assert!(!prompt.contains("<name>foo</name>"), "{prompt}");
        assert!(
            prompt.starts_with(
                "HEADER\n\n<project_context>\nrules\n</project_context>\n\nCurrent date: 2026-12-07\nCurrent working directory: /work\n\n<sub_agent_context>"
            ),
            "{prompt}"
        );

        let parent_no_context = "HEADER\n\n<available_skills>\n  <skill><name>bar</name></skill>\n</available_skills>\nCurrent date: 2026-12-07";
        let prompt2 = build_agent_system_prompt(
            &cfg("general-purpose", PromptMode::Append, ""),
            &PathBuf::from("/work"),
            &env(),
            parent_no_context,
            None,
            &[],
            None,
        );
        assert!(
            prompt2.starts_with("HEADER\nCurrent date: 2026-12-07\n\n<sub_agent_context>"),
            "{prompt2}"
        );

        // An empty skills list behaves the same as None.
        let mut empty_skills = cfg("general-purpose", PromptMode::Append, "");
        empty_skills.skills = Some(Vec::new());
        let prompt3 = build_agent_system_prompt(
            &empty_skills,
            &PathBuf::from("/work"),
            &env(),
            parent_no_context,
            None,
            &[],
            None,
        );
        assert!(!prompt3.contains("<available_skills>"), "{prompt3}");
    }

    #[test]
    fn append_mode_keeps_available_skills_and_preloads_when_skills_declared() {
        let mut agent = cfg("skilled", PromptMode::Append, "CUSTOM");
        agent.skills = Some(vec!["writing-go".to_string()]);
        let blocks = vec![PreloadedSkill {
            name: "writing-go".to_string(),
            content: "# Writing Go\nUse gofmt.".to_string(),
        }];
        let parent = "HEADER\n\n<available_skills>\n  <skill><name>writing-go</name></skill>\n</available_skills>\nCurrent date: 2026-12-07";
        let prompt = build_agent_system_prompt(
            &agent,
            &PathBuf::from("/work"),
            &env(),
            parent,
            None,
            &blocks,
            None,
        );
        assert!(prompt.contains("<available_skills>"), "{prompt}");
        assert!(prompt.contains("# Preloaded Skill: writing-go\n# Writing Go\nUse gofmt."));
    }

    #[test]
    fn append_mode_preserves_available_skills_mentions_inside_project_context() {
        let parent = "HEADER\n\n<project_context>\nDo not edit:\n<available_skills>\nexample\n</available_skills>\n</project_context>\n\n\n\
            <available_skills>\n  <skill><name>real</name></skill>\n</available_skills>\nCurrent date: 2026-12-07";
        let prompt = build_agent_system_prompt(
            &cfg("general-purpose", PromptMode::Append, ""),
            &PathBuf::from("/work"),
            &env(),
            parent,
            None,
            &[],
            None,
        );
        assert!(prompt.contains("Do not edit:\n<available_skills>\nexample\n</available_skills>"));
        assert!(!prompt.contains("<name>real</name>"), "{prompt}");
    }

    #[test]
    fn append_mode_unclosed_available_skills_is_left_untouched() {
        let parent = "HEADER\n\n<available_skills>\n  <skill><name>x</name></skill>\nCurrent date: 2026-12-07";
        let prompt = build_agent_system_prompt(
            &cfg("general-purpose", PromptMode::Append, ""),
            &PathBuf::from("/work"),
            &env(),
            parent,
            None,
            &[],
            None,
        );
        assert!(prompt.starts_with(parent), "{prompt}");
    }
}
