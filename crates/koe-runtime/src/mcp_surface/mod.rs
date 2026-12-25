mod blocking;
mod confirm;
mod control_records;
mod control_settings_ui;
mod definitions;
mod read_tools;
mod workspace_views;
mod write_tools;

pub use blocking::drive_mcp_tool_blocking;
pub(crate) use confirm::ConfirmTokenStore;

use serde_json::Value;

use crate::KoeRuntime;

/// JSON-RPC parameter or tool-routing error returned before domain execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpToolError {
    /// Standard JSON-RPC error code (such as `-32602` for invalid params).
    pub code: i64,
    /// Human-readable error message.
    pub message: String,
}

impl McpToolError {
    fn invalid_params(message: impl Into<String>) -> Self {
        Self {
            code: -32602,
            message: message.into(),
        }
    }
}

/// Step result returned by [`KoeRuntime::call_mcp_tool_step`].
#[derive(Debug, Clone)]
pub enum McpToolCallState {
    /// Synchronous tool completion (`Ok(payload)` or `Err(domain_error)` mapped to `isError: true`).
    Completed(Result<Value, String>),
    /// Asynchronous `ask` job: assistant message identity and the submitted scope.
    PendingAsk(String, crate::SearchScope),
}

pub(crate) fn dispatch_tool_step(
    rt: &mut KoeRuntime,
    name: &str,
    args: &Value,
    now: u64,
) -> Result<McpToolCallState, McpToolError> {
    let obj = args
        .as_object()
        .ok_or_else(|| McpToolError::invalid_params("工具参数必须是对象"))?;
    if !rt.is_readonly_fast() {
        rt.poll_timers(0, now);
    }

    match name {
        "get_workspace_view" => rt.mcp_call_get_workspace_view(obj, now),
        "prepare_destructive_action" => rt.mcp_prepare_destructive_action(obj, now),
        "batch_manage_records" | "manage_trash" | "daily_rollup_control" | "import_export" => {
            control_records::call_record_control_tool(rt, name, obj, now)
        }
        "capture_control"
        | "playback_control"
        | "configure_settings"
        | "dji_control"
        | "ui_control" => control_settings_ui::call_settings_ui_tool(rt, name, obj, now),
        _ if read_tools::is_read_tool(name) => read_tools::call_read_tool(rt, name, obj, now),
        _ => write_tools::call_write_tool(rt, name, obj, now),
    }
}

pub(crate) fn poll_ask_for(
    rt: &mut KoeRuntime,
    message_id: &str,
    scope: &crate::SearchScope,
    elapsed_ms: u64,
    now: u64,
) -> Option<Result<Value, String>> {
    read_tools::poll_ask_for(rt, message_id, scope, elapsed_ms, now)
}

pub(crate) fn tool_definitions() -> Vec<Value> {
    definitions::tool_definitions()
}

pub(crate) fn tools_list() -> Value {
    definitions::tools_list()
}

pub(crate) fn is_read_only_tool(name: &str) -> bool {
    definitions::is_read_only_tool(name)
}

#[cfg(test)]
pub(crate) fn validate_import_file_path_for_home(
    raw: &str,
    home: &std::path::Path,
) -> Result<String, McpToolError> {
    control_records::validate_mcp_fs_path_for_test(
        raw,
        control_records::PathExpectation::ExistingFile,
        home,
    )
}
