use crate::*;
use koe_engine::session::TransferPhaseTag;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AudioInputTransport {
    Bluetooth,
    Usb,
    BuiltIn,
    External,
}

impl AudioInputTransport {
    pub(crate) fn badge(
        &self,
        platform: &crate::workspace::platform::HostPlatformProfile,
    ) -> String {
        match self {
            Self::Bluetooth => platform.bluetooth_label(),
            Self::Usb => "USB 外接".into(),
            Self::BuiltIn => "本机内置".into(),
            Self::External => "音频输入".into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct AudioInputDescriptor {
    pub id: String,
    pub name: String,
    pub transport: AudioInputTransport,
    #[serde(default)]
    pub is_default: bool,
}

pub(crate) fn is_dji_mic_input(input: &AudioInputDescriptor) -> bool {
    input.transport == AudioInputTransport::Usb
        && (input.name.to_ascii_lowercase().contains("wireless mic rx")
            || ["2ca3:4015", "2ca3:4115"].iter().any(|id| input.id.to_ascii_lowercase().contains(id)))
}

fn is_virtual_loopback_input(input: &AudioInputDescriptor) -> bool {
    // CoreAudio reports virtual and aggregate devices to the runtime as External.
    if input.transport != AudioInputTransport::External {
        return false;
    }
    let name = input.name.to_ascii_lowercase();
    [
        "blackhole",
        "soundflower",
        "loopback audio",
        "vb-cable",
        "vb-audio virtual cable",
        "background music",
        "existential audio",
        "zoomaudiodevice",
        "teams audio",
        "microsoft teams audio",
        "obs virtual",
        "multi-output",
        "aggregate",
    ]
    .iter()
    .any(|prefix| {
        name.strip_prefix(prefix)
            .is_some_and(|suffix| !suffix.starts_with(|ch: char| ch.is_ascii_alphabetic()))
    })
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum CaptureSourcePreference {
    #[default]
    Auto,
    Dji,
    Bean,
    SystemDefault,
    CoreAudioInput(String),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct AudioStorageSummary {
    pub total_bytes: u64,
    pub file_count: u64,
}

impl AudioStorageSummary {
    pub(crate) fn scan(audio_dir: &Path) -> Self {
        match std::fs::read_dir(audio_dir) {
            Ok(entries) => entries.flatten().fold(Self::default(), |mut acc, entry| {
                let path = entry.path();
                let is_saved_asset = path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| matches!(ext, "wav" | "opus"));
                if is_saved_asset {
                    if let Ok(meta) = entry.metadata() {
                        if meta.is_file() {
                            acc.total_bytes = acc.total_bytes.saturating_add(meta.len());
                            acc.file_count = acc.file_count.saturating_add(1);
                        }
                    }
                }
                acc
            }),
            Err(_) => Self::default(),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct CaptureStudioState {
    pub preference: CaptureSourcePreference,
    pub inputs: Vec<AudioInputDescriptor>,
    /// Mac meeting and quick-note captures add a system audio lane; local mic only by default.
    pub include_system_audio: bool,
    pub audio_storage: AudioStorageSummary,
}

pub(crate) struct CaptureSelection {
    pub source: String,
    pub input_id: String,
    pub label: String,
    pub badge: String,
    mode: &'static str,
    pub(crate) active_source: Option<String>,
    pub can_start: bool,
}

impl KoeRuntime {
    pub(crate) fn is_bean_meeting_recording(&self) -> bool {
        self.device.session.device_recording_active
            || self.device.awaiting_stop
            || matches!(
                self.device.session.transfer.phase,
                TransferPhaseTag::StreamingRealtime
            )
    }

    pub(crate) fn sync_audio_inputs(
        &mut self,
        raw: Vec<AudioInputDescriptor>,
    ) -> Result<(), String> {
        if raw.len() > 64 {
            return Err("音频输入设备数量超过上限".into());
        }
        let mut seen_ids = BTreeSet::new();
        let mut seen_default = false;
        let mut cleaned = Vec::with_capacity(raw.len());
        for item in raw {
            let id = item.id.trim().to_string();
            if id.is_empty() || id.len() > 256 {
                return Err("音频输入设备标识无效".into());
            }
            if !seen_ids.insert(id.clone()) {
                continue;
            }
            let trimmed_name = item.name.trim();
            let name = if trimmed_name.is_empty() {
                id.clone()
            } else {
                trimmed_name.to_string()
            };
            let is_default = if item.is_default && !seen_default {
                seen_default = true;
                true
            } else {
                false
            };
            cleaned.push(AudioInputDescriptor {
                id,
                name,
                transport: item.transport,
                is_default,
            });
        }
        cleaned.sort_by(|a, b| {
            (
                a.transport != AudioInputTransport::Bluetooth,
                !a.is_default,
                &a.name,
                &a.id,
            )
                .cmp(&(
                    b.transport != AudioInputTransport::Bluetooth,
                    !b.is_default,
                    &b.name,
                    &b.id,
                ))
        });
        self.capture_studio.inputs = cleaned;
        if let CaptureSourcePreference::CoreAudioInput(uid) = &self.capture_studio.preference {
            if !self.capture_studio.inputs.iter().any(|i| i.id == *uid) {
                self.capture_studio.preference = CaptureSourcePreference::Auto;
            }
        }
        Ok(())
    }

    pub(crate) fn refresh_audio_storage_summary(&mut self) {
        self.device.invalidate_audio_inventory_cache();
        let audio_dir = self.root.join("audio");
        self.capture_studio.audio_storage = AudioStorageSummary::scan(&audio_dir);
    }

    pub(crate) fn dji_audio_input(&self) -> Option<&AudioInputDescriptor> {
        self.capture_studio
            .inputs
            .iter()
            .find(|i| is_dji_mic_input(i))
    }

    pub(crate) fn dji_ready(&self) -> bool {
        self.dji.is_audio_ready() && self.dji_audio_input().is_some()
    }

    pub(crate) fn select_capture_source(&mut self, source: &str) -> Result<(), String> {
        if self.active_capture.has_microphone() || self.is_bean_meeting_recording() {
            return Err("正在录音中，请先停止当前录音再切换音源".into());
        }
        match source.trim() {
            "dji" => self.capture_studio.preference = CaptureSourcePreference::Dji,
            "bean" => self.capture_studio.preference = CaptureSourcePreference::Bean,
            "auto" => self.capture_studio.preference = CaptureSourcePreference::Auto,
            "system_default" | "" => {
                self.capture_studio.preference = CaptureSourcePreference::SystemDefault;
            }
            s => {
                let uid = s.strip_prefix("input:").unwrap_or(s);
                if uid.is_empty() || uid.len() > 256 {
                    return Err("音频输入设备标识无效".into());
                }
                if !self.capture_studio.inputs.iter().any(|i| i.id == uid) {
                    return Err("所选输入设备已不可用，请刷新后重试".into());
                }
                self.capture_studio.preference =
                    CaptureSourcePreference::CoreAudioInput(uid.to_string());
            }
        }
        Ok(())
    }

    pub(crate) fn set_capture_system_audio(&mut self, enabled: bool) -> Result<(), String> {
        if enabled && !self.platform.supports_system_audio {
            return Err("当前平台不支持录制系统音频".into());
        }
        if self.active_capture.has_microphone() || self.is_bean_meeting_recording() {
            return Err("正在录音中，请先停止当前录音再切换系统音频".into());
        }
        self.capture_studio.include_system_audio = enabled;
        Ok(())
    }

    pub(crate) fn capture_selection(&self) -> CaptureSelection {
        self.capture_selection_for(&self.capture_studio.preference)
    }

    pub(crate) fn capture_selection_for(&self, preference: &CaptureSourcePreference) -> CaptureSelection {
        let device_name = self
            .device
            .device_name
            .clone()
            .unwrap_or_else(|| "Soundcore Work".to_string());
        let inputs = &self.capture_studio.inputs;
        let bean_recording = self.is_bean_meeting_recording();
        let active_mic = self.active_capture.active_mic_source();
        let active_source = if bean_recording {
            Some("bean".to_string())
        } else {
            active_mic.map(|(input_id, uses_dji)| {
                if uses_dji {
                    "dji".to_string()
                } else if input_id.is_empty() {
                    "system_default".to_string()
                } else {
                    format!("input:{input_id}")
                }
            })
        };

        let bean_ready = self.device.is_connected() && !self.is_device_busy();

        let avoid_dji = self.dji.is_connected() && !self.dji.is_audio_ready();
        let available = || inputs.iter().filter(|i| !avoid_dji || !is_dji_mic_input(i));
        let resolve_auto = || -> (String, String, String, String) {
            if let Some(dji) = inputs
                .iter()
                .find(|i| self.dji.is_audio_ready() && is_dji_mic_input(i))
            {
                (
                    "dji".into(),
                    dji.id.clone(),
                    self.dji.display_name(),
                    "DJI 专属".into(),
                )
            } else if let Some(input) = available()
                .min_by_key(|i| {
                    (
                        is_virtual_loopback_input(i),
                        i.transport != AudioInputTransport::Bluetooth,
                        !i.is_default,
                        i.transport != AudioInputTransport::BuiltIn,
                    )
                })
                .filter(|i| !bean_ready || !is_virtual_loopback_input(i))
            {
                (
                    format!("input:{}", input.id),
                    input.id.clone(),
                    input.name.clone(),
                    input.transport.badge(&self.platform),
                )
            } else if bean_ready {
                (
                    "bean".into(),
                    String::new(),
                    device_name.clone(),
                    "录音豆".into(),
                )
            } else {
                (
                    "system_default".into(),
                    String::new(),
                    "系统默认麦克风".into(),
                    "系统默认".into(),
                )
            }
        };

        let (selected_source, selected_input_id, selected_label, selected_badge, selection_mode) =
            if bean_recording {
                (
                    "bean".to_string(),
                    String::new(),
                    device_name,
                    "录音豆".to_string(),
                    "active",
                )
            } else if let Some((active_input_id, uses_dji)) = active_mic {
                if uses_dji {
                    (
                        "dji".into(),
                        active_input_id.to_string(),
                        self.dji.display_name(),
                        "DJI 专属".into(),
                        "active",
                    )
                } else if active_input_id.is_empty() {
                    if let Some(def) = inputs.iter().find(|i| i.is_default) {
                        (
                            "system_default".into(),
                            String::new(),
                            def.name.clone(),
                            def.transport.badge(&self.platform),
                            "active",
                        )
                    } else {
                        (
                            "system_default".into(),
                            String::new(),
                            "系统默认麦克风".into(),
                            "系统默认".into(),
                            "active",
                        )
                    }
                } else if let Some(found) = inputs.iter().find(|i| i.id == active_input_id) {
                    (
                        format!("input:{}", found.id),
                        found.id.clone(),
                        found.name.clone(),
                        found.transport.badge(&self.platform),
                        "active",
                    )
                } else {
                    (
                        format!("input:{active_input_id}"),
                        active_input_id.to_string(),
                        self.platform.mic_label(),
                        "音频输入".into(),
                        "active",
                    )
                }
            } else {
                match preference {
                    CaptureSourcePreference::Auto => {
                        let (s, id, lbl, bdg) = resolve_auto();
                        (s, id, lbl, bdg, "auto")
                    }
                    CaptureSourcePreference::Dji => {
                        let input_id = self
                            .dji_audio_input()
                            .map(|d| d.id.clone())
                            .unwrap_or_default();
                        (
                            "dji".into(),
                            input_id,
                            self.dji.display_name(),
                            "DJI 专属".into(),
                            "manual",
                        )
                    }
                    CaptureSourcePreference::Bean => (
                        "bean".into(),
                        String::new(),
                        device_name,
                        "录音豆".into(),
                        "manual",
                    ),
                    CaptureSourcePreference::SystemDefault => {
                        if let Some(def) = inputs.iter().find(|i| i.is_default) {
                            (
                                "system_default".into(),
                                String::new(),
                                def.name.clone(),
                                def.transport.badge(&self.platform),
                                "manual",
                            )
                        } else {
                            (
                                "system_default".into(),
                                String::new(),
                                "系统默认麦克风".into(),
                                "系统默认".into(),
                                "manual",
                            )
                        }
                    }
                    CaptureSourcePreference::CoreAudioInput(uid) => {
                        if let Some(found) = inputs.iter().find(|i| i.id == *uid) {
                            (
                                format!("input:{}", found.id),
                                found.id.clone(),
                                found.name.clone(),
                                found.transport.badge(&self.platform),
                                "manual",
                            )
                        } else {
                            let (s, id, lbl, bdg) = resolve_auto();
                            (s, id, lbl, bdg, "auto")
                        }
                    }
                }
            };

        let system_default_uses_avoided_dji = avoid_dji
            && selected_source == "system_default"
            && (inputs
                .iter()
                .find(|i| i.is_default)
                .is_some_and(is_dji_mic_input)
                || available().next().is_none());

        let can_start =
            if self.is_quitting() || self.store.requires_reopen() || active_source.is_some() {
                false
            } else if selected_source == "bean" {
                bean_ready
            } else if selected_source == "dji" {
                self.dji_ready()
            } else {
                !system_default_uses_avoided_dji
            };

        CaptureSelection {
            source: selected_source,
            input_id: selected_input_id,
            label: selected_label,
            badge: selected_badge,
            mode: selection_mode,
            active_source,
            can_start,
        }
    }

    pub(crate) fn capture_studio_json(&self, selection: &CaptureSelection) -> Value {
        let inputs_json: Vec<Value> = self.capture_studio.inputs
            .iter()
            .map(|input| {
                json!({
                    "id": input.id,
                    "sourceKey": format!("input:{}", input.id),
                    "name": input.name,
                    "transport": input.transport,
                    "badge": input.transport.badge(&self.platform),
                    "isDefault": input.is_default,
                    "isDji": is_dji_mic_input(input),
                })
            })
            .collect();

        let audio_dir = self.root.join("audio");
        let audio_storage = self.capture_studio.audio_storage;

        json!({
            "selectedSource": selection.source,
            "selectedInputId": selection.input_id,
            "selectedLabel": selection.label,
            "selectedBadge": selection.badge,
            "selectionMode": selection.mode,
            "activeSource": selection.active_source,
            "canStart": selection.can_start,
            "includeSystemAudio": self.platform.supports_system_audio && self.capture_studio.include_system_audio,
            "canIncludeSystemAudio": self.platform.supports_system_audio && selection.source != "bean",
            "inputs": inputs_json,
            "audioStorage": {
                "path": audio_dir.to_string_lossy(),
                "totalBytes": audio_storage.total_bytes,
                "fileCount": audio_storage.file_count,
            },
        })
    }
}
