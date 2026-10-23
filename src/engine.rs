//! 翻訳エンジン。1 画面ぶんの依頼を受け、訳が 1 つ届くたびに知らせる。
//!
//! | エンジン | 品質（調査 B の 200 項目） | 速さ | メモ |
//! |---|---|---|---|
//! | Claude（常駐の `claude -p`、Haiku 4.5） | 95.2 | 最初の訳まで約 1 秒、ブロックごとに届く | サブスクの利用枠を使う |
//! | DeepL Free（文脈つき） | 94.7 | 1 画面 約 1 秒、全部まとめて届く | 無料版は送った文が保存されうる |
//! | ローカル（`local`: Hy-MT2-1.8B） | 68.2 | 短い札 0.2 秒、文 1〜2 秒 | ネットに送らない（local.rs） |
//! | ローカル（`local-quality`: Hy-MT2-7B） | 86.2 | 1 画面 8 秒前後 | 〃 |
//! | Mock | – | すぐ | 自動テスト用。決まった訳を返す |
//!
//! 指示文と例は調査 B のもの（tl/system_prompt.txt, tl/examples.json）。

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::Duration;

use serde_json::{json, Value};

use crate::net;
use crate::tl::stream::EntryScanner;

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
}

impl Request {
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
        json!({ "app": { "process": self.process, "title": self.title, "kind": self.kind }, "blocks": blocks })
            .to_string()
    }
}

pub trait Engine: Send {
    fn name(&self) -> &'static str;
    /// 訳す。訳が 1 つ届くたびに `on(ids, ja, draft)` を呼ぶ（ids は束ねられたブロックの番号）。
    /// `draft` は下訳（速いエンジンの仮の訳。あとで同じ番号の確定の訳が届いて差し替わる）。
    fn translate(&mut self, req: &Request, on: &mut dyn FnMut(&[u32], &str, bool)) -> Result<(), String>;
}

/// 名前からエンジンを作る（claude / deepl / local / local-quality / local-tiny / mock）。
pub fn create(name: &str) -> Result<Box<dyn Engine>, String> {
    match name {
        "claude" => Ok(Box::new(Claude::new()?)),
        "deepl" => Ok(Box::new(DeepL::new()?)),
        "mock" => Ok(Box::new(Mock)),
        local if crate::local::is_local(local) => Ok(Box::new(crate::local::Local::new(local)?)),
        other => {
            Err(format!("知らないエンジンです: {other}（claude / deepl / local / local-quality / local-tiny / mock）"))
        }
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

    fn translate(&mut self, req: &Request, on: &mut dyn FnMut(&[u32], &str, bool)) -> Result<(), String> {
        for b in req.blocks.iter().filter(|b| !b.ctx) {
            let ja = MOCK_DICTIONARY
                .iter()
                .find(|(en, _)| *en == b.text)
                .map(|(_, ja)| ja.to_string())
                .unwrap_or_else(|| format!("〔訳〕{}", b.text));
            on(&[b.id], &ja, false);
        }
        Ok(())
    }
}

// ---- DeepL ----

/// DeepL API。画面の文脈は説明文で渡す（行を並べるだけだと後ろの行が訳に混ざる: 調査 B）。
pub struct DeepL {
    key: String,
    host: &'static str,
}

impl DeepL {
    pub fn new() -> Result<Self, String> {
        let key = net::user_env("DEEPL_API_KEY").ok_or("環境変数 DEEPL_API_KEY がありません")?;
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

    fn translate(&mut self, req: &Request, on: &mut dyn FnMut(&[u32], &str, bool)) -> Result<(), String> {
        let todo: Vec<&ReqBlock> = req.blocks.iter().filter(|b| !b.ctx).collect();
        if todo.is_empty() {
            return Ok(());
        }
        let mut context = format!(
            "Text shown in the window \"{}\" of {} ({}). The window shows: ",
            req.title,
            kind_phrase(req.kind),
            req.process
        );
        for b in &req.blocks {
            if context.len() > 3500 {
                break;
            }
            context.push_str(&format!("{} \"{}\"; ", b.role, b.text));
        }
        // 丁寧さは画面の種類で（調査 B: デスクトップは prefer_more、チャットは prefer_less）
        let formality = match req.kind {
            "desktop" | "devtool" => "prefer_more",
            "chat" => "prefer_less",
            _ => "default",
        };
        let body = json!({
            "text": todo.iter().map(|b| b.text.as_str()).collect::<Vec<_>>(),
            "source_lang": "EN",
            "target_lang": "JA",
            "context": context,
            "formality": formality,
        });
        let auth = format!("DeepL-Auth-Key {}", self.key);
        let (status, text) =
            net::post_json(self.host, "/v2/translate", &[("Authorization", auth.as_str())], &body.to_string())?;
        if status != 200 {
            return Err(format!(
                "DeepL がエラーを返しました（{status}）: {}",
                text.chars().take(200).collect::<String>()
            ));
        }
        let v: Value = serde_json::from_str(&text).map_err(|e| format!("DeepL の応答を読めません: {e}"))?;
        let list = v["translations"].as_array().ok_or("DeepL の応答に translations がありません")?;
        for (b, t) in todo.iter().zip(list) {
            if let Some(ja) = t["text"].as_str() {
                on(&[b.id], ja, false);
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

    fn send_screen(run: &mut Running, req: &Request, on: &mut dyn FnMut(&[u32], &str, bool)) -> Result<(), String> {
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
                        Err(format!("claude がエラーを返しました: {}", ev["result"].as_str().unwrap_or("")))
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

    fn translate(&mut self, req: &Request, on: &mut dyn FnMut(&[u32], &str, bool)) -> Result<(), String> {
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
