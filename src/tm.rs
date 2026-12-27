//! 翻訳メモリ。一度訳した文はアプリごとに覚えておき、次からはすぐ出す（UI は同じ文が何度も出る）。
//!
//! キーは tl::tmkey（アプリ×ラベルか本文×正規化した原文）。数字だけ違う文（「3 new messages」と
//! 「12 new messages」）は数字を穴にした型でも覚える。保存先は `%USERPROFILE%\.kasane\tm.jsonl`
//! （1 行 1 件の追記。画面の文字がそのまま残るので、気になる場合は消してよい）。
//!
//! 訳ごとにどのエンジンの訳かも覚え、いまのエンジンより質の低いエンジンの訳は使わない
//! （ローカルで訳した文を、DeepL に切り替えたあとも出し続けないように）。

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use serde_json::{json, Value};

use crate::tl::tmkey;

pub struct Tm {
    /// キー → (訳, 訳したエンジンの質の段階)
    map: HashMap<String, (String, u8)>,
    /// 数が原文と合わないまま出している訳（`put_unsure`）。ファイルには書かず、kasane を閉じれば忘れる
    unsure: HashMap<String, (String, u8)>,
    file: Option<File>,
    /// 世代（全部忘れるたびに 1 増える）。翻訳メモリから作った物（用語帳）が、消す前の物かを見分ける。鍵を取らずに読めるよう、
    /// 読む側と分け合う（`generation`）
    generation: Arc<AtomicU64>,
}

/// `put_unsure` で覚える数の上限（超えたら忘れてから覚える）
const MAX_UNSURE: usize = 1000;

/// エンジンの質の段階（調査 B の点数の順）。古い行（エンジンの記録が無い）は DeepL と同じに扱う。
pub fn rank(engine: &str) -> u8 {
    match engine {
        "mock" => 0,
        // 61.5 点（docs/handoff/translate/light/）
        "local-light" => 1,
        // 64〜67 点
        "local" | "local-npu" => 2,
        "local-quality" => 3,
        _ => 4,
    }
}

impl Tm {
    /// 保存先から読み込む。開けなければメモリの中だけで使う。
    pub fn open() -> Self {
        let mut tm = Self::in_memory();
        let Some(path) = path() else { return tm };
        if let Ok(f) = File::open(&path) {
            for line in BufReader::new(f).lines().map_while(Result::ok) {
                if let Ok(v) = serde_json::from_str::<Value>(&line) {
                    if let (Some(k), Some(ja)) = (v["k"].as_str(), v["ja"].as_str()) {
                        tm.map.insert(k.to_string(), (ja.to_string(), rank(v["e"].as_str().unwrap_or(""))));
                    }
                }
            }
        }
        if let Some(dir) = std::path::Path::new(&path).parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        tm.file = OpenOptions::new().create(true).append(true).open(&path).ok();
        tm
    }

    pub fn in_memory() -> Self {
        Self { map: HashMap::new(), unsure: HashMap::new(), file: None, generation: Arc::default() }
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    /// 覚えている訳（質の段階が `min` 以上のものだけ）。完全に同じ文が無ければ、数字を穴にした型から作る。
    pub fn get(&self, app: &str, role: &str, text: &str, min: u8) -> Option<String> {
        let found = |k: &str| self.map.get(k).filter(|(_, r)| *r >= min).map(|(ja, _)| ja);
        if let Some(ja) = found(&tmkey::exact_key(app, role, text)) {
            return Some(ja.clone());
        }
        let (template, slots) = tmkey::template(text);
        if slots.is_empty() {
            return None;
        }
        tmkey::fill(found(&tmkey::exact_key(app, role, &template))?, &slots)
    }

    /// アプリの、質の段階が `min` 以上の訳（原文, 訳）。用語帳を掘る用（tl::terms）。数字を穴にした型の行は除く。
    pub fn rows(&self, app: &str, min: u8) -> Vec<(String, String)> {
        let prefix = format!("{}\u{1f}", app.to_lowercase());
        self.map
            .iter()
            .filter(|(k, (_, r))| *r >= min && k.starts_with(&prefix) && !k.contains('\u{27e6}'))
            .filter_map(|(k, (ja, _))| Some((k.rsplit('\u{1f}').next()?.to_string(), ja.clone())))
            .collect()
    }

    /// 覚える（ファイルにも追記する）。
    pub fn put(&mut self, app: &str, role: &str, text: &str, ja: &str, engine: &str) {
        // プライベートの間は覚えない（あとで記録を書き直すとき、入りの間の訳が書かれないよう、手元にも入れない）
        if crate::panel::private() {
            return;
        }
        let mut rows = vec![(tmkey::exact_key(app, role, text), ja.to_string())];
        let (template, slots) = tmkey::template(text);
        if !slots.is_empty() {
            if let Some(ja_template) = tmkey::template_ja(ja, &slots) {
                rows.push((tmkey::exact_key(app, role, &template), ja_template));
            }
        }
        let r = rank(engine);
        for (k, v) in rows {
            if self.map.get(&k).is_some_and(|(old, old_r)| *old == v && *old_r == r) {
                continue;
            }
            if let Some(f) = self.file.as_mut() {
                let _ = writeln!(f, "{}", json!({ "k": k, "ja": v, "e": engine }));
            }
            self.map.insert(k, (v, r));
        }
    }

    /// 数が原文と合わない訳を、動いている間だけ覚える（設定 `changed_numbers` = show で出した訳。スクロールで戻るたびに
    /// 頼み直さない）。ファイルには書かず、数字を穴にした型も作らない（ほかの文に間違った数を広げない）。
    pub fn put_unsure(&mut self, app: &str, role: &str, text: &str, ja: &str, engine: &str) {
        if crate::panel::private() {
            return;
        }
        if self.unsure.len() >= MAX_UNSURE {
            self.unsure.clear();
        }
        self.unsure.insert(tmkey::exact_key(app, role, text), (ja.to_string(), rank(engine)));
    }

    /// `put_unsure` で覚えた訳（質の段階が `min` 以上のものだけ）。
    pub fn get_unsure(&self, app: &str, role: &str, text: &str, min: u8) -> Option<String> {
        self.unsure.get(&tmkey::exact_key(app, role, text)).filter(|(_, r)| *r >= min).map(|(ja, _)| ja.clone())
    }

    /// 世代の数（全部忘れるたびに 1 増える）を分け合う物。鍵を取らずに読める。
    pub fn generation(&self) -> Arc<AtomicU64> {
        self.generation.clone()
    }

    /// 全部忘れる（ファイルも空にする）。世代を 1 進める（消す前の訳から作った用語帳を捨てさせる）。
    pub fn clear(&mut self) {
        self.map.clear();
        self.unsure.clear();
        self.generation.fetch_add(1, Ordering::AcqRel);
        if self.file.is_some() {
            if let Some(path) = path() {
                self.file = None;
                let _ = OpenOptions::new().write(true).truncate(true).open(&path);
                self.file = OpenOptions::new().create(true).append(true).open(&path).ok();
            }
        }
    }
}

/// 保存先。環境変数 KASANE_TM があればそのファイル（試すときに本物の翻訳メモリと混ぜない）。
fn path() -> Option<String> {
    if let Ok(p) = std::env::var("KASANE_TM") {
        return Some(p);
    }
    Some(crate::panel::dir().join("tm.jsonl").display().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_and_number_templates() {
        let mut tm = Tm::in_memory();
        tm.put("mail.exe", "text", "3 new messages", "新着メッセージ 3 件", "mock");
        assert_eq!(tm.get("mail.exe", "text", "3 new messages", 0).as_deref(), Some("新着メッセージ 3 件"));
        assert_eq!(tm.get("mail.exe", "text", "12 new messages", 0).as_deref(), Some("新着メッセージ 12 件"));
        assert_eq!(tm.get("other.exe", "text", "3 new messages", 0), None);
        // 用語帳を掘る行: そのアプリの、段階が足りる物だけ（数字を穴にした型は除く）
        tm.put("mail.exe", "text", "Bruno left", "ブルーノは去った", "deepl");
        let mut rows = tm.rows("Mail.exe", rank("deepl"));
        rows.sort();
        assert_eq!(rows, [("Bruno left".to_string(), "ブルーノは去った".to_string())]);
        assert_eq!(tm.rows("mail.exe", 0).len(), 2);
        // 全部忘れると世代が進む（消す前の訳から作った用語帳を捨てさせる）
        let generation = tm.generation();
        let before = generation.load(Ordering::Acquire);
        tm.clear();
        assert_eq!(generation.load(Ordering::Acquire), before + 1);
        assert!(tm.rows("mail.exe", 0).is_empty());
    }

    /// 数の合わない訳は、同じ文にだけ、動いている間だけ使う（ファイル・型・用語帳には入れない）
    #[test]
    fn translations_with_changed_numbers_are_not_kept_for_good() {
        let mut tm = Tm::in_memory();
        tm.put_unsure("a.exe", "line", "Load 1.6 saves on 1.7", "1.6.7 で読む", "local-light");
        assert_eq!(tm.get("a.exe", "line", "Load 1.6 saves on 1.7", 0), None);
        assert_eq!(tm.get_unsure("a.exe", "line", "Load 1.6 saves on 1.7", 1).as_deref(), Some("1.6.7 で読む"));
        assert_eq!(tm.get_unsure("a.exe", "line", "Load 2.6 saves on 2.7", 1), None);
        assert_eq!(tm.get_unsure("a.exe", "line", "Load 1.6 saves on 1.7", rank("deepl")), None);
        assert!(tm.rows("a.exe", 0).is_empty());
        tm.clear();
        assert_eq!(tm.get_unsure("a.exe", "line", "Load 1.6 saves on 1.7", 0), None);
    }

    #[test]
    fn lower_quality_translations_are_skipped() {
        let mut tm = Tm::in_memory();
        tm.put("a.exe", "button", "Save", "救え", "local");
        assert_eq!(tm.get("a.exe", "button", "Save", rank("local")).as_deref(), Some("救え"));
        assert_eq!(tm.get("a.exe", "button", "Save", rank("deepl")), None);
        tm.put("a.exe", "button", "Save", "保存", "deepl");
        assert_eq!(tm.get("a.exe", "button", "Save", rank("local")).as_deref(), Some("保存"));
        // 軽いエンジンは、ほかのローカルの訳を使えるが、ほかのローカルは軽いエンジンの訳を使わない
        tm.put("a.exe", "button", "Open", "オープン", "local-light");
        assert_eq!(tm.get("a.exe", "button", "Open", rank("local")), None);
        tm.put("a.exe", "button", "Open", "開く", "local");
        assert_eq!(tm.get("a.exe", "button", "Open", rank("local-light")).as_deref(), Some("開く"));
        tm.clear();
        assert_eq!(tm.len(), 0);
    }
}
