//! D3200 BLE protocol framing, typed telemetry/catalog models, commands, Wi-Fi SoftAP,
//! `03.56+` binding authentication, and slice unpacking.

pub mod binding;
pub mod commands;
pub mod frame;
pub mod models;
pub mod slice_marks;
pub mod transport;
pub mod wifi;
