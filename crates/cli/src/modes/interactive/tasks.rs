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
    /// Refresh running background shell jobs and close the `/tasks` modal if none remain.
    pub(super) fn sync_running_jobs(&mut self) {
        let views = self
            .jobs
            .running_snapshots()
            .into_iter()
            .map(|snap| {
                let command = sanitize::for_display(&snap.command).into_owned();
                let description = self.app.job_description(&snap.call_id, &command);
                let output_tail = sanitize::for_display(&snap.output_tail).into_owned();
                app::JobView {
                    id: snap.id,
                    short_id: snap.short_id,
                    description,
                    command,
                    started_at: snap.started_at,
                    output_tail,
                }
            })
            .collect();
        self.app.running_jobs = views;
        if matches!(self.app.mode, app::Mode::Tasks) && self.app.active_task_count() == 0 {
            self.app.mode = app::Mode::Normal;
        }
    }

    pub(super) fn show_tasks(&mut self, args: Option<String>) {
        let input = args.as_deref().unwrap_or("");
        match input.split_whitespace().collect::<Vec<_>>().as_slice() {
            [] => {
                self.sync_running_jobs();
                if self.app.active_task_count() == 0 {
                    self.app
                        .items
                        .push(Item::System("No running background tasks".into()));
                } else {
                    self.app.tasks_selected.reset();
                    self.app.mode = app::Mode::Tasks;
                }
            }
            ["stop", id] => {
                let is_subagent = self
                    .app
                    .subagents
                    .iter()
                    .any(|agent| agent.id == *id && !agent.status.is_terminal());
                self.cancel_task(id, is_subagent);
            }
            [id] => {
                let is_subagent = self.app.subagents.iter().any(|agent| agent.id == *id);
                self.inspect_task(id, is_subagent);
            }
            _ => {
                self.app
                    .items
                    .push(Item::System("Usage: /tasks [stop] [job_id]".into()));
            }
        }
    }

    pub(super) fn cancel_task(&mut self, id: &str, is_subagent: bool) {
        let message = if is_subagent {
            self.subagent_manager.abort(id);
            format!("Requested cancellation of {id}")
        } else {
            match self.jobs.cancel(id) {
                Ok(()) => format!("Requested cancellation of {id}"),
                Err(error) => error.to_string(),
            }
        };
        self.sync_running_jobs();
        self.app
            .items
            .push(Item::System(sanitize::for_display(&message).into_owned()));
    }

    pub(super) fn inspect_task(&mut self, id: &str, is_subagent: bool) {
        if is_subagent {
            let text = self
                .subagent_manager
                .get_record(id)
                .and_then(|record| record.result)
                .unwrap_or_else(|| "No subagent result yet".into());
            self.app.items.extend(
                sanitize::for_display(&text)
                    .lines()
                    .map(|line| Item::System(line.to_owned())),
            );
            return;
        }
        match self.jobs.job_output(id) {
            Ok(info) => {
                let command = sanitize::for_display(&info.command).into_owned();
                let description = self.app.job_description(&info.call_id, &command);
                let output =
                    App::clean_job_output(info.status, &sanitize::for_display(&info.output));
                let elapsed_ms = info.elapsed.as_millis().min(u128::from(u64::MAX)) as u64;
                let summary = App::job_result_summary(info.status, &output);
                self.app.items.push(Item::JobNotification {
                    id: info.id,
                    short_id: info.short_id,
                    description,
                    command,
                    status: info.status.to_string(),
                    exit_code: info.exit_code,
                    elapsed_ms,
                    summary,
                    output,
                });
            }
            Err(error) => {
                self.app.items.push(Item::System(
                    sanitize::for_display(&error.to_string()).into_owned(),
                ));
            }
        }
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
                continue;
            }
            let command = sanitize::for_display(&event.command).into_owned();
            let description = self.app.job_description(&event.call_id, &command);
            let output = App::clean_job_output(event.status, &sanitize::for_display(&event.output));
            let elapsed_ms = event.elapsed.as_millis().min(u128::from(u64::MAX)) as u64;
            let summary = App::job_result_summary(event.status, &output);
            self.app.items.push(Item::JobNotification {
                id: event.id,
                short_id: event.short_id,
                description,
                command,
                status: event.status.to_string(),
                exit_code: event.exit_code,
                elapsed_ms,
                summary,
                output,
            });
        }
        self.sync_running_jobs();
        if wake && self.active.is_none() {
            self.parent
                .start(&mut self.app, &mut self.active, ParentTurn::Child);
        }
    }
}
