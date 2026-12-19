//! Renders the `<available_skills>` system-prompt block.
//!
//! The block lists each skill's name, description, and location without its
//! body. The model reads the `SKILL.md` file with the `read` tool when a task
//! matches a description. Skills with `disable-model-invocation` are omitted
//! and remain reachable through `/skill:name`.

use crate::Skill;

/// Opener of the `<available_skills>` block from
/// `crates/skills/prompts/skills-available.md`. One `<skill>` element follows per skill.
const SKILLS_AVAILABLE: &str = include_str!("../prompts/skills-available.md");

/// Render the available-skills block, or `None` when nothing is left to show
/// (no skills, or all of them `disable-model-invocation`). The caller appends
/// the returned string to the system prompt as-is and emits nothing on `None`.
pub fn format_skills_for_prompt(skills: &[Skill]) -> Option<String> {
    let locations: Vec<_> = skills
        .iter()
        .map(|s| s.file_path.to_string_lossy())
        .collect();
    sawyer_runtime_skills::format_prompt(
        SKILLS_AVAILABLE,
        "</available_skills>",
        skills
            .iter()
            .zip(&locations)
            .map(|(s, location)| sawyer_runtime_skills::PromptEntry {
                name: &s.name,
                description: &s.description,
                location: Some(location.as_ref()),
                hidden: s.disable_model_invocation,
            }),
    )
}

/// The child keeps the native read guidance. Its descriptors come from the
/// same bytes as the parent's captured catalog, including visibility and order.
pub fn format_catalog_for_native_prompt(
    catalog: &sawyer_runtime_skills::Catalog,
) -> Option<String> {
    sawyer_runtime_skills::format_prompt(
        SKILLS_AVAILABLE,
        "</available_skills>",
        catalog
            .entries()
            .iter()
            .map(|entry| sawyer_runtime_skills::PromptEntry {
                name: &entry.metadata.name,
                description: &entry.metadata.description,
                location: entry.display_location.as_deref(),
                hidden: entry.metadata.disable_model_invocation,
            }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SkillSource;
    use std::path::PathBuf;

    fn skill(name: &str, description: &str, location: &str, disabled: bool) -> Skill {
        Skill {
            name: name.to_string(),
            description: description.to_string(),
            file_path: PathBuf::from(location),
            base_dir: PathBuf::from(location).parent().unwrap().to_path_buf(),
            source: SkillSource::Project,
            disable_model_invocation: disabled,
        }
    }

    #[test]
    fn empty_or_all_disabled_is_none() {
        assert!(format_skills_for_prompt(&[]).is_none());
        let hidden = skill("h", "d", "/s/h/SKILL.md", true);
        assert!(format_skills_for_prompt(&[hidden]).is_none());
    }

    #[test]
    fn renders_intro_and_one_entry() {
        let s = skill(
            "pdf-processing",
            "Extract text from PDFs.",
            "/s/pdf/SKILL.md",
            false,
        );
        let block = format_skills_for_prompt(&[s]).unwrap();
        assert!(block.starts_with("<available_skills>\n"));
        assert!(block.contains("Use the read tool to load a skill's file"));
        assert!(block.contains("<name>pdf-processing</name>"));
        assert!(block.contains("<description>Extract text from PDFs.</description>"));
        assert!(block.contains("<location>/s/pdf/SKILL.md</location>"));
        assert!(block.trim_end().ends_with("</available_skills>"));
    }

    #[test]
    fn excludes_disabled_keeps_enabled() {
        let block = format_skills_for_prompt(&[
            skill("shown", "visible one", "/s/a/SKILL.md", false),
            skill("hidden", "secret", "/s/b/SKILL.md", true),
        ])
        .unwrap();
        assert!(block.contains("<name>shown</name>"));
        assert!(!block.contains("hidden"));
        assert!(!block.contains("secret"));
    }

    #[test]
    fn values_are_xml_escaped() {
        let s = skill(
            "a&b<c>",
            "use \"x\" & <y> when 'z'",
            "/s/weird/SKILL.md",
            false,
        );
        let block = format_skills_for_prompt(&[s]).unwrap();
        assert!(block.contains("<name>a&amp;b&lt;c&gt;</name>"));
        assert!(block.contains("&quot;x&quot; &amp; &lt;y&gt; when &apos;z&apos;"));
        // No raw special characters leaked into the rendered values.
        assert!(!block.contains("a&b<c>"));
    }
}

#[cfg(test)]
mod platform_golden_tests {
    #[test]
    fn assembled_prompt_matches_frozen_formatter() {
        use crate::{Skill, SkillSource};
        let skills = [
            (
                "a&b<c>",
                "use \"x\" & <y> when 'z'",
                "/skills/a/SKILL.md",
                false,
            ),
            ("hidden", "not shown", "/skills/hidden/SKILL.md", true),
            ("second", "Résumé", "/skills/b/SKILL.md", false),
        ]
        .map(
            |(name, description, location, disable_model_invocation)| Skill {
                name: name.into(),
                description: description.into(),
                file_path: location.into(),
                base_dir: std::path::Path::new(location).parent().unwrap().into(),
                source: SkillSource::Project,
                disable_model_invocation,
            },
        );
        assert_eq!(
            super::format_skills_for_prompt(&skills).unwrap(),
            include_str!("fixtures/prompt-v1.txt")
        );
    }
}
