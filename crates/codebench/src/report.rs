//! The result records and the summary table.

use crate::tasks::Group;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt::Write as _;

/// The result of one run. The results file has one JSON object for each
/// record, one object on each line.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunRecord {
    pub task: String,
    pub group: Group,
    /// The item count of a scaling task.
    pub items: Option<usize>,
    pub code_mode: bool,
    /// The number of this run of the task and arm. The first run is 1.
    pub repetition: u32,
    pub success: bool,
    /// Why the run did not pass: `no_exec`, `timeout`, `sawyer_failed`,
    /// `max_turns`, `no_agent_end`, `no_answer`, `wrong_answer`, or
    /// `workspace_changed`.
    pub failure: Option<String>,
    /// The value of the `ANSWER:` line of the final message.
    pub answer: Option<String>,
    pub expected: String,
    /// All input tokens, with the cache tokens.
    pub input_tokens: u64,
    /// The part of `input_tokens` that the provider read from its cache.
    pub cache_read_tokens: u64,
    /// The part of `input_tokens` that the provider wrote to its cache.
    pub cache_write_tokens: u64,
    pub output_tokens: u64,
    /// The number of model requests that gave an assistant message.
    pub model_requests: u64,
    /// Requests that Sawyer sent again after a provider error.
    pub retries: u64,
    /// The number of calls of each tool that the model made.
    pub tool_calls: BTreeMap<String, u64>,
    pub wall_time_ms: u64,
    /// The model id that the run reported.
    pub model: Option<String>,
    /// The direct tools of the run.
    pub tools: Vec<String>,
    pub sawyer_version: String,
    /// `None` if the harness stopped the process at the time limit.
    pub exit_code: Option<i32>,
    /// The first error text of the run, if any.
    pub error: Option<String>,
}

/// The name of a code mode value in the output.
pub fn arm_name(code_mode: bool) -> &'static str {
    if code_mode {
        "on"
    } else {
        "off"
    }
}

/// A Markdown summary of `records`.
///
/// The table has one row for each group and arm. The scaling group has one
/// row for each item count and arm. Each row gives means for one run.
pub fn summary(records: &[RunRecord]) -> String {
    let distinct = |value: fn(&RunRecord) -> Option<String>| {
        let mut values: Vec<String> = records.iter().filter_map(value).collect();
        values.sort();
        values.dedup();
        if values.is_empty() {
            "not reported".to_owned()
        } else {
            values.join(", ")
        }
    };
    let mut text = String::from("# Code mode benchmark\n\n");
    let _ = writeln!(
        text,
        "- Sawyer: {}",
        distinct(|record| Some(record.sawyer_version.clone()))
    );
    let _ = writeln!(text, "- Model: {}", distinct(|record| record.model.clone()));
    let _ = writeln!(
        text,
        "- Direct tools: {}",
        distinct(|record| Some(record.tools.join(",")))
    );
    let _ = writeln!(text, "- Runs: {}\n", records.len());

    let mut rows: BTreeMap<(Group, Option<usize>, bool), Vec<&RunRecord>> = BTreeMap::new();
    for record in records {
        rows.entry((record.group, record.items, record.code_mode))
            .or_default()
            .push(record);
    }
    text.push_str(
        "| Group | Items | Code mode | Runs | Success | Input tokens | Output tokens | Requests | Wall time (s) |\n\
         | --- | ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: |\n",
    );
    for ((group, items, code_mode), runs) in rows {
        let count = runs.len() as f64;
        let mean = |value: fn(&RunRecord) -> u64| {
            runs.iter().map(|run| value(run)).sum::<u64>() as f64 / count
        };
        let passed = runs.iter().filter(|run| run.success).count();
        // A provider that reports no usage gives zero for all token counts.
        let reported = runs
            .iter()
            .any(|run| run.input_tokens + run.output_tokens > 0);
        let tokens = |value: fn(&RunRecord) -> u64| {
            if reported {
                format!("{:.0}", mean(value))
            } else {
                "n/a".to_owned()
            }
        };
        let _ = writeln!(
            text,
            "| {} | {} | {} | {} | {}/{} ({:.0}%) | {} | {} | {:.1} | {:.1} |",
            group.name(),
            items.map_or("-".to_owned(), |items| items.to_string()),
            arm_name(code_mode),
            runs.len(),
            passed,
            runs.len(),
            100.0 * passed as f64 / count,
            tokens(|run| run.input_tokens),
            tokens(|run| run.output_tokens),
            mean(|run| run.model_requests),
            mean(|run| run.wall_time_ms) / 1000.0,
        );
    }
    text.push_str(
        "\nThe token, request, and time columns give the mean for one run. \
         The mean includes the runs that failed. \
         Input tokens include cache tokens.\n",
    );
    text
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn record(group: Group, items: Option<usize>, code_mode: bool) -> RunRecord {
        RunRecord {
            task: format!("{}-task", group.name()),
            group,
            items,
            code_mode,
            repetition: 1,
            success: true,
            failure: None,
            answer: Some("7".into()),
            expected: "7".into(),
            input_tokens: 1000,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            output_tokens: 100,
            model_requests: 2,
            retries: 0,
            tool_calls: BTreeMap::from([("read".into(), 1)]),
            wall_time_ms: 1500,
            model: Some("m1".into()),
            tools: vec!["read".into(), "grep".into()],
            sawyer_version: "sawyer 0.2.0".into(),
            exit_code: Some(0),
            error: None,
        }
    }

    #[test]
    fn a_record_is_one_json_line_and_reads_back() {
        let record = record(Group::Scaling, Some(50), true);
        let line = serde_json::to_string(&record).unwrap();
        assert!(!line.contains('\n'));
        let value: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value["group"], "scaling");
        assert_eq!(value["items"], 50);
        assert_eq!(value["code_mode"], true);
        assert_eq!(value["tool_calls"]["read"], 1);
        assert_eq!(serde_json::from_str::<RunRecord>(&line).unwrap(), record);
    }

    #[test]
    fn summary_has_one_row_for_each_group_size_and_arm() {
        let failed = RunRecord {
            success: false,
            failure: Some("wrong_answer".into()),
            input_tokens: 3000,
            output_tokens: 300,
            model_requests: 5,
            wall_time_ms: 2500,
            ..record(Group::Short, None, false)
        };
        let records = [
            record(Group::Scaling, Some(200), true),
            record(Group::Scaling, Some(5), true),
            record(Group::Scaling, Some(5), false),
            record(Group::Long, None, false),
            record(Group::Short, None, true),
            record(Group::Short, None, false),
            failed,
        ];
        let text = summary(&records);
        let rows: Vec<&str> = text
            .lines()
            .filter(|line| line.starts_with("| "))
            .skip(2)
            .collect();
        assert_eq!(
            rows,
            [
                "| short | - | off | 2 | 1/2 (50%) | 2000 | 200 | 3.5 | 2.0 |",
                "| short | - | on | 1 | 1/1 (100%) | 1000 | 100 | 2.0 | 1.5 |",
                "| long | - | off | 1 | 1/1 (100%) | 1000 | 100 | 2.0 | 1.5 |",
                "| scaling | 5 | off | 1 | 1/1 (100%) | 1000 | 100 | 2.0 | 1.5 |",
                "| scaling | 5 | on | 1 | 1/1 (100%) | 1000 | 100 | 2.0 | 1.5 |",
                "| scaling | 200 | on | 1 | 1/1 (100%) | 1000 | 100 | 2.0 | 1.5 |",
            ]
        );
        assert!(text.contains("- Sawyer: sawyer 0.2.0\n"), "{text}");
        assert!(text.contains("- Model: m1\n"), "{text}");
        assert!(text.contains("- Direct tools: read,grep\n"), "{text}");
        assert!(text.contains("- Runs: 7\n"), "{text}");
    }

    #[test]
    fn summary_shows_when_the_provider_reports_no_usage() {
        let silent = RunRecord {
            input_tokens: 0,
            output_tokens: 0,
            model: None,
            ..record(Group::Long, None, false)
        };
        let text = summary(&[silent]);
        assert!(
            text.contains("| long | - | off | 1 | 1/1 (100%) | n/a | n/a | 2.0 | 1.5 |"),
            "{text}"
        );
        assert!(text.contains("- Model: not reported\n"), "{text}");
    }
}
