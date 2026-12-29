//! Deterministic audio container muxing, WAV framing/resampling, VAD segmentation, and silence squeezing.

pub mod ogg_opus;
pub mod silence_squeeze;
pub mod vad;
pub mod wav;
pub mod waveform;
