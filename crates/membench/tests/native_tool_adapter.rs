//! Exact allocations for the synchronous adapter and its native baseline.
use async_trait::async_trait;
use futures::{channel::mpsc, executor::block_on, FutureExt, StreamExt};
use sawyer_agent::{AgentToolResult, ToolExecutionMode};
use sawyer_ai::AbortSignal;
use sawyer_membench::{measure_thread, CountingAlloc};
use sawyer_runtime_interfaces::ToolInvocation;
use sawyer_tools::{native_tool::adapt_native_tool, AgentTool, ToolError, ToolProgressSender};
use serde_json::{json, Value};
use std::sync::Arc;

#[global_allocator]
static ALLOC: CountingAlloc = CountingAlloc;

#[test]
fn synchronous_window_excludes_a_live_allocation_on_another_thread() {
    let barrier = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            barrier.wait();
            barrier.wait();
            let background = vec![1u8; 1024 * 1024];
            barrier.wait();
            std::hint::black_box(background);
        });
        // One pass before the window. On macOS the first thread at the
        // barrier allocates its lock and its condition variable. Without
        // this pass, that thread is sometimes the measured one.
        barrier.wait();
        let (visible, stats) = measure_thread(|| {
            let visible = vec![7u8; 64];
            barrier.wait();
            barrier.wait();
            visible
        });
        assert_eq!(stats.retained_bytes, visible.len());
        assert_eq!(stats.peak_bytes, visible.len());
    });
}

struct PayloadTool {
    size: usize,
    image: bool,
}
#[async_trait]
impl AgentTool for PayloadTool {
    fn name(&self) -> &str {
        "payload"
    }
    fn description(&self) -> &str {
        "allocation fixture"
    }
    fn parameters(&self) -> Value {
        json!({"type":"object"})
    }
    async fn execute(
        &self,
        _: &str,
        _: Value,
        _: Option<AbortSignal>,
        progress: Option<ToolProgressSender>,
    ) -> Result<AgentToolResult, ToolError> {
        let make = || {
            if self.image {
                AgentToolResult::image("x".repeat(self.size), "image/png")
            } else {
                AgentToolResult::text("x".repeat(self.size))
            }
        };
        progress
            .expect("both measured paths supply progress")
            .unbounded_send(make())
            .expect("measured consumer stays alive through the final");
        Ok(make())
    }
}
#[test]
fn adapter_allocation_text_and_image_add_only_fixed_overhead_against_native_call() {
    // Direct native AgentTool API is the strict seam baseline. The real native
    // execute_one behavior oracle lives in sawyer-agent unit tests. No full
    // controller/CLI claim; one progress and one final coexist in each path.
    // Both futures and the progress consumer run on this thread. Libtest also
    // allocates on its reporting thread while this test is in progress.
    block_on(async {});
    for image in [false, true] {
        for mib in [1, 10, 64] {
            let native: Arc<dyn AgentTool> = Arc::new(PayloadTool {
                size: mib * 1024 * 1024,
                image,
            });
            let (adapter, _) = adapt_native_tool(native.clone(), ToolExecutionMode::Parallel);
            let ((), baseline) = measure_thread(|| {
                let (send, mut receive) = mpsc::unbounded();
                let out = block_on(native.execute(
                    "payload",
                    json!({}),
                    Some(AbortSignal::new()),
                    Some(send),
                ))
                .unwrap();
                drop(out);
                while let Some(progress) = receive.next().now_or_never().flatten() {
                    drop(progress);
                }
            });
            let ((), actual) = measure_thread(|| {
                block_on(async {
                    let mut stream = adapter.execute(
                        ToolInvocation {
                            call_id: "payload".into(),
                            job_id: None,
                            arguments: json!({}),
                        },
                        AbortSignal::new(),
                    );
                    while let Some(event) = stream.next().await {
                        drop(event);
                    }
                })
            });
            assert!(
                actual.peak_bytes <= baseline.peak_bytes + 16 * 1024,
                "{mib} MiB image={image}: native {baseline:?}, adapter {actual:?}"
            );
            assert_eq!(
                actual.retained_bytes, 0,
                "adapter retained result bytes: {actual:?}"
            );
            assert_eq!(baseline.retained_bytes, 0);
            eprintln!("adapter allocation: mib={mib}, image={image}, native_peak={}, adapter_peak={}, native_live={}, adapter_live={}",baseline.peak_bytes,actual.peak_bytes,baseline.retained_bytes,actual.retained_bytes);
        }
    }
}
