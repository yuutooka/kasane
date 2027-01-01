//! 判定の記録（docs/architecture-next.md §6）。読み取りの各段が「何を・なぜ」決めたかを、理由の符号つきで残す。
//!
//! - 文の中身は残さない。残すのは指紋（正規化した文のハッシュ）と字数だけ（訳のデータと同じく端末の中だけに置く）
//! - 書き出しは別のスレッド（読み取りのスレッドを止めない）。`%KASANE_HOME%\trace.jsonl` に 1 行 1 件で追記し、
//!   20 MB を超えたら `trace.1.jsonl` に回す（古い 1 本だけ残す）
//! - 最近の 1 万件はメモリにも持つ（あとで「調べる」表示に使う）
//! - 環境変数 KASANE_TRACE=0 で止まる
//!
//! 記録はそのまま、モデルの一次データ（どこで何を読み、どう決めたか）にもなる。

use std::collections::VecDeque;
use std::io::Write;
use std::sync::mpsc::{channel, Sender};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::json;

use crate::geom::Rect;

/// 判定した段（architecture-next §5 の段）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    /// 変化（窓の絵のどこが変わったか: 変わった所の大きさの集計）
    Change,
    /// 動き（変わった訳がどこへ動いたか・動かせなかったか）
    Motion,
    /// 読む（UIA・OCR が何を拾い、何を捨てたか）
    Read,
    /// 融合（前に読んだ物と同じか・動いたか・消えたか）
    Fuse,
    /// 訳す（頼んだ・届いた・差し替えた・失敗した）
    Translate,
    /// 置く・消す・描く（どう割り付けたか、なぜ描かなかったか）
    Place,
    /// 見せる（出す・隠す・ずらす・消す）
    Present,
}

impl Stage {
    pub fn name(self) -> &'static str {
        match self {
            Stage::Change => "change",
            Stage::Motion => "motion",
            Stage::Read => "read",
            Stage::Fuse => "fuse",
            Stage::Translate => "translate",
            Stage::Place => "place",
            Stage::Present => "present",
        }
    }
}

/// 記録 1 件。
#[derive(Clone, Debug)]
pub struct Event {
    /// kasane が動き始めてからのミリ秒
    pub t_ms: u64,
    /// プロセス名（小文字）。窓の題名は入れない
    pub app: String,
    /// 窓の取り込みのフレームの番号（分からなければ 0）
    pub frame: u64,
    pub stage: Stage,
    /// 理由の符号（`fit`、`no_fit`、`cut_by_view` など。英小文字とアンダースコア）
    pub code: &'static str,
    /// 何についての判定か（今はブロックの key か、オーバーレイの訳の番号）
    pub key: u64,
    /// 文の指紋と字数（文そのものは残さない）
    pub fp: u64,
    pub chars: u32,
    /// 窓の枠からの相対の矩形
    pub rect: Option<Rect>,
    /// 数値などの補足（倍率・ずれ・時間）
    pub detail: String,
}

impl Event {
    fn to_json(&self) -> String {
        self.to_value().to_string()
    }

    /// 1 行の JSON（trace.jsonl の行と同じ形。右ダブルクリックの記録 snapshot.rs にも入れる）。
    pub fn to_value(&self) -> serde_json::Value {
        let mut v = json!({
            "t": self.t_ms,
            "app": self.app,
            "f": self.frame,
            "stage": self.stage.name(),
            "code": self.code,
            "key": format!("{:016x}", self.key),
            "fp": format!("{:016x}", self.fp),
            "n": self.chars,
        });
        if let Some(r) = self.rect {
            v["r"] = json!([r.x, r.y, r.w, r.h]);
        }
        if !self.detail.is_empty() {
            v["d"] = json!(self.detail);
        }
        v
    }
}

/// 文の指紋: 英数字だけを小文字にして FNV-1a。同じ文なら同じ値（OCR の空白や記号のゆれには強い）。
pub fn fingerprint(text: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for c in text.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase) {
        let mut buf = [0u8; 4];
        for b in c.encode_utf8(&mut buf).bytes() {
            h ^= b as u64;
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    }
    h
}

/// 書く係への頼み。
enum Job {
    Write(Event),
    /// ここまでの記録を書き出したら知らせる
    Flush(Sender<()>),
}

/// 最近の記録をメモリに持つ件数。
const RECENT: usize = 10_000;
/// これを超えたら古いファイルに回す（バイト）。
const ROTATE_AT: u64 = 20 * 1024 * 1024;

struct Tracer {
    tx: Sender<Job>,
    recent: Mutex<VecDeque<Event>>,
    start: Instant,
}

static TRACER: OnceLock<Option<Tracer>> = OnceLock::new();

fn tracer() -> Option<&'static Tracer> {
    TRACER
        .get_or_init(|| {
            if std::env::var("KASANE_TRACE").is_ok_and(|v| v == "0") {
                return None;
            }
            let (tx, rx) = channel::<Job>();
            let dir = crate::panel::dir();
            std::thread::Builder::new().name("trace".into()).spawn(move || write_loop(rx, dir)).ok()?;
            Some(Tracer { tx, recent: Mutex::new(VecDeque::with_capacity(RECENT)), start: Instant::now() })
        })
        .as_ref()
}

/// 書く係: 届いた記録をファイルに追記する。まとめて書き、1 秒ごとに書き出す。
fn write_loop(rx: std::sync::mpsc::Receiver<Job>, dir: std::path::PathBuf) {
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("trace.jsonl");
    let open = || std::fs::OpenOptions::new().create(true).append(true).open(&path).ok().map(std::io::BufWriter::new);
    let mut file = open();
    let mut written = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    let every = Duration::from_secs(1);
    let mut flushed = Instant::now();
    loop {
        let job = rx.recv_timeout(every);
        // 記録が続いていても、1 秒ごとには書き出す
        if !matches!(job, Ok(Job::Write(_))) || flushed.elapsed() >= every {
            if let Some(f) = file.as_mut() {
                let _ = f.flush();
            }
            flushed = Instant::now();
        }
        match job {
            Ok(Job::Flush(done)) => {
                let _ = done.send(());
            }
            Ok(Job::Write(e)) => {
                let line = e.to_json();
                if let Some(f) = file.as_mut() {
                    let _ = writeln!(f, "{line}");
                    written += line.len() as u64 + 1;
                }
                if written > ROTATE_AT {
                    drop(file.take());
                    let _ = std::fs::rename(&path, dir.join("trace.1.jsonl"));
                    file = open();
                    written = 0;
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
}

/// ここまでの記録を、ファイルに書き終えるまで待つ（プロセスを終える前に呼ぶ。呼ばないと最後の記録を失う）。
pub fn flush() {
    let Some(t) = TRACER.get().and_then(Option::as_ref) else { return };
    let (done, wait) = channel();
    if t.tx.send(Job::Flush(done)).is_ok() {
        let _ = wait.recv_timeout(Duration::from_secs(2));
    }
}

/// 判定を 1 件残す。`text` は指紋と字数にするだけで、残さない。
#[allow(clippy::too_many_arguments)]
pub fn record(
    app: &str,
    frame: u64,
    stage: Stage,
    code: &'static str,
    key: u64,
    text: &str,
    rect: Option<Rect>,
    detail: String,
) {
    // プライベートの間は記録しない（文の指紋と箱だけの記録でも、端末に残さない）
    if crate::panel::private() {
        return;
    }
    let Some(t) = tracer() else { return };
    let e = Event {
        t_ms: t.start.elapsed().as_millis() as u64,
        app: app.to_string(),
        frame,
        stage,
        code,
        key,
        fp: fingerprint(text),
        chars: text.chars().count() as u32,
        rect,
        detail,
    };
    if let Ok(mut r) = t.recent.lock() {
        if r.len() == RECENT {
            r.pop_front();
        }
        r.push_back(e.clone());
    }
    let _ = t.tx.send(Job::Write(e));
}

/// 記録の時計（kasane が動き始めてからのミリ秒。記録の `t` と同じ）。記録を止めていれば 0。
pub fn now_ms() -> u64 {
    tracer().map_or(0, |t| t.start.elapsed().as_millis() as u64)
}

/// 最近の記録（新しいものが後ろ）。右ダブルクリックの記録（snapshot.rs）と「調べる」表示（architecture-next §6）で使う。
pub fn recent(n: usize) -> Vec<Event> {
    tracer()
        .and_then(|t| t.recent.lock().ok().map(|r| r.iter().rev().take(n).rev().cloned().collect()))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprint_ignores_case_spaces_and_marks() {
        assert_eq!(fingerprint("Save changes?"), fingerprint("save  changes"));
        assert_ne!(fingerprint("Save changes"), fingerprint("Save change"));
    }

    #[test]
    fn events_keep_only_the_fingerprint() {
        let e = Event {
            t_ms: 12,
            app: "notepad.exe".into(),
            frame: 3,
            stage: Stage::Place,
            code: "no_fit",
            key: 0xabc,
            fp: fingerprint("Secret text"),
            chars: 11,
            rect: Some(Rect { x: 1, y: 2, w: 3, h: 4 }),
            detail: "s=0.70".into(),
        };
        let line = e.to_json();
        assert!(!line.contains("Secret"));
        let v: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(v["stage"], "place");
        assert_eq!(v["code"], "no_fit");
        assert_eq!(v["r"], json!([1, 2, 3, 4]));
        assert_eq!(v["n"], 11);
    }

    #[test]
    fn a_flush_writes_out_everything_recorded_so_far() {
        // 再生の終わりなど、すぐ終わるプロセスは、書き出しを待たないと最後の記録を失う
        let dir = std::env::temp_dir().join(format!("kasane-trace-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (tx, rx) = channel();
        let to = dir.clone();
        std::thread::spawn(move || write_loop(rx, to));
        let e = Event {
            t_ms: 1,
            app: "a.exe".into(),
            frame: 1,
            stage: Stage::Read,
            code: "new",
            key: 1,
            fp: 1,
            chars: 1,
            rect: None,
            detail: String::new(),
        };
        for _ in 0..3 {
            tx.send(Job::Write(e.clone())).unwrap();
        }
        let (done, wait) = channel();
        tx.send(Job::Flush(done)).unwrap();
        assert!(wait.recv_timeout(Duration::from_millis(500)).is_ok(), "書き出したと知らせない");
        let lines = std::fs::read_to_string(dir.join("trace.jsonl")).unwrap().lines().count();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(lines, 3);
    }
}
