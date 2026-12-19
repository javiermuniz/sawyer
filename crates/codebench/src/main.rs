//! The `sawyer-codebench` command. See the crate `README.md`.

use sawyer_codebench::runner::{RunConfig, DEFAULT_TOOLS};
use sawyer_codebench::tasks::{self, Group, Task};
use sawyer_codebench::{report, run_benchmark, Options, RESULTS_FILE, SUMMARY_FILE};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const HELP: &str = "\
sawyer-codebench: compare Sawyer code mode with direct tool calls

USAGE:
    sawyer-codebench [OPTIONS] [-- <SAWYER OPTIONS>]

OPTIONS:
        --sawyer <PATH>      The sawyer binary (default: `sawyer` next to this
                             program, else `sawyer` on the PATH)
        --code-mode <ARM>    off, on, or both (default: both)
        --group <CSV>        Run only these groups: short, long, scaling, shell
        --task <CSV>         Run only these task ids
        --repeat <N>         Runs of each task and arm (default: 1)
        --tools <CSV>        The direct tools (default: read,ls,find,grep)
        --timeout <SECONDS>  Time limit of one run (default: 600)
        --out <DIR>          Output directory
                             (default: target/codebench/run-<unix time>)
        --list               List the tasks and exit
    -h, --help               Print help

With no --group and no --task, the groups short, long, and scaling run. The
group shell needs the tool bash: `--group shell --tools read,ls,find,grep,bash`.

The options after `--` go to sawyer for each run. Use them to select the
model, for example `-- --direct-provider` or
`-- --model-catalog-url <URL> --model <ID> --thinking off`.
";

/// What the command line asks for.
enum Parsed {
    Help,
    List(Vec<Task>),
    Run(Box<Options>),
}

fn parse(arguments: &[String]) -> Result<Parsed, String> {
    let mut sawyer = None;
    let mut arms = vec![false, true];
    let mut groups: Option<Vec<Group>> = None;
    let mut ids: Option<Vec<String>> = None;
    let mut repeat = 1;
    let mut tools: Vec<String> = DEFAULT_TOOLS.map(String::from).to_vec();
    let mut timeout = 600;
    let mut out_dir = None;
    let mut list = false;
    let mut sawyer_options = Vec::new();

    let csv = |value: &str| -> Vec<String> {
        let items = value.split(',').map(str::trim);
        items
            .filter(|item| !item.is_empty())
            .map(String::from)
            .collect()
    };
    let mut rest = arguments.iter();
    while let Some(argument) = rest.next() {
        let mut value = || {
            rest.next()
                .ok_or_else(|| format!("{argument} needs a value"))
        };
        match argument.as_str() {
            "-h" | "--help" => return Ok(Parsed::Help),
            "--list" => list = true,
            "--sawyer" => sawyer = Some(PathBuf::from(value()?)),
            "--out" => out_dir = Some(PathBuf::from(value()?)),
            "--code-mode" => {
                arms = match value()?.as_str() {
                    "off" => vec![false],
                    "on" => vec![true],
                    "both" => vec![false, true],
                    other => {
                        return Err(format!("--code-mode must be off, on, or both, not {other}"))
                    }
                }
            }
            "--group" => {
                let names = csv(value()?);
                let parsed: Option<Vec<Group>> =
                    names.iter().map(|name| Group::parse(name)).collect();
                groups = Some(parsed.ok_or("--group must name short, long, scaling, or shell")?);
            }
            "--task" => ids = Some(csv(value()?)),
            "--tools" => tools = csv(value()?),
            "--repeat" => {
                repeat = value()?
                    .parse()
                    .ok()
                    .filter(|count| *count > 0)
                    .ok_or("--repeat must be a number above zero")?;
            }
            "--timeout" => {
                timeout = value()?
                    .parse()
                    .ok()
                    .filter(|seconds| *seconds > 0)
                    .ok_or("--timeout must be a number of seconds above zero")?;
            }
            "--" => {
                sawyer_options = rest.cloned().collect();
                break;
            }
            other => {
                return Err(format!(
                    "unknown option {other}. Put sawyer options after `--`."
                ))
            }
        }
    }

    let mut selected = tasks::all();
    if let Some(ids) = &ids {
        if let Some(unknown) = ids
            .iter()
            .find(|id| !selected.iter().any(|task| task.id == **id))
        {
            return Err(format!(
                "unknown task {unknown}. Use --list to see the tasks."
            ));
        }
        selected.retain(|task| ids.contains(&task.id));
    }
    if let Some(groups) = &groups {
        selected.retain(|task| groups.contains(&task.group));
    }
    if list {
        return Ok(Parsed::List(selected));
    }
    // With no selection, only the tasks for the default tools run. Thus more
    // tools in `--tools` do not change the task list.
    if groups.is_none() && ids.is_none() {
        selected.retain(|task| task.group.extra_tool().is_none());
    }
    if selected.is_empty() {
        return Err("no task matches --group and --task".into());
    }
    if tools.is_empty() {
        return Err("--tools must name one tool or more".into());
    }
    let missing = selected.iter().find_map(|task| {
        let tool = task.group.extra_tool()?;
        (!tools.iter().any(|name| name == tool)).then_some((task, tool))
    });
    if let Some((task, tool)) = missing {
        return Err(format!(
            "the task {} needs the tool {tool}. Add it: --tools {},{tool}",
            task.id,
            tools.join(",")
        ));
    }
    Ok(Parsed::Run(Box::new(Options {
        sawyer: sawyer.unwrap_or_else(default_sawyer),
        arms,
        tasks: selected,
        repeat,
        config: RunConfig {
            tools,
            sawyer_options,
            env: Vec::new(),
            timeout: Duration::from_secs(timeout),
        },
        out_dir: out_dir.unwrap_or_else(default_out_dir),
    })))
}

/// The `sawyer` binary in the directory of this program, if there is one.
/// Cargo puts the two binaries of one build there. Else `sawyer` on the PATH.
fn default_sawyer() -> PathBuf {
    let name = format!("sawyer{}", std::env::consts::EXE_SUFFIX);
    std::env::current_exe()
        .ok()
        .and_then(|program| Some(program.parent()?.join(&name)))
        .filter(|sibling| sibling.is_file())
        .unwrap_or_else(|| PathBuf::from(name))
}

fn default_out_dir() -> PathBuf {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_secs());
    Path::new("target")
        .join("codebench")
        .join(format!("run-{seconds}"))
}

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let options = match parse(&arguments) {
        Ok(Parsed::Help) => {
            print!("{HELP}");
            return ExitCode::SUCCESS;
        }
        Ok(Parsed::List(tasks)) => {
            for task in tasks {
                println!("{}\t{}", task.group.name(), task.id);
            }
            return ExitCode::SUCCESS;
        }
        Ok(Parsed::Run(options)) => options,
        Err(error) => {
            eprintln!("sawyer-codebench: {error}");
            return ExitCode::from(2);
        }
    };
    eprintln!(
        "sawyer-codebench: {} runs with {}",
        options.repeat as usize * options.tasks.len() * options.arms.len(),
        options.sawyer.display()
    );
    match run_benchmark(&options, &mut std::io::stderr()) {
        Ok(records) => {
            print!("{}", report::summary(&records));
            eprintln!(
                "sawyer-codebench: wrote {} and {} in {}",
                RESULTS_FILE,
                SUMMARY_FILE,
                options.out_dir.display()
            );
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("sawyer-codebench: {error}");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_list(arguments: &[&str]) -> Result<Parsed, String> {
        parse(
            &arguments
                .iter()
                .map(|argument| argument.to_string())
                .collect::<Vec<_>>(),
        )
    }

    fn options(arguments: &[&str]) -> Options {
        match parse_list(arguments) {
            Ok(Parsed::Run(options)) => *options,
            Ok(_) => panic!("{arguments:?} did not ask for a run"),
            Err(error) => panic!("{arguments:?}: {error}"),
        }
    }

    fn error(arguments: &[&str]) -> String {
        match parse_list(arguments) {
            Err(error) => error,
            Ok(_) => panic!("{arguments:?} is not an error"),
        }
    }

    #[test]
    fn defaults_run_each_task_for_the_default_tools_with_the_two_arms() {
        let options = options(&[]);
        assert_eq!(options.arms, [false, true]);
        assert_eq!(options.tasks.len(), 12);
        assert!(options.tasks.iter().all(|task| task.group != Group::Shell));
        assert_eq!(options.repeat, 1);
        assert_eq!(options.config.tools, DEFAULT_TOOLS);
        assert_eq!(options.config.timeout, Duration::from_secs(600));
        assert!(options.config.sawyer_options.is_empty());
        assert!(options.out_dir.starts_with("target/codebench"));
    }

    #[test]
    fn options_select_the_arm_the_tasks_and_the_sawyer_options() {
        let options = options(&[
            "--code-mode",
            "off",
            "--group",
            "short,scaling",
            "--repeat",
            "3",
            "--tools",
            "read, grep",
            "--timeout",
            "30",
            "--out",
            "results",
            "--sawyer",
            "bin/sawyer",
            "--",
            "--model",
            "m1",
            "--help",
        ]);
        assert_eq!(options.arms, [false]);
        assert!(options.tasks.iter().all(|task| task.group != Group::Long));
        assert_eq!(options.tasks.len(), 9);
        assert_eq!(options.repeat, 3);
        assert_eq!(options.config.tools, ["read", "grep"]);
        assert_eq!(options.config.timeout, Duration::from_secs(30));
        assert_eq!(options.out_dir, Path::new("results"));
        assert_eq!(options.sawyer, Path::new("bin/sawyer"));
        // The options after `--` are for sawyer, `--help` also.
        assert_eq!(options.config.sawyer_options, ["--model", "m1", "--help"]);

        let one = super::tests::options(&["--task", "long-pointer-chain", "--code-mode", "on"]);
        assert_eq!(one.arms, [true]);
        assert_eq!(one.tasks.len(), 1);
    }

    #[test]
    fn the_shell_group_runs_only_by_name_and_needs_bash() {
        const WITH_BASH: &str = "read,ls,find,grep,bash";
        // More tools do not change the default task list.
        let plain = options(&["--tools", WITH_BASH]);
        assert_eq!(plain.tasks.len(), 12);
        assert!(plain.tasks.iter().all(|task| task.group != Group::Shell));

        let group = options(&["--group", "shell", "--tools", WITH_BASH]);
        assert_eq!(group.tasks.len(), 6);
        assert!(group.tasks.iter().all(|task| task.group == Group::Shell));
        let mixed = options(&["--group", "long,shell", "--tools", WITH_BASH]);
        assert_eq!(mixed.tasks.len(), 9);
        let one = options(&["--task", "shell-top-value", "--tools", WITH_BASH]);
        assert_eq!(one.tasks.len(), 1);

        // The error names the first task and the tool list to give.
        let message = error(&["--group", "shell"]);
        assert!(
            message.contains("shell-line-count needs the tool bash"),
            "{message}"
        );
        assert!(
            message.contains("--tools read,ls,find,grep,bash"),
            "{message}"
        );
        let message = error(&["--task", "shell-git-history", "--tools", "read"]);
        assert!(message.contains("--tools read,bash"), "{message}");

        // The list has each task, and it needs no tool.
        let Ok(Parsed::List(listed)) = parse_list(&["--list"]) else {
            panic!("--list gives the task list");
        };
        assert_eq!(listed.len(), tasks::all().len());
        assert_eq!(listed.len(), 18);
    }

    #[test]
    fn bad_options_give_an_error() {
        assert!(error(&["--code-mode", "maybe"]).contains("off, on, or both"));
        assert!(error(&["--group", "medium"]).contains("short, long, scaling, or shell"));
        assert!(error(&["--task", "no-such-task"]).contains("unknown task no-such-task"));
        assert!(error(&["--repeat", "0"]).contains("above zero"));
        assert!(error(&["--timeout", "soon"]).contains("above zero"));
        assert!(error(&["--tools", ","]).contains("one tool or more"));
        assert!(error(&["--out"]).contains("--out needs a value"));
        assert!(error(&["--model", "m1"]).contains("after `--`"));
        assert!(error(&["--group", "short", "--task", "long-pointer-chain"])
            .contains("no task matches"));
    }

    #[test]
    fn help_and_list_do_not_ask_for_a_run() {
        assert!(matches!(parse_list(&["--help"]), Ok(Parsed::Help)));
        let Ok(Parsed::List(tasks)) = parse_list(&["--list", "--group", "long"]) else {
            panic!("--list gives the task list");
        };
        assert_eq!(tasks.len(), 3);
    }

    #[test]
    fn the_help_text_names_each_option() {
        for option in [
            "--sawyer",
            "--code-mode",
            "--group",
            "--task",
            "--repeat",
            "--tools",
            "--timeout",
            "--out",
            "--list",
            "--help",
        ] {
            assert!(HELP.contains(option), "{option}");
        }
    }
}
