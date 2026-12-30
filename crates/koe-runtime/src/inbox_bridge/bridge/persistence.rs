//! Keep the destination's bridge preferences across library replacements.
use super::{InboxBridgeDiskState, InboxBridgeState};
use koe_client_base::atomic_fs::{read_checked_string, reject_symlink_path, write_atomic_private};
use std::path::Path;

const INBOX_BRIDGE_STATE_FILE: &str = "inbox-bridge.json";

impl InboxBridgeDiskState {
    fn encode(&self) -> Result<Vec<u8>, String> {
        serde_json::to_vec_pretty(self).map_err(|e| format!("序列化收件箱桥接状态失败：{e}"))
    }
}

impl InboxBridgeState {
    pub(crate) fn open(root: &Path) -> Result<Self, String> {
        let path = root.join(INBOX_BRIDGE_STATE_FILE);
        reject_symlink_path(&path).map_err(|e| format!("收件箱桥接状态路径无效：{e}"))?;
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = read_checked_string(&path).map_err(|e| format!("无法读取收件箱桥接状态：{e}"))?;
        let disk: InboxBridgeDiskState =
            serde_json::from_str(&raw).map_err(|e| format!("收件箱桥接状态格式无效：{e}"))?;
        Ok(Self {
            disk,
            ..Self::default()
        })
    }

    // Accepted packs describe the outgoing library, including records whose
    // stable ID also exists in the incoming library with an older transcript.
    pub(crate) fn settings_after_restore(&self) -> Result<Option<Vec<u8>>, String> {
        if self.disk.ingested_keys.is_empty() {
            return Ok(None);
        }
        let mut next = self.disk.clone();
        next.ingested_keys.clear();
        next.encode().map(Some)
    }

    pub(super) fn persist_and_commit(
        &mut self,
        root: &Path,
        next: InboxBridgeDiskState,
    ) -> Result<(), String> {
        let bytes = next.encode()?;
        let path = root.join(INBOX_BRIDGE_STATE_FILE);
        write_atomic_private(&path, &bytes).map_err(|e| format!("保存收件箱桥接状态失败：{e}"))?;
        self.disk = next;
        Ok(())
    }
}
