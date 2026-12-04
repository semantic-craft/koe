//! Runtime-owned DJI transport and charging-case orchestration.
use crate::{KoeRuntime, SpeechEngine};
use chrono::{Datelike, FixedOffset, Local, TimeZone, Timelike};
use koe_client_base::atomic_fs::{reject_symlink_path, write_atomic_private};
use koe_client_services::recording_assets;
use koe_engine::dji::{
    duml::{self, DjiClockTime, DjiEvent, DjiSession, DumlFramer},
    import,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::{Component, Path, PathBuf},
};

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct DjiVolumeDescriptor {
    volume_id: String,
    label: String,
    mount_path: PathBuf,
    is_removable: bool,
    relative_wav_paths: Vec<String>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Outbound {
    seq: u64,
    hex: String,
}
#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Transmitter {
    slot: usize,
    connected: bool,
    battery_level: Option<u8>,
    charging: bool,
    internal_recording: bool,
    float32_recording: bool,
    recording_time_remaining_tenths: Option<u16>,
    input_level: Option<u8>,
}
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct VolumeSnapshot {
    volume_id: String,
    label: String,
    mount_path: PathBuf,
    remembered: bool,
    wav_count: usize,
    last_imported_count: usize,
    last_skipped_count: usize,
    imported_count: usize,
    pending_count: usize,
    last_failed_count: usize,
}
#[derive(PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Telemetry {
    connected: bool,
    product_id: Option<u16>,
    device_name: Option<String>,
    firmware_version: Option<String>,
    rx_battery_level: Option<u8>,
    rx_charging: bool,
    audio_ready: bool,
    status_hint: Option<String>,
    transmitters: Vec<Transmitter>,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DjiSnapshotDto {
    #[serde(flatten)]
    telemetry: Telemetry,
    auto_import_enabled: bool,
    volumes: Vec<VolumeSnapshot>,
    pending_outbound: VecDeque<Outbound>,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
struct Preferences {
    auto_import_enabled: bool,
    remembered: BTreeSet<String>,
    local_imports: BTreeSet<String>,
}
impl Default for Preferences {
    fn default() -> Self {
        Self {
            auto_import_enabled: true,
            remembered: BTreeSet::new(),
            local_imports: BTreeSet::new(),
        }
    }
}

#[derive(Default)]
struct Volume {
    descriptor: Option<DjiVolumeDescriptor>,
    imported: usize,
    skipped: usize,
    failed: usize,
}

#[derive(Default)]
pub(crate) struct DjiRuntime {
    framer: DumlFramer,
    session: DjiSession,
    product_id: Option<u16>,
    clock_queued: bool,
    next_seq: u64,
    pending: VecDeque<Outbound>,
    status_hint: Option<String>,
    preferences: Preferences,
    volumes: BTreeMap<String, Volume>,
}
impl DjiRuntime {
    pub(crate) fn open(root: &Path) -> Result<Self, String> {
        let path = root.join("dji-preferences.json");
        reject_symlink_path(&path).map_err(|e| e.to_string())?;
        let preferences = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| e.to_string())?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Preferences::default(),
            Err(e) => return Err(e.to_string()),
        };
        Ok(Self {
            preferences,
            ..Self::default()
        })
    }
    fn save_preferences(&mut self, root: &Path, next: Preferences) -> Result<(), String> {
        let bytes = serde_json::to_vec(&next).map_err(|e| e.to_string())?;
        write_atomic_private(&root.join("dji-preferences.json"), &bytes)
            .map_err(|e| e.to_string())?;
        self.preferences = next;
        Ok(())
    }
    pub(crate) fn on_usb_connected(&mut self, product_id: u16) {
        self.on_usb_disconnected();
        self.session.set_connected(true);
        self.product_id = Some(product_id);
    }
    pub(crate) fn on_usb_disconnected(&mut self) {
        self.framer.reset();
        self.session = DjiSession::default();
        self.product_id = None;
        self.clock_queued = false;
        self.pending.clear();
        self.status_hint = None;
    }
    pub(crate) fn is_connected(&self) -> bool {
        self.session.connected()
    }
    pub(crate) fn is_audio_ready(&self) -> bool {
        self.session.is_audio_ready()
    }

    /// Returns only sanitized complete frames for the boundary recorder.
    pub(crate) fn ingest_usb_packet(
        &mut self,
        hex: &str,
        now: u64,
        offset: Option<i32>,
    ) -> Result<(bool, String), String> {
        if hex.len() > 2048
            || !hex.len().is_multiple_of(2)
            || !hex.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err("DJI USB 数据格式无效".into());
        }
        if !self.is_connected() {
            return Ok((false, String::new()));
        }
        let bytes = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| "DJI USB 数据格式无效")?;
        let before = self.telemetry(false);
        let mut safe = String::new();
        for frame in self.framer.push(&bytes) {
            if let Some(redacted) = duml::redact_frame(frame.raw()) {
                if let Some(bytes) = redacted.bytes() {
                    safe.push_str(&encode_hex(bytes));
                }
            }
            let update = self.session.ingest(&frame);
            for event in update.events() {
                if let DjiEvent::TxInternalRecordingChanged { slot, active } = event {
                    self.status_hint = Some(format!(
                        "DJI TX{} {}",
                        slot + 1,
                        if *active {
                            "开始内录"
                        } else {
                            "结束内录"
                        }
                    ));
                }
            }
            if !self.clock_queued && frame.src() == 0x5a {
                if let Some(time) = clock_time(now, offset) {
                    self.clock_queued = self.session.queue_command(&duml::encode_set_time(1, time));
                }
            }
        }
        let changed = self.telemetry(false) != before;
        Ok((self.release_outbound(0) || changed, safe))
    }
    fn release_outbound(&mut self, elapsed: u64) -> bool {
        if self.pending.len() >= 16 {
            return false;
        }
        if let Some(bytes) = self.session.drain_ready_outbound(elapsed) {
            self.next_seq = self.next_seq.saturating_add(1);
            self.pending.push_back(Outbound {
                seq: self.next_seq,
                hex: encode_hex(&bytes),
            });
            return true;
        }
        false
    }
    pub(crate) fn ack(&mut self, seq: u64) -> bool {
        let len = self.pending.len();
        self.pending.retain(|p| p.seq > seq);
        len != self.pending.len()
    }
    pub(crate) fn poll(&mut self, elapsed: u64, recording: bool) -> (bool, bool) {
        self.session.set_recording_active(recording);
        let pause = self
            .session
            .poll_elapsed_ms(elapsed)
            .contains(&DjiEvent::AllTransmittersUnavailable);
        (self.release_outbound(elapsed), pause)
    }
    fn telemetry(&self, include_levels: bool) -> Telemetry {
        let (rx, identity) = self.session.receiver();
        Telemetry {
            connected: self.is_connected(),
            product_id: self.product_id,
            device_name: identity.map(|i| i.device_name().to_owned()),
            firmware_version: identity.map(|i| i.firmware_version().to_owned()),
            rx_battery_level: rx.map(|r| r.battery_level()),
            rx_charging: rx.is_some_and(|r| r.charging()),
            audio_ready: self.is_audio_ready(),
            status_hint: self.status_hint.clone(),
            transmitters: (0..4)
                .map(|slot| {
                    let tx = self.session.tx(slot);
                    Transmitter {
                        slot,
                        connected: tx.is_some(),
                        battery_level: tx.map(|t| t.battery_level()),
                        charging: tx.is_some_and(|t| t.charging()),
                        internal_recording: tx.is_some_and(|t| t.internal_recording()),
                        float32_recording: tx.is_some_and(|t| t.float32_recording()),
                        recording_time_remaining_tenths: tx
                            .map(|t| t.recording_time_remaining_tenths()),
                        input_level: if include_levels {
                            self.session.tx_level(slot)
                        } else {
                            None
                        },
                    }
                })
                .collect(),
        }
    }
    pub(crate) fn snapshot(&self) -> DjiSnapshotDto {
        DjiSnapshotDto {
            telemetry: self.telemetry(true),
            auto_import_enabled: self.preferences.auto_import_enabled,
            volumes: self
                .volumes
                .values()
                .filter_map(|v| {
                    let d = v.descriptor.as_ref()?;
                    Some(VolumeSnapshot {
                        volume_id: d.volume_id.clone(),
                        label: d.label.clone(),
                        mount_path: d.mount_path.clone(),
                        remembered: self.preferences.remembered.contains(&d.volume_id),
                        wav_count: d.relative_wav_paths.len(),
                        last_imported_count: v.imported,
                        last_skipped_count: v.skipped,
                        imported_count: v.imported + v.skipped,
                        pending_count: d
                            .relative_wav_paths
                            .len()
                            .saturating_sub(v.imported + v.skipped),
                        last_failed_count: v.failed,
                    })
                })
                .collect(),
            pending_outbound: self.pending.clone(),
        }
    }
    fn set_volumes(&mut self, volumes: Vec<DjiVolumeDescriptor>) -> Vec<String> {
        let remembered: Vec<_> = self.preferences.remembered.iter().cloned().collect();
        let mut previous = std::mem::take(&mut self.volumes);
        let mut auto = Vec::new();
        for d in volumes {
            let candidate = import::VolumeCandidate::new(
                &d.volume_id,
                &d.label,
                d.is_removable,
                d.relative_wav_paths.clone(),
            );
            if d.volume_id.is_empty()
                || import::classify_volume(&candidate, &remembered) == import::VolumeMatch::Ignored
            {
                continue;
            }
            let id = d.volume_id.clone();
            let mut volume = previous.remove(&id).unwrap_or_default();
            if volume.descriptor.as_ref() != Some(&d) {
                volume = Volume::default();
                if self.preferences.auto_import_enabled && self.preferences.remembered.contains(&id)
                {
                    auto.push(id.clone());
                }
            }
            volume.descriptor = Some(d);
            self.volumes.insert(id, volume);
        }
        auto
    }
    fn volume_descriptor(&self, id: &str) -> Option<DjiVolumeDescriptor> {
        self.volumes.get(id)?.descriptor.clone()
    }
    fn complete_import(&mut self, id: &str, imported: usize, skipped: usize, failed: usize) {
        if let Some(volume) = self.volumes.get_mut(id) {
            volume.imported = imported;
            volume.skipped = skipped;
            volume.failed = failed;
        }
    }
    fn note_hint(&mut self, hint: &str) {
        self.status_hint = Some(hint.into());
    }

    pub(crate) fn is_local_import(&self, id: &str) -> bool {
        self.preferences.local_imports.contains(id)
    }
    fn remember_local_import(&mut self, root: &Path, id: &str) -> Result<(), String> {
        let mut next = self.preferences.clone();
        if next.local_imports.insert(id.to_owned()) {
            self.save_preferences(root, next)?;
        }
        Ok(())
    }
    pub(crate) fn remember(&mut self, root: &Path, id: &str) -> Result<(), String> {
        if !self.volumes.contains_key(id) {
            return Err("DJI 充电仓未挂载".into());
        }
        let mut next = self.preferences.clone();
        next.remembered.insert(id.to_owned());
        self.save_preferences(root, next)
    }
    pub(crate) fn set_auto_import(&mut self, root: &Path, enabled: bool) -> Result<(), String> {
        let mut next = self.preferences.clone();
        next.auto_import_enabled = enabled;
        self.save_preferences(root, next)
    }
}

fn encode_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
fn clock_time(now: u64, offset: Option<i32>) -> Option<DjiClockTime> {
    let now = i64::try_from(now).ok()?;
    let t = match offset {
        Some(offset) => FixedOffset::east_opt(offset)?
            .timestamp_opt(now, 0)
            .single()?
            .naive_local(),
        None => Local.timestamp_opt(now, 0).single()?.naive_local(),
    };
    DjiClockTime::new(
        t.year().try_into().ok()?,
        t.month() as u8,
        t.day() as u8,
        t.hour() as u8,
        t.minute() as u8,
        t.second() as u8,
    )
}
fn recording_timestamp(path: &Path, offset: Option<i32>) -> Option<u64> {
    let (y, m, d, h, min, s) =
        import::parse_dji_filename_timestamp(path.file_stem()?.to_str()?)?.components();
    let epoch = if let Some(offset) = offset {
        FixedOffset::east_opt(offset)?
            .with_ymd_and_hms(y.into(), m.into(), d.into(), h.into(), min.into(), s.into())
            .earliest()?
            .timestamp()
    } else {
        Local
            .with_ymd_and_hms(y.into(), m.into(), d.into(), h.into(), min.into(), s.into())
            .earliest()?
            .timestamp()
    };
    epoch.try_into().ok()
}
fn safe_wav(root: &Path, relative: &str) -> Result<PathBuf, String> {
    let relative = Path::new(relative);
    if !root.is_absolute()
        || relative
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
        || !relative
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("wav"))
    {
        return Err("DJI 录音路径无效".into());
    }
    reject_symlink_path(root).map_err(|e| e.to_string())?;
    let mut path = root.to_path_buf();
    for component in relative.components() {
        path.push(component);
        reject_symlink_path(&path).map_err(|e| e.to_string())?;
    }
    Ok(path)
}

impl KoeRuntime {
    pub(crate) fn dji_volumes_changed(
        &mut self,
        volumes: Vec<DjiVolumeDescriptor>,
        now: u64,
    ) -> Result<(), String> {
        let auto = self.dji.set_volumes(volumes);
        if !self.is_quitting() {
            for id in auto {
                self.import_dji_volume(&id, now)?;
            }
        }
        Ok(())
    }
    pub(crate) fn import_dji_volume(&mut self, id: &str, now: u64) -> Result<(), String> {
        if self.env.is_replay_mode() {
            return Ok(());
        }
        let descriptor = self.dji.volume_descriptor(id).ok_or("DJI 充电仓未挂载")?;
        let offset = self.env.tz_offset_secs();
        let mut paths: Vec<_> = descriptor
            .relative_wav_paths
            .iter()
            .map(|r| safe_wav(&descriptor.mount_path, r))
            .collect();
        paths.sort_by_key(|p| {
            p.as_ref()
                .ok()
                .map(|p| (recording_timestamp(p, offset), p.clone()))
        });
        let mut imported = 0;
        let mut skipped = 0;
        let mut failed = 0;
        for path in paths {
            let Ok(path) = path else {
                failed += 1;
                continue;
            };
            let Ok(record) = recording_assets::import_recording(&self.root, &path, now) else {
                failed += 1;
                continue;
            };
            if self.workspace().record(&record.id).is_some() {
                skipped += 1;
                continue;
            }
            let created = recording_timestamp(&path, offset).unwrap_or(record.created_at);
            let engine = self
                .workspace()
                .provider_configuration()
                .speech_engine
                .clone();
            let local = matches!(
                engine,
                SpeechEngine::AppleSpeech | SpeechEngine::Downloaded(_)
            );
            let record_id = record.id;
            if local {
                self.dji.remember_local_import(&self.root, &record_id)?;
            }
            self.commit(|w| {
                w.insert_record(
                    record_id.clone(),
                    record.title,
                    koe_engine::product::RecordOrigin::ImportedAudio,
                    0,
                    created,
                    record.duration_ms,
                )?;
                if local {
                    w.bind_speech_engine(&record_id, engine)?;
                }
                Ok(())
            })?;
            if local {
                self.auto_transcribe.insert(record_id);
            }
            imported += 1;
        }
        if imported + skipped > 0 {
            self.dji.remember(&self.root, id)?;
        }
        self.dji.complete_import(id, imported, skipped, failed);
        if imported > 0 {
            self.refresh_audio_storage_summary();
        }
        if failed > 0 {
            self.notice = Some(format!(
                "DJI 导入 {} 个，跳过 {} 个，拒绝或失败 {} 个",
                imported, skipped, failed
            ));
        }
        Ok(())
    }
}

impl KoeRuntime {
    pub(crate) fn dispatch_dji_packet(&mut self, hex: &str, now: u64) -> String {
        let entry = self.enter_runtime_step(now);
        let now = if now == 0 {
            self.env.clock().now_sec()
        } else {
            now
        };
        let (changed, safe) = match self
            .dji
            .ingest_usb_packet(hex, now, self.env.tz_offset_secs())
        {
            Ok(result) => result,
            Err(error) => {
                self.set_error(error);
                (false, String::new())
            }
        };
        self.finish_runtime_step(entry, changed);
        if !safe.is_empty() {
            self.flight_recorder.record(
                crate::RuntimeInput::DispatchJson {
                    command: serde_json::json!({"type":"dji_usb_packet","hex":safe}),
                    now,
                },
                self.generation,
            );
        }
        self.snapshot_json(now)
    }
    pub(crate) fn poll_dji(&mut self, elapsed: u64) -> bool {
        use crate::capture::microphone::Phase;
        let recording = self.active_capture.microphone().is_some_and(|m| {
            matches!(m.phase, Phase::Starting | Phase::Recording) && m.uses_dji_input()
        });
        let (changed, pause) = self.dji.poll(elapsed, recording);
        if pause {
            let hint = if self.pause_microphone().is_ok() {
                "DJI 发射器在充电仓中，已暂停录音，避免录空"
            } else {
                "DJI 发射器在充电仓中，当前无法暂停录音，请检查音源"
            };
            self.notice = Some(hint.into());
            self.dji.note_hint(hint);
        }
        changed || pause
    }
}
