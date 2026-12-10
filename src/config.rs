//! CLI からの設定管理（`kasane config`）。
//!
//! Designed and implemented by Antigravity (2026-11-25).
//!
//! `%USERPROFILE%\.kasane\settings.json`（または `KASANE_HOME`）を、既存パーサの検証付きで
//! 読み書きする。未知のキーを消さずに一時ファイル経由で原子置換するため、起動中の `kasane`
//! 本体（250 ms 監視）と操作パネル（`panel-winui`）の両方にリアルタイム反映される。

use serde_json::{Map, Value, json};

use crate::panel;

const ENGINES: &[&str] = &[
    "deepl",
    "claude",
    "sarashina",
    "azure",
    "local",
    "local-npu",
    "local-quality",
    "local-light",
];

const BOOL_KEYS: &[&str] = &[
    "shrink",
    "extend",
    "wrap",
    "pending",
    "match_original_size",
    "capture",
    "prefetch",
    "fade_out",
    "inline_color",
    "right_click_without_focus",
    "k2",
    "k2_guided_ocr",
    "uia",
    "fine_motion",
    "occlusion",
    "motion_hold",
    "w1_collect",
    "stake_shadow",
    "stake_keep",
    "read_while_moving",
    "auto_display_timing",
    "context",
    "peek",
    "tilted_text",
    "temporal_ground",
    "judge",
    "all_out",
    "low_latency",
    "learn",
    "learn_chat",
    "private",
    "follow",
];

const LIST_KEYS: &[&str] = &["pick_skip", "learn_exclude"];

pub fn run(args: &[String]) -> i32 {
    match args.first().map(String::as_str) {
        None | Some("--help") | Some("-h") | Some("help") => {
            print_usage();
            0
        }
        Some("path") if args.len() == 1 => {
            println!("{}", panel::dir().join("settings.json").display());
            0
        }
        Some("list") => cmd_list(&args[1..]),
        Some("get") if args.len() == 2 => cmd_get(&args[1]),
        Some("set") => cmd_set(&args[1..]),
        Some("unset") => cmd_unset(&args[1..]),
        Some(other) => {
            eprintln!("不明なサブコマンドです: {other}");
            print_usage();
            2
        }
    }
}

fn print_usage() {
    eprintln!(
        "使い方: kasane config <subcommand>\n\
         \x20 kasane config path                              settings.json のパスを表示\n\
         \x20 kasane config list [--json]                     現在の設定を表示\n\
         \x20 kasane config get <key>                         指定キーの値を表示\n\
         \x20 kasane config set [--dry-run] <key>=<val> ...   1つ以上を一括検証して原子更新\n\
         \x20 kasane config set [--dry-run] <key> <val>       単一キーの更新\n\
         \x20 kasane config unset [--dry-run] <key> ...       キーを削除して既定値に戻す"
    );
}

fn load_object() -> Result<Map<String, Value>, String> {
    match panel::read("settings.json") {
        None => Ok(Map::new()),
        Some(Value::Object(map)) => Ok(map),
        Some(_) => Err("settings.json の形式が JSON オブジェクトではありません".into()),
    }
}

fn cmd_list(args: &[String]) -> i32 {
    let as_json = match args {
        [] => false,
        [flag] if flag == "--json" => true,
        _ => {
            eprintln!("使い方: kasane config list [--json]");
            return 2;
        }
    };
    let map = match load_object() {
        Ok(m) => m,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    if as_json {
        let v = Value::Object(map);
        println!(
            "{}",
            serde_json::to_string_pretty(&v).unwrap_or_else(|_| v.to_string())
        );
        return 0;
    }
    if map.is_empty() {
        println!("(settings.json は空、または未作成です)");
        return 0;
    }
    let mut keys: Vec<&String> = map.keys().collect();
    keys.sort();
    for k in keys {
        println!("{k} = {}", format_value(&map[k]));
    }
    0
}

fn cmd_get(key: &str) -> i32 {
    let map = match load_object() {
        Ok(m) => m,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    match map.get(key) {
        Some(v) => {
            println!("{}", format_value(v));
            0
        }
        None => {
            eprintln!("未設定: {key}");
            1
        }
    }
}

fn cmd_set(args: &[String]) -> i32 {
    let mut dry_run = false;
    let mut rest = Vec::new();
    for a in args {
        if a == "--dry-run" {
            dry_run = true;
        } else {
            rest.push(a.as_str());
        }
    }
    let pairs = match parse_set_pairs(&rest) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    let mut map = match load_object() {
        Ok(m) => m,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    match apply_set(&mut map, &pairs) {
        Ok(changes) => {
            for c in &changes {
                println!("{c}");
            }
            if !dry_run {
                panel::write("settings.json", &Value::Object(map));
            } else {
                println!("(dry-run: settings.json には書き込んでいません)");
            }
            0
        }
        Err(e) => {
            eprintln!("{e}");
            2
        }
    }
}

fn cmd_unset(args: &[String]) -> i32 {
    let mut dry_run = false;
    let mut keys = Vec::new();
    for a in args {
        if a == "--dry-run" {
            dry_run = true;
        } else {
            keys.push(a.as_str());
        }
    }
    if keys.is_empty() {
        eprintln!("使い方: kasane config unset [--dry-run] <key> ...");
        return 2;
    }
    let mut map = match load_object() {
        Ok(m) => m,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let mut changed = false;
    for k in keys {
        match map.remove(k) {
            Some(old) => {
                println!("{k}: {} -> (unset)", format_value(&old));
                changed = true;
            }
            None => println!("{k}: (もともと未設定)"),
        }
    }
    if changed && !dry_run {
        panel::write("settings.json", &Value::Object(map));
    } else if dry_run {
        println!("(dry-run: settings.json には書き込んでいません)");
    }
    0
}

fn parse_set_pairs<'a>(args: &[&'a str]) -> Result<Vec<(&'a str, &'a str)>, String> {
    if args.is_empty() {
        return Err("使い方: kasane config set [--dry-run] <key>=<val> ...".into());
    }
    if args.len() == 2 && !args[0].contains('=') {
        return Ok(vec![(args[0], args[1])]);
    }
    let mut pairs = Vec::with_capacity(args.len());
    for arg in args {
        let Some((k, v)) = arg.split_once('=') else {
            return Err(format!("key=value 形式で指定してください: {arg}"));
        };
        if k.is_empty() {
            return Err(format!("キー名が空です: {arg}"));
        }
        pairs.push((k, v));
    }
    Ok(pairs)
}

fn apply_set(map: &mut Map<String, Value>, pairs: &[(&str, &str)]) -> Result<Vec<String>, String> {
    let mut parsed = Vec::with_capacity(pairs.len());
    for &(k, raw) in pairs {
        let val = parse_setting_value(k, raw)?;
        parsed.push((k, val));
    }
    let mut changes = Vec::with_capacity(parsed.len());
    for (k, val) in parsed {
        let before = map.get(k).map(format_value).unwrap_or_else(|| "(unset)".into());
        let after = format_value(&val);
        map.insert(k.to_string(), val);
        changes.push(format!("{k}: {before} -> {after}"));
    }
    Ok(changes)
}

fn parse_setting_value(key: &str, raw: &str) -> Result<Value, String> {
    if BOOL_KEYS.contains(&key) {
        return parse_bool(key, raw).map(Value::Bool);
    }
    if LIST_KEYS.contains(&key) {
        return parse_string_list(raw);
    }
    match key {
        "engine" => {
            if ENGINES.contains(&raw) {
                Ok(json!(raw))
            } else {
                Err(format!(
                    "engine の値が不正です: {raw}（候補: {}）",
                    ENGINES.join(", ")
                ))
            }
        }
        "mode" => {
            if panel::Mode::parse(raw).is_some() {
                Ok(json!(raw))
            } else {
                Err(format!(
                    "mode の値が不正です: {raw}（候補: replace, always, hover, off）"
                ))
            }
        }
        "modes" => {
            let list = parse_raw_list(raw)?;
            if list.is_empty() {
                return Err("modes には 1 つ以上の値が必要です".into());
            }
            for item in &list {
                if panel::Mode::parse(item).is_none() {
                    return Err(format!(
                        "modes に不正な値があります: {item}（候補: replace, always, hover, off）"
                    ));
                }
            }
            Ok(json!(list))
        }
        "style" => match raw {
            "inplace" | "note" => Ok(json!(raw)),
            _ => Err(format!("style の値が不正です: {raw}（候補: inplace, note）")),
        },
        "shape" => match raw {
            "soft" | "rect" | "brush" => Ok(json!(raw)),
            _ => Err(format!("shape の値が不正です: {raw}（候補: soft, rect, brush）")),
        },
        "fallback" => match raw {
            "normal" | "note" | "english" | "here" => Ok(json!(raw)),
            _ => Err(format!(
                "fallback の値が不正です: {raw}（候補: normal, note, english, here）"
            )),
        },
        "motion" => {
            if panel::Motion::from_name(raw).is_some() {
                Ok(json!(raw))
            } else {
                Err(format!(
                    "motion の値が不正です: {raw}（候補: smooth, predict, predict_soft, predict_old, flow, jump）"
                ))
            }
        }
        "outline" => {
            if panel::Outline::from_name(raw).is_some() {
                Ok(json!(raw))
            } else {
                Err(format!("outline の値が不正です: {raw}（候補: auto, none, always）"))
            }
        }
        "w1_veto" => match raw {
            "off" | "major" | "all" => Ok(json!(raw)),
            _ => Err(format!("w1_veto の値が不正です: {raw}（候補: off, major, all）")),
        },
        "scale" => parse_f64_range(key, raw, 0.6, 1.5),
        "min_scale" => parse_f64_range(key, raw, 0.1, 1.0),
        "peek_after_ms" => parse_u64_range(key, raw, 100, 5000),
        "learn_cap_mb" => parse_u64_range(key, raw, 1, 1_048_576),
        "font" => Ok(json!(raw)),
        _ => Err(format!("未知の設定キーです: {key}")),
    }
}

fn parse_bool(key: &str, raw: &str) -> Result<bool, String> {
    match raw.to_ascii_lowercase().as_str() {
        "true" | "on" | "1" => Ok(true),
        "false" | "off" | "0" => Ok(false),
        _ => Err(format!("{key} は true/false（on/off/1/0）で指定してください: {raw}")),
    }
}

fn parse_f64_range(key: &str, raw: &str, min: f64, max: f64) -> Result<Value, String> {
    let v: f64 = raw
        .parse()
        .map_err(|_| format!("{key} は数値で指定してください: {raw}"))?;
    if !v.is_finite() || v < min || v > max {
        return Err(format!("{key} は {min}..={max} の範囲で指定してください: {raw}"));
    }
    Ok(json!(v))
}

fn parse_u64_range(key: &str, raw: &str, min: u64, max: u64) -> Result<Value, String> {
    let v: u64 = raw
        .parse()
        .map_err(|_| format!("{key} は整数で指定してください: {raw}"))?;
    if v < min || v > max {
        return Err(format!("{key} は {min}..={max} の範囲で指定してください: {raw}"));
    }
    Ok(json!(v))
}

fn parse_raw_list(raw: &str) -> Result<Vec<String>, String> {
    let trimmed = raw.trim();
    if trimmed.starts_with('[') {
        serde_json::from_str::<Vec<String>>(trimmed)
            .map_err(|e| format!("JSON 配列の解釈に失敗しました: {e}"))
    } else if trimmed.is_empty() {
        Ok(Vec::new())
    } else {
        Ok(trimmed
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect())
    }
}

fn parse_string_list(raw: &str) -> Result<Value, String> {
    Ok(json!(parse_raw_list(raw)?))
}

fn format_value(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        _ => v.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apply_set_updates_multiple_and_preserves_unknown_keys() {
        let mut map = Map::new();
        map.insert("custom_panel_key".into(), json!("keep_me"));
        map.insert("engine".into(), json!("azure"));

        let pairs = parse_set_pairs(&["engine=deepl", "all_out=on", "scale=1.2"]).unwrap();
        let changes = apply_set(&mut map, &pairs).unwrap();

        assert_eq!(changes.len(), 3);
        assert_eq!(map["engine"], json!("deepl"));
        assert_eq!(map["all_out"], json!(true));
        assert_eq!(map["scale"], json!(1.2));
        assert_eq!(map["custom_panel_key"], json!("keep_me"));
    }

    #[test]
    fn apply_set_is_atomic_on_validation_error() {
        let mut map = Map::new();
        map.insert("engine".into(), json!("azure"));

        let pairs = parse_set_pairs(&["engine=deepl", "motion=bogus"]).unwrap();
        let err = apply_set(&mut map, &pairs).unwrap_err();

        assert!(err.contains("motion"));
        assert_eq!(map["engine"], json!("azure"));
    }

    #[test]
    fn rejects_unknown_key_and_out_of_range_numbers() {
        assert!(parse_setting_value("allout", "true").is_err());
        assert!(parse_setting_value("scale", "2.0").is_err());
        assert!(parse_setting_value("peek_after_ms", "50").is_err());
        assert!(parse_setting_value("modes", "replace,always").is_ok());
        assert!(parse_setting_value("modes", "replace,invalid").is_err());
    }
}
