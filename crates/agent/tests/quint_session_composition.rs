//! Natural-image portion of the U5.3 driver. Whole-State equality is checked
//! before any composition action. Prefix and concurrent-action drivers follow;
//! these six tests do not claim to connect the whole model yet.
#![allow(clippy::unwrap_used)]
#[path = "support/composition_fixture.rs"]
mod fixture;
#[path = "support/composition_model.rs"]
mod model;

mod platform_tests {
    use super::fixture::{self, Natural};
    use super::model::Image;
    use quint_connect::{quint_test, switch, Config, Driver, Result, State, Step};
    use sawyer_runtime::{
        checkpoint::Checkpoint,
        repository::{native, Repository},
    };
    use std::{path::Path, sync::Arc};

    struct Setup {
        root: Option<tempfile::TempDir>,
        repo: Option<Repository>,
    }
    impl Setup {
        fn new() -> Self {
            Self {
                root: None,
                repo: None,
            }
        }
        fn build(&mut self, kind: Natural) {
            // Repeated Quint samples must drop the old identity lease first.
            self.repo = None;
            self.root = None;
            let cp = fixture::natural(kind);
            let root = tempfile::tempdir().unwrap();
            let profile = Arc::new(sawyer_runtime_session::runtime_profile::SawyerProfile::new(
                "fixture".into(),
                cp.limits.clone(),
            ));
            let repo =
                native::open(root.path(), Path::new("folder"), "composition", profile).unwrap();
            repo.create(cp).unwrap();
            self.root = Some(root);
            self.repo = Some(repo);
        }
        fn checkpoint(&self) -> Checkpoint {
            (*self
                .repo
                .as_ref()
                .unwrap()
                .read_checkpoint()
                .unwrap()
                .unwrap())
            .clone()
        }
    }
    impl State<Setup> for Image {
        fn from_driver(d: &Setup) -> Result<Self> {
            Ok(Image::unopened(&d.checkpoint(), d.repo.is_some()))
        }
    }
    impl Driver for Setup {
        type State = Image;
        fn config() -> Config {
            Config {
                state: &["session_composition_trace::session_composition_protocol::k"],
                nondet: &["taken"],
            }
        }
        fn step(&mut self, step: &Step) -> Result {
            switch!(step {
                initOpenClean=>self.build(Natural::Clean),
                initOpenHeld=>self.build(Natural::Held),
                initOpenMixed=>self.build(Natural::Mixed),
                initInterrupted=>self.build(Natural::Interrupted),
                initForeignPolicy=>self.build(Natural::ForeignPolicy),
                initChosenReset=>self.build(Natural::ChosenReset),
            })
        }
    }
    #[quint_test(
        spec = "../../specs/agent-runtime/session_composition_trace.qnt",
        main = "session_composition_trace",
        test = "refine_setupOpenCleanTest",
        max_samples = 1
    )]
    #[ignore = "needs the quint CLI; run by ci.yml"]
    fn quint_session_composition_setup_clean() -> impl Driver {
        Setup::new()
    }
    #[quint_test(
        spec = "../../specs/agent-runtime/session_composition_trace.qnt",
        main = "session_composition_trace",
        test = "refine_setupOpenHeldTest",
        max_samples = 1
    )]
    #[ignore = "needs the quint CLI; run by ci.yml"]
    fn quint_session_composition_setup_held() -> impl Driver {
        Setup::new()
    }
    #[quint_test(
        spec = "../../specs/agent-runtime/session_composition_trace.qnt",
        main = "session_composition_trace",
        test = "refine_setupOpenMixedTest",
        max_samples = 1
    )]
    #[ignore = "needs the quint CLI; run by ci.yml"]
    fn quint_session_composition_setup_mixed() -> impl Driver {
        Setup::new()
    }
    #[quint_test(
        spec = "../../specs/agent-runtime/session_composition_trace.qnt",
        main = "session_composition_trace",
        test = "refine_setupInterruptedTest",
        max_samples = 1
    )]
    #[ignore = "needs the quint CLI; run by ci.yml"]
    fn quint_session_composition_setup_interrupted() -> impl Driver {
        Setup::new()
    }
    #[quint_test(
        spec = "../../specs/agent-runtime/session_composition_trace.qnt",
        main = "session_composition_trace",
        test = "refine_setupForeignPolicyTest",
        max_samples = 1
    )]
    #[ignore = "needs the quint CLI; run by ci.yml"]
    fn quint_session_composition_setup_foreign() -> impl Driver {
        Setup::new()
    }
    #[quint_test(
        spec = "../../specs/agent-runtime/session_composition_trace.qnt",
        main = "session_composition_trace",
        test = "refine_setupChosenResetTest",
        max_samples = 1
    )]
    #[ignore = "needs the quint CLI; run by ci.yml"]
    fn quint_session_composition_setup_reset() -> impl Driver {
        Setup::new()
    }
}
