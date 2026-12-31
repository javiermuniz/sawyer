use super::*;
use sawyer_agent::JobSupervisor;

pub(super) async fn next_with_jobs(
    rx: &mut mpsc::UnboundedReceiver<UiEvent>,
    active: &mut Option<RunStream>,
    jobs: &JobSupervisor,
) -> Option<UiEvent> {
    tokio::select! {
        event = next_event(rx, active) => event,
        _ = jobs.changed() => Some(UiEvent::JobsChanged),
    }
}

fn is_shell_tool(tool_name: &str) -> bool {
    matches!(tool_name, "bash" | "read_only_bash")
}

fn exit_code_from_details(details: &serde_json::Value) -> Option<i32> {
    details
        .get("exit_code")
        .and_then(serde_json::Value::as_i64)
        .and_then(|code| i32::try_from(code).ok())
}

impl InteractiveShell {
    /// Refresh running background jobs and close the `/tasks` modal if none remain.
    pub(super) fn sync_running_jobs(&mut self) {
        let views = self
            .jobs
            .running_snapshots()
            .into_iter()
            .filter(|snap| {
                // Agent jobs with a live subagent view render in the fleet bar.
                !(snap.tool_name == sawyer_subagents::tool_names::AGENT
                    && self.app.subagents.iter().any(|agent| agent.id == snap.id))
            })
            .map(|snap| {
                let label = sanitize::for_display(&snap.label).into_owned();
                let description = if is_shell_tool(&snap.tool_name) {
                    self.app.job_description(&snap.call_id, &label)
                } else if label.is_empty() || label == snap.tool_name {
                    snap.tool_name.clone()
                } else {
                    format!("{}: {label}", snap.tool_name)
                };
                let command = if is_shell_tool(&snap.tool_name) {
                    label
                } else {
                    String::new()
                };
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
            self.app.promote_pending_ask();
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
            let _ = self.jobs.cancel(id);
            format!("Requested cancellation of {id}")
        } else {
            match self.jobs.cancel(id) {
                Ok(()) => format!("Requested cancellation of {id}"),
                Err(error) => error,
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
                let label = sanitize::for_display(&info.label).into_owned();
                let is_shell = is_shell_tool(&info.tool_name);
                let description = if is_shell {
                    self.app.job_description(&info.call_id, &label)
                } else if label.is_empty() || label == info.tool_name {
                    info.tool_name.clone()
                } else {
                    format!("{}: {label}", info.tool_name)
                };
                let command = if is_shell { label } else { String::new() };
                let clean_raw = sanitize::for_display(&info.output);
                let output = if is_shell {
                    App::clean_job_output(info.status, &clean_raw)
                } else {
                    clean_raw.into_owned()
                };
                let elapsed_ms = info.elapsed.as_millis().min(u128::from(u64::MAX)) as u64;
                let summary = if is_shell {
                    App::job_result_summary(info.status, &output)
                } else {
                    None
                };
                self.app.items.push(Item::JobNotification {
                    id: info.id,
                    short_id: info.short_id,
                    description,
                    command,
                    status: info.status.to_string(),
                    exit_code: exit_code_from_details(&info.details),
                    elapsed_ms,
                    summary,
                    output,
                });
            }
            Err(error) => {
                self.app
                    .items
                    .push(Item::System(sanitize::for_display(&error).into_owned()));
            }
        }
    }

    pub(super) fn update_jobs(&mut self) {
        let can_wake =
            !self.app.turn_aborted && !self.app.mode.is_plan_gate() && !self.app.queued_held;
        let report = match crate::jobs::deliver(&self.jobs, can_wake) {
            Ok(report) => report,
            Err(error) => {
                self.app
                    .items
                    .push(Item::Error(format!("job delivery: {error}")));
                self.sync_running_jobs();
                return;
            }
        };
        for event in report.events {
            if event.status == "running" {
                continue;
            }
            if event.tool_name == sawyer_subagents::tool_names::AGENT {
                let mut handled_any = false;
                if !event.batch_members.is_empty() {
                    for member in &event.batch_members {
                        self.seen_subagents.remove(&member.id);
                        if let Some(record) = self.subagent_manager.get_record_snapshot(&member.id)
                        {
                            if self.app.emit_fleet_osc {
                                fleet_osc::write_osc(&fleet_osc::osc_fleet_bytes(&record));
                            }
                            self.app.complete_subagent(&record);
                            handled_any = true;
                        }
                    }
                } else {
                    self.seen_subagents.remove(&event.id);
                    if let Some(record) = self.subagent_manager.get_record_snapshot(&event.id) {
                        if self.app.emit_fleet_osc {
                            fleet_osc::write_osc(&fleet_osc::osc_fleet_bytes(&record));
                        }
                        self.app.complete_subagent(&record);
                        handled_any = true;
                    }
                }
                if handled_any {
                    continue;
                }
            }
            if event.tool_name == "ask_user" && event.status == "succeeded" {
                continue;
            }
            let label = sanitize::for_display(&event.label).into_owned();
            let is_shell = is_shell_tool(&event.tool_name);
            let description = if is_shell {
                self.app.job_description(&event.call_id, &label)
            } else if label.is_empty() || label == event.tool_name {
                event.tool_name.clone()
            } else {
                format!("{}: {label}", event.tool_name)
            };
            let command = if is_shell { label } else { String::new() };
            let clean_raw = sanitize::for_display(&event.output);
            let output = if is_shell {
                App::clean_job_output(event.status, &clean_raw)
            } else {
                clean_raw.into_owned()
            };
            let elapsed_ms = event.elapsed.as_millis().min(u128::from(u64::MAX)) as u64;
            let summary = if is_shell {
                App::job_result_summary(event.status, &output)
            } else if event.status == "succeeded" && !event.summary.is_empty() {
                Some(sanitize::for_display(&event.summary).into_owned())
            } else {
                None
            };
            self.app.items.push(Item::JobNotification {
                id: event.id,
                short_id: event.short_id,
                description,
                command,
                status: event.status.to_string(),
                exit_code: exit_code_from_details(&event.details),
                elapsed_ms,
                summary,
                output,
            });
        }
        self.sync_running_jobs();
        if report.woke && can_wake && self.active.is_none() {
            self.parent
                .start(&mut self.app, &mut self.active, ParentTurn::Child);
        }
    }
}
