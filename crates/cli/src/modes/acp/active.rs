//! A running prompt supplies both its event stream and the destination of live controls.
use sawyer_agent::{
    composition::{DisplayEvents, RunStream},
    native_admission::RunControl,
};

pub(super) trait ActivePrompt {
    type Events: DisplayEvents;

    fn events(&mut self) -> &mut Self::Events;
    fn submit(&mut self, control: RunControl) -> Result<(), String>;
}

impl ActivePrompt for RunStream {
    type Events = Self;

    fn events(&mut self) -> &mut Self {
        self
    }

    fn submit(&mut self, control: RunControl) -> Result<(), String> {
        self.submit_control(control)
            .map(|_| ())
            .map_err(|error| error.to_string())
    }
}

#[cfg(test)]
#[path = "active_tests.rs"]
mod platform_tests;
