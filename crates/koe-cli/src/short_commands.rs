use serde_json::{json, Map, Value};

use crate::tool_cli::{is_flag_like_next, parse_json_object, CliArg};

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ShortCommandCall {
    pub(crate) tool: &'static str,
    pub(crate) args: Value,
}

pub(crate) fn is_short_command(command: &str) -> bool {
    matches!(
        command,
        "view"
            | "capture"
            | "playback"
            | "ui"
            | "rollup"
            | "import"
            | "export"
            | "trash"
            | "dji"
            | "settings"
    )
}

pub(crate) fn parse_short_command(
    command: &str,
    tokens: &[CliArg],
) -> Result<ShortCommandCall, String> {
    match command {
        "view" => parse_view(tokens),
        "capture" => parse_capture(tokens),
        "playback" => parse_playback(tokens),
        "ui" => parse_ui(tokens),
        "rollup" => parse_rollup(tokens),
        "import" => parse_import(tokens),
        "export" => parse_export(tokens),
        "trash" => parse_trash(tokens),
        "dji" => parse_dji(tokens),
        "settings" => parse_settings(tokens),
        other => Err(format!("未知命令：{other}")),
    }
}

fn normalize_slug(raw: &str) -> String {
    raw.trim().replace('-', "_")
}

fn parse_bool(raw: &str, flag: &str) -> Result<bool, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "on" | "yes" => Ok(true),
        "false" | "0" | "off" | "no" => Ok(false),
        _ => Err(format!("{flag} 需要布尔值（true/false 或 on/off），收到：{raw}")),
    }
}

fn parse_u64(raw: &str, label: &str) -> Result<u64, String> {
    raw.trim()
        .parse::<u64>()
        .map_err(|_| format!("{label} 必须是非负整数，收到：{raw}"))
}

fn next_value<'a>(tokens: &'a [CliArg], index: usize, flag: &str) -> Result<&'a str, String> {
    tokens
        .get(index + 1)
        .map(|arg| arg.text.as_str())
        .ok_or_else(|| format!("缺少 {flag} 参数值"))
}

fn reject_extra_positionals(positionals: &[String], usage: &str) -> Result<(), String> {
    if !positionals.is_empty() {
        return Err(format!("多余参数：{}；用法：{usage}", positionals.join(" ")));
    }
    Ok(())
}

fn parse_view(tokens: &[CliArg]) -> Result<ShortCommandCall, String> {
    const USAGE: &str = "koe view <切面> [--date <YYYY-MM-DD>] [--record <ID>]";
    let mut slice: Option<String> = None;
    let mut date: Option<String> = None;
    let mut record_id: Option<String> = None;
    let mut i = 0usize;

    while i < tokens.len() {
        let token = &tokens[i];
        if !token.literal {
            match token.text.as_str() {
                "--json" => {
                    i += 1;
                    continue;
                }
                "--date" => {
                    date = Some(next_value(tokens, i, "--date")?.to_owned());
                    i += 2;
                    continue;
                }
                "--record" => {
                    record_id = Some(next_value(tokens, i, "--record")?.to_owned());
                    i += 2;
                    continue;
                }
                _ if token.is_flag() => return Err(format!("未知参数：{}", token.text)),
                _ => {}
            }
        }
        if slice.is_some() {
            return Err(format!("多余参数：{}；用法：{USAGE}", token.text));
        }
        slice = Some(normalize_slug(&token.text));
        i += 1;
    }

    let Some(view) = slice.filter(|s| !s.is_empty()) else {
        return Err(format!("用法：{USAGE}"));
    };
    let mut args = Map::new();
    args.insert("view".into(), Value::String(view));
    if let Some(date) = date {
        args.insert("date".into(), Value::String(date));
    }
    if let Some(record_id) = record_id {
        args.insert("record_id".into(), Value::String(record_id));
    }
    Ok(ShortCommandCall {
        tool: "get_workspace_view",
        args: Value::Object(args),
    })
}

fn parse_capture(tokens: &[CliArg]) -> Result<ShortCommandCall, String> {
    const USAGE: &str = "koe capture <action> [--mode ...] [--source ...] [--enabled true|false] [--record <ID>] [--input-id <ID>] [--stay-on-page true|false]";
    let mut action: Option<String> = None;
    let mut positionals: Vec<String> = Vec::new();
    let mut mode: Option<String> = None;
    let mut source: Option<String> = None;
    let mut enabled: Option<bool> = None;
    let mut record_id: Option<String> = None;
    let mut input_id: Option<String> = None;
    let mut stay_on_page: Option<bool> = None;
    let mut i = 0usize;

    while i < tokens.len() {
        let token = &tokens[i];
        if !token.literal {
            match token.text.as_str() {
                "--json" => {
                    i += 1;
                    continue;
                }
                "--mode" => {
                    mode = Some(normalize_slug(next_value(tokens, i, "--mode")?));
                    i += 2;
                    continue;
                }
                "--source" => {
                    source = Some(next_value(tokens, i, "--source")?.to_owned());
                    i += 2;
                    continue;
                }
                "--enabled" => {
                    enabled = Some(parse_bool(next_value(tokens, i, "--enabled")?, "--enabled")?);
                    i += 2;
                    continue;
                }
                "--record" => {
                    record_id = Some(next_value(tokens, i, "--record")?.to_owned());
                    i += 2;
                    continue;
                }
                "--input-id" => {
                    input_id = Some(next_value(tokens, i, "--input-id")?.to_owned());
                    i += 2;
                    continue;
                }
                "--stay-on-page" => {
                    stay_on_page = Some(parse_bool(
                        next_value(tokens, i, "--stay-on-page")?,
                        "--stay-on-page",
                    )?);
                    i += 2;
                    continue;
                }
                _ if token.is_flag() => return Err(format!("未知参数：{}", token.text)),
                _ => {}
            }
        }
        if action.is_none() {
            action = Some(normalize_slug(&token.text));
        } else {
            positionals.push(token.text.clone());
        }
        i += 1;
    }

    let Some(action) = action.filter(|s| !s.is_empty()) else {
        return Err(format!("用法：{USAGE}"));
    };
    if let Some(first) = positionals.first() {
        match action.as_str() {
            "start_mode" if mode.is_none() && positionals.len() == 1 => {
                mode = Some(normalize_slug(first));
                positionals.clear();
            }
            "promote_to_meeting" if record_id.is_none() && positionals.len() == 1 => {
                record_id = Some(first.clone());
                positionals.clear();
            }
            "select_source" if source.is_none() && positionals.len() == 1 => {
                source = Some(first.clone());
                positionals.clear();
            }
            "set_system_audio" if enabled.is_none() && positionals.len() == 1 => {
                enabled = Some(parse_bool(first, "enabled")?);
                positionals.clear();
            }
            _ => {}
        }
    }
    reject_extra_positionals(&positionals, USAGE)?;

    let mut args = Map::new();
    args.insert("action".into(), Value::String(action));
    if let Some(mode) = mode {
        args.insert("mode".into(), Value::String(mode));
    }
    if let Some(source) = source {
        args.insert("source".into(), Value::String(source));
    }
    if let Some(enabled) = enabled {
        args.insert("enabled".into(), Value::Bool(enabled));
    }
    if let Some(record_id) = record_id {
        args.insert("record_id".into(), Value::String(record_id));
    }
    if let Some(input_id) = input_id {
        args.insert("input_id".into(), Value::String(input_id));
    }
    if let Some(stay_on_page) = stay_on_page {
        args.insert("stay_on_page".into(), Value::Bool(stay_on_page));
    }
    Ok(ShortCommandCall {
        tool: "capture_control",
        args: Value::Object(args),
    })
}

fn parse_playback(tokens: &[CliArg]) -> Result<ShortCommandCall, String> {
    const USAGE: &str = "koe playback <play|pause|seek|select-lane> [--position-ms <ms>] [--lane <lane>]";
    let mut action: Option<String> = None;
    let mut positionals: Vec<String> = Vec::new();
    let mut position_ms: Option<u64> = None;
    let mut lane: Option<String> = None;
    let mut i = 0usize;

    while i < tokens.len() {
        let token = &tokens[i];
        if !token.literal {
            match token.text.as_str() {
                "--json" => {
                    i += 1;
                    continue;
                }
                "--position-ms" => {
                    position_ms = Some(parse_u64(
                        next_value(tokens, i, "--position-ms")?,
                        "--position-ms",
                    )?);
                    i += 2;
                    continue;
                }
                "--lane" => {
                    lane = Some(normalize_slug(next_value(tokens, i, "--lane")?));
                    i += 2;
                    continue;
                }
                _ if token.is_flag() => return Err(format!("未知参数：{}", token.text)),
                _ => {}
            }
        }
        if action.is_none() {
            action = Some(normalize_slug(&token.text));
        } else {
            positionals.push(token.text.clone());
        }
        i += 1;
    }

    let Some(action) = action.filter(|s| !s.is_empty()) else {
        return Err(format!("用法：{USAGE}"));
    };
    if let Some(first) = positionals.first() {
        match action.as_str() {
            "seek" if position_ms.is_none() && positionals.len() == 1 => {
                position_ms = Some(parse_u64(first, "position_ms")?);
                positionals.clear();
            }
            "select_lane" if lane.is_none() && positionals.len() == 1 => {
                lane = Some(normalize_slug(first));
                positionals.clear();
            }
            _ => {}
        }
    }
    reject_extra_positionals(&positionals, USAGE)?;

    let mut args = Map::new();
    args.insert("action".into(), Value::String(action));
    if let Some(position_ms) = position_ms {
        args.insert("position_ms".into(), json!(position_ms));
    }
    if let Some(lane) = lane {
        args.insert("lane".into(), Value::String(lane));
    }
    Ok(ShortCommandCall {
        tool: "playback_control",
        args: Value::Object(args),
    })
}

fn parse_ui(tokens: &[CliArg]) -> Result<ShortCommandCall, String> {
    const USAGE: &str = "koe ui <navigate|back|select-record|open-source|select-all-day-date|select-quick-note|select-live-minutes|search|set-record-window|set-ask-scope|clear-error|check-update|window> [args...]";
    let mut raw_action: Option<String> = None;
    let mut positionals: Vec<String> = Vec::new();
    let mut limit: Option<u64> = None;
    let mut record_id: Option<String> = None;
    let mut i = 0usize;

    while i < tokens.len() {
        let token = &tokens[i];
        if !token.literal {
            match token.text.as_str() {
                "--json" => {
                    i += 1;
                    continue;
                }
                "--limit" => {
                    let parsed = parse_u64(next_value(tokens, i, "--limit")?, "--limit")?;
                    if !(1..=100).contains(&parsed) {
                        return Err("--limit 必须在 1 到 100 之间".into());
                    }
                    limit = Some(parsed);
                    i += 2;
                    continue;
                }
                "--record" => {
                    record_id = Some(next_value(tokens, i, "--record")?.to_owned());
                    i += 2;
                    continue;
                }
                _ if token.is_flag() => return Err(format!("未知参数：{}", token.text)),
                _ => {}
            }
        }
        if raw_action.is_none() {
            raw_action = Some(normalize_slug(&token.text));
        } else {
            positionals.push(token.text.clone());
        }
        i += 1;
    }

    let Some(action) = raw_action.filter(|s| !s.is_empty()) else {
        return Err(format!("用法：{USAGE}"));
    };
    let mut args = Map::new();
    match action.as_str() {
        "navigate" => {
            if limit.is_some() || record_id.is_some() || positionals.len() != 1 {
                return Err("用法：koe ui navigate <section>".into());
            }
            args.insert("action".into(), "navigate".into());
            args.insert("section".into(), Value::String(normalize_slug(&positionals[0])));
        }
        "back" | "clear_error" | "check_update" => {
            if limit.is_some() || record_id.is_some() || !positionals.is_empty() {
                return Err(format!("用法：koe ui {}", action.replace('_', "-")));
            }
            args.insert("action".into(), Value::String(action));
        }
        "select_record" => {
            if limit.is_some() {
                return Err("select-record 不接受 --limit".into());
            }
            let target = match (record_id, positionals.as_slice()) {
                (Some(id), []) => id,
                (None, [id]) => id.clone(),
                _ => return Err("用法：koe ui select-record <record_id>".into()),
            };
            args.insert("action".into(), "select_record".into());
            args.insert("record_id".into(), Value::String(target));
        }
        "open_source" => {
            if limit.is_some() || record_id.is_some() || positionals.len() != 2 {
                return Err("用法：koe ui open-source <record_id> <segment_id>".into());
            }
            args.insert("action".into(), "open_source".into());
            args.insert("record_id".into(), Value::String(positionals[0].clone()));
            args.insert("segment_id".into(), Value::String(positionals[1].clone()));
        }
        "select_all_day_date" => {
            if limit.is_some() || record_id.is_some() || positionals.len() != 1 {
                return Err("用法：koe ui select-all-day-date <YYYY-MM-DD>".into());
            }
            args.insert("action".into(), "select_all_day_date".into());
            args.insert("date".into(), Value::String(positionals[0].clone()));
        }
        "select_quick_note" | "select_live_minutes" => {
            if limit.is_some() {
                return Err(format!("{action} 不接受 --limit"));
            }
            let target = match (record_id, positionals.as_slice()) {
                (None, []) => None,
                (Some(id), []) => Some(id),
                (None, [id]) => Some(id.clone()),
                _ => return Err(format!("用法：koe ui {} [record_id]", action.replace('_', "-"))),
            };
            args.insert("action".into(), Value::String(action));
            if let Some(id) = target {
                args.insert("record_id".into(), Value::String(id));
            }
        }
        "search" | "search_records" => {
            if record_id.is_some() || positionals.is_empty() {
                return Err("用法：koe ui search <query> [--limit <1..100>]".into());
            }
            args.insert("action".into(), "search_records".into());
            args.insert("query".into(), Value::String(positionals.join(" ")));
            if let Some(limit) = limit {
                args.insert("limit".into(), json!(limit));
            }
        }
        "set_record_window" => {
            if limit.is_some() || record_id.is_some() || positionals.len() != 1 {
                return Err("用法：koe ui set-record-window <days|all>".into());
            }
            args.insert("action".into(), "set_record_window".into());
            let raw = positionals[0].trim();
            if raw.eq_ignore_ascii_case("all") || raw.eq_ignore_ascii_case("none") {
                args.insert("window_days".into(), Value::Null);
            } else {
                let days = parse_u64(raw, "window_days")?;
                if days == 0 {
                    return Err("window_days 必须大于等于 1，或传 all".into());
                }
                args.insert("window_days".into(), json!(days));
            }
        }
        "set_ask_scope" => {
            if limit.is_some() || positionals.is_empty() || positionals.len() > 2 {
                return Err("用法：koe ui set-ask-scope <all|record> [--record <ID>]".into());
            }
            let scope = positionals[0].trim().to_owned();
            let scoped_record = match (record_id, positionals.get(1)) {
                (Some(id), None) => Some(id),
                (None, Some(id)) => Some(id.clone()),
                (None, None) => None,
                (Some(_), Some(_)) => {
                    return Err("用法：koe ui set-ask-scope <all|record> [--record <ID>]".into())
                }
            };
            args.insert("action".into(), "set_ask_scope".into());
            args.insert("scope".into(), Value::String(scope));
            if let Some(id) = scoped_record {
                args.insert("record_id".into(), Value::String(id));
            }
        }
        "window" => {
            if limit.is_some() || record_id.is_some() || positionals.len() != 1 {
                return Err("用法：koe ui window <status|show|hide|focus>".into());
            }
            args.insert("action".into(), "window".into());
            args.insert(
                "window_action".into(),
                Value::String(normalize_slug(&positionals[0])),
            );
        }
        other => return Err(format!("未知 ui 子命令：{other}；用法：{USAGE}")),
    }
    Ok(ShortCommandCall {
        tool: "ui_control",
        args: Value::Object(args),
    })
}

fn parse_rollup(tokens: &[CliArg]) -> Result<ShortCommandCall, String> {
    const USAGE: &str = "koe rollup <get|generate> <YYYY-MM-DD> [--if-stale]";
    let mut action: Option<String> = None;
    let mut date: Option<String> = None;
    let mut if_stale = false;
    let mut i = 0usize;

    while i < tokens.len() {
        let token = &tokens[i];
        if !token.literal {
            match token.text.as_str() {
                "--json" => {
                    i += 1;
                    continue;
                }
                "--if-stale" => {
                    if_stale = true;
                    i += 1;
                    continue;
                }
                "--date" => {
                    date = Some(next_value(tokens, i, "--date")?.to_owned());
                    i += 2;
                    continue;
                }
                _ if token.is_flag() => return Err(format!("未知参数：{}", token.text)),
                _ => {}
            }
        }
        if action.is_none() {
            action = Some(normalize_slug(&token.text));
        } else if date.is_none() {
            date = Some(token.text.clone());
        } else {
            return Err(format!("多余参数：{}；用法：{USAGE}", token.text));
        }
        i += 1;
    }

    let (Some(action), Some(date)) = (action, date) else {
        return Err(format!("用法：{USAGE}"));
    };
    let mut args = Map::new();
    args.insert("action".into(), Value::String(action));
    args.insert("date".into(), Value::String(date));
    if if_stale {
        args.insert("if_stale".into(), Value::Bool(true));
    }
    Ok(ShortCommandCall {
        tool: "daily_rollup_control",
        args: Value::Object(args),
    })
}

fn parse_import(tokens: &[CliArg]) -> Result<ShortCommandCall, String> {
    const USAGE: &str = "koe import <绝对路径>";
    let mut path: Option<String> = None;
    for token in tokens {
        if !token.literal && token.text == "--json" {
            continue;
        }
        if token.is_flag() {
            return Err(format!("未知参数：{}", token.text));
        }
        if path.is_some() {
            return Err(format!("多余参数：{}；用法：{USAGE}", token.text));
        }
        path = Some(token.text.clone());
    }
    let Some(path) = path.filter(|p| !p.trim().is_empty()) else {
        return Err(format!("用法：{USAGE}"));
    };
    Ok(ShortCommandCall {
        tool: "import_export",
        args: json!({"action": "import_file", "path": path}),
    })
}

fn parse_export(tokens: &[CliArg]) -> Result<ShortCommandCall, String> {
    const USAGE: &str = "koe export <workspace <path> [--record <ID> | --date <YYYY-MM-DD>] | records <directory> <id1> [id2...]> [--no-analysis] [--no-sources]";
    let mut mode: Option<String> = None;
    let mut positionals: Vec<String> = Vec::new();
    let mut record_id: Option<String> = None;
    let mut date: Option<String> = None;
    let mut include_analysis = true;
    let mut include_sources = true;
    let mut i = 0usize;

    while i < tokens.len() {
        let token = &tokens[i];
        if !token.literal {
            match token.text.as_str() {
                "--json" => {
                    i += 1;
                    continue;
                }
                "--record" => {
                    record_id = Some(next_value(tokens, i, "--record")?.to_owned());
                    i += 2;
                    continue;
                }
                "--date" => {
                    date = Some(next_value(tokens, i, "--date")?.to_owned());
                    i += 2;
                    continue;
                }
                "--no-analysis" => {
                    include_analysis = false;
                    i += 1;
                    continue;
                }
                "--no-sources" => {
                    include_sources = false;
                    i += 1;
                    continue;
                }
                _ if token.is_flag() => return Err(format!("未知参数：{}", token.text)),
                _ => {}
            }
        }
        if mode.is_none() {
            mode = Some(normalize_slug(&token.text));
        } else {
            positionals.push(token.text.clone());
        }
        i += 1;
    }

    let Some(mode) = mode else {
        return Err(format!("用法：{USAGE}"));
    };
    let mut args = Map::new();
    args.insert("include_analysis".into(), Value::Bool(include_analysis));
    args.insert("include_sources".into(), Value::Bool(include_sources));
    match mode.as_str() {
        "workspace" => {
            if positionals.len() != 1 {
                return Err(
                    "用法：koe export workspace <path> [--record <ID> | --date <YYYY-MM-DD>] [--no-analysis] [--no-sources]"
                        .into(),
                );
            }
            args.insert("action".into(), "export_workspace_markdown".into());
            args.insert("path".into(), Value::String(positionals[0].clone()));
            if let Some(id) = record_id {
                args.insert("record_id".into(), Value::String(id));
            }
            if let Some(date) = date {
                args.insert("date".into(), Value::String(date));
            }
        }
        "records" => {
            if record_id.is_some() || date.is_some() || positionals.len() < 2 {
                return Err(
                    "用法：koe export records <directory> <id1> [id2...] [--no-analysis] [--no-sources]"
                        .into(),
                );
            }
            args.insert("action".into(), "export_records_markdown".into());
            args.insert("directory".into(), Value::String(positionals[0].clone()));
            args.insert("record_ids".into(), json!(positionals[1..]));
        }
        other => return Err(format!("未知 export 子命令：{other}；应为 workspace 或 records")),
    }
    Ok(ShortCommandCall {
        tool: "import_export",
        args: Value::Object(args),
    })
}

fn parse_trash(tokens: &[CliArg]) -> Result<ShortCommandCall, String> {
    const USAGE: &str = "koe trash <list|restore <id>|prepare-purge <id>|purge <id> --confirm-token <tok>|prepare-empty|empty --confirm-token <tok>>";
    let mut action: Option<String> = None;
    let mut positionals: Vec<String> = Vec::new();
    let mut confirm_token: Option<String> = None;
    let mut i = 0usize;

    while i < tokens.len() {
        let token = &tokens[i];
        if !token.literal {
            match token.text.as_str() {
                "--json" => {
                    i += 1;
                    continue;
                }
                "--confirm-token" => {
                    confirm_token = Some(next_value(tokens, i, "--confirm-token")?.to_owned());
                    i += 2;
                    continue;
                }
                _ if token.is_flag() => return Err(format!("未知参数：{}", token.text)),
                _ => {}
            }
        }
        if action.is_none() {
            action = Some(normalize_slug(&token.text));
        } else {
            positionals.push(token.text.clone());
        }
        i += 1;
    }

    let Some(action) = action else {
        return Err(format!("用法：{USAGE}"));
    };
    match action.as_str() {
        "list" => {
            if confirm_token.is_some() || !positionals.is_empty() {
                return Err("用法：koe trash list".into());
            }
            Ok(ShortCommandCall {
                tool: "manage_trash",
                args: json!({"action": "list"}),
            })
        }
        "restore" => {
            if confirm_token.is_some() || positionals.len() != 1 {
                return Err("用法：koe trash restore <record_id>".into());
            }
            Ok(ShortCommandCall {
                tool: "manage_trash",
                args: json!({"action": "restore", "record_id": positionals[0]}),
            })
        }
        "prepare_purge" => {
            if confirm_token.is_some() || positionals.len() != 1 {
                return Err("用法：koe trash prepare-purge <record_id>".into());
            }
            Ok(ShortCommandCall {
                tool: "prepare_destructive_action",
                args: json!({"operation": "purge_record", "record_id": positionals[0]}),
            })
        }
        "purge" | "purge_record" => {
            let Some(token) = confirm_token else {
                return Err("用法：koe trash purge <record_id> --confirm-token <tok>".into());
            };
            if positionals.len() != 1 {
                return Err("用法：koe trash purge <record_id> --confirm-token <tok>".into());
            }
            Ok(ShortCommandCall {
                tool: "manage_trash",
                args: json!({
                    "action": "purge_record",
                    "record_id": positionals[0],
                    "confirm_token": token,
                }),
            })
        }
        "prepare_empty" => {
            if confirm_token.is_some() || !positionals.is_empty() {
                return Err("用法：koe trash prepare-empty".into());
            }
            Ok(ShortCommandCall {
                tool: "prepare_destructive_action",
                args: json!({"operation": "empty_trash"}),
            })
        }
        "empty" | "empty_trash" => {
            let Some(token) = confirm_token else {
                return Err("用法：koe trash empty --confirm-token <tok>".into());
            };
            if !positionals.is_empty() {
                return Err("用法：koe trash empty --confirm-token <tok>".into());
            }
            Ok(ShortCommandCall {
                tool: "manage_trash",
                args: json!({
                    "action": "empty_trash",
                    "confirm_token": token,
                }),
            })
        }
        other => Err(format!("未知 trash 子命令：{other}；用法：{USAGE}")),
    }
}

fn parse_dji(tokens: &[CliArg]) -> Result<ShortCommandCall, String> {
    const USAGE: &str = "koe dji <set-tx-recording <slot> <on|off>|import-volume <vol_id>|remember-volume <vol_id>|prepare-clean <vol_id> [--expected-count <n>]|clean-volume <vol_id> --confirm-token <tok> [--expected-count <n>]> ";
    let mut action: Option<String> = None;
    let mut positionals: Vec<String> = Vec::new();
    let mut expected_count: Option<u64> = None;
    let mut confirm_token: Option<String> = None;
    let mut i = 0usize;

    while i < tokens.len() {
        let token = &tokens[i];
        if !token.literal {
            match token.text.as_str() {
                "--json" => {
                    i += 1;
                    continue;
                }
                "--expected-count" => {
                    expected_count = Some(parse_u64(
                        next_value(tokens, i, "--expected-count")?,
                        "--expected-count",
                    )?);
                    i += 2;
                    continue;
                }
                "--confirm-token" => {
                    confirm_token = Some(next_value(tokens, i, "--confirm-token")?.to_owned());
                    i += 2;
                    continue;
                }
                _ if token.is_flag() => return Err(format!("未知参数：{}", token.text)),
                _ => {}
            }
        }
        if action.is_none() {
            action = Some(normalize_slug(&token.text));
        } else {
            positionals.push(token.text.clone());
        }
        i += 1;
    }

    let Some(action) = action else {
        return Err(format!("用法：{}", USAGE.trim()));
    };
    match action.as_str() {
        "set_tx_recording" | "set_tx_internal_recording" => {
            if expected_count.is_some() || confirm_token.is_some() || positionals.len() != 2 {
                return Err("用法：koe dji set-tx-recording <slot> <on|off>".into());
            }
            let slot = parse_u64(&positionals[0], "slot")?;
            let active = parse_bool(&positionals[1], "active")?;
            Ok(ShortCommandCall {
                tool: "dji_control",
                args: json!({
                    "action": "set_tx_internal_recording",
                    "slot": slot,
                    "active": active,
                }),
            })
        }
        "import_volume" | "remember_volume" => {
            if expected_count.is_some() || confirm_token.is_some() || positionals.len() != 1 {
                return Err(format!("用法：koe dji {} <vol_id>", action.replace('_', "-")));
            }
            Ok(ShortCommandCall {
                tool: "dji_control",
                args: json!({
                    "action": action,
                    "volume_id": positionals[0],
                }),
            })
        }
        "prepare_clean" => {
            if confirm_token.is_some() || positionals.len() != 1 {
                return Err("用法：koe dji prepare-clean <vol_id> [--expected-count <n>]".into());
            }
            let mut args = Map::new();
            args.insert("operation".into(), "clean_verified_volume".into());
            args.insert("volume_id".into(), Value::String(positionals[0].clone()));
            if let Some(count) = expected_count {
                args.insert("expected_count".into(), json!(count));
            }
            Ok(ShortCommandCall {
                tool: "prepare_destructive_action",
                args: Value::Object(args),
            })
        }
        "clean_volume" | "clean_verified_volume" => {
            let Some(token) = confirm_token else {
                return Err(
                    "用法：koe dji clean-volume <vol_id> --confirm-token <tok> [--expected-count <n>]"
                        .into(),
                );
            };
            if positionals.len() != 1 {
                return Err(
                    "用法：koe dji clean-volume <vol_id> --confirm-token <tok> [--expected-count <n>]"
                        .into(),
                );
            }
            let mut args = Map::new();
            args.insert("action".into(), "clean_verified_volume".into());
            args.insert("volume_id".into(), Value::String(positionals[0].clone()));
            args.insert("confirm_token".into(), Value::String(token));
            if let Some(count) = expected_count {
                args.insert("expected_count".into(), json!(count));
            }
            Ok(ShortCommandCall {
                tool: "dji_control",
                args: Value::Object(args),
            })
        }
        other => Err(format!("未知 dji 子命令：{other}；用法：{}", USAGE.trim())),
    }
}

fn parse_settings(tokens: &[CliArg]) -> Result<ShortCommandCall, String> {
    const USAGE: &str = "koe settings <retention|audio-policy|inbox-sync|inbox-poll|speech|provider|dji> [--json '{...}' | 对应参数]";
    let mut domain_raw: Option<String> = None;
    let mut rest_start = 0usize;
    for (idx, token) in tokens.iter().enumerate() {
        if !token.literal && token.text == "--json" {
            let is_only_domain = tokens.get(idx + 2).is_none();
            if is_only_domain || tokens.get(idx + 1).is_none_or(is_flag_like_next) {
                continue;
            }
            return Err(format!("用法：{USAGE}"));
        }
        if token.is_flag() {
            return Err(format!("未知参数：{}", token.text));
        }
        domain_raw = Some(normalize_slug(&token.text));
        rest_start = idx + 1;
        break;
    }

    let Some(domain_raw) = domain_raw.filter(|s| !s.is_empty()) else {
        return Err(format!("用法：{USAGE}"));
    };
    let rest = &tokens[rest_start..];
    if domain_raw == "inbox_poll" {
        for token in rest {
            if !token.literal && token.text == "--json" {
                continue;
            }
            return Err(format!("settings inbox-poll 不接受参数：{}", token.text));
        }
        return Ok(ShortCommandCall {
            tool: "configure_settings",
            args: json!({"domain": "inbox_sync", "inbox_action": "poll"}),
        });
    }

    let canonical_domain = match domain_raw.as_str() {
        "speech" | "provider" | "audio_policy" | "retention" | "inbox_sync" | "dji" => {
            domain_raw.as_str()
        }
        other => {
            return Err(format!(
                "未知 settings 域：{other}；应为 retention、audio-policy、inbox-sync、inbox-poll、speech、provider 或 dji"
            ));
        }
    };

    let mut payload_raw: Option<String> = None;
    let mut domain_tokens: Vec<&CliArg> = Vec::new();
    let mut i = 0usize;
    while i < rest.len() {
        let token = &rest[i];
        if !token.literal && token.text == "--json" {
            if let Some(next) = rest.get(i + 1) {
                if !is_flag_like_next(next) && payload_raw.is_none() {
                    payload_raw = Some(next.text.clone());
                    i += 2;
                    continue;
                }
            }
            i += 1;
            continue;
        }
        domain_tokens.push(token);
        i += 1;
    }

    if let Some(raw) = payload_raw {
        if !domain_tokens.is_empty() {
            return Err("settings --json '{...}' 不能与其它参数混用".into());
        }
        let mut obj = match parse_json_object(&raw)? {
            Value::Object(map) => map,
            _ => return Err("工具参数必须是 JSON 对象".into()),
        };
        if let Some(existing) = obj.get("domain") {
            if existing.as_str() != Some(canonical_domain) {
                return Err(format!(
                    "JSON 中的 domain ({existing}) 与命令域 {canonical_domain} 不一致"
                ));
            }
        }
        obj.insert("domain".into(), Value::String(canonical_domain.into()));
        return Ok(ShortCommandCall {
            tool: "configure_settings",
            args: Value::Object(obj),
        });
    }

    let mut obj = Map::new();
    obj.insert("domain".into(), Value::String(canonical_domain.into()));
    parse_settings_domain_flags(canonical_domain, &domain_tokens, &mut obj)?;
    Ok(ShortCommandCall {
        tool: "configure_settings",
        args: Value::Object(obj),
    })
}

fn parse_settings_domain_flags(
    domain: &str,
    tokens: &[&CliArg],
    out: &mut Map<String, Value>,
) -> Result<(), String> {
    let next_val = |idx: usize, flag: &str| -> Result<&str, String> {
        tokens
            .get(idx + 1)
            .map(|a| a.text.as_str())
            .ok_or_else(|| format!("缺少 {flag} 参数值"))
    };
    let mut positionals: Vec<String> = Vec::new();
    let mut i = 0usize;

    match domain {
        "retention" => {
            while i < tokens.len() {
                let token = tokens[i];
                if !token.literal && token.text == "--days" {
                    let days = parse_u64(next_val(i, "--days")?, "--days")?;
                    out.insert("days".into(), json!(days));
                    i += 2;
                } else if token.is_flag() {
                    return Err(format!("retention 不接受参数：{}", token.text));
                } else {
                    positionals.push(token.text.clone());
                    i += 1;
                }
            }
            if !out.contains_key("days") && positionals.len() == 1 {
                let days = parse_u64(&positionals[0], "days")?;
                out.insert("days".into(), json!(days));
                positionals.clear();
            }
            reject_extra_positionals(&positionals, "koe settings retention --days <天数>")?;
        }
        "audio_policy" => {
            while i < tokens.len() {
                let token = tokens[i];
                if !token.literal && token.text == "--policy" {
                    out.insert(
                        "policy".into(),
                        Value::String(normalize_slug(next_val(i, "--policy")?)),
                    );
                    i += 2;
                } else if token.is_flag() {
                    return Err(format!("audio-policy 不接受参数：{}", token.text));
                } else {
                    positionals.push(token.text.clone());
                    i += 1;
                }
            }
            if !out.contains_key("policy") && positionals.len() == 1 {
                out.insert("policy".into(), Value::String(normalize_slug(&positionals[0])));
                positionals.clear();
            }
            reject_extra_positionals(
                &positionals,
                "koe settings audio-policy <local_only|cloud_allowed>",
            )?;
        }
        "inbox_sync" => {
            while i < tokens.len() {
                let token = tokens[i];
                if !token.literal {
                    match token.text.as_str() {
                        "--action" => {
                            out.insert(
                                "inbox_action".into(),
                                Value::String(normalize_slug(next_val(i, "--action")?)),
                            );
                            i += 2;
                            continue;
                        }
                        "--enabled" => {
                            let val = parse_bool(next_val(i, "--enabled")?, "--enabled")?;
                            out.insert("enabled".into(), Value::Bool(val));
                            i += 2;
                            continue;
                        }
                        "--inbox-dir" => {
                            out.insert(
                                "inbox_dir".into(),
                                Value::String(next_val(i, "--inbox-dir")?.to_owned()),
                            );
                            i += 2;
                            continue;
                        }
                        _ if token.is_flag() => {
                            return Err(format!("inbox-sync 不接受参数：{}", token.text));
                        }
                        _ => {}
                    }
                }
                positionals.push(token.text.clone());
                i += 1;
            }
            reject_extra_positionals(
                &positionals,
                "koe settings inbox-sync --enabled <true|false> [--inbox-dir <path>]",
            )?;
        }
        "speech" => {
            while i < tokens.len() {
                let token = tokens[i];
                if !token.literal {
                    match token.text.as_str() {
                        "--action" => {
                            out.insert(
                                "speech_action".into(),
                                Value::String(normalize_slug(next_val(i, "--action")?)),
                            );
                            i += 2;
                            continue;
                        }
                        "--engine" => {
                            out.insert(
                                "engine".into(),
                                Value::String(next_val(i, "--engine")?.to_owned()),
                            );
                            i += 2;
                            continue;
                        }
                        "--model-id" => {
                            out.insert(
                                "model_id".into(),
                                Value::String(next_val(i, "--model-id")?.to_owned()),
                            );
                            i += 2;
                            continue;
                        }
                        _ if token.is_flag() => {
                            return Err(format!("speech 不接受参数：{}", token.text));
                        }
                        _ => {}
                    }
                }
                positionals.push(token.text.clone());
                i += 1;
            }
            if !out.contains_key("speech_action") && positionals.len() == 1 {
                out.insert(
                    "speech_action".into(),
                    Value::String(normalize_slug(&positionals[0])),
                );
                positionals.clear();
            }
            reject_extra_positionals(
                &positionals,
                "koe settings speech [--action configure|prepare_model|cancel_model] [--engine <e>] [--model-id <id>]",
            )?;
        }
        "provider" => {
            while i < tokens.len() {
                let token = tokens[i];
                if !token.literal {
                    match token.text.as_str() {
                        "--asr-provider"
                        | "--asr-model"
                        | "--llm-provider"
                        | "--model"
                        | "--qwen-workspace-id"
                        | "--asr-endpoint"
                        | "--chat-endpoint" => {
                            let key = token.text.trim_start_matches("--").replace('-', "_");
                            out.insert(key, Value::String(next_val(i, &token.text)?.to_owned()));
                            i += 2;
                            continue;
                        }
                        "--enable-thinking" => {
                            let val = parse_bool(
                                next_val(i, "--enable-thinking")?,
                                "--enable-thinking",
                            )?;
                            out.insert("enable_thinking".into(), Value::Bool(val));
                            i += 2;
                            continue;
                        }
                        _ if token.is_flag() => {
                            return Err(format!("provider 不接受参数：{}", token.text));
                        }
                        _ => {}
                    }
                }
                positionals.push(token.text.clone());
                i += 1;
            }
            reject_extra_positionals(
                &positionals,
                "koe settings provider --json '{...}' | [--model <m>] [--enable-thinking true|false] ...",
            )?;
        }
        "dji" => {
            while i < tokens.len() {
                let token = tokens[i];
                if !token.literal {
                    match token.text.as_str() {
                        "--auto-stereo" | "--auto-stereo-on-dual-tx" => {
                            let val = parse_bool(next_val(i, &token.text)?, &token.text)?;
                            out.insert("auto_stereo_on_dual_tx".into(), Value::Bool(val));
                            i += 2;
                            continue;
                        }
                        "--auto-import"
                        | "--tx-quick-note-sync"
                        | "--tx-float32"
                        | "--mic-led-off"
                        | "--tx-low-battery-auto-record"
                        | "--rx-safety-track" => {
                            let key = token.text.trim_start_matches("--").replace('-', "_");
                            let val = parse_bool(next_val(i, &token.text)?, &token.text)?;
                            out.insert(key, Value::Bool(val));
                            i += 2;
                            continue;
                        }
                        "--primary-tx-slot" | "--tx-slot" => {
                            let key = token.text.trim_start_matches("--").replace('-', "_");
                            let val = parse_u64(next_val(i, &token.text)?, &token.text)?;
                            out.insert(key, json!(val));
                            i += 2;
                            continue;
                        }
                        "--noise-cancellation"
                        | "--tx-auto-record-mode"
                        | "--rx-channel-mode" => {
                            let key = token.text.trim_start_matches("--").replace('-', "_");
                            out.insert(key, Value::String(next_val(i, &token.text)?.to_owned()));
                            i += 2;
                            continue;
                        }
                        _ if token.is_flag() => {
                            return Err(format!("dji 设置不接受参数：{}", token.text));
                        }
                        _ => {}
                    }
                }
                positionals.push(token.text.clone());
                i += 1;
            }
            reject_extra_positionals(&positionals, "koe settings dji --json '{...}'")?;
        }
        _ => return Err(format!("未知 settings 域：{domain}")),
    }
    Ok(())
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
    fn short_commands_map_to_expected_mcp_tool_payloads() {
        assert_eq!(
            parse_short_command("view", &args(&["all-day", "--date", "2026-12-14", "--json"]))
                .unwrap(),
            ShortCommandCall {
                tool: "get_workspace_view",
                args: json!({"view": "all_day", "date": "2026-12-14"}),
            }
        );
        assert_eq!(
            parse_short_command(
                "capture",
                &args(&["start-mode", "--mode", "quick-note", "--stay-on-page", "false"])
            )
            .unwrap(),
            ShortCommandCall {
                tool: "capture_control",
                args: json!({"action": "start_mode", "mode": "quick_note", "stay_on_page": false}),
            }
        );
        assert_eq!(
            parse_short_command("playback", &args(&["seek", "--position-ms", "4500"])).unwrap(),
            ShortCommandCall {
                tool: "playback_control",
                args: json!({"action": "seek", "position_ms": 4500}),
            }
        );
        assert_eq!(
            parse_short_command("ui", &args(&["open-source", "rec-1", "S3"])).unwrap(),
            ShortCommandCall {
                tool: "ui_control",
                args: json!({"action": "open_source", "record_id": "rec-1", "segment_id": "S3"}),
            }
        );
        assert_eq!(
            parse_short_command("ui", &args(&["set-record-window", "all"])).unwrap(),
            ShortCommandCall {
                tool: "ui_control",
                args: json!({"action": "set_record_window", "window_days": null}),
            }
        );
        assert_eq!(
            parse_short_command("ui", &args(&["window", "focus"])).unwrap(),
            ShortCommandCall {
                tool: "ui_control",
                args: json!({"action": "window", "window_action": "focus"}),
            }
        );
        assert_eq!(
            parse_short_command("rollup", &args(&["generate", "2026-12-14", "--if-stale"])).unwrap(),
            ShortCommandCall {
                tool: "daily_rollup_control",
                args: json!({"action": "generate", "date": "2026-12-14", "if_stale": true}),
            }
        );
        assert_eq!(
            parse_short_command(
                "export",
                &args(&[
                    "workspace",
                    "/tmp/out.md",
                    "--record",
                    "rec-1",
                    "--no-analysis",
                    "--no-sources"
                ])
            )
            .unwrap(),
            ShortCommandCall {
                tool: "import_export",
                args: json!({
                    "action": "export_workspace_markdown",
                    "path": "/tmp/out.md",
                    "record_id": "rec-1",
                    "include_analysis": false,
                    "include_sources": false,
                }),
            }
        );
        assert_eq!(
            parse_short_command("trash", &args(&["prepare-purge", "rec-9"])).unwrap(),
            ShortCommandCall {
                tool: "prepare_destructive_action",
                args: json!({"operation": "purge_record", "record_id": "rec-9"}),
            }
        );
        assert_eq!(
            parse_short_command("dji", &args(&["set-tx-recording", "1", "on"])).unwrap(),
            ShortCommandCall {
                tool: "dji_control",
                args: json!({"action": "set_tx_internal_recording", "slot": 1, "active": true}),
            }
        );
        assert_eq!(
            parse_short_command("settings", &args(&["retention", "--days", "14", "--json"]))
                .unwrap(),
            ShortCommandCall {
                tool: "configure_settings",
                args: json!({"domain": "retention", "days": 14}),
            }
        );
        assert_eq!(
            parse_short_command(
                "settings",
                &args(&["provider", "--json", "{\"model\":\"deepseek-flash\"}"])
            )
            .unwrap(),
            ShortCommandCall {
                tool: "configure_settings",
                args: json!({"domain": "provider", "model": "deepseek-flash"}),
            }
        );
        assert_eq!(
            parse_short_command("settings", &args(&["inbox-poll"])).unwrap(),
            ShortCommandCall {
                tool: "configure_settings",
                args: json!({"domain": "inbox_sync", "inbox_action": "poll"}),
            }
        );
    }

    #[test]
    fn short_commands_reject_missing_tokens_and_domain_mismatch() {
        assert!(parse_short_command("trash", &args(&["purge", "rec-1"])).is_err());
        assert!(parse_short_command("trash", &args(&["empty"])).is_err());
        assert!(parse_short_command("dji", &args(&["clean-volume", "vol-1"])).is_err());
        assert!(parse_short_command(
            "settings",
            &args(&["retention", "--json", "{\"domain\":\"provider\"}"])
        )
        .is_err());
        assert!(parse_short_command(
            "settings",
            &args(&["retention", "--json", "{\"days\":7}", "--days", "14"])
        )
        .is_err());
    }
}
