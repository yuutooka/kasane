//! 読み取り → 翻訳 → 描画 → オーバーレイ、をつなぐ。
//!
//! - 翻訳のスレッド（`Translator`、アプリに 1 つ）: エンジンを持ち、依頼を順に処理する。
//! - 読み取りのスレッド（窓ごと）: UIA で文字を読み、翻訳メモリを引き、無い分を翻訳に頼む。
//!   訳がそろったブロックは、画面の画素を取って元の文字を消し、和文を詰めて描き、画素をオーバーレイへ送る。
//!   オーバーレイのスレッドは貼るだけ（相手のアプリと入力キューがつながっているので軽く保つ）。

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{GetAncestor, GetForegroundWindow, IsIconic, IsWindow, GA_ROOT};

use crate::capture;
use crate::change;
use crate::engine::{self, ReqBlock, Request};
use crate::geom::{self, clip, iou, relative, Rect};
use crate::learn;
use crate::look::ground;
use crate::map::{near, same_size, ContainerChange, ContainerId, Map, PieceId, Placement, Waiting, ROOT};
use crate::observe::Observation;
use crate::ocr::{self, Ocr};
use crate::overlay::{Cmd, Feeder};
use crate::paint::{self, em_px, width_budget, Miss, Paint, Rendered};
use crate::picker;
use crate::tl::jastyle;
use crate::tm::Tm;
use crate::trace::{self, Stage};
use crate::uia::{LineHint, UiaBlock};
use crate::wgc::WindowCapture;

/// 読み直す間隔。
const SCAN_INTERVAL: Duration = Duration::from_millis(500);
/// 翻訳に失敗したら、しばらく頼まない。
const BACKOFF: Duration = Duration::from_secs(5);
/// 依頼に添える、訳し済みの文脈の数の上限。
const MAX_CONTEXT: usize = 40;
/// 文書の見えている所のすぐ下の段落を先に訳すとき、1 回の依頼に足す数と字数の上限
const MAX_PREFETCH_BLOCKS: usize = 8;
const MAX_PREFETCH_CHARS: usize = 8_000;
/// 描いたあと（や、窓が戻ってきた・動いたあと）、背景を確かめ直す長さ。窓が現れる途中のアニメーションで
/// 下の窓が透けた画素を読んでしまうことがあるので、変わっていたら描き直す。
const VERIFY_FOR: Duration = Duration::from_secs(3);
/// 背景の画素がこれだけ変わっていたら描き直す。
const VERIFY_DIFF: f32 = 0.03;
/// 出している訳の下の画素を見張る間隔（変わったらすぐ隠す: スクロールで訳がずれて残らないように）。取り込みの絵は
/// 50 ms ごとまで届くので、届いてから見るまでの遅れを縮めるために、その半分で見る
const WATCH_INTERVAL: Duration = Duration::from_millis(25);
/// 画面の動きが止まってから、隠した訳を置き直すまでの時間。
const SETTLE: Duration = Duration::from_millis(200);
const HOLD_INK: f32 = 0.3;
const HOLD_GAIN: f32 = 0.4;
const HOLD_FOR: Duration = Duration::from_millis(400);
/// 訳を動かしてからこの間は、OCR で読めなくても読み落としに数えない（動いている途中の絵は OCR が読めない）
const MOTION_GRACE: Duration = Duration::from_millis(700);

/// `MOTION_GRACE`（開発用: 環境変数 `KASANE_MOTION_GRACE_MS` で変えられる。0 で前の数え方）
fn motion_grace() -> Duration {
    static GRACE: std::sync::OnceLock<Duration> = std::sync::OnceLock::new();
    *GRACE.get_or_init(|| {
        std::env::var("KASANE_MOTION_GRACE_MS")
            .ok()
            .and_then(|v| v.parse().ok())
            .map(Duration::from_millis)
            .unwrap_or(MOTION_GRACE)
    })
}
/// 全力の設定（lag.rs）のときの間隔: 見張り・読み直し・落ち着いたとみなす時間・OCR の間隔
const WATCH_FAST: Duration = Duration::from_millis(4);
const SCAN_FAST: Duration = Duration::from_millis(120);
const SETTLE_FAST: Duration = Duration::from_millis(100);
const OCR_EVERY_FAST: Duration = Duration::from_millis(300);
const OCR_AGAIN_FAST: Duration = Duration::from_millis(150);
const UIA_SLOW: Duration = Duration::from_millis(150);
const UIA_REST: Duration = Duration::from_secs(30);

/// 早めに読む（`EARLY_GAP`。開発用: 環境変数 `KASANE_EARLY=0` で切って比べられる）
fn early_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("KASANE_EARLY").map_or(true, |v| v != "0"))
}

fn settle() -> Duration {
    crate::lag::pick(SETTLE, SETTLE_FAST)
}
/// 元の字の画素のうち、これだけ色が変わっていたら字が変わった（間の地が揺れても、字の画素はほとんど変わらない）
const INK_DIFF: f32 = 0.05;
/// 字の画素のほか（間と周りの地）がこれだけ変わっていたら、字は同じでも描き直す（色の差 24 を超えた画素の割合）
const GROUND_DIFF: f32 = 0.10;
/// 描いたときは地だった文字の箱の画素が、字の向きにこれだけ地から離れたら、字が増えた・濃くなった画素と数える
const INK_GAIN: i32 = 48;
/// 字が増えた・濃くなった画素がこれだけ（字の画素の数に対する割合）あれば、字が変わった。光る・脈打つ字の縁で
/// 隠したり描き直したりしないよう、失った字の画素（`INK_DIFF`）より高くする
const INK_GAIN_DIFF: f32 = 0.2;
/// 地の色の平均がこれだけ動いたら、どの画素も少ししか変わっていなくても、地は変わった（場面が全体に明るく・暗く
/// なった: 柔らかい縁の地は、周りとの差が 10 段階でも見える。ゲームで、3 つの HUD の札のうち 1 つだけが地を
/// 作り直し、残り 2 つが暗いまま残った）
const GROUND_SHIFT: f32 = 8.0;
/// 地だけが変わったとき、すぐの地を作り直す間の下限（見張りの間隔くらい。§17.2）
const QUICK_EVERY: Duration = Duration::from_millis(40);
/// 1 回の見張りで、すぐの地を作り直す訳の数の上限（1 つ 1 ms ほど）
const GROUND_REDRAWS: usize = 6;
/// すぐの地にしてから、地がこれだけ変わらなければ、じっくりの地（今の消す処理）にする
const CAREFUL_AFTER: Duration = Duration::from_millis(400);
/// じっくりの地へなじませる長さ
const CAREFUL_FADE: Duration = Duration::from_millis(250);
/// 字の画素がこれより少ない訳は、文字の箱の中の全部の画素で比べる
const MIN_INK_PX: usize = 24;
/// 窓全体が止まらない窓（ゲーム）でも、この間（と前の OCR にかかった時間の 8 倍の長い方）ごとに OCR で読み直す
const OCR_EVERY: Duration = Duration::from_millis(1500);
/// 出きったと分からない OCR の文があれば、この間（と前の OCR の 3 倍の長い方）で読み直して確かめる
const OCR_AGAIN: Duration = Duration::from_millis(600);
/// 字が出た・書き換わった所（升）が `settle()` のあいだ止まったら、読み直しの間（`OCR_EVERY`）を待たずに OCR で読む
/// （窓全体が落ち着くのは待たない: 行が 0.6 秒おきに出る場面では、窓全体は落ち着かず、出てから訳すまで 1.4 秒かかった）。
/// 続けて早めに読む間の下限（と前の OCR の 2 倍の長い方）。読んでも新しい文が無ければ、間を倍にしていく（点滅する
/// カーソル・回る数字の所で読み続けない。`OCR_EVERY` まで）。変わり続ける所（動く背景・点滅）は止まらないので数えない
const EARLY_GAP: Duration = Duration::from_millis(150);
const EARLY_GAP_FAST: Duration = Duration::from_millis(60);
const EARLY_QUIET: Duration = Duration::from_millis(50);
/// OCR で読んでから、辺りがこれだけ変わらなければ、読んだ文は出きっていた（字が少しずつ出る途中なら、次の字が出る）
const CONFIRM: Duration = Duration::from_millis(80);

/// `EARLY_QUIET`（開発用: 環境変数 `KASANE_QUIET_MS` で変えられる。200 で前の待ち方）
fn early_quiet() -> Duration {
    static Q: std::sync::OnceLock<Duration> = std::sync::OnceLock::new();
    *Q.get_or_init(|| {
        std::env::var("KASANE_QUIET_MS")
            .ok()
            .and_then(|v| v.parse().ok())
            .map(Duration::from_millis)
            .unwrap_or(EARLY_QUIET)
    })
}

/// `CONFIRM`（開発用: 環境変数 `KASANE_CONFIRM_MS` で変えられる。200 で前の確かめ方）
fn confirm() -> Duration {
    static C: std::sync::OnceLock<Duration> = std::sync::OnceLock::new();
    *C.get_or_init(|| {
        std::env::var("KASANE_CONFIRM_MS")
            .ok()
            .and_then(|v| v.parse().ok())
            .map(Duration::from_millis)
            .unwrap_or(CONFIRM)
    })
}
/// K2 が見つけて OCR が読み落とした英語の行を、切り出して OCR で読み直す数の上限（1 回の OCR ごと。1 行 10〜30 ms）
const K2_MAX_REREADS: usize = 12;
/// 同じく、R1 で読む数の上限（1 行 1〜3 ms。合成のタイルでは、読み落としが 1 回 12 行を超えることがよくあった）
const K2_MAX_R1: usize = 32;
/// 読み直すとき、切り出しをこの x 高さ（px）まで大きくする
const K2_REREAD_X_HEIGHT: f32 = 14.0;

/// 読み取りのスレッドへの知らせ。
pub enum ReaderMsg {
    Stop,
    /// やり直し: 出している訳を全部消して読み直し、諦めた文もやり直す
    Refresh,
    /// 表示の設定（文字の大きさ・吹き出し）が変わった: 出している訳をその場で描き直す（消さない）
    Restyle,
    Entry {
        gen: u64,
        ids: Vec<u32>,
        ja: String,
        /// 下訳（あとで確定の訳に差し替わる）
        draft: bool,
    },
    Done {
        gen: u64,
        error: Option<String>,
    },
    /// 開発用（`kasane probe --ground`）: 出している訳の地の形を返す
    DumpGround(Sender<Vec<GroundShot>>),
}

/// 出している訳 1 つの地の形（開発用）: 画面の座標の範囲と、その中の不透明度（0〜255、w x h）と、消した元の字の
/// マスク（1 = 字、w x h）
pub struct GroundShot {
    pub rect: Rect,
    pub w: usize,
    pub h: usize,
    pub alpha: Vec<u8>,
    pub mask: Vec<u8>,
    /// 描いた地（BGRA、premultiplied、w x h。無ければ空）
    pub ground: Vec<u8>,
    /// 地のうち、元の画面を写したのでなく作り出した画素（1 = 作った。w x h）: 元の字の所を埋めた画素。最初に描いた
    /// とき・じっくりの地はマスクそのもの、すぐの地はマスクを 2 px 広げた所（ground.rs）。ほかは元の画面の写し
    pub generated: Vec<u8>,
}

/// 先読みで見ている、動いている物（入れ物ごと・訳ごと）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Moving {
    Container(ContainerId),
    Key(u64),
}

/// 翻訳を待っていると知らせる線を出すまでの時間（すぐ訳が来るなら出さない）
const PENDING_AFTER: Duration = Duration::from_millis(400);
/// 待ちの線のオーバーレイでの番号（訳の番号と重ならないよう最上位のビットを立てる）
const PENDING_BIT: u64 = 1 << 63;

struct Job {
    req: Request,
    gen: u64,
    reply: Sender<ReaderMsg>,
}

/// 翻訳のスレッドへの口。エンジンは動かしたまま差し替えられる（操作パネルで切り替えたとき）。
#[derive(Clone)]
pub struct Translator {
    inner: Arc<Mutex<EngineHandle>>,
}

/// 動いているエンジン 1 つ（翻訳のスレッドへの送り口と名前）。送り口を捨てるとスレッドは終わる。
pub struct EngineHandle {
    tx: Sender<Job>,
    engine: &'static str,
}

impl EngineHandle {
    pub fn engine(&self) -> &'static str {
        self.engine
    }
}

impl Translator {
    /// エンジンを作って翻訳のスレッドを立てる。作れなければ理由を返す。
    pub fn start(name: &str) -> Result<Self, String> {
        Ok(Self { inner: Arc::new(Mutex::new(Self::spawn(name)?)) })
    }

    /// エンジンを作って翻訳のスレッドを立てる（準備ができるまで待つ。ローカルのモデルは数秒かかる）。
    pub fn spawn(name: &str) -> Result<EngineHandle, String> {
        let (tx, rx) = mpsc::channel::<Job>();
        let (ready_tx, ready_rx) = mpsc::channel();
        let name = name.to_string();
        std::thread::Builder::new()
            .name("kasane-translator".into())
            .spawn(move || {
                let mut engine = match engine::create(&name) {
                    Ok(e) => {
                        let _ = ready_tx.send(Ok(e.name()));
                        e
                    }
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                        return;
                    }
                };
                while let Ok(job) = rx.recv() {
                    let (gen, reply) = (job.gen, job.reply.clone());
                    let result = engine.translate(&job.req, &mut |ids, ja, draft| {
                        let _ = reply.send(ReaderMsg::Entry { gen, ids: ids.to_vec(), ja: ja.to_string(), draft });
                    });
                    let _ = reply.send(ReaderMsg::Done { gen, error: result.err() });
                }
            })
            .map_err(|e| e.to_string())?;
        let engine = ready_rx.recv().map_err(|_| "翻訳のスレッドが起動しませんでした".to_string())??;
        Ok(EngineHandle { tx, engine })
    }

    /// エンジンを差し替える。前のエンジンは、受けている依頼を終えてから止まる。
    pub fn replace(&self, handle: EngineHandle) {
        if let Ok(mut inner) = self.inner.lock() {
            *inner = handle;
        }
    }

    /// いまのエンジンの名前。
    pub fn engine(&self) -> &'static str {
        self.inner.lock().map(|i| i.engine).unwrap_or("?")
    }

    fn submit(&self, job: Job) -> bool {
        self.inner.lock().is_ok_and(|i| i.tx.send(job).is_ok())
    }
}

struct ReaderHandle {
    tx: Sender<ReaderMsg>,
    join: Option<JoinHandle<()>>,
}

/// OCR・K2・R1 で読む 1 枚（読み取りのスレッドから、読む係のスレッドへ）。
struct OcrJob {
    px: Vec<u8>,
    area: Rect,
    k2: bool,
}

/// 読んだ結果（絵は返してもらう: 行をつなぐときに使う）。
struct OcrDone {
    px: Vec<u8>,
    lines: std::result::Result<Vec<ocr::Line>, String>,
    k2: Option<K2Read>,
    ocr_ms: f64,
    total_ms: f64,
}

/// OCR・K2・R1 を読む係（別のスレッド）。前は読み取りのスレッドで読んでいたので、1 回 0.2〜0.5 秒、見張り（訳を
/// 字に付けていく）が止まり、ゲームを操作している間は 15 秒のうち 10〜13 秒止まっていた（7 Days、1920x1080）。
/// 頼んだら待たずに戻り、届いたら使う。読んでいる間は次を頼まない。
struct OcrWorker {
    tx: Sender<OcrJob>,
    rx: Receiver<OcrDone>,
    busy: bool,
    done: Option<OcrDone>,
}

impl OcrWorker {
    /// 読む係を始める（OCR のエンジンはそのスレッドで作る）。英語の OCR が使えなければ None。
    fn start() -> Option<Self> {
        let (tx, jobs) = std::sync::mpsc::channel::<OcrJob>();
        let (out, rx) = std::sync::mpsc::channel::<OcrDone>();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<std::result::Result<String, String>>();
        std::thread::Builder::new()
            .name("kasane-ocr".into())
            .spawn(move || {
                let _ = unsafe {
                    windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED)
                };
                let engine = match Ocr::new() {
                    Ok(e) => {
                        let _ = ready_tx.send(Ok(e.language.clone()));
                        e
                    }
                    Err(e) => {
                        let _ = ready_tx.send(Err(e.to_string()));
                        return;
                    }
                };
                while let Ok(job) = jobs.recv() {
                    let started = Instant::now();
                    let lines = engine.read(&job.px, job.area.w as u32, job.area.h as u32).map_err(|e| e.to_string());
                    let ocr_ms = started.elapsed().as_secs_f64() * 1000.0;
                    let k2 = match (&lines, job.k2) {
                        (Ok(l), true) => {
                            crate::k2::start();
                            k2_reread(&engine, &job.px, job.area, l)
                        }
                        _ => None,
                    };
                    let total_ms = started.elapsed().as_secs_f64() * 1000.0;
                    if out.send(OcrDone { px: job.px, lines, k2, ocr_ms, total_ms }).is_err() {
                        break;
                    }
                }
            })
            .ok()?;
        match ready_rx.recv() {
            Ok(Ok(language)) => {
                if std::env::var_os("KASANE_DEBUG").is_some() {
                    eprintln!("  （OCR の言語: {language}）");
                }
                Some(Self { tx, rx, busy: false, done: None })
            }
            Ok(Err(e)) => {
                eprintln!("OCR を使えません: {e}");
                None
            }
            Err(_) => None,
        }
    }

    /// 読むように頼む（読んでいる途中なら頼まずに false）。
    fn request(&mut self, job: OcrJob) -> bool {
        if self.busy || self.done.is_some() || self.tx.send(job).is_err() {
            return false;
        }
        self.busy = true;
        true
    }

    /// 結果が届いているか（届いていれば受け取っておく）。
    fn ready(&mut self) -> bool {
        if self.done.is_none() {
            if let Ok(d) = self.rx.try_recv() {
                self.done = Some(d);
                self.busy = false;
            }
        }
        self.done.is_some()
    }

    fn take(&mut self) -> Option<OcrDone> {
        self.ready();
        self.done.take()
    }
}

/// 読む係に頼んだ 1 枚の、読み取りのスレッドで覚えておく分。
struct OcrPending {
    thumb: Thumb,
    area: Rect,
    frame: Rect,
    stable: bool,
    early: bool,
    started: Instant,
    /// 頼んだときの、訳を動かした回数（読んでいる間に動かしたら、読んだ位置は古い）
    epoch: u64,
}

/// 窓ごとの読み取りのスレッドの一覧（メインのスレッドが持つ）。
pub struct Readers {
    live: HashMap<isize, ReaderHandle>,
    translator: Translator,
    tm: Arc<Mutex<Tm>>,
}

impl Readers {
    pub fn new(translator: Translator, tm: Arc<Mutex<Tm>>) -> Self {
        Self { live: HashMap::new(), translator, tm }
    }

    pub fn start(&mut self, target: HWND, feeder: Feeder) {
        let key = target.0 as isize;
        self.stop(key);
        let (tx, rx) = mpsc::channel();
        let (translator, tm, reply) = (self.translator.clone(), self.tm.clone(), tx.clone());
        let join = std::thread::Builder::new()
            .name("kasane-reader".into())
            .spawn(move || match Reader::new(key, feeder, translator, tm, reply) {
                Ok(mut r) => r.run(rx),
                Err(e) => eprintln!("読み取りを始められません: {e}"),
            })
            .expect("failed to spawn the reader thread");
        self.live.insert(key, ReaderHandle { tx, join: Some(join) });
    }

    /// やり直し（Ctrl+Alt+R）。
    pub fn refresh(&self, target: isize) {
        if let Some(h) = self.live.get(&target) {
            let _ = h.tx.send(ReaderMsg::Refresh);
        }
    }

    /// 表示の設定が変わったので、すべての窓で訳を描き直す。
    pub fn restyle_all(&self) {
        for h in self.live.values() {
            let _ = h.tx.send(ReaderMsg::Restyle);
        }
    }

    /// 動いている読み取りの対象。
    pub fn targets(&self) -> Vec<isize> {
        self.live.keys().copied().collect()
    }

    /// 開発用（`kasane probe --ground`）: 窓 `target` に出している訳の地の形（隠している訳・吹き出しは除く）。
    pub fn dump_ground(&self, target: isize) -> Option<Vec<GroundShot>> {
        let (tx, rx) = std::sync::mpsc::channel();
        self.live.get(&target)?.tx.send(ReaderMsg::DumpGround(tx)).ok()?;
        rx.recv_timeout(Duration::from_secs(2)).ok()
    }

    pub fn stop(&mut self, target: isize) {
        if let Some(mut h) = self.live.remove(&target) {
            let _ = h.tx.send(ReaderMsg::Stop);
            if let Some(j) = h.join.take() {
                let _ = j.join();
            }
        }
    }
}

impl Drop for Readers {
    fn drop(&mut self) {
        let keys: Vec<isize> = self.live.keys().copied().collect();
        for k in keys {
            self.stop(k);
        }
    }
}

/// 窓の種類（翻訳の文体と和文の書体の選び方が変わる）。
pub fn kind_of(process: &str) -> &'static str {
    let p = process.to_ascii_lowercase();
    let p = p.trim_end_matches(".exe");
    match p {
        "msedge" | "chrome" | "firefox" | "arc" | "brave" | "opera" | "vivaldi" => "web",
        "code" | "devenv" | "windowsterminal" | "wt" | "idea64" | "pycharm64" | "rider64" | "godot" => "devtool",
        "discord" | "slack" | "ms-teams" | "teams" | "telegram" | "line" => "chat",
        "winword" | "notepad" | "acrord32" | "sumatrapdf" | "obsidian" => "document",
        _ => "desktop",
    }
}

struct Reader {
    t: HWND,
    feeder: Feeder,
    translator: Translator,
    tm: Arc<Mutex<Tm>>,
    reply: Sender<ReaderMsg>,
    /// UIA を読む係（別のスレッド。待たない）
    uia: crate::uia::Worker,
    paint: Paint,
    /// 窓の取り込み（使えなければ BitBlt で画面から読む）
    wgc: Option<WindowCapture>,
    /// OCR（英語が入っていなければ無し）
    /// OCR・K2・R1 を読む係（別のスレッド）
    ocr: Option<OcrWorker>,
    /// 読む係に頼んで、まだ結果を使っていない 1 枚
    ocr_job: Option<OcrPending>,
    /// 訳を動かした回数（動きの段がずらすたびに増やす。読む係の結果が古いかを見る）
    motion_epoch: u64,
    /// W1 を本物の画面で学び直す材料（設定 `w1_collect`。w1data.rs）
    w1data: crate::w1data::Collector,
    /// この見張りの回の、訳ごとの判定（そのまま以外。W1 の材料）
    w1_labels: Vec<(u64, crate::w1data::Label)>,
    /// この見張りの回に材料を貯めるなら: 窓の絵の大きさ・窓の枠から見た窓の絵の左上・見えている訳（そのまま）
    w1_geom: Option<((usize, usize), (i32, i32), Vec<crate::w1data::Outcome>)>,
    /// 読む係に頼んでから、窓の中身がそろって動いた量（px）。そろわずに動いたら None（読んだ位置を直せない）。
    /// 2 px 以内の細かい動き（小さな動きを追う設定）は数えない
    drift: Option<(i32, i32)>,
    /// 前の回の絵（間引いた灰色）と、最後に OCR した絵
    prev_thumb: Option<Thumb>,
    ocr_thumb: Option<Thumb>,
    process: String,
    app: String,
    kind: &'static str,
    frame: Rect,
    scale: f32,
    /// 地図: 読めた欠片・訳す単位の状態・出している訳・OCR で読んだブロック（map.rs）
    map: Map,
    /// オーバーレイでの訳の番号
    next_id: u64,
    /// 翻訳中の依頼（番号と、依頼の id → (役割, 原文)）
    inflight: Option<(u64, IdMap)>,
    gen: u64,
    backoff_until: Option<Instant>,
    /// 前の回、窓が最小化・別の仮想デスクトップで見えていなかったか
    was_hidden: bool,
    /// 見張りで最後に見た絵（間引いた灰色）と、最後に絵が動いた時刻
    watch_thumb: Option<Thumb>,
    /// 見張りが最後に見たフレームの番号（読み直しが先に取り出したフレームも見る）
    watched: u64,
    /// 見張りが見ている絵を撮った時刻（100 ns 単位。訳をずらす指示が、撮ってからどれだけ後に出たかを測る）
    frame_time: i64,
    /// 先読み: 動いている入れ物・訳と、最後に動いた絵の時刻・動いた間（100 ns）。この回にずらした物。新しい絵を見た回か
    moving: HashMap<Moving, (i64, i64)>,
    moved_now: Vec<Moving>,
    pass_frame: bool,
    /// 独立追従の全探索を、同じ先頭のラベルにばかり割り当てないための回転番号。
    follow_turn: usize,
    changed_at: Option<Instant>,
    /// 変わった所の大きさの集計（change.rs。一定時間ごとに記録へ）
    changes: change::Stats,
    /// 升ごとの変わりそう度（§25。今は記録だけ）
    cells: change::CellMap,
    /// 升ごとの動きの強さと、字の升の動き（§26 A。今は記録だけ）
    motion_map: change::MotionMap,
    /// §26 B: 見る係 W1 の記録（開発用の記録 `judge` が入のときだけ）
    w1: change::W1Feed,
    /// 遅れの記録（lag.rs）
    lag: crate::lag::Lag,
    /// UIA を休ませている間: 休み終える時刻と、休み始めたときの窓の題名・大きさ（変わったら古い）
    uia_rest: Option<(Instant, (String, i32, i32))>,
    /// 最後に OCR で読んだ回に、K2 が字を見た所（画面の座標、点数 ≥ `K2_SUPPORT_SCORE`、どの書きでも）。K2 を使えなかった
    /// 回は None
    k2_text: Option<Vec<Rect>>,
    /// 開発用の審判が最後に見た時刻・画面を残した時刻（judge.rs）
    judged_at: Instant,
    judge_saved_at: Option<Instant>,
    /// 学習の組を貯める時を決める（learn.rs）
    sampler: learn::Sampler,
    /// 最後に OCR で読んだ範囲（画面の座標。学習の組の「見た範囲」）
    ocr_area: Option<Rect>,
    /// いま見えている文字の矩形（訳すもの・訳さないもの）。消す範囲を隣の文字にかからないように詰める
    obstacles: Vec<Rect>,
    /// 動きの段が訳をずらしてから、まだ OCR で読み直していない（OCR のブロックの位置が古い。使わない）
    ocr_stale: bool,
    /// 最後に OCR したときから窓の絵が変わった（位置は当たっているかもしれない。描く前に辺りで確かめる）
    ocr_changed: bool,
    /// 最後に OCR した時刻・かかった時間（ms）
    ocr_at: Option<Instant>,
    ocr_ms: f64,
    /// 窓の絵の升ごとの、最後に変わった時刻（ブロックごとに止まったかを見る）
    calm: Calm,
    /// 見張りが見つけた、地だけが変わった訳（番号）。見張りのあとで描き直す
    ground_due: Vec<u64>,
    /// 地だけが変わって、すぐの地・じっくりの地を作り直した数（変わった所の集計と一緒に記録へ）
    ground_redraws: u32,
    careful_grounds: u32,
    /// 記録に残した OCR の読みのゆれ（訳の番号と読みの指紋。同じゆれを繰り返し残さない）
    misreads: HashSet<u64>,
    /// 字が出た・書き換わった所が落ち着いたので、次の読み直しで OCR の間を待たずに読む（`EARLY_GAP`）
    early: bool,
    /// 最後に早めに読もうとした時刻と、続けて新しい文が無かった回数（早めに読む間を倍にしていく）
    early_at: Option<Instant>,
    early_misses: u32,
    /// OCR で読んだ文が出きっていたかを確かめる時刻（読んでから `CONFIRM`。読み直しを待たずに確かめる）
    confirm_at: Option<Instant>,
}

impl Reader {
    fn new(
        target: isize,
        feeder: Feeder,
        translator: Translator,
        tm: Arc<Mutex<Tm>>,
        reply: Sender<ReaderMsg>,
    ) -> Result<Self, String> {
        let t = HWND(target as *mut _);
        let uia = crate::uia::Worker::start()?;
        let paint = Paint::new()?;
        let wgc = match WindowCapture::new(t) {
            Ok(c) => Some(c),
            Err(e) => {
                eprintln!("窓の取り込みを使えません（画面から読みます）: {e}");
                None
            }
        };
        let ocr = OcrWorker::start();
        let process = picker::process_name(t);
        Ok(Self {
            t,
            feeder,
            translator,
            tm,
            reply,
            uia,
            paint,
            wgc,
            ocr,
            ocr_job: None,
            motion_epoch: 0,
            drift: Some((0, 0)),
            w1data: crate::w1data::Collector::new(),
            w1_labels: Vec::new(),
            w1_geom: None,
            prev_thumb: None,
            ocr_thumb: None,
            app: process.to_lowercase(),
            kind: kind_of(&process),
            process,
            frame: Rect::default(),
            scale: 1.0,
            map: Map::new(),
            next_id: 1,
            inflight: None,
            gen: 0,
            backoff_until: None,
            was_hidden: false,
            watch_thumb: None,
            watched: 0,
            frame_time: 0,
            moving: HashMap::new(),
            moved_now: Vec::new(),
            pass_frame: false,
            follow_turn: 0,
            changed_at: None,
            changes: change::Stats::new(),
            cells: change::CellMap::new(CELL),
            motion_map: change::MotionMap::new(),
            w1: change::W1Feed::new(),
            lag: crate::lag::Lag::new(),
            uia_rest: None,
            k2_text: None,
            judged_at: Instant::now(),
            judge_saved_at: None,
            sampler: learn::Sampler::new(),
            ocr_area: None,
            obstacles: Vec::new(),
            ocr_stale: false,
            ocr_changed: false,
            ocr_at: None,
            ocr_ms: 0.0,
            calm: Calm::new(),
            ground_due: Vec::new(),
            ground_redraws: 0,
            careful_grounds: 0,
            misreads: HashSet::new(),
            early: false,
            early_at: None,
            early_misses: 0,
            confirm_at: None,
        })
    }

    /// いまの窓の取り込みのフレームの番号（判定の記録に付ける。取り込みが無ければ 0）。
    fn frame_no(&self) -> u64 {
        self.wgc.as_ref().and_then(|c| c.last()).map_or(0, |f| f.id)
    }

    /// 欠片が入っている入れ物（見つからなければ窓そのもの）。
    fn container_of(&self, piece: PieceId) -> ContainerId {
        self.map.pieces.iter().find(|p| p.id == piece).map_or(ROOT, |p| p.container)
    }

    /// 判定を記録に残す（trace.rs。文は指紋と字数だけ）。`rect` は窓の枠からの相対。
    fn record(&self, stage: Stage, code: &'static str, key: u64, text: &str, rect: Option<Rect>, detail: String) {
        trace::record(&self.app, self.frame_no(), stage, code, key, text, rect, detail);
    }

    /// 描かなかった理由を記録に残す。同じブロックの同じ理由は、理由が変わるまで 1 回だけ（読み直しのたびに
    /// 「表示域の端で切れている」などを繰り返さない）。`b` の矩形は画面の座標。
    fn miss(&mut self, key: PieceId, code: &'static str, b: &UiaBlock, detail: String) {
        if self.map.unit(key).last_miss.replace(code) != Some(code) {
            self.record(Stage::Place, code, key, &b.text, Some(relative(b.bounds(), self.frame)), detail);
        }
    }

    fn run(&mut self, rx: Receiver<ReaderMsg>) {
        let mut next = Instant::now();
        loop {
            let wake = next.min(Instant::now() + crate::lag::pick(WATCH_INTERVAL, WATCH_FAST));
            match rx.recv_timeout(wake.saturating_duration_since(Instant::now())) {
                Ok(ReaderMsg::Stop) | Err(RecvTimeoutError::Disconnected) => break,
                Ok(ReaderMsg::Refresh) => {
                    self.refresh();
                    if !self.scan() {
                        break;
                    }
                    next = Instant::now() + crate::lag::pick(SCAN_INTERVAL, SCAN_FAST);
                }
                Ok(ReaderMsg::Restyle) => {
                    self.restyle();
                    if !self.scan() {
                        break;
                    }
                    next = Instant::now() + crate::lag::pick(SCAN_INTERVAL, SCAN_FAST);
                }
                Ok(ReaderMsg::Entry { gen, ids, ja, draft }) => self.on_entry(gen, &ids, &ja, draft),
                Ok(ReaderMsg::Done { gen, error }) => self.on_done(gen, error),
                Ok(ReaderMsg::DumpGround(tx)) => {
                    let frame = self.frame;
                    let shots = self
                        .map
                        .placements
                        .iter()
                        .filter(|s| !s.paused && !s.note)
                        .filter_map(|s| {
                            let r = s.recipe.as_ref()?;
                            let rect = abs_of(s.region, frame);
                            (r.w == rect.w as usize && r.h == rect.h as usize).then(|| GroundShot {
                                rect,
                                w: r.w,
                                h: r.h,
                                alpha: r.shape.clone(),
                                mask: r.mask.clone(),
                                ground: s.ground.clone(),
                                // すぐの地を出している間（じっくりの地を待っている）は、埋めた所が 2 px 広い
                                generated: if s.careful_at.is_some() {
                                    crate::look::erase::dilate(&r.mask, r.w, r.h, 2)
                                } else {
                                    r.mask.clone()
                                },
                            })
                        })
                        .collect();
                    let _ = tx.send(shots);
                }
                Err(RecvTimeoutError::Timeout) if Instant::now() < next => {
                    // UIA・OCR の結果が届いた: 読み取りの続きを進める
                    if self.uia.ready() || self.ocr.as_mut().is_some_and(OcrWorker::ready) {
                        if !self.scan() {
                            break;
                        }
                        next = Instant::now() + crate::lag::pick(SCAN_INTERVAL, SCAN_FAST);
                        continue;
                    }
                    // 見張り: 隠した訳があれば、動きが止まりしだい読み直して置き直す
                    let mut prof = crate::lag::Prof::new();
                    self.judge();
                    prof.mark("judge");
                    prof.report("judge");
                    if self.watch() || self.map.placements.iter().any(|s| s.paused) {
                        if let Some(t) = self.changed_at {
                            next = next.min((t + settle()).max(Instant::now()));
                        }
                    }
                    // 読んだ文が出きっていたかを確かめる時刻になった: 読み直しの時刻を待たずに確かめて、訳を頼む
                    if self.confirm_at.is_some_and(|t| Instant::now() >= t) {
                        self.confirm_at = None;
                        if !self.scan() {
                            break;
                        }
                        next = Instant::now() + crate::lag::pick(SCAN_INTERVAL, SCAN_FAST);
                        continue;
                    }
                    // 字が出た・書き換わった所が落ち着いた: 読み直しの時刻を待たずに読む
                    if self.early_due() {
                        self.early = true;
                        self.early_at = Some(Instant::now());
                        if !self.scan() {
                            break;
                        }
                        next = Instant::now() + crate::lag::pick(SCAN_INTERVAL, SCAN_FAST);
                    }
                }
                Err(RecvTimeoutError::Timeout) => {
                    if !self.scan() {
                        break;
                    }
                    next = Instant::now() + crate::lag::pick(SCAN_INTERVAL, SCAN_FAST);
                }
            }
        }
    }

    /// 開発用の審判（設定 `judge`。judge.rs）: 数秒に 1 回、窓が落ち着いていて訳を出しているとき、訳を重ねた画面（設定
    /// `capture` でオーバーレイが取り込みに写るときだけ）を K2 で見て、おかしそうなら画面と判定を残す。チャットのアプリは見ない。
    fn judge(&mut self) {
        let o = crate::panel::options();
        if !o.judge || !o.capture || self.kind == "chat" || self.judged_at.elapsed() < crate::judge::EVERY {
            return;
        }
        self.judged_at = Instant::now();
        // 窓がいちばん前に無ければ見ない（画面の同じ所を写すので、前に重なったエクスプローラーなどを審判してしまった）
        if unsafe { GetAncestor(GetForegroundWindow(), GA_ROOT) != GetAncestor(self.t, GA_ROOT) } {
            return;
        }
        // UIA だけで読む窓（ブラウザなど）では OCR が走らず K2 が開いていないので、ここでも開く（次の回から使える）
        crate::k2::start();
        let ready = |s: &Placement| !s.paused && !s.note;
        if !self.settled() || !self.map.placements.iter().any(ready) {
            return;
        }
        let Some(area) = geom::client_on_screen(self.t) else { return };
        let Some(px) = capture::grab(area) else { return };
        let Some(Ok((lines, _))) = crate::k2::detect(&px, area.w as usize, area.h as usize) else { return };
        let seen: Vec<crate::judge::Seen> = lines
            .iter()
            .map(|l| {
                let r = quad_bounds(&l.quad_window);
                crate::judge::Seen {
                    rect: Rect { x: r.x + area.x, y: r.y + area.y, ..r },
                    script: l.script,
                    score: l.score,
                }
            })
            .collect();
        let frame = self.frame;
        let shown: Vec<crate::judge::Shown> = self
            .map
            .placements
            .iter()
            .filter(|s| ready(s))
            .map(|s| crate::judge::Shown {
                id: s.id,
                region: abs_of(s.region, frame),
                english: crate::uia::english_line(&s.ja),
                age: s.drawn_at.elapsed(),
            })
            .collect();
        let mut found = crate::judge::check(&shown, &seen);
        let ask: Vec<crate::k2::ReadLine> = lines.iter().map(crate::k2::ReadLine::of).collect();
        let (w, h) = (area.w as usize, area.h as usize);
        let not_english =
            crate::judge::confirm_english(&mut found, &ask, |a| crate::k2::read(&px, w, h, a).and_then(Result::ok));
        let count = |k: crate::judge::Kind| found.iter().filter(|f| f.kind == k).count();
        let saved = !found.is_empty()
            && crate::judge::may_save(self.judge_saved_at)
            && crate::judge::save(&self.app, area, &px, &shown, &seen, &found).is_some();
        if saved {
            self.judge_saved_at = Some(Instant::now());
        }
        let detail = format!(
            "english_left={} not_english={not_english} overlap={} missing={} shown={} saved={}",
            count(crate::judge::Kind::EnglishLeft),
            count(crate::judge::Kind::Overlap),
            count(crate::judge::Kind::Missing),
            shown.len(),
            u8::from(saved)
        );
        self.record(Stage::Present, "judge", 0, "", Some(relative(area, frame)), detail);
    }

    /// 早めに読む間（`EARLY_GAP`。新しい文が無かった回数だけ倍にする）。
    fn early_gap(&self) -> Duration {
        let base = crate::lag::pick(EARLY_GAP, EARLY_GAP_FAST).max(Duration::from_secs_f64(self.ocr_ms * 2.0 / 1000.0));
        (base * 2u32.pow(self.early_misses.min(4))).min(OCR_EVERY)
    }

    /// 前の OCR のあとで変わった升が、`settle()` のあいだ止まったか（早めに読む: `EARLY_GAP`）。はじめの OCR は
    /// いつもの読み直しで読む
    fn early_due(&self) -> bool {
        let Some(at) = self.ocr_at.filter(|_| self.ocr.is_some() && self.wgc.is_some()) else { return false };
        if self.ocr_job.is_some() {
            return false; // 読む係が読んでいる: 結果が届いてから
        }
        let gap = self.early_gap();
        if !early_enabled() || self.early || at.elapsed() < gap || self.early_at.is_some_and(|t| t.elapsed() < gap) {
            return false;
        }
        // 動きの段が訳を動かしている間（字が動いている）は早めに読まない: 動いている途中の位置を読んで、動かしている
        // 訳を新しい物と取り違え、出し直していた（行ごとに揺れる場面で、見えていた割合が 53% から 24% に落ちた）
        if self.map.placements.iter().any(|s| s.moved_at.is_some_and(|t| t.elapsed() < motion_grace())) {
            return false;
        }
        self.calm.settled_since(at, early_quiet())
    }

    /// OCR の文が出きったとみなす「止まっている」の起点。読んでから `CONFIRM` 以上たっていれば、読んだ時刻（読んで
    /// から辺りが変わっていなければ出きっていた）。読んだばかりなら、`SETTLE` のあいだ（読む前も含めて）止まっていること
    fn ocr_calm_since(&self) -> Option<Instant> {
        let settled = Instant::now().checked_sub(settle())?;
        Some(match self.ocr_at {
            Some(t) if t.elapsed() >= confirm() => t,
            Some(t) => t.min(settled),
            None => settled,
        })
    }

    /// 窓の絵が動いてから SETTLE 以上たったか（スクロールの途中は、文字の位置と絵が食い違うので描かない）。
    fn settled(&self) -> bool {
        self.changed_at.is_none_or(|t| t.elapsed() >= settle())
    }

    /// このブロックをいま描いてよいか（architecture-next §17.1）。窓全体が止まるのを待たず、ブロックの辺りで見る
    /// （ゲームは毎フレーム窓の全体を描き直すので、窓全体は止まらない）:
    /// - UIA のブロック: 窓が止まっているか、辺りが SETTLE のあいだ変わっていない
    /// - OCR のブロック: 読んだ位置が古くなく（動きの段がずらしていない）、読んでから（と SETTLE のあいだ）辺りが
    ///   変わっていないか、2 回の OCR で同じ文が同じ所に読めた（地が動き続ける所の HUD）
    fn may_draw(&self, key: PieceId, b: &UiaBlock) -> bool {
        let near = calm_box(b, self.scale);
        if !b.ocr {
            return self.settled() || self.calm.still(near, settle());
        }
        if self.ocr_stale {
            return false;
        }
        let Some(since) = self.ocr_calm_since() else { return false };
        self.calm.still_since(near, since) || self.map.units.get(&key).is_some_and(|u| u.reads >= 2)
    }

    /// 新しい絵が届いていれば、出している訳の下を見張る（`follow`）。地だけが変わった訳は、そのあと地だけを
    /// 作り直す（すぐの地）。しばらく地が変わらなかった訳は、じっくりの地にする。隠したものがあれば true。
    fn watch(&mut self) -> bool {
        let paused = self.follow();
        self.redraw_ground();
        self.careful_ground();
        paused
    }

    /// 地だけが変わった訳の地を、いまの絵ですぐの地に作り直す（見張りが集めた物。古く描いた物から、1 回に
    /// GROUND_REDRAWS まで）。地を作り直せない訳（前の作りの訳・取り込んだ範囲が窓の外へ出た）は全部を描き直す。
    fn redraw_ground(&mut self) {
        let mut due = std::mem::take(&mut self.ground_due);
        due.sort_by_key(|id| self.map.placements.iter().find(|s| s.id == *id).map(|s| s.drawn_at));
        for id in due.into_iter().take(GROUND_REDRAWS) {
            let Some(i) = self.map.placements.iter().position(|s| s.id == id) else { continue };
            if self.reground(i, false) {
                self.ground_redraws += 1;
            } else if self.redraw(i).is_some() {
                self.ground_redraws += 1;
                event("地を描き直す", &self.map.placements[i].text);
            } else {
                self.map.placements[i].drawn_at = Instant::now(); // 描けなかった: すぐには試し直さない
            }
        }
    }

    /// すぐの地にしてから CAREFUL_AFTER のあいだ地が変わらなかった訳を、今の消す処理で作り直してなじませる
    /// （1 回の見張りで 1 つ。消す処理は 1 つ数 ms〜十数 ms）。
    fn careful_ground(&mut self) {
        let now = Instant::now();
        let due = |s: &Placement| !s.paused && s.careful_at.is_some_and(|t| t <= now);
        let Some(i) = self.map.placements.iter().position(due) else { return };
        if self.reground(i, true) {
            self.careful_grounds += 1;
            event("じっくりの地", &self.map.placements[i].text);
        } else {
            self.map.placements[i].careful_at = None;
        }
    }

    /// 出している訳 `i` の地だけを、いまの絵で作り直して差し替える（和文はそのまま。§17.2）。`careful` なら
    /// じっくりの地をなじませて、そうでなければすぐの地をすぐに。作り直せなければ false。
    fn reground(&mut self, i: usize, careful: bool) -> bool {
        let s = &self.map.placements[i];
        let Some(recipe) = s.recipe.as_ref() else { return false };
        // 取り込んだ範囲が全部、窓の絵の中にあるときだけ（地の形は範囲全体で決めてある）
        let Some(px) = self.grab(abs_of(s.region, self.frame)) else { return false };
        if px.len() != recipe.w * recipe.h * 4 {
            return false;
        }
        let pixels = ground::rebuild(&px, recipe, careful);
        if pixels.len() != px.len() {
            return false;
        }
        let (key, w, h) = (s.id, recipe.w as u32, recipe.h as u32);
        let fade = if careful { CAREFUL_FADE.as_secs_f64() } else { 0.0 };
        let ground_px = pixels.clone();
        if !self.feeder.send(Cmd::Ground { key, w, h, pixels, fade }) {
            return false;
        }
        let s = &mut self.map.placements[i];
        s.sample = px;
        s.drawn_at = Instant::now();
        s.careful_at = (!careful).then(|| Instant::now() + CAREFUL_AFTER);
        s.ground = ground_px;
        true
    }

    /// 出している訳 `i` を、いまの絵で描き直す（同じ番号で差し替える。隠していたら見える）。描けたら割り付けの中身。
    fn redraw(&mut self, i: usize) -> Option<String> {
        let frame = self.frame;
        let s = &self.map.placements[i];
        let (block, ja, id, key, container) = (s.block.clone(), s.ja.clone(), s.id, s.piece, s.container);
        let r = self.render(key, &block, &ja).ok()?;
        let (x, y) = (r.region.x - frame.x, r.region.y - frame.y);
        let hover = Rect { x, y, w: r.region.w, h: r.region.h };
        let footprint = relative(r.footprint, frame);
        let fit = r.painted.fit.clone();
        let ground_px = r.painted.ground.clone();
        if !self.feeder.send(Cmd::Show { key: id, x, y, painted: r.painted, hover, top: r.top, container }) {
            return None;
        }
        let s = &mut self.map.placements[i];
        s.region = hover;
        s.footprint = footprint;
        s.sample = r.pixels;
        s.ink = keep_ink(r.ink);
        s.recipe = r.recipe;
        s.ground = ground_px;
        s.careful_at = None;
        s.drawn_at = Instant::now();
        s.raster_scale = self.scale;
        s.paused = false; // 差し替えると見える
        s.paused_at = None;
        Some(fit)
    }

    /// 新しい絵が届いていれば、出している訳の下の画素を描いたときと比べ、字が変わっていれば動いた先を探して
    /// ずらすか、見つからなければすぐ隠す。字は同じで地だけが変わった訳は `ground_due` に入れる（隠さない）。
    /// 隠したものがあれば true。
    fn follow(&mut self) -> bool {
        let mut prof = crate::lag::Prof::new();
        let r = self.follow_inner(&mut prof);
        prof.report("follow");
        if std::mem::take(&mut self.pass_frame) {
            self.settle_stopped();
        }
        // W1 の材料: この回の判定を、続きの 3 フレームと一緒に貯める
        if let Some((window, offset, mut outcomes)) = self.w1_geom.take() {
            for (id, label) in self.w1_labels.drain(..) {
                if let Some(o) = outcomes.iter_mut().find(|o| o.id == id) {
                    o.label = label;
                }
            }
            self.w1data.save(&self.app, window, offset, &outcomes);
        }
        r
    }

    /// 先読み: 前にずらしていた入れ物・訳が、新しい絵で（動いていた間の 1.25 倍・12 ms を過ぎても）動いていなければ
    /// 止まった。オーバーレイに、先読みをやめて実際の位置へ戻してもらう（止まった直後の行き過ぎを短くする）。
    fn settle_stopped(&mut self) {
        let t = self.frame_time;
        let moved = std::mem::take(&mut self.moved_now);
        if t <= 0 {
            return;
        }
        for m in &moved {
            let e = self.moving.entry(*m).or_insert((t, 166_667));
            if e.0 < t {
                *e = (t, (t - e.0).clamp(50_000, 1_000_000));
            }
        }
        if !crate::panel::options().motion.by_capture_time() {
            self.moving.clear();
            return;
        }
        let mut stopped = Vec::new();
        self.moving.retain(|m, (last, gap)| {
            if moved.contains(m) {
                return true;
            }
            if t - *last >= (*gap * 5 / 4).max(120_000) {
                stopped.push(*m);
                return false;
            }
            true
        });
        for m in stopped {
            self.feeder.send(match m {
                Moving::Container(id) => Cmd::SettleContainer { id },
                Moving::Key(key) => Cmd::Settle { key },
            });
        }
    }

    fn follow_inner(&mut self, prof: &mut crate::lag::Prof) -> bool {
        self.lag.tick();
        let Some(cap) = self.wgc.as_mut() else { return false };
        cap.set_fast(crate::lag::all_out());
        cap.poll();
        prof.mark("poll");
        // 読み直し（scan）が先に取り出したフレームも見る。間のフレームを見ていなければ、変わった所は分からない扱い
        let Some(img) = cap.last() else { return false };
        if img.id == self.watched {
            return false;
        }
        let skipped = img.id != self.watched + 1;
        self.watched = img.id;
        let (taken, read) = cap.timing();
        self.lag.frame(img.time, taken, read);
        self.frame_time = img.time;
        let thumb = Thumb::of(img);
        prof.mark("thumb");
        if let Some(d) = self.watch_thumb.as_ref().map(|p| p.diff(&thumb)).filter(|d| *d >= STABLE_DIFF) {
            if std::env::var_os("KASANE_DEBUG").is_some() {
                eprintln!("  （窓の絵が動いた: {:.2}%）", d * 100.0);
            }
            self.changed_at = Some(Instant::now());
        } else if self.watch_thumb.is_none() {
            self.changed_at = Some(Instant::now());
        }
        self.calm.update(&thumb, img.origin, Instant::now());
        self.cells.add(&self.calm.changed, self.calm.cols, self.calm.rows, self.calm.origin);
        prof.mark("calm");
        let mut motions = Vec::new();
        let cols = (thumb.w as usize).div_ceil(4);
        if let Some(prev) = self.watch_thumb.as_ref().filter(|p| (p.w, p.h) == (thumb.w, thumb.h)) {
            let mask = text_cells(&self.map, self.frame, img.origin, thumb.w as usize, thumb.h as usize);
            motions = self.motion_map.add(&prev.px, &thumb.px, thumb.w as usize, thumb.h as usize, &mask);
        }
        self.watch_thumb = Some(thumb);
        prof.mark("motion_map");
        // §26 B: W1 で同じフレームを見て、動きの地図と並べて数える（開発用。縮小 3 ms・W1 1.5 ms ほど）
        if crate::panel::options().judge {
            crate::k2::start();
            self.w1.feed(&img.bgra, img.w as usize, img.h as usize, &motions, cols);
        }
        prof.mark("w1");
        // 変化の段: 変わった所の大きさを数え、ときどき記録に残す（地だけ描き直した数も）
        let dirty = if skipped { None } else { img.dirty.as_deref() };
        self.changes.add(dirty, img.bounds());
        if let Some(detail) = self.changes.take_due() {
            let detail = format!(
                "{detail} ground_quick={} ground_careful={}",
                std::mem::take(&mut self.ground_redraws),
                std::mem::take(&mut self.careful_grounds)
            );
            trace::record(&self.app, img.id, Stage::Change, "change_stats", 0, "", None, detail);
        }
        // 変わりそう度の地図（§25）: 窓の升と、字のある升（出している訳・OCR の行）が、どの種類か
        if self.cells.due() {
            let frame = self.frame;
            let text: Vec<Rect> = self
                .map
                .placements
                .iter()
                .map(|s| abs_of(s.region, frame))
                .chain(self.map.ocr.iter().flat_map(|b| b.lines.iter().map(|r| abs_of(*r, frame))))
                .collect();
            if let Some(detail) = self.cells.take_due(&text) {
                trace::record(&self.app, img.id, Stage::Change, "change_map", 0, "", None, detail);
            }
        }
        if let Some(detail) = self.motion_map.take_due() {
            trace::record(&self.app, img.id, Stage::Change, "motion_map", 0, "", None, detail);
        }
        if let Some(detail) = self.w1.take_due() {
            trace::record(&self.app, img.id, Stage::Change, "w1_map", 0, "", None, detail);
        }
        if let Some(detail) = self.lag.take_due() {
            trace::record(&self.app, img.id, Stage::Change, "lag", 0, "", None, detail);
        }
        prof.mark("summaries");
        // 窓が動いた・大きさが変わった直後は、次に読むまで位置が分からない
        let frame = self.frame;
        if geom::frame_bounds(self.t) != Some(frame) {
            return false;
        }
        // 新しい絵を見た回（先読み: 動いていた字が、この絵で動いていなければ止まった）
        self.pass_frame = true;
        // W1 の材料（設定 `w1_collect`。チャットのアプリと貯めないアプリは除く）: 縮めたフレームを足し、見えている訳を
        // 「そのまま」にしておく（この回に動かした・隠した訳は、決めたときに書き換える）
        self.w1_labels.clear();
        let o = crate::panel::options();
        if o.w1_collect && !o.learn.excludes(&self.app) {
            self.w1data.push(&img.bgra, img.w as usize, img.h as usize);
            let outcomes = self
                .map
                .placements
                .iter()
                .filter(|s| !s.paused && !s.note)
                .map(|s| crate::w1data::Outcome {
                    id: s.id,
                    rel: s.rel,
                    label: crate::w1data::Label::Stayed,
                    ocr: s.block.ocr,
                })
                .collect();
            let offset = (frame.x - img.origin.0, frame.y - img.origin.1);
            self.w1_geom = Some(((img.w as usize, img.h as usize), offset, outcomes));
        }
        // 1. 変わった所に重なる訳のうち、元の字の画素が描いたときと変わったものを集める
        //    （字の間・周りの地の揺れでは反応しない。変わった所が分からなければ全部確かめる）。
        //    少し前に動きの段が隠した訳も見直す: 元どおりなら戻し、まだ違えば動いた先を探す。
        //    字は同じで地だけが変わった訳は、隠さずに描き直す（間をあけて）
        let retrying = |s: &Placement| s.paused && s.paused_at.is_some_and(|t| t.elapsed() < RETRY_FOR);
        let mut changed: Vec<usize> = Vec::new();
        let mut restored: Vec<usize> = Vec::new();
        // 元の文字の箱の外に描いた訳（右へ伸ばした・下へ置いた）の下に、新しい字が出てきた
        let mut covering: Vec<usize> = Vec::new();
        // 字が少しだけ変わって見えた訳（`HOLD_INK`）と、待っていたが元どおりに戻った訳
        let mut slight: Vec<usize> = Vec::new();
        // 小さな動き（設定 `fine_motion`）: 近くでいちばん合うずれが見つかった訳と、そのずれ
        let fine = crate::panel::options().fine_motion;
        let mut near_moves: Vec<(usize, (i32, i32))> = Vec::new();
        let mut settled_back: Vec<usize> = Vec::new();
        for (i, s) in self.map.placements.iter().enumerate() {
            if (s.paused && !retrying(s)) || s.sample.is_empty() || !placement_touched(s, frame, dirty) {
                continue;
            }
            // 取り込んだ範囲のうち窓の絵の中にある所で、さらに入れ物の見えている所だけで比べる（端で切れた訳は、
            // 見えている所が描いたときと同じなら変わっていない。右へ伸ばした訳が窓の外へずれても比べられる）
            let Some(part) = inside(s.region, frame, img.bounds()) else { continue };
            let Some(px) = img.crop(abs_of(part, frame)) else { continue };
            let Some(c) = compare(s, &px, part, relative(area_of(s, frame), frame)) else { continue };
            // 小さな動き: 字が少しでも変わって見えたら、近くでいちばん合う所を探す。動いていない所がいちばん合えば、
            // 端数の位置で描き直されただけ（隠さない）。近くのずれがいちばん合えば、そこへずらす
            if fine && (c.text_changed() || c.ink > 0.0 || c.gained > 0.0) {
                let core = clip(s.rel, s.region);
                let sample = sub_image(&s.sample, s.region, core);
                match local_shift(img, abs_of(core, frame), &sample, area_of(s, frame)) {
                    Some((0, 0)) => {
                        if s.held_at.is_some() {
                            settled_back.push(i);
                        }
                        if s.paused {
                            restored.push(i);
                        }
                        continue;
                    }
                    Some(d) => {
                        near_moves.push((i, d));
                        changed.push(i);
                        continue;
                    }
                    None => {}
                }
            }
            if c.text_changed() {
                if std::env::var_os("KASANE_DEBUG").is_some() {
                    eprintln!("    字が変わった {c:?}: {}", s.text.chars().take(30).collect::<String>());
                }
                if c.ink < HOLD_INK && c.gained < HOLD_GAIN {
                    slight.push(i);
                }
                changed.push(i);
                continue;
            }
            if s.held_at.is_some() {
                settled_back.push(i);
            }
            if !s.paused && !s.note && covers_new_text(s, &px, part) {
                covering.push(i);
                continue;
            }
            if s.paused {
                restored.push(i);
            }
            if c.ground_changed() && !s.note && s.drawn_at.elapsed() >= QUICK_EVERY {
                self.ground_due.push(s.id);
            }
        }
        let (app, fno) = (self.app.clone(), img.id);
        for i in restored {
            let s = &mut self.map.placements[i];
            if self.feeder.send(Cmd::Pause { key: s.id, paused: false }) {
                trace::record(&app, fno, Stage::Motion, "resume_same", s.id, &s.text, Some(s.rel), String::new());
                s.paused = false;
                s.paused_at = None;
            }
        }
        for i in settled_back {
            self.map.placements[i].held_at = None;
        }
        // 訳の下に新しい字が出てきた訳は、すぐ隠す（字は動いていないので、動いた先は探さない）。読み直して、新しい字を
        // 避ける所に置き直す（`verify`）
        for &i in &covering {
            let s = &mut self.map.placements[i];
            if self.feeder.send(Cmd::Pause { key: s.id, paused: true }) {
                event("隠す（下に新しい字）", &s.text);
                trace::record(&app, fno, Stage::Motion, "pause_covering", s.id, &s.text, Some(s.rel), String::new());
                self.w1_labels.push((s.id, crate::w1data::Label::Covered));
                self.lag.hidden();
                s.paused = true;
                s.paused_at = Some(Instant::now());
            }
        }
        prof.mark("compare");
        if changed.is_empty() {
            return !covering.is_empty();
        }
        // FULL_SEARCHES で 1 フレームの探索回数を抑える一方、毎回同じ先頭だけが
        // 全探索を受け取らないよう、対象の優先順を監視ごとに回す。
        rotate_search_order(&mut changed, self.follow_turn);
        self.follow_turn = self.follow_turn.wrapping_add(1);
        // 2. 動きの段: どこへ動いたかを縦横に探す（find_shift）。同じ回にほかの訳で見つけたずれを先に試す。
        //    同じ入れ物で見つからない訳が続いたら（中身が変わった）、その入れ物の残りはそのずれだけ試す
        //    （全部探すと 1 つ数 ms かかる）。入れ物ごとに数えるので、窓の部品が描き直しの途中で消えて見つからなくても、
        //    ページの中で動いた文は探せる（元の所が地だけになっても探す: 文が動いて行った跡もそうなる）
        let mut hint: Option<(i32, i32)> = None;
        let mut misses: Vec<(Rect, usize)> = Vec::new();
        let mut full_scans = Vec::with_capacity(changed.len());
        let shifts: Vec<Option<(i32, i32)>> = changed
            .iter()
            .map(|&i| {
                let s = &self.map.placements[i];
                let core = clip(s.rel, s.region);
                let area = area_of(s, frame);
                let missed = misses.iter().find(|(a, _)| *a == area).map_or(0, |(_, n)| *n);
                let full = missed < FULL_SEARCHES;
                let at = abs_of(core, frame);
                let sample = sub_image(&s.sample, s.region, core);
                // 小さな動き: 近くでいちばん合うずれ（その訳の画素だけで決めたので、全部探したのと同じに扱う）
                if let Some(&(_, d)) = near_moves.iter().find(|(j, _)| *j == i) {
                    full_scans.push(true);
                    hint = Some(d);
                    return Some(d);
                }
                // 他のラベルからのヒントが当たっただけでは、個体固有の候補と見なさない。
                // ヒントで見つからなかった時だけ、候補自身の全探索を行う。
                let hinted = hint.and_then(|h| find_shift(img, at, &sample, area, Some(h), false));
                // ほかの訳でずれが見つかっていれば（窓全体がそろって動いた分はヒントで見つかる）、近くだけを探す
                let far = hint.is_none();
                let d =
                    hinted.or_else(|| full.then(|| find_shift_in(img, at, &sample, area, None, true, far)).flatten());
                full_scans.push(full && hinted.is_none());
                match d {
                    Some(_) => hint = d,
                    None => match misses.iter_mut().find(|(a, _)| *a == area) {
                        Some((_, n)) => *n += 1,
                        None => misses.push((area, 1)),
                    },
                }
                d
            })
            .collect();
        if std::env::var_os("KASANE_DEBUG").is_some() {
            for (&i, d) in changed.iter().zip(&shifts) {
                eprintln!("    ずれ {:?}: {}", d, self.map.placements[i].text.chars().take(30).collect::<String>());
            }
        }
        // 3. 入れ物（いまは見えている範囲: ページの表示域か窓）ごとの多数決で、ずらすか隠すかを決める
        let areas: Vec<Rect> = changed.iter().map(|&i| area_of(&self.map.placements[i], frame)).collect();
        // 見えている範囲の端から出ていく訳（ずれが見つからず、同じ範囲のほかの訳のずれでずらすと半分以上が範囲の外）は、
        // 見えないから見つからないだけなので、票に数えない（訳が 2 つのとき、1 つが端から出ていくと、残りの 1 つは
        // ずれが見つかっているのに 1 票で隠し、読み直すまで 0.3 秒ほど消えていた）
        let bounds = img.bounds();
        let leaving: Vec<bool> = (0..changed.len())
            .map(|k| {
                let s = &self.map.placements[changed[k]];
                let at = abs_of(clip(s.rel, s.region), frame);
                shifts[k].is_none()
                    && (0..changed.len())
                        .filter(|&j| j != k && areas[j] == areas[k])
                        .filter_map(|j| shifts[j])
                        .any(|d| leaves_view(at, d, areas[k], bounds))
            })
            .collect();
        // 見えている訳: 隠していなくて、半分以上が見えている範囲の中にある（入れ物ごとずらして範囲の外へ出た訳は数えない）
        let in_view = |s: &Placement, a: Rect| {
            (!s.paused || retrying(s)) && !leaves_view(abs_of(clip(s.rel, s.region), frame), (0, 0), a, bounds)
        };
        let visible: Vec<usize> = areas
            .iter()
            .map(|a| {
                let n = self.map.placements.iter().filter(|s| area_of(s, frame) == *a && in_view(s, *a)).count();
                let out = (0..changed.len()).filter(|&j| leaving[j] && areas[j] == *a).count();
                n.saturating_sub(out).max(1)
            })
            .collect();
        // ほかの訳と移動量がそろわなくても、短距離・全文探索済み・既知の同文が
        // 重複していないなどの条件を満たす候補だけ、個別に動かせる。
        // （長距離ジャンプ・同文の重複・未探索の候補には従来の支持票が必要。）
        let independent: Vec<bool> = changed
            .iter()
            .enumerate()
            .map(|(k, &i)| full_scans[k] && shifts[k].is_some_and(|d| independent_match(&self.map, i, d)))
            .collect();
        prof.mark("find_shift");
        let moves = choose_moves(&areas, &shifts, &visible, &independent);
        let mut paused = false;
        let mut moved = false;
        // この回にずらした量（そろっているかを見て、読む係の結果を直すのに使う）
        let mut frame_moves: Vec<(i32, i32)> = Vec::new();
        // 4. 入れ物ごとまとめてずらす: 入れ物（窓そのもの以外）の見えている訳が全部変わり、全部が同じずれで
        //    動いたら、オーバーレイの入れ物ごと 1 回でずらす（隠している訳・吹き出しの印も一緒に。端から出ていく訳も
        //    一緒にずらし、入れ物の外枠で切れて見えなくなる）。そうでなければ
        //    訳ごとにずらす（入れ物の一部だけが動いた: OCR の入れ物は窓の中身全体なので、止まっている所もある）
        let mut done = vec![false; changed.len()];
        let mut groups: Vec<ContainerId> = changed.iter().map(|&i| self.map.placements[i].container).collect();
        groups.sort_unstable();
        groups.dedup();
        for c in groups.into_iter().filter(|&c| c != ROOT) {
            let members: Vec<usize> =
                (0..changed.len()).filter(|&k| self.map.placements[changed[k]].container == c).collect();
            let shown =
                self.map.placements.iter().filter(|s| s.container == c && in_view(s, area_of(s, frame))).count();
            let voters: Vec<usize> = members.iter().copied().filter(|&k| !leaving[k]).collect();
            // 入れ物のずれは、票のいちばん多いずれ（端数の位置に描かれた字は、訳ごとに 1 px 違うずれになることがある）
            let votes: Vec<(i32, i32)> = voters.iter().filter_map(|&k| moves[k]).collect();
            let Some(d) = votes.iter().copied().max_by_key(|d| votes.iter().filter(|e| *e == d).count()) else {
                continue;
            };
            if members.len() < 2
                || members.len() != shown
                || voters.iter().any(|&k| !moves[k].is_some_and(|e| near_shift(e, d)))
            {
                continue;
            }
            let (dx, dy) = d;
            if !self.feeder.send(Cmd::ScrollContainer { id: c, dx, dy, at: self.frame_time }) {
                continue;
            }
            self.moved_now.push(Moving::Container(c));
            moved = true;
            frame_moves.push(d);
            self.lag.moved(self.frame_time);
            let detail = format!(
                "dx={dx} dy={dy} support={} leaving={} container={c}",
                voters.len(),
                members.len() - voters.len()
            );
            trace::record(&app, fno, Stage::Motion, "scroll_container", c as u64, "", None, detail);
            if let Some(k) = self.map.container_mut(c) {
                k.offset = (k.offset.0 + dx, k.offset.1 + dy);
            }
            for s in self.map.placements.iter_mut().filter(|s| s.container == c) {
                self.w1_labels.push((s.id, crate::w1data::Label::Moved { dx, dy, support: voters.len() }));
                s.move_by(dx, dy);
                // 吹き出しの印は入れ物の外（吹き出しの層）にあるので、1 つずつずらす
                if s.note {
                    self.feeder.send(Cmd::Move { key: s.id, dx, dy, at: 0 });
                }
                let retry = s.paused && s.paused_at.is_some_and(|t| t.elapsed() < RETRY_FOR);
                if retry && self.feeder.send(Cmd::Pause { key: s.id, paused: false }) {
                    s.paused = false;
                    s.paused_at = None;
                }
            }
            for k in members {
                done[k] = true;
            }
        }
        for (k, &i) in changed.iter().enumerate() {
            if done[k] {
                continue;
            }
            let s = &mut self.map.placements[i];
            let support = |d: (i32, i32)| {
                (0..changed.len())
                    .filter(|&j| areas[j] == areas[k] && shifts[j].is_some_and(|e| near_shift(e, d)))
                    .count()
            };
            if let Some((dx, dy)) = moves[k] {
                if self.feeder.send(Cmd::Move { key: s.id, dx, dy, at: self.frame_time }) {
                    self.lag.moved(self.frame_time);
                    self.moved_now.push(Moving::Key(s.id));
                    frame_moves.push((dx, dy));
                    event("ずらす", &s.text);
                    let detail =
                        format!("dx={dx} dy={dy} support={} independent={}", support((dx, dy)), independent[k]);
                    trace::record(&app, fno, Stage::Motion, "scroll_move", s.id, &s.text, Some(s.rel), detail);
                    self.w1_labels.push((s.id, crate::w1data::Label::Moved { dx, dy, support: support((dx, dy)) }));
                    moved = true;
                    s.move_by(dx, dy);
                    // 隠していた訳（前の絵では動いた先が見えなかった）は、ずらして見せる
                    if s.paused && self.feeder.send(Cmd::Pause { key: s.id, paused: false }) {
                        s.paused = false;
                        s.paused_at = None;
                    }
                    continue;
                }
            }
            if s.paused {
                continue; // 見直しても動いた先が分からない: 隠したまま（読み直しで確かめる）
            }
            // 少しだけ変わって見えた: すぐ隠さずに、読み直しで確かめるまで待つ（`HOLD_FOR`）
            if slight.contains(&i) && s.held_at.is_none_or(|t| t.elapsed() < HOLD_FOR) {
                self.w1_labels.push((s.id, crate::w1data::Label::Held));
                if s.held_at.is_none() {
                    s.held_at = Some(Instant::now());
                    trace::record(&app, fno, Stage::Motion, "hold", s.id, &s.text, Some(s.rel), String::new());
                }
                continue;
            }
            s.held_at = None;
            if self.feeder.send(Cmd::Pause { key: s.id, paused: true }) {
                event("隠す", &s.text);
                // ずれが見つからない・同じ入れ物のほかの訳とずれがそろわない
                let detail = match shifts[k] {
                    Some((dx, dy)) => format!("dx={dx} dy={dy} support={}", support((dx, dy))),
                    None if leaving[k] => "leaving".into(),
                    None => "no_shift".into(),
                };
                trace::record(&app, fno, Stage::Motion, "pause_changed", s.id, &s.text, Some(s.rel), detail);
                let label = if leaving[k] { crate::w1data::Label::Leaving } else { crate::w1data::Label::Changed };
                self.w1_labels.push((s.id, label));
                self.lag.hidden();
                s.paused = true;
                s.paused_at = Some(Instant::now());
                paused = true;
            }
        }
        if moved {
            // OCR で読んだ位置は古くなった（読み直すまで OCR のブロックは使わない）。読む係が読んでいる 1 枚も古い
            self.ocr_stale = true;
            self.motion_epoch += 1;
            // 読む係に頼んでからの動き: そろっていれば足し、2 px 以内の細かい動きは数えず、そろわなければ直せない
            let first = frame_moves.first().copied().unwrap_or((0, 0));
            if frame_moves.iter().all(|m| *m == first) {
                self.drift = self.drift.map(|(x, y)| (x + first.0, y + first.1));
            } else if !frame_moves.iter().all(|m| m.0.abs() <= 2 && m.1.abs() <= 2) {
                self.drift = None;
            }
        }
        paused || !covering.is_empty()
    }

    /// 読み直して、増えた・減ったブロックを処理する。続けられなければ false。
    fn scan(&mut self) -> bool {
        let mut prof = crate::lag::Prof::new();
        let r = self.scan_inner();
        prof.mark("scan");
        prof.report("scan");
        r
    }

    fn scan_inner(&mut self) -> bool {
        let mut prof = crate::lag::Prof::new();
        let r = self.scan_steps(&mut prof);
        prof.report("scan_steps");
        r
    }

    fn scan_steps(&mut self, prof: &mut crate::lag::Prof) -> bool {
        unsafe {
            if !IsWindow(Some(self.t)).as_bool() {
                return false;
            }
            if IsIconic(self.t).as_bool() || geom::is_cloaked(self.t) {
                self.was_hidden = true;
                return true;
            }
        }
        if std::mem::take(&mut self.was_hidden) {
            // 戻ってきた直後はアニメーションの途中なので、出している訳の背景を確かめ直す
            let until = Instant::now() + VERIFY_FOR;
            for s in &mut self.map.placements {
                s.verify_until = Some(until);
            }
        }
        let Some(frame) = geom::frame_bounds(self.t) else { return true };
        let prefetch = crate::panel::options().prefetch;
        // UIA は別のスレッドで読む: 届いていれば続きを進め、届いていなければ頼んで、届いたら（見張りの回に）続ける。
        // 何も読めない遅い窓は、空の結果が古くなるまで休ませて、その結果ですぐ進める
        let key = (crate::picker::title(self.t), frame.w, frame.h);
        if self.uia_rest.as_ref().is_some_and(|(until, k)| Instant::now() >= *until || *k != key) {
            self.uia_rest = None;
        }
        // UIA を切ってある（設定 `uia`）か、何も読めない遅い窓で休ませている: 空の結果ですぐ進める（OCR だけで読む）
        let scanned = if self.uia_rest.is_some() || !crate::panel::options().uia {
            Ok(crate::uia::Scan::default())
        } else {
            match self.uia.take() {
                Some((f, r, took)) if f == frame => {
                    self.lag.uia(took);
                    // 窓の中身（クライアント領域）だけで見る: 題名の帯のアイコンと最小化・最大化・閉じるのボタンは、
                    // UIA が「訳さない文字」として返すので、窓の枠で見ると、いつも何かがあることになり休まなかった
                    // （7 Days で 1 回 0.4〜0.9 秒の UIA を毎回待ち、早めに読むのが 0.66 秒遅れていた）
                    let inside = geom::client_on_screen(self.t).unwrap_or(frame);
                    if r.as_ref().is_ok_and(|s| took > UIA_SLOW && crate::uia::nothing_in(s, inside)) {
                        self.uia_rest = Some((Instant::now() + UIA_REST, key));
                        let detail = format!("ms={} secs={}", took.as_millis(), UIA_REST.as_secs());
                        self.record(Stage::Read, "uia_rest", 0, "", None, detail);
                    }
                    r
                }
                // まだ届いていない・読んでいる間に窓が動いた（位置が食い違う）: 頼んで、届いたら続ける
                _ => {
                    self.uia.request(self.t, frame, prefetch);
                    return true;
                }
            }
        };
        let (mut blocks, documents, covered, masked, ahead) = match scanned {
            Ok(s) => {
                // UIA が遅い窓（Arc は 1 回 48 秒: research-2026-10-22-npu-cnn.md）を、あとで見える範囲だけの読み方に
                // 切り替える材料にする
                if s.ms > 300.0 {
                    let detail = format!("ms={:.0} blocks={}", s.ms, s.blocks.len());
                    self.record(Stage::Read, "uia_slow", 0, "", None, detail);
                }
                (s.blocks, s.documents, s.covered, s.masked, s.prefetch)
            }
            Err(e) => {
                eprintln!("読み取りに失敗しました: {e}");
                self.record(Stage::Read, "uia_error", 0, "", None, e.to_string());
                return true;
            }
        };
        // 読んでいる間に窓が動いたら、窓の位置と文字の位置が食い違うので使わない（次の回に読み直す）
        if geom::frame_bounds(self.t) != Some(frame) {
            return true;
        }
        self.frame = frame;
        self.scale = geom::scale(self.t);
        if let Some(cap) = self.wgc.as_mut() {
            cap.latest(); // 背景も OCR も、この回の新しい絵を使う
        }
        // 動きの段を先に通す: この回の絵で動いた訳をずらしてから、読んだ物と突き合わせる（先に突き合わせると、
        // 読み直しで見つかった行だけが動き、端で切れて読めなかった行が取り残されて隠れる）
        self.watch();
        let inputs: Vec<Rect> = masked.iter().map(|(r, _)| *r).collect();
        prof.mark("before_ocr");
        self.read_ocr(&blocks, &documents, &covered, &inputs);
        prof.mark("read_ocr");
        // 動きの段が訳をずらしてからまだ OCR で読み直していなければ、前の OCR の位置は当てにならないので使わない
        // （絵が変わっただけなら使う: 欠片の番号を保つ。描く前に、辺りが読んだときから変わっていないかを見る）
        // UIA で読めた文字の矩形（画面の座標）。OCR で読んだあとに UIA で読めるようになった所は、UIA の方を使う
        // （ブラウザは最初の読み取りで UIA の文書がまだ無く、OCR が段落を読むことがある。OCR は絵が変わるまで読み
        // 直さないので、OCR で読んだときに外すだけだと、同じ段落を両方で訳して 2 つ重ねて描いていた: Edge）
        let uia_lines: Vec<Rect> =
            blocks.iter().flat_map(|b| b.lines.iter().copied()).chain(covered.iter().copied()).collect();
        if !self.ocr_stale {
            blocks.extend(
                self.map.ocr.iter().map(|b| shift(b, frame.x, frame.y)).filter(|b| !under_uia(&b.lines, &uia_lines)),
            );
        }
        self.obstacles = covered.iter().copied().chain(blocks.iter().flat_map(|b| b.lines.iter().copied())).collect();
        // 欠片に番号を付ける（前の回と同じ物は同じ番号）。消えた・動いた欠片の待ちの線は片付ける
        let (bars, containers) = self.map.read(blocks, frame, self.scale);
        prof.mark("map_read");
        // OCR で読み直した回: OCR の欠片の、続けて読めた回数を数える（はじめての物は、辺りが止まっていたかも）。
        // まだ出きったと分からない物は、読んでから（と SETTLE のあいだ）辺りが変わっていなければ出きっていた。
        // どちらも窓全体の「止まった」は使わない（繰り返すアニメーションの同じ所どうしを比べて取り違えることがある）
        let (calm, scale) = (&self.calm, self.scale);
        self.map.count_reads(similar, |p| calm.still(calm_box(&p.block, scale), settle()));
        if let Some(since) = self.ocr_calm_since() {
            self.map.calm_ocr(|p| calm.still_since(calm_box(&p.block, scale), since));
        }
        for bar in bars {
            self.feeder.send(Cmd::Remove { key: bar });
        }
        // 入れ物（見えている範囲）の増減をオーバーレイに伝える（中に置く訳は、その外枠で切れる）
        for c in containers {
            self.feeder.send(match c {
                ContainerChange::Add(id, clip) | ContainerChange::Clip(id, clip) => Cmd::Container { id, clip },
                ContainerChange::Remove(id) => Cmd::RemoveContainer { id },
            });
        }

        // 出している訳と突き合わせる。窓の中での位置は、動いたあともだいたい同じはず:
        // 1. 同じ文がほぼ同じ場所（文字の 1/4 以内）にある → そのまま（描き直さない・取り込まない）
        // 2. 同じ文・同じ大きさが別の場所にある（スクロールなど）→ 描き直さずに位置だけ動かす
        // 3. どこにも無い → 2 回続けて見えなかったら消す（一瞬の取りこぼしでちらつかない）
        let mut matched = vec![false; self.map.placements.len()];
        let mut fresh = Vec::new();
        let mut retypeset = Vec::new();
        for p in &self.map.pieces {
            let (key, b, rel) = (&p.id, &p.block, p.rel);
            let tol = ((0.25 * em_px(b, self.scale)) as i32).max(3);
            let same = |s: &Placement| s.role == b.role && s.text == b.text;
            // Redraw changed typography before the proximity/OCR-jitter paths can reuse an old raster.
            // Large resizes are only associated when both sides have a unique occurrence of this text.
            let unique = self.map.pieces.iter().filter(|q| q.block.role == b.role && q.block.text == b.text).count()
                == 1
                && self.map.placements.iter().filter(|s| same(s)).count() == 1;
            if let Some(i) = (0..self.map.placements.len()).find(|&i| {
                let s = &self.map.placements[i];
                !matched[i]
                    && same(s)
                    && !s.note
                    && s.needs_retypeset(b, self.scale)
                    && (near(s.rel, rel, tol) || (unique && resize_overlap(s.rel, rel)))
            }) {
                matched[i] = true;
                let s = &self.map.placements[i];
                retypeset.push((s.id, *key, b.clone(), s.ja.clone()));
                continue;
            }
            if let Some(i) = (0..self.map.placements.len()).find(|&i| {
                !matched[i]
                    && same(&self.map.placements[i])
                    && near(self.map.placements[i].rel, rel, tol)
                    && !self.map.placements[i].needs_retypeset(b, self.scale)
            }) {
                matched[i] = true;
                self.map.placements[i].misses = 0;
                self.map.placements[i].block.relocate_to(b);
                self.map.placements[i].piece = *key;
                continue;
            }
            // OCR の読み違い（Settinqs / Settings、点の数）: ほぼ同じ場所に似た文の訳が出ていればそれを使い続ける
            if let Some(i) = (0..self.map.placements.len()).find(|&i| {
                let s = &self.map.placements[i];
                !matched[i]
                    && b.ocr
                    && s.block.ocr
                    && s.role == b.role
                    && iou(s.rel, rel) >= 0.6
                    && similar(&s.text, &b.text)
                    && !s.needs_retypeset(b, self.scale)
            }) {
                matched[i] = true;
                self.map.placements[i].misses = 0;
                self.map.placements[i].piece = *key;
                // OCR の読みのゆれ（同じ文の読みがフレームごとに変わる: 合成の試験で 1〜2 割）。同じゆれは 1 回だけ残す
                let seen = self.map.placements[i].id.rotate_left(17) ^ trace::fingerprint(&b.text);
                if self.misreads.insert(seen) {
                    let detail = format!("shown_fp={:016x}", trace::fingerprint(&self.map.placements[i].text));
                    self.record(Stage::Fuse, "ocr_misread", self.map.placements[i].id, &b.text, Some(rel), detail);
                }
                continue;
            }
            if let Some(i) = (0..self.map.placements.len()).find(|&i| {
                !matched[i]
                    && same(&self.map.placements[i])
                    && same_size(self.map.placements[i].rel, rel, tol)
                    && !self.map.placements[i].needs_retypeset(b, self.scale)
            }) {
                matched[i] = true;
                let fno = self.frame_no();
                let s = &mut self.map.placements[i];
                let (dx, dy) = (rel.x - s.rel.x, rel.y - s.rel.y);
                trace::record(
                    &self.app,
                    fno,
                    Stage::Fuse,
                    "moved",
                    s.id,
                    &s.text,
                    Some(rel),
                    format!("dx={dx} dy={dy}"),
                );
                s.move_by(dx, dy);
                s.rel = rel;
                s.misses = 0;
                s.block.relocate_to(b);
                s.piece = *key;
                // 動いた先の背景は違うかもしれないので確かめ直す
                s.verify_until = Some(Instant::now() + VERIFY_FOR);
                if !self.feeder.send(Cmd::Move { key: s.id, dx, dy, at: 0 }) {
                    return false;
                }
                continue;
            }
            fresh.push((*key, b.clone()));
        }
        let mut kept = Vec::with_capacity(self.map.placements.len());
        let uia_rel: Vec<Rect> = uia_lines.iter().map(|r| relative(*r, frame)).collect();
        for (i, mut s) in std::mem::take(&mut self.map.placements).into_iter().enumerate() {
            if retypeset.iter().any(|(id, _, _, _)| *id == s.id) {
                self.feeder.send(Cmd::Remove { key: s.id });
                continue;
            }
            s.seen = matched[i];
            // OCR で読んで描いた訳が、UIA で読めるようになった文字の上にある: UIA の訳に替わるので片付ける
            if !matched[i] && s.block.ocr && under_uia(&[s.rel], &uia_rel) {
                self.record(Stage::Fuse, "replaced_by_uia", s.id, &s.text, Some(s.rel), String::new());
                if !self.feeder.send(Cmd::Remove { key: s.id }) {
                    return false;
                }
                continue;
            }
            // 読めなかった（OCR の取りこぼし・読み違い）が、訳の下の元の字が描いたときと同じなら、文はまだそこにある
            let unchanged = |s: &Placement, me: &Self| {
                !s.paused
                    && !s.sample.is_empty()
                    && me
                        .grab_part(s.region)
                        .and_then(|(px, part)| compare(s, &px, part, relative(area_of(s, frame), frame)))
                        .is_some_and(|c| !c.text_changed())
            };
            // ただし K2 がこの回に、元の文字の箱に何の字も見なかったら残さない（描いたときには元の字がもう消えかけて
            // いて、画素が描いたときと同じままになる: flashback の消えていく「Continue」の訳が、次の場面に 93 秒残った）
            let k2_sees =
                |s: &Placement, me: &Self| k2_may_see(me.k2_text.as_deref(), abs_of(s.rel, frame), s.block.lines.len());
            if !matched[i] && ((s.block.ocr && self.ocr_stale) || (unchanged(&s, self) && k2_sees(&s, self))) {
                kept.push(s);
                continue;
            }
            // 動きの段がいまこの訳を動かしている（`MOTION_GRACE` 以内）: 動いている途中の絵は OCR が読めないことが
            // 多いので、読めなかった回に数えない（速いスクロールで、追えている訳を「2 回読めなかった」で片付けていた）。
            // 追えなくなれば動かした時刻が古くなり、ふだんどおり数える
            if !matched[i] && s.moved_at.is_some_and(|t| t.elapsed() < motion_grace()) {
                kept.push(s);
                continue;
            }
            if !matched[i] {
                s.misses += 1;
                if s.misses >= 2 {
                    event("消す", &s.text);
                    self.record(Stage::Fuse, "gone", s.id, &s.text, Some(s.rel), "misses=2".into());
                    if !self.feeder.send(Cmd::Remove { key: s.id }) {
                        return false;
                    }
                    continue;
                }
            }
            kept.push(s);
        }
        self.map.placements = kept;
        self.map.fresh = fresh;
        // 新しく読んだブロックを、観測（Observation）の形で記録に残す（見えている間は 1 回だけ）
        let fno = self.frame_no();
        for (key, b) in &self.map.fresh {
            let unit = self.map.units.entry(*key).or_default();
            unit.first_seen.get_or_insert_with(Instant::now);
            if !std::mem::replace(&mut unit.traced, true) {
                let o = Observation::from_block(b, fno, frame, self.scale);
                trace::record(&self.app, fno, Stage::Fuse, "new", *key, &b.text, Some(o.quad.bounds()), o.summary());
            }
        }
        prof.mark("draw");
        self.confirm_holds();
        self.verify();
        prof.mark("verify");
        for (id, key, b, ja) in retypeset {
            self.record(
                Stage::Present,
                "retypeset",
                key,
                &b.text,
                Some(relative(b.bounds(), frame)),
                format!("previous_id={id} scale={}", self.scale),
            );
            // The translation is scene-local here; only the glyphs/background are regenerated.
            self.show(key, &b, &ja);
        }
        if self.misreads.len() > 4096 {
            self.misreads.clear();
        }

        let mut misses: Vec<UiaBlock> = Vec::new();
        let todo: Vec<(PieceId, UiaBlock)> =
            self.map.fresh.iter().filter(|(k, _)| !self.map.gave_up(*k)).cloned().collect();
        for (key, b) in todo {
            match self.remembered(b.role, &b.text) {
                // ブロックの辺りが動いている間は描かない（止まってから描く。show の中で見る）
                Some(ja) => self.show(key, &b, &ja),
                // OCR で読んだ文が出きったと分かるまで訳を頼まない（字が少しずつ出ている途中の文）
                None if b.ocr && !self.map.units.get(&key).is_some_and(|u| u.steady()) => {
                    let reads = self.map.units.get(&key).map_or(0, |u| u.reads);
                    self.miss(key, "unsteady", &b, format!("reads={reads}"));
                }
                None => {
                    if !misses.iter().any(|m| m.role == b.role && m.text == b.text) {
                        misses.push(b);
                    }
                }
            }
        }
        // 文書の見えている所のすぐ下の段落を、一緒に先に訳しておく（スクロールしたらすぐ描ける。翻訳メモリに
        // 無い物だけ、1 回に 8 つ・8000 字まで）
        let visible = misses.len();
        if let Ok(tm) = self.tm.lock() {
            let min = crate::tm::rank(self.translator.engine());
            let mut chars = 0;
            for b in ahead {
                let n = b.text.chars().count();
                if misses.len() - visible >= MAX_PREFETCH_BLOCKS || chars + n > MAX_PREFETCH_CHARS {
                    break;
                }
                let known = tm.get(&self.app, b.role, &b.text, min).is_some();
                if !known && !misses.iter().any(|m| m.role == b.role && m.text == b.text) {
                    chars += n;
                    misses.push(b);
                }
            }
        }
        let backing_off = self.backoff_until.is_some_and(|t| Instant::now() < t);
        if !misses.is_empty() && self.inflight.is_none() && !backing_off {
            self.request(misses, visible);
        }
        self.update_waiting();
        self.keep_for_learning(&masked);
        true
    }

    /// 学習の組を貯める（設定で入れたときだけ。learn.rs）。この回に読んだ物と、窓の取り込みの絵から。
    fn keep_for_learning(&mut self, masked: &[(Rect, &'static str)]) {
        let options = crate::panel::options().learn;
        if !options.on || options.excludes(&self.app) {
            return;
        }
        let ids: Vec<PieceId> = self.map.pieces.iter().map(|p| p.id).collect();
        let moving = !self.settled();
        let Some(why) = self.sampler.due(&ids, moving) else { return };
        let Some(img) = self.wgc.as_ref().and_then(|c| c.last()) else { return };
        let frame = self.frame;
        let area = |r: &Rect| r.w as f32 * r.h as f32;
        let dirty_ratio = img.dirty.as_ref().map(|d| d.iter().map(area).sum::<f32>() / area(&img.bounds()).max(1.0));
        let containers = self.map.containers.iter().filter(|c| c.id != crate::map::ROOT).map(|c| {
            let ocr = self.map.pieces.iter().any(|p| p.container == c.id && p.block.ocr);
            (abs_of(c.clip, frame), if ocr { "ocr" } else { "uia" })
        });
        let shot = learn::Shot {
            app: &self.app,
            why,
            w: img.w,
            h: img.h,
            bgra: &img.bgra,
            origin: img.origin,
            dpi: self.scale * 96.0,
            masked,
            moving,
            dirty_ratio,
            since_ms: self.changed_at.map(|t| t.elapsed().as_millis() as u64),
            looked_uia: vec![frame],
            looked_ocr: self.ocr_area.filter(|_| !self.ocr_stale && !self.ocr_changed).into_iter().collect(),
            pieces: self.map.pieces.iter().map(|p| (p.id, &p.block, p.age)).collect(),
            containers: containers.collect(),
            chosen: self
                .map
                .placements
                .iter()
                .filter(|s| !s.paused)
                .map(|s| (abs_of(s.rel, frame), if s.block.ocr { "ocr" } else { "uia" }))
                .collect(),
        };
        learn::save(&shot, &options);
        self.record(Stage::Read, "learn_pair", 0, "", None, format!("why={why} pieces={}", ids.len()));
    }

    /// 訳の無いブロックを、画面の文脈といっしょに翻訳に頼む。`misses` の先頭 `visible` 個が見えている物、残りは
    /// 先に訳しておく物（長さの目安を付けない）。
    fn request(&mut self, misses: Vec<UiaBlock>, visible: usize) {
        self.gen += 1;
        let mut ids = HashMap::new();
        let mut blocks = Vec::new();
        for (i, b) in misses.iter().enumerate() {
            let id = i as u32 + 1;
            ids.insert(id, (b.role, b.text.clone()));
            blocks.push(ReqBlock {
                id,
                role: b.role,
                text: b.text.clone(),
                max: (i < visible).then(|| width_budget(b, self.scale)),
                ctx: false,
                ja: None,
            });
        }
        // 訳し済みのブロックを文脈として添える（用語をそろえるため。設定 `context` を切ると添えない）
        let house = jastyle::house_for(self.kind);
        let context = crate::panel::options().context;
        if let Some(tm) = self.tm.lock().ok().filter(|_| context) {
            let mut n = 0;
            for b in self.map.pieces.iter().map(|p| &p.block) {
                if n >= MAX_CONTEXT || misses.iter().any(|m| m.role == b.role && m.text == b.text) {
                    continue;
                }
                if let Some(ja) = tm
                    .get(&self.app, b.role, &b.text, crate::tm::rank(self.translator.engine()))
                    .map(|ja| jastyle::normalize(&ja, &b.text, b.role, house))
                {
                    let id = (blocks.len() + 1) as u32;
                    blocks.push(ReqBlock {
                        id,
                        role: b.role,
                        text: b.text.clone(),
                        max: None,
                        ctx: true,
                        ja: Some(ja),
                    });
                    n += 1;
                }
            }
        }
        let req =
            Request { process: self.process.clone(), title: picker::title(self.t), kind: self.kind, blocks, context };
        let ahead = ids.len() - visible;
        let note = if ahead > 0 { format!("（先に訳す {ahead} 件）") } else { String::new() };
        println!("[{}] 新しく {visible} 件を {} で訳します{note}", self.process, self.translator.engine());
        let detail = format!(
            "gen={} n={visible} prefetch={ahead} ctx={} engine={}",
            self.gen,
            req.blocks.len() - ids.len(),
            self.translator.engine()
        );
        self.record(Stage::Translate, "request", self.gen, "", None, detail);
        // 待っているブロックを覚えておく（しばらく来なければ待ちの線を出す）
        let now = Instant::now();
        for (key, b) in &self.map.fresh {
            if misses.iter().any(|m| m.role == b.role && m.text == b.text) {
                self.map.units.entry(*key).or_default().waiting.get_or_insert(Waiting { since: now, bar: None });
            }
        }
        self.inflight = Some((self.gen, ids));
        if !self.translator.submit(Job { req, gen: self.gen, reply: self.reply.clone() }) {
            self.inflight = None;
        }
    }

    /// 待ちの線を出す・片付ける。読み直しのたびに呼ぶ。
    fn update_waiting(&mut self) {
        let fresh: HashSet<PieceId> = self.map.fresh.iter().map(|(k, _)| *k).collect();
        let gone: Vec<PieceId> =
            self.map.units.iter().filter(|(k, u)| u.waiting.is_some() && !fresh.contains(k)).map(|(k, _)| *k).collect();
        for k in gone {
            self.clear_waiting(k);
        }
        // 待ちの線を切っている・訳を隠しているなら、出している線も片付ける
        if !crate::panel::options().pending || crate::panel::mode() == crate::panel::Mode::Off {
            let bars: Vec<u64> = self.map.units.values_mut().filter_map(|u| u.waiting.as_mut()?.bar.take()).collect();
            for bar in bars {
                self.feeder.send(Cmd::Remove { key: bar });
            }
            return;
        }
        let frame = self.frame;
        let scale = self.scale;
        let due: Vec<(PieceId, Rect)> = self
            .map
            .fresh
            .iter()
            .filter(|(k, _)| {
                let w = self.map.units.get(k).and_then(|u| u.waiting.as_ref());
                w.is_some_and(|w| w.bar.is_none() && w.since.elapsed() >= PENDING_AFTER)
            })
            .map(|(k, b)| (*k, relative(b.bounds(), frame)))
            .collect();
        for (key, rel) in due {
            let Ok(painted) = self.paint.painter().pending_bar(rel.w.max(1) as u32, scale) else { continue };
            let bar = PENDING_BIT | (key & !PENDING_BIT);
            if self.feeder.send(Cmd::Pending { key: bar, x: rel.x, y: rel.y + rel.h + 1, painted }) {
                if let Some(w) = self.map.units.get_mut(&key).and_then(|u| u.waiting.as_mut()) {
                    w.bar = Some(bar);
                }
            }
        }
    }

    fn clear_waiting(&mut self, key: PieceId) {
        if let Some(w) = self.map.units.get_mut(&key).and_then(|u| u.waiting.take()) {
            if let Some(bar) = w.bar {
                self.feeder.send(Cmd::Remove { key: bar });
            }
        }
    }

    fn clear_all_waiting(&mut self) {
        let keys: Vec<PieceId> = self.map.units.iter().filter(|(_, u)| u.waiting.is_some()).map(|(k, _)| *k).collect();
        for k in keys {
            self.clear_waiting(k);
        }
    }

    /// やり直し: 出している訳・吹き出し・待ちの線を消し、諦めた記録も消して、OCR も読み直す。
    fn refresh(&mut self) {
        for s in std::mem::take(&mut self.map.placements) {
            self.feeder.send(Cmd::Remove { key: s.id });
        }
        self.clear_all_waiting();
        self.map.fresh.clear();
        for u in self.map.units.values_mut() {
            u.gave_up = false;
            u.retries = 0;
        }
        self.ocr_thumb = None;
        self.backoff_until = None;
        println!("[{}] やり直します", self.process);
    }

    /// 同じ文の訳が新しく届いた（下訳 → 確定の訳）: 出している訳をその場で差し替える。
    fn replace_shown(&mut self, role: &'static str, text: &str, ja: &str) {
        let frame = self.frame;
        let mut i = 0;
        while i < self.map.placements.len() {
            let s = &self.map.placements[i];
            if s.role != role || s.text != text || s.ja == ja {
                i += 1;
                continue;
            }
            let (block, id, note, key) = (s.block.clone(), s.id, s.note, s.piece);
            if note {
                self.feeder.send(Cmd::Remove { key: id });
                self.map.placements.remove(i);
                continue;
            }
            match self.render(key, &block, ja) {
                Ok(r) => {
                    let (x, y) = (r.region.x - frame.x, r.region.y - frame.y);
                    let hover = Rect { x, y, w: r.region.w, h: r.region.h };
                    let footprint = relative(r.footprint, frame);
                    let fit = r.painted.fit.clone();
                    let container = self.map.placements[i].container;
                    let ground_px = r.painted.ground.clone();
                    if self.feeder.send(Cmd::Show { key: id, x, y, painted: r.painted, hover, top: r.top, container }) {
                        event("差し替える", text);
                        self.record(
                            Stage::Translate,
                            "replace_draft",
                            id,
                            text,
                            Some(relative(block.bounds(), frame)),
                            fit,
                        );
                        let s = &mut self.map.placements[i];
                        s.ja = ja.to_string();
                        s.region = hover;
                        s.footprint = footprint;
                        s.sample = r.pixels;
                        s.ink = keep_ink(r.ink);
                        s.recipe = r.recipe;
                        s.ground = ground_px;
                        s.careful_at = None;
                        s.drawn_at = Instant::now();
                        s.verify_until = Some(Instant::now() + VERIFY_FOR);
                    }
                    i += 1;
                }
                Err(Miss::Later) => i += 1,
                Err(_) => {
                    // 入らなくなった: 片付けて、次に読んだときに吹き出しなどで描き直す
                    self.feeder.send(Cmd::Remove { key: id });
                    self.map.placements.remove(i);
                }
            }
        }
    }

    /// 表示の設定が変わった: 出している訳を、消さずにその場で描き直す（差し替え）。入らなくなった訳と
    /// 吹き出しは片付けて、次に読んだときに改めて描く（吹き出しを切ったなら英語のまま）。
    fn restyle(&mut self) {
        for u in self.map.units.values_mut() {
            u.gave_up = false;
            u.retries = 0;
        }
        let frame = self.frame;
        let mut i = 0;
        while i < self.map.placements.len() {
            let s = &self.map.placements[i];
            if s.paused {
                i += 1;
                continue; // 下の画素が変わっている: 読み直したときに描く
            }
            let (block, ja, id, key) = (s.block.clone(), s.ja.clone(), s.id, s.piece);
            // 吹き出しと、描き方の基本を「吹き出し」に替えた訳は、片付けて次に読んだときに描き直す
            let notes = crate::panel::options().style == crate::panel::Style::Note;
            let result = if s.note || notes { Err(Miss::NoFit) } else { self.render(key, &block, &ja) };
            match result {
                Ok(r) => {
                    let (x, y) = (r.region.x - frame.x, r.region.y - frame.y);
                    let hover = Rect { x, y, w: r.region.w, h: r.region.h };
                    let footprint = relative(r.footprint, frame);
                    let container = self.map.placements[i].container;
                    let ground_px = r.painted.ground.clone();
                    if self.feeder.send(Cmd::Show { key: id, x, y, painted: r.painted, hover, top: r.top, container }) {
                        let s = &mut self.map.placements[i];
                        s.region = hover;
                        s.footprint = footprint;
                        s.sample = r.pixels;
                        s.ink = keep_ink(r.ink);
                        s.recipe = r.recipe;
                        s.ground = ground_px;
                        s.careful_at = None;
                        s.drawn_at = Instant::now();
                        s.verify_until = Some(Instant::now() + VERIFY_FOR);
                    }
                    i += 1;
                }
                Err(Miss::Later) => i += 1,
                Err(_) => {
                    self.feeder.send(Cmd::Remove { key: id });
                    self.map.placements.remove(i);
                }
            }
        }
    }

    /// 翻訳メモリの訳（いまのエンジンの質の段階以上の物）。覚えたときではなく、いまの表記の規則で整え直して出す
    /// （規則を直す前に覚えた訳も、直した規則で出す。例: 2026-10-29 より前に覚えた訳には、改行が残っている）。
    fn remembered(&self, role: &str, text: &str) -> Option<String> {
        let min = crate::tm::rank(self.translator.engine());
        let ja = self.tm.lock().ok()?.get(&self.app, role, text, min)?;
        let fixed = jastyle::normalize(&ja, text, role, jastyle::house_for(self.kind));
        (!fixed.is_empty()).then_some(fixed)
    }

    fn on_entry(&mut self, gen: u64, ids: &[u32], ja: &str, draft: bool) {
        let Some((g, map)) = &self.inflight else { return };
        if *g != gen {
            return;
        }
        let house = jastyle::house_for(self.kind);
        let mut ready = Vec::new();
        for id in ids {
            if let Some((role, text)) = map.get(id).cloned() {
                let fixed = jastyle::normalize(ja, &text, role, house);
                if fixed.is_empty() {
                    continue;
                }
                if let Ok(mut tm) = self.tm.lock() {
                    // 下訳は速いエンジンの訳として覚える（確定の訳が届けば質の段階が上の訳で上書きされる）
                    tm.put(&self.app, role, &text, &fixed, if draft { "local" } else { self.translator.engine() });
                }
                ready.push((role, text, fixed));
            }
        }
        for (role, text, fixed) in ready {
            // 下訳を出している文は、確定の訳でその場で描き直す（吹き出しは片付けて、次に読んだときに描き直す）
            self.replace_shown(role, &text, &fixed);
            let targets: Vec<(PieceId, UiaBlock)> = self
                .map
                .fresh
                .iter()
                .filter(|(k, b)| b.role == role && b.text == text && !self.map.gave_up(*k))
                .cloned()
                .collect();
            for (key, b) in targets {
                self.show(key, &b, &fixed);
            }
        }
    }

    fn on_done(&mut self, gen: u64, error: Option<String>) {
        if self.inflight.as_ref().is_some_and(|(g, _)| *g == gen) {
            self.inflight = None;
            if let Some(e) = error {
                eprintln!("[{}] 翻訳に失敗しました: {e}", self.process);
                // 失敗の文はエンジンからの返事（訳す文は入らない）。長ければ切る
                self.record(Stage::Translate, "error", gen, "", None, e.chars().take(160).collect());
                self.backoff_until = Some(Instant::now() + BACKOFF);
                self.clear_all_waiting();
            }
        }
    }

    /// 1 ブロックを描く（描く係: paint.rs）。描けなければ理由を記録に残し、諦める・数え直すをここで行う。
    fn render(&mut self, key: PieceId, b: &UiaBlock, ja: &str) -> Result<Rendered, Miss> {
        let options = crate::panel::options();
        let tries = self.map.retries(key);
        // 背景まで含む取り込み矩形ではなく、和文の実際の不透明部分だけを避ける。
        let occupied: Vec<Rect> = self
            .map
            .placements
            .iter()
            .filter(|s| s.piece != key && !s.paused && !s.note)
            .map(|s| abs_of(s.footprint, self.frame))
            .collect();
        let previous =
            self.map.placements.iter().find(|s| s.piece == key && !s.note).map(|s| abs_of(s.footprint, self.frame));
        let result = {
            let grab = |r: Rect| self.grab(r);
            // 窓の取り込みがあれば、ほかの窓に隠れていても描ける。画面から読むときは、見えている所だけ
            let visible = |r: Rect| self.wgc.is_some() || capture::visible(self.t, r);
            self.paint.block(&paint::Input {
                block: b,
                ja,
                frame: self.frame,
                scale: self.scale,
                web: self.kind == "web",
                obstacles: &self.obstacles,
                occupied: &occupied,
                previous,
                options: &options,
                tries,
                grab: &grab,
                visible: &visible,
            })
        };
        let m = match result {
            Ok(r) => return Ok(r),
            Err(m) => m,
        };
        if !m.say.is_empty() {
            debug(&b.text, m.say);
        }
        if m.code == "paint_error" {
            eprintln!("[{}] 描けません: {}", self.process, m.detail);
        }
        if m.code == "no_ink_box" {
            self.map.unit(key).retries += 1;
        }
        self.miss(key, m.code, b, m.detail);
        if m.miss == Miss::Fail {
            self.map.unit(key).gave_up = true;
        }
        Err(m.miss)
    }

    /// 1 ブロックを描いてオーバーレイに出す。いま見えていなければ何もしない（次に読んだときにやり直す）。
    fn show(&mut self, key: PieceId, b: &UiaBlock, ja: &str) {
        if !self.may_draw(key, b) {
            debug(&b.text, "辺りが動いている（止まってから描く）");
            self.miss(key, "moving", b, String::new());
            return; // 翻訳メモリに入ったので、止まってから読み直したときに描く
        }
        // 描き方の基本が「吹き出し」なら、元の英語は残して吹き出しで見せる
        let options = crate::panel::options();
        if options.style == crate::panel::Style::Note {
            return self.note(key, b, ja);
        }
        let rel_now = relative(b.bounds(), self.frame);
        let container = self.container_of(key);
        let near = |a: Rect, b: Rect| {
            (a.x - b.x).abs() <= 3 && (a.y - b.y).abs() <= 3 && (a.w - b.w).abs() <= 3 && (a.h - b.h).abs() <= 3
        };
        let scale = self.scale;
        if let Some(i) = self.map.placements.iter().position(|s| {
            !s.note && s.ja == ja && s.container == container && s.raster_scale == scale && near(s.rel, rel_now)
        }) {
            self.clear_waiting(key);
            let s = &mut self.map.placements[i];
            let (old, id) = (s.piece, s.id);
            s.piece = key;
            s.block = b.clone();
            s.text = b.text.clone();
            s.misses = 0;
            s.seen = true;
            if s.paused && self.feeder.send(Cmd::Pause { key: id, paused: false }) {
                s.paused = false;
                s.paused_at = None;
            }
            self.map.fresh.retain(|(k, _)| *k != key);
            self.map.unit(key).retries = 0;
            self.record(Stage::Present, "adopt_same", key, &b.text, Some(rel_now), format!("id={id} was={old}"));
            return;
        }
        let r = match self.render(key, b, ja) {
            Ok(r) => r,
            // 訳はもう届いているので待ちの線は消す（描けるようになったら次に読んだときに描く）
            Err(Miss::Later) => return self.clear_waiting(key),
            // English / Note は明示選択したときだけ使う。Normal は paint::block が候補探索と
            // 最小組版まで済ませて訳を返すので、ここで英語・吹き出しへ切り替えない。
            Err(Miss::NoFit) if options.fit.fallback == crate::panel::Fallback::English => {
                self.miss(key, "english", b, String::new());
                self.map.unit(key).gave_up = true;
                return self.clear_waiting(key);
            }
            Err(Miss::NoFit) if options.fit.fallback == crate::panel::Fallback::Note => return self.note(key, b, ja),
            Err(Miss::NoFit) => return self.clear_waiting(key),
            Err(Miss::Fail) => return self.clear_waiting(key),
        };
        self.clear_waiting(key);
        if let Some(dir) = std::env::var_os("KASANE_DUMP") {
            paint::dump(&std::path::PathBuf::from(dir), b, &r);
        }
        let frame = self.frame;
        self.remove_stale_at(relative(b.bounds(), frame));
        let (x, y) = (r.region.x - frame.x, r.region.y - frame.y);
        let hover = Rect { x, y, w: r.region.w, h: r.region.h };
        let footprint = relative(r.footprint, frame);
        let id = self.next_id;
        let fit = r.painted.fit.clone();
        let container = self.container_of(key);
        let ground_px = r.painted.ground.clone();
        if self.feeder.send(Cmd::Show { key: id, x, y, painted: r.painted, hover, top: r.top, container }) {
            event("描く", &b.text);
            // 描いた（ブロックの key と訳の番号を結び付ける。割り付けの中身つき）
            self.record(
                Stage::Present,
                "show",
                key,
                &b.text,
                Some(relative(b.bounds(), frame)),
                format!("id={id} {fit}"),
            );
            self.map.unit(key).last_miss = None;
            let first_seen = self.map.unit(key).first_seen;
            self.lag.shown(first_seen);
            self.next_id += 1;
            self.map.placements.push(Placement {
                id,
                piece: key,
                container,
                role: b.role,
                text: b.text.clone(),
                rel: relative(b.bounds(), frame),
                misses: 0,
                block: b.clone(),
                ja: ja.to_string(),
                region: hover,
                footprint,
                sample: r.pixels,
                ink: keep_ink(r.ink),
                recipe: r.recipe,
                careful_at: None,
                drawn_at: Instant::now(),
                raster_scale: self.scale,
                verify_until: Some(Instant::now() + VERIFY_FOR),
                paused: false,
                paused_at: None,
                moved_at: None,
                held_at: None,
                ground: ground_px,
                seen: true,
                note: false,
            });
            self.map.fresh.retain(|(k, _)| *k != key);
            self.map.unit(key).retries = 0;
        }
    }

    /// その場に描けない訳を吹き出しで見せる: 文の右上に印、マウスを乗せると下（入らなければ上）に和訳。
    fn note(&mut self, key: PieceId, b: &UiaBlock, ja: &str) {
        self.clear_waiting(key);
        let frame = self.frame;
        let Some(plan) = self.paint.note(b, ja, frame, self.scale) else {
            self.map.unit(key).gave_up = true;
            return;
        };
        let paint::NotePlan { marker, x: mx, y: my, chip, chip_x: cx, chip_y: cy, hover, rel } = plan;
        // 文の辺りの画素を覚えておく（スクロールなどで変わったら印を隠す）
        let sample = self.grab(Rect { x: hover.x + frame.x, y: hover.y + frame.y, w: hover.w, h: hover.h });
        self.remove_stale_at(rel);
        let id = self.next_id;
        let container = self.container_of(key);
        if self.feeder.send(Cmd::Note { key: id, x: mx, y: my, marker, chip_x: cx, chip_y: cy, chip, hover }) {
            self.record(Stage::Present, "note", key, &b.text, Some(rel), format!("id={id}"));
            self.next_id += 1;
            self.map.placements.push(Placement {
                id,
                piece: key,
                container,
                role: b.role,
                text: b.text.clone(),
                rel,
                misses: 0,
                block: b.clone(),
                ja: ja.to_string(),
                region: hover,
                footprint: hover,
                sample: sample.unwrap_or_default(),
                ink: Vec::new(),
                recipe: None,
                careful_at: None,
                drawn_at: Instant::now(),
                raster_scale: self.scale,
                verify_until: None,
                paused: false,
                paused_at: None,
                moved_at: None,
                held_at: None,
                ground: Vec::new(),
                seen: true,
                note: true,
            });
            self.map.fresh.retain(|(k, _)| *k != key);
            self.map.unit(key).retries = 0;
        }
    }

    /// 新しい文を `rel`（窓の枠からの相対位置）に描く前に、そこに出ている古い訳を片付ける: 今回読めなかった
    /// 訳と重なっていれば、元の文字は書き換わって消えている（新しい文字がそこにある）。
    fn remove_stale_at(&mut self, rel: Rect) {
        let stale: Vec<u64> = self
            .map
            .placements
            .iter()
            .filter(|s| !s.seen && (iou(s.rel, rel) >= 0.3 || overlaps(s.rel, rel) || overlaps(rel, s.rel)))
            .map(|s| s.id)
            .collect();
        for id in stale {
            if let Some(i) = self.map.placements.iter().position(|s| s.id == id) {
                event("消す（書き換わった）", &self.map.placements[i].text);
                let s = &self.map.placements[i];
                self.record(Stage::Fuse, "replaced_by_new", id, &s.text, Some(s.rel), String::new());
                self.feeder.send(Cmd::Remove { key: id });
                self.map.placements.remove(i);
            }
        }
    }

    /// 訳の取り込んだ範囲 `region`（窓の枠からの相対）のうち、いま取り込める所（窓の絵の中。画面から読むときは
    /// 見えている所）の画素と、その所の範囲（窓の枠からの相対）。
    fn grab_part(&self, region: Rect) -> Option<(Vec<u8>, Rect)> {
        let frame = self.frame;
        let bounds = self.wgc.as_ref().and_then(|c| c.last()).map_or(frame, |f| f.bounds());
        let part = inside(region, frame, bounds)?;
        let abs = abs_of(part, frame);
        if self.wgc.is_none() && !capture::visible(self.t, abs) {
            return None;
        }
        Some((self.grab(abs)?, part))
    }

    /// 画面の矩形 `r` の画素。窓の取り込みがあればその絵から切り出す（オーバーレイは写らない）。
    /// 無ければ画面から読むが、オーバーレイが取り込みから外れていない間は読まない（自分の訳が写るので）。
    fn grab(&self, r: Rect) -> Option<Vec<u8>> {
        if let Some(cap) = &self.wgc {
            return cap.last().and_then(|f| f.crop(r));
        }
        if !self.feeder.capture_safe() {
            return None;
        }
        let px = capture::grab(r)?;
        self.feeder.capture_safe().then_some(px)
    }

    /// 前に OCR したときから窓の取り込みの絵が変わっていて、絵が落ち着いていれば、OCR で読み直す。窓全体が
    /// 落ち着かない窓（ゲーム）でも、OCR_EVERY ごとに読む（出きったと分からない文があれば OCR_AGAIN で読み直して
    /// 確かめる: architecture-next §17.1）。
    /// UIA で読めた文字と重なる行は捨てる（UIA の方が正確）。ブラウザでは、ページの表示域の中だけ読む
    /// （タブ・アドレスバーなどブラウザ自身の部分は訳さない。表示域の中の画像の文字は読む）。
    fn read_ocr(&mut self, uia_blocks: &[UiaBlock], documents: &[Rect], covered: &[Rect], inputs: &[Rect]) {
        // 読む係の結果が届いていれば、それを使う（届くまでは前の結果のまま。読んでいる間は次を頼まない）
        if let Some(done) = self.ocr.as_mut().and_then(OcrWorker::take) {
            if let Some(job) = self.ocr_job.take() {
                self.apply_ocr(job, done, uia_blocks, documents, covered, inputs);
            }
            return;
        }
        if self.ocr_job.is_some() {
            return;
        }
        let early = std::mem::take(&mut self.early);
        let (Some(cap), Some(_)) = (self.wgc.as_ref(), self.ocr.as_ref()) else { return };
        let Some(img) = cap.last() else { return };
        let thumb = Thumb::of_cached(img, self.watch_thumb.as_ref());
        // 落ち着いた: 前の回から変わっていないか、見張りで 0.2 秒以上動いていない
        let stable = self.prev_thumb.as_ref().is_some_and(|p| p.diff(&thumb) < STABLE_DIFF)
            || (self.watch_thumb.is_some() && self.settled());
        // 早めに読む回は、変わった所が小さくても読む（大きな窓で 1 語だけ変わると、間引いた絵では 0.3% に届かない）
        let changed = early || self.ocr_thumb.as_ref().is_none_or(|o| o.diff(&thumb) >= STABLE_DIFF);
        self.prev_thumb = Some(thumb.clone());
        if !changed {
            // 前に OCR したときと同じ絵: 読んだ位置はまた当たっている
            self.ocr_stale = false;
            self.ocr_changed = false;
            return;
        }
        self.ocr_changed = true;
        let since = self.ocr_at.map(|t| t.elapsed());
        let times = |d: Duration, k: f64| d.max(Duration::from_secs_f64(self.ocr_ms * k / 1000.0));
        let unsteady = self
            .map
            .fresh
            .iter()
            .any(|(k, b)| b.ocr && !self.map.gave_up(*k) && !self.map.units.get(k).is_some_and(|u| u.steady()));
        let fast = crate::lag::all_out();
        let due = early
            || stable
            || since.is_none_or(|s| s >= if fast { times(OCR_EVERY_FAST, 3.0) } else { times(OCR_EVERY, 8.0) })
            || (unsteady
                && since.is_some_and(|s| s >= if fast { times(OCR_AGAIN_FAST, 2.0) } else { times(OCR_AGAIN, 3.0) }));
        if !due {
            return;
        }
        // 窓の中身（クライアント領域）だけ読む。題名の帯は読まない
        let client = geom::client_on_screen(self.t).unwrap_or(img.bounds());
        let area = clip(client, img.bounds());
        self.ocr_area = Some(area);
        let Some(px) = img.crop(area) else { return };
        let job = OcrJob { px, area, k2: crate::panel::options().k2 };
        let (frame, epoch) = (self.frame, self.motion_epoch);
        if self.ocr.as_mut().is_some_and(|w| w.request(job)) {
            self.ocr_job = Some(OcrPending { thumb, area, frame, stable, early, started: Instant::now(), epoch });
            self.drift = Some((0, 0));
        }
    }

    /// 読む係の結果を使う: 行を画面の座標にして、要らない行を捨て、段落にまとめて `map.ocr` にする。読んでいる間に
    /// 訳を動かした（動きの段がずらした）か窓が動いたら、読んだ位置は古いので使わない（すぐ読み直せるようにする）。
    fn apply_ocr(
        &mut self,
        job: OcrPending,
        done: OcrDone,
        uia_blocks: &[UiaBlock],
        documents: &[Rect],
        covered: &[Rect],
        inputs: &[Rect],
    ) {
        let OcrDone { px, lines, k2, ocr_ms, total_ms } = done;
        let mut lines = match lines {
            Ok(l) => l,
            Err(e) => {
                eprintln!("[{}] OCR に失敗しました: {e}", self.process);
                return;
            }
        };
        let (area, started, stable, early) = (job.area, job.started, job.stable, job.early);
        self.lag.ocr(Duration::from_secs_f64(total_ms / 1000.0));
        // 読んでいる間に訳を動かした: そろって動いたなら、読んだ位置をその分ずらして使う。そろわずに動いた・窓が
        // 動いたら、読んだ位置は古いので使わない（すぐ読み直せるようにする）
        let drift = if job.epoch == self.motion_epoch { Some((0, 0)) } else { self.drift };
        let Some(drift) = drift.filter(|_| job.frame == self.frame) else {
            self.ocr_thumb = None;
            let detail = format!("ms={total_ms:.0} moved={}", u8::from(job.epoch != self.motion_epoch));
            self.record(Stage::Read, "ocr_stale_result", 0, "", Some(relative(area, self.frame)), detail);
            return;
        };
        self.ocr_thumb = Some(job.thumb);
        self.ocr_stale = false;
        self.ocr_changed = false;
        // §25: 前に読んだときから変わった所だけを 320x192 のタイルで読んだら何枚か（窓全体なら何枚か）
        let changed = self.ocr_at.map(|t| self.calm.changed_since(t));
        let small = changed.as_ref().map(|c| change::cover_tiles(c, self.calm.cols, self.calm.rows, CELL));
        let full = crate::k2::tile_count(area.w as usize, area.h as usize, 320, 192);
        self.ocr_at = Some(started);
        self.confirm_at = Some(started + confirm());
        self.ocr_ms = ocr_ms;
        self.map.ocr_reads += 1;
        // M8: K2（NPU）で、OCR が読み落とした英語の行を拾う（拾った行は OCR の行と同じに扱う）。K2 が見た行は、
        // 日本語の所の OCR の行を捨てるのと、OCR の行の手がかり（字の上端〜下端・x 高さ）に使う
        let (mut seen, mut support): (Vec<K2Seen>, Option<Vec<K2Seen>>) = (Vec::new(), None);
        if let Some(r) = k2 {
            self.record(Stage::Read, "k2", 0, "", Some(relative(area, self.frame)), r.detail);
            lines.extend(r.extra);
            (seen, support) = (r.seen, r.support);
        }
        if std::env::var_os("KASANE_TICK_DEBUG").is_some() {
            eprintln!(
                "[prof] read_ocr (読む係): ocr={ocr_ms:.0} k2+r1={:.0} ms・頼んでから {:.0} ms ({}x{})",
                total_ms - ocr_ms,
                started.elapsed().as_secs_f64() * 1000.0,
                area.w,
                area.h
            );
        }
        for s in seen.iter_mut().chain(support.iter_mut().flatten()) {
            s.move_by(area.x, area.y);
        }
        self.k2_text = support.as_ref().map(|s| s.iter().map(|k| k.rect).collect());
        // 画面の座標にして、UIA と重なる行・英語でない行を捨てる（捨てた理由ごとに数えて、判定の記録に残す）
        let total = lines.len();
        // 英字が少ない・コード・入力欄とパスワード欄（ユーザーが打った文字は訳さない）・UIA と重なる・UIA で読めて
        // 訳さない所・ページの外・K2 が日本語と言った所・K2 が字を見なかった所
        let mut dropped = [0usize; 8];
        let lines: Vec<ocr::Line> = lines
            .into_iter()
            .map(|mut l| {
                l.rect.x += area.x;
                l.rect.y += area.y;
                l
            })
            .filter(|l| {
                let reason = if l.text.chars().filter(|c| c.is_ascii_alphabetic()).count() < 2
                    || ocr::looks_like_value(&l.text)
                {
                    Some(0)
                } else if ocr::looks_like_code(&l.text) {
                    Some(1)
                } else if inputs.iter().any(|r| overlaps(*r, l.rect)) {
                    Some(2)
                } else if uia_blocks.iter().any(|b| b.lines.iter().any(|r| overlaps(*r, l.rect))) {
                    Some(3)
                } else if covered.iter().any(|r| overlaps(*r, l.rect)) {
                    Some(4)
                } else if self.kind == "web" && !documents.is_empty() && !documents.iter().any(|d| overlaps(*d, l.rect))
                {
                    Some(5)
                } else if on_japanese(&seen, l.rect) {
                    Some(6)
                } else if support.as_deref().is_some_and(|s| without_text(s, l)) {
                    Some(7)
                } else {
                    None
                };
                if let Some(k) = reason {
                    dropped[k] += 1;
                }
                reason.is_none()
            })
            .collect();
        // 1 行が 2 つに分かれた所をつなぐ: 同じ K2 の行に乗る切れ端と、小文字で続く切れ端
        let (lines, joined_k2) = join_on_k2_lines(lines, &seen);
        let (lines, joined_px) = join_by_pixels(lines, &px, area);
        let (lines, joined_case) = ocr::join_row_continuations(lines);
        let detail = format!(
            "lines={total} kept={} few_letters={} code={} input={} uia={} covered={} outside_page={} k2_japanese={} \
             k2_no_text={} joined={} ms={ocr_ms:.0} stable={} early={} waited={} changed_tiles={} full_tiles={full}",
            lines.len(),
            dropped[0],
            dropped[1],
            dropped[2],
            dropped[3],
            dropped[4],
            dropped[5],
            dropped[6],
            dropped[7],
            joined_k2 + joined_px + joined_case,
            u8::from(stable),
            u8::from(early),
            self.early_at.filter(|_| early).map_or(0, |t| started.duration_since(t).as_millis()),
            small.map_or("-".to_string(), |n| n.to_string())
        );
        self.record(Stage::Read, "ocr", 0, "", Some(relative(area, self.frame)), detail);
        let frame = self.frame;
        let client = relative(area, frame);
        let before: HashSet<&str> = self.map.ocr.iter().map(|b| b.text.as_str()).collect();
        let before: HashSet<String> = before.into_iter().map(str::to_string).collect();
        // Web ページ（UIA の文書が読めず OCR で読むとき。Firefox など）は、リンクの色などで 1 行が枠に分かれるので、
        // 先に同じ行の枠をつないでから段落にまとめる
        let groups =
            if self.kind == "web" && documents.is_empty() { ocr::group_web(&lines) } else { ocr::group(&lines) };
        self.map.ocr = groups
            .iter()
            .map(|g| UiaBlock {
                role: "line",
                text: ocr::join(g),
                lines: g.iter().map(|l| relative(l.rect, frame)).collect(),
                font: None,
                fg: None,
                bg: None,
                ocr: true,
                clip: Some(client),
                hints: if seen.is_empty() {
                    Vec::new()
                } else {
                    g.iter().map(|l| hint_for(&seen, l.rect).map(|s| s.hint(frame))).collect()
                },
            })
            .collect();
        // 読んでいる間にそろって動いた分、読んだ位置をずらす（K2 の手がかりは形ごとずらせないので、この回は使わない）
        if drift != (0, 0) {
            for b in &mut self.map.ocr {
                for r in &mut b.lines {
                    r.x += drift.0;
                    r.y += drift.1;
                }
                b.hints.clear();
            }
            for r in self.k2_text.iter_mut().flatten() {
                r.x += drift.0;
                r.y += drift.1;
            }
        }
        // 早めに読んで新しい文が無ければ、次に早めに読むまでの間を延ばす
        let found = self.map.ocr.iter().any(|b| !before.contains(&b.text));
        if early {
            self.early_misses = if found { 0 } else { self.early_misses + 1 };
        }
        if std::env::var_os("KASANE_DEBUG").is_some() {
            eprintln!(
                "  （OCR {} 行 → {} 個、{:.0} ms）",
                lines.len(),
                self.map.ocr.len(),
                started.elapsed().as_secs_f64() * 1000.0
            );
        }
    }

    /// 待っている訳（`HOLD_FOR`）を、待ち始めてから OCR で読み直して同じ文が同じ所に読めていれば、消さずにその場で
    /// 描き直す（同じ番号で差し替えるので、オーバーレイでは消えずに入れ替わる）。
    fn confirm_holds(&mut self) {
        if self.ocr_stale {
            return;
        }
        let read = self.ocr_at;
        let due: Vec<usize> = (0..self.map.placements.len())
            .filter(|&i| {
                let s = &self.map.placements[i];
                s.seen && !s.paused && s.held_at.zip(read).is_some_and(|(h, r)| r > h)
            })
            .collect();
        for i in due {
            self.map.placements[i].held_at = None;
            let (id, key, text) = {
                let s = &self.map.placements[i];
                (s.id, s.piece, s.block.text.clone())
            };
            let rel = relative(self.map.placements[i].block.bounds(), self.frame);
            if let Some(fit) = self.redraw(i) {
                self.record(Stage::Present, "hold_redraw", key, &text, Some(rel), format!("id={id} {fit}"));
            }
        }
    }

    /// 描いたばかりの訳の背景を確かめ直し、描いたときと変わっていたら描き直す。
    /// 隠している訳（下の元の字が変わった）は、窓か訳の辺りが落ち着いていれば（隠してから時間がたっていれば）
    /// 確かめて、戻すか描き直す。
    fn verify(&mut self) {
        let now = Instant::now();
        let frame = self.frame;
        let settled = self.settled();
        for i in 0..self.map.placements.len() {
            let s = &self.map.placements[i];
            let paused = s.paused;
            let calm = || {
                settled
                    || self.calm.still(abs_of(s.rel, frame), settle())
                    || s.paused_at.is_none_or(|t| t.elapsed() >= RETRY_FOR)
            };
            if paused && (!calm() || (s.block.ocr && self.ocr_stale)) {
                continue;
            }
            if !paused {
                if self.map.placements[i].note {
                    continue; // 吹き出しは元の文字を消していないので確かめ直さない
                }
                let Some(until) = self.map.placements[i].verify_until else { continue };
                if now >= until {
                    self.map.placements[i].verify_until = None;
                    continue;
                }
            }
            let Some((now_px, part)) = self.grab_part(self.map.placements[i].region) else { continue };
            // 入れ物の見えている所だけで比べる（ほとんど見えていなければ、今回は決めない）
            let s = &self.map.placements[i];
            let view = relative(area_of(s, frame), frame);
            let Some(c) = compare(s, &now_px, part, view) else { continue };
            let whole = part == s.region;
            let same = !c.text_changed();
            // 今回読めなかった文（書き換わった・消えた）は、描き直さず隠したままにする（やがて消える）。
            // 古い訳を新しい文字の上に描き直すと、新しい訳と重なって残る。OCR の文は、読んでから絵が変わって
            // いれば、読めたことにしない（前の OCR の結果と突き合わせただけ）
            let seen = s.seen && !(s.block.ocr && self.ocr_changed);
            if !same && !seen {
                continue;
            }
            // 訳の下（元の文字の箱の外）に新しい字がある: そのまま戻すと字に重なる。隠してから読み直していれば、新しい字を
            // 避けて置き直す（読み直すまでは隠したまま）
            if !s.note && covers_new_text(s, &now_px, part) {
                let read_since = paused && s.paused_at.zip(self.ocr_at).is_some_and(|(p, o)| o > p);
                // 読み直しで同じ文が読めた（`seen`）ときだけ置き直す。文が変わった（次の行と 1 つの段落になった）なら、
                // 新しい訳に替わるので置き直さない（置き直した古い訳が、消えていく間に英文と重なって見えた）
                if read_since && !self.ocr_stale && seen {
                    let (id, key, text) = (s.id, s.piece, s.block.text.clone());
                    let rel = relative(s.block.bounds(), frame);
                    if let Some(fit) = self.redraw(i) {
                        let detail = format!("id={id} was_paused=true changed=covered {fit}");
                        self.record(Stage::Present, "verify_redraw", key, &text, Some(rel), detail);
                    }
                }
                continue;
            }
            if s.note || (same && !c.ground_changed()) {
                // 吹き出しの印は背景に関係なく戻せる（辺りの画素だけ覚え直す）
                let s = &mut self.map.placements[i];
                if paused && self.feeder.send(Cmd::Pause { key: s.id, paused: false }) {
                    s.paused = false;
                    s.paused_at = None;
                    // 覚え直すのは、範囲が全部取り込めたときだけ（描いたときの画素と大きさがそろうように）
                    if whole {
                        s.sample = now_px;
                    }
                }
                continue;
            }
            let (id, key, text, rel) = (s.id, s.piece, s.block.text.clone(), relative(s.block.bounds(), frame));
            // 字は同じで地だけが変わった: 地だけをすぐの地に作り直す（隠していたら戻す）
            if same && self.reground(i, false) {
                self.ground_redraws += 1;
                let s = &mut self.map.placements[i];
                if paused && self.feeder.send(Cmd::Pause { key: s.id, paused: false }) {
                    s.paused = false;
                    s.paused_at = None;
                }
                continue;
            }
            let why = if same { "ground" } else { "text" };
            if let Some(fit) = self.redraw(i) {
                debug(&text, "背景が変わったので描き直す");
                let detail = format!("id={id} was_paused={paused} changed={why} {fit}");
                self.record(Stage::Present, "verify_redraw", key, &text, Some(rel), detail);
            }
        }
    }
}

/// 依頼の id → (役割, 原文)
type IdMap = HashMap<u32, (&'static str, String)>;

/// 字のある升（出している訳・OCR の行の上）。升は間引いた絵（幅 `tw`・高さ `th`）の 4 x 4 画素 = 16 px、窓の左上は画面の
/// `origin`。並びは行の順。
fn text_cells(map: &Map, frame: Rect, origin: (i32, i32), tw: usize, th: usize) -> Vec<bool> {
    let (cols, rows) = (tw.div_ceil(4), th.div_ceil(4));
    let mut mask = vec![false; cols * rows];
    let rects = map
        .placements
        .iter()
        .map(|s| abs_of(s.region, frame))
        .chain(map.ocr.iter().flat_map(|b| b.lines.iter().map(|r| abs_of(*r, frame))));
    for r in rects {
        let (x0, y0) = (r.x - origin.0, r.y - origin.1);
        let col = |v: i32| (v.max(0) / CELL).min(cols as i32 - 1) as usize;
        let row = |v: i32| (v.max(0) / CELL).min(rows as i32 - 1) as usize;
        if x0 + r.w <= 0 || y0 + r.h <= 0 {
            continue;
        }
        for y in row(y0)..=row(y0 + r.h - 1) {
            for x in col(x0)..=col(x0 + r.w - 1) {
                mask[y * cols + x] = true;
            }
        }
    }
    mask
}

/// 窓の枠からの相対位置で覚えたブロックを、画面の座標に戻す。
fn shift(b: &UiaBlock, dx: i32, dy: i32) -> UiaBlock {
    let mut b = b.clone();
    b.move_lines(dx, dy);
    if let Some(c) = b.clip.as_mut() {
        c.x += dx;
        c.y += dy;
    }
    b
}

/// OCR の行を、字として裏付ける K2 の行の点数の下限（行として使う `k2::MIN_SCORE` より低くてよい）
const K2_SUPPORT_SCORE: f32 = 0.3;
/// K2 が確かに字を見られる OCR の行の高さ（px）。K2 は x 高さ 4〜24 px を受け持つ（model-design.md）。OCR の行の高さは
/// x 高さの 1〜1.9 倍（小文字だけの行〜大文字と g・p・y のある行）なので、8〜24 px なら x 高さは 4〜24 px に入る
const K2_SURE_LINE_H: (i32, i32) = (8, 24);
/// 読めなかった訳を「下の画素が描いたときと同じ」で残すとき、K2 が字を見たかも確かめる、元の 1 行の高さ（px）。
/// 行の高さが x 高さの 1.9 倍までなら、x 高さ 24 px（K2 の受け持ちの上限）は 45 px まで
const K2_RESCUE_LINE_H: (i32, i32) = (8, 45);

/// K2 が見つけた行（点数 ≥ `k2::MIN_SCORE`）。座標は OCR の行と同じ。
#[derive(Clone, Copy, Debug)]
pub struct K2Seen {
    /// 四辺形の外接矩形
    pub rect: Rect,
    pub script: crate::k2::decode::Script,
    pub x_height: f32,
    pub geometry: Option<crate::geom::LineGeometry>,
}

impl K2Seen {
    fn move_by(&mut self, dx: i32, dy: i32) {
        self.rect.x += dx;
        self.rect.y += dy;
        self.geometry = self.geometry.map(|g| g.translated(dx as f32, dy as f32));
    }

    fn hint(self, frame: Rect) -> LineHint {
        LineHint {
            bounds: relative(self.rect, frame),
            x_height: self.x_height,
            geometry: self.geometry.map(|g| g.translated(-(frame.x as f32), -(frame.y as f32))),
        }
    }
}

/// `k2_reread` の結果。
pub struct K2Read {
    /// 読み直して拾えた OCR の行
    pub extra: Vec<ocr::Line>,
    /// K2 が見た行
    pub seen: Vec<K2Seen>,
    /// K2 が字を見た所（点数 ≥ `K2_SUPPORT_SCORE`。どの書きでも）。K2 が使えなかったときは None
    pub support: Option<Vec<K2Seen>>,
    /// 判定の記録の詳しさ（文字を含まない）
    pub detail: String,
}

/// Resize candidates must still overlap the old instance, not merely share its text.
fn resize_overlap(a: Rect, b: Rect) -> bool {
    let smaller = rect_area(a).min(rect_area(b));
    smaller > 0 && rect_area(clip(a, b)) * 2 >= smaller
}

fn rect_area(r: Rect) -> i64 {
    r.w.max(0) as i64 * r.h.max(0) as i64
}

/// OCR の行が、K2 が日本語と言った所にあるか: 行の面積の半分以上が日本語の行に入り、英語の行とは重ならない。
/// 英語の OCR は、日本語の字をでたらめな英字に読む（訳すと、日本語の上に意味の無い訳が出る）。
pub fn on_japanese(seen: &[K2Seen], r: Rect) -> bool {
    use crate::k2::decode::Script;
    seen.iter().any(|s| s.script == Script::Japanese && rect_area(clip(s.rect, r)) * 2 >= rect_area(r))
        && !seen.iter().any(|s| s.script == Script::Latin && overlaps(s.rect, r))
}

/// OCR の行と同じ所の、K2 の英語の行（OCR の行の面積の半分以上が重なる物のうち、いちばん重なる物）。
fn hint_for(seen: &[K2Seen], r: Rect) -> Option<&K2Seen> {
    hint_index(seen, r).map(|i| &seen[i])
}

fn hint_index(seen: &[K2Seen], r: Rect) -> Option<usize> {
    use crate::k2::decode::Script;
    seen.iter()
        .enumerate()
        .filter(|(_, s)| s.script == Script::Latin)
        .map(|(i, s)| (rect_area(clip(s.rect, r)), i))
        .filter(|(a, _)| *a > 0 && a * 2 >= rect_area(r))
        .max_by_key(|(a, _)| *a)
        .map(|(_, i)| i)
}

/// 同じ K2 の英語の行に乗っている OCR の行を、左から 1 つにつなぐ。Windows の OCR は、引用符のあとの空白などで 1 行を
/// 2 つに分けることがある（「…New World!"」と「In the alley…」）。分かれたまま訳すと、文の途中で切れた訳が隣や下の行に
/// 重なって出る。K2 は、x 高さ 1 つぶんより広い隙間ではつながないので、同じ行に並んだ別の札はつながない。
pub fn join_on_k2_lines(lines: Vec<ocr::Line>, seen: &[K2Seen]) -> (Vec<ocr::Line>, usize) {
    if seen.is_empty() {
        return (lines, 0);
    }
    let mut out: Vec<(Option<usize>, ocr::Line)> = Vec::new();
    let mut sorted: Vec<(Option<usize>, ocr::Line)> =
        lines.into_iter().map(|l| (hint_index(seen, l.rect), l)).collect();
    sorted.sort_by_key(|(_, l)| (l.rect.x, l.rect.y));
    let mut joined = 0;
    for (k, l) in sorted {
        match out.iter_mut().find(|(j, _)| k.is_some() && *j == k) {
            Some((_, a)) => {
                a.text = format!("{} {}", a.text.trim_end(), l.text.trim_start());
                a.rect = ocr::union(a.rect, l.rect);
                joined += 1;
            }
            None => out.push((k, l)),
        }
    }
    (out.into_iter().map(|(_, l)| l).collect(), joined)
}

/// 字の列とみなす、地（帯の明るさの中央値）からの明るさの差
const INK_CONTRAST: f32 = 48.0;

fn same_line_by_pixels(px: &[u8], pw: usize, a: Rect, b: Rect) -> bool {
    let (y0, y1) = (a.y.max(b.y).max(0), (a.y + a.h).min(b.y + b.h));
    let band = y1 - y0;
    let ph = (px.len() / 4 / pw.max(1)) as i32;
    if band * 10 < a.h.min(b.h) * 6 || b.x < a.x + a.w || y1 > ph || b.x + b.w > pw as i32 || a.x < 0 {
        return false;
    }
    let (x0, x1) = (a.x as usize, (b.x + b.w) as usize);
    let luma = |x: usize, y: usize| {
        let p = &px[(y * pw + x) * 4..];
        0.114 * p[0] as f32 + 0.587 * p[1] as f32 + 0.299 * p[2] as f32
    };
    let mut sample: Vec<f32> = (y0 as usize..y1 as usize)
        .flat_map(|y| (x0..x1).step_by(2).map(move |x| (x, y)))
        .map(|(x, y)| luma(x, y))
        .collect();
    sample.sort_by(f32::total_cmp);
    let ground = sample[sample.len() / 2];
    let ink: Vec<bool> =
        (x0..x1).map(|x| (y0 as usize..y1 as usize).any(|y| (luma(x, y) - ground).abs() > INK_CONTRAST)).collect();
    // 字のない列の続き（両側が字の物だけ）を、範囲 [from, to) の中で
    let runs = |from: usize, to: usize| {
        let mut out = Vec::new();
        let (mut start, mut seen_ink) = (None, false);
        for x in from..to {
            match (ink[x - x0], start) {
                (true, Some(s)) => {
                    if seen_ink {
                        out.push(x - s);
                    }
                    start = None;
                    seen_ink = true;
                }
                (true, None) => seen_ink = true,
                (false, None) => start = Some(x),
                (false, Some(_)) => {}
            }
        }
        out
    };
    let mut inside = runs(x0, (a.x + a.w) as usize);
    inside.extend(runs(b.x as usize, x1));
    inside.sort_unstable();
    let normal = if inside.len() >= 3 { inside[inside.len() * 9 / 10] as f32 } else { 0.0 }.max(0.3 * band as f32);
    let between = runs(x0, x1).into_iter().max().unwrap_or(0) as f32;
    between <= (2.2 * normal).min(band as f32)
}

/// 同じ高さに並ぶ OCR の行のうち、画素で見て隙間がふつうの字の間隔ほどしかない物を、左から 1 つにつなぐ
/// （`same_line_by_pixels`）。`px` は `area` の絵、行は画面の座標。
pub fn join_by_pixels(lines: Vec<ocr::Line>, px: &[u8], area: Rect) -> (Vec<ocr::Line>, usize) {
    let mut sorted = lines;
    sorted.sort_by_key(|l| (l.rect.y + l.rect.h / 2, l.rect.x));
    let local = |r: Rect| Rect { x: r.x - area.x, y: r.y - area.y, ..r };
    let mut out: Vec<ocr::Line> = Vec::new();
    let mut joined = 0;
    for l in sorted {
        // 同じ高さで、すぐ左にある行（右端がいちばん近い物）
        let left = out
            .iter_mut()
            .rev()
            .take(8)
            .filter(|a| {
                let overlap = (a.rect.y + a.rect.h).min(l.rect.y + l.rect.h) - a.rect.y.max(l.rect.y);
                overlap * 10 >= a.rect.h.min(l.rect.h) * 6 && a.rect.x + a.rect.w <= l.rect.x
            })
            .max_by_key(|a| a.rect.x + a.rect.w);
        match left {
            Some(a)
                if l.rect.x - (a.rect.x + a.rect.w) <= 3 * a.rect.h.max(l.rect.h)
                    && same_line_by_pixels(px, area.w as usize, local(a.rect), local(l.rect)) =>
            {
                a.text = format!("{} {}", a.text.trim_end(), l.text.trim_start());
                a.rect = ocr::union(a.rect, l.rect);
                joined += 1;
            }
            _ => out.push(l),
        }
    }
    (out, joined)
}

/// K2 が字を見なかった所の OCR の行か（K2 を使えた回だけ。`support` は K2 が字を見た所）。英語・日本語の行と重ならず、
/// ほかの書きの行と重なっても英字が字の半分に満たない物（ゲージ・模様を字に読んだ: 「I —•••VVØØØC—U••」）。
/// K2 が受け持つ字の大きさ（x 高さ 4〜24 px）の外の行は、K2 が見落としうるので捨てない: 行の高さが 8〜24 px の行だけを見る
/// （高 DPI の大きな見出し・とても小さい字は、OCR の行のまま残す）。
pub fn without_text(support: &[K2Seen], l: &ocr::Line) -> bool {
    use crate::k2::decode::Script;
    if !(K2_SURE_LINE_H.0..=K2_SURE_LINE_H.1).contains(&l.rect.h) {
        return false;
    }
    // 英字 3 字以下の短い語（アイコンに挟まれた「› PC ›」・「OK」）は、K2 が見落とすことがあるので残す（モデル側
    // 2026-10-30: 本物の窓で K2 v6 が覆わない英語の行は 50 本中 1 本、その 1 本がこの形）。1 字以下は前の決まりで捨てている
    if l.text.chars().filter(|c| c.is_ascii_alphabetic()).count() <= 3 {
        return false;
    }
    let words = support.iter().filter(|s| overlaps(s.rect, l.rect));
    let mut other = false;
    for s in words {
        match s.script {
            Script::Latin | Script::Japanese => return false,
            Script::Other => other = true,
        }
    }
    let shown: Vec<char> = l.text.chars().filter(|c| !c.is_whitespace()).collect();
    let letters = shown.iter().filter(|c| c.is_ascii_alphabetic()).count();
    !other || letters * 2 < shown.len()
}

/// 元の文字の箱 `src`（画面の座標、`lines` 行）に、最後に読んだ回の K2 が字を見たか（`k2_text`）。K2 を使えなかった回
/// （None）と、K2 が見られない大きさの字（1 行の高さが `K2_RESCUE_LINE_H` の外。大きな見出しは K2 が見落とす）は true。
fn k2_may_see(k2_text: Option<&[Rect]>, src: Rect, lines: usize) -> bool {
    let line_h = src.h / lines.max(1) as i32;
    !(K2_RESCUE_LINE_H.0..=K2_RESCUE_LINE_H.1).contains(&line_h)
        || k2_text.is_none_or(|t| t.iter().any(|k| clip(*k, src).w > 0 && clip(*k, src).h > 0))
}

/// 四辺形の外接矩形（px は切り上げ・切り下げ）。
fn quad_bounds(q: &[[f32; 2]; 4]) -> Rect {
    let (x0, x1) = (q.iter().map(|p| p[0]).fold(f32::MAX, f32::min), q.iter().map(|p| p[0]).fold(f32::MIN, f32::max));
    let (y0, y1) = (q.iter().map(|p| p[1]).fold(f32::MAX, f32::min), q.iter().map(|p| p[1]).fold(f32::MIN, f32::max));
    let (x0, y0) = (x0.floor() as i32, y0.floor() as i32);
    Rect { x: x0, y: y0, w: x1.ceil() as i32 - x0, h: y1.ceil() as i32 - y0 }
}

/// M8: K2（NPU）で窓の中身の行を見つけ、OCR の行と重ならない英語（ラテン）の行だけを読み直す（模様の上の字・飾りの字・
/// 小さな札など、窓全体の OCR が読み落とした所）。まず R1（NPU。1 行 1〜2 ms）で読み、自信の無い行だけ切り出して
/// OCR で読む。座標は `px`（`area` の大きさ）の中。K2 が開いていない・ほかの窓が使っている途中なら None（次の OCR の
/// 回に）。記録の詳しさは文字を含まない。
pub fn k2_reread(engine: &Ocr, px: &[u8], area: Rect, read: &[ocr::Line]) -> Option<K2Read> {
    use crate::k2::decode::Script;
    let started = Instant::now();
    let (found, t) = match crate::k2::detect_wait(px, area.w as usize, area.h as usize)? {
        Ok(r) => r,
        Err(e) => {
            return Some(K2Read { extra: Vec::new(), seen: Vec::new(), support: None, detail: format!("error={e}") })
        }
    };
    let lines: Vec<_> = found.iter().filter(|l| l.score >= crate::k2::MIN_SCORE).collect();
    let as_seen = |l: &&crate::k2::decode::Line| K2Seen {
        rect: quad_bounds(&l.quad_window),
        script: l.script,
        x_height: l.x_height_window,
        geometry: {
            let g = crate::geom::LineGeometry { quad: crate::geom::Quad(l.quad_window), baseline: l.baseline_window };
            g.plane().map(|_| g)
        },
    };
    let seen: Vec<K2Seen> = lines.iter().map(as_seen).collect();
    let support: Vec<K2Seen> = found.iter().filter(|l| l.score >= K2_SUPPORT_SCORE).map(|l| as_seen(&l)).collect();
    let count = |s: Script| lines.iter().filter(|l| l.script == s).count();
    let bounds = Rect { x: 0, y: 0, w: area.w, h: area.h };
    // 読み落とし: ラテンの行で、OCR のどの行とも重ならない物。点数の高い順に、重なる候補は 1 つにする
    // （x 高さ、OCR に見せる切り出し、行の外接矩形、R1 に渡す行）
    let mut missed: Vec<(f32, Rect, Rect, crate::k2::ReadLine)> = Vec::new();
    let mut candidates: Vec<_> = lines.iter().filter(|l| l.script == Script::Latin).collect();
    candidates.sort_by(|a, b| b.score.total_cmp(&a.score));
    for l in candidates {
        let xs = l.quad_window.map(|p| p[0]);
        let ys = l.quad_window.map(|p| p[1]);
        let (x0, x1) = (xs.iter().copied().fold(f32::MAX, f32::min), xs.iter().copied().fold(f32::MIN, f32::max));
        let (y0, y1) = (ys.iter().copied().fold(f32::MAX, f32::min), ys.iter().copied().fold(f32::MIN, f32::max));
        let core = Rect { x: x0 as i32, y: y0 as i32, w: (x1 - x0).ceil() as i32, h: (y1 - y0).ceil() as i32 };
        if core.w <= 0 || core.h <= 0 || read.iter().any(|o| overlaps(o.rect, core)) {
            continue;
        }
        // OCR に字の周りの地も見せる（左右 1 x、上下 0.6 x。4 px 以上）
        let pad = l.x_height_window.max(4.0);
        let roi = clip(
            Rect {
                x: (x0 - pad) as i32,
                y: (y0 - 0.6 * pad) as i32,
                w: (x1 - x0 + 2.0 * pad).ceil() as i32,
                h: (y1 - y0 + 1.2 * pad).ceil() as i32,
            },
            bounds,
        );
        if roi.w < 8 || roi.h < 6 || missed.iter().any(|(_, r, _, _)| overlaps(*r, core)) {
            continue;
        }
        missed.push((l.x_height_window, roi, core, crate::k2::ReadLine::of(l)));
        if missed.len() == K2_MAX_R1 {
            break;
        }
    }
    let mut extra = Vec::new();
    // R1 で読む（K2 と同じ検出器。ほかの窓が使っている途中・R1 が無ければ、全部 OCR で）
    let (mut by_r1, mut r1_ms) = (0, 0.0);
    let mut rest = Vec::new();
    let r1_started = Instant::now();
    let ask: Vec<crate::k2::ReadLine> = missed.iter().map(|m| m.3).collect();
    match (!ask.is_empty()).then(|| crate::k2::read_wait(px, area.w as usize, area.h as usize, &ask)).flatten() {
        Some(Ok(readings)) => {
            r1_ms = r1_started.elapsed().as_secs_f64() * 1000.0;
            for (m, r) in missed.iter().zip(readings) {
                if r.sure_english() {
                    extra.push(ocr::Line { text: r.text.trim().to_string(), rect: m.2 });
                    by_r1 += 1;
                } else {
                    rest.push(*m);
                }
            }
        }
        _ => rest = missed.clone(),
    }
    for &(xh, roi, _, _) in rest.iter().take(K2_MAX_REREADS) {
        // x 高さが 14 px ほどになるまで大きくして読む（Windows の OCR は、切り出した小さい字をほとんど読まない。
        // 合成のタイル 6 枚で、読み落とし 29 行のうち読めたのは そのまま 2 行・7 px まで 9 行・14 px まで 15 行）
        let k = ((K2_REREAD_X_HEIGHT / xh).ceil() as i32).clamp(1, 4);
        let crop = scaled_crop(px, area.w as usize, roi, k);
        let Ok(found) = engine.read(&crop, (roi.w * k) as u32, (roi.h * k) as u32) else { continue };
        extra.extend(
            found
                .into_iter()
                .map(|mut l| {
                    l.rect =
                        Rect { x: roi.x + l.rect.x / k, y: roi.y + l.rect.y / k, w: l.rect.w / k, h: l.rect.h / k };
                    l
                })
                .filter(|l| !read.iter().any(|o| overlaps(o.rect, l.rect))),
        );
    }
    let detail = format!(
        "tiles={} tile={}x{} npu_ms={:.0} decode_ms={:.1} lines={} latin={} japanese={} other={} missed={} r1={by_r1} \
         r1_ms={r1_ms:.1} reread={} ms={:.0}",
        t.tiles,
        t.tile.0,
        t.tile.1,
        t.npu_ms,
        t.decode_ms,
        lines.len(),
        count(Script::Latin),
        count(Script::Japanese),
        count(Script::Other),
        missed.len(),
        extra.len() - by_r1,
        started.elapsed().as_secs_f64() * 1000.0
    );
    Some(K2Read { extra, seen, support: Some(support), detail })
}

/// BGRA の絵（幅 `w`）から `r` を切り出し、縦横 `k` 倍にする（画素をそのまま繰り返す）。
fn scaled_crop(px: &[u8], w: usize, r: Rect, k: i32) -> Vec<u8> {
    let (k, rw, rh) = (k as usize, r.w as usize, r.h as usize);
    let mut out = Vec::with_capacity(rw * rh * k * k * 4);
    for y in 0..rh * k {
        let row = (r.y as usize + y / k) * w + r.x as usize;
        for x in 0..rw * k {
            let i = (row + x / k) * 4;
            out.extend_from_slice(&px[i..i + 4]);
        }
    }
    out
}

/// 行の矩形 `lines` のどれかが、UIA で読めた文字の矩形 `uia` のどれかと重なっているか（`overlaps`）。
fn under_uia(lines: &[Rect], uia: &[Rect]) -> bool {
    lines.iter().any(|l| uia.iter().any(|u| overlaps(*u, *l)))
}

/// OCR の行が UIA の矩形と重なっているか（行の中心が UIA の矩形の中、または面積の半分以上が重なる）。
fn overlaps(uia: Rect, line: Rect) -> bool {
    let (cx, cy) = (line.x + line.w / 2, line.y + line.h / 2);
    let inside = cx >= uia.x && cx < uia.x + uia.w && cy >= uia.y && cy < uia.y + uia.h;
    let c = clip(uia, line);
    inside || (c.w * c.h) * 2 >= line.w * line.h
}

/// 絵が落ち着いたとみなす変化の割合（カーソルの点滅くらいは無視する）。
const STABLE_DIFF: f32 = 0.003;

/// 変化の検出用に間引いた灰色の絵（4 px ごと）。
#[derive(Clone)]
struct Thumb {
    /// どのフレームから作ったか（同じフレームなら作り直さない）
    frame_id: u64,
    w: u32,
    h: u32,
    px: Vec<u8>,
}

impl Thumb {
    fn of(f: &crate::wgc::Frame) -> Self {
        let (w, h) = (f.w / 4, f.h / 4);
        let mut px = Vec::with_capacity((w * h) as usize);
        for y in 0..h {
            for x in 0..w {
                let i = (((y * 4) * f.w + x * 4) * 4) as usize;
                let (b, g, r) = (f.bgra[i] as u32, f.bgra[i + 1] as u32, f.bgra[i + 2] as u32);
                px.push(((b * 29 + g * 150 + r * 77) >> 8) as u8);
            }
        }
        Self { frame_id: f.id, w, h, px }
    }

    /// フレーム `f` の間引いた絵。`cached` が同じフレームから作った物なら、それを使う（見張りが作った物を、
    /// 読み直しの OCR でも使う）。
    fn of_cached(f: &crate::wgc::Frame, cached: Option<&Thumb>) -> Self {
        cached
            .filter(|t| t.frame_id == f.id && (t.w, t.h) == (f.w / 4, f.h / 4))
            .cloned()
            .unwrap_or_else(|| Thumb::of(f))
    }

    /// 違う画素の割合（大きさが違えば 1）。
    fn diff(&self, o: &Thumb) -> f32 {
        if (self.w, self.h) != (o.w, o.h) || self.px.is_empty() {
            return 1.0;
        }
        let n = self.px.iter().zip(&o.px).filter(|(a, b)| (**a as i32 - **b as i32).abs() > 24).count();
        n as f32 / self.px.len() as f32
    }
}

/// 升の大きさ（窓の絵の px）。間引いた灰色の絵（4 px ごと）の 4 x 4 画素
const CELL: i32 = 16;

/// 窓の絵の升（16 px 角）ごとの、最後に変わった時刻（architecture-next §17.1）。見張りが新しい絵のたびに、前の絵と
/// 比べて更新する。窓全体がいつも動いている窓（ゲーム）でも、ブロックの辺りが止まったかを見られる。
struct Calm {
    /// 窓の絵の左上（画面の座標）
    origin: (i32, i32),
    cols: usize,
    rows: usize,
    at: Vec<Instant>,
    /// 最後に比べた絵で、升ごとに変わったか（変わりそう度の地図に渡す。§25）
    changed: Vec<bool>,
    /// 升ごとに、最後に変わったときの絵（間引いた灰色）。前のフレームとでなく、これと比べる（ゆっくりふわっと出る
    /// 字は 1 フレームごとの差が小さく、前のフレームと比べると変わったと分からず、出きる前の薄い字を読んでいた）
    base: Vec<u8>,
}

impl Calm {
    fn new() -> Self {
        Self { origin: (0, 0), cols: 0, rows: 0, at: Vec::new(), changed: Vec::new(), base: Vec::new() }
    }

    /// 今の絵 `now`（左上が画面の `origin`）を、升ごとに最後に変わったときの絵と比べ、升の中の画素（16 個）のうち
    /// 2 つ以上が 24 を超えて変わっていれば、その升は `t` に変わった（その升の絵を覚え直す）。大きさ・位置が変わったら、
    /// 全部の升が `t` に変わったとする。
    fn update(&mut self, now: &Thumb, origin: (i32, i32), t: Instant) {
        let (cols, rows) = ((now.w as usize).div_ceil(4), (now.h as usize).div_ceil(4));
        let w = now.w as usize;
        if self.base.len() != now.px.len() || origin != self.origin || (cols, rows) != (self.cols, self.rows) {
            *self = Self { origin, cols, rows, at: vec![t; cols * rows], changed: Vec::new(), base: now.px.clone() };
            return;
        }
        let cell = |i: usize| (i / w / 4) * cols + (i % w) / 4;
        let mut n = vec![0u8; cols * rows];
        for (i, (a, b)) in now.px.iter().zip(&self.base).enumerate() {
            if (*a as i32 - *b as i32).abs() > 24 {
                n[cell(i)] += 1;
            }
        }
        self.changed = n.iter().map(|n| *n >= 2).collect();
        for (i, px) in now.px.iter().enumerate() {
            if self.changed[cell(i)] {
                self.base[i] = *px;
            }
        }
        for (at, c) in self.at.iter_mut().zip(&self.changed) {
            if *c {
                *at = t;
            }
        }
    }

    /// `since` より後に変わった升（行の順）。
    fn changed_since(&self, since: Instant) -> Vec<bool> {
        self.at.iter().map(|t| *t > since).collect()
    }

    /// 画面の矩形 `r` にかかる升が、どれも `since` より後に変わっていないか（升がまだ無ければ true）。
    fn still_since(&self, r: Rect, since: Instant) -> bool {
        if self.at.is_empty() || r.w <= 0 || r.h <= 0 {
            return true;
        }
        let cell = |v: i32, n: usize| (v.max(0) / CELL).min(n as i32 - 1) as usize;
        let (x0, y0) = (r.x - self.origin.0, r.y - self.origin.1);
        let (c0, c1) = (cell(x0, self.cols), cell(x0 + r.w - 1, self.cols));
        let (r0, r1) = (cell(y0, self.rows), cell(y0 + r.h - 1, self.rows));
        (r0..=r1).all(|y| (c0..=c1).all(|x| self.at[y * self.cols + x] <= since))
    }

    /// 画面の矩形 `r` が、`d` のあいだ変わっていないか。
    fn still(&self, r: Rect, d: Duration) -> bool {
        Instant::now().checked_sub(d).is_some_and(|t| self.still_since(r, t))
    }

    /// `since` より後に変わった升のまとまり（間が 1 升までならつながっているとみなす）のうち、全部の升が `d` のあいだ
    /// 止まっているまとまりがあるか（字が出た・書き換わった所が落ち着いた）。まとまりで見るのは、ふわっと出る字では
    /// 濃い画素の升が先に止まり、薄い縁の升がまだ変わっているから（1 升ずつ見ると、出きる前の薄い字を読んでいた）。
    /// 変わり続ける所（点滅・動く背景）は止まらないので、そのまとまりは数えない。
    fn settled_since(&self, since: Instant, d: Duration) -> bool {
        let Some(quiet) = Instant::now().checked_sub(d) else { return false };
        let (cols, rows) = (self.cols as i32, self.rows as i32);
        let mut seen: Vec<bool> = self.at.iter().map(|t| *t <= since).collect();
        let mut stack = Vec::new();
        for start in 0..self.at.len() {
            if seen[start] {
                continue;
            }
            seen[start] = true;
            stack.push(start);
            let mut settled = true;
            while let Some(i) = stack.pop() {
                settled &= self.at[i] <= quiet;
                let (x, y) = ((i % self.cols) as i32, (i / self.cols) as i32);
                for (dx, dy) in (-2..=2).flat_map(|dx| (-2..=2).map(move |dy| (dx, dy))) {
                    let (nx, ny) = (x + dx, y + dy);
                    if nx < 0 || ny < 0 || nx >= cols || ny >= rows {
                        continue;
                    }
                    let k = (ny * cols + nx) as usize;
                    if !seen[k] {
                        seen[k] = true;
                        stack.push(k);
                    }
                }
            }
            if settled {
                return true;
            }
        }
        false
    }
}

/// ブロックの辺り（画面の座標）: 止まったかを見る範囲。OCR の文は、字が少しずつ出る先（左右に 1.5 em、下に
/// 1 行強）まで含める。UIA のブロックは文字の箱（少しだけ広げる）。
fn calm_box(b: &UiaBlock, scale: f32) -> Rect {
    let r = b.bounds();
    if !b.ocr {
        return geom::expand(r, 2);
    }
    let em = em_px(b, scale);
    let line = r.h as f32 / b.lines.len().max(1) as f32;
    let (side, up, down) = ((1.5 * em) as i32, (0.3 * em) as i32, (1.3 * line) as i32);
    Rect { x: r.x - side, y: r.y - up, w: r.w + 2 * side, h: r.h + up + down }
}

/// 訳を元の文字の箱の外まで描いた所（右へ伸ばした・下の空いた所へ置いた: `footprint` のうち `rel` の外）に、描いた
/// ときは無かった字が出てきたか。描いたときは地だった画素（地の明るさとの差 16 未満）のうち、今の地との差が
/// `INK_GAIN` 以上になった画素が、その所の 2%（と 24 画素）以上あれば出てきた。比べるのは文字の箱の中だけだったので、
/// 下へ置いた訳の下に次の行が出てきても気づかず、読み直すまで英文と訳が重なって見えていた（試しの `appear`）。
fn covers_new_text(s: &Placement, now: &[u8], part: Rect) -> bool {
    let (region, area) = (s.region, clip(s.footprint, part));
    if area.w <= 0 || area.h <= 0 || s.sample.len() != (region.w * region.h * 4) as usize {
        return false;
    }
    if now.len() != (part.w * part.h * 4) as usize {
        return false;
    }
    let core = s.rel;
    let luma = |p: &[u8]| (p[0] as i32 * 29 + p[1] as i32 * 150 + p[2] as i32 * 77) >> 8;
    let mut pairs: Vec<(i32, i32)> = Vec::new();
    for y in area.y..area.y + area.h {
        for x in area.x..area.x + area.w {
            if x >= core.x && x < core.x + core.w && y >= core.y && y < core.y + core.h {
                continue;
            }
            let i = (((y - part.y) * part.w + (x - part.x)) * 4) as usize;
            let j = (((y - region.y) * region.w + (x - region.x)) * 4) as usize;
            pairs.push((luma(&s.sample[j..j + 3]), luma(&now[i..i + 3])));
        }
    }
    if pairs.len() < 50 {
        return false;
    }
    let median = |mut v: Vec<i32>| {
        v.sort_unstable();
        v[v.len() / 2]
    };
    let bg_then = median(pairs.iter().map(|p| p.0).collect());
    let bg_now = median(pairs.iter().map(|p| p.1).collect());
    let gained = pairs.iter().filter(|(t, n)| (t - bg_then).abs() < 16 && (n - bg_now).abs() >= INK_GAIN).count();
    gained >= 24 && gained * 50 >= pairs.len()
}

/// 訳の下の今の画素と、描いたときの画素の違い（architecture-next §17.1）。
#[derive(Clone, Copy, Debug)]
struct Change {
    /// 元の字の画素のうち、地との明るさの差を失った割合（字の画素が分からなければ、文字の箱の全部の画素のうち
    /// 色が 40 を超えて違う割合）
    ink: f32,
    /// 字の画素のほか（字の間と周りの地）で、色が 24 を超えて違う割合（字の画素が分からなければ 0）
    ground: f32,
    /// 字の画素のほかの色の平均の動き（色ごとの差の大きい方。字の画素が分からなければ 0）
    shift: f32,
    /// 描いたときは地だった文字の箱の画素のうち、字が増えた・濃くなった画素の数（字の画素の数に対する割合）
    gained: f32,
    /// 字の画素で比べた
    by_ink: bool,
}

impl Change {
    /// 字が変わった（ずれた・書き換わった・消えた）。
    fn text_changed(&self) -> bool {
        self.ink > if self.by_ink { INK_DIFF } else { VERIFY_DIFF } || self.gained > INK_GAIN_DIFF
    }

    /// 字は同じで、地が変わった（隠さずに描き直す）。
    fn ground_changed(&self) -> bool {
        self.by_ink && !self.text_changed() && (self.ground > GROUND_DIFF || self.shift > GROUND_SHIFT)
    }
}

/// 訳 `s` の下の今の画素 `now`（取り込んだ範囲のうち `part` の所。窓の枠からの相対）を、描いたときの画素と、
/// 文字の箱のうち入れ物の見えている所 `view` の中で比べる。見えている所が文字の箱の 4 分の 1 に満たなければ
/// None（決めない）。入れ物の端で切れた訳は、外の画素が描いたときと違っても数えない。
/// - 地（字の画素のほか）: 色が 24 を超えて変わった割合と、色の平均の動き
/// - 字: 元の字の画素が、地（字のほかの画素の明るさの中央値）との明るさの差を、同じ向きで描いたときの半分以上
///   保っているか。地の色が変わっても字がそこにあれば差は残り、ずれた・書き換わった・消えた字では失われる
///   （色ごとの差で比べると、ClearType の字の縁の色は地と一緒に変わってしまう）
/// - 字が増えた・濃くなった: 描いたときは地だった文字の箱の画素が、今は字の側へ（字と同じ向きに）地から 48 以上
///   離れた。字の画素の数に対する割合を、失った割合と合わせて見る（ゲームが字をフェードで出す途中に読んで描くと、
///   薄い字の分しか消さず、濃くなった英語が訳の下から透けて重なった: flashback の会話と選択肢）
/// - 字の画素が分からない・見えている所に少ししか無ければ、全部の画素のうち色が 40 を超えて違う割合で比べる
fn compare(s: &Placement, now: &[u8], part: Rect, view: Rect) -> Option<Change> {
    let (core, region) = (s.rel, s.region);
    let v = clip(clip(core, view), part);
    if v.w <= 0 || v.h <= 0 || (v.w * v.h) * 4 < core.w * core.h {
        return None;
    }
    let n = (region.w * region.h) as usize;
    if s.sample.len() != n * 4 || now.len() != (part.w * part.h * 4) as usize {
        return Some(Change { ink: 1.0, ground: 1.0, shift: 0.0, gained: 0.0, by_ink: false });
    }
    let by_ink = s.ink.len() == n;
    let at = |x: i32, y: i32| {
        (((y - part.y) * part.w + (x - part.x)) as usize * 4, ((y - region.y) * region.w + (x - region.x)) as usize)
    };
    let luma = |p: &[u8]| (p[0] as i32 * 29 + p[1] as i32 * 150 + p[2] as i32 * 77) >> 8;
    let pixels = || (v.y..v.y + v.h).flat_map(move |y| (v.x..v.x + v.w).map(move |x| (x, y)));
    let ratio = |bad: usize, n: usize| if n == 0 { 0.0 } else { bad as f32 / n as f32 };
    // 地の画素（描いたとき・今の明るさの度数）と、全部の画素の違い
    let mut hist = [[0u32; 256]; 2];
    let (mut ground, mut moved, mut all, mut all_bad) = (0usize, 0usize, 0usize, 0usize);
    // 地の画素の色の和（今 − 描いたとき、色ごと）
    let mut drift = [0i64; 3];
    for (x, y) in pixels() {
        let (i, j) = at(x, y);
        let (p, q) = (&now[i..i + 3], &s.sample[j * 4..j * 4 + 3]);
        let d = (0..3).map(|k| (p[k] as i32 - q[k] as i32).abs()).max().unwrap_or(0);
        all += 1;
        all_bad += usize::from(d > 40);
        if by_ink && s.ink[j] == 0 {
            ground += 1;
            moved += usize::from(d > 24);
            for k in 0..3 {
                drift[k] += p[k] as i64 - q[k] as i64;
            }
            hist[0][luma(q) as usize] += 1;
            hist[1][luma(p) as usize] += 1;
        }
    }
    let whole = Change { ink: ratio(all_bad, all), ground: 0.0, shift: 0.0, gained: 0.0, by_ink: false };
    if !by_ink || ground == 0 {
        return Some(whole);
    }
    let median = |h: &[u32; 256]| {
        let mut acc = 0;
        (0..256).find(|&k| {
            acc += h[k] as usize;
            acc * 2 >= ground
        })
    };
    let (Some(bg_then), Some(bg_now)) = (median(&hist[0]), median(&hist[1])) else { return Some(whole) };
    // 字の向き（地より明るい字か暗い字か）
    let polarity: i64 = pixels()
        .map(|(x, y)| at(x, y).1)
        .filter(|&j| s.ink[j] != 0)
        .map(|j| (luma(&s.sample[j * 4..j * 4 + 3]) - bg_then as i32) as i64)
        .sum::<i64>()
        .signum();
    let (mut ink, mut lost, mut gained) = (0usize, 0usize, 0usize);
    for (x, y) in pixels() {
        let (i, j) = at(x, y);
        let then = luma(&s.sample[j * 4..j * 4 + 3]) - bg_then as i32;
        let now_d = luma(&now[i..i + 3]) - bg_now as i32;
        if s.ink[j] == 0 {
            gained += usize::from(then.abs() < 16 && now_d * polarity as i32 >= INK_GAIN);
            continue;
        }
        // 地と明るさがほとんど同じ字の画素（色だけが違う）は数えない
        if then.abs() < 16 {
            continue;
        }
        ink += 1;
        lost += usize::from(now_d * then.signum() * 2 < then.abs());
    }
    if ink < MIN_INK_PX {
        return Some(whole);
    }
    let shift = drift.iter().map(|d| (*d as f32 / ground as f32).abs()).fold(0.0, f32::max);
    Some(Change {
        ink: ratio(lost, ink),
        ground: ratio(moved, ground),
        shift,
        gained: ratio(gained, ink),
        by_ink: true,
    })
}

/// 描いたときの元の字の画素。少なすぎれば捨てる（全部の画素で比べる）。
fn keep_ink(ink: Vec<u8>) -> Vec<u8> {
    if ink.iter().filter(|&&m| m != 0).count() >= MIN_INK_PX {
        ink
    } else {
        Vec::new()
    }
}

/// 窓の枠からの相対位置を画面の座標に戻す。
fn abs_of(r: Rect, frame: Rect) -> Rect {
    Rect { x: r.x + frame.x, y: r.y + frame.y, w: r.w, h: r.h }
}

/// 窓の枠からの相対の範囲 `region` のうち、画面の矩形 `bounds` の中にある所（窓の枠からの相対）。
fn inside(region: Rect, frame: Rect, bounds: Rect) -> Option<Rect> {
    let r = clip(abs_of(region, frame), bounds);
    (r.w > 0 && r.h > 0).then(|| relative(r, frame))
}

/// 取り込んだ範囲 `region` の絵から、`sub` の部分を切り出す（どちらも同じ座標系）。
fn sub_image(px: &[u8], region: Rect, sub: Rect) -> Vec<u8> {
    let (x0, y0) = ((sub.x - region.x).max(0) as usize, (sub.y - region.y).max(0) as usize);
    let (w, rw) = (sub.w.max(0) as usize, region.w.max(0) as usize);
    let mut out = Vec::with_capacity(w * sub.h.max(0) as usize * 4);
    for y in y0..y0 + sub.h.max(0) as usize {
        let start = (y * rw + x0) * 4;
        if let Some(row) = px.get(start..start + w * 4) {
            out.extend_from_slice(row);
        }
    }
    out
}

/// OCR の読み違いくらいの差か: 英数字だけ比べて、数字は全部同じ、違う文字が 15% 以下（短ければ 1 文字）。
/// 数字が違うのは本当に変わったとき（「3 new」→「4 new」）なので、似ているとはみなさない。
fn similar(a: &str, b: &str) -> bool {
    let norm = |s: &str| s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect::<Vec<char>>();
    let (x, y) = (norm(a), norm(b));
    let digits = |v: &[char]| v.iter().filter(|c| c.is_ascii_digit()).copied().collect::<Vec<char>>();
    if x.is_empty() || y.is_empty() || digits(&x) != digits(&y) {
        return false;
    }
    let limit = ((x.len().max(y.len()) as f32 * 0.15) as usize).max(1);
    // 編集距離（行ごとに計算。長い文でも数百文字なので十分速い）
    let mut prev: Vec<usize> = (0..=y.len()).collect();
    for (i, cx) in x.iter().enumerate() {
        let mut cur = vec![i + 1; y.len() + 1];
        for (j, cy) in y.iter().enumerate() {
            cur[j + 1] = (prev[j] + usize::from(cx != cy)).min(prev[j + 1] + 1).min(cur[j] + 1);
        }
        prev = cur;
    }
    prev[y.len()] <= limit
}

/// 縦横に探す範囲（px）。これより遠い所は縦だけ探す（スクロールの大きな跳び）。合成の試験で、縦横 ±64 px の
/// 型合わせは移動・スクロールの 87〜100% を当てた（research-2026-10-22-motion-test.md。1 フレームの動きは 24 px まで）
const SHIFT_XY: i32 = 48;
/// 動きの段が隠した訳を、次の絵でも見直す間（描き直しの途中の絵で、動いた文が見えなかっただけのことがある）
const RETRY_FOR: Duration = Duration::from_millis(1000);
/// 1 回の見張りで、入れ物ごとに、ずれを全部の範囲で探して見つからなくてよい訳の数（これを超えたら、その入れ物の
/// 残りはヒントだけ試す）
const FULL_SEARCHES: usize = 3;
/// 文字の画素（いちばん多い色から離れた画素）の割合がこれより少ない絵は、ずれを決められない（地だけ）
const MIN_INK: f32 = 0.02;

/// 絵（BGRA）のうち、文字の画素（左上の画素の色を地として、そこから 40 を超えて離れた画素）の割合。
fn ink_ratio(px: &[u8]) -> f32 {
    let Some(bg) = px.get(..3) else { return 0.0 };
    let n = px.len() / 4;
    let ink = px.as_chunks::<4>().0.iter().filter(|p| (0..3).any(|k| (p[k] as i32 - bg[k] as i32).abs() > 40)).count();
    ink as f32 / n.max(1) as f32
}

/// 縦横 ±SHIFT_XY のずれを、近い順（距離、同じなら縦・横だけの物から）に並べたもの。
fn ring_offsets() -> &'static [(i32, i32)] {
    static OFFS: std::sync::OnceLock<Vec<(i32, i32)>> = std::sync::OnceLock::new();
    OFFS.get_or_init(|| {
        let r = SHIFT_XY;
        let mut v: Vec<(i32, i32)> =
            (-r..=r).flat_map(|dy| (-r..=r).map(move |dx| (dx, dy))).filter(|&d| d != (0, 0)).collect();
        v.sort_by_key(|&(dx, dy)| (dx * dx + dy * dy, (dx != 0 && dy != 0) as i32, dx.abs()));
        v
    })
}

/// 描いたときの文字の箱の画素 `sample`（画面の `at` の所）が、今の絵 `img` のどこへ動いたか（dx, dy）。
/// `area`（見えている範囲）の中だけを探す。間引いた画素で比べ、色が 40 を超えて違う画素が 2% 以下なら同じ所。
/// 探す順: `hint`（同じ回にほかの訳で見つけたずれ）→ 縦横 ±SHIFT_XY を近い順 → その先は縦だけ。
/// `full` が false なら hint だけ試す。
/// 1 px 単位で見つからなければ、いちばん惜しかった所（違う画素が許す数を超えるまでに、いちばん多くの画素を比べられた
/// ずれ）とその上下左右 1 px だけを、端数の位置を許して比べ直す: 前の画素が、今の画素と縦（または横）の隣の画素の間の
/// 濃さなら同じとみなす。ゲームの字は端数の位置に描かれ、跳んだ先では縁の画素が隣どうしの間の濃さになり、1 px 単位では
/// 見つからなかった（7 Days のチャットの履歴で、訳がほとんど隠れていた）。惜しかった所の周りだけにするのは、どこでも
/// 許すと、字の多い所では別の文にも当たるから（試しで「Network and internet」に当たった）。
fn find_shift(
    img: &crate::wgc::Frame,
    at: Rect,
    sample: &[u8],
    area: Rect,
    hint: Option<(i32, i32)>,
    full: bool,
) -> Option<(i32, i32)> {
    find_shift_in(img, at, sample, area, hint, full, true)
}

/// `find_shift` の探す範囲を選べる形。`far` が false なら、縦横 ±`SHIFT_XY` の中だけを探す（遠くの縦・`wide_shift` は
/// 探さない）。同じ回にほかの訳でずれが見つかっていれば、窓全体がそろって動いた分はそのヒントで見つかるので、
/// ヒントで見つからない訳（中身が変わった・隠れた）のために画面の高さ全部を探さない（1 回 30 ms ほどかかり、
/// 1920x1080 のゲームで、見張り 1 回のうち探すのに 90 ms かかっていた）。
fn find_shift_in(
    img: &crate::wgc::Frame,
    at: Rect,
    sample: &[u8],
    area: Rect,
    hint: Option<(i32, i32)>,
    full: bool,
    far: bool,
) -> Option<(i32, i32)> {
    let (w, h) = (at.w as usize, at.h as usize);
    if w < 8 || h < 4 || sample.len() < w * h * 4 {
        return None;
    }
    if ink_ratio(&sample[..w * h * 4]) < MIN_INK {
        return None;
    }
    let (iw, ih) = (img.w as usize, img.h as usize);
    // 1 px 単位で比べて合わなかったずれのうち、違う画素が許す数を超えるまでに、いちばん多くの画素を比べられたもの
    let best: std::cell::Cell<Option<((i32, i32), usize)>> = std::cell::Cell::new(None);
    // `(dx, dy)` だけずらした所が、描いたときの画素と同じか。`(fx, fy)` が (0, 1) なら縦の隣、(1, 0) なら横の隣との間の
    // 濃さも同じとみなす（端数の位置）
    let fits = |(dx, dy): (i32, i32), (fx, fy): (i32, i32)| {
        if (dx, dy) == (0, 0) {
            return false;
        }
        // 見えている所（入れ物の見えている範囲と絵の中）だけで比べる。半分以上見えていなければ決めない
        // （入れ物の端で切れていく文も追えるように。見えない所はオーバーレイが入れ物の外枠で切る）
        let moved = Rect { x: at.x + dx, y: at.y + dy, ..at };
        let v = clip(clip(moved, area), img.bounds());
        if v.w < 8 || v.h < 4 || (v.w * v.h) * 2 < at.w * at.h {
            return false;
        }
        let (bx0, by0) = ((v.x - moved.x) as usize, (v.y - moved.y) as usize);
        let (bx1, by1) = (bx0 + v.w as usize, by0 + v.h as usize);
        let (ox, oy) = ((moved.x - img.origin.0) as i64, (moved.y - img.origin.1) as i64);
        let px = |x: usize, y: usize, k: usize| img.bgra[(y * iw + x) * 4 + k] as i32;
        // 間引いて比べ、違う画素が 2% を超えたらすぐやめる
        let (mut n, mut bad) = (0usize, 0usize);
        let limit = ((bx1 - bx0) / 3 + 1) * ((by1 - by0) / 2 + 1) / 50 + 1;
        for y in (by0..by1).step_by(2) {
            for x in (bx0..bx1).step_by(3) {
                let s = (y * w + x) * 4;
                let (gx, gy) = ((ox + x as i64) as usize, (oy + y as i64) as usize);
                n += 1;
                let old = |k: usize| sample[s + k] as i32;
                let mut differs = (0..3).any(|k| (old(k) - px(gx, gy, k)).abs() > 40);
                if differs && (fx, fy) != (0, 0) {
                    // 隣（前後どちらか）との間の濃さなら、端数だけずれた縁
                    let next = [(-fx, -fy), (fx, fy)].into_iter().filter_map(|(ex, ey)| {
                        let (nx, ny) = (gx as i64 + ex as i64, gy as i64 + ey as i64);
                        (nx >= 0 && ny >= 0 && (nx as usize) < iw && (ny as usize) < ih)
                            .then_some((nx as usize, ny as usize))
                    });
                    differs = !next.into_iter().any(|(nx, ny)| {
                        (0..3).all(|k| {
                            let (a, b) = (px(gx, gy, k), px(nx, ny, k));
                            (a.min(b) - 20..=a.max(b) + 20).contains(&old(k))
                        })
                    });
                }
                if differs {
                    bad += 1;
                    if bad > limit {
                        if (fx, fy) == (0, 0) && best.get().is_none_or(|(_, m)| n > m) {
                            best.set(Some(((dx, dy), n)));
                        }
                        return false;
                    }
                }
            }
        }
        n > 0
    };
    let whole = |d: (i32, i32)| fits(d, (0, 0));
    if let Some(d) = hint.filter(|&d| whole(d)) {
        return Some(d);
    }
    if full {
        if let Some(&d) = ring_offsets().iter().find(|&&d| whole(d)) {
            return Some(d);
        }
        if far {
            if let Some(d) = (SHIFT_XY + 1..area.h.max(1)).flat_map(|d| [(0, d), (0, -d)]).find(|&d| whole(d)) {
                return Some(d);
            }
            if let Some(d) = wide_shift(img, at, sample, area, whole) {
                return Some(d);
            }
        }
    }
    // ヒント（ほかの訳で見つけたずれ）か、いちばん惜しかったずれと、その上下左右 1 px で、縦の端数・横の端数を許す
    let around = |d: (i32, i32)| {
        [d, (d.0, d.1 - 1), (d.0, d.1 + 1), (d.0 - 1, d.1), (d.0 + 1, d.1)]
            .into_iter()
            .find(|&c| fits(c, (0, 1)) || fits(c, (1, 0)))
    };
    hint.and_then(around).or_else(|| best.get().filter(|_| full).and_then(|(d, _)| around(d)))
}

/// 小さな動き（設定 `fine_motion`）を探す範囲（縦横 px）と、合うとみなす違いの大きさ（字の濃さの差に対する割合）
const FINE_R: i32 = 4;
const FINE_MATCH: f32 = 0.55;

/// 縦横 ±`FINE_R` px の中で、描いたときの文字の箱の画素 `sample`（画面の `at` の所）といちばん合うずれ（動いていない
/// (0, 0) も含む）。端数の位置で揺れる字は、どのずれでも画素が少しずつ違うので、「合う最初のずれ」でなく「いちばん合う
/// ずれ」を選ぶ（前は 1 px 先の別の所に当たって 15 px ずれたり、隠したりしていた）。いちばん合っても、明るさの差の平均が
/// 字の濃さ（字と地の明るさの差の平均）の `FINE_MATCH` 倍を超えれば、別の文か大きく動いた: None（いつもの探し方に任せる）。
fn local_shift(img: &crate::wgc::Frame, at: Rect, sample: &[u8], area: Rect) -> Option<(i32, i32)> {
    let (w, h) = (at.w as usize, at.h as usize);
    if w < 8 || h < 4 || sample.len() < w * h * 4 {
        return None;
    }
    let luma = |p: &[u8]| (p[0] as i32 * 29 + p[1] as i32 * 150 + p[2] as i32 * 77) >> 8;
    // 2x2 の平均の明るさで比べる（端数の位置で描かれた細い線は、半 px ずれると 1 px の濃い線が 2 px の薄い線になる。
    // 平均すれば違いが小さくなる。別の文との違いは大きいまま）
    let s2 = |x: usize, y: usize| {
        let at = |x: usize, y: usize| luma(&sample[(y * w + x) * 4..(y * w + x) * 4 + 3]);
        (at(x, y) + at(x + 1, y) + at(x, y + 1) + at(x + 1, y + 1) + 2) / 4
    };
    let pts: Vec<(i32, i32, i32)> = (0..h - 1)
        .step_by(2)
        .flat_map(|y| (0..w - 1).step_by(2).map(move |x| (x, y)))
        .map(|(x, y)| (x as i32, y as i32, s2(x, y)))
        .collect();
    let mut ls: Vec<i32> = pts.iter().map(|p| p.2).collect();
    ls.sort_unstable();
    let median = ls[ls.len() / 2];
    let contrast = pts.iter().map(|p| (p.2 - median).abs()).sum::<i32>() as f32 / pts.len() as f32;
    if contrast < 4.0 {
        return None; // 字がほとんど無い（地だけ）
    }
    let iw = img.w as i32;
    let mut best: Option<((i32, i32), f32)> = None;
    for dy in -FINE_R..=FINE_R {
        for dx in -FINE_R..=FINE_R {
            let moved = Rect { x: at.x + dx, y: at.y + dy, ..at };
            let v = clip(clip(moved, area), img.bounds());
            if v.w * v.h * 4 < at.w * at.h * 3 {
                continue; // 4 分の 3 以上見えていなければ比べない
            }
            let (mut sum, mut n) = (0i64, 0i64);
            let px = |sx: i32, sy: i32| {
                let f = (((sy - img.origin.1) * iw + (sx - img.origin.0)) * 4) as usize;
                luma(&img.bgra[f..f + 3])
            };
            for &(x, y, l) in &pts {
                let (sx, sy) = (moved.x + x, moved.y + y);
                if sx < v.x || sy < v.y || sx + 1 >= v.x + v.w || sy + 1 >= v.y + v.h {
                    continue;
                }
                let now = (px(sx, sy) + px(sx + 1, sy) + px(sx, sy + 1) + px(sx + 1, sy + 1) + 2) / 4;
                sum += (now - l).abs() as i64;
                n += 1;
            }
            if n == 0 {
                continue;
            }
            let m = sum as f32 / n as f32;
            if best.is_none_or(|(_, b)| m < b) {
                best = Some(((dx, dy), m));
            }
        }
    }
    let (d, m) = best?;
    if std::env::var_os("KASANE_FINE_DEBUG").is_some() {
        eprintln!("fine {:?} {:.2}", d, m / contrast);
    }
    (m <= FINE_MATCH * contrast).then_some(d)
}

/// A bounded reacquisition after the cheap local/scroll searches fail. Source-edge samples only
/// nominate candidates; the original raster comparison must still accept them. Multiple distinct
/// matches are ambiguous, so do not jump to another occurrence of the same label.
fn wide_shift(
    img: &crate::wgc::Frame,
    at: Rect,
    sample: &[u8],
    area: Rect,
    verify: impl Fn((i32, i32)) -> bool,
) -> Option<(i32, i32)> {
    let (w, h) = (at.w as usize, at.h as usize);
    let mut anchors = Vec::new();
    // Spread the fingerprint across the instance rather than keeping only one distinctive letter.
    for row in 0..2 {
        for col in 0..4 {
            let mut best = None;
            let mut contrast = 60;
            for y in (row * h / 2..(row + 1) * h / 2).step_by(2) {
                for x in (col * w / 4..((col + 1) * w / 4).min(w - 1)).step_by(3) {
                    let i = (y * w + x) * 4;
                    let edge = (0..3).map(|k| (sample[i + k] as i32 - sample[i + 4 + k] as i32).abs()).max().unwrap();
                    if edge > contrast {
                        contrast = edge;
                        best = Some((x as i32, y as i32, i));
                    }
                }
            }
            if let Some(a) = best {
                anchors.push(a);
            }
        }
    }
    if anchors.len() < 3 {
        return None;
    }
    let bounds = clip(area, img.bounds());
    let mut found: Option<(i32, i32)> = None;
    for dy in -256i32..=256 {
        for dx in -256i32..=256 {
            if dx.abs() <= SHIFT_XY && dy.abs() <= SHIFT_XY {
                continue;
            }
            let moved = Rect { x: at.x + dx, y: at.y + dy, ..at };
            // Wide reacquisition requires the whole label. Partial visibility stays with the local tracker.
            if clip(moved, bounds) != moved {
                continue;
            }
            if !anchors.iter().all(|&(x, y, i)| {
                let j = (((moved.y + y - img.origin.1) as usize * img.w as usize)
                    + (moved.x + x - img.origin.0) as usize)
                    * 4;
                (0..3).all(|k| (sample[i + k] as i32 - img.bgra[j + k] as i32).abs() <= 40)
            }) || !verify((dx, dy))
            {
                continue;
            }
            match found {
                Some((x, y)) if (dx - x).abs() > 2 || (dy - y).abs() > 2 => return None,
                Some(_) => {}
                None => found = Some((dx, dy)),
            }
        }
    }
    found
}

/// 途中から全探索を受けられなくなる順序依存を防ぐ。
fn rotate_search_order(items: &mut [usize], turn: usize) {
    if !items.is_empty() {
        let start = turn % items.len();
        items.rotate_left(start);
    }
}

/// 単独移動を認めるときの保守的な条件。
///
/// find_shift が画素照合を済ませた「全探索」の結果に対してだけ使う（呼び出し側で制限）。
/// 長距離の再捕捉や、観測済みの同文が別にある場合は OCR で再同定する。
/// 参照画像が似ている別の文字との取り違えを完全に防ぐものではない。
const INDEPENDENT_SHIFT_XY: i32 = 24;
fn independent_match(map: &Map, i: usize, (dx, dy): (i32, i32)) -> bool {
    if dx.abs() > INDEPENDENT_SHIFT_XY || dy.abs() > INDEPENDENT_SHIFT_XY {
        return false;
    }
    let s = &map.placements[i];
    if s.text.chars().filter(|c| c.is_alphanumeric()).take(4).count() < 4 {
        return false; // 短すぎる文字列は、別個体との画像照合の取り違えが起こりやすい
    }
    if map.placements.iter().enumerate().any(|(j, p)| j != i && p.text == s.text)
        || map.pieces.iter().filter(|p| p.block.text == s.text).count() > 1
    {
        return false;
    }
    let next = Rect { x: s.rel.x + dx, y: s.rel.y + dy, ..s.rel };
    // 既知の別ラベルへ飛ぶ候補は採用しない。交差中はOCRに再同定させる。
    !map.placements.iter().enumerate().any(|(j, p)| j != i && iou(next, p.rel) >= 0.5)
}

/// 文字の箱 `at`（画面の座標）を `d` だけずらすと、見えている範囲 `area`（と絵 `bounds`）の中に半分も残らないか
/// （`find_shift` が決めない形: 端から出ていく文）。
fn leaves_view(at: Rect, (dx, dy): (i32, i32), area: Rect, bounds: Rect) -> bool {
    let moved = Rect { x: at.x + dx, y: at.y + dy, ..at };
    let v = clip(clip(moved, area), bounds);
    v.w < 8 || v.h < 4 || (v.w * v.h) * 2 < at.w * at.h
}

/// 2 つのずれが、縦横とも 1 px 以内か（同じ動きの票とみなす: 端数の位置に描かれた字は、訳ごとに 84 と 85 のように
/// 1 px 違うずれで見つかる。前は別の票に数え、1 票になった訳を隠していた）。
fn near_shift(a: (i32, i32), b: (i32, i32)) -> bool {
    (a.0 - b.0).abs() <= 1 && (a.1 - b.1).abs() <= 1
}

/// 変わった訳ごとに、ずらすずれを決める（None なら隠す）。
/// 通常は同じ表示領域で 2 票以上を必要とするが、認識済みの独立候補や
/// 表示中の訳がその領域で 1 つだけの場合は 1 票で移動できる。
fn choose_moves(
    areas: &[Rect],
    shifts: &[Option<(i32, i32)>],
    visible: &[usize],
    independent: &[bool],
) -> Vec<Option<(i32, i32)>> {
    (0..shifts.len())
        .map(|k| {
            let d = shifts[k]?;
            let support = (0..shifts.len())
                .filter(|&j| areas[j] == areas[k] && shifts[j].is_some_and(|e| near_shift(e, d)))
                .count();
            (support >= 2 || visible[k] == 1 || independent[k]).then_some(d)
        })
        .collect()
}

/// 移した訳の背景も監視する。原文の箱だけでは移設先の背景変化を見逃す。
fn placement_touched(s: &Placement, frame: Rect, dirty: Option<&[Rect]>) -> bool {
    let region = abs_of(s.region, frame);
    dirty.is_none_or(|areas| {
        areas.iter().any(|r| {
            let overlap = clip(*r, region);
            overlap.w > 0 && overlap.h > 0
        })
    })
}

/// 訳が属する入れ物の見えている範囲（画面の座標）。いまはページの表示域などの切り取り（UIA の clip）か、窓。
fn area_of(s: &Placement, frame: Rect) -> Rect {
    s.block.clip.map_or(frame, |c| clip(c, frame))
}

/// 環境変数 KASANE_DEBUG があれば、訳を描いた・隠した・消したことを時刻つきで出す（ちらつきを数える用）。
fn event(what: &str, text: &str) {
    if std::env::var_os("KASANE_DEBUG").is_some() {
        let t: String = text.chars().take(48).collect();
        eprintln!("  [{:.1}] {what}: {t}", START.get_or_init(Instant::now).elapsed().as_secs_f64());
    }
}

static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();

/// 環境変数 KASANE_DEBUG があれば、描かなかった理由を出す。
fn debug(text: &str, why: &str) {
    if std::env::var_os("KASANE_DEBUG").is_some() {
        eprintln!("  （描かない: {why}）{text}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- 動きの段: 縦横の型合わせと、入れ物ごとの多数決 ----

    /// 合成のページ（W x H）: 地の上に、DirectWrite で描いた行がいくつか。`lines` は (文, x, y)
    const PW: usize = 1000;
    const PH: usize = 800;
    fn page(p: &crate::look::render::Painter, bg: &str, lines: &[(&str, f32, f32)]) -> Vec<[f32; 3]> {
        let mut seed = 99u32;
        let mut px: Vec<[f32; 3]> = (0..PW * PH)
            .map(|i| {
                let (x, y) = ((i % PW) as f32, (i / PW) as f32);
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
                let n = ((seed >> 16) % 17) as f32 - 8.0;
                match bg {
                    "flat" => [250.0, 250.0, 250.0],
                    "gradient" => [240.0 - y * 0.05, 235.0 - y * 0.04, 230.0 - x * 0.03],
                    _ => [90.0 + n, 100.0 + n, 110.0 + n], // 粒（ゲームの板）
                }
            })
            .collect();
        let fg = if bg == "grain" { 240.0 } else { 20.0 };
        for &(text, x, y) in lines {
            let cov = p.coverage(text, 14.0, 400, false, (PW as u32, PH as u32), (x, y)).unwrap();
            for (q, c) in px.iter_mut().zip(&cov) {
                for k in 0..3 {
                    q[k] = q[k] * (1.0 - c[k]) + fg * c[k];
                }
            }
        }
        px
    }

    /// ページの (ox, oy) から 640x400 を切り出した窓の絵（画面の (1000, 500) にある）
    fn view(page: &[[f32; 3]], ox: i32, oy: i32) -> crate::wgc::Frame {
        let (w, h) = (640u32, 400u32);
        let mut bgra = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h as i32 {
            for x in 0..w as i32 {
                let q = page[((oy + y) as usize) * PW + (ox + x) as usize];
                bgra.extend([q[0] as u8, q[1] as u8, q[2] as u8, 255]);
            }
        }
        crate::wgc::Frame { w, h, bgra, origin: (1000, 500), id: 1, time: 0, dirty: None }
    }

    const LINES: [(&str, f32, f32); 6] = [
        ("Save changes before closing?", 260.0, 230.0),
        ("Display settings", 260.0, 270.0),
        ("Downloads", 260.0, 310.0),
        ("Save changes before closing?", 260.0, 420.0),
        ("Inventory full", 520.0, 350.0),
        ("Quick access", 300.0, 500.0),
    ];
    /// 「Display settings」の文字の箱（窓の絵 (ox, oy) = (200, 200) のとき、画面の座標）
    const AT: Rect = Rect { x: 1000 + 58, y: 500 + 68, w: 112, h: 22 };
    const AREA: Rect = Rect { x: 1000, y: 500, w: 640, h: 400 };

    #[test]
    fn follows_thin_strokes_between_sparse_anchor_rows() {
        let (w, h) = (40usize, 12usize);
        let mut sample = vec![255u8; w * h * 4];
        for y in [1usize, 2, 5, 6, 9, 10] {
            for x in 3..37 {
                if x % 7 < 3 {
                    sample[(y * w + x) * 4..(y * w + x) * 4 + 3].fill(0);
                }
            }
        }
        let at = Rect { x: 20, y: 20, w: w as i32, h: h as i32 };
        let mut img = crate::wgc::Frame {
            w: 100,
            h: 80,
            bgra: vec![255; 100 * 80 * 4],
            origin: (0, 0),
            id: 1,
            time: 0,
            dirty: None,
        };
        for y in 0..h {
            for x in 0..w {
                let dst = ((23 + y) * 100 + 25 + x) * 4;
                let src = (y * w + x) * 4;
                img.bgra[dst..dst + 4].copy_from_slice(&sample[src..src + 4]);
            }
        }
        assert_eq!(find_shift(&img, at, &sample, img.bounds(), Some((5, 3)), false), Some((5, 3)));
        // 2 行続く同じ模様は間引きで 1 px の別解を持つ。全探索でも見失わないことを確かめる。
        let found = find_shift(&img, at, &sample, img.bounds(), None, true).unwrap();
        assert_eq!(found.0, 5);
        assert!((found.1 - 3).abs() <= 1);
    }

    #[test]
    fn a_background_change_at_the_relocated_text_triggers_verification() {
        let mut p = placed(vec![255; 40 * 20 * 4], Vec::new());
        p.rel = Rect { x: 20, y: 20, w: 40, h: 20 };
        p.footprint = Rect { x: 20, y: 70, w: 80, h: 30 };
        p.region = Rect { x: 15, y: 15, w: 90, h: 90 };
        let frame = Rect { x: 1000, y: 500, w: 800, h: 600 };
        let destination_only = Rect { x: 1025, y: 575, w: 30, h: 15 };
        assert_eq!(clip(destination_only, abs_of(p.rel, frame)).h, 0);
        assert!(placement_touched(&p, frame, Some(&[destination_only])));
        assert!(!placement_touched(&p, frame, Some(&[Rect { x: 1400, y: 800, w: 20, h: 20 }])));
        assert!(!placement_touched(&p, frame, Some(&[])));
        assert!(placement_touched(&p, frame, None));
    }

    #[test]
    fn moving_a_placement_updates_display_tracking_and_collision_bounds_together() {
        let mut p = placed(vec![255; 40 * 20 * 4], Vec::new());
        p.footprint = Rect { x: 12, y: 30, w: 60, h: 24 };
        let (region, footprint, rel, lines) = (p.region, p.footprint, p.rel, p.block.lines.clone());
        for (dx, dy) in [(7, -15), (-30, 40), (23, -25)] {
            p.move_by(dx, dy);
        }
        assert_eq!(p.region, region);
        assert_eq!(p.footprint, footprint);
        assert_eq!(p.rel, rel);
        assert_eq!(p.block.lines, lines);
        p.move_by(5, -8);
        assert_eq!(p.footprint, Rect { x: footprint.x + 5, y: footprint.y - 8, ..footprint });
        assert_eq!(p.region, Rect { x: region.x + 5, y: region.y - 8, ..region });
        assert_eq!(p.rel, Rect { x: rel.x + 5, y: rel.y - 8, ..rel });
        for (actual, before) in p.block.lines.iter().zip(lines) {
            assert_eq!(*actual, Rect { x: before.x + 5, y: before.y - 8, ..before });
        }
    }

    #[test]
    fn dpi_invalidation_belongs_to_the_drawn_instance() {
        let p = placed(Vec::new(), Vec::new());
        assert!(!p.needs_retypeset(&p.block, 1.0));
        // Still stale on the second observation: changing the reader's DPI does not update the raster.
        assert!(p.needs_retypeset(&p.block, 1.5));
        assert!(p.needs_retypeset(&p.block, 1.5));
        let mut other = placed(Vec::new(), Vec::new());
        other.raster_scale = 1.5;
        assert!(!other.needs_retypeset(&other.block, 1.5));
        assert!(p.needs_retypeset(&p.block, 1.5));
    }

    #[test]
    fn follows_the_page_in_every_direction() {
        let p = crate::look::render::Painter::new().unwrap();
        let mut moves: Vec<(i32, i32)> = Vec::new();
        for v in [2, 8, 24] {
            for (sx, sy) in [(1, 0), (-1, 0), (0, 1), (0, -1), (1, 1), (1, -1), (-1, 1), (-1, -1)] {
                moves.push((sx * v, sy * v));
            }
        }
        // スクロールの大きな跳び（縦だけ）
        moves.extend([(0, 120), (0, -60), (150, 80), (-50, 60), (180, 0)]);
        for bg in ["flat", "gradient", "grain"] {
            let pg = page(&p, bg, &LINES);
            let before = view(&pg, 200, 200);
            let sample = before.crop(AT).unwrap();
            for &(dx, dy) in &moves {
                // 中身が (dx, dy) 動いた = 窓に映るページの位置が逆に動いた
                let after = view(&pg, 200 - dx, 200 - dy);
                let got = find_shift(&after, AT, &sample, AREA, None, true);
                assert_eq!(got, Some((dx, dy)), "{bg} の地で ({dx}, {dy}) 動いた");
            }
        }
    }

    #[test]
    fn follows_text_that_scrolls_past_the_edge() {
        // 見えている範囲（入れ物の外枠）の上の端で、行が半分ほど切れるまで上へスクロールした
        let p = crate::look::render::Painter::new().unwrap();
        let pg = page(&p, "flat", &LINES);
        let before = view(&pg, 200, 200);
        let sample = before.crop(AT).unwrap();
        let viewport = Rect { x: 1000, y: AT.y - 30, w: 640, h: 300 };
        let dy = -(30 + AT.h / 2);
        let after = view(&pg, 200, 200 - dy);
        assert_eq!(find_shift(&after, AT, &sample, viewport, None, true), Some((0, dy)));
        // 半分より多く切れたら、決めない（見えている所が少なすぎる）
        let dy = -(30 + AT.h * 3 / 4);
        let after = view(&pg, 200, 200 - dy);
        assert_eq!(find_shift(&after, AT, &sample, viewport, Some((0, dy)), false), None);
    }

    #[test]
    fn fine_motion_picks_the_best_nearby_shift_and_rejects_other_text() {
        let p = crate::look::render::Painter::new().unwrap();
        let before = view(&page(&p, "flat", &LINES), 200, 200);
        let sample = before.crop(AT).unwrap();
        // 動いていない
        assert_eq!(local_shift(&before, AT, &sample, AREA), Some((0, 0)));
        // 1 px 下・2 px 右
        let moved = view(&page(&p, "flat", &LINES), 198, 199);
        assert_eq!(local_shift(&moved, AT, &sample, AREA), Some((2, 1)));
        // 0.5 px 下（端数の位置）: 0 か 1 px 下のどちらか
        let half: Vec<(&str, f32, f32)> = LINES.iter().map(|&(t, x, y)| (t, x, y + 0.5)).collect();
        let half = view(&page(&p, "flat", &half), 200, 200);
        let d = local_shift(&half, AT, &sample, AREA);
        assert!(matches!(d, Some((0, 0)) | Some((0, 1))), "{d:?}");
        // 同じ所に別の文
        let other: Vec<(&str, f32, f32)> = LINES.iter().map(|&(_, x, y)| ("Network and internet", x, y)).collect();
        let other = view(&page(&p, "flat", &other), 200, 200);
        assert_eq!(local_shift(&other, AT, &sample, AREA), None);
    }

    #[test]
    fn does_not_invent_a_move_when_the_text_changed() {
        let p = crate::look::render::Painter::new().unwrap();
        let before = view(&page(&p, "flat", &LINES), 200, 200);
        let sample = before.crop(AT).unwrap();
        // 同じ所に別の文（ページが替わった）
        let other: Vec<(&str, f32, f32)> = LINES.iter().map(|&(_, x, y)| ("Network and internet", x, y)).collect();
        let after = view(&page(&p, "flat", &other), 200, 200);
        let t = Instant::now();
        assert_eq!(find_shift(&after, AT, &sample, AREA, None, true), None);
        // 全部の範囲を探しても、見張りの間隔（50 ms）に収まる
        let ms = t.elapsed().as_secs_f64() * 1000.0;
        assert!(ms < 50.0, "探すのに {ms:.1} ms");
        // ヒントだけなら探さない
        assert_eq!(find_shift(&after, AT, &sample, AREA, Some((0, 8)), false), None);
    }

    #[test]
    fn wide_motion_rejects_ambiguous_instances() {
        let p = crate::look::render::Painter::new().unwrap();
        let before = view(&page(&p, "flat", &LINES), 200, 200);
        let sample = before.crop(AT).unwrap();
        let mut after = before;
        after.bgra.fill(250);
        for (dx, dy) in [(150, 80), (230, 180)] {
            for y in 0..AT.h as usize {
                let to = (((AT.y + dy - after.origin.1) as usize + y) * after.w as usize
                    + (AT.x + dx - after.origin.0) as usize)
                    * 4;
                let from = y * AT.w as usize * 4;
                after.bgra[to..to + AT.w as usize * 4].copy_from_slice(&sample[from..from + AT.w as usize * 4]);
            }
        }
        assert_eq!(find_shift(&after, AT, &sample, AREA, None, true), None);
    }

    #[test]
    fn k2_geometry_keeps_crop_screen_and_window_coordinates_in_sync() {
        let rect = Rect { x: 10, y: 20, w: 200, h: 20 };
        let mut seen = K2Seen {
            rect,
            script: crate::k2::decode::Script::Latin,
            x_height: 10.0,
            geometry: Some(crate::geom::LineGeometry {
                quad: crate::geom::Quad::from_rect(rect),
                baseline: [[10.0, 36.0], [210.0, 36.0]],
            }),
        };
        seen.move_by(-800, 300);
        let hint = seen.hint(Rect { x: -820, y: 280, w: 1000, h: 600 });
        assert_eq!(hint.bounds, Rect { x: 30, y: 40, w: 200, h: 20 });
        assert_eq!(hint.geometry.unwrap().baseline, [[30.0, 56.0], [230.0, 56.0]]);
        assert!(resize_overlap(rect, Rect { w: 400, h: 40, ..rect }));
        assert!(!resize_overlap(rect, Rect { x: 900, ..rect }));
    }

    /// ギャラリー（docs/gallery/make_body.py が呼ぶ）: ページが道をたどって動く間、動きの段（find_shift と
    /// choose_moves。見張りと同じ使い方）が 3 つの行を追う様子を、フレームの絵と箱の JSON で書き出す。
    /// 最後はページの文が替わる（ずらさずに隠すのが正しい）。KASANE_GALLERY=フォルダ のときだけ動く
    #[test]
    #[ignore = "ギャラリー用の書き出し（docs/gallery/make_body.py）"]
    fn motion_gallery() {
        let Some(dir) = std::env::var_os("KASANE_GALLERY") else { return };
        let p = crate::look::render::Painter::new().unwrap();
        // 1 フレームごとの中身の動き（dx, dy）と、その説明
        let mut path: Vec<((i32, i32), &str)> = Vec::new();
        let mut leg = |d: (i32, i32), n: usize, what: &'static str| path.extend(std::iter::repeat_n((d, what), n));
        leg((0, 0), 3, "止まっている");
        leg((8, 0), 6, "右へ 8 px ずつ");
        leg((8, 8), 5, "右下へ 8 px ずつ");
        leg((0, -24), 4, "上へ 24 px ずつ（スクロール）");
        leg((-2, 0), 6, "左へ 2 px ずつ");
        leg((0, 120), 1, "下へ 120 px 跳ぶ（ページ送り）");
        leg((-24, -24), 3, "左上へ 24 px ずつ");
        leg((0, 0), 3, "止まっている");
        let other: Vec<(&str, f32, f32)> = LINES.iter().map(|&(_, x, y)| ("Network and internet", x, y)).collect();
        // 追う行（ページの座標の文字の箱。字の画素の外接矩形 + 2 px）
        let tracked = [1usize, 2, 4];
        let boxes: Vec<Rect> = tracked
            .iter()
            .map(|&i| {
                let (text, x, y) = LINES[i];
                let cov = p.coverage(text, 14.0, 400, false, (PW as u32, PH as u32), (x, y)).unwrap();
                let (mut x0, mut y0, mut x1, mut y1) = (PW, PH, 0, 0);
                for (k, c) in cov.iter().enumerate() {
                    if c[0] > 0.1 {
                        let (cx, cy) = (k % PW, k / PW);
                        (x0, y0, x1, y1) = (x0.min(cx), y0.min(cy), x1.max(cx + 1), y1.max(cy + 1));
                    }
                }
                Rect { x: x0 as i32 - 2, y: y0 as i32 - 2, w: (x1 - x0) as i32 + 4, h: (y1 - y0) as i32 + 4 }
            })
            .collect();
        for bg in ["flat", "gradient", "grain"] {
            let out = std::path::PathBuf::from(&dir).join(format!("motion_{bg}"));
            std::fs::create_dir_all(&out).unwrap();
            let pg = page(&p, bg, &LINES);
            let changed = page(&p, bg, &other);
            let (mut cx, mut cy) = (0, 0);
            // 画面の座標の箱（窓の絵は画面の (1000, 500)、ページの (200 - cx, 200 - cy) を映す）
            let screen = |r: Rect, cx: i32, cy: i32| Rect { x: r.x - 200 + cx + 1000, y: r.y - 200 + cy + 500, ..r };
            let first = view(&pg, 200, 200);
            let samples: Vec<Vec<u8>> = boxes.iter().map(|b| first.crop(screen(*b, 0, 0)).unwrap()).collect();
            let mut at: Vec<Option<Rect>> = boxes.iter().map(|b| Some(screen(*b, 0, 0))).collect();
            let mut frames = Vec::new();
            let n = path.len() + 3;
            for k in 0..n {
                let (img, what) = if k < path.len() {
                    let ((dx, dy), what) = path[k];
                    (cx, cy) = (cx + dx, cy + dy);
                    (view(&pg, 200 - cx, 200 - cy), what)
                } else {
                    (view(&changed, 200 - cx, 200 - cy), "文が替わった（ずらさずに隠す）")
                };
                // 見張りと同じ: 追っている行のずれを探し（ヒントを次へ渡す）、入れ物の多数決で決める
                let mut hint = None;
                let shifts: Vec<Option<(i32, i32)>> = at
                    .iter()
                    .zip(&samples)
                    .map(|(a, sample)| {
                        let a = (*a)?;
                        // 描いたときの画素と同じなら動いていない
                        if img.crop(a).is_some_and(|px| capture::diff_ratio(&px, sample) <= VERIFY_DIFF) {
                            return Some((0, 0));
                        }
                        let d = find_shift(&img, a, sample, AREA, hint, true);
                        if d.is_some() {
                            hint = d;
                        }
                        Some(d.unwrap_or((i32::MIN, 0)))
                    })
                    .collect();
                let live: Vec<usize> = (0..at.len()).filter(|&i| at[i].is_some()).collect();
                let moving: Vec<Option<(i32, i32)>> =
                    live.iter().map(|&i| shifts[i].filter(|d| d.0 != i32::MIN && *d != (0, 0))).collect();
                let still: Vec<bool> = live.iter().map(|&i| shifts[i] == Some((0, 0))).collect();
                let areas = vec![AREA; live.len()];
                let visible = vec![live.len(); live.len()];
                let moves = choose_moves(&areas, &moving, &visible, &vec![false; moving.len()]);
                for (j, &i) in live.iter().enumerate() {
                    if still[j] {
                        continue;
                    }
                    match moves[j] {
                        Some((dx, dy)) => at[i] = at[i].map(|r| Rect { x: r.x + dx, y: r.y + dy, ..r }),
                        None => at[i] = None,
                    }
                }
                let ppm = format!("f{k:03}.ppm");
                let mut buf = format!("P6\n{} {}\n255\n", img.w, img.h).into_bytes();
                for q in img.bgra.chunks(4) {
                    buf.extend([q[2], q[1], q[0]]);
                }
                std::fs::write(out.join(&ppm), buf).unwrap();
                // 箱は窓の絵の座標で。truth = 本当の位置（文が替わったあとは無し）
                let items: Vec<String> = (0..boxes.len())
                    .map(|i| {
                        let truth = screen(boxes[i], cx, cy);
                        let rel = |r: Rect| format!("[{},{},{},{}]", r.x - 1000, r.y - 500, r.w, r.h);
                        let ok = k < path.len() && at[i] == Some(truth) || k >= path.len() && at[i].is_none();
                        format!(
                            "{{\"name\":\"{}\",\"at\":{},\"truth\":{},\"ok\":{}}}",
                            LINES[tracked[i]].0,
                            at[i].map_or("null".into(), rel),
                            if k < path.len() { rel(truth) } else { "null".into() },
                            ok
                        )
                    })
                    .collect();
                frames.push(format!("{{\"file\":\"{ppm}\",\"what\":\"{what}\",\"items\":[{}]}}", items.join(",")));
            }
            std::fs::write(out.join("frames.json"), format!("[{}]", frames.join(",\n"))).unwrap();
        }
    }

    #[test]
    fn moves_need_two_votes_in_the_same_container() {
        let page_area = Rect { x: 0, y: 100, w: 800, h: 500 };
        let window = Rect { x: 0, y: 0, w: 800, h: 600 };
        // ページの中の 2 つが同じずれ → 動かす。窓の枠の 1 つは別の入れ物なので、ページの票を使えない
        let areas = [page_area, page_area, window];
        let shifts = [Some((0, -40)), Some((0, -40)), Some((0, -40))];
        assert_eq!(choose_moves(&areas, &shifts, &[3, 3, 2], &[false; 3]), vec![Some((0, -40)), Some((0, -40)), None]);
        // ずれがそろわない → 隠す。入れ物に見えている訳が 1 つだけなら、それ 1 つで動かす
        let shifts = [Some((0, -40)), Some((12, 0)), Some((5, 5))];
        assert_eq!(choose_moves(&areas, &shifts, &[2, 2, 1], &[false; 3]), vec![None, None, Some((5, 5))]);
        assert_eq!(choose_moves(&areas, &[None, None, None], &[2, 2, 1], &[false; 3]), vec![None, None, None]);
    }

    #[test]
    fn distinct_labels_can_move_independently_without_a_scroll_vote() {
        let same_area = Rect { x: 0, y: 0, w: 800, h: 600 };
        let shifts = [Some((10, 0)), Some((0, -12)), Some((-8, 6))];
        assert_eq!(choose_moves(&[same_area; 3], &shifts, &[3; 3], &[true, true, true]), shifts.to_vec());
        // 大きなジャンプや同名の個体は、個別採用条件を満たさなければ保留する。
        assert_eq!(
            choose_moves(&[same_area; 3], &shifts, &[3; 3], &[true, false, false]),
            vec![Some((10, 0)), None, None]
        );
    }

    #[test]
    fn independent_match_rejects_repeated_text_large_moves_and_crossings() {
        let mut map = Map::new();
        let mut a = placed(Vec::new(), Vec::new());
        a.text = "Settings".into();
        a.rel = Rect { x: 10, y: 30, w: 100, h: 20 };
        let mut b = placed(Vec::new(), Vec::new());
        b.id = 2;
        b.text = "Inventory".into();
        b.rel = Rect { x: 280, y: 70, w: 100, h: 20 };
        map.placements = vec![a, b];
        assert!(independent_match(&map, 0, (9, -4)));
        assert!(independent_match(&map, 1, (-12, 6)));
        assert!(!independent_match(&map, 0, (45, 0)));
        map.placements[1].text = "Settings".into();
        assert!(!independent_match(&map, 0, (9, -4)));
        map.placements[1].text = "Inventory".into();
        map.placements[1].rel.x = 40;
        map.placements[1].rel.y = 30;
        assert!(!independent_match(&map, 0, (20, 0)));
        map.placements[1].rel.x = 280;
        map.placements[1].rel.y = 70;
        map.placements[0].text = "OK".into();
        assert!(!independent_match(&map, 0, (6, 0)));
    }

    #[test]
    fn separate_text_labels_follow_different_short_moves_on_one_frame() {
        // 字の周囲の画素を模した三つの別パターン。追従器には同じ方向への 2 票がない。
        let area = Rect { x: 0, y: 0, w: 360, h: 180 };
        let at = [
            Rect { x: 25, y: 20, w: 78, h: 16 },
            Rect { x: 180, y: 70, w: 78, h: 16 },
            Rect { x: 80, y: 125, w: 78, h: 16 },
        ];
        let moves = [(12, 3), (-9, 4), (5, -11)];
        let blank = || crate::wgc::Frame {
            w: 360,
            h: 180,
            bgra: vec![240u8; 360 * 180 * 4],
            origin: (0, 0),
            id: 1,
            time: 0,
            dirty: None,
        };
        let mut before = blank();
        let mut after = blank();
        let draw = |img: &mut crate::wgc::Frame, r: Rect, salt: u32| {
            for y in 0..r.h as usize {
                for x in 0..r.w as usize {
                    let hash = (x as u32).wrapping_mul(1_664_525)
                        ^ (y as u32).wrapping_mul(22_695_477)
                        ^ salt.wrapping_mul(1_013_904_223);
                    if hash.rotate_left(9) % 7 < 3 {
                        let k = (((r.y as usize + y) * img.w as usize) + (r.x as usize + x)) * 4;
                        img.bgra[k..k + 3].fill(16);
                    }
                }
            }
        };
        for (i, &r) in at.iter().enumerate() {
            draw(&mut before, r, i as u32 + 1);
            draw(&mut after, Rect { x: r.x + moves[i].0, y: r.y + moves[i].1, ..r }, i as u32 + 1);
        }
        let mut map = Map::new();
        let names = ["Settings", "Inventory", "Downloads"];
        let mut found = Vec::new();
        for (i, &r) in at.iter().enumerate() {
            let sample = before.crop(r).unwrap();
            let d = find_shift(&after, r, &sample, area, None, true);
            assert_eq!(d, Some(moves[i]));
            let mut p = placed(sample, Vec::new());
            p.id = i as u64 + 1;
            p.text = names[i].into();
            p.rel = r;
            map.placements.push(p);
            found.push(d);
        }
        let trusted: Vec<bool> = (0..3).map(|i| independent_match(&map, i, moves[i])).collect();
        assert_eq!(trusted, vec![true, true, true]);
        assert_eq!(choose_moves(&[area; 3], &found, &[3; 3], &trusted), found);
    }

    #[test]
    fn full_search_order_rotates_between_frames() {
        let changed = [0, 1, 2, 3, 4];
        let first: Vec<usize> = (0..changed.len())
            .map(|turn| {
                let mut order = changed.to_vec();
                rotate_search_order(&mut order, turn);
                order[0]
            })
            .collect();
        assert_eq!(first, changed);
        let mut empty: Vec<usize> = Vec::new();
        rotate_search_order(&mut empty, 3);
        assert!(empty.is_empty());
    }

    #[test]
    fn ocr_lines_on_text_k2_calls_japanese_are_dropped() {
        use crate::k2::decode::Script;
        let seen = |r: Rect, script| K2Seen { rect: r, script, x_height: 8.0, geometry: None };
        let ja = seen(Rect { x: 100, y: 100, w: 200, h: 24 }, Script::Japanese);
        // 日本語の行の上の OCR の行（でたらめな英字）は捨てる
        assert!(on_japanese(&[ja], Rect { x: 110, y: 104, w: 120, h: 16 }));
        // 英語の行とも重なる所（英語の中の日本語の名前など）は捨てない
        let en = seen(Rect { x: 220, y: 100, w: 200, h: 24 }, Script::Latin);
        assert!(!on_japanese(&[ja, en], Rect { x: 110, y: 104, w: 300, h: 16 }));
        // 半分も重ならない行は捨てない
        assert!(!on_japanese(&[ja], Rect { x: 280, y: 104, w: 120, h: 16 }));
        // K2 を使っていなければ何も捨てない
        assert!(!on_japanese(&[], Rect { x: 110, y: 104, w: 120, h: 16 }));
    }

    /// 幅 `w`・高さ 20 の暗い絵に、`ink` の [x0, x1) の列だけ明るい字を描く。
    fn strip(w: usize, ink: &[(usize, usize)]) -> Vec<u8> {
        let mut px = vec![0u8; w * 20 * 4];
        for y in 4..16 {
            for &(x0, x1) in ink {
                for x in x0..x1 {
                    px[(y * w + x) * 4..(y * w + x) * 4 + 3].copy_from_slice(&[220, 220, 220]);
                }
            }
        }
        px
    }

    #[test]
    fn pieces_with_an_ordinary_gap_in_the_pixels_are_one_line() {
        // 字の幅 4・字の間 2・語の間 6 の 2 つの語の切れ端 ×2。間の空きが 8（語の間くらい）ならつなぐ
        let word = |x: usize| (0..4).map(move |i| (x + i * 6, x + i * 6 + 4));
        let mut ink: Vec<_> = word(0).chain(word(28)).collect();
        ink.extend(word(58).chain(word(86)));
        let px = strip(120, &ink);
        let a = Rect { x: 0, y: 2, w: 50, h: 16 };
        let b = Rect { x: 58, y: 2, w: 50, h: 16 };
        assert!(same_line_by_pixels(&px, 120, a, b));
        // 間が 40 空いている（別の札）ならつながない
        let mut far: Vec<_> = word(0).chain(word(28)).collect();
        far.extend(word(90).chain(word(118)));
        let px = strip(150, &far);
        assert!(!same_line_by_pixels(&px, 150, a, Rect { x: 90, y: 2, w: 50, h: 16 }));
        // OCR が間の字を読み落としていても（箱の間 30）、画素に字が続いていればつなぐ
        let mut missed: Vec<_> = word(0).chain(word(28)).collect();
        missed.extend(word(58).chain(word(86)).chain(word(114)));
        let px = strip(150, &missed);
        assert!(same_line_by_pixels(&px, 150, Rect { x: 0, y: 2, w: 22, h: 16 }, Rect { x: 86, y: 2, w: 50, h: 16 }));
    }

    #[test]
    fn ocr_pieces_on_one_k2_line_become_one_line() {
        use crate::k2::decode::Script;
        let k2 = K2Seen {
            rect: Rect { x: 100, y: 540, w: 1120, h: 30 },
            script: Script::Latin,
            x_height: 9.0,
            geometry: None,
        };
        let piece = |text: &str, x: i32, w: i32| ocr::Line { text: text.into(), rect: Rect { x, y: 545, w, h: 22 } };
        let (lines, n) = join_on_k2_lines(
            vec![piece("In the alley by the Tide Tower, a shadowy", 700, 520), piece("\"Destroy you all!\"", 145, 500)],
            &[k2],
        );
        assert_eq!(n, 1);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].text, "\"Destroy you all!\" In the alley by the Tide Tower, a shadowy");
        // K2 の行に乗らない行はそのまま
        let (lines, n) = join_on_k2_lines(vec![piece("Give up", 640, 70)], &[]);
        assert_eq!((lines.len(), n), (1, 0));
    }

    #[test]
    fn ocr_lines_where_k2_sees_no_text_are_dropped() {
        use crate::k2::decode::Script;
        let line = |text: &str| ocr::Line { text: text.into(), rect: Rect { x: 50, y: 260, w: 220, h: 14 } };
        let at = |script| K2Seen { rect: Rect { x: 48, y: 256, w: 230, h: 20 }, script, x_height: 7.0, geometry: None };
        // ゲージを字に読んだ物: K2 は何も見ていないか、ほかの書きの物を見た
        assert!(without_text(&[], &line("I —••••••••VVØØØC—U••")));
        assert!(without_text(&[at(Script::Other)], &line("I —••••••••VVØØØC—U••")));
        // K2 の受け持つ大きさの外（高 DPI の大きな見出し・小さすぎる字）は、K2 が見なくても残す
        let big = ocr::Line { text: "Settings".into(), rect: Rect { x: 50, y: 200, w: 300, h: 48 } };
        let tiny = ocr::Line { text: "Version 1.2".into(), rect: Rect { x: 50, y: 200, w: 60, h: 6 } };
        assert!(!without_text(&[], &big) && !without_text(&[], &tiny));
        // 短い語（英字 3 字以下）は K2 が見なくても残す
        assert!(!without_text(&[], &line("› PC ›")));
        // 英語の行・日本語の行の上なら残す。ほかの書きでも、英字が多ければ残す
        assert!(!without_text(&[at(Script::Latin)], &line("You will gain Money faster")));
        assert!(!without_text(&[at(Script::Japanese)], &line("Config")));
        assert!(!without_text(&[at(Script::Other)], &line("Money faster")));
    }

    #[test]
    fn an_ocr_line_takes_the_k2_english_line_on_it() {
        use crate::k2::decode::Script;
        let seen = [
            K2Seen { rect: Rect { x: 0, y: 0, w: 300, h: 20 }, script: Script::Latin, x_height: 7.0, geometry: None },
            K2Seen { rect: Rect { x: 0, y: 30, w: 300, h: 20 }, script: Script::Latin, x_height: 9.0, geometry: None },
            K2Seen {
                rect: Rect { x: 0, y: 60, w: 300, h: 20 },
                script: Script::Japanese,
                x_height: 9.0,
                geometry: None,
            },
        ];
        // OCR の行（上下が詰まった箱）は、いちばん重なる英語の行を取る
        assert_eq!(hint_for(&seen, Rect { x: 10, y: 33, w: 200, h: 12 }).map(|s| s.x_height), Some(9.0));
        // 日本語の行・重ならない所は取らない
        assert!(hint_for(&seen, Rect { x: 10, y: 63, w: 200, h: 12 }).is_none());
        assert!(hint_for(&seen, Rect { x: 10, y: 90, w: 200, h: 12 }).is_none());
        // 四辺形の外接矩形は、外へ丸める
        let q = [[1.5, 2.5], [10.2, 2.5], [10.2, 8.1], [1.5, 8.1]];
        assert_eq!(quad_bounds(&q), Rect { x: 1, y: 2, w: 10, h: 7 });
    }

    #[test]
    fn an_unread_translation_is_kept_only_where_k2_still_sees_text() {
        // flashback の「Continue」（1 行 38 px）: 次の場面で K2 が字を見ない → 残さない
        let src = Rect { x: 223, y: 822, w: 147, h: 38 };
        let dialogue = Rect { x: 135, y: 782, w: 865, h: 32 };
        assert!(!k2_may_see(Some(&[dialogue]), src, 1));
        // 字がまだある（K2 の行が重なる）・K2 を使えなかった回・K2 が見られない大きな見出し（1 行 60 px）は残してよい
        assert!(k2_may_see(Some(&[Rect { x: 230, y: 826, w: 120, h: 28 }]), src, 1));
        assert!(k2_may_see(None, src, 1));
        assert!(k2_may_see(Some(&[]), Rect { x: 0, y: 0, w: 400, h: 60 }, 1));
    }

    #[test]
    fn k2_rereads_small_text_from_a_doubled_crop() {
        // 4x2 の絵の (1, 0)-(3, 2) を 2 倍に: 画素がそのまま縦横 2 つずつ並ぶ
        let px: Vec<u8> = (0..8u8).flat_map(|i| [i, i, i, 255]).collect();
        let out = scaled_crop(&px, 4, Rect { x: 1, y: 0, w: 2, h: 2 }, 2);
        let firsts: Vec<u8> = out.chunks(4).map(|p| p[0]).collect();
        assert_eq!(firsts, vec![1, 1, 2, 2, 1, 1, 2, 2, 5, 5, 6, 6, 5, 5, 6, 6]);
    }

    #[test]
    fn ocr_lines_under_text_that_uia_now_reads_are_dropped() {
        // Edge: 最初の読み取りでは UIA の文書が無く、OCR が見出しを読んだ。あとで UIA が同じ見出しを読んだ
        let uia = [Rect { x: 28, y: 330, w: 787, h: 30 }, Rect { x: 28, y: 362, w: 600, h: 30 }];
        let heading = [Rect { x: 29, y: 336, w: 785, h: 22 }, Rect { x: 29, y: 366, w: 590, h: 22 }];
        assert!(under_uia(&heading, &uia));
        // UIA で読めない所（ページの中の画像の字）は OCR のまま
        assert!(!under_uia(&[Rect { x: 29, y: 600, w: 300, h: 22 }], &uia));
    }

    #[test]
    fn ocr_misreads_count_as_the_same_text() {
        assert!(similar("Settinqs saved", "Settings saved"));
        assert!(similar("Kai is typing.", "Kai is typing..."));
        assert!(!similar("3 new messages", "4 new messages"));
        assert!(!similar("Save", "Open"));
        assert!(iou(Rect { x: 0, y: 0, w: 100, h: 20 }, Rect { x: 2, y: 1, w: 100, h: 20 }) > 0.8);
    }

    #[test]
    fn kinds() {
        assert_eq!(kind_of("msedge.exe"), "web");
        assert_eq!(kind_of("Code.exe"), "devtool");
        assert_eq!(kind_of("Discord.exe"), "chat");
        assert_eq!(kind_of("explorer.exe"), "desktop");
    }

    #[test]
    fn width_budget_counts_full_width_characters() {
        let b = UiaBlock {
            role: "text",
            text: "x".into(),
            lines: vec![Rect { x: 0, y: 0, w: 200, h: 20 }, Rect { x: 0, y: 24, w: 100, h: 20 }],
            font: Some(crate::uia::Font { family: "Segoe UI".into(), size_pt: 7.5, weight: 400, italic: false }),
            fg: None,
            bg: None,
            ocr: false,
            clip: None,
            hints: Vec::new(),
        };
        // 7.5 pt × 1.0 × 96/72 = 10 px → (200 + 100) / 10 = 30
        assert_eq!(width_budget(&b, 1.0), 30);
    }

    // ---- ブロックごとに止まったか・字だけで比べる（architecture-next §17.1） ----

    /// 取り込んだ範囲 40x20（窓の (0, 0)）、文字の箱 (5, 5, 30, 10)。字は 4 px ごとの縦線（色 240）、地は `ground`
    fn bar_picture(ground: u8, ink_at: impl Fn(i32, i32) -> bool) -> Vec<u8> {
        let mut px = Vec::with_capacity(40 * 20 * 4);
        for y in 0..20 {
            for x in 0..40 {
                let v = if ink_at(x, y) { 240 } else { ground };
                px.extend([v, v, v, 255]);
            }
        }
        px
    }

    fn bars(x: i32, y: i32) -> bool {
        (5..35).contains(&x) && (5..15).contains(&y) && x % 4 == 1
    }

    fn placed(sample: Vec<u8>, ink: Vec<u8>) -> Placement {
        let rel = Rect { x: 5, y: 5, w: 30, h: 10 };
        Placement {
            id: 1,
            piece: 1,
            container: ROOT,
            role: "line",
            text: "Health".into(),
            rel,
            misses: 0,
            block: UiaBlock {
                role: "line",
                text: "Health".into(),
                lines: vec![rel],
                font: None,
                fg: None,
                bg: None,
                ocr: true,
                clip: None,
                hints: Vec::new(),
            },
            ja: "体力".into(),
            region: Rect { x: 0, y: 0, w: 40, h: 20 },
            footprint: rel,
            sample,
            ink,
            recipe: None,
            careful_at: None,
            drawn_at: Instant::now(),
            raster_scale: 1.0,
            verify_until: None,
            note: false,
            paused: false,
            paused_at: None,
            moved_at: None,
            held_at: None,
            ground: Vec::new(),
            seen: true,
        }
    }

    #[test]
    fn text_that_was_still_fading_in_when_drawn_counts_as_changed() {
        // 描いたとき: 字の芯（4 px ごとの縦線）は薄く 150、その隣の細い線は地とほぼ同じ 108（字の画素に入らなかった）。
        // 今: どちらも 240 まで濃くなった。消したのは薄い芯の分だけなので、細い線の英語が訳の下から透ける
        let faint = |x: i32, y: i32| (5..35).contains(&x) && (5..15).contains(&y) && x % 4 == 2;
        let mut sample = bar_picture(100, bars);
        for i in 0..800usize {
            let (x, y) = ((i % 40) as i32, (i / 40) as i32);
            let v = if bars(x, y) {
                150
            } else if faint(x, y) {
                108
            } else {
                100
            };
            sample[i * 4..i * 4 + 3].copy_from_slice(&[v, v, v]);
        }
        let ink: Vec<u8> = (0..800).map(|i| u8::from(bars(i % 40, i / 40))).collect();
        let s = placed(sample, ink);
        let (part, view) = (s.region, Rect { x: 0, y: 0, w: 800, h: 600 });
        let c = compare(&s, &bar_picture(100, |x, y| bars(x, y) || faint(x, y)), part, view).unwrap();
        assert!(c.text_changed(), "{c:?}");
    }

    #[test]
    fn the_ground_may_move_under_text_that_stays() {
        let ink: Vec<u8> = (0..800).map(|i| u8::from(bars(i % 40, i / 40))).collect();
        let s = placed(bar_picture(100, bars), ink);
        let (part, view) = (s.region, Rect { x: 0, y: 0, w: 800, h: 600 });
        let look = |now: Vec<u8>| compare(&s, &now, part, view).unwrap();
        // 地だけが 60 明るくなった（3D の場面の上の HUD）: 字は同じ、地は描き直す
        let c = look(bar_picture(160, bars));
        assert!(!c.text_changed() && c.ground_changed(), "{c:?}");
        // 前の比べ方（文字の箱の全部の画素）なら、変わったと数えて隠していた
        let old = Placement { ink: Vec::new(), ..placed(bar_picture(100, bars), Vec::new()) };
        assert!(compare(&old, &bar_picture(160, bars), part, view).unwrap().text_changed());
        // ClearType の字: 字の画素の 1 つの色（ここでは青）は地の色のまま。地が変わるとその色も一緒に変わるが、
        // 字は同じ
        let cleartype = |ground: u8| {
            let mut px = bar_picture(ground, bars);
            for i in (0..800).filter(|&i| bars(i % 40, i / 40)) {
                px[i as usize * 4] = ground;
            }
            px
        };
        let ink: Vec<u8> = (0..800).map(|i| u8::from(bars(i % 40, i / 40))).collect();
        let ct = placed(cleartype(100), ink);
        let c = compare(&ct, &cleartype(160), part, view).unwrap();
        assert!(!c.text_changed() && c.ground_changed(), "{c:?}");
        // 字が 2 px ずれた・消えた: 字が変わった
        assert!(look(bar_picture(100, |x, y| bars(x - 2, y))).text_changed());
        assert!(look(bar_picture(100, |_, _| false)).text_changed());
        assert!(look(bar_picture(160, |_, _| false)).text_changed(), "地が変わって字も消えた");
        // 何も変わらない
        let c = look(bar_picture(100, bars));
        assert!(!c.text_changed() && !c.ground_changed(), "{c:?}");
        // 字が増えた（間に字が書き足された）: 字が変わった
        assert!(look(bar_picture(100, |x, y| bars(x, y) || bars(x - 2, y))).text_changed());
        // 地が全体に少しだけ（16）明るくなった: どの画素も 24 は超えないが、平均が動いたので地は変わった
        let c = look(bar_picture(116, bars));
        assert!(!c.text_changed() && c.ground_changed(), "{c:?}");
        // 地の細かい揺れ（±12、平均は動かない）では、描き直さない
        let noisy = bar_picture(100, bars)
            .chunks(4)
            .enumerate()
            .flat_map(|(i, p)| {
                let v = if bars((i % 40) as i32, (i / 40) as i32) {
                    p[0]
                } else {
                    if i % 2 == 0 {
                        112
                    } else {
                        88
                    }
                };
                [v, v, v, 255]
            })
            .collect::<Vec<u8>>();
        let c = look(noisy);
        assert!(!c.text_changed() && !c.ground_changed(), "{c:?}");
    }

    #[test]
    fn stillness_is_kept_per_cell() {
        // 窓の絵 160x80（画面の (100, 50)）。間引いた絵は 40x20、升は 16 px 角（10 x 5 升）
        let thumb = |changed: &[(usize, usize)]| {
            let mut px = vec![0u8; 40 * 20];
            for &(x, y) in changed {
                px[y * 40 + x] = 200;
            }
            Thumb { frame_id: 0, w: 40, h: 20, px }
        };
        let mut calm = Calm::new();
        let t0 = Instant::now();
        calm.update(&thumb(&[]), (100, 50), t0);
        let t1 = t0 + Duration::from_millis(500);
        // 右上の升（x 112..128、y 0..16）の中で 2 画素変わった。左の升の 1 画素だけの変化（カーソルの点など）は数えない
        calm.update(&thumb(&[(29, 1), (30, 2), (2, 2)]), (100, 50), t1);
        let after = t0 + Duration::from_millis(250);
        assert!(!calm.still_since(Rect { x: 100 + 115, y: 50 + 4, w: 6, h: 6 }, after));
        assert!(calm.still_since(Rect { x: 100, y: 50, w: 40, h: 30 }, after));
        assert!(calm.still_since(Rect { x: 100 + 115, y: 50 + 20, w: 6, h: 6 }, after), "下の升は止まっている");
        // 窓が動いた（左上が変わった）: 全部の升が変わったとする
        calm.update(&thumb(&[]), (110, 50), t1);
        assert!(!calm.still_since(Rect { x: 110, y: 50, w: 10, h: 10 }, after));
    }

    #[test]
    fn a_line_scrolling_past_the_edge_leaves_the_view() {
        let area = Rect { x: 0, y: 100, w: 400, h: 300 };
        let bounds = Rect { x: 0, y: 0, w: 800, h: 600 };
        let line = Rect { x: 20, y: 110, w: 200, h: 20 };
        assert!(!leaves_view(line, (0, -5), area, bounds), "まだ半分以上見えている");
        assert!(leaves_view(line, (0, -25), area, bounds), "上端から半分以上出た");
        assert!(!leaves_view(line, (0, 25), area, bounds));
    }

    #[test]
    fn slow_fades_add_up() {
        // 1 フレームに 10 ずつ濃くなる升: 前のフレームとの差は 24 に届かないが、変わったときの絵との差は届く
        let shade = |v: u8| Thumb { frame_id: 0, w: 4, h: 4, px: vec![v; 16] };
        let mut calm = Calm::new();
        let t0 = Instant::now();
        calm.update(&shade(0), (0, 0), t0);
        let mut changed_at = Vec::new();
        for k in 1..=6u8 {
            let t = t0 + Duration::from_millis(16 * k as u64);
            calm.update(&shade(10 * k), (0, 0), t);
            if calm.changed[0] {
                changed_at.push(k);
            }
        }
        assert_eq!(changed_at, vec![3, 6]);
    }

    #[test]
    fn a_region_settles_only_when_all_of_it_has() {
        // 升 4 x 1（窓の絵 64x16 → 間引いて 16x4）。左の 2 升が先に変わって止まり、右の 2 升はまだ変わっている
        let px = |cells: &[usize], v: u8| {
            let mut p = vec![0u8; 16 * 4];
            for &c in cells {
                for y in 0..4 {
                    for x in 0..4 {
                        p[y * 16 + c * 4 + x] = v;
                    }
                }
            }
            Thumb { frame_id: 0, w: 16, h: 4, px: p }
        };
        let mut calm = Calm::new();
        let t0 = Instant::now() - Duration::from_millis(1000);
        calm.update(&px(&[], 0), (0, 0), t0);
        calm.update(&px(&[0, 1], 200), (0, 0), t0 + Duration::from_millis(100));
        calm.update(&px(&[0, 1, 2, 3], 200), (0, 0), Instant::now());
        assert!(!calm.settled_since(t0, Duration::from_millis(200)), "右の升がまだ動いている");
        assert!(calm.settled_since(t0, Duration::ZERO));
    }
}
