use quint_connect::quint_run;
use sawyer_runtime::conformance::lane::LaneDriver;
use std::num::NonZeroUsize;

#[quint_run(
    spec = "../../specs/agent-runtime/sawyer_lane.qnt",
    main = "lane_policy",
    step = "traceStep",
    max_samples = 256,
    max_steps = 40
)]
#[ignore = "needs the quint CLI; run by ci.yml"]
fn quint_lane_sawyer() -> impl Driver {
    LaneDriver::new_with_policy(1, NonZeroUsize::new(1), false)
}
