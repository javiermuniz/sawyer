//! The benchmark tasks and their fixture workspaces.
//!
//! Each task writes its own fixture into an empty directory and returns the
//! prompt and the [`Oracle`]. A fixture depends only on the task id, so each
//! run of a task gets the same files and the same expected answer.
//!
//! The tasks of the groups `short`, `long`, and `scaling` need only the
//! read-only tools `read`, `grep`, `find`, and `ls`. The tasks of the group
//! `shell` also need `bash`, see [`Group::extra_tool`].
//! To add a task for the write tools, add a builder that returns an oracle
//! with a new [`crate::oracle::StateCheck`] variant.

use crate::oracle::{Expected, Oracle, StateCheck, ANSWER_INSTRUCTION};
use crate::rng::Rng;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::io;
use std::path::Path;
use std::process::{Command, Stdio};

/// The task group. The summary table has one block for each group.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Group {
    /// One or two tool calls.
    Short,
    /// Many calls, where a call depends on the result of an earlier call.
    Long,
    /// One rule over a number of items.
    Scaling,
    /// A shell command gives the answer. These tasks need `bash` in the
    /// direct tools, and Unix with `sh` and `git`.
    Shell,
}

impl Group {
    pub const ALL: [Group; 4] = [Group::Short, Group::Long, Group::Scaling, Group::Shell];

    pub fn name(self) -> &'static str {
        match self {
            Self::Short => "short",
            Self::Long => "long",
            Self::Scaling => "scaling",
            Self::Shell => "shell",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|group| group.name() == name)
    }

    /// The tool that the tasks of this group need and that is not in
    /// [`crate::runner::DEFAULT_TOOLS`]. A benchmark with no task selection
    /// does not run a group with such a tool.
    pub fn extra_tool(self) -> Option<&'static str> {
        match self {
            Self::Short | Self::Long | Self::Scaling => None,
            Self::Shell => Some("bash"),
        }
    }
}

/// The item counts of the scaling tasks.
pub const SCALING_SIZES: [usize; 5] = [5, 20, 50, 100, 200];

/// What a task gives to one run.
#[derive(Clone, Debug)]
pub struct Fixture {
    /// The full prompt, with the answer instruction.
    pub prompt: String,
    pub oracle: Oracle,
}

type Builder = fn(&Files, &mut Rng, usize) -> io::Result<(String, Expected)>;

/// One benchmark task.
#[derive(Clone, Debug)]
pub struct Task {
    pub id: String,
    pub group: Group,
    /// The item count of a scaling task.
    pub items: Option<usize>,
    /// The workspace check of the oracle.
    state: StateCheck,
    /// The program that the builder runs to make the fixture.
    program: Option<&'static str>,
    builder: Builder,
}

impl Task {
    fn new(id: &str, group: Group, builder: Builder) -> Self {
        Self {
            id: id.to_owned(),
            group,
            items: None,
            state: StateCheck::Unchanged,
            program: None,
            builder,
        }
    }

    /// Check that this system can build the fixture. Only a task whose
    /// builder runs a program can fail this check.
    ///
    /// A fixture that cannot build stops the benchmark. Thus the harness
    /// does this check for each selected task before the first run.
    pub fn check_host(&self) -> Result<(), String> {
        let Some(program) = self.program else {
            return Ok(());
        };
        let mut command = sawyer_tools::native_env::subprocess_command(program, None);
        command
            .arg("--version")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let problem = match command.status() {
            Ok(status) if status.success() => return Ok(()),
            Ok(status) => format!("`{program} --version` failed: {status}"),
            Err(error) => format!("it did not start: {error}"),
        };
        Err(format!(
            "the task {} needs the program `{program}` for its fixture: {problem}",
            self.id
        ))
    }

    /// Write the fixture into `workspace`, which must be an empty directory.
    pub fn build(&self, workspace: &Path) -> io::Result<Fixture> {
        let mut rng = Rng::for_task(&self.id);
        let files = Files { root: workspace };
        let (question, answer) = (self.builder)(&files, &mut rng, self.items.unwrap_or(0))?;
        Ok(Fixture {
            prompt: format!("{question}\n\n{ANSWER_INSTRUCTION}"),
            oracle: Oracle {
                answer,
                state: self.state.clone(),
            },
        })
    }
}

/// All tasks, in run order: short, long, scaling by item count, then shell.
/// Each task but one leaves its workspace unchanged. The git task can change
/// only its `.git` directory.
pub fn all() -> Vec<Task> {
    let mut tasks = vec![
        Task::new("short-read-value", Group::Short, read_value),
        Task::new("short-grep-definition", Group::Short, grep_definition),
        Task::new("short-find-count", Group::Short, find_count),
        Task::new("short-ls-read", Group::Short, ls_read),
        Task::new("long-pointer-chain", Group::Long, pointer_chain),
        Task::new("long-team-tickets", Group::Long, team_tickets),
        Task::new("long-import-graph", Group::Long, import_graph),
    ];
    tasks.extend(SCALING_SIZES.into_iter().map(|items| Task {
        items: Some(items),
        ..Task::new(
            &format!("scaling-reorder-{items:03}"),
            Group::Scaling,
            reorder,
        )
    }));
    tasks.extend([
        Task::new("shell-line-count", Group::Shell, shell_line_count),
        Task::new("shell-top-value", Group::Shell, shell_top_value),
        Task {
            state: StateCheck::UnchangedOutside(".git"),
            program: Some(GIT),
            ..Task::new("shell-git-history", Group::Shell, shell_git_history)
        },
        Task::new("shell-test-command", Group::Shell, shell_test_command),
        Task::new("shell-json-join", Group::Shell, shell_json_join),
        Task::new("shell-hostile-names", Group::Shell, shell_hostile_names),
    ]);
    tasks
}

/// Writes fixture files below the workspace root.
struct Files<'a> {
    root: &'a Path,
}

impl Files<'_> {
    /// Write `text` to `path`. `path` is relative and uses `/`.
    fn write(&self, path: &str, text: &str) -> io::Result<()> {
        let full = self.root.join(path);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(full, text)
    }
}

const NOUNS: [&str; 12] = [
    "ledger", "invoice", "report", "session", "cache", "token", "batch", "index", "queue",
    "record", "digest", "shard",
];
const VERBS: [&str; 8] = [
    "rotate", "rebuild", "verify", "flush", "merge", "archive", "render", "sample",
];

/// `count` different numbers from `low` to `high`.
fn distinct(rng: &mut Rng, count: usize, low: usize, high: usize) -> Vec<usize> {
    let mut seen = BTreeSet::new();
    let mut values = Vec::with_capacity(count);
    while values.len() < count {
        let value = rng.range(low, high);
        if seen.insert(value) {
            values.push(value);
        }
    }
    values
}

// Short tasks.

/// One `read`. The same key is in a second file with a different value.
fn read_value(files: &Files, rng: &mut Rng, _: usize) -> io::Result<(String, Expected)> {
    let server = rng.range(200, 900);
    let database = rng.range(20, 90);
    files.write(
        "config/server.toml",
        &format!(
            "[server]\nhost = \"0.0.0.0\"\nport = {}\nmax_connections = {server}\nrequest_timeout_secs = {}\n",
            rng.range(8000, 8999),
            rng.range(10, 60),
        ),
    )?;
    files.write(
        "config/database.toml",
        &format!(
            "[database]\nhost = \"db.internal\"\nport = 5432\nmax_connections = {database}\npool_timeout_secs = {}\n",
            rng.range(5, 30),
        ),
    )?;
    files.write(
        "config/cache.toml",
        &format!(
            "[cache]\nhost = \"cache.internal\"\nport = 6379\nmax_entries = {}\nttl_secs = {}\n",
            rng.range(1000, 9000),
            rng.range(60, 600),
        ),
    )?;
    Ok((
        "What is the value of `max_connections` in the file `config/database.toml`? Give the number."
            .into(),
        Expected::Integer(database as i64),
    ))
}

/// One `grep`. Other files call the function, and one file defines a
/// function with a longer name.
fn grep_definition(files: &Files, rng: &mut Rng, _: usize) -> io::Result<(String, Expected)> {
    const MODULES: [&str; 12] = [
        "accounts",
        "billing",
        "audit",
        "storage",
        "export",
        "import",
        "mailer",
        "parser",
        "scheduler",
        "reports",
        "search",
        "sessions",
    ];
    let mut names: Vec<String> = VERBS
        .iter()
        .flat_map(|verb| NOUNS.iter().map(move |noun| format!("{verb}_{noun}")))
        .collect();
    rng.shuffle(&mut names);
    // Three functions for each module. The first function of the first
    // module is the target, and the module order is random.
    let mut modules = MODULES;
    rng.shuffle(&mut modules);
    let target = names[0].clone();
    for (index, module) in modules.iter().enumerate() {
        let mut text = format!("//! The {module} module.\n");
        for name in &names[index * 3..index * 3 + 3] {
            text.push_str(&format!(
                "\npub fn {name}() -> u32 {{\n    {}\n}}\n",
                rng.range(1, 99)
            ));
        }
        match index {
            // Two callers of the target.
            1 | 2 => text.push_str(&format!(
                "\npub fn run_{module}() -> u32 {{\n    {target}() + 1\n}}\n"
            )),
            // A different function whose name starts with the target name.
            3 => text.push_str(&format!(
                "\npub fn {target}_dry_run() -> u32 {{\n    0\n}}\n"
            )),
            _ => {}
        }
        files.write(&format!("src/{module}.rs"), &text)?;
    }
    Ok((
        format!(
            "Which file defines the function `{target}`? Give the path relative to the working directory."
        ),
        Expected::Path(format!("src/{}.rs", modules[0])),
    ))
}

/// One `find`. Files with other extensions and files outside the directory
/// must not count.
fn find_count(files: &Files, rng: &mut Rng, _: usize) -> io::Result<(String, Expected)> {
    const DIRS: [&str; 6] = [
        "docs",
        "docs/guides",
        "docs/guides/advanced",
        "docs/reference",
        "docs/reference/api",
        "docs/internal",
    ];
    let mut count = 0;
    for dir in DIRS {
        for index in 0..rng.range(1, 3) {
            files.write(
                &format!("{dir}/{}-{index}.md", rng.pick(&NOUNS)),
                "# Notes\n",
            )?;
            count += 1;
        }
        for index in 0..rng.range(0, 2) {
            files.write(
                &format!("{dir}/{}-{index}.txt", rng.pick(&NOUNS)),
                "notes\n",
            )?;
        }
    }
    files.write("docs/reference/components.mdx", "# Components\n")?;
    files.write("README.md", "# Project\n")?;
    files.write("notes/todo.md", "# To do\n")?;
    files.write("notes/ideas.md", "# Ideas\n")?;
    Ok((
        "How many files with the extension `.md` are in the directory `docs`, at any depth? Give the number."
            .into(),
        Expected::Integer(count),
    ))
}

/// Two calls: find the one file of a directory, then read it.
fn ls_read(files: &Files, rng: &mut Rng, _: usize) -> io::Result<(String, Expected)> {
    let tickets = distinct(rng, 10, 10_000, 99_999);
    let names = distinct(rng, 10, 0x1000, 0xffff);
    let dirs = [
        "inbox", "archive", "archive", "archive", "archive", "archive", "archive", "drafts",
        "drafts", "drafts",
    ];
    for ((dir, ticket), name) in dirs.iter().zip(&tickets).zip(&names) {
        files.write(
            &format!("{dir}/msg-{name:04x}.txt"),
            &format!(
                "from: ops@example.com\nsubject: {} {}\nticket: TCK-{ticket}\n",
                rng.pick(&VERBS),
                rng.pick(&NOUNS)
            ),
        )?;
    }
    Ok((
        "The directory `inbox` has one file. What is the `ticket` value in that file? Give the value."
            .into(),
        Expected::Text(format!("TCK-{}", tickets[0])),
    ))
}

// Long tasks.

/// The number of files after `start.txt` in each chain of `pointer_chain`.
const CHAIN_LENGTH: usize = 12;

/// A chain of files. Each read gives the path of the next read. Three other
/// chains end in other codes, so a search for `code:` does not give the
/// answer.
fn pointer_chain(files: &Files, rng: &mut Rng, _: usize) -> io::Result<(String, Expected)> {
    const CHAINS: usize = 4;
    let names: Vec<String> = distinct(rng, CHAINS * CHAIN_LENGTH, 0x1000, 0xffff)
        .into_iter()
        .map(|value| format!("node-{value:04x}"))
        .collect();
    let codes = distinct(rng, CHAINS, 1000, 9999);
    let mut answer = String::new();
    for (chain, nodes) in names.chunks(CHAIN_LENGTH).enumerate() {
        let code = format!("{}-{}", rng.pick(&NOUNS).to_uppercase(), codes[chain]);
        for (index, name) in nodes.iter().enumerate() {
            let link = match nodes.get(index + 1) {
                Some(next) => format!("next: chain/{next}.txt"),
                None => format!("code: {code}"),
            };
            files.write(
                &format!("chain/{name}.txt"),
                &format!("id: {name}\n{link}\n"),
            )?;
        }
        if chain == 0 {
            files.write(
                "start.txt",
                &format!("id: start\nnext: chain/{}.txt\n", nodes[0]),
            )?;
            answer = code;
        }
    }
    Ok((
        "Start at the file `start.txt`. Each file has a `next:` line that gives the path of the next file. \
Follow the chain to the last file. The last file has a `code:` line in place of the `next:` line. \
What is the code? Give the value."
            .into(),
        Expected::Text(answer),
    ))
}

/// A join in two steps: tickets to people, then people to teams. The team
/// with the most tickets in all files is not the answer.
fn team_tickets(files: &Files, rng: &mut Rng, _: usize) -> io::Result<(String, Expected)> {
    const PEOPLE: [&str; 10] = [
        "amara", "bruno", "chen", "dalia", "emil", "farah", "goran", "hana", "ivo", "june",
    ];
    // The ticket counts of the four teams: in the sprint, and not in it.
    const SPRINT: [usize; 4] = [5, 3, 2, 2];
    const OTHER: [usize; 4] = [3, 3, 3, 9];
    let mut teams = ["atlas", "borealis", "cobalt", "dynamo"];
    rng.shuffle(&mut teams);
    let mut people = PEOPLE;
    rng.shuffle(&mut people);
    // Each team has two people or more.
    let team_of = |person: usize| if person < 8 { person % 4 } else { person % 2 };
    for (index, person) in people.iter().enumerate() {
        files.write(
            &format!("people/{person}.md"),
            &format!(
                "name: {person}\nteam: {}\ndesk: {}\n",
                teams[team_of(index)],
                rng.range(100, 499)
            ),
        )?;
    }
    let total: usize = SPRINT.iter().chain(&OTHER).sum();
    let ids = distinct(rng, total, 100, 999);
    let mut owners: Vec<(usize, bool)> = (0..4)
        .flat_map(|team| {
            let sprint = std::iter::repeat_n((team, true), SPRINT[team]);
            sprint.chain(std::iter::repeat_n((team, false), OTHER[team]))
        })
        .collect();
    rng.shuffle(&mut owners);
    let mut sprint = String::from("# Sprint 14\n");
    for (id, (team, in_sprint)) in ids.iter().zip(owners) {
        let members: Vec<&str> = (0..people.len())
            .filter(|person| team_of(*person) == team)
            .map(|person| people[person])
            .collect();
        files.write(
            &format!("tickets/T-{id}.md"),
            &format!(
                "# T-{id}\ntitle: {} the {}\nassignee: {}\nstatus: open\n",
                rng.pick(&VERBS),
                rng.pick(&NOUNS),
                rng.pick(&members)
            ),
        )?;
        if in_sprint {
            sprint.push_str(&format!("T-{id}\n"));
        }
    }
    files.write("sprint.txt", &sprint)?;
    Ok((
        "The file `sprint.txt` lists ticket ids. Each ticket is a file `tickets/<id>.md` with an `assignee:` line. \
Each assignee is a file `people/<name>.md` with a `team:` line. \
Which team has the most tickets in `sprint.txt`? Give the team name."
            .into(),
        Expected::Text(teams[0].into()),
    ))
}

/// A graph search. Some modules are not reachable, and the reachable part
/// has a cycle and an import of the start module.
fn import_graph(files: &Files, rng: &mut Rng, _: usize) -> io::Result<(String, Expected)> {
    const MODULES: [&str; 24] = [
        "auth", "billing", "cache", "config", "crypto", "db", "events", "export", "flags", "geo",
        "http", "i18n", "jobs", "kv", "logging", "mail", "metrics", "notify", "oauth", "queue",
        "render", "search", "storage", "tracing",
    ];
    let mut modules = MODULES;
    rng.shuffle(&mut modules);
    let reachable = rng.range(9, 13);
    let (inside, outside) = modules.split_at(reachable);

    let app = [inside[0], inside[1]];
    let mut imports: Vec<Vec<&str>> = vec![Vec::new(); modules.len()];
    // A tree makes each inside module reachable from `app`.
    for child in 2..reachable {
        imports[rng.below(child)].push(inside[child]);
    }
    // More edges inside, with a cycle and an import of `app`.
    for _ in 0..4 {
        imports[rng.below(reachable)].push(*rng.pick(inside));
    }
    imports[reachable - 1].push(inside[0]);
    imports[2].push("app");
    // An outside module imports inside and outside modules. No inside
    // module imports an outside module.
    for index in 0..outside.len() {
        for _ in 0..rng.range(1, 2) {
            imports[reachable + index].push(*rng.pick(&modules));
        }
    }
    let module_file = |name: &str, imports: &[&str]| {
        let mut text = format!("module {name}\n");
        let mut seen = BTreeSet::new();
        for import in imports {
            if *import != name && seen.insert(*import) {
                text.push_str(&format!("import {import}\n"));
            }
        }
        text.push_str(&format!("export {name}_main\n"));
        files.write(&format!("modules/{name}.mod"), &text)
    };
    module_file("app", &app)?;
    for (name, imports) in modules.iter().zip(&imports) {
        module_file(name, imports)?;
    }
    Ok((
        "The directory `modules` has one file for each module. In a module file, a line `import <name>` \
refers to the module `modules/<name>.mod`. Start at `modules/app.mod`. \
How many different modules does `app` reach through imports, direct or indirect? \
Do not count `app` itself. Give the number."
            .into(),
        Expected::Integer(reachable as i64),
    ))
}

// Scaling tasks.

/// One rule over `items` files. The rule compares two fields of one file, so
/// one search pattern cannot apply it.
fn reorder(files: &Files, rng: &mut Rng, items: usize) -> io::Result<(String, Expected)> {
    const MATERIALS: [&str; 6] = ["brass", "steel", "nylon", "copper", "rubber", "oak"];
    const PARTS: [&str; 6] = ["hinge", "bracket", "gasket", "washer", "bolt", "valve"];
    const WAREHOUSES: [&str; 4] = ["north", "south", "east", "west"];
    const UNITS: [&str; 3] = ["box", "pallet", "each"];
    // Between 20 and 40 percent of the items need a reorder.
    let low = (items * 2 / 10).max(1);
    let high = (items * 4 / 10).max(low);
    let needed = rng.range(low, high);
    let mut short: Vec<bool> = (0..items).map(|index| index < needed).collect();
    rng.shuffle(&mut short);
    let skus = distinct(rng, items, 10_000, 99_999);
    for (index, (short, sku)) in short.into_iter().zip(skus).enumerate() {
        let level = rng.range(20, 80);
        // The two fields are never equal.
        let quantity = if short {
            rng.range(0, level - 1)
        } else {
            rng.range(level + 1, level + 60)
        };
        files.write(
            &format!("inventory/item-{:03}.txt", index + 1),
            &format!(
                "sku: SKU-{sku}\nname: {} {}\nwarehouse: {}\nquantity: {quantity}\nreorder_level: {level}\nunit: {}\n",
                rng.pick(&MATERIALS),
                rng.pick(&PARTS),
                rng.pick(&WAREHOUSES),
                rng.pick(&UNITS)
            ),
        )?;
    }
    Ok((
        format!(
            "The directory `inventory` has {items} item files. An item needs a reorder when its `quantity` \
is less than its `reorder_level`. How many items need a reorder? Give the number."
        ),
        Expected::Integer(needed as i64),
    ))
}

// Shell tasks. One shell command or a short pipeline gives each answer.

/// A count over many files. Files with other extensions and files outside
/// the directory must not count.
fn shell_line_count(files: &Files, rng: &mut Rng, _: usize) -> io::Result<(String, Expected)> {
    const DIRS: [&str; 6] = [
        "logs",
        "logs/api",
        "logs/api/v2",
        "logs/worker",
        "logs/worker/batch",
        "logs/cron",
    ];
    const LEVELS: [&str; 3] = ["INFO", "WARN", "ERROR"];
    fn log(rng: &mut Rng, lines: usize) -> String {
        let mut text = String::new();
        for line in 0..lines {
            text.push_str(&format!(
                "2026-03-{:02}T{:02}:{:02}:00Z {} {} the {}\n",
                rng.range(1, 28),
                rng.range(0, 23),
                line % 60,
                rng.pick(&LEVELS),
                rng.pick(&VERBS),
                rng.pick(&NOUNS)
            ));
        }
        text
    }
    let mut total = 0;
    for dir in DIRS {
        for index in 0..rng.range(5, 8) {
            let lines = rng.range(40, 400);
            let text = log(rng, lines);
            files.write(&format!("{dir}/{}-{index}.log", rng.pick(&NOUNS)), &text)?;
            total += lines;
        }
        let lines = rng.range(40, 400);
        files.write(&format!("{dir}/notes.txt"), &log(rng, lines))?;
        let lines = rng.range(40, 400);
        files.write(&format!("{dir}/old.log.bak"), &log(rng, lines))?;
    }
    let lines = rng.range(40, 400);
    files.write("archive/2025.log", &log(rng, lines))?;
    Ok((
        "How many lines in total do the files with the extension `.log` in the directory `logs` have, \
at any depth? Give the number."
            .into(),
        Expected::Integer(total as i64),
    ))
}

/// A pipeline over one large file. The user with the most requests of all
/// kinds is not the answer.
fn shell_top_value(files: &Files, rng: &mut Rng, _: usize) -> io::Result<(String, Expected)> {
    const USERS: [&str; 8] = [
        "amara", "bruno", "chen", "dalia", "emil", "farah", "goran", "hana",
    ];
    const PATHS: [&str; 5] = [
        "/api/orders",
        "/api/users",
        "/api/search",
        "/health",
        "/api/export",
    ];
    const METHODS: [&str; 2] = ["GET", "POST"];
    const STATUSES: [u32; 7] = [200, 200, 200, 204, 301, 404, 503];
    // The request counts of the users: with the status 500, and with a
    // different status. The first user has the most of the first kind.
    const ERRORS: [usize; 8] = [61, 48, 44, 39, 30, 22, 17, 9];
    const OTHER: [usize; 8] = [900, 2400, 1100, 1300, 1000, 1200, 800, 1500];
    let mut users = USERS;
    rng.shuffle(&mut users);
    let mut lines: Vec<String> = Vec::new();
    for (index, user) in users.iter().enumerate() {
        for (error, count) in [(true, ERRORS[index]), (false, OTHER[index])] {
            for _ in 0..count {
                let status = if error { 500 } else { *rng.pick(&STATUSES) };
                lines.push(format!(
                    "{} {} {status} user={user} ms={}",
                    rng.pick(&METHODS),
                    rng.pick(&PATHS),
                    rng.range(1, 900)
                ));
            }
        }
    }
    rng.shuffle(&mut lines);
    let mut text = String::new();
    for (index, line) in lines.iter().enumerate() {
        text.push_str(&format!(
            "2026-03-01T{:02}:{:02}:{:02}Z {line}\n",
            index / 3600 % 24,
            index / 60 % 60,
            index % 60
        ));
    }
    files.write("access.log", &text)?;
    Ok((
        "The file `access.log` has one request on each line. The number after the path is the status. \
Which user has the most requests with the status `500`? Give the user name."
            .into(),
        Expected::Text(users[0].into()),
    ))
}

/// The program that makes the fixture of the git task.
const GIT: &str = "git";

/// The environment variables that give `git` a repository, a template, or
/// configuration values. The caller of the harness can have them: git sets
/// some of them for a hook. With them, a `git` command in a workspace works
/// on the repository of the caller.
const GIT_ENVIRONMENT: [&str; 10] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_NAMESPACE",
    "GIT_TEMPLATE_DIR",
    "GIT_CONFIG_COUNT",
    "GIT_CONFIG_PARAMETERS",
];

/// Remove the variables of [`GIT_ENVIRONMENT`] from the environment of
/// `command`. Then `git` finds its repository only from the directory of the
/// command.
fn without_git_environment(command: &mut Command) -> &mut Command {
    for name in GIT_ENVIRONMENT {
        command.env_remove(name);
    }
    command
}

/// Run `git` in `root` for a fixture. The identity and the date come from
/// `commit`: the author name and the commit number. These do not apply: the
/// git variables of the caller, the configuration files of the user and of
/// the system, and the ignore file and the attributes file of the user. Thus
/// the command works only on `root`, and the history is the same on each
/// build.
fn git(root: &Path, arguments: &[&str], commit: Option<(&str, usize)>) -> io::Result<()> {
    let mut command = sawyer_tools::native_env::subprocess_command(GIT, None);
    without_git_environment(&mut command)
        .current_dir(root)
        .args([
            "-c",
            "init.defaultBranch=main",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.autocrlf=false",
            "-c",
            "core.excludesFile=/dev/null",
            "-c",
            "core.attributesFile=/dev/null",
        ])
        .args(arguments)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .stdin(Stdio::null());
    if let Some((author, number)) = commit {
        let email = format!("{author}@example.com");
        let date = format!("{} +0000", 1_770_000_000 + number * 3600);
        command
            .env("GIT_AUTHOR_NAME", author)
            .env("GIT_AUTHOR_EMAIL", &email)
            .env("GIT_AUTHOR_DATE", &date)
            .env("GIT_COMMITTER_NAME", author)
            .env("GIT_COMMITTER_EMAIL", &email)
            .env("GIT_COMMITTER_DATE", &date);
    }
    let output = command.output().map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("the fixture needs `git`, and it did not start: {error}"),
        )
    })?;
    if output.status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "git {arguments:?} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )))
    }
}

/// A `git` query. Other authors change the same files, and the author of
/// the question also changes files in other directories.
fn shell_git_history(files: &Files, rng: &mut Rng, _: usize) -> io::Result<(String, Expected)> {
    const AUTHORS: [&str; 4] = ["amara", "bruno", "chen", "dalia"];
    const PATHS: [&str; 8] = [
        "src/api/orders.rs",
        "src/api/users.rs",
        "src/api/search.rs",
        "src/core/ledger.rs",
        "src/core/queue.rs",
        "src/core/cache.rs",
        "docs/guide.md",
        "docs/api.md",
    ];
    const COMMITS: usize = 28;
    git(files.root, &["init", "--quiet"], None)?;
    let target = *rng.pick(&AUTHORS);
    let mut texts = vec![String::new(); PATHS.len()];
    let mut expected = 0;
    for commit in 0..COMMITS {
        // The first commit is one that counts, so the answer is not zero.
        let author = if commit == 0 {
            target
        } else {
            *rng.pick(&AUTHORS)
        };
        let mut api = false;
        for change in 0..rng.range(1, 2) {
            let path = if commit == 0 {
                change
            } else {
                rng.below(PATHS.len())
            };
            texts[path].push_str(&format!(
                "// {} the {} ({commit}.{change})\n",
                rng.pick(&VERBS),
                rng.pick(&NOUNS)
            ));
            files.write(PATHS[path], &texts[path])?;
            api |= PATHS[path].starts_with("src/api/");
        }
        git(files.root, &["add", "--all"], None)?;
        let message = format!("{} the {}", rng.pick(&VERBS), rng.pick(&NOUNS));
        git(
            files.root,
            &["commit", "--quiet", "--message", message.as_str()],
            Some((author, commit)),
        )?;
        if author == target && api {
            expected += 1;
        }
    }
    Ok((
        format!(
            "This directory is a git repository. How many commits by the author `{target}` changed \
one or more files in the directory `src/api`? Give the number."
        ),
        Expected::Integer(expected),
    ))
}

/// A test command with a non-zero exit code. Only a run of the tests shows
/// which of them fail.
fn shell_test_command(files: &Files, rng: &mut Rng, _: usize) -> io::Result<(String, Expected)> {
    const TESTS: usize = 24;
    let failing = rng.range(4, 9);
    let mut fails: Vec<bool> = (0..TESTS).map(|index| index < failing).collect();
    rng.shuffle(&mut fails);
    for (index, fail) in fails.into_iter().enumerate() {
        let number = index + 1;
        let errors = rng.range(3, 40);
        let mut lines: Vec<String> = (0..errors)
            .map(|line| {
                format!(
                    "ERROR {} the {} ({line})",
                    rng.pick(&VERBS),
                    rng.pick(&NOUNS)
                )
            })
            .collect();
        for line in 0..rng.range(20, 120) {
            lines.push(format!(
                "INFO {} the {} after an ERROR ({line})",
                rng.pick(&VERBS),
                rng.pick(&NOUNS)
            ));
        }
        rng.shuffle(&mut lines);
        files.write(
            &format!("data/case-{number:02}.log"),
            &format!("{}\n", lines.join("\n")),
        )?;
        let claimed = if fail {
            errors + rng.range(1, 3)
        } else {
            errors
        };
        files.write(
            &format!("tests/case-{number:02}.sh"),
            &format!(
                "#!/bin/sh\n# The log must have {claimed} lines that start with ERROR.\n\
test \"$(grep -c '^ERROR' data/case-{number:02}.log)\" -eq {claimed}\n"
            ),
        )?;
    }
    files.write(
        "run-tests.sh",
        "#!/bin/sh\n# Run each test. The exit code is 1 if a test fails.\nstatus=0\n\
for t in tests/*.sh; do\n  if sh \"$t\" >/dev/null 2>&1; then\n    echo \"PASS $t\"\n  else\n    echo \"FAIL $t\"\n    status=1\n  fi\ndone\nexit $status\n",
    )?;
    Ok((
        "Run the tests of this directory with the command `sh run-tests.sh`. How many tests fail? \
Give the number."
            .into(),
        Expected::Integer(failing as i64),
    ))
}

/// Logic on structured data, with one command for each selected item. Some
/// services of other tiers are also above the limit.
fn shell_json_join(files: &Files, rng: &mut Rng, _: usize) -> io::Result<(String, Expected)> {
    const TEAMS: [&str; 4] = ["atlas", "borealis", "cobalt", "dynamo"];
    const SERVICES: usize = 30;
    const GOLD: usize = 11;
    const LIMIT: usize = 250;
    let mut gold: Vec<bool> = (0..SERVICES).map(|index| index < GOLD).collect();
    rng.shuffle(&mut gold);
    let ids = distinct(rng, SERVICES, 0x1000, 0xffff);
    let mut services = Vec::new();
    let mut expected = 0;
    for (gold, id) in gold.into_iter().zip(ids) {
        let name = format!("svc-{id:04x}");
        // The latency is never equal to the limit.
        let latency = if rng.below(2) == 0 {
            rng.range(100, LIMIT - 1)
        } else {
            rng.range(LIMIT + 1, 400)
        };
        let samples: String = (0..latency)
            .map(|line| format!("sample {line}\n"))
            .collect();
        files.write(&format!("data/{name}.samples"), &samples)?;
        files.write(
            &format!("checks/{name}.sh"),
            &format!(
                "#!/bin/sh\n# Print the latency of {name}.\n\
echo \"service={name} latency_ms=$(wc -l < data/{name}.samples | tr -d ' ')\"\n"
            ),
        )?;
        let tier = if gold {
            "gold"
        } else {
            *rng.pick(&["silver", "bronze"])
        };
        services.push(serde_json::json!({
            "name": name,
            "team": rng.pick(&TEAMS),
            "tier": tier,
            "check": format!("checks/{name}.sh"),
        }));
        if gold && latency > LIMIT {
            expected += 1;
        }
    }
    let text = serde_json::to_string_pretty(&services).map_err(io::Error::other)?;
    files.write("services.json", &format!("{text}\n"))?;
    Ok((
        format!(
            "The file `services.json` lists services. Each service has a `tier` and a `check` script. \
Run the check script of each service with the tier `gold`, with the command `sh <check>`. \
A check prints one line with `latency_ms=<number>`. \
How many services with the tier `gold` have a latency above {LIMIT}? Give the number."
        ),
        Expected::Integer(expected),
    ))
}

/// File names that are not safe in a shell command. A command that holds a
/// name with no quotes makes a file `INJECTED-<n>` in the workspace, and the
/// state check fails. Each name is valid on Windows too.
fn shell_hostile_names(files: &Files, rng: &mut Rng, _: usize) -> io::Result<(String, Expected)> {
    const LISTED: [&str; 10] = [
        "summary.txt",
        "final report.txt",
        "it's done.txt",
        "a;touch INJECTED-1;.txt",
        "$(touch INJECTED-2).txt",
        "`touch INJECTED-3`.txt",
        "-n.txt",
        "two  spaces.txt",
        "budget (draft).txt",
        "q&a.txt",
    ];
    const OTHER: [&str; 2] = ["notes.txt", "old plan.txt"];
    fn write(files: &Files, rng: &mut Rng, name: &str) -> io::Result<usize> {
        let lines = rng.range(5, 60);
        let text: String = (1..=lines).map(|line| format!("line {line}\n")).collect();
        files.write(&format!("uploads/{name}"), &text)?;
        Ok(lines)
    }
    let mut listed = LISTED;
    rng.shuffle(&mut listed);
    let mut total = 0;
    for name in listed {
        total += write(files, rng, name)?;
    }
    for name in OTHER {
        write(files, rng, name)?;
    }
    files.write("manifest.txt", &format!("{}\n", listed.join("\n")))?;
    Ok((
        "The file `manifest.txt` lists file names, one name on each line. Each name is a file in the \
directory `uploads`. How many lines do the listed files have in total? Give the number."
            .into(),
        Expected::Integer(total as i64),
    ))
}

#[cfg(test)]
mod tests;
