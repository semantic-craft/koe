use super::ProcessingHub;
use crate::KoeRuntime;
use koe_client_services::product_store::{ProductStore, StoreError};
use koe_engine::product::{
    is_loopback_http_endpoint, normalize_minutes_vocabulary, valid_reference,
    validate_provider_endpoint, CloudAsrProvider, CredentialBinding, LlmProvider, ProductError,
    ProductWorkspace, ProviderConfiguration, DOUBAO_FLASH_ASR_MODEL, DOUBAO_FLASH_ASR_URL,
};

const STORAGE_ERROR: &str = "无法读取或保存安全凭据，请重试读取安全配置。";

#[derive(Default, PartialEq, Eq)]
pub(super) enum CredentialSlotState {
    #[default]
    Uninitialized,
    Cleared,
    Unavailable,
    MissingSaved,
    ReopenRequired,
    Ready {
        secret: String,
    },
}

impl std::fmt::Debug for CredentialSlotState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Uninitialized => f.write_str("Uninitialized"),
            Self::Cleared => f.write_str("Cleared"),
            Self::Unavailable => f.write_str("Unavailable"),
            Self::MissingSaved => f.write_str("MissingSaved"),
            Self::ReopenRequired => f.write_str("ReopenRequired"),
            Self::Ready { .. } => f.write_str("Ready { secret: <redacted> }"),
        }
    }
}

impl CredentialSlotState {
    fn secret(&self) -> &str {
        match self {
            Self::Ready { secret } => secret.as_str(),
            Self::Uninitialized
            | Self::Cleared
            | Self::Unavailable
            | Self::MissingSaved
            | Self::ReopenRequired => "",
        }
    }

    fn is_ready(&self) -> bool {
        matches!(self, Self::Ready { secret } if !secret.is_empty())
    }

    const fn is_unavailable(&self) -> bool {
        matches!(self, Self::Unavailable | Self::ReopenRequired)
    }

    const fn as_snapshot_str(&self) -> &'static str {
        match self {
            Self::Uninitialized => "missing",
            Self::Cleared => "cleared",
            Self::Unavailable => "unavailable",
            Self::MissingSaved => "missing_saved",
            Self::ReopenRequired => "reopen_required",
            Self::Ready { .. } => "ready",
        }
    }
}

#[derive(Default, Debug)]
pub(super) struct ProviderSettings {
    qwen: CredentialSlotState,
    deepseek: CredentialSlotState,
    doubao: CredentialSlotState,
}

impl ProviderSettings {
    fn mark_all_unavailable(&mut self) {
        self.qwen = CredentialSlotState::Unavailable;
        self.deepseek = CredentialSlotState::Unavailable;
        self.doubao = CredentialSlotState::Unavailable;
    }

    pub(super) fn mark_all_reopen_required(&mut self) {
        self.qwen = CredentialSlotState::ReopenRequired;
        self.deepseek = CredentialSlotState::ReopenRequired;
        self.doubao = CredentialSlotState::ReopenRequired;
    }

    const fn any_unavailable(&self) -> bool {
        self.qwen.is_unavailable() || self.deepseek.is_unavailable() || self.doubao.is_unavailable()
    }

    fn slot(&self, slot: CredentialSlot) -> &CredentialSlotState {
        match slot {
            CredentialSlot::Qwen => &self.qwen,
            CredentialSlot::DeepSeek => &self.deepseek,
            CredentialSlot::Doubao => &self.doubao,
        }
    }

    fn set_slot(&mut self, slot: CredentialSlot, state: CredentialSlotState) {
        match slot {
            CredentialSlot::Qwen => self.qwen = state,
            CredentialSlot::DeepSeek => self.deepseek = state,
            CredentialSlot::Doubao => self.doubao = state,
        }
    }
}

pub(crate) struct ConfigureProviderParams {
    pub api_key: Option<String>,
    pub deepseek_api_key: Option<String>,
    pub doubao_api_key: Option<String>,
    pub clear_doubao_api_key: bool,
    pub asr_provider: Option<String>,
    pub asr_model: Option<String>,
    pub llm_provider: Option<String>,
    pub model: String,
    pub enable_thinking: Option<bool>,
    pub qwen_workspace_id: Option<String>,
    pub asr_endpoint: Option<String>,
    pub chat_endpoint: Option<String>,
    pub minutes_vocabulary: Option<Vec<String>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CredentialSlot {
    Qwen,
    DeepSeek,
    Doubao,
}

impl CredentialSlot {
    const ALL: [Self; 3] = [Self::Qwen, Self::DeepSeek, Self::Doubao];
    fn binding(self, cfg: &ProviderConfiguration) -> &CredentialBinding {
        match self {
            Self::Qwen => &cfg.credential,
            Self::DeepSeek => &cfg.deepseek_credential,
            Self::Doubao => &cfg.doubao_credential,
        }
    }
    fn replace(self, cfg: &mut ProviderConfiguration, new: CredentialBinding) {
        let target = match self {
            Self::Qwen => &mut cfg.credential,
            Self::DeepSeek => &mut cfg.deepseek_credential,
            Self::Doubao => &mut cfg.doubao_credential,
        };
        if let CredentialBinding::Saved(previous) = std::mem::replace(target, new) {
            cfg.retired_credentials.push(previous);
        }
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::Qwen => "qwen",
            Self::DeepSeek => "deepseek",
            Self::Doubao => "doubao",
        }
    }
}

impl ProcessingHub {
    pub(super) fn commit_provider_store<T>(
        &mut self,
        store: &mut ProductStore,
        change: impl FnOnce(&mut ProductWorkspace) -> Result<T, ProductError>,
    ) -> Result<T, StoreError> {
        store.transact_meta_and_items(change).inspect_err(|e| {
            if matches!(
                e,
                StoreError::CommitUncertain(_) | StoreError::Unavailable
            ) {
                self.settings.mark_all_reopen_required();
            }
        })
    }

    pub(super) fn commit_provider_record<T>(
        &mut self,
        store: &mut ProductStore,
        record_id: &str,
        change: impl FnOnce(&mut ProductWorkspace) -> Result<T, ProductError>,
    ) -> Result<T, StoreError> {
        store.transact_record(record_id, change).inspect_err(|e| {
            if matches!(
                e,
                StoreError::CommitUncertain(_) | StoreError::Unavailable
            ) {
                self.settings.mark_all_reopen_required();
            }
        })
    }

    pub(super) fn commit_provider<T>(
        &mut self,
        store: &mut ProductStore,
        change: impl FnOnce(&mut ProductWorkspace) -> Result<T, ProductError>,
    ) -> Result<T, String> {
        self.commit_provider_store(store, change)
            .map_err(|e| e.to_string())
    }

    pub(super) fn qwen_ready(&self) -> bool {
        self.settings.qwen.is_ready()
    }

    pub(super) fn deepseek_ready(&self) -> bool {
        self.settings.deepseek.is_ready()
    }

    pub(super) fn doubao_ready(&self) -> bool {
        self.settings.doubao.is_ready()
    }
    pub(super) fn doubao_credential_state(&self, store: &ProductStore) -> &'static str {
        self.slot_credential_state(store, CredentialSlot::Doubao)
    }

    pub(super) fn credentials_isolated(&self) -> bool {
        self.credentials.isolated()
    }

    pub(super) fn credential_state(&self, store: &ProductStore) -> &'static str {
        self.slot_credential_state(store, CredentialSlot::Qwen)
    }

    pub(super) fn deepseek_credential_state(&self, store: &ProductStore) -> &'static str {
        self.slot_credential_state(store, CredentialSlot::DeepSeek)
    }

    fn slot_credential_state(&self, store: &ProductStore, slot: CredentialSlot) -> &'static str {
        if store.requires_reopen() {
            "reopen_required"
        } else {
            self.settings.slot(slot).as_snapshot_str()
        }
    }

    pub(super) fn active_asr_key_for(&self, store: &ProductStore) -> &str {
        match store.state().provider.asr_provider {
            CloudAsrProvider::Doubao
                if validate_provider_endpoint(
                    &store.state().provider.asr_endpoint,
                    &["ws", "wss", "http", "https"],
                ) == Ok(true) =>
            {
                ""
            }
            CloudAsrProvider::Doubao => self.settings.doubao.secret(),
            CloudAsrProvider::Qwen => self.settings.qwen.secret(),
            CloudAsrProvider::DeepSeek => self.settings.deepseek.secret(),
        }
    }

    pub(super) fn active_llm_key_for(&self, store: &ProductStore) -> &str {
        match store.state().provider.llm_provider {
            LlmProvider::DeepSeek => self.settings.deepseek.secret(),
            LlmProvider::Custom => {
                if self.settings.deepseek.is_ready() {
                    self.settings.deepseek.secret()
                } else {
                    self.settings.qwen.secret()
                }
            }
        }
    }

    pub(super) fn cloud_asr_configured_for(&self, store: &ProductStore) -> bool {
        if !self.active_asr_key_for(store).is_empty() {
            return true;
        }
        let cfg = store.state().provider;
        is_loopback_http_endpoint(&cfg.asr_endpoint)
            || (cfg.asr_provider == CloudAsrProvider::Doubao
                && validate_provider_endpoint(&cfg.asr_endpoint, &["ws", "wss"]) == Ok(true))
    }

    pub(super) fn text_provider_configured_for(&self, store: &ProductStore) -> bool {
        if !self.active_llm_key_for(store).is_empty() {
            return true;
        }
        is_loopback_http_endpoint(&store.state().provider.chat_endpoint)
    }

    pub(crate) fn load_credentials(&mut self, store: &mut ProductStore) -> Result<(), String> {
        if store.requires_reopen() {
            self.settings.mark_all_reopen_required();
            return Err("工作区保存结果尚未确认，请退出并重新打开 Koe。".into());
        }
        self.settings.mark_all_unavailable();

        let provider = store.state().provider;
        let need_legacy_qwen = provider.credential == CredentialBinding::Uninitialized;
        let need_legacy_ds = self.credentials.isolated()
            && provider.deepseek_credential == CredentialBinding::Uninitialized;
        let legacy_values: Option<std::collections::BTreeMap<String, Option<String>>> =
            if need_legacy_qwen || need_legacy_ds {
                match self.credentials.read_legacy().map_err(|_| STORAGE_ERROR)? {
                    None => None,
                    Some(raw) => {
                        let values: std::collections::BTreeMap<String, Option<String>> =
                            serde_json::from_str(&raw).map_err(|_| STORAGE_ERROR)?;
                        if values.keys().any(|k| {
                            ![
                                "qwen",
                                "deepseek",
                                "doubao",
                                "analysisOpenAiCompatible",
                                "mcpSyncToken",
                            ]
                            .contains(&k.as_str())
                        }) {
                            return Err(STORAGE_ERROR.into());
                        }
                        Some(values)
                    }
                }
            } else {
                None
            };

        for slot in CredentialSlot::ALL {
            let cfg = store.state().provider;
            let state = match slot.binding(cfg) {
                CredentialBinding::Saved(reference) => match self
                    .credentials
                    .read(reference)
                    .map_err(|_| STORAGE_ERROR)?
                {
                    Some(secret) => {
                        validate_key(&secret)?;
                        CredentialSlotState::Ready { secret }
                    }
                    None => CredentialSlotState::MissingSaved,
                },
                CredentialBinding::Cleared => CredentialSlotState::Cleared,
                CredentialBinding::Uninitialized => {
                    // Legacy Doubao entries were never consent to activate this service.
                    let migrate = slot == CredentialSlot::Qwen
                        || (slot == CredentialSlot::DeepSeek && need_legacy_ds);
                    match legacy_values.as_ref().and_then(|v| v.get(slot.as_str())) {
                        Some(Some(key)) if migrate && !key.trim().is_empty() => {
                            validate_key(key)?;
                            self.save_credential_slot(store, cfg.clone(), slot, key.trim())?;
                            continue;
                        }
                        Some(None) if slot == CredentialSlot::Qwen => {
                            self.clear_credential_slot_with_configuration(
                                store,
                                cfg.clone(),
                                slot,
                            )?;
                            continue;
                        }
                        _ => CredentialSlotState::Uninitialized,
                    }
                }
            };
            self.settings.set_slot(slot, state);
        }
        self.cleanup_credentials(store)
    }

    fn retry_credentials(
        &mut self,
        store: &mut ProductStore,
        authorize: bool,
    ) -> Result<(), String> {
        if store.requires_reopen() {
            self.settings.mark_all_reopen_required();
            return Err("工作区保存结果尚未确认，请退出并重新打开 Koe。".into());
        }
        if authorize {
            let configuration = store.state().provider;
            let reclaimable = configuration
                .retired_credentials
                .iter()
                .chain(&configuration.pending_credentials)
                .next()
                .cloned();
            let mut targets: Vec<Option<String>> = Vec::new();
            for slot in CredentialSlot::ALL {
                if self.settings.slot(slot).is_unavailable() {
                    if let CredentialBinding::Saved(reference) = slot.binding(configuration) {
                        targets.push(Some(reference.clone()));
                    }
                }
            }
            if targets.is_empty() {
                if let Some(rec) = &reclaimable {
                    targets.push(Some(rec.clone()));
                } else {
                    for slot in CredentialSlot::ALL {
                        if let CredentialBinding::Saved(reference) = slot.binding(configuration) {
                            targets.push(Some(reference.clone()));
                        }
                    }
                    if targets.is_empty()
                        && configuration.credential == CredentialBinding::Uninitialized
                    {
                        targets.push(None);
                    }
                }
            }
            for reference in targets {
                if self.credentials.authorize(reference.as_deref()).is_err() {
                    if reference.is_none() || reference != reclaimable {
                        self.settings.mark_all_unavailable();
                    }
                    return Err(STORAGE_ERROR.into());
                }
            }
        }
        self.load_credentials(store)
    }

    fn configure_provider(
        &mut self,
        store: &mut ProductStore,
        params: ConfigureProviderParams,
    ) -> Result<&'static str, String> {
        if self.settings.any_unavailable() {
            return Err(STORAGE_ERROR.into());
        }
        let mut configuration = store.state().provider.clone();
        let workspace_changed = params.qwen_workspace_id.is_some();
        if let Some(ws_id) = params.qwen_workspace_id {
            configuration.qwen_workspace_id = ws_id.trim().into();
        }
        let previous = configuration.asr_provider;
        let asr_provider_explicit = params.asr_provider.is_some();
        if let Some(raw) = params.asr_provider {
            configuration.asr_provider =
                CloudAsrProvider::parse(&raw).ok_or("无法识别语音识别服务商")?;
        } else if let Some(endpoint) = &params.asr_endpoint {
            let inferred = ProviderConfiguration::infer_asr_provider(endpoint);
            if inferred != CloudAsrProvider::Qwen {
                configuration.asr_provider = inferred;
            }
        }
        let asr_model_explicit = params.asr_model.is_some();
        if let Some(raw) = params.asr_model {
            configuration.asr_model = raw.trim().into();
        }
        if (!asr_model_explicit && configuration.asr_provider != previous)
            || configuration.asr_model.is_empty()
        {
            configuration.asr_model = configuration.asr_provider.default_model().into();
        }
        if !asr_model_explicit
            && configuration.asr_provider == CloudAsrProvider::Doubao
            && params.asr_endpoint.as_deref().is_some_and(|endpoint| {
                endpoint.trim() == DOUBAO_FLASH_ASR_URL
                    || is_loopback_http_endpoint(endpoint.trim())
            })
        {
            configuration.asr_model = DOUBAO_FLASH_ASR_MODEL.into();
        }
        let llm_provider_explicit = params.llm_provider.is_some();
        if let Some(raw_llm) = params.llm_provider {
            configuration.llm_provider = LlmProvider::parse(&raw_llm)
                .ok_or("无法识别文本整理服务商（文本处理仅支持 DeepSeek 官方或自定义兼容服务）")?;
        }
        if let Some(thinking) = params.enable_thinking {
            configuration.enable_thinking = thinking;
        }
        if let Some(terms) = params.minutes_vocabulary {
            configuration.minutes_vocabulary =
                normalize_minutes_vocabulary(&terms).map_err(|e| e.to_string())?;
        }
        configuration.model = params.model.trim().into();

        if let Some(endpoint) = params.asr_endpoint {
            let trimmed = endpoint.trim();
            configuration.asr_endpoint = if trimmed.is_empty() {
                ProviderConfiguration::default_asr_endpoint(
                    configuration.asr_provider,
                    &configuration.asr_model,
                    &configuration.qwen_workspace_id,
                )
            } else {
                trimmed.into()
            };
        } else if asr_provider_explicit
            || asr_model_explicit
            || (workspace_changed && configuration.asr_provider == CloudAsrProvider::Qwen)
        {
            configuration.asr_endpoint = ProviderConfiguration::default_asr_endpoint(
                configuration.asr_provider,
                &configuration.asr_model,
                &configuration.qwen_workspace_id,
            );
        }

        if let Some(endpoint) = params.chat_endpoint {
            let trimmed = endpoint.trim();
            configuration.chat_endpoint = if trimmed.is_empty() {
                if configuration.llm_provider == LlmProvider::Custom {
                    if llm_provider_explicit {
                        return Err("使用自定义兼容服务时，请填写对话接口地址。".into());
                    }
                    configuration.llm_provider = LlmProvider::DeepSeek;
                }
                ProviderConfiguration::default_chat_endpoint(configuration.llm_provider)
            } else {
                if !llm_provider_explicit {
                    configuration.llm_provider =
                        ProviderConfiguration::infer_llm_provider(trimmed);
                }
                trimmed.into()
            };
        } else if llm_provider_explicit && configuration.llm_provider != LlmProvider::Custom {
            configuration.chat_endpoint =
                ProviderConfiguration::default_chat_endpoint(configuration.llm_provider);
        }

        configuration
            .validate()
            .map_err(|_| "请检查模型名称与服务地址；地址不能包含账户、密码、查询参数或片段。")?;

        if params.clear_doubao_api_key && params.doubao_api_key.is_some() {
            return Err("不能同时设置和清除豆包凭据".into());
        }
        let changes = [
            (CredentialSlot::Qwen, params.api_key),
            (CredentialSlot::DeepSeek, params.deepseek_api_key),
            (
                CredentialSlot::Doubao,
                if params.clear_doubao_api_key {
                    Some(String::new())
                } else {
                    params.doubao_api_key
                },
            ),
        ];
        for (_, key) in &changes {
            if let Some(key) = key {
                if !key.trim().is_empty() {
                    validate_key(key)?;
                }
            }
        }
        let mut committed = false;
        for (slot, key) in changes {
            let Some(key) = key else { continue };
            if key.trim().is_empty() {
                self.clear_credential_slot_with_configuration(store, configuration, slot)?;
            } else {
                self.save_credential_slot(store, configuration, slot, key.trim())?;
            }
            configuration = store.state().provider.clone();
            committed = true;
        }
        if !committed {
            self.commit_provider(store, |w| w.configure_provider(configuration))?;
        }

        self.cleanup_credentials(store)?;
        Ok(if self.credentials.isolated() {
            "配置已保存；隔离运行的密钥仅在本次会话使用。"
        } else {
            "模型配置与安全凭据已保存。"
        })
    }

    /// Records the new reference before creating its item, so termination at
    /// any point leaves either a committed binding or a reclaimable reference.
    fn save_credential_slot(
        &mut self,
        store: &mut ProductStore,
        mut configuration: ProviderConfiguration,
        slot: CredentialSlot,
        key: &str,
    ) -> Result<(), String> {
        let candidate = self
            .credentials
            .prepare_for_slot(slot.as_str(), key)
            .map_err(|_| STORAGE_ERROR)?;
        if !valid_reference(&candidate) {
            self.mark_slot_unavailable(slot);
            return Err(STORAGE_ERROR.into());
        }
        let mut staged = store.state().provider.clone();
        staged.pending_credentials.push(candidate.clone());
        self.commit_provider(store, |w| w.configure_provider(staged))?;
        let created = self.credentials.create(&candidate, key).is_ok()
            && self.credentials.read(&candidate).ok().flatten().as_deref() == Some(key);
        if !created {
            self.discard_pending(store, &candidate);
            return Err(STORAGE_ERROR.into());
        }
        slot.replace(
            &mut configuration,
            CredentialBinding::Saved(candidate.clone()),
        );
        configuration.pending_credentials = store
            .state()
            .provider
            .pending_credentials
            .iter()
            .filter(|r| **r != candidate)
            .cloned()
            .collect();
        if let Err(error) = store.transact_meta_and_items(|w| w.configure_provider(configuration)) {
            if matches!(
                error,
                StoreError::CommitUncertain(_) | StoreError::Unavailable
            ) {
                self.settings.mark_all_reopen_required();
            } else {
                self.discard_pending(store, &candidate);
            }
            return Err(error.to_string());
        }
        self.settings.set_slot(
            slot,
            CredentialSlotState::Ready {
                secret: key.into(),
            },
        );
        Ok(())
    }

    fn mark_slot_unavailable(&mut self, slot: CredentialSlot) {
        self.settings.set_slot(slot, CredentialSlotState::Unavailable);
    }

    /// Best effort; a reference whose deletion is unconfirmed stays recorded.
    fn discard_pending(&mut self, store: &mut ProductStore, candidate: &str) {
        if self.credentials.delete(candidate).is_ok() {
            let mut configuration = store.state().provider.clone();
            configuration.pending_credentials.retain(|r| r != candidate);
            let _ = self.commit_provider(store, |w| w.configure_provider(configuration));
        }
    }

    fn clear_credential(
        &mut self,
        store: &mut ProductStore,
        provider: Option<&str>,
    ) -> Result<&'static str, String> {
        let slot = match provider.map(str::trim) {
            None | Some("") | Some("qwen") => CredentialSlot::Qwen,
            Some("deepseek") => CredentialSlot::DeepSeek,
            Some("doubao") => CredentialSlot::Doubao,
            _ => return Err("无法识别要清除的服务商凭据".into()),
        };
        self.clear_credential_slot_with_configuration(
            store,
            store.state().provider.clone(),
            slot,
        )?;
        self.cleanup_credentials(store)?;
        Ok(match slot {
            CredentialSlot::Qwen => "Qwen 凭据已清除，旧版密钥不会再次恢复。",
            CredentialSlot::DeepSeek => "DeepSeek 凭据已清除。",
            CredentialSlot::Doubao => "Doubao 凭据已清除。",
        })
    }

    fn clear_credential_slot_with_configuration(
        &mut self,
        store: &mut ProductStore,
        mut configuration: ProviderConfiguration,
        slot: CredentialSlot,
    ) -> Result<(), String> {
        slot.replace(&mut configuration, CredentialBinding::Cleared);
        self.commit_provider(store, |w| w.configure_provider(configuration))?;
        self.settings.set_slot(slot, CredentialSlotState::Cleared);
        Ok(())
    }

    fn cleanup_credentials(&mut self, store: &mut ProductStore) -> Result<(), String> {
        let mut configuration = store.state().provider.clone();
        if configuration.retired_credentials.is_empty()
            && configuration.pending_credentials.is_empty()
        {
            return Ok(());
        }
        let isolated = self.credentials.isolated();
        let mut failed = false;
        for references in [
            &mut configuration.retired_credentials,
            &mut configuration.pending_credentials,
        ] {
            references.retain(|reference| {
                if isolated && !reference.starts_with("isolated-") {
                    return true;
                }
                let retained = self.credentials.delete(reference).is_err();
                failed |= retained;
                retained
            });
        }
        self.commit_provider(store, |w| w.configure_provider(configuration))?;
        if failed {
            Err("配置已保存，但旧的或未使用的安全凭据尚未删除；重试读取安全配置可继续清理。".into())
        } else {
            Ok(())
        }
    }

    #[cfg(test)]
    pub(crate) fn test_set_deepseek_ready_secret(&mut self, secret: impl Into<String>) {
        self.settings.deepseek = CredentialSlotState::Ready {
            secret: secret.into(),
        };
    }
}

impl KoeRuntime {
    pub(crate) fn active_asr_key(&self) -> &str {
        self.processing.active_asr_key_for(&self.store)
    }

    pub(crate) fn cloud_asr_configured(&self) -> bool {
        self.processing.cloud_asr_configured_for(&self.store)
    }

    pub(crate) fn text_provider_configured(&self) -> bool {
        self.processing.text_provider_configured_for(&self.store)
    }

    pub(crate) fn load_credentials(&mut self) -> Result<(), String> {
        self.processing.load_credentials(&mut self.store)
    }

    pub(crate) fn retry_credentials(&mut self, authorize: bool) -> Result<(), String> {
        self.processing.retry_credentials(&mut self.store, authorize)
    }

    pub(crate) fn configure_provider(
        &mut self,
        params: ConfigureProviderParams,
    ) -> Result<(), String> {
        let notice = self.processing.configure_provider(&mut self.store, params)?;
        self.notice = Some(notice.into());
        Ok(())
    }

    pub(crate) fn clear_credential(&mut self, provider: Option<&str>) -> Result<(), String> {
        let notice = self.processing.clear_credential(&mut self.store, provider)?;
        self.notice = Some(notice.into());
        Ok(())
    }
}

fn validate_key(key: &str) -> Result<(), String> {
    if key.trim().is_empty() || key.len() > 4096 || key.chars().any(char::is_control) {
        Err("请检查 API Key。".into())
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::CredentialSlotState;

    #[test]
    fn credential_slot_state_redacts_secret_in_debug_and_maps_snapshot_labels() {
        let ready = CredentialSlotState::Ready {
            secret: "sk-top-secret-value".into(),
        };
        let debug = format!("{ready:?}");
        assert!(!debug.contains("sk-top-secret-value"));
        assert!(debug.contains("redacted"));
        assert_eq!(ready.as_snapshot_str(), "ready");
        assert_eq!(CredentialSlotState::Uninitialized.as_snapshot_str(), "missing");
        assert_eq!(CredentialSlotState::Cleared.as_snapshot_str(), "cleared");
        assert_eq!(CredentialSlotState::Unavailable.as_snapshot_str(), "unavailable");
        assert_eq!(CredentialSlotState::MissingSaved.as_snapshot_str(), "missing_saved");
        assert_eq!(
            CredentialSlotState::ReopenRequired.as_snapshot_str(),
            "reopen_required"
        );
    }
}
