mod blocking;
mod definitions;
mod read_tools;
mod write_tools;

pub use blocking::drive_mcp_tool_blocking;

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
    rt.poll_timers(0, now);

    if read_tools::is_read_tool(name) {
        read_tools::call_read_tool(rt, name, obj, now)
    } else {
        write_tools::call_write_tool(rt, name, obj, now)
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
