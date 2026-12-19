//! Checks of the fixtures and their oracles.
//!
//! Each task has a reference solver here. A solver reads only the files in
//! the workspace, as a model does with the read-only tools. It does not use
//! the values that the builder holds. Thus a fixture whose files disagree
//! with its oracle fails these tests.
//!
//! The solvers of five shell tasks run commands with `sh`, as a model does
//! with `bash`. Thus the tests of the shell group run only on Unix.

use super::*;
use std::collections::BTreeMap;
use std::path::PathBuf;

fn text(root: &Path, path: &str) -> String {
    std::fs::read_to_string(root.join(path)).unwrap_or_else(|error| panic!("{path}: {error}"))
}

/// The value of the first line of `text` that starts with `key`.
fn field<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines()
        .find_map(|line| line.strip_prefix(key))
        .map(str::trim)
}

/// The files below `dir`, at any depth.
fn files_below(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(files_below(&path));
        } else {
            found.push(path);
        }
    }
    found.sort();
    found
}

/// The line count of the files below `dir` that `keep` selects.
fn lines_below(dir: &Path, keep: impl Fn(&Path) -> bool) -> String {
    files_below(dir)
        .iter()
        .filter(|path| keep(path.as_path()))
        .map(|path| std::fs::read_to_string(path).unwrap().lines().count())
        .sum::<usize>()
        .to_string()
}

fn is_log(path: &Path) -> bool {
    path.extension().is_some_and(|extension| extension == "log")
}

/// The first text between backticks in the prompt.
fn quoted(prompt: &str) -> &str {
    prompt.split('`').nth(1).expect("a name in backticks")
}

fn solve(task: &Task, root: &Path, prompt: &str) -> String {
    match task.id.as_str() {
        "short-read-value" => field(&text(root, "config/database.toml"), "max_connections =")
            .unwrap()
            .to_owned(),
        "short-grep-definition" => {
            let definition = format!("pub fn {}(", quoted(prompt));
            let hits: Vec<_> = files_below(&root.join("src"))
                .into_iter()
                .filter(|path| std::fs::read_to_string(path).unwrap().contains(&definition))
                .collect();
            assert_eq!(hits.len(), 1, "one file defines the function");
            // The model can answer with `\` on Windows.
            hits[0]
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .into_owned()
        }
        "short-find-count" => files_below(&root.join("docs"))
            .iter()
            .filter(|path| path.extension().is_some_and(|extension| extension == "md"))
            .count()
            .to_string(),
        "short-ls-read" => {
            let inbox = files_below(&root.join("inbox"));
            assert_eq!(inbox.len(), 1, "the inbox has one file");
            let message = std::fs::read_to_string(&inbox[0]).unwrap();
            field(&message, "ticket:").unwrap().to_owned()
        }
        "long-pointer-chain" => {
            let mut file = text(root, "start.txt");
            let mut steps = 0;
            while let Some(next) = field(&file, "next:") {
                file = text(root, next);
                steps += 1;
            }
            assert_eq!(steps, CHAIN_LENGTH);
            field(&file, "code:").unwrap().to_owned()
        }
        "long-team-tickets" => {
            let mut counts: BTreeMap<String, usize> = BTreeMap::new();
            for id in text(root, "sprint.txt")
                .lines()
                .filter(|line| line.starts_with("T-"))
            {
                let ticket = text(root, &format!("tickets/{id}.md"));
                let person = text(
                    root,
                    &format!("people/{}.md", field(&ticket, "assignee:").unwrap()),
                );
                *counts
                    .entry(field(&person, "team:").unwrap().to_owned())
                    .or_default() += 1;
            }
            let most = *counts.values().max().unwrap();
            let winners: Vec<_> = counts.iter().filter(|(_, count)| **count == most).collect();
            assert_eq!(
                winners.len(),
                1,
                "one team has the most tickets: {counts:?}"
            );
            winners[0].0.clone()
        }
        "long-import-graph" => {
            let mut seen = BTreeSet::from(["app".to_owned()]);
            let mut queue = vec!["app".to_owned()];
            while let Some(module) = queue.pop() {
                for line in text(root, &format!("modules/{module}.mod")).lines() {
                    if let Some(import) = line.strip_prefix("import ") {
                        if seen.insert(import.to_owned()) {
                            queue.push(import.to_owned());
                        }
                    }
                }
            }
            (seen.len() - 1).to_string()
        }
        id if id.starts_with("scaling-reorder-") => {
            let items = files_below(&root.join("inventory"));
            assert_eq!(Some(items.len()), task.items);
            let number = |item: &str, key: &str| field(item, key).unwrap().parse::<u32>().unwrap();
            items
                .iter()
                .map(|path| std::fs::read_to_string(path).unwrap())
                .filter(|item| number(item, "quantity:") < number(item, "reorder_level:"))
                .count()
                .to_string()
        }
        // One command gives the answer of a shell task.
        "shell-line-count" => sh(root, "find logs -name '*.log' -exec cat {} + | wc -l"),
        "shell-top-value" => sh(
            root,
            "grep ' 500 user=' access.log | sed 's/.*user=//; s/ .*//' | sort | uniq -c | sort -rn \
             | head -1 | awk '{print $2}'",
        ),
        "shell-git-history" => sh(
            root,
            &format!(
                "git log --author={} --format=%H -- src/api | wc -l",
                quoted(prompt)
            ),
        ),
        "shell-test-command" => sh(root, "sh run-tests.sh | grep -c '^FAIL'"),
        "shell-json-join" => {
            let services: serde_json::Value =
                serde_json::from_str(&text(root, "services.json")).unwrap();
            services
                .as_array()
                .unwrap()
                .iter()
                .filter(|service| service["tier"] == "gold")
                .filter(|service| {
                    let line = sh(root, &format!("sh {}", service["check"].as_str().unwrap()));
                    let latency = line.split("latency_ms=").nth(1).unwrap();
                    latency.parse::<u32>().unwrap() > 250
                })
                .count()
                .to_string()
        }
        "shell-hostile-names" => text(root, "manifest.txt")
            .lines()
            .map(|name| text(root, &format!("uploads/{name}")).lines().count())
            .sum::<usize>()
            .to_string(),
        id => panic!("task {id} has no reference solver"),
    }
}

/// The output of a shell command in `root`, with no space at its two ends.
fn sh(root: &Path, command: &str) -> String {
    let mut shell = sawyer_tools::native_env::subprocess_command("sh", None);
    let output = without_git_environment(&mut shell)
        .args(["-c", command])
        .current_dir(root)
        .output()
        .unwrap();
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

/// True if the tests can build and solve `task` on this system. The shell
/// tasks need Unix: their solvers use `sh`, and one fixture uses `git`.
fn runs_here(task: &Task) -> bool {
    cfg!(unix) || task.group != Group::Shell
}

#[test]
fn platform_each_oracle_agrees_with_a_solver_that_reads_only_the_workspace() {
    for task in all().into_iter().filter(runs_here) {
        let dir = tempfile::tempdir().unwrap();
        let fixture = task.build(dir.path()).unwrap();
        let before = fixture.oracle.state.snapshot(dir.path()).unwrap();
        let answer = solve(&task, dir.path(), &fixture.prompt);
        assert!(
            fixture.oracle.answer.matches(&answer),
            "{}: the solver found {answer}, the oracle expects {}",
            task.id,
            fixture.oracle.answer
        );
        // Only the git task has a directory that a read command can change.
        let state = match task.id.as_str() {
            GIT_TASK => StateCheck::UnchangedOutside(".git"),
            _ => StateCheck::Unchanged,
        };
        assert_eq!(fixture.oracle.state, state, "{}", task.id);

        let check = |reply: &str| fixture.oracle.check(&before, dir.path(), reply).unwrap();
        assert_eq!(
            check(&format!("Done.\nANSWER: {answer}")),
            Ok(()),
            "{}",
            task.id
        );
        assert!(
            check(&format!("ANSWER: {answer}-x")).is_err(),
            "{}",
            task.id
        );
        assert!(check("ANSWER: 0").is_err(), "{}", task.id);
        assert!(
            check(&answer).is_err(),
            "{}: a reply needs the label",
            task.id
        );
    }
}

#[test]
fn platform_each_fixture_is_the_same_on_each_build() {
    for task in all().into_iter().filter(runs_here) {
        let (first, second) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let one = task.build(first.path()).unwrap();
        let two = task.build(second.path()).unwrap();
        assert_eq!(one.prompt, two.prompt, "{}", task.id);
        assert_eq!(one.oracle, two.oracle, "{}", task.id);
        assert_eq!(
            one.oracle.state.snapshot(first.path()).unwrap(),
            two.oracle.state.snapshot(second.path()).unwrap(),
            "{}",
            task.id
        );
        assert!(one.prompt.ends_with(ANSWER_INSTRUCTION), "{}", task.id);
        // The state check of the git task does not read `.git`. The last
        // commit id covers the files, the authors, the dates, and the
        // messages of the full history.
        if task.id == GIT_TASK {
            let head = sh(first.path(), "git rev-parse HEAD");
            assert_eq!(head.len(), 40, "{head}");
            assert_eq!(head, sh(second.path(), "git rev-parse HEAD"));
        }
    }
}

/// The task whose fixture is a git repository.
const GIT_TASK: &str = "shell-git-history";

/// The variable that gives the workspace to the child process of the test
/// for the git variables.
const CHILD_WORKSPACE: &str = "SAWYER_CODEBENCH_TEST_GIT_WORKSPACE";

/// The child process of the next test. In a usual test run, the variable is
/// not there, and this test does nothing.
#[test]
fn git_fixture_child() {
    let Some(workspace) = std::env::var_os(CHILD_WORKSPACE) else {
        return;
    };
    let task = all().into_iter().find(|task| task.id == GIT_TASK).unwrap();
    task.build(Path::new(&workspace)).unwrap();
}

/// A git hook gives its commands `GIT_DIR` and `GIT_INDEX_FILE`. A harness
/// that starts there must not write the fixture into that repository.
#[cfg(unix)]
#[test]
fn platform_the_git_fixture_does_not_write_into_the_repository_of_the_caller() {
    let (caller, workspace) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    git(caller.path(), &["init", "--quiet"], None).unwrap();
    let git_dir = caller.path().join(".git");

    let program = std::env::current_exe().unwrap();
    let child = sawyer_tools::native_env::subprocess_command(program, None)
        .args(["--exact", "tasks::tests::git_fixture_child", "--nocapture"])
        .env(CHILD_WORKSPACE, workspace.path())
        .env("GIT_DIR", &git_dir)
        .env("GIT_INDEX_FILE", git_dir.join("index"))
        .output()
        .unwrap();
    let output = String::from_utf8_lossy(&child.stdout);
    assert!(child.status.success(), "{output}");
    assert!(output.contains("1 passed"), "the child test ran: {output}");

    // The repository of the caller has no commit, no index, and no file.
    assert_eq!(sh(caller.path(), "git rev-list --all | wc -l"), "0");
    assert!(!git_dir.join("index").exists());
    assert_eq!(
        files_below(caller.path()).len(),
        files_below(&git_dir).len()
    );
    // The workspace has the full history.
    assert_eq!(sh(workspace.path(), "git rev-list --count HEAD"), "28");
    assert!(workspace.path().join("src/api/orders.rs").is_file());
}

#[test]
fn platform_a_task_names_the_program_that_its_fixture_needs() {
    for task in all() {
        assert_eq!(task.program.is_some(), task.id == GIT_TASK, "{}", task.id);
        if runs_here(&task) {
            assert_eq!(task.check_host(), Ok(()), "{}", task.id);
        }
    }
    // The error names the task and the program.
    let task = Task {
        program: Some("sawyer-codebench-no-such-program"),
        ..Task::new("shell-example", Group::Shell, shell_line_count)
    };
    let error = task.check_host().unwrap_err();
    assert!(
        error.contains(
            "the task shell-example needs the program `sawyer-codebench-no-such-program`"
        ),
        "{error}"
    );
    assert!(error.contains("it did not start"), "{error}");
}

#[test]
fn the_task_list_has_each_group_and_the_scaling_sizes() {
    let tasks = all();
    let ids: BTreeSet<&str> = tasks.iter().map(|task| task.id.as_str()).collect();
    assert_eq!(ids.len(), tasks.len(), "task ids are unique");
    for group in Group::ALL {
        assert!(tasks.iter().any(|task| task.group == group), "{group:?}");
        assert_eq!(Group::parse(group.name()), Some(group));
        // Only the shell group needs a tool that is not a default tool.
        assert_eq!(
            group.extra_tool(),
            (group == Group::Shell).then_some("bash"),
            "{group:?}"
        );
    }
    assert_eq!(Group::parse("medium"), None);
    let sizes: Vec<usize> = tasks.iter().filter_map(|task| task.items).collect();
    assert_eq!(sizes, [5, 20, 50, 100, 200]);
    for task in &tasks {
        assert_eq!(
            task.items.is_some(),
            task.group == Group::Scaling,
            "{}",
            task.id
        );
        assert!(task.id.starts_with(task.group.name()), "{}", task.id);
    }
}

#[test]
fn platform_the_decoys_of_the_fixtures_give_other_answers() {
    let build = |id: &str| {
        let task = all().into_iter().find(|task| task.id == id).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let fixture = task.build(dir.path()).unwrap();
        (dir, fixture)
    };

    // The same key in the other file has a different value.
    let (dir, fixture) = build("short-read-value");
    let other = text(dir.path(), "config/server.toml");
    assert!(!fixture
        .oracle
        .answer
        .matches(field(&other, "max_connections =").unwrap()));

    // Other files name the function: two callers and one longer name.
    let (dir, fixture) = build("short-grep-definition");
    let target = quoted(&fixture.prompt);
    let mentions = files_below(&dir.path().join("src"))
        .iter()
        .filter(|path| std::fs::read_to_string(path).unwrap().contains(target))
        .count();
    assert_eq!(mentions, 4);

    // The other chains end in other codes.
    let (dir, fixture) = build("long-pointer-chain");
    let codes: BTreeSet<String> = files_below(&dir.path().join("chain"))
        .iter()
        .filter_map(|path| {
            field(&std::fs::read_to_string(path).unwrap(), "code:").map(str::to_owned)
        })
        .collect();
    assert_eq!(codes.len(), 4);
    assert_eq!(
        codes
            .iter()
            .filter(|code| fixture.oracle.answer.matches(code))
            .count(),
        1
    );

    // A different team has the most tickets in all ticket files.
    let (dir, fixture) = build("long-team-tickets");
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for path in files_below(&dir.path().join("tickets")) {
        let ticket = std::fs::read_to_string(path).unwrap();
        let person = text(
            dir.path(),
            &format!("people/{}.md", field(&ticket, "assignee:").unwrap()),
        );
        *counts
            .entry(field(&person, "team:").unwrap().to_owned())
            .or_default() += 1;
    }
    let (busiest, _) = counts.iter().max_by_key(|(_, count)| **count).unwrap();
    assert!(!fixture.oracle.answer.matches(busiest), "{counts:?}");

    // Some modules are not reachable.
    let (dir, fixture) = build("long-import-graph");
    let modules = files_below(&dir.path().join("modules")).len();
    assert_eq!(modules, 25);
    assert!(!fixture.oracle.answer.matches(&(modules - 1).to_string()));

    // These shell fixtures use no command, so they build on each platform.

    // The files with other extensions and the file outside `logs` have lines.
    let (dir, fixture) = build("shell-line-count");
    let logs = dir.path().join("logs");
    let answer = &fixture.oracle.answer;
    assert!(answer.matches(&lines_below(&logs, is_log)));
    assert!(!answer.matches(&lines_below(dir.path(), is_log)));
    assert!(!answer.matches(&lines_below(&logs, |_| true)));

    // A different user has the most requests of all kinds.
    let (dir, fixture) = build("shell-top-value");
    let mut requests: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    for line in text(dir.path(), "access.log").lines() {
        let fields: Vec<&str> = line.split(' ').collect();
        let user = fields[4].strip_prefix("user=").unwrap();
        let counts = requests.entry(user.to_owned()).or_default();
        counts.0 += 1;
        counts.1 += usize::from(fields[3] == "500");
    }
    let (busiest, _) = requests.iter().max_by_key(|(_, counts)| counts.0).unwrap();
    let (most_errors, _) = requests.iter().max_by_key(|(_, counts)| counts.1).unwrap();
    assert!(fixture.oracle.answer.matches(most_errors), "{requests:?}");
    assert!(!fixture.oracle.answer.matches(busiest), "{requests:?}");

    // The directory has files that the list does not name, and the list has
    // names that a shell reads as commands.
    let (dir, fixture) = build("shell-hostile-names");
    let all = lines_below(&dir.path().join("uploads"), |_| true);
    assert!(!fixture.oracle.answer.matches(&all));
    let manifest = text(dir.path(), "manifest.txt");
    assert_eq!(manifest.lines().count(), 10);
    for mark in [";touch ", "$(touch ", "`touch ", "'", "  ", "&"] {
        assert!(
            manifest.lines().any(|name| name.contains(mark)),
            "no name with {mark}"
        );
    }
}
