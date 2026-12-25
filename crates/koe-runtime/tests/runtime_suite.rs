#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "support/mod.rs"]
mod support;
#[path = "suites/runtime/ble_protocol_regressions.rs"]
mod ble_protocol_regressions;
#[path = "suites/runtime/extreme_opt_regression.rs"]
mod extreme_opt_regression;
#[path = "suites/runtime/flight_recorder_replay.rs"]
mod flight_recorder_replay;
#[path = "suites/runtime/fs_fault_injection.rs"]
mod fs_fault_injection;
#[path = "suites/runtime/platform_profile.rs"]
mod platform_profile;
