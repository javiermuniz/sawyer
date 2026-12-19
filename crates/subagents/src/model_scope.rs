//! [`ModelScope`] gates caller-supplied sub-agent models against an
//! operator-configured `enabledModels` allow-list.
//!
//! Patterns support globs (`*sonnet*`, `anthropic/*`), bare IDs, and exact
//! `provider/id` strings. Regex metacharacters are escaped so only `*` and `?`
//! act as wildcards.
//!
//! An absent or empty `enabledModels` list yields [`ModelScope::AllowAll`]. A
//! configured list allows only models whose `provider/id` or bare `id` matches
//! a pattern. If a configured list compiles to no usable patterns (for example,
//! only blank entries), the scope becomes [`ModelScope::DenyAll`] with a
//! warning so restrictions fail closed instead of opening access. Enforcement
//! in `manager::assemble` applies only to caller-supplied models
//! (`model_from_params`); frontmatter and parent-inherited models remain
//! exempt.

use regex::Regex;
use sawyer_ai::Model;

/// A compiled allow-set for sub-agent models.
#[derive(Clone, Debug)]
pub enum ModelScope {
    /// No restriction — every model is in scope (absent or empty setting: an
    /// explicit "do not restrict").
    AllowAll,
    /// A restriction was configured but yielded no usable patterns (e.g. only
    /// blank entries). Fails **closed**: no caller-supplied model is permitted
    /// until the config is fixed. Frontmatter/parent models are still exempt, so
    /// sub-agents keep running on the inherited model.
    DenyAll,
    /// Only models matching one of these patterns are in scope. Never empty
    /// (an empty result is [`ModelScope::DenyAll`]).
    Restricted(Vec<Pattern>),
}

/// One compiled allow-set entry. Retains the source text for error messages.
#[derive(Clone, Debug)]
pub struct Pattern {
    source: String,
    regex: Regex,
}

impl ModelScope {
    /// Compiles `patterns` (the merged `enabledModels` setting) into a scope
    /// and returns any non-fatal warnings for the user.
    ///
    /// - `None` or `Some([])` returns [`ModelScope::AllowAll`] with no warnings.
    /// - Blank entries are skipped. Invalid patterns emit a warning and are
    ///   skipped while valid entries stay active.
    /// - If entries were configured but none compiled, returns
    ///   [`ModelScope::DenyAll`] with a warning so restrictions fail closed.
    pub fn from_patterns(patterns: Option<&[String]>) -> (Self, Vec<String>) {
        let entries = match patterns {
            Some(p) if !p.is_empty() => p,
            _ => return (ModelScope::AllowAll, Vec::new()),
        };

        let mut compiled = Vec::new();
        let mut warnings = Vec::new();
        for entry in entries {
            let trimmed = entry.trim();
            if trimmed.is_empty() {
                continue;
            }
            match compile_pattern(trimmed) {
                Ok(regex) => compiled.push(Pattern {
                    source: trimmed.to_string(),
                    regex,
                }),
                Err(e) => warnings.push(format!(
                    "enabledModels: ignoring invalid pattern {trimmed:?}: {e}"
                )),
            }
        }

        if compiled.is_empty() {
            // Configured with no usable patterns: fail closed and warn so
            // caller-supplied overrides are blocked until the setting is fixed.
            // Frontmatter and parent models remain exempt.
            warnings.push(
                "enabledModels was configured but no valid patterns remained; \
                 no caller-supplied sub-agent model will be permitted (scope is \
                 failing closed). Fix or remove enabledModels."
                    .to_string(),
            );
            return (ModelScope::DenyAll, warnings);
        }

        (ModelScope::Restricted(compiled), warnings)
    }

    /// Whether `model` is permitted. A model matches on its full `provider/id`
    /// or its bare `id`. [`ModelScope::AllowAll`] admits everything;
    /// [`ModelScope::DenyAll`] admits nothing.
    pub fn allows(&self, model: &Model) -> bool {
        match self {
            ModelScope::AllowAll => true,
            ModelScope::DenyAll => false,
            ModelScope::Restricted(patterns) => {
                let full = format!("{}/{}", model.provider, model.id);
                patterns
                    .iter()
                    .any(|p| p.regex.is_match(&full) || p.regex.is_match(&model.id))
            }
        }
    }

    /// The source patterns (for building a human-readable rejection message).
    /// Empty for [`ModelScope::AllowAll`] and [`ModelScope::DenyAll`].
    pub fn pattern_sources(&self) -> Vec<&str> {
        match self {
            ModelScope::AllowAll | ModelScope::DenyAll => Vec::new(),
            ModelScope::Restricted(patterns) => {
                patterns.iter().map(|p| p.source.as_str()).collect()
            }
        }
    }
}

/// Compile one allow-set entry to an anchored regex. `*` matches within a
/// segment; `**` matches across `/`; `?` matches one char. A bare id (no `/`,
/// no wildcard) compiles to an exact match on that literal, which — combined
/// with the `id`-and-`provider/id` check in [`ModelScope::allows`] — matches
/// both `claude-sonnet-4-6` and, via the full string, still requires the id to
/// line up. Regex metacharacters in the literal are escaped.
fn compile_pattern(glob: &str) -> Result<Regex, regex::Error> {
    let mut re = String::from("^");
    let mut chars = glob.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '*' => {
                if chars.peek() == Some(&'*') {
                    chars.next();
                    // Consume a following '/' so `anthropic/**/x`-style also spans.
                    if chars.peek() == Some(&'/') {
                        chars.next();
                    }
                    re.push_str(".*");
                } else {
                    re.push_str("[^/]*");
                }
            }
            '?' => re.push('.'),
            '.' | '+' | '(' | ')' | '|' | '[' | ']' | '{' | '}' | '^' | '$' | '\\' => {
                re.push('\\');
                re.push(c);
            }
            _ => re.push(c),
        }
    }
    re.push('$');
    Regex::new(&re)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sawyer_ai::{Model, ModelCost};

    fn model(provider: &str, id: &str) -> Model {
        Model {
            id: id.to_string(),
            name: id.to_string(),
            api: "lattis".to_string(),
            provider: provider.to_string(),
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

    fn scope(patterns: &[&str]) -> ModelScope {
        let owned: Vec<String> = patterns.iter().map(|s| s.to_string()).collect();
        let (s, warnings) = ModelScope::from_patterns(Some(&owned));
        assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
        s
    }

    #[test]
    fn absent_and_empty_allow_everything() {
        let (s, w) = ModelScope::from_patterns(None);
        assert!(matches!(s, ModelScope::AllowAll) && w.is_empty());
        assert!(s.allows(&model("anthropic", "claude-opus-4-8")));

        let (s, w) = ModelScope::from_patterns(Some(&[]));
        assert!(matches!(s, ModelScope::AllowAll) && w.is_empty());
    }

    #[test]
    fn exact_provider_slash_id() {
        let s = scope(&["anthropic/claude-sonnet-4-6"]);
        assert!(s.allows(&model("anthropic", "claude-sonnet-4-6")));
        assert!(!s.allows(&model("anthropic", "claude-opus-4-8")));
        assert!(!s.allows(&model("openai", "claude-sonnet-4-6")));
    }

    #[test]
    fn bare_id() {
        let s = scope(&["gpt-5.5"]);
        assert!(s.allows(&model("openai", "gpt-5.5")));
        assert!(!s.allows(&model("openai", "gpt-5.5-mini")));
    }

    #[test]
    fn glob_substring_and_provider_prefix() {
        let s = scope(&["*sonnet*"]);
        assert!(s.allows(&model("anthropic", "claude-sonnet-4-6")));
        assert!(!s.allows(&model("anthropic", "claude-opus-4-8")));

        let s = scope(&["anthropic/*"]);
        assert!(s.allows(&model("anthropic", "claude-haiku-4-5")));
        assert!(!s.allows(&model("openai", "gpt-5.5")));
    }

    #[test]
    fn multiple_patterns_are_or() {
        let s = scope(&["anthropic/*", "openai/gpt-5.5"]);
        assert!(s.allows(&model("anthropic", "claude-opus-4-8")));
        assert!(s.allows(&model("openai", "gpt-5.5")));
        assert!(!s.allows(&model("openai", "gpt-4")));
    }

    #[test]
    fn empty_entries_are_skipped_but_valid_ones_enforce() {
        // Blank/whitespace entries are not patterns; they're skipped while the
        // real entry keeps enforcing. (All non-empty strings compile as globs,
        // since metacharacters are escaped — so "invalid pattern" is a defensive
        // fallback, not a normal input path.)
        let owned = vec!["anthropic/*".to_string(), "   ".to_string()];
        let (s, warnings) = ModelScope::from_patterns(Some(&owned));
        assert!(
            warnings.is_empty(),
            "blank entries skipped silently: {warnings:?}"
        );
        assert!(s.allows(&model("anthropic", "claude-opus-4-8")));
        assert!(!s.allows(&model("openai", "gpt-5.5")));
    }

    #[test]
    fn all_entries_empty_fails_closed_and_warns_loudly() {
        // Configured with only blank entries: warn and fail closed so caller
        // overrides are denied rather than allowed.
        let owned = vec!["".to_string(), "  ".to_string()];
        let (s, warnings) = ModelScope::from_patterns(Some(&owned));
        assert!(matches!(s, ModelScope::DenyAll));
        assert!(!s.allows(&model("anthropic", "claude-opus-4-8")));
        assert!(
            warnings.iter().any(|w| w.contains("failing closed")),
            "must loudly flag the fail-closed scope: {warnings:?}"
        );
    }
}
