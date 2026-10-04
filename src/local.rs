//! ローカルの翻訳モデル（llama.cpp の llama-server を裏で動かす。ネットに文を送らない）。
//!
//! | 名前 | モデル | 質 | 速さ（この PC、Vulkan、2026-10-04 実測） |
//! |---|---|---|---|
//! | `local`（速い） | 短い札・コード混じり → Hy-MT2-1.8B Q4（1.1 GB）、文章 → LFM2-350M ENJP Q8（0.4 GB） | 札は DeepL に近い、文章は意味が通る程度 | 札 0.15〜0.5 秒、段落 0.7 秒 |
//! | `local-quality` | Hy-MT2-7B Q4（4.6 GB）、画面の全文を背景に | 調査 B で 86.2（使える率 96%） | 1 画面 8 秒前後 |
//!
//! 振り分けの理由（実測）: LFM2-350M は文章が速くて自然だが、短い札（Save → 救え）とコード混じり
//! （origin/main → オリジン/メイン）に弱い。Hy-MT2-1.8B は札の役割を書き添えると札が正確（Don't Save →
//! 保存しない）だが、段落は 2〜3 秒かかり語の取り違え（attachments → アッターント）がある。
//! 1.8B に画面の文字を背景として渡すと、長い文で背景のほうを訳してしまうので渡さない。
//!
//! 小さいモデルは画面まるごとの JSON を壊すので、1 ブロックずつ頼む（調査 B）。llama-server は複数の依頼を
//! 並べて処理できるので、何本か同時に送る。サーバーはジョブオブジェクトに入れ、kasane が落ちても一緒に終わる。

use std::collections::VecDeque;
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::{mpsc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};

use crate::engine::{Engine, ReqBlock, Request};
use crate::net;

/// 同時に送る依頼の数（llama-server のスロット数と同じ）。
const SLOTS: usize = 4;
/// サーバーの起動を待つ上限。
const START_TIMEOUT: Duration = Duration::from_secs(90);

const HY_SMALL: &str = "Hy-MT2-1.8B-Q4_K_M.gguf";
const HY_LARGE: &str = "Hy-MT2-7B-Q4_K_M.gguf";
const LFM: &str = "lfm2-enjp-q8.gguf";

/// ローカルのエンジンの名前か。
pub fn is_local(name: &str) -> bool {
    matches!(name, "local" | "local-quality")
}

pub struct Local {
    name: &'static str,
    /// 札・コード混じり（local）または全部（local-quality）を訳す Hy-MT2
    hy: Server,
    /// 文章を訳す LFM2（local だけ）
    lfm: Option<Server>,
}

impl Local {
    pub fn new(name: &str) -> Result<Self, String> {
        let (name, files): (&'static str, &[&str]) = match name {
            "local" => ("local", &[HY_SMALL, LFM]),
            "local-quality" => ("local-quality", &[HY_LARGE]),
            other => return Err(format!("知らないエンジンです: {other}")),
        };
        let paths: Vec<String> = files.iter().map(|f| format!("{}\\{f}", models_dir())).collect();
        if let Some(missing) = paths.iter().find(|p| !std::path::Path::new(p).exists()) {
            return Err(format!("モデルがありません: {missing}"));
        }
        println!("ローカルの翻訳モデル（{}）を読み込んでいます…", files.join(" と "));
        let started = Instant::now();
        // 2 つあれば同時に読み込む
        let mut servers: Vec<Result<Server, String>> = std::thread::scope(|s| {
            let handles: Vec<_> = paths.iter().map(|p| s.spawn(move || Server::start(p))).collect();
            handles.into_iter().map(|h| h.join().unwrap_or_else(|_| Err("読み込みの途中で落ちました".into()))).collect()
        });
        let lfm = if servers.len() > 1 { Some(servers.pop().expect("two servers")?) } else { None };
        let hy = servers.pop().expect("one server")?;
        println!("  準備できました（{:.1} 秒）", started.elapsed().as_secs_f64());
        Ok(Self { name, hy, lfm })
    }

    /// 1 ブロックを訳す。
    fn one(&self, req: &Request, b: &ReqBlock) -> Result<String, String> {
        if let Some(lfm) = self.lfm.as_ref().filter(|_| is_prose(b)) {
            return lfm.chat(&json!({
                "messages": [
                    { "role": "system", "content": "Translate to Japanese." },
                    { "role": "user", "content": b.text },
                ],
                "max_tokens": max_tokens(&b.text),
                "temperature": 0.5, "min_p": 0.1, "repeat_penalty": 1.05, "seed": 1,
            }));
        }
        if self.lfm.is_some() {
            // 速いほう: 背景なしで、札の役割だけ書き添える
            let content = format!(
                "Translate the following {} from a Windows app into Japanese. Note that you should only output the \
                 translated result without any additional explanation:\n\n{}",
                role_hint(b.role).trim_start_matches("an ").trim_start_matches("a "),
                b.text
            );
            return self.hy.chat(&hy_body(&content, &b.text));
        }
        // 質のほう: 画面の全文を背景に（どのブロックでも同じ前置きなので、サーバーが使い回せる: 調査 B）
        let all: Vec<&str> = req.blocks.iter().take(40).map(|o| o.text.as_str()).collect();
        let content = format!(
            "[Background Information]\nApp: {}; window title: \"{}\"; kind: {}. Style: {}. Keep product names, file \
             names, code, placeholders and shortcuts unchanged.\nAll text on this screen, in reading order: {}\n\n\
             Please translate the following text into Japanese, taking the provided background information into \
             consideration. Only output the translation.\n\n[Source Text] ({})\n{}",
            req.process,
            req.title,
            req.kind,
            style(req.kind),
            all.join(" | "),
            role_hint(b.role),
            b.text
        );
        let ja = self.hy.chat(&hy_body(&content, &b.text))?;
        if too_long(&ja, &b.text) {
            // 背景まで訳してしまった: 背景なしで頼み直す
            let plain = format!(
                "Translate the following text into Japanese. Note that you should only output the translated \
                 result without any additional explanation:\n\n{}",
                b.text
            );
            return self.hy.chat(&hy_body(&plain, &b.text));
        }
        Ok(ja)
    }
}

/// LFM2 に任せる文章か: 8 語以上の本文で、コードやパスらしい記号を含まない。見出しは含めない
/// （LFM2 は短めの見出しに訳を 2 つ並べて返すことがあった: How to keep your notes in sync across devices）。
fn is_prose(b: &ReqBlock) -> bool {
    matches!(b.role, "text" | "line")
        && b.text.split_whitespace().count() >= 8
        && !b.text.contains(['`', '/', '\\', '_', '<', '>', '{', '}', '='])
}

impl Engine for Local {
    fn name(&self) -> &'static str {
        self.name
    }

    fn translate(&mut self, req: &Request, on: &mut dyn FnMut(&[u32], &str)) -> Result<(), String> {
        let todo: Mutex<VecDeque<&ReqBlock>> = Mutex::new(req.blocks.iter().filter(|b| !b.ctx).collect());
        let total = todo.lock().map(|q| q.len()).unwrap_or(0);
        let (tx, rx) = mpsc::channel::<(u32, Result<String, String>)>();
        let this = &*self;
        let mut first_error = None;
        std::thread::scope(|s| {
            for _ in 0..SLOTS.min(total) {
                let (tx, todo) = (tx.clone(), &todo);
                s.spawn(move || {
                    while let Some(b) = todo.lock().ok().and_then(|mut q| q.pop_front()) {
                        if tx.send((b.id, this.one(req, b))).is_err() {
                            break;
                        }
                    }
                });
            }
            drop(tx);
            // 届いた順に知らせる（待たずに 1 つずつ描ける）
            for (id, result) in rx {
                match result {
                    Ok(ja) => on(&[id], ja.trim()),
                    Err(e) => {
                        first_error.get_or_insert(e);
                    }
                }
            }
        });
        first_error.map_or(Ok(()), Err)
    }
}

fn hy_body(content: &str, text: &str) -> Value {
    // サンプリングは Hy-MT の推奨（調査 B もこれで測った）
    json!({
        "messages": [{ "role": "user", "content": content }],
        "max_tokens": max_tokens(text),
        "temperature": 0.7, "top_p": 0.6, "top_k": 20, "repeat_penalty": 1.05, "seed": 1,
    })
}

/// 訳の長さの上限（トークン）。和文は英文の文字数より短いので、英文の文字数 + 余裕で足りる。
fn max_tokens(text: &str) -> usize {
    (text.chars().count() + 48).min(1500)
}

/// 背景まで訳したような長すぎる答えか。
fn too_long(ja: &str, src: &str) -> bool {
    let (j, s) = (ja.chars().count(), src.chars().count());
    j > 3 * s + 40 || ja.contains("[Source Text]") || ja.contains("[Background")
}

fn role_hint(role: &str) -> &'static str {
    match role {
        "button" => "a button label",
        "menuitem" => "a menu item",
        "tab" => "a tab label",
        "link" => "a link label",
        "checkbox" => "a check box label",
        "radio" => "an option button label",
        "heading" => "a heading",
        "header" => "a table column header",
        "line" => "a line of text read from the screen (may contain recognition errors)",
        _ => "text on screen",
    }
}

fn style(kind: &str) -> &'static str {
    match kind {
        "devtool" => "Microsoft Japanese developer-tool style: labels short with no 。, sentences in polite です・ます",
        "web" => "natural Japanese web style: buttons short, notices in です・ます",
        "game" => "Japanese game localization style: short punchy UI, keep each character's voice",
        "chat" => "casual Japanese chat style (タメ口, short)",
        "document" => "Japanese technical writing, です・ます",
        _ => "Microsoft Japanese UI style: labels short with no 。, sentences in polite です・ます",
    }
}

/// モデルの置き場所（環境変数 KASANE_MODELS があればそこ）。
fn models_dir() -> String {
    std::env::var("KASANE_MODELS")
        .unwrap_or_else(|_| format!("{}\\kasane\\models", std::env::var("LOCALAPPDATA").unwrap_or_default()))
}

/// llama-server の場所（環境変数 KASANE_LLAMA があればそれ）。
fn server_exe() -> String {
    std::env::var("KASANE_LLAMA").unwrap_or_else(|_| {
        format!("{}\\kasane\\llama\\llama-server.exe", std::env::var("LOCALAPPDATA").unwrap_or_default())
    })
}

/// 裏で動かす llama-server。drop で終わらせる。
struct Server {
    child: Child,
    job: HANDLE,
    port: u16,
}

// HANDLE はスレッドをまたいでよい（ジョブを閉じるだけ）
unsafe impl Send for Server {}
unsafe impl Sync for Server {}

impl Server {
    fn start(model: &str) -> Result<Self, String> {
        let exe = server_exe();
        let port = free_port()?;
        let log = std::env::var("LOCALAPPDATA").map(|d| format!("{d}\\kasane\\llama-server.log")).unwrap_or_default();
        let out = std::fs::File::create(&log).map(Stdio::from).unwrap_or_else(|_| Stdio::null());
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let child = Command::new(&exe)
            .args(["-m", model, "--port", &port.to_string(), "--host", "127.0.0.1"])
            .args(["-np", &SLOTS.to_string(), "-c", &(4096 * SLOTS).to_string()])
            // GPU（Vulkan）に全部載せる。載せられなければ CPU で動く
            .args(["--jinja", "-ngl", "99", "--no-webui", "-t", "8"])
            .current_dir(std::path::Path::new(&exe).parent().unwrap_or(std::path::Path::new(".")))
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(out)
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("llama-server を起動できません（{exe}）: {e}"))?;
        let job = unsafe { tie_to_kasane(&child) };
        let mut server = Self { child, job, port };
        let started = Instant::now();
        loop {
            if let Ok((200, body)) = net::get_local(port, "/health") {
                if body.contains("ok") {
                    break;
                }
            }
            if let Ok(Some(status)) = server.child.try_wait() {
                return Err(format!("llama-server が終了しました（{status}）。ログ: {log}"));
            }
            if started.elapsed() > START_TIMEOUT {
                let _ = server.child.kill();
                return Err(format!(
                    "llama-server が {} 秒たっても準備できません。ログ: {log}",
                    START_TIMEOUT.as_secs()
                ));
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        // 1 回訳させて温めておく（最初の依頼だけ遅くならないように）
        let _ = server.chat(&hy_body("Translate the following text into Japanese:\n\nHello", "Hello"));
        Ok(server)
    }

    /// 1 回の会話の答え。
    fn chat(&self, body: &Value) -> Result<String, String> {
        let (status, text) = net::post_local(self.port, "/v1/chat/completions", &body.to_string())?;
        if status != 200 {
            return Err(format!(
                "llama-server がエラーを返しました（{status}）: {}",
                text.chars().take(200).collect::<String>()
            ));
        }
        let v: Value = serde_json::from_str(&text).map_err(|e| format!("llama-server の応答を読めません: {e}"))?;
        v["choices"][0]["message"]["content"]
            .as_str()
            .map(|s| s.trim().to_string())
            .ok_or_else(|| "llama-server の応答に訳がありません".to_string())
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if !self.job.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.job);
            }
        }
    }
}

/// サーバーをジョブオブジェクトに入れる。kasane が終わる（落ちる）とジョブが閉じ、サーバーも終わる。
unsafe fn tie_to_kasane(child: &Child) -> HANDLE {
    let Ok(job) = CreateJobObjectW(None, None) else { return HANDLE::default() };
    let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    let ok = SetInformationJobObject(
        job,
        JobObjectExtendedLimitInformation,
        &info as *const _ as *const std::ffi::c_void,
        std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
    )
    .is_ok()
        && AssignProcessToJobObject(job, HANDLE(child.as_raw_handle())).is_ok();
    if !ok {
        let _ = CloseHandle(job);
        return HANDLE::default();
    }
    job
}

/// 空いているポート（いったん開いて番号だけもらう）。
fn free_port() -> Result<u16, String> {
    let l = std::net::TcpListener::bind("127.0.0.1:0").map_err(|e| format!("ポートを取れません: {e}"))?;
    l.local_addr().map(|a| a.port()).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_runaway_answers() {
        assert!(!too_long("保存しますか?", "Save changes?"));
        assert!(too_long(&"あ".repeat(200), "Save"));
        assert!(too_long("[Source Text] 保存", "Save"));
        assert!(is_local("local") && is_local("local-quality") && !is_local("deepl"));
        let b = |role, text: &str| ReqBlock { id: 1, role, text: text.into(), max: None, ctx: false, ja: None };
        assert!(is_prose(&b("text", "The first sync can take a while if you have many files.")));
        assert!(!is_prose(&b("button", "Save changes to the current document before closing it now")));
        assert!(!is_prose(&b("line", "Your branch is ahead of 'origin/main' by 2 commits today.")));
    }
}
