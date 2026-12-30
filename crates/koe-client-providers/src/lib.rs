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
    parse_release_payload, validate_remote_http_url, validate_update_endpoint, AsrCheckpoint, AsrChunk,
    AsrTransportMode,
    LiveEvent, LiveTranscription, ProviderConfig, ProviderEvent, ProviderLane, ProviderOutput,
    ProviderPool, ProviderRequest, ProviderTask, ReleaseAsset, RemoteRelease, ThinkingMode,
    TranscriptSegment, UpdateCheckOutcome, DASHSCOPE_ASR_ENDPOINT, DASHSCOPE_ASR_MODEL,
    DEEPSEEK_CHAT_ENDPOINT, DEEPSEEK_CHAT_MODEL, MAX_AUDIO_CONCURRENCY,
};
pub use wakeup::WakeupSignal;

pub(crate) fn sanitize_asr_vocabulary(terms: &[String]) -> Vec<String> {
    use koe_engine::product::{MAX_MINUTES_VOCABULARY_TERMS, MAX_MINUTES_VOCABULARY_TERM_CHARS};
    use std::collections::HashSet;

    let capacity = terms.len().min(MAX_MINUTES_VOCABULARY_TERMS);
    let mut out = Vec::with_capacity(capacity);
    let mut seen = HashSet::with_capacity(capacity);
    for raw in terms {
        if raw
            .chars()
            .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
        {
            continue;
        }
        let clipped: String = raw
            .trim()
            .chars()
            .take(MAX_MINUTES_VOCABULARY_TERM_CHARS)
            .collect();
        let term = clipped.trim_end();
        if term.is_empty() {
            continue;
        }
        let owned = term.to_owned();
        if seen.insert(owned.clone()) {
            out.push(owned);
            if out.len() >= MAX_MINUTES_VOCABULARY_TERMS {
                break;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::sanitize_asr_vocabulary;
    use koe_engine::product::{MAX_MINUTES_VOCABULARY_TERMS, MAX_MINUTES_VOCABULARY_TERM_CHARS};

    #[test]
    fn sanitize_asr_vocabulary_trims_dedupes_filters_controls_and_caps() {
        let mut raw = vec![
            String::new(),
            "   ".into(),
            "  Koe  ".into(),
            "Koe".into(),
            "bad\0nul".into(),
            "line\nbreak".into(),
            "sep\u{2028}char".into(),
            "语".repeat(MAX_MINUTES_VOCABULARY_TERM_CHARS + 10),
        ];
        raw.extend((0..MAX_MINUTES_VOCABULARY_TERMS + 25).map(|i| format!("Term-{i:03}")));

        let sanitized = sanitize_asr_vocabulary(&raw);
        assert_eq!(sanitized.len(), MAX_MINUTES_VOCABULARY_TERMS);
        assert_eq!(sanitized[0], "Koe");
        assert_eq!(sanitized[1], "语".repeat(MAX_MINUTES_VOCABULARY_TERM_CHARS));
        assert_eq!(sanitized[2], "Term-000");
        assert!(sanitize_asr_vocabulary(&[]).is_empty());
    }
}
