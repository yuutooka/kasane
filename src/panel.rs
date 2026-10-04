//! 操作パネル（Godot、panel/）とのやり取り。どれも `%LOCALAPPDATA%\kasane` のファイルで、
//! パネルが無くても kasane はそのまま動く。
//!
//! - `settings.json`: パネルが書き、kasane が読む。`{"engine": "deepl"}`（翻訳エンジン）
//! - `command.json`: パネルからの頼みごと。`{"id": 3, "cmd": "refresh"}`（refresh / clear_tm / quit）。
//!   id が前と違うときだけ実行する
//! - `status.json`: kasane が 1 秒ごとに書き、パネルが読む（動いているか・エンジン・訳している窓）
//!
//! 書くときは一時ファイルに書いてから置き換える（読む側が書きかけを読まないように）。

use std::path::PathBuf;
use std::time::SystemTime;

use serde_json::Value;

/// やり取りのファイルを置くフォルダ。
pub fn dir() -> PathBuf {
    PathBuf::from(std::env::var("LOCALAPPDATA").unwrap_or_default()).join("kasane")
}

fn path(name: &str) -> PathBuf {
    dir().join(name)
}

fn read(name: &str) -> Option<Value> {
    let text = std::fs::read_to_string(path(name)).ok()?;
    serde_json::from_str(&text).ok()
}

/// 一時ファイルに書いてから置き換える。
pub fn write(name: &str, v: &Value) {
    let _ = std::fs::create_dir_all(dir());
    let tmp = path(&format!("{name}.tmp"));
    if std::fs::write(&tmp, v.to_string()).is_ok() {
        let _ = std::fs::rename(&tmp, path(name));
    }
}

/// 設定ファイルの更新時刻（変わったかを見る）。
pub fn settings_mtime() -> Option<SystemTime> {
    std::fs::metadata(path("settings.json")).and_then(|m| m.modified()).ok()
}

/// 設定のエンジン（無ければ None）。
pub fn engine() -> Option<String> {
    read("settings.json")?["engine"].as_str().map(str::to_string)
}

/// パネルからの頼みごと（id, 中身）。
pub fn command() -> Option<(u64, String)> {
    let v = read("command.json")?;
    Some((v["id"].as_u64()?, v["cmd"].as_str()?.to_string()))
}

/// いまの時刻（UNIX 秒）。
pub fn now() -> u64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}
