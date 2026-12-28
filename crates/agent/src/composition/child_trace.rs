//! Trace the host transaction, reopen and parent reservation against real
//! stored sessions. The child executions supply their own terminal evidence.
use super::*;
use crate::{
    native_configuration::NativeRunSettings,
    native_session::{self, SessionLocation, SessionMode},
};
use quint_connect::{quint_test, switch, Config, Driver, Result, State, Step};
use serde::Deserialize;
use std::collections::BTreeSet;

const CHILDREN: [&str; 2] = ["aaaaaaaaaaaa", "bbbbbbbbbbbb"];

struct Replay {
    dir: tempfile::TempDir,
    parent: Option<Composition>,
    stream: Option<RunStream>,
    provider: Arc<host::Provider>,
    location: Option<SessionLocation>,
}

impl Replay {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
            parent: None,
            stream: None,
            provider: Default::default(),
            location: None,
        }
    }
    fn open(&mut self) -> Result {
        let opened = block_on(native_session::open(
            self.dir.path(),
            self.dir.path(),
            SessionMode::Resume("parent".into()),
            &NativeRunSettings::new(4, 1)?,
        ))?;
        self.location = opened.location;
        self.parent = Some(opened.composition);
        Ok(())
    }

    // The model observes the two parts of the owning open separately.
    fn reopen(&mut self) -> Result {
        self.stream = None;
        self.parent = None;
        let location = self.location.as_ref().unwrap();
        let settings = NativeRunSettings::new(4, 1)?;
        let service = sawyer_runtime_session::owned::SessionService::native(
            self.dir.path().into(),
            location.folder.clone(),
            settings.limits(),
        );
        let repo = service.open_existing(&location.id, None)?;
        let (composition, _) = block_on(Composition::open(
            repo,
            settings.limits(),
            crate::native_authorization::revision(),
        ))?;
        self.parent = Some(composition);
        Ok(())
    }

    fn terminal_children(&self) -> Result<BTreeSet<usize>> {
        let parent = self.location.as_ref().unwrap();
        let profile = sawyer_runtime_session::runtime_profile::SawyerProfile::new(
            String::new(),
            NativeRunSettings::new(4, 1)?.limits(),
        );
        let mut terminal = BTreeSet::new();
        for (index, id) in CHILDREN.iter().enumerate() {
            let image = sawyer_runtime_session::child_record::inspect(
                self.dir.path(),
                &parent.folder,
                id,
                &parent.id,
                &profile,
            )
            .map_err(std::io::Error::other)?;
            if image.is_some_and(|i| {
                i.checkpoint.events.iter().any(|e| {
                    e.run == 1 && matches!(e.kind, sawyer_runtime::protocol::EventKind::Finished(_))
                })
            }) {
                terminal.insert(index);
            }
        }
        Ok(terminal)
    }
    fn parent(&self) -> &Composition {
        self.parent.as_ref().unwrap()
    }
    fn finish(&mut self, child: usize) -> Result {
        let parent = self.location.as_ref().unwrap();
        let child_session = block_on(native_session::create_child(
            Some(self.dir.path()),
            self.dir.path(),
            CHILDREN[child],
            Some(&parent.id),
            parent.path.to_str(),
            Some(&parent.folder),
            &NativeRunSettings::new(4, 1)?,
        ))?;
        let provider = Arc::new(host::Provider::default());
        let mut run = start(&child_session.composition, &provider, "work");
        block_on(run.by_ref().collect::<Vec<_>>());
        assert_eq!(run.completion().read(), Completion::CompletedStored);
        Ok(())
    }
    fn deliver(&self, members: &[usize]) -> Result {
        let terminal = self.terminal_children()?;
        assert!(members.iter().all(|id| terminal.contains(id)));
        let ids: Vec<_> = members.iter().map(|i| CHILDREN[*i]).collect();
        self.parent()
            .deliver_background_children(&ids, |selected| {
                selected
                    .iter()
                    .map(|i| format!("child-report-{}", members[*i]))
                    .collect::<Vec<_>>()
                    .join("\n")
            })?;
        Ok(())
    }
}

#[derive(Debug, Deserialize, PartialEq)]
struct Observed {
    #[serde(rename = "child_delivery_trace::child_delivery_protocol::terminal")]
    terminal: BTreeSet<usize>,
    #[serde(rename = "child_delivery_trace::child_delivery_protocol::linked")]
    linked: BTreeSet<usize>,
    #[serde(rename = "child_delivery_trace::child_delivery_protocol::pending")]
    pending: BTreeSet<usize>,
    #[serde(rename = "child_delivery_trace::child_delivery_protocol::applied")]
    applied: BTreeSet<usize>,
    #[serde(rename = "child_delivery_trace::child_delivery_protocol::running")]
    running: bool,
}

impl State<Replay> for Observed {
    fn from_driver(d: &Replay) -> Result<Self> {
        let cp = d.parent().0.runtime.snapshot_shared()?;
        let mut result = Self {
            terminal: d.terminal_children()?,
            linked: Default::default(),
            pending: Default::default(),
            applied: Default::default(),
            running: cp.owner_active,
        };
        for (id, child) in CHILDREN.iter().enumerate() {
            let Some(receipt) = cp
                .host
                .inline(&sawyer_runtime_session::child_record::key(child))
                .unwrap()["receipt"]
                .as_str()
            else {
                continue;
            };
            result.linked.insert(id);
            let control = cp.controls.iter().find(|c| c.id.0 == receipt).unwrap();
            assert!(!control.closed);
            if control.applied {
                result.applied.insert(id);
            } else {
                result.pending.insert(id);
            }
        }
        Ok(result)
    }
}
impl Driver for Replay {
    type State = Observed;
    fn config() -> Config {
        Config {
            state: &[],
            nondet: &["taken"],
        }
    }
    fn step(&mut self, step: &Step) -> Result {
        switch!(step {
            Begin => self.open()?,
            First => self.parent().register_named_child(CHILDREN[0], "child-report-0", "Scout", "trace", None)?,
            Second => self.parent().register_named_child(CHILDREN[1], "child-report-1", "Scout", "trace", None)?,
            EndFirst => self.finish(0)?,
            EndSecond => self.finish(1)?,
            ReportFirst => self.deliver(&[0])?,
            ReportBoth => self.deliver(&[0,1])?,
            Recover => {
                native_session::reconcile_child_reports(self.dir.path(), self.location.as_ref().unwrap(),
                    self.parent(), &NativeRunSettings::new(4, 1)?)?;
            },
            Reopen => self.reopen()?,
            ChildStart => {
                self.stream = match self.parent().start_after_child(host::configuration(self.provider.clone()))? {
                    Some(PendingStart::Started(stream)) => Some(stream),
                    None => None,
                    _ => panic!("unexpected startup outcome"),
                };
            },
            Explicit => { self.stream = Some(start(self.parent(), &self.provider, "explicit")); },
            Request => {
                while self.provider.requests.lock().unwrap().is_empty() {
                    block_on(self.stream.as_mut().unwrap().next()).expect("parent request");
                }
                let req = self.provider.requests.lock().unwrap();
                let messages = serde_json::to_string(&req[0].messages)?;
                for id in self.terminal_children()? {
                    assert_eq!(messages.matches(&format!("child-report-{id}")).count(), 1);
                }
            },
        })
    }
}

#[quint_test(
    spec = "../../specs/agent-runtime/child_delivery.qnt",
    main = "child_delivery_trace",
    test = "groupedTest",
    max_samples = 1
)]
#[ignore = "needs the quint CLI; run by ci.yml"]
fn quint_sawyer_child_delivery_grouped() -> impl Driver {
    Replay::new()
}

#[quint_test(
    spec = "../../specs/agent-runtime/child_delivery.qnt",
    main = "child_delivery_trace",
    test = "reopenedTest",
    max_samples = 1
)]
#[ignore = "needs the quint CLI; run by ci.yml"]
fn quint_sawyer_child_delivery_reopened() -> impl Driver {
    Replay::new()
}

#[quint_test(
    spec = "../../specs/agent-runtime/child_delivery.qnt",
    main = "child_delivery_trace",
    test = "recoveredTest",
    max_samples = 1
)]
#[ignore = "needs the quint CLI; run by ci.yml"]
fn quint_sawyer_child_delivery_recovered() -> impl Driver {
    Replay::new()
}

/// Compare the registered-child part of the shared edits model with the parent
/// file, including the interval after its last handle is gone.
struct RegisteredEdit(Replay);

#[derive(Debug, PartialEq, Deserialize)]
struct EditObservation {
    #[serde(rename = "edits_registered_trace::edit_protocol::alive")]
    alive: bool,
    #[serde(rename = "edits_registered_trace::edit_protocol::k")]
    kernel: EditKernel,
}

#[derive(Debug, PartialEq, Deserialize)]
struct EditKernel {
    mail: String,
    user: String,
    archives: Vec<EditBranch>,
}

#[derive(Debug, PartialEq, Deserialize)]
struct EditBranch {
    pending: Vec<i64>,
}

impl State<RegisteredEdit> for EditObservation {
    fn from_driver(driver: &RegisteredEdit) -> Result<Self> {
        use sawyer_runtime_session::{child_record, read_only, runtime_archive as archive};
        let d = &driver.0;
        let parent = d.location.as_ref().unwrap();
        let profile = sawyer_runtime_session::runtime_profile::SawyerProfile::new(
            String::new(),
            NativeRunSettings::new(4, 1)?.limits(),
        );
        let image = read_only::read_canonical(&parent.path, &parent.id, &profile)?;
        let cp = &image.checkpoint;
        let state = |control: Option<&sawyer_runtime::protocol::ControlRecord>| {
            match control {
                None => "absent",
                Some(c) if matches!(c.kind, ControlKind::Erased(_)) => "erased",
                Some(c) if c.applied => "applied",
                Some(c) => {
                    assert!(!c.closed);
                    "pending"
                }
            }
            .to_owned()
        };
        let mut archives = Vec::new();
        for summary in archive::index(cp)?.branches {
            let b = archive::read_branch(cp, &summary.namespace)?;
            let pending = b
                .pending_inputs
                .iter()
                .map(|p| {
                    if p.id.0.starts_with(child_record::RECEIPT_PREFIX) {
                        assert_eq!(p.kind, archive::PendingKind::ChildResult);
                        assert_eq!(
                            p.message.content,
                            vec![sawyer_runtime::protocol::Content::Text(
                                "child-report-0".into()
                            )]
                        );
                        201
                    } else {
                        assert_eq!(p.id.0, "clear-user");
                        assert_eq!(p.kind, archive::PendingKind::FollowUp);
                        401
                    }
                })
                .collect();
            archives.push(EditBranch { pending });
        }
        Ok(Self {
            alive: d.parent.is_some(),
            kernel: EditKernel {
                mail: state(
                    cp.controls
                        .iter()
                        .find(|c| c.id.0.starts_with(child_record::RECEIPT_PREFIX)),
                ),
                user: state(cp.controls.iter().find(|c| c.id.0 == "clear-user")),
                archives,
            },
        })
    }
}

impl Driver for RegisteredEdit {
    type State = EditObservation;
    fn config() -> Config {
        Config {
            state: &[],
            nondet: &["taken"],
        }
    }
    fn step(&mut self, step: &Step) -> Result {
        let d = &mut self.0;
        switch!(step {
            initRegistered => {
                d.open()?;
                let mut run = start(d.parent(), &d.provider, "ending branch");
                block_on(run.by_ref().collect::<Vec<_>>());
                assert_eq!(run.completion().read(), Completion::CompletedStored);
                drop(run);
                d.parent().register_named_child(CHILDREN[0], "child", "Scout", "trace", None)?;
                assert!(d.parent().expects_background_child(CHILDREN[0])?);
                d.finish(0)?;
            },
            MailAdmit => d.deliver(&[0])?,
            UserAdmit => {
                let message = crate::runtime_adapter::encode(Id("clear-prompt".into()), &sawyer_ai::Message::User(prompt("queued user")))?;
                d.parent().admit_idle_control(Id("clear-user".into()), ControlKind::FollowUp(message.into()))?.expect("saved user input");
            },
            Observe => { let _ = d.parent().idle_history()?; },
            Preserve => d.parent().clear_history()?,
            Crash => { d.parent = None; },
            Reopen => d.open()?,
        })
    }
}

#[quint_test(
    spec = "../../../shared/agent-runtime/specs/kernel/edits.qnt",
    main = "edits_registered_trace",
    test = "registeredReportTraceTest",
    max_samples = 1
)]
#[ignore = "needs the quint CLI; run by ci.yml"]
fn quint_sawyer_registered_child_branch_edit() -> impl Driver {
    RegisteredEdit(Replay::new())
}
