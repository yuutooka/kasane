//! 操作パネル（Godot、panel/）とのやり取り。どれも kasane のデータの置き場所（[`dir`]）のファイルで、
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

/// kasane のデータの置き場所（設定・翻訳メモリ・モデル・llama.cpp・FastFlowLM）。環境変数 KASANE_HOME があればそこ、
/// 無ければ `%USERPROFILE%\.kasane`。`%LOCALAPPDATA%` は使わない: Claude アプリ（MSIX）から起動されると
/// アプリ専用の場所に振り替えられ、ほかから起動した kasane からは見えなくなる（2026-10-04 に実際に起きた）。
pub fn dir() -> PathBuf {
    if let Ok(h) = std::env::var("KASANE_HOME") {
        return PathBuf::from(h);
    }
    PathBuf::from(std::env::var("USERPROFILE").unwrap_or_default()).join(".kasane")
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

// ---- 表示の設定（settings.json の engine 以外。kasane の中ではここから読む） ----

/// 訳の見せ方。Ctrl+Alt+M で、設定で選んだものを順に切り替える。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// 訳を重ねる。マウスを乗せると原文
    Replace,
    /// 訳を重ねる。マウスを乗せても変えない
    Always,
    /// 原文のまま。マウスを乗せると訳
    Hover,
    /// 訳を隠す（原文だけ）
    Off,
}

impl Mode {
    pub const ALL: [Mode; 4] = [Mode::Replace, Mode::Always, Mode::Hover, Mode::Off];

    pub fn name(self) -> &'static str {
        match self {
            Mode::Replace => "replace",
            Mode::Always => "always",
            Mode::Hover => "hover",
            Mode::Off => "off",
        }
    }

    fn parse(s: &str) -> Option<Mode> {
        Mode::ALL.into_iter().find(|m| m.name() == s)
    }

    /// 画面に出すときの説明。
    pub fn label(self) -> &'static str {
        match self {
            Mode::Replace => "訳を重ねる（マウスを乗せると原文）",
            Mode::Always => "訳を重ねる（いつも訳）",
            Mode::Hover => "マウスを乗せたときだけ訳",
            Mode::Off => "訳を隠す",
        }
    }
}

/// 枠に入らない訳の扱い。縮める・右へ伸ばす・下へ行を増やすを 1 回の探索で同時に考え、いちばん自然な
/// 組み合わせで描く（「少し縮めて、少し伸ばして、1 行増やす」もあり得る）。どれでも入らないときだけ最後の手。
/// 伸ばすのは、隣の文字に届かない所まで。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fit {
    /// 縮めてよい（標準で入）。切ると設定の大きさのまま
    pub shrink: bool,
    /// 縮めてよい下限（元の文字に対する倍率）
    pub min_scale: f32,
    /// 右の空いている所へ伸ばしてよい
    pub extend: bool,
    /// 下の空いている所へ行を増やしてよい
    pub wrap: bool,
    /// どれでも入らないとき: 吹き出しで見せる（true）か、英語のまま（false）
    pub note: bool,
}

impl Default for Fit {
    fn default() -> Self {
        Self { shrink: true, min_scale: 0.7, extend: true, wrap: true, note: true }
    }
}

impl Fit {
    /// settings.json の値から。前の設定（1 つだけ選ぶ `fit`、さらに前の吹き出しのオン・オフ `notes`）も読み替える:
    /// shrink → 下限 0.5 / english・notes=false → 英語のまま / note・wrap・extend → 標準（全部入）。
    /// 新しい項目（shrink / min_scale / extend / wrap / fallback）があればそちらが優先。
    fn from_settings(v: &Value) -> Fit {
        let mut f = Fit::default();
        match v["fit"].as_str() {
            Some("shrink") => f.min_scale = 0.5,
            Some("english") => f.note = false,
            None if v["notes"].as_bool() == Some(false) => f.note = false,
            _ => {}
        }
        if let Some(b) = v["shrink"].as_bool() {
            f.shrink = b;
        }
        if let Some(s) = v["min_scale"].as_f64() {
            f.min_scale = (s as f32).clamp(0.4, 1.0);
        }
        if let Some(b) = v["extend"].as_bool() {
            f.extend = b;
        }
        if let Some(b) = v["wrap"].as_bool() {
            f.wrap = b;
        }
        match v["fallback"].as_str() {
            Some("english") => f.note = false,
            Some("note") => f.note = true,
            _ => {}
        }
        f
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Options {
    pub mode: Mode,
    /// Ctrl+Alt+M で順に使う見せ方
    pub modes: Vec<Mode>,
    /// 入らない訳の扱い
    pub fit: Fit,
    /// 翻訳を待っている文の下に線を出す
    pub pending: bool,
    /// 訳の文字の大きさ（元の文字に対する比率。1.0 が標準）
    pub scale: f32,
    /// 録画・スクリーンショット・画面共有に訳を写す（標準は写さない: 元の画面だけが写る）
    pub capture: bool,
    /// 学習の組を貯める（learn.rs。標準は切ってある）
    pub learn: Learn,
}

/// 学習の組（窓の絵と読み取りの答え）を、端末の中に貯めるか（M3.5）。
#[derive(Clone, Debug, PartialEq)]
pub struct Learn {
    /// 貯める（settings.json の `learn`。標準は切ってある）
    pub on: bool,
    /// 貯める量の上限（MB。超えたら古い物から消す。`learn_cap_mb`、標準 2048）
    pub cap_mb: u64,
    /// 貯めないアプリ（プロセス名、小文字。`learn_exclude`）
    pub exclude: Vec<String>,
    /// チャットのアプリ（Discord など）も貯める（`learn_chat`。標準は貯めない）
    pub chat: bool,
}

impl Default for Learn {
    fn default() -> Self {
        Self { on: false, cap_mb: 2048, exclude: Vec::new(), chat: false }
    }
}

impl Learn {
    fn from_settings(v: &Value) -> Learn {
        let d = Learn::default();
        Learn {
            on: v["learn"].as_bool().unwrap_or(d.on),
            cap_mb: v["learn_cap_mb"].as_u64().unwrap_or(d.cap_mb).max(64),
            exclude: v["learn_exclude"]
                .as_array()
                .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_lowercase)).collect())
                .unwrap_or(d.exclude),
            chat: v["learn_chat"].as_bool().unwrap_or(d.chat),
        }
    }

    /// このアプリ（プロセス名、小文字）は貯めないか。
    pub fn excludes(&self, app: &str) -> bool {
        self.exclude.iter().any(|e| e == app) || (!self.chat && crate::pipeline::kind_of(app) == "chat")
    }
}

/// 今日の日付（UTC、`YYYY-MM-DD`。学習の組のフォルダの名前）。
pub fn today() -> String {
    let days = (now() / 86_400) as i64;
    // 1970-01-01 からの日数 → 暦（Howard Hinnant の civil_from_days）
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + (m <= 2) as i64;
    format!("{y:04}-{m:02}-{d:02}")
}

impl Default for Options {
    fn default() -> Self {
        Self {
            mode: Mode::Replace,
            modes: vec![Mode::Replace, Mode::Off],
            fit: Fit::default(),
            pending: true,
            scale: 1.0,
            capture: false,
            learn: Learn::default(),
        }
    }
}

static OPTIONS: std::sync::LazyLock<std::sync::RwLock<Options>> =
    std::sync::LazyLock::new(|| std::sync::RwLock::new(Options::default()));

/// いまの表示の設定。
pub fn options() -> Options {
    OPTIONS.read().map(|o| o.clone()).unwrap_or_default()
}

/// いまの見せ方（オーバーレイがマウスの動きのたびに読む）。
pub fn mode() -> Mode {
    OPTIONS.read().map(|o| o.mode).unwrap_or(Mode::Replace)
}

pub fn set_options(o: Options) {
    if let Ok(mut cur) = OPTIONS.write() {
        *cur = o;
    }
}

/// settings.json から読む（無い項目は標準のまま）。
pub fn load_options() -> Options {
    let d = Options::default();
    let Some(v) = read("settings.json") else { return d };
    let modes: Vec<Mode> = v["modes"]
        .as_array()
        .map(|a| a.iter().filter_map(|m| m.as_str().and_then(Mode::parse)).collect())
        .filter(|m: &Vec<Mode>| !m.is_empty())
        .unwrap_or(d.modes);
    Options {
        mode: v["mode"].as_str().and_then(Mode::parse).unwrap_or(d.mode),
        modes,
        fit: Fit::from_settings(&v),
        pending: v["pending"].as_bool().unwrap_or(d.pending),
        scale: v["scale"].as_f64().map(|s| (s as f32).clamp(0.6, 1.5)).unwrap_or(d.scale),
        capture: v["capture"].as_bool().unwrap_or(d.capture),
        learn: Learn::from_settings(&v),
    }
}

/// 見せ方だけ settings.json に書き戻す（Ctrl+Alt+M で切り替えたとき。パネルにも見える）。
pub fn save_mode(mode: Mode) {
    let mut v = read("settings.json").unwrap_or_else(|| serde_json::json!({}));
    v["mode"] = serde_json::json!(mode.name());
    write("settings.json", &v);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn fit_defaults_use_everything_at_once() {
        let f = Fit::from_settings(&json!({}));
        assert!(f.shrink && f.extend && f.wrap && f.note);
        assert_eq!(f.min_scale, 0.7);
    }

    #[test]
    fn old_fit_settings_are_carried_over() {
        assert_eq!(Fit::from_settings(&json!({"fit": "shrink"})).min_scale, 0.5);
        assert!(!Fit::from_settings(&json!({"fit": "english"})).note);
        assert!(!Fit::from_settings(&json!({"notes": false})).note);
        // 前の「改行」「横に伸ばす」「吹き出し」は、全部入の標準になる
        for old in ["note", "wrap", "extend"] {
            assert_eq!(Fit::from_settings(&json!({ "fit": old })), Fit::default());
        }
    }

    #[test]
    fn new_fit_settings_win_over_old_ones() {
        let f = Fit::from_settings(
            &json!({"fit": "english", "fallback": "note", "shrink": false, "wrap": false, "min_scale": 0.2}),
        );
        assert!(f.note && !f.shrink && !f.wrap && f.extend);
        assert_eq!(f.min_scale, 0.4); // 下限より小さい値は 0.4 に
    }
}
