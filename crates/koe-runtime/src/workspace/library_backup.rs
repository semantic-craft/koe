//! One library job at a time. Workers only read or build private candidates.
//! Only the serialized runtime can install a confirmed, still-current restore.
use crate::KoeRuntime;
use koe_client_base::atomic_fs::{read_private_regular_file, write_atomic_private};
use koe_client_services::product_store::{
    library_backup::{
        self, BackupEntry, LibrarySource, PreparedRestore, RestoreTarget, VerifiedRestore,
    },
    RecordQuery, StoreError,
};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::thread::JoinHandle;

const POLICY: &str = "library-backup-settings.json";
const BUSY: &str = "录音库正在处理其他操作，请稍后再试";
const IDLE: &str = "请在录音、回听、传输和分析结束后再操作";
const STALE: &str = "恢复预检已过期，请重新校验备份";

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Policy {
    interval_days: u32,
    keep_count: u32,
    include_audio: bool,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            interval_days: 0,
            keep_count: 3,
            include_audio: true,
        }
    }
}

impl Policy {
    fn valid(&self) -> bool {
        matches!(self.interval_days, 0 | 1 | 7 | 30) && (1..=30).contains(&self.keep_count)
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BackupDto<'a> {
    #[serde(flatten)]
    policy: Policy,
    busy: bool,
    status: &'a str,
    last_success_epoch_sec: u64,
    entries: &'a [BackupEntry],
    preview: Option<Preview<'a>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Preview<'a> {
    token: &'a str,
    created_epoch_sec: u64,
    record_count: usize,
    audio_count: usize,
    include_audio: bool,
    current_record_count: usize,
}

enum Completed {
    Created(BackupEntry),
    Preview(PreparedRestore),
    Install(VerifiedRestore),
}

type JobResult = Result<Completed, StoreError>;

#[derive(Default)]
pub(crate) struct LibraryBackup {
    policy: Policy,
    entries: Vec<BackupEntry>,
    status: String,
    retry_after: u64,
    job: Option<JoinHandle<JobResult>>,
    preview: Option<PreparedRestore>,
}

impl Drop for LibraryBackup {
    fn drop(&mut self) {
        // Join before the runtime drops the exclusive workspace lock.
        if let Some(job) = self.job.take() {
            match job.join() {
                Ok(Ok(Completed::Preview(prepared))) => {
                    let _ = prepared.cancel();
                }
                Ok(Ok(Completed::Install(verified))) => {
                    let _ = verified.cancel();
                }
                _ => {}
            }
        }
        if let Some(prepared) = self.preview.take() {
            let _ = prepared.cancel();
        }
    }
}

impl LibraryBackup {
    pub(crate) fn open(root: &Path) -> Self {
        let mut state = Self::default();
        match read_private_regular_file(&root.join(POLICY), 4096) {
            Ok(bytes) => match serde_json::from_slice::<Policy>(&bytes) {
                Ok(policy) if policy.valid() => state.policy = policy,
                _ => state.status = "备份设置不可读，已暂停自动备份".into(),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => state.status = "无法读取备份设置，已暂停自动备份".into(),
        }
        match library_backup::list(root) {
            Ok(entries) => state.entries = entries,
            Err(e) => {
                state.status = e.to_string();
                state.policy.interval_days = 0;
            }
        }
        state
    }

    fn latest(&self) -> u64 {
        self.entries.first().map_or(0, |e| e.created_epoch_sec)
    }

    pub(crate) fn dto(&self) -> BackupDto<'_> {
        BackupDto {
            policy: self.policy,
            busy: self.busy(),
            status: &self.status,
            last_success_epoch_sec: self.latest(),
            entries: &self.entries,
            preview: self.preview.as_ref().map(|p| Preview {
                token: &p.token,
                created_epoch_sec: p.entry.created_epoch_sec,
                record_count: p.entry.record_count,
                audio_count: p.entry.audio_count,
                include_audio: p.entry.include_audio,
                current_record_count: p.current_record_count,
            }),
        }
    }

    pub(crate) fn busy(&self) -> bool {
        self.job.is_some()
    }

    pub(crate) fn next_delay(&self, now: u64) -> Option<u64> {
        if let Some(job) = &self.job {
            return Some(if job.is_finished() { 0 } else { 250 });
        }
        if self.policy.interval_days == 0 || self.preview.is_some() {
            return None;
        }
        let due = self
            .latest()
            .saturating_add(u64::from(self.policy.interval_days) * 86400)
            .max(self.retry_after);
        Some(due.saturating_sub(now).saturating_mul(1000))
    }

    fn available(&self) -> Result<(), String> {
        if self.busy() {
            return Err(BUSY.into());
        }
        if self.preview.is_some() {
            return Err("请先完成或取消恢复预检".into());
        }
        Ok(())
    }

    fn created(&mut self, root: &Path, entry: BackupEntry) -> Result<(), String> {
        let scheduled = entry.scheduled;
        self.entries.insert(0, entry);
        self.entries
            .sort_by(|a, b| (b.created_epoch_sec, &b.id).cmp(&(a.created_epoch_sec, &a.id)));
        self.status = if scheduled {
            "自动备份已完成"
        } else {
            "本机备份已完成"
        }
        .into();
        self.retry_after = 0;
        if scheduled {
            let mut keep = self.policy.keep_count;
            let mut i = 0;
            while i < self.entries.len() {
                if self.entries[i].scheduled {
                    if keep == 0 {
                        library_backup::delete(root, &self.entries[i].id)
                            .map_err(|e| format!("新备份已完成，旧自动备份清理失败。{e}"))?;
                        self.entries.remove(i);
                        continue;
                    }
                    keep -= 1;
                }
                i += 1;
            }
        }
        Ok(())
    }
}

impl KoeRuntime {
    fn library_idle(&self) -> bool {
        !self.is_quitting()
            && !self.readonly_fast
            && !self.env.is_replay_mode()
            && self.capture.view().is_idle
            && !self.selection.playback.playing
            && self.quit_blocker_codes().is_empty()
    }

    fn start_library_job(
        &mut self,
        status: &str,
        work: impl FnOnce() -> JobResult + Send + 'static,
    ) -> Result<(), String> {
        let wake = self.wakeup_signal();
        let job = std::thread::Builder::new()
            .name("koe-library".into())
            .spawn(move || {
                let result = work();
                wake.notify();
                result
            })
            .map_err(|_| "无法启动备份任务")?;
        self.library_backup.job = Some(job);
        self.library_backup.status = status.into();
        Ok(())
    }

    pub(crate) fn configure_library_backup(
        &mut self,
        interval_days: u32,
        keep_count: u32,
        include_audio: bool,
    ) -> Result<(), String> {
        self.library_backup.available()?;
        let policy = Policy {
            interval_days,
            keep_count,
            include_audio,
        };
        if !policy.valid() {
            return Err("请选择有效的备份周期和保留份数".into());
        }
        let bytes = serde_json::to_vec(&policy).map_err(|e| e.to_string())?;
        write_atomic_private(&self.root.join(POLICY), &bytes).map_err(|_| "无法保存备份设置")?;
        self.library_backup.policy = policy;
        self.library_backup.retry_after = 0;
        self.library_backup.status.clear();
        Ok(())
    }

    pub(crate) fn create_library_backup(
        &mut self,
        now: u64,
        scheduled: bool,
    ) -> Result<(), String> {
        self.library_backup.available()?;
        if !self.library_idle() {
            return Err(IDLE.into());
        }
        let source =
            LibrarySource::capture(&self.store, self.retention.incomplete_transcription_ids())
                .map_err(|e| e.to_string())?;
        let include_audio = self.library_backup.policy.include_audio;
        let now = self.effective_now_sec(now);
        self.start_library_job("正在备份录音库", move || {
            source
                .create(now, scheduled, include_audio)
                .map(Completed::Created)
        })
    }

    pub(crate) fn delete_library_backup(&mut self, id: &str) -> Result<(), String> {
        self.library_backup.available()?;
        if !self.library_backup.entries.iter().any(|e| e.id == id) {
            return Err("没有找到这份备份".into());
        }
        library_backup::delete(&self.root, id).map_err(|e| e.to_string())?;
        self.library_backup.entries.retain(|e| e.id != id);
        self.library_backup.status = "已删除本机备份".into();
        Ok(())
    }

    pub(crate) fn preview_library_restore(&mut self, path: &str) -> Result<(), String> {
        self.library_backup.available()?;
        if !self.library_idle() {
            return Err(IDLE.into());
        }
        let path = PathBuf::from(path);
        if !path.is_absolute() {
            return Err("请选择备份文件".into());
        }
        let nonce = self.env.next_nonce().to_string();
        let target = RestoreTarget::try_from(&self.store).map_err(|e| e.to_string())?;
        self.start_library_job("正在校验备份并重建索引", move || {
            target.prepare(&path, &nonce).map(Completed::Preview)
        })
    }

    pub(crate) fn cancel_library_restore(&mut self) -> Result<(), String> {
        if self.library_backup.busy() {
            return Err(BUSY.into());
        }
        if let Some(preview) = self.library_backup.preview.take() {
            preview.cancel().map_err(|e| e.to_string())?;
        }
        self.library_backup.status = "已取消恢复，当前录音库未更改".into();
        Ok(())
    }

    pub(crate) fn confirm_library_restore(&mut self, token: &str) -> Result<(), String> {
        if self.library_backup.busy() {
            return Err(BUSY.into());
        }
        if !self.library_idle() {
            return Err(IDLE.into());
        }
        let preview = self
            .library_backup
            .preview
            .as_ref()
            .filter(|p| p.token == token)
            .ok_or(STALE)?;
        let settings = self
            .retention
            .settings_after_restore(self.last_now_sec, &preview.incomplete_transcription_ids)?;
        let inbox = self.inbox_bridge.settings_after_restore()?;
        let prepared = self.library_backup.preview.take().ok_or(STALE)?;
        self.start_library_job("正在复核并恢复录音库", move || {
            prepared
                .with_local_settings(&settings, inbox.as_deref())?
                .verify()
                .map(Completed::Install)
        })
    }

    fn finish_library_job(&mut self, done: Completed) -> Result<(), String> {
        match done {
            Completed::Created(entry) => self.library_backup.created(&self.root, entry)?,
            Completed::Preview(preview) => {
                self.library_backup.preview = Some(preview);
                self.library_backup.status = "备份校验通过，请确认是否替换当前录音库".into();
            }
            Completed::Install(verified) => {
                if !self.library_idle() {
                    let _ = verified.cancel();
                    return Err(IDLE.into());
                }
                self.listening.flush();
                self.store
                    .install_library(verified)
                    .map_err(|e| e.to_string())?;
                self.store.set_hydrated_cache_capacity(16);
                self.selection = Default::default();
                self.projection_cache = Default::default();
                self.undo_trash = None;
                self.confirm_tokens = Default::default();
                self.listening = crate::capture::ListeningState::open(&self.root);
                self.retention = crate::inbox_bridge::RetentionState::open(&self.root)?;
                self.inbox_bridge = crate::inbox_bridge::InboxBridgeState::open(&self.root)?;
                let custody = self.device.reset_library_custody(&self.root);
                self.processing.reset_library_state(&self.root)?;
                self.refresh_audio_storage_summary();
                custody?;
                self.library_backup.status = "录音库已恢复".into();
                self.notice = Some("录音库已恢复".into());
            }
        }
        Ok(())
    }

    pub(crate) fn poll_library_backup(&mut self, now: u64) -> bool {
        if self.library_backup.next_delay(now) != Some(0) {
            return false;
        }
        let result = if let Some(job) = self.library_backup.job.take() {
            job.join()
                .map_err(|_| "备份任务意外中止".to_owned())
                .and_then(|result| result.map_err(|e| e.to_string()))
                .and_then(|done| self.finish_library_job(done))
        } else {
            if !self.library_idle() || self.store.query_headers(RecordQuery::All).is_empty() {
                self.library_backup.retry_after = now.saturating_add(60);
                return false;
            }
            self.create_library_backup(now, true)
        };
        if let Err(error) = result {
            self.library_backup.status.clone_from(&error);
            self.library_backup.retry_after = now.saturating_add(3600);
            self.set_error(error);
        }
        true
    }
}
