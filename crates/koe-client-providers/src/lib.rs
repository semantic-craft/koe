//! Provider transport contracts, offline speech worker, and streaming provider workers for Koe.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

pub mod d3200_wifi;
pub mod offline_speech;
pub use d3200_wifi::{
    build_pinned_tls_client_config, D3200WifiClient, D3200WifiError, D3200WifiTlsMode,
    D3200WifiTransferConfig, D3200WifiTransferResult, PinnedSha256CertVerifier,
};
pub use offline_speech::{
    offline_speech_models, OfflineSpeechEvent, OfflineSpeechModel, OfflineSpeechSegment,
    OfflineSpeechWorker,
};

mod http_client;
mod network;
mod wakeup;
pub use network::{
    parse_release_payload, validate_remote_http_url, validate_update_endpoint, AsrTransportMode,
    LiveEvent, LiveTranscription, ProviderConfig, ProviderEvent, ProviderLane, ProviderOutput,
    ProviderPool, ProviderRequest, ProviderTask, ReleaseAsset, RemoteRelease, ThinkingMode,
    TranscriptSegment, UpdateCheckOutcome, DASHSCOPE_ASR_ENDPOINT, DASHSCOPE_ASR_MODEL,
    DEEPSEEK_CHAT_ENDPOINT, DEEPSEEK_CHAT_MODEL,
};
pub use wakeup::WakeupSignal;
