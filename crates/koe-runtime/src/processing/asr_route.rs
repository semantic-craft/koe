use koe_client_providers::AsrTransportMode;
use koe_engine::product::{
    CloudAsrProvider, ProviderConfiguration, DEFAULT_ASR_MODEL, DEFAULT_DOUBAO_ASR_MODEL,
    QWEN_FILETRANS_ASR_MODEL, QWEN_FLASH_ASR_MODEL, QWEN_MESSAGE_ASR_MODEL,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BatchAsrRoute {
    pub endpoint: String,
    pub model: String,
    pub mode: AsrTransportMode,
}

pub(crate) fn resolve_batch_asr_route(cfg: &ProviderConfiguration) -> BatchAsrRoute {
    if cfg.asr_provider == CloudAsrProvider::Doubao {
        return BatchAsrRoute {
            endpoint: cfg.asr_endpoint.clone(),
            model: cfg.asr_model.clone(),
            mode: if cfg.asr_model == DEFAULT_DOUBAO_ASR_MODEL {
                AsrTransportMode::DoubaoSeedWebSocket
            } else {
                AsrTransportMode::DoubaoFlashHttp
            },
        };
    }
    if cfg.asr_provider == CloudAsrProvider::DeepSeek {
        return BatchAsrRoute {
            endpoint: cfg.asr_endpoint.clone(),
            model: String::new(),
            mode: AsrTransportMode::DeepSeekHttp,
        };
    }

    let raw_model = cfg.asr_model.trim();
    let effective_model = if raw_model.is_empty() {
        DEFAULT_ASR_MODEL
    } else {
        raw_model
    };
    if effective_model == DEFAULT_ASR_MODEL || effective_model == QWEN_MESSAGE_ASR_MODEL {
        let canonical_ws = ProviderConfiguration::default_asr_endpoint(
            CloudAsrProvider::Qwen,
            effective_model,
            &cfg.qwen_workspace_id,
        );
        if cfg.asr_endpoint.trim() == canonical_ws {
            return BatchAsrRoute {
                endpoint: ProviderConfiguration::default_asr_endpoint(
                    CloudAsrProvider::Qwen,
                    QWEN_FILETRANS_ASR_MODEL,
                    &cfg.qwen_workspace_id,
                ),
                model: QWEN_FILETRANS_ASR_MODEL.to_owned(),
                mode: AsrTransportMode::DashScopeFiletransHttp,
            };
        }
    }

    let mode = match effective_model {
        QWEN_FLASH_ASR_MODEL => AsrTransportMode::DashScopeFlashHttp,
        QWEN_FILETRANS_ASR_MODEL => AsrTransportMode::DashScopeFiletransHttp,
        _ => AsrTransportMode::DashScopeWebSocket,
    };
    BatchAsrRoute {
        endpoint: cfg.asr_endpoint.clone(),
        model: if raw_model.is_empty() {
            DEFAULT_ASR_MODEL.to_owned()
        } else {
            cfg.asr_model.clone()
        },
        mode,
    }
}
