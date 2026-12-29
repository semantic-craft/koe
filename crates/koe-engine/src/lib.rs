//! Pure deterministic Rust domain and protocol engine for Koe audio recording,
//! BLE protocol framing, cryptographic stream decryption, Ogg Opus container muxing,
//! WAV framing, `UtteranceSpine (S1..Sn)`, anti-hallucination minutes grounding,
//! and Chinese bigram + Latin stem BM25 retrieval.
//!
//! Zero file I/O, zero network, and zero UI framework dependencies.
//! Every module in this crate is compiled under `#![forbid(unsafe_code)]`.
//!
//! # Examples
//!
//! ```
//! use koe_engine::frame::ProtocolFrame;
//! use koe_engine::ogg_opus::OggOpus;
//! use koe_engine::wav::OpusWave;
//!
//! let pkt = ProtocolFrame::encode(0x01, 0x01, &[]);
//! assert!(ProtocolFrame::verify_checksum(&pkt));
//!
//! let wav = OpusWave::wav_header(1920);
//! assert!(OggOpus::is_wav(&wav));
//! ```

#![forbid(unsafe_code)]
#![deny(missing_docs)]

pub mod audio;
pub mod context;
pub mod dji;
pub mod domain;
pub mod koepack;
pub mod minutes;
pub mod product;
pub mod protocol;
pub mod security;
pub mod session;
pub mod version;

pub use audio::{ogg_opus, vad, wav, waveform};
pub use waveform::WaveformSummary;
pub use protocol::{commands, frame, models, slice_marks, transport};
pub use security::{crypto, hash, prng};

pub use koepack::{
    decode_koepack, encode_text_koepack_v2, MaterialPack, MaterialPackError, PackMaterialMeta,
    PackMinutes, PortableMinutesEntry, PortableSegment, KOEPACK_FORMAT_NAME, KOEPACK_MAGIC,
    KOEPACK_MAX_MANIFEST_BYTES, KOEPACK_MAX_MINUTES_HISTORY,
};
pub use context::{
    cited_labels, is_delegation_request, is_followup_question, rank_texts, relabel_citations,
    render_source_lines, tokenize_for_index, tokenize_for_query, AskMessage, AskPromptPlan,
    AskRole, AskScope, AskSession, AskStatus, AskStepOutcome, ContextSearchIndex, ScoringMode,
    SearchHit, SourceLine, SourcePointer, ASK_MAX_CORPUS_CHARS, ASK_SYSTEM_PROMPT,
    ASK_TOP_K_LIMIT, DELEGATION_CLOSED_NOTICE,
};
pub use domain::{
    FinalUtterance, MeetingMinutes, MinuteCause, MinuteCustomSection, MinuteFishbone, MinutePoint,
    MinuteTerm, MinuteTermAdoption, MinuteTopic, RecordingAggregate, SegmentId, UtteranceSegment,
    UtteranceSpine,
};
pub use hash::{is_valid_sha256_hex, sha256_hex};
pub use minutes::{
    parse_persisted_meeting_minutes_json, validate_minutes_citations, validate_minutes_grounding,
    MinutesValidationError,
};
pub use product::RecordMode;
pub use session::{CustodyReceipt, RecordingEntry, VerifiedCustodyReceipt};
pub use vad::{AllDayVadSegmenter, SegmentDecision, VadPhase, VadSegmenterConfig};
pub use version::{
    validate_build_number, SemanticVersion, KOE_APP_BUILD, KOE_APP_VERSION,
    KOE_GITHUB_DOWNLOAD_PREFIX, KOE_GITHUB_LATEST_RELEASE_API_URL, KOE_GITHUB_RELEASES_URL,
};
