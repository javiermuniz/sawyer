//! The limits of a script from a settings file.

use std::time::Duration;

use serde_json::{Map, Value};

use crate::engine::Limits;

/// The key of the limits in a settings file. Its value is an object, and
/// each key of that object is one limit: see [`Limits::from_settings`].
pub const LIMITS_KEY: &str = "codeModeLimits";

/// The largest value of the limit on the tool calls of one script.
///
/// A run of the runtime takes at most 1000 nested calls from one tool call:
/// see `Limits::nested` of `sawyer-runtime`. A script with a higher limit
/// gets an error from the run for each call above that number.
pub const MAX_SCRIPT_CALLS: u64 = 1000;

/// The key of the time limit of one script, in the object of [`LIMITS_KEY`].
pub(crate) const TIMEOUT_KEY: &str = "timeoutSeconds";

/// The key of the size limit of the declarations of the MCP tools, in the
/// object of [`LIMITS_KEY`].
pub const MCP_API_KEY: &str = "mcpApiKb";

const BYTES_IN_KB: usize = 1024;
const BYTES_IN_MB: usize = 1024 * 1024;

/// One limit that a settings file can set.
struct Key {
    name: &'static str,
    /// The smallest and the largest value.
    range: (u64, u64),
    set: fn(&mut Limits, usize),
}

const KEYS: [Key; 7] = [
    Key {
        name: TIMEOUT_KEY,
        range: (1, 3600),
        set: |limits, value| limits.timeout = Duration::from_secs(value as u64),
    },
    Key {
        name: "memoryMb",
        range: (8, 1024),
        set: |limits, value| limits.memory_bytes = value * BYTES_IN_MB,
    },
    Key {
        name: "maxToolCalls",
        range: (1, MAX_SCRIPT_CALLS),
        set: |limits, value| limits.max_tool_calls = value,
    },
    Key {
        name: "parallelCalls",
        range: (1, 64),
        set: |limits, value| limits.parallel_calls = value,
    },
    Key {
        name: "outputKb",
        range: (1, 1024),
        set: |limits, value| limits.output_bytes = value * BYTES_IN_KB,
    },
    Key {
        name: "outputLines",
        range: (1, 100_000),
        set: |limits, value| limits.output_lines = value,
    },
    Key {
        name: MCP_API_KEY,
        range: (0, 256),
        set: |limits, value| limits.mcp_api_bytes = value * BYTES_IN_KB,
    },
];

impl Limits {
    /// The limits from the value of [`LIMITS_KEY`] in a settings file, and
    /// one error text for each key that does not apply.
    ///
    /// Each key is optional. A key that is absent keeps its default. A key
    /// with a value that is not valid also keeps its default, and it gives
    /// an error text. A key that is not known gives an error text.
    ///
    /// | Key | Limit | Values | Default |
    /// |---|---|---|---|
    /// | `timeoutSeconds` | The run time of one script | 1 to 3600 | 60 |
    /// | `memoryMb` | The heap of one script, in MB | 8 to 1024 | 64 |
    /// | `maxToolCalls` | The tool calls of one script | 1 to 1000 | 200 |
    /// | `parallelCalls` | The tool calls that run at the same time | 1 to 64 | 8 |
    /// | `outputKb` | The output that the model gets, in KB | 1 to 1024 | 50 |
    /// | `outputLines` | The lines of that output | 1 to 100000 | 2000 |
    /// | `mcpApiKb` | The declarations of the MCP tools in the description of `exec`, in KB. With 0, a script has no MCP tool | 0 to 256 | 12 |
    pub fn from_settings(settings: &Map<String, Value>) -> (Self, Vec<String>) {
        let mut limits = Self::default();
        let mut errors = Vec::new();
        for key in &KEYS {
            let Some(value) = settings.get(key.name) else {
                continue;
            };
            let (min, max) = key.range;
            let valid = value
                .as_u64()
                .filter(|value| (min..=max).contains(value))
                .and_then(|value| usize::try_from(value).ok());
            match valid {
                Some(value) => (key.set)(&mut limits, value),
                None => errors.push(format!(
                    "{LIMITS_KEY}.{}: the value must be a whole number from {min} to {max}, \
                     but it is {value}. The default value applies.",
                    key.name
                )),
            }
        }
        let known = |name: &str| KEYS.iter().any(|key| key.name == name);
        for name in settings.keys().filter(|name| !known(name)) {
            let keys: Vec<&str> = KEYS.iter().map(|key| key.name).collect();
            errors.push(format!(
                "{LIMITS_KEY}.{name}: this key is not known. The keys are: {}.",
                keys.join(", ")
            ));
        }
        (limits, errors)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn parse(settings: Value) -> (Limits, Vec<String>) {
        Limits::from_settings(settings.as_object().expect("an object"))
    }

    /// The limits and the errors of a settings object with one key.
    fn one(name: &str, value: u64) -> (Limits, Vec<String>) {
        Limits::from_settings(&Map::from_iter([(name.to_owned(), json!(value))]))
    }

    #[test]
    fn no_key_gives_the_default_limits() {
        assert_eq!(parse(json!({})), (Limits::default(), Vec::new()));
    }

    #[test]
    fn each_key_sets_its_limit() {
        let (limits, errors) = parse(json!({
            "timeoutSeconds": 5,
            "memoryMb": 16,
            "maxToolCalls": 7,
            "parallelCalls": 2,
            "outputKb": 4,
            "outputLines": 30,
            "mcpApiKb": 0,
        }));
        assert_eq!(errors, Vec::<String>::new());
        assert_eq!(
            limits,
            Limits {
                timeout: Duration::from_secs(5),
                memory_bytes: 16 * 1024 * 1024,
                max_tool_calls: 7,
                parallel_calls: 2,
                output_bytes: 4 * 1024,
                output_lines: 30,
                mcp_api_bytes: 0,
            }
        );
    }

    #[test]
    fn each_key_takes_the_two_ends_of_its_range_and_no_value_outside_it() {
        for key in &KEYS {
            let (min, max) = key.range;
            for value in [min, max] {
                let (_, errors) = one(key.name, value);
                assert_eq!(errors, Vec::<String>::new(), "{} = {value}", key.name);
            }
            // The smallest value of a key can be 0. No number is below it.
            for value in min.checked_sub(1).into_iter().chain([max + 1]) {
                let (limits, errors) = one(key.name, value);
                assert_eq!(limits, Limits::default(), "{} = {value}", key.name);
                assert_eq!(
                    errors,
                    [format!(
                        "codeModeLimits.{}: the value must be a whole number from {min} to \
                         {max}, but it is {value}. The default value applies.",
                        key.name
                    )]
                );
            }
        }
    }

    #[test]
    fn a_value_that_is_not_a_whole_number_keeps_the_default_and_gives_an_error() {
        let (limits, errors) = parse(json!({
            "timeoutSeconds": "fast",
            "memoryMb": 12.5,
            "maxToolCalls": -3,
            "parallelCalls": null,
            "outputLines": 10,
        }));
        // The valid key applies. Each other key keeps its default.
        assert_eq!(
            limits,
            Limits {
                output_lines: 10,
                ..Limits::default()
            }
        );
        let rule = |name: &str, range: &str, value: &str| {
            format!(
                "codeModeLimits.{name}: the value must be a whole number from {range}, \
                 but it is {value}. The default value applies."
            )
        };
        assert_eq!(
            errors,
            [
                rule("timeoutSeconds", "1 to 3600", "\"fast\""),
                rule("memoryMb", "8 to 1024", "12.5"),
                rule("maxToolCalls", "1 to 1000", "-3"),
                rule("parallelCalls", "1 to 64", "null"),
            ]
        );
    }

    #[test]
    fn a_key_that_is_not_known_gives_an_error_with_the_known_keys() {
        let (limits, errors) = parse(json!({ "timeout": 5 }));
        assert_eq!(limits, Limits::default());
        assert_eq!(
            errors,
            [
                "codeModeLimits.timeout: this key is not known. The keys are: timeoutSeconds, \
              memoryMb, maxToolCalls, parallelCalls, outputKb, outputLines, mcpApiKb."
            ]
        );
    }

    #[test]
    fn the_limit_on_the_calls_of_a_script_is_not_above_the_limit_of_a_run() {
        let run = sawyer_agent::native_configuration::NativeRunSettings::new(1, 0)
            .expect("valid limits")
            .limits();
        assert!(run.nested >= MAX_SCRIPT_CALLS);
    }
}
