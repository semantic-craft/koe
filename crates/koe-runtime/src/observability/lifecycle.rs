use serde::Serialize;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LifecycleSnapshotDto {
    keep_awake: bool,
    quit_phase: &'static str,
    message: Option<String>,
}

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

    pub(crate) fn into_dto(self) -> LifecycleSnapshotDto {
        LifecycleSnapshotDto {
            keep_awake: self.keep_awake,
            quit_phase: self.quit_phase,
            message: self.message,
        }
    }
}
