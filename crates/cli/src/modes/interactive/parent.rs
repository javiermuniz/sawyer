//! Parent runs are owned and polled by the terminal. All prompt and control
//! receipts come from the opened session, including in ephemeral mode.
use super::*;
use crate::headless_end::{End, Reported, SAVED_BUT_NOT_STARTED, SAVE_FAILURE};
use sawyer_agent::composition::{
    CompletionHandle, FollowUpPacing, PendingStart, RunStream, StartOutcome,
};
use sawyer_agent::native_admission::{start_native, HeldAction, NativeAdmissionError, RunControl};
use sawyer_agent::native_configuration::{NativeModelSettings, NativeRunSettings};
use sawyer_agent::native_session::OpenedSession;

pub(super) enum ParentTurn<'a> {
    Prompt(&'a UserMessage, Option<&'a str>, HeldAction),
    Held,
    Queued,
    Child,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PromptAdmission {
    Refused,
    Saved,
    Unknown,
}

pub(super) fn admission_error(error: &NativeAdmissionError) -> String {
    if error.is_storage_failure() {
        SAVE_FAILURE.into()
    } else {
        error.to_string()
    }
}

pub(super) struct Parent {
    pub session: OpenedSession,
    pub limits: NativeRunSettings,
    pub model: NativeModelSettings,
    pub system: Arc<str>,
    pub compaction: sawyer_agent::CompactionSettings,
    pub skills: Option<sawyer_runtime_host::controller::SkillConfiguration>,
    pub remote: Option<crate::headless_mcp::Discovery>,
    pub surfaces: Option<futures::channel::mpsc::UnboundedReceiver<serde_json::Value>>,
    /// The tool lists of the session: one for each mode.
    pub lists: ModeLists,
    pub end: Option<CompletionHandle>,
    pub reported: Reported,
}

impl Parent {
    pub fn messages(&self) -> Result<Vec<Message>, String> {
        self.session
            .composition
            .committed_history()
            .map_err(|e| e.to_string())?
            .messages()
            .collect()
    }

    pub fn refresh_held(&self, app: &mut App) {
        match self.session.composition.held_listing() {
            Ok(list) if list.count() > 0 => {
                app.open_held(&list);
            }
            Ok(_) => {
                app.close_held();
            }
            Err(error) => app.items.push(Item::Error(error.to_string())),
        }
    }

    pub fn check_held_send(&self) -> Result<(), String> {
        match self.session.composition.preflight_held(HeldAction::Send) {
            Ok(None) => Ok(()),
            Ok(_) => Err(held::error_text(
                &sawyer_agent::composition::Error::HeldKind,
            )),
            Err(e) => Err(held::error_text(&e)),
        }
    }

    /// Give the session the tool list of the mode of `app`. The start of
    /// each run calls this function, and each change of the mode calls it.
    /// With a live run, the change applies to that run at once.
    pub fn apply_mode(
        &mut self,
        app: &App,
    ) -> Result<sawyer_agent::native_configuration::NativeTools, String> {
        let plan = app.agent_mode == AgentMode::Plan;
        self.lists
            .set(&self.session.composition, plan)
            .map_err(|error| error.to_string())
    }

    fn configuration(
        &mut self,
        app: &App,
    ) -> Result<sawyer_runtime_host::controller::Configuration, String> {
        // The list of the mode gives the tools and the plan mode text.
        let tools = self.apply_mode(app)?;
        crate::headless_setup::live_configuration(
            NativeModelSettings {
                model: app.model.clone(),
                reasoning: app.thinking,
                temperature: self.model.temperature,
                max_tokens: self.model.max_tokens,
                subagent_tag: self.model.subagent_tag.clone(),
                session: sawyer_agent::SessionIds {
                    session_id: self.session.location.as_ref().map(|l| l.id.clone()),
                    parent_session_id: self.model.session.parent_session_id.clone(),
                },
            },
            self.system.clone(),
            tools,
            Some(self.compaction),
            self.skills.as_ref(),
        )
        .map_err(|error| error.to_string())
    }

    pub fn start(
        &mut self,
        app: &mut App,
        active: &mut Option<RunStream>,
        turn: ParentTurn<'_>,
    ) -> PromptAdmission {
        let mut admission = PromptAdmission::Refused;
        let result = (|| -> Result<Option<RunStream>, String> {
            if active.is_some() {
                return Err("a parent run is already active".into());
            }
            let session = self
                .session
                .composition
                .clone()
                .with_follow_up_pacing(FollowUpPacing::new(true));
            if matches!(turn, ParentTurn::Child | ParentTurn::Queued)
                && !session.pending_run_eligible().map_err(|e| e.to_string())?
            {
                return Ok(None);
            }
            let config = self.configuration(app)?;
            if let ParentTurn::Prompt(prompt, echo, action) = turn {
                let outcome = start_native(&session, prompt, action, config).map_err(|error| {
                    if error.is_storage_failure() {
                        admission = PromptAdmission::Unknown;
                    }
                    admission_error(&error)
                })?;
                admission = PromptAdmission::Saved;
                if let Some(text) = echo {
                    app.items.push(Item::User(text.to_owned()));
                }
                match outcome {
                    StartOutcome::Started { stream, .. } => Ok(Some(stream)),
                    StartOutcome::AcceptedButNotStarted { .. } => Err(SAVED_BUT_NOT_STARTED.into()),
                }
            } else {
                let outcome = if matches!(turn, ParentTurn::Child) {
                    session.start_after_child(config)
                } else if matches!(turn, ParentTurn::Held) {
                    session.send_held(config).map(Some)
                } else {
                    session.start_pending(config).map(Some)
                }
                .map_err(|e| e.to_string())?;
                let Some(outcome) = outcome else {
                    return Ok(None);
                };
                match outcome {
                    PendingStart::Started(stream) => Ok(Some(stream)),
                    PendingStart::NotStarted(reason) => {
                        Err(format!("could not resume queued inputs: {reason:?}"))
                    }
                }
            }
        })();
        match result {
            Ok(Some(stream)) => {
                self.end = Some(stream.completion());
                self.reported = Reported::default();
                *active = Some(stream);
                app.start_turn();
            }
            Ok(None) => {}
            Err(reason) => {
                if active.is_none() {
                    app.end_turn();
                }
                if app.mode.is_held() && !matches!(admission, PromptAdmission::Refused) {
                    app.close_held();
                }
                if app.mode.is_held() {
                    app.held_error(reason);
                } else {
                    app.items.push(Item::Error(reason));
                }
            }
        }
        admission
    }

    pub fn control(
        &self,
        active: &mut Option<RunStream>,
        control: RunControl,
    ) -> Result<(), NativeAdmissionError> {
        if let Some(stream) = active {
            stream.submit_control(control).map(|_| ())
        } else {
            self.session
                .composition
                .submit_idle_control(control)
                .map(|_| ())
        }
    }

    pub fn flush_chips(&self, app: &mut App, active: &mut Option<RunStream>) -> bool {
        while let Some(text) = app.queued.first() {
            if let Err(error) =
                self.control(active, RunControl::FollowUp(user_message(text.clone())))
            {
                app.items.push(Item::Error(admission_error(&error)));
                return false;
            }
            app.chip_admitted();
        }
        true
    }

    pub fn expects_child(&self, app: &mut App, record: &sawyer_subagents::SubagentRecord) -> bool {
        if app.subagents.iter().any(|view| view.id == record.id) {
            return true;
        }
        match self
            .session
            .composition
            .expects_background_child(&record.id)
        {
            Ok(pending) => pending,
            Err(error) => {
                app.items
                    .push(Item::Error(format!("child session: {error}")));
                false
            }
        }
    }

    pub fn deliver_children(
        &mut self,
        app: &mut App,
        active: &mut Option<RunStream>,
        records: &[&sawyer_subagents::SubagentRecord],
    ) {
        let ids = records.iter().map(|r| r.id.as_str()).collect::<Vec<_>>();
        let mut batch = Vec::new();
        match self
            .session
            .composition
            .deliver_background_children(&ids, |indices| {
                batch.extend(indices.iter().map(|i| records[*i]));
                group_notification_text(&batch)
            }) {
            Ok(true) => {
                for record in batch {
                    if app.emit_fleet_osc {
                        fleet_osc::write_osc(&fleet_osc::osc_fleet_bytes(record));
                    }
                    app.complete_subagent(record);
                }
                if active.is_none() && !app.mode.is_plan_gate() && !app.queued_held {
                    self.start(app, active, ParentTurn::Child);
                }
            }
            Ok(false) => {}
            Err(error) => app
                .items
                .push(Item::Error(format!("child result: {error}"))),
        }
    }

    pub fn emit_surfaces(&mut self) {
        if let Some(rx) = &mut self.surfaces {
            while let Ok(value) = rx.try_recv() {
                if let Some(osc) = crate::headless_output::canvas_osc(value) {
                    fleet_osc::write_osc(osc.as_bytes());
                }
            }
        }
    }

    pub fn finished(&mut self, app: &mut App) -> bool {
        self.emit_surfaces();
        let Some(completion) = self.end.take() else {
            return false;
        };
        match self.reported.finish(completion.read().into(), true) {
            End::Success | End::TurnLimit => true,
            End::Failure(Some(reason)) => {
                app.items.push(Item::Error(reason.into_owned()));
                false
            }
            End::Refused(reason) => {
                app.items.push(Item::Error(reason.into()));
                false
            }
            End::MissingPrompt | End::Failure(None) => false,
        }
    }
}
