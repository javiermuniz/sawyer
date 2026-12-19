//! Loads user-defined agents from `.md` files with YAML frontmatter and a
//! markdown body (the system prompt). The `skills:` list is parsed and resolved
//! to preloaded content at spawn time through `sawyer-skills`.
//!
//! Discovery scans the global directory (`<config>/agents`) and then the
//! project directory (`<cwd>/.sawyer/agents`). The caller supplies both paths
//! so this crate does not depend on `sawyer-cli`. Project files override global
//! files by name because the registry upserts later entries in place.
//!
//! Malformed files are skipped with a warning so the remaining agents still
//! load.

use std::fs;
use std::io::Write;
use std::path::Path;

use sawyer_ai::ThinkingLevel;
use serde_yaml_ng::Value;

use crate::config::{AgentConfig, AgentSource, IsolationMode, MemoryScope, ModelTier, PromptMode};
use crate::registry::BUILTIN_TOOL_NAMES;

/// Load custom agents from the global dir (if any) then the project dir, in that
/// order. Returns configs in load order; duplicate names are resolved by the
/// registry (later wins → project overrides global).
pub fn load_custom_agents(global_dir: Option<&Path>, project_dir: &Path) -> Vec<AgentConfig> {
    let mut out = Vec::new();
    if let Some(dir) = global_dir {
        load_from_dir(dir, AgentSource::Global, &mut out);
    }
    load_from_dir(project_dir, AgentSource::Project, &mut out);
    out
}

/// Read every `*.md` in `dir` (byte-order sorted for determinism), parsing each
/// into an [`AgentConfig`]. A directory that can't be read is skipped; a single
/// unreadable/malformed file is skipped with a warning (the rest still load).
fn load_from_dir(dir: &Path, source: AgentSource, out: &mut Vec<AgentConfig>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<_> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|x| x.to_str()) == Some("md"))
        .collect();
    files.sort();

    for path in files {
        let Some(name) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let content = match fs::read_to_string(&path) {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!("skipping agent {}: {e}", path.display());
                continue;
            }
        };
        match parse_agent(name, &content, source) {
            Ok(cfg) => out.push(cfg),
            Err(e) => tracing::warn!("skipping agent {}: {e}", path.display()),
        }
    }
}

/// Parse one agent `.md` (frontmatter + body) into an [`AgentConfig`].
fn parse_agent(name: &str, content: &str, source: AgentSource) -> Result<AgentConfig, String> {
    let (fm_text, body) = split_frontmatter(content);
    let fm: Value = match fm_text {
        Some(ref t) if !t.trim().is_empty() => {
            serde_yaml_ng::from_str(t).map_err(|e| format!("invalid frontmatter: {e}"))?
        }
        _ => Value::Null,
    };
    let get = |key: &str| fm.get(key);

    Ok(AgentConfig {
        name: name.to_string(),
        display_name: str_field(get("display_name")),
        description: str_field(get("description")).unwrap_or_else(|| name.to_string()),
        // Custom agents always carry an explicit list (omitted ⇒ all built-ins).
        builtin_tool_names: Some(parse_builtin_tools(name, get("tools"))),
        disallowed_tools: parse_csv_field(get("disallowed_tools")),
        model: str_field(get("model")),
        model_tier: ModelTier::Inherit,
        thinking: parse_thinking(str_field(get("thinking")).as_deref()),
        max_turns: non_negative_int(get("max_turns")),
        system_prompt: body.trim().to_string(),
        prompt_mode: match str_field(get("prompt_mode")).as_deref() {
            Some("append") => PromptMode::Append,
            _ => PromptMode::Replace,
        },
        inherit_context: tri_bool(get("inherit_context")),
        run_in_background: tri_bool(get("run_in_background")),
        isolated: tri_bool(get("isolated")),
        isolation: match str_field(get("isolation")).as_deref() {
            Some("worktree") => Some(IsolationMode::Worktree),
            _ => None,
        },
        memory: parse_memory(str_field(get("memory")).as_deref()),
        // Skills to preload by name (full content). Uses the same CSV/array
        // parsing as `tools` and `disallowed_tools`.
        skills: parse_csv_field(get("skills")),
        // Only a literal boolean `false` disables the agent.
        enabled: !matches!(get("enabled").and_then(Value::as_bool), Some(false)),
        source,
        is_default: false,
    })
}

/// Split a leading `---`-fenced YAML block from the markdown body. No fence (or
/// no closing fence) ⇒ `(None, full content)`.
fn split_frontmatter(content: &str) -> (Option<String>, String) {
    let mut lines = content.lines();
    match lines.next() {
        Some(first) if first.trim_end() == "---" => {}
        _ => return (None, content.to_string()),
    }
    let mut fm = String::new();
    let mut body = String::new();
    let mut in_body = false;
    for line in lines {
        if !in_body && line.trim_end() == "---" {
            in_body = true;
            continue;
        }
        let target = if in_body { &mut body } else { &mut fm };
        target.push_str(line);
        target.push('\n');
    }
    if in_body {
        (Some(fm), body)
    } else {
        (None, content.to_string())
    }
}

// --- field parsers (omitted -> default, none/empty -> nothing, value -> exact) ---

/// Returns a string scalar only (numbers, booleans, and sequences return `None`).
fn str_field(v: Option<&Value>) -> Option<String> {
    v.and_then(Value::as_str).map(str::to_string)
}

/// `tools:` → the built-in name list. Omitted/null ⇒ all built-ins;
/// `none`/empty ⇒ `[]`; `*`/`all` (case-insensitive) ⇒ all built-ins ∪ plain;
/// otherwise the listed plain names. `ext:` entries are dropped (sawyer has no
/// extensions) with a warning.
fn parse_builtin_tools(agent: &str, v: Option<&Value>) -> Vec<String> {
    let entries: Vec<String> = match v {
        None => return all_builtins(),
        Some(val) if val.is_null() => return all_builtins(),
        Some(val) => parse_csv_field(Some(val)).unwrap_or_default(),
    };

    if entries.iter().any(|e| e.starts_with("ext:")) {
        let _ = writeln!(
                std::io::stderr(),
            "sawyer: agent \"{agent}\": `ext:` tool selectors are ignored (sawyer has no extensions)"
        );
    }

    let has_wildcard = entries
        .iter()
        .any(|e| e == "*" || e.eq_ignore_ascii_case("all"));
    let plain: Vec<String> = entries
        .into_iter()
        .filter(|e| e != "*" && !e.eq_ignore_ascii_case("all") && !e.starts_with("ext:"))
        .collect();

    if has_wildcard {
        let mut out = all_builtins();
        for name in plain {
            if !out.contains(&name) {
                out.push(name);
            }
        }
        out
    } else {
        plain
    }
}

/// Trim a scalar/sequence into a non-empty name list. `none`/`""`/null/omitted
/// ⇒ `None`. Used for `disallowed_tools` and (with a default) for `tools`.
fn parse_csv_field(v: Option<&Value>) -> Option<Vec<String>> {
    let v = v?;
    if v.is_null() {
        return None;
    }
    let raw = value_to_csv_string(v)?;
    let raw = raw.trim();
    if raw.is_empty() || raw == "none" {
        return None;
    }
    let items: Vec<String> = raw
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    (!items.is_empty()).then_some(items)
}

/// Returns a scalar string verbatim or joins a sequence with `,`, so `[a, b]`
/// and `"a, b"` both parse to `["a", "b"]`.
fn value_to_csv_string(v: &Value) -> Option<String> {
    if let Some(s) = v.as_str() {
        return Some(s.to_string());
    }
    if let Some(seq) = v.as_sequence() {
        return Some(
            seq.iter()
                .filter_map(scalar_to_string)
                .collect::<Vec<_>>()
                .join(","),
        );
    }
    scalar_to_string(v)
}

fn scalar_to_string(v: &Value) -> Option<String> {
    if let Some(s) = v.as_str() {
        Some(s.to_string())
    } else if let Some(b) = v.as_bool() {
        Some(b.to_string())
    } else if let Some(i) = v.as_i64() {
        Some(i.to_string())
    } else {
        v.as_f64().map(|f| f.to_string())
    }
}

/// Parses a tri-state boolean: absent or null returns `None`, and any other
/// non-boolean value returns `Some(false)`.
fn tri_bool(v: Option<&Value>) -> Option<bool> {
    match v {
        None => None,
        Some(val) if val.is_null() => None,
        Some(val) => Some(val.as_bool().unwrap_or(false)),
    }
}

/// Parses a non-negative integer (`0` means unlimited). Numeric strings return
/// `None` because YAML must produce a number.
fn non_negative_int(v: Option<&Value>) -> Option<usize> {
    let n = v?.as_i64()?;
    (n >= 0).then_some(n as usize)
}

/// Parses a thinking level. `off`, invalid, or absent values return `None`.
fn parse_thinking(s: Option<&str>) -> Option<ThinkingLevel> {
    match s.map(|x| x.trim().to_ascii_lowercase()).as_deref() {
        Some("minimal") => Some(ThinkingLevel::Minimal),
        Some("low") => Some(ThinkingLevel::Low),
        Some("medium") => Some(ThinkingLevel::Medium),
        Some("high") => Some(ThinkingLevel::High),
        Some("xhigh") => Some(ThinkingLevel::Xhigh),
        _ => None,
    }
}

fn parse_memory(s: Option<&str>) -> Option<MemoryScope> {
    match s {
        Some("user") => Some(MemoryScope::User),
        Some("project") => Some(MemoryScope::Project),
        Some("local") => Some(MemoryScope::Local),
        _ => None,
    }
}

fn all_builtins() -> Vec<String> {
    BUILTIN_TOOL_NAMES.iter().map(|s| s.to_string()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use tempfile::tempdir;

    fn write_agent(dir: &Path, name: &str, contents: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join(format!("{name}.md")), contents).unwrap();
    }

    /// Load a single project-dir agent and return its config.
    fn load_one(contents: &str) -> AgentConfig {
        let dir = tempdir().unwrap();
        write_agent(dir.path(), "a", contents);
        let mut agents = load_custom_agents(None, dir.path());
        assert_eq!(agents.len(), 1, "expected exactly one agent");
        agents.pop().unwrap()
    }

    #[test]
    fn minimal_body_only() {
        let a = load_one("You are a helper.");
        assert_eq!(a.name, "a");
        assert_eq!(a.description, "a"); // falls back to filename
        assert_eq!(a.system_prompt, "You are a helper.");
        assert_eq!(a.prompt_mode, PromptMode::Replace);
        assert!(a.enabled);
        assert_eq!(a.source, AgentSource::Project);
        assert!(!a.is_default);
        // Omitted tools ⇒ all built-ins.
        assert_eq!(
            a.builtin_tool_names.as_ref().unwrap().len(),
            BUILTIN_TOOL_NAMES.len()
        );
    }

    #[test]
    fn tools_csv_scalar_and_sequence_equivalent() {
        let csv = load_one("---\ntools: read, grep, find\n---\nbody");
        let seq = load_one("---\ntools:\n  - read\n  - grep\n  - find\n---\nbody");
        let expect = vec!["read".to_string(), "grep".to_string(), "find".to_string()];
        assert_eq!(csv.builtin_tool_names, Some(expect.clone()));
        assert_eq!(seq.builtin_tool_names, Some(expect));
    }

    #[test]
    fn tools_none_is_zero_builtins() {
        let a = load_one("---\ntools: none\n---\nbody");
        assert_eq!(a.builtin_tool_names, Some(vec![]));
    }

    #[test]
    fn tools_wildcard_is_all_builtins() {
        let star = load_one("---\ntools: \"*\"\n---\nbody");
        let all = load_one("---\ntools: all\n---\nbody");
        assert_eq!(
            star.builtin_tool_names.as_ref().unwrap().len(),
            BUILTIN_TOOL_NAMES.len()
        );
        assert_eq!(
            all.builtin_tool_names.as_ref().unwrap().len(),
            BUILTIN_TOOL_NAMES.len()
        );
    }

    #[test]
    fn ext_selectors_dropped_only_ext_means_zero_builtins() {
        let a = load_one("---\ntools: \"ext:mcp/search\"\n---\nbody");
        assert_eq!(a.builtin_tool_names, Some(vec![]));
        // Wildcard composes; ext dropped, built-ins kept.
        let b = load_one("---\ntools: \"*, ext:mcp/search\"\n---\nbody");
        assert_eq!(
            b.builtin_tool_names.as_ref().unwrap().len(),
            BUILTIN_TOOL_NAMES.len()
        );
    }

    #[test]
    fn disallowed_tools_and_unknown_names_pass_through() {
        let a = load_one("---\ntools: read, bash, write\ndisallowed_tools: write, edit\n---\nbody");
        assert_eq!(
            a.builtin_tool_names,
            Some(vec!["read".into(), "bash".into(), "write".into()])
        );
        assert_eq!(
            a.disallowed_tools,
            Some(vec!["write".into(), "edit".into()])
        );
    }

    #[test]
    fn max_turns_semantics() {
        assert_eq!(load_one("---\nmax_turns: 30\n---\n").max_turns, Some(30));
        assert_eq!(load_one("---\nmax_turns: 0\n---\n").max_turns, Some(0)); // unlimited
        assert_eq!(load_one("---\nmax_turns: -1\n---\n").max_turns, None);
        assert_eq!(load_one("---\nmax_turns: \"30\"\n---\n").max_turns, None); // quoted string
        assert_eq!(load_one("body").max_turns, None);
    }

    #[test]
    fn skills_csv_scalar_and_sequence_equivalent() {
        let csv = load_one("---\nskills: api-conventions, writing-go\n---\nbody");
        let seq = load_one("---\nskills:\n  - api-conventions\n  - writing-go\n---\nbody");
        let expect = vec!["api-conventions".to_string(), "writing-go".to_string()];
        assert_eq!(csv.skills, Some(expect.clone()));
        assert_eq!(seq.skills, Some(expect));
        // Absent / none ⇒ no preload.
        assert_eq!(load_one("body").skills, None);
        assert_eq!(load_one("---\nskills: none\n---\nbody").skills, None);
    }

    #[test]
    fn tri_state_booleans() {
        assert_eq!(
            load_one("---\ninherit_context: true\n---\n").inherit_context,
            Some(true)
        );
        assert_eq!(
            load_one("---\ninherit_context: false\n---\n").inherit_context,
            Some(false)
        );
        assert_eq!(load_one("body").inherit_context, None);
        assert_eq!(
            load_one("---\nrun_in_background: true\n---\n").run_in_background,
            Some(true)
        );
        assert_eq!(load_one("---\nisolated: true\n---\n").isolated, Some(true));
    }

    #[test]
    fn thinking_model_promptmode_enabled_isolation() {
        let a = load_one(
            "---\nmodel: anthropic/claude-opus-4-8\nthinking: high\nprompt_mode: append\nisolation: worktree\n---\nhi",
        );
        assert_eq!(a.model.as_deref(), Some("anthropic/claude-opus-4-8"));
        assert_eq!(a.thinking, Some(ThinkingLevel::High));
        assert_eq!(a.prompt_mode, PromptMode::Append);
        assert_eq!(a.isolation, Some(IsolationMode::Worktree));
        assert_eq!(load_one("---\nthinking: off\n---\n").thinking, None);
    }

    #[test]
    fn enabled_only_literal_false_disables() {
        assert!(!load_one("---\nenabled: false\n---\n").enabled);
        assert!(load_one("---\nenabled: true\n---\n").enabled);
        // A quoted string is not the boolean `false`, so the agent stays enabled.
        assert!(load_one("---\nenabled: \"false\"\n---\n").enabled);
    }

    #[test]
    fn display_name_only_if_string() {
        assert_eq!(
            load_one("---\ndisplay_name: Auditor\n---\n")
                .display_name
                .as_deref(),
            Some("Auditor")
        );
        assert_eq!(load_one("---\ndisplay_name: 5\n---\n").display_name, None);
    }

    #[test]
    fn project_overrides_global_by_name() {
        let global = tempdir().unwrap();
        let project = tempdir().unwrap();
        write_agent(global.path(), "aud", "---\ntools: read, grep\n---\nglobal");
        write_agent(project.path(), "aud", "---\ntools: read\n---\nproject");
        let agents = load_custom_agents(Some(global.path()), project.path());
        // Both present in load order; the registry resolves precedence, but the
        // project entry is loaded last and is the one a later upsert keeps.
        assert_eq!(agents.len(), 2);
        let last = agents.last().unwrap();
        assert_eq!(last.source, AgentSource::Project);
        assert_eq!(last.builtin_tool_names, Some(vec!["read".to_string()]));
        assert_eq!(last.system_prompt, "project");
    }

    #[test]
    fn malformed_file_is_skipped_others_load() {
        let dir = tempdir().unwrap();
        // Invalid YAML frontmatter (a mapping value that can't parse).
        write_agent(dir.path(), "bad", "---\ntools: [unclosed\n---\nbody");
        write_agent(dir.path(), "good", "---\ntools: read\n---\nbody");
        let agents = load_custom_agents(None, dir.path());
        let names: Vec<&str> = agents.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, vec!["good"], "bad file skipped, good file loaded");
    }

    #[test]
    fn missing_dir_is_empty_not_error() {
        let missing = PathBuf::from("/no/such/sawyer/agents/dir");
        assert!(load_custom_agents(None, &missing).is_empty());
    }

    #[test]
    fn empty_frontmatter_is_defaults() {
        let a = load_one("---\n---\nbody");
        assert_eq!(a.description, "a");
        assert_eq!(a.system_prompt, "body");
        assert_eq!(
            a.builtin_tool_names.as_ref().unwrap().len(),
            BUILTIN_TOOL_NAMES.len()
        );
    }
}
