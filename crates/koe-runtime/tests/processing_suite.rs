#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "support/mod.rs"]
mod support;
#[path = "suites/processing/app_update.rs"]
mod app_update;
#[path = "suites/processing/cloud_workflow.rs"]
mod cloud_workflow;
#[path = "suites/processing/continuous_live_minutes.rs"]
mod continuous_live_minutes;
#[path = "suites/processing/minutes_ask_quality.rs"]
mod minutes_ask_quality;
