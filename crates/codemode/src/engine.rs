//! The interface between `exec` and a script engine.
//!
//! `exec` knows only these types. A second engine, for example an
//! embedded Python, implements [`ScriptEngine`] and replaces the first one.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use sawyer_tools::truncate::{DEFAULT_MAX_BYTES, DEFAULT_MAX_LINES};
use serde_json::Value;

/// One tool that a script can call.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    /// The JSON Schema of the tool arguments.
    pub parameters: Value,
}

/// One configured MCP server, with its tools that a script can call.
#[derive(Clone, Debug, PartialEq)]
pub struct ServerSpec {
    /// The name of the server in the configuration.
    pub name: String,
    pub tools: Vec<ToolSpec>,
}

/// The declarations of the tools of the MCP servers, within a size limit:
/// see [`ScriptEngine::server_declarations`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ServerDeclarations {
    /// The text for the tool description. It is empty if no server is in
    /// it.
    pub text: String,
    /// False: the text has no description of a property.
    pub property_docs: bool,
    /// The servers in the text, in the order of the configuration.
    pub servers: Vec<String>,
    /// The servers that are not in the text, because the size limit has no
    /// room for them. A script cannot call a tool of such a server.
    pub left_out: Vec<String>,
}

impl ServerDeclarations {
    /// Each server is in the script API, and the text is empty. This is the
    /// result of an engine with no declarations, for example an engine of a
    /// test.
    pub fn with_no_text(servers: &[ServerSpec]) -> Self {
        Self {
            servers: servers.iter().map(|server| server.name.clone()).collect(),
            ..Self::default()
        }
    }
}

/// The functions that a script has: the script API.
///
/// The name of a tool is its name in the run. A tool of an MCP server has
/// no server name in its name, and each name is in the run one time.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScriptApi {
    /// The tools of the global `tools` object.
    pub tools: Vec<String>,
    /// The tools of the global `mcp` object: each MCP server with the names
    /// of its tools. Each server is in the list one time.
    pub servers: Vec<(String, Vec<String>)>,
}

impl ScriptApi {
    /// The names of the tools: the tools of `tools`, then the tools of each
    /// server.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        let servers = self.servers.iter().flat_map(|(_, tools)| tools);
        self.tools.iter().chain(servers).map(String::as_str)
    }

    /// The script can call the tool with this name.
    pub fn has(&self, name: &str) -> bool {
        self.names().any(|tool| tool == name)
    }
}

/// The limits for one script. The engine enforces the first three. The
/// `exec` tool enforces the others. It also reads the clock of a script
/// that returned: a script at its time limit has no result.
///
/// A settings file can set each limit: see [`Limits::from_settings`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// The maximum run time of the script, tool calls included. The time in
    /// which the script only waits for a decision is not included. See
    /// [`ScriptClock`].
    pub timeout: Duration,
    /// The maximum heap size of the script.
    pub memory_bytes: usize,
    /// The maximum number of tool calls.
    pub max_tool_calls: usize,
    /// The maximum number of tool calls of one script that run at the same
    /// time. A call that waits for a decision is one of them, so a host
    /// gets at most this number of questions at the same time.
    pub parallel_calls: usize,
    /// The maximum size of the output that the model gets.
    pub output_bytes: usize,
    /// The maximum number of lines of the output that the model gets.
    pub output_lines: usize,
    /// The maximum size of the declarations of the MCP tools in the tool
    /// description. 0: a script has no MCP tool. This limit is for the
    /// script API of each script, and it is not a limit of one script run.
    pub mcp_api_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(60),
            memory_bytes: 64 * 1024 * 1024,
            max_tool_calls: 200,
            parallel_calls: 8,
            output_bytes: DEFAULT_MAX_BYTES,
            output_lines: DEFAULT_MAX_LINES,
            mcp_api_bytes: 12 * 1024,
        }
    }
}

/// The clock for the time limit of one script. It starts when it is made.
///
/// The clock counts the time in which the script runs code or a tool of the
/// script runs. It stops only while the script only waits: a call waits for
/// a decision, for example for the answer of a person, the script runs no
/// code, and no tool of the script runs. A script that runs code or a tool
/// during such a wait uses its time: the clock counts that time.
#[derive(Clone, Debug)]
pub struct ScriptClock {
    state: Arc<Mutex<ClockState>>,
}

#[derive(Debug)]
struct ClockState {
    /// The counted time before `since`.
    counted: Duration,
    /// The time of the last change of `waits`, `tools`, or `running`.
    since: Instant,
    /// The number of calls that wait for a decision.
    waits: usize,
    /// The number of tools of the script that run.
    tools: usize,
    /// The script thread runs script code.
    running: bool,
}

impl ClockState {
    fn counts(&self) -> bool {
        self.waits == 0 || self.running || self.tools > 0
    }

    /// Count the time up to now. Call this before each change of state.
    fn settle(&mut self) {
        let now = Instant::now();
        if self.counts() {
            self.counted += now.saturating_duration_since(self.since);
        }
        self.since = now;
    }
}

impl Default for ScriptClock {
    fn default() -> Self {
        Self {
            state: Arc::new(Mutex::new(ClockState {
                counted: Duration::ZERO,
                since: Instant::now(),
                waits: 0,
                tools: 0,
                running: false,
            })),
        }
    }
}

impl ScriptClock {
    /// The time that the script used.
    pub fn elapsed(&self) -> Duration {
        let state = self.lock();
        if state.counts() {
            state.counted + state.since.elapsed()
        } else {
            state.counted
        }
    }

    /// Start a wait for a decision. The wait ends when the guard drops.
    pub fn wait_for_decision(&self) -> DecisionWait<'_> {
        let mut state = self.lock();
        state.settle();
        state.waits += 1;
        DecisionWait(self)
    }

    /// The time `time` passes now, with no real wait. The clock counts it
    /// only if it counts at this moment: see [`ScriptClock`]. A test uses
    /// this to bring a script to its time limit.
    pub fn advance(&self, time: Duration) {
        let mut state = self.lock();
        state.settle();
        if state.counts() {
            state.counted += time;
        }
    }

    /// Mark the time in which a tool of the script runs. The run ends when
    /// the guard drops.
    pub fn run_tool(&self) -> ToolRun<'_> {
        let mut state = self.lock();
        state.settle();
        state.tools += 1;
        ToolRun(self)
    }

    /// Mark the time in which the engine runs script code. The engine holds
    /// the guard for that time.
    pub fn run_script(&self) -> ScriptRun<'_> {
        let mut state = self.lock();
        state.settle();
        state.running = true;
        ScriptRun(self)
    }

    fn lock(&self) -> MutexGuard<'_, ClockState> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }
}

/// A call waits for a decision. See [`ScriptClock::wait_for_decision`].
pub struct DecisionWait<'a>(&'a ScriptClock);

impl Drop for DecisionWait<'_> {
    fn drop(&mut self) {
        let mut state = self.0.lock();
        state.settle();
        state.waits -= 1;
    }
}

/// A tool of the script runs. See [`ScriptClock::run_tool`].
pub struct ToolRun<'a>(&'a ScriptClock);

impl Drop for ToolRun<'_> {
    fn drop(&mut self) {
        let mut state = self.0.lock();
        state.settle();
        state.tools -= 1;
    }
}

/// The engine runs script code. See [`ScriptClock::run_script`].
pub struct ScriptRun<'a>(&'a ScriptClock);

impl Drop for ScriptRun<'_> {
    fn drop(&mut self) {
        let mut state = self.0.lock();
        state.settle();
        state.running = false;
    }
}

/// The error text of a script after the cancellation of the run: for a call
/// that starts after it, and for the script that it stops.
pub(crate) const CANCELLED: &str = "the script was cancelled";

/// The error text of a call of a script at its time limit. The call does
/// not start.
pub(crate) const TIME_LIMIT_REACHED: &str = "the time limit was reached";

/// One tool call of a script.
pub struct ScriptCall<'a> {
    /// The number of the call in its script. The first call has number 1.
    pub number: usize,
    /// The name of the tool.
    pub name: &'a str,
    /// The arguments: one JSON object.
    pub args: Value,
    /// The clock of the script. A host that waits for a decision holds
    /// [`ScriptClock::wait_for_decision`] during the wait, and it holds
    /// [`ScriptClock::run_tool`] while the tool of the call runs.
    pub clock: &'a ScriptClock,
}

/// The host side of a script. It runs the tool calls of the script.
#[async_trait]
pub trait ScriptHost: Send + Sync {
    /// Decide if `call` can run, and run it. Return the text output, or the
    /// error message. The script gets the error as an exception.
    async fn call(&self, call: ScriptCall<'_>) -> Result<String, String>;
}

/// The result of a script that ran to its end.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScriptOutput {
    /// The value of the last expression as text. `None` if it is `undefined`.
    pub value: Option<String>,
    /// The console output, one entry on each line.
    pub console: String,
}

/// The reason a script did not run to its end.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    /// The script has a syntax error, or it threw an exception.
    Exception {
        message: String,
        /// The 1-based position in the script, if the engine knows it.
        line: Option<u32>,
        column: Option<u32>,
    },
    TimeLimit,
    MemoryLimit,
    CallLimit,
    /// The engine itself failed.
    Engine(String),
}

/// A failed script, with the console output from before the failure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScriptError {
    pub failure: Failure,
    pub console: String,
}

/// A sandbox that runs one script at a time in a new, empty state.
#[async_trait]
pub trait ScriptEngine: Send + Sync {
    /// The language name for the tool description, for example `JavaScript`.
    fn language(&self) -> &'static str;

    /// The typed declarations of the script API, in the engine's language.
    /// The text is a Markdown code block, because the tool description
    /// shows it as it is.
    fn declarations(&self, tools: &[ToolSpec]) -> String;

    /// The typed declarations of the tools of the MCP servers, in the
    /// engine's language, in at most `max_bytes` bytes. The text is a
    /// Markdown code block. A script reaches a tool of a server through the
    /// server name.
    ///
    /// The text has one of two levels of detail: with the description of
    /// each property, or with the types only. If the types are also above
    /// the limit, whole servers stay out, and the result names them.
    fn server_declarations(&self, servers: &[ServerSpec], max_bytes: usize) -> ServerDeclarations;

    /// An example script for the tool description, as a Markdown code block.
    /// `None` if the example needs a tool that is not in `tools`.
    fn example(&self, tools: &[ToolSpec]) -> Option<String>;

    /// Run `source`. The script can call only the tools in `api`, and each
    /// call goes to `host`.
    ///
    /// `clock` is the clock of the script. The caller made it for this
    /// script. The engine enforces the time limit with it, and it gives it
    /// to each call of the script ([`ScriptCall::clock`]). The caller reads
    /// it after the result: a script that returns at its time limit has no
    /// result.
    ///
    /// To cancel the script, drop the returned future. The engine then stops
    /// the script and drops the tool calls that are not complete.
    async fn run(
        &self,
        source: &str,
        api: &ScriptApi,
        limits: Limits,
        clock: ScriptClock,
        host: Arc<dyn ScriptHost>,
    ) -> Result<ScriptOutput, ScriptError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    const NAP: Duration = Duration::from_millis(30);

    /// Sleep, and return the time that the sleep took.
    fn nap() -> Duration {
        let start = Instant::now();
        std::thread::sleep(NAP);
        start.elapsed()
    }

    // The tests compare the clock with measured times, so a slow machine
    // does not change their results.

    #[test]
    fn the_clock_does_not_count_a_wait_for_a_decision() {
        let wall = Instant::now();
        let clock = ScriptClock::default();
        nap();
        assert!(clock.elapsed() >= NAP);
        let waited = {
            // Two waits at the same time are one pause.
            let first = clock.wait_for_decision();
            let _second = clock.wait_for_decision();
            let before = nap();
            drop(first);
            before + nap()
        };
        nap();
        let counted = clock.elapsed();
        assert!(counted >= 2 * NAP, "{counted:?}");
        assert!(counted <= wall.elapsed() - waited, "{counted:?}");
    }

    #[test]
    fn time_that_a_test_adds_counts_only_while_the_clock_counts() {
        const ADDED: Duration = Duration::from_secs(3600);
        let clock = ScriptClock::default();
        {
            let _wait = clock.wait_for_decision();
            clock.advance(ADDED);
            assert!(clock.elapsed() < ADDED);
            // A tool of the script runs beside the wait.
            let _tool = clock.run_tool();
            clock.advance(ADDED);
        }
        clock.advance(ADDED);
        let counted = clock.elapsed();
        assert!(counted >= 2 * ADDED, "{counted:?}");
        assert!(counted < 3 * ADDED, "{counted:?}");
    }

    #[test]
    fn the_clock_counts_script_code_that_runs_during_a_wait() {
        let wall = Instant::now();
        let clock = ScriptClock::default();
        let _wait = clock.wait_for_decision();
        let mut idle = nap();
        {
            let _run = clock.run_script();
            nap();
        }
        idle += nap();
        let counted = clock.elapsed();
        assert!(counted >= NAP, "{counted:?}");
        assert!(counted <= wall.elapsed() - idle, "{counted:?}");
    }

    #[test]
    fn the_clock_counts_a_tool_that_runs_during_a_wait() {
        let wall = Instant::now();
        let clock = ScriptClock::default();
        let _wait = clock.wait_for_decision();
        let mut idle = nap();
        {
            // Two tools at the same time are one run.
            let first = clock.run_tool();
            let _second = clock.run_tool();
            nap();
            drop(first);
            nap();
        }
        idle += nap();
        let counted = clock.elapsed();
        assert!(counted >= 2 * NAP, "{counted:?}");
        assert!(counted <= wall.elapsed() - idle, "{counted:?}");
    }
}
