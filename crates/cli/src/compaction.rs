//! CLI settings for context compaction.
use sawyer_agent::CompactionSettings;
use std::io::Write;

use crate::config::paths::ENV_AUTO_COMPACT_THRESHOLD_PERCENT;

/// Parse the value of `SAWYER_AUTO_COMPACT_THRESHOLD_PERCENT`: an integer from
/// 1 to 100, with optional spaces around it. `None` when the variable is
/// absent, empty, not a number, or out of range.
pub fn parse_threshold_percent(raw: Option<&str>) -> Option<u8> {
    let percent: u8 = raw?.trim().parse().ok()?;
    (1..=100).contains(&percent).then_some(percent)
}

/// The auto-compaction settings for a raw value of the variable. A value that
/// does not parse gives the default percent.
pub fn auto_compaction_settings(raw: Option<&str>) -> CompactionSettings {
    let mut settings = CompactionSettings::default();
    if let Some(percent) = parse_threshold_percent(raw) {
        settings.threshold_percent = percent;
    }
    settings
}

/// The auto-compaction settings of this run. This is the only read of
/// `SAWYER_AUTO_COMPACT_THRESHOLD_PERCENT`: `main` calls it once and gives the
/// result to the interactive, non-interactive, and RPC modes. A value that is
/// not valid prints one warning and does not stop the start.
pub fn auto_compaction_settings_from_env() -> CompactionSettings {
    let raw = std::env::var_os(ENV_AUTO_COMPACT_THRESHOLD_PERCENT);
    let raw = raw.as_deref().map(|value| value.to_string_lossy());
    let settings = auto_compaction_settings(raw.as_deref());
    if let Some(value) = raw.as_deref() {
        if !value.trim().is_empty() && parse_threshold_percent(Some(value)).is_none() {
            let _ = writeln!(
                std::io::stderr(),
                "sawyer: {ENV_AUTO_COMPACT_THRESHOLD_PERCENT} must be an integer from 1 to 100; using {}",
                settings.threshold_percent
            );
        }
    }
    settings
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn threshold_percent_accepts_the_integers_1_to_100() {
        assert_eq!(parse_threshold_percent(Some("80")), Some(80));
        assert_eq!(parse_threshold_percent(Some("1")), Some(1));
        assert_eq!(parse_threshold_percent(Some("100")), Some(100));
        assert_eq!(parse_threshold_percent(Some(" 65 ")), Some(65));
    }

    #[test]
    fn threshold_percent_rejects_other_values() {
        for raw in [
            "0", "101", "256", "-5", "", "   ", "half", "50%", "50.5", "0x32",
        ] {
            assert_eq!(parse_threshold_percent(Some(raw)), None, "{raw:?}");
        }
        assert_eq!(parse_threshold_percent(None), None);
    }

    #[test]
    fn settings_use_the_variable_or_the_default() {
        let default = CompactionSettings::default();
        assert_eq!(default.threshold_percent, 50);
        assert_eq!(auto_compaction_settings(None), default);
        assert_eq!(auto_compaction_settings(Some("")), default);
        assert_eq!(auto_compaction_settings(Some("0")), default);
        assert_eq!(auto_compaction_settings(Some("text")), default);
        // Only the percent changes. The reserve and the retention stay.
        assert_eq!(
            auto_compaction_settings(Some("80")),
            CompactionSettings {
                threshold_percent: 80,
                ..default
            }
        );
    }
}
