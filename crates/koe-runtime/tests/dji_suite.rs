#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "suites/dji/common.rs"]
mod common;
#[path = "suites/dji/d3200_streaming_wav.rs"]
mod d3200_streaming_wav;
#[path = "suites/dji/d3200_wifi_binding.rs"]
mod d3200_wifi_binding;
#[path = "suites/dji/dji_runtime.rs"]
mod dji_runtime;
#[path = "suites/dji/dji_wave2.rs"]
mod dji_wave2;
#[path = "suites/dji/dji_wave3.rs"]
mod dji_wave3;
#[path = "suites/dji/dji_wave4.rs"]
mod dji_wave4;
