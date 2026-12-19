use super::*;
use sawyer_tools::jobs::Jobs;

pub(super) async fn next_with_jobs(
    rx: &mut mpsc::UnboundedReceiver<UiEvent>,
    active: &mut Option<RunStream>,
    jobs: &Jobs,
) -> Option<UiEvent> {
    tokio::select! {
        event = next_event(rx, active) => event,
        _ = jobs.changed() => Some(UiEvent::JobsChanged),
    }
}

impl InteractiveShell {
    pub(super) fn show_tasks(&mut self, args: Option<String>) {
        let input = args.as_deref().unwrap_or("");
        let text = match input.split_whitespace().collect::<Vec<_>>().as_slice() {
            [] => {
                let mut rows = self.jobs.list();
                rows.extend(self.app.subagents.iter().map(|agent| {
                    format!(
                        "{}  {}  {}",
                        agent.id,
                        subagent_status_label(agent.status),
                        agent.display_name
                    )
                }));
                if rows.is_empty() {
                    "No background tasks".into()
                } else {
                    format!(
                        "{}\n/tasks <job_id> for command output · /tasks stop <job_id> to cancel",
                        rows.join("\n")
                    )
                }
            }
            ["stop", id]
                if self
                    .app
                    .subagents
                    .iter()
                    .any(|agent| agent.id == *id && !agent.status.is_terminal()) =>
            {
                self.subagent_manager.abort(id);
                format!("Requested cancellation of {id}")
            }
            [id] if self.app.subagents.iter().any(|agent| agent.id == *id) => self
                .subagent_manager
                .get_record(id)
                .and_then(|record| record.result)
                .unwrap_or_else(|| "No subagent result yet".into()),
            ["stop", id] => match self.jobs.cancel(id) {
                Ok(()) => format!("Requested cancellation of {id}"),
                Err(error) => error.to_string(),
            },
            [id] => self
                .jobs
                .output(id)
                .unwrap_or_else(|error| error.to_string()),
            _ => "Usage: /tasks [stop] [job_id]".into(),
        };
        self.app.items.extend(
            sanitize::for_display(&text)
                .lines()
                .map(|line| Item::System(line.to_owned())),
        );
    }

    pub(super) fn update_jobs(&mut self) {
        let mut wake = false;
        for event in self.jobs.events() {
            let can_wake =
                !self.app.turn_aborted && !self.app.mode.is_plan_gate() && !self.app.queued_held;
            match crate::jobs::deliver(&self.parent.session.composition, &event, can_wake) {
                Ok(admitted) => wake |= admitted,
                Err(error) => {
                    self.jobs.delivery_failed(&event.id);
                    self.app
                        .items
                        .push(Item::Error(format!("job {}: {error}", event.id)));
                    continue;
                }
            }
            if event.status == "running" {
                self.app.running_jobs += 1;
            } else {
                self.app.running_jobs = self.app.running_jobs.saturating_sub(1);
            }
            self.app.items.push(Item::System(format!(
                "{}: {} · /tasks {}",
                event.id, event.status, event.id
            )));
        }
        if wake && self.active.is_none() {
            self.parent
                .start(&mut self.app, &mut self.active, ParentTurn::Child);
        }
    }
}
