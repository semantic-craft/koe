mod bridge;
mod retention;

pub(crate) use bridge::{InboxBridgeState, InboxPollMode, InboxStepOutcome, InboxSyncDto};
pub(crate) use retention::{RetentionGuardUpdate, RetentionState};

impl crate::KoeRuntime {
    pub(crate) fn inbox_sync_dto(&self, _now: u64) -> InboxSyncDto {
        self.inbox_bridge.dto(
            &self.root,
            self.platform.kind,
            self.retention.effective_days(self.platform.kind),
        )
    }
}
