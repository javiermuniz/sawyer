//! One-line tool-call formatting shared by the TUI reducer and print modes.
//!
//! Includes rich per-tool summaries, status-line phase verbs, flat `key=value`
//! formatting for unknown tools, and compact JSON for print mode.

use std::path::Path;

/// Format `args` as compact JSON truncated to `cap` characters.
pub(crate) fn compact_json(args: &serde_json::Value, cap: usize) -> String {
    let s = args.to_string();
    truncate_chars(&s, cap)
}

/// Cap for TUI transcript and ledger fallback labels.
pub(crate) const COMPACT_CAP_TUI: usize = 80;
/// Cap for print and JSON mode stderr `[tool]` echo.
pub(crate) const COMPACT_CAP_PRINT: usize = 120;

/// Strip an `mcp__<server>__` prefix when the inner tool has dedicated formatting.
fn canonical_tool_name(name: &str) -> &str {
    if let Some(rest) = name.strip_prefix("mcp__") {
        if let Some((_, inner)) = rest.rsplit_once("__") {
            if matches!(inner, "messages_send" | "team_list") {
                return inner;
            }
        }
    }
    name
}

/// Stored sessions can have the old name. This check is for display only.
pub(super) fn is_script(name: &str) -> bool {
    matches!(
        name,
        sawyer_codemode::EXEC | sawyer_codemode::STORED_SCRIPT_NAME
    )
}

/// Return a gerund phase verb for the currently running tool.
pub(crate) fn tool_phase_verb(name: &str, args: &serde_json::Value) -> String {
    let clean = |v: &str| oneline(&super::sanitize::for_display(v));
    let str_arg = |k: &str| {
        args.get(k)
            .and_then(|v| v.as_str())
            .map(clean)
            .filter(|s| !s.is_empty())
    };
    let path = args.get("path").and_then(|v| v.as_str()).unwrap_or("");
    let base = path.rsplit('/').next().filter(|s| !s.is_empty()).map(clean);
    match (canonical_tool_name(name), base.as_deref()) {
        ("read", Some(f)) => format!("reading {f}"),
        ("read", None) => "reading file".to_string(),
        ("edit" | "write", Some(f)) => format!("editing {f}"),
        ("edit" | "write", None) => "editing file".to_string(),
        ("ls", Some(f)) => format!("listing {f}"),
        ("ls", None) => "listing directory".to_string(),
        ("grep" | "find", _) => "searching".to_string(),
        ("bash", _) => "running bash".to_string(),
        ("manage_job", _) => match str_arg("action").as_deref() {
            Some("list") => "listing background jobs".to_string(),
            Some("status") => "checking background job".to_string(),
            Some("output") => "reading job output".to_string(),
            Some("cancel") => "cancelling background job".to_string(),
            _ => "managing background jobs".to_string(),
        },
        (tool, _) if is_script(tool) => "running script".to_string(),
        ("open_skill", _) => match str_arg("name").or_else(|| str_arg("skill")) {
            Some(skill) => format!("opening skill {skill}"),
            None => "opening skill".to_string(),
        },
        ("agent" | "Agent", _) => match str_arg("subagent_type") {
            Some(kind) => format!("running {kind} agent"),
            None => "running sub-agent".to_string(),
        },
        ("get_subagent_result", _) => {
            if args.get("wait").and_then(|v| v.as_bool()) == Some(true) {
                "waiting for sub-agent".to_string()
            } else {
                "checking sub-agent".to_string()
            }
        }
        ("steer_subagent", _) => "steering sub-agent".to_string(),
        ("present_plan", _) => "presenting plan".to_string(),
        ("ask_user", _) => "asking user".to_string(),
        ("code_map", _) => "querying code map".to_string(),
        ("canvas_show", _) => "updating canvas".to_string(),
        ("fetch_url", _) => "fetching url".to_string(),
        ("research", _) => "researching".to_string(),
        ("brief_update", _) => "updating brief".to_string(),
        ("messages_send", _) => match str_arg("to") {
            Some(target) => format!("sending message to {target}"),
            None => "sending message".to_string(),
        },
        ("team_list", _) => "listing agents".to_string(),
        ("mcp_search", _) => "searching tools".to_string(),
        ("mcp_call", _) => match str_arg("tool").or_else(|| str_arg("name")) {
            Some(tool) => format!("calling {tool}"),
            None => "calling MCP tool".to_string(),
        },
        (_, _) => format!("running {name}"),
    }
}

/// Display a path relative to `base` when it sits under `base`.
pub(crate) fn rel_path(p: &str, base: &Path) -> String {
    match Path::new(p).strip_prefix(base) {
        Ok(rel) => {
            let s = rel.to_string_lossy();
            if s.is_empty() {
                ".".to_string()
            } else {
                s.into_owned()
            }
        }
        Err(_) => p.to_string(),
    }
}

/// Return `_call_description` without terminal controls or line breaks.
pub(crate) fn call_description(args: &serde_json::Value) -> Option<String> {
    args.get(sawyer_ai::call_description::CALL_DESCRIPTION)?
        .as_str()
        .map(|value| oneline(&super::sanitize::for_display(value)))
        .filter(|s| !s.is_empty())
}

/// Build a compact one-line summary of a tool call.
///
/// `_call_description` always runs first to keep model-authored labels.
/// Built-in tools have readable fallbacks. Unknown tools format flat JSON
/// arguments as `key=value` pairs.
pub(crate) fn format_tool_call(name: &str, args: &serde_json::Value, base: &Path) -> String {
    if let Some(label) = call_description(args) {
        return format!("{name} {label}");
    }
    let clean = |v: &str| oneline(&super::sanitize::for_display(v));
    let s = |k: &str| args.get(k).and_then(|v| v.as_str());
    let sc = |k: &str| s(k).map(clean).filter(|v| !v.is_empty());

    let detail = match canonical_tool_name(name) {
        "read" | "write" | "edit" => s("path").map(|p| rel_path(&clean(p), base)),
        "ls" => Some(rel_path(&clean(s("path").unwrap_or(".")), base)),
        "bash" => sc("description").or_else(|| sc("command")),
        "manage_job" => match (sc("action"), sc("job_id")) {
            (Some(action), Some(id)) => Some(format!("{action} {id}")),
            (Some(action), None) => Some(action),
            (None, Some(id)) => Some(id),
            (None, None) => None,
        },
        // A script has many lines. Show its size and its first line of code.
        tool if is_script(tool) => s("code").map(|code| {
            let lines = code.lines().filter(|l| !l.trim().is_empty()).count();
            let first = code
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty() && !l.starts_with("//"))
                .map(|l| truncate_chars(&clean(l), 48))
                .unwrap_or_default();
            let unit = if lines == 1 { "line" } else { "lines" };
            format!("script ({lines} {unit}): {first}")
        }),
        "find" => sc("pattern").map(|p| match s("path") {
            Some(path) => format!("{p} in {}", rel_path(&clean(path), base)),
            None => p,
        }),
        "grep" => sc("pattern").map(|p| {
            if let Some(path) = s("path") {
                format!("{p} in {}", rel_path(&clean(path), base))
            } else if let Some(glob) = sc("glob") {
                format!("{p} ({glob})")
            } else {
                p
            }
        }),
        "open_skill" => sc("name").or_else(|| sc("skill")),
        "agent" | "Agent" => {
            if let Some(resume) = sc("resume") {
                match sc("description") {
                    Some(desc) => Some(format!("resume {resume}: {desc}")),
                    None => Some(format!("resume {resume}")),
                }
            } else {
                match (sc("subagent_type"), sc("description")) {
                    (Some(kind), Some(desc)) => Some(format!("{kind}: {desc}")),
                    (None, Some(desc)) => Some(desc),
                    (Some(kind), None) => Some(kind),
                    (None, None) => sc("prompt").map(|p| truncate_chars(&p, 60)),
                }
            }
        }
        "get_subagent_result" => sc("agent_id").map(|id| {
            if args.get("wait").and_then(|v| v.as_bool()) == Some(true) {
                format!("{id} (wait)")
            } else {
                id
            }
        }),
        "steer_subagent" => match (sc("agent_id"), sc("message")) {
            (Some(id), Some(msg)) => Some(format!("{id} — {}", truncate_chars(&msg, 48))),
            (Some(id), None) => Some(id),
            (None, Some(msg)) => Some(truncate_chars(&msg, 60)),
            (None, None) => None,
        },
        "present_plan" => sc("title")
            .or_else(|| {
                s("plan").and_then(|plan| {
                    plan.lines()
                        .map(|l| l.trim().trim_start_matches('#').trim())
                        .find(|l| !l.is_empty())
                        .map(|l| truncate_chars(&clean(l), 60))
                })
            })
            .or_else(|| Some("plan".to_string())),
        "ask_user" => sc("reason").or_else(|| {
            let qs = args.get("questions").and_then(|v| v.as_array())?;
            match qs.len() {
                0 => None,
                1 => qs[0]
                    .get("header")
                    .or_else(|| qs[0].get("prompt"))
                    .and_then(|v| v.as_str())
                    .map(|v| truncate_chars(&clean(v), 60)),
                n => {
                    let headers: Vec<String> = qs
                        .iter()
                        .filter_map(|q| q.get("header").and_then(|v| v.as_str()))
                        .map(clean)
                        .filter(|h| !h.is_empty())
                        .collect();
                    if headers.is_empty() {
                        Some(format!("{n} questions"))
                    } else {
                        Some(format!("{n} questions ({})", headers.join(", ")))
                    }
                }
            }
        }),
        "code_map" => {
            let action = sc("mode")
                .or_else(|| sc("action"))
                .or_else(|| sc("command"))
                .or_else(|| sc("op"));
            let target = sc("query")
                .or_else(|| sc("symbol"))
                .or_else(|| {
                    args.get("symbols")
                        .and_then(|v| v.as_array())
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|v| v.as_str().map(clean))
                                .collect::<Vec<_>>()
                                .join(", ")
                        })
                        .filter(|s| !s.is_empty())
                })
                .or_else(|| s("path").map(|p| rel_path(&clean(p), base)));
            match (action, target) {
                (Some(a), Some(t)) => Some(format!("{a} {t}")),
                (Some(a), None) => Some(a),
                (None, Some(t)) => Some(t),
                (None, None) => None,
            }
        }
        "canvas_show" => sc("title")
            .or_else(|| s("path").map(|p| rel_path(&clean(p), base)))
            .or_else(|| sc("url")),
        "fetch_url" => sc("url"),
        "research" => sc("query")
            .or_else(|| sc("topic"))
            .or_else(|| sc("prompt").map(|p| truncate_chars(&p, 60))),
        "brief_update" => sc("summary")
            .or_else(|| sc("goal"))
            .or_else(|| sc("status"))
            .or_else(|| sc("brief").map(|b| truncate_chars(&b, 60)))
            .or_else(|| Some("update brief".to_string())),
        "messages_send" => {
            let reply_to = args.get("reply_to").and_then(|v| match v {
                serde_json::Value::String(val) => {
                    let c = clean(val);
                    (!c.is_empty()).then_some(c)
                }
                serde_json::Value::Number(n) => Some(n.to_string()),
                _ => None,
            });
            let target = sc("to").map(|to| match reply_to {
                Some(ref r) => format!("{to} (re #{r})"),
                None => to,
            });
            let preview = sc("text").or_else(|| sc("message")).or_else(|| sc("body"));
            match (target, preview) {
                (Some(t), Some(p)) => Some(format!("→ {t} — {}", truncate_chars(&p, 48))),
                (Some(t), None) => Some(format!("→ {t}")),
                (None, Some(p)) => Some(truncate_chars(&p, 60)),
                (None, None) => None,
            }
        }
        "team_list" => sc("scope").map(|scope| format!("({scope})")),
        "mcp_search" => sc("query").or_else(|| sc("server")),
        "mcp_call" => {
            let tool = match (sc("server"), sc("tool").or_else(|| sc("name"))) {
                (Some(srv), Some(t)) => Some(format!("{srv}/{t}")),
                (None, Some(t)) => Some(t),
                (Some(srv), None) => Some(srv),
                (None, None) => None,
            };
            let nested = args
                .get("arguments")
                .or_else(|| args.get("args"))
                .and_then(|v| format_flat_args(v, 48));
            match (tool, nested) {
                (Some(t), Some(a)) => Some(format!("{t} {a}")),
                (Some(t), None) => Some(t),
                (None, Some(a)) => Some(a),
                (None, None) => None,
            }
        }
        _ => None,
    };

    match detail {
        Some(d) if !d.is_empty() => format!("{name} {d}"),
        _ => match format_flat_args(args, COMPACT_CAP_TUI) {
            Some(flat) if !flat.is_empty() => format!("{name} {flat}"),
            _ => {
                if args.is_object() {
                    name.to_string()
                } else {
                    let c = compact_json(args, COMPACT_CAP_TUI);
                    if c == "null" || c.is_empty() {
                        name.to_string()
                    } else {
                        format!("{name} {c}")
                    }
                }
            }
        },
    }
}

/// Format a flat JSON object as `key=value` pairs, omitting `_call_description`.
fn format_flat_args(args: &serde_json::Value, cap: usize) -> Option<String> {
    let map = args.as_object()?;
    let mut parts = Vec::new();
    for (k, v) in map {
        if k == sawyer_ai::call_description::CALL_DESCRIPTION {
            continue;
        }
        let val = format_flat_value(v);
        parts.push(format!("{k}={val}"));
    }
    if parts.is_empty() {
        return None;
    }
    Some(truncate_chars(&parts.join(" "), cap))
}

fn format_flat_value(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::String(s) => {
            let clean = oneline(&super::sanitize::for_display(s));
            if clean.is_empty() {
                "\"\"".to_string()
            } else {
                truncate_chars(&clean, 32)
            }
        }
        serde_json::Value::Bool(b) => b.to_string(),
        serde_json::Value::Number(n) => n.to_string(),
        serde_json::Value::Null => "null".to_string(),
        serde_json::Value::Array(arr) => {
            let scalars: Option<Vec<String>> = if arr.len() <= 3 {
                arr.iter()
                    .map(|item| match item {
                        serde_json::Value::String(s) => Some(truncate_chars(
                            &oneline(&super::sanitize::for_display(s)),
                            16,
                        )),
                        serde_json::Value::Number(n) => Some(n.to_string()),
                        serde_json::Value::Bool(b) => Some(b.to_string()),
                        _ => None,
                    })
                    .collect()
            } else {
                None
            };
            match scalars {
                Some(items) if !items.is_empty() => format!("[{}]", items.join(",")),
                _ if arr.is_empty() => "[]".to_string(),
                _ => format!("[{} items]", arr.len()),
            }
        }
        serde_json::Value::Object(obj) => {
            if obj.is_empty() {
                "{}".to_string()
            } else {
                format!("{{{} keys}}", obj.len())
            }
        }
    }
}

fn truncate_chars(s: &str, cap: usize) -> String {
    if s.chars().count() > cap {
        let head: String = s.chars().take(cap).collect();
        format!("{head}…")
    } else {
        s.to_string()
    }
}

/// Collapse runs of whitespace (including newlines) into single spaces.
pub(crate) fn oneline(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}
