//! 自作の文字の検出器 K2（M8）。幹は NPU で動かし（npu.rs）、生の出力を Rust で復号する（decode.rs）。
//! 取り決めは docs/model-io-contract.md、モデルの作りは docs/model-design.md。
//!
//! 窓の絵は原寸のタイルに切る（重ね 64 px。右端・下端は窓の端に合わせた最後のタイルを足す。
//! docs/handoff/model/decode/tiles.py と同じ切り方）。タイルごとに復号し、継ぎ目の行を `stitch` でつなぐ。
//! タイルの大きさは 640x352 と 1280x704（同じ重み）から、窓を速く覆えるほうを選ぶ（時間の比は決めてある。`pick`）。
//! 同じ環境に R1（行を読むモデル。reader.rs）と W1（見る係。watcher.rs）も載せる。

pub mod choose;
// 復号は全部（部品・隔絶の面も）写して試験している。本体が今使うのは行だけ（部品・入れ物は段階 5）
#[allow(dead_code)]
pub mod decode;
pub mod host;
pub mod npu;
pub mod reader;
pub mod watcher;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

use decode::{Line, Meta, Placement, Planes};
use npu::{Info, Input, Npu, Shape, Tensor};

/// 行として使う点数の下限（K2 v2。coordination 2026-10-29 の答え）。
pub const MIN_SCORE: f32 = 0.6;
/// タイルの重ね
const OVERLAP: usize = 64;
/// 幹のファイル（`%USERPROFILE%\.kasane\k2\` の中）。大きさごとに、前から順にあれば使う。新しい幹が先（K2 v6: 本物の窓の
/// 読めない箱 33 → 21、モデル側 2026-10-30）、同じ幹では uint8 の入力の版が先（出力は float の版と同じで、4〜7% 速い）。
/// いちばん先は出力が `text` だけの版（`text` は同じ。ほかの頭の受け渡しが無いぶん、NPU で 640x352 4.25 → 3.30 ms・
/// 1280x704 13.1 → 11.6 ms、モデル側 2026-10-30）。部品の頭（`widget` など）を使うときは、全部の頭の版に戻す
const SMALL: [&str; 4] = ["k2_v6_int8_u8_text.onnx", "k2_v6_int8_u8.onnx", "k2_v2_int8_u8.onnx", "k2_v2_int8.onnx"];
const LARGE: [&str; 3] =
    ["k2_v6_1280x704_int8_u8_text.onnx", "k2_v6_1280x704_int8_u8.onnx", "k2_v2_1280x704_int8_u8.onnx"];
const READER: [&str; 2] = ["r1v8a_npu_int8.onnx", "r1v3_npu_int8.onnx"];
/// W1（見る係。`kasane.model` が `watcher`。uint8 の入力の版）。v3 が先（本物の画面で学び直した: 背景だけ変わった字を
/// 落ち着いたと見る率が 7 Days で 30% → 46%。入出力は v2 と同じ。2026-11-07）、なければ v2（相関の層で大きい動きも
/// 測る。NPU 2.6 ms）、v1
const WATCHER: [&str; 3] = ["w1v3_int8_u8.onnx", "w1v2_int8_u8.onnx", "w1_int8_u8.onnx"];

/// 原寸のタイルの左上の並び（1 つの向き）。窓がタイルより小さければ 0 だけ。
fn starts(n: usize, size: usize) -> Vec<usize> {
    if n <= size {
        return vec![0];
    }
    let mut v: Vec<usize> = (0..n - size).step_by(size - OVERLAP).collect();
    v.push(n - size);
    v
}

/// 窓どうしで 1 つの検出器を使う（ONNX Runtime の環境と EP の登録は、プロセスに 1 つだけ）。
enum Shared {
    Off,
    Loading,
    Ready(Box<Detector>),
}

static SHARED: Mutex<Shared> = Mutex::new(Shared::Off);
static STARTED: AtomicBool = AtomicBool::new(false);
/// 検出器が開いていて、W1（見る係）を読み込んでいる
static WATCHER_READY: AtomicBool = AtomicBool::new(false);

/// W1 を使えるか（検出器が開いていて、W1 がある）。鍵を取らないので、見張りが毎フレーム聞いてよい。使えない間は、
/// W1 の入力（窓全体の縮小）を作らない（NPU の無い PC で、毎フレーム窓全体を縮めていた）。
pub fn can_watch() -> bool {
    WATCHER_READY.load(Ordering::Acquire)
}

/// 検出器を開いている途中か（開き始めて、まだ開けた・開けなかったが決まっていない）。ほかが使っている間は false
/// （開けている）。
pub fn loading() -> bool {
    SHARED.try_lock().is_ok_and(|s| matches!(*s, Shared::Loading))
}

/// 裏のスレッドで検出器を開く（1 回だけ。EPContext があれば 2 秒ほど、初回は NPU 向けのコンパイルで 20 秒ほど）。
/// 開けなければ理由を 1 回だけ出して、以後は使わない（NPU の無い PC・DLL やモデルが無いなど）。
pub fn start() {
    if STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    if let Ok(mut s) = SHARED.lock() {
        *s = Shared::Loading;
    }
    open_later(Duration::ZERO, 0);
}

/// NPU を子のプロセスで動かすか（既定。`KASANE_NPU_HOST=0` なら前と同じく kasane の中で）。host.rs。
/// 試験（`cargo test`）では中で: 子に立てる exe が試験の物で、`npu-host` を知らない。
pub fn use_host() -> bool {
    !cfg!(test) && !std::env::var("KASANE_NPU_HOST").is_ok_and(|v| matches!(v.trim(), "0" | "off" | "no" | "false"))
}

/// 子の NPU が落ちた時刻（近いものだけ。立て直すのを待つ長さを決める）
static LOSSES: Mutex<Vec<Instant>> = Mutex::new(Vec::new());

/// 落ちた（開き直せなかった）時刻を足し、立て直すまで待つ長さと、10 分のうち何回目かを返す。続けて落ちるほど
/// 間を空ける（1 回目はすぐ、2 回目 5 秒、3 回目 30 秒、4 回目 2 分）。5 回目はあきらめる（None）。
fn next_try() -> Option<(Duration, usize)> {
    let n = LOSSES.lock().map_or(1, |mut l| {
        l.retain(|t| t.elapsed() < Duration::from_secs(600));
        l.push(Instant::now());
        l.len()
    });
    let secs = match n {
        1 => 0,
        2 => 5,
        3 => 30,
        4 => 120,
        _ => return None,
    };
    Some((Duration::from_secs(secs), n))
}

/// 子の NPU が落ちた・止めた: 検出器を捨てて、開いている途中に戻し（呼ぶ側は None で、窓全体の OCR だけで読む。
/// 開き終えたら読み直す）、裏で立て直す。10 分で 5 回落ちたら、kasane を起動し直すまで使わない。
fn lost(s: &mut Shared, why: &str) {
    WATCHER_READY.store(false, Ordering::Release);
    match next_try() {
        Some((wait, n)) => {
            *s = Shared::Loading;
            eprintln!("K2（NPU）を立て直します（{why}。10 分で {n} 回目、{} 秒後）", wait.as_secs());
            open_later(wait, n);
        }
        None => {
            *s = Shared::Off;
            eprintln!("K2（NPU）が 10 分で 5 回落ちたので、使うのをやめます（{why}）。窓全体の OCR だけで読みます");
        }
    }
}

/// `wait` だけ待ってから、裏のスレッドで検出器を開き、`SHARED` に置く。`again` は立て直しの何回目か（記録用）。
fn open_later(wait: Duration, again: usize) {
    let _ = std::thread::Builder::new().name("kasane-k2-open".into()).spawn(move || {
        std::thread::sleep(wait);
        // EP の場所を探すのに WinRT（PackageManager）を使う
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let started = Instant::now();
        let opened = if use_host() { Detector::open_host() } else { Detector::open() };
        let next = match opened {
            Ok(d) => {
                let again = if again > 0 { format!("、立て直し {again} 回目") } else { String::new() };
                eprintln!("K2（NPU）を使います: {}（{:.1} 秒{again}）", d.about(), started.elapsed().as_secs_f32());
                WATCHER_READY.store(d.can_watch(), Ordering::Release);
                Shared::Ready(Box::new(d))
            }
            Err(e) => {
                eprintln!("K2（NPU）を使えません: {e}");
                // 立て直しで開けない: 間を空けてもう一度（開いている途中のまま）
                if again > 0 {
                    if let Some((wait, n)) = next_try() {
                        eprintln!("K2（NPU）を {} 秒後にもう一度開きます（10 分で {n} 回目）", wait.as_secs());
                        open_later(wait, n);
                        return;
                    }
                }
                Shared::Off
            }
        };
        if let Ok(mut s) = SHARED.lock() {
            *s = next;
        }
    });
}

/// NPU を動かす子のプロセスが使った CPU の時間（秒）と、作業セットの最大・いまのコミット（MB）。子が無い
/// （kasane の中で動かしている・開いていない）なら None。計測用（`kasane bench replay` が本体の分に足す）。
pub fn host_usage() -> Option<(f64, f64, f64)> {
    let s = SHARED.lock().ok()?;
    match &*s {
        Shared::Ready(d) => match &d.npu {
            Runner::Host(c) => Some(c.usage()),
            Runner::Here(_) => None,
        },
        _ => None,
    }
}

/// 鍵を取った検出器で `f` をする。開いていない・使えなければ None。子の NPU が落ちていたら、立て直しを頼んで None。
fn with_ready<R>(s: &mut Shared, f: impl FnOnce(&mut Detector) -> R) -> Option<R> {
    let Shared::Ready(d) = s else { return None };
    let r = f(d);
    if let Some(why) = d.lost() {
        lost(s, &why);
        return None;
    }
    Some(r)
}

/// 検出器が開いていて空いていれば、窓の絵から行を見つける。開いている途中・使えない・ほかの窓が使っている
/// 途中なら None（待たない。次の回に）。
pub fn detect(bgra: &[u8], w: usize, h: usize) -> Option<Result<(Vec<Line>, Timing), String>> {
    let mut s = SHARED.try_lock().ok()?;
    with_ready(&mut s, |d| d.detect(bgra, w, h))
}

/// `detect` と同じだが、ほかが使っている間は待つ（OCR を読む係のスレッド用。見張りのスレッドの W1 が使っていても
/// あきらめない。見張りのスレッドからは呼ばない）。
pub fn detect_wait(bgra: &[u8], w: usize, h: usize) -> Option<Result<(Vec<Line>, Timing), String>> {
    let mut s = SHARED.lock().ok()?;
    with_ready(&mut s, |d| d.detect(bgra, w, h))
}

/// R1 を使えるか（検出器が開いていて R1 がある: Some(true)。ほかが使っている間は待つ。読む係のスレッド用）。
/// 開いていない・R1 が無ければ None
pub fn can_read_now() -> Option<bool> {
    let s = SHARED.lock().ok()?;
    matches!(&*s, Shared::Ready(d) if d.can_read()).then_some(true)
}

/// 1 回で鍵を持ったまま R1 に流す行の数（設計 wave3 §3 の R-b と同じ 8 本）。間で鍵を放すので、行の多い画面を
/// 読んでいる間も、見張りのスレッドの W1（`watch`。待たない）が割り込める
pub const READ_CHUNK: usize = 8;

/// `read` と同じだが、ほかが使っている間は待つ（OCR を読む係のスレッド用）。行を正面に直すのは鍵の外で（CPU。
/// 1 行 1 ms ほど）、R1 に流すのは `READ_CHUNK` 本ずつ鍵を取って。途中で検出器が使えなくなれば None。
pub fn read_wait(bgra: &[u8], w: usize, h: usize, lines: &[ReadLine]) -> Option<Result<Vec<Reading>, String>> {
    {
        let s = SHARED.lock().ok()?;
        if !matches!(&*s, Shared::Ready(d) if d.can_read()) {
            return None;
        }
    }
    let mut out = Vec::with_capacity(lines.len());
    for chunk in lines.chunks(READ_CHUNK) {
        let cut: Vec<_> = chunk.iter().map(|l| Detector::cut(bgra, w, h, l)).collect();
        let mut s = SHARED.lock().ok()?;
        let read = with_ready(&mut s, |d| {
            chunk.iter().zip(cut).map(|(l, c)| d.read_cut(l, c)).collect::<Result<Vec<_>, _>>()
        })?;
        match read {
            Ok(r) => out.extend(r),
            Err(e) => return Some(Err(e)),
        }
    }
    Some(Ok(out))
}

/// 検出器が開いていて空いていれば、R1 で行を読む（`Detector::read`）。開いている途中・R1 が無い・ほかの窓が使っている
/// 途中なら None。
pub fn read(bgra: &[u8], w: usize, h: usize, lines: &[ReadLine]) -> Option<Result<Vec<Reading>, String>> {
    let mut s = SHARED.try_lock().ok()?;
    if !matches!(&*s, Shared::Ready(d) if d.can_read()) {
        return None;
    }
    with_ready(&mut s, |d| d.read(bgra, w, h, lines))
}

/// 検出器が開いていて空いていれば、W1 に 3 フレームを流す（`Detector::watch`）。開いている途中・W1 が無い・ほかの窓が
/// 使っている途中なら None。
pub fn watch(input: &mut [u8]) -> Option<Result<npu::Tensor, String>> {
    let mut s = SHARED.try_lock().ok()?;
    if !matches!(&*s, Shared::Ready(d) if d.watcher.is_some()) {
        return None;
    }
    with_ready(&mut s, |d| d.watch(input))
}

/// 窓（幅 `w`・高さ `h`）を `tw` x `th` のタイルで覆う枚数（重ね 64 px）。
pub fn tile_count(w: usize, h: usize, tw: usize, th: usize) -> usize {
    starts(w, tw).len() * starts(h, th).len()
}

/// 使うモデル: `KASANE_K2_MODEL` があればそれだけ。無ければ 640x352 と 1280x704 と R1 の、あるうちの最初の物。
pub fn model_paths() -> Vec<PathBuf> {
    if let Some(p) = std::env::var_os("KASANE_K2_MODEL") {
        return vec![PathBuf::from(p)];
    }
    // 配った形では exe の隣の k2 にある（無ければデータの置き場所の k2）
    let dirs: Vec<PathBuf> = crate::panel::bundled("k2").into_iter().chain([crate::panel::dir().join("k2")]).collect();
    // KASANE_R1: 読む R1 のファイルの名前（k2 のフォルダの中）。版を比べるとき（kasane eval score）に使う
    let env_reader = std::env::var("KASANE_R1").ok();
    let reader: Vec<&str> = match &env_reader {
        Some(n) => vec![n.as_str()],
        None => READER.to_vec(),
    };
    [&SMALL[..], &LARGE[..], &reader[..], &WATCHER[..]]
        .iter()
        .filter_map(|names| names.iter().flat_map(|n| dirs.iter().map(move |d| d.join(n))).find(|p| p.exists()))
        .collect()
}

/// 1280x704 のタイル 1 回は、640x352 の何回分の時間か（AMD の NPU。モデル側の測定 3.30 ms と 11.6 ms、起動 51 回の中央値
/// 3.5・9 割が 3.2〜3.8）
const LARGE_PER_SMALL: f32 = 3.5;

/// 窓（幅 `w`・高さ `h`）をいちばん速く覆えるモデルの番号（タイルの数 × 1 回の時間。同じなら前の物）。
/// 1 回の時間は、知っている大きさなら決まった比で見る。起動のときに測った時間で選ぶと、NPU がほかで少し混んでいただけで
/// 選ぶタイルが変わり、行の切れ目も変わって、同じ画面が起動のたびに違って読めた（小さいタイルがちょうど 3 倍要る窓は多い）
fn pick(models: &[(Shape, f32)], w: usize, h: usize) -> usize {
    let known = |s: &Shape| match (s.w, s.h) {
        (640, 352) => Some(1.0),
        (1280, 704) => Some(LARGE_PER_SMALL),
        _ => None,
    };
    let known: Option<Vec<f32>> = models.iter().map(|(s, _)| known(s)).collect();
    let time = |i: usize| known.as_ref().map_or(models[i].1, |k| k[i]);
    let cost = |i: usize| (starts(w, models[i].0.w).len() * starts(h, models[i].0.h).len()) as f32 * time(i);
    (0..models.len()).fold(0, |best, i| if cost(i) < cost(best) { i } else { best })
}

/// 1 回の検出の時間の内訳（ms）と、使ったタイルの大きさ。
#[derive(Clone, Copy, Debug, Default)]
pub struct Timing {
    pub tiles: usize,
    pub tile: (usize, usize),
    pub npu_ms: f32,
    pub decode_ms: f32,
}

/// R1 で読む行（窓の px のベースラインの左端・右端と、x 高さ）。復号の行の `baseline_window`・`x_height_window`。
#[derive(Clone, Copy, Debug)]
pub struct ReadLine {
    pub baseline: [[f32; 2]; 2],
    pub x_height: f32,
}

impl ReadLine {
    pub fn of(l: &Line) -> Self {
        Self { baseline: l.baseline_window, x_height: l.x_height_window }
    }
}

/// R1 の読みをどこまで信じるかの境目（版ごとに違う。確からしさの出方が版で変わるため）。
/// - `sure_mean`・`sure_min`: R1 だけの読みを英語の行とみなす、字の確からしさの平均と最小の下限。v3 は本物の窓 10 枚で、
///   正しく読めた英語の行は平均 0.93 以上、模様・ゲージ・訳の切れ端を読んだ物（「4B E」「.an」）は 0.89 以下だった
/// - `align_sure`: 突き合わせで、食い違った短い語に R1 を採る・穴を埋める確からしさ（pipeline の突き合わせ）
/// - `dict_mean`: R1 だけの読みを、英語の辞書の語なら受け入れる確からしさの平均の下限
/// R1 のモデルの metadata `kasane.thresholds`（「align_sure=0.85,sure_mean=0.8」の形）で版ごとに決め、環境変数
/// `KASANE_R1_THRESHOLDS`（同じ形）で上書きできる（物差しで選ぶとき）。無ければ v3 で決めた値。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct R1Thresholds {
    pub align_sure: f32,
    pub dict_mean: f32,
    pub sure_mean: f32,
    pub sure_min: f32,
}

impl R1Thresholds {
    pub const V3: Self = Self { align_sure: 0.9, dict_mean: 0.6, sure_mean: 0.9, sure_min: 0.4 };

    /// 「名前=値」をカンマで並べた物を当てる（分からない名前・値は無視する）
    pub fn apply(mut self, spec: &str) -> Self {
        for item in spec.split(',') {
            let Some((k, v)) = item.split_once('=') else { continue };
            let Ok(v) = v.trim().parse::<f32>() else { continue };
            match k.trim() {
                "align_sure" => self.align_sure = v,
                "dict_mean" => self.dict_mean = v,
                "sure_mean" => self.sure_mean = v,
                "sure_min" => self.sure_min = v,
                _ => {}
            }
        }
        self
    }
}

static THRESHOLDS: std::sync::RwLock<R1Thresholds> = std::sync::RwLock::new(R1Thresholds::V3);

/// 今の R1 の境目（R1 を読み込んだときに決まる。読み込む前は v3 の値）
pub fn thresholds() -> R1Thresholds {
    *THRESHOLDS.read().unwrap_or_else(|e| e.into_inner())
}

fn set_thresholds(meta: Option<&str>) {
    let mut t = R1Thresholds::V3.apply(meta.unwrap_or(""));
    if let Ok(env) = std::env::var("KASANE_R1_THRESHOLDS") {
        t = t.apply(&env);
    }
    *THRESHOLDS.write().unwrap_or_else(|e| e.into_inner()) = t;
}

/// R1 で読んだ 1 行: 文と、字ごとの確からしさ、R1 を流した回数、字ごとの位置。
#[derive(Clone, Debug, Default)]
pub struct Reading {
    pub text: String,
    pub conf: Vec<f32>,
    pub runs: usize,
    /// 字ごとの位置: 窓の絵の座標の、行のベースラインの上の x（CTC の字が出た列から。`reader::decode`）。字と同じ数
    pub xs: Vec<f32>,
    /// 判定器（`choose`）が使う、窓をつないだ logits（時刻 × 字。`reader::merged`）。設定 `choose_reading` が切のときの
    /// 読みは None。字の数が判定器の物と違う R1 では空（判定器は何も替えない）
    pub logits: Option<Arc<Vec<f32>>>,
}

impl Reading {
    /// 覚えておくための写し（logits は大きいので持たない）
    pub fn without_logits(&self) -> Self {
        let Self { text, conf, runs, xs, logits: _ } = self;
        Self { text: text.clone(), conf: conf.clone(), runs: *runs, xs: xs.clone(), logits: None }
    }

    /// いちばん自信の無い字の確からしさ（字が無ければ 0）。
    pub fn min_conf(&self) -> f32 {
        self.conf.iter().copied().reduce(f32::min).unwrap_or(0.0)
    }

    /// 字の確からしさの平均（字が無ければ 0）。
    pub fn mean_conf(&self) -> f32 {
        if self.conf.is_empty() {
            0.0
        } else {
            self.conf.iter().sum::<f32>() / self.conf.len() as f32
        }
    }

    /// 英語の行と読めたか: 日本語（〓）が無く、英字が 2 字以上で、字の確からしさの平均と最小が下限以上。
    /// ゲージの棒（「I」「i」）・短い日本語（「〓〓」）・模様は、英語と読めない。
    pub fn sure_english(&self) -> bool {
        self.text.chars().filter(|c| c.is_ascii_alphabetic()).count() >= 2
            && !self.text.chars().any(crate::look::typeset::is_ja)
            && self.mean_conf() >= thresholds().sure_mean
            && self.min_conf() >= thresholds().sure_min
    }
}

/// NPU を動かす所: kasane の中か、子のプロセスか（host.rs）。
enum Runner {
    Here(Npu),
    Host(host::Client),
}

pub struct Detector {
    npu: Runner,
    /// 読み込んだモデル（番号は `npu` の物と同じ）
    models: Vec<Info>,
    about: String,
    /// 幹（K2）のモデルの番号と、R1・W1 の番号
    trunks: Vec<usize>,
    reader: Option<usize>,
    watcher: Option<usize>,
    /// R1 の出力の字（1 番から）
    charset: Vec<char>,
    /// 1 タイルの入力（float の版と uint8 の版。大きさはモデルに合わせて変える）
    f32s: Vec<f32>,
    u8s: Vec<u8>,
}

impl Detector {
    /// kasane の中で NPU を開く（開発用のコマンド。`KASANE_NPU_HOST=0` のときは本体も）。
    pub fn open() -> Result<Self, String> {
        let npu = Npu::open(&model_paths())?;
        let models = npu.models().iter().map(npu::Model::info).collect();
        let about = npu.about.clone();
        Ok(Self::of(Runner::Here(npu), models, about))
    }

    /// NPU を子のプロセスで開く（host.rs。子が落ちても kasane は残る）。
    pub fn open_host() -> Result<Self, String> {
        let (client, models, about) = host::Client::open()?;
        Ok(Self::of(Runner::Host(client), models, about))
    }

    fn of(npu: Runner, models: Vec<Info>, about: String) -> Self {
        let trunks: Vec<usize> = (0..models.len()).filter(|&i| models[i].is_trunk()).collect();
        let reader = (0..models.len()).find(|&i| models[i].is_reader());
        let watcher = (0..models.len()).find(|&i| models[i].is_watcher());
        let charset = reader::charset(reader.and_then(|i| models[i].meta("kasane.charset")));
        set_thresholds(reader.and_then(|i| models[i].meta("kasane.thresholds")).as_deref());
        Self { npu, models, about, trunks, reader, watcher, charset, f32s: Vec::new(), u8s: Vec::new() }
    }

    pub fn about(&self) -> &str {
        &self.about
    }

    /// 子の NPU が落ちた・止めたなら、その理由（以後この検出器は使えない）。
    fn lost(&self) -> Option<String> {
        match &self.npu {
            Runner::Host(c) => c.lost().map(str::to_string),
            Runner::Here(_) => None,
        }
    }

    /// モデル `i` に入力を流し、名前の出力を読む。
    fn run(&mut self, i: usize, input: Input, outputs: &[&str]) -> Result<Vec<Tensor>, String> {
        match &mut self.npu {
            Runner::Here(n) => n.run(i, input, outputs),
            Runner::Host(c) => c.run(i, input, outputs),
        }
    }

    /// R1 を読み込んだか。
    pub fn can_read(&self) -> bool {
        self.reader.is_some()
    }

    /// 窓の絵（BGRA、幅 `w`・高さ `h`）の行を R1 で読む（行ごとに、正面に直して 512 px の窓ごとに流す）。
    pub fn read(&mut self, bgra: &[u8], w: usize, h: usize, lines: &[ReadLine]) -> Result<Vec<Reading>, String> {
        lines.iter().map(|l| self.read_cut(l, Self::cut(bgra, w, h, l))).collect()
    }

    /// 行を正面に直して、R1 の入力（512 px の窓の並びと、窓の左端）にする（NPU を使わない。鍵の外でしてよい）。
    fn cut(bgra: &[u8], w: usize, h: usize, l: &ReadLine) -> (Vec<Vec<f32>>, Vec<usize>) {
        let (crop, cw) = reader::rectify(bgra, w, h, l.baseline, l.x_height);
        reader::inputs(&crop, cw)
    }

    /// `cut` した行を R1 に流して読む。
    fn read_cut(&mut self, l: &ReadLine, (tiles, starts): (Vec<Vec<f32>>, Vec<usize>)) -> Result<Reading, String> {
        let i = self.reader.ok_or("R1 がありません")?;
        let classes = self.charset.len() + 1;
        let mut logits = Vec::with_capacity(tiles.len());
        for mut t in tiles {
            let o = self.run(i, Input::F32(&mut t), &["logits"])?.remove(0);
            if o.c != classes || o.w != reader::LINE_W / 4 {
                return Err(format!("R1 の出力の形が [{}, {}, {}]（字 {classes}）", o.c, o.h, o.w));
            }
            logits.push(o.data);
        }
        let (text, conf, cols) = reader::decode(&logits, &starts, classes, &self.charset);
        let xs = cols.into_iter().map(|c| reader::window_x(l.baseline, l.x_height, c)).collect();
        let logits = crate::panel::choose_reading().then(|| {
            Arc::new(if classes == choose::CLASSES { reader::merged(&logits, &starts, classes) } else { Vec::new() })
        });
        Ok(Reading { text, conf, runs: starts.len(), xs, logits })
    }

    /// W1 を読み込んだか。
    pub fn can_watch(&self) -> bool {
        self.watcher.is_some()
    }

    /// W1 に 3 フレーム（`watcher::input` の物、uint8 の [9, 192, 320]）を流し、出力 `cells` [11, 24, 40] を返す。
    pub fn watch(&mut self, input: &mut [u8]) -> Result<npu::Tensor, String> {
        let i = self.watcher.ok_or("W1 がありません")?;
        let s = self.models[i].shape;
        let o = if s.u8 {
            self.run(i, Input::U8(input), &["cells"])?
        } else {
            let mut f: Vec<f32> = input.iter().map(|&v| v as f32 / 255.0).collect();
            self.run(i, Input::F32(&mut f), &["cells"])?
        }
        .remove(0);
        if (o.c, o.h, o.w) != (watcher::CHANNELS, watcher::ROWS, watcher::COLS) {
            return Err(format!("W1 の出力の形が [{}, {}, {}]", o.c, o.h, o.w));
        }
        Ok(o)
    }

    /// 窓の絵（BGRA、幅 `w`・高さ `h`）から行を見つける。座標は窓の px。点数で落とすのは使う側（`MIN_SCORE`）。
    pub fn detect(&mut self, bgra: &[u8], w: usize, h: usize) -> Result<(Vec<Line>, Timing), String> {
        if self.trunks.is_empty() {
            return Err("K2 の幹がありません".into());
        }
        let models: Vec<(Shape, f32)> =
            self.trunks.iter().map(|&i| (self.models[i].shape, self.models[i].ms)).collect();
        let i = self.trunks[pick(&models, w, h)];
        let s = self.models[i].shape;
        let ratios = self.models[i].ratios;
        let mut timing = Timing { tile: (s.w, s.h), ..Timing::default() };
        let mut lines: Vec<Line> = Vec::new();
        for ty in starts(h, s.h) {
            for tx in starts(w, s.w) {
                let fill = |input: Input| match input {
                    Input::U8(b) => tile_input_u8(bgra, w, h, tx, ty, s, b),
                    Input::F32(b) => tile_input(bgra, w, h, tx, ty, s, b),
                };
                let placement = Placement::Native { x: tx as f32, y: ty as f32 };
                let meta = Meta { input: (s.w, s.h), placement, ratios };
                // 出力は写さず、置き場（ORT か共有の置き場）のまま行に起こす
                let t = Instant::now();
                let mut ran = t;
                let decode = |v: &[npu::View]| {
                    ran = Instant::now();
                    let text = v.first().ok_or("K2 の出力がありません")?;
                    Ok::<_, String>(decode::decode_lines(&Planes::new(text.c, text.h, text.w, text.data), &meta))
                };
                let found = match &mut self.npu {
                    // 子の NPU: タイルを共有の置き場に直に切り出す（写さない）
                    Runner::Host(c) => {
                        c.fill(s, fill)?;
                        c.run_filled(i, s, &["text"], decode)
                    }
                    Runner::Here(n) => {
                        let input = if s.u8 {
                            self.u8s.resize(3 * s.w * s.h, 0);
                            fill(Input::U8(&mut self.u8s));
                            Input::U8(&mut self.u8s)
                        } else {
                            self.f32s.resize(3 * s.w * s.h, 0.0);
                            fill(Input::F32(&mut self.f32s));
                            Input::F32(&mut self.f32s)
                        };
                        n.run_view(i, input, &["text"], decode)
                    }
                }??;
                timing.npu_ms += (ran - t).as_secs_f32() * 1000.0;
                let t = Instant::now();
                lines = if lines.is_empty() { found } else { decode::stitch(lines, &found, &ratios) };
                timing.decode_ms += (t - ran).as_secs_f32() * 1000.0 + t.elapsed().as_secs_f32() * 1000.0;
                timing.tiles += 1;
            }
        }
        Ok((lines, timing))
    }
}

/// 窓の絵（BGRA、幅 `w`・高さ `h`）の (tx, ty) からタイル `s` の大きさを、RGB を 255 で割った [3, 高さ, 幅] にする。
/// 窓の外は 0。
pub fn tile_input(bgra: &[u8], w: usize, h: usize, tx: usize, ty: usize, s: Shape, out: &mut [f32]) {
    let plane = s.w * s.h;
    out.fill(0.0);
    for y in 0..s.h.min(h - ty) {
        let row = &bgra[((ty + y) * w + tx) * 4..];
        for x in 0..s.w.min(w - tx) {
            let i = y * s.w + x;
            let p = &row[x * 4..x * 4 + 3];
            out[i] = p[2] as f32 / 255.0;
            out[plane + i] = p[1] as f32 / 255.0;
            out[2 * plane + i] = p[0] as f32 / 255.0;
        }
    }
}

/// `tile_input` の uint8 の版（RGB の 0〜255 のまま）。
pub fn tile_input_u8(bgra: &[u8], w: usize, h: usize, tx: usize, ty: usize, s: Shape, out: &mut [u8]) {
    let plane = s.w * s.h;
    out.fill(0);
    for y in 0..s.h.min(h - ty) {
        let row = &bgra[((ty + y) * w + tx) * 4..];
        for x in 0..s.w.min(w - tx) {
            let i = y * s.w + x;
            let p = &row[x * 4..x * 4 + 3];
            out[i] = p[2];
            out[plane + i] = p[1];
            out[2 * plane + i] = p[0];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn r1_readings_count_as_english_only_when_sure() {
        let r = |text: &str, conf: &[f32]| Reading { text: text.into(), conf: conf.to_vec(), runs: 1, ..Default::default() };
        // 本物の窓で正しく読めた行（平均 0.98、最小 0.67）
        assert!(r("Has a 50% chance", &[1.0, 0.67, 1.0, 0.99, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0]).sure_english());
        // 訳の切れ端を読んだ物（平均 0.89）・日本語（〓）の混じる物・ゲージを読んだ物（最小 0.11・英字 1 字）・空
        assert!(!r(".an", &[0.66, 1.0, 1.0]).sure_english());
        assert!(!r("I〓〓", &[0.95, 1.0, 1.0]).sure_english());
        assert!(!r("Day #", &[1.0, 1.0, 1.0, 1.0, 0.11]).sure_english());
        assert!(!r("i", &[1.0]).sure_english());
        assert!(!r(" ", &[1.0]).sure_english());
    }

    #[test]
    fn thresholds_come_from_a_spec_and_ignore_unknown_names() {
        let t = R1Thresholds::V3.apply("sure_mean=0.8, align_sure=0.85,unknown=1,dict_mean=x");
        assert_eq!(t, R1Thresholds { align_sure: 0.85, dict_mean: 0.6, sure_mean: 0.8, sure_min: 0.4 });
        assert_eq!(R1Thresholds::V3.apply(""), R1Thresholds::V3);
    }

    #[test]
    fn tiles_cover_the_window_with_the_last_one_at_the_edge() {
        // tiles.py と同じ: 640 ずつ重ね 64 で進み、最後は右端に合わせる
        assert_eq!(starts(1920, 640), vec![0, 576, 1152, 1280]);
        assert_eq!(starts(640, 640), vec![0]);
        assert_eq!(starts(300, 640), vec![0]);
        assert_eq!(starts(1080, 352), vec![0, 288, 576, 728]);
    }

    #[test]
    fn the_tile_size_that_covers_the_window_fastest_is_picked() {
        // 1 回の時間はモデル側の測定（uint8）: 640x352 で 4.8 ms、1280x704 で 14.6 ms
        let small = (Shape { c: 3, w: 640, h: 352, u8: true }, 4.8);
        let large = (Shape { c: 3, w: 1280, h: 704, u8: true }, 14.6);
        let models = [small, large];
        // 1920x1080: 小さい 16 枚 77 ms・大きい 4 枚 58 ms → 大きい
        assert_eq!(pick(&models, 1920, 1080), 1);
        // 1366x767（ゲーム）: 小さい 9 枚 43 ms・大きい 4 枚 58 ms → 小さい
        assert_eq!(pick(&models, 1366, 767), 0);
        // 小さい窓は小さいタイル 1 枚
        assert_eq!(pick(&models, 500, 300), 0);
        // モデルが 1 つなら、それ
        assert_eq!(pick(&models[1..], 500, 300), 0);
    }

    #[test]
    fn the_tile_size_does_not_depend_on_the_times_measured_at_start() {
        // 起動のときに測れた 1 回の時間（ms。小さいタイル・大きいタイル）: ふだん、NPU がほかで混んでいた回
        for (a, b) in [(3.3, 12.0), (3.7, 11.8), (4.8, 12.0), (8.8, 12.3), (3.3, 22.0)] {
            let models = [(Shape { c: 3, w: 640, h: 352, u8: true }, a), (Shape { c: 3, w: 1280, h: 704, u8: true }, b)];
            // 12 枚と 4 枚・6 枚と 2 枚・3 枚と 1 枚 → 小さい。16 枚と 4 枚 → 大きい
            let picked = [(1349, 1139), (1366, 600), (600, 700), (1920, 1140)].map(|(w, h)| pick(&models, w, h));
            assert_eq!(picked, [0, 0, 0, 1], "{a} ms・{b} ms");
        }
        // 知らない大きさのタイルは、測った時間で選ぶ
        let other = |ms| [(Shape { c: 3, w: 640, h: 352, u8: true }, 3.3), (Shape { c: 3, w: 960, h: 704, u8: true }, ms)];
        assert_eq!((pick(&other(5.0), 900, 700), pick(&other(30.0), 900, 700)), (1, 0));
    }
}
