use serde_json::{json, Value};
use std::io::{self, Read};

const MAX_CLI_STDIN_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CliArg {
    pub(crate) text: String,
    pub(crate) literal: bool,
}

impl CliArg {
    pub(crate) fn is_flag(&self) -> bool {
        !self.literal && self.text.starts_with('-')
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ToolCliAction {
    List,
    Schema(Option<String>),
    Call { name: String, args: Value },
}

pub(crate) fn is_flag_like_next(arg: &CliArg) -> bool {
    !arg.literal && (arg.text.starts_with("--") || matches!(arg.text.as_str(), "-h" | "-V"))
}

pub(crate) fn parse_json_object(raw: &str) -> Result<Value, String> {
    let value: Value = serde_json::from_str(raw).map_err(|e| format!("无效 JSON 参数：{e}"))?;
    if !value.is_object() {
        return Err("工具参数必须是 JSON 对象（例如 '{\"key\":\"value\"}'）".into());
    }
    Ok(value)
}

fn read_stdin_json_object<R: Read>(reader: R) -> Result<Value, String> {
    let mut raw = String::new();
    let read = reader
        .take(MAX_CLI_STDIN_BYTES + 1)
        .read_to_string(&mut raw)
        .map_err(|e| format!("读取标准输入 JSON 失败：{e}"))?;
    if read as u64 > MAX_CLI_STDIN_BYTES {
        return Err("标准输入 JSON 超过 2 MiB 上限".into());
    }
    if raw.trim().is_empty() {
        return Err("标准输入为空，请提供 JSON 对象".into());
    }
    parse_json_object(&raw)
}

pub(crate) fn parse_tool_cli(tokens: &[CliArg]) -> Result<ToolCliAction, String> {
    parse_tool_cli_with_reader(tokens, || read_stdin_json_object(io::stdin().lock()))
}

fn parse_tool_cli_with_reader<F>(tokens: &[CliArg], read_stdin: F) -> Result<ToolCliAction, String>
where
    F: FnOnce() -> Result<Value, String>,
{
    let mut subcommand: Option<&str> = None;
    let mut rest_start = 0usize;
    for (idx, token) in tokens.iter().enumerate() {
        if !token.literal && token.text == "--json" {
            continue;
        }
        if token.is_flag() {
            return Err(format!("未知参数：{}", token.text));
        }
        subcommand = Some(token.text.as_str());
        rest_start = idx + 1;
        break;
    }

    let Some(sub) = subcommand else {
        return Err("用法：koe tool <list|schema [工具名]|call <工具名> [--json '{...}' | --args '{...}' | --stdin]>".into());
    };
    let rest = &tokens[rest_start..];
    match sub {
        "list" => {
            for token in rest {
                if !token.literal && token.text == "--json" {
                    continue;
                }
                return Err(format!("tool list 不接受参数：{}", token.text));
            }
            Ok(ToolCliAction::List)
        }
        "schema" => {
            let mut target: Option<String> = None;
            for token in rest {
                if !token.literal && token.text == "--json" {
                    continue;
                }
                if token.is_flag() {
                    return Err(format!("未知参数：{}", token.text));
                }
                if target.is_some() {
                    return Err("用法：koe tool schema [工具名] [--json]".into());
                }
                target = Some(token.text.clone());
            }
            Ok(ToolCliAction::Schema(target))
        }
        "call" => parse_tool_call(rest, read_stdin),
        other => Err(format!(
            "未知 tool 子命令：{other}；应为 list、schema 或 call"
        )),
    }
}

fn parse_tool_call<F>(tokens: &[CliArg], read_stdin: F) -> Result<ToolCliAction, String>
where
    F: FnOnce() -> Result<Value, String>,
{
    let mut name: Option<String> = None;
    let mut payload_raw: Option<String> = None;
    let mut from_stdin = false;
    let mut i = 0usize;

    while i < tokens.len() {
        let token = &tokens[i];
        if !token.literal {
            match token.text.as_str() {
                "--args" => {
                    if payload_raw.is_some() || from_stdin {
                        return Err("--json、--args 与 --stdin 只能指定一项作为工具参数".into());
                    }
                    let Some(next) = tokens.get(i + 1) else {
                        return Err("缺少 --args JSON 参数".into());
                    };
                    payload_raw = Some(next.text.clone());
                    i += 2;
                    continue;
                }
                "--json" => {
                    if let Some(next) = tokens.get(i + 1) {
                        let next_trimmed = next.text.trim_start();
                        let looks_like_json_container =
                            next_trimmed.starts_with('{') || next_trimmed.starts_with('[');
                        let should_consume_payload = (name.is_some() || looks_like_json_container)
                            && !is_flag_like_next(next)
                            && payload_raw.is_none()
                            && !from_stdin;
                        if should_consume_payload {
                            payload_raw = Some(next.text.clone());
                            i += 2;
                            continue;
                        }
                    }
                    i += 1;
                    continue;
                }
                "--stdin" => {
                    if payload_raw.is_some() || from_stdin {
                        return Err("--json、--args 与 --stdin 只能指定一项作为工具参数".into());
                    }
                    from_stdin = true;
                    i += 1;
                    continue;
                }
                _ if token.is_flag() => return Err(format!("未知参数：{}", token.text)),
                _ => {}
            }
        }
        if name.is_some() {
            return Err(format!("tool call 不接受多余位置参数：{}", token.text));
        }
        name = Some(token.text.clone());
        i += 1;
    }

    let Some(name) = name.filter(|s| !s.trim().is_empty()) else {
        return Err(
            "用法：koe tool call <工具名> [--json '{...}' | --args '{...}' | --stdin]".into(),
        );
    };
    let args = if from_stdin {
        read_stdin()?
    } else if let Some(raw) = payload_raw {
        parse_json_object(&raw)?
    } else {
        json!({})
    };
    Ok(ToolCliAction::Call { name, args })
}

pub(crate) fn format_tool_list(tools_list: Value) -> Result<Value, String> {
    let tools = tools_list
        .get("tools")
        .and_then(Value::as_array)
        .cloned()
        .ok_or("工具清单格式无效")?;
    Ok(json!({
        "count": tools.len(),
        "tools": tools,
    }))
}

pub(crate) fn format_tool_schema(tools_list: Value, name: Option<&str>) -> Result<Value, String> {
    let tools = tools_list
        .get("tools")
        .and_then(Value::as_array)
        .ok_or("工具清单格式无效")?;
    match name {
        None => Ok(json!({
            "count": tools.len(),
            "tools": tools,
        })),
        Some(wanted) => tools
            .iter()
            .find(|tool| tool.get("name").and_then(Value::as_str) == Some(wanted))
            .cloned()
            .ok_or_else(|| format!("未知工具：{wanted}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(items: &[&str]) -> Vec<CliArg> {
        items
            .iter()
            .map(|s| CliArg {
                text: (*s).into(),
                literal: false,
            })
            .collect()
    }

    #[test]
    fn tool_cli_parses_list_schema_and_call_variants() {
        assert_eq!(
            parse_tool_cli(&args(&["list", "--json"])).unwrap(),
            ToolCliAction::List
        );
        assert_eq!(
            parse_tool_cli(&args(&["--json", "list"])).unwrap(),
            ToolCliAction::List
        );
        assert_eq!(
            parse_tool_cli(&args(&["schema"])).unwrap(),
            ToolCliAction::Schema(None)
        );
        assert_eq!(
            parse_tool_cli(&args(&["schema", "get_record", "--json"])).unwrap(),
            ToolCliAction::Schema(Some("get_record".into()))
        );
        assert_eq!(
            parse_tool_cli(&args(&["call", "get_record", "--json", "{\"record_id\":\"r1\"}"])).unwrap(),
            ToolCliAction::Call {
                name: "get_record".into(),
                args: json!({"record_id": "r1"}),
            }
        );
        assert_eq!(
            parse_tool_cli(&args(&[
                "call",
                "get_record",
                "--args",
                "{\"record_id\":\"r1\"}",
                "--json"
            ]))
            .unwrap(),
            ToolCliAction::Call {
                name: "get_record".into(),
                args: json!({"record_id": "r1"}),
            }
        );
        assert_eq!(
            parse_tool_cli(&args(&["call", "get_today_brief", "--json"])).unwrap(),
            ToolCliAction::Call {
                name: "get_today_brief".into(),
                args: json!({}),
            }
        );
        let stdin_call = parse_tool_cli_with_reader(&args(&["call", "search", "--stdin"]), || {
            read_stdin_json_object(br#"{"query":"hi"}"#.as_slice())
        })
        .unwrap();
        assert_eq!(
            stdin_call,
            ToolCliAction::Call {
                name: "search".into(),
                args: json!({"query": "hi"}),
            }
        );
        let leading_json_stdin =
            parse_tool_cli_with_reader(&args(&["call", "--json", "search", "--stdin"]), || {
                read_stdin_json_object(br#"{"query":"hi"}"#.as_slice())
            })
            .unwrap();
        assert_eq!(
            leading_json_stdin,
            ToolCliAction::Call {
                name: "search".into(),
                args: json!({"query": "hi"}),
            }
        );
        assert_eq!(
            parse_tool_cli(&args(&[
                "call",
                "--json",
                "get_record",
                "--args",
                "{\"record_id\":\"r1\"}"
            ]))
            .unwrap(),
            ToolCliAction::Call {
                name: "get_record".into(),
                args: json!({"record_id": "r1"}),
            }
        );
    }

    #[test]
    fn tool_cli_rejects_non_object_json_and_conflicting_payload_sources() {
        for bad in ["[1,2]", "42", "-1", "\"str\"", "true", "null", "{bad"] {
            assert!(
                parse_tool_cli(&args(&["call", "list_records", "--json", bad])).is_err(),
                "expected error for payload {bad}"
            );
        }
        assert!(parse_tool_cli(&args(&[
            "call",
            "list_records",
            "--args",
            "{}",
            "--stdin"
        ]))
        .is_err());
        assert!(parse_tool_cli(&args(&[
            "call",
            "list_records",
            "--json",
            "{}",
            "--args",
            "{}"
        ]))
        .is_err());
    }
}
