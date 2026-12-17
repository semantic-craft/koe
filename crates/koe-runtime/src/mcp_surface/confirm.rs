use std::collections::VecDeque;

use koe_engine::hash::sha256_hex;
use serde_json::{json, Map, Value};

use super::blocking::{ensure_allowed_keys, optional_str, optional_u64, required_str};
use super::{McpToolCallState, McpToolError};
use crate::{projection, KoeRuntime, RecordQuery};

const CONFIRM_TOKEN_TTL_SECS: u64 = 60;
const MAX_CONFIRM_TOKENS: usize = 32;
const CONFIRM_TOKEN_PREFIX: &str = "koe-confirm-";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::mcp_surface) enum DestructiveOperation {
    PurgeRecord,
    EmptyTrash,
    CleanVerifiedVolume,
}

impl DestructiveOperation {
    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "purge_record" => Some(Self::PurgeRecord),
            "empty_trash" => Some(Self::EmptyTrash),
            "clean_verified_volume" => Some(Self::CleanVerifiedVolume),
            _ => None,
        }
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::PurgeRecord => "purge_record",
            Self::EmptyTrash => "empty_trash",
            Self::CleanVerifiedVolume => "clean_verified_volume",
        }
    }
}

#[derive(Clone, Debug)]
struct ConfirmTokenEntry {
    token: String,
    operation: DestructiveOperation,
    target_hash: String,
    target_count: usize,
    issued_at_epoch_sec: u64,
    expires_at_epoch_sec: u64,
}

#[derive(Default)]
pub(crate) struct ConfirmTokenStore {
    entries: VecDeque<ConfirmTokenEntry>,
}

impl ConfirmTokenStore {
    fn prune_expired(&mut self, now: u64) {
        self.entries
            .retain(|entry| now <= entry.expires_at_epoch_sec);
    }

    fn issue(
        &mut self,
        token: String,
        operation: DestructiveOperation,
        target_hash: String,
        target_count: usize,
        now: u64,
    ) -> u64 {
        self.prune_expired(now);
        while self.entries.len() >= MAX_CONFIRM_TOKENS {
            let _ = self.entries.pop_front();
        }
        let expires_at_epoch_sec = now.saturating_add(CONFIRM_TOKEN_TTL_SECS);
        self.entries.push_back(ConfirmTokenEntry {
            token,
            operation,
            target_hash,
            target_count,
            issued_at_epoch_sec: now,
            expires_at_epoch_sec,
        });
        expires_at_epoch_sec
    }

    fn take_entry(&mut self, token: &str) -> Option<ConfirmTokenEntry> {
        let trimmed = token.trim();
        if trimmed.is_empty() {
            return None;
        }
        let mut matched_idx = None;
        for (idx, entry) in self.entries.iter().enumerate() {
            if constant_time_eq(entry.token.as_bytes(), trimmed.as_bytes()) {
                matched_idx = Some(idx);
            }
        }
        matched_idx.and_then(|idx| self.entries.remove(idx))
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn encode_hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(char::from(HEX[usize::from(byte >> 4)]));
        out.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    out
}

fn push_hash_field(buf: &mut Vec<u8>, field: &[u8]) {
    buf.extend_from_slice(&(field.len() as u64).to_be_bytes());
    buf.extend_from_slice(field);
}

struct LiveTargetSnapshot {
    target_hash: String,
    target_count: usize,
    targets: Vec<Value>,
    summary: String,
    internal_dji_token: Option<String>,
}

impl KoeRuntime {
    fn generate_confirm_token(&self) -> Result<String, String> {
        let mut random_bytes = [0u8; 24];
        self.env
            .fill_random(&mut random_bytes)
            .map_err(|_| "无法生成安全确认令牌".to_owned())?;
        Ok(format!(
            "{CONFIRM_TOKEN_PREFIX}{}",
            encode_hex_lower(&random_bytes)
        ))
    }

    fn resolve_confirm_now(&self, now: u64) -> u64 {
        self.env.effective_now(now, self.last_now_sec)
    }

    fn resolve_purge_record_target(
        &self,
        record_id: &str,
        now: u64,
    ) -> Result<LiveTargetSnapshot, String> {
        let header = self
            .record_header(record_id)
            .ok_or_else(|| "记录不存在".to_owned())?;
        if !header.is_trashed() {
            return Err("记录不在回收站中，请先移入回收站后再永久删除".into());
        }
        self.ensure_record_deletable(record_id)?;
        let trashed_at_ms = header.retention().trashed_at_ms().unwrap_or(0);
        let expires_at_ms = header.retention().expires_at_ms();
        let remaining_days = projection::trash_remaining_days(header, now);
        let mut canonical = Vec::new();
        push_hash_field(&mut canonical, b"purge_record");
        push_hash_field(&mut canonical, record_id.as_bytes());
        push_hash_field(&mut canonical, &trashed_at_ms.to_be_bytes());
        let target_hash = sha256_hex(&canonical);
        let target = json!({
            "recordId": record_id,
            "title": header.title(),
            "trashedAtMs": trashed_at_ms,
            "expiresAtMs": expires_at_ms,
            "remainingDays": remaining_days,
        });
        let summary = format!(
            "将永久删除回收站中的记录「{}」（{}），此操作不可撤销。",
            header.title(),
            record_id
        );
        Ok(LiveTargetSnapshot {
            target_hash,
            target_count: 1,
            targets: vec![target],
            summary,
            internal_dji_token: None,
        })
    }

    fn resolve_empty_trash_target(&self, now: u64) -> Result<LiveTargetSnapshot, String> {
        let mut trashed = self.query_headers(RecordQuery::Trashed);
        if trashed.is_empty() {
            return Err("回收站为空，没有可永久删除的记录".into());
        }
        trashed.sort_by(|a, b| a.id().cmp(b.id()));
        let mut canonical = Vec::new();
        push_hash_field(&mut canonical, b"empty_trash");
        push_hash_field(&mut canonical, &(trashed.len() as u64).to_be_bytes());
        let mut targets = Vec::with_capacity(trashed.len().min(100));
        for header in &trashed {
            self.ensure_record_deletable(header.id())?;
            let trashed_at_ms = header.retention().trashed_at_ms().unwrap_or(0);
            push_hash_field(&mut canonical, header.id().as_bytes());
            push_hash_field(&mut canonical, &trashed_at_ms.to_be_bytes());
            if targets.len() < 100 {
                targets.push(json!({
                    "recordId": header.id(),
                    "title": header.title(),
                    "trashedAtMs": trashed_at_ms,
                    "expiresAtMs": header.retention().expires_at_ms(),
                    "remainingDays": projection::trash_remaining_days(header, now),
                }));
            }
        }
        let target_count = trashed.len();
        let target_hash = sha256_hex(&canonical);
        let summary = format!("将永久清空回收站中的 {target_count} 条记录，此操作不可撤销。");
        Ok(LiveTargetSnapshot {
            target_hash,
            target_count,
            targets,
            summary,
            internal_dji_token: None,
        })
    }

    fn resolve_clean_volume_target(&self, volume_id: &str) -> Result<LiveTargetSnapshot, String> {
        let dji = serde_json::to_value(self.device.snapshot_dtos(&self.root, &self.store, None, 0).1)
            .unwrap_or(Value::Null);
        let volume = dji
            .get("volumes")
            .and_then(Value::as_array)
            .and_then(|arr| {
                arr.iter()
                    .find(|v| v.get("volumeId").and_then(Value::as_str) == Some(volume_id))
            })
            .ok_or_else(|| "DJI 充电仓未挂载".to_owned())?;
        if volume.get("stagedReadOnly").and_then(Value::as_bool) == Some(true) {
            return Err("DJI 只读暂存卷不支持清卡".into());
        }
        if volume.get("importing").and_then(Value::as_bool) == Some(true) {
            return Err("正在导入 DJI 充电仓录音，请等待导入完成后再清理".into());
        }
        let internal_token = volume
            .get("cleanConfirmToken")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| "当前卷暂不可执行安全清理，请重新扫描后再试".to_owned())?
            .to_owned();
        let wav_count = volume
            .get("wavCount")
            .and_then(Value::as_u64)
            .and_then(|n| usize::try_from(n).ok())
            .unwrap_or(0);
        let imported_count = volume
            .get("importedCount")
            .and_then(Value::as_u64)
            .and_then(|n| usize::try_from(n).ok())
            .unwrap_or(0);
        let pending_count = volume
            .get("pendingCount")
            .and_then(Value::as_u64)
            .and_then(|n| usize::try_from(n).ok())
            .unwrap_or(0);
        if wav_count == 0 {
            return Err("当前卷没有可清理的录音文件".into());
        }
        let target_count = if imported_count > 0 {
            imported_count
        } else if !self.query_headers(RecordQuery::Live).is_empty() {
            wav_count
        } else {
            return Err("当前卷暂无已验证入库的录音，请先导入后再清理".into());
        };
        let label = volume
            .get("label")
            .and_then(Value::as_str)
            .unwrap_or(volume_id);
        let mount_path = volume
            .get("mountPath")
            .and_then(Value::as_str)
            .unwrap_or("");
        let mut canonical = Vec::new();
        push_hash_field(&mut canonical, b"clean_verified_volume");
        push_hash_field(&mut canonical, volume_id.as_bytes());
        push_hash_field(&mut canonical, mount_path.as_bytes());
        push_hash_field(&mut canonical, internal_token.as_bytes());
        push_hash_field(&mut canonical, &(wav_count as u64).to_be_bytes());
        push_hash_field(&mut canonical, &(imported_count as u64).to_be_bytes());
        push_hash_field(&mut canonical, &(target_count as u64).to_be_bytes());
        let target_hash = sha256_hex(&canonical);
        let targets = vec![json!({
            "volumeId": volume_id,
            "label": label,
            "wavCount": wav_count,
            "importedCount": imported_count,
            "pendingCount": pending_count,
            "cleanableCount": target_count,
        })];
        let summary = format!(
            "将安全清理 DJI 卷「{label}」（{volume_id}）中最多 {target_count} 个已核验入库的 WAV 文件，未核验文件将保留。"
        );
        Ok(LiveTargetSnapshot {
            target_hash,
            target_count,
            targets,
            summary,
            internal_dji_token: Some(internal_token),
        })
    }

    pub(in crate::mcp_surface) fn mcp_prepare_destructive_action(
        &mut self,
        obj: &Map<String, Value>,
        now: u64,
    ) -> Result<McpToolCallState, McpToolError> {
        ensure_allowed_keys(
            obj,
            &["operation", "record_id", "volume_id", "expected_count"],
        )?;
        let op_raw = required_str(obj, "operation")?;
        let operation = DestructiveOperation::parse(op_raw).ok_or_else(|| {
            McpToolError::invalid_params(
                "无效的 operation，应为 purge_record、empty_trash 或 clean_verified_volume",
            )
        })?;
        let record_id = optional_str(obj, "record_id")?;
        let volume_id = optional_str(obj, "volume_id")?;
        let expected_count = match optional_u64(obj, "expected_count")? {
            None => None,
            Some(raw) => Some(
                usize::try_from(raw)
                    .map_err(|_| McpToolError::invalid_params("expected_count 超出范围"))?,
            ),
        };

        let eff_now = self.resolve_confirm_now(now);
        let live_result = match operation {
            DestructiveOperation::PurgeRecord => {
                if volume_id.is_some() {
                    return Err(McpToolError::invalid_params(
                        "purge_record 不接受 volume_id 参数",
                    ));
                }
                let id = record_id
                    .filter(|s| !s.trim().is_empty())
                    .ok_or_else(|| McpToolError::invalid_params("purge_record 缺少 record_id"))?;
                self.resolve_purge_record_target(id, eff_now)
            }
            DestructiveOperation::EmptyTrash => {
                if record_id.is_some() || volume_id.is_some() {
                    return Err(McpToolError::invalid_params(
                        "empty_trash 不接受 record_id 或 volume_id 参数",
                    ));
                }
                self.resolve_empty_trash_target(eff_now)
            }
            DestructiveOperation::CleanVerifiedVolume => {
                if record_id.is_some() {
                    return Err(McpToolError::invalid_params(
                        "clean_verified_volume 不接受 record_id 参数",
                    ));
                }
                let vol = volume_id
                    .filter(|s| !s.trim().is_empty())
                    .ok_or_else(|| {
                        McpToolError::invalid_params("clean_verified_volume 缺少 volume_id")
                    })?;
                self.resolve_clean_volume_target(vol)
            }
        };

        let live = match live_result {
            Ok(target) => target,
            Err(err) => return Ok(McpToolCallState::Completed(Err(err))),
        };
        if let Some(expected) = expected_count {
            if expected != live.target_count {
                return Ok(McpToolCallState::Completed(Err(format!(
                    "expected_count ({expected}) 与当前目标数量 ({}) 不匹配",
                    live.target_count
                ))));
            }
        }

        let token = match self.generate_confirm_token() {
            Ok(token) => token,
            Err(err) => return Ok(McpToolCallState::Completed(Err(err))),
        };
        let expires_at = self.confirm_tokens.issue(
            token.clone(),
            operation,
            live.target_hash.clone(),
            live.target_count,
            eff_now,
        );
        Ok(McpToolCallState::Completed(Ok(json!({
            "operation": operation.as_str(),
            "confirmToken": token,
            "expiresInSec": CONFIRM_TOKEN_TTL_SECS,
            "expiresAtEpochSec": expires_at,
            "targetHash": live.target_hash,
            "targetCount": live.target_count,
            "targets": live.targets,
            "summary": live.summary,
        }))))
    }

    fn validate_and_consume_token(
        &mut self,
        token: &str,
        expected_op: DestructiveOperation,
        live: Result<LiveTargetSnapshot, String>,
        expected_count: Option<usize>,
        now: u64,
    ) -> Result<LiveTargetSnapshot, String> {
        let eff_now = self.resolve_confirm_now(now);
        let entry = {
            let taken = self.confirm_tokens.take_entry(token);
            self.confirm_tokens.prune_expired(eff_now);
            taken
        };
        let entry = entry.ok_or_else(|| {
            "确认令牌无效、已使用或已过期，请先调用 prepare_destructive_action 获取新令牌"
                .to_owned()
        })?;
        if eff_now < entry.issued_at_epoch_sec || eff_now > entry.expires_at_epoch_sec {
            return Err(
                "确认令牌已过期（超过 60 秒），请重新调用 prepare_destructive_action".into(),
            );
        }
        if entry.operation != expected_op {
            return Err("确认令牌对应的操作类型不匹配，原令牌已作废，请重新预检".into());
        }
        let live = live?;
        if let Some(expected) = expected_count {
            if expected != live.target_count {
                return Err(format!(
                    "expected_count ({expected}) 与当前目标数量 ({}) 不匹配，原令牌已作废",
                    live.target_count
                ));
            }
        }
        if entry.target_hash != live.target_hash || entry.target_count != live.target_count {
            return Err(
                "目标集合已发生变化，原确认令牌已作废，请重新调用 prepare_destructive_action"
                    .into(),
            );
        }
        Ok(live)
    }

    pub(in crate::mcp_surface) fn mcp_consume_destructive_token(
        &mut self,
        operation: DestructiveOperation,
        target_id: Option<&str>,
        expected_count: Option<usize>,
        confirm_token: &str,
        now: u64,
    ) -> Result<(usize, Option<String>), String> {
        let eff_now = self.resolve_confirm_now(now);
        let live = match operation {
            DestructiveOperation::PurgeRecord => {
                let id = target_id.ok_or_else(|| "缺少 record_id".to_owned())?;
                self.resolve_purge_record_target(id, eff_now)
            }
            DestructiveOperation::EmptyTrash => self.resolve_empty_trash_target(eff_now),
            DestructiveOperation::CleanVerifiedVolume => {
                let vol = target_id.ok_or_else(|| "缺少 volume_id".to_owned())?;
                self.resolve_clean_volume_target(vol)
            }
        };
        let verified = self.validate_and_consume_token(
            confirm_token,
            operation,
            live,
            expected_count,
            now,
        )?;
        Ok((verified.target_count, verified.internal_dji_token))
    }
}
