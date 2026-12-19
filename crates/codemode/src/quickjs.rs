//! The JavaScript engine: QuickJS through `rquickjs`.
//!
//! Each script gets a new runtime on its own thread. The runtime is not
//! `Send`, and a script that uses the CPU must not block an async worker.
//! Tool calls go from the script thread to the caller through a channel, and
//! the caller runs them in its own task.
//!
//! Four mechanisms stop a script:
//! - The interrupt handler stops code that runs. It checks the stop flag and
//!   the clock of the time limit.
//! - The cancel channel stops a script that waits for a host call.
//! - The script thread detects a deadlock when no job or host call can
//!   settle the promise that the script awaits.
//! - The watchdog timer of the caller returns control if the script thread
//!   does not answer.
//!
//! The time limit uses a [`ScriptClock`]. It does not count the time in
//! which the script only waits for a decision. A script at its time limit
//! makes no tool call: see `Calls::begin`.

use std::cell::{Cell, RefCell};
use std::future::{poll_fn, Future};
use std::pin::pin;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use async_trait::async_trait;
use futures::channel::{mpsc, oneshot};
use futures::stream::FuturesUnordered;
use futures::task::{waker_ref, ArcWake, AtomicWaker};
use futures::{FutureExt, StreamExt};
use rquickjs::context::EvalOptions;
use rquickjs::convert::Coerced;
use rquickjs::promise::MaybePromise;
use rquickjs::{
    AsyncContext, AsyncRuntime, CatchResultExt, CaughtError, Ctx, Exception, Function, JobError,
    Object, Promise, Value,
};
use serde_json::Value as Json;

use crate::declarations::{mcp_declarations, typescript_declarations};
use crate::engine::{
    Failure, Limits, ScriptApi, ScriptCall, ScriptClock, ScriptEngine, ScriptError, ScriptHost,
    ScriptOutput, ServerDeclarations, ServerSpec, ToolSpec, CANCELLED, TIME_LIMIT_REACHED,
};

/// The file name of the script in stack traces.
const SCRIPT_NAME: &str = "script.js";
const PRELUDE: &str = include_str!("prelude.js");
const EXAMPLE: &str = include_str!("../prompts/exec-example.md");
/// The engine checks the native stack against this limit.
const MAX_STACK_BYTES: usize = 1024 * 1024;
/// The stack of the script thread. It is larger than [`MAX_STACK_BYTES`]
/// because the engine's own frames use the same stack.
const THREAD_STACK_BYTES: usize = 4 * 1024 * 1024;
/// The console buffer is outside the script heap, so it has its own limit.
const MAX_CONSOLE_BYTES: usize = 256 * 1024;
/// The time the script thread has to report its own time limit.
const WATCHDOG_GRACE: Duration = Duration::from_millis(500);
/// The shortest sleep of the watchdog. While a call waits for a decision,
/// the clock stops, and the watchdog looks at the clock again after this
/// time.
const WATCHDOG_STEP: Duration = Duration::from_millis(100);

/// The name of the global function of the prelude that gives the text of a
/// value. A script cannot replace it.
const SHOW: &str = "__sawyerShow";
/// The indentation of the result of a script.
const RESULT_INDENT: u32 = 2;

/// The name of the exceptions that QuickJS itself throws for a limit.
const INTERNAL_ERROR: &str = "InternalError";
/// The message of the exception that QuickJS throws at the memory limit.
const OUT_OF_MEMORY: &str = "out of memory";
/// The full message of the exception that the interrupt handler causes.
const INTERRUPTED: &str = "InternalError: interrupted";

/// Runs JavaScript in an embedded QuickJS sandbox.
///
/// The sandbox has the ECMAScript built-ins only. It has no file system,
/// network, timer, or module loader.
#[derive(Clone, Copy, Debug, Default)]
pub struct QuickJsEngine;

#[async_trait]
impl ScriptEngine for QuickJsEngine {
    fn language(&self) -> &'static str {
        "JavaScript"
    }

    fn declarations(&self, tools: &[ToolSpec]) -> String {
        fenced(&typescript_declarations(tools))
    }

    fn server_declarations(&self, servers: &[ServerSpec], max_bytes: usize) -> ServerDeclarations {
        // The limit is for the text that the model reads, with its fence.
        let room = max_bytes.saturating_sub(fenced("").len());
        let mut declarations = mcp_declarations(servers, room);
        if !declarations.text.is_empty() {
            declarations.text = fenced(&declarations.text);
        }
        declarations
    }

    fn example(&self, tools: &[ToolSpec]) -> Option<String> {
        // The example script calls these two tools.
        let has = |name: &str| tools.iter().any(|tool| tool.name == name);
        (has("find") && has("read")).then(|| EXAMPLE.trim_end().to_string())
    }

    async fn run(
        &self,
        source: &str,
        api: &ScriptApi,
        limits: Limits,
        clock: ScriptClock,
        host: Arc<dyn ScriptHost>,
    ) -> Result<ScriptOutput, ScriptError> {
        let shared = Arc::new(Shared {
            clock,
            ..Shared::default()
        });
        let (requests, mut incoming) = mpsc::unbounded();
        let (done, finished) = oneshot::channel();
        let (cancel, cancelled) = oneshot::channel::<()>();
        // The guard stops the script when this future completes or drops.
        let _stop = StopOnDrop {
            shared: shared.clone(),
            _cancel: cancel,
        };
        let job = Job {
            source: source.to_owned(),
            api: api.clone(),
            limits,
            shared: shared.clone(),
            requests,
            cancelled,
        };
        let spawned = std::thread::Builder::new()
            .name("sawyer-script".into())
            .stack_size(THREAD_STACK_BYTES)
            .spawn(move || {
                let _ = done.send(run_on_thread(job));
            });
        if let Err(error) = spawned {
            return Err(ScriptError {
                failure: Failure::Engine(format!("cannot start the script thread: {error}")),
                console: String::new(),
            });
        }

        let clock = shared.clock.clone();
        let patience = limits.timeout + WATCHDOG_GRACE;
        let watchdog = tokio::time::sleep(patience);
        tokio::pin!(watchdog);
        let mut finished = finished.fuse();
        let mut calls = FuturesUnordered::new();
        let outcome = loop {
            tokio::select! {
                biased;
                result = &mut finished => {
                    break result.unwrap_or_else(|_| {
                        Err(Failure::Engine("the script thread stopped without a result".into()))
                    });
                }
                Some(request) = incoming.next() => {
                    calls.push(serve(host.clone(), request, &clock));
                }
                Some(()) = calls.next() => {}
                () = &mut watchdog => {
                    // The clock stops while a call waits for a decision, so
                    // the timer can end before the script used its time.
                    let left = patience.saturating_sub(clock.elapsed());
                    if left.is_zero() {
                        break Err(Failure::TimeLimit);
                    }
                    watchdog
                        .as_mut()
                        .reset(tokio::time::Instant::now() + left.max(WATCHDOG_STEP));
                }
            }
        };
        let console = shared.console();
        match outcome {
            Ok(value) => Ok(ScriptOutput { value, console }),
            Err(failure) => Err(ScriptError { failure, console }),
        }
    }
}

/// A declaration as a Markdown code block.
fn fenced(declaration: &str) -> String {
    format!("```ts\n{declaration}\n```")
}

/// One tool call from the script thread to the caller.
struct HostRequest {
    /// The number of the call in its script. The first call has number 1.
    number: usize,
    name: String,
    args: Json,
    reply: oneshot::Sender<Result<String, String>>,
}

async fn serve(host: Arc<dyn ScriptHost>, request: HostRequest, clock: &ScriptClock) {
    let call = ScriptCall {
        number: request.number,
        name: &request.name,
        args: request.args,
        clock,
    };
    let result = host.call(call).await;
    let _ = request.reply.send(result);
}

/// State that the caller and the script thread share.
#[derive(Default)]
struct Shared {
    stop: AtomicBool,
    console: Mutex<Console>,
    /// The clock of the time limit. The caller of the engine made it.
    clock: ScriptClock,
}

impl Shared {
    fn console(&self) -> String {
        let console = self.console.lock().unwrap_or_else(|p| p.into_inner());
        let mut text = console.text.clone();
        if console.dropped {
            text.push_str("\n[The console output limit was reached. Later output was dropped.]");
        }
        text
    }

    fn log(&self, line: &str) {
        let mut console = self.console.lock().unwrap_or_else(|p| p.into_inner());
        if console.dropped {
            return;
        }
        let separator = usize::from(!console.text.is_empty());
        if console.text.len() + separator + line.len() > MAX_CONSOLE_BYTES {
            console.dropped = true;
            return;
        }
        if separator == 1 {
            console.text.push('\n');
        }
        console.text.push_str(line);
    }
}

#[derive(Default)]
struct Console {
    text: String,
    dropped: bool,
}

struct StopOnDrop {
    shared: Arc<Shared>,
    /// The script thread sees the drop of this sender.
    _cancel: oneshot::Sender<()>,
}

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
    }
}

/// All that the script thread needs. Every field is `Send`.
struct Job {
    source: String,
    api: ScriptApi,
    limits: Limits,
    shared: Arc<Shared>,
    requests: mpsc::UnboundedSender<HostRequest>,
    cancelled: oneshot::Receiver<()>,
}

/// The tool call state of one script. It stays on the script thread.
struct Calls {
    api: ScriptApi,
    max: usize,
    count: Cell<usize>,
    requests: mpsc::UnboundedSender<HostRequest>,
    /// The clock and the time limit of the script.
    clock: ScriptClock,
    timeout: Duration,
    /// The script made more calls than the limit. The script cannot catch
    /// this failure: the interrupt handler stops it.
    limit_hit: Cell<bool>,
    /// The script made a call at its time limit. The interrupt handler runs
    /// only at some points of the script code, so a short piece of code can
    /// reach a call after the limit. The script cannot catch this failure.
    time_hit: Cell<bool>,
    /// Wakes the script thread if the script waits when a limit is hit.
    limit_seen: RefCell<Option<oneshot::Sender<()>>>,
}

impl Calls {
    /// Send one call to the caller. Return the channel for its result.
    fn begin(
        &self,
        name: String,
        args: &str,
    ) -> Result<oneshot::Receiver<Result<String, String>>, String> {
        if !self.api.has(&name) {
            return Err(format!("unknown tool `{name}`"));
        }
        let args: Json =
            serde_json::from_str(args).map_err(|e| format!("invalid arguments: {e}"))?;
        if !args.is_object() {
            return Err("the arguments must be one object".into());
        }
        // A script at its time limit makes no call. Its next step is its
        // end.
        if self.clock.elapsed() >= self.timeout {
            self.time_hit.set(true);
            self.wake();
            return Err(TIME_LIMIT_REACHED.into());
        }
        if self.count.get() >= self.max {
            self.limit_hit.set(true);
            self.wake();
            return Err("the tool call limit was reached".into());
        }
        let number = self.count.get() + 1;
        self.count.set(number);
        let (reply, result) = oneshot::channel();
        self.requests
            .unbounded_send(HostRequest {
                number,
                name,
                args,
                reply,
            })
            .map_err(|_| CANCELLED.to_string())?;
        Ok(result)
    }

    /// Wake the script thread: a limit stopped the script.
    fn wake(&self) {
        if let Some(seen) = self.limit_seen.borrow_mut().take() {
            let _ = seen.send(());
        }
    }

    /// The limit that stopped the script at a call, if one did. The first
    /// one is the cause: after it, the script makes no call.
    fn limit(&self) -> Option<Failure> {
        if self.limit_hit.get() {
            Some(Failure::CallLimit)
        } else if self.time_hit.get() {
            Some(Failure::TimeLimit)
        } else {
            None
        }
    }
}

/// Forward each wake to the executor. A wake takes the registered waker,
/// so the script thread can tell if the script requested another poll.
#[derive(Default)]
struct ScriptWake {
    parent: AtomicWaker,
}

impl ArcWake for ScriptWake {
    fn wake_by_ref(arc_self: &Arc<Self>) {
        arc_self.parent.wake();
    }
}

fn run_on_thread(job: Job) -> Result<Option<String>, Failure> {
    let Job {
        source,
        api,
        limits,
        shared,
        requests,
        cancelled,
    } = job;
    futures::executor::block_on(async move {
        let engine = |error: rquickjs::Error| Failure::Engine(error.to_string());
        let (limit_seen, limit_wake) = oneshot::channel();
        let calls = Rc::new(Calls {
            api,
            max: limits.max_tool_calls,
            count: Cell::new(0),
            requests,
            clock: shared.clock.clone(),
            timeout: limits.timeout,
            limit_hit: Cell::new(false),
            time_hit: Cell::new(false),
            limit_seen: RefCell::new(Some(limit_seen)),
        });

        let runtime = AsyncRuntime::new().map_err(engine)?;
        runtime.set_memory_limit(limits.memory_bytes).await;
        runtime.set_max_stack_size(MAX_STACK_BYTES).await;
        let stop = shared.clone();
        let seen = calls.clone();
        runtime
            .set_interrupt_handler(Some(Box::new(move || {
                stop.stop.load(Ordering::SeqCst)
                    || seen.limit().is_some()
                    || stop.clock.elapsed() >= limits.timeout
            })))
            .await;
        let context = AsyncContext::full(&runtime).await.map_err(engine)?;

        let console = shared.clone();
        let state = calls.clone();
        let script =
            context.async_with(async move |ctx| evaluate(ctx, &source, state, console).await);
        let mut script = pin!(script);
        let wake = Arc::new(ScriptWake::default());
        let waker = waker_ref(&wake);
        let mut script = poll_fn(|cx| {
            // The clock counts each poll, also while a call waits for a decision.
            let _run = shared.clock.run_script();
            wake.parent.register(cx.waker());
            let result = script.as_mut().poll(&mut Context::from_waker(&waker));
            if result.is_ready() {
                return result;
            }
            if shared.clock.elapsed() >= limits.timeout {
                return Poll::Ready(Ok(Err(Failure::TimeLimit)));
            }
            // Check only after async_with releases the runtime lock. In
            // rquickjs, is_job_pending includes the futures that ctx.spawn
            // runs for native and MCP calls. Keep the waker for those calls.
            if runtime.is_job_pending().now_or_never() != Some(false) {
                return Poll::Pending;
            }
            // A custom `then` can settle the promise and wake the script
            // during the poll. In that case, let the executor poll it again.
            if wake.parent.take().is_none() {
                return Poll::Pending;
            }
            Poll::Ready(Ok(Err(Failure::Exception {
                message: "Deadlock: the script awaits a promise that cannot settle. \
                          No job or host call is pending."
                    .into(),
                line: None,
                column: None,
            })))
        })
        .fuse();
        let mut cancelled = cancelled.fuse();
        let mut limit_wake = limit_wake.fuse();
        let outcome = futures::select! {
            result = script => match result {
                Ok(result) => result,
                // An exception that the script cannot catch, for example an
                // interrupt inside a promise job, ends the job queue.
                Err(error) => Err(context.with(|ctx| job_failure(&ctx, &error)).await),
            },
            // A limit stopped the script at a call. `classify` reports it.
            _ = limit_wake => Ok(None),
            _ = cancelled => Err(Failure::Engine(CANCELLED.into())),
        };
        classify(outcome, shared.stop.load(Ordering::SeqCst), calls.limit())
    })
}

/// Report the real cause of a stopped script.
///
/// The interrupt handler stops a script for a cancellation, for the call
/// limit, or for the deadline. The script then fails with the same interrupt
/// exception in each case. An exception that is not the interrupt stays as
/// it is, also after the deadline. `limit` is the result of `Calls::limit`.
fn classify(
    outcome: Result<Option<String>, Failure>,
    stopped: bool,
    limit: Option<Failure>,
) -> Result<Option<String>, Failure> {
    if stopped {
        return Err(Failure::Engine(CANCELLED.into()));
    }
    // A script that made a call at a limit fails even if it completed,
    // because it possibly ignored the calls that did not run.
    if let Some(limit) = limit {
        return Err(limit);
    }
    match outcome {
        Err(Failure::Exception { message, .. }) if message == INTERRUPTED => {
            Err(Failure::TimeLimit)
        }
        other => other,
    }
}

async fn evaluate<'js>(
    ctx: Ctx<'js>,
    source: &str,
    calls: Rc<Calls>,
    shared: Arc<Shared>,
) -> Result<Option<String>, Failure> {
    install(&ctx, calls, shared)
        .catch(&ctx)
        .map_err(|error| Failure::Engine(format!("cannot install the script API: {error}")))?;
    let mut options = EvalOptions::default();
    // Async evaluation supports a top-level `await`. The result is a promise
    // of an object that holds the value of the last expression.
    options.promise = true;
    options.strict = false;
    options.filename = Some(SCRIPT_NAME.into());
    let result: rquickjs::Result<Value<'js>> = async {
        let promise: Promise = ctx.eval_with_options(source, options)?;
        let holder: Object = promise.into_future().await?;
        let value: Value = holder.get("value")?;
        // A script can end with a promise, for example `Promise.all([...])`.
        MaybePromise::from_value(value).into_future().await
    }
    .await;
    match result.catch(&ctx) {
        Ok(value) => render(&ctx, value),
        Err(error) => Err(failure(&ctx, error)),
    }
}

/// Define `tools`, `mcp`, and `console` in the new context.
fn install<'js>(ctx: &Ctx<'js>, calls: Rc<Calls>, shared: Arc<Shared>) -> rquickjs::Result<()> {
    let names = calls.api.tools.clone();
    // The servers go to the prelude as JSON text: an array of pairs of a
    // server name and the names of its tools.
    let servers = serde_json::to_string(&calls.api.servers)
        .map_err(|error| Exception::throw_message(ctx, &error.to_string()))?;
    let call = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, name: String, args: String| -> rquickjs::Result<Promise<'js>> {
            // `Promise::wrap_future` prints to stdout if it cannot settle the
            // promise. Stdout belongs to the CLI output, so settle it here.
            // Allocate first so each request has a future in the runtime.
            let (promise, resolve, reject) = ctx.promise()?;
            let pending = calls.begin(name, &args);
            let scope = ctx.clone();
            ctx.spawn(async move {
                let reply = match pending {
                    Ok(result) => result
                        .await
                        .unwrap_or_else(|_| Err("the tool call was cancelled".into())),
                    Err(message) => Err(message),
                };
                let settled = match reply {
                    Ok(text) => resolve.call::<_, ()>((text,)),
                    Err(message) => match Exception::from_message(scope.clone(), &message) {
                        Ok(error) => reject.call::<_, ()>((error,)),
                        Err(_) => reject.call::<_, ()>((message,)),
                    },
                };
                // A failure here means that the engine stops the script.
                if settled.is_err() {
                    let _ = scope.catch();
                }
            });
            Ok(promise)
        },
    )?;
    let log = Function::new(ctx.clone(), move |line: String| shared.log(&line))?;
    let mut options = EvalOptions::default();
    options.filename = Some("sawyer-prelude.js".into());
    let setup: Function = ctx.eval_with_options(PRELUDE, options)?;
    setup.call::<_, ()>((call, log, names, servers))
}

/// The text of the last value. `undefined` gives no text.
///
/// The function `show` of the prelude gives the text. It is also the text
/// of a value in the console output, so an `Error`, a `Map`, and a `Set`
/// have the same form in the two places.
///
/// `show` runs script code, for example a `toJSON` function, and it uses
/// the heap of the script. Thus a limit can stop it. That stop is the
/// failure of the script, and it is not a value with no JSON form.
fn render<'js>(ctx: &Ctx<'js>, value: Value<'js>) -> Result<Option<String>, Failure> {
    if value.is_undefined() {
        return Ok(None);
    }
    if let Some(text) = value.as_string() {
        return Ok(text.to_string().ok());
    }
    let shown: rquickjs::Result<Option<String>> = ctx
        .globals()
        .get::<_, Function>(SHOW)
        .and_then(|show| show.call((value.clone(), RESULT_INDENT)));
    match shown.catch(ctx) {
        Ok(Some(text)) => Ok(Some(text)),
        // A function or a symbol has no JSON form.
        Ok(None) => Ok(coerce(ctx, value)),
        Err(error) if is_stop(&error) => Err(failure(ctx, error)),
        // A cycle or a BigInt throws. `catch` removed the exception from
        // the context.
        Err(_) => Ok(coerce(ctx, value)),
    }
}

/// A limit of the engine made this error: the memory limit, or the
/// interrupt handler. `failure` and `classify` give its cause.
fn is_stop(error: &CaughtError<'_>) -> bool {
    match error {
        CaughtError::Exception(exception) => {
            let (name, message) = name_and_message(exception);
            (name == INTERNAL_ERROR && message == OUT_OF_MEMORY)
                || format!("{name}: {message}") == INTERRUPTED
        }
        // See `failure`: the memory limit with no error object.
        CaughtError::Value(value) => value.is_null(),
        CaughtError::Error(_) => false,
    }
}

/// The name and the message of an exception.
fn name_and_message(exception: &Exception<'_>) -> (String, String) {
    let message = exception.message().unwrap_or_default();
    let name = exception
        .as_object()
        .get::<_, Option<Coerced<String>>>("name")
        .ok()
        .flatten()
        .map_or_else(|| "Error".to_string(), |name| name.0);
    (name, message)
}

fn coerce<'js>(ctx: &Ctx<'js>, value: Value<'js>) -> Option<String> {
    match value.get::<Coerced<String>>() {
        Ok(text) => Some(text.0),
        Err(_) => {
            let _ = ctx.catch();
            Some(format!("[{}]", value.type_name()))
        }
    }
}

fn failure<'js>(ctx: &Ctx<'js>, error: CaughtError<'js>) -> Failure {
    match error {
        CaughtError::Exception(exception) => {
            let (name, message) = name_and_message(&exception);
            if name == INTERNAL_ERROR && message == OUT_OF_MEMORY {
                return Failure::MemoryLimit;
            }
            let (line, column) = exception
                .stack()
                .as_deref()
                .and_then(script_position)
                .map_or((None, None), |(line, column)| (Some(line), Some(column)));
            Failure::Exception {
                message: format!("{name}: {message}"),
                line,
                column,
            }
        }
        // At the memory limit, QuickJS throws `null` if it cannot allocate
        // the error object (`JS_ThrowError` in quickjs.c).
        CaughtError::Value(value) if value.is_null() => Failure::MemoryLimit,
        CaughtError::Value(value) => match render(ctx, value) {
            Ok(text) => Failure::Exception {
                message: format!(
                    "uncaught value: {}",
                    text.unwrap_or_else(|| "undefined".into())
                ),
                line: None,
                column: None,
            },
            // A limit stopped the script while the engine made the text.
            Err(stop) => stop,
        },
        CaughtError::Error(error) => Failure::Engine(error.to_string()),
    }
}

/// The failure for an exception that ended the job queue.
fn job_failure<'js>(ctx: &Ctx<'js>, error: &JobError) -> Failure {
    match error.into_value(ctx) {
        Ok(value) => {
            let exception = value
                .as_object()
                .and_then(|object| Exception::from_object(object.clone()));
            failure(
                ctx,
                match exception {
                    Some(exception) => CaughtError::Exception(exception),
                    None => CaughtError::Value(value),
                },
            )
        }
        Err(_) => Failure::Exception {
            message: error.to_string(),
            line: None,
            column: None,
        },
    }
}

/// The position of the first script frame in a QuickJS stack trace. A frame
/// looks like `at name (script.js:3:11)` or `at script.js:3:11`.
fn script_position(stack: &str) -> Option<(u32, u32)> {
    let marker = format!("{SCRIPT_NAME}:");
    let start = stack.find(&marker)? + marker.len();
    let mut numbers = stack[start..]
        .split(|c: char| !c.is_ascii_digit())
        .take(2)
        .map(str::parse::<u32>);
    Some((numbers.next()?.ok()?, numbers.next()?.ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_position_comes_from_the_first_script_frame() {
        assert_eq!(
            script_position("    at <eval> (script.js:3:11)\n"),
            Some((3, 11))
        );
        assert_eq!(script_position("    at script.js:1:17\n"), Some((1, 17)));
        assert_eq!(
            script_position(
                "    at <anonymous> (sawyer-prelude.js:27:20)\n    at f (script.js:12:5)\n    at <eval> (script.js:20:1)\n"
            ),
            Some((12, 5))
        );
        assert_eq!(script_position(""), None);
        assert_eq!(script_position("    at <anonymous> (native)\n"), None);
    }

    #[tokio::test]
    async fn a_late_reply_gives_the_time_limit_before_a_deadlock() {
        struct LateReply(Duration);

        #[async_trait]
        impl ScriptHost for LateReply {
            async fn call(&self, call: ScriptCall<'_>) -> Result<String, String> {
                call.clock.advance(self.0);
                Ok("done".into())
            }
        }

        let limits = Limits {
            timeout: Duration::from_secs(3),
            ..Limits::default()
        };
        let api = ScriptApi {
            tools: vec!["read".into()],
            ..ScriptApi::default()
        };
        let run = QuickJsEngine.run(
            "await tools.read({}); await new Promise(() => {})",
            &api,
            limits,
            ScriptClock::default(),
            Arc::new(LateReply(limits.timeout)),
        );
        // The script clock reached the limit, but the watchdog did not fire.
        let error = tokio::time::timeout(limits.timeout, run)
            .await
            .expect("the engine waited for the watchdog")
            .unwrap_err();
        assert_eq!(error.failure, Failure::TimeLimit);
    }

    #[test]
    fn only_the_interrupt_exception_becomes_the_time_limit() {
        let exception = |message: &str| {
            Err(Failure::Exception {
                message: message.into(),
                line: Some(2),
                column: Some(1),
            })
        };
        assert_eq!(
            classify(exception(INTERRUPTED), false, None),
            Err(Failure::TimeLimit)
        );
        // A real error stays visible, also if it comes after the deadline.
        let real = "Error: tools.grep: invalid pattern";
        assert_eq!(classify(exception(real), false, None), exception(real));
        assert_eq!(
            classify(Ok(Some("done".into())), false, None),
            Ok(Some("done".into()))
        );
        // A limit at a call and a cancellation come before each other
        // result.
        for limit in [Failure::CallLimit, Failure::TimeLimit] {
            assert_eq!(
                classify(Ok(Some("done".into())), false, Some(limit.clone())),
                Err(limit.clone())
            );
            assert_eq!(
                classify(exception(real), false, Some(limit.clone())),
                Err(limit.clone())
            );
            assert!(matches!(
                classify(exception(INTERRUPTED), true, Some(limit)),
                Err(Failure::Engine(_))
            ));
        }
    }

    #[test]
    fn the_console_buffer_has_a_limit() {
        let shared = Shared::default();
        shared.log("first");
        shared.log("second");
        assert_eq!(shared.console(), "first\nsecond");
        shared.log(&"x".repeat(MAX_CONSOLE_BYTES));
        shared.log("after the limit");
        let text = shared.console();
        assert!(text.starts_with("first\nsecond\n["), "{text}");
        assert!(text.ends_with("Later output was dropped.]"), "{text}");
    }
}
