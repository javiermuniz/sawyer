//! `sawyer-skills` provides native skills for Sawyer.
//!
//! A skill is an on-demand package that follows the Agent Skills standard
//! (agentskills.io). Each skill is a directory with a `SKILL.md` file that
//! contains YAML frontmatter and markdown instructions. Sawyer discovers skills
//! from several roots and shows only each skill's name, description, and
//! location to the model. The model reads the full `SKILL.md` file with the
//! `read` tool when a task matches the description.
//!
//! Modules provide per-directory metadata loading and symlink rejection
//! ([`load_skills_from_dir`]), multi-root precedence with keep-first collision
//! resolution ([`load_skills`]), the `<available_skills>` prompt block
//! ([`format_skills_for_prompt`]), and full-content preloading for sub-agent
//! prompts ([`preload_skills`]).

use std::path::PathBuf;

mod catalog;
mod loader;
mod preload;
mod prompt;
mod roots;

pub use catalog::{load_skill_catalog, open_command_skill};
pub use loader::{load_skill_path, load_skills_from_dir, read_skill_content, safe_read_file};
pub use preload::{is_safe_name, preload_skills, PreloadedSkill};
pub use prompt::{format_catalog_for_native_prompt, format_skills_for_prompt};
pub use roots::{dedupe_keep_first, load_skills, SkillRoot};
pub use sawyer_runtime_skills::Catalog;

/// Where Sawyer discovered a [`Skill`]. Controls collision precedence and
/// `/skills` display.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkillSource {
    /// A global root (`~/.sawyer/skills`, `~/.agents/skills`).
    Global,
    /// A project root (`.sawyer/skills`, `.agents/skills`) in cwd or an ancestor.
    Project,
    /// An explicit `--skill <path>` CLI entry.
    Cli,
}

/// A discovered skill. Metadata only — never the `SKILL.md` body (progressive
/// disclosure: the model reads the file on demand via `read`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skill {
    /// Validated name, or the directory or file-stem fallback when frontmatter
    /// omits it. An invalid name still loads and logs a warning.
    pub name: String,
    /// Required, ≤1024 chars. What the model matches a task against.
    pub description: String,
    /// Absolute path to the `SKILL.md` (or loose `*.md`) — the `<location>` shown
    /// to the model and the path it reads.
    pub file_path: PathBuf,
    /// The skill's directory (`dirname(file_path)`) — anchors relative references
    /// inside the body.
    pub base_dir: PathBuf,
    /// Discovery origin (precedence + display).
    pub source: SkillSource,
    /// When `true`, omits the skill from the system prompt. The user can still
    /// invoke it with `/skill:name`.
    pub disable_model_invocation: bool,
}
