//! 翻訳エンジン。1 画面ぶんの依頼を受け、訳が 1 つ届くたびに知らせる。
//!
//! | エンジン | 品質（調査 B の 200 項目） | 速さ | メモ |
//! |---|---|---|---|
//! | Claude（常駐の `claude -p`、Haiku 4.5） | 95.2 | 最初の訳まで約 1 秒、ブロックごとに届く | サブスクの利用枠を使う |
//! | DeepL Free（文脈つき） | 94.7 | 1 画面 約 1 秒、全部まとめて届く | 無料版は送った文が保存されうる |
//! | Sarashina（sarashina3-translate） | 未測定 | 1 画面 0.5〜1.4 秒、まとめて届く | 無料版は送った文が学習に使われる |
//! | Azure AI Translator（F0） | 未測定。文は自然、短い札は苦手 | 1 画面 0.2〜0.5 秒、まとめて届く | 月 200 万字まで無料。送った文は保存されない |
//! | ローカル（`local`: 札・コード混じりは NPU の Hy-MT2-1.8B、文章は GPU の LFM2-350M。NPU が無ければ札も GPU の Hy-MT2-1.8B） | 64〜67 | 短い札 0.2 秒、段落 0.55 秒 | ネットに送らない（local.rs） |
//! | ローカル（`local-npu`: 全部 NPU の Hy-MT2-1.8B） | 67.5 | 短い札 0.2 秒、段落 1.5〜3 秒 | 〃。GPU を使わない |
//! | ローカル（`local-quality`: Hy-MT2-7B） | 86.2 | 1 画面 8 秒前後 | 〃 |
//! | ローカル（`local-light`: FuguMT＋opus-mt、CPU） | 61.5 | 短い札 0.035 秒、段落 0.38 秒 | 〃。いちばん軽い。GPU・NPU を使わず、裏のサーバーも無い（marian.rs）。低遅延の下訳の係にも使う（pipeline.rs） |
//! | Mock | – | すぐ | 自動テスト用。決まった訳を返す |
//!
//! 指示文と例は調査 B のもの（tl/system_prompt.txt, tl/examples.json）。
//!
//! 名前を知らない軽いエンジン（`local-light`・`local`・`local-npu`）の訳は、アプリの用語帳（翻訳メモリの強い訳から掘る）で
//! 名前をそろえてから届ける（`translate_with_terms`、tl/terms.rs）。翻訳器に渡す文は変えない。

use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::tl::stream::EntryScanner;
use crate::{keys, net};

const SYSTEM_PROMPT: &str = include_str!("tl/system_prompt.txt");
const EXAMPLES: &str = include_str!("tl/examples.json");

/// 1 ブロック。`ctx` は文脈だけ（訳さない）。`ja` があれば既訳として添える。
#[derive(Clone, Debug)]
pub struct ReqBlock {
    pub id: u32,
    pub role: &'static str,
    pub text: String,
    pub max: Option<u32>,
    pub ctx: bool,
    pub ja: Option<String>,
}

/// 1 画面ぶんの依頼。
#[derive(Clone, Debug)]
pub struct Request {
    pub process: String,
    pub title: String,
    /// desktop / web / devtool / game / chat / document
    pub kind: &'static str,
    pub blocks: Vec<ReqBlock>,
    /// 文脈を添える（設定 `context`）: 窓の題名・アプリ・画面のほかの文を、翻訳器に背景として渡す。切ると、訳す文だけを
    /// 渡す（画面の種類による丁寧さの選び方は残す）
    pub context: bool,
    /// 窓の読む言語（設定 `source_lang`。lang.rs）。中国語・韓国語の窓でも、ハングル・漢字の無いブロックは英語として
    /// 訳す（`Request::source_of`）
    pub source: crate::lang::Source,
    /// 訳す文の中の名前と、アプリの用語帳の訳（tl::terms）。名前を知らない軽いエンジン（`Engine::settles_names`）の訳は、
    /// 訳したあとで名前をそろえる（`translate_with_terms`）。翻訳器に渡す文・JSON は変えない
    pub terms: Vec<crate::tl::terms::Term>,
    /// 再翻訳なら何回目か（初めての文は 0）。手元のモデルは、この分だけ乱数の種を変える（同じ種では、同じ訳が返る）
    pub again: u32,
}

impl Request {
    /// ブロックの元の言語（`lang::of_text`）
    pub fn source_of(&self, text: &str) -> crate::lang::Source {
        crate::lang::of_text(text, self.source)
    }

    /// 訳すブロックを、元の言語ごとに分ける（言語を 1 つしか渡せない翻訳器: Azure・DeepL・Sarashina）。順は保つ
    fn by_source(&self) -> Vec<(crate::lang::Source, Vec<&ReqBlock>)> {
        let mut out: Vec<(crate::lang::Source, Vec<&ReqBlock>)> = Vec::new();
        for b in self.blocks.iter().filter(|b| !b.ctx) {
            let s = self.source_of(&b.text);
            match out.iter_mut().find(|(k, _)| *k == s) {
                Some((_, v)) => v.push(b),
                None => out.push((s, vec![b])),
            }
        }
        out
    }

    /// 翻訳器に渡す JSON（調査 B の schema_in.json の形）。
    pub fn screen_json(&self) -> String {
        let blocks: Vec<Value> = self
            .blocks
            .iter()
            .map(|b| {
                let mut o = json!({ "id": b.id, "role": b.role, "text": b.text });
                if let Some(m) = b.max {
                    o["max"] = json!(m);
                }
                if b.ctx {
                    o["ctx"] = json!(true);
                }
                if let Some(ja) = &b.ja {
                    o["ja"] = json!(ja);
                }
                o
            })
            .collect();
        let mut app = if self.context {
            json!({ "process": self.process, "title": self.title, "kind": self.kind })
        } else {
            // 文脈を添えない: アプリと窓の題名は渡さない（画面の種類だけ）
            json!({ "kind": self.kind })
        };
        // 英語のほかの画面（試験的）: 指示文は英語の画面のための物なので、元の言語を添える
        if !self.source.english() {
            app["language"] = json!(self.source.english_name());
        }
        json!({ "app": app, "blocks": blocks }).to_string()
    }
}

/// 訳せなかった理由。
#[derive(Clone, Debug)]
pub struct Failure {
    /// 本体の記録に出す文
    pub text: String,
    /// サービスに断られたのなら、その理由。`None` は一時の失敗（時間切れ・通信の途切れ・サービスの不調）で、頼み直せば訳が来る
    pub refusal: Option<Refusal>,
}

impl From<String> for Failure {
    fn from(text: String) -> Self {
        Self { text, refusal: None }
    }
}

impl From<&str> for Failure {
    fn from(text: &str) -> Self {
        text.to_string().into()
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.text)
    }
}

/// サービスに断られた理由。鍵を直すか、待つか、エンジンを替えるまで訳が来ない物だけ（操作パネルに出す。pipeline の
/// `Refused`）。返事の番号からの見分けは、関数の `refusal`。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// 鍵が違う
    Key,
    /// 鍵かリージョンが違う（Azure は、どちらが違うかを言わない）
    KeyOrRegion,
    /// 接続元で断られた（Sarashina は日本の外・VPN から使えない）
    Place,
    /// 今月分の字数を使い切った
    Quota,
    /// 短い間に送れる量を超えた（混んでいるだけのこともあるので、続いたときだけ出す）
    Rate,
}

impl Refusal {
    /// 操作パネルに出す文。パネルは 30 字で折るので、それに収める。訳す文・鍵・サービスからの返事は入れない
    pub fn message(self) -> &'static str {
        match self {
            Refusal::Key => "この API キーは使えません。入れ直してください",
            Refusal::KeyOrRegion => "API キーかリージョンが違います。入れ直してください",
            Refusal::Place => "接続元を断られました。VPN を切ると使えることがあります",
            Refusal::Quota => "今月分の字数を使い切りました。ほかのエンジンを選べます",
            Refusal::Rate => "短い間に送れる量を超えました。少し待つと、また訳します",
        }
    }
}

pub trait Engine: Send {
    fn name(&self) -> &'static str;
    /// 訳す。訳が 1 つ届くたびに `on(ids, ja, draft)` を呼ぶ（ids は束ねられたブロックの番号）。
    /// `draft` は下訳（速いエンジンの仮の訳。あとで同じ番号の確定の訳が届いて差し替わる）。
    fn translate(&mut self, req: &Request, on: &mut dyn FnMut(&[u32], &str, bool)) -> Result<(), Failure>;
    /// 訳したあとで名前を用語帳の訳にそろえるか（`translate_with_terms`）: 名前を知らず、文脈も読めない軽いエンジン
    fn settles_names(&self) -> bool {
        false
    }
}

/// 訳す（`Engine::translate` の代わりに呼ぶ）。名前を知らない軽いエンジン（`settles_names`）の訳は、`req.terms` の名前を
/// 用語帳の訳にそろえてから知らせる（tl::terms::settle_names: 英語のまま・ゆれたかなを替える。文字の置き換えだけで、待たない）。
/// 名前を落とした・別の語にした訳は、`retry` なら依頼が終わったあと、名前を目印（X1…）にした文で訳し直して目印を戻す（戻せなければ
/// 最初の訳）。`retry` でなければ（低遅延の下訳の係: 確定の訳があとで来る）そのまま知らせる。はじめから目印にしないのは、軽い
/// モデルが目印を人と分からず、まわりの訳が崩れるから（設計 docs/design-context-translation-2026-11-19.md §7）。名前を落とした訳の
/// ブロックの番号と、目印で訳し直して戻せたかを返す。
pub fn translate_with_terms(
    engine: &mut dyn Engine,
    req: &Request,
    retry: bool,
    on: &mut dyn FnMut(&[u32], &str, bool),
) -> Result<Vec<(u32, bool)>, Failure> {
    use crate::tl::terms;
    if !engine.settles_names() || req.terms.is_empty() {
        return engine.translate(req, on).map(|_| Vec::new());
    }
    // 番号 → 原文と、原文に出る名前
    let names: HashMap<u32, (&str, Vec<terms::Term>)> = req
        .blocks
        .iter()
        .filter(|b| !b.ctx)
        .map(|b| (b.id, (b.text.as_str(), terms::present(&b.text, &req.terms))))
        .filter(|(_, (_, ts))| !ts.is_empty())
        .collect();
    let mut lost: Vec<(u32, String)> = Vec::new();
    let mut kept: Vec<(u32, bool)> = Vec::new();
    let result = engine.translate(req, &mut |ids, ja, draft| match (ids, ids.first().and_then(|id| names.get(id))) {
        ([id], Some((src, ts))) => match terms::settle_names(src, ja, ts) {
            Some(fixed) => on(ids, &fixed, draft),
            // 下訳はそのまま（確定の訳が来る）
            None if draft => on(ids, ja, draft),
            // 訳し直さない依頼（低遅延の下訳の係: 確定の訳が来る）もそのまま
            None if !retry => {
                kept.push((*id, false));
                on(ids, ja, draft)
            }
            None => lost.push((*id, ja.to_string())),
        },
        _ => on(ids, ja, draft),
    });
    if lost.is_empty() {
        return result.map(|_| kept);
    }
    let marks: HashMap<u32, terms::Marked> = lost
        .iter()
        .filter_map(|(id, _)| {
            let b = req.blocks.iter().find(|b| b.id == *id)?;
            Some((*id, terms::mark_names(&b.text, &names.get(id)?.1)?))
        })
        .collect();
    let blocks: Vec<ReqBlock> = req
        .blocks
        .iter()
        .filter_map(|b| Some(ReqBlock { text: marks.get(&b.id)?.text.clone(), ..b.clone() }))
        .collect();
    let mut again: HashMap<u32, String> = HashMap::new();
    if !blocks.is_empty() {
        let _ = engine.translate(&Request { blocks, terms: Vec::new(), ..req.clone() }, &mut |ids, ja, draft| {
            if let ([id], false) = (ids, draft) {
                if let Some(back) = marks.get(id).and_then(|m| m.restore(ja)) {
                    again.insert(*id, back);
                }
            }
        });
    }
    let mut report = Vec::new();
    for (id, first) in lost {
        let back = again.remove(&id);
        report.push((id, back.is_some()));
        on(&[id], back.as_deref().unwrap_or(&first), false);
    }
    result.map(|_| report)
}

/// 名前からエンジンを作る（claude / deepl / sarashina / azure / local / local-npu / local-quality / local-light / mock）。
pub fn create(name: &str) -> Result<Box<dyn Engine>, String> {
    match name {
        "claude" => Ok(Box::new(Claude::new()?)),
        "deepl" => Ok(Box::new(DeepL::new()?)),
        "sarashina" => Ok(Box::new(Sarashina::new()?)),
        "azure" => Ok(Box::new(Azure::new()?)),
        "mock" => Ok(Box::new(Mock)),
        local if crate::local::is_local(local) => Ok(Box::new(crate::local::Local::new(local)?)),
        other => Err(format!(
            "知らないエンジンです: {other}（claude / deepl / sarashina / azure / local / local-npu / local-quality / local-light / mock）"
        )),
    }
}

// ---- 使える翻訳器が無いとき ----

/// 使える翻訳器が無いとき（鍵が無い・モデルが無い）の代わり。訳さずに理由を返す。本体は動き続け、操作パネルで
/// 翻訳器を選び直すか鍵を入れれば切り替わる（配った PC で、鍵が無いまま起動して、すぐ終わっていた）。
pub struct Unavailable(pub String);

impl Engine for Unavailable {
    fn name(&self) -> &'static str {
        "none"
    }

    fn translate(&mut self, _req: &Request, _on: &mut dyn FnMut(&[u32], &str, bool)) -> Result<(), Failure> {
        Err(self.0.clone().into())
    }
}

// ---- Mock ----

/// 自動テスト用。決まった訳を返し、知らない文は「〔訳〕」を付けて返す。
pub struct Mock;

pub const MOCK_DICTIONARY: [(&str, &str); 6] = [
    // 吹き出しの確かめ用: 右の空いている所まで使っても元の 1 行に入らない長さにしてある
    (
        "kasane selftest target",
        "〔訳〕kasane の自動テスト用の対象の窓です。この訳はわざと長くしてあるので、右の空いている所まで使っても元の一行には入らず、吹き出しで見せることになります",
    ),
    ("Save changes to Untitled?", "無題の変更を保存しますか?"),
    ("Save", "保存"),
    ("Don't Save", "保存しない"),
    ("Cancel", "キャンセル"),
    ("Don't show this again", "今後このメッセージを表示しない"),
];

impl Engine for Mock {
    fn name(&self) -> &'static str {
        "mock"
    }

    fn translate(&mut self, req: &Request, on: &mut dyn FnMut(&[u32], &str, bool)) -> Result<(), Failure> {
        // 開発用: 訳が届くまでの時間をまねる（`KASANE_MOCK_DELAY_MS`。エンジンの速さで追い方が変わるかを試す）
        if let Some(ms) = std::env::var("KASANE_MOCK_DELAY_MS").ok().and_then(|v| v.parse::<u64>().ok()) {
            std::thread::sleep(Duration::from_millis(ms));
        }
        if std::env::var_os("KASANE_MOCK_FAIL").is_some() {
            return Err("試験のための失敗".into());
        }
        // 再生の試し（replay.rs）用: 知らない文は、決まった和文もどきにする（`KASANE_MOCK=pseudo`）
        let pseudo = std::env::var("KASANE_MOCK").is_ok_and(|v| v == "pseudo");
        // 再生の試し用: 場面の本物の訳（`KASANE_MOCK_DICT=JSON ファイル`、{"英文": "和文"}）。英数字だけを小文字で比べる
        // （OCR の読みの空白・記号の揺れは見ない）。実機で出た訳と同じ長さで割り付けを確かめる
        let dict: Vec<(String, String)> = std::env::var_os("KASANE_MOCK_DICT")
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(&s).ok())
            .map(|m| m.into_iter().filter_map(|(k, v)| Some((mock_key(&k), v.as_str()?.to_string()))).collect())
            .unwrap_or_default();
        for b in req.blocks.iter().filter(|b| !b.ctx) {
            let key = mock_key(&b.text);
            // OCR の 1〜2 字の読み違い（thrust → trust）は、近い見出しを使う（字数の 1/8 まで）
            let found = dict
                .iter()
                .map(|(en, ja)| (edit_distance(en, &key), ja))
                .filter(|(d, _)| *d <= (key.chars().count() / 8).max(1))
                .min_by_key(|(d, _)| *d)
                .map(|(_, ja)| ja.clone());
            let ja = found.or_else(|| MOCK_DICTIONARY.iter().find(|(en, _)| *en == b.text).map(|(_, ja)| ja.to_string())).unwrap_or_else(
                || {
                    if pseudo {
                        pseudo_ja(&b.text)
                    } else {
                        format!("〔訳〕{}", b.text)
                    }
                },
            );
            on(&[b.id], &ja, false);
        }
        Ok(())
    }
}

/// 字の置き換え・足し・抜きの最少の数（レーベンシュタイン距離）。
fn edit_distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut prev = row[0];
        row[0] = i + 1;
        for j in 0..b.len() {
            let cur = row[j + 1];
            row[j + 1] = (prev + usize::from(ca != b[j])).min(row[j] + 1).min(cur + 1);
            prev = cur;
        }
    }
    row[b.len()]
}

/// `KASANE_MOCK_DICT` の見出し: 英数字だけを小文字で。
fn mock_key(text: &str) -> String {
    text.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// 試し用の、決まった「和文もどき」: 英字の並びごとに、その並びの指紋で決めたかなを（字数の半分ほど）並べる。数字と
/// 記号はそのまま、空白は詰める。本物の訳と同じくらいの長さになるので、割り付けが本番に近い。同じ文なら同じ訳。
pub fn pseudo_ja(text: &str) -> String {
    const KANA: &[char] = &[
        'あ', 'い', 'う', 'え', 'お', 'か', 'き', 'く', 'け', 'こ', 'さ', 'し', 'す', 'せ', 'そ', 'た', 'ち', 'つ', 'て',
        'と', 'な', 'に', 'ぬ', 'ね', 'の', 'は', 'ひ', 'ふ', 'へ', 'ほ', 'ま', 'み', 'む', 'め', 'も', 'や', 'ゆ', 'よ',
        '設', '定', '表', '示', '保', '存', '開', '始', '終', '了', '選', '択',
    ];
    let mut out = String::new();
    let mut run = String::new();
    let flush = |run: &mut String, out: &mut String| {
        if run.is_empty() {
            return;
        }
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for b in run.to_lowercase().bytes() {
            h = (h ^ b as u64).wrapping_mul(0x0100_0000_01b3);
        }
        for _ in 0..run.chars().count().div_ceil(2).clamp(1, 5) {
            out.push(KANA[(h % KANA.len() as u64) as usize]);
            h = h.rotate_left(13).wrapping_mul(0x0100_0000_01b3);
        }
        run.clear();
    };
    for c in text.chars() {
        if c.is_alphabetic() {
            run.push(c);
        } else {
            flush(&mut run, &mut out);
            if !c.is_whitespace() {
                out.push(c);
            }
        }
    }
    flush(&mut run, &mut out);
    out
}

// ---- ネットの翻訳サービス（DeepL・Sarashina・Azure） ----

/// 200 でない返事が、断り（`Refusal`）かを見分ける。番号の意味は会社ごとに違う（各社の説明書、2026-12-24）:
/// - DeepL: 403 は鍵、456 は今月分の字数、429 と 529 は送りすぎ
/// - Azure: 401 と 403 は鍵かリージョン。403 でも本文の番号が 403001 なら、無料枠を使い切った。429 は送りすぎ
/// - Sarashina: 401 は鍵、403 は接続元（日本の外・VPN）、429 は 1 分の回数
fn refusal(service: &str, status: u32, body: &str) -> Option<Refusal> {
    match (service, status) {
        (_, 456) => Some(Refusal::Quota),
        (_, 429 | 529) => Some(Refusal::Rate),
        ("Azure", 401 | 403) => {
            let reply: Value = serde_json::from_str(body).unwrap_or_default();
            let code = &reply["error"]["code"];
            Some(if *code == 403001 || *code == "403001" { Refusal::Quota } else { Refusal::KeyOrRegion })
        }
        ("Sarashina", 403) => Some(Refusal::Place),
        (_, 401 | 403) => Some(Refusal::Key),
        _ => None,
    }
}

/// 200 でない返事を、失敗の理由にする。返事の本文は、鍵の一部や訳す文が入ることがあるので残さない。
fn failure(service: &str, status: u32, body: &str) -> Failure {
    let refusal = refusal(service, status, body);
    let why = refusal.map_or(String::new(), |r| format!(": {}", r.message()));
    Failure { text: format!("{service} がエラーを返しました（{status}）{why}"), refusal }
}

// ---- DeepL ----

/// DeepL API。画面の文脈は説明文で渡す（行を並べるだけだと後ろの行が訳に混ざる: 調査 B）。
pub struct DeepL {
    key: String,
    host: &'static str,
}

impl DeepL {
    pub fn new() -> Result<Self, String> {
        let key = keys::require("DEEPL_API_KEY")?;
        let host = if key.ends_with(":fx") { "api-free.deepl.com" } else { "api.deepl.com" };
        Ok(Self { key, host })
    }
}

fn kind_phrase(kind: &str) -> &'static str {
    match kind {
        "web" => "a web page",
        "devtool" => "a developer tool",
        "game" => "a video game",
        "chat" => "a chat app",
        "document" => "a document",
        _ => "a Windows desktop app",
    }
}

impl Engine for DeepL {
    fn name(&self) -> &'static str {
        "deepl"
    }

    fn translate(&mut self, req: &Request, on: &mut dyn FnMut(&[u32], &str, bool)) -> Result<(), Failure> {
        for (source, todo) in req.by_source() {
            self.translate_from(req, source, &todo, on)?;
        }
        Ok(())
    }
}

impl DeepL {
    /// 元の言語 `source` のブロック `todo` を 1 回で訳す。
    fn translate_from(
        &mut self,
        req: &Request,
        source: crate::lang::Source,
        todo: &[&ReqBlock],
        on: &mut dyn FnMut(&[u32], &str, bool),
    ) -> Result<(), Failure> {
        if todo.is_empty() {
            return Ok(());
        }
        // 文脈は、ふつうの文の並びで渡す（1 行に 1 つ）。前は `役割 "文"; ` の形で並べていて、DeepL がその終わりの
        // 「";」を訳文の末尾に写すことがあった（2026-12-07 の Web ページ: 「…提供しています。」;」）
        let mut context = format!(
            "Text shown in the window \"{}\" of {} ({}). Other text in the window, one item per line:\n",
            req.title,
            kind_phrase(req.kind),
            req.process
        );
        for b in &req.blocks {
            if context.len() > 3500 {
                break;
            }
            context.push_str(b.text.trim());
            context.push('\n');
        }
        // 丁寧さは画面の種類で（調査 B: デスクトップは prefer_more、チャットは prefer_less）
        let formality = match req.kind {
            "desktop" | "devtool" => "prefer_more",
            "chat" => "prefer_less",
            _ => "default",
        };
        let mut body = json!({
            "text": todo.iter().map(|b| b.text.as_str()).collect::<Vec<_>>(),
            "source_lang": source.deepl(),
            "target_lang": "JA",
            "context": context,
            "formality": formality,
        });
        if !req.context {
            // 文脈を添えない（設定 `context`）: 訳す文だけを送る
            body.as_object_mut().map(|o| o.remove("context"));
        }
        let auth = format!("DeepL-Auth-Key {}", self.key);
        let (status, text) =
            net::post_json(self.host, "/v2/translate", &[("Authorization", auth.as_str())], &body.to_string())?;
        if status != 200 {
            return Err(failure("DeepL", status, &text));
        }
        let v: Value = serde_json::from_str(&text).map_err(|e| format!("DeepL の応答を読めません: {e}"))?;
        let list = v["translations"].as_array().ok_or("DeepL の応答に translations がありません")?;
        for (b, t) in todo.iter().zip(list) {
            if let Some(ja) = t["text"].as_str() {
                on(&[b.id], strip_stray_tail(&b.text, ja), false);
            }
        }
        Ok(())
    }
}

/// 原文に無い、訳の末尾の「」;」「";」（文脈の書き方を訳が写したもの）を外す。
fn strip_stray_tail<'a>(src: &str, ja: &'a str) -> &'a str {
    let src = src.trim_end();
    if src.ends_with([';', '\u{ff1b}']) {
        return ja;
    }
    let mut t = ja.trim_end();
    for tail in ["\u{300d};", "\u{300d}\u{ff1b}", "\";", "\"\u{ff1b}", "\u{201d};"] {
        if let Some(rest) = t.strip_suffix(tail) {
            // 原文が引用符で終わっていなければ、閉じかっこも一緒に外す
            t = if src.ends_with(['"', '\u{201d}', '\u{300d}']) { &ja[..rest.len() + tail.len() - 1] } else { rest };
            return t.trim_end();
        }
    }
    ja
}

// ---- Sarashina ----

/// SB Intuitions の翻訳 API（`/v1/translate`、sarashina3-translate）。
/// - 1 回に 1 つの文しか送れないので、画面のブロックを空行でつないで 1 回で送り、訳を空行で分けて戻す
///   （札 18 個で崩れなかった。1.2〜1.4 秒）。数が合わなければ半分ずつ送り直す。
/// - 指示・丁寧さは渡せない。文脈は、訳し済みのまわりの文を前に並べて送ることで渡す（その訳は捨てる）。ストリームも無い。
/// - 無料版は 1 分に 30 回まで（60 秒ごとの累計）。超えると 429。
pub struct Sarashina {
    auth: String,
    /// この 60 秒に送った時刻
    sent: VecDeque<Instant>,
}

const SARASHINA_HOST: &str = "api.sarashina.ai";
/// 1 分に送る回数（上限 30 の少し手前）。
const SARASHINA_PER_MINUTE: usize = 28;
/// 1 回に送る文字数（上限 5,000 字）。
const SARASHINA_MAX_CHARS: usize = 4500;
/// まわりの文を足すのは、1 回に送る文字数がここに収まるまで（調査 B の 2026-12-22 の測定: 150 字で、画面を全部送るのと
/// 同じ質。100 字ごとに約 0.3 秒遅くなる）。新しい文が多い画面は、並んだ文どうしが文脈になる。
const SARASHINA_CONTEXT_CHARS: usize = 150;
/// まわりの文を足すのは、この字数までの短い文があるときだけ（長い文の質は、足しても平均では変わらなかった）。
const SARASHINA_SHORT_CHARS: usize = 30;

impl Sarashina {
    pub fn new() -> Result<Self, String> {
        let key = keys::require("SARASHINA_API_KEY")?;
        Ok(Self { auth: format!("Bearer {key}"), sent: VecDeque::new() })
    }

    /// 1 分の回数の上限に届いていたら、空くまで待つ。
    fn wait_turn(&mut self) {
        let minute = Duration::from_secs(60);
        while self.sent.front().is_some_and(|t| t.elapsed() >= minute) {
            self.sent.pop_front();
        }
        if self.sent.len() >= SARASHINA_PER_MINUTE {
            std::thread::sleep(minute.saturating_sub(self.sent[0].elapsed()));
            self.sent.pop_front();
        }
        self.sent.push_back(Instant::now());
    }

    fn post(&mut self, text: &str, source: crate::lang::Source) -> Result<String, Failure> {
        let body = sarashina_body(text, source);
        for _ in 0..3 {
            self.wait_turn();
            let auth = self.auth.clone();
            let (status, resp) =
                net::post_json(SARASHINA_HOST, "/v1/translate", &[("Authorization", auth.as_str())], &body)?;
            match status {
                200 => {
                    let v: Value =
                        serde_json::from_str(&resp).map_err(|e| format!("Sarashina の応答を読めません: {e}"))?;
                    return v["translated_text"]
                        .as_str()
                        .map(str::to_string)
                        .ok_or_else(|| "Sarashina の応答に translated_text がありません".into());
                }
                // ほかの所からも同じキーで送っていると、こちらの数え方より先に上限に届く
                429 => std::thread::sleep(Duration::from_secs(5)),
                _ => return Err(failure("Sarashina", status, &resp)),
            }
        }
        let text = "Sarashina の 1 分の回数の上限に届いています".into();
        Err(Failure { text, refusal: Some(Refusal::Rate) })
    }
}

/// `source_lang` は `ja` か `en` だけで、省けず、ほかは 400（https://docs.sarashina.ai/api-reference/translate）。ほかの言語も
/// 英語として送る: 韓・中・独・仏・西・露の短い文は訳せた（2027-01-01）。公式の対応の外なので、質は保証されない
fn sarashina_body(text: &str, _source: crate::lang::Source) -> String {
    json!({ "text": text, "source_lang": "en", "target_lang": "ja" }).to_string()
}

/// `items`（番号と原文）を 1 回で訳す。訳を空行で分けた数が合わなければ、半分ずつ訳し直す。
fn sarashina_items(
    items: &[(u32, String)],
    source: crate::lang::Source,
    post: &mut dyn FnMut(&str, crate::lang::Source) -> Result<String, Failure>,
    on: &mut dyn FnMut(&[u32], &str, bool),
) -> Result<(), Failure> {
    let joined = items.iter().map(|(_, t)| t.as_str()).collect::<Vec<_>>().join("\n\n");
    let ja = post(&joined, source)?;
    if let [(id, _)] = items {
        on(&[*id], ja.trim(), false);
        return Ok(());
    }
    let parts: Vec<&str> = ja.split("\n\n").map(str::trim).filter(|p| !p.is_empty()).collect();
    if parts.len() == items.len() {
        for ((id, _), p) in items.iter().zip(parts) {
            on(&[*id], p, false);
        }
        return Ok(());
    }
    let (a, b) = items.split_at(items.len() / 2);
    sarashina_items(a, source, post, on)?;
    sarashina_items(b, source, post, on)
}

/// 訳し済みのまわりの文（`ctx`、近い順）のうち、`source` の言語の物を、`room` 字に収まるまで取る。いちばん近い文が最後
/// （新しい文のすぐ前）に来る。
fn surroundings(req: &Request, source: crate::lang::Source, mut room: usize) -> Vec<String> {
    let mut out: Vec<String> = req
        .blocks
        .iter()
        .filter(|b| b.ctx && req.source_of(&b.text) == source)
        .map(|b| one_line(&b.text))
        // 読み違いの記号だけの行は、訳の空行の数を狂わせる
        .filter(|t| t.chars().any(char::is_alphanumeric))
        .take_while(|t| {
            let left = room.checked_sub(t.chars().count() + 2);
            room = left.unwrap_or(0);
            left.is_some()
        })
        .collect();
    out.reverse();
    out
}

/// `items` を、まわりの文 `around` のうしろに並べて訳し、`items` の訳だけを取り出す。訳の数が合わなければ `None`。
fn sarashina_among(
    around: &[String],
    items: &[(u32, String)],
    source: crate::lang::Source,
    post: &mut dyn FnMut(&str, crate::lang::Source) -> Result<String, Failure>,
) -> Result<Option<Vec<String>>, Failure> {
    let all: Vec<&str> = around.iter().chain(items.iter().map(|(_, t)| t)).map(String::as_str).collect();
    let ja = post(&all.join("\n\n"), source)?;
    let parts: Vec<&str> = ja.split("\n\n").map(str::trim).filter(|p| !p.is_empty()).collect();
    Ok((parts.len() == all.len()).then(|| parts[around.len()..].iter().map(|p| p.to_string()).collect()))
}

/// 画面の依頼を Sarashina に送る形にして訳す。`post` は 1 回の送信（原文 → 訳文）。
/// 訳し済みのまわりの文があれば先に並べて送り、文脈にする（1 文だけだと「Close」が「閉じる」か「終値」か決まらない）。
fn sarashina_translate(
    req: &Request,
    post: &mut dyn FnMut(&str, crate::lang::Source) -> Result<String, Failure>,
    on: &mut dyn FnMut(&[u32], &str, bool),
) -> Result<(), Failure> {
    for (source, todo) in req.by_source() {
        let items: Vec<(u32, String)> = todo
            .iter()
            .map(|b| (b.id, one_line(&b.text).chars().take(SARASHINA_MAX_CHARS).collect::<String>()))
            .filter(|(_, t)| !t.is_empty())
            .collect();
        // 文字数の上限に収まるように分けて送る（届いた分から出す）
        let lens: Vec<usize> = items.iter().map(|(_, t)| t.chars().count()).collect();
        let around = if lens.iter().any(|&n| n <= SARASHINA_SHORT_CHARS) {
            surroundings(req, source, SARASHINA_CONTEXT_CHARS.saturating_sub(lens.iter().sum()))
        } else {
            Vec::new()
        };
        if !around.is_empty() {
            if let Some(ja) = sarashina_among(&around, &items, source, post)? {
                for ((id, _), p) in items.iter().zip(&ja) {
                    on(&[*id], p, false);
                }
                continue;
            }
        }
        for range in batches(&lens, SARASHINA_MAX_CHARS) {
            sarashina_items(&items[range], source, post, on)?;
        }
    }
    Ok(())
}

impl Engine for Sarashina {
    fn name(&self) -> &'static str {
        "sarashina"
    }

    fn translate(&mut self, req: &Request, on: &mut dyn FnMut(&[u32], &str, bool)) -> Result<(), Failure> {
        sarashina_translate(req, &mut |text, source| self.post(text, source), on)
    }
}

/// ブロックの中の改行を空白にする（ブロックの区切りの空行と紛れないように）。
fn one_line(text: &str) -> String {
    text.split(['\n', '\r']).map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" ")
}

/// 長さ `lens` のブロックを、空行（2 字）でつないで `max` 字に収まるように前から束ねる。1 つで `max` を超えるブロックは 1 つで送る。
fn batches(lens: &[usize], max: usize) -> Vec<std::ops::Range<usize>> {
    let mut out = Vec::new();
    let mut start = 0;
    while start < lens.len() {
        let (mut end, mut chars) = (start + 1, lens[start]);
        while end < lens.len() && chars + 2 + lens[end] <= max {
            chars += 2 + lens[end];
            end += 1;
        }
        out.push(start..end);
        start = end;
    }
    out
}

// ---- Azure AI Translator ----

/// Azure AI Translator（`/translate`、v3）。F0 は月 200 万字まで無料で、送った文は保存されない（Microsoft の説明）。
/// - 1 回に 1,000 件・5 万字まで送れるので、画面のブロックをまとめて送る（22 件で 0.2〜0.5 秒）。
/// - 文脈・役割・丁寧さは渡せない。短い札を取り違えやすい（View → 眺め、Settings → 舞台設定、OK → わかった）。
///   HTML の訳さない印で「〜ボタン」などの文脈を付けても、良くならなかった（救うな・貯めるな、になった）。
/// - キーは `AZURE_TRANSLATOR_KEY`、地域は `AZURE_TRANSLATOR_REGION`（地域のキーなら要る。無ければ global）。
///   どちらも資格情報マネージャー、無ければ環境変数から読む（`keys`）。
pub struct Azure {
    key: String,
    region: String,
}

const AZURE_HOST: &str = "api.cognitive.microsofttranslator.com";
/// 元の言語（`from`）は依頼ごとに足す（`Azure::post`）
const AZURE_PATH: &str = "/translate?api-version=3.0&to=ja";
/// 1 回に送る文字数（上限 5 万字）と件数（上限 1,000 件）
const AZURE_MAX_CHARS: usize = 45_000;
const AZURE_MAX_ITEMS: usize = 1000;

impl Azure {
    pub fn new() -> Result<Self, String> {
        let key = keys::require("AZURE_TRANSLATOR_KEY")?;
        let region = keys::get("AZURE_TRANSLATOR_REGION").unwrap_or_else(|| "global".into());
        Ok(Self { key, region })
    }

    fn post(&self, texts: &[&str], source: crate::lang::Source) -> Result<Vec<String>, Failure> {
        let body = Value::Array(texts.iter().map(|t| json!({ "Text": t })).collect()).to_string();
        let headers =
            [("Ocp-Apim-Subscription-Key", self.key.as_str()), ("Ocp-Apim-Subscription-Region", self.region.as_str())];
        let path = format!("{AZURE_PATH}&from={}", source.azure());
        for _ in 0..3 {
            let (status, resp) = net::post_json(AZURE_HOST, &path, &headers, &body)?;
            match status {
                200 => {
                    let v: Value = serde_json::from_str(&resp).map_err(|e| format!("Azure の応答を読めません: {e}"))?;
                    let list = v.as_array().ok_or("Azure の応答が並びではありません")?;
                    return Ok(list
                        .iter()
                        .map(|item| item["translations"][0]["text"].as_str().unwrap_or("").to_string())
                        .collect());
                }
                // 1 分あたりの字数の上限: 少し待ってからもう一度
                429 => std::thread::sleep(Duration::from_secs(2)),
                _ => return Err(failure("Azure", status, &resp)),
            }
        }
        let text = "Azure の字数の上限に届いています（しばらく待ってください）".into();
        Err(Failure { text, refusal: Some(Refusal::Rate) })
    }
}

impl Engine for Azure {
    fn name(&self) -> &'static str {
        "azure"
    }

    fn translate(&mut self, req: &Request, on: &mut dyn FnMut(&[u32], &str, bool)) -> Result<(), Failure> {
        // ブロックの中の改行は空白にする（改行のまま送ると、行ごとに訳してつなぐので語順が崩れる:
        // 「設定を同期するにはサインインしてくださいデバイス間で。」）。元の言語ごとに送る（中国語の窓の英語のメニュー）
        for (source, blocks) in req.by_source() {
            let todo: Vec<(u32, String)> =
                blocks.iter().map(|b| (b.id, one_line(&b.text))).filter(|(_, t)| !t.is_empty()).collect();
            let lens: Vec<usize> = todo.iter().map(|(_, t)| t.chars().count()).collect();
            for range in batches(&lens, AZURE_MAX_CHARS) {
                for chunk in todo[range].chunks(AZURE_MAX_ITEMS) {
                    let texts: Vec<&str> = chunk.iter().map(|(_, t)| t.as_str()).collect();
                    for ((id, _), ja) in chunk.iter().zip(self.post(&texts, source)?) {
                        if !ja.is_empty() {
                            on(&[*id], &ja, false);
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

// ---- Claude（常駐の claude -p） ----

/// 1 つのプロセスで画面を送り続ける。会話が伸びると遅く重くなるので、何画面かごとに作り直す。
pub struct Claude {
    proc: Option<Running>,
    model: String,
}

struct Running {
    child: Child,
    stdin: ChildStdin,
    lines: Receiver<String>,
    screens: u32,
}

/// これだけ送ったら作り直す。
const CLAUDE_SCREENS_PER_PROCESS: u32 = 12;
/// 1 画面の待ち時間の上限。
const CLAUDE_TIMEOUT: Duration = Duration::from_secs(45);

impl Claude {
    pub fn new() -> Result<Self, String> {
        let model = std::env::var("KASANE_CLAUDE_MODEL").unwrap_or_else(|_| "claude-haiku-4-5".into());
        let mut c = Self { proc: None, model };
        c.proc = Some(c.spawn()?);
        Ok(c)
    }

    fn exe() -> String {
        if let Ok(p) = std::env::var("KASANE_CLAUDE") {
            return p;
        }
        let home = std::env::var("USERPROFILE").unwrap_or_default();
        format!("{home}\\.local\\bin\\claude.exe")
    }

    /// 指示文の後ろに例を「Input / Output」で付ける（調査 B の run_claude.py と同じ形）。
    fn system_text() -> String {
        let mut s = String::from(SYSTEM_PROMPT.trim_end());
        s.push_str("\n\nEXAMPLES");
        if let Ok(Value::Array(examples)) = serde_json::from_str::<Value>(EXAMPLES) {
            for e in examples {
                s.push_str(&format!("\nInput: {}\nOutput: {}", e["in"], e["out"]));
            }
        }
        s
    }

    fn spawn(&self) -> Result<Running, String> {
        // CLAUDE.md やプロジェクトの設定を拾わない空のフォルダで動かす
        let dir = crate::panel::dir().join("claude_cwd").display().to_string();
        let _ = std::fs::create_dir_all(&dir);
        let mut child = Command::new(Self::exe())
            .args(["-p", "--model", &self.model, "--system-prompt", &Self::system_text()])
            .args(["--tools", "", "--safe-mode", "--strict-mcp-config", "--no-session-persistence"])
            .args(["--disable-slash-commands", "--input-format", "stream-json", "--output-format", "stream-json"])
            .args(["--verbose", "--include-partial-messages"])
            // Haiku は claude -p の既定で考える時間が付く（7.0 s → 3.7 s の差: 調査 B）
            .env("MAX_THINKING_TOKENS", "0")
            .current_dir(&dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("claude を起動できません（{}）: {e}", Self::exe()))?;
        let stdin = child.stdin.take().ok_or("claude の stdin がありません")?;
        let stdout = child.stdout.take().ok_or("claude の stdout がありません")?;
        let (tx, lines) = mpsc::channel();
        std::thread::Builder::new()
            .name("kasane-claude-out".into())
            .spawn(move || {
                for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                    if tx.send(line).is_err() {
                        break;
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Running { child, stdin, lines, screens: 0 })
    }

    fn send_screen(run: &mut Running, req: &Request, on: &mut dyn FnMut(&[u32], &str, bool)) -> Result<(), Failure> {
        let msg = json!({ "type": "user", "message": { "role": "user", "content": req.screen_json() } });
        writeln!(run.stdin, "{msg}")
            .and_then(|_| run.stdin.flush())
            .map_err(|e| format!("claude に送れません: {e}"))?;
        run.screens += 1;
        let mut scanner = EntryScanner::new();
        loop {
            let line = match run.lines.recv_timeout(CLAUDE_TIMEOUT) {
                Ok(l) => l,
                Err(RecvTimeoutError::Timeout) => return Err("claude の返事が遅すぎます".into()),
                Err(RecvTimeoutError::Disconnected) => return Err("claude が終了しました".into()),
            };
            let Ok(ev) = serde_json::from_str::<Value>(&line) else { continue };
            match ev["type"].as_str() {
                Some("stream_event") => {
                    let d = &ev["event"];
                    if d["type"] == "content_block_delta" && d["delta"]["type"] == "text_delta" {
                        if let Some(t) = d["delta"]["text"].as_str() {
                            for e in scanner.feed(t) {
                                on(&e.ids, &e.ja, false);
                            }
                        }
                    }
                }
                Some("result") => {
                    return if ev["is_error"] == true {
                        Err(format!("claude がエラーを返しました: {}", ev["result"].as_str().unwrap_or("")).into())
                    } else {
                        Ok(())
                    };
                }
                _ => {}
            }
        }
    }
}

impl Engine for Claude {
    fn name(&self) -> &'static str {
        "claude"
    }

    fn translate(&mut self, req: &Request, on: &mut dyn FnMut(&[u32], &str, bool)) -> Result<(), Failure> {
        if self.proc.as_ref().is_none_or(|p| p.screens >= CLAUDE_SCREENS_PER_PROCESS) {
            if let Some(mut old) = self.proc.take() {
                let _ = old.child.kill();
            }
            self.proc = Some(self.spawn()?);
        }
        let run = self.proc.as_mut().expect("spawned above");
        let result = Self::send_screen(run, req, on);
        if result.is_err() {
            // 次の依頼で作り直す
            if let Some(mut old) = self.proc.take() {
                let _ = old.child.kill();
            }
        }
        result
    }
}

impl Drop for Claude {
    fn drop(&mut self) {
        if let Some(mut p) = self.proc.take() {
            let _ = p.child.kill();
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn sarashina_is_only_ever_told_english() {
        // API が受け付けるのは ja と en だけ（ほかは 400）
        for source in crate::lang::Source::ALL {
            let v: Value = serde_json::from_str(&sarashina_body("설정", source)).unwrap();
            assert_eq!((v["source_lang"].as_str(), v["target_lang"].as_str()), (Some("en"), Some("ja")));
        }
    }

    #[test]
    fn deepl_stray_tail_is_removed() {
        assert_eq!(strip_stray_tail("They have their own version.", "独自版を提供しています。」;"), "独自版を提供しています。");
        assert_eq!(strip_stray_tail("Done", "完了\";"), "完了");
        assert_eq!(strip_stray_tail("a; b;", "a、b;"), "a、b;");
        assert_eq!(strip_stray_tail("Plain", "普通の訳"), "普通の訳");
    }

    /// 名前を知らない軽いエンジンのまね: 原文ごとに決まった訳を返し、渡された原文を覚える
    struct Light {
        table: Vec<(&'static str, &'static str)>,
        sent: Vec<String>,
    }

    impl Engine for Light {
        fn name(&self) -> &'static str {
            "light"
        }
        fn settles_names(&self) -> bool {
            true
        }
        fn translate(&mut self, req: &Request, on: &mut dyn FnMut(&[u32], &str, bool)) -> Result<(), Failure> {
            for b in req.blocks.iter().filter(|b| !b.ctx) {
                self.sent.push(b.text.clone());
                let ja = self.table.iter().find(|(en, _)| *en == b.text).map_or("?", |(_, ja)| *ja);
                on(&[b.id], ja, false);
            }
            Ok(())
        }
    }

    #[test]
    fn light_translations_get_the_glossary_names() {
        use crate::tl::terms::Term;
        let table = vec![
            ("Bruno is here.", "Bruno はここにいる。"),
            ("Constantine came back.", "コンスタンティヌスが戻ってきた。"),
            ("Sandra left.", "砂丘は去った。"),
            ("X1 left.", "X1 は去った。"),
            ("Open the door.", "ドアを開ける。"),
        ];
        let block =
            |id: u32, text: &str| ReqBlock { id, role: "line", text: text.into(), max: None, ctx: false, ja: None };
        let req = Request {
            process: "Game.exe".into(),
            title: String::new(),
            kind: "game",
            blocks: vec![
                block(1, "Bruno is here."),
                block(2, "Constantine came back."),
                block(3, "Sandra left."),
                block(4, "Open the door."),
            ],
            context: false,
            source: crate::lang::Source::En,
            terms: ["Bruno:ブルーノ", "Constantine:コンスタンティン", "Sandra:サンドラ"]
                .iter()
                .map(|t| t.split_once(':').unwrap())
                .map(|(en, ja)| Term { en: en.into(), ja: Some(ja.into()) })
                .collect(),
            again: 0,
        };
        let run = |retry: bool| {
            let mut engine = Light { table: table.clone(), sent: Vec::new() };
            let mut got: Vec<(u32, String)> = Vec::new();
            let report =
                translate_with_terms(&mut engine, &req, retry, &mut |ids, ja, _| got.push((ids[0], ja.to_string())))
                    .unwrap();
            got.sort();
            (got, report, engine.sent)
        };
        // 翻訳のスレッド: 英語のまま・ゆれたかなはそろえ、名前を別の語にした訳は名前を目印にして訳し直す
        let (got, report, sent) = run(true);
        let want = ["ブルーノはここにいる。", "コンスタンティンが戻ってきた。", "サンドラは去った。", "ドアを開ける。"];
        assert_eq!(got, want.iter().enumerate().map(|(i, ja)| (i as u32 + 1, ja.to_string())).collect::<Vec<_>>());
        assert_eq!(report, [(3, true)]);
        assert_eq!(sent.last().map(String::as_str), Some("X1 left."));
        // 低遅延の下訳の係: そろえるだけで、訳し直さない（待たせない）
        let (got, report, sent) = run(false);
        assert_eq!(got[2], (3, "砂丘は去った。".to_string()));
        assert_eq!(got[0], (1, "ブルーノはここにいる。".to_string()));
        assert_eq!(report, [(3, false)]);
        assert_eq!(sent.len(), 4);
        // 名前の無い依頼・名前をそろえないエンジンは、そのまま訳す
        let plain = Request { terms: Vec::new(), ..req.clone() };
        let mut engine = Light { table: table.clone(), sent: Vec::new() };
        let mut got = Vec::new();
        translate_with_terms(&mut engine, &plain, true, &mut |_, ja, _| got.push(ja.to_string())).unwrap();
        assert_eq!(got[0], "Bruno はここにいる。");
    }

    #[test]
    fn without_context_the_window_title_is_not_sent() {
        let block = ReqBlock { id: 1, role: "button", text: "Save".into(), max: None, ctx: false, ja: None };
        let mut req = Request {
            process: "Game.exe".into(),
            title: "Secret project".into(),
            kind: "game",
            blocks: vec![block],
            context: true,
            source: crate::lang::Source::En,
            terms: Vec::new(),
            again: 0,
        };
        assert!(req.screen_json().contains("Secret project"));
        req.context = false;
        let json = req.screen_json();
        assert!(!json.contains("Secret project") && !json.contains("Game.exe"), "{json}");
        assert!(json.contains("\"kind\":\"game\"") && json.contains("Save"), "{json}");
        // 用語帳の名前は、翻訳器に渡す JSON を変えない（そろえるのは軽いエンジンの訳のあと）
        req.context = true;
        let before = req.screen_json();
        req.terms = vec![crate::tl::terms::Term { en: "Bruno".into(), ja: Some("ブルーノ".into()) }];
        assert_eq!(req.screen_json(), before);
    }

    use super::*;

    #[test]
    fn blocks_are_split_by_their_language_and_the_language_is_told() {
        let b = |id: u32, text: &str| ReqBlock { id, role: "text", text: text.into(), max: None, ctx: false, ja: None };
        let req = Request {
            process: "Game.exe".into(),
            title: "".into(),
            kind: "game",
            blocks: vec![b(1, "开始游戏"), b(2, "OPTIONS"), b(3, "退出")],
            context: false,
            source: crate::lang::Source::ZhHans,
            terms: Vec::new(),
            again: 0,
        };
        let groups: Vec<(crate::lang::Source, Vec<u32>)> =
            req.by_source().into_iter().map(|(s, v)| (s, v.iter().map(|b| b.id).collect())).collect();
        assert_eq!(groups, vec![(crate::lang::Source::ZhHans, vec![1, 3]), (crate::lang::Source::En, vec![2])]);
        assert!(req.screen_json().contains("\"language\":\"Simplified Chinese\""), "{}", req.screen_json());
    }

    /// 番号の意味は会社ごとに違う（`refusal` の説明）
    #[test]
    fn a_reply_is_read_as_a_bad_key_a_limit_or_a_passing_failure() {
        use Refusal::*;
        let azure = |code: u32| format!(r#"{{"error":{{"code":{code},"message":"The operation isn't allowed."}}}}"#);
        for (service, status, body, want) in [
            ("DeepL", 403, String::new(), Key),
            ("DeepL", 401, String::new(), Key),
            ("Sarashina", 401, String::new(), Key),
            ("Azure", 401, azure(401000), KeyOrRegion),
            ("Azure", 403, azure(403000), KeyOrRegion),
            // 鍵は合っていて、日本の外か VPN からつないでいる
            ("Sarashina", 403, String::new(), Place),
            ("DeepL", 456, String::new(), Quota),
            ("Azure", 403, azure(403001), Quota),
            ("Azure", 403, azure(403001).replace("403001", "\"403001\""), Quota),
            ("DeepL", 429, String::new(), Rate),
            ("DeepL", 529, String::new(), Rate),
            ("Sarashina", 429, String::new(), Rate),
            ("Azure", 429, azure(429001), Rate),
        ] {
            assert_eq!(refusal(service, status, &body), Some(want), "{service} {status} {body}");
        }
        // サービスの不調・依頼の形の誤りは、鍵や上限のせいにしない
        for service in ["DeepL", "Sarashina", "Azure"] {
            for status in [400, 404, 408, 413, 500, 502, 503, 504] {
                assert_eq!(refusal(service, status, ""), None, "{service} {status}");
            }
        }
    }

    /// 返事の本文には、鍵の一部が入ることがある
    #[test]
    fn the_record_of_a_failure_leaves_out_the_reply() {
        let told = |status: u32| failure("DeepL", status, r#"{"message":"the key 1234-abcd is not valid"}"#).text;
        assert_eq!(told(403), format!("DeepL がエラーを返しました（403）: {}", Refusal::Key.message()));
        assert_eq!(told(500), "DeepL がエラーを返しました（500）");
    }

    /// 操作パネルは、理由を 30 字で折る（panel-winui/Pages/StagePage の `Short`）
    #[test]
    fn a_refusal_is_told_in_one_line_of_the_panel() {
        use Refusal::*;
        for refusal in [Key, KeyOrRegion, Place, Quota, Rate] {
            let chars = refusal.message().chars().count();
            assert!((1..=30).contains(&chars), "{refusal:?}: {chars} 字「{}」", refusal.message());
        }
    }

    #[test]
    fn sarashina_sends_each_block_on_one_line() {
        assert_eq!(one_line("Changes you made\r\n  will be lost.\n"), "Changes you made will be lost.");
        assert_eq!(one_line("\n\n"), "");
    }

    fn sarashina_request(blocks: &[(u32, &str, bool)], source: crate::lang::Source) -> Request {
        let blocks = blocks
            .iter()
            .map(|&(id, text, ctx)| ReqBlock { id, role: "text", text: text.into(), max: None, ctx, ja: ctx.then(|| "訳".into()) })
            .collect();
        Request { process: "a.exe".into(), title: String::new(), kind: "desktop", blocks, context: true, source, terms: Vec::new(), again: 0 }
    }

    /// Sarashina のまね: 空行で分けた 1 つずつに「訳」を付けて返す（`merge` なら 1 つにまとめて返す）。送られた文を覚える
    fn ask_sarashina(req: &Request, merge: impl Fn(&str) -> bool) -> (Vec<String>, Vec<(u32, String)>) {
        let (mut sent, mut got) = (Vec::new(), Vec::new());
        sarashina_translate(
            req,
            &mut |text, _| {
                sent.push(text.to_string());
                let ja: Vec<String> = text.split("\n\n").map(|t| format!("訳 {t}")).collect();
                Ok(ja.join(if merge(text) { " " } else { "\n\n" }))
            },
            &mut |ids, ja, _| got.push((ids[0], ja.to_string())),
        )
        .unwrap();
        (sent, got)
    }

    #[test]
    fn sarashina_sends_the_screen_before_a_new_line_and_keeps_only_the_new_translation() {
        let req = sarashina_request(&[(1, "Close", false), (2, "High", true), (3, "Low", true)], crate::lang::Source::En);
        let (sent, got) = ask_sarashina(&req, |_| false);
        assert_eq!(sent, ["Low\n\nHigh\n\nClose"]);
        assert_eq!(got, [(1, "訳 Close".to_string())]);
    }

    #[test]
    fn sarashina_asks_again_without_the_screen_when_the_answer_cannot_be_split() {
        let req = sarashina_request(&[(1, "Close", false), (2, "High", true)], crate::lang::Source::En);
        let (sent, got) = ask_sarashina(&req, |t| t.contains("High"));
        assert_eq!(sent, ["High\n\nClose", "Close"]);
        assert_eq!(got, [(1, "訳 Close".to_string())]);
    }

    #[test]
    fn sarashina_context_is_the_nearest_text_that_fits() {
        // まわりの文は近い順に来る。収まる分だけ取り、いちばん近い文を新しい文のすぐ前に置く
        let (near, next, far) = ("n".repeat(20), "m".repeat(20), "f".repeat(SARASHINA_CONTEXT_CHARS - 20));
        let req = sarashina_request(
            &[(1, "Close", false), (2, &near, true), (3, &next, true), (4, &far, true)],
            crate::lang::Source::En,
        );
        assert_eq!(ask_sarashina(&req, |_| false).0, [format!("{next}\n\n{near}\n\nClose")]);
        // 新しい文が多い画面は、並んだ文どうしが文脈になる
        let long = "x".repeat(SARASHINA_CONTEXT_CHARS);
        let req = sarashina_request(&[(1, &long, false), (2, "High", true)], crate::lang::Source::En);
        assert_eq!(ask_sarashina(&req, |_| false).0, [long]);
    }

    #[test]
    fn sarashina_sends_long_text_alone() {
        // 長い文は、文そのものが文脈になる。まわりの文を足しても遅くなるだけ
        let long = "Your storage is almost full. Free up space.";
        let req = sarashina_request(&[(1, long, false), (2, "High", true)], crate::lang::Source::En);
        assert_eq!(ask_sarashina(&req, |_| false).0, [long]);
    }

    #[test]
    fn sarashina_context_leaves_out_lines_without_words() {
        // 読み違いの記号だけの行は、訳の空行の数を狂わせる
        let req = sarashina_request(&[(1, "Close", false), (2, "~~ ||| ;:: ._", true), (3, "High", true)], crate::lang::Source::En);
        assert_eq!(ask_sarashina(&req, |_| false).0, ["High\n\nClose"]);
    }

    #[test]
    fn sarashina_context_is_in_the_language_of_the_new_text() {
        let req = sarashina_request(&[(1, "设置选项", false), (2, "Settings", true), (3, "关闭窗口", true)], crate::lang::Source::ZhHans);
        assert_eq!(ask_sarashina(&req, |_| false).0, ["关闭窗口\n\n设置选项"]);
    }

    /// 本物の API で、まわりの文が効くか（ネットに送るので、ふだんは走らない）
    #[test]
    #[ignore]
    fn sarashina_live_context() {
        let mut engine = Sarashina::new().unwrap();
        for around in [&[][..], &["Open", "High", "Low", "Volume"][..]] {
            let mut blocks = vec![(1, "Close", false)];
            blocks.extend(around.iter().enumerate().map(|(i, t)| (i as u32 + 2, *t, true)));
            let started = Instant::now();
            let req = sarashina_request(&blocks, crate::lang::Source::En);
            engine.translate(&req, &mut |ids, ja, _| println!("{around:?} → {ids:?} {ja} {:?}", started.elapsed())).unwrap();
        }
    }

    #[test]
    fn sarashina_batches_blocks_under_the_character_limit() {
        // 10 + 2 + 10 = 22 は 25 に入る、3 つ目を足すと 34
        assert_eq!(batches(&[10, 10, 10], 25), vec![0..2, 2..3]);
        // 1 つで上限を超えるブロックは 1 つで送る
        assert_eq!(batches(&[30, 5, 5], 25), vec![0..1, 1..3]);
        assert!(batches(&[], 25).is_empty());
    }
}
