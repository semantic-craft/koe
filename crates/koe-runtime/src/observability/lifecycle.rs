use serde_json::{json, Value};

#[derive(Default, PartialEq, Eq)]
pub(crate) enum QuitState {
    #[default]
    Running,
    Draining,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct LifecycleState {
    keep_awake: bool,
    quit_phase: &'static str,
    message: Option<String>,
}

impl LifecycleState {
    pub(crate) fn new(keep_awake: bool, quit_phase: &'static str, message: Option<String>) -> Self {
        Self {
            keep_awake,
            quit_phase,
            message,
        }
    }

    pub(crate) fn to_json(&self) -> Value {
        json!({
            "keepAwake": self.keep_awake,
            "quitPhase": self.quit_phase,
            "message": self.message
        })
    }
}
