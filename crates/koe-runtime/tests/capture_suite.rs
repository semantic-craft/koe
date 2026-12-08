#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "suites/capture/all_day_speech.rs"]
mod all_day_speech;
#[path = "suites/capture/all_day_vad.rs"]
mod all_day_vad;
#[path = "suites/capture/capture_playback.rs"]
mod capture_playback;
#[path = "suites/capture/capture_studio.rs"]
mod capture_studio;
#[path = "suites/capture/capture_timeline.rs"]
mod capture_timeline;
#[path = "suites/capture/dual_capture.rs"]
mod dual_capture;
#[cfg(unix)]
#[allow(unsafe_code)]
#[path = "suites/capture/dual_capture_fault.rs"]
mod dual_capture_fault;
#[path = "suites/capture/formal_all_day_vad.rs"]
mod formal_all_day_vad;
#[path = "suites/capture/microphone.rs"]
mod microphone;
