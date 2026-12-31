//! Thin helpers around the session-scoped runtime [`JobSupervisor`].
use sawyer_agent::{DeliveryReport, JobSupervisor};

pub fn deliver(jobs: &JobSupervisor, wake: bool) -> Result<DeliveryReport, String> {
    jobs.deliver_pending(wake)
        .map_err(|error| error.to_string())
}

pub async fn shutdown(jobs: &JobSupervisor) {
    let _ = jobs.shutdown().await;
}
