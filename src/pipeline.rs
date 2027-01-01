//! 読み取り → 翻訳 → 描画 → オーバーレイ、をつなぐ。
//!
//! - 翻訳のスレッド（`Translator`、アプリに 1 つ）: エンジンを持ち、依頼を順に処理する。
//! - 読み取りのスレッド（窓ごと）: UIA で文字を読み、翻訳メモリを引き、無い分を翻訳に頼む。
//!   訳がそろったブロックは、描き手（`painter`、窓ごとに 1 本、ふだんは優先度を 1 つ下げ、待たされたときだけ上げる）に頼んで、画面の画素から元の文字を消し、
//!   和文を詰めて描いてもらい、描けた画素をオーバーレイへ送る（描いている間も見張りは止まらない）。
//!   オーバーレイのスレッドは貼るだけ（相手のアプリと入力キューがつながっているので軽く保つ）。

mod edge;
mod edit;
mod glyph;
mod inputs;
mod occlusion;
mod painter;
mod probe;
mod reading;
mod retranslate;
mod snapshot_take;
mod subs;
mod swap;
mod typed_end;
mod w2;

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::atomic::{AtomicBool, AtomicU64};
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
use crate::look::temporal::{History as GroundHistory, Stamp as GroundStamp};
use crate::map::{near, same_size, ContainerChange, ContainerId, Map, PieceId, Placement, Waiting, ROOT};
use crate::observe::Observation;
use crate::ocr::{self, Ocr};
use crate::overlay::{Cmd, Feeder};
use crate::paint::{self, em_px, width_budget, Miss, Missed, Rendered};
use crate::picker;
use crate::stake_keep::ReadPatch;
use crate::tl::{jastyle, terms};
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
/// アプリの用語帳（tl::terms）を翻訳メモリから掘り直す間と、掘る訳の質の段階の下限（local-quality・DeepL・Azure など）
const GLOSSARY_EVERY: Duration = Duration::from_secs(600);
const GLOSSARY_MIN_RANK: u8 = 3;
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
/// 杭の段 2: K2 がまだ字の行を見ている訳を、読めなかった回に数えずに残す回数の上限（続けて。読めれば 0 に戻す）
const UNREAD_KEEP: u8 = 8;
/// 杭の段 2: 誤って隠した・消した所（`FalseAlarm`）を覚えておく長さ（最後に誤った時から）
const ALARM_FOR: Duration = Duration::from_secs(30);
/// そういう所で字が変わって見えた訳は、隠さずにこの間、読み直しを待つ（同じ文が読めれば描き直す。読めなければ隠す）
const ALARM_HOLD: Duration = Duration::from_millis(2000);
/// 消した訳と同じ文が同じ所にこの間に出たら、消したのは誤り
const GONE_AGAIN: Duration = Duration::from_secs(3);

/// 杭の段 2（`stake_keep`）: 画素の比べ方で「字が変わった・下に新しい字」と見て隠した・消したが、字はそのままだった所
/// （隠した訳が元どおりに戻った・読み直すと同じ文だった・消した訳と同じ文がすぐ同じ所に出た）。動く背景の上の半透明の
/// 字は、同じ所で何度も誤って隠す（試しの動画 tools/moving-ground-replay.py: 光・人影・揺れで、動かない字 1 つにつき
/// 36 秒で 10〜15 回出し直していた）。覚えた所では隠さずに、読み直しで確かめる
struct FalseAlarm {
    text: String,
    rel: Rect,
    at: Instant,
}

/// 色の手がかりの依頼に使う、画面に無い文
fn hint_block(role: &'static str, text: String) -> UiaBlock {
    UiaBlock {
        role,
        text,
        lines: Vec::new(),
        font: None,
        fg: None,
        bg: None,
        ocr: false,
        clip: None,
        hints: Vec::new(),
        guard: Vec::new(),
        words: Vec::new(),
        inline_color: None,
    }
}

/// 同じ文（OCR の読み違いくらいの差）が、ほぼ同じ所にある。
fn same_place(a_text: &str, a: Rect, b_text: &str, b: Rect) -> bool {
    (a_text == b_text || similar(a_text, b_text)) && (iou(a, b) >= 0.3 || overlaps(a, b) || overlaps(b, a))
}

/// 誤って隠した・消した所を覚える（同じ所なら時刻を新しくする）。
fn remember_alarm(alarms: &mut Vec<FalseAlarm>, text: &str, rel: Rect) {
    let now = Instant::now();
    alarms.retain(|a| now.duration_since(a.at) < ALARM_FOR);
    match alarms.iter_mut().find(|a| same_place(&a.text, a.rel, text, rel)) {
        Some(a) => {
            a.at = now;
            a.rel = rel;
        }
        None => alarms.push(FalseAlarm { text: text.to_string(), rel, at: now }),
    }
}

/// 組み直しを行き来とみなす間（同じ文が、この間に描いた形へ戻るだけなら組み直さない）
const RESHAPE_WINDOW: Duration = Duration::from_secs(10);

/// 同じ文が、少し前に描いた形へ戻るだけか（OCR の箱が 2 つの形を行き来する: 「Quit」の箱の高さが Q の尾を含む・
/// 含まないで 31 px と 23 px を行き来し、訳の大きさが 1.00 倍と 0.85 倍で跳ねた）。この文をこの所で、この間に 2 回以上
/// 組み直していて、次の形がそのどれかの前の形とほぼ同じ（OCR の箱のゆれの内）なら、戻るだけ。
fn reshape_back(reshaped: &[(String, Rect, Instant)], text: &str, next: Rect) -> bool {
    let recent: Vec<Rect> = reshaped
        .iter()
        .filter(|(t, r, at)| at.elapsed() < RESHAPE_WINDOW && same_place(t, *r, text, next))
        .map(|(_, r, _)| *r)
        .collect();
    recent.len() >= 2
        && recent.iter().any(|r| {
            (r.w - next.w).abs() as f32 <= (r.w as f32 * 0.08).max(4.0)
                && (r.h - next.h).abs() as f32 <= (r.h as f32 * 0.2).max(3.0)
        })
}

/// 前に誤って隠した所か（`FalseAlarm`）。
fn alarmed(alarms: &[FalseAlarm], text: &str, rel: Rect) -> bool {
    alarms.iter().any(|a| a.at.elapsed() < ALARM_FOR && same_place(&a.text, a.rel, text, rel))
}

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
/// 低遅延の設定（lag.rs）のとき: 倍にしていかない
const EARLY_GAP_LOW: Duration = Duration::from_millis(30);
/// 低遅延の設定のとき、取り込みのプールの板の数（`WindowCapture::set_buffers`）
const LOW_LATENCY_BUFFERS: i32 = 5;
const EARLY_QUIET: Duration = Duration::from_millis(50);
/// OCR で読んでから、辺りがこれだけ変わらなければ、読んだ文は出きっていた（字が少しずつ出る途中なら、次の字が出る）
const CONFIRM: Duration = Duration::from_millis(80);

const STOP_QUIET: Duration = Duration::from_millis(200);

/// 止まった所を読み直すか（開発用: 環境変数 `KASANE_STOP_READ=0` で切って比べられる）
fn stop_read_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("KASANE_STOP_READ").map_or(true, |v| v != "0"))
}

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
/// 同じく、R1 で読む数の上限（1 回の OCR ごと。前の回と画素の同じ行は数えない）。設計 wave3 §1 で、K2 の英語の行を
/// 全部読む: 設定の画面（1024x768、英語の行 41）で 32 行 56 ms（正面に直すのを含む。NPU は 8 行ずつ鍵を取る）
const K2_MAX_R1: usize = 48;
/// 読み直すとき、切り出しをこの x 高さ（px）まで大きくする
const K2_REREAD_X_HEIGHT: f32 = 14.0;

/// 読み取りのスレッドへの知らせ。
pub enum ReaderMsg {
    Stop,
    /// やり直し（レイアウトを再認識）: 出している訳を全部消して読み直し、諦めた文もやり直す。訳は翻訳メモリの物を使う
    Refresh,
    /// 再翻訳: 出している訳を残したまま、翻訳エンジンにもう一度頼む（pipeline/retranslate.rs）
    Retranslate,
    /// 右ダブルクリックの記録（snapshot.rs）: やり直しの前に、いまの状態と元の画面を残す（pipeline/snapshot_take.rs）
    Snapshot,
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
    /// なぞった（画面の座標の点と時刻。設定 `rub`）
    Rub(Vec<(i32, i32)>, Instant),
    /// なぞった所だけ訳していた窓を、窓全体を訳すように変える
    Whole,
    /// 開発用（`kasane probe --ground`）: 出している訳の地の形を返す
    DumpGround(Sender<Vec<GroundShot>>),
    /// 描き手が描き上げた（`painter`）
    Painted(Box<painter::Done>),
    /// 描き手の準備（D3D・D2D・DirectWrite）ができなかった: 読み取りを止める
    PainterFailed(String),
}

/// 出している訳 1 つの地の形（開発用）: 画面の座標の範囲と、その中の不透明度（0〜255、w x h）と、消した元の字の
/// マスク（1 = 字、w x h）
pub struct GroundShot {
    pub restored: Vec<usize>,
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

/// 60 Hz の半コマ（100 ns）
const HALF_FRAME: i64 = 83_333;
/// 絵が届く間隔として見込む長さの下限（100 ns）: 全力（毎フレームだが、続けて 2 枚抜けることがある: 3 コマ）と、
/// ふつう（50 ms の下限を、60 Hz のコマに丸めた長さ）
const FRAME_FLOOR_FAST: i64 = 500_000;
const FRAME_FLOOR: i64 = 666_667;
/// 動いていれば、次の絵でこれだけは動いて見えたはず（px）なのに動いていない: その 1 枚で止まったとする（位置は 1 px 単位で
/// 見るので、1 px に満たない動きは見えない回がある）
const SURE_PX: f32 = 1.5;
/// 先読みで追っている間は、ふつうの設定でも毎コマ見る（見る間隔の分だけ行き過ぎるため）。最後に動いてから続ける長さと、
/// 見張りの 1 回がこれより重い窓では、しない（1 コマに収まらず、かえって遅れる）
const CHASE_FOR: Duration = Duration::from_millis(500);
const CHASE_PASS_MS: f32 = 10.0;

/// 先読みで動かしている物の、動きの間合い（時刻は 100 ns）。止まったかを、新しい絵からも、絵が来ないことからも決める。
#[derive(Clone, Copy, Debug)]
struct Pace {
    /// 最後に動いたのを見た絵の時刻
    last: i64,
    /// 動いた絵どうしの、最後の間隔
    gap: i64,
    /// 最近の間隔のうち長いほう（急に 1 枚遅れても、止まったと取り違えないように）
    slow: i64,
    /// 最後に見た速さ（px/秒）
    speed: f32,
}

impl Pace {
    fn new(t: i64) -> Self {
        Self { last: t, gap: 166_667, slow: 166_667, speed: 0.0 }
    }

    /// 時刻 `t` の絵で、`px` だけ動いたのを見た。
    fn moved(&mut self, t: i64, px: f32) {
        if self.last < t {
            let gap = (t - self.last).clamp(50_000, 1_000_000);
            *self = Self { last: t, gap, slow: gap.max(self.gap), speed: px * 1e7 / gap as f32 };
        }
    }

    /// 時刻 `t` の新しい絵で動いていなかった。止まったか。
    fn stopped_in_frame(&self, t: i64) -> bool {
        let since = t - self.last;
        since >= 120_000 && (since >= self.gap * 5 / 4 || self.speed * since as f32 / 1e7 >= SURE_PX)
    }

    /// 新しい絵が無いまま `now` になった。止まったか（取り込みは中身が変わったときだけ絵を届けるので、画面が止まると
    /// `stopped_in_frame` は呼ばれない）。`delivery` は撮ってから届くまで、`floor` は絵が届く間隔として見込む下限。
    /// 次の絵が届くはずの頃を、半コマ過ぎたら止まったとする。
    fn stopped_by_silence(&self, now: i64, delivery: i64, floor: i64) -> bool {
        now - self.last >= self.slow.max(floor) + HALF_FRAME + delivery.clamp(50_000, 300_000)
    }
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
    /// 確定の訳を返し終えた（翻訳のスレッドが立てる。下訳の係は、返し終えた依頼を訳さない）
    finished: Arc<AtomicBool>,
}

/// 翻訳のスレッドへの口。エンジンは動かしたまま差し替えられる（操作パネルで切り替えたとき）。
#[derive(Clone)]
pub struct Translator {
    inner: Arc<Mutex<EngineHandle>>,
    /// 低遅延の下訳の係（`DraftLane`）。低遅延が入りで、翻訳器がネットの向こう（DeepL・Azure など）のときだけ立てる
    draft: Arc<Mutex<DraftState>>,
}

/// 下訳の係の様子。
enum DraftState {
    Off,
    On(DraftLane),
    /// 立てられなかった（軽い翻訳のモデルが無い）: 低遅延を入れ直すまで試さない
    Failed,
}

/// 低遅延の下訳の係: 翻訳器（DeepL・Azure・Claude など）に頼んだのと同じ依頼を、CPU の
/// 小さな機械翻訳（`local-light`: FuguMT・opus-mt、1 文 0.03〜0.4 秒）でも訳して、下訳として先に届ける。確定の訳が
/// 届けば、読み手が同じ番号でその場で差し替える（`replace_shown`。`local-quality` の NPU の下訳と同じ道）。待ち（DeepL
/// で 0.5〜1 秒）のあいだに、字が出てから訳が出るまでを縮める。確定の訳を返し終えた依頼・訳し終えた文は飛ばす
struct DraftLane {
    tx: Sender<Job>,
    /// モデルを読めずに係が終わった
    failed: Arc<AtomicBool>,
}

impl DraftLane {
    /// 係のスレッドを立てる（モデルの読み込みは係のスレッドで: 2 秒ほど。読めなければ `failed` を立てて終わる）。
    fn start() -> Option<Self> {
        use std::sync::atomic::Ordering;
        let (tx, rx) = mpsc::channel::<Job>();
        let failed = Arc::new(AtomicBool::new(false));
        let lane = Self { tx, failed: failed.clone() };
        std::thread::Builder::new()
            .name("kasane-draft".into())
            .spawn(move || {
                let mut light = match crate::local::Local::new("local-light") {
                    Ok(e) => e,
                    Err(e) => {
                        println!("低遅延の下訳を使えません（確定の訳だけを出します）: {e}");
                        failed.store(true, Ordering::Release);
                        return;
                    }
                };
                println!("低遅延の下訳（CPU の軽い翻訳）を用意しました");
                while let Ok(job) = rx.recv() {
                    if job.finished.load(Ordering::Acquire) {
                        continue;
                    }
                    let (gen, reply, finished) = (job.gen, job.reply.clone(), job.finished.clone());
                    let source = |id: u32| job.req.blocks.iter().find(|b| b.id == id && !b.ctx).map(|b| b.text.as_str());
                    // 名前は用語帳の訳にそろえる（確定の訳と同じ名前で先に出す）。名前を落とした下訳は訳し直さない（待たせない）
                    let _ = engine::translate_with_terms(&mut light, &job.req, false, &mut |ids, ja, _| {
                        if finished.load(Ordering::Acquire) {
                            return;
                        }
                        // 数を落とした・原文と同じ下訳は送らない（読み手が「描かない文」と決めて、確定の訳まで描かなくなる）
                        if let [id] = ids {
                            if source(*id).is_none_or(|src| !jastyle::numbers_kept(src, ja) || same_as_source(src, ja)) {
                                return;
                            }
                        }
                        let _ = reply.send(ReaderMsg::Entry { gen, ids: ids.to_vec(), ja: ja.to_string(), draft: true });
                    });
                }
            })
            .ok()?;
        Some(lane)
    }
}

/// 画面の字を PC の外へ送らないエンジンか（ローカルのエンジンと、試し用の mock・訳さない none）。
fn keeps_text_here(engine: &str) -> bool {
    crate::local::is_local(engine) || matches!(engine, "mock" | "none")
}

/// 箱 `around` の番号を、新しい文の箱 `new` に近い順に並べる（同じ近さなら前の順のまま）。
fn nearest_first(around: &[Rect], new: &[Rect]) -> Vec<usize> {
    let gap = |a: &Rect, b: &Rect| {
        let dx = (a.x - (b.x + b.w)).max(b.x - (a.x + a.w)).max(0) as i64;
        let dy = (a.y - (b.y + b.h)).max(b.y - (a.y + a.h)).max(0) as i64;
        dx * dx + dy * dy
    };
    let mut order: Vec<usize> = (0..around.len()).collect();
    order.sort_by_cached_key(|&i| new.iter().map(|n| gap(&around[i], n)).min());
    order
}

/// 下訳の係を付けるエンジンか（ネットの向こうの翻訳器。ローカルのエンジンは、そのものが速いか、自分で下訳を出す）。
fn wants_draft(engine: &str) -> bool {
    !crate::local::is_local(engine) && engine != "none"
}

/// アプリの用語帳を使うか: 名前をそろえる軽いローカルのエンジン（tl::terms）か、低遅延の下訳の係（local-light）を付ける
/// エンジン。ほかのエンジン（DeepL・Azure の標準、local-quality など）は用語帳を掘らない（翻訳メモリの鍵を取らない）
fn needs_glossary(engine: &str) -> bool {
    crate::local::settles_names(engine) || (crate::lag::low_latency() && wants_draft(engine))
}

/// アプリの用語帳（翻訳メモリの強い訳から掘った名前の訳。tl::terms）と、掘っている途中の係。翻訳メモリの世代
/// （`Tm::generation`）つき: 翻訳メモリを消したら、前の世代の用語帳も、前の世代から掘った結果も使わない（消した訳の名前が
/// 用語帳に残って、訳にまた入り、翻訳メモリに戻るのを防ぐ）
#[derive(Default)]
struct GlossaryCache {
    /// 用語帳・掘り終えた時刻・掘った世代
    ready: Option<(Instant, u64, Arc<terms::Glossary>)>,
    job: Option<JoinHandle<Mined>>,
}

/// 掘った結果と、記録する物（行の数・かかった ms）、掘った翻訳メモリの世代
struct Mined {
    glossary: terms::Glossary,
    rows: usize,
    ms: f64,
    generation: u64,
}

impl GlossaryCache {
    /// 世代 `generation` の用語帳（前の世代の物は無いことにする）。
    fn get(&self, generation: u64) -> Option<&Arc<terms::Glossary>> {
        self.ready.as_ref().filter(|(_, g, _)| *g == generation).map(|(_, _, glossary)| glossary)
    }

    /// 前の世代の用語帳を捨て、掘り終えた結果を受け取る。受け取ったら記録する物（行の数・名前の数・ms）を返す。前の世代から
    /// 掘った結果は捨てる（すぐ掘り直す）。
    fn collect(&mut self, generation: u64) -> Option<(usize, usize, f64)> {
        if self.ready.as_ref().is_some_and(|(_, g, _)| *g != generation) {
            self.ready = None;
        }
        if !self.job.as_ref().is_some_and(|j| j.is_finished()) {
            return None;
        }
        match self.job.take().map(JoinHandle::join) {
            Some(Ok(m)) if m.generation != generation => None,
            Some(Ok(m)) => {
                let note = (m.rows, m.glossary.len(), m.ms);
                self.ready = Some((Instant::now(), generation, Arc::new(m.glossary)));
                Some(note)
            }
            // 掘る係が落ちた: 次の間まで用語帳なしで（読み直しのたびに掘り直さない）
            _ => {
                self.ready = Some((Instant::now(), generation, Arc::default()));
                None
            }
        }
    }

    /// 掘り直す時か: 掘っている途中でなく、いまの世代の用語帳が無いか、掘ってから `GLOSSARY_EVERY` たった。
    fn due(&self, generation: u64) -> bool {
        self.job.is_none()
            && self.ready.as_ref().is_none_or(|(at, g, _)| *g != generation || at.elapsed() >= GLOSSARY_EVERY)
    }

    /// 別のスレッドで掘り始める（強い訳 2 万行のアプリで 0.13 秒ほど。翻訳メモリの鍵を持つのは行を集める 12 ms ほど）。世代は
    /// 行を集めるのと同じ鍵の中で読む（集めたあとで消されたら、その結果は前の世代として捨てられる）。
    fn start(&mut self, tm: Arc<Mutex<Tm>>, app: String) {
        self.job = std::thread::Builder::new()
            .name("kasane-glossary".into())
            .spawn(move || {
                let started = Instant::now();
                let (rows, generation) = tm
                    .lock()
                    .map(|tm| {
                        let generation = tm.generation().load(std::sync::atomic::Ordering::Acquire);
                        (tm.rows(&app, GLOSSARY_MIN_RANK), generation)
                    })
                    .unwrap_or_default();
                let glossary = terms::Glossary::mine(&rows);
                Mined { glossary, rows: rows.len(), ms: started.elapsed().as_secs_f64() * 1e3, generation }
            })
            .ok();
    }
}

/// 動いているエンジン 1 つ（翻訳のスレッドへの送り口と名前）。送り口を捨てるとスレッドは終わる。
pub struct EngineHandle {
    tx: Sender<Job>,
    engine: &'static str,
    /// 低遅延で足す、同じエンジンの手（`Helpers`。DeepL・Azure だけ）
    helpers: Option<Helpers>,
    refused: Arc<Refused>,
}

/// サービスに断られたままの理由（鍵が違う・使用量の上限。操作パネルに出す）。訳が 1 つ届けば消える。エンジンごとに持つので、
/// エンジンか鍵を替えれば消え、前のエンジンに遅れて届いた返事も混ざらない。
#[derive(Default)]
struct Refused(Mutex<Answers>);

/// サービスからの返事の続き具合。
#[derive(Default)]
struct Answers {
    /// 最後に訳が届いた時刻
    ok: Option<Instant>,
    /// それから断られている様子
    refusing: Option<Refusing>,
}

#[derive(Clone, Copy)]
struct Refusing {
    refusal: engine::Refusal,
    /// 断られ始めた時刻（最初に断られた依頼を頼んだとき。その途中で訳が届いていれば、届いたとき）
    from: Instant,
    /// 最後に断られた時刻
    last: Instant,
}

/// 送りすぎ（`Refusal::Rate`）は混んでいるだけのこともあるので、訳が 1 つも来ないまま、これだけ続いたら出す。
/// 頼み直すまでの間（`BACKOFF`）より短くして、頼み直しても断られたら出るようにする
const RATE_LASTS: Duration = Duration::from_secs(4);

/// 送りすぎを、最後に断られてから出しておく長さ。上限は 1 分ごとに戻るが、訳す窓が無くなると次の訳が来ず、出たままになる
const RATE_HOLD: Duration = Duration::from_secs(60);

impl Refused {
    /// `from` に頼んだ依頼が、`now` に断られた。
    fn refuse(&self, refusal: engine::Refusal, from: Instant, now: Instant) {
        use engine::Refusal::Rate;
        let Ok(mut answers) = self.0.lock() else { return };
        let from = answers.ok.map_or(from, |ok| ok.max(from));
        answers.refusing = Some(match answers.refusing {
            // 鍵や今月分の上限は、そのあとの 429 で直ったことにはならない
            Some(old) if refusal == Rate && old.refusal != Rate => old,
            Some(old) if refusal == Rate && now.duration_since(old.last) < RATE_HOLD => Refusing { last: now, ..old },
            _ => Refusing { refusal, from, last: now },
        });
    }

    /// `now` に訳が届いた。
    fn clear(&self, now: Instant) {
        if let Ok(mut answers) = self.0.lock() {
            *answers = Answers { ok: Some(now), refusing: None };
        }
    }

    /// 時刻 `now` に出しておく理由。
    fn at(&self, now: Instant) -> Option<engine::Refusal> {
        let r = self.0.lock().ok()?.refusing?;
        let lasts = r.last.duration_since(r.from) >= RATE_LASTS && now.duration_since(r.last) < RATE_HOLD;
        (r.refusal != engine::Refusal::Rate || lasts).then_some(r.refusal)
    }
}

/// エンジンを作る手順（足す手の分だけ、何度でも作る）。
type MakeEngine = Arc<dyn Fn() -> Result<Box<dyn engine::Engine>, String> + Send + Sync>;

/// 低遅延の、同じエンジンの手: 読み手が訳を待たずに次の依頼を送る（`MAX_INFLIGHT`）とき、
/// 依頼を 1 本ずつ訳すと、後の依頼は前の訳が届くまで（DeepL で 0.5〜1 秒）待つ。同じエンジンをもう 1 つずつ作って、
/// 受け口（`rx`）を分け合い、並べて訳す。手は低遅延の依頼が来たときに足し、低遅延を切ると、次の依頼を訳し終えて止まる
/// （標準・パフォーマンス優先は 1 本のまま）。鍵と宛先しか持たない翻訳器（DeepL・Azure）だけ: 1 分の回数を数える
/// Sarashina・会話を続ける Claude・ローカルのモデルは足さない
struct Helpers {
    rx: Arc<Mutex<mpsc::Receiver<Job>>>,
    make: MakeEngine,
    running: Arc<std::sync::atomic::AtomicUsize>,
    refused: Arc<Refused>,
}

impl Helpers {
    /// 低遅延なら、手を `MAX_INFLIGHT - 1` まで足す（元の手と合わせて、読み手が同時に送る依頼の数）。
    fn fill(&self) {
        use std::sync::atomic::Ordering;
        while crate::lag::low_latency() {
            let n = self.running.load(Ordering::Acquire);
            if n + 1 >= MAX_INFLIGHT {
                return;
            }
            if self.running.compare_exchange(n, n + 1, Ordering::AcqRel, Ordering::Acquire).is_err() {
                continue;
            }
            let (rx, make, running) = (self.rx.clone(), self.make.clone(), self.running.clone());
            let refused = self.refused.clone();
            let spawned = std::thread::Builder::new().name("kasane-translator-more".into()).spawn(move || {
                if let Ok(mut engine) = make() {
                    // 受け口を、依頼を受け取るまでだけ借りる（訳しているあいだは、ほかの手が受け取れる）。低遅延を
                    // 切ったら、空いているうちに止まる（0.1 秒ごとに見る。標準の 1 本に戻す）
                    loop {
                        let job = {
                            let Ok(rx) = rx.lock() else { break };
                            if !crate::lag::low_latency() {
                                break;
                            }
                            match rx.recv_timeout(Duration::from_millis(100)) {
                                Ok(job) => job,
                                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                            }
                        };
                        serve(&mut *engine, job, &refused);
                    }
                }
                running.fetch_sub(1, Ordering::AcqRel);
            });
            if spawned.is_err() {
                self.running.fetch_sub(1, Ordering::AcqRel);
                return;
            }
        }
    }
}

/// 手を足せるエンジンか（`Helpers`）。`mock` は試し用（`KASANE_MOCK_DELAY_MS` で待ちをまねる）。
fn parallel_engine(name: &str) -> bool {
    matches!(name, "deepl" | "azure" | "mock")
}

impl EngineHandle {
    pub fn engine(&self) -> &'static str {
        self.engine
    }
}

impl Translator {
    /// エンジンを作って翻訳のスレッドを立てる。作れなければ理由を返す。
    pub fn start(name: &str) -> Result<Self, String> {
        Ok(Self::with(Self::spawn(name)?))
    }

    fn with(handle: EngineHandle) -> Self {
        Self { inner: Arc::new(Mutex::new(handle)), draft: Arc::new(Mutex::new(DraftState::Off)) }
    }

    /// エンジンを作って翻訳のスレッドを立てる（準備ができるまで待つ。ローカルのモデルは数秒かかる）。
    pub fn spawn(name: &str) -> Result<EngineHandle, String> {
        let parallel = parallel_engine(name);
        let name = name.to_string();
        Self::spawn_with(Arc::new(move || engine::create(&name)), parallel)
    }

    /// 訳さずに理由を返すエンジンで立てる（使える翻訳器が無いとき。`engine::Unavailable`）。
    pub fn unavailable(reason: &str) -> Self {
        let reason = reason.to_string();
        let make: MakeEngine = Arc::new(move || Ok(Box::new(engine::Unavailable(reason.clone())) as Box<dyn engine::Engine>));
        let handle = Self::spawn_with(make, false).expect("訳さないエンジンは作れる");
        Self::with(handle)
    }

    fn spawn_with(make: MakeEngine, parallel: bool) -> Result<EngineHandle, String> {
        let (tx, rx) = mpsc::channel::<Job>();
        let rx = Arc::new(Mutex::new(rx));
        let (ready_tx, ready_rx) = mpsc::channel();
        let (first_rx, first_make) = (rx.clone(), make.clone());
        let refused = Arc::<Refused>::default();
        let first_refused = refused.clone();
        std::thread::Builder::new()
            .name("kasane-translator".into())
            .spawn(move || {
                let mut engine = match first_make() {
                    Ok(e) => {
                        let _ = ready_tx.send(Ok(e.name()));
                        e
                    }
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                        return;
                    }
                };
                // 受け口を、依頼を受け取るまでだけ借りる（低遅延で足した手と分け合う。`Helpers`）
                while let Some(job) = first_rx.lock().ok().and_then(|rx| rx.recv().ok()) {
                    serve(&mut *engine, job, &first_refused);
                }
            })
            .map_err(|e| e.to_string())?;
        let engine = ready_rx.recv().map_err(|_| "翻訳のスレッドが起動しませんでした".to_string())??;
        let helpers = parallel.then(|| Helpers { rx, make, running: Arc::default(), refused: refused.clone() });
        Ok(EngineHandle { tx, engine, helpers, refused })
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

    /// いまのエンジンがサービスに断られたままなら、その理由（操作パネルに出す文）。
    pub fn refused(&self) -> Option<&'static str> {
        self.inner.lock().ok()?.refused.at(Instant::now()).map(engine::Refusal::message)
    }

    /// 依頼を送る。送れたら、受けたエンジンの名前（読み手が、訳を翻訳メモリに入れる段階に使う）。
    fn submit(&self, job: Job) -> Option<&'static str> {
        let Ok(inner) = self.inner.lock() else { return None };
        // 低遅延: 同じ依頼を下訳の係にも渡す（確定の訳より先に届いた下訳を、先に描く）
        if self.draft_lane(inner.engine) {
            if let Ok(DraftState::On(lane)) = self.draft.lock().as_deref() {
                let copy = Job { req: job.req.clone(), gen: job.gen, reply: job.reply.clone(), finished: job.finished.clone() };
                let _ = lane.tx.send(copy);
            }
        }
        let sent = inner.tx.send(job).is_ok();
        // 低遅延: 同じエンジンの手を足す（読み手が訳を待たずに送った次の依頼を、並べて訳す）
        if let Some(h) = &inner.helpers {
            h.fill();
        }
        sent.then_some(inner.engine)
    }

    /// 下訳の係を、いまの設定に合わせる（低遅延が入りで、エンジンがネットの向こうなら立てる。切ったら止める）。
    /// 係を使えるなら true。起動したとき・設定が変わったときに呼んでおくと、最初の依頼までにモデルが読み終わる。
    pub fn draft_lane(&self, engine: &str) -> bool {
        let want = crate::lag::low_latency() && wants_draft(engine);
        let Ok(mut state) = self.draft.lock() else { return false };
        match (&*state, want) {
            (DraftState::Off, true) => *state = DraftLane::start().map_or(DraftState::Failed, DraftState::On),
            (DraftState::On(lane), true) if lane.failed.load(std::sync::atomic::Ordering::Acquire) => {
                *state = DraftState::Failed;
            }
            (DraftState::On(_) | DraftState::Failed, false) => *state = DraftState::Off,
            _ => {}
        }
        matches!(*state, DraftState::On(_))
    }

    /// `draft_lane` を、いまのエンジンで。
    pub fn sync_draft(&self) {
        let engine = self.engine();
        self.draft_lane(engine);
    }

    /// 訳し終わるまで待つ（窓を出さずにファイルを訳す `kasane render` 用）。届いた訳を、届いた順に（番号・訳・下訳か）
    /// 返す。数を落とした訳の訳し直し（`retry_numbers`）は、窓の読み取りと同じに通る。
    pub(crate) fn translate_wait(&self, req: Request) -> Result<Vec<(Vec<u32>, String, bool)>, String> {
        let (reply, rx) = mpsc::channel();
        if self.submit(Job { req, gen: 1, reply, finished: Arc::default() }).is_none() {
            return Err("翻訳のスレッドが止まっています".into());
        }
        let mut got = Vec::new();
        while let Ok(m) = rx.recv() {
            match m {
                ReaderMsg::Entry { ids, ja, draft, .. } => got.push((ids, ja, draft)),
                ReaderMsg::Done { error: None, .. } => return Ok(got),
                ReaderMsg::Done { error: Some(e), .. } => return Err(e),
                _ => {}
            }
        }
        Err("翻訳のスレッドが止まりました".into())
    }
}

/// 依頼 1 つを訳して、届いた訳と終わりを読み手に返す（翻訳のスレッド・足した手）。断られたか訳せたかを `refused` に残す。
fn serve(engine: &mut dyn engine::Engine, job: Job, refused: &Refused) {
    let (gen, reply) = (job.gen, job.reply.clone());
    let from = Instant::now();
    // 数を落とした・変えた訳は、すぐには送らず、数を目印にして訳し直す
    let mut dropped: Vec<(u32, String)> = Vec::new();
    let source = |id: u32| job.req.blocks.iter().find(|b| b.id == id && !b.ctx).map(|b| b.text.as_str());
    // 名前を知らない軽いエンジンの訳は、名前を用語帳の訳にそろえる（tl::terms。名前を落とした訳は目印で訳し直す）
    let result = engine::translate_with_terms(engine, &job.req, true, &mut |ids, ja, draft| {
        if !draft {
            refused.clear(Instant::now());
        }
        if let ([id], false) = (ids, draft) {
            if let Some(src) = source(*id).filter(|src| !jastyle::numbers_kept(src, ja)) {
                // 符号だけ戻せば済むときは、全文の訳し直しで別の語まで変わるのを避ける。
                let fixed = jastyle::keep_signs(ja, src);
                if fixed != ja && jastyle::numbers_kept(src, &fixed) {
                    let _ = reply.send(ReaderMsg::Entry { gen, ids: ids.to_vec(), ja: fixed, draft });
                } else {
                    dropped.push((*id, ja.to_string()));
                }
                return;
            }
        }
        let _ = reply.send(ReaderMsg::Entry { gen, ids: ids.to_vec(), ja: ja.to_string(), draft });
    });
    // 一時の失敗（時間切れ・通信の途切れ）では変えない
    if let Err(engine::Failure { refusal: Some(refusal), .. }) = result {
        refused.refuse(refusal, from, Instant::now());
    }
    for (id, ja) in retry_numbers(engine, &job.req, dropped) {
        let _ = reply.send(ReaderMsg::Entry { gen, ids: vec![id], ja, draft: false });
    }
    job.finished.store(true, std::sync::atomic::Ordering::Release);
    let _ = reply.send(ReaderMsg::Done { gen, error: result.err().map(|e| e.text) });
}

/// 数を落とした・変えた訳（`dropped`: 番号と訳）を、数を目印（X1…）にした文で訳し直し、目印を数に戻す。戻して数が
/// そろった訳はそれを、そろわなければ、元の訳と訳し直しのうち数の合い方が良い方（`jastyle::number_gap`。同じなら元の
/// 訳）を返す。出すか原文のまま残すかは、読み手が設定 `changed_numbers` で決める（`withheld`）。
fn retry_numbers(
    engine: &mut dyn engine::Engine,
    req: &engine::Request,
    dropped: Vec<(u32, String)>,
) -> Vec<(u32, String)> {
    if dropped.is_empty() {
        return Vec::new();
    }
    let masks: Vec<Option<(String, char, Vec<String>)>> = dropped
        .iter()
        .map(|(id, _)| req.blocks.iter().find(|b| b.id == *id).and_then(|b| jastyle::mask_numbers(&b.text)))
        .collect();
    let blocks: Vec<engine::ReqBlock> = dropped
        .iter()
        .zip(&masks)
        .filter_map(|((id, _), m)| {
            let b = req.blocks.iter().find(|b| b.id == *id)?;
            Some(engine::ReqBlock { text: m.as_ref()?.0.clone(), ja: None, ..b.clone() })
        })
        .collect();
    let mut again: HashMap<u32, String> = HashMap::new();
    if !blocks.is_empty() {
        let retry = engine::Request { blocks, ..req.clone() };
        // 名前を落として名前の目印で訳し直すときは、数の目印（X）と別の字になる（tl::terms::mark_names）
        let _ = engine::translate_with_terms(engine, &retry, true, &mut |ids, ja, draft| {
            if let ([id], false) = (ids, draft) {
                again.insert(*id, ja.to_string());
            }
        });
    }
    dropped
        .into_iter()
        .zip(masks)
        .map(|((id, first), m)| {
            let closer = m.and_then(|(_, mark, nums)| {
                let src = req.blocks.iter().find(|b| b.id == id)?.text.as_str();
                let ja = again.get(&id)?;
                if std::env::var_os("KASANE_DEBUG").is_some() {
                    eprintln!("    （数の訳し直し: {first} ⇒ {ja}）");
                }
                jastyle::unmask_numbers(ja, mark, &nums)
                    .or_else(|| jastyle::unmask_some_numbers(ja, mark, &nums))
                    .filter(|ja| jastyle::number_gap(src, ja) < jastyle::number_gap(src, &first))
            });
            (id, closer.unwrap_or(first))
        })
        .collect()
}

/// 翻訳器に頼まずに決まる訳（窓の言語は `window`）。英語の文だけ: ほかのラテン文字の言語では、同じ綴りが別の意味のことが
/// あり、英語の辞書に無い語も名前とは限らない（独語の「Einstellungen」）
/// - 画面の札によく出る語は、決まった訳
/// - 辞書に無い 1 語の札（町・人の名前）は訳さない: 原文と同じ訳として返す（描く側は、原文と同じ訳は描かない）
pub(crate) fn fixed_label(text: &str, window: crate::lang::Source) -> Option<String> {
    if !crate::lang::of_text(text, window).english() {
        return None;
    }
    if let Some(ja) = jastyle::ui_label(text) {
        return Some(ja.to_string());
    }
    jastyle::keep_as_name(text).then(|| text.to_string())
}

/// 数の書き方が英語と違う言語（独・仏・露など）のブロックの数を、英語の書き方にそろえる（`lang::english_digits`）。
/// サブの言語（`subs`）の文は、その言語の書き方で見る
pub(crate) fn english_digits(blocks: &mut [UiaBlock], window: crate::lang::Source, subs: crate::lang::Subs) {
    for b in blocks {
        if let Some(text) = crate::lang::english_digits(&b.text, crate::lang::of_mixed(&b.text, window, subs)) {
            b.text = text;
        }
    }
}

/// 翻訳メモリのアプリの名前。英語と同じ字を使う言語では、同じ綴りの別の語（独語の Gift は毒）が混ざらないよう、言語ごとに
/// 分ける。字の違う言語は文も違うので、今までどおり
fn memory_app(app: &str, window: crate::lang::Source) -> String {
    if window.latin() && !window.english() {
        format!("{app}@{}", window.code())
    } else {
        app.to_string()
    }
}

/// 数が原文と合わない訳 `ja` を、出さずに原文のまま残すか（設定 `changed_numbers` = source）。標準は出す: 数 1 つの
/// ために段落が丸ごと英語のまま残るより、訳を読めるほうがよい。
pub(crate) fn withheld(text: &str, ja: &str, rule: crate::panel::ChangedNumbers) -> bool {
    rule == crate::panel::ChangedNumbers::Source && !jastyle::numbers_kept(text, ja)
}

/// 画面とファイルで共通。初回と違い、差し替えでは下訳より数が悪くなる訳も避ける。
pub(crate) fn allow_numbers(text: &str, current: Option<&str>, ja: &str, rule: crate::panel::ChangedNumbers) -> bool {
    match current {
        Some(old) if rule == crate::panel::ChangedNumbers::Show => jastyle::number_gap(text, ja) <= jastyle::number_gap(text, old),
        _ => !withheld(text, ja, rule),
    }
}

struct ReaderHandle {
    /// なぞった所だけ訳す窓（設定 `rub`）なら、選んだ段落の数（読み取りの係が書く）
    picked: Option<Arc<std::sync::atomic::AtomicUsize>>,
    tx: Sender<ReaderMsg>,
    join: Option<JoinHandle<()>>,
}

/// OCR・K2・R1 で読む 1 枚（読み取りのスレッドから、読む係のスレッドへ）。
struct OcrJob {
    px: Vec<u8>,
    area: Rect,
    k2: bool,
    rechecks: Vec<(Rect, bool)>,
    /// 読む言語の設定（`source_lang`。自動なら、読む係が窓の言語を選ぶ: `OcrLangs`）
    source: crate::lang::SourceLang,
}

/// 読んだ結果（絵は返してもらう: 行をつなぐときに使う）。
struct OcrDone {
    px: Vec<u8>,
    /// Rectangles actually modified for this read, in OCR input coordinates.
    lifted: Vec<Rect>,
    lines: std::result::Result<Vec<ocr::Line>, String>,
    /// 行ごとの語（`lines` と同じ数・同じ順。`px` の中の座標）
    words: Vec<Vec<ocr::Word>>,
    k2: Option<K2Read>,
    /// K2 を使う設定なのに、検出器を開いている途中で K2・R1 を使えなかった（数は確かめられない回）
    k2_loading: bool,
    /// 読んだ言語（自動なら、選んだ言語）
    source: crate::lang::Source,
    ocr_ms: f64,
    total_ms: f64,
}

/// 自動（`source_lang` = auto）で選んだ窓の言語を、選び直すまでの間
const AUTO_RECHECK: Duration = Duration::from_secs(30);

/// 読む係の、言語ごとの OCR のエンジン（使うときに作って覚えておく。lang.rs）。
struct OcrLangs {
    engines: HashMap<crate::lang::Source, Ocr>,
    /// 自動で選ぶときだけ使う、日本語の OCR（日本語の画面を中国語と取り違えないため）。作れなければ None のまま
    ja: Option<Option<Ocr>>,
    /// 作れなかった言語（もう一度は作らない。知らせは 1 回）
    missing: HashSet<crate::lang::Source>,
    /// その言語の OCR が入っていないまま読んでいる言語（あとから言語パックが入ったら、作り直す）
    lacking: HashSet<crate::lang::Source>,
    /// 自動で選んだ言語と、選んだ時刻
    picked: Option<(crate::lang::Source, Instant)>,
    /// エンジンを作る所と、その言語の OCR が入っているかを見る所（テストで替える）
    open: fn(crate::lang::Source) -> windows::core::Result<Ocr>,
    have: fn(crate::lang::Source) -> bool,
}

impl OcrLangs {
    fn new(en: Ocr) -> Self {
        let mut engines = HashMap::new();
        engines.insert(crate::lang::Source::En, en);
        Self {
            engines,
            ja: None,
            missing: HashSet::new(),
            lacking: HashSet::new(),
            picked: None,
            open: Ocr::for_source,
            have: Ocr::available,
        }
    }

    /// 言語 `source` のエンジン（入っていなければ英語のエンジンで読む）
    fn engine(&mut self, source: crate::lang::Source) -> &Ocr {
        if self.lacking.contains(&source) && (self.have)(source) {
            self.lacking.remove(&source);
            self.missing.remove(&source);
            self.engines.remove(&source);
        }
        if !self.engines.contains_key(&source) && !self.missing.contains(&source) {
            if !(self.have)(source) {
                self.lacking.insert(source);
            }
            match (self.open)(source) {
                Ok(e) => {
                    if e.borrowed() {
                        eprintln!(
                            "{}の OCR が入っていないので、英語の OCR で読みます（アクセントの付いた字が一部くずれます）",
                            source.label()
                        );
                    }
                    self.engines.insert(source, e);
                }
                Err(e) => {
                    eprintln!("{}の OCR を使えません（英語で読みます）: {e}", source.label());
                    self.missing.insert(source);
                }
            }
        }
        let key = if self.engines.contains_key(&source) { source } else { crate::lang::Source::En };
        &self.engines[&key]
    }

    /// 読む言語を決める: 設定が決めた言語ならそれ（OCR が入っていなければ英語）。自動なら、選んでから `AUTO_RECHECK`
    /// たつまで前に選んだ言語、たったら入っている OCR で 1 回ずつ読んで選び直す（`lang::pick`）
    fn choose(&mut self, want: crate::lang::SourceLang, px: &[u8], w: u32, h: u32) -> crate::lang::Source {
        use crate::lang::{Source, SourceLang};
        let source = match want {
            SourceLang::Fixed(s) | SourceLang::Mixed(s, _) => {
                self.picked = None;
                s
            }
            SourceLang::Auto => match self.picked {
                Some((s, at)) if at.elapsed() < AUTO_RECHECK => s,
                _ => {
                    let started = Instant::now();
                    let read = |source: Source, this: &mut Self| -> Option<String> {
                        if source != Source::En && !Ocr::available(source) {
                            return None;
                        }
                        let e = this.engine(source);
                        (e.source == source)
                            .then(|| e.read(px, w, h).ok())
                            .flatten()
                            .map(|l| l.iter().map(|l| l.text.as_str()).collect::<Vec<_>>().join("\n"))
                    };
                    let zh_engine = if Ocr::available(Source::ZhHans) { Source::ZhHans } else { Source::ZhHant };
                    let ja = self.ja.get_or_insert_with(|| Ocr::for_tags(&["ja-JP", "ja"], Source::En).ok());
                    let ja = ja
                        .as_ref()
                        .and_then(|e| e.read(px, w, h).ok())
                        .map(|l| l.iter().map(|l| l.text.as_str()).collect::<Vec<_>>().join("\n"));
                    let trial = crate::lang::Trial { ko: read(Source::Ko, self), zh: read(zh_engine, self), ja };
                    let s = crate::lang::pick(&trial, zh_engine);
                    if std::env::var_os("KASANE_DEBUG").is_some() {
                        eprintln!(
                            "  （読む言語を自動で選びました: {}、{:.0} ms。{}）",
                            s.label(),
                            started.elapsed().as_secs_f64() * 1000.0,
                            trial.counts()
                        );
                    }
                    self.picked = Some((s, Instant::now()));
                    s
                }
            },
        };
        self.engine(source).source
    }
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
    /// 読む係を始める（OCR のエンジンはそのスレッドで作る）。英語の OCR が使えなければ、その理由。
    fn start() -> Result<Self, String> {
        let (tx, jobs) = std::sync::mpsc::channel::<OcrJob>();
        let (out, rx) = std::sync::mpsc::channel::<OcrDone>();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<std::result::Result<String, String>>();
        std::thread::Builder::new()
            .name("kasane-ocr".into())
            .spawn(move || {
                let _ = unsafe {
                    windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED)
                };
                let mut langs = match Ocr::new() {
                    Ok(e) => {
                        let _ = ready_tx.send(Ok(e.language.clone()));
                        OcrLangs::new(e)
                    }
                    Err(e) => {
                        let _ = ready_tx.send(Err(e.to_string()));
                        return;
                    }
                };
                // 窓ごとに、回をまたいで覚えておく物（合った語の辞書・画素の変わらない行の R1 の読み）
                let mut memo = ReadMemo::default();
                while let Ok(job) = jobs.recv() {
                    let started = Instant::now();
                    let (w, h) = (job.area.w as u32, job.area.h as u32);
                    let source = langs.choose(job.source, &job.px, w, h);
                    memo.rechecks.clear();
                    let mut job = job;
                    let mut original = Vec::new();
                    let mut lifted = Vec::new();
                    for (r, color) in job.rechecks {
                        memo.rechecks.push(r);
                        if color {
                            let before = original.len();
                            edit::lift_chroma(&mut job.px, job.area, r, &mut original);
                            if original.len() > before { lifted.push(r); }
                        }
                    }
                    let engine = langs.engine(source);
                    // K2・R1（英語で学んだ NPU の行の検出と読み）は英語のときだけ: 漢字の行を日本語として捨て、
                    // ハングル・アクセント付きの語を英字に読み替えるおそれがある（lang.rs）
                    let k2_on = job.k2 && source.english();
                    if k2_on {
                        crate::k2::start();
                    }
                    // 色を持ち上げた再確認では、その色と数字の判定を優先する。
                    let ink = (k2_on && reading::enabled() && lifted.is_empty())
                        .then(|| reading::isolate(&mut job.px, w as usize));
                    // 低遅延: K2 の行の検出（NPU。画素だけを見る）を、OCR（CPU）と同時に回す（続けて回すと、1 回の読みが
                    // 検出の 50 ms ほど長い）。検出が先に終われば、OCR を待つ間に R1 で英語の行を読みはじめる（`read_ahead`。
                    // 英語の行は OCR の結果によらず読む。OCR の語と突き合わせるのは、OCR のあと）
                    let ocr_done = std::sync::atomic::AtomicBool::new(false);
                    let ((read, ocr_ms), detected) = std::thread::scope(|s| {
                        let detect = (k2_on && crate::lag::low_latency()).then(|| {
                            s.spawn(|| {
                                let found = crate::k2::detect_wait(&job.px, w as usize, h as usize);
                                let ahead = match &found {
                                    Some(Ok((lines, _))) => read_ahead(&job.px, w as usize, lines, &memo, &ocr_done),
                                    _ => Vec::new(),
                                };
                                (found, ahead)
                            })
                        });
                        let read = engine.read_words(&job.px, w, h).map_err(|e| e.to_string());
                        let ocr_ms = started.elapsed().as_secs_f64() * 1000.0;
                        ocr_done.store(true, std::sync::atomic::Ordering::Release);
                        ((read, ocr_ms), detect.map(|d| d.join().unwrap_or_default()))
                    });
                    let detected = detected.map(|(found, ahead)| {
                        memo.ahead = ahead.len();
                        memo.cache.extend(ahead);
                        found
                    });
                    let (lines, words) = match read {
                        Ok((l, w)) => (Ok(l), w),
                        Err(e) => (Err(e), Vec::new()),
                    };
                    let k2 = match (&lines, k2_on) {
                        (Ok(l), true) => k2_reread_with(engine, &job.px, job.area, l, &words, &mut memo, detected),
                        _ => None,
                    };
                    let k2_loading = k2_on && k2.is_none() && crate::k2::loading();
                    if let Some(ink) = ink {
                        ink.restore(&mut job.px, w as usize);
                    }
                    let total_ms = started.elapsed().as_secs_f64() * 1000.0;
                    // Retain the raw capture for ground, motion and freshness checks.
                    for (i, bgr) in original.into_iter().rev() {
                        job.px[i..i + 3].copy_from_slice(&bgr);
                    }
                    let done = OcrDone { px: job.px, lifted, lines, words, k2, k2_loading, source, ocr_ms, total_ms };
                    if out.send(done).is_err() {
                        break;
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        match ready_rx.recv() {
            Ok(Ok(language)) => {
                if std::env::var_os("KASANE_DEBUG").is_some() {
                    eprintln!("  （OCR の言語: {language}）");
                }
                Ok(Self { tx, rx, busy: false, done: None })
            }
            Ok(Err(e)) => {
                eprintln!("OCR を使えません: {e}");
                Err(e)
            }
            Err(_) => Err("OCR の係が始まりませんでした".into()),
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
    input_masks: Vec<Rect>,
    frame_id: u64,
    thumb: Thumb,
    area: Rect,
    frame: Rect,
    stable: bool,
    early: bool,
    /// 訳を動かしていた文が止まったので読んだ回（`stop_due`）
    stopped: bool,
    started: Instant,
    /// 読む絵から分かっているのはここまで、という時刻（`typed_end::Recent::seen`）
    seen: Instant,
    /// 頼んだときの、訳を動かした回数（読んでいる間に動かしたら、読んだ位置は古い）
    epoch: u64,
}

/// 窓ごとの、読み方についての知らせ（窓の取り込みや OCR が使えない・代わりに UIA で読んでいる）。status.json に出す
/// （main.rs の `write_status`）。読み取りのスレッドが書き、終わるときに消す。
static READ_NOTES: std::sync::LazyLock<Mutex<HashMap<isize, String>>> = std::sync::LazyLock::new(Default::default);

fn set_read_note(target: isize, note: Option<&str>) {
    if let Ok(mut notes) = READ_NOTES.lock() {
        match note {
            Some(n) => notes.insert(target, n.to_string()),
            None => notes.remove(&target),
        };
    }
}

/// 読み方についての知らせ（窓, 知らせ）。窓の番号の順。
pub fn read_notes() -> Vec<(isize, String)> {
    let mut v: Vec<(isize, String)> =
        READ_NOTES.lock().map(|n| n.iter().map(|(k, v)| (*k, v.clone())).collect()).unwrap_or_default();
    v.sort();
    v
}

/// 文字の読み方を決める: UI Automation で文字を読むか（設定 `uia`。書いていなければ None）と、状態に出す知らせ。
/// 窓の取り込みか OCR が使えない窓では、OCR では何も読めない。`uia` を書いていなければ代わりに UIA で読み、`false` と
/// 書いてあれば読まない（どちらも知らせる。前は既定のままだと、知らせずに何も訳さなかった）。
fn read_plan(uia: Option<bool>, capture_err: Option<&str>, ocr_err: Option<&str>) -> (bool, Option<String>) {
    let why = match (capture_err, ocr_err) {
        (Some(c), _) => Some(format!("窓の取り込みを使えません（{c}）")),
        (None, Some(o)) => Some(format!("OCR を使えません（{o}）")),
        (None, None) => None,
    };
    match (uia, why) {
        (on, None) => (on.unwrap_or(false), None),
        (Some(true), Some(w)) => (true, Some(format!("{w}。UI Automation で読める文字だけを訳します"))),
        (None, Some(w)) => (true, Some(format!("{w}。代わりに UI Automation で読みます（アプリが知らせる文字だけ）"))),
        (Some(false), Some(w)) => {
            (false, Some(format!("{w}。UI Automation で読む設定が切なので、この窓は訳せません（入れると読めます）")))
        }
    }
}

/// 外した窓の読み取りの係が終わるのを、メインのスレッドで待つ上限（ふだんは 10〜30 ms で終わる）
const LEAVE_WAIT: Duration = Duration::from_millis(200);

/// 窓ごとの読み取りのスレッドの一覧（メインのスレッドが持つ）。
pub struct Readers {
    live: HashMap<isize, ReaderHandle>,
    /// 外したが、まだ終わっていない係（窓, スレッド）
    leaving: Vec<(isize, std::thread::JoinHandle<()>)>,
    translator: Translator,
    tm: Arc<Mutex<Tm>>,
}

impl Readers {
    pub fn new(translator: Translator, tm: Arc<Mutex<Tm>>) -> Self {
        Self { live: HashMap::new(), leaving: Vec::new(), translator, tm }
    }

    pub fn start(&mut self, target: HWND, feeder: Feeder) {
        self.start_with(target, feeder, None);
    }

    /// なぞった所だけ訳す窓として始める（`rub` で選ぶまで、何も訳さない）。
    pub fn start_rub(&mut self, target: HWND, feeder: Feeder) {
        self.start_with(target, feeder, Some(Arc::default()));
    }

    /// `points`（画面の座標）をなぞった。
    pub fn rub(&self, target: isize, points: Vec<(i32, i32)>) {
        if let Some(h) = self.live.get(&target) {
            let _ = h.tx.send(ReaderMsg::Rub(points, Instant::now()));
        }
    }

    /// なぞった所だけ訳している窓の、選んだ段落の数。窓全体を訳している・訳していないなら None。
    pub fn picked(&self, target: isize) -> Option<usize> {
        let n = self.live.get(&target)?.picked.as_ref()?;
        Some(n.load(std::sync::atomic::Ordering::Acquire))
    }

    /// なぞった所だけ訳していた窓を、窓全体を訳すように変える。
    pub fn whole(&mut self, target: isize) {
        if let Some(h) = self.live.get_mut(&target) {
            h.picked = None;
            let _ = h.tx.send(ReaderMsg::Whole);
        }
    }

    fn start_with(&mut self, target: HWND, feeder: Feeder, picked: Option<Arc<std::sync::atomic::AtomicUsize>>) {
        let key = target.0 as isize;
        self.stop(key);
        let (tx, rx) = mpsc::channel();
        let (translator, tm, reply) = (self.translator.clone(), self.tm.clone(), tx.clone());
        // 同じ窓の前の係がまだ終わっていなければ、新しい係が待ってから始める（2 つが同じ窓を扱わないように）
        let count = picked.clone();
        let before: Vec<_> = self.leaving.extract_if(.., |(k, _)| *k == key).collect();
        let join = std::thread::Builder::new()
            .name("kasane-reader".into())
            .spawn(move || {
                for (_, j) in before {
                    let _ = j.join();
                }
                match Reader::new(key, feeder, translator, tm, reply) {
                    Ok(mut r) => {
                        r.picks = count.map(|n| (crate::rub::Picks::default(), n));
                        r.run(rx)
                    }
                    Err(e) => eprintln!("読み取りを始められません: {e}"),
                }
                set_read_note(key, None);
            })
            .expect("failed to spawn the reader thread");
        self.live.insert(key, ReaderHandle { picked, tx, join: Some(join) });
    }

    /// やり直し（Ctrl+Alt+R）。
    pub fn refresh(&self, target: isize) {
        if let Some(h) = self.live.get(&target) {
            let _ = h.tx.send(ReaderMsg::Refresh);
        }
    }

    /// 再翻訳: 窓 `target` に出している訳を残したまま、翻訳エンジンにもう一度頼む。
    pub fn retranslate(&self, target: isize) {
        if let Some(h) = self.live.get(&target) {
            let _ = h.tx.send(ReaderMsg::Retranslate);
        }
    }

    /// 右ダブルクリックの記録（snapshot.rs）: 窓 `target` のいまの状態と元の画面を残す。次に送るやり直しより先に
    /// 読み取りのスレッドが受け取る（同じ口なので順は変わらない）。
    pub fn snapshot(&self, target: isize) {
        if let Some(h) = self.live.get(&target) {
            let _ = h.tx.send(ReaderMsg::Snapshot);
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

    /// 窓 `target` の読み取りをやめる。係はふつう数十 ms で終わるので少し待つが、NPU の返事を待っている（最大 15 秒:
    /// k2/host.rs `RUN_LIMIT`）などで終わらなければ手放す。呼ぶのはメインのスレッドなので、待ち続けるとキーが効かず、
    /// 操作パネルには「停止中」と出る。
    pub fn stop(&mut self, target: isize) {
        if let Some(mut h) = self.live.remove(&target) {
            let _ = h.tx.send(ReaderMsg::Stop);
            if let Some(j) = h.join.take() {
                let until = Instant::now() + LEAVE_WAIT;
                while !j.is_finished() && Instant::now() < until {
                    std::thread::sleep(Duration::from_millis(1));
                }
                self.leaving.push((target, j));
            }
        }
        for (_, j) in self.leaving.extract_if(.., |(_, j)| j.is_finished()) {
            let _ = j.join();
        }
        set_read_note(target, None);
    }
}

impl Drop for Readers {
    fn drop(&mut self) {
        let keys: Vec<isize> = self.live.keys().copied().collect();
        for k in keys {
            self.stop(k);
        }
        for (_, j) in self.leaving.drain(..) {
            let _ = j.join();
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

/// 描き手に頼んだ物の、描けたあとの扱い。
enum Want {
    /// 新しく読んだ欠片の訳を出す（`show`）
    Show,
    /// 組み直し: 描けたら前の訳 `old` を片付けて、新しい訳を出す（`retypeset`）
    Retype { old: u64, delta: String },
    /// 出している訳を、同じ番号のまま描き直す（`redraw`）
    Redraw(AfterRedraw),
    /// 同じ文の新しい訳（下訳 → 確定の訳）に差し替える（`replace_shown`）
    Replace,
    /// 表示の設定が変わったので描き直す（`restyle`）
    Restyle,
    /// 吹き出しで見せる（`note`）
    Note,
    /// 翻訳を待っている印（`update_waiting`）
    Bar,
}

/// 描き直せたあとに残す記録。
enum AfterRedraw {
    /// 仲間の見た目にそろえた（`harmonize`）
    Family,
    /// 地を作り直せず、全部を描き直した（`redraw_ground`）
    Ground,
    /// 記録の符号・矩形・詳しさの頭（後ろに割り付けの中身を足す）と、KASANE_DEBUG で出す説明
    Record { code: &'static str, rel: Rect, head: String, say: Option<&'static str> },
}

/// 描き手に頼んで、まだ受け取っていない 1 つ。
struct Ticket {
    seq: u64,
    epoch: u64,
    want: Want,
    /// 描く欠片
    key: PieceId,
    role: &'static str,
    text: String,
    ja: String,
    /// 頼んだときの窓の枠と拡大率（変わっていたら、描けた絵の位置は分からない: 捨てる）
    frame: Rect,
    scale: f32,
    /// ブロックの矩形（画面の座標）
    bounds: Rect,
    /// 出している訳を描き直すとき: その訳の番号・頼んだときまでに動かした量・隠した時刻（組み直しなら前の訳）
    target: Option<(u64, (i32, i32), Option<Instant>)>,
    /// 新しく出す訳: 置く入れ物と、頼んだときの入れ物のずらした量
    container: ContainerId,
    offset: (i32, i32),
    /// 描いている間に、同じ文の新しい訳が届いた（描けたら差し替える）
    newer: Option<String>,
    /// 描いている間に字が動いて、描き直しを頼み直した回数
    again: u8,
    /// 頼んだ時刻（描くのにかかった時間を記録に残す: 遅れの内訳）
    asked: Instant,
    /// 追跡を失った新規の行だけ、表示直前にも OCR 入力と同じ位置を確かめる。
    read_patch: Option<ReadPatch>,
}

/// 新しく出す訳を描いているあいだに、置く入れ物がずれた量。入れ物がもう無ければ（読み直しで中身が無くなった）、どれだけ
/// 動いたかは分からないので 0: 読んだ所のまま、いまの絵で確かめる（`catch_up`。字がそこに無ければ出さない）。
fn moved_since_asked(map: &Map, t: &Ticket) -> (i32, i32) {
    let now = map.containers.iter().find(|c| c.id == t.container).map(|c| c.offset);
    now.map_or((0, 0), |now| (now.0 - t.offset.0, now.1 - t.offset.1))
}

impl Ticket {
    /// 新しい欠片の訳を描いている（同じ欠片を重ねて頼まない）。
    fn shows(&self, key: PieceId) -> bool {
        self.key == key && matches!(self.want, Want::Show | Want::Retype { .. } | Want::Note)
    }

    fn current_view(&self, epoch: u64, frame: Rect, scale: f32) -> bool {
        self.epoch == epoch && self.frame == frame && self.scale == scale
    }

    fn current_color_target(&self, block: &UiaBlock, pieces: &[crate::map::Piece]) -> bool {
        pieces.iter().any(|p| {
            p.id == self.key
                && p.container == self.container
                && p.block.role == block.role
                && p.block.text == block.text
                && p.block.bounds() == block.bounds()
                && crate::inline_color::same_colors(p.block.inline_color, block.inline_color)
        })
    }

    /// 出している訳 `id` を描き直している（組み直しで片付ける訳も）。
    fn redraws(&self, id: u64) -> bool {
        self.target.is_some_and(|(t, _, _)| t == id)
    }

    /// 組み直しで片付ける訳。
    fn retires(&self) -> Option<u64> {
        match self.want {
            Want::Retype { old, .. } => Some(old),
            _ => None,
        }
    }

    /// 和文のブロックを描く頼み（待ちの印のほか）。
    fn is_block(&self) -> bool {
        !matches!(self.want, Want::Bar)
    }
}

/// 描き手に渡した絵の写しを、描き手が使わなくなってから捨てるまでの時間（そのあいだ確保し直さずに使い回す）。
const SNAP_KEEP: Duration = Duration::from_secs(5);

/// 描けたものを出す前に、描いている間に字がどうなったか（`catch_up`）。
enum Catch {
    /// 描いたときのまま（または確かめられない）
    Same,
    /// 字は同じで地だけが変わった（出してから地を作り直す）
    Ground,
    /// 字がこれだけ動いた（ずらして出す）
    Moved((i32, i32)),
    /// 字が変わった・見つからない（出さない）
    Lost,
}

struct Reader {
    /// なぞった所だけ訳す窓なら、選んだ段落と、その数を知らせる所（rub.rs）
    picks: Option<(crate::rub::Picks, Arc<std::sync::atomic::AtomicUsize>)>,
    t: HWND,
    feeder: Feeder,
    translator: Translator,
    tm: Arc<Mutex<Tm>>,
    reply: Sender<ReaderMsg>,
    /// UIA を読む係（別のスレッド。待たない）
    uia: crate::uia::Worker,
    /// 描き手（別のスレッド。待たない）と、頼んでまだ受け取っていない物（頼んだ順）
    painter: painter::Painter,
    tickets: Vec<Ticket>,
    /// やり直し・表示の設定が変わるたびに 1 増やす（その前に頼んだ物は使わない）
    paint_epoch: u64,
    /// 描き手に渡した窓の絵の写し（同じフレームの頼みで分け合う）と、使い回すバッファ・最後に描き手から受け取った時刻
    snap: Option<Arc<crate::wgc::Frame>>,
    snap_spare: Vec<u8>,
    painted_at: Instant,
    /// 最後に見張った時刻（知らせが続けて届く間も、見張りの間をあけすぎない）
    last_watch: Instant,
    /// この読み直しで組み直すと決めた訳（描き手に頼むまで、確かめ直し・描き直しをしない）
    retyping: Vec<u64>,
    /// 仲間の見た目にそろえるのを、描き手が描き終えるまで待っている（読み直しの終わりに決められなかった）
    harmonize_due: bool,
    /// 待ちの薄い矩形の色を、この窓の地の明るさで選ぶ（設定 `pending_tone_auto`。look/veil.rs）
    veil_tone: crate::look::veil::ToneChooser,
    /// 窓の取り込み（使えなければ OCR では読めない: `read_plan`）
    wgc: Option<WindowCapture>,
    /// OCR・K2・R1 を読む係（別のスレッド。英語の OCR が入っていなければ無し）
    ocr: Option<OcrWorker>,
    /// 窓の取り込み・OCR が使えなかった理由（`read_plan`）と、いま状態に出している知らせ
    capture_err: Option<String>,
    ocr_err: Option<String>,
    read_note: Option<String>,
    /// 入力欄とパスワード欄の覚え（設定 `protect_inputs`。pipeline/inputs.rs）と、問い合わせが答えない窓として
    /// 読んでいるか（変わったら記録する）
    guard: inputs::InputGuard,
    inputs_unreachable: bool,
    /// サブの言語の読み（設定 `source_lang` の 2 つ目から。pipeline/subs.rs）
    sub: subs::SubReads,
    /// 読む係に頼んで、まだ結果を使っていない 1 枚
    ocr_job: Option<OcrPending>,
    read_stakes: Vec<crate::stake_keep::ReadStake>,
    /// 訳を動かした回数（動きの段がずらすたびに増やす。読む係の結果が古いかを見る）
    motion_epoch: u64,
    /// W1 を本物の画面で学び直す材料（設定 `w1_collect`。w1data.rs）
    w1data: crate::w1data::Collector,
    /// この見張りの回の、訳ごとの判定（そのまま以外。W1 の材料）
    w1_labels: Vec<(u64, crate::w1data::Label)>,
    /// この見張りの回に材料を貯めるなら: 窓の絵の大きさ・窓の枠から見た窓の絵の左上・見えている訳（そのまま）
    w1_geom: Option<((usize, usize), (i32, i32), Vec<crate::w1data::Outcome>)>,
    /// 杭の影（設定 `stake_shadow`。stake_shadow.rs）: 記録だけで、ふるまいは変えない。ここでは渡す物を作るだけで、
    /// 杭を確かめるのは影のスレッド
    shadow: crate::stake_shadow::Feeder,
    /// 読む係に頼んでから、窓の中身がそろって動いた量（px）。そろわずに動いたら None（読んだ位置を直せない）。
    /// 2 px 以内の細かい動き（小さな動きを追う設定）は数えない
    drift: Option<(i32, i32)>,
    /// 前の回の絵（間引いた灰色）と、最後に OCR した絵
    prev_thumb: Option<Thumb>,
    ocr_thumb: Option<Thumb>,
    /// 最後に読んだ回は K2 を開いている途中で、数を確かめられなかった: 開き終わったら、絵が変わっていなくても読み直す
    /// （止まった画面は読み直さないので、OCR だけの読み（数を読み落として消す・読み違えた数を訳す）が残っていた）
    k2_pending: bool,
    /// 窓の読む言語（設定 `source_lang`。自動なら、読む係が選んだ言語。lang.rs）。翻訳器と UIA の係に渡す
    source: crate::lang::Source,
    process: String,
    app: String,
    kind: &'static str,
    frame: Rect,
    scale: f32,
    /// 地図: 読めた欠片・訳す単位の状態・出している訳・OCR で読んだブロック（map.rs）
    map: Map,
    /// オーバーレイでの訳の番号
    next_id: u64,
    /// 翻訳中の依頼（ふつうは 1 つまで。低遅延では `MAX_INFLIGHT` まで: 前の依頼の返事を待たずに、新しく読めた文を頼む）
    inflight: Vec<Inflight>,
    /// 低遅延の下訳を出したまま、確定の訳がまだ届いていない文（役割と原文）。確定の訳の依頼が失敗しても、頼み直す
    drafts: HashSet<(&'static str, String)>,
    /// 再翻訳で、もう一度頼む文（retranslate.rs）
    again: retranslate::Again,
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
    moving: HashMap<Moving, Pace>,
    moved_now: Vec<(Moving, f32)>,
    /// 追っている物が最後に動いた時刻と、見張りの 1 回の重さ（ms。なだらかにした物）: 毎コマ見るかを決める（`chasing`）
    chased_at: Option<Instant>,
    pass_ms: f32,
    pass_frame: bool,
    /// この見張りの回に、新しい絵を見たか（1 フレームあたりの手間を数える: lag.rs の `work_ms`）
    saw_frame: bool,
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
    /// W1 の入力（窓全体の縮小）を作る係（窓の大きさごとに作り直す）と、W1 の記録を数える回を決める通し番号
    shrinker: Option<crate::k2::watcher::Shrinker>,
    w1_turn: u32,
    /// 遅れの記録（lag.rs）
    lag: crate::lag::Lag,
    /// UIA を休ませている間: 休み終える時刻と、休み始めたときの窓の題名・大きさ（変わったら古い）
    uia_rest: Option<(Instant, (String, i32, i32))>,
    /// 最後に OCR で読んだ回に、K2 が字を見た所（画面の座標、点数 ≥ `K2_SUPPORT_SCORE`、どの書きでも）。K2 を使えなかった
    /// 回は None
    k2_text: Option<Vec<Rect>>,
    /// 描いた訳の、画素から見立てた字の大きさと太さ（仲間の見た目を決める。設計 review §8.3）
    looks: Vec<Look>,
    /// 開発用の審判が最後に見た時刻・画面を残した時刻（judge.rs）
    judged_at: Instant,
    judge_saved_at: Arc<Mutex<Option<Instant>>>,
    /// 審判が別のスレッドで画面を見ている途中
    judging: Arc<std::sync::atomic::AtomicBool>,
    /// 学習の組を貯める時を決める（learn.rs）
    sampler: learn::Sampler,
    /// 最後に OCR で読んだ範囲（画面の座標。学習の組の「見た範囲」）
    ocr_area: Option<Rect>,
    /// 採用した OCR の入力。次の読み取り中や結果を捨てた直後は空（容量は使い回す）。
    ocr_spare: Vec<u8>,
    chroma_reads: Vec<edit::ChromaRead>,
    /// いま見えている文字の矩形（訳すもの・訳さないもの）。消す範囲を隣の文字にかからないように詰める
    obstacles: Arc<Vec<Rect>>,
    /// 動きの段が訳をずらしてから、まだ OCR で読み直していない（OCR のブロックの位置が古い。使わない）
    ocr_stale: bool,
    /// 最後に OCR したときから窓の絵が変わった（位置は当たっているかもしれない。描く前に辺りで確かめる）
    ocr_changed: bool,
    /// 最後に OCR した時刻・かかった時間（ms）
    ocr_at: Option<Instant>,
    ocr_ms: f64,
    /// その絵から分かっているのはここまで、という時刻（`OcrPending::seen`）
    ocr_seen: Option<Instant>,
    /// 窓の絵の升ごとの、最後に変わった時刻（ブロックごとに止まったかを見る）
    calm: Calm,
    /// 字が少しずつ出ている行の先の、前の絵
    typed_ends: typed_end::TypedEnds,
    /// 少し前までの絵（はじめて読めた行の終わりに、字がいつ増えたか）
    recent: typed_end::Recent,
    /// 見張りが見つけた、地だけが変わった訳（番号）。見張りのあとで描き直す
    ground_due: Vec<u64>,
    /// 地だけが変わって、すぐの地・じっくりの地を作り直した数（変わった所の集計と一緒に記録へ）
    ground_redraws: u32,
    careful_grounds: u32,
    /// 記録に残した OCR の読みのゆれ（訳の番号と読みの指紋。同じゆれを繰り返し残さない）
    misreads: HashSet<u64>,
    /// 誤って隠した・消した所（杭の段 2）と、消した訳（同じ文がすぐ出たら誤り）
    alarms: Vec<FalseAlarm>,
    gone_recent: Vec<(String, Rect, Instant)>,
    /// 組み直した訳の、前の形（文・元の文字の箱・時刻。行き来を見分ける: `reshape_back`）
    reshaped: Vec<(String, Rect, Instant)>,
    /// 字が出た・書き換わった所が落ち着いたので、次の読み直しで OCR の間を待たずに読む（`EARLY_GAP`）
    early: bool,
    /// 最後に早めに読もうとした時刻と、続けて新しい文が無かった回数（早めに読む間を倍にしていく）
    early_at: Option<Instant>,
    /// 止まった所を読み直した、その文を最後に動かした時刻（同じ止まり方で 2 回読まない）と、次の読みがその回か
    stop_read_for: Option<Instant>,
    stop_read: bool,
    /// 前の OCR を頼んだときの、訳ごとの動いた量（`Placement::shift`）。止まった文を読み直すのは、そこから行の高さの
    /// 半分以上動いた訳だけ（その場で小刻みに揺れる訳は読み直さない）
    shift_at_read: HashMap<u64, (i32, i32)>,
    early_misses: u32,
    /// OCR で読んだ文が出きっていたかを確かめる時刻（読んでから `CONFIRM`。読み直しを待たずに確かめる）
    confirm_at: Option<Instant>,
    /// アプリの用語帳と、掘っている途中の係（tl::terms。翻訳メモリの世代つき）
    glossary: GlossaryCache,
    /// 翻訳メモリの世代（`Tm::generation`。鍵を取らずに読む）
    tm_generation: Arc<AtomicU64>,
    /// 読み上げソフトに出している物（出しているか・木の中身。変わったときだけ重ねの窓へ送る: screen_reader.rs）
    sr_sent: (bool, Vec<crate::screen_reader::Line>),
    sr_pending: Vec<u64>,
    sr_checked: Option<Instant>,
    sr_source: Vec<(u64, Rect, String, String)>,
    sr_mode: Option<(crate::screen_reader::Text, Rect)>,
    /// 新しく出た字のうち、何を読み上げさせるかの見立て
    sr_brain: crate::screen_reader::Brain,
    /// UIA の読み取り（設定 `uia`）が見つけたパスワード欄（画面の座標）。重なる字は読み上げソフトに出さない
    sr_password: Vec<Rect>,
    /// 自動で出すときの「前面か」（短い外れでは切らない: screen_reader.rs の `FrontHold`）
    sr_front: crate::screen_reader::FrontHold,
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
        let mut uia = crate::uia::Worker::start()?;
        // 初回の照会は画面取り込み・OCR の準備に重ねる。位置が分かる前に画素を渡さない。
        let mut guard = inputs::InputGuard::default();
        if crate::panel::protect_inputs() && !crate::panel::uia().unwrap_or(false) {
            if let Some(frame) = geom::frame_bounds(t) {
                let focus = Self::focus_key(t);
                let now = Instant::now();
                if uia.request_inputs(t, frame) {
                    guard.asked(now, frame, focus);
                }
            }
        }
        let painter = painter::Painter::start(reply.clone())?;
        let (wgc, capture_err) = match WindowCapture::new(t) {
            Ok(c) => (Some(c), None),
            Err(e) => {
                eprintln!("窓の取り込みを使えません: {e}");
                (None, Some(e.to_string()))
            }
        };
        let (ocr, ocr_err) = match OcrWorker::start() {
            Ok(w) => (Some(w), None),
            Err(e) => (None, Some(e)),
        };
        let process = picker::process_name(t);
        let tm_generation = tm.lock().map(|tm| tm.generation()).unwrap_or_default();
        Ok(Self {
            picks: None,
            t,
            feeder,
            translator,
            tm,
            reply,
            uia,
            painter,
            tickets: Vec::new(),
            paint_epoch: 0,
            snap: None,
            snap_spare: Vec::new(),
            painted_at: Instant::now(),
            last_watch: Instant::now(),
            retyping: Vec::new(),
            harmonize_due: false,
            veil_tone: crate::look::veil::ToneChooser::default(),
            wgc,
            ocr,
            capture_err,
            ocr_err,
            read_note: None,
            guard,
            inputs_unreachable: false,
            sub: subs::SubReads::default(),
            ocr_job: None,
            read_stakes: Vec::new(),
            motion_epoch: 0,
            drift: Some((0, 0)),
            w1data: crate::w1data::Collector::new(),
            w1_labels: Vec::new(),
            w1_geom: None,
            shadow: crate::stake_shadow::Feeder::new(),
            prev_thumb: None,
            ocr_thumb: None,
            k2_pending: false,
            source: match crate::panel::options().source_lang {
                crate::lang::SourceLang::Fixed(s) | crate::lang::SourceLang::Mixed(s, _) => s,
                crate::lang::SourceLang::Auto => crate::lang::Source::En,
            },
            app: process.to_lowercase(),
            kind: kind_of(&process),
            process,
            frame: Rect::default(),
            scale: 1.0,
            map: Map::new(),
            next_id: 1,
            inflight: Vec::new(),
            drafts: HashSet::new(),
            again: Default::default(),
            gen: 0,
            backoff_until: None,
            was_hidden: false,
            watch_thumb: None,
            watched: 0,
            frame_time: 0,
            moving: HashMap::new(),
            moved_now: Vec::new(),
            chased_at: None,
            pass_ms: 0.0,
            pass_frame: false,
            saw_frame: false,
            follow_turn: 0,
            changed_at: None,
            changes: change::Stats::new(),
            cells: change::CellMap::new(CELL),
            motion_map: change::MotionMap::new(),
            w1: change::W1Feed::new(),
            shrinker: None,
            w1_turn: 0,
            lag: crate::lag::Lag::new(),
            uia_rest: None,
            k2_text: None,
            looks: Vec::new(),
            judged_at: Instant::now(),
            judge_saved_at: Arc::new(Mutex::new(None)),
            judging: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            sampler: learn::Sampler::new(),
            ocr_area: None,
            ocr_spare: Vec::new(),
            chroma_reads: Vec::new(),
            obstacles: Arc::new(Vec::new()),
            ocr_stale: false,
            ocr_changed: false,
            ocr_at: None,
            ocr_seen: None,
            ocr_ms: 0.0,
            calm: Calm::new(),
            typed_ends: Default::default(),
            recent: Default::default(),
            ground_due: Vec::new(),
            ground_redraws: 0,
            careful_grounds: 0,
            misreads: HashSet::new(),
            alarms: Vec::new(),
            gone_recent: Vec::new(),
            reshaped: Vec::new(),
            early: false,
            early_at: None,
            stop_read_for: None,
            stop_read: false,
            shift_at_read: HashMap::new(),
            early_misses: 0,
            confirm_at: None,
            glossary: GlossaryCache::default(),
            tm_generation,
            sr_sent: (false, Vec::new()),
            sr_pending: Vec::new(),
            sr_checked: None,
            sr_source: Vec::new(),
            sr_mode: None,
            sr_brain: Default::default(),
            sr_password: Vec::new(),
            sr_front: Default::default(),
        })
    }

    /// いまの窓の取り込みのフレームの番号（判定の記録に付ける。取り込みが無ければ 0）。
    fn frame_no(&self) -> u64 {
        self.wgc.as_ref().and_then(|c| c.last()).map_or(0, |f| f.id)
    }

    /// 描いた訳の見立てを覚える（仲間の見た目に使う）。`family` は描くのに使った仲間の見た目。
    fn remember_look(&mut self, key: PieceId, b: &UiaBlock, look: Option<(f32, i32)>, family: Option<(f32, i32)>) {
        let Some(look) = look_of(key, b, self.frame, self.container_of(key), look, family) else { return };
        put_look(&mut self.looks, look);
        // 古い物から捨てる（出していない訳の見立ては 2 分で）
        let live: HashSet<PieceId> = self.map.placements.iter().map(|s| s.piece).collect();
        self.looks.retain(|l| live.contains(&l.piece) || l.seen.elapsed() < Duration::from_secs(120));
        if self.looks.len() > 512 {
            self.looks.sort_by_key(|l| std::cmp::Reverse(l.seen));
            self.looks.truncate(512);
        }
    }

    /// 描いたときの見た目が、いまの仲間の見た目から 4% を超えて違う訳を、その場で描き直す（1 回の読みで 4 つまで）。
    /// 描き手が描いている間は決めない（描き上がっていない訳の見立てが、まだ仲間に入っていない）: 描き終えたときに決める
    /// （`on_painted`。読み直し 1 回につき 1 回）。
    fn harmonize(&mut self) {
        if self.tickets.iter().any(Ticket::is_block) {
            self.harmonize_due = true;
            return;
        }
        self.harmonize_due = false;
        for piece in out_of_family(&self.looks).into_iter().take(4) {
            let Some(i) = self.map.placements.iter().position(|s| s.piece == piece && !s.paused && !s.note) else {
                continue;
            };
            self.redraw(i, AfterRedraw::Family);
        }
    }

    /// 欠片が入っている入れ物（見つからなければ窓そのもの）。
    fn container_of(&self, piece: PieceId) -> ContainerId {
        self.map.pieces.iter().find(|p| p.id == piece).map_or(ROOT, |p| p.container)
    }

    /// 判定を記録に残す（trace.rs。文は指紋と字数だけ）。`rect` は窓の枠からの相対。
    fn record(&self, stage: Stage, code: &'static str, key: u64, text: &str, rect: Option<Rect>, detail: String) {
        trace::record(&self.app, self.frame_no(), stage, code, key, text, rect, detail);
    }

    /// 誤って隠した・消した所を覚える（`FalseAlarm`。`stake_keep` のときだけ）。`why`: 戻った・読めた・出し直した
    fn false_alarm(&mut self, text: &str, rel: Rect, key: u64, why: &str) {
        if !crate::panel::stake_keep() {
            return;
        }
        remember_alarm(&mut self.alarms, text, rel);
        self.record(Stage::Motion, "false_alarm", key, text, Some(rel), why.to_string());
    }

    /// 描かなかった理由を記録に残す。同じブロックの同じ理由は、理由が変わるまで 1 回だけ（読み直しのたびに
    /// 「表示域の端で切れている」などを繰り返さない）。`b` の矩形は画面の座標。
    fn miss(&mut self, key: PieceId, code: &'static str, b: &UiaBlock, detail: String) {
        if self.map.unit(key).last_miss.replace(code) != Some(code) {
            self.record(Stage::Place, code, key, &b.text, Some(relative(b.bounds(), self.frame)), detail);
        }
    }

    /// 読み上げソフトに出す木を、いま重ねている字に合わせる（変わったときだけ送る）。設定が切・プライベート・
    /// チャットのアプリ・選んだアプリの外（自動のときは、窓が前面に無い）・パスワード欄に入力中なら出さない
    /// （出していた物も切る）。前面かどうかは、動きの審判と同じく根の窓どうしで比べる。
    fn sync_screen_reader(&mut self) {
        use crate::screen_reader as sr;
        let Some(o) = crate::panel::reader_options() else {
            self.sr_pending.clear();
            if self.sr_sent.0 {
                self.clear_reader();
            }
            return;
        };
        let fg = unsafe { GetForegroundWindow() };
        let fg_root = unsafe { GetAncestor(fg, GA_ROOT) };
        let raw_front = fg_root == unsafe { GetAncestor(self.t, GA_ROOT) };
        let front = self.sr_front.update(raw_front, Instant::now());
        let allowed = sr::allowed(&o, &self.app, crate::panel::private(), self.kind, front);
        let password = allowed && sr::password_focused(self.t);
        let on = allowed && !password;
        // 調べ用（KASANE_UIA_TRACE のときだけ。決め手が変わったときに 1 行）
        sr::trace_decision(|| {
            format!(
                "decide app={} kind={} setting={} private={} auto={} front_only={} front={} (raw={} fg={:?} root={:?} class={} exe={}) apps={} password={} placements={} -> on={on}",
                self.app,
                self.kind,
                o.on,
                crate::panel::private(),
                o.auto,
                o.front_only,
                front,
                raw_front,
                fg.0,
                fg_root.0,
                crate::snapshot::class_name(fg_root),
                crate::picker::process_name(fg_root),
                o.apps.len(),
                password,
                self.map.placements.len(),
            )
        });
        if !on {
            self.clear_reader();
            return;
        }
        if sr::hold_tree(&o, raw_front, front) {
            self.sr_pending.clear();
            return;
        }
        // 先に公開の可否を確かめ、まとめるのは木の作り直しだけ。
        if self.sr_checked.is_some_and(|t| t.elapsed() < Duration::from_millis(16)) {
            return;
        }
        self.sr_checked = Some(Instant::now());
        let frame = self.frame;
        let password = &self.sr_password;
        let visible = self.map.placements.iter().filter(|s| {
            !s.paused && !password.iter().any(|p| {
                let c = clip(*p, abs_of(s.rel, frame));
                c.w > 0 && c.h > 0
            })
        });
        let mode = (o.text, frame);
        let unchanged = self.sr_mode == Some(mode) && visible.clone()
            .map(|s| (s.id, s.rel, s.text.as_str(), s.ja.as_str()))
            .eq(self.sr_source.iter().map(|(id, r, src, ja)| (*id, *r, src.as_str(), ja.as_str())));
        if !unchanged {
            let items: Vec<_> = visible
                .map(|s| sr::Item { id: s.id, original: &s.text, translation: &s.ja, rel: s.rel })
                .collect();
            let lines = sr::arrange(&items, o.text, (frame.x, frame.y));
            if !self.sr_sent.0 || lines != self.sr_sent.1 {
                if !self.feeder.send(Cmd::Expose { on: true, lines: lines.clone() }) {
                    return;
                }
                self.sr_sent = (true, lines);
            }
            self.sr_mode = Some(mode);
            self.sr_source = items.iter()
                .map(|i| (i.id, i.rel, i.original.to_owned(), i.translation.to_owned())).collect();
        }
        for id in std::mem::take(&mut self.sr_pending) {
            self.say_line(id, o.say);
        }
    }

    fn clear_reader(&mut self) {
        self.sr_pending.clear();
        self.sr_mode = None;
        self.sr_checked = None;
        self.sr_source.clear();
        if self.sr_sent.0 && self.feeder.send(Cmd::Expose { on: false, lines: Vec::new() }) {
            self.sr_sent = (false, Vec::new());
        }
    }

    fn announce(&mut self, id: u64) {
        if let Some(o) = crate::panel::reader_options() {
            let front = !o.auto || !o.front_only || unsafe {
                GetAncestor(GetForegroundWindow(), GA_ROOT) == GetAncestor(self.t, GA_ROOT)
            };
            if crate::screen_reader::allowed(&o, &self.app, crate::panel::private(), self.kind, front) {
                self.sr_pending.push(id);
            }
        }
    }

    fn say_line(&mut self, id: u64, say: crate::screen_reader::Say) {
        let Some(line) = self.sr_sent.1.iter().find(|l| l.id == id) else { return };
        let Some(s) = self.map.placements.iter().find(|s| s.id == id) else { return };
        let cand = crate::screen_reader::Cand {
            role: s.role,
            original: &s.text,
            rel: s.rel,
            frame: (self.frame.w, self.frame.h),
        };
        let yes = self.sr_brain.judge(&cand, say, Instant::now());
        crate::screen_reader::trace(|| format!("announce id={id} role={} say={say:?} judge={yes}", s.role));
        if yes {
            let text = line.name.clone();
            self.feeder.send(Cmd::Say { text });
        }
    }

    fn run(&mut self, rx: Receiver<ReaderMsg>) {
        let mut next = Instant::now();
        loop {
            // 描き手が CPU の埋まった中で待たされていれば、片付くまで優先度を上げる（painter.rs `guard`）
            if self.painter.guard() {
                self.lag.painter_raised();
            }
            // 読み上げソフトに出す字を、重ねた字に合わせる（消えた・動いた・設定やプライベートが変わった）
            self.sync_screen_reader();
            let wake = next.min(Instant::now() + self.watch_every());
            match rx.recv_timeout(wake.saturating_duration_since(Instant::now())) {
                Ok(ReaderMsg::Stop) | Err(RecvTimeoutError::Disconnected) => break,
                Ok(ReaderMsg::PainterFailed(e)) => {
                    eprintln!("読み取りを止めます（訳を描く準備ができません）: {e}");
                    break;
                }
                Ok(ReaderMsg::Snapshot) => self.take_snapshot(),
                Ok(ReaderMsg::Refresh) => {
                    self.refresh();
                    if !self.scan() {
                        break;
                    }
                    next = Instant::now() + crate::lag::pick(SCAN_INTERVAL, SCAN_FAST);
                }
                Ok(ReaderMsg::Retranslate) => {
                    self.retranslate();
                    if !self.scan() {
                        break;
                    }
                    next = Instant::now() + crate::lag::pick(SCAN_INTERVAL, SCAN_FAST);
                }
                Ok(ReaderMsg::Rub(points, at)) => {
                    if let (Some((picks, _)), Some(f)) = (self.picks.as_mut(), geom::frame_bounds(self.t)) {
                        picks.rub(points.into_iter().map(|(x, y)| (x - f.x, y - f.y)).collect(), at);
                    }
                    if !self.scan() {
                        break;
                    }
                    next = Instant::now() + crate::lag::pick(SCAN_INTERVAL, SCAN_FAST);
                }
                Ok(ReaderMsg::Whole) => {
                    self.picks = None;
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
                Ok(ReaderMsg::Entry { gen, ids, ja, draft }) => {
                    self.on_entry(gen, &ids, &ja, draft);
                    if !self.after_message(&mut next) {
                        break;
                    }
                }
                Ok(ReaderMsg::Done { gen, error }) => self.on_done(gen, error),
                Ok(ReaderMsg::Painted(done)) => {
                    self.on_painted(*done);
                    if !self.after_message(&mut next) {
                        break;
                    }
                }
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
                                restored: s.ground_history.restored_indices().collect(),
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
                    if !self.tick(&mut next) {
                        break;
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
        // 終わるときに、たまっている遅れの記録を残す（15 秒に満たない短い試しでも数字が残るように）
        if let Some(detail) = self.lag.take_final() {
            trace::record(&self.app, self.frame_no(), Stage::Change, "lag", 0, "", None, detail);
        }
    }

    /// 知らせ（訳・描き手の結果）を受けたあと: 読み直し・見張りの時刻を過ぎていれば、ここでする（知らせが続けて届く間も、
    /// 字に付いていく）。続けられなければ false。
    fn after_message(&mut self, next: &mut Instant) -> bool {
        if Instant::now() >= *next {
            if !self.scan() {
                return false;
            }
            *next = Instant::now() + crate::lag::pick(SCAN_INTERVAL, SCAN_FAST);
            return true;
        }
        if self.last_watch.elapsed() < self.watch_every() {
            return true;
        }
        self.tick(next)
    }

    /// 見張りの 1 回（と、そこから決まる読み直し）。続けられなければ false。
    fn tick(&mut self, next: &mut Instant) -> bool {
        // UIA・OCR の結果が届いた: 読み取りの続きを進める
        let uia_ready = self.uia.ready();
        let ocr_ready = self.mask_settled(self.frame) && self.ocr.as_mut().is_some_and(OcrWorker::ready);
        let needs_uia = (uia_ready || ocr_ready) && self.uia_rest.is_none() && self.uia_reads();
        // 入力欄のはじめの答えが届いた: 控えていた OCR をすぐ頼む（次の読み直しの回まで待たない）
        let guard_ready = self.guard.first_pending() && self.uia.inputs_ready();
        let subs_due = self.mask_settled(self.frame) && self.sub.due(!self.ocr_spare.is_empty());
        if guard_ready || subs_due
            || result_can_advance(needs_uia && uia_ready, needs_uia && self.uia.pending(), ocr_ready)
        {
            if !self.scan() {
                return false;
            }
            *next = Instant::now() + crate::lag::pick(SCAN_INTERVAL, SCAN_FAST);
            return true;
        }
        // 見張り: 隠した訳があれば、動きが止まりしだい読み直して置き直す
        let mut prof = crate::lag::Prof::new();
        self.judge();
        prof.mark("judge");
        prof.report("judge");
        // 隠している訳があれば早めに読み直す（端の外へ全部出たので隠した訳は、読んでも見えないので数えない）
        if self.watch() || self.map.placements.iter().any(|s| s.paused && s.edge.is_none()) {
            if let Some(t) = self.changed_at {
                *next = (*next).min((t + settle()).max(Instant::now()));
            }
        }
        // 読んだ文が出きっていたかを確かめる時刻になった: 読み直しの時刻を待たずに確かめて、訳を頼む
        if self.confirm_at.is_some_and(|t| Instant::now() >= t) {
            self.confirm_at = None;
            if !self.scan() {
                return false;
            }
            *next = Instant::now() + crate::lag::pick(SCAN_INTERVAL, SCAN_FAST);
            return true;
        }
        // 字が出た・書き換わった所が落ち着いた: 読み直しの時刻を待たずに読む
        if self.early_due() {
            self.early = true;
            self.early_at = Some(Instant::now());
            if !self.scan() {
                return false;
            }
            *next = Instant::now() + crate::lag::pick(SCAN_INTERVAL, SCAN_FAST);
        } else if let Some(moved) = self.stop_due() {
            // 訳を動かしていた文が止まった: ほかの所がまだ動いていても、止まった文を 1 回読み直す
            self.stop_read_for = Some(moved);
            self.stop_read = true;
            self.early = true;
            self.early_at = Some(Instant::now());
            if !self.scan() {
                return false;
            }
            *next = Instant::now() + crate::lag::pick(SCAN_INTERVAL, SCAN_FAST);
        }
        true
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
        // 画面を写して K2・R1 で見るのは別のスレッドで（前は読み取りのスレッドで見ていて、5 秒ごとに見張りが
        // 60〜100 ms 止まっていた）。前の回がまだ終わっていなければ、この回は見ない
        use std::sync::atomic::Ordering;
        if self.judging.swap(true, Ordering::AcqRel) {
            return;
        }
        let (app, fno) = (self.app.clone(), self.frame_no());
        let (busy, saved_at) = (self.judging.clone(), self.judge_saved_at.clone());
        let work = move || {
            let look = || -> Option<()> {
                let px = capture::grab(area)?;
                let (lines, _) = crate::k2::detect(&px, area.w as usize, area.h as usize)?.ok()?;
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
                let mut found = crate::judge::check(&shown, &seen);
                let ask: Vec<crate::k2::ReadLine> = lines.iter().map(crate::k2::ReadLine::of).collect();
                let (w, h) = (area.w as usize, area.h as usize);
                let not_english = crate::judge::confirm_english(&mut found, &ask, |a| {
                    crate::k2::read(&px, w, h, a).and_then(Result::ok)
                });
                let count = |k: crate::judge::Kind| found.iter().filter(|f| f.kind == k).count();
                let last = saved_at.lock().ok().and_then(|g| *g);
                let saved = !found.is_empty()
                    && crate::judge::may_save(last)
                    && crate::judge::save(&app, area, &px, &shown, &seen, &found).is_some();
                if saved {
                    if let Ok(mut g) = saved_at.lock() {
                        *g = Some(Instant::now());
                    }
                }
                let detail = format!(
                    "english_left={} not_english={not_english} overlap={} missing={} shown={} saved={}",
                    count(crate::judge::Kind::EnglishLeft),
                    count(crate::judge::Kind::Overlap),
                    count(crate::judge::Kind::Missing),
                    shown.len(),
                    u8::from(saved)
                );
                trace::record(&app, fno, Stage::Present, "judge", 0, "", Some(relative(area, frame)), detail);
                Some(())
            };
            look();
            busy.store(false, Ordering::Release);
        };
        if std::thread::Builder::new().name("kasane-judge".into()).spawn(work).is_err() {
            self.judging.store(false, Ordering::Release);
        }
    }

    /// 早めに読む間（`EARLY_GAP`。新しい文が無かった回数だけ倍にする）。
    fn early_gap(&self) -> Duration {
        // 低遅延: 読む係が空けばすぐ次を読む（前の OCR の時間の 1 倍）。新しい文が無くても間を倍にしていかない
        // （点滅する所で読み続ける分の力は使ってよい: 次の文が出てから読むまでを待たせない）
        if crate::lag::low_latency() {
            return EARLY_GAP_LOW.max(Duration::from_secs_f64(self.ocr_ms / 1000.0));
        }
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

    fn stop_due(&self) -> Option<Instant> {
        if !early_enabled() || !stop_read_enabled() || self.ocr_job.is_some() || self.ocr.is_none() || self.wgc.is_none() {
            return None;
        }
        let at = self.ocr_at?;
        let gap = self.early_gap();
        if at.elapsed() < gap || self.early_at.is_some_and(|t| t.elapsed() < gap) {
            return None;
        }
        let quiet = crate::lag::pick(STOP_QUIET, SETTLE_FAST.min(STOP_QUIET));
        // 前の OCR から行の高さの半分以上動いた訳だけ（小刻みに揺れる所で、揺れが止まるたびに読み直すと、同じ訳の
        // 出し直しが増えた: menu-wobble で 1 文あたりの表示 1.00 → 1.04〜1.11）
        let far = |s: &crate::map::Placement| {
            let (x0, y0) = self.shift_at_read.get(&s.id).copied().unwrap_or((0, 0));
            let moved = (s.shift.0 - x0).abs().max((s.shift.1 - y0).abs()) as f32;
            moved >= (0.5 * s.rel.h as f32 / s.block.lines.len().max(1) as f32).max(6.0)
        };
        self.map
            .placements
            .iter()
            .filter(|s| far(s))
            .filter_map(|s| s.moved_at)
            .filter(|m| *m > at && m.elapsed() >= quiet && self.stop_read_for.is_none_or(|done| *m > done))
            .max()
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

    /// ブロック `b` を読んだ絵からあと、その文字の箱 `rel`（窓の枠からの相対）が変わっていないか（UIA の文は絵から
    /// 読んでいないので true）。
    fn still_since_read(&self, b: &UiaBlock, rel: Rect) -> bool {
        !b.ocr || self.ocr_at.is_some_and(|t| !self.ocr_stale && self.calm.still_since(abs_of(rel, self.frame), t))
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
    /// 描いてよければ、そう決めた理由（判定の記録 `draw_gate` に残す）。
    fn may_draw(&self, key: PieceId, b: &UiaBlock) -> Option<&'static str> {
        if !b.ocr {
            return (self.settled() || self.calm.still(calm_box(b, self.scale), settle())).then_some("uia_calm");
        }
        if self.ocr_stale {
            return None;
        }
        let (young, mut since) = (self.young(key), self.ocr_calm_since()?);
        if young && crate::lag::low_latency() {
            // 低遅延の下訳は次の OCR より先に届く。1 回の読みだけで描く場合も、行の先まで
            // 標準と同じ時間だけ止まったことを確かめる。OCR で同じ文を読めた場合は下で許す。
            since = since.min(self.recent.arrived(Instant::now()).checked_sub(SETTLE)?);
        }
        if self.calm.still_since(self.near_box(key, b), since) && self.letters_due(key, b).is_none() {
            Some(if young { "typing_calm" } else { "calm" })
        } else {
            self.map.units.get(&key).is_some_and(|u| u.repeated()).then_some("reads")
        }
    }

    /// OCR の文 `b` を描く前に、止まっているかを見る所。見えはじめたばかりの文は、行の先（右）と次の行の頭も見る: 1 字ずつ
    /// 打ち出される字（ノベルゲームの会話）は、打ち終えた所の辺りが先に止まるので、行の途中までを訳して描き、続きが出る
    /// たびに描き直していた（Z.A.T.O. の録画: 「To start with,」と「it's a yellow」を別々に描いた。
    /// tools/dialogue-replay.py）。長く出ている文は見ない（横で動き続ける物があっても、いつまでも描けなくならないように。
    /// 2 回同じに読めれば描くのは同じ）
    fn near_box(&self, key: PieceId, b: &UiaBlock) -> Rect {
        if self.young(key) {
            typing_box(b, self.scale, &self.ocr_lines(), crate::lag::low_latency())
        } else {
            calm_box(b, self.scale)
        }
    }

    /// 字が少しずつ出ていた文に、いま読み直せば出きったと分かる物があるか（`Map::typed_reread`）。
    fn typed_reread(&self) -> bool {
        let still = |p: &crate::map::Piece| {
            self.ocr_at.is_some_and(|t| self.calm.still_since(self.near_box(p.id, &p.block), t))
        };
        self.map.typed_reread(self.recent.seen(Instant::now()), still)
    }

    /// 見えはじめたばかりの OCR の文か（打ち出しの途中かもしれない）。
    fn young(&self, key: PieceId) -> bool {
        typing_check() && self.map.units.get(&key).is_none_or(|u| u.young(Instant::now()))
    }

    /// 見えはじめたばかりの文 `b` の行の終わりに、少し前に字が増えていれば、出きったとみなせる時刻。もう過ぎていれば None。
    fn letters_due(&self, key: PieceId, b: &UiaBlock) -> Option<Instant> {
        let img = self.wgc.as_ref().filter(|_| self.young(key))?.last()?;
        let row = last_row(b, self.scale, &self.ocr_lines())?;
        let hold = self.map.units.get(&key).and_then(|u| u.typed_hold());
        self.recent.letters_due(img, row, em_px(b, self.scale), hold, Instant::now())
    }

    /// いま OCR で読めている行の箱。
    fn ocr_lines(&self) -> Vec<Rect> {
        self.map.ocr.iter().flat_map(|o| o.lines.iter().copied()).collect()
    }

    fn ready_for_auto_display(&self, key: PieceId, b: &UiaBlock) -> bool {
        if !b.ocr {
            return true;
        }
        let Some(read) = self.ocr_at.filter(|_| !self.ocr_stale) else { return false };
        // 文末の先と折り返し先も見る。読んでから伸びた文は、翻訳中に画面が
        // 静かになっても古いので、その時点の OCR で確認する。
        let near = calm_box(b, self.scale);
        // 少しずつ出ていた文は、1 字の間から決めた長さ（`Typing::hold`）だけ止まっていれば出きっている
        let typed = self.map.units.get(&key).and_then(|u| u.typed_hold());
        let quiet = typed.unwrap_or(Duration::from_millis(220));
        let still = Instant::now().checked_sub(quiet).is_some_and(|t| self.calm.still_since(near, t.min(read)));
        (still && self.letters_due(key, b).is_none())
            || (self.map.repeated_ocr(&b.text, relative(b.bounds(), self.frame))
                && self.map.units.get(&key).is_some_and(|u| u.repeated()))
    }

    /// 新しい絵が届いていれば、出している訳の下を見張る（`follow`）。地だけが変わった訳は、そのあと地だけを
    /// 作り直す（すぐの地）。しばらく地が変わらなかった訳は、じっくりの地にする。隠したものがあれば true。
    fn watch(&mut self) -> bool {
        let started = Instant::now();
        self.last_watch = started;
        let mut prof = crate::lag::Prof::new();
        let mut paused = self.follow();
        // WGC may stop delivering frames on a static screen. Also expire
        // the grace period on a tick without a new capture.
        for s in &mut self.map.placements {
            if !s.paused && s.edge.is_none() && s.cut.is_none() && !s.covered
                && s.edit.as_ref().is_some_and(|e| e.since.elapsed() >= Duration::from_millis(50))
                && self.feeder.send(Cmd::Pause { key: s.id, paused: true })
            {
                trace::record(&self.app, self.watched, Stage::Motion, "pause_changed", s.id, &s.text,
                    Some(s.rel), "local_edit".into());
                s.paused = true;
                s.paused_at = Some(Instant::now());
                s.ground_history = GroundHistory::default();
                self.lag.hidden();
                paused = true;
            }
        }
        prof.mark("follow");
        self.redraw_ground();
        prof.mark("ground");
        self.careful_ground();
        prof.mark("careful");
        prof.report("watch");
        self.lag.worked(started.elapsed(), std::mem::take(&mut self.saw_frame));
        // 描き手が使い終えた窓の絵の写しは、しばらく描かなければ手放す（窓の大きさぶん 9 MB ほど）
        if self.tickets.is_empty() && self.painted_at.elapsed() >= SNAP_KEEP && self.snap.is_some() {
            self.snap = None;
            self.snap_spare = Vec::new();
        }
        paused
    }

    /// 地だけが変わった訳の地を、いまの絵ですぐの地に作り直す（見張りが集めた物。古く描いた物から、1 回に
    /// GROUND_REDRAWS まで）。地を作り直せない訳（前の作りの訳・取り込んだ範囲が窓の外へ出た）は全部を描き直す。
    fn redraw_ground(&mut self) {
        let due = &mut self.ground_due;
        due.sort_unstable();
        due.dedup();
        due.sort_by_key(|id| self.map.placements.iter().find(|s| s.id == *id).map(|s| s.drawn_at));
        for id in ground_batch(due) {
            let Some(i) = self.map.placements.iter().position(|s| s.id == id) else { continue };
            if self.tickets.iter().any(|t| t.redraws(id)) {
                continue; // 描き手が描き直している
            }
            if self.reground(i, false) {
                self.ground_redraws += 1;
            } else {
                // 全部を描き直す（描き手に頼む）。描けなくても、すぐには試し直さない
                self.redraw(i, AfterRedraw::Ground);
                self.map.placements[i].drawn_at = Instant::now();
            }
        }
    }

    /// すぐの地にしてから CAREFUL_AFTER のあいだ地が変わらなかった訳を、今の消す処理で作り直してなじませる
    /// （1 回の見張りで 1 つ。消す処理は 1 つ数 ms〜十数 ms）。
    fn careful_ground(&mut self) {
        let now = Instant::now();
        let tickets = &self.tickets;
        let due = |s: &Placement| {
            !s.paused && s.careful_at.is_some_and(|t| t <= now) && !tickets.iter().any(|t| t.redraws(s.id))
        };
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
        if s.edit.is_some() { return false; }
        let Some(recipe) = s.recipe.as_ref() else { return false };
        // 地の形は取り込んだ範囲の全体で決めてある。範囲が窓の絵からはみ出していたら（右の空きまで取った範囲は窓の
        // 右端まであり、字が 1 px 右へ揺れただけではみ出す）、はみ出した所は描いたときの画素のままにして、中だけ
        // 今の絵にする。前は作り直せずに訳の全体を描き直していて、揺れるメニューで 1 秒に 2 回ほど描き直していた
        let px = match self.grab(abs_of(s.region, self.frame)) {
            Some(px) => px,
            None => {
                let Some((now, part)) = self.grab_part(s.region) else { return false };
                let (rw, pw) = (s.region.w as usize, part.w as usize);
                if s.sample.len() != rw * s.region.h as usize * 4 || now.len() != pw * part.h as usize * 4 {
                    return false;
                }
                let mut px = s.sample.clone();
                let (x0, y0) = ((part.x - s.region.x) as usize, (part.y - s.region.y) as usize);
                for y in 0..part.h as usize {
                    let to = ((y0 + y) * rw + x0) * 4;
                    px[to..to + pw * 4].copy_from_slice(&now[y * pw * 4..(y + 1) * pw * 4]);
                }
                px
            }
        };
        if px.len() != recipe.w * recipe.h * 4 {
            return false;
        }
        if s.block.ocr && s.ink_light.changed(s.region, &px, s.region) {
            // A delayed polish can run while a different word is appearing. Only
            // the tracking / verification paths can decide to redraw its text.
            if careful { return false; }
            let rel = s.rel;
            return self.redraw(i, AfterRedraw::Record { code: "ink_redraw", rel, head: String::new(), say: None });
        }
        // 地を作り直すと、描いたときの画素（`sample`）も今の画素に覚え直す。字が描いたときと替わっていたら、作り直さない
        // （替わった字を「描いたときの字」として覚えると、そのあとはどの見張りにも替わったことが見えず、読み直しでも
        // 「画素が同じなら読みを変えない」で古い読みと訳が残った: 半透明の枠の上で 1 語が替わる試しの動画で 1.6〜6 秒）。
        // 替わったかは見張りと同じ比べ方で決め、杭があれば杭にも聞く（動く景色の上の半透明の字は、画素では替わって
        // 見えても、杭が同じ字と言う）
        let view = relative(area_of(s, self.frame), self.frame);
        if compare_at(s.rel, s.region, &s.sample, &s.ink, &px, s.region, view).is_some_and(|c| c.text_changed()) {
            let mut budget = Duration::from_millis(1);
            if !stake_confirms(s, &px, s.region, view, &mut budget) {
                return false;
            }
        }
        let stamp = self.ground_stamp(s.region).filter(|_| !s.paused && recipe.oriented.is_none());
        let history = s.ground_history.observe(stamp, recipe, &s.sample, &px);
        let pixels = history.rebuild(&px, recipe, careful);
        if pixels.len() != px.len() {
            return false;
        }
        let (key, w, h) = (s.id, recipe.w as u32, recipe.h as u32);
        let ground_px = pixels.clone();
        if !self.feeder.send(Cmd::Ground { key, w, h, pixels }) {
            return false;
        }
        let s = &mut self.map.placements[i];
        s.sample = px;
        s.ground_history = history;
        s.drawn_at = Instant::now();
        s.careful_at = (!careful).then(|| Instant::now() + CAREFUL_AFTER);
        s.ground = ground_px;
        true
    }

    /// Only full raw window captures are eligible. A clipped grab can contain padding
    /// left over from another frame, and a desktop grab has no WGC capture timestamp.
    fn ground_stamp(&self, region: Rect) -> Option<GroundStamp> {
        if !crate::panel::temporal_ground() { return None; }
        let f = self.wgc.as_ref()?.last()?;
        let region = abs_of(region, self.frame);
        let capture = f.bounds();
        (clip(region, capture) == region && f.time > 0).then_some(GroundStamp { region, capture, time: f.time })
    }

    /// 出している訳 `i` を、いまの絵で描き直すよう描き手に頼む（描けたら同じ番号で差し替える。隠していたら見える。
    /// 描けたあとの記録は `after`）。もう描き直している訳は頼まない。頼んだら true。
    fn redraw(&mut self, i: usize, after: AfterRedraw) -> bool {
        let s = &self.map.placements[i];
        if self.tickets.iter().any(|t| t.redraws(s.id)) {
            return false;
        }
        let (block, ja, key) = (s.block.clone(), s.ja.clone(), s.piece);
        self.paint_block(Want::Redraw(after), key, &block, &ja, Some(i))
    }

    /// 描き手に 1 ブロックを頼む（待たない。描けたら `on_painted`）。`target` は描き直す・差し替える・組み直しで片付ける
    /// 出している訳。描くのに要る物（ほかの訳の和文の矩形・見立て・窓の絵）は、いまの様子を写して渡す。頼んだら true。
    fn paint_block(&mut self, want: Want, key: PieceId, b: &UiaBlock, ja: &str, target: Option<usize>) -> bool {
        let frame = self.frame;
        // 頼んだ順にその場で描いていれば、もう片付いている訳は避けない: 組み直しで片付ける前の訳と、先に頼んだ新しい訳が
        // 片付ける、読めなかった古い訳（`remove_stale_at`）
        let retiring: Vec<u64> = self
            .tickets
            .iter()
            .filter_map(Ticket::retires)
            .chain(self.retyping.iter().copied())
            .chain(match want {
                Want::Retype { old, .. } => Some(old),
                _ => None,
            })
            .collect();
        let replacing: Vec<Rect> = self
            .tickets
            .iter()
            .filter(|t| matches!(t.want, Want::Show | Want::Retype { .. }))
            .map(|t| relative(t.bounds, t.frame))
            .collect();
        let gone = |s: &Placement| {
            retiring.contains(&s.id)
                || (!s.seen
                    && replacing.iter().any(|r| iou(s.rel, *r) >= 0.3 || overlaps(s.rel, *r) || overlaps(*r, s.rel)))
        };
        // 背景まで含む取り込み矩形ではなく、和文の実際の不透明部分だけを避ける。
        let occupied: Vec<(PieceId, Rect)> = self
            .map
            .placements
            .iter()
            .filter(|s| !s.paused && !s.note && !gone(s))
            .map(|s| (s.piece, abs_of(s.footprint, frame)))
            .collect();
        let previous = self
            .map
            .placements
            .iter()
            .find(|s| s.piece == key && !s.note && !retiring.contains(&s.id))
            .map(|s| abs_of(s.footprint, frame));
        let container = self.container_of(key);
        let job = painter::BlockJob {
            key,
            container,
            block: b.clone(),
            ja: ja.to_string(),
            frame,
            scale: self.scale,
            web: self.kind == "web",
            obstacles: self.obstacles.clone(),
            occupied,
            previous,
            looks: self.looks.clone(),
            options: crate::panel::options(),
            tries: self.map.retries(key),
            pixels: self.pixels(),
            drop_on_miss: matches!(want, Want::Replace | Want::Restyle),
        };
        let Some(seq) = self.painter.submit(painter::Work::Block(Box::new(job))) else { return false };
        let t = self.ticket(seq, want, key, b, ja, target);
        self.tickets.push(t);
        true
    }

    /// 描き手に渡す窓の絵: いまの取り込みの絵の写し（同じフレームなら前の写しを分け合う。使い終えたバッファを使い回す）。
    /// 取り込みが無ければ、描き手が画面から読む。
    fn pixels(&mut self) -> painter::Pixels {
        let Some(cap) = self.wgc.as_ref() else {
            return painter::Pixels::Screen { hwnd: self.t.0 as isize, feeder: self.feeder.clone() };
        };
        let Some(f) = cap.last() else { return painter::Pixels::Nothing };
        painter::Pixels::Frame(paint_snapshot(f, &mut self.snap, &mut self.snap_spare))
    }

    /// 新しい絵が届いていれば、出している訳の下の画素を描いたときと比べ、字が変わっていれば動いた先を探して
    /// ずらすか、見つからなければすぐ隠す。字は同じで地だけが変わった訳は `ground_due` に入れる（隠さない）。
    /// 隠したものがあれば true。
    fn follow(&mut self) -> bool {
        let mut prof = crate::lag::Prof::new();
        // 杭の影: 今の作りがこの回に訳にしたことを、前と後の様子の差で知る（今の作りには手を入れない）
        let o = crate::panel::options();
        let shadow = o.stake_shadow && !o.learn.excludes(&self.app) && !crate::panel::private();
        let before: Vec<(u64, bool, (i32, i32), bool)> = if shadow {
            self.map.placements.iter().map(|s| (s.id, s.paused, s.shift, s.held_at.is_some())).collect()
        } else {
            Vec::new()
        };
        // 影のスレッドが使い終えた絵を、次の読み戻しの前に返す（取り込みが同じバッファを使い回せる）
        if let Some(cap) = self.wgc.as_mut() {
            for f in self.shadow.returned() {
                cap.recycle(f);
            }
        }
        let started = Instant::now();
        let r = self.follow_inner(&mut prof);
        if self.pass_frame {
            self.pass_ms += (started.elapsed().as_secs_f32() * 1000.0 - self.pass_ms) / 8.0;
        }
        if shadow {
            self.shadow_step(&before);
            prof.mark("stakes");
        }
        prof.report("follow");
        if std::mem::take(&mut self.pass_frame) {
            self.settle_stopped();
        } else {
            self.settle_silent();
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

    /// 杭の影の 1 フレーム（新しい絵が届いたときだけ）: 出している訳の行と、今の作りがこの回にしたことを渡す。
    fn shadow_step(&mut self, before: &[(u64, bool, (i32, i32), bool)]) {
        let Some(img) = self.wgc.as_ref().and_then(|c| c.shared()) else { return };
        if self.shadow.seen(img.id) {
            return;
        }
        let frame = self.frame;
        let to_img = |r: Rect| Rect { x: r.x - img.origin.0, y: r.y - img.origin.1, ..r };
        let shown: Vec<crate::stake_shadow::ShownText> = self
            .map
            .placements
            .iter()
            .filter(|s| !s.note)
            .map(|s| {
                let at = abs_of(s.rel, frame);
                let u = s.block.bounds();
                let lines = s
                    .block
                    .lines
                    .iter()
                    .map(|l| to_img(Rect { x: at.x + (l.x - u.x), y: at.y + (l.y - u.y), w: l.w, h: l.h }))
                    .collect();
                crate::stake_shadow::ShownText {
                    id: s.id,
                    text: &s.text,
                    rect: at,
                    paused: s.paused,
                    container: s.container as u64,
                    lines,
                }
            })
            .collect();
        let mut acts: Vec<(u64, crate::stake_shadow::SysAct)> = Vec::new();
        for s in &self.map.placements {
            let Some(&(_, paused, shift, held)) = before.iter().find(|b| b.0 == s.id) else { continue };
            if s.shift != shift {
                acts.push((s.id, crate::stake_shadow::SysAct::Moved(s.shift.0 - shift.0, s.shift.1 - shift.1)));
            }
            if s.paused && !paused {
                acts.push((s.id, crate::stake_shadow::SysAct::Paused));
            } else if !s.paused && paused {
                acts.push((s.id, crate::stake_shadow::SysAct::Resumed));
            }
            if s.held_at.is_some() && !held {
                acts.push((s.id, crate::stake_shadow::SysAct::Held));
            }
        }
        let calm = (!self.calm.changed.is_empty())
            .then(|| (self.calm.changed.clone(), self.calm.cols, self.calm.rows, self.calm.origin, CELL));
        let (app, target) = (self.app.clone(), self.t.0 as isize);
        self.shadow.send(img, &shown, acts, calm, &app, target);
    }

    /// 先読み: 前にずらしていた入れ物・訳が、新しい絵で（動いていた間の 1.25 倍・12 ms を過ぎても）動いていなければ
    /// 止まった。オーバーレイに、先読みをやめて実際の位置へ戻してもらう（止まった直後の行き過ぎを短くする）。
    fn settle_stopped(&mut self) {
        let t = self.frame_time;
        let moved = std::mem::take(&mut self.moved_now);
        if t <= 0 {
            return;
        }
        for &(m, px) in &moved {
            self.moving.entry(m).or_insert(Pace::new(t)).moved(t, px);
        }
        if !moved.is_empty() {
            self.chased_at = Some(Instant::now());
        }
        if !crate::panel::options().motion.by_capture_time() {
            self.moving.clear();
            return;
        }
        self.settle_where(|m, pace| !moved.iter().any(|(k, _)| k == m) && pace.stopped_in_frame(t));
    }

    /// 先読みで追っている間か（毎コマ取り込み、見張りの間も詰める）。
    fn chasing(&self) -> bool {
        self.chased_at.is_some_and(|t| t.elapsed() < CHASE_FOR)
            && self.pass_ms < CHASE_PASS_MS
            && crate::panel::options().motion.by_capture_time()
    }

    /// 見張りの間。
    fn watch_every(&self) -> Duration {
        if self.chasing() { WATCH_FAST } else { crate::lag::pick(WATCH_INTERVAL, WATCH_FAST) }
    }

    /// 先読み: 新しい絵が届かない回。次の絵が来るはずの頃を過ぎていれば、動いていた物は止まった（画面が止まると絵は
    /// 届かないので、これが無いと、曲線が時間切れで戻るまで行き過ぎたままになる）。
    fn settle_silent(&mut self) {
        if self.moving.is_empty() {
            return;
        }
        let Some(cap) = self.wgc.as_ref() else { return };
        // 届いた絵をまだ読めていない（GPU が混んでいる）・まだ見ていないなら、絵が来なくなったのではない
        if cap.reading() || cap.last().is_none_or(|f| f.id != self.watched) {
            return;
        }
        let delivery = cap.timing().0 - self.frame_time;
        let floor = if crate::lag::all_out() || self.chasing() { FRAME_FLOOR_FAST } else { FRAME_FLOOR };
        let now = crate::lag::now_100ns();
        self.settle_where(|_, pace| pace.stopped_by_silence(now, delivery, floor));
    }

    /// `moving` のうち `stopped` の物を外し、オーバーレイに実際の位置へ戻してもらう。
    fn settle_where(&mut self, stopped: impl Fn(&Moving, &Pace) -> bool) {
        let mut done = Vec::new();
        self.moving.retain(|m, pace| {
            let stop = stopped(m, pace);
            if stop {
                done.push(*m);
            }
            !stop
        });
        for m in done {
            self.feeder.send(match m {
                Moving::Container(id) => Cmd::SettleContainer { id },
                Moving::Key(key) => Cmd::Settle { key },
            });
        }
    }

    fn follow_inner(&mut self, prof: &mut crate::lag::Prof) -> bool {
        self.lag.tick();
        let chasing = self.chasing();
        let Some(cap) = self.wgc.as_mut() else { return false };
        cap.set_fast(crate::lag::all_out() || chasing);
        cap.set_buffers(if crate::lag::low_latency() { LOW_LATENCY_BUFFERS } else { 2 });
        cap.poll();
        prof.mark("poll");
        // 読み直し（scan）が先に取り出したフレームも見る。間のフレームを見ていなければ、変わった所は分からない扱い
        let Some(img) = cap.last() else { return false };
        if img.id == self.watched {
            return false;
        }
        let skipped = img.id != self.watched + 1;
        self.watched = img.id;
        self.saw_frame = true;
        let (taken, read) = cap.timing();
        self.lag.frame(img.time, taken, read);
        self.frame_time = img.time;
        let thumb = Thumb::of(img);
        prof.mark("thumb");
        // 前に見た絵から変わった割合（縮めた絵で。端の外の訳を運ぶかを決めるのにも使う: pipeline/edge.rs）
        let whole_diff = self.watch_thumb.as_ref().map(|p| p.diff(&thumb));
        if let Some(d) = whole_diff.filter(|d| *d >= STABLE_DIFF) {
            if std::env::var_os("KASANE_DEBUG").is_some() {
                eprintln!("  （窓の絵が動いた: {:.2}%）", d * 100.0);
            }
            self.changed_at = Some(Instant::now());
        } else if self.watch_thumb.is_none() {
            self.changed_at = Some(Instant::now());
        }
        let fine = shown_cells(&self.map, self.frame, img.origin, thumb.w as usize, thumb.h as usize);
        let now = Instant::now();
        self.calm.update_fine(&thumb, img.origin, now, &fine);
        // 字が少しずつ出ている行の先は、「.」が 1 つ増えただけでも変わったと数える
        self.typed_ends.follow(img, &mut self.map, &mut self.calm, self.scale, None);
        self.recent.push(img, img.taken(now), now);
        self.cells.add(&self.calm.changed, self.calm.cols, self.calm.rows, self.calm.origin);
        prof.mark("calm");
        let o = crate::panel::options();
        let mut motions = Vec::new();
        let cols = (thumb.w as usize).div_ceil(4);
        // 動きの地図（§26 A）は記録だけなので、開発用の記録（`judge`）が入のときだけ数える（字の多い画面では 1 フレーム
        // 7 ms かかっていた: docs/review-speed-quality-model-2026-11-12.md）
        if o.judge {
            if let Some(prev) = self.watch_thumb.as_ref().filter(|p| (p.w, p.h) == (thumb.w, thumb.h)) {
                let mask = text_cells(&self.map, self.frame, img.origin, thumb.w as usize, thumb.h as usize);
                motions = self.motion_map.add(&prev.px, &thumb.px, thumb.w as usize, thumb.h as usize, &mask);
            }
        }
        self.watch_thumb = Some(thumb);
        prof.mark("motion_map");
        // W1 の入力（窓全体を 320x192 に縮めた絵）は、要るときだけ、1 フレームに 1 回だけ作り、W1 の見立て（§26 B・
        // `w1_veto`）と、材料を貯める係（`w1_collect`）で分け合う。前は別々に縮めていて、1920x1200 で 1 回 10 ms
        // かかっていた。見立てに要るのは、開発用の記録が入のとき（毎フレーム）と、隠すのをやめるかを聞く訳を出している間
        let veto = o.w1_veto;
        let collect = o.w1_collect && !o.learn.excludes(&self.app);
        if o.judge || veto != crate::panel::W1Veto::Off {
            crate::k2::start();
        }
        let asking =
            veto != crate::panel::W1Veto::Off && self.map.placements.iter().any(|s| !s.note && !s.sample.is_empty());
        let watching = crate::k2::can_watch() && (o.judge || asking);
        let mut small = None;
        if watching || collect {
            let (iw, ih) = (img.w as usize, img.h as usize);
            if !self.shrinker.as_ref().is_some_and(|s| s.fits(iw, ih)) {
                self.shrinker = Some(crate::k2::watcher::Shrinker::new(iw, ih));
            }
            if let Some(s) = self.shrinker.as_mut() {
                small = Some((s.fit(), s.run(&img.bgra)));
            }
        }
        if let (true, Some((fit, px))) = (watching, &small) {
            self.w1.push_small(img.id, *fit, px.clone());
            // 開発用の記録: W1 に流して、動きの地図と並べて数える。NPU の 1 回（3 ms）が見張りに乗るので、4 フレームに
            // 1 回だけ（隠すのをやめるかを聞くときは、その回に流す: `W1Feed::calm`）
            self.w1_turn = self.w1_turn.wrapping_add(1);
            if o.judge && self.w1_turn % 4 == 0 {
                self.w1.tally(img.id, &motions, cols);
            }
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
                .chain(self.map.ocr.iter().flat_map(|b| b.lines.iter().chain(&b.guard).map(|r| abs_of(*r, frame))))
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
            self.read_stakes.clear();
            return false;
        }
        let mut stake_budget = Duration::from_millis(1);
        if o.stake_keep {
            for anchor in &mut self.read_stakes {
                if stake_budget.is_zero() {
                    break;
                }
                if anchor.lost || anchor.frame_id == img.id {
                    continue;
                }
                let started = Instant::now();
                let was_ready = anchor.ready(anchor.frame_id);
                anchor.follow(img);
                self.early |= anchor.lost;
                if !was_ready && anchor.ready(img.id) {
                    self.confirm_at = Some(Instant::now());
                }
                stake_budget = stake_budget.saturating_sub(started.elapsed());
            }
        }
        // 新しい絵を見た回（先読み: 動いていた字が、この絵で動いていなければ止まった）
        self.pass_frame = true;
        // W1 の材料（設定 `w1_collect`。チャットのアプリと貯めないアプリは除く）: 縮めたフレームを足し、見えている訳を
        // 「そのまま」にしておく（この回に動かした・隠した訳は、決めたときに書き換える）
        self.w1_labels.clear();
        if let (true, Some((fit, px))) = (collect, small) {
            self.w1data.push_small(fit, px);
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
        // 見えている範囲の端の外にかかった訳（pipeline/edge.rs）: この回に分かったこと（入れ物ごとのずれなど）で、
        // ずらさなかった訳を運ぶ・隠す
        let mut edges = edge::Seen::default();
        let had_edges = self.map.placements.iter().any(|s| s.edge.is_some());
        // 元の文字の箱の外に描いた訳（右へ伸ばした・下へ置いた）の下に、新しい字が出てきた
        let mut covering: Vec<usize> = Vec::new();
        // そのうち、前に誤って隠した所なので、隠さずに読み直しを待つ訳
        let mut noisy_cover: Vec<usize> = Vec::new();
        // 字が少しだけ変わって見えた訳（`HOLD_INK`）と、待っていたが元どおりに戻った訳
        let mut slight: Vec<usize> = Vec::new();
        // そのうち、W1 が「変わっていない・背景だけ」と見たので待つ訳（設定 `w1_veto`）
        let mut w1_calm: Vec<usize> = Vec::new();
        let (img_id, img_origin) = (img.id, img.origin);
        // 小さな動き（設定 `fine_motion`）: 近くでいちばん合うずれが見つかった訳と、そのずれ
        let fine = o.fine_motion;
        // 手前の物（pipeline/occlusion.rs）: 字の一部が隠れた訳と切り抜く所（全部隠れたら None）、物がどいた訳
        let mut occluded: Vec<(usize, Option<Rect>)> = Vec::new();
        let mut uncut: Vec<usize> = Vec::new();
        let mut refused: Vec<(usize, &'static str)> = Vec::new();
        // 全部隠れた形に見えた訳と、比べて字が同じだった訳の数（場面の切り替わりを物と見ないため。下の「場面」）
        let mut full: Vec<usize> = Vec::new();
        let mut same_lines = 0usize;
        // 全部隠れたまま長くたった訳は、ふだんの隠した訳に戻す（読み直しに任せる）
        for s in self.map.placements.iter_mut() {
            if s.covered && s.occluded_at.is_some_and(|t| t.elapsed() >= COVER_KEEP) {
                s.covered = false;
                s.occluded_at = None;
            }
            // 端の外へ出たまま長くたった訳も、運ぶのをやめる（隠していれば、ふだんの隠した訳: 読み直しに任せる）。見えて
            // いる所で字を確かめられる訳（1/4 以上が見えている: `compare`）は、端にかかったままでもやめない
            if s.edge.is_some_and(|t| t.elapsed() >= edge::EDGE_KEEP)
                && (s.paused || !edge::checkable(abs_of(clip(s.rel, s.region), frame), area_of(s, frame), img.bounds()))
            {
                s.edge = None;
            }
        }
        let mut near_moves: Vec<(usize, (i32, i32))> = Vec::new();
        // 速い道（下）: この回に見つけた入れ物ごとのずれ、ページと一緒に動いたと分かった訳（ずれと、自分で探して
        // 見つけたか）、目印で当たりを付けた結果（探し直しで同じことをしない）
        let mut frame_shifts: Vec<(Rect, (i32, i32))> = Vec::new();
        let mut pre_moves: Vec<(usize, (i32, i32), bool)> = Vec::new();
        let mut probed: Vec<(usize, Option<(i32, i32)>)> = Vec::new();
        let mut digit_frames = Vec::new();
        let mut edits = Vec::new();
        let mut asked_w2 = false;
        let mut settled_back: Vec<usize> = Vec::new();
        // 杭の段 2 の確かめ（`same_after_shift`）だけが通らなかった、近くに見つけたずれ（訳と、そのずれ）。字が描いたときと
        // 同じに見えた訳（待っていた訳を戻す: `shift_grace`）
        let mut refused_shift: Vec<(usize, (i32, i32))> = Vec::new();
        let mut steady: Vec<usize> = Vec::new();
        // 出している訳を先に、隠している訳（見直す間・手前の物に隠れた訳）をあとに見る: 先に見る訳でこの回のずれが
        // 分かれば、隠している訳（多くは見えている範囲の外へ出ていった）は、そのずれで確かめるだけで済む（速い道）
        let order: Vec<usize> = (0..self.map.placements.len())
            .filter(|&i| !self.map.placements[i].paused)
            .chain((0..self.map.placements.len()).filter(|&i| self.map.placements[i].paused))
            .collect();
        for (i, s) in order.into_iter().map(|i| (i, &self.map.placements[i])) {
            if (s.paused && !retrying(s) && !s.covered && s.edit.is_none()) || s.sample.is_empty() || !placement_touched(s, frame, dirty) {
                continue;
            }
            // 取り込んだ範囲のうち窓の絵の中にある所で、さらに入れ物の見えている所だけで比べる（端で切れた訳は、
            // 見えている所が描いたときと同じなら変わっていない。右へ伸ばした訳が窓の外へずれても比べられる）
            let Some(part) = inside(s.region, frame, img.bounds()) else { continue };
            // 比べるのは元の文字の箱と、和文を描いた所だけ。取り込んだ範囲は右の空きまで（窓の右端まで）あるので、
            // 全体を写すと小さな札 1 つに 1800 px 幅の写しを毎フレーム作っていた
            let used = clip(part, geom::union(edit::area(s), s.footprint));
            let part = if used.w > 0 && used.h > 0 { used } else { part };
            let view = relative(area_of(s, frame), frame);
            // 速い道（2026-12-11）: ページが動いた回は、全部の訳の字が変わって見え、字の多いページでは段落 1 つに
            // 数十 ms かかっていた（今の所で比べる・手前の物の判定・ずれ探し: docs/follow-cost-2026-12-11.md）。
            // この回にほかの訳で見つけたずれ（同じ入れ物）があれば、先にそのずれで、ページと一緒に動いたかを確かめる
            // （合えば、今の所との比べは要らない）。まだ無ければ、今の所で比べて字が変わって見えた訳を、目印の点で
            // 当たりを付けて探す（`probe`）。動いていれば、手前の物の判定・杭・小さな動きは要らない（どれも動いていない
            // 字のための物）。手前の物に隠れている訳は、いままでどおり（隠れた形かを見る）
            let quick = !s.note && !s.covered && s.cut.is_none() && s.occluded_at.is_none();
            let area = area_of(s, frame);
            let core = clip(s.rel, s.region);
            let stays = |d: (i32, i32)| !o.stake_keep || same_after_shift(s, img, frame, part, view, d);
            let known = frame_shifts.iter().rev().find(|(a, _)| *a == area).map(|&(_, d)| d);
            if let Some(d) = known.filter(|_| quick) {
                let sample = sub_image(&s.sample, s.region, core);
                if matches!(fit_at(img, abs_of(core, frame), &sample, area, d, (0, 0)), Some(Ok(()))) {
                    if stays(d) {
                        pre_moves.push((i, d, false));
                        changed.push(i);
                        continue;
                    }
                    refused_shift.push((i, d));
                }
            }
            let Some(px) = img.crop(abs_of(part, frame)) else { continue };
            let Some(c) = compare(s, &px, part, view) else { continue };
            if !c.text_changed() {
                steady.push(i);
            }
            // 端の外にかかった訳で、見えている所の字が今の所で描いたときと同じ: 動いていない（同じ範囲のほかの訳が動いても、
            // 入れ物のずれで運ばない: pipeline/edge.rs。窓の端で切れた、止まっている帯の字など）
            if s.edge.is_some() && !c.text_changed() {
                edges.done.push(s.id);
            }
            // この回のずれで見えている範囲の外へ出ていく訳（字が変わって見えた）: 手前の物の判定などは要らない
            // （ずれ探しも飛ばし、下の `leaving` で扱う）
            let at = abs_of(core, frame);
            if quick && c.text_changed() && known.is_some_and(|d| leaves_view(at, d, area, img.bounds())) {
                changed.push(i);
                continue;
            }
            if quick && known.is_none() && c.text_changed() && probed.len() < PROBES && probe::pays(core) {
                let sample = sub_image(&s.sample, s.region, core);
                let r = probe::probe_shift(img, abs_of(core, frame), &sample, area, true);
                probed.push((i, r));
                match r {
                    Some(d) if stays(d) => {
                        frame_shifts.push((area, d));
                        pre_moves.push((i, d, true));
                        changed.push(i);
                        continue;
                    }
                    Some(d) => refused_shift.push((i, d)),
                    None => {}
                }
            }
            if s.zero_digit_frame.is_some() && !c.text_changed() {
                digit_frames.push((i, None));
            }
            same_lines += usize::from(!c.text_changed());
            // 字が変わって見えたのが、手前の物に隠れた形なら、字は変わっていない（一部なら切り抜き、全部なら隠して覚える）
            let seen = if o.occlusion && !s.note && c.text_changed() {
                let lines = s.block.lines.len();
                occlusion::judge(s.rel, lines, s.footprint, s.region, &s.sample, &s.ink, &px, part, view)
                    .unwrap_or_else(|why| {
                        if !s.paused {
                            refused.push((i, why));
                        }
                        occlusion::Occlusion::None
                    })
            } else {
                occlusion::Occlusion::None
            };
            match seen {
                occlusion::Occlusion::Partial(r) => {
                    occluded.push((i, Some(r)));
                    continue;
                }
                occlusion::Occlusion::Full => {
                    full.push(i);
                    continue;
                }
                // 描いたときと同じに見える（物がどいた）: 切り抜きと覚えを外す。変わって見えたのに隠れた形でない
                // ときは、ページと一緒に動いたかもしれないので、ずらしたあとで見直す（下の 5.）
                occlusion::Occlusion::None => {
                    if !c.text_changed() && (s.cut.is_some() || s.occluded_at.is_some()) {
                        uncut.push(i);
                    }
                }
            }
            // Compare the shape before zero displacement, a calm W1 map or
            // a same-text redraw can accept this as the old reading.
            if self.ocr.is_some() && (!s.paused || s.edit.is_some()) {
                if s.edit.as_ref().is_some_and(|e| edit::unchanged(e, &px, part, view)) {
                    continue;
                }
                // A moved line can extend beyond the old paint footprint.
                let bounds = relative(img.bounds(), frame);
                if let Some(edit::Evidence { area: r, chroma }) = edit::detect(s, &img.bgra, bounds, view) {
                    if o.k2 && self.k2_text.is_some() && needs_zero_digit_read(s, c) {
                        let sample = sub_image(&s.sample, s.region, core);
                        let mask = if o.stake_keep { sub_mask(&s.ink, s.region, core) } else { Vec::new() };
                        if local_shift_masked(img, abs_of(core, frame), &sample, &mask, area) == Some((0, 0)) {
                            digit_frames.push((i, Some(img.id)));
                        }
                    }
                    edits.push((i, Some((r, sub_image(&px, part, r), chroma))));
                    continue;
                }
                if s.edit.is_some() {
                    edits.push((i, None));
                }
            }
            let kept = o.stake_keep && c.text_changed() && (edit::anchored(s, &px, part, view)
                || stake_confirms(s, &px, part, view, &mut stake_budget));
            if o.stake_keep && s.block.ocr && c.text_changed() && !kept && !stake_budget.is_zero() {
                if let Some(stakes) = &s.stakes {
                    let started = Instant::now();
                    let at = abs_of(s.rel, frame);
                    let area = area_of(s, frame);
                    let (dx, dy) = s.last_step;
                    let predicting = (dx, dy) != (0, 0) && dx.abs().max(dy.abs()) <= SHIFT_XY
                        && s.moved_at.is_some_and(|t| t.elapsed() < RETRY_FOR);
                    let next = Rect { x: at.x + dx, y: at.y + dy, ..at };
                    let predicted = predicting && stakes.confirms(&img.bgra, img.bounds(), next, area);
                    let d = if predicted { Some((dx, dy)) } else { stakes.movement(img, at, area) };
                    stake_budget = stake_budget.saturating_sub(started.elapsed());
                    if let Some(d) = d.filter(|&d| independent_match(&self.map, i, d)
                        || (predicted && self.map.pieces.iter().filter(|p| p.block.text == s.text).count() == 1
                            && self.map.placements.iter().filter(|p| p.text == s.text).count() == 1)) {
                        near_moves.push((i, d));
                        changed.push(i);
                        trace::record(&self.app, img.id, Stage::Motion, "stake_move_hint", s.id, "", Some(s.rel), String::new());
                        continue;
                    }
                }
            }
            // 小さな動き: 字が少しでも変わって見えたら、近くでいちばん合う所を探す。動いていない所がいちばん合えば、
            // 端数の位置で描き直されただけ（隠さない）。近くのずれがいちばん合えば、そこへずらす
            if !kept && fine && (c.text_changed() || c.ink > 0.0 || c.gained > 0.0) {
                let core = clip(s.rel, s.region);
                let sample = sub_image(&s.sample, s.region, core);
                let mask = if o.stake_keep { sub_mask(&s.ink, s.region, core) } else { Vec::new() };
                match local_shift_masked(img, abs_of(core, frame), &sample, &mask, area_of(s, frame)) {
                    Some((0, 0)) => {
                        if o.k2 && self.k2_text.is_some() && needs_zero_digit_read(s, c) {
                            digit_frames.push((i, Some(img.id)));
                        } else if self.ocr.is_some() && self.ocr_job.is_none() && !self.early
                            && s.zero_digit_frame.is_none() && edits.is_empty() && known.is_none() && !asked_w2
                        {
                            // W2 can only corroborate a local exchange of strokes. Use
                            // the normal 50 ms edit timer, fresh-read check and retry.
                            if let Some(answer) = w2::check(s, &img.bgra, relative(img.bounds(), frame), view) {
                                asked_w2 = true;
                                trace::record(&self.app, img.id, Stage::Motion, "w2", s.id, "", Some(s.rel),
                                    format!("us={} score={:?} local_edit={}", answer.elapsed.as_micros(),
                                        answer.score, u8::from(answer.edit.is_some())));
                                if let Some(edit::Evidence { area: r, chroma }) = answer.edit {
                                    edits.push((i, Some((r, sub_image(&px, part, r), chroma))));
                                    continue;
                                }
                            }
                        }
                        if s.held_at.is_some() {
                            settled_back.push(i);
                        }
                        if s.paused {
                            restored.push(i);
                        }
                        continue;
                    }
                    // 杭の段 2: ずらした先に元の字がそのままあるときだけずらす（半透明の字が消えた後も、地の模様の
                    // 動きがいちばん合うずれに選ばれ、消えた字の訳が地について流れていった。流れている間は「動かして
                    // いる途中」なので読めなくても消さず、6 秒残った: 試しの動画）
                    Some(d) if !o.stake_keep || same_after_shift(s, img, frame, part, view, d) => {
                        near_moves.push((i, d));
                        changed.push(i);
                        continue;
                    }
                    Some(d) => refused_shift.push((i, d)),
                    None => {}
                }
            }
            if !kept && c.text_changed() {
                if std::env::var_os("KASANE_DEBUG").is_some() {
                    eprintln!("    字が変わった {c:?}: {}", s.text.chars().take(30).collect::<String>());
                }
                if c.ink < HOLD_INK && c.gained < HOLD_GAIN {
                    slight.push(i);
                } else if veto != crate::panel::W1Veto::Off {
                    // 字が変わって見えたが、W1 が箱を落ち着いていると見た（半透明の吹き出しの下の地が動いた、など）:
                    // 隠さずに待ち、読み直しで確かめる（訳の下に新しい字が出た所は W1 が見落としやすいので、ここだけ）
                    let a = abs_of(s.rel, frame);
                    let r = Rect { x: a.x - img_origin.0, y: a.y - img_origin.1, ..a };
                    if self.w1.calm(img_id, r, veto == crate::panel::W1Veto::All) == Some(true) {
                        slight.push(i);
                        w1_calm.push(i);
                    }
                }
                changed.push(i);
                continue;
            }
            // 訳の下（元の文字の箱の外）に新しい字が見える。隠している訳は、まだ見えている間は戻さない（戻すと次の回に
            // また隠し、0.05〜0.1 秒おきに出たり消えたりした: 字の後ろを人影が通る試しの動画）。前に誤って隠した所
            // （`FalseAlarm`）では、隠さずに読み直しを待つ
            if !s.note && covers_new_text(s, &px, part) {
                if !s.paused {
                    if o.stake_keep && s.block.ocr && alarmed(&self.alarms, &s.text, s.rel)
                        && s.held_at.is_none_or(|t| t.elapsed() < ALARM_HOLD)
                    {
                        noisy_cover.push(i);
                    } else {
                        if s.held_at.is_some() {
                            settled_back.push(i);
                        }
                        covering.push(i);
                    }
                }
                continue;
            }
            if s.held_at.is_some() {
                settled_back.push(i);
            }
            if s.paused {
                restored.push(i);
            }
            if kept {
                trace::record(&self.app, img.id, Stage::Motion, "stake_keep", s.id, "", Some(s.rel), String::new());
            }
            if !s.note && s.drawn_at.elapsed() >= QUICK_EVERY
                && (kept || c.ground_changed() || (s.block.ocr && s.ink_light.changed(s.region, &px, part))) {
                self.ground_due.push(s.id);
            }
        }
        for i in steady {
            self.map.placements[i].shift_grace = None;
        }
        for (i, evidence) in edits {
            let s = &mut self.map.placements[i];
            let Some((area, pixels, chroma)) = evidence else {
                s.edit = None;
                continue;
            };
            if s.edit.is_none() {
                s.held_at = None;
                s.edit = Some(crate::map::PendingEdit {
                    frame: img.id, since: Instant::now(), area, pixels, chroma, verified: false, retried: false,
                });
                trace::record(&self.app, img.id, Stage::Motion, "local_edit", s.id, &s.text, Some(s.rel), String::new());
                self.early = true;
                self.confirm_at = Some(Instant::now());
            } else if let Some(e) = &mut s.edit {
                // A second, different raster while the first job is in flight.
                // Keep the original deadline, reject its now-stale answer.
                e.verified = false;
                e.frame = img.id;
                e.pixels = pixels;
                e.area = area;
                e.chroma = chroma;
            }
        }
        for (i, first) in digit_frames {
            self.map.placements[i].zero_digit_frame = first;
            if first.is_some_and(|id| !self.ocr_job.as_ref().is_some_and(|job| job.frame_id >= id)) {
                self.early = true;
                self.confirm_at = Some(Instant::now());
            }
        }
        let (app, fno) = (self.app.clone(), img.id);
        let mut back: Vec<(String, Rect, u64)> = Vec::new();
        for i in restored {
            let s = &mut self.map.placements[i];
            if self.feeder.send(Cmd::Pause { key: s.id, paused: false }) {
                // 手前の物がどいた（隠したのは誤りではない）
                let covered = std::mem::take(&mut s.covered);
                let detail = if covered { "uncovered" } else { "" };
                trace::record(&app, fno, Stage::Motion, "resume_same", s.id, &s.text, Some(s.rel), detail.into());
                s.paused = false;
                s.paused_at = None;
                if covered {
                    s.occluded_at = None;
                } else {
                    back.push((s.text.clone(), s.rel, s.id));
                }
            }
        }
        if o.stake_keep {
            for (text, rel, id) in back {
                remember_alarm(&mut self.alarms, &text, rel);
                trace::record(&app, fno, Stage::Motion, "false_alarm", id, &text, Some(rel), "resumed".into());
            }
        }
        for &i in &noisy_cover {
            let s = &mut self.map.placements[i];
            if s.held_at.is_none() {
                s.held_at = Some(Instant::now());
                trace::record(&app, fno, Stage::Motion, "hold", s.id, &s.text, Some(s.rel), "noisy_cover".into());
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
                s.ground_history = GroundHistory::default();
                s.paused = true;
                s.paused_at = Some(Instant::now());
            }
        }
        // 場面: 2 つ以上の訳が同時に全部隠れた形に見え、字が同じままの訳が 1 つも無ければ、場面が切り替わった（物が
        // 手前に来たのではない）。字が変わった訳として扱う（会話の試し: タイトルから会話への切り替わりで、タイトルの
        // 3 行を隠して覚え、そのうち会話の枠の中の 1 行が 40 秒残った。覚えている間、打ち出し中の行の待ちが早く
        // 切れて、打ち出し途中の訳が増えた）
        if full.len() >= 2 && same_lines == 0 {
            for &i in &full {
                refused.push((i, "scene"));
                changed.push(i);
            }
        } else {
            occluded.extend(full.iter().map(|&i| (i, None)));
        }
        for (i, why) in refused {
            let s = &self.map.placements[i];
            trace::record(&app, fno, Stage::Motion, "not_occluded", s.id, &s.text, Some(s.rel), why.into());
        }
        // 手前の物に隠れた訳: 一部なら、隠れた所だけ切り抜いて出し続ける（隠していたら戻す）。全部なら隠して覚えておく
        for (i, cut) in occluded {
            occlude(&self.feeder, &mut self.map.placements[i], cut, &app, fno);
        }
        for i in uncut {
            unocclude(&self.feeder, &mut self.map.placements[i], &app, fno);
        }
        prof.mark("compare");
        if changed.is_empty() {
            // 端の外の訳: 範囲が止まっていればそのまま、大きく変わったのに確かめられた訳が無ければ隠す
            if had_edges {
                let (feeder, places, moving) = (&self.feeder, &mut self.map.placements, &mut self.moved_now);
                let whole = whole_diff.unwrap_or(1.0);
                if edge::carry(feeder, places, moving, &edges, frame, img.bounds(), whole, self.frame_time, &app, fno) {
                    self.lag.hidden();
                }
            }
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
        // 杭の段 2: 見つけたずれの先に、元の字がそのままあるか（明るい地の上の薄い字は、画素ごとの差が小さくて探索が
        // 字を見ず、地の動き（カメラの揺れ）に合うずれを選んで、動いていない字の訳を流していった: 試しの動画）
        let stays = |i: usize, d: (i32, i32)| -> bool {
            if !o.stake_keep {
                return true;
            }
            let s = &self.map.placements[i];
            let Some(part) = inside(s.region, frame, img.bounds()) else { return false };
            let used = clip(part, geom::union(s.rel, s.footprint));
            let part = if used.w > 0 && used.h > 0 { used } else { part };
            same_after_shift(s, img, frame, part, relative(area_of(s, frame), frame), d)
        };
        // 見つからない訳を探し直すのに使ってよい時間（見張り 1 回）。使い切ったら、残りはほかの訳のずれだけ試す。数える
        // のは見つからなかった探索の時間だけ（見張りの始まりから数えていたときは、揺れるメニューでヒントの確かめなどに
        // 時間を使い切り、10 px 揺れただけですぐ見つかる項目まで探さずに隠していた）。1 回の探索も残りの時間で打ち切る
        let budget = crate::lag::pick(SEARCH_BUDGET, SEARCH_BUDGET_FAST);
        let mut lost = Duration::ZERO;
        let bounds = img.bounds();
        let mut shifts: Vec<Option<(i32, i32)>> = changed
            .iter()
            .map(|&i| {
                let s = &self.map.placements[i];
                let area = area_of(s, frame);
                // 速い道で、ページと一緒に動いたと分かった訳（自分で探して見つけたものは、全部探したのと同じに扱う）
                if let Some(&(_, d, searched)) = pre_moves.iter().find(|(j, _, _)| *j == i) {
                    full_scans.push(searched);
                    hint = Some(d);
                    frame_shifts.push((area, d));
                    return Some(d);
                }
                // 小さな動き: 近くでいちばん合うずれ（その訳の画素だけで決めたので、全部探したのと同じに扱う）
                if let Some(&(_, d)) = near_moves.iter().find(|(j, _)| *j == i) {
                    full_scans.push(true);
                    hint = Some(d);
                    frame_shifts.push((area, d));
                    return Some(d);
                }
                let core = clip(s.rel, s.region);
                let missed = misses.iter().find(|(a, _)| *a == area).map_or(0, |(_, n)| *n);
                let at = abs_of(core, frame);
                let sample = sub_image(&s.sample, s.region, core);
                // 他のラベルからのヒントが当たっただけでは、個体固有の候補と見なさない。
                // ヒントで見つからなかった時だけ、候補自身の全探索を行う。
                let hinted_at = hint.and_then(|h| find_shift(img, at, &sample, area, Some(h), false));
                let hinted = hinted_at.filter(|&d| stays(i, d));
                if let (Some(d), None) = (hinted_at, hinted) {
                    refused_shift.push((i, d));
                }
                // ほかの訳でずれが見つかっていれば（窓全体がそろって動いた分はヒントで見つかる）、近くだけを探す
                let far = hint.is_none();
                // 同じ入れ物のほかの訳と同じだけ動いたなら見えている範囲の外へ出ていく訳は、探さない（見えないから
                // 見つからない: 下の `leaving`。全部の候補を比べて 0.4〜2 秒かかっていた）
                let gone = hinted.is_none()
                    && frame_shifts.iter().any(|&(a, d)| a == area && leaves_view(at, d, area, bounds));
                let full = missed < FULL_SEARCHES && !gone && lost < budget;
                let started = Instant::now();
                let d = hinted.or_else(|| {
                    let found = full.then(|| {
                        // 目印で当たりを付けてから（速い道で付けていれば、その結果。小さな箱は付けない）、見つからなければ
                        // いままでの探し方で
                        let known = probed.iter().find(|(j, _)| *j == i).map(|&(_, r)| r);
                        let probe =
                            || probe::pays(at).then(|| probe::probe_shift(img, at, &sample, area, far)).flatten();
                        known
                            .unwrap_or_else(probe)
                            .or_else(|| {
                                let until = started + budget.saturating_sub(lost);
                                find_shift_until(img, at, &sample, area, None, true, far, Some(until))
                            })
                    })
                    .flatten();
                    let kept = found.filter(|&d| stays(i, d));
                    if let (Some(d), None) = (found, kept) {
                        refused_shift.push((i, d));
                    }
                    kept
                });
                if full && hinted.is_none() && d.is_none() {
                    lost += started.elapsed();
                }
                full_scans.push(full && hinted.is_none());
                match d {
                    Some(d) => {
                        hint = Some(d);
                        frame_shifts.push((area, d));
                    }
                    None if gone => {}
                    None => match misses.iter_mut().find(|(a, _)| *a == area) {
                        Some((_, n)) => *n += 1,
                        None => misses.push((area, 1)),
                    },
                }
                d
            })
            .collect();
        let areas: Vec<Rect> = changed.iter().map(|&i| area_of(&self.map.placements[i], frame)).collect();
        retry_with_found(&areas, &mut shifts, |k, d| {
            let s = &self.map.placements[changed[k]];
            let core = clip(s.rel, s.region);
            let sample = sub_image(&s.sample, s.region, core);
            let d = find_shift(img, abs_of(core, frame), &sample, areas[k], Some(d), false)?;
            let kept = stays(changed[k], d);
            if !kept {
                refused_shift.push((changed[k], d));
            }
            kept.then_some(d)
        });
        if std::env::var_os("KASANE_DEBUG").is_some() {
            for (&i, d) in changed.iter().zip(&shifts) {
                eprintln!("    ずれ {:?}: {}", d, self.map.placements[i].text.chars().take(30).collect::<String>());
            }
        }
        // 3. 入れ物（いまは見えている範囲: ページの表示域か窓）ごとの多数決で、ずらすか隠すかを決める
        edges.changed = areas.clone();
        // 見えている範囲の端から出ていく訳（ずれが見つからず、同じ範囲のほかの訳のずれでずらすと半分以上が範囲の外）は、
        // 見えないから見つからないだけなので、票に数えない（訳が 2 つのとき、1 つが端から出ていくと、残りの 1 つは
        // ずれが見つかっているのに 1 票で隠し、読み直すまで 0.3 秒ほど消えていた）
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
        // 手前の物に隠れていて、ずらした訳（ずらした先で見直す）
        let mut recheck: Vec<usize> = Vec::new();
        // 同じ範囲のほかの訳が、そろって動いた量
        let area_move = |k: usize| -> Option<(i32, i32)> {
            let ds: Vec<(i32, i32)> =
                (0..changed.len()).filter(|&j| j != k && areas[j] == areas[k]).filter_map(|j| moves[j]).collect();
            let first = *ds.first()?;
            ds.iter().all(|&e| near_shift(e, first)).then_some(first)
        };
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
            // 入れ物の見えている訳が全部変わったか（見えている範囲の端の外にかかった訳は数えない: 端から出ていく訳は
            // 一緒にずらし、外枠で切る。前は、外にかかったまま出している訳があると、そろって動いても入れ物ごとずらさなかった）
            let changed_shown = members
                .iter()
                .filter(|&&k| in_view(&self.map.placements[changed[k]], areas[k]))
                .count();
            if members.len() < 2
                || changed_shown != shown
                || voters.iter().any(|&k| !moves[k].is_some_and(|e| near_shift(e, d)))
            {
                continue;
            }
            let (dx, dy) = d;
            if !self.feeder.send(Cmd::ScrollContainer { id: c, dx, dy, at: self.frame_time }) {
                continue;
            }
            self.moved_now.push((Moving::Container(c), (dx as f32).hypot(dy as f32)));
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
            edges.moved.extend(members.iter().map(|&k| (areas[k], d)));
            for (i, s) in self.map.placements.iter_mut().enumerate().filter(|(_, s)| s.container == c) {
                self.w1_labels.push((s.id, crate::w1data::Label::Moved { dx, dy, support: voters.len() }));
                s.move_by(dx, dy);
                if s.cut.is_some() || s.occluded_at.is_some() {
                    recheck.push(i);
                }
                if moved_ground_changed(s, img, frame) { self.ground_due.push(s.id); }
                // 吹き出しの印は入れ物の外（吹き出しの層）にあるので、1 つずつずらす
                if s.note {
                    self.feeder.send(Cmd::Move { key: s.id, dx, dy, at: 0 });
                }
                // 手前の物に全部隠れている訳は戻さない（ずらした先で見直す: `recheck`）。端の外へ出て隠した訳は、
                // ずらした先で見えている所があれば戻す（下の `settle`）
                let retry = s.paused && !s.covered && s.edge.is_none()
                    && s.paused_at.is_some_and(|t| t.elapsed() < RETRY_FOR);
                if retry && self.feeder.send(Cmd::Pause { key: s.id, paused: false }) {
                    // 記録にも残す（前は残さず、記録からは隠したままに見えた）
                    trace::record(&app, fno, Stage::Motion, "resume_same", s.id, &s.text, Some(s.rel), "moved".into());
                    s.paused = false;
                    s.paused_at = None;
                }
                // 見えている範囲の端の外にかかったら、入れ物のずれで運ぶ訳にする（全部出たら隠す）
                edge::settle(&self.feeder, s, frame, bounds, &app, fno);
                edges.done.push(s.id);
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
                    self.moved_now.push((Moving::Key(s.id), (dx as f32).hypot(dy as f32)));
                    frame_moves.push((dx, dy));
                    event("ずらす", &s.text);
                    let detail =
                        format!("dx={dx} dy={dy} support={} independent={}", support((dx, dy)), independent[k]);
                    trace::record(&app, fno, Stage::Motion, "scroll_move", s.id, &s.text, Some(s.rel), detail);
                    self.w1_labels.push((s.id, crate::w1data::Label::Moved { dx, dy, support: support((dx, dy)) }));
                    moved = true;
                    s.move_by(dx, dy);
                    if moved_ground_changed(s, img, frame) { self.ground_due.push(s.id); }
                    if s.cut.is_some() || s.occluded_at.is_some() {
                        recheck.push(i);
                    }
                    // 隠していた訳（前の絵では動いた先が見えなかった）は、ずらして見せる
                    if s.paused && !s.covered && self.feeder.send(Cmd::Pause { key: s.id, paused: false }) {
                        s.paused = false;
                        s.paused_at = None;
                    }
                    edges.moved.push((areas[k], (dx, dy)));
                    edge::settle(&self.feeder, s, frame, bounds, &app, fno);
                    continue;
                }
            }
            // 端から出ていく訳（`leaving`: 半分以上が見えている範囲の外へ出て、自分の画素ではもう追えない。追跡としては
            // 出ていく訳のまま、票にも数えない）: 同じ範囲のほかの訳がそろって動いたなら、表示はそのずれで運び続け、
            // 見えている所は出したままにする（外の所はオーバーレイが入れ物の外枠で切る。全部出たら隠す: pipeline/edge.rs）。
            // 出している訳と、端の外へ出たので隠した訳だけ（ほかの理由で隠した訳は、運んでも出さない）
            if leaving[k] && !s.note && !s.covered && s.cut.is_none() && (!s.paused || s.edge.is_some()) {
                if let Some((dx, dy)) = area_move(k) {
                    if self.feeder.send(Cmd::Move { key: s.id, dx, dy, at: self.frame_time }) {
                        let code = if s.paused { "edge_carry" } else { "scroll_move" };
                        let detail = format!("dx={dx} dy={dy} leaving");
                        trace::record(&app, fno, Stage::Motion, code, s.id, &s.text, Some(s.rel), detail);
                        self.w1_labels.push((s.id, crate::w1data::Label::Leaving));
                        if !s.paused {
                            self.moved_now.push((Moving::Key(s.id), (dx as f32).hypot(dy as f32)));
                        }
                        edge::carry_by(s, dx, dy);
                        s.edge.get_or_insert_with(Instant::now);
                        edge::settle(&self.feeder, s, frame, bounds, &app, fno);
                        continue;
                    }
                }
            }
            // 端の外にかかった訳（`edge`）で、同じ範囲のほかの訳はそろって動いていない（止まった）: 運んできたずれの端数が
            // たまって 1〜2 px ずれた（見えている所が半分より少ないと、自分の画素では探せない: `fit_at`）。運んできた所の
            // 近くだけを、見えている所で確かめて直す（`edge::fit_near`。前は、止まってから見つからずに隠していた）
            if s.edge.is_some() && !s.paused && !s.note && s.cut.is_none() && shifts[k].is_none() && area_move(k).is_none() {
                let core = clip(s.rel, s.region);
                let sample = sub_image(&s.sample, s.region, core);
                if let Some((dx, dy)) = edge::fit_near(img, abs_of(core, frame), &sample, areas[k]) {
                    if self.feeder.send(Cmd::Move { key: s.id, dx, dy, at: self.frame_time }) {
                        let detail = format!("dx={dx} dy={dy} edge_near");
                        trace::record(&app, fno, Stage::Motion, "scroll_move", s.id, &s.text, Some(s.rel), detail);
                        self.moved_now.push((Moving::Key(s.id), (dx as f32).hypot(dy as f32)));
                        s.move_by(dx, dy);
                        edge::settle(&self.feeder, s, frame, bounds, &app, fno);
                        continue;
                    }
                }
            }
            // ずれが見つからなくても、同じ範囲のほかの訳がそろって動いたなら、その分ずらした所で、手前の物に隠れた
            // 形かを見る（ページが、止まっている見出しの帯の下へスクロールした: 帯にかかった行は、見えている所だけでは
            // ずれが見つからない）。隠れた形なら、ページと一緒にずらし、隠れた所を切り抜く（全部隠れたら隠して覚える）
            if o.occlusion && !s.note && shifts[k].is_none() && !leaving[k] {
                if let Some((dx, dy)) = area_move(k) {
                    if let Ok(seen @ (occlusion::Occlusion::Partial(_) | occlusion::Occlusion::Full)) =
                        occluded_after(s, (dx, dy), img, frame)
                    {
                        if self.feeder.send(Cmd::Move { key: s.id, dx, dy, at: self.frame_time }) {
                            self.lag.moved(self.frame_time);
                            self.moved_now.push((Moving::Key(s.id), (dx as f32).hypot(dy as f32)));
                            frame_moves.push((dx, dy));
                            trace::record(&app, fno, Stage::Motion, "scroll_move", s.id, &s.text, Some(s.rel),
                                format!("dx={dx} dy={dy} occluded"));
                            moved = true;
                            s.move_by(dx, dy);
                            let cut = match seen {
                                occlusion::Occlusion::Partial(r) => Some(r),
                                _ => None,
                            };
                            occlude(&self.feeder, &mut self.map.placements[i], cut, &app, fno);
                            continue;
                        }
                    }
                }
            }
            // 隠れた形だった訳が、この 1 枚だけ形が崩れた（物の縁が字にかかり始めた・終わった）: すぐには外さない
            // （全部隠れて隠している訳も、すぐには覚えをやめない）
            if s.occluded_at.is_some_and(|t| t.elapsed() < OCCLUSION_GRACE) {
                continue;
            }
            if s.cut.is_some() || s.occluded_at.is_some() {
                unocclude(&self.feeder, &mut self.map.placements[i], &app, fno);
            }
            let s = &mut self.map.placements[i];
            if s.paused {
                s.edge = None;
                continue; // 見直しても動いた先が分からない: 隠したまま（読み直しで確かめる）
            }
            // 少しだけ変わって見えた: すぐ隠さずに、読み直しで確かめるまで待つ（`HOLD_FOR`）。前に誤って隠した所
            // （`FalseAlarm`）なら、大きく変わって見えても待つ（`ALARM_HOLD`）
            let noisy = o.stake_keep && s.block.ocr && alarmed(&self.alarms, &s.text, s.rel)
                && s.held_at.is_none_or(|t| t.elapsed() < ALARM_HOLD);
            if noisy || (slight.contains(&i) && s.held_at.is_none_or(|t| t.elapsed() < HOLD_FOR)) {
                self.w1_labels.push((s.id, crate::w1data::Label::Held));
                if s.held_at.is_none() {
                    s.held_at = Some(Instant::now());
                    let why = if noisy { "noisy" } else if w1_calm.contains(&i) { "w1" } else { "" };
                    trace::record(&app, fno, Stage::Motion, "hold", s.id, &s.text, Some(s.rel), why.into());
                }
                continue;
            }
            // 杭の段 2: 動いている訳で、近くに見つけたずれが確かめ（`same_after_shift`）だけ通らなかった。隠さずに
            // その場で次の絵を待つ（揺れるメニューで 1〜2 px ずつ動く項目が端数の位置で 1〜4 フレーム通らず、隠しては
            // 戻していた: 標準 + stake_keep で 28 秒に 146 回）。`GRACE_FOR` を過ぎてもまだ通らなければ、下で隠す
            let refused = refused_shift.iter().filter(|(j, _)| *j == i).map(|&(_, d)| d);
            if shifts[k].is_none() {
                if let Some((dx, dy)) = grace_shift(o.stake_keep, leaving[k], s.moved_at, s.shift_grace, refused) {
                    s.shift_grace.get_or_insert_with(Instant::now);
                    self.w1_labels.push((s.id, crate::w1data::Label::Held));
                    trace::record(&app, fno, Stage::Motion, "shift_grace", s.id, &s.text, Some(s.rel),
                        format!("dx={dx} dy={dy}"));
                    continue;
                }
            }
            s.held_at = None;
            // 隠す訳は、端の外の訳として運ぶのもやめる（入れ物のずれが分からない: 前どおり `leaving`）
            s.edge = None;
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
                s.ground_history = GroundHistory::default();
                s.paused = true;
                s.paused_at = Some(Instant::now());
                paused = true;
            }
        }
        // 手前の物に隠れていて、ずらした訳: ずらした先で、まだ隠れているかを見る（帯から出てきた・まだ帯の下）。
        // 全部隠れていた訳が隠れた形でなくなったら、ずらした先で描いたときと同じに見えるときだけ戻す（違えば、
        // 隠したまま読み直しで確かめる）
        for i in recheck {
            let seen = occluded_after(&self.map.placements[i], (0, 0), img, frame);
            let s = &mut self.map.placements[i];
            match seen {
                Ok(occlusion::Occlusion::Partial(r)) => occlude(&self.feeder, s, Some(r), &app, fno),
                Ok(occlusion::Occlusion::Full) => occlude(&self.feeder, s, None, &app, fno),
                _ => {
                    let same = s.paused
                        && inside(s.region, frame, img.bounds())
                            .and_then(|part| img.crop(abs_of(part, frame)).map(|px| (part, px)))
                            .and_then(|(part, px)| compare(s, &px, part, relative(area_of(s, frame), frame)))
                            .is_some_and(|c| !c.text_changed());
                    unocclude(&self.feeder, s, &app, fno);
                    if same && self.feeder.send(Cmd::Pause { key: s.id, paused: false }) {
                        trace::record(&app, fno, Stage::Motion, "resume_same", s.id, &s.text, Some(s.rel), "uncovered".into());
                        s.paused = false;
                        s.paused_at = None;
                    }
                }
            }
        }
        // 端の外の訳のうち、この回にずらしていない訳を、入れ物のずれで運ぶ（ずれが分からなければ隠す）
        if had_edges {
            edges.done.extend(changed.iter().map(|&i| self.map.placements[i].id));
            let (feeder, places, moving) = (&self.feeder, &mut self.map.placements, &mut self.moved_now);
            let whole = whole_diff.unwrap_or(1.0);
            if edge::carry(feeder, places, moving, &edges, frame, bounds, whole, self.frame_time, &app, fno) {
                self.lag.hidden();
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
        let reads_uia = self.uia_reads();
        self.sync_read_note(reads_uia);
        self.update_guard(frame, reads_uia);
        let prefetch = crate::panel::options().prefetch;
        // UIA は別のスレッドで読む: 届いていれば続きを進め、届いていなければ頼んで、届いたら（見張りの回に）続ける。
        // 何も読めない遅い窓は、空の結果が古くなるまで休ませて、その結果ですぐ進める
        let key = (crate::picker::title(self.t), frame.w, frame.h);
        if self.uia_rest.as_ref().is_some_and(|(until, k)| Instant::now() >= *until || *k != key) {
            self.uia_rest = None;
        }
        // UIA で文字を読まない（設定 `uia`: `read_plan`）か、何も読めない遅い窓で休ませている: 空の結果ですぐ進める
        // （OCR だけで読む。入力欄は `guard` の覚えで守る）
        let real_scan = reads_uia && self.uia_rest.is_none();
        let scanned = if !real_scan {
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
                    self.uia.request(self.t, frame, prefetch, self.source);
                    return true;
                }
            }
        };
        let (mut blocks, documents, covered, scan_masked, ahead) = match scanned {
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
        if self.frame != frame {
            self.read_stakes.clear();
        }
        self.frame = frame;
        self.scale = geom::scale(self.t);
        if let Some(cap) = self.wgc.as_mut() {
            cap.latest(); // 背景も OCR も、この回の新しい絵を使う
        }
        // 動きの段を先に通す: この回の絵で動いた訳をずらしてから、読んだ物と突き合わせる（先に突き合わせると、
        // 読み直しで見つかった行だけが動き、端で切れて読めなかった行が取り残されて隠れる）
        self.watch();
        // 入力欄とパスワード欄: 文字を読む UIA が読んだ回はその答え（覚えにも入れる）、ほかは覚え（設定 `protect_inputs`）
        let masked = if real_scan {
            let focus = Self::focus_key(self.t);
            self.guard.answer_from_scan(Instant::now(), frame, focus, &scan_masked);
            scan_masked
        } else if crate::panel::protect_inputs() || reads_uia {
            self.guard.rects(frame)
        } else {
            Vec::new()
        };
        let inputs: Vec<Rect> = masked.iter().map(|(r, _)| *r).collect();
        self.sr_password = masked.iter().filter(|(_, kind)| *kind == "password").map(|(r, _)| *r).collect();
        prof.mark("before_ocr");
        // 失敗・時間切れ・サイズ変更のあとも、未確認の画像を読み取りに渡さない（問い合わせが答えない窓は除く:
        // `mask_settled`）。先に来た OCR の結果も、新しいマスクを確認してから取り込む。
        let reads = self.map.ocr_reads;
        if self.mask_settled(frame) {
            self.read_ocr(&blocks, &documents, &covered, &inputs);
            self.read_subs(&blocks, &documents, &covered);
        }
        // 同じ OCR 結果を再利用する回にも、確認済みの現在位置で地図と障害物を組み直す。
        let fno = self.frame_no();
        for anchor in self.read_stakes.iter().filter(|a| a.moved && !a.lost && a.frame_id == fno) {
            if let Some(b) = self.map.ocr.iter_mut().find(|b| b.text == anchor.text) {
                let old = abs_of(b.bounds(), frame);
                b.move_lines(anchor.at.x - old.x, anchor.at.y - old.y);
            }
        }
        prof.mark("read_ocr");
        // 動きの段が訳をずらしてからまだ OCR で読み直していなければ、前の OCR の位置は当てにならないので使わない
        // （絵が変わっただけなら使う: 欠片の番号を保つ。描く前に、辺りが読んだときから変わっていないかを見る）
        // UIA で読めた文字の矩形（画面の座標）。OCR で読んだあとに UIA で読めるようになった所は、UIA の方を使う
        // （ブラウザは最初の読み取りで UIA の文書がまだ無く、OCR が段落を読むことがある。OCR は絵が変わるまで読み
        // 直さないので、OCR で読んだときに外すだけだと、同じ段落を両方で訳して 2 つ重ねて描いていた: Edge）
        let uia_lines: Vec<Rect> =
            blocks.iter().flat_map(|b| b.lines.iter().copied()).chain(covered.iter().copied()).collect();
        // サブの言語の読み: メインの言語の OCR が同じ所を読み違えた段落と替える
        let places = if self.ocr_stale { Vec::new() } else { self.sub_places() };
        if !self.clear_misreads(&places) {
            return false;
        }
        blocks.extend(self.map.ocr.iter()
            .filter(|b| !self.ocr_stale || self.read_stakes.iter().any(|a| a.text == b.text && a.ready(fno)))
            .filter(|b| places.is_empty() || !Self::over_subs(b, &places))
            .chain(self.sub_blocks().filter(|_| !places.is_empty()))
            .map(|b| shift(b, frame.x, frame.y))
            .filter(|b| !under_uia(&b.lines, &inputs) && !under_uia(&b.lines, &uia_lines)));
        // 数を確かめられなかった語（`guard`）も、ほかの文字と同じに避ける（消さない・訳を重ねない）
        self.obstacles = Arc::new(
            covered
                .iter()
                .copied()
                .chain(blocks.iter().flat_map(|b| b.lines.iter().chain(&b.guard).copied()))
                .collect(),
        );
        // Do this before assigning pieces: the first OCR row can already account for the
        // painted paragraph in the one-to-one match below. Keep the raw rows as obstacles.
        blocks.retain(|b| !self.painted_wrap_tail(b));
        if self.picks.is_some() {
            self.keep_picked(&mut blocks, frame);
        }
        english_digits(&mut blocks, self.source, self.subs()); // UIA で読んだ文
        // 欠片に番号を付ける（前の回と同じ物は同じ番号）。消えた欠片の待ち印は片付ける
        let (bars, containers) = self.map.read(blocks, frame, self.scale);
        prof.mark("map_read");
        // OCR で読み直した回: OCR の欠片の、続けて読めた回数を数える（はじめての物は、辺りが止まっていたかも）。
        // まだ出きったと分からない物は、読んでから（と SETTLE のあいだ）辺りが変わっていなければ出きっていた。
        // どちらも窓全体の「止まった」は使わない（繰り返すアニメーションの同じ所どうしを比べて取り違えることがある）
        // 字が少しずつ出ている文は、語の間より長く（`hold`）止まっているのを待つ
        let (scale, now) = (self.scale, Instant::now());
        let (calm, read) = (&self.calm, self.ocr_at.unwrap_or(now));
        // 続けて読めた 2 回の間は、絵の時刻で数える（OCR を始めた時刻で数えると、絵が遅れた分だけ長く見える）
        let seen = self.ocr_seen.unwrap_or(read);
        self.map.count_reads(seen, similar, |p, hold| calm.still(calm_box(&p.block, scale), settle().max(hold)));
        // 読んだ絵のあとに、行の先に増えた字も見る（もう次の絵は来ないかもしれない）
        if let Some(img) = self.wgc.as_ref().and_then(|c| c.last()) {
            let px = &self.ocr_spare;
            let read = self.ocr_area.filter(|a| !px.is_empty() && px.len() == (a.w * a.h * 4) as usize).map(|a| (&px[..], a));
            self.typed_ends.follow(img, &mut self.map, &mut self.calm, scale, read);
        }
        let calm = &self.calm;
        if let Some(since) = self.ocr_calm_since() {
            self.map.calm_ocr(|p, hold| {
                now.checked_sub(hold).is_some_and(|t| calm.still_since(calm_box(&p.block, scale), since.min(t)))
            });
        }
        // その文が出きったと分かる時刻に、読み直しを待たずに確かめる（読んだあとに変わった所は、次の読みで決まる）。この回で
        // 読み終えたときに、読み直せば分かる時刻をもう過ぎていれば、すぐ読む
        let changed = |p: &crate::map::Piece| calm.last_change(calm_box(&p.block, scale)).filter(|t| *t <= read);
        let due = self.map.typed_due(now, self.recent.seen(now), changed);
        let late = (self.map.ocr_reads != reads && self.typed_reread()).then_some(now);
        if let Some(due) = late.or(due.map(|t| t.max(read + confirm()))) {
            self.confirm_at = Some(self.confirm_at.map_or(due, |t| t.min(due)));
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
        // 組み直している訳（描き手が新しい絵を描いている）は、描けるまでそのまま出しておく（突き合わせない）
        let mut matched: Vec<bool> =
            self.map.placements.iter().map(|s| self.tickets.iter().any(|t| t.retires() == Some(s.id))).collect();
        let mut fresh = Vec::new();
        let mut retypeset = Vec::new();
        let stake_keep = crate::panel::stake_keep();
        let mut stake_budget = Duration::from_millis(1);
        let fno = self.frame_no();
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
                let scale = self.scale;
                let s = &mut self.map.placements[i];
                let delta = s.block.raster_delta(b);
                let back = stake_keep && b.ocr && (s.raster_scale - scale).abs() <= 0.001
                    && !s.block.raster_kind_changed(b) && reshape_back(&self.reshaped, &s.text, rel);
                if back {
                    // 少し前に描いた形へ戻るだけ: いまの絵のまま続ける（行き来している間は組み直さない）
                    s.misses = 0;
                    s.resize_seen = None;
                    s.block.relocate_to(b);
                    s.piece = *key;
                    if self.misreads.insert(s.id.rotate_left(29) ^ 0x5e5a_b4c3) {
                        trace::record(&self.app, fno, Stage::Present, "reshape_back", s.id, &s.text, Some(rel), delta);
                    }
                } else if s.confirm_retypeset(b, scale) {
                    retypeset.push((s.id, *key, b.clone(), s.ja.clone(), delta));
                } else {
                    // 形が変わって見えたのは、まだ 1 回: いまの絵のまま続ける（次の読みも同じ形なら組み直す）
                    s.misses = 0;
                    s.block.relocate_to(b);
                    s.piece = *key;
                }
                continue;
            }
            if let Some(i) = (0..self.map.placements.len()).find(|&i| {
                !matched[i]
                    && same(&self.map.placements[i])
                    && near(self.map.placements[i].rel, rel, tol)
                    && !self.map.placements[i].needs_retypeset(b, self.scale)
            }) {
                matched[i] = true;
                let read_at = self.ocr_at.filter(|_| b.ocr && !self.ocr_stale);
                let s = &mut self.map.placements[i];
                s.misses = 0;
                s.read_again(read_at);
                s.block.relocate_to(b);
                s.piece = *key;
                s.resize_seen = None;
                // 同じ文で、確かな語（2 人の読みが合った語）が増えた: 覚えておく（あとの違う読みと比べる）
                if b.sure_words() > s.block.sure_words() {
                    s.block.words = b.words.clone();
                }
                continue;
            }
            // 手前の物に一部が隠れた訳（`cut`）の、見えている所だけを読んだ切れ端は、新しい文にしない（訳はそのまま）
            if b.ocr {
                if let Some(i) = (0..self.map.placements.len()).find(|&i| {
                    let s = &self.map.placements[i];
                    s.cut.is_some() && occlusion::mostly_inside(rel, s.rel) && occlusion::fragment_of(&b.text, &s.text)
                }) {
                    matched[i] = true;
                    let s = &mut self.map.placements[i];
                    s.misses = 0;
                    s.unread = 0;
                    if self.misreads.insert(s.id.rotate_left(7) ^ trace::fingerprint(&b.text)) {
                        trace::record(&self.app, fno, Stage::Fuse, "occluded_part", s.id, &b.text, Some(rel), String::new());
                    }
                    continue;
                }
                // 見えている範囲の端の外にかかった訳（`edge`）の、見えている所だけを読んだ切れ端も、新しい文にしない（訳は
                // そのまま。横の端で切れた段落は、行ごとに頭か終わりが欠けて読める: pipeline/edge.rs）
                if let Some(i) = (0..self.map.placements.len()).find(|&i| {
                    let s = &self.map.placements[i];
                    s.edge.is_some() && !s.paused && occlusion::mostly_inside(rel, s.rel) && edge::fragment_of(&b.text, &s.text)
                }) {
                    matched[i] = true;
                    let s = &mut self.map.placements[i];
                    s.misses = 0;
                    s.unread = 0;
                    if self.misreads.insert(s.id.rotate_left(13) ^ trace::fingerprint(&b.text)) {
                        trace::record(&self.app, fno, Stage::Fuse, "edge_part", s.id, &b.text, Some(rel), String::new());
                    }
                    continue;
                }
            }
            // 画素が変わっていない字の読みは変えない（設計 wave3 §1.1）: ほぼ同じ場所に出している OCR の訳の、元の字の箱の
            // 画素が描いたときと同じなら、違う読みが来ても文を差し替えない（窓全体を読み直すたびに、止まった字の読みが少し
            // 変わる: 止まった設定の画面で「Apply」→「ADDIY」）。差し替えるのは、確かな語が増えたときと、落としていた語が
            // 読めたときだけ。読みの違いが似た文（下の「読み違い」）でも、ここで決める
            let twice = self.map.units.get(key).is_some_and(|u| u.reads >= 2);
            let english = self.source.english();
            let filled = |s: &Placement| {
                let known = |w: &str| {
                    english && w.bytes().all(|c| c.is_ascii_alphabetic()) && crate::spell::known(w) == Some(true)
                };
                fills_gap(&s.text, &b.text, twice, &known)
            };
            if b.ocr {
                if let Some(i) = reread_of(&self.map.placements, &matched, b, frame, stake_keep) {
                    let s = &self.map.placements[i];
                    let view = relative(area_of(s, frame), frame);
                    let mut seen_change = String::new();
                    let same_px = !s.sample.is_empty()
                        && self.grab_part(s.region).is_some_and(|(px, part)| {
                            let c = compare(s, &px, part, view);
                            if let Some(c) = c {
                                seen_change = format!("ink={:.2} gained={:.2} by_ink={}", c.ink, c.gained, c.by_ink);
                            }
                            let same = c.is_some_and(|c| !c.text_changed());
                            // A single changed digit can fall below the whole-line threshold.
                            if same && stake_keep && s.stakes.is_some() && !stake_budget.is_zero()
                                && s.text.bytes().filter(u8::is_ascii_digit).ne(b.text.bytes().filter(u8::is_ascii_digit))
                            {
                                return stake_confirms(s, &px, part, view, &mut stake_budget);
                            }
                            same
                        });
                    let repeated = self.map.repeated_ocr(&b.text, rel);
                    if !edit::verified(s) && keeps_shown(s, b, same_px, filled(s), repeated) {
                        matched[i] = true;
                        let s = &mut self.map.placements[i];
                        s.misses = 0;
                        s.piece = *key;
                        // 同じゆれは 1 回だけ残す
                        let seen = s.id.rotate_left(17) ^ trace::fingerprint(&b.text);
                        if self.misreads.insert(seen) {
                            let s = &self.map.placements[i];
                            let detail = format!(
                                "shown_fp={:016x} sure={} shown_sure={} {seen_change}",
                                trace::fingerprint(&s.text),
                                b.sure_words(),
                                s.block.sure_words()
                            );
                            self.record(Stage::Fuse, "read_kept", s.id, &b.text, Some(rel), detail);
                        }
                        continue;
                    }
                }
            }
            // OCR の読み違い（Settinqs / Settings、点の数）: ほぼ同じ場所に似た文の訳が出ていればそれを使い続ける
            // （確かな語が増えた読みは、差し替える）。杭の段 2（`stake_keep`）: 似た読みが出している読みより短いか同じ
            // 長さなら、箱の幅が変わっても（端の字を落とした読み）出している訳を使い続ける。前は「Twitter」と「witter」を
            // 回ごとに交互に読み、組み直しが要るとみなして、互いに描き直していた（Blackwake のメニュー、60 秒で 24 回ずつ）
            let letters = |t: &str| t.chars().filter(|c| c.is_alphanumeric()).count();
            if let Some(i) = (0..self.map.placements.len()).find(|&i| {
                let s = &self.map.placements[i];
                let base = !matched[i] && b.ocr && s.block.ocr && s.role == b.role && similar(&s.text, &b.text);
                let usual = iou(s.rel, rel) >= 0.6
                    && !surer(&s.block, b, filled(s))
                    && !s.needs_retypeset(b, self.scale);
                !edit::verified(s) && base && (usual || (stake_keep && iou(s.rel, rel) >= 0.5 && letters(&b.text) <= letters(&s.text)))
            }) {
                matched[i] = true;
                self.map.placements[i].misses = 0;
                self.map.placements[i].unread = 0;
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
                // A noisy read can duplicate a whole menu at a common
                // offset. Don't move the only copy onto bare background
                // if K2 sees it only here and its stroke edges still match.
                let s = &self.map.placements[i];
                if stake_keep && unique && b.ocr && s.block.ocr && !self.ocr_stale
                    && self.k2_text.as_ref().is_some_and(|lines| {
                        k2_line_at(lines, abs_of(s.rel, frame), 1) && !k2_line_at(lines, abs_of(rel, frame), 1)
                    })
                    && self.grab_part(s.rel).is_some_and(|(px, part)| {
                        edit::anchored(s, &px, part, relative(area_of(s, frame), frame))
                    })
                {
                    trace::record(&self.app, fno, Stage::Fuse, "read_kept", s.id, &s.text, Some(s.rel), "stationary".into());
                    let s = &mut self.map.placements[i];
                    s.misses = 0;
                    s.unread = 0;
                    s.piece = *key;
                    continue;
                }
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
                s.unread = 0;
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
        self.retyping = retypeset.iter().map(|(id, _, _, _, _)| *id).collect();
        for (i, mut s) in std::mem::take(&mut self.map.placements).into_iter().enumerate() {
            // 組み直す訳は、新しい絵が描けるまで出しておく（描き手が描けたら片付ける。描き直しの頼みは、もうしない）
            if self.retyping.contains(&s.id) || self.tickets.iter().any(|t| t.retires() == Some(s.id)) {
                s.seen = true;
                s.misses = 0;
                kept.push(s);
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
            if !matched[i]
                && ((s.block.ocr && self.ocr_stale)
                    || still_there(&s, unchanged(&s, self) && k2_sees(&s, self), &self.map.pieces))
            {
                kept.push(s);
                continue;
            }
            // 見えている範囲の端の外にかかった訳（pipeline/edge.rs）: 全部か一部が外にあって読めない。入れ物のずれで運んで
            // いる間は消さない（`EDGE_KEEP` まで。運べなくなったら、見張りが `edge` をやめる）
            if !matched[i] && s.edge.is_some_and(|t| t.elapsed() < edge::EDGE_KEEP) {
                if self.misreads.insert(s.id.rotate_left(17) ^ 0xed6e_0de0) {
                    self.record(Stage::Fuse, "edge_kept", s.id, &s.text, Some(s.rel), String::new());
                }
                kept.push(s);
                continue;
            }
            // 手前の物に隠れている訳（pipeline/occlusion.rs）: 隠れている間は、読めなくても消さない（`COVER_KEEP` まで）
            if !matched[i] && s.occluded_at.is_some_and(|t| t.elapsed() < COVER_KEEP) {
                if self.misreads.insert(s.id.rotate_left(11) ^ 0x0cc1_0de0) {
                    self.record(Stage::Fuse, "occluded_kept", s.id, &s.text, Some(s.rel), String::new());
                }
                kept.push(s);
                continue;
            }
            // 杭の段 2（`stake_keep`）: 読めなかっただけで、字が消えた・替わった証拠が無ければ消さない。K2 がこの回も
            // 元の文字の箱に字の行を見ていて、同じ所に別の文も読めなかったら、読み落としに数えずに残す（`UNREAD_KEEP`
            // 回まで）。動く背景の上の半透明の字は、OCR が一時的に読めず、画素の比べ方でも「変わった」になり、2 回で
            // 消していた。消した訳の 31〜41% は、3 秒以内に同じ文で出し直していた（2026-11-27 の録画: Blackwake・
            // VALORANT・Riot Client。tools/flicker-report.py）
            // 見張りが字が変わって見えたので待っている訳（`held_at`）は、読めなければ字が無い（画素と OCR の両方がそう言う）
            if !matched[i] && stake_keep && s.block.ocr && s.unread < UNREAD_KEEP && s.held_at.is_none() {
                let core = abs_of(s.rel, frame);
                let k2_line = self.k2_text.as_deref().is_some_and(|t| k2_line_at(t, core, s.block.lines.len()));
                let other_here = fresh.iter().any(|(_, b)| {
                    let c = clip(relative(b.bounds(), frame), s.rel);
                    c.w > 0 && c.h > 0 && c.w * c.h * 4 >= s.rel.w * s.rel.h
                });
                // 見張りが隠している訳は、残しても画面には出ない: K2 が見ていなくても残し、また読めたらその場で戻す
                // （消すと、読めた回に訳し直して置き直し、段落の切れ端ごとに重なって出ていた）
                if (k2_line || s.paused) && !other_here {
                    s.unread += 1;
                    let why = if k2_line { "k2" } else { "hidden" };
                    let detail = format!("unread={} {why}", s.unread);
                    self.record(Stage::Fuse, "unread_kept", s.id, &s.text, Some(s.rel), detail);
                    kept.push(s);
                    continue;
                }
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
                    self.gone_recent.retain(|g| g.2.elapsed() < GONE_AGAIN);
                    self.gone_recent.push((s.text.clone(), s.rel, Instant::now()));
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
        for (id, key, b, ja, delta) in retypeset {
            // The translation is scene-local here; only the glyphs/background are regenerated.
            // 前の訳は、新しい訳が描けたときに片付ける（描けなければ、ここで片付ける: 前と同じ）
            if !self.show_as(key, &b, &ja, Some((id, delta.clone()))) {
                self.retire(id, key, &b, &delta);
            }
        }
        self.retyping.clear();
        if self.misreads.len() > 4096 {
            self.misreads.clear();
        }

        self.refresh_glossary();
        let mut misses: Vec<UiaBlock> = Vec::new();
        let todo: Vec<(PieceId, UiaBlock)> =
            self.map.fresh.iter().filter(|(k, _)| !self.map.gave_up(*k)).cloned().collect();
        for (key, b) in todo {
            match self.remembered(b.role, &b.text) {
                // ブロックの辺りが動いている間は描かない（止まってから描く。show の中で見る）
                Some(ja) => self.show(key, &b, &ja),
                // 出きったか確かめているあいだに、下訳だけが届いていた
                None if self.finished_ja(key).is_some() => {
                    let ja = self.finished_ja(key).unwrap_or_default();
                    self.show(key, &b, &ja);
                }
                None => match self.holds_back(key, &b, fno) {
                    Some(why) => {
                        let reads = self.map.units.get(&key).map_or(0, |u| u.reads);
                        self.miss(key, why, &b, format!("reads={reads}"));
                    }
                    None if !misses.iter().any(|m| m.role == b.role && m.text == b.text) => misses.push(b),
                    None => {}
                },
            }
        }
        // 文書の見えている所のすぐ下の段落を、一緒に先に訳しておく（スクロールしたらすぐ描ける。翻訳メモリに
        // 無い物だけ、1 回に 8 つ・8000 字まで）
        let visible = misses.len();
        if let Ok(tm) = self.tm.lock() {
            let min = crate::tm::rank(self.translator.engine());
            let app = memory_app(&self.app, self.source);
            let mut chars = 0;
            for b in ahead.into_iter().filter(|_| self.picks.is_none()) {
                let n = b.text.chars().count();
                if misses.len() - visible >= MAX_PREFETCH_BLOCKS || chars + n > MAX_PREFETCH_CHARS {
                    break;
                }
                let known = tm.get(&app, b.role, &b.text, min).is_some();
                if !known && !misses.iter().any(|m| m.role == b.role && m.text == b.text) {
                    chars += n;
                    misses.push(b);
                }
            }
        }
        let backing_off = self.backoff_until.is_some_and(|t| Instant::now() < t);
        let mut visible = visible;
        // 低遅延: 下訳を出したまま確定の訳が届いていない文（確定の訳の依頼が失敗した）は、出ている限り頼み直す。出して
        // いる文は「新しく読めた文」に入らないので、ここで足す
        // （低遅延を切ったあとも、出ている下訳は確定の訳に替える）
        if !self.drafts.is_empty() {
            let (placements, tickets, inflight) = (&self.map.placements, &self.tickets, &self.inflight);
            self.drafts.retain(|(r, t)| {
                placements.iter().any(|s| s.role == *r && s.text == *t)
                    || tickets.iter().any(|k| k.role == *r && k.text == *t)
                    || inflight.iter().any(|f| f.ids.values().any(|(fr, ft)| fr == r && ft == t))
            });
            let again: Vec<UiaBlock> = self
                .map
                .placements
                .iter()
                .filter(|s| self.drafts.contains(&(s.role, s.text.clone())) && !self.asking(s.role, &s.text))
                .map(|s| s.block.clone())
                .collect();
            for b in again {
                if !misses.iter().any(|m| m.role == b.role && m.text == b.text) {
                    misses.insert(visible, b);
                    visible += 1;
                }
            }
        }
        // 再翻訳で頼み直す文も、出しているので「新しく読めた文」には入らない
        for b in self.again_blocks() {
            if !misses.iter().any(|m| m.role == b.role && m.text == b.text) {
                misses.insert(visible, b);
                visible += 1;
            }
        }
        // 低遅延: 翻訳中の文は頼み直さない（返事を待たずに、ほかの新しい文だけを頼む）
        if !self.inflight.is_empty() && self.inflight.len() < self.max_inflight() {
            let asked: Vec<bool> = misses.iter().map(|m| self.asking(m.role, &m.text)).collect();
            visible -= asked.iter().take(visible).filter(|&&a| a).count();
            let mut i = 0;
            misses.retain(|_| {
                i += 1;
                !asked[i - 1]
            });
        }
        // 色の付いた語句の手がかり（その色の語句を引用符で囲んだ文）も、先に訳しておく物として一緒に頼む
        if self.inflight.len() < self.max_inflight() && !backing_off {
            for (role, text) in crate::inline_color::take_wanted() {
                misses.push(hint_block(role, text));
            }
        }
        if !misses.is_empty() && self.inflight.len() < self.max_inflight() && !backing_off {
            self.request(misses, visible);
        }
        self.harmonize();
        self.update_waiting();
        self.keep_for_learning(&masked);
        true
    }

    /// UI Automation で文字を読むか（設定 `uia`。書いていなければ、窓の取り込みか OCR が使えない窓だけ: `read_plan`）。
    fn uia_reads(&self) -> bool {
        read_plan(crate::panel::uia(), self.capture_err.as_deref(), self.ocr_err.as_deref()).0
    }

    /// 読み方の知らせ（`read_plan`）を、状態に出している物と合わせる（設定が変わったときも）。
    fn sync_read_note(&mut self, reads_uia: bool) {
        let (_, note) = read_plan(crate::panel::uia(), self.capture_err.as_deref(), self.ocr_err.as_deref());
        let note = note.or_else(|| self.inputs_note());
        if note == self.read_note {
            return;
        }
        if let Some(n) = &note {
            println!("[{}] {n}", self.process);
        }
        let detail = format!("capture={} ocr={} uia={reads_uia}", self.capture_err.is_none(), self.ocr_err.is_none());
        self.record(Stage::Read, "read_plan", 0, "", None, detail);
        set_read_note(self.t.0 as isize, note.as_deref());
        self.read_note = note;
    }

    /// 入力の焦点の目印（焦点のある窓と、窓が前面か）。変わったら入力欄を問い合わせ直す（pipeline/inputs.rs）。
    fn focus_key(t: HWND) -> isize {
        use windows::Win32::UI::WindowsAndMessaging::{GetGUIThreadInfo, GetWindowThreadProcessId, GUITHREADINFO};
        unsafe {
            let tid = GetWindowThreadProcessId(t, None);
            let mut info = GUITHREADINFO { cbSize: std::mem::size_of::<GUITHREADINFO>() as u32, ..Default::default() };
            let focus =
                if tid != 0 && GetGUIThreadInfo(tid, &mut info).is_ok() { info.hwndFocus.0 as isize } else { 0 };
            let front = GetAncestor(GetForegroundWindow(), GA_ROOT) == GetAncestor(t, GA_ROOT);
            (focus << 1) ^ front as isize
        }
    }

    /// 読み取りに画素を渡してよいか（設定 `protect_inputs`）: 窓の枠 `frame` で塗る所が分かっているか、問い合わせが
    /// 答えない窓か（そのときは塗らずに読み、外へ送る依頼と学習の組を控える。`request`・`keep_for_learning`）。
    fn mask_settled(&self, frame: Rect) -> bool {
        !crate::panel::protect_inputs() || self.guard.known(frame, None) || self.guard.unreachable(Instant::now())
    }

    /// 問い合わせが答えない窓の知らせ（状態に出す。`sync_read_note`）。
    fn inputs_note(&self) -> Option<String> {
        if !crate::panel::protect_inputs()
            || !self.guard.unreachable(Instant::now())
            || self.guard.known(self.frame, None)
        {
            return None;
        }
        let why = "入力欄の位置を UI Automation で確かめられません（アプリが応答しないなど）";
        Some(if keeps_text_here(self.translator.engine()) {
            format!("{why}。入力欄も隠さずに手元のエンジンで訳します（学習用の画像は保存しません）")
        } else {
            format!("{why}。確かめられるまで、外部の翻訳器には送りません")
        })
    }

    /// 入力欄とパスワード欄の覚えを進める: 届いた答えを入れ、要るときだけ問い合わせを頼む（待たない）。文字を読む
    /// UIA（設定 `uia`）が動いていれば、その読みに入っているので問い合わせない。
    fn update_guard(&mut self, frame: Rect, reads_uia: bool) {
        if let Some((r, took)) = self.uia.take_inputs() {
            self.lag.inputs(took);
            if self.guard.first_pending() {
                self.record(Stage::Read, "inputs_first", 0, "", None, format!("ms={}", took.as_millis()));
            }
            if let Err(e) = &r {
                self.record(Stage::Read, "inputs_error", 0, "", None, format!("ms={} {e}", took.as_millis()));
            }
            self.guard.answer(r, took);
        }
        let now = Instant::now();
        let unreachable = crate::panel::protect_inputs() && self.guard.unreachable(now);
        if unreachable != self.inputs_unreachable {
            self.inputs_unreachable = unreachable;
            let code = if unreachable { "inputs_unreachable" } else { "inputs_back" };
            self.record(Stage::Read, code, 0, "", None, format!("engine={}", self.translator.engine()));
        }
        if (reads_uia && self.uia_rest.is_none()) || !crate::panel::protect_inputs() {
            return;
        }
        let focus = Self::focus_key(self.t);
        if self.guard.due(now, frame, focus, self.changed_at).is_some() && self.uia.request_inputs(self.t, frame) {
            self.guard.asked(now, frame, focus);
        }
    }

    /// 学習の組を貯める（設定で入れたときだけ。learn.rs）。この回に読んだ物と、窓の取り込みの絵から。入力欄と
    /// パスワード欄の場所が分からない（`protect_inputs` が切・問い合わせの答えがまだ・古い・失敗した）ときは貯めない。
    fn keep_for_learning(&mut self, masked: &[(Rect, &'static str)]) {
        let options = crate::panel::options().learn;
        if !options.on || options.excludes(&self.app) {
            return;
        }
        let ids: Vec<PieceId> = self.map.pieces.iter().map(|p| p.id).collect();
        let moving = !self.settled();
        if !self.sampler.would_save(&ids, moving) {
            return;
        }
        if !self.guard.known(self.frame, self.changed_at) {
            // 塗る所が分からない: 保存しない（次の回に分かるよう、間を待たずに問い合わせ直す）
            self.guard.hurry();
            return;
        }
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
            source: self.source,
            subs: self.subs(),
            why,
            w: img.w,
            h: img.h,
            bgra: &img.bgra,
            origin: img.origin,
            dpi: self.scale * 96.0,
            masked: Some(masked),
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
        if self.subs()[0].is_none() {
            return self.request_in(self.source, misses, visible);
        }
        // サブの言語があれば、言語ごとに分けて頼む（翻訳器には 1 回に 1 つの言語を伝える）
        let mut groups: Vec<(crate::lang::Source, Vec<UiaBlock>, usize)> = Vec::new();
        for (i, b) in misses.into_iter().enumerate() {
            let source = self.source_for(&b.text);
            let at = groups.iter().position(|g| g.0 == source).unwrap_or_else(|| {
                groups.push((source, Vec::new(), 0));
                groups.len() - 1
            });
            groups[at].1.push(b);
            groups[at].2 += usize::from(i < visible);
        }
        for (source, misses, visible) in groups {
            self.request_in(source, misses, visible);
        }
    }

    /// 言語 `source` の文を、1 つの依頼で頼む
    fn request_in(&mut self, source: crate::lang::Source, misses: Vec<UiaBlock>, visible: usize) {
        // 再依頼（下訳・翻訳待ちの続き）にも同じ保護を適用する。問い合わせが答えない窓（固まった・UIA を拒む）では、
        // 塗らずに読んだ字を、手元のエンジンでだけ訳す（外へ送る翻訳器には、塗る所が分かるまで送らない）。
        if crate::panel::protect_inputs()
            && !self.guard.known(self.frame, None)
            && !(self.guard.unreachable(Instant::now()) && keeps_text_here(self.translator.engine()))
        {
            return;
        }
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
            // Sarashina には、入る字数だけを近い順に選んで送る（engine::surroundings）。ほかのエンジンには画面の並び順
            let mut pieces: Vec<&UiaBlock> = self.map.pieces.iter().map(|p| &p.block).collect();
            if self.translator.engine() == "sarashina" {
                let boxes: Vec<Rect> = pieces.iter().map(|b| b.bounds()).collect();
                let new: Vec<Rect> = misses.iter().take(visible).map(|b| b.bounds()).collect();
                pieces = nearest_first(&boxes, &new).into_iter().map(|i| pieces[i]).collect();
            }
            for b in pieces.into_iter().filter(|b| self.source_for(&b.text) == source) {
                if n >= MAX_CONTEXT || misses.iter().any(|m| m.role == b.role && m.text == b.text) {
                    continue;
                }
                if let Some(ja) = tm
                    .get(&memory_app(&self.app, source), b.role, &b.text, crate::tm::rank(self.translator.engine()))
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
        // 訳す文の中の、用語帳にある名前（軽いエンジンの訳をそろえる。tl::terms）。いまの世代の用語帳だけ
        let generation = self.tm_generation.load(std::sync::atomic::Ordering::Acquire);
        let mut names: Vec<terms::Term> = Vec::new();
        if let Some(glossary) = self.glossary.get(generation).filter(|_| needs_glossary(self.translator.engine())) {
            for t in misses.iter().flat_map(|b| terms::terms_in(&b.text, glossary)) {
                if !names.iter().any(|n| n.en == t.en) {
                    names.push(t);
                }
            }
        }
        let n_names = names.len();
        let req = Request {
            process: self.process.clone(),
            title: picker::title(self.t),
            kind: self.kind,
            blocks,
            context,
            source,
            terms: names,
            again: if misses.iter().any(|b| self.again.wants(b.role, &b.text)) { self.again.round() } else { 0 },
        };
        let ahead = ids.len() - visible;
        let note = if ahead > 0 { format!("（先に訳す {ahead} 件）") } else { String::new() };
        println!("[{}] 新しく {visible} 件を {} で訳します{note}", self.process, self.translator.engine());
        let detail = format!(
            "gen={} n={visible} prefetch={ahead} ctx={} engine={} names={n_names}",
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
        // 遅れの内訳（どの文を、いつ頼んだか。文は指紋だけ）
        for b in misses.iter().take(visible) {
            self.record(Stage::Translate, "ask", self.gen, &b.text, None, format!("gen={}", self.gen));
        }
        // 返事は読み手のこのスレッドで受けるので、送ってから覚えても取りこぼさない
        let job = Job { req, gen: self.gen, reply: self.reply.clone(), finished: Arc::default() };
        if let Some(engine) = self.translator.submit(job) {
            let again = self.again.sent(&ids);
            let (asked_at, finals) = (Instant::now(), HashSet::new());
            self.inflight.push(Inflight { gen: self.gen, ids, asked_at, finals, again, engine, source });
        }
    }

    /// 待ちの線を出す・片付ける。読み直しのたびに呼ぶ。
    fn update_waiting(&mut self) {
        // 待っているのは、まだ訳の無い文（諦めた文は、頼み直している間だけ）と、訳を出したまま頼み直している文
        let fresh = self.map.fresh.iter().filter(|(k, b)| !self.map.gave_up(*k) || self.asking(b.role, &b.text));
        let fresh: HashSet<PieceId> = fresh.map(|(k, _)| *k).collect();
        let again = self.asked_again();
        for (k, asked_at) in &again {
            self.map.unit(*k).waiting.get_or_insert(Waiting { since: *asked_at, bar: None });
        }
        let waits = |k: &PieceId| fresh.contains(k) || again.contains_key(k);
        let gone: Vec<PieceId> =
            self.map.units.iter().filter(|(k, u)| u.waiting.is_some() && !waits(k)).map(|(k, _)| *k).collect();
        for k in gone {
            self.clear_waiting(k);
        }
        // 待ちの線を切っている・訳を隠しているなら、出している線も片付ける
        if !crate::panel::options().pending || crate::panel::mode() == crate::panel::Mode::Off {
            let bars: Vec<_> = self.map.units.values_mut().filter_map(|u| u.waiting.as_mut()?.bar.take()).collect();
            for bar in bars {
                self.feeder.send(Cmd::Remove { key: bar.key });
            }
            return;
        }
        for p in &self.map.pieces {
            let Some(w) = self.map.units.get_mut(&p.id).and_then(|u| u.waiting.as_mut()) else { continue };
            let Some(mark) = &mut w.bar else { continue };
            if !mark.fits(p) {
                self.feeder.send(Cmd::Remove { key: mark.key });
                w.bar = None;
            } else {
                let (dx, dy) = mark.follow(p);
                if (dx, dy) != (0, 0) {
                    self.feeder.send(Cmd::Move { key: mark.key, dx, dy, at: 0 });
                }
            }
        }
        let opts = crate::panel::options();
        // 札（slip）は矩形と同じ出し方で、角を立てて縁を付けないだけ
        let sharp = opts.pending_style == crate::panel::PendingStyle::Slip;
        let veil = sharp || opts.pending_style == crate::panel::PendingStyle::Veil;
        let setting = opts.pending_tone;
        // 地になじむは矩形ごとに地を測るので、目立つ色を選ぶ自動は重ねない
        let blend = setting == crate::look::veil::ToneSetting::Blend;
        let auto = opts.pending_tone_auto && !blend;
        // Windows のモードは、従う・逆を選んでいるときだけ見る（数秒ごとに読み直すので、切り替えると次の矩形から変わる）
        let dark_mode = veil && setting.follows_system() && crate::theme::apps_dark_mode();
        let base = setting.base(dark_mode);
        if veil && auto {
            self.observe_veil_ground(base);
        }
        let tone = if auto { self.veil_tone.tone(base) } else { base };
        let scale = self.scale;
        let tickets = &self.tickets;
        let shown = self.map.pieces.iter().filter(|p| again.contains_key(&p.id) && !fresh.contains(&p.id));
        // 印を出す文と、その範囲（画面の座標。大きさは、訳を出していれば訳の字の大きさ）
        let due: Vec<(PieceId, UiaBlock, Rect)> = self
            .map
            .fresh
            .iter()
            .map(|(k, b)| (*k, b))
            .chain(shown.map(|p| (p.id, &p.block)))
            .filter(|(k, _)| {
                let w = self.map.units.get(k).and_then(|u| u.waiting.as_ref());
                w.is_some_and(|w| w.bar.is_none() && w.since.elapsed() >= PENDING_AFTER)
                    && !tickets.iter().any(|t| t.key == *k && matches!(t.want, Want::Bar))
            })
            .map(|(k, b)| {
                let (_, Rect { w, h, .. }) = self.mark_at(k, b.bounds());
                (k, b.clone(), Rect { w, h, ..b.bounds() })
            })
            .collect();
        // 地になじむ: 矩形ごとに、出すこの時に 1 回だけ、その下の地の明るさを測る（最後に取り込んだ窓の絵から。取り込み直さない）
        let tones: Vec<crate::look::veil::Tone> = if veil && blend {
            let img = self.wgc.as_ref().and_then(|c| c.last());
            due.iter()
                .map(|(_, _, r)| {
                    let luma = img.and_then(|img| {
                        let (x, y) = (r.x - img.origin.0, r.y - img.origin.1);
                        crate::look::veil::mean_luma(&img.bgra, img.w as usize, img.h as usize, x, y, r.w, r.h)
                    });
                    crate::look::veil::blended(luma, base)
                })
                .collect()
        } else {
            vec![tone; due.len()]
        };
        // 印の絵は描き手に頼む（描けたら `bar_painted` / `veil_painted` で出す）。矩形の色は出す時に決め、出ている間は変えない
        for ((key, b, r), tone) in due.into_iter().zip(tones) {
            let w = r.w.max(1) as u32;
            let work = if veil {
                painter::Work::Veil { w, h: r.h.max(1) as u32, scale, tone, sharp }
            } else {
                painter::Work::Bar { w, scale }
            };
            if let Some(seq) = self.painter.submit(work) {
                let t = self.ticket(seq, Want::Bar, key, &b, "", None);
                self.tickets.push(t);
            }
        }
    }

    /// 自動の色: 待っている文の下の地の明るさを見る（最後に取り込んだ窓の絵から。逆の明るさが続いたら次の矩形から変える）。
    fn observe_veil_ground(&mut self, base: crate::look::veil::Tone) {
        let Some(img) = self.wgc.as_ref().and_then(|c| c.last()) else { return };
        let (mut sum, mut n) = (0f32, 0f32);
        for p in &self.map.pieces {
            if self.map.units.get(&p.id).and_then(|u| u.waiting.as_ref()).is_none() {
                continue;
            }
            let r = p.block.bounds();
            let (x, y) = (r.x - img.origin.0, r.y - img.origin.1);
            if let Some(l) = crate::look::veil::mean_luma(&img.bgra, img.w as usize, img.h as usize, x, y, r.w, r.h) {
                sum += l;
                n += 1.0;
            }
        }
        if n > 0.0 {
            self.veil_tone.observe(crate::look::veil::wanted(Some(sum / n), base), Instant::now());
        }
    }

    fn clear_waiting(&mut self, key: PieceId) {
        if let Some(w) = self.map.units.get_mut(&key).and_then(|u| u.waiting.take()) {
            if let Some(bar) = w.bar {
                self.feeder.send(Cmd::Remove { key: bar.key });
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
        self.read_stakes.clear();
        self.drop_paint_jobs();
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
        self.sub.refresh();
        self.backoff_until = None;
        println!("[{}] やり直します", self.process);
    }

    /// 描き手に頼んである物を、もう使わない（やり直し・表示の設定が変わった）。まだ描いていなければ描かない。
    fn drop_paint_jobs(&mut self) {
        self.paint_epoch += 1;
        self.painter.skip_all();
        self.tickets.clear();
    }

    /// 同じ文の訳が新しく届いた（下訳 → 確定の訳）: 出している訳をその場で差し替える（描き手に頼む）。描き手が
    /// まだ描いている訳は、描けてから差し替える。
    fn replace_shown(&mut self, role: &'static str, text: &str, ja: &str) {
        for t in self.tickets.iter_mut().filter(|t| matches!(t.want, Want::Show | Want::Retype { .. })) {
            if t.role == role && t.text == text && t.ja != ja {
                t.newer = Some(ja.to_string());
            }
        }
        let rule = crate::panel::options().changed_numbers;
        let mut i = 0;
        while i < self.map.placements.len() {
            let s = &self.map.placements[i];
            // 出している訳より数の合い方が悪い訳には差し替えない。組み直している訳は、描けてから（`newer`）
            if s.role != role
                || s.text != text
                || s.ja == ja
                || !allow_numbers(text, Some(&s.ja), ja, rule)
                || self.tickets.iter().any(|t| t.retires() == Some(s.id))
            {
                i += 1;
                continue;
            }
            let (block, id, note, key) = (s.block.clone(), s.id, s.note, s.piece);
            if note {
                self.feeder.send(Cmd::Remove { key: id });
                self.map.placements.remove(i);
                continue;
            }
            self.paint_block(Want::Replace, key, &block, ja, Some(i));
            i += 1;
        }
    }

    /// 色の手がかりが届いた: その文の訳を、その場で描き直す（語句の色を訳に移す）。描いている途中の物は除く。
    /// `hints`: 届いた手がかり（原文に引用符を足した物。引用符を除けば原文と同じ）
    fn repaint_colours(&mut self, hints: &[String]) {
        let unquoted = |t: &str| t.replace('"', "");
        let sentences: Vec<String> = hints.iter().map(|h| unquoted(h)).collect();
        for i in 0..self.map.placements.len() {
            let s = &self.map.placements[i];
            if s.paused
                || s.note
                || s.block.inline_color.is_none()
                || !sentences.contains(&unquoted(&s.block.text))
                || self.tickets.iter().any(|t| t.shows(s.piece))
            {
                continue;
            }
            let (block, ja, key) = (s.block.clone(), s.ja.clone(), s.piece);
            self.record(Stage::Present, "colour_repaint", key, &block.text, None, String::new());
            self.paint_block(Want::Restyle, key, &block, &ja, Some(i));
        }
    }

    /// 表示の設定が変わった: 出している訳を、消さずにその場で描き直す（差し替え。描き手に頼む）。入らなくなった訳と
    /// 吹き出しは片付けて、次に読んだときに改めて描く（吹き出しを切ったなら英語のまま）。前の設定で頼んであった物は使わない。
    fn restyle(&mut self) {
        self.read_stakes.clear();
        self.drop_paint_jobs();
        for s in &mut self.map.placements {
            s.ground_history = GroundHistory::default();
        }
        for u in self.map.units.values_mut() {
            u.gave_up = false;
            u.retries = 0;
        }
        // 吹き出しと、描き方の基本を「吹き出し」に替えた訳は、片付けて次に読んだときに描き直す
        let notes = crate::panel::options().style == crate::panel::Style::Note;
        let mut i = 0;
        while i < self.map.placements.len() {
            let s = &self.map.placements[i];
            if s.paused {
                i += 1;
                continue; // 下の画素が変わっている: 読み直したときに描く
            }
            let (block, ja, id, key) = (s.block.clone(), s.ja.clone(), s.id, s.piece);
            if s.note || notes {
                self.feeder.send(Cmd::Remove { key: id });
                self.map.placements.remove(i);
                continue;
            }
            self.paint_block(Want::Restyle, key, &block, &ja, Some(i));
            i += 1;
        }
    }

    /// 翻訳メモリの訳（いまのエンジンの質の段階以上の物）。覚えたときではなく、いまの表記の規則で整え直して出す
    /// （規則を直す前に覚えた訳も、直した規則で出す。例: 2026-10-29 より前に覚えた訳には、改行が残っている）。
    fn remembered(&self, role: &str, text: &str) -> Option<String> {
        let source = self.source_for(text);
        if let Some(ja) = fixed_label(text, source) {
            return Some(ja);
        }
        let app = memory_app(&self.app, source);
        let min = crate::tm::rank(self.translator.engine());
        let tm = self.tm.lock().ok()?;
        let fix = |ja: String| jastyle::normalize(&ja, text, role, jastyle::house_for(self.kind));
        // 数を落とした・変えた訳は使わない（覚えた後で数の決まりができた・前の版が覚えた物。訳し直してもらう）
        let kept = tm.get(&app, role, text, min).map(fix);
        if let Some(ja) = kept.filter(|ja| !ja.is_empty() && jastyle::numbers_kept(text, ja)) {
            return Some(ja);
        }
        // 訳し直しても数が合わなかった訳は、出す設定なら、動いている間だけ使い回す
        let rule = crate::panel::options().changed_numbers;
        let unsure = tm.get_unsure(&app, role, text, min).map(fix);
        unsure.filter(|ja| !ja.is_empty() && !withheld(text, ja, rule))
    }

    /// OCR の文の訳を頼んでよいか（`Unit::may_ask`。先に頼んだ訳も、出すのは出きったと分かってから: `show_as`）
    fn may_ask(&self, key: PieceId) -> bool {
        let ahead = !crate::local::is_local(self.translator.engine());
        self.map.units.get(&key).is_some_and(|u| u.may_ask(ahead))
    }

    fn finished_ja(&self, key: PieceId) -> Option<String> {
        self.map.units.get(&key)?.finished_ja().map(str::to_string)
    }

    /// 一度に翻訳中にしてよい依頼の数（ふつう 1。低遅延 `MAX_INFLIGHT`）。頼む前に見る数なので、サブの言語があると、
    /// 1 回に頼む分が言語ごとに分かれて（`request`）、最大 2 つ超える。超えた分は翻訳の係の列で待つ
    fn max_inflight(&self) -> usize {
        if crate::lag::low_latency() {
            MAX_INFLIGHT
        } else {
            1
        }
    }

    /// アプリの用語帳を、翻訳メモリの強いエンジンの訳から掘る（`GLOSSARY_EVERY` ごとに掘り直す。別のスレッドで: 見張りを
    /// 止めない。tl::terms）。掘り終わるまでは前の用語帳のまま（初めは用語帳なし: 名前をそろえない）。翻訳メモリを消したら、
    /// 前の用語帳を捨てて掘り直す（`GlossaryCache`）。用語帳を使わないエンジンのときは掘らない（`needs_glossary`）。
    fn refresh_glossary(&mut self) {
        let generation = self.tm_generation.load(std::sync::atomic::Ordering::Acquire);
        if let Some((rows, names, ms)) = self.glossary.collect(generation) {
            self.record(Stage::Translate, "glossary", 0, "", None, format!("rows={rows} names={names} ms={ms:.1}"));
        }
        if self.glossary.due(generation) && needs_glossary(self.translator.engine()) {
            self.glossary.start(self.tm.clone(), self.app.clone());
        }
    }

    /// この文を翻訳中か（確定の訳がまだ届いていない）。
    fn asking(&self, role: &str, text: &str) -> bool {
        self.inflight
            .iter()
            .any(|f| f.ids.iter().any(|(id, (r, t))| *r == role && t == text && !f.finals.contains(id)))
    }

    fn on_entry(&mut self, gen: u64, ids: &[u32], ja: &str, draft: bool) {
        let Some(at) = self.inflight.iter().position(|f| f.gen == gen) else { return };
        let (map, finals, engine) = (&self.inflight[at].ids, &self.inflight[at].finals, self.inflight[at].engine);
        let again = &self.inflight[at].again;
        let source = self.inflight[at].source;
        let house = jastyle::house_for(self.kind);
        let mut ready = Vec::new();
        let waited = self.inflight[at].asked_at.elapsed().as_millis();
        // 下訳を覚えるのは、エンジンそのものが下訳を出すとき（local-quality の NPU）だけ。低遅延の下訳の係（DeepL などに
        // 付ける CPU の軽い翻訳）の訳は覚えない: 質の段階が下なので翻訳メモリから出すことは無く、記録を太らせるだけ
        let keep_draft = crate::local::is_local(engine);
        let lane_draft = draft && !keep_draft;
        let mut hinted = Vec::new();
        for id in ids {
            // 確定の訳がもう届いている・再翻訳（出している訳を、下訳には戻さない）
            if draft && (finals.contains(id) || again.contains(id)) {
                continue;
            }
            if let Some((role, text)) = map.get(id).cloned() {
                // 色の手がかりの訳: 覚えず、描かない（確定の訳だけ使う）。画面に同じ文があれば、その文の訳としても使う
                if crate::inline_color::is_asked(&text) {
                    if !draft {
                        let hint = jastyle::normalize(ja, &text, role, house);
                        let detail = format!("gen={gen} ms={waited} ja={hint}");
                        trace::record(&self.app, self.frame_no(), Stage::Translate, "colour_hint", gen, &text, None, detail);
                        if crate::inline_color::hint_arrived(&text, &hint) {
                            hinted.push(text.clone());
                        }
                    }
                    if !self.map.fresh.iter().any(|(_, b)| b.text == text) {
                        continue;
                    }
                }
                let detail = format!("gen={gen} draft={} ms={waited}", u8::from(draft));
                trace::record(&self.app, self.frame_no(), Stage::Translate, "entry", gen, &text, None, detail);
                let fixed = jastyle::normalize(ja, &text, role, house);
                if fixed.is_empty() {
                    continue;
                }
                let gap = jastyle::number_gap(&text, &fixed);
                let kept = gap == jastyle::NumberGap::default();
                // 低遅延の下訳が原文と同じ・下訳が数を変えた: 描かずに確定の訳を待つ（描けば、その文は「描かない文」と
                // 決まり、確定の訳まで描かなくなる。数を変えた下訳を見せて、すぐ直すのも避ける）
                if draft && !kept || lane_draft && same_as_source(&text, &fixed) {
                    continue;
                }
                // 数を落とした・変えた訳は、翻訳メモリには書かない（残ると、次からも翻訳器に頼まずにその訳を出し続ける。
                // 数字を穴にした型から、ほかの文にも広がる）。動いている間だけ覚える
                if let (Ok(mut tm), false) = (self.tm.lock(), lane_draft) {
                    if kept {
                        // 下訳は速いエンジンの訳として覚える（確定の訳が届けば質の段階が上の訳で上書きされる）
                        tm.put(&memory_app(&self.app, source), role, &text, &fixed, if draft { "local" } else { engine });
                    } else {
                        tm.put_unsure(&memory_app(&self.app, source), role, &text, &fixed, engine);
                    }
                }
                if !kept {
                    let detail = format!("gen={gen} lost={} fewer={}", gap.lost, gap.fewer);
                    trace::record(&self.app, self.frame_no(), Stage::Translate, "number_mismatch", gen, &text, None, detail);
                }
                ready.push((role, text, fixed, again.contains(id)));
            }
        }
        if !draft {
            self.inflight[at].finals.extend(ids.iter().copied());
        }
        if !hinted.is_empty() {
            self.repaint_colours(&hinted);
        }
        for (role, text, fixed, again) in ready {
            if lane_draft {
                self.drafts.insert((role, text.clone()));
            } else if !draft {
                self.drafts.remove(&(role, text.clone()));
            }
            // 下訳を出している文は、確定の訳でその場で描き直す（吹き出しは片付けて、次に読んだときに描き直す）
            self.replace_shown(role, &text, &fixed);
            if again {
                let shown = self.map.placements.iter().filter(|s| s.role == role && s.text == text);
                for key in shown.map(|s| s.piece).collect::<Vec<_>>() {
                    self.clear_waiting(key);
                }
            }
            // 下訳で諦めた欠片（入らなかった）と、諦めたあとで頼み直した欠片も、確定の訳で描き直す
            let targets: Vec<(PieceId, UiaBlock)> = self
                .map
                .fresh
                .iter()
                .filter(|(k, b)| {
                    b.role == role
                        && b.text == text
                        && (!self.map.gave_up(*k) || (!draft && (again || self.map.units.get(k).is_some_and(|u| u.drafted))))
                })
                .cloned()
                .collect();
            for (key, b) in targets {
                // 下訳を描いている途中なら、確定の訳は描けてから（`newer`）。下訳が入らなかったときは `paint_missed`
                let painting = self.tickets.iter().any(|t| t.shows(key));
                let unit = self.map.unit(key);
                if !draft && (again || unit.drafted) && (unit.gave_up || !painting) {
                    (unit.drafted, unit.gave_up, unit.last_miss) = (false, false, None);
                }
                if lane_draft {
                    unit.drafted = true;
                }
                self.show(key, &b, &fixed);
            }
        }
    }

    fn on_done(&mut self, gen: u64, error: Option<String>) {
        if let Some(at) = self.inflight.iter().position(|f| f.gen == gen) {
            let done = self.inflight.remove(at);
            // 訳が来なかった色の手がかりは、次に描くときに頼み直す
            crate::inline_color::hints_lost(done.ids.values().map(|(_, t)| t.as_str()));
            if error.is_none() {
                // 確定の訳の返事が届いた文は、訳が無くても下訳のまま頼み直さない（頼み直すのは失敗したときだけ）
                for (role, text) in done.ids.values() {
                    self.drafts.remove(&(*role, text.clone()));
                }
                if crate::lag::low_latency() {
                    self.ask_waiting(&done.ids);
                }
            }
            if let Some(e) = error {
                eprintln!("[{}] 翻訳に失敗しました: {e}", self.process);
                // 失敗の文はエンジンからの返事（訳す文は入らない）。長ければ切る
                self.record(Stage::Translate, "error", gen, "", None, e.chars().take(160).collect());
                self.backoff_until = Some(Instant::now() + BACKOFF);
                if self.inflight.is_empty() {
                    self.clear_all_waiting();
                } else {
                    // ほかの依頼はまだ訳している: 失敗した依頼の文の待ちの線だけを消す
                    let failed = |role: &str, text: &str| done.ids.values().any(|(r, t)| *r == role && t == text);
                    let fresh = self.map.fresh.iter().filter(|(_, b)| failed(b.role, &b.text)).map(|(k, _)| *k);
                    let shown = self.map.placements.iter().filter(|s| failed(s.role, &s.text)).map(|s| s.piece);
                    let keys: Vec<PieceId> = fresh.chain(shown).collect();
                    for k in keys {
                        self.clear_waiting(k);
                    }
                }
            }
        }
    }

    /// 低遅延: 前の依頼の返事が届いた。その間に読めて待っていた文（翻訳メモリに無く、出きったと分かった物）を、次の
    /// 読み直し（標準 0.5 秒・全力 0.12 秒ごと）を待たずに頼む。頼むのは読み直しと同じ文（`draw` の終わり）
    /// `answered`: 返事が届いた依頼の文（訳が来なかった文を、すぐ頼み直さない。読み直しで頼むのは前と同じ）
    fn ask_waiting(&mut self, answered: &IdMap) {
        if self.inflight.len() >= self.max_inflight() || self.backoff_until.is_some_and(|t| Instant::now() < t) {
            return;
        }
        let fno = self.frame_no();
        let mut misses: Vec<UiaBlock> = Vec::new();
        for (key, b) in self.map.fresh.clone() {
            if !self.map.gave_up(key)
                && !misses.iter().any(|m| m.role == b.role && m.text == b.text)
                && !self.asking(b.role, &b.text)
                && !answered.values().any(|(r, t)| *r == b.role && *t == b.text)
                && self.remembered(b.role, &b.text).is_none()
                && self.holds_back(key, &b, fno).is_none()
            {
                misses.push(b);
            }
        }
        if !misses.is_empty() {
            let n = misses.len();
            self.request(misses, n);
        }
    }

    /// 翻訳メモリに無い文 `b` の訳を、まだ頼まない理由（頼んでよければ None）。頼む所は読み直しの終わりと `ask_waiting` の
    /// 2 つあり、どちらもここで決める
    fn holds_back(&mut self, key: PieceId, b: &UiaBlock, fno: u64) -> Option<&'static str> {
        if !b.ocr {
            None
        } else if !self.may_ask(key) && !self.read_stakes.iter().any(|a| a.text == b.text && a.ready(fno)) {
            Some("unsteady") // 字が少しずつ出ている途中かもしれない: 出きったと分かるまで
        } else {
            self.waits_for_subs(&b.text).then_some("wait_subs")
        }
    }

    /// 描けなかった理由を記録に残し、諦める・数え直すをここで行う（描き手の結果を受け取ったとき）。
    fn missed(&mut self, key: PieceId, b: &UiaBlock, m: Missed) -> Miss {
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
        m.miss
    }

    /// 1 ブロックを描いてオーバーレイに出す（描き手に頼む。描けたら `on_painted` で出す）。いま見えていなければ何もしない
    /// （次に読んだときにやり直す）。
    fn show(&mut self, key: PieceId, b: &UiaBlock, ja: &str) {
        self.show_as(key, b, ja, None);
    }

    /// `show` と同じ。`retype` は組み直しで片付ける前の訳（番号と、記録に残す形の違い）。前の訳を描き手が描けたときに
    /// 片付けるなら true（頼んだ）、呼んだ側がすぐ片付けるなら false。
    fn show_as(&mut self, key: PieceId, b: &UiaBlock, ja: &str, retype: Option<(u64, String)>) -> bool {
        let old = retype.as_ref().map(|(id, _)| *id);
        // 描き手がこの欠片を描いている: 描けるのを待つ（違う訳が届いていたら、描けてから差し替える）
        if let Some(t) = self.tickets.iter_mut().find(|t| t.shows(key)) {
            if t.ja != ja {
                t.newer = Some(ja.to_string());
            }
            return false;
        }
        if same_as_source(&b.text, ja) && !self.map.placements.iter().any(|s| s.piece == key && Some(s.id) != old) {
            self.clear_waiting(key);
            self.miss(key, "same", b, String::new());
            self.map.unit(key).gave_up = true;
            return false;
        }
        if !allow_numbers(&b.text, None, ja, crate::panel::options().changed_numbers) {
            self.clear_waiting(key);
            self.miss(key, "number_changed", b, String::new());
            self.map.unit(key).gave_up = true;
            return false;
        }
        let mut tracked = None;
        let mut tracked_move = false;
        let mut confirmed_twice = false;
        let mut read_patch = None;
        let options = crate::panel::options();
        // 字が少しずつ出ている途中の文（前に訳した切れ端が翻訳メモリにあっても、出きるまで描かない）
        if b.ocr && retype.is_none() && self.map.units.get(&key).is_some_and(|u| u.being_typed()) {
            self.map.unit(key).arrived = Some(ja.to_string());
            self.miss(key, "typing", b, String::new());
            return false;
        }
        if options.auto_display_timing && retype.is_none() && !self.ready_for_auto_display(key, b) {
            self.miss(key, "text_changing", b, String::new());
            self.confirm_letters(key, b);
            return false;
        }
        if options.stake_keep && b.ocr && retype.is_none() && options.style != crate::panel::Style::Note {
            let img = self.wgc.as_ref().and_then(|c| c.last());
            if let (Some(img), Some(a)) = (img, self.read_stakes.iter_mut().find(|a| a.text == b.text)) {
                a.follow(img);
                if a.lost {
                    // 動きの証拠には使わない。読んだ位置で文字・文末の先・折り返し先が
                    // 一致した場合に限り、この訳を通常の表示判定に戻す。
                    // 画素が安定していても、一度だけ欠けて読んだ語を救済しない。
                    let area = calm_box(b, self.scale);
                    if !self.ocr_stale && b.guard.is_empty() && b.clip.is_none_or(|c| clip(area, c) == area)
                        && self.map.repeated_ocr(&b.text, relative(b.bounds(), self.frame))
                    {
                        read_patch = a.recheck(&b.lines, area, &self.ocr_spare, img);
                    }
                    if read_patch.is_none() {
                        self.early = true;
                        self.miss(key, "stake_read_lost", b, String::new());
                        return false;
                    }
                }
                let old = b.bounds();
                let (dx, dy) = (a.at.x - old.x, a.at.y - old.y);
                if (dx, dy) != (0, 0) && self.obstacles.iter().any(|r| !b.lines.contains(r) && rect_area(clip(*r, a.at)) > 0) {
                    self.early = true;
                    return false;
                }
                let mut current = b.clone();
                current.move_lines(dx, dy);
                tracked_move = a.moved;
                confirmed_twice = a.ready(img.id);
                tracked = Some(current);
            }
        }
        let b = tracked.as_ref().unwrap_or(b);
        // 実画素で移動先を確かめ、すでに文が出そろった欠片だけ、静止待ちを終えて描ける。
        // 動いている間も描く設定（`read_while_moving`）なら止まるのを待たない（読んだ位置が古いときだけ待つ）
        let moving_ok = (options.read_while_moving || (options.auto_display_timing && b.ocr && retype.is_none()))
            && !(b.ocr && self.ocr_stale);
        let gate = if moving_ok {
            Some("read_while_moving")
        } else if confirmed_twice {
            Some("stake")
        } else if tracked_move && self.map.units.get(&key).is_some_and(|u| u.steady()) {
            Some("stake_moved")
        } else {
            self.may_draw(key, b)
        };
        let Some(gate) = gate else {
            debug(&b.text, "辺りが動いている（止まってから描く）");
            self.miss(key, "moving", b, String::new());
            self.confirm_letters(key, b);
            return false; // 翻訳メモリに入ったので、止まってから読み直したときに描く
        };
        if b.ocr {
            let reads = self.map.units.get(&key).map_or(0, |u| u.reads);
            // 最後の絵を撮ってからと、行の辺りが最後に変わってからの ms（絵が遅れて止まって見えたのかを、あとから分けられる）
            let ago = |t: Option<Instant>| t.map_or(-1, |t| t.elapsed().as_millis() as i64);
            let (frame, still) = (ago(self.recent.last_frame()), ago(self.calm.last_change(calm_box(b, self.scale))));
            let detail = format!("via={gate} reads={reads} frame_ms={frame} still_ms={still}");
            self.record(Stage::Place, "draw_gate", key, &b.text, Some(relative(b.bounds(), self.frame)), detail);
        }
        // 描き方の基本が「吹き出し」なら、元の英語は残して吹き出しで見せる
        if options.style == crate::panel::Style::Note {
            self.note(key, b, ja);
            return false;
        }
        let rel_now = relative(b.bounds(), self.frame);
        let container = self.container_of(key);
        let near = |a: Rect, b: Rect| {
            (a.x - b.x).abs() <= 3 && (a.y - b.y).abs() <= 3 && (a.w - b.w).abs() <= 3 && (a.h - b.h).abs() <= 3
        };
        let scale = self.scale;
        let (tickets, retyping) = (&self.tickets, &self.retyping);
        let leaving = |s: &Placement| {
            Some(s.id) == old || retyping.contains(&s.id) || tickets.iter().any(|t| t.retires() == Some(s.id))
        };
        if let Some(i) = self.map.placements.iter().position(|s| {
            !s.note
                && s.ja == ja
                && crate::inline_color::same_colors(s.block.inline_color, b.inline_color)
                && (b.inline_color.is_none() || s.text == b.text)
                && s.container == container
                && s.raster_scale == scale
                && near(s.rel, rel_now)
                && !leaving(s)
        }) {
            self.clear_waiting(key);
            let s = &mut self.map.placements[i];
            let (was, id) = (s.piece, s.id);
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
            self.record(Stage::Present, "adopt_same", key, &b.text, Some(rel_now), format!("id={id} was={was}"));
            return false;
        }
        let (want, target) = match retype {
            Some((old, delta)) => (Want::Retype { old, delta }, self.map.placements.iter().position(|s| s.id == old)),
            None => (Want::Show, None),
        };
        let retyping = matches!(want, Want::Retype { .. });
        let sent = self.paint_block(want, key, b, ja, target);
        if sent && read_patch.is_some() {
            self.tickets.last_mut().unwrap().read_patch = read_patch;
            self.record(Stage::Place, "stake_read_rechecked", key, &b.text, Some(rel_now), String::new());
        }
        if sent && tracked_move {
            self.record(Stage::Place, "stake_before_paint", key, "", Some(rel_now), String::new());
        }
        sent && retyping
    }

    /// 行の終わりに字が増えたばかりで描かなかった文 `b` を、出きったとみなせる時刻に確かめ直す（次の読み直しまで待たない）。
    fn confirm_letters(&mut self, key: PieceId, b: &UiaBlock) {
        if let Some(due) = self.letters_due(key, b) {
            self.confirm_at = Some(self.confirm_at.map_or(due, |t| t.min(due)));
        }
    }

    /// 組み直す前の訳 `old` を片付ける（欠片 `key`・ブロック `b` の新しい訳に替わる。`delta` は形の違い）。
    fn retire(&mut self, old: u64, key: PieceId, b: &UiaBlock, delta: &str) {
        let rel = relative(b.bounds(), self.frame);
        if let Some(s) = self.map.placements.iter().find(|s| s.id == old) {
            self.reshaped.retain(|r| r.2.elapsed() < RESHAPE_WINDOW);
            self.reshaped.push((s.text.clone(), s.rel, Instant::now()));
        }
        let detail = format!("previous_id={old} scale={} {delta}", self.scale);
        self.record(Stage::Present, "retypeset", key, &b.text, Some(rel), detail);
        // 新しい訳が現れきるまで、前の訳の地を残す（置き換えの途中で原文が透けない）
        self.feeder.send(Cmd::Retire { key: old });
        self.map.placements.retain(|s| s.id != old);
    }

    /// その場に描けない訳を吹き出しで見せる: 文の右上に印、マウスを乗せると下（入らなければ上）に和訳（描き手に頼む）。
    fn note(&mut self, key: PieceId, b: &UiaBlock, ja: &str) {
        self.clear_waiting(key);
        if self.tickets.iter().any(|t| t.shows(key)) {
            return;
        }
        let work = painter::Work::Note { block: b.clone(), ja: ja.to_string(), frame: self.frame, scale: self.scale };
        if let Some(seq) = self.painter.submit(work) {
            let t = self.ticket(seq, Want::Note, key, b, ja, None);
            self.tickets.push(t);
        }
    }

    /// 頼んだ物の控え。`target` は描き直す・組み直しで片付ける、出している訳。
    fn ticket(&self, seq: u64, want: Want, key: PieceId, b: &UiaBlock, ja: &str, target: Option<usize>) -> Ticket {
        let target = target.map(|i| {
            let s = &self.map.placements[i];
            (s.id, s.shift, s.paused_at.filter(|_| s.paused))
        });
        let container = self.container_of(key);
        let offset = self.map.containers.iter().find(|c| c.id == container).map_or((0, 0), |c| c.offset);
        Ticket {
            seq,
            epoch: self.paint_epoch,
            want,
            key,
            role: b.role,
            text: b.text.clone(),
            ja: ja.to_string(),
            frame: self.frame,
            scale: self.scale,
            bounds: b.bounds(),
            target,
            container,
            offset,
            newer: None,
            again: 0,
            asked: Instant::now(),
            read_patch: None,
        }
    }

    /// 描き手が描き上げた。頼んだあとで、やり直した・表示の設定が変わった・窓が動いた・拡大率が変わったなら、描けた絵の
    /// 位置は分からないので捨てる（次に読んだときに描く）。
    fn on_painted(&mut self, done: painter::Done) {
        self.painter.received(done.seq);
        self.painted_at = Instant::now();
        let Some(at) = self.tickets.iter().position(|t| t.seq == done.seq) else { return };
        let mut t = self.tickets.remove(at);
        if !t.current_view(self.paint_epoch, self.frame, self.scale) {
            return self.dropped(&t, "stale");
        }
        if let Some(patch) = &t.read_patch {
            let offset = self.map.containers.iter().find(|c| c.id == t.container).map_or((0, 0), |c| c.offset);
            let current = self.wgc.as_ref().and_then(|c| c.last());
            if self.ocr_stale || offset != t.offset || !current.is_some_and(|f| patch.matches(f)) {
                self.early = true;
                return self.dropped(&t, "stake_read_lost");
            }
        }
        // 非同期の下訳、組み直し、吹き出しのどれも、ここから先で newer を直接使うことがある。
        let new_ocr = match &done.out {
            painter::Out::Block { block, .. } | painter::Out::Note { block, .. } => {
                t.newer = t.newer.filter(|ja| allow_numbers(&t.text, Some(&t.ja), ja, crate::panel::options().changed_numbers));
                block.ocr && matches!(t.want, Want::Show | Want::Note)
            }
            _ => false,
        };
        // 描いている間に読んだ絵で、同じ所が違う文に替わっていた
        if new_ocr {
            let (at, by) = (relative(t.bounds, t.frame), moved_since_asked(&self.map, &t));
            let at = Rect { x: at.x + by.0, y: at.y + by.1, ..at };
            if reread(&self.map.pieces, t.key, &t.text, at) == Reread::Replaced {
                return self.dropped(&t, "replaced");
            }
        }
        if new_ocr && crate::panel::options().auto_display_timing {
            let Some(piece) = self.map.pieces.iter().find(|p| p.id == t.key) else { return self.dropped(&t, "gone") };
            if !self.ready_for_auto_display(piece.id, &piece.block) {
                self.map.unit(t.key).last_miss = Some("text_changing");
                return self.dropped(&t, "text_changing");
            }
        }
        match done.out {
            painter::Out::Block { block, ja, result: Ok(r), family, frame_id } => {
                if block.inline_color.is_some() {
                    if !t.current_color_target(&block, &self.map.pieces) || self.tickets.iter().any(|later|
                        later.seq > t.seq && later.key == t.key && later.is_block() && later.ja != ja)
                    {
                        return self.dropped(&t, "stale_inline_color");
                    }
                    if let Some(newer) = t.newer.as_deref().filter(|newer| *newer != ja) {
                        let retype = match &t.want {
                            Want::Retype { old, delta } => Some((*old, delta.clone())),
                            _ => None,
                        };
                        self.show_as(t.key, &block, newer, retype);
                        return;
                    }
                }
                self.remember_look(t.key, &block, r.painted.look, family);
                self.painted(t, block, ja, r, frame_id);
            }
            painter::Out::Block { block, ja, result: Err(m), .. } => self.paint_missed(t, block, ja, m),
            painter::Out::Note { block, ja, plan } => self.note_painted(t, block, ja, plan),
            painter::Out::Bar(Some(p)) => self.bar_painted(t, p),
            painter::Out::Veil(art) => self.veil_painted(t, art),
            painter::Out::Bar(None) | painter::Out::Skipped => {}
        }
        if self.harmonize_due && !self.tickets.iter().any(Ticket::is_block) {
            self.harmonize();
        }
    }

    /// 描けた絵を出さなかった理由を記録に残す（`why`: 古い = 頼んだあとでやり直した・窓が動いた、片付いた、隠れた、
    /// 見失った = 描いている間に字が変わった・近くに見つからない）。
    fn dropped(&self, t: &Ticket, why: &str) {
        let rel = relative(t.bounds, t.frame);
        self.record(Stage::Present, "paint_dropped", t.key, &t.text, Some(rel), format!("why={why} seq={}", t.seq));
    }

    /// 描けなかった（理由は `missed`）。新しい訳は、吹き出し・英語のまま・次に読んだときにやり直す、を決める。
    fn paint_missed(&mut self, t: Ticket, block: UiaBlock, ja: String, m: Missed) {
        // 低遅延の下訳が描けなかった。描いている間に確定の訳が届いていれば、諦めずにそれを描く
        if matches!(t.want, Want::Show) && self.map.units.get(&t.key).is_some_and(|u| u.drafted) {
            if let Some(newer) = t.newer.clone().filter(|n| *n != ja) {
                self.miss(t.key, m.code, &block, m.detail);
                let unit = self.map.unit(t.key);
                (unit.drafted, unit.gave_up) = (false, false);
                self.show(t.key, &block, &newer);
                return;
            }
        }
        let miss = self.missed(t.key, &block, m);
        match &t.want {
            Want::Show | Want::Retype { .. } => {
                // 組み直しは、前の訳を片付ける（前と同じ: 前の訳を片付けてから描いていた）
                if let Want::Retype { old, delta } = &t.want {
                    self.retire(*old, t.key, &block, delta);
                }
                // English / Note は明示選択したときだけ使う。Normal は paint::block が候補探索と
                // 最小組版まで済ませて訳を返すので、ここで英語・吹き出しへ切り替えない。
                // 訳はもう届いているので待ちの線は消す（描けるようになったら次に読んだときに描く）
                let fallback = crate::panel::options().fit.fallback;
                match miss {
                    Miss::NoFit if fallback == crate::panel::Fallback::English => {
                        self.miss(t.key, "english", &block, String::new());
                        self.map.unit(t.key).gave_up = true;
                        self.clear_waiting(t.key);
                    }
                    Miss::NoFit if fallback == crate::panel::Fallback::Note => self.note(t.key, &block, &ja),
                    _ => self.clear_waiting(t.key),
                }
            }
            // 入らなくなった: 片付けて、次に読んだときに吹き出しなどで描き直す
            Want::Replace | Want::Restyle if miss != Miss::Later => {
                if let Some((id, _, _)) = t.target {
                    self.feeder.send(Cmd::Remove { key: id });
                    self.map.placements.retain(|s| s.id != id);
                }
            }
            _ => {}
        }
    }

    /// 描けた 1 ブロックを出す。描いている間に字が動いた分は、ずらして出す（描き直す訳は、見張りがその訳を動かした分。
    /// 新しい訳は、入れ物ごとずらした分と、いまの絵で確かめて見つけた分）。字が変わった・見つからない・描き直す訳が
    /// 片付いた・隠れたなら出さない。
    fn painted(&mut self, t: Ticket, mut block: UiaBlock, ja: String, mut r: Rendered, frame_id: u64) {
        let frame = t.frame;
        if let (Some(dir), None) = (std::env::var_os("KASANE_DUMP"), t.target) {
            paint::dump(&std::path::PathBuf::from(dir), &block, &r);
        }
        let mut hover = relative(r.region, frame);
        let mut footprint = relative(r.footprint, frame);
        let mut rel = relative(block.bounds(), frame);
        let at = match t.target {
            Some((id, shift, paused_at)) => {
                let Some(i) = self.map.placements.iter().position(|s| s.id == id) else {
                    return self.dropped(&t, "gone");
                };
                let s = &self.map.placements[i];
                // 描いている間に隠した（字が変わって、動いた先も見つからなかった）: 描けた絵は古い
                if s.edit.is_some() {
                    return self.dropped(&t, "local_edit");
                }
                // A same-text retype may have been requested using a read
                // taken before this hold. Don't plant it on the changed line.
                if matches!(t.want, Want::Retype { .. }) && s.block.ocr
                    && s.held_at.is_some_and(|h| self.ocr_at.is_none_or(|read| read <= h))
                {
                    return self.dropped(&t, "changed_since_read");
                }
                if s.paused && s.paused_at != paused_at {
                    self.dropped(&t, "hidden");
                    return self.paint_again(t);
                }
                Some((i, (s.shift.0 - shift.0, s.shift.1 - shift.1)))
            }
            None => None,
        };
        let moved = match at {
            Some((_, d)) => d,
            None => moved_since_asked(&self.map, &t),
        };
        let shift_all = |d: (i32, i32), rects: [&mut Rect; 3], block: &mut UiaBlock| {
            for r in rects {
                r.x += d.0;
                r.y += d.1;
            }
            block.move_lines(d.0, d.1);
        };
        let stakes = if crate::panel::stake_keep() {
            crate::stake_keep::PaintedStakes::plant(&r.pixels, r.region, block.bounds(), &block.lines)
        } else {
            None
        };
        shift_all(moved, [&mut hover, &mut footprint, &mut rel], &mut block);
        let ink = keep_ink(std::mem::take(&mut r.ink));
        // 描いたときの絵といまの絵を比べる（描いている間に、見張りが付けていけなかった動き）
        let area = block.clip.map_or(self.frame, |c| clip(c, self.frame));
        let (mut ground, mut extra) = (false, (0, 0));
        match self.catch_up(rel, hover, footprint, &r.pixels, &ink, area, frame_id) {
            Catch::Same => {}
            Catch::Ground => ground = true,
            Catch::Moved(e) => {
                extra = e;
                shift_all(e, [&mut hover, &mut footprint, &mut rel], &mut block);
            }
            Catch::Lost => {
                self.dropped(&t, "lost");
                return self.paint_again(t);
            }
        }
        let now = Instant::now();
        let fit = r.painted.fit.clone();
        let ground_px = r.painted.ground.clone();
        let ink_light = crate::map::InkLight::read(&ink, &r.pixels);
        let stamp = if moved == (0, 0) && extra == (0, 0) && frame_id == self.frame_no() {
            self.ground_stamp(hover)
        } else {
            None
        };
        // 組み直しは、前の訳の動きを足しただけで、新しい訳として出す
        let Some((i, _)) = at.filter(|_| !matches!(t.want, Want::Retype { .. })) else {
            // The paragraph may have appeared while this single row was being painted.
            if matches!(t.want, Want::Show) && self.painted_wrap_tail(&block) {
                return self.dropped(&t, "wrap_tail");
            }
            // 新しい訳（組み直しなら、前の訳を片付けてから）
            if let Want::Retype { old, delta } = &t.want {
                self.retire(*old, t.key, &block, delta);
            }
            let key = t.key;
            self.clear_waiting(key);
            self.remove_stale_at(rel);
            let id = self.next_id;
            let container = self.container_of(key);
            let show = Cmd::Show { key: id, x: hover.x, y: hover.y, painted: r.painted, hover, top: r.top, container };
            if !self.feeder.send(show) {
                return;
            }
            event("描く", &block.text);
            // 描いた（ブロックの key と訳の番号を結び付ける。割り付けの中身つき）
            let paint_ms = t.asked.elapsed().as_millis();
            self.record(Stage::Present, "show", key, &block.text, Some(rel), format!("id={id} paint_ms={paint_ms} {fit}"));
            self.map.unit(key).last_miss = None;
            let first_seen = self.map.unit(key).first_seen;
            self.lag.shown(first_seen);
            self.next_id += 1;
            self.gone_recent.retain(|g| g.2.elapsed() < GONE_AGAIN);
            if self.gone_recent.iter().any(|(t, r, _)| same_place(t, *r, &block.text, rel)) {
                self.false_alarm(&block.text.clone(), rel, id, "shown_again");
            }
            let shifted = moved != (0, 0) || extra != (0, 0);
            // いちばん新しい読みにこの文が無ければ、その絵から変わっていなくても、この文の画素とは言えない
            let read = !block.ocr || self.map.pieces.iter().any(|p| p.id == key);
            let unproven = (!read || !self.still_since_read(&block, rel)).then_some(now);
            self.map.placements.push(Placement {
                unread: 0,
                id,
                piece: key,
                container,
                role: block.role,
                text: block.text.clone(),
                rel,
                misses: 0,
                block: block.clone(),
                ja: ja.clone(),
                region: hover,
                footprint,
                sample: r.pixels,
                stakes,
                ground_history: GroundHistory::at(stamp),
                ink, ink_light,
                recipe: r.recipe,
                careful_at: None,
                drawn_at: now,
                raster_scale: t.scale,
                verify_until: Some(now + VERIFY_FOR),
                paused: false,
                paused_at: None,
                moved_at: shifted.then_some(now),
                last_step: (0, 0),
                edit: None,
                zero_digit_frame: None,
                held_at: None,
                shift_grace: None,
                cut: None,
                cut_seen: None,
                occluded_at: None,
                covered: false,
                edge: None,
                resize_seen: None,
                ground: ground_px,
                seen: true,
                unproven,
                note: false,
                shift: (0, 0),
            });
            self.map.fresh.retain(|(k, _)| *k != key);
            if let Some(j) = self.read_stakes.iter().position(|a| a.text == block.text) {
                self.read_stakes.swap_remove(j);
                if let Some(b) = self.map.ocr.iter_mut().find(|b| b.text == block.text) {
                    let old = b.bounds();
                    b.move_lines(rel.x - old.x, rel.y - old.y);
                }
            }
            self.map.unit(key).retries = 0;
            if ground {
                self.ground_due.push(id);
            }
            // 描いている間に、同じ文の新しい訳（下訳 → 確定の訳）が届いていた
            if let Some(newer) = t.newer.filter(|n| *n != ja) {
                let i = self.map.placements.len() - 1;
                self.paint_block(Want::Replace, key, &block, &newer, Some(i));
            }
            // 組み直し（前の訳があった）は新しいせりふではないので、読み上げソフトには知らせない（木は合わせる）
            if !matches!(t.want, Want::Retype { .. }) {
                self.announce(id);
            }
            return;
        };
        // 出している訳を、同じ番号で差し替える
        if extra != (0, 0) {
            self.map.placements[i].move_by(extra.0, extra.1);
        }
        let checked = self.map.placements[i].seen && self.still_since_read(&block, rel);
        self.map.placements[i].unproven = unproven_after(&self.map.placements[i], &r.pixels, hover, checked, now);
        let (id, container) = (self.map.placements[i].id, self.map.placements[i].container);
        let show = Cmd::Show { key: id, x: hover.x, y: hover.y, painted: r.painted, hover, top: r.top, container };
        if !self.feeder.send(show) {
            return;
        }
        let s = &mut self.map.placements[i];
        // 描き直した絵には切り抜きが無い（まだ隠れていれば、見張りがまた切り抜く）
        s.cut = None;
        s.cut_seen = None;
        s.region = hover;
        s.footprint = footprint;
        s.sample = r.pixels;
        s.zero_digit_frame = None;
        s.stakes = stakes;
        s.ground_history = GroundHistory::at(stamp);
        s.ink = ink;
        s.ink_light = ink_light;
        s.recipe = r.recipe;
        s.ground = ground_px;
        s.careful_at = None;
        s.drawn_at = now;
        let text = block.text.clone();
        match t.want {
            Want::Redraw(after) => {
                s.raster_scale = t.scale;
                s.paused = false; // 差し替えると見える
                s.paused_at = None;
                match after {
                    AfterRedraw::Family => {
                        let (text, rel) = (s.text.clone(), s.rel);
                        self.record(Stage::Present, "family_redraw", id, &text, Some(rel), fit);
                    }
                    AfterRedraw::Ground => {
                        self.ground_redraws += 1;
                        event("地を描き直す", &text);
                    }
                    AfterRedraw::Record { code, rel, head, say } => {
                        if let Some(say) = say {
                            debug(&text, say);
                        }
                        self.record(Stage::Present, code, t.key, &text, Some(rel), format!("{head} {fit}"));
                    }
                }
            }
            Want::Replace => {
                s.ja = ja;
                s.verify_until = Some(now + VERIFY_FOR);
                event("差し替える", &text);
                let rel = relative(block.bounds(), self.frame);
                self.record(Stage::Translate, "replace_draft", id, &text, Some(rel), fit);
            }
            _ => s.verify_until = Some(now + VERIFY_FOR),
        }
        if ground {
            self.ground_due.push(id);
        }
    }

    /// 描けた絵が古かった（描いている間に字が変わった）。差し替えの訳（確定の訳・表示の設定）は、いまの絵でもう一度
    /// 頼む（2 回まで。ほかは、見張り・読み直しがまた頼む）。
    fn paint_again(&mut self, t: Ticket) {
        if !matches!(t.want, Want::Replace | Want::Restyle) || t.again >= 2 {
            return;
        }
        let Some((id, _, _)) = t.target else { return };
        let Some(i) = self.map.placements.iter().position(|s| s.id == id && !s.paused) else { return };
        let (block, key) = (self.map.placements[i].block.clone(), self.map.placements[i].piece);
        let again = t.again + 1;
        if self.paint_block(t.want, key, &block, &t.ja, Some(i)) {
            if let Some(n) = self.tickets.last_mut() {
                n.again = again;
            }
        }
    }

    /// 描き手が描いた絵（窓の絵 `from` の上で描いた。動いた分はずらしてある）を、いまの絵で確かめる: 元の字が描いたときの
    /// まま・地だけ変わった・近くへ動いた（小さな動き・動いた先の探索。見張りと同じ探し方）・見つからない。
    #[allow(clippy::too_many_arguments)]
    fn catch_up(
        &self,
        rel: Rect,
        region: Rect,
        footprint: Rect,
        sample: &[u8],
        ink: &[u8],
        area: Rect,
        from: u64,
    ) -> Catch {
        let Some(img) = self.wgc.as_ref().and_then(|c| c.last()) else { return Catch::Same };
        if from == 0 || img.id == from {
            return Catch::Same;
        }
        let frame = self.frame;
        let Some(part) = inside(region, frame, img.bounds()) else { return Catch::Same };
        let used = clip(part, geom::union(rel, footprint));
        let part = if used.w > 0 && used.h > 0 { used } else { part };
        let Some(px) = img.crop(abs_of(part, frame)) else { return Catch::Same };
        let Some(c) = compare_at(rel, region, sample, ink, &px, part, relative(area, frame)) else {
            return Catch::Same;
        };
        let core = clip(rel, region);
        let at = abs_of(core, frame);
        if crate::panel::options().fine_motion && (c.text_changed() || c.ink > 0.0 || c.gained > 0.0) {
            let mask = if crate::panel::stake_keep() { sub_mask(ink, region, core) } else { Vec::new() };
            match local_shift_masked(img, at, &sub_image(sample, region, core), &mask, area) {
                Some((0, 0)) => return Catch::Same,
                Some(d) => return Catch::Moved(d),
                None => {}
            }
        }
        if !c.text_changed() {
            return if c.ground_changed() { Catch::Ground } else { Catch::Same };
        }
        // 近くだけを探す（画面の高さ全部を探すと 1 回 30 ms ほどかかり、見張りが止まる。遠くへ動いたなら、読み直してから描く）
        match find_shift_in(img, at, &sub_image(sample, region, core), area, None, true, false) {
            Some(d) => Catch::Moved(d),
            None => Catch::Lost,
        }
    }

    /// 吹き出しの絵が描けた: 出す。
    fn note_painted(&mut self, t: Ticket, block: UiaBlock, ja: String, plan: Option<paint::NotePlan>) {
        let key = t.key;
        // 描いている間に、同じ文の新しい訳（下訳 → 確定の訳）が届いていた: 古い訳の吹き出しは出さずに描き直す
        if let Some(newer) = t.newer.as_ref().filter(|n| **n != ja) {
            self.note(key, &block, newer);
            return;
        }
        let Some(plan) = plan else {
            self.map.unit(key).gave_up = true;
            return;
        };
        if self.painted_wrap_tail(&block) {
            return self.dropped(&t, "wrap_tail");
        }
        let frame = self.frame;
        let paint::NotePlan { marker, x: mx, y: my, chip, chip_x: cx, chip_y: cy, hover, rel } = plan;
        // 文の辺りの画素を覚えておく（スクロールなどで変わったら印を隠す）
        let sample = self.grab(Rect { x: hover.x + frame.x, y: hover.y + frame.y, w: hover.w, h: hover.h });
        self.remove_stale_at(rel);
        let id = self.next_id;
        let container = self.container_of(key);
        if self.feeder.send(Cmd::Note { key: id, x: mx, y: my, marker, chip_x: cx, chip_y: cy, chip, hover }) {
            self.record(Stage::Present, "note", key, &block.text, Some(rel), format!("id={id}"));
            self.next_id += 1;
            self.map.placements.push(Placement {
                unread: 0,
                id,
                piece: key,
                container,
                role: block.role,
                text: block.text.clone(),
                rel,
                misses: 0,
                block,
                ja,
                region: hover,
                footprint: hover,
                sample: sample.unwrap_or_default(),
                stakes: None,
                ground_history: GroundHistory::default(),
                ink: Vec::new(),
                ink_light: Default::default(),
                recipe: None,
                careful_at: None,
                drawn_at: Instant::now(),
                raster_scale: self.scale,
                verify_until: None,
                paused: false,
                paused_at: None,
                moved_at: None,
                last_step: (0, 0),
                edit: None,
                zero_digit_frame: None,
                held_at: None,
                shift_grace: None,
                cut: None,
                cut_seen: None,
                occluded_at: None,
                covered: false,
                edge: None,
                resize_seen: None,
                ground: Vec::new(),
                seen: true,
                unproven: None,
                note: true,
                shift: (0, 0),
            });
            self.map.fresh.retain(|(k, _)| *k != key);
            self.map.unit(key).retries = 0;
            self.announce(id);
        }
    }

    /// 描画中に移動していれば今の位置へ。入れ物や大きさが違えば次の読み直しで再依頼する。
    fn current_mark(&self, t: &Ticket) -> Option<crate::map::Mark> {
        let w = self.map.units.get(&t.key)?.waiting.as_ref()?;
        let p = self.map.pieces.iter().find(|p| p.id == t.key)?;
        let mut mark = crate::map::Mark {
            key: PENDING_BIT | (t.key & !PENDING_BIT),
            rel: relative(t.bounds, t.frame),
            container: t.container,
        };
        if w.bar.is_some() || w.since > t.asked || !mark.fits(p) {
            return None;
        }
        mark.follow(p);
        Some(mark)
    }

    /// 待ちの印が描けた: まだ待っていれば出す。
    fn bar_painted(&mut self, t: Ticket, painted: crate::look::render::Painted) {
        if !crate::panel::options().pending || crate::panel::mode() == crate::panel::Mode::Off {
            return;
        }
        let Some(mark) = self.current_mark(&t) else { return };
        let (key, bar, (over, at)) = (t.key, mark.key, self.mark_at(t.key, mark.rel));
        if self.feeder.send(Cmd::Pending { key: bar, x: at.x, y: at.y + at.h + 1, painted, over }) {
            if let Some(w) = self.map.units.get_mut(&key).and_then(|u| u.waiting.as_mut()) {
                w.bar = Some(mark);
            }
        }
    }

    /// 待ちの薄い矩形が描けた: まだ待っていれば、文に重ねて出す。
    fn veil_painted(&mut self, t: Ticket, art: crate::look::veil::VeilArt) {
        if !crate::panel::options().pending || crate::panel::mode() == crate::panel::Mode::Off {
            return;
        }
        let Some(mark) = self.current_mark(&t) else { return };
        let (key, bar, (over, at)) = (t.key, mark.key, self.mark_at(t.key, mark.rel));
        let (x, y) = (at.x - art.pad, at.y - art.pad);
        if self.feeder.send(Cmd::Veil { key: bar, x, y, art: Box::new(art), over }) {
            if let Some(w) = self.map.units.get_mut(&key).and_then(|u| u.waiting.as_mut()) {
                w.bar = Some(mark);
            }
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
                self.feeder.send(Cmd::Retire { key: id });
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

    fn painted_wrap_tail(&self, b: &UiaBlock) -> bool {
        b.ocr && b.lines.len() == 1 && self.map.placements.iter().any(|s| {
            !s.note && !s.paused && s.held_at.is_none() && wrap_tail(&s.block, b)
                && k2_may_see(self.k2_text.as_deref(), abs_of(s.rel, self.frame), s.block.lines.len())
                && !s.ink.is_empty() && self.grab_part(relative(s.block.bounds(), self.frame)).is_some_and(|(px, part)| {
                    source_lines_still_present(s, &px, part, self.frame)
                })
        })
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
        if let Some(mut done) = self.ocr.as_mut().and_then(OcrWorker::take) {
            let mut px = std::mem::take(&mut done.px);
            let shot = self.ocr_job.as_ref().map(|job| (job.area, job.frame, job.epoch));
            // サブの言語か日本語と分かっている所（その字が、読んだ絵にもある所）は、メインの言語としては読まない
            let mut known = covered.to_vec();
            if let Some((area, ..)) = shot.filter(|s| s.2 == self.motion_epoch) {
                self.subs_in(&mut px, area);
                known.extend(self.sub_places().iter().map(|r| abs_of(*r, self.frame)));
            }
            let sure = match &done.lines {
                Ok(lines) if self.subs()[0].is_some() => crate::mixed::sure_lines(lines, done.source),
                _ => Vec::new(),
            };
            let accepted = self.ocr_job.take().is_some_and(|job| {
                self.apply_ocr(job, done, &px, uia_blocks, documents, &known, inputs)
            });
            if !accepted {
                px.clear(); // 容量は再利用するが、採用しなかった画像で前の読みを確かめない。
            }
            self.ocr_spare = px;
            if let Some((area, frame, epoch)) = shot.filter(|_| accepted) {
                self.want_subs(area, frame, epoch, inputs.to_vec(), sure);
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
        // 数文字の追加では窓全体の差が足りないことがある。表示を待っている領域が
        // 読んだあとに変わり、いま止まったなら、その位置の全文を取り直す。
        let options = crate::panel::options();
        let confirm_display = options.auto_display_timing && self.ocr_at.is_some_and(|at| {
            at.elapsed() >= settle() && self.map.fresh.iter().any(|(key, b)| {
                if self.map.units.get(key).and_then(|u| u.last_miss) != Some("text_changing") {
                    return false;
                }
                let near = calm_box(b, self.scale);
                !self.calm.still_since(near, at) && self.calm.still(near, settle())
            })
        });
        // 少しずつ出ていた文が、もう止まったらしいころ: 動く地の上でも、もう一度同じに読めれば出きっている。地の動きは、
        // 間引いた絵では分からないことがある
        let typed = self.typed_reread();
        let changed = early || confirm_display || typed
            || (self.k2_pending && !crate::k2::loading())
            || self.ocr_thumb.as_ref().is_none_or(|o| o.diff(&thumb) >= STABLE_DIFF);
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
        // 動いている間も読む（設定 `read_while_moving`）: 出きったと分からない文があるときと同じ間で読み直す
        let keep_reading = unsteady || options.read_while_moving;
        let due = early || confirm_display || typed
            || stable
            || since.is_none_or(|s| s >= if fast { times(OCR_EVERY_FAST, 3.0) } else { times(OCR_EVERY, 8.0) })
            || (keep_reading
                && since.is_some_and(|s| s >= if fast { times(OCR_AGAIN_FAST, 2.0) } else { times(OCR_AGAIN, 3.0) }));
        if !due {
            return;
        }
        // 窓の中身（クライアント領域）だけ読む。題名の帯は読まない
        let client = geom::client_on_screen(self.t).unwrap_or(img.bounds());
        let area = clip(client, img.bounds());
        self.ocr_area = Some(area);
        // 読む係に渡す写しは、前の回に返ってきたバッファを使い回す（毎回 9 MB を確保し直すと、見張りが 5 ms 止まる）
        let mut px = std::mem::take(&mut self.ocr_spare);
        if !img.crop_into(area, &mut px) {
            return;
        }
        mask_ocr_pixels(&mut px, area, inputs);
        let rechecks = self.map.placements.iter().filter_map(|s| {
            let e = s.edit.as_ref()?;
            Some((relative(abs_of(e.area, self.frame), area), e.chroma))
        }).collect();
        let job = OcrJob { px, area, k2: options.k2, source: options.source_lang, rechecks };
        let (frame, epoch) = (self.frame, self.motion_epoch);
        if self.ocr.as_mut().is_some_and(|w| w.request(job)) {
            let stopped = std::mem::take(&mut self.stop_read);
            self.shift_at_read = self.map.placements.iter().map(|s| (s.id, s.shift)).collect();
            let started = Instant::now();
            let (input_masks, seen) = (inputs.to_vec(), self.recent.seen(started));
            self.ocr_job =
                Some(OcrPending { input_masks, frame_id: img.id, thumb, area, frame, stable, early, stopped, started, seen, epoch });
            self.drift = Some((0, 0));
            // 杭の影の記録: 窓全体の読みを頼んだ間（読む間隔は今の作りのまま）
            let o = crate::panel::options();
            if o.stake_shadow && !o.learn.excludes(&self.app) {
                self.shadow.note_read(early, stable);
            }
        }
    }

    /// なぞって選んだ段落だけを残す（設定 `rub`）。選んでいない所の訳（もう一度なぞって外した所）は、すぐ片付ける。
    fn keep_picked(&mut self, blocks: &mut Vec<UiaBlock>, frame: Rect) {
        let ready = self.ocr_at.is_some() && !self.ocr_stale;
        let Some((picks, count)) = self.picks.as_mut() else { return };
        let lines: Vec<Vec<Rect>> = blocks.iter().map(|b| b.lines.iter().map(|r| relative(*r, frame)).collect()).collect();
        let seen: Vec<crate::rub::Seen> =
            blocks.iter().zip(&lines).map(|(b, l)| crate::rub::Seen { text: &b.text, lines: l }).collect();
        let shown: Vec<(u64, Rect)> = self.map.placements.iter().filter(|s| !s.note).map(|s| (s.id, s.rel)).collect();
        let kept = picks.keep(&seen, &shown, ready, Instant::now());
        count.store(picks.count(), std::sync::atomic::Ordering::Release);
        drop(seen);
        let mut kept = kept.into_iter();
        blocks.retain(|_| kept.next().unwrap_or(false));
        let feeder = &self.feeder;
        self.map.placements.retain(|s| {
            let stay = picks.on(s.rel);
            if !stay {
                feeder.send(Cmd::Remove { key: s.id });
            }
            stay
        });
    }

    /// 読む係の結果を使う: 行を画面の座標にして、要らない行を捨て、段落にまとめて `map.ocr` にする。読んでいる間に
    /// 訳を動かした（動きの段がずらした）か窓が動いたら、読んだ位置は古いので使わない（すぐ読み直せるようにする）。
    fn apply_ocr(
        &mut self,
        mut job: OcrPending,
        done: OcrDone,
        px: &[u8],
        uia_blocks: &[UiaBlock],
        documents: &[Rect],
        covered: &[Rect],
        inputs: &[Rect],
    ) -> bool {
        let OcrDone { lines, words, k2, k2_loading, source, ocr_ms, total_ms, lifted, .. } = done;
        if source != self.source {
            self.chroma_reads.clear();
            println!("[{}] 読む言語: {}", self.process, source.label());
            self.source = source;
        }
        let lines = match lines {
            Ok(l) => l,
            Err(e) => {
                eprintln!("[{}] OCR に失敗しました: {e}", self.process);
                return false;
            }
        };
        let (area, started, stable, early, stopped) = (job.area, job.started, job.stable, job.early, job.stopped);
        self.lag.ocr(Duration::from_secs_f64(total_ms / 1000.0));
        // 読んでいる間に訳を動かした: そろって動いたなら、読んだ位置をその分ずらして使う。そろわずに動いた・窓が
        // 動いたら、読んだ位置は古いので使わない（すぐ読み直せるようにする）
        let drift = if job.epoch == self.motion_epoch { Some((0, 0)) } else { self.drift };
        let Some(drift) = drift.filter(|_| job.frame == self.frame) else {
            self.ocr_thumb = None;
            let detail = format!("ms={total_ms:.0} moved={}", u8::from(job.epoch != self.motion_epoch));
            self.record(Stage::Read, "ocr_stale_result", 0, "", Some(relative(area, self.frame)), detail);
            return false;
        };
        self.ocr_thumb = Some(job.thumb);
        self.ocr_stale = false;
        self.ocr_changed = false;
        // §25: 前に読んだときから変わった所だけを 320x192 のタイルで読んだら何枚か（窓全体なら何枚か）
        let changed = self.ocr_at.map(|t| self.calm.changed_since(t));
        let small = changed.as_ref().map(|c| change::cover_tiles(c, self.calm.cols, self.calm.rows, CELL));
        let full = crate::k2::tile_count(area.w as usize, area.h as usize, 320, 192);
        (self.ocr_at, self.ocr_seen) = (Some(started), Some(job.seen));
        self.confirm_at = Some(started + confirm());
        self.ocr_ms = ocr_ms;
        self.map.ocr_reads += 1;
        if std::env::var_os("KASANE_TICK_DEBUG").is_some() {
            eprintln!(
                "[prof] read_ocr (読む係): ocr={ocr_ms:.0} k2+r1={:.0} ms・頼んでから {:.0} ms ({}x{})",
                total_ms - ocr_ms,
                started.elapsed().as_secs_f64() * 1000.0,
                area.w,
                area.h
            );
        }
        self.k2_pending = k2_loading;
        let frame = self.frame;
        job.input_masks.extend_from_slice(inputs);
        let Shaped { mut blocks, plan, checks, r1_down, k2_text, k2_detail, total, kept: kept_lines, dropped, joined } =
            shape_read(lines, words, k2, k2_loading, px, area, frame, self.kind, uia_blocks, documents, covered, &job.input_masks);
        english_digits(&mut blocks, self.source, [None; 2]);
        if let Some(detail) = k2_detail {
            self.record(Stage::Read, "k2", 0, "", Some(relative(area, self.frame)), detail);
        }
        // Don't let a duplicate reported on a featureless patch become
        // a motion reference. Require both an absent K2 line and flat pixels.
        if crate::panel::stake_keep() {
            if let Some(lines) = &k2_text {
                blocks.retain(|b| {
                    let r = abs_of(b.bounds(), frame);
                    b.lines.len() != 1 || b.text.chars().filter(|c| c.is_alphanumeric()).take(4).count() < 4
                        || k2_line_at(lines, r, 1) || !edit::blank_line(px, area, r)
                });
            }
        }
        self.k2_text = k2_text;
        // 重なった層の字・二重の読みを捨てる決まり（`drop_hidden_layers`）は、設計を見てもらってから入れる（2026-11-15:
        // 傾いた行の箱が縦に膨らみ、隣の行を下の層と見て捨てる誤りがあった）。いまは `kasane k2` で数を見るだけ
        let under_layer = 0;
        let detail = format!(
            "lines={total} kept={} few_letters={} code={} input={} uia={} covered={} outside_page={} k2_japanese={} \
             k2_no_text={} under_layer={under_layer} joined={} ms={ocr_ms:.0} total_ms={total_ms:.0} took={} stable={} early={} waited={} changed_tiles={} full_tiles={full} \
             stopped={}",
            kept_lines,
            dropped[0],
            dropped[1],
            dropped[2],
            dropped[3],
            dropped[4],
            dropped[5],
            dropped[6],
            dropped[7],
            joined,
            started.elapsed().as_millis(),
            u8::from(stable),
            u8::from(early),
            self.early_at.filter(|_| early).map_or(0, |t| started.duration_since(t).as_millis()),
            small.map_or("-".to_string(), |n| n.to_string()),
            u8::from(stopped)
        );
        self.record(Stage::Read, "ocr", 0, "", Some(relative(area, self.frame)), detail);
        let client = relative(area, frame);
        let latest = self.wgc.as_ref().and_then(|cap| cap.last());
        // Restore the full block before number checks or replacement can
        // retire it. A changed raster (including a real deletion) expires it.
        self.chroma_reads.retain(|read| {
            drift == (0, 0) && !lifted.iter().any(|&r| overlaps(r, relative(read.area, client)))
                && read.keep(&mut blocks, px, client)
        });
        for e in self.map.placements.iter_mut().filter_map(|s| s.edit.as_mut()) {
            e.verified = drift == (0, 0) && latest.is_some_and(|now| edit::current(e, job.frame_id, px, area, frame, now));
            if e.verified && e.chroma && lifted.contains(&relative(e.area, client)) {
                if let Some(read) = edit::ChromaRead::new(&blocks, e.area, px, client) {
                    self.chroma_reads.push(read);
                }
            }
            // Coalesce a second edit during an in-flight read. Continuous
            // animation must not request another full read on every result.
            if e.verified { e.retried = false; }
            if job.frame_id < e.frame && !e.retried {
                e.retried = true;
                self.early = true;
                self.confirm_at = Some(Instant::now());
            }
        }
        let before: HashSet<&str> = self.map.ocr.iter().map(|b| b.text.as_str()).collect();
        let before: HashSet<String> = before.into_iter().map(str::to_string).collect();
        if drift == (0, 0) && !self.map.placements.is_empty() && edit::leading::enabled() {
            // Only reconcile a one-to-one reread. Do this before assigning
            // pieces so the spurious prefix cannot start a new translation.
            for s in &self.map.placements {
                if s.block.clip != Some(area) || (s.raster_scale - self.scale).abs() > 0.001 {
                    continue;
                }
                let mut hits = blocks.iter().enumerate().filter(|(_, b)| overlaps(s.rel, b.bounds()));
                let Some((index, b)) = hits.next() else { continue };
                if hits.next().is_some() || !edit::leading::reuse(s, b, px, client)
                    || self.map.placements.iter().any(|p| p.id != s.id && overlaps(p.rel, b.bounds()))
                {
                    continue;
                }
                let Some(now) = latest else { continue };
                if now.id != job.frame_id && !edit::leading::reuse(s, b, &now.bgra, relative(now.bounds(), frame)) {
                    continue;
                }
                let pos = s.block.bounds();
                let mut kept = shift(&s.block, s.rel.x - pos.x, s.rel.y - pos.y);
                kept.clip = Some(client);
                if s.text == b.text && b.sure_words() > kept.sure_words() {
                    kept.words.clone_from(&b.words);
                }
                trace::record(&self.app, now.id, Stage::Fuse, "edge_read_kept", s.id, "", Some(s.rel),
                    if s.text == b.text { "box" } else { "prefix" }.into());
                blocks[index] = kept;
            }
        }
        if drift == (0, 0) && checks.iter().any(|check| check.verdict == NumberVerdict::Sure) {
            if let Some(now) = self.wgc.as_ref().and_then(|cap| cap.last()) {
                self.map.placements.retain(|s| {
                    if confirmed_zero_digit(s, &blocks, &checks, job.frame_id, px, area, frame, now)
                        && self.feeder.send(Cmd::Remove { key: s.id })
                    {
                        trace::record(&self.app, now.id, Stage::Fuse, "replaced_by_new", s.id, &s.text,
                            Some(s.rel), "confirmed_digit".into());
                        return false;
                    }
                    true
                });
            }
        }
        // この回は訳を頼まない札の所は、前の回に決まった段落をそのまま使う（読めない回が続いても、出している訳は消さない）
        let held: Vec<UiaBlock> = self
            .map
            .ocr
            .iter()
            .filter(|p| p.lines.iter().any(|l| plan.held.iter().any(|h| overlaps(*h, *l))))
            .filter(|p| !blocks.iter().any(|b| b.lines.iter().any(|l| p.lines.iter().any(|m| overlaps(*l, *m)))))
            .cloned()
            .collect();
        let kept = held.len();
        self.read_stakes.clear();
        if crate::panel::stake_keep() {
            let mut seen = HashSet::new();
            let mut skip: HashSet<&str> = self.map.placements.iter().map(|p| p.text.as_str())
                .chain(held.iter().map(|b| b.text.as_str())).collect();
            for b in &blocks {
                if !seen.insert(b.text.as_str()) {
                    skip.insert(&b.text);
                }
            }
            let started = Instant::now();
            for b in &blocks {
                if self.read_stakes.len() >= 16 || started.elapsed() >= Duration::from_millis(2) {
                    break;
                }
                if skip.contains(b.text.as_str()) || !b.guard.is_empty() || b.text.chars().filter(|c| c.is_alphanumeric()).take(4).count() < 4 {
                    continue;
                }
                let at = abs_of(b.bounds(), frame);
                let lines: Vec<_> = b.lines.iter().map(|&r| abs_of(r, frame)).collect();
                if let Some(shape) = crate::stake_keep::PaintedStakes::plant(px, area, at, &lines) {
                    self.read_stakes.push(crate::stake_keep::ReadStake {
                        text: b.text.clone(), at, view: area, frame_id: job.frame_id, lost: false, moved: false, confirmations: 0, shape,
                    });
                }
            }
        }
        blocks.extend(held);
        self.map.ocr = blocks;
        if !checks.is_empty() || !plan.held.is_empty() || !plan.skipped.is_empty() {
            let count = |v: NumberVerdict| checks.iter().filter(|c| c.verdict == v).count();
            let detail = format!(
                "lines={} sure={} unsure={} unread={} r1_down={} trimmed={} skipped={} held={} kept={kept}",
                checks.len(),
                count(NumberVerdict::Sure),
                count(NumberVerdict::Unsure),
                count(NumberVerdict::Unread),
                u8::from(r1_down),
                plan.trimmed,
                plan.skipped.len(),
                plan.held.len()
            );
            self.record(Stage::Read, "numbers", 0, "", Some(client), detail);
        }
        for r in &plan.skipped {
            self.record(Stage::Place, "number_unsure", 0, "", Some(*r), String::new());
        }
        // 読んでいる間に訳を動かした分、読んだ位置をずらす（K2 の手がかりは形ごとずらせないので、ずらした文では
        // 使わない）。ただし動いたのは窓の一部だけのことがある（3 列のうち 1 列だけのスクロール・一覧の中だけ）:
        // 文ごとに、読んだ絵といまの絵を比べて、その文が動いたのか・そのままなのかを確かめる。前は、動いた訳のずれが
        // そろっていれば読んだ文を全部ずらしていて、動いていない列の訳が、隣の列のスクロールに巻き込まれて
        // 2 行ぶん上へ飛んでいた（ユーザーの録画 2026-11-13）。どちらとも言えない文（中身が変わった・端から出た）は
        // この回は使わない（次に読んだときに決まる）
        if drift != (0, 0) {
            let cur = self.wgc.as_ref().and_then(|c| c.last());
            let since = |r: Rect| match cur {
                Some(f) => since_read(px, area, f, r, drift),
                None => Since::Moved, // 画面から読むときは、いまの絵と比べられない: 前の作りのまま
            };
            let (mut stayed, mut dropped) = (0, 0);
            self.map.ocr.retain_mut(|b| {
                let votes: Vec<Since> = b.lines.iter().map(|r| since(abs_of(*r, frame))).filter(|v| *v != Since::Neither).collect();
                match votes.first() {
                    Some(&v) if votes.iter().all(|w| *w == v) => {
                        if v == Since::Moved {
                            b.move_lines(drift.0, drift.1);
                            b.hints.clear();
                        } else {
                            stayed += 1;
                        }
                        true
                    }
                    _ => {
                        dropped += 1;
                        false
                    }
                }
            });
            if let Some(rects) = self.k2_text.as_mut() {
                follow_support(rects, drift, since);
            }
            let detail = format!(
                "dx={} dy={} moved={} stayed={stayed} dropped={dropped}",
                drift.0,
                drift.1,
                self.map.ocr.len() - stayed
            );
            self.record(Stage::Read, "ocr_drift", 0, "", Some(client), detail);
        }
        // 早めに読んで新しい文が無ければ、次に早めに読むまでの間を延ばす
        if drift != (0, 0) {
            self.read_stakes.retain_mut(|a| {
                let Some(b) = self.map.ocr.iter().find(|b| b.text == a.text) else { return false };
                let at = abs_of(b.bounds(), frame);
                a.moved = at != a.at;
                a.at = at;
                true
            });
        }
        let found = self.map.ocr.iter().any(|b| !before.contains(&b.text));
        self.early_misses = misses_after(self.early_misses, early, found);
        if std::env::var_os("KASANE_DEBUG").is_some() {
            eprintln!(
                "  （OCR {} 行 → {} 個、{:.0} ms）",
                kept_lines,
                self.map.ocr.len(),
                started.elapsed().as_secs_f64() * 1000.0
            );
        }
        true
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
                s.seen
                    && !s.paused
                    && s.held_at.zip(read).is_some_and(|(h, r)| r > h)
                    && !self.retyping.contains(&s.id)
                    && !self.tickets.iter().any(|t| t.redraws(s.id))
            })
            .collect();
        for i in due {
            let s = &self.map.placements[i];
            if s.block.ocr && self.grab_part(s.rel).is_some_and(|(px, part)| edit::lost_strokes(s, &px, part)) {
                continue;
            }
            self.map.placements[i].held_at = None;
            let id = self.map.placements[i].id;
            let (text, at) = (self.map.placements[i].text.clone(), self.map.placements[i].rel);
            self.false_alarm(&text, at, id, "hold_read");
            let rel = relative(self.map.placements[i].block.bounds(), self.frame);
            let head = format!("id={id}");
            self.redraw(i, AfterRedraw::Record { code: "hold_redraw", rel, head, say: None });
        }
    }

    /// 描いたばかりの訳の背景を確かめ直し、描いたときと変わっていたら描き直す。
    /// 隠している訳（下の元の字が変わった）は、窓か訳の辺りが落ち着いていれば（隠してから時間がたっていれば）
    /// 確かめて、戻すか描き直す。
    fn verify(&mut self) {
        let now = Instant::now();
        let stake_keep = crate::panel::stake_keep();
        let mut stake_budget = Duration::from_millis(1);
        let frame = self.frame;
        let settled = self.settled();
        // 隠してから読み直すと同じ文だった訳（誤って隠した: `FalseAlarm`）
        let mut found: Vec<(String, Rect, u64)> = Vec::new();
        let fno = self.frame_no();
        for i in 0..self.map.placements.len() {
            let s = &self.map.placements[i];
            // 組み直す訳・描き手が描き直している訳は、描けてから確かめる
            if s.edit.is_some() || self.retyping.contains(&s.id) || self.tickets.iter().any(|t| t.redraws(s.id)) {
                continue;
            }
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
            let kept = stake_keep && c.text_changed() && stake_confirms(s, &now_px, part, view, &mut stake_budget);
            let same = kept || !c.text_changed();
            // 字が変わって見えても、近くでいちばん合う所に同じ字があれば（端数の位置で揺れている・少し動いた）、ここでは
            // 描き直さない: 動きの段（`follow`）が、その場に置くかずらすかを決める。前は、揺れる字を確かめ直すたびに
            // 全体を描き直していた（揺れるメニューの再生で、1 秒に 1〜2 回）
            if !same && !paused && crate::panel::options().fine_motion {
                let core = clip(s.rel, s.region);
                let sample = sub_image(&s.sample, s.region, core);
                let mask = if stake_keep { sub_mask(&s.ink, s.region, core) } else { Vec::new() };
                let area = area_of(s, frame);
                let img = self.wgc.as_ref().and_then(|c| c.last());
                if img.is_some_and(|img| local_shift_masked(img, abs_of(core, frame), &sample, &mask, area).is_some()) {
                    continue;
                }
            }
            // 今回読めなかった文（書き換わった・消えた）は、描き直さず隠したままにする（やがて消える）。
            // 古い訳を新しい文字の上に描き直すと、新しい訳と重なって残る。OCR の文は、読んでから絵が変わって
            // いれば、読めたことにしない（前の OCR の結果と突き合わせただけ）
            let seen = s.seen && !(s.block.ocr && self.ocr_changed);
            if !same && (!seen || edit::lost_strokes(s, &now_px, part)) {
                continue;
            }
            // 隠してから読み直して、同じ文が読めた: 隠したのは誤り（新しい字が訳の下に読めたなら、誤りではない）
            let read_since = paused && s.paused_at.zip(self.ocr_at).is_some_and(|(p, o)| o > p);
            if read_since && seen && !self.ocr_stale {
                let under = self.map.ocr.iter().any(|b| {
                    let r = relative(b.bounds(), frame);
                    let c = clip(r, s.footprint);
                    c.w > 0 && c.h > 0 && iou(r, s.rel) < 0.5 && !similar(&b.text, &s.text)
                });
                // 手前の物に隠れていた訳は、隠したのが正しい（物がどいただけ）
                if !under && !s.covered && s.occluded_at.is_none() {
                    found.push((s.text.clone(), s.rel, s.id));
                }
            }
            // 訳の下（元の文字の箱の外）に新しい字がある: そのまま戻すと字に重なる。隠してから読み直していれば、新しい字を
            // 避けて置き直す（読み直すまでは隠したまま）
            if !s.note && covers_new_text(s, &now_px, part) {
                // 読み直しで同じ文が読めた（`seen`）ときだけ置き直す。文が変わった（次の行と 1 つの段落になった）なら、
                // 新しい訳に替わるので置き直さない（置き直した古い訳が、消えていく間に英文と重なって見えた）
                if read_since && !self.ocr_stale && seen {
                    let rel = relative(s.block.bounds(), frame);
                    let head = format!("id={} was_paused=true changed=covered", s.id);
                    self.redraw(i, AfterRedraw::Record { code: "verify_redraw", rel, head, say: None });
                }
                continue;
            }
            if same && !s.note && s.block.ocr && s.ink_light.changed(s.region, &now_px, part) {
                let rel = s.rel;
                self.redraw(i, AfterRedraw::Record { code: "ink_redraw", rel, head: String::new(), say: None });
                continue;
            }
            if s.note || (same && !kept && !c.ground_changed()) {
                // 吹き出しの印は背景に関係なく戻せる（辺りの画素だけ覚え直す）
                let s = &mut self.map.placements[i];
                if paused && self.feeder.send(Cmd::Pause { key: s.id, paused: false }) {
                    s.paused = false;
                    s.paused_at = None;
                    // 覚え直すのは、範囲が全部取り込めたときだけ（描いたときの画素と大きさがそろうように）
                    if whole {
                        s.sample = now_px;
                    }
                    s.ground_history = GroundHistory::default();
                    s.covered = false;
                    // 戻したことを記録に残す（前は残さず、記録からは隠したままに見えた）
                    let (app, rel) = (&self.app, Some(s.rel));
                    trace::record(app, fno, Stage::Motion, "resume_same", s.id, &s.text, rel, "verify".into());
                }
                continue;
            }
            let (id, rel) = (s.id, relative(s.block.bounds(), frame));
            // 字は同じで地だけが変わった: 地だけをすぐの地に作り直す（隠していたら戻す）
            if same && self.reground(i, false) {
                self.ground_redraws += 1;
                let s = &mut self.map.placements[i];
                if paused && self.feeder.send(Cmd::Pause { key: s.id, paused: false }) {
                    s.paused = false;
                    s.paused_at = None;
                    let (app, rel) = (&self.app, Some(s.rel));
                    trace::record(app, fno, Stage::Motion, "resume_same", s.id, &s.text, rel, "reground".into());
                }
                continue;
            }
            let why = if same { "ground" } else { "text" };
            let head = format!("id={id} was_paused={paused} changed={why}");
            let say = Some("背景が変わったので描き直す");
            self.redraw(i, AfterRedraw::Record { code: "verify_redraw", rel, head, say });
        }
        for (text, rel, id) in found {
            self.false_alarm(&text, rel, id, "read_same");
        }
    }
}

/// 依頼の id → (役割, 原文)
type IdMap = HashMap<u32, (&'static str, String)>;

/// 翻訳中の依頼 1 つ。
struct Inflight {
    gen: u64,
    /// 依頼の id → (役割, 原文)
    ids: IdMap,
    /// 頼んだ時刻（届くまでの時間を記録に残す: 遅れの内訳）
    asked_at: Instant,
    /// 確定の訳が届いた id（あとから届いた下訳で、確定の訳を戻さない）
    finals: HashSet<u32>,
    /// 再翻訳で頼み直した id（下訳は使わない。諦めた文も、届いたらもう一度描く）
    again: HashSet<u32>,
    /// 頼んだエンジン（訳を翻訳メモリに入れるときの段階。届く前にエンジンを切り替えても取り違えない）
    engine: &'static str,
    /// 頼んだときの窓の言語（同じく、届く前に切り替わっても、頼んだ言語の訳として覚える）
    source: crate::lang::Source,
}

/// 低遅延のとき、一度に翻訳中にしてよい依頼の数
const MAX_INFLIGHT: usize = 4;

/// 読む係の結果（OCR の行と語・K2 の読み直し）を、訳すブロックにした物（`shape_read`）。
pub(crate) struct Shaped {
    /// 訳すブロック（窓の枠からの相対）
    pub blocks: Vec<UiaBlock>,
    /// 数の扱い（設定 `numbers`）で外した所・この回は訳を頼まない所
    pub plan: NumberPlan,
    /// 数の突き合わせ（窓の枠からの相対）
    pub checks: Vec<NumberCheck>,
    /// R1 が読めなかった回（K2 を開いている途中の回も）
    pub r1_down: bool,
    /// K2 が字を見た所（画面の座標）。K2 を使わなかった回は None
    pub k2_text: Option<Vec<Rect>>,
    /// K2 の判定の記録の詳しさ（K2 で読み直した回だけ）
    pub k2_detail: Option<String>,
    /// 判定の記録の `ocr` の数: 読んだ行・残した行・捨てた理由ごと（`dropped` の順は記録の順）・つないだ数
    pub total: usize,
    pub kept: usize,
    pub dropped: [usize; 8],
    pub joined: usize,
}

/// 読む係の結果を、訳すブロック（窓の枠 `frame` からの相対）にする: 行を画面の座標にして、要らない行（英字が少ない・
/// コード・入力欄・UIA と重なる・ページの外・K2 が日本語と言った所・K2 が字を見なかった所）を捨て、分かれた行を
/// つなぎ、段落にまとめて、数の扱い（設定 `numbers`）を当てる。窓の読み取り（`Reader::apply_ocr`）と、窓を出さずに
/// ファイルを訳す `kasane render`（headless.rs）が同じ決まりを使う。`px` は `area`（画面の座標）の絵で、`lines`・
/// `words`・`k2` は `px` の中の座標。`kind` は窓の種類（`kind_of`）。
#[allow(clippy::too_many_arguments)]
pub(crate) fn shape_read(
    mut lines: Vec<ocr::Line>,
    mut words: Vec<Vec<ocr::Word>>,
    k2: Option<K2Read>,
    k2_loading: bool,
    px: &[u8],
    area: Rect,
    frame: Rect,
    kind: &str,
    uia_blocks: &[UiaBlock],
    documents: &[Rect],
    covered: &[Rect],
    inputs: &[Rect],
) -> Shaped {
    // M8: K2（NPU）で、OCR が読み落とした英語の行を拾う（拾った行は OCR の行と同じに扱う）。K2 が見た行は、
    // 日本語の所の OCR の行を捨てるのと、OCR の行の手がかり（字の上端〜下端・x 高さ）に使う
    let (mut seen, mut support): (Vec<K2Seen>, Option<Vec<K2Seen>>) = (Vec::new(), None);
    // 数の突き合わせ（設計 wave3 §2）。K2 を開いている途中の回は、R1 が読めなかった回と同じに扱う
    let (mut checks, mut r1_down) = (Vec::new(), k2_loading);
    let mut k2_detail = None;
    if let Some(r) = k2 {
        k2_detail = Some(r.detail);
        // 突き合わせ（設計 wave3 §1）で直した行と語（語ごとの「確か」も）
        if let Some((l, w)) = r.revised {
            (lines, words) = (l, w);
        }
        // 拾った行は語の箱が無いので、行ぜんぶを 1 語とする（数の語を外して札を分けるときに、語として残す）
        words.extend(r.extra.iter().map(|l| vec![ocr::Word { text: l.text.clone(), rect: l.rect, sure: false }]));
        lines.extend(r.extra);
        (seen, support) = (r.seen, r.support);
        (checks, r1_down) = (r.numbers, r.r1_down);
    }
    for s in seen.iter_mut().chain(support.iter_mut().flatten()) {
        s.move_by(area.x, area.y);
    }
    let k2_text = support.as_ref().map(|s| s.iter().map(|k| k.rect).collect());
    // 画面の座標にして、UIA と重なる行・英語でない行を捨てる（捨てた理由ごとに数えて、判定の記録に残す）
    let total = lines.len();
    // 英字が少ない・コード・入力欄とパスワード欄（ユーザーが打った文字は訳さない）・UIA と重なる・UIA で読めて
    // 訳さない所・ページの外・K2 が日本語と言った所・K2 が字を見なかった所
    let mut dropped = [0usize; 8];
    // コードの枠（等幅の字で、コードか「キー: 値」の行が多いまとまり）の行は、1 行ずつコードに見えなくても訳さない
    let code = ocr::code_blocks(&lines, &words);
    // 箇条書きの印は、行から外して元の絵のまま残す。外した行の本文の頭（画面の座標）は、段落の始まりに使う
    let mut items: Vec<Rect> = Vec::new();
    for (l, w) in lines.iter_mut().zip(&words) {
        if ocr::split_bullet(l, w) {
            items.push(Rect { x: l.rect.x + area.x, y: l.rect.y + area.y, ..l.rect });
        }
    }
    let lines: Vec<ocr::Line> = lines
        .into_iter()
        .zip(code)
        .map(|(mut l, code)| {
            if support.is_some() && reading::enabled() && glyph::ornament(px, area.w as usize, l.rect) {
                l.text.clear();
            }
            l.rect.x += area.x;
            l.rect.y += area.y;
            // 字の間をあけた題の切れ端: 字をつなぎ、4 字以上の辞書の語にならなければ訳さない（記号だけの行にする）
            if let Some(word) = ocr::letter_spaced(&l.text) {
                let known = word.len() >= 4 && crate::spell::known(&word.to_lowercase()) == Some(true);
                l.text = if known { word } else { String::from("-") };
            }
            (l, code)
        })
        .filter(|(l, code)| {
            // 数だけの行（「29th」）は、ここでは捨てない: 前の行の続きなら文に入る。続きでなければ、段落に
            // まとめたあとで捨てる（前は先に捨てていて、「Appointment on the / 29th」の 29th が訳から落ちていた）
            let reason = if !l.text.chars().any(|c| {
                c.is_ascii_alphanumeric() || crate::lang::is_wide_letter(c) || crate::lang::is_cyrillic(c)
            }) {
                Some(0)
            } else if *code || ocr::looks_like_code(&l.text) {
                Some(1)
            } else if inputs.iter().any(|r| overlaps(*r, l.rect)) {
                Some(2)
            } else if uia_blocks.iter().any(|b| b.lines.iter().any(|r| overlaps(*r, l.rect))) {
                Some(3)
            } else if covered.iter().any(|r| overlaps(*r, l.rect)) {
                Some(4)
            } else if kind == "web" && !documents.is_empty() && !documents.iter().any(|d| overlaps(*d, l.rect)) {
                Some(5)
            } else {
                None
            };
            if let Some(k) = reason {
                dropped[k] += 1;
            }
            reason.is_none()
        })
        .map(|(l, _)| l)
        .collect();
    let (lines, joined) = join_rows(lines, &seen, px, area);
    // K2 が日本語と言った所・字を見なかった所の行は、つないでから捨てる。字の間の広い書体では 1 行が切れ端に分かれ、
    // 切れ端の一部だけを K2 が日本語と見ることがある（Z.A.T.O. の「Did you know that our Sun is a very unusual
    // star?」の「is a」）。先に捨てると、残りがつながらずに別々に訳され、捨てた所は英語のまま残る
    let lines: Vec<ocr::Line> = lines
        .into_iter()
        .filter(|l| {
            // K2 が日本語と言った行でも、OCR の文がはっきり英語なら捨てない（英語の文のあとに日本語のリンク・名前が
            // 続く 1 行を、K2 が行ごと日本語と見た: チャットの「… in its own session: 技術資料の…」2026-11-16）
            let reason = if on_japanese(&seen, l.rect) && !clearly_english(&l.text) {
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
    let client = relative(area, frame);
    // 語と数の突き合わせを、段落の行と同じ座標（窓の中）にする
    let to_rel = |r: Rect| relative(Rect { x: r.x + area.x, y: r.y + area.y, ..r }, frame);
    let words: Vec<ocr::Word> = words.into_iter().flatten().map(|w| ocr::Word { rect: to_rel(w.rect), ..w }).collect();
    for c in &mut checks {
        c.line = to_rel(c.line);
        c.words.iter_mut().for_each(|w| *w = to_rel(*w));
    }
    // Web ページ（UIA の文書が読めず OCR で読むとき。Firefox など）は、リンクの色などで 1 行が枠に分かれるので、
    // 先に同じ行の枠をつないでから段落にまとめる
    let starts = |l: &ocr::Line| items.iter().any(|i| i.x == l.rect.x && i.y < l.rect.y + l.rect.h && l.rect.y < i.y + i.h);
    let mut groups = if kind == "web" && documents.is_empty() {
        ocr::group_web(&lines, &starts)
    } else {
        ocr::group_with(
            &lines,
            &|a, b| same_item(px, area, a.rect, b.rect),
            &|a, b| inks_differ(px, area, a.rect, b.rect),
            &starts,
        )
    };
    // 数だけ・英字が 1 字までの文・キーの名前だけの文は訳さない
    if std::env::var_os("KASANE_DEBUG").is_some() {
        for g in groups.iter().filter(|g| ocr::value_only(&ocr::join(g)) || ocr::key_names(&ocr::join(g))) {
            eprintln!("  （訳さない: 数・キーだけ「{}」）", ocr::join(g));
        }
    }
    groups.retain(|g| !ocr::value_only(&ocr::join(g)) && !ocr::key_names(&ocr::join(g)));
    let blocks: Vec<UiaBlock> = groups
        .iter()
        .map(|g| {
            let mine = words
                .iter()
                .filter(|w| {
                    let (cx, cy) = (w.rect.x + w.rect.w / 2, w.rect.y + w.rect.h / 2);
                    g.iter()
                        .map(|l| relative(l.rect, frame))
                        .any(|l| cx >= l.x && cx < l.x + l.w && cy >= l.y && cy < l.y + l.h)
                });
            let text = ocr::join(g);
            let inline_color = if crate::inline_color::enabled() {
                crate::inline_color::detect(&text, mine.clone(), px, client)
            } else { None };
            UiaBlock {
                role: "line",
                text,
                lines: g.iter().map(|l| relative(l.rect, frame)).collect(),
                font: None,
                fg: None,
                bg: None,
                ocr: true,
                clip: Some(client),
                guard: Vec::new(),
                inline_color,
                words: mine.map(|w| (w.rect, w.sure)).collect(),
                hints: if seen.is_empty() {
                    Vec::new()
                } else {
                    g.iter().map(|l| hint_for(&seen, l.rect).map(|s| s.hint(frame))).collect()
                },
            }
        })
        .collect();
    // 数の扱い（設定 `numbers`）: 標準は数だけの行だけを外し、語の入った文は丸ごと訳す（keep_numbers）。split は
    // 確かめられた数だけを描く前の作り（設計 wave3 §2）
    let (blocks, plan) = match crate::panel::options().numbers {
        crate::panel::Numbers::Split => guard_numbers(blocks, &words, &checks, r1_down),
        crate::panel::Numbers::Whole => keep_numbers(blocks, &checks),
    };
    Shaped { kept: lines.len(), blocks, plan, checks, r1_down, k2_text, k2_detail, total, dropped, joined }
}


/// 字のある升（出している訳・OCR の行の上）。升は間引いた絵（幅 `tw`・高さ `th`）の 4 x 4 画素 = 16 px、窓の左上は画面の
/// `origin`。並びは行の順。
fn text_cells(map: &Map, frame: Rect, origin: (i32, i32), tw: usize, th: usize) -> Vec<bool> {
    let (cols, rows) = (tw.div_ceil(4), th.div_ceil(4));
    let mut mask = vec![false; cols * rows];
    let rects = map
        .placements
        .iter()
        .map(|s| abs_of(s.region, frame))
        .chain(map.ocr.iter().flat_map(|b| b.lines.iter().chain(&b.guard).map(|r| abs_of(*r, frame))));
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

/// 訳を出している元の文字の箱にかかる升（`Calm` の升の並び。窓の絵の左上が画面の `origin`、縮めた絵が `tw` x `th`）。
fn shown_cells(map: &Map, frame: Rect, origin: (i32, i32), tw: usize, th: usize) -> Vec<bool> {
    let (cols, rows) = (tw.div_ceil(4), th.div_ceil(4));
    let mut mask = vec![false; cols * rows];
    if cols == 0 || rows == 0 {
        return mask;
    }
    for s in map.placements.iter().filter(|s| !s.note) {
        let r = abs_of(s.rel, frame);
        let (x0, y0) = (r.x - origin.0, r.y - origin.1);
        if r.w <= 0 || r.h <= 0 || x0 + r.w <= 0 || y0 + r.h <= 0 {
            continue;
        }
        let col = |v: i32| (v.max(0) / CELL).min(cols as i32 - 1) as usize;
        let row = |v: i32| (v.max(0) / CELL).min(rows as i32 - 1) as usize;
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
    /// 数を含む K2 の行ごとの、OCR と R1 の数の突き合わせ（設計 wave3 §2）。座標は `px` の中
    pub numbers: Vec<NumberCheck>,
    /// R1 はあるのに、この回は読めなかった（エラー）。数を含む短い札は、この回は訳を頼まない
    pub r1_down: bool,
    /// 突き合わせ（設計 wave3 §1）で直した OCR の行と語（渡した物と同じ数・同じ順。捨てた語は除き、語が無くなった行は
    /// 文が空）。語ごとに、2 人の読みが合ったか（`Word::sure`）。突き合わせた行が無ければ None
    pub revised: Option<(Vec<ocr::Line>, Vec<Vec<ocr::Word>>)>,
}

/// 数の突き合わせの結果（設計 wave3 §2）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NumberVerdict {
    /// OCR と R1 の数字の並びが全部同じ
    Sure,
    /// 1 つでも違う・片方にしか無い・R1 の数字の確からしさが低い・OCR の語が数字の見間違いらしい
    Unsure,
    /// R1 で読めなかった（この回は決まらない）
    Unread,
}

/// 字の下地が安定していて、元のインクが減った所・増えた所の両方がある数入りの行を一度だけ読み直す。
fn needs_zero_digit_read(s: &Placement, c: Change) -> bool {
    !s.paused && !s.note && s.block.ocr && s.block.lines.len() == 1 && c.by_ink
        && c.text_changed() && c.ink > 0.0 && c.gained > 0.0
        && c.ground <= GROUND_DIFF && c.shift <= GROUND_SHIFT
        && s.zero_digit_frame.is_none() && s.text.bytes().any(|b| b.is_ascii_digit())
}

/// ずれゼロの後の入力で、OCR と R1 が同位置の別の数字を確かめた。戻ってきた読みを今の画素でも確かめる。
fn confirmed_zero_digit(
    s: &Placement, blocks: &[UiaBlock], checks: &[NumberCheck], read_frame: u64,
    read: &[u8], area: Rect, frame: Rect, now: &crate::wgc::Frame,
) -> bool {
    if s.paused || !s.zero_digit_frame.is_some_and(|first| first <= read_frame && read_frame <= now.id) {
        return false;
    }
    let mut rows = blocks.iter().filter(|b| overlaps(b.bounds(), s.rel));
    let Some(b) = rows.next() else { return false };
    if rows.next().is_some() || !b.ocr || b.lines.len() != 1 || !b.guard.is_empty() || b.role != s.role
        || !near(b.bounds(), s.rel, 3) || !one_digit_changed(&s.text, &b.text)
    {
        return false;
    }
    let mut matches = checks.iter().filter(|c| overlaps(c.line, b.bounds()));
    let Some(check) = matches.next() else { return false };
    if matches.next().is_some() || check.verdict != NumberVerdict::Sure
        || !check.ocr.split_whitespace().eq(b.text.split_whitespace())
    {
        return false;
    }
    // Never apply a delayed reading to a newer raster. Both buffers are raw capture BGRA.
    let patch = abs_of(geom::union(s.rel, b.bounds()), frame);
    let Some(input) = crate::stake_keep::bgra_rows(read, area, patch) else { return false };
    let Some(current) = crate::stake_keep::bgra_rows(&now.bgra, now.bounds(), patch) else { return false };
    input.zip(current).all(|(a, b)| a == b)
}

fn one_digit_changed(old: &str, new: &str) -> bool {
    if old.len() != new.len() {
        return false;
    }
    let mut changed = old.bytes().zip(new.bytes()).filter(|(a, b)| a != b);
    matches!(changed.next(), Some((a, b)) if a.is_ascii_digit() && b.is_ascii_digit()) && changed.next().is_none()
}

/// 数を含む K2 の行 1 本の、2 人の読みの数の突き合わせ。
#[derive(Clone, Debug)]
pub struct NumberCheck {
    /// K2 の行の外接矩形
    pub line: Rect,
    /// 数の語（数字を含む・数字の見間違いらしい OCR の語）の箱と、OCR の語が覆っていない字の区間
    pub words: Vec<Rect>,
    pub verdict: NumberVerdict,
    /// 比べた物（確かめる補助コマンドで見せるだけ。判定の記録には入れない）: OCR の語の文と、R1 の読み
    pub ocr: String,
    pub r1: Option<crate::k2::Reading>,
}

/// 段落に数の扱い（設計 wave3 §2）を当てた結果の集計。
#[derive(Debug, Default)]
pub struct NumberPlan {
    /// 数の語を外して訳す札にした段落の数
    pub trimmed: usize,
    /// 確かでない数を含むが、長い文なので OCR の読みのまま訳す段落の範囲（2026-11-15 までは訳さなかった）
    pub skipped: Vec<Rect>,
    /// この回は訳を頼まない段落（R1 で読めなかった回の、数を含む短い札）の範囲
    pub held: Vec<Rect>,
}

pub fn keep_numbers(blocks: Vec<UiaBlock>, checks: &[NumberCheck]) -> (Vec<UiaBlock>, NumberPlan) {
    let mut plan = NumberPlan::default();
    for b in &blocks {
        let unsure = checks.iter().any(|c| c.verdict != NumberVerdict::Sure && b.lines.iter().any(|l| overlaps(c.line, *l)));
        if unsure {
            plan.skipped.push(b.bounds());
        }
    }
    (blocks, plan)
}

/// 数の語を外して訳す札にしてよい長さ（英数字を含む語の数）。「Willpower : 95 / 100」は 3 語、
/// 「P.M. 09:37 Residential Area」は 4 語
const NUMBER_LABEL_WORDS: usize = 4;

/// 数を確かめた結果（`checks`）を段落に当てる（設計 wave3 §2）。段落の行・語・突き合わせは同じ座標。
/// - 確かでない数の語を含む札（英数字を含む語が `NUMBER_LABEL_WORDS` 以下）: 数の語を外し、残りの語の続きを
///   それぞれ 1 つの札にする（「Willpower :」、「P.M.」と「Residential Area」）。数の語の箱は `guard` に入れ、描く側は
///   消さず・重ねない（数の画素は元のまま見える）
/// - それより長い文: OCR の読みのまま訳す（`skipped` に数える）。2026-11-15 までは訳さなかったが、台詞の終わりの
///   「Reputation-10」1 つで 2 行の台詞がまるごと英語のまま残った（flashback・7 Days）。長い文の数の読み違いより、
///   文が訳されないことの害の方が大きい
/// - R1 で読めなかった回（`r1_down`、またはその行の数が `Unread`）の、数を含む札: この回は訳を頼まない（`held`）。
///   長い文は OCR の読みのまま
pub fn guard_numbers(
    blocks: Vec<UiaBlock>,
    words: &[ocr::Word],
    checks: &[NumberCheck],
    r1_down: bool,
) -> (Vec<UiaBlock>, NumberPlan) {
    let centre_in = |w: Rect, l: Rect| {
        let (cx, cy) = (w.x + w.w / 2, w.y + w.h / 2);
        cx >= l.x && cx < l.x + l.w && cy >= l.y && cy < l.y + l.h
    };
    let mut plan = NumberPlan::default();
    let mut out = Vec::new();
    for b in blocks {
        let line_of = |r: Rect| b.lines.iter().position(|l| centre_in(r, *l));
        let tokens: Vec<&str> = b.text.split_whitespace().collect();
        let short =
            tokens.iter().filter(|t| t.chars().any(char::is_alphanumeric)).count() <= NUMBER_LABEL_WORDS;
        let has_number = number_words(&tokens).iter().any(|m| *m);
        // この段落の行と同じ K2 の行の、確かでない数の語（段落の行の箱の外の物も: OCR が「Drunk Point」までを行に
        // して読み、すぐ右の「: 43」を読み落とした。守らなければ、消す箱が右へ伸びて数も消える）
        let bad: Vec<(NumberVerdict, Rect)> = checks
            .iter()
            .filter(|c| {
                c.verdict != NumberVerdict::Sure
                    && (b.lines.iter().any(|l| overlaps(c.line, *l)) || c.words.iter().any(|w| line_of(*w).is_some()))
            })
            .flat_map(|c| c.words.iter().map(move |w| (c.verdict, *w)))
            .collect();
        let unread = bad.iter().any(|(v, _)| *v == NumberVerdict::Unread);
        if short && has_number && (r1_down || unread) {
            plan.held.push(b.bounds());
            continue;
        }
        let unsure: Vec<Rect> = bad.iter().filter(|(v, _)| *v == NumberVerdict::Unsure).map(|(_, w)| *w).collect();
        if unsure.is_empty() {
            out.push(b);
            continue;
        }
        if !short {
            plan.skipped.push(b.bounds());
            out.push(b);
            continue;
        }
        // 段落の語（行の順、左から）を、確かでない数の語と行の変わり目で切る
        let mut mine: Vec<(usize, &ocr::Word)> = words.iter().filter_map(|w| line_of(w.rect).map(|k| (k, w))).collect();
        mine.sort_by_key(|(k, w)| (*k, w.rect.x));
        // （語と語の間に守る区間がある所でも切る: OCR が読み落とした時刻）
        let mut runs: Vec<(usize, Vec<&ocr::Word>)> = Vec::new();
        let mut cut = true;
        for (k, w) in mine {
            if unsure.iter().any(|u| centre_in(w.rect, *u) || *u == w.rect) {
                cut = true;
                continue;
            }
            let between = |prev: &ocr::Word| {
                let (x0, x1) = (prev.rect.x + prev.rect.w, w.rect.x);
                unsure.iter().any(|u| {
                    let cx = u.x + u.w / 2;
                    cx >= x0 && cx < x1 && line_of(*u) == Some(k)
                })
            };
            match runs.last_mut() {
                Some((j, run)) if !cut && *j == k && !run.last().is_some_and(|p| between(p)) => run.push(w),
                _ => runs.push((k, vec![w])),
            }
            cut = false;
        }
        let before = out.len();
        for (k, run) in runs {
            let text = run.iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ");
            if ocr::value_only(&text) || ocr::key_names(&text) {
                continue; // 「/」・「:」・1 字だけの残り
            }
            let rect = run.iter().skip(1).fold(run[0].rect, |a, w| ocr::union(a, w.rect));
            let hint = b.hints.get(k).copied().flatten().map(|h| crate::uia::LineHint {
                bounds: Rect { x: rect.x, w: rect.w, ..h.bounds },
                geometry: None,
                x_height: h.x_height,
            });
            out.push(UiaBlock {
                text,
                lines: vec![rect],
                inline_color: None, // split child has different source offsets
                hints: if b.hints.is_empty() { Vec::new() } else { vec![hint] },
                guard: unsure.clone(),
                words: run.iter().map(|w| (w.rect, w.sure)).collect(),
                ..b.clone()
            });
        }
        if out.len() == before {
            plan.skipped.push(b.bounds()); // 語の箱が無い（R1 で拾った行）・数のほかに訳す語が無い
        } else {
            plan.trimmed += 1;
        }
    }
    (out, plan)
}

/// R1 の数字を「読めた」とみなす、字の確からしさの下限（設計 wave3 §2。これより低い数字があれば数は確かでない）
const NUMBER_MIN_CONF: f32 = 0.5;

/// 数字に見間違えやすい形の語か: 全部大文字で S・I・E・O・B・l（5・1・3・0・8・1 の見間違い）だけの 2〜6 字
/// （ドットの書体の「95 / 100」を OCR が「SS / IEIEI」と読んだ）。
fn digit_lookalike(w: &str) -> bool {
    (2..=6).contains(&w.chars().count()) && w.chars().all(|c| "SIEOBl".contains(c))
}

/// OCR の 1 行の語のうち、数の語か（数字を含む、または数字に見間違えやすい形の語が「:」「/」の隣にある）。
fn number_words(words: &[&str]) -> Vec<bool> {
    let sep = |w: &str| w.ends_with([':', '/']) || w.starts_with([':', '/']);
    let bare = |w: &str| w.trim_matches(|c: char| !c.is_ascii_alphanumeric()).to_string();
    (0..words.len())
        .map(|i| {
            let w = words[i];
            if w.chars().any(|c| c.is_ascii_digit()) {
                return true;
            }
            // 「SS/IEIEI」「Point:SS」のように、区切りでつながった語
            if w.contains([':', '/']) && w.split([':', '/']).any(|p| digit_lookalike(&bare(p))) {
                return true;
            }
            digit_lookalike(&bare(w)) && (i > 0 && sep(words[i - 1]) || words.get(i + 1).is_some_and(|n| sep(n)))
        })
        .collect()
}

/// 2 人の読みの数を比べる: OCR の語の文 `ocr`（数字の見間違いらしい語 `lookalike` があれば、その時点で確かでない）と
/// R1 の読み。数字の並び（`jastyle::digit_runs`）が左から全部同じで、R1 の数字の確からしさがどれも
/// `NUMBER_MIN_CONF` 以上なら確か。
fn compare_numbers(ocr: &str, lookalike: bool, r1: &crate::k2::Reading) -> NumberVerdict {
    let theirs = crate::tl::jastyle::digit_runs_with(r1.text.chars().zip(r1.conf.iter().copied()));
    let ours = crate::tl::jastyle::digit_runs(ocr);
    let sure = !lookalike
        && theirs.iter().all(|(_, c)| *c >= NUMBER_MIN_CONF)
        && theirs.iter().map(|(r, _)| r.as_str()).eq(ours.iter().map(String::as_str));
    if sure {
        NumberVerdict::Sure
    } else {
        NumberVerdict::Unsure
    }
}

/// 新しい読み `next` のほうが確かか: 確かな語（2 人の読みが合った語）が多いか、その数が同じで、出している読みが
/// 落としていた語を読めた（`filled`: `fills_gap`）。
fn surer(shown: &UiaBlock, next: &UiaBlock, filled: bool) -> bool {
    let (a, b) = (shown.sure_words(), next.sure_words());
    b > a || (filled && b == a)
}

/// 出している読み `shown` が落としていた語を、新しい読み `next` が読めたか: `next` から語をいくつか除くと、残りの字が
/// `shown` と同じになる（語の切れ目と記号の違いは見ない）。行の端などで途中で切れた語（頭か終わりの半分以上が残った、英字の
/// 語）も、`CUT_MAX` 個までは合わせる。落ちた語に 3 字以上の物（切れた語なら 2 字以上落ちた物）があり、それが辞書の語
/// （`known`）なら 1 回の読みで、辞書に無い語（名前など）なら同じ読みが 2 回続いたとき（`twice`）に当たる。1〜2 字の語は、
/// 記号や絵の読み違いのことがあるので数えない。
fn fills_gap(shown: &str, next: &str, twice: bool, known: &dyn Fn(&str) -> bool) -> bool {
    const CUT_MAX: usize = 2;
    let (shown, words) = (dict_key(shown), next.split_whitespace().map(dict_key).collect::<Vec<_>>());
    let s = shown.as_bytes();
    let fits = |trusted: &dyn Fn(&str) -> bool| {
        // reach[i][c]: `shown` の i 字までを、切れた語 c 個で合わせられたか（値は、落ちた語があったか）
        let mut reach = vec![[None::<bool>; CUT_MAX + 1]; s.len() + 1];
        reach[0][0] = Some(false);
        for word in &words {
            let (w, counts) = (word.as_bytes(), word.len() >= 3 && trusted(word));
            let half = if w.iter().all(u8::is_ascii_alphabetic) { w.len().div_ceil(2).max(2) } else { w.len() };
            let mut to = vec![[None; CUT_MAX + 1]; s.len() + 1];
            for (i, c) in (0..=s.len()).flat_map(|i| (0..=CUT_MAX).map(move |c| (i, c))) {
                let (Some(missed), rest) = (reach[i][c], &s[i..]) else { continue };
                let mut put = |k: usize, c: usize, m: bool| to[i + k][c] = to[i + k][c].max(Some(m));
                put(0, c, missed || counts);
                if rest.starts_with(w) {
                    put(w.len(), c, missed);
                }
                for k in (half..w.len()).filter(|k| rest.starts_with(&w[..*k]) || rest.starts_with(&w[w.len() - k..])) {
                    if c < CUT_MAX {
                        put(k, c + 1, missed || (counts && w.len() - k >= 2));
                    }
                }
            }
            reach = to;
        }
        reach[s.len()].contains(&Some(true))
    };
    !s.is_empty() && fits(&|_| true) && (twice || fits(known))
}

/// 読み `b` が読み直した物かもしれない、出している訳（`placements` の番号）: まだ突き合わせていない（`matched`）OCR の訳で、
/// 箱がほぼ重なり、文が違う物。どの訳の下にも無い字まで読めた文（`reaches_past`）は、読み直しではない: 先に出た数語だけの
/// 訳を「字の画素が同じ」と残し、そろった文のほうを退け続けていた（録画の台詞）。`frame` は窓の枠。
fn reread_of(placements: &[Placement], matched: &[bool], b: &UiaBlock, frame: Rect, stake_keep: bool) -> Option<usize> {
    let rel = relative(b.bounds(), frame);
    let i = (0..placements.len()).find(|&i| {
        let s = &placements[i];
        !matched[i]
            && s.block.ocr
            && !s.note
            && !s.paused
            // 見張りが字が変わって見えたので待っている訳（`held_at`）は、違う読みを信じる（前は読みを変えずに
            // 待ちを解き、古い訳を新しい字の上に描き直して、そのまま残していた）
            && !(stake_keep && s.held_at.is_some())
            && s.role == b.role
            && s.text != b.text
            && rect_area(clip(s.rel, rel)) * 10 >= 6 * rect_area(s.rel).min(rect_area(rel))
    })?;
    let rows: Vec<Rect> = b.lines.iter().map(|r| relative(*r, frame)).collect();
    let shown: Vec<Rect> = placements.iter().filter(|s| !s.paused).map(|s| s.rel).collect();
    (!reaches_past(&rows, &shown)).then_some(i)
}

/// 早めに読む間を倍にしていく段数（`early_gap`）が、読んだあとにいくつになるか。`early`: 早めに読んだ回か。`found`: 新しい
/// 文が読めたか。新しい文は、早めでない読み（出きったかを確かめる読み・定期の読み）で見つけたときも数え直す: 延びた間の
/// ままだと、字が少しずつ出る台詞で、出きってから次に読むまで 1.2〜1.5 秒あき、そのあいだに次の台詞へ進むと訳せなかった。
fn misses_after(misses: u32, early: bool, found: bool) -> u32 {
    match (found, early) {
        (true, _) => 0,
        (false, true) => misses + 1,
        (false, false) => misses,
    }
}

/// 読んだ行 `rows` に、出しているどの訳の元の文字の箱（`shown`）の下にも無い字があるか: どの箱も覆っていない所が、行の高さ
/// （いちばん高い行）の `PAST` 倍以上続く行がある。行の横のアイコンを字と読んだ分（1.6 倍ほど）は数えない。
fn reaches_past(rows: &[Rect], shown: &[Rect]) -> bool {
    const PAST: i32 = 2;
    let tall = rows.iter().map(|r| r.h).max().unwrap_or(0);
    rows.iter().any(|row| {
        let mut over: Vec<Rect> = shown.iter().map(|s| clip(*s, *row)).filter(|c| c.w > 0 && c.h * 2 >= row.h).collect();
        over.sort_unstable_by_key(|c| c.x);
        let (mut end, mut bare) = (row.x, 0);
        for c in over {
            bare = bare.max(c.x - end);
            end = end.max(c.x + c.w);
        }
        bare.max(row.x + row.w - end) >= PAST * tall
    })
}

/// 出している訳（`shown`）の文を、違う読み（`next`）に差し替えずに使い続けるか（設計 wave3 §1.1）: 元の字の箱の画素が
/// 描いたときと同じ（`same_px`）で、新しい読みのほうが確かとは言えない（`surer`）とき。同じ確かさの違う読みは、
/// 先に読んだ方のまま（画素が同じなら、読みの違いは読み手のゆれ）。ただし、前の読みの字を全部含んで伸びた読み（切れ端が
/// 文になった・読み落とした語を R1 が足した）は差し替える。縮む向き（足した語がまた落ちた）は差し替えない
fn keep_reading(shown: &UiaBlock, next: &UiaBlock, same_px: bool, filled: bool) -> bool {
    let grows = {
        let (a, b) = (dict_key(&shown.text), dict_key(&next.text));
        b.len() > a.len() && b.contains(&a)
    };
    same_px && shown.ocr && next.ocr && shown.text != next.text && !grows && !surer(shown, next, filled)
}

/// 出している訳 `s` を、違う読み `b` が来ても使い続けるか（`keep_reading`）。描いたときの画素がその文の物と確かめて
/// いない訳（`Placement::unproven`）は、画素が同じでも別の文の読みを退けない（前の文の訳が次の文の上に残り続けた）。
/// 同じ文の読みのゆれと、1 回だけの切れ端（続けて同じに読めたら `repeated`）は退ける。
fn keeps_shown(s: &Placement, b: &UiaBlock, same_px: bool, filled: bool, repeated: bool) -> bool {
    let wavers = || similar(&s.text, &b.text) || (!repeated && occlusion::fragment_of(&b.text, &s.text));
    keep_reading(&s.block, b, same_px && (s.unproven.is_none() || wavers()), filled)
}

/// 読めなかった訳 `s` の文が、まだそこにあるとみなすか。`unchanged`: 下の元の字が、描いたときと同じ。描いたときの画素がその
/// 文の物と確かめていない訳（`Placement::unproven`）は、この回の読み `pieces` に、同じ所（元の文字の箱の 4 分の 1 以上）の
/// 別の文（`related` でない物）があれば、もう無い。
fn still_there(s: &Placement, unchanged: bool, pieces: &[crate::map::Piece]) -> bool {
    let over = |r: Rect| {
        let c = clip(r, s.rel);
        c.w > 0 && c.h > 0 && c.w * c.h * 4 >= s.rel.w * s.rel.h
    };
    unchanged && !(s.unproven.is_some() && pieces.iter().any(|p| over(p.rel) && !related(&p.block.text, &s.text)))
}

/// 2 つの読みが、同じ文の物とみなせるか: 読みのゆれ（`similar`）か、どちらかがもう片方の切れ端。
fn related(a: &str, b: &str) -> bool {
    similar(a, b) || occlusion::fragment_of(a, b) || occlusion::fragment_of(b, a)
}

/// 出している訳 `s` を、絵 `px`（窓の枠からの相対の矩形 `region`）の上に描き直したあとの `Placement::unproven`。描いたときと
/// 違う字が写っていて、その絵からも同じ文が読めたと言えなければ（`checked`）、次の文のことがある（替わったばかりの次の文の上に
/// 前の訳を描き直すと、そのあとの正しい読みを「画素は同じ」と退け続けていた）。
fn unproven_after(s: &Placement, px: &[u8], region: Rect, checked: bool, now: Instant) -> Option<Instant> {
    let part = clip(region, s.region);
    let same = || compare(s, &sub_image(px, region, part), part, part).is_some_and(|c| !c.text_changed());
    if checked || same() { s.unproven } else { Some(now) }
}

/// 描き終えた OCR の文が、いちばん新しい読みでどうなったか。
#[derive(Clone, Copy, Debug, PartialEq)]
enum Reread {
    /// 読めた
    Read,
    /// 読めなかった（読み落とした・読みが揺れた・一部だけ読めた）
    Missed,
    /// 同じ所に違う文が読めた
    Replaced,
}

fn reread(pieces: &[crate::map::Piece], key: PieceId, text: &str, rel: Rect) -> Reread {
    if pieces.iter().any(|p| p.id == key) {
        return Reread::Read;
    }
    let same_place = |r: Rect| rect_area(clip(r, rel)) * 10 >= 6 * rect_area(r).min(rect_area(rel));
    let mut here = pieces.iter().filter(|p| p.block.ocr && same_place(p.rel)).peekable();
    if here.peek().is_some() && here.all(|p| !related(text, &p.block.text)) {
        Reread::Replaced
    } else {
        Reread::Missed
    }
}

/// A reread of the last physical row of a painted paragraph. Compare the ink-sized
/// word boxes when OCR also read a stray mark to the left of the row (7Days Origins).
fn wrap_tail(shown: &UiaBlock, next: &UiaBlock) -> bool {
    let [.., _, last] = shown.lines.as_slice() else { return false };
    let [row] = next.lines.as_slice() else { return false };
    if !shown.ocr || !next.ocr || shown.role != next.role || !next.guard.is_empty()
        || next.sure_words() > shown.sure_words() || rect_area(clip(*last, *row)) == 0
    {
        return false;
    }
    let tol = (last.h / 6).max(2);
    let suffix = |text: &str| {
        text.chars().any(char::is_alphanumeric)
            && shown.text.strip_suffix(text).is_some_and(|prefix| prefix.ends_with(char::is_whitespace))
    };
    if near(*last, *row, tol) && suffix(&next.text) {
        return true;
    }
    let Some((mark, tail)) = next.text.split_once(' ') else { return false };
    // Never discard an extra word or a confirmed marker. A bullet-like OCR token
    // must have its own box outside the text and the remaining words must fit the row.
    let marker = !mark.is_empty() && mark.len() <= 2 && (mark.bytes().all(|c| c.is_ascii_punctuation())
        || (mark.ends_with('.') && mark.as_bytes()[0].is_ascii_alphabetic()));
    if !marker || !suffix(tail) || next.words.len() != next.text.split_whitespace().count() {
        return false;
    }
    let Some(((first, sure), rest)) = next.words.split_first() else { return false };
    !sure && first.x >= last.x - last.h - tol && first.x + first.w <= last.x + tol
        && (first.y < last.y - tol || first.y + first.h > last.y + last.h + tol)
        && rest.iter().map(|(r, _)| *r).reduce(geom::union).is_some_and(|r| near(*last, r, tol))
}

/// Confirm every source row, including the text preceding the suffix. Missing,
/// clipped or background-only samples cannot establish that the paragraph survived.
fn source_lines_still_present(s: &Placement, px: &[u8], part: Rect, frame: Rect) -> bool {
    let visible = clip(part, relative(area_of(s, frame), frame));
    s.block.lines.iter().all(|line| {
        let line = relative(*line, frame);
        clip(line, visible) == line && clip(line, s.region) == line
            && compare_at(line, s.region, &s.sample, &s.ink, px, part, visible)
                .is_some_and(|c| c.by_ink && !c.text_changed())
    })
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
/// OCR の行の文がはっきり英語か: 英字 2 字以上の語（英字とアポストロフィだけの物）が 4 つ以上あり、その 7 割以上が
/// 英語の綴りの辞書の語。英語の OCR は日本語の字を記号や短い字の並びに読むので、日本語の行ではまず当たらない。
/// 辞書が使えなければ false
pub fn clearly_english(text: &str) -> bool {
    let words: Vec<&str> = text
        .split_whitespace()
        .map(|t| t.trim_matches(|c: char| !c.is_ascii_alphabetic()))
        .filter(|t| t.len() >= 2 && t.chars().all(|c| c.is_ascii_alphabetic() || c == '\''))
        .collect();
    words.len() >= 4
        && words.iter().filter(|w| crate::spell::known(w) == Some(true)).count() * 10 >= words.len() * 7
}

/// 英語の行の中の、K2 が日本語と見た所（K2 の英語の行の外）にある OCR の語を外す（英語の OCR が日本語の字を読んだ
/// 物: 「の動き）」→「ON)」。2026-11-16）。英語の行と行の間の 1 字の語・記号だけの語（アイコン）も外す。行のほかの語が K2 の英語の行の上にあるときだけ。外したあと、行の頭に
/// 残った記号だけの語（「.」）も、K2 の英語の行の外なら外す。
fn drop_words_on_japanese(revised: &mut [Vec<ocr::Word>], seen: &[K2Seen]) {
    use crate::k2::decode::Script;
    let inside = |w: &ocr::Word, script: Script| {
        let (cx, cy) = (w.rect.x + w.rect.w / 2, w.rect.y + w.rect.h / 2);
        seen.iter()
            .any(|s| s.script == script && cx >= s.rect.x && cx < s.rect.x + s.rect.w && cy >= s.rect.y && cy < s.rect.y + s.rect.h)
    };
    for ws in revised.iter_mut() {
        if !ws.iter().any(|w| !w.text.is_empty() && inside(w, Script::Latin)) {
            continue;
        }
        // K2 の日本語の区間ごとに: そこにある語に、3 字以上の辞書の語か数字があれば、K2 の見誤り（英語の名前・版の番号を
        // 日本語と見た: 「Office worker」「(1.042 R SDk)」）として残す。どれも無い（「ON)」のような短い字と記号だけ）なら外す
        let mut dropped = false;
        for s in seen.iter().filter(|s| s.script == Script::Japanese) {
            let on = |w: &ocr::Word| {
                let (cx, cy) = (w.rect.x + w.rect.w / 2, w.rect.y + w.rect.h / 2);
                !w.text.is_empty()
                    && cx >= s.rect.x
                    && cx < s.rect.x + s.rect.w
                    && cy >= s.rect.y
                    && cy < s.rect.y + s.rect.h
                    && !inside(w, Script::Latin)
            };
            let english = ws.iter().filter(|w| on(w)).any(|w| {
                let letters: String = w.text.chars().filter(|c| c.is_ascii_alphabetic()).collect();
                w.text.chars().any(|c| c.is_ascii_digit())
                    || (letters.len() >= 3 && crate::spell::known(&letters) != Some(false))
            });
            if english {
                continue;
            }
            for w in ws.iter_mut().filter(|w| on(w)) {
                w.text.clear();
                dropped = true;
            }
        }
        if dropped {
            for w in ws.iter_mut().filter(|w| !w.text.is_empty()) {
                if w.text.chars().any(char::is_alphanumeric) || inside(w, Script::Latin) {
                    break;
                }
                w.text.clear();
            }
        }
        // K2 の英語の行と行の間（どの英語の行にも乗らない所）にある英字 1 字の語で、同じ行の左にも右にも英語の行の
        // 語がある物は、アイコンを字に読んだ物（「Take [鉛筆] Red Marker?」の鉛筆を「Z」。2026-11-16）。a・A・I・記号・
        // 数字は残す（行の頭や終わりの 1 字・記号は、本物のことが多い）
        let latin: Vec<bool> = ws.iter().map(|w| !w.text.is_empty() && inside(w, Script::Latin)).collect();
        for k in 0..ws.len() {
            let t = &ws[k].text;
            let lone = t.chars().count() == 1
                && t.chars().all(|c| c.is_alphabetic() && !matches!(c, 'a' | 'A' | 'I'))
                && !latin[k]
                && latin[..k].iter().any(|&l| l)
                && latin[k + 1..].iter().any(|&l| l);
            if lone {
                ws[k].text.clear();
            }
        }
    }
}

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
        .filter(|(_, s)| s.script == Script::Latin && on_tilted_line(s, r))
        .map(|(i, s)| (rect_area(clip(s.rect, r)), i))
        .filter(|(a, _)| *a > 0 && a * 2 >= rect_area(r))
        .max_by_key(|(a, _)| *a)
        .map(|(_, i)| i)
}

/// 傾いた K2 の行（6 度以上）なら、その字の面。傾いていない行・四隅の無い行は None
fn tilted_plane(s: &K2Seen) -> Option<(crate::geom::LineGeometry, crate::geom::TextPlane)> {
    let g = s.geometry?;
    g.plane().filter(|p| p.along[1].abs() >= 0.1).map(|p| (g, p))
}

/// 傾いた K2 の行の字の帯の上に、`r` の真ん中があるか。傾いた長い行の外接矩形は広く、行から離れた別の札も
/// 中に入る（図の斜めの線に沿った字と、まわりの札が 728×275 の 1 つの文になった）。傾いていない行・四隅の無い行は true
fn on_tilted_line(s: &K2Seen, r: Rect) -> bool {
    let Some((g, plane)) = tilted_plane(s) else { return true };
    let across = |p: [f32; 2]| plane.to_local(p)[1];
    let y = across([r.x as f32 + r.w as f32 / 2.0, r.y as f32 + r.h as f32 / 2.0]);
    let edges = g.quad.0.map(across);
    y >= edges.iter().copied().fold(f32::INFINITY, f32::min) && y <= edges.iter().copied().fold(f32::NEG_INFINITY, f32::max)
}

/// 同じ K2 の英語の行に乗っている OCR の行を、左から 1 つにつなぐ。Windows の OCR は、引用符のあとの空白などで 1 行を
/// 2 つに分けることがある（「…New World!"」と「In the alley…」）。分かれたまま訳すと、文の途中で切れた訳が隣や下の行に
/// 重なって出る。K2 は、x 高さ 1 つぶんより広い隙間ではつながないので、同じ行に並んだ別の札はつながない。
/// K2 が 1 本にした行でも、切れ端の間に面の境目がある所（`apart(左, 右)`。横に並んだタブ）はつながない。
pub fn join_on_k2_lines(
    lines: Vec<ocr::Line>,
    seen: &[K2Seen],
    apart: &dyn Fn(&ocr::Line, &ocr::Line) -> bool,
) -> (Vec<ocr::Line>, usize) {
    let (lines, joined) = pieces_on_k2_lines(lines, seen, apart);
    (lines.into_iter().map(|(_, l)| l).collect(), joined)
}

/// `join_on_k2_lines` と同じ。行ごとに、乗っている K2 の行の番号も返す
#[allow(clippy::type_complexity)]
fn pieces_on_k2_lines(
    lines: Vec<ocr::Line>,
    seen: &[K2Seen],
    apart: &dyn Fn(&ocr::Line, &ocr::Line) -> bool,
) -> (Vec<(Option<usize>, ocr::Line)>, usize) {
    if seen.is_empty() {
        return (lines.into_iter().map(|l| (None, l)).collect(), 0);
    }
    let mut out: Vec<(Option<usize>, ocr::Line)> = Vec::new();
    let mut sorted: Vec<(Option<usize>, ocr::Line)> =
        lines.into_iter().map(|l| (hint_index(seen, l.rect), l)).collect();
    sorted.sort_by_key(|(_, l)| (l.rect.x, l.rect.y));
    let mut joined = 0;
    for (k, l) in sorted {
        // 同じ K2 の行の、いちばん右の切れ端（左から並べているので、最後の物）
        match out.iter_mut().rev().find(|(j, _)| k.is_some() && *j == k).filter(|(_, a)| !apart(a, &l)) {
            Some((_, a)) => {
                a.text = format!("{} {}", a.text.trim_end(), l.text.trim_start());
                a.rect = ocr::union(a.rect, l.rect);
                joined += 1;
            }
            None => out.push((k, l)),
        }
    }
    (out, joined)
}

/// 1 行が 2 つに分かれた所をつなぐ: 同じ K2 の行に乗る切れ端・画素で続く切れ端・小文字で続く切れ端。戻り値はつないだ数も
fn join_rows(lines: Vec<ocr::Line>, seen: &[K2Seen], px: &[u8], area: Rect) -> (Vec<ocr::Line>, usize) {
    let apart = |a: &ocr::Line, b: &ocr::Line| faces_apart(px, area, a, b);
    let (lines, on_k2) = pieces_on_k2_lines(lines, seen, &apart);
    // あとの 2 つは水平の行の決まり（同じ高さに並ぶか、隙間が行の高さの何倍か）。傾いた行の切れ端を囲む箱は行の
    // 何倍も高く、遠くの札まで続きに見えるので、傾いた K2 の行に乗る物は入れない
    // （つなぐ前の切れ端で決めた行の番号で見る。つないだ箱の真ん中は、行の帯から外れることがある）
    let (tilted, lines): (Vec<_>, Vec<_>) =
        lines.into_iter().partition(|(k, _)| k.is_some_and(|k| tilted_plane(&seen[k]).is_some()));
    let lines = lines.into_iter().map(|(_, l)| l).collect();
    let (lines, by_px) = join_by_pixels(lines, px, area);
    let (mut lines, by_case) = ocr::join_row_continuations(lines, &apart);
    if !tilted.is_empty() {
        lines.extend(tilted.into_iter().map(|(_, l)| l));
        lines.sort_by_key(|l| (l.rect.y + l.rect.h / 2, l.rect.x));
    }
    (lines, on_k2 + by_px + by_case)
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
    // 上限は帯の高さ。ただし等幅の書体は語の間が帯の高さを超える（Z.A.T.O. 2026-11-16: 語の間 25〜31 px、帯 22〜27 px）
    // ので、その行のふつうの隙間の 1.3 倍までは認める
    between <= (2.2 * normal).min((band as f32).max(1.3 * normal))
}

/// 画面の座標の 2 つの切れ端（`a` が左、`b` が右）の間に、面の境目があるか（`ocr::face_boundary`。設計 wave3 §1.1）。
/// `px` は `area` の絵。
pub fn faces_apart(px: &[u8], area: Rect, a: &ocr::Line, b: &ocr::Line) -> bool {
    // 列や札の間の広い空白は、右の段がたまたま小文字で始まっても越えない。
    if ocr::separate_runs(a, b) {
        return true;
    }
    // 右の切れ端が小文字の語で始まるなら、文の続き（札・タブの名前は大文字で始まる）。地が変わっても切らない
    // （flashback の台詞「… that / represents the city the most.」）
    if b.text.trim_start_matches(|c: char| !c.is_alphanumeric()).starts_with(char::is_lowercase) {
        return false;
    }
    let local = |r: Rect| Rect { x: r.x - area.x, y: r.y - area.y, ..r };
    let em = ocr::em_of(&a.text, a.rect.h).max(ocr::em_of(&b.text, b.rect.h));
    let advance = ocr::advance_of(&format!("{} {}", a.text, b.text), a.rect.w + b.rect.w + em as i32 / 2);
    let wide = crate::lang::mostly_wide(&a.text) || crate::lang::mostly_wide(&b.text);
    ocr::face_boundary_in(px, area.w.max(0) as usize, local(a.rect), local(b.rect), em, advance, wide)
}

/// 重なった層の字（2026-11-15）: ふつうの画面で、2 つの文の行の箱が大きく重なることはない。重なっていれば別の層
/// （半透明の暗い板の下の字と、その上の説明・吹き出し・ポップアップ）で、OCR は両方を拾う。はっきりした方（字と地の明るさの
/// 差が 1.5 倍以上・25 以上大きい）だけを残す。差が小さければ両方残す（どちらが手前か分からない）。あわせて、近くにある
/// 同じ文（OCR と R1 が、傾いた手書きの語を少しずれた所で別々に読んだ物）を 1 つにする（後の物を捨てる。OCR の行が先）。
/// `px` は `area` の絵（BGRA）、行は画面の座標。戻り値は残した行と、捨てた数。
pub fn drop_hidden_layers(lines: Vec<ocr::Line>, px: &[u8], area: Rect) -> (Vec<ocr::Line>, usize) {
    let pw = area.w.max(0) as usize;
    let ph = if pw == 0 { 0 } else { px.len() / 4 / pw };
    // 字と地の明るさの差: 行の箱のうち、相手の箱 `not` に入らない所の明るさの、中央値から上の 3% の点・下の 3% の点への
    // 遠い方（重なった箱は、お互いの字の画素を含むので、重ならない所で比べる）
    let contrast = |r: Rect, not: Rect| -> f32 {
        let (x0, y0) = ((r.x - area.x).max(0) as usize, (r.y - area.y).max(0) as usize);
        let (x1, y1) = (((r.x + r.w - area.x).max(0) as usize).min(pw), ((r.y + r.h - area.y).max(0) as usize).min(ph));
        if x1 <= x0 || y1 <= y0 {
            return 0.0;
        }
        let inside = |x: usize, y: usize| {
            let (sx, sy) = (x as i32 + area.x, y as i32 + area.y);
            sx >= not.x && sx < not.x + not.w && sy >= not.y && sy < not.y + not.h
        };
        let step = ((x1 - x0) * (y1 - y0) / 4000).max(1);
        let mut v: Vec<u8> = (y0..y1)
            .flat_map(|y| (x0..x1).map(move |x| (x, y)))
            .step_by(step)
            .filter(|&(x, y)| !inside(x, y))
            .map(|(x, y)| {
                let i = (y * pw + x) * 4;
                ((px[i] as u32 * 29 + px[i + 1] as u32 * 150 + px[i + 2] as u32 * 77) >> 8) as u8
            })
            .collect();
        if v.len() < 16 {
            return f32::NAN; // ほとんど相手の箱の中: 比べられない
        }
        v.sort_unstable();
        let at = |q: f32| v[((v.len() - 1) as f32 * q).round() as usize] as f32;
        (at(0.97) - at(0.5)).max(at(0.5) - at(0.03))
    };
    let key =
        |t: &str| t.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect::<String>();
    let mut drop = vec![false; lines.len()];
    for i in 0..lines.len() {
        for j in 0..lines.len() {
            if i == j || drop[i] || drop[j] {
                continue;
            }
            let (a, b) = (lines[i].rect, lines[j].rect);
            let inter = ((a.x + a.w).min(b.x + b.w) - a.x.max(b.x)).max(0) as i64
                * ((a.y + a.h).min(b.y + b.h) - a.y.max(b.y)).max(0) as i64;
            let small = ((a.w * a.h).min(b.w * b.h)).max(1) as i64;
            // 下の層: 同じ高さで大きく重なり、自分がはっきり暗い（重ならない所どうしで比べる）。傾いた行は箱が縦に
            // 膨らみ、隣の行の箱と重なるので、箱の真ん中の高さが行の高さの半分より離れていれば、別の行（同じ層）とみる
            let same_height = ((a.y + a.h / 2) - (b.y + b.h / 2)).abs() * 2 <= a.h.min(b.h);
            if same_height && inter * 10 >= small * 3 {
                let (ci, cj) = (contrast(a, b), contrast(b, a));
                if cj >= 1.5 * ci && cj - ci >= 25.0 {
                    drop[i] = true;
                    continue;
                }
            }
            // 二重の読み: 同じ文（3 字以上）が、行の高さ 2 つぶん以内にある。後の物を捨てる
            let near = ((a.x + a.w / 2) - (b.x + b.w / 2)).abs() <= 2 * a.h.max(b.h)
                && ((a.y + a.h / 2) - (b.y + b.h / 2)).abs() <= 2 * a.h.max(b.h);
            if i > j && near {
                let ka = key(&lines[i].text);
                if ka.len() >= 3 && ka == key(&lines[j].text) {
                    drop[i] = true;
                }
            }
        }
    }
    let n = drop.iter().filter(|d| **d).count();
    (lines.into_iter().zip(drop).filter(|(_, d)| !d).map(|(l, _)| l).collect(), n)
}

/// 同じ高さに並ぶ OCR の行のうち、画素で見て隙間がふつうの字の間隔ほどしかなく、間に面の境目の無い物を、左から
/// 1 つにつなぐ（`same_line_by_pixels`・`faces_apart`）。`px` は `area` の絵、行は画面の座標。
pub fn join_by_pixels(lines: Vec<ocr::Line>, px: &[u8], area: Rect) -> (Vec<ocr::Line>, usize) {
    // 左から並べる（上から並べると、左の行より 1 px でも上にある右の切れ端が先に来て、つなげない。Z.A.T.O. 2026-11-16:
    // 「The major Ity … bright」と「1 n fact, it has」）
    let mut sorted = lines;
    sorted.sort_by_key(|l| (l.rect.x, l.rect.y));
    let local = |r: Rect| Rect { x: r.x - area.x, y: r.y - area.y, ..r };
    let mut out: Vec<ocr::Line> = Vec::new();
    let mut joined = 0;
    for l in sorted {
        // 同じ高さで、すぐ左にある行（右端がいちばん近い物）
        let left = out
            .iter_mut()
            .filter(|a| {
                let overlap = (a.rect.y + a.rect.h).min(l.rect.y + l.rect.h) - a.rect.y.max(l.rect.y);
                overlap * 10 >= a.rect.h.min(l.rect.h) * 6 && a.rect.x + a.rect.w <= l.rect.x
            })
            .max_by_key(|a| a.rect.x + a.rect.w);
        if std::env::var_os("KASANE_JOIN_DEBUG").is_some() {
            if let Some(a) = left.as_ref() {
                eprintln!(
                    "[join] 「{}」|「{}」 gap {} px {} apart {}",
                    a.text,
                    l.text,
                    l.rect.x - (a.rect.x + a.rect.w),
                    same_line_by_pixels(px, area.w as usize, local(a.rect), local(l.rect)),
                    faces_apart(px, area, a, &l)
                );
            }
        }
        match left {
            Some(a)
                if l.rect.x - (a.rect.x + a.rect.w) <= 3 * a.rect.h.max(l.rect.h)
                    && same_line_by_pixels(px, area.w as usize, local(a.rect), local(l.rect))
                    && !faces_apart(px, area, a, &l) =>
            {
                // 中国語の切れ端どうしは空白を置かずに（`lang::join_words`）
                a.text = crate::lang::join_words([a.text.trim_end(), l.text.trim_start()]);
                a.rect = ocr::union(a.rect, l.rect);
                joined += 1;
            }
            _ => out.push(l),
        }
    }
    out.sort_by_key(|l| (l.rect.y + l.rect.h / 2, l.rect.x));
    (out, joined)
}

/// OCR の行の文が英語の語として読めるか: 英字 2 字以上の語の半分以上が綴りの辞書の語で、その英字が合わせて 4 字以上あり、
/// 3 字以上の語を含む（模様を字に読んだ物は、辞書に無い並びか 2 字までの切れ端になる）。辞書が使えなければ false。
/// `clearly_english` より緩い: あちらは K2 が日本語と言った行を覆す物、こちらは K2 が何も言わない行を残す物
fn reads_as_words(text: &str) -> bool {
    let words: Vec<&str> = text
        .split(|c: char| !(c.is_ascii_alphabetic() || c == '\''))
        .map(|w| w.trim_matches('\''))
        .filter(|w| w.len() >= 2)
        .collect();
    let known: Vec<&str> = words.iter().copied().filter(|w| crate::spell::known(w) == Some(true)).collect();
    known.len() * 2 >= words.len()
        && known.iter().any(|w| w.len() >= 3)
        && known.iter().map(|w| w.len()).sum::<usize>() >= 4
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
    // K2 が黙っていても、OCR が英語の語として読めた行は本物の字（K2 の見落とし）
    (!other || letters * 2 < shown.len()) && !reads_as_words(&l.text)
}

// A shifted OCR box may still touch a few pixels of the original line.
// Use the same minimum overlap for a move as for a missing OCR result.
fn k2_line_at(lines: &[Rect], core: Rect, n: usize) -> bool {
    lines.iter().any(|k| {
        let c = clip(*k, core);
        c.w * 2 >= core.w.min(k.w) && c.h * 2 >= (core.h / n.max(1) as i32).min(k.h)
    })
}

/// 元の文字の箱 `src`（画面の座標、`lines` 行）に、最後に読んだ回の K2 が字を見たか（`k2_text`）。K2 を使えなかった回
/// （None）と、K2 が見られない大きさの字（1 行の高さが `K2_RESCUE_LINE_H` の外。大きな見出しは K2 が見落とす）は true。
fn k2_may_see(k2_text: Option<&[Rect]>, src: Rect, lines: usize) -> bool {
    let line_h = src.h / lines.max(1) as i32;
    !(K2_RESCUE_LINE_H.0..=K2_RESCUE_LINE_H.1).contains(&line_h)
        || k2_text.is_none_or(|t| t.iter().any(|k| clip(*k, src).w > 0 && clip(*k, src).h > 0))
}

/// 四辺形の外接矩形（px は切り上げ・切り下げ）。
pub(crate) fn quad_bounds(q: &[[f32; 2]; 4]) -> Rect {
    let (x0, x1) = (q.iter().map(|p| p[0]).fold(f32::MAX, f32::min), q.iter().map(|p| p[0]).fold(f32::MIN, f32::max));
    let (y0, y1) = (q.iter().map(|p| p[1]).fold(f32::MAX, f32::min), q.iter().map(|p| p[1]).fold(f32::MIN, f32::max));
    let (x0, y0) = (x0.floor() as i32, y0.floor() as i32);
    Rect { x: x0, y: y0, w: x1.ceil() as i32 - x0, h: y1.ceil() as i32 - y0 }
}

/// 読む係（窓ごとの OCR のスレッド）が回をまたいで覚えておく物（設計 wave3 §1）。
#[derive(Default)]
pub struct ReadMemo {
    // Regions of this OCR input whose old reading may be stale.
    rechecks: Vec<Rect>,
    // Only digits seen on the just-edited line. Never a Sure verdict.
    edited_digits: Vec<edit::DigitRead>,
    /// この窓で、2 人の読みが合った語（小文字・英数字だけ）。食い違ったときの辞書（UI の語の表はまだ無い）
    pub agreed: HashSet<String>,
    /// 前の回に R1 で読んだ行の読み（行の位置と画素の指紋 → 読み）。画素の変わっていない行は読み直さない
    cache: HashMap<u64, crate::k2::Reading>,
    /// 前の回に、OCR の語が全部 R1 と合った行の読み（行のだいたいの位置と OCR の語の文 → 読みと、ベースラインの左端の x）。
    /// 少し揺れる画面（画素は変わるが字は同じ）で、OCR が同じ語を同じ所に読めば、R1 で読み直さない
    agreed_lines: HashMap<u64, (crate::k2::Reading, f32)>,
    /// `agreed_lines` の行のだいたいの位置だけの指紋（`soft_key` に語を渡さない物）
    agreed_at: HashSet<u64>,
    /// この回に、OCR を待つ間に R1 で読んで `cache` に入れた行の数（`read_ahead`）
    ahead: usize,
}

/// OCR を待つ間に R1 で先に読んでよい行（位置と画素の指紋つき。点数の高い順）: K2 の英語の行は、OCR の結果によらず
/// どれも R1 で読む（`k2_reread_with`）。前の回の読みを使える行（画素が同じ・OCR が同じ語を読めば使い回す所）は除く
fn ahead_lines(
    px: &[u8],
    pw: usize,
    found: &[crate::k2::decode::Line],
    memo: &ReadMemo,
    choose: bool,
) -> Vec<(u64, crate::k2::ReadLine)> {
    use crate::k2::decode::Script;
    let mut lines: Vec<_> = found
        .iter()
        .filter(|l| l.score >= crate::k2::MIN_SCORE && l.script != Script::Japanese)
        .map(|l| (l, quad_bounds(&l.quad_window)))
        .filter(|(_, r)| r.w > 0 && r.h > 0)
        .collect();
    lines.sort_by(|a, b| b.0.score.total_cmp(&a.0.score));
    let mut taken: Vec<Rect> = Vec::new();
    let mut out = Vec::new();
    for (l, core) in lines {
        if taken.iter().any(|t| rect_area(clip(*t, core)) * 2 >= rect_area(core).min(rect_area(*t))) {
            continue; // 同じ行を 2 度見つけた
        }
        taken.push(core);
        if l.script != Script::Latin {
            continue; // ほかの書きの行は、OCR が数を読んだときだけ読む
        }
        let rl = crate::k2::ReadLine::of(l);
        let key = line_key(px, pw, &rl);
        if memo.cache.get(&key).and_then(|r| swap::kept(r, choose)).is_none() && !memo.agreed_at.contains(&soft_key(&rl, &[])) {
            out.push((key, rl));
        }
    }
    out.truncate(K2_MAX_R1);
    out
}

/// K2 の英語の行を、OCR が終わる（`ocr_done`）まで R1 で読む。1 回に `k2::READ_CHUNK` 行ずつで、OCR が終わったら次へ
/// 進まない: 残りは、数の行を先にするいつもの順で読む（`k2_reread_with`）。読めなければ空
fn read_ahead(
    px: &[u8],
    pw: usize,
    found: &[crate::k2::decode::Line],
    memo: &ReadMemo,
    ocr_done: &std::sync::atomic::AtomicBool,
) -> Vec<(u64, crate::k2::Reading)> {
    let over = || ocr_done.load(std::sync::atomic::Ordering::Acquire);
    if over() {
        return Vec::new();
    }
    let ornament = |l: &&crate::k2::decode::Line| reading::enabled() && glyph::ornament(px, pw, quad_bounds(&l.quad_window));
    let found: Vec<_> = found.iter().filter(|l| !ornament(l)).cloned().collect();
    let ph = px.len() / 4 / pw.max(1);
    let mut out = Vec::new();
    for part in ahead_lines(px, pw, &found, memo, crate::panel::choose_reading()).chunks(crate::k2::READ_CHUNK) {
        if over() {
            break;
        }
        let ask: Vec<crate::k2::ReadLine> = part.iter().map(|(_, l)| l.clone()).collect();
        let Some(Ok(read)) = crate::k2::read_wait(px, pw, ph, &ask) else { break };
        out.extend(part.iter().map(|(k, _)| *k).zip(read));
    }
    out
}

/// 行のだいたいの位置（8 px 刻み）と、乗っている OCR の語の文の指紋（`ReadMemo::agreed_lines` の鍵）。
fn soft_key(l: &crate::k2::ReadLine, words: &[&ocr::Word]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let [[x0, y0], [x1, _]] = l.baseline;
    for v in [x0, y0, x1, l.x_height] {
        ((v / 8.0).round() as i32).hash(&mut h);
    }
    for w in words {
        w.text.hash(&mut h);
    }
    h.finish()
}

/// 辞書（`ReadMemo::agreed`）が大きくなりすぎたら空にする語の数
const AGREED_MAX: usize = 4000;

/// 突き合わせ（設計 wave3 §1）の数（判定の記録用）。
#[derive(Debug, Default, Clone, Copy)]
pub struct AlignCount {
    /// 突き合わせた K2 の行
    pub lines: usize,
    /// 合った語
    pub agreed: usize,
    /// 食い違った語（OCR のまま・R1 を採った・辞書で選んだ の合計）
    pub differed: usize,
    /// 食い違って R1 を採った語（確からしさ・短い語）
    pub took_r1: usize,
    /// R1 がかな・漢字の多い行と読み、日本語の行として語を捨てた K2 の行
    pub japanese: usize,
    /// 食い違って辞書の語を選んだ語（どちらの読みでも）
    pub by_dict: usize,
    /// R1 が字を読まなかった OCR の語（K2 の字の芯の外で捨てた物を含む）
    pub no_r1: usize,
    /// 捨てた OCR の語
    pub dropped: usize,
    /// 穴埋めした区間
    pub filled: usize,
    /// 判定器が R1 の側へ替えた区間（設定 `choose_reading`）
    pub chosen: usize,
    /// 合った語の位置合わせ（R1 の列）: R1 の字の真ん中と OCR の箱の真ん中のずれの中央値（片寄り）と、字ごとの、語の
    /// 箱の外へのはみ出しの 9 割の点
    pub pos_p50: f32,
    pub pos_p90: f32,
}

/// 突き合わせで R1 の字を語に割り当てる範囲（語の箱の左右を x 高さの何倍広げるか）
const ALIGN_PAD: f32 = 0.3;
// 食い違いで R1 を採る・穴を埋める確からしさ（align_sure）と、R1 だけの読みを辞書の語なら受け入れる確からしさ（dict_mean。
// 設計 wave3 §5.2）は、R1 の版ごとに `crate::k2::thresholds()`（v3 は 0.9 と 0.6）

/// 正規化した語（空白を除き小文字）。突き合わせの比べ方
fn align_norm(t: &str) -> String {
    t.chars().filter(|c| !c.is_whitespace()).flat_map(char::to_lowercase).collect()
}

/// 辞書の引き方（小文字の英数字だけ。2 字以上の物だけ辞書に入る）
fn dict_key(t: &str) -> String {
    t.chars().filter(|c| c.is_ascii_alphanumeric()).map(|c| c.to_ascii_lowercase()).collect()
}

/// 語 `t` が辞書の語か（突き合わせの決め手）: この画面で合った語（`known`）か、英語の綴りの辞書（`spell`）。端の記号を
/// 除いた語が英字（とアポストロフィ）だけで 2 字以上のときだけ: 数字まじり（綴りの辞書は数字のある語を正しいとみなす:
/// 「mac0S」）・中に記号のある語（記号を除くと別の語になる: 「DI-SS」→ diss）は辞書の語としない。全部大文字の語（略語:
/// 「API」と「APT」）は、綴りの辞書では決めない（この画面で合った語だけ）
fn dict_word(t: &str, known: &dyn Fn(&str) -> bool, spell: &dyn Fn(&str) -> bool) -> bool {
    // 端の、文によくある記号だけを除く（「fir$」の $ のような読み違えた字は除かない: 除くと辞書の語「fir」になる）
    let word = t.trim_matches(|c: char| ".,;:!?'\"()[]\u{2018}\u{2019}\u{201c}\u{201d}".contains(c));
    let letters = word.chars().filter(|c| c.is_alphabetic()).count();
    if letters < 2 || !word.chars().all(|c| c.is_ascii_alphabetic() || c == '\'' || c == '\u{2019}') {
        return false;
    }
    let key = dict_key(word);
    known(&key) || (!word.chars().filter(|c| c.is_alphabetic()).all(char::is_uppercase) && spell(&key))
}

/// 1 本の K2 の行での、OCR の語ごとの突き合わせの決まり（設計 wave3 §1 の手順 1〜3・5）。
#[derive(Clone, Debug, PartialEq)]
pub enum WordCall {
    /// 合った（確か）
    Agreed,
    /// 食い違った。採った文と、どう選んだか（どれも「不確か」）
    Differed { text: String, took_r1: bool, by_dict: bool, digits: bool },
    /// R1 がその区間に字を読まなかった。K2 の字の芯に重なっていれば OCR のまま（不確か）、いなければ捨てる
    NoR1 { drop: bool },
    /// 合った（確か）が、大文字・小文字は R1 に合わせた（文の途中の「IS」「It」→「is」「it」）
    Recased { text: String },
    /// OCR が行の左の端の外の模様を記号として語の頭に付けた（「--*Keep」）: 頭の記号を外した文と、箱の新しい左の端
    Trimmed { text: String, left: i32, took_r1: bool },
    /// OCR が 1 語を割った後ろの切れ端（「1 n」の n）。前の語 `into`（語の番号）が R1 の 1 語になり、この語の箱はそこへ入る
    Joined { into: usize },
}

/// 1 本の K2 の行の突き合わせ（設計 wave3 §1）。`words` はその行に乗る OCR の語（左から）、`r` は R1 が行ぜんぶを
/// 読んだ物（字ごとの x は窓の座標）、`xh` は x 高さ、`core` は K2 の字の芯の x の区間、`covered` は OCR の行が覆う
/// x の区間（穴埋めしない所）、`known` は辞書。戻り値は語ごとの決まりと、穴埋めの区間（文、x の [始め, 終わり)、
/// R1 の字の番号の範囲）。
pub fn align_line(
    words: &[&ocr::Word],
    r: &crate::k2::Reading,
    xh: f32,
    core: (f32, f32),
    covered: &[(i32, i32)],
    known: &dyn Fn(&str) -> bool,
    spell: &dyn Fn(&str) -> bool,
) -> (Vec<WordCall>, Vec<(String, f32, f32, std::ops::Range<usize>)>) {
    let pad = ALIGN_PAD * xh;
    let chars: Vec<char> = r.text.chars().collect();
    // 1. 字ごとに、語の箱を左右 0.3 x 広げた中で、いちばん近い語
    let owner: Vec<Option<usize>> = (0..chars.len())
        .map(|i| {
            let x = *r.xs.get(i)?;
            words
                .iter()
                .enumerate()
                .filter(|(_, w)| x >= w.rect.x as f32 - pad && x < (w.rect.x + w.rect.w) as f32 + pad)
                .map(|(k, w)| (k, (w.rect.x as f32 - x).max(x - (w.rect.x + w.rect.w) as f32).max(0.0)))
                .min_by(|a, b| a.1.total_cmp(&b.1))
                .map(|(k, _)| k)
        })
        .collect();
    let seg = |k: usize| -> (String, f32) {
        let idx: Vec<usize> = (0..chars.len()).filter(|&i| owner[i] == Some(k)).collect();
        let text: String = idx.iter().map(|&i| chars[i]).collect::<String>().trim().to_string();
        let min = idx.iter().filter(|&&i| !chars[i].is_whitespace()).map(|&i| r.conf[i]).fold(1.0f32, f32::min);
        let min = if text.is_empty() { 0.0 } else { min };
        (text, min)
    };
    // 0. 行の左の端（K2 の字の芯）より左にある字でない物（点線の枠・縁の模様）を、OCR が記号として読み、語の頭に
    //    付けた物（「--*Keep」「-imuch」。2026-11-16 クラフトの説明の点線の枠）: 頭の記号を外して比べ、箱は R1 の最初の
    //    字の所からにする（外さないと記号ごと訳され、行の左の端もずれて段落が割れる）。引用符・括弧・@・# は外さない
    let trims: Vec<Option<(String, i32)>> = words
        .iter()
        .enumerate()
        .map(|(k, w)| {
            let (theirs, _) = seg(k);
            let lead = w.text.chars().take_while(|c| !c.is_alphanumeric()).count();
            let junk = lead > 0
                && lead < w.text.chars().count()
                && !w.text.chars().take(lead).all(|c| "\"'([\u{201c}\u{2018}@#".contains(c))
                && (w.rect.x as f32) < core.0 - 0.3 * xh
                && theirs.starts_with(|c: char| c.is_alphanumeric());
            if !junk {
                return None;
            }
            let first = (0..chars.len()).find(|&i| owner[i] == Some(k) && !chars[i].is_whitespace());
            let left = first
                .and_then(|i| r.xs.get(i))
                .map_or(w.rect.x, |&x| ((x - 0.5 * xh).floor() as i32).max(w.rect.x));
            // 記号と字の間が離れているときだけ（箱の左の端から R1 の最初の字まで x 高さの 1.8 倍以上: 点線の枠は字から
            // 離れている）。字に付いた記号（「@名前」「.claude」「-X」、項目の頭の「-」）は、その語の一部
            ((left - w.rect.x) as f32 >= 1.8 * xh).then(|| (w.text.chars().skip(lead).collect(), left))
        })
        .collect();
    let texts: Vec<String> =
        words.iter().zip(&trims).map(|(w, t)| t.as_ref().map_or_else(|| w.text.clone(), |t| t.0.clone())).collect();
    let calls = words
        .iter()
        .enumerate()
        .map(|(k, w)| {
            let (theirs, min) = seg(k);
            let ours = &texts[k];
            if theirs.is_empty() {
                // 5. R1 がこの区間に字を読まなかった: K2 の字の芯に重ならない語（アイコン・模様）は捨てる
                let (x0, x1) = (w.rect.x as f32, (w.rect.x + w.rect.w) as f32);
                return WordCall::NoR1 { drop: x1 <= core.0 || x0 >= core.1 };
            }
            // 2. 空白と大文字小文字を除いて同じ
            if align_norm(ours) == align_norm(&theirs) {
                return match recase(words, k, ours, &theirs, min) {
                    Some(text) => WordCall::Recased { text },
                    None => WordCall::Agreed,
                };
            }
            // 3. 食い違い: (a) 片方だけが辞書の語 (b) R1 が確かで、OCR の語が 3 字以下か記号まじり (c) OCR
            // 数の語の食い違い: どちらかが数の語（英数字の半分以上が数字）。R1 が字を数字と読み違えただけの語（「5quad」）は当たらない
            // 字の数が 2 つ以上違う物は、読み違えた数ではない（K2 の別の行の読み「Digcs.4」と「Squad」）
            let alnum = |t: &str| t.chars().filter(|c| c.is_ascii_alphanumeric()).count() as i32;
            let digits =
                (has_number_word(&theirs) || has_number_word(ours)) && (alnum(&theirs) - alnum(ours)).abs() <= 1;
            let dict = |t: &str| dict_word(t, known, spell);
            let (ours_known, theirs_known) = (dict(ours), dict(&theirs));
            let short = ours.chars().count() <= 3 || ours.chars().any(|c| !c.is_alphanumeric());
            // 字（英数字）は同じで記号だけ違う（R1 が読点・アポストロフィを落とした「Doubts,」→「Doubts」）: OCR のまま。
            // 小さな記号は R1 の方が読み落としやすく、行末の読点は段落のまとめ方を変える
            let same_letters = dict_key(ours) == dict_key(&theirs);
            // OCR が数と読んだ語を、R1 の数でない語に替えない（「10」→「le」・「15」→「IS」・「8K」→「or」。数は §2 の守る
            // 区間で扱う）。OCR がアクセントのある字を読んだ語も替えない（R1 は英語の字だけ: 「Unité」→「Unite」）
            let keep_number = has_number_word(ours) && !has_number_word(&theirs);
            let accented = ours.chars().any(|c| c.is_alphabetic() && !c.is_ascii());
            let (take, by_dict) = if same_letters || keep_number || accented {
                (false, false)
            } else if ours_known != theirs_known {
                (theirs_known, true)
            } else if ours_known {
                // どちらも辞書の語（「and」と「ana」・「for」と「or」）: OCR のまま
                (false, true)
            } else {
                // 1 字だけの R1 の読みは根拠にしない（「Employee's」の「's」を OCR は「s」、R1 は「e」と読んだ）
                (min >= crate::k2::thresholds().align_sure && short && dict_key(&theirs).len() >= 2, false)
            };
            // R1 の文に入れてよいのは英語の字だけ: かな・漢字の印（〓）は落とす（「-jSRAM」と「〓SRAM」→「SRAM」）。
            // 印を残すと、訳す側がそのまま返し、太い「＝」のような字が描かれる
            let theirs: String = theirs.chars().filter(|c| c.is_ascii()).collect::<String>().trim().to_string();
            let take = take && !theirs.is_empty();
            let text = if take { theirs } else { ours.clone() };
            WordCall::Differed { text, took_r1: take, by_dict, digits }
        })
        .collect::<Vec<_>>();
    let calls: Vec<WordCall> = calls
        .into_iter()
        .zip(&trims)
        .map(|(c, t)| match (t, c) {
            (Some((t, left)), WordCall::Agreed) => WordCall::Trimmed { text: t.clone(), left: *left, took_r1: false },
            (Some((_, left)), WordCall::Recased { text }) => WordCall::Trimmed { text, left: *left, took_r1: false },
            (Some((_, left)), WordCall::Differed { text, took_r1, .. }) => {
                WordCall::Trimmed { text, left: *left, took_r1 }
            }
            (_, c) => c,
        })
        .collect();
    let calls = join_split_words(words, calls, &chars, &r.conf, &owner, &|k: &str| known(k) || spell(k), spell);
    // 4. 穴埋め: どの語にも、OCR の行にも当たらない R1 の字の続き（空白で切る）。確からしさの平均が 0.9 以上で、
    //    英字を含み、数字を含まない物（数字は §2 の守る区間で扱う）
    // かな・漢字の印（〓）でも切る（穴に入れるのは英語の字だけ）
    let open = |i: usize| {
        owner[i].is_none()
            && chars[i].is_ascii()
            && r.xs.get(i).is_some_and(|&x| !covered.iter().any(|&(a, b)| x >= a as f32 - pad && x < b as f32 + pad))
    };
    let mut holes = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if !open(i) {
            i += 1;
            continue;
        }
        let start = i;
        while i < chars.len() && open(i) {
            i += 1;
        }
        // 前後の空白を除いた続き
        let run: Vec<usize> = (start..i).collect();
        let (Some(&a), Some(&b)) =
            (run.iter().find(|&&j| !chars[j].is_whitespace()), run.iter().rev().find(|&&j| !chars[j].is_whitespace()))
        else {
            continue;
        };
        let text: String = chars[a..=b].iter().collect();
        let mean = r.conf[a..=b].iter().sum::<f32>() / (b + 1 - a) as f32;
        let th = crate::k2::thresholds();
        // 1 字の語（「A」「I」「a」）も、とても確かで、すぐ右に OCR の語があれば入れる（行の頭の「A reliable …」の A を
        // OCR が読み落とした。2026-11-16）。離れた 1 字はアイコンを読んだ物が多いので入れない
        let lone = matches!(text.as_str(), "A" | "I" | "a")
            && mean >= th.align_sure.max(0.95)
            && covered.iter().any(|&(a, _)| a as f32 >= r.xs[b] && a as f32 - r.xs[b] <= 2.0 * xh);
        if (mean >= th.align_sure || (mean >= th.dict_mean && crate::spell::english_words(&text)))
            && (text.chars().filter(|c| c.is_ascii_alphabetic()).count() >= 2 || lone)
            && !text.chars().any(|c| c.is_ascii_digit())
        {
            holes.push((text, r.xs[a] - 0.5 * xh, r.xs[b] + 0.5 * xh, a..b + 1));
        }
    }
    (calls, holes)
}

/// 字は同じで大文字・小文字だけ違う語を、R1 に合わせるか（Z.A.T.O. 2026-11-16: 等幅の字の「is」「it」「its」を OCR が
/// 「IS」「It」「Its」と読む）。R1 が確か（`align_sure` 以上）で小文字だけの語と読み、OCR の語が 2 字目より後に大文字を
/// 含むか、行の中の前の語が文の終わりでない所で大文字で始まるとき。大文字の語の多い行（見出し・ボタンの「SAVE GAME」）
/// では合わせない。合わせた文を返す
fn recase(words: &[&ocr::Word], k: usize, ours: &str, theirs: &str, min: f32) -> Option<String> {
    let letters = |t: &str| t.chars().filter(|c| c.is_alphabetic()).collect::<Vec<_>>();
    if min < crate::k2::thresholds().align_sure
        || ours == theirs
        || letters(theirs).iter().any(|c| c.is_uppercase())
        || letters(ours).len() != letters(theirs).len()
    {
        return None;
    }
    let caps = words
        .iter()
        .filter(|w| letters(&w.text).len() >= 2 && letters(&w.text).iter().all(|c| c.is_uppercase()))
        .count();
    if caps * 2 >= words.len() {
        return None;
    }
    let inner_capital = letters(ours).iter().skip(1).any(|c| c.is_uppercase());
    let mid_sentence =
        k > 0 && !words[k - 1].text.trim_end_matches(['"', '\'', ')', '\u{201d}']).ends_with(['.', '!', '?', ':']);
    if !(inner_capital || mid_sentence) {
        return None;
    }
    // OCR の語の記号（読点・引用符）は残し、英字だけを R1 の大文字・小文字にする
    let mut lower = letters(theirs).into_iter();
    Some(ours.chars().map(|c| if c.is_alphabetic() { lower.next().unwrap_or(c) } else { c }).collect())
}

/// OCR が 1 語を 2 つ以上に割った所（Z.A.T.O. の等幅の字 2026-11-16: 「1 n」「t 1 mes」「major Ity」「w ith」）を、R1 の
/// 1 語にする。隣り合う語の R1 の字（`owner`）の間に空白が無く、つないだ R1 の字が英字（と語の終わりの記号）だけで
/// 確か（どの字も `align_sure` 以上）、辞書の語で、OCR の切れ端のどれかが語らしくない（数字まじり・辞書にない 2 字以上・
/// a と I 以外の 1 字）とき。切れ端がどれも語なら割らない所（「a way」を R1 が「away」と読んでも、OCR のまま）
fn join_split_words(
    words: &[&ocr::Word],
    mut calls: Vec<WordCall>,
    chars: &[char],
    conf: &[f32],
    owner: &[Option<usize>],
    known: &dyn Fn(&str) -> bool,
    spell: &dyn Fn(&str) -> bool,
) -> Vec<WordCall> {
    let span = |k: usize| -> Option<(usize, usize)> {
        let first = (0..chars.len()).find(|&i| owner[i] == Some(k) && !chars[i].is_whitespace())?;
        let last = (0..chars.len()).rev().find(|&i| owner[i] == Some(k) && !chars[i].is_whitespace())?;
        Some((first, last))
    };
    // 語らしいかは綴りの辞書で（この画面で合った語は使わない: OCR と R1 が同じに読んだ切れ端「Ity」も入っている）
    let word = |k: &str| spell(k);
    let odd = |t: &str| {
        let key = dict_key(t);
        t.chars().any(|c| c.is_ascii_digit())
            || (key.len() >= 2 && !word(&key))
            || (key.len() == 1 && !matches!(key.as_str(), "a" | "i"))
    };
    let sure = crate::k2::thresholds().align_sure;
    let mut k = 0;
    while k < words.len() {
        let Some((start, mut end)) = span(k) else {
            k += 1;
            continue;
        };
        let mut m = k;
        while m + 1 < words.len() {
            let Some((a, b)) = span(m + 1) else { break };
            if a <= end || chars[end + 1..a].iter().any(|c| c.is_whitespace()) {
                break;
            }
            m += 1;
            end = b;
        }
        if m > k {
            let text: String = chars[start..=end].iter().collect();
            let body = text.trim_end_matches(|c: char| ".,;:!?'\")".contains(c));
            let ok = !body.is_empty()
                && body.chars().all(|c| c.is_ascii_alphabetic() || c == '\'' || c == '-')
                && conf[start..=end].iter().all(|&c| c >= sure)
                && known(&dict_key(body))
                && words[k..=m].iter().any(|w| odd(&w.text));
            if ok {
                calls[k] = WordCall::Differed { text, took_r1: true, by_dict: true, digits: false };
                for c in calls.iter_mut().take(m + 1).skip(k + 1) {
                    *c = WordCall::Joined { into: k };
                }
            }
        }
        k = m + 1;
    }
    calls
}

/// R1 の読みから見て、日本語の行か: かな・漢字の印（〓）が 2 字以上続いた所（確からしさ 0.8 以上）を日本語の字に数え、
/// `uia::english_line` と同じ決まり（英字がかな・漢字の 3 倍に届かない）で英語の行でない。離れた 1 字の印（アイコンを
/// 読んだ物が多い: 「▶ Go」→「〓 Go」）は数えない。
fn r1_japanese_line(r: &crate::k2::Reading) -> bool {
    let chars: Vec<char> = r.text.chars().collect();
    let mark = |i: usize| crate::look::typeset::is_ja(chars[i]) && r.conf.get(i).is_some_and(|&c| c >= 0.8);
    let mut text = String::with_capacity(chars.len());
    let mut ja = 0;
    let mut i = 0;
    while i < chars.len() {
        if !mark(i) {
            // 続かない印や、確かでない印は、字に数えない（空白にする）
            text.push(if crate::look::typeset::is_ja(chars[i]) { ' ' } else { chars[i] });
            i += 1;
            continue;
        }
        let start = i;
        while i < chars.len() && mark(i) {
            i += 1;
        }
        if i - start >= 2 {
            ja += i - start;
            text.extend(&chars[start..i]);
        } else {
            text.push(' ');
        }
    }
    ja >= 2 && !crate::uia::english_line(&text)
}

fn mostly_words(r: &crate::k2::Reading, known: &dyn Fn(&str) -> bool) -> bool {
    let th = crate::k2::thresholds();
    let chars: Vec<char> = r.text.chars().collect();
    if chars.len() != r.conf.len() || chars.iter().any(|&c| crate::look::typeset::is_ja(c)) || has_number_word(&r.text)
    {
        return false;
    }
    let (mut good, mut all, mut words) = (0usize, 0usize, 0usize);
    let mut i = 0;
    while i < chars.len() {
        if chars[i].is_whitespace() {
            i += 1;
            continue;
        }
        let start = i;
        while i < chars.len() && !chars[i].is_whitespace() {
            i += 1;
        }
        let letters: String = chars[start..i].iter().filter(|c| c.is_ascii_alphabetic()).collect();
        if letters.is_empty() {
            continue;
        }
        words += 1;
        all += letters.len();
        let mean = r.conf[start..i].iter().sum::<f32>() / (i - start) as f32;
        if mean >= th.align_sure || (letters.len() >= 2 && known(&letters)) {
            good += letters.len();
        }
    }
    words >= 3 && all >= 8 && good * 10 >= all * 7
}

/// 数の語（英数字の半分以上が数字の、空白で区切った語）を含むか。R1 が字の線を数字と読み違えた語（「He1lo」）は当たらない
fn has_number_word(text: &str) -> bool {
    text.split_whitespace().any(|w| {
        let alnum = w.chars().filter(|c| c.is_ascii_alphanumeric()).count();
        let digits = w.chars().filter(|c| c.is_ascii_digit()).count();
        digits > 0 && digits * 2 >= alnum
    })
}

/// R1 の字の範囲 `range` を、空白で区切った語にする。語の箱は OCR の箱と同じ形: 左右は字の位置の 0.5 x 高さ外
/// （`xclip` の中に収める）、上はベースライン `base` から 1.4 x（大文字の高さ）、下はベースライン（下に出る字があれば
/// 0.4 x 下）。K2 の行の外接矩形は字の上下に余白があり、その箱のすぐ上・下で地を見ると札の外の縁にかかる。
fn r1_words(
    r: &crate::k2::Reading,
    range: std::ops::Range<usize>,
    xh: f32,
    base: [[f32; 2]; 2],
    xclip: (f32, f32),
) -> Vec<ocr::Word> {
    let chars: Vec<char> = r.text.chars().collect();
    let end = range.end.min(chars.len()).min(r.xs.len());
    let mut words = Vec::new();
    let mut i = range.start;
    while i < end {
        if chars[i].is_whitespace() {
            i += 1;
            continue;
        }
        let start = i;
        while i < end && !chars[i].is_whitespace() {
            i += 1;
        }
        let (x0, x1) = ((r.xs[start] - 0.5 * xh).max(xclip.0), (r.xs[i - 1] + 0.5 * xh).min(xclip.1));
        let text: String = chars[start..i].iter().collect();
        let [[bx0, by0], [bx1, by1]] = base;
        let mid = (x0 + x1) / 2.0;
        let y = if (bx1 - bx0).abs() < 1.0 { by0 } else { by0 + (by1 - by0) * (mid - bx0) / (bx1 - bx0) };
        let down = if text.chars().any(|c| "gjpqy,;".contains(c)) { 0.4 * xh } else { 0.0 };
        let (top, bottom) = ((y - 1.4 * xh).floor() as i32, (y + down).ceil() as i32);
        let rect = Rect { x: x0.floor() as i32, y: top, w: ((x1 - x0).ceil() as i32).max(1), h: (bottom - top).max(1) };
        words.push(ocr::Word { text, rect, sure: false });
    }
    words
}

/// 穴埋めの語のうち、OCR の行の語と語の間で読み落とした物（「turret side walls」の「side」）を、その行の語の並び
/// `revised` に入れる（別の行にすると、つなぐときに行の終わりに付き、語の順が崩れる）。行の外の語を返す。
/// 入れた語は終わりに足すだけにする: OCR の 1 行に K2 の行が 2 本以上乗ると、次の行が覚えている語の番号で直すので、
/// ここで並べ替えると別の語を直す。並べるのは、K2 の行を全部見た後に 1 回（`in_reading_order`）。
fn fill_lines(read: &[ocr::Line], revised: &mut [Vec<ocr::Word>], words: Vec<ocr::Word>) -> Vec<ocr::Word> {
    let mut outside = Vec::new();
    for w in words {
        let cx = w.rect.x + w.rect.w / 2;
        let host = read.iter().enumerate().find(|(i, o)| {
            let v = (o.rect.y + o.rect.h).min(w.rect.y + w.rect.h) - o.rect.y.max(w.rect.y);
            let ws = &revised[*i];
            v * 10 >= o.rect.h.min(w.rect.h) * 6
                && ws.iter().any(|f| f.rect.x < cx)
                && ws.iter().any(|l| l.rect.x + l.rect.w > cx)
        });
        match host {
            Some((i, _)) => revised[i].push(w),
            None => outside.push(w),
        }
    }
    outside
}

/// 語を入れた行（元の `words` より語の増えた行）の語を、左から並べる。
fn in_reading_order(words: &[Vec<ocr::Word>], revised: &mut [Vec<ocr::Word>]) {
    for (_, r) in words.iter().zip(revised).filter(|(w, r)| r.len() > w.len()) {
        r.sort_by_key(|w| w.rect.x);
    }
}

/// R1 だけで読んだ語（`r1_words`）を、語の間に面の境目がある所で別の札（OCR の行と同じ形）に切る（設計 wave3 §1.1。
/// K2 がタブ 3 つを 1 本の行に見つけ、R1 が「Game Controls Multiplayer」と読んだ）。
fn r1_labels(px: &[u8], pw: usize, words: Vec<ocr::Word>) -> Vec<ocr::Line> {
    ocr::split_at_faces(px, pw, words)
        .into_iter()
        .map(|part| ocr::Line {
            text: part.iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" "),
            rect: part.iter().skip(1).fold(part[0].rect, |a, w| ocr::union(a, w.rect)),
        })
        .collect()
}

/// R1 に渡す行の、位置と画素の指紋（同じ所の同じ画素なら、前の回の読みを使う）。
fn line_key(px: &[u8], pw: usize, l: &crate::k2::ReadLine) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let [[x0, y0], [x1, y1]] = l.baseline;
    for v in [x0, y0, x1, y1, l.x_height * 4.0] {
        (v.round() as i32).hash(&mut h);
    }
    // 正面に直すときに見る所（ベースラインの 1.55 x 上〜0.6 x 下）の画素
    let ph = px.len() / 4 / pw.max(1);
    let (top, bottom) = (y0.min(y1) - 1.6 * l.x_height, y0.max(y1) + 0.7 * l.x_height);
    let (ya, yb) = ((top.floor().max(0.0) as usize).min(ph), (bottom.ceil().max(0.0) as usize).min(ph));
    let (xa, xb) = ((x0.min(x1).floor().max(0.0) as usize).min(pw), (x0.max(x1).ceil().max(0.0) as usize).min(pw));
    for y in ya..yb {
        px[(y * pw + xa) * 4..(y * pw + xb) * 4].hash(&mut h);
    }
    h.finish()
}

/// M8: K2（NPU）で窓の中身の行を見つけ、R1（NPU）で英語の行を読む。
/// - OCR が読んだ行は、OCR の語と R1 の字を位置で突き合わせる（設計 wave3 §1。`align_line`）: 合った語は確か、
///   食い違った語は 1 つを選んで不確か、R1 にしか無い字は穴埋め、R1 が何も読まず K2 の字の芯の外の語は捨てる
/// - OCR の行と重ならない英語の行（模様の上の字・飾りの字・小さな札）は、R1 の読みが確かなら足し、そうでなければ
///   切り出して OCR で読む
/// - 数を含む行は、2 人の数を比べる（設計 wave3 §2）
///
/// 画素の変わっていない行は、前の回の R1 の読みを使う（`memo`）。座標は `px`（`area` の大きさ）の中。K2 が開いていない・
/// ほかの窓が使っている途中なら None（次の OCR の回に）。記録の詳しさは文字を含まない。
pub fn k2_reread(
    engine: &Ocr,
    px: &[u8],
    area: Rect,
    read: &[ocr::Line],
    words: &[Vec<ocr::Word>],
    memo: &mut ReadMemo,
) -> Option<K2Read> {
    k2_reread_with(engine, px, area, read, words, memo, None)
}

/// `k2_reread` と同じ。`detected` は、先に（OCR と同時に）済ませた K2 の行の検出（`k2::detect_wait` の結果）。
/// None なら、ここで検出する。
#[allow(clippy::type_complexity)]
pub fn k2_reread_with(
    engine: &Ocr,
    px: &[u8],
    area: Rect,
    read: &[ocr::Line],
    words: &[Vec<ocr::Word>],
    memo: &mut ReadMemo,
    detected: Option<Option<Result<(Vec<crate::k2::decode::Line>, crate::k2::Timing), String>>>,
) -> Option<K2Read> {
    use crate::k2::decode::Script;
    let started = Instant::now();
    let choose = crate::panel::choose_reading();
    let pw = area.w as usize;
    let detected = match detected {
        Some(d) => d,
        None => crate::k2::detect_wait(px, pw, area.h as usize),
    };
    let (mut found, t) = match detected? {
        Ok(r) => r,
        Err(e) => {
            return Some(K2Read {
                extra: Vec::new(),
                seen: Vec::new(),
                support: None,
                detail: format!("error={e}"),
                numbers: Vec::new(),
                r1_down: true,
                revised: None,
            })
        }
    };
    if reading::enabled() {
        found.retain(|l| l.score < K2_SUPPORT_SCORE || !glyph::ornament(px, pw, quad_bounds(&l.quad_window)));
    }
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
    // OCR の語の場所（行の番号・語の番号）
    let all_words: Vec<(usize, usize, &ocr::Word)> =
        words.iter().enumerate().flat_map(|(i, ws)| ws.iter().enumerate().map(move |(j, w)| (i, j, w))).collect();
    // R1 で読む行（日本語でない K2 の行。点数の高い順、同じ行を 2 度見つけた物は 1 つに）:
    //   (行, 外接矩形, 乗っている OCR の語, 数を比べる物, 突き合わせるか, 読み落とし)
    struct Todo<'a> {
        line: &'a crate::k2::decode::Line,
        core: Rect,
        on: Vec<(usize, usize, &'a ocr::Word)>,
        number: Option<(NumberCheck, bool, bool)>,
        align: bool,
        missed: Option<Rect>,
        reading: Option<crate::k2::Reading>,
        key: u64,
        soft: u64,
    }
    let mut todo: Vec<Todo> = Vec::new();
    let mut by_score: Vec<_> = lines.iter().filter(|l| l.script != Script::Japanese).collect();
    by_score.sort_by(|a, b| b.score.total_cmp(&a.score));
    for l in by_score {
        let core = quad_bounds(&l.quad_window);
        if core.w <= 0 || core.h <= 0 {
            continue;
        }
        if todo.iter().any(|c| rect_area(clip(c.core, core)) * 2 >= rect_area(core).min(rect_area(c.core))) {
            continue; // 同じ行を 2 度見つけた
        }
        // 乗っている語: 中心が K2 の行の左右の中にあり、高さが 6 割以上重なる物
        let mut on: Vec<(usize, usize, &ocr::Word)> = all_words
            .iter()
            .copied()
            .filter(|(_, _, w)| {
                let cx = w.rect.x + w.rect.w / 2;
                let v = (w.rect.y + w.rect.h).min(core.y + core.h) - w.rect.y.max(core.y);
                cx >= core.x && cx < core.x + core.w && v * 10 >= w.rect.h.min(core.h) * 6
            })
            .collect();
        on.sort_by_key(|(_, _, w)| w.rect.x);
        // 数: 乗っている OCR の語に数の語がある・OCR の語が覆っていない字の画素がある行は、数を比べる（設計 wave3 §2。
        // OCR が数をまるごと読み落とすことがある: 語の覆っていない区間も数の語と同じに扱い、R1 がそこに数字を読めば守る）
        let number = if on.is_empty() {
            None
        } else {
            let texts: Vec<&str> = on.iter().map(|(_, _, w)| w.text.as_str()).collect();
            let marks = number_words(&texts);
            let covered: Vec<(i32, i32)> = on.iter().map(|(_, _, w)| (w.rect.x, w.rect.x + w.rect.w)).collect();
            let unread: Vec<Rect> = line_holes(px, pw, core, &covered, l.x_height_window)
                .into_iter()
                .map(|(a, b)| Rect { x: a, y: core.y, w: b - a, h: core.h })
                .collect();
            (marks.iter().any(|m| *m) || !unread.is_empty()).then(|| {
                let lookalike = texts.iter().zip(&marks).any(|(t, m)| *m && !t.chars().any(|c| c.is_ascii_digit()));
                // 数と単位だけの行（「100%」「45/min」）は、ふつうは訳さない: R1 の枠が余ったときだけ読む
                let value = unread.is_empty() && ocr::value_only(&texts.join(" "));
                let check = NumberCheck {
                    line: core,
                    words: on
                        .iter()
                        .zip(&marks)
                        .filter(|(_, m)| **m)
                        .map(|((_, _, w), _)| w.rect)
                        .chain(unread)
                        .collect(),
                    verdict: NumberVerdict::Unread,
                    ocr: texts.join(" "),
                    r1: None,
                };
                (check, lookalike, value)
            })
        };
        // 読み落とし: 英語の行で、OCR のどの行とも重ならない物（OCR に見せる切り出しは、左右 1 x・上下 0.6 x 広げる）
        let missed = (l.script == Script::Latin && on.is_empty() && !read.iter().any(|o| overlaps(o.rect, core)))
            .then(|| {
                let pad = l.x_height_window.max(4.0);
                clip(
                    Rect {
                        x: (core.x as f32 - pad) as i32,
                        y: (core.y as f32 - 0.6 * pad) as i32,
                        w: (core.w as f32 + 2.0 * pad).ceil() as i32,
                        h: (core.h as f32 + 1.2 * pad).ceil() as i32,
                    },
                    bounds,
                )
            })
            .filter(|roi| roi.w >= 8 && roi.h >= 6);
        let align = l.script == Script::Latin && missed.is_none();
        if number.is_none() && !align && missed.is_none() {
            continue;
        }
        let rl = crate::k2::ReadLine::of(l);
        let key = line_key(px, pw, &rl);
        let soft = soft_key(&rl, &on.iter().map(|(_, _, w)| *w).collect::<Vec<_>>());
        // 画素が同じ行は前の読み。画素は違っても、前に全部合った行で OCR が同じ語を読んだら、前の読みをずらして使う
        let reading = memo.cache.get(&key).and_then(|r| swap::kept(r, choose)).or_else(|| {
            if memo.rechecks.iter().any(|r| overlaps(*r, core)) { return None; }
            let (r, x0) = memo.agreed_lines.get(&soft).filter(|_| !on.is_empty())?;
            let dx = rl.baseline[0][0] - x0;
            Some(crate::k2::Reading { xs: r.xs.iter().map(|x| x + dx).collect(), ..swap::kept(r, choose)? })
        });
        todo.push(Todo { line: *l, core, on, number, align, missed, reading, key, soft });
    }
    // R1 の枠（前の回の読みを使える行は数えない）: 数の行 → 読み落とし → 突き合わせだけの行 → 数と単位だけの行の順
    let rank = |d: &Todo| match (&d.number, d.missed) {
        (Some((_, _, false)), _) => 0,
        (_, Some(_)) => 1,
        (None, None) => 2,
        (Some((_, _, true)), None) => 3,
    };
    let mut order: Vec<usize> = (0..todo.len()).collect();
    order.sort_by_key(|&i| rank(&todo[i]));
    let mut ask_idx = Vec::new();
    for i in order {
        if todo[i].reading.is_none() && ask_idx.len() < K2_MAX_R1 {
            ask_idx.push(i);
        }
    }
    let ahead = std::mem::take(&mut memo.ahead);
    let cached = todo.iter().filter(|d| d.reading.is_some()).count().saturating_sub(ahead);
    let ask: Vec<crate::k2::ReadLine> = ask_idx.iter().map(|&i| crate::k2::ReadLine::of(todo[i].line)).collect();
    let r1_started = Instant::now();
    let mut r1_ms = 0.0;
    // R1: Some(true) 読めた・Some(false) 読めなかった（エラー）・None R1 が無い
    let r1_ok = if ask.is_empty() {
        crate::k2::can_read_now()
    } else {
        match crate::k2::read_wait(px, pw, area.h as usize, &ask) {
            Some(Ok(readings)) => {
                r1_ms = r1_started.elapsed().as_secs_f64() * 1000.0;
                for (&i, r) in ask_idx.iter().zip(readings) {
                    todo[i].reading = Some(r);
                }
                Some(true)
            }
            Some(Err(_)) => Some(false),
            None => None,
        }
    };
    let r1_down = r1_ok == Some(false);
    if r1_ok.is_none() {
        // R1 が無い: 前の回の読みも使わない（前と同じく OCR の読みだけ）
        todo.iter_mut().for_each(|d| d.reading = None);
    }
    memo.cache = todo.iter().filter_map(|d| Some((d.key, d.reading.clone()?))).collect();
    // 数を比べる（読めなかった行の数は `Unread` のまま。R1 が無ければ数は確かめない: 前と同じく OCR の読みで描く）
    let mut numbers: Vec<NumberCheck> = Vec::new();
    if r1_ok.is_some() {
        for d in &mut todo {
            if let Some((mut check, lookalike, value)) = d.number.take() {
                if let Some(r) = &d.reading {
                    check.verdict = compare_numbers(&check.ocr, lookalike, r);
                    check.r1 = Some(r.without_logits());
                } else if value && !r1_down {
                    continue; // 数と単位だけの行で、枠が足りずに読まなかった: 確かめない（OCR の読みのまま）
                }
                numbers.push(check);
            }
        }
    }
    // 突き合わせ（設計 wave3 §1）: 合った語を先に辞書に入れてから、食い違いを選ぶ
    let mut revised: Vec<Vec<ocr::Word>> = words.to_vec();
    let mut count_align = AlignCount::default();
    let mut extra = Vec::new();
    let (mut offsets, mut outside): (Vec<f32>, Vec<f32>) = (Vec::new(), Vec::new());
    if memo.agreed.len() > AGREED_MAX {
        memo.agreed.clear();
    }
    // 行ごとの、突き合わせる語・x 高さ・K2 の字の芯・OCR の行が覆う区間
    let inputs: Vec<Option<(Vec<&ocr::Word>, f32, (f32, f32), Vec<(i32, i32)>)>> = todo
        .iter()
        .map(|d| {
            d.reading.as_ref().filter(|_| d.align)?;
            let xh = d.line.x_height_window;
            let ws: Vec<&ocr::Word> = d.on.iter().map(|(_, _, w)| *w).collect();
            // K2 の字の芯（四辺形は左右に x 高さの半分の余白を含む）
            let core = (d.core.x as f32 + 0.5 * xh, (d.core.x + d.core.w) as f32 - 0.5 * xh);
            // OCR の語が覆う区間（行ではなく語: 行の中の語と語の間で読み落とした語も穴埋めする。語の箱が無い行は行ごと）
            let covered: Vec<(i32, i32)> = read
                .iter()
                .zip(words.iter().map(Some).chain(std::iter::repeat(None)))
                .filter(|(o, _)| {
                    let v = (o.rect.y + o.rect.h).min(d.core.y + d.core.h) - o.rect.y.max(d.core.y);
                    v * 10 >= o.rect.h.min(d.core.h) * 6
                })
                .flat_map(|(o, ws)| match ws.filter(|ws| !ws.is_empty()) {
                    Some(ws) => ws.iter().map(|w| (w.rect.x, w.rect.x + w.rect.w)).collect::<Vec<_>>(),
                    None => vec![(o.rect.x, o.rect.x + o.rect.w)],
                })
                .collect();
            Some((ws, xh, core, covered))
        })
        .collect();
    // まず合った語だけを見て（辞書なし）、この画面で合った語を辞書に入れる
    for (d, input) in todo.iter().zip(&inputs) {
        let (Some((ws, xh, core, covered)), Some(r)) = (input, d.reading.as_ref()) else { continue };
        let (first, _) = align_line(ws, r, *xh, *core, covered, &|_| false, &|_| false);
        for (w, c) in ws.iter().zip(&first) {
            if *c == WordCall::Agreed && dict_key(&w.text).len() >= 2 {
                memo.agreed.insert(dict_key(&w.text));
            }
        }
    }
    let calls: Vec<Option<(Vec<WordCall>, Vec<(String, f32, f32, std::ops::Range<usize>)>)>> = todo
        .iter()
        .zip(&inputs)
        .map(|(d, input)| {
            let (ws, xh, core, covered) = input.as_ref()?;
            // 辞書: この画面で合った語と、英語の綴りの辞書（Windows）
            let known = |k: &str| memo.agreed.contains(k);
            let spell = |k: &str| crate::spell::known(k) == Some(true);
            Some(align_line(ws, d.reading.as_ref()?, *xh, *core, covered, &known, &spell))
        })
        .collect();
    let debug = std::env::var_os("KASANE_ALIGN_DEBUG").is_some();
    let (mut agreed_lines, mut agreed_at) = (HashMap::new(), HashSet::new());
    let previous_digits = std::mem::take(&mut memo.edited_digits);
    for (d, call) in todo.iter().zip(calls) {
        let Some((calls, mut holes)) = call else { continue };
        if !calls.is_empty() && holes.is_empty() && calls.iter().all(|c| *c == WordCall::Agreed) {
            let r = d.reading.clone().expect("aligned lines have a reading");
            agreed_lines.insert(d.soft, (r, d.line.baseline_window[0][0]));
            agreed_at.insert(soft_key(&crate::k2::ReadLine::of(d.line), &[]));
        }
        if debug {
            let r = d.reading.as_ref().expect("aligned lines have a reading");
            let chars: Vec<String> = r.text.chars().zip(&r.xs).map(|(ch, x)| format!("{ch}@{x:.0}")).collect();
            let ws: Vec<String> =
                d.on.iter().map(|(_, _, w)| format!("{}[{},{})", w.text, w.rect.x, w.rect.x + w.rect.w)).collect();
            eprintln!(
                "[align] R1 {}
[align] OCR {}
[align] {:?} holes {:?}",
                chars.join(" "),
                ws.join(" "),
                calls,
                holes.iter().map(|h| &h.0).collect::<Vec<_>>()
            );
        }
        count_align.lines += 1;
        let r = d.reading.as_ref().expect("aligned lines have a reading");
        // R1 が行の中にかな・漢字（〓）の続きを読み、英字よりかな・漢字の方が重い行（「オンチップSRAM / Memory Tile」）は
        // 日本語の行（`uia::english_line` と同じ決まり）。K2 はラテンと見ても、OCR は日本語を読めず英字だけを拾うので、
        // 英字の所だけが訳される。行の語を全部捨てる（K2 が日本語と言った行と同じ扱い）
        if r1_japanese_line(r) {
            count_align.japanese += 1;
            for &(i, j, _) in &d.on {
                revised[i][j].text.clear();
            }
            continue;
        }
        // 数: R1 がその語に数字を読み、OCR と食い違った語は、確かでない数（§2。「15」を OCR が「IEI」と読んだ）
        let mut unsure_numbers = Vec::new();
        for (&(i, j, w), c) in d.on.iter().zip(&calls) {
            match c {
                WordCall::Agreed | WordCall::Recased { .. } => {
                    count_align.agreed += 1;
                    revised[i][j].sure = true;
                    if let WordCall::Recased { text } = c {
                        revised[i][j].text = text.clone();
                    }
                    // 位置合わせのずれ（R1 の列 = 4 px の正面の行 = 4 × 2.15 x / 32 窓の px）
                    let xs: Vec<f32> =
                        r.xs.iter()
                            .zip(r.text.chars())
                            .filter(|(x, ch)| {
                                !ch.is_whitespace()
                                    && **x >= w.rect.x as f32 - ALIGN_PAD * d.line.x_height_window
                                    && **x < (w.rect.x + w.rect.w) as f32 + ALIGN_PAD * d.line.x_height_window
                            })
                            .map(|(x, _)| *x)
                            .collect();
                    let col = 4.0 * 2.15 * d.line.x_height_window / crate::k2::reader::LINE_H as f32;
                    if let (Some(a), Some(b)) = (xs.first(), xs.last()) {
                        offsets.push(((a + b) / 2.0 - (w.rect.x as f32 + w.rect.w as f32 / 2.0)) / col);
                    }
                    // 字ごとの、語の箱の外へのはみ出し（箱の中なら 0）
                    outside.extend(
                        xs.iter().map(|x| (w.rect.x as f32 - x).max(x - (w.rect.x + w.rect.w) as f32).max(0.0) / col),
                    );
                }
                WordCall::Differed { text, took_r1, by_dict, digits } => {
                    count_align.differed += 1;
                    if *digits && reading::enabled() && glyph::capital_i(px, pw, w, r, todo.iter().flat_map(|line| {
                        line.reading.iter().flat_map(|reading| line.on.iter().map(move |&(_, _, v)| (v, reading)))
                    })) {
                        count_align.took_r1 += 1;
                        revised[i][j].text = "I".into();
                        revised[i][j].sure = false;
                        // この語だけを数の保護から外す。ほかの数や未読の区間は残す。
                        numbers.retain_mut(|n| {
                            if n.line != d.core {
                                return true;
                            }
                            n.words.retain(|&rect| rect != w.rect);
                            !n.words.is_empty()
                        });
                        continue;
                    }
                    let repeated = *digits && edit::steady_digit(
                        &previous_digits, &mut memo.edited_digits, &memo.rechecks, w.rect, &w.text, &r.text,
                    );
                    // Windows read the same digits twice while R1 changed
                    // its mind. Keep the raw OCR word, still marked Unsure.
                    count_align.took_r1 += usize::from(*took_r1 && !repeated);
                    count_align.by_dict += usize::from(*by_dict);
                    if !repeated { revised[i][j].text = text.clone(); }
                    revised[i][j].sure = false;
                    if *digits {
                        unsure_numbers.push(w.rect);
                    }
                }
                WordCall::Trimmed { text, left, took_r1 } => {
                    count_align.differed += 1;
                    count_align.took_r1 += usize::from(*took_r1);
                    revised[i][j].text = text.clone();
                    revised[i][j].sure = !*took_r1;
                    let r0 = revised[i][j].rect;
                    if *left > r0.x && *left < r0.x + r0.w {
                        revised[i][j].rect = Rect { x: *left, w: r0.x + r0.w - *left, ..r0 };
                    }
                }
                WordCall::Joined { into } => {
                    // 前の語（R1 の 1 語にした物）の箱に入れて、この語は消す（OCR の別の行の切れ端でも、同じ K2 の行の上）
                    count_align.differed += 1;
                    let (fi, fj, _) = d.on[*into];
                    revised[fi][fj].rect = ocr::union(revised[fi][fj].rect, w.rect);
                    revised[i][j].text.clear();
                }
                WordCall::NoR1 { drop } => {
                    count_align.no_r1 += 1;
                    if *drop {
                        count_align.dropped += 1;
                        revised[i][j].text.clear();
                    }
                }
            }
        }
        if !unsure_numbers.is_empty() {
            match numbers.iter_mut().find(|n| n.line == d.core) {
                Some(n) => {
                    n.verdict = NumberVerdict::Unsure;
                    for u in unsure_numbers {
                        if !n.words.contains(&u) {
                            n.words.push(u);
                        }
                    }
                }
                None => numbers.push(NumberCheck {
                    line: d.core,
                    words: unsure_numbers,
                    verdict: NumberVerdict::Unsure,
                    ocr: d.on.iter().map(|(_, _, w)| w.text.as_str()).collect::<Vec<_>>().join(" "),
                    r1: Some(r.without_logits()),
                }),
            }
        }
        // 判定器: 直した語と R1 の読みの違いのうち、R1 の方がよい区間を替える
        if choose {
            count_align.chosen += swap::choose_words(
                &mut revised, &mut holes, &d.on, r, d.line.x_height_window, d.line.baseline_window, &d.core,
            );
        }
        // 穴埋めの語も OCR の箱と同じ形にして、面の境目で切る（K2 の行の高さの箱は、つないだ切れ端の箱を縦に広げ、
        // 面の境目を札の外の縁で見ることになる）
        let xclip = (d.core.x as f32, (d.core.x + d.core.w) as f32);
        for (_, _, _, range) in holes {
            let words = r1_words(r, range, d.line.x_height_window, d.line.baseline_window, xclip);
            let asked = words.len();
            let outside_line = fill_lines(read, &mut revised, words);
            count_align.filled += asked - outside_line.len();
            let lines = r1_labels(px, pw, outside_line);
            count_align.filled += usize::from(!lines.is_empty());
            extra.extend(lines.into_iter().map(|mut l| {
                l.rect = clip(l.rect, bounds);
                l
            }));
        }
    }
    (memo.agreed_lines, memo.agreed_at) = (agreed_lines, agreed_at);
    in_reading_order(words, &mut revised);
    // 位置合わせ: 片寄り（R1 の字の真ん中 − OCR の箱の真ん中の中央値。CTC は字の左寄りで字を出すので、ふつう負）と、
    // そこからのばらつきの 9 割の点（R1 の列）
    let pick = |v: &mut Vec<f32>, q: f32| {
        v.sort_by(f32::total_cmp);
        v.get(((v.len() as f32 - 1.0) * q).round() as usize).copied().unwrap_or(0.0)
    };
    let bias = pick(&mut offsets, 0.5);
    (count_align.pos_p50, count_align.pos_p90) = (bias, pick(&mut outside, 0.9));
    let out_max = outside.last().copied().unwrap_or(0.0);
    // 読み落としの行: R1 の読みが確かなら足す。そうでなければ（R1 が無い・読めなかった・自信が無い）OCR で読む
    let (mut by_r1, mut rest) = (0, Vec::new());
    for d in todo.iter().filter(|d| d.missed.is_some()) {
        match &d.reading {
            // R1 の読みが確か、または英語の辞書の語（設計 wave3 §5.2）
            Some(r)
                if r.sure_english()
                    || (r.mean_conf() >= crate::k2::thresholds().dict_mean && crate::spell::english_words(&r.text))
                    || mostly_words(r, &|w| crate::spell::known(w) == Some(true)) =>
            {
                let xclip = (d.core.x as f32, (d.core.x + d.core.w) as f32);
                let words = if r.xs.len() == r.text.chars().count() {
                    r1_words(r, 0..r.xs.len(), d.line.x_height_window, d.line.baseline_window, xclip)
                } else {
                    Vec::new()
                };
                if words.is_empty() {
                    extra.push(ocr::Line { text: r.text.trim().to_string(), rect: d.core });
                } else {
                    extra.extend(r1_labels(px, pw, words));
                }
                by_r1 += 1;
            }
            _ => rest.push((d.line.x_height_window, d.missed.expect("missed lines have a crop"), d.reading.as_ref())),
        }
    }
    let missed = rest.len() + by_r1;
    let mut number_missed = 0;
    for &(xh, roi, r1) in rest.iter().take(K2_MAX_REREADS) {
        // x 高さが 14 px ほどになるまで大きくして読む（Windows の OCR は、切り出した小さい字をほとんど読まない。
        // 合成のタイル 6 枚で、読み落とし 29 行のうち読めたのは そのまま 2 行・7 px まで 9 行・14 px まで 15 行）
        let k = ((K2_REREAD_X_HEIGHT / xh).ceil() as i32).clamp(1, 4);
        let crop = scaled_crop(px, pw, roi, k);
        let Ok(found) = engine.read(&crop, (roi.w * k) as u32, (roi.h * k) as u32) else { continue };
        // R1 がこの行に数の語を読んだのに、OCR の数と合わない: 足さない（数は確かめられたときだけ描く。大きな「10」を
        // R1 は「15」、OCR は「IEI」と読んだ）
        let text = found.iter().map(|l| l.text.as_str()).collect::<Vec<_>>().join(" ");
        if r1.is_some_and(|r| has_number_word(&r.text) && compare_numbers(&text, false, r) != NumberVerdict::Sure) {
            number_missed += 1;
            continue;
        }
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
    // 足した行どうしが重なれば 1 つに（同じ行を K2 が 2 本に見つけた）
    let mut kept: Vec<ocr::Line> = Vec::new();
    for e in extra {
        if !kept.iter().any(|k| overlaps(k.rect, e.rect) || overlaps(e.rect, k.rect)) {
            kept.push(e);
        }
    }
    let extra = kept;
    let c = count_align;
    let detail = format!(
        "tiles={} tile={}x{} npu_ms={:.0} decode_ms={:.1} lines={} latin={} japanese={} other={} missed={missed} r1={by_r1} \
         r1_lines={} r1_ahead={ahead} r1_cached={cached} r1_ms={r1_ms:.1} reread={} aligned={} agreed={} differed={} took_r1={} by_dict={} \
         ja_r1={} no_r1={} dropped={} filled={} chosen={} number_missed={number_missed} pos_bias={:.2} pos_out90={:.2} pos_out_max={out_max:.2} dict={} numbers={} sure={} unsure={} unread={} ms={:.0}",
        t.tiles,
        t.tile.0,
        t.tile.1,
        t.npu_ms,
        t.decode_ms,
        lines.len(),
        count(Script::Latin),
        count(Script::Japanese),
        count(Script::Other),
        ask.len(),
        rest.len().min(K2_MAX_REREADS),
        c.lines,
        c.agreed,
        c.differed,
        c.took_r1,
        c.by_dict,
        c.japanese,
        c.no_r1,
        c.dropped,
        c.filled,
        c.chosen,
        c.pos_p50,
        c.pos_p90,
        memo.agreed.len(),
        numbers.len(),
        numbers.iter().filter(|n| n.verdict == NumberVerdict::Sure).count(),
        numbers.iter().filter(|n| n.verdict == NumberVerdict::Unsure).count(),
        numbers.iter().filter(|n| n.verdict == NumberVerdict::Unread).count(),
        started.elapsed().as_secs_f64() * 1000.0
    );
    // 語の覆っていない区間のうち、読み直して数字の無い文で埋まった所（「Area」）は守らない（訳す）
    for n in &mut numbers {
        n.words.retain(|w| {
            !extra.iter().any(|e| {
                let c = clip(e.rect, *w);
                !e.text.chars().any(|ch| ch.is_ascii_digit()) && c.h > 0 && c.w * 2 >= w.w
            })
        });
    }
    // 突き合わせで変わった OCR の行（語の文・捨てた語）
    drop_words_on_japanese(&mut revised, &seen);
    let revised = (c.lines > 0).then(|| {
        let ws: Vec<Vec<ocr::Word>> =
            revised.into_iter().map(|ws| ws.into_iter().filter(|w| !w.text.is_empty()).collect()).collect();
        let ls = ws
            .iter()
            .zip(read)
            .map(|(ws, l)| match ws.first() {
                Some(first) => ocr::Line {
                    text: ws.iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" "),
                    rect: ws.iter().skip(1).fold(first.rect, |a, w| ocr::union(a, w.rect)),
                },
                None => ocr::Line { text: String::new(), rect: l.rect },
            })
            .collect();
        (ls, ws)
    });
    Some(K2Read { extra, seen, support: Some(support), detail, numbers, r1_down, revised })
}

/// K2 の行 `core`（絵 `px`、幅 `pw` の中の座標）のうち、読めた区間 `covered`（x の [始め, 終わり)）に入っておらず、
/// 字の画素がある区間。行の高さの真ん中 6 割の帯で、帯の明るさの中央値から `INK_CONTRAST` を超えて離れた画素のある列を
/// 字の列とし、読めていない所の字の列の続き（間が x 高さ 1 つぶんまでなら 1 つ）が x 高さの 0.6 倍以上の幅のとき。
/// 返すのは字の列の端から 0.3 x ずつ広げた区間。
fn line_holes(px: &[u8], pw: usize, core: Rect, covered: &[(i32, i32)], x_height: f32) -> Vec<(i32, i32)> {
    let ph = (px.len() / 4 / pw.max(1)) as i32;
    let (x0, x1) = (core.x.max(0), (core.x + core.w).min(pw as i32));
    let (y0, y1) = ((core.y + core.h / 5).max(0), (core.y + core.h * 4 / 5).min(ph));
    if x1 - x0 < 4 || y1 - y0 < 2 || x_height < 3.0 {
        return Vec::new();
    }
    let luma = |x: i32, y: i32| {
        let p = &px[(y as usize * pw + x as usize) * 4..];
        0.114 * p[0] as f32 + 0.587 * p[1] as f32 + 0.299 * p[2] as f32
    };
    let mut sample: Vec<f32> =
        (y0..y1).flat_map(|y| (x0..x1).step_by(2).map(move |x| (x, y))).map(|(x, y)| luma(x, y)).collect();
    sample.sort_by(f32::total_cmp);
    let ground = sample[sample.len() / 2];
    let pad = (0.3 * x_height).ceil() as i32;
    // 読めていない字の列（読めた区間の端から 0.3 x の中は、読めた字の端のにじみなので数えない）
    let open = |x: i32| !covered.iter().any(|&(a, b)| x >= a - pad && x < b + pad);
    let ink: Vec<i32> =
        (x0..x1).filter(|&x| open(x) && (y0..y1).any(|y| (luma(x, y) - ground).abs() > INK_CONTRAST)).collect();
    let mut out: Vec<(i32, i32)> = Vec::new();
    let mut run: Option<(i32, i32)> = None;
    for x in ink {
        run = match run {
            Some((a, b)) if x - b <= x_height.ceil() as i32 => Some((a, x)),
            Some(r) => {
                out.push(r);
                Some((x, x))
            }
            None => Some((x, x)),
        };
    }
    out.extend(run);
    out.into_iter()
        .filter(|(a, b)| (b - a + 1) as f32 >= 0.6 * x_height)
        .map(|(a, b)| ((a - pad).max(x0), (b + 1 + pad).min(x1)))
        .collect()
}

/// BGRA の絵（幅 `w`）から `r` を切り出し、縦横 `k` 倍にする（画素をそのまま繰り返す）。
pub(crate) fn scaled_crop(px: &[u8], w: usize, r: Rect, k: i32) -> Vec<u8> {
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

/// Borrow a cached painter snapshot or copy this WGC frame once for all its paint jobs.
fn paint_snapshot(
    f: &crate::wgc::Frame,
    cache: &mut Option<Arc<crate::wgc::Frame>>,
    spare: &mut Vec<u8>,
) -> Arc<crate::wgc::Frame> {
    if let Some(s) = cache.as_ref().filter(|s| s.id == f.id && s.origin == f.origin && (s.w, s.h) == (f.w, f.h)) {
        return s.clone();
    }
    // 前の写しを描き手が使い終えていれば、そのバッファに写す（毎回 9 MB を確保すると、それだけで数 ms かかる）
    if let Some(old) = cache.take() {
        if let Ok(old) = Arc::try_unwrap(old) {
            *spare = old.bgra;
        }
    }
    let mut bgra = std::mem::take(spare);
    bgra.clear();
    bgra.extend_from_slice(&f.bgra);
    let snap =
        Arc::new(crate::wgc::Frame { w: f.w, h: f.h, bgra, origin: f.origin, id: f.id, time: f.time, dirty: None });
    *cache = Some(snap.clone());
    snap
}

fn follow_support(rects: &mut [Rect], drift: (i32, i32), since_screen: impl Fn(Rect) -> Since) {
    for r in rects {
        if since_screen(*r) != Since::Stayed {
            r.x += drift.0;
            r.y += drift.1;
        }
    }
}

fn result_can_advance(uia_ready: bool, uia_pending: bool, ocr_ready: bool) -> bool {
    uia_ready || (!uia_pending && ocr_ready)
}

fn ground_batch(due: &mut Vec<u64>) -> impl Iterator<Item = u64> {
    let mut batch = [0; GROUND_REDRAWS];
    let n = due.len().min(batch.len());
    for (slot, id) in batch.iter_mut().zip(due.drain(..n)) {
        *slot = id;
    }
    batch.into_iter().take(n)
}

// Remove input pixels from the job's existing crop before either recognizer sees it.
fn mask_ocr_pixels(px: &mut [u8], area: Rect, inputs: &[Rect]) {
    for &r in inputs {
        let r = relative(clip(area, r), area);
        if r.w <= 0 || r.h <= 0 {
            continue;
        }
        for y in r.y..r.y + r.h {
            let start = (y as usize * area.w as usize + r.x as usize) * 4;
            px[start..start + r.w as usize * 4].fill(0);
        }
    }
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
        for line in f.bgra.chunks_exact((f.w * 4).max(1) as usize).step_by(4).take(h as usize) {
            px.extend(line.chunks_exact(16).map(|p| {
                ((u32::from(p[0]) * 29 + u32::from(p[1]) * 150 + u32::from(p[2]) * 77) >> 8) as u8
            }));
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
    #[cfg(test)]
    fn update(&mut self, now: &Thumb, origin: (i32, i32), t: Instant) {
        self.update_fine(now, origin, t, &[]);
    }

    /// `update` と同じ。ただし訳を出している所の升（`fine`。空なら無し）は、縮めた絵の画素 1 つが 16 を超えて変わっても
    /// 変わったとする。数が 1 つ変わっただけの小さな字（20 px 以下）は、地との差が小さいと（窓全体が暗くなったあと）
    /// 縮めた絵で 24 を超える画素が升に 1 つしか無く、変わったと分からずに読み直さなかった（古い数の訳が残った:
    /// tools/digit-keep-replay.py の dimfirst-20・14）。訳の下の小さな変化は、訳が古くなる変化なので細かく見る
    fn update_fine(&mut self, now: &Thumb, origin: (i32, i32), t: Instant, fine: &[bool]) {
        let (cols, rows) = ((now.w as usize).div_ceil(4), (now.h as usize).div_ceil(4));
        let w = now.w as usize;
        if self.base.len() != now.px.len() || origin != self.origin || (cols, rows) != (self.cols, self.rows) {
            *self = Self { origin, cols, rows, at: vec![t; cols * rows], changed: Vec::new(), base: now.px.clone() };
            return;
        }
        let fine = |c: usize| fine.len() == cols * rows && fine[c];
        self.changed.clear();
        // 升の段（縮めた絵の 4 行）ごとに
        for (now, base) in now.px.chunks(4 * w).zip(self.base.chunks_mut(4 * w)) {
            for x in (0..w).step_by(4) {
                let (least, count) = if fine(self.changed.len()) { (16, 1) } else { (24, 2) };
                let span = x..(x + 4).min(w);
                let differ = |(a, b): (&[u8], &[u8])| {
                    a[span.clone()].iter().zip(&b[span.clone()]).filter(|(a, b)| a.abs_diff(**b) > least).count()
                };
                let changed = now.chunks(w).zip(base.chunks(w)).map(differ).sum::<usize>() >= count;
                if changed {
                    for (a, b) in now.chunks(w).zip(base.chunks_mut(w)) {
                        b[span.clone()].copy_from_slice(&a[span.clone()]);
                    }
                }
                self.changed.push(changed);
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

    /// 画面の矩形 `r` にかかる升が `t` に変わったとする（間引いた絵では分からない小さな変化: pipeline/typed_end.rs）。
    fn touch(&mut self, r: Rect, t: Instant) {
        let cells: Vec<usize> = self.cells(r).map(|c| c.collect()).unwrap_or_default();
        for i in cells {
            self.at[i] = t;
            if let Some(c) = self.changed.get_mut(i) {
                *c = true;
            }
        }
    }

    /// 画面の矩形 `r` にかかる升が、どれも `since` より後に変わっていないか（升がまだ無ければ true）。
    fn still_since(&self, r: Rect, since: Instant) -> bool {
        self.cells(r).is_none_or(|mut cells| cells.all(|i| self.at[i] <= since))
    }

    /// 画面の矩形 `r` にかかる升が、最後に変わった時刻（升がまだ無ければ None）。
    fn last_change(&self, r: Rect) -> Option<Instant> {
        self.cells(r)?.map(|i| self.at[i]).max()
    }

    /// 画面の矩形 `r` にかかる升の番号（升がまだ無い・空の矩形なら None）。
    fn cells(&self, r: Rect) -> Option<impl Iterator<Item = usize> + '_> {
        if self.at.is_empty() || r.w <= 0 || r.h <= 0 {
            return None;
        }
        let cell = |v: i32, n: usize| (v.max(0) / CELL).min(n as i32 - 1) as usize;
        let (x0, y0) = (r.x - self.origin.0, r.y - self.origin.1);
        let (c0, c1) = (cell(x0, self.cols), cell(x0 + r.w - 1, self.cols));
        let (r0, r1) = (cell(y0, self.rows), cell(y0 + r.h - 1, self.rows));
        Some((r0..=r1).flat_map(move |y| (c0..=c1).map(move |x| y * self.cols + x)))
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
/// 打ち出しの途中の行を待つか（`typing_box`。開発用: 環境変数 `KASANE_TYPING=0` で切って比べられる）
fn typing_check() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("KASANE_TYPING").map_or(true, |v| v != "0"))
}

/// 打ち出しの途中の行の先として見る幅（字の高さの何倍か）。1 字ずつ打ち出される字は、読む間（0.25〜0.4 秒）に
/// 3〜5 字の高さほど進む
const TYPING_AHEAD_EM: f32 = 8.0;

/// `calm_box` を、行の先（右へ `TYPING_AHEAD_EM`）まで広げた所（下は `calm_box` と同じく次の行の頭まで）。行の先は、
/// 同じ行で右に続くほかの OCR の行（`others`。字の高さの 4 倍より近いもの。つながる限りたどる）の右端から数える:
/// 打ち出しの途中の行は、OCR が語の間で切って別の行にすることがある（「To start with,」と「it's a yellow」）。
/// `whole_row`（低遅延）なら、同じ行で左に続く OCR の行もたどり、その左端から次の行の頭まで見る: 行の右の欠片が
/// 打ち終わって、打ち出しが次の行の左端へ移ると、欠片の下だけを見ていては止まったと取り違える（低遅延は下訳が
/// 0.05 秒ほどで届くので、文の途中の行をそのまま描いていた。Z.A.T.O. の録画: tools/dialogue-replay.py の half）
fn typing_box(b: &UiaBlock, scale: f32, others: &[Rect], whole_row: bool) -> Rect {
    let r = calm_box(b, scale);
    if !b.ocr {
        return r;
    }
    let em = em_px(b, scale);
    let gap = row_gap(em);
    let end = row_end(&b.lines, b.bounds().x + b.bounds().w, gap, others);
    let mut start = b.bounds().x;
    while whole_row {
        let beside = |l: &&Rect| same_row(&b.lines, l) && l.x < start && l.x + l.w >= start - gap;
        let next = others.iter().filter(beside).map(|l| l.x).min();
        match next {
            Some(x) => start = x,
            None => break,
        }
    }
    let ahead = (TYPING_AHEAD_EM * em) as i32;
    let side = b.bounds().x - r.x;
    let left = r.x.min(start - side);
    Rect { x: left, w: (end + ahead - left).max(r.w), ..r }
}

/// 同じ行の OCR の箱が、1 つの行を切った物とみなせる間（字の高さの 4 倍）。
fn row_gap(em: f32) -> i32 {
    (4.0 * em) as i32
}

/// `l` が、`rows` のどれかと同じ高さにあるか。
fn same_row(rows: &[Rect], l: &Rect) -> bool {
    rows.iter().any(|m| {
        let top = l.y.max(m.y);
        let bottom = (l.y + l.h).min(m.y + m.h);
        (bottom - top) * 2 >= l.h.min(m.h)
    })
}

/// `end` から右へ、`rows` と同じ行の `others`（間が `gap` まで。つながる限りたどる）の右端。
fn row_end(rows: &[Rect], mut end: i32, gap: i32, others: &[Rect]) -> i32 {
    let next = |end: i32| {
        let beside = |l: &&Rect| same_row(rows, l) && l.x + l.w > end && l.x <= end + gap;
        others.iter().filter(beside).map(|l| l.x + l.w).max()
    };
    while let Some(e) = next(end) {
        end = e;
    }
    end
}

/// ブロックの最後の行を、同じ行で右に続く OCR の行（`others`）の右端まで広げた箱。字が増えるなら、その右端。
fn last_row(b: &UiaBlock, scale: f32, others: &[Rect]) -> Option<Rect> {
    let line = *b.lines.last()?;
    let end = row_end(&[line], line.x + line.w, row_gap(em_px(b, scale)), others);
    Some(Rect { w: end - line.x, ..line })
}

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

/// 移動先でも同じ地なら、文字と一緒に移した背景をそのまま使える。
fn moved_ground_changed(s: &Placement, img: &crate::wgc::Frame, frame: Rect) -> bool {
    if s.note || s.drawn_at.elapsed() < QUICK_EVERY {
        return false;
    }
    let Some(r) = &s.recipe else {
        return false;
    };
    let area = clip(s.rel, s.region);
    if area.w < 9
        || area.h < 5
        || s.sample.len() != r.w * r.h * 4
        || r.mask.len() != r.w * r.h
        || (s.region.w, s.region.h) != (r.w as i32, r.h as i32)
        || clip(abs_of(area, frame), img.bounds()) != abs_of(area, frame)
    {
        return false;
    }
    let mut changed = 0;
    let mut checked = 0;
    for row in 0..5 {
        for col in 0..9 {
            let x = area.x + (2 * col + 1) * area.w / 18;
            let y = area.y + (2 * row + 1) * area.h / 10;
            let j = (y - s.region.y) as usize * r.w + (x - s.region.x) as usize;
            if r.mask[j] != 0 {
                continue;
            }
            let i = (y + frame.y - img.origin.1) as usize * img.w as usize + (x + frame.x - img.origin.0) as usize;
            checked += 1;
            changed += usize::from((0..3).any(|k| img.bgra[4 * i + k].abs_diff(s.sample[4 * j + k]) > 16));
        }
    }
    checked >= 5 && changed * 4 >= checked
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
    // On a stationary line even the added margin can be byte-identical.
    // In that case the medians are equal and no background pixel can gain ink.
    if let (Some(old), Some(new)) = (crate::stake_keep::bgra_rows(&s.sample, region, area),
                                    crate::stake_keep::bgra_rows(now, part, area)) {
        if old.zip(new).all(|(a, b)| a == b) { return false; }
    }
    let mut pairs = Vec::with_capacity((area.w * area.h) as usize);
    let mut hist = [[0usize; 256]; 2];
    for y in area.y..area.y + area.h {
        for x in area.x..area.x + area.w {
            if x >= core.x && x < core.x + core.w && y >= core.y && y < core.y + core.h {
                continue;
            }
            let i = (((y - part.y) * part.w + (x - part.x)) * 4) as usize;
            let j = (((y - region.y) * region.w + (x - region.x)) * 4) as usize;
            let (a, b) = (luma(&s.sample[j..j + 3]), luma(&now[i..i + 3]));
            hist[0][a as usize] += 1;
            hist[1][b as usize] += 1;
            pairs.push((a, b));
        }
    }
    if pairs.len() < 50 {
        return false;
    }
    // Same upper median as sorting and taking pairs.len() / 2.
    let [bg_then, bg_now] = hist.map(|bins| {
        let mut n = 0;
        bins.iter().position(|count| {
            n += count;
            n > pairs.len() / 2
        }).unwrap_or(0) as i32
    });
    let gained = pairs.iter().filter(|(t, n)| (t - bg_then).abs() < 16 && (n - bg_now).abs() >= INK_GAIN).count();
    if gained < 24 || gained * 50 < pairs.len() {
        return false;
    }
    // Light sweeping across an empty part of the translation can also
    // satisfy the area test. Look for new stroke edges before hiding.
    edit::has_detail(s, now, part, area, bg_then, bg_now)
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

/// 1 回の見張りで使える時間を使い切ったら、残りの訳は従来の判定に任せる。
fn stake_confirms(s: &Placement, now: &[u8], part: Rect, view: Rect, budget: &mut Duration) -> bool {
    let Some(stakes) = &s.stakes else { return false };
    if s.paused || s.note || budget.is_zero() {
        return false;
    }
    let start = Instant::now();
    let kept = stakes.confirms(now, part, s.rel, view);
    *budget = budget.saturating_sub(start.elapsed());
    kept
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
/// 訳 `s` が手前の物に隠れた: 一部なら隠れた所 `cut` だけ切り抜いて出し続け（隠していたら戻す）、全部（`None`）なら
/// 隠して覚えておく（`COVER_KEEP`。どいて同じ字が見えたら、読み直さずに戻す）。
fn occlude(feeder: &Feeder, s: &mut Placement, cut: Option<Rect>, app: &str, fno: u64) {
    s.occluded_at = Some(Instant::now());
    s.held_at = None;
    match cut {
        Some(r) => {
            // 物が動いているなら、動いた向きへ前の回に動いた分だけ先まで切り抜く（取り込んでから切り抜くまでに、
            // 物は 1〜2 枚分先へ進んでいる。後ろ側は広げない: 物がどいた所の訳は、次の回に戻る）
            let seen = r;
            let r = match s.cut_seen {
                Some(old) => lead(old, r, s.footprint),
                None => r,
            };
            s.cut_seen = Some(seen);
            if s.cut != Some(r) && feeder.send(Cmd::Cut { key: s.id, cut: Some(r) }) {
                trace::record(app, fno, Stage::Motion, "layer_cut", s.id, &s.text, Some(r), String::new());
                s.cut = Some(r);
            }
            if s.paused && feeder.send(Cmd::Pause { key: s.id, paused: false }) {
                trace::record(app, fno, Stage::Motion, "resume_same", s.id, &s.text, Some(s.rel), "occluded".into());
                s.paused = false;
                s.paused_at = None;
            }
            s.covered = false;
        }
        None => {
            if s.cut.is_some() && feeder.send(Cmd::Cut { key: s.id, cut: None }) {
                trace::record(app, fno, Stage::Motion, "layer_cut", s.id, &s.text, None, String::new());
                s.cut = None;
            }
            if !s.paused && feeder.send(Cmd::Pause { key: s.id, paused: true }) {
                event("隠す（手前の物）", &s.text);
                trace::record(app, fno, Stage::Motion, "pause_occluded", s.id, &s.text, Some(s.rel), String::new());
                s.paused = true;
                s.paused_at = Some(Instant::now());
            }
            s.covered = true;
        }
    }
}

/// 訳 `s` は手前の物に隠れていない（どいた・字が替わった）: 切り抜きと覚えを外す（隠していれば、隠したまま）。
fn unocclude(feeder: &Feeder, s: &mut Placement, app: &str, fno: u64) {
    if s.cut.is_some() {
        if !feeder.send(Cmd::Cut { key: s.id, cut: None }) {
            return;
        }
        trace::record(app, fno, Stage::Motion, "layer_cut", s.id, &s.text, None, String::new());
        s.cut = None;
    }
    s.cut_seen = None;
    s.occluded_at = None;
    s.covered = false;
}

/// 切り抜く所 `now` を、前の回 `old`（どちらも広げる前）からの物の動きの向きへ、動いた分だけ先まで広げる（訳を描いた所
/// `footprint` の中で）。両方の端が同じ向きに動いたとき（物が大きくなった・小さくなったのは動きではない）と、片方の端が
/// 訳の端に着いたまま、もう片方が動いたとき（物が端から入ってくる・出ていく）だけ。
fn lead(old: Rect, now: Rect, footprint: Rect) -> Rect {
    let step = |a0: i32, a1: i32, b0: i32, b1: i32, f0: i32, f1: i32| {
        let (d0, d1) = (b0 - a0, b1 - a1);
        let d = if d0 != 0 && d0.signum() == d1.signum() {
            d0.abs().min(d1.abs()) * d0.signum()
        } else if d0 == 0 && b0 <= f0 {
            d1
        } else if d1 == 0 && b1 >= f1 {
            d0
        } else {
            0
        };
        if d.abs() <= 120 { d } else { 0 }
    };
    let f = footprint;
    let dx = step(old.x, old.x + old.w, now.x, now.x + now.w, f.x, f.x + f.w);
    let dy = step(old.y, old.y + old.h, now.y, now.y + now.h, f.y, f.y + f.h);
    let (mut x0, mut y0, mut x1, mut y1) = (now.x, now.y, now.x + now.w, now.y + now.h);
    if dx > 0 { x1 = (x1 + dx).min(footprint.x + footprint.w).max(x1); }
    if dx < 0 { x0 = (x0 + dx).max(footprint.x).min(x0); }
    if dy > 0 { y1 = (y1 + dy).min(footprint.y + footprint.h).max(y1); }
    if dy < 0 { y0 = (y0 + dy).max(footprint.y).min(y0); }
    Rect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 }
}

/// 訳 `s` を `d` だけずらした所（`d` = (0, 0) なら今の所）で、手前の物に隠れた形か（pipeline/occlusion.rs）。
fn occluded_after(
    s: &Placement,
    d: (i32, i32),
    img: &crate::wgc::Frame,
    frame: Rect,
) -> Result<occlusion::Occlusion, &'static str> {
    let mv = |r: Rect| Rect { x: r.x + d.0, y: r.y + d.1, ..r };
    let (core, region, footprint) = (mv(s.rel), mv(s.region), mv(s.footprint));
    let Some(part) = inside(region, frame, img.bounds()) else { return Err("outside") };
    let used = clip(part, geom::union(core, footprint));
    let part = if used.w > 0 && used.h > 0 { used } else { part };
    let Some(px) = img.crop(abs_of(part, frame)) else { return Err("outside") };
    let view = relative(area_of(s, frame), frame);
    occlusion::judge(core, s.block.lines.len(), footprint, region, &s.sample, &s.ink, &px, part, view)
}

fn compare(s: &Placement, now: &[u8], part: Rect, view: Rect) -> Option<Change> {
    // 比べる所の画素が描いたときと 1 バイトも違わなければ、比べずに「変わっていない」（2026-12-11）。窓の全体を
    // 描き直すアプリ（再生の試しの窓・画像の表示）では、止まっている間も毎フレーム全部の訳を比べていて、字の多い
    // ページでは 1 フレーム 20 ms ほどかかっていた。そのまま 1 px 単位でスクロールした字を、ずらした先で確かめる
    // （`same_after_shift`）のも同じ形になる。結果は `compare_at` と同じ（違いが 0 なら、どの割合も 0。`by_ink` だけは
    // 字の画素を数えずに元の字の画素があるかで決める: ここを通る所では、判定の記録の欄にしか出ない）
    let (core, region) = (s.rel, s.region);
    let v = clip(clip(core, view), part);
    if v.w <= 0 || v.h <= 0 || (v.w * v.h) * 4 < core.w * core.h {
        return None;
    }
    let n = (region.w * region.h) as usize;
    if s.sample.len() == n * 4 && now.len() == (part.w * part.h * 4) as usize {
        let row = v.w as usize * 4;
        let same = (v.y..v.y + v.h).all(|y| {
            let i = (((y - part.y) * part.w + (v.x - part.x)) * 4) as usize;
            let j = (((y - region.y) * region.w + (v.x - region.x)) * 4) as usize;
            now[i..i + row] == s.sample[j..j + row]
        });
        if same {
            return Some(Change { ink: 0.0, ground: 0.0, shift: 0.0, gained: 0.0, by_ink: s.ink.len() == n });
        }
    }
    compare_at(core, region, &s.sample, &s.ink, now, part, view)
}

/// `compare` と同じ比べ方を、訳の元の文字の箱 `core`・取り込んだ範囲 `region`・描いたときの画素 `sample`・元の字の画素
/// `mask` で（描き手が描いた絵を、出す前に確かめる: `catch_up`）。
fn compare_at(
    core: Rect,
    region: Rect,
    sample: &[u8],
    mask: &[u8],
    now: &[u8],
    part: Rect,
    view: Rect,
) -> Option<Change> {
    let v = clip(clip(core, view), part);
    if v.w <= 0 || v.h <= 0 || (v.w * v.h) * 4 < core.w * core.h {
        return None;
    }
    let n = (region.w * region.h) as usize;
    if sample.len() != n * 4 || now.len() != (part.w * part.h * 4) as usize {
        return Some(Change { ink: 1.0, ground: 1.0, shift: 0.0, gained: 0.0, by_ink: false });
    }
    let by_ink = mask.len() == n;
    // 行ごとに切り出して比べる（2026-12-11。前は画素ごとに座標から位置を計算し、3 回なめていた: 字の多いページの
    // 段落 1 つに数 ms。結果は前と同じ）
    let (vw, vh) = (v.w as usize, v.h as usize);
    let now_row = |y: i32| {
        let o = (((y - part.y) * part.w + (v.x - part.x)) * 4) as usize;
        &now[o..o + vw * 4]
    };
    let then_at = |y: i32| ((y - region.y) * region.w + (v.x - region.x)) as usize;
    let luma = |p: &[u8]| (p[0] as i32 * 29 + p[1] as i32 * 150 + p[2] as i32 * 77) >> 8;
    let ratio = |bad: usize, n: usize| if n == 0 { 0.0 } else { bad as f32 / n as f32 };
    // 地の画素（描いたとき・今の明るさの度数）と、全部の画素の違い
    let mut hist = [[0u32; 256]; 2];
    let (mut ground, mut moved, mut all_bad) = (0usize, 0usize, 0usize);
    // 地の画素の色の和（今 − 描いたとき、色ごと）
    let mut drift = [0i64; 3];
    for y in v.y..v.y + v.h {
        let (p_row, j0) = (now_row(y), then_at(y));
        let q_row = &sample[j0 * 4..(j0 + vw) * 4];
        for x in 0..vw {
            let (p, q) = (&p_row[x * 4..x * 4 + 3], &q_row[x * 4..x * 4 + 3]);
            let d = (p[0] as i32 - q[0] as i32)
                .abs()
                .max((p[1] as i32 - q[1] as i32).abs())
                .max((p[2] as i32 - q[2] as i32).abs());
            all_bad += usize::from(d > 40);
            if by_ink && mask[j0 + x] == 0 {
                ground += 1;
                moved += usize::from(d > 24);
                for k in 0..3 {
                    drift[k] += p[k] as i64 - q[k] as i64;
                }
                hist[0][luma(q) as usize] += 1;
                hist[1][luma(p) as usize] += 1;
            }
        }
    }
    let all = vw * vh;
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
    let (bg_then, bg_now) = (bg_then as i32, bg_now as i32);
    // 字の向き（地より明るい字か暗い字か）と、字の画素・失った字の画素・地だった所に出た字の画素（向きごと）を 1 回で
    // 数える（向きは全部を見るまで決まらないので、地だった所の数は両方の向きで数えておく）
    let (mut polarity, mut ink, mut lost) = (0i64, 0usize, 0usize);
    let (mut gained_dark, mut gained_light, mut gained_flat) = (0usize, 0usize, 0usize);
    for y in v.y..v.y + v.h {
        let (p_row, j0) = (now_row(y), then_at(y));
        let q_row = &sample[j0 * 4..(j0 + vw) * 4];
        for x in 0..vw {
            let then = luma(&q_row[x * 4..x * 4 + 3]) - bg_then;
            let now_d = luma(&p_row[x * 4..x * 4 + 3]) - bg_now;
            if mask[j0 + x] == 0 {
                if then.abs() < 16 {
                    gained_light += usize::from(now_d >= INK_GAIN);
                    gained_dark += usize::from(-now_d >= INK_GAIN);
                    gained_flat += usize::from(0 >= INK_GAIN);
                }
                continue;
            }
            polarity += then as i64;
            // 地と明るさがほとんど同じ字の画素（色だけが違う）は数えない
            if then.abs() < 16 {
                continue;
            }
            ink += 1;
            lost += usize::from(now_d * then.signum() * 2 < then.abs());
        }
    }
    let gained = match polarity.signum() {
        1 => gained_light,
        -1 => gained_dark,
        _ => gained_flat,
    };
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

/// 描いた訳の下が、描いたときから変わったか（窓を出さずに動画を訳す `kasane render` 用。決まりは見張りの `compare`）:
/// 元の文字の箱 `core`・取り込んだ範囲 `region`・描いたときの画素 `sample`・元の字の画素 `ink`（描き手の
/// `Painted::ink`）を、同じ範囲の今の画素 `now` と比べ、（字が変わった、字は同じで地だけ変わった）を返す。
/// 比べられない（文字の箱がほとんど範囲の外）なら None。
pub(crate) fn changed_since_paint(core: Rect, region: Rect, sample: &[u8], ink: &[u8], now: &[u8]) -> Option<(bool, bool)> {
    let ink = keep_ink(ink.to_vec());
    let c = compare_at(core, region, sample, &ink, now, region, region)?;
    Some((c.text_changed(), c.ground_changed()))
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

/// 杭の段 2 の確かめ（`same_after_shift`）だけが通らなかった訳を、隠さずに待つか（`shift_grace`）。少し前に動かした訳で、
/// `GRACE_STEP` 以内の近いずれが見つかっていたときだけ。続けて通らない間も待つが、待ち始め（`waiting`）から
/// `GRACE_FOR` を過ぎたら待たない。返すのはそのずれ。動いていない訳（その場で字が変わった）・端から出ていく訳・
/// 遠いずれ（速いスクロール: 待つと 1 フレーム外れた所に出る）は待たない
fn grace_shift(
    stake_keep: bool,
    leaving: bool,
    moved_at: Option<Instant>,
    waiting: Option<Instant>,
    refused: impl IntoIterator<Item = (i32, i32)>,
) -> Option<(i32, i32)> {
    if !stake_keep
        || leaving
        || !moved_at.is_some_and(|t| t.elapsed() < RETRY_FOR)
        || waiting.is_some_and(|t| t.elapsed() >= GRACE_FOR)
    {
        return None;
    }
    refused.into_iter().find(|&(dx, dy)| (dx, dy) != (0, 0) && dx.abs().max(dy.abs()) <= GRACE_STEP)
}

/// 訳 `s` の元の字が、`d` だけずれた所にそのままあるか（`compare` を、ずらした所の今の画素で。`part`・`view` は
/// ずらす前の、取り込んだ範囲と見えている所: 窓の枠からの相対）。
fn same_after_shift(
    s: &Placement,
    img: &crate::wgc::Frame,
    frame: Rect,
    part: Rect,
    view: Rect,
    d: (i32, i32),
) -> bool {
    // ずらした所のうち窓の絵の中にある所だけで比べる（今の所で比べるときと同じ。前は少しでも絵の外へ出ると比べられず、
    // 窓の端へ動いていく段落を毎フレーム「同じでない」として探し直し・手前の物の判定をして、隠していた）
    let moved = clip(abs_of(Rect { x: part.x + d.0, y: part.y + d.1, ..part }, frame), img.bounds());
    if moved.w <= 0 || moved.h <= 0 {
        return false;
    }
    let Some(px) = img.crop(moved) else { return false };
    let part = Rect { x: moved.x - frame.x - d.0, y: moved.y - frame.y - d.1, ..moved };
    let view = Rect { x: view.x - d.0, y: view.y - d.1, ..view };
    // After a fade, smooth scenery can agree at every displacement.
    // Do not let it carry an OCR label. Edge clipping keeps its own rules.
    if s.block.ocr && s.block.lines.len() == 1 && s.edge.is_none() && clip(s.rel, view) == s.rel
        && edit::blank_line(&px, part, s.rel)
    {
        return false;
    }
    compare(s, &px, part, view).is_some_and(|c| !c.text_changed())
}

/// `sub_image` の 1 画素 1 バイトの版（元の字の画素 `Placement::ink`）。大きさが合わなければ空。
fn sub_mask(mask: &[u8], region: Rect, sub: Rect) -> Vec<u8> {
    if mask.len() != (region.w.max(0) * region.h.max(0)) as usize {
        return Vec::new();
    }
    let (x0, y0) = ((sub.x - region.x).max(0) as usize, (sub.y - region.y).max(0) as usize);
    let (w, rw) = (sub.w.max(0) as usize, region.w.max(0) as usize);
    let mut out = Vec::with_capacity(w * sub.h.max(0) as usize);
    for y in y0..y0 + sub.h.max(0) as usize {
        let start = y * rw + x0;
        match mask.get(start..start + w) {
            Some(row) => out.extend_from_slice(row),
            None => return Vec::new(),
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
/// `shift_grace` で待つ、近いずれの大きさ（揺れる項目は 1 フレームに 1〜3 px）
const GRACE_STEP: i32 = 8;
/// `shift_grace` で続けて待つ長さ。揺れるメニュー（menu-wobble）で確かめが通らないのは、続けて 1 フレーム（7 割）〜
/// 4 フレーム（30 fps で 0.13 秒）。字が本当に変わっていても、訳はこれより長くは残らない（少しの変わりを待つ `HOLD_FOR` より短い）
const GRACE_FOR: Duration = Duration::from_millis(200);
/// 手前の物に隠れた訳を覚えておく長さ（隠れている間は読めなくても消さず、どいたら読み直さずに戻す）
const COVER_KEEP: Duration = Duration::from_secs(20);
/// 手前の物に隠れた形だった訳が、1 枚だけ形が崩れて見えても、切り抜きを外さずに待つ長さ（物の縁が字にかかり始めた・
/// 終わった所では、ますが半端に変わって、隠れた形に見えないことがある）
const OCCLUSION_GRACE: Duration = Duration::from_millis(250);
/// 1 回の見張りで、入れ物ごとに、ずれを全部の範囲で探して見つからなくてよい訳の数（これを超えたら、その入れ物の
/// 残りはヒントだけ試す）
const FULL_SEARCHES: usize = 3;
/// 見張り 1 回で、見つからない訳を探し直すのに使ってよい時間（ふつう・全力。見つからなかった探索の時間を足す）。
/// 使い切ったら、残りの訳はほかの訳で見つけたずれだけ試す（見つからなければ隠して、読み直しで置き直す）。字の多いページでは、見つからない段落 1 つの探索が
/// 0.4〜2 秒かかり、その間すべての訳が止まっていた（docs/follow-cost-2026-12-11.md）
const SEARCH_BUDGET: Duration = Duration::from_millis(12);
const SEARCH_BUDGET_FAST: Duration = Duration::from_millis(15);
/// 見つからなかった訳 1 つを、ほかの訳で見つかったずれで試し直す数（`retry_with_found`）
const RETRY_SHIFTS: usize = 3;
/// 速い道で、目印の点で当たりを付ける（`probe::probe_shift`）訳の数の上限（見張り 1 回）。外れたときも 1 つ数 ms
const PROBES: usize = 4;
/// 文字の画素（いちばん多い色から離れた画素）の割合がこれより少ない絵は、ずれを決められない（地だけ）
const MIN_INK: f32 = 0.02;

/// 絵（BGRA）のうち、文字の画素（左上の画素の色を地として、そこから 40 を超えて離れた画素）の割合。
fn ink_ratio(px: &[u8]) -> f32 {
    let Some(bg) = px.get(..3) else { return 0.0 };
    let n = px.len() / 4;
    let ink = px.as_chunks::<4>().0.iter().filter(|p| (0..3).any(|k| (p[k] as i32 - bg[k] as i32).abs() > 40)).count();
    ink as f32 / n.max(1) as f32
}

/// 上下に並んだ 2 つの行 `a`・`b`（画面の座標。`a` が上）が、同じ 1 つの札・帯・ボタンの中にあるか。読んだ絵 `px`
/// （画面の `area` の所）で、行のすぐ左（無ければすぐ右）の 4 px の柱を見る: `a` の真ん中の高さの色を面の色として、
/// `a` の真ん中から `b` の真ん中まで面が続き（間に境目が無い）、`a` の上と `b` の下には、行の高さの 1.3 倍までに
/// 面の終わりがある（面が 2 つの行をちょうど囲んでいる）。広い面の上に並んだメニューの項目は、面が上下に続くので
/// 当てはまらない。行ごとに帯が分かれた一覧は、間に境目があるので当てはまらない。
/// 行の箱 `r`（画面の座標）の字の色: 箱の中の画素の明るさの中央値を地とし、地からの明るさの差が大きい方から 2 割の
/// 画素（字の芯。縁の混ざった色を除く）の色の中央値。字の画素が 12 に満たなければ None。`px` は `area` の絵（BGRA）。
fn ink_of(px: &[u8], area: Rect, r: Rect) -> Option<[i32; 3]> {
    let aw = area.w.max(0) as usize;
    let ah = if aw == 0 { 0 } else { px.len() / 4 / aw };
    let (x0, y0) = ((r.x - area.x).max(0) as usize, (r.y - area.y).max(0) as usize);
    let (x1, y1) = (((r.x + r.w - area.x).max(0) as usize).min(aw), ((r.y + r.h - area.y).max(0) as usize).min(ah));
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    let at = |x: usize, y: usize| {
        let i = (y * aw + x) * 4;
        [px[i + 2] as i32, px[i + 1] as i32, px[i] as i32]
    };
    let luma = |p: [i32; 3]| (299 * p[0] + 587 * p[1] + 114 * p[2]) / 1000;
    let pts: Vec<[i32; 3]> = (y0..y1).flat_map(|y| (x0..x1).map(move |x| (x, y))).map(|(x, y)| at(x, y)).collect();
    let mut ls: Vec<i32> = pts.iter().map(|p| luma(*p)).collect();
    ls.sort_unstable();
    let ground = ls[ls.len() / 2];
    let mut far: Vec<(i32, [i32; 3])> = pts.iter().map(|p| ((luma(*p) - ground).abs(), *p)).collect();
    far.sort_unstable_by_key(|(d, _)| std::cmp::Reverse(*d));
    // 地と見分けのつく画素（明るさの差 24 以上）のうち、差の大きい方から 2 割
    let ink: Vec<[i32; 3]> = far.iter().take_while(|(d, _)| *d >= 24).map(|(_, p)| *p).collect();
    let core = &ink[..ink.len() / 5];
    if core.len() < 12 {
        return None;
    }
    let mut out = [0; 3];
    for (k, o) in out.iter_mut().enumerate() {
        let mut v: Vec<i32> = core.iter().map(|p| p[k]).collect();
        v.sort_unstable();
        *o = v[v.len() / 2];
    }
    Some(out)
}

/// 2 つの行（画面の座標）の字の色がはっきり違うか（RGB の距離が 90 を超える）。色が決まらなければ違わないとする。
fn inks_differ(px: &[u8], area: Rect, a: Rect, b: Rect) -> bool {
    match (ink_of(px, area, a), ink_of(px, area, b)) {
        (Some(p), Some(q)) => (0..3).map(|k| (p[k] - q[k]).pow(2)).sum::<i32>() > 90 * 90,
        _ => false,
    }
}

fn same_item(px: &[u8], area: Rect, a: Rect, b: Rect) -> bool {
    let aw = area.w.max(0) as usize;
    if px.len() < aw * area.h.max(0) as usize * 4 || a.h < 4 || b.h < 4 {
        return false;
    }
    let (x0, x1) = (a.x.min(b.x), (a.x + a.w).max(b.x + b.w));
    let side = if x0 - 6 >= area.x {
        x0 - 6
    } else if x1 + 6 <= area.x + area.w {
        x1 + 2
    } else {
        return false;
    };
    let inside = |y: i32| y >= area.y && y < area.y + area.h;
    let at = |x: i32, y: i32| {
        let i = ((y - area.y) as usize * aw + (x - area.x) as usize) * 4;
        [px[i] as i32, px[i + 1] as i32, px[i + 2] as i32]
    };
    let (ca, cb) = (a.y + a.h / 2, b.y + b.h / 2);
    if !inside(ca) || !inside(cb) || cb <= ca {
        return false;
    }
    // 面の色: `a` の真ん中の半分の高さで、柱の画素の中央値
    let mut ch: [Vec<i32>; 3] = Default::default();
    for y in (a.y + a.h / 4..a.y + a.h * 3 / 4).filter(|y| inside(*y)) {
        for x in side..side + 4 {
            let p = at(x, y);
            (0..3).for_each(|k| ch[k].push(p[k]));
        }
    }
    if ch[0].is_empty() {
        return false;
    }
    let face: Vec<i32> = ch
        .iter_mut()
        .map(|v| {
            v.sort_unstable();
            v[v.len() / 2]
        })
        .collect();
    // その高さで柱が面の上か（4 px のうち 3 px 以上が、面の色から距離 16 以内）
    let on_face = |y: i32| {
        (side..side + 4).filter(|&x| (0..3).map(|k| (at(x, y)[k] - face[k]).pow(2)).sum::<i32>() < 256).count() >= 3
    };
    if !(ca..=cb).all(on_face) {
        return false;
    }
    let reach = a.h.max(b.h) * 13 / 10;
    let ends_above = (1..=reach).any(|d| inside(ca - d) && !on_face(ca - d));
    let ends_below = (1..=reach).any(|d| inside(cb + d) && !on_face(cb + d));
    ends_above && ends_below
}

/// 描いた訳の見立て（仲間の見た目に使う。設計 review §8.3）。
#[derive(Clone, Debug)]
pub(crate) struct Look {
    piece: PieceId,
    /// 最初の行の箱（窓の枠からの相対）
    at: Rect,
    /// 行の文と箱から見込む字の大きさ（`ocr::em_of`）。仲間かどうかを決める
    em_of: f32,
    /// 画素から見立てた字の大きさ（em px）と太さ
    em: f32,
    weight: i32,
    /// 描いたときの大きさと太さ（仲間の見た目か、自分の見立て）。いまの仲間の見た目とずれたら描き直す
    drawn: (f32, i32),
    container: ContainerId,
    seen: Instant,
}

/// `l` が、最初の行の箱 `at`・見込む字の大きさ `em` の訳の仲間か: 見込む字の大きさが 0.7〜1.43 倍で、左端か中央が 0.6 字以内。
fn family_of(l: &Look, at: Rect, em: f32) -> bool {
    let near = 0.6 * em;
    let (lc, ac) = (l.at.x as f32 + l.at.w as f32 / 2.0, at.x as f32 + at.w as f32 / 2.0);
    // 見込む字の大きさは、2 行のブロックで外れることがある（文は 2 行ぶん、箱は 1 行目だけ）: 候補は広めに取り、
    // そろえるかは描くときの画素の見立て（±2 割）で決める
    em > 0.0
        && (0.7..=1.43).contains(&(l.em_of / em))
        && ((l.at.x - at.x).abs() as f32 <= near || (lc - ac).abs() <= near)
}

/// 仲間の見た目: 見立ての大きさの中央値と、太さの多数決（同じなら太い方）。
fn family_look(members: &[&Look]) -> (f32, i32) {
    let mut ems: Vec<f32> = members.iter().map(|l| l.em).collect();
    ems.sort_by(f32::total_cmp);
    let em = ems[ems.len() / 2];
    let bold = members.iter().filter(|l| l.weight >= 600).count();
    (em, if bold * 2 >= members.len() { 600 } else { 400 })
}

/// 訳 `key`（ブロック `b`、入れ物 `container`）の仲間の見た目（設計 review §8.3）: 同じ入れ物で、字の大きさ（行の文と
/// 箱から見込む em）が ±2 割以内、左端か中央が 0.6 字以内にそろう、ほかの訳が 2 つ以上描けていれば、その見立ての大きさの
/// 中央値と、太さの多数決。OCR で読んだ訳（UIA の大きさが無い訳）だけ。描き手が、描く直前の見立てで決める（painter.rs）。
pub(crate) fn family_among(
    looks: &[Look],
    key: PieceId,
    container: ContainerId,
    b: &UiaBlock,
    frame: Rect,
) -> Option<(f32, i32)> {
    if b.font.as_ref().is_some_and(|f| f.size_pt > 0.0) {
        return None;
    }
    let first = relative(*b.lines.first()?, frame);
    let em = ocr::em_of(&b.text, first.h);
    // 仲間ぜんぶ（自分の前の見立てがあれば自分も）の中央値を、仲間の全員で使う（自分を除くと、境目の訳ごとに目標が違い、
    // そろいきらない）。ほかの訳が 2 つ以上あるときだけ
    let members: Vec<&Look> = looks.iter().filter(|l| l.container == container && family_of(l, first, em)).collect();
    let others = members.iter().filter(|l| l.piece != key).count();
    if std::env::var_os("KASANE_FAMILY_DEBUG").is_some() {
        eprintln!(
            "[family] key={key} at=({},{}) h={} em_of={em:.1} looks={} members={} -> {:?}",
            first.x,
            first.y,
            first.h,
            looks.len(),
            members.len(),
            (others >= 2).then(|| family_look(&members))
        );
    }
    (others >= 2).then(|| family_look(&members))
}

/// 描いた訳 `key` の見立て（画素から見立てた字の大きさと太さ `look`、描くのに使った仲間の見た目 `family`）。
pub(crate) fn look_of(
    key: PieceId,
    b: &UiaBlock,
    frame: Rect,
    container: ContainerId,
    look: Option<(f32, i32)>,
    family: Option<(f32, i32)>,
) -> Option<Look> {
    let (Some((em, weight)), Some(first)) = (look, b.lines.first()) else { return None };
    let at = relative(*first, frame);
    // 描いたときの大きさと太さ（look/render.rs と同じ決まり: 見立てが仲間から 2 割以内なら仲間の見た目）
    let drawn = family.filter(|(fe, _)| *fe > 0.0 && (0.8..=1.25).contains(&(em / fe)));
    Some(Look {
        piece: key,
        at,
        em_of: ocr::em_of(&b.text, at.h),
        em,
        weight,
        drawn: drawn.unwrap_or((em, weight)),
        container,
        seen: Instant::now(),
    })
}

/// 見立てを覚える（同じ欠片の物は差し替える）。
pub(crate) fn put_look(looks: &mut Vec<Look>, look: Look) {
    match looks.iter_mut().find(|l| l.piece == look.piece) {
        Some(l) => *l = look,
        None => looks.push(look),
    }
}

/// 描き直して仲間の見た目にそろえる訳（見立ての順）: 同じ入れ物の仲間がほかに 2 つ以上あり、描いたときの見た目が、いまの
/// 仲間の見た目から 4% を超えてずれた（見立ての 1 段 = 4.7%）訳（仲間ができる前に描いた・あとから仲間が増えて中央値が
/// 動いた）。見立てが仲間から 2 割を超えて離れた訳は、仲間ではない。
pub(crate) fn out_of_family(looks: &[Look]) -> Vec<PieceId> {
    let mut todo = Vec::new();
    for l in looks {
        let members: Vec<&Look> =
            looks.iter().filter(|m| m.container == l.container && family_of(m, l.at, l.em_of)).collect();
        if members.iter().filter(|m| m.piece != l.piece).count() < 2 {
            continue;
        }
        let (em, weight) = family_look(&members);
        let (de, dw) = l.drawn;
        if (0.8..=1.25).contains(&(l.em / em)) && ((de / em - 1.0).abs() > 0.04 || dw != weight) {
            todo.push(l.piece);
        }
    }
    todo
}

/// 読んだあとに、その行がどうなったか。
#[derive(Clone, Copy, PartialEq, Debug)]
enum Since {
    /// 読んだ所にそのままある
    Stayed,
    /// 訳を動かした分だけ動いた
    Moved,
    /// どちらでもない（中身が変わった・見えなくなった）
    Neither,
}

/// 読む係に渡した絵 `px`（画面の `area` の所）の行 `r`（画面の座標）が、いまの絵 `cur` で、そのままの所にあるか、
/// `drift` だけ動いた所にあるか。2 px おきに比べて、色が 40 を超えて違う画素の割合で決める（そのまま: 3% 以下。
/// 動いた: `drift` とその上下左右 1 px のどれかで 6% 以下。行の箱は字にぴったりなので、字が無くなれば 1 割以上違う）。
fn since_read(px: &[u8], area: Rect, cur: &crate::wgc::Frame, r: Rect, drift: (i32, i32)) -> Since {
    let r = clip(r, area);
    let (aw, cw) = (area.w.max(0) as usize, cur.w as usize);
    if r.w < 4 || r.h < 4 || px.len() < aw * area.h.max(0) as usize * 4 {
        return Since::Neither;
    }
    let bounds = cur.bounds();
    let miss = |(dx, dy): (i32, i32)| -> f32 {
        let v = clip(Rect { x: r.x + dx, y: r.y + dy, ..r }, bounds);
        if v.w < 4 || v.h < 4 || v.w * v.h * 2 < r.w * r.h {
            return 1.0;
        }
        let (mut n, mut bad) = (0u32, 0u32);
        for y in (v.y..v.y + v.h).step_by(2) {
            for x in (v.x..v.x + v.w).step_by(2) {
                let o = ((y - dy - area.y) as usize * aw + (x - dx - area.x) as usize) * 4;
                let c = ((y - cur.origin.1) as usize * cw + (x - cur.origin.0) as usize) * 4;
                n += 1;
                bad += u32::from((0..3).any(|k| (px[o + k] as i32 - cur.bgra[c + k] as i32).abs() > 40));
            }
        }
        bad as f32 / n.max(1) as f32
    };
    let stay = miss((0, 0));
    let still = stay <= 0.03;
    if still && stay == 0.0 {
        return Since::Stayed;
    }
    // 答えが決まったら残りの位置は比べない（答えは全部比べたときと同じ。行が 100 本あると、
    // 動いた後の読み直しで 1 回 30 ms ほどかかっていた）
    let mut moved = 1.0f32;
    for (ex, ey) in [(0, 0), (0, -1), (0, 1), (-1, 0), (1, 0)] {
        moved = moved.min(miss((drift.0 + ex, drift.1 + ey)));
        if if still { moved < stay } else { moved <= 0.06 } {
            break;
        }
    }
    if still && stay <= moved {
        Since::Stayed
    } else if moved <= 0.06 {
        Since::Moved
    } else {
        Since::Neither
    }
}

/// 訳が原文と同じか: 大文字小文字・全角半角・空白・句読点の違いを除いて同じ字の並び（「OK」→「ＯＫ」、
/// 「Steam」→「Steam」、「v1.2.3」→「v1.2.3」）。訳にかな・漢字が 1 字でもあれば違う。
pub(crate) fn same_as_source(text: &str, ja: &str) -> bool {
    let fold = |t: &str| -> String {
        t.chars()
            .map(|c| match c {
                '\u{ff01}'..='\u{ff5e}' => char::from_u32(c as u32 - 0xfee0).unwrap_or(c),
                _ => c,
            })
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect()
    };
    let (a, b) = (fold(text), fold(ja));
    !a.is_empty() && a == b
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
    find_shift_until(img, at, sample, area, hint, full, far, None)
}

/// `find_shift_in` に、探すのをやめる時刻 `deadline` を付けた形（過ぎたら、見つかっていなければ None）。見つからない
/// 訳の探索は、候補を全部比べ終えるまで決まらず、字の多いページの段落 1 つで 0.4〜2 秒かかり、その間すべての訳が
/// 止まっていた（2026-12-11 の測り: docs/follow-cost-2026-12-11.md）。
#[allow(clippy::too_many_arguments)]
fn find_shift_until(
    img: &crate::wgc::Frame,
    at: Rect,
    sample: &[u8],
    area: Rect,
    hint: Option<(i32, i32)>,
    full: bool,
    far: bool,
    deadline: Option<Instant>,
) -> Option<(i32, i32)> {
    let (w, h) = (at.w as usize, at.h as usize);
    if w < 8 || h < 4 || sample.len() < w * h * 4 {
        return None;
    }
    if ink_ratio(&sample[..w * h * 4]) < MIN_INK {
        return None;
    }
    // 1 px 単位で比べて合わなかったずれのうち、違う画素が許す数を超えるまでに、いちばん多くの画素を比べられたもの
    let best: std::cell::Cell<Option<((i32, i32), usize)>> = std::cell::Cell::new(None);
    // 時刻を過ぎた（候補を比べずに諦める。64 候補ごとに時計を見る）
    let expired = std::sync::atomic::AtomicBool::new(false);
    let tries = std::sync::atomic::AtomicUsize::new(0);
    let over = || {
        use std::sync::atomic::Ordering::Relaxed;
        let Some(t) = deadline else { return false };
        if expired.load(Relaxed) {
            return true;
        }
        if tries.fetch_add(1, Relaxed) % 64 == 0 && Instant::now() >= t {
            expired.store(true, Relaxed);
            return true;
        }
        false
    };
    let try_fit = |d: (i32, i32), frac: (i32, i32)| -> Option<Result<(), usize>> {
        if over() {
            return None;
        }
        fit_at(img, at, sample, area, d, frac)
    };
    let fits = |d: (i32, i32), frac: (i32, i32)| match try_fit(d, frac) {
        Some(Ok(())) => true,
        Some(Err(n)) => {
            if frac == (0, 0) && best.get().is_none_or(|(_, m)| n > m) {
                best.set(Some((d, n)));
            }
            false
        }
        None => false,
    };
    let whole = |d: (i32, i32)| fits(d, (0, 0));
    // 低遅延: 近い順の候補を、いくつかのスレッドで分けて比べる（結果は 1 本で比べたときと同じ: いちばん前の合う候補、
    // 合わなければいちばん惜しかった候補）。字が書き換わって行き先が無い訳は、候補を全部比べ終えるまで決まらず、
    // 1920x1080 の会話の窓で見張り 1 回が 50〜90 ms 止まっていた（遅い回の原因の 1 位: 2026-12-06 の測り）
    let threads = if crate::lag::low_latency() { search_threads() } else { 1 };
    let find = |cands: &[(i32, i32)]| -> Option<(i32, i32)> {
        if threads <= 1 || cands.len() < 256 {
            return cands.iter().copied().find(|&d| whole(d));
        }
        let (i, near) = par_first(cands.len(), threads, |i| try_fit(cands[i], (0, 0)));
        if let Some(i) = i {
            return Some(cands[i]);
        }
        if let Some((i, n)) = near {
            if best.get().is_none_or(|(_, m)| n > m) {
                best.set(Some((cands[i], n)));
            }
        }
        None
    };
    if let Some(d) = hint.filter(|&d| whole(d)) {
        return Some(d);
    }
    if full {
        if let Some(d) = find(ring_offsets()) {
            return Some(d);
        }
        if far && !expired.load(std::sync::atomic::Ordering::Relaxed) {
            let vertical: Vec<(i32, i32)> = (SHIFT_XY + 1..area.h.max(1)).flat_map(|d| [(0, d), (0, -d)]).collect();
            if let Some(d) = find(&vertical) {
                return Some(d);
            }
            if !expired.load(std::sync::atomic::Ordering::Relaxed) {
                if let Some(d) = wide_shift(img, at, sample, area, whole) {
                    return Some(d);
                }
            }
        }
    }
    if expired.load(std::sync::atomic::Ordering::Relaxed) {
        return None;
    }
    // ヒント（ほかの訳で見つけたずれ）か、いちばん惜しかったずれと、その上下左右 1 px で、縦の端数・横の端数を許す
    let around = |d: (i32, i32)| {
        [d, (d.0, d.1 - 1), (d.0, d.1 + 1), (d.0 - 1, d.1), (d.0 + 1, d.1)]
            .into_iter()
            .find(|&c| fits(c, (0, 1)) || fits(c, (1, 0)))
    };
    hint.and_then(around).or_else(|| best.get().filter(|_| full).and_then(|(d, _)| around(d)))
}

/// `find_shift_in` の 1 つの候補の比べ方: 描いたときの文字の箱の画素 `sample`（画面の `at` の所）を `(dx, dy)` だけ
/// ずらした所が、今の絵 `img` と同じか。`(fx, fy)` が (0, 1) なら縦の隣、(1, 0) なら横の隣との間の濃さも同じとみなす
/// （端数の位置）。Some(Ok) = 同じ、Some(Err(n)) = n 点比べたところで違う画素が許す数を超えた、None = 比べなかった
/// （見えている所が足りない）・1 点も比べなかった。
fn fit_at(
    img: &crate::wgc::Frame,
    at: Rect,
    sample: &[u8],
    area: Rect,
    d: (i32, i32),
    frac: (i32, i32),
) -> Option<Result<(), usize>> {
    fit_at_share(img, at, sample, area, d, frac, 2)
}

/// `fit_at` の、見えている所が文字の箱の 1/`share` 以上あれば比べる形（`fit_at` は 1/2。端にかかった訳を、運んできた
/// 所の近くだけで確かめるときは 1/4: pipeline/edge.rs の `fit_near`）。
fn fit_at_share(
    img: &crate::wgc::Frame,
    at: Rect,
    sample: &[u8],
    area: Rect,
    (dx, dy): (i32, i32),
    (fx, fy): (i32, i32),
    share: i32,
) -> Option<Result<(), usize>> {
    let (w, h) = (at.w as usize, at.h as usize);
    if (dx, dy) == (0, 0) || w == 0 || sample.len() < w * h * 4 {
        return None;
    }
    let (iw, ih) = (img.w as usize, img.h as usize);
    // 見えている所（入れ物の見えている範囲と絵の中）だけで比べる。半分（1/`share`）以上見えていなければ決めない
    // （入れ物の端で切れていく文も追えるように。見えない所はオーバーレイが入れ物の外枠で切る）
    let moved = Rect { x: at.x + dx, y: at.y + dy, ..at };
    let v = clip(clip(moved, area), img.bounds());
    if v.w < 8 || v.h < 4 || (v.w * v.h) * share < at.w * at.h {
        return None;
    }
    let (bx0, by0) = ((v.x - moved.x) as usize, (v.y - moved.y) as usize);
    let (bx1, by1) = (bx0 + v.w as usize, by0 + v.h as usize);
    let (ox, oy) = ((moved.x - img.origin.0) as i64, (moved.y - img.origin.1) as i64);
    // 間引いて比べ、違う画素が 2% を超えたらすぐやめる
    let (mut n, mut bad) = (0usize, 0usize);
    let limit = ((bx1 - bx0) / 3 + 1) * ((by1 - by0) / 2 + 1) / 50 + 1;
    if (fx, fy) == (0, 0) {
        // 1 px 単位（いちばん多い形）: 行ごとに切り出して比べる（下の形と同じ結果）
        let gx0 = (ox + bx0 as i64) as usize;
        for y in (by0..by1).step_by(2) {
            let gy = (oy + y as i64) as usize;
            let srow = &sample[y * w * 4..(y + 1) * w * 4];
            let irow = &img.bgra[gy * iw * 4..(gy + 1) * iw * 4];
            for x in (bx0..bx1).step_by(3) {
                let (a, b) = (&srow[x * 4..x * 4 + 3], &irow[(gx0 + x - bx0) * 4..(gx0 + x - bx0) * 4 + 3]);
                n += 1;
                let differs = (a[0] as i32 - b[0] as i32).abs() > 40
                    || (a[1] as i32 - b[1] as i32).abs() > 40
                    || (a[2] as i32 - b[2] as i32).abs() > 40;
                if differs {
                    bad += 1;
                    if bad > limit {
                        return Some(Err(n));
                    }
                }
            }
        }
        return (n > 0).then_some(Ok(()));
    }
    let px = |x: usize, y: usize, k: usize| img.bgra[(y * iw + x) * 4 + k] as i32;
    for y in (by0..by1).step_by(2) {
        for x in (bx0..bx1).step_by(3) {
            let s = (y * w + x) * 4;
            let (gx, gy) = ((ox + x as i64) as usize, (oy + y as i64) as usize);
            n += 1;
            let old = |k: usize| sample[s + k] as i32;
            let mut differs = (0..3).any(|k| (old(k) - px(gx, gy, k)).abs() > 40);
            if differs {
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
                    return Some(Err(n));
                }
            }
        }
    }
    (n > 0).then_some(Ok(()))
}

/// 低遅延のとき、ずれを探すのに使うスレッドの数（論理コアの半分、8 まで）
fn search_threads() -> usize {
    static N: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *N.get_or_init(|| std::thread::available_parallelism().map_or(4, |n| (n.get() / 2).clamp(2, 8)))
}

/// 0..n のうち `test` が Some(Ok) になるいちばん前の番号を、`threads` 本で分けて探す（番号を交互に受け持ち、前の番号で
/// 見つかったら、それより後ろは比べない）。見つからなければ、Some(Err(m)) の m がいちばん大きい番号（同じなら前の番号）と
/// その m も返す（1 本で前から比べて「より大きければ替える」と同じ）。
fn par_first(
    n: usize,
    threads: usize,
    test: impl Fn(usize) -> Option<Result<(), usize>> + Sync,
) -> (Option<usize>, Option<(usize, usize)>) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let found = AtomicUsize::new(usize::MAX);
    let nears: Vec<Option<(usize, usize)>> = std::thread::scope(|s| {
        let handles: Vec<_> = (0..threads)
            .map(|t| {
                let (found, test) = (&found, &test);
                s.spawn(move || {
                    let mut near: Option<(usize, usize)> = None;
                    let mut i = t;
                    while i < n && i < found.load(Ordering::Relaxed) {
                        match test(i) {
                            Some(Ok(())) => {
                                found.fetch_min(i, Ordering::Relaxed);
                                break;
                            }
                            Some(Err(m)) if near.is_none_or(|(_, b)| m > b) => near = Some((i, m)),
                            _ => {}
                        }
                        i += threads;
                    }
                    near
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap_or(None)).collect()
    });
    let f = found.load(Ordering::Relaxed);
    if f != usize::MAX {
        return (Some(f), None);
    }
    let near = nears.into_iter().flatten().fold(None, |acc: Option<(usize, usize)>, (i, m)| match acc {
        Some((j, b)) if b > m || (b == m && j < i) => Some((j, b)),
        _ => Some((i, m)),
    });
    (None, near)
}

/// 小さな動き（設定 `fine_motion`）を探す範囲（縦横 px）と、合うとみなす違いの大きさ（字の濃さの差に対する割合）
const FINE_R: i32 = 4;
const FINE_MATCH: f32 = 0.55;

/// 縦横 ±`FINE_R` px の中で、描いたときの文字の箱の画素 `sample`（画面の `at` の所）といちばん合うずれ（動いていない
/// (0, 0) も含む）。端数の位置で揺れる字は、どのずれでも画素が少しずつ違うので、「合う最初のずれ」でなく「いちばん合う
/// ずれ」を選ぶ（前は 1 px 先の別の所に当たって 15 px ずれたり、隠したりしていた）。いちばん合っても、明るさの差の平均が
/// 字の濃さ（字と地の明るさの差の平均）の `FINE_MATCH` 倍を超えれば、別の文か大きく動いた: None（いつもの探し方に任せる）。
#[cfg(test)]
fn local_shift(img: &crate::wgc::Frame, at: Rect, sample: &[u8], area: Rect) -> Option<(i32, i32)> {
    local_shift_masked(img, at, sample, &[], area)
}

/// `local_shift` の、元の字の画素 `mask`（文字の箱の大きさ。空なら全部の画素）にかかる 2x2 だけで比べる版。
/// 半透明の字の後ろで地が動くと（ゲームのメニューの後ろの 3D の絵）、全部の画素で比べると地の模様がいちばん合うずれ
/// （カメラの揺れ）が選ばれ、訳がそれについて行って、動いていない字から外れていった（試しの動画
/// tools/moving-ground-replay.py: 36 秒で 133 回ずらし、10 px 以上外れた訳 3 つ）。字の画素だけなら、字の動きで決まる
fn local_shift_masked(
    img: &crate::wgc::Frame,
    at: Rect,
    sample: &[u8],
    mask: &[u8],
    area: Rect,
) -> Option<(i32, i32)> {
    let (w, h) = (at.w as usize, at.h as usize);
    if w < 8 || h < 4 || sample.len() < w * h * 4 {
        return None;
    }
    let luma = |p: &[u8]| (p[0] as i32 * 29 + p[1] as i32 * 150 + p[2] as i32 * 77) >> 8;
    // 2x2 の平均の明るさで比べる（端数の位置で描かれた細い線は、半 px ずれると 1 px の濃い線が 2 px の薄い線になる。
    // 平均すれば違いが小さくなる。別の文との違いは大きいまま）。描いたときの絵は、縦横 2 px ごとの nx x ny 個の点
    let (nx, ny) = ((w - 1).div_ceil(2), (h - 1).div_ceil(2));
    let mut s = Vec::with_capacity(nx * ny);
    for y in (0..h - 1).step_by(2) {
        let at = |x: usize, y: usize| luma(&sample[(y * w + x) * 4..(y * w + x) * 4 + 3]);
        s.extend((0..w - 1).step_by(2).map(|x| (at(x, y) + at(x + 1, y) + at(x, y + 1) + at(x + 1, y + 1) + 2) / 4));
    }
    let mut ls = s.clone();
    ls.sort_unstable();
    let median = ls[ls.len() / 2];
    let contrast = s.iter().map(|l| (l - median).abs()).sum::<i32>() as f32 / s.len() as f32;
    if contrast < 4.0 {
        return None; // 字がほとんど無い（地だけ）
    }
    // 字の画素を含む 2x2（少なすぎれば全部で比べる）
    let cells: Vec<bool> = if mask.len() == w * h {
        let mut on = vec![false; nx * ny];
        for y in 0..h {
            for x in 0..w {
                let (i, j) = (x / 2, y / 2);
                if mask[y * w + x] != 0 && i < nx && j < ny {
                    on[j * nx + i] = true;
                }
            }
        }
        if on.iter().filter(|&&b| b).count() >= 12 { on } else { Vec::new() }
    } else {
        Vec::new()
    };
    // 今の絵の、探す範囲（文字の箱を ±FINE_R 広げた所）の明るさと 2x2 の平均を、先に 1 回だけ作る。前は、ずれ 81 通りの
    // それぞれで、点ごとに 4 画素の明るさを計算し直していて、訳 1 つに 1〜2 ms かかっていた（揺れるメニューの 28 個で、
    // 見張り 1 回のうち 24 ms: docs/review-speed-quality-model-2026-11-12.md の再生の試し）。結果は前と同じ
    let r = FINE_R as usize;
    let (wx0, wy0, lw, lh) = (at.x - FINE_R, at.y - FINE_R, w + 2 * r, h + 2 * r);
    let bounds = img.bounds();
    let (iw, (ox, oy)) = (img.w as usize, img.origin);
    let (x_lo, x_hi) = (wx0.max(bounds.x), (wx0 + lw as i32).min(bounds.x + bounds.w));
    let (y_lo, y_hi) = (wy0.max(bounds.y), (wy0 + lh as i32).min(bounds.y + bounds.h));
    // 絵の外は 0 のまま（外にかかる点は、下で数えない）
    let mut lum = vec![0u8; lw * lh];
    if x_lo < x_hi {
        for sy in y_lo..y_hi {
            let src = ((sy - oy) as usize * iw + (x_lo - ox) as usize) * 4;
            let dst = (sy - wy0) as usize * lw + (x_lo - wx0) as usize;
            let n = (x_hi - x_lo) as usize;
            for (d, p) in lum[dst..dst + n].iter_mut().zip(img.bgra[src..src + n * 4].chunks_exact(4)) {
                *d = luma(p) as u8;
            }
        }
    }
    let mut avg = vec![0u8; lw * lh];
    for ly in 0..lh - 1 {
        let (a, b) = (&lum[ly * lw..(ly + 1) * lw], &lum[(ly + 1) * lw..(ly + 2) * lw]);
        for (lx, d) in avg[ly * lw..(ly + 1) * lw - 1].iter_mut().enumerate() {
            *d = ((a[lx] as u32 + a[lx + 1] as u32 + b[lx] as u32 + b[lx + 1] as u32 + 2) / 4) as u8;
        }
    }
    // 点 2i（0 から n 個）のうち、見えている所 [lo, end) に 2x2 が収まる i の範囲
    let span = |lo: i32, end: i32, n: usize| -> (usize, usize) {
        (((lo.max(0) + 1) / 2) as usize, (((end - 2).div_euclid(2) + 1).max(0) as usize).min(n))
    };
    let mut best: Option<((i32, i32), f32)> = None;
    for dy in -FINE_R..=FINE_R {
        for dx in -FINE_R..=FINE_R {
            let moved = Rect { x: at.x + dx, y: at.y + dy, ..at };
            let v = clip(clip(moved, area), bounds);
            if v.w * v.h * 4 < at.w * at.h * 3 {
                continue; // 4 分の 3 以上見えていなければ比べない
            }
            let (i0, i1) = span(v.x - moved.x, v.x + v.w - moved.x, nx);
            let (j0, j1) = span(v.y - moved.y, v.y + v.h - moved.y, ny);
            if i0 >= i1 || j0 >= j1 {
                continue;
            }
            let (px, py) = ((dx + FINE_R) as usize, (dy + FINE_R) as usize);
            let (mut sum, mut count) = (0i64, 0usize);
            for j in j0..j1 {
                let now = &avg[(py + 2 * j) * lw + px..];
                let then = &s[j * nx..(j + 1) * nx];
                if cells.is_empty() {
                    sum += (i0..i1).map(|i| (now[2 * i] as i32 - then[i]).abs() as i64).sum::<i64>();
                    count += i1 - i0;
                } else {
                    for i in (i0..i1).filter(|&i| cells[j * nx + i]) {
                        sum += (now[2 * i] as i32 - then[i]).abs() as i64;
                        count += 1;
                    }
                }
            }
            if count == 0 {
                continue;
            }
            let m = sum as f32 / count as f32;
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

/// `local_shift` の前の作り（ずれごとに、点ごとの明るさを計算し直す）。試験で、新しい作りと同じ結果になるかを見る。
#[cfg(test)]
fn local_shift_reference(img: &crate::wgc::Frame, at: Rect, sample: &[u8], area: Rect) -> Option<(i32, i32)> {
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

fn retry_with_found(
    areas: &[Rect],
    shifts: &mut [Option<(i32, i32)>],
    mut fit: impl FnMut(usize, (i32, i32)) -> Option<(i32, i32)>,
) {
    let found = shifts.to_vec();
    for k in (0..found.len()).filter(|&k| found[k].is_none()) {
        let same = |j: &usize| areas[*j] == areas[k];
        let ds: Vec<(i32, i32)> = (0..found.len()).filter(same).filter_map(|j| found[j]).collect();
        let mut tries: Vec<(usize, (i32, i32))> = Vec::new();
        for &d in &ds {
            if !tries.iter().any(|&(_, e)| near_shift(e, d)) {
                tries.push((ds.iter().filter(|&&e| near_shift(e, d)).count(), d));
            }
        }
        tries.sort_by_key(|&(votes, _)| std::cmp::Reverse(votes));
        shifts[k] = tries.into_iter().take(RETRY_SHIFTS).find_map(|(_, d)| fit(k, d));
    }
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

    #[test]
    fn only_english_windows_keep_unknown_words_as_names() {
        use crate::lang::Source;
        assert_eq!(fixed_label("Einstellungen", Source::De), None, "英語の辞書に無くても、独語の項目名は訳す");
        assert_eq!(fixed_label("apply", Source::De), None);
        assert_eq!(fixed_label("Apply", Source::En).as_deref(), Some("適用"));
        assert_eq!(fixed_label("Apply", Source::Ru).as_deref(), Some("適用"), "露語の窓の英語の札");
        if crate::spell::known("church").is_some() {
            assert_eq!(fixed_label("Cursenday", Source::En).as_deref(), Some("Cursenday"));
        }
    }

    #[test]
    fn the_same_spelling_in_another_latin_language_has_its_own_memory() {
        use crate::lang::Source;
        assert_eq!(memory_app("game.exe", Source::En), "game.exe");
        assert_eq!(memory_app("game.exe", Source::Ko), "game.exe", "書きが違えば文も違うので、今までの記録を使う");
        assert_ne!(memory_app("game.exe", Source::De), memory_app("game.exe", Source::En));
        assert_ne!(memory_app("game.exe", Source::De), memory_app("game.exe", Source::Fr));
    }

    /// 言語パックを入れる前に読み始めた言語も、入れたあとは、起動し直さなくてもその言語の OCR で読む
    #[test]
    fn a_language_pack_installed_later_is_used() {
        use crate::lang::Source;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
        static INSTALLED: AtomicBool = AtomicBool::new(false);
        static MADE: AtomicUsize = AtomicUsize::new(0);
        // 中身はどれも英語の OCR。入ったあとは、名前だけその言語の物にする
        fn open(source: Source) -> windows::core::Result<Ocr> {
            MADE.fetch_add(1, SeqCst);
            let mut e = Ocr::for_tags(Source::En.ocr_tags(), source)?;
            if INSTALLED.load(SeqCst) {
                e.language = source.ocr_tags()[0].into();
            } else if !source.latin() {
                return Err(windows::Win32::Foundation::E_FAIL.into());
            }
            Ok(e)
        }
        let mut langs = OcrLangs { open, have: |_| INSTALLED.load(SeqCst), ..OcrLangs::new(Ocr::new().unwrap()) };
        for _ in 0..2 {
            assert!(langs.engine(Source::De).borrowed(), "独語は、英語の OCR で代わりに読む");
            assert_eq!(langs.engine(Source::Ru).source, Source::En, "露語は読めない");
        }
        assert_eq!(MADE.load(SeqCst), 2, "読むたびには作らない");
        INSTALLED.store(true, SeqCst);
        for _ in 0..2 {
            assert_eq!(langs.engine(Source::De).language, "de-DE");
            assert_eq!(langs.engine(Source::Ru).source, Source::Ru);
        }
        assert_eq!(MADE.load(SeqCst), 4, "入ったら 1 回だけ作り直す");
    }

    /// 読み取りの係が NPU の返事を待っている間（最大 15 秒）に外しても、本体を止めない（止めると、キーが効かず、
    /// 操作パネルには「停止中」と出る）
    #[test]
    fn detaching_does_not_wait_for_a_stuck_reader() {
        let mut readers = Readers::new(Translator::start("mock").unwrap(), Arc::new(Mutex::new(Tm::in_memory())));
        let ended = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let stuck = |key: isize, readers: &mut Readers| {
            let (tx, _rx) = mpsc::channel();
            let (free, wait) = mpsc::channel::<()>();
            let n = ended.clone();
            let join = std::thread::spawn(move || {
                let _ = wait.recv_timeout(Duration::from_secs(3));
                n.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            });
            readers.live.insert(key, ReaderHandle { picked: None, tx, join: Some(join) });
            free
        };
        let (a, b) = (stuck(1, &mut readers), stuck(2, &mut readers));
        let started = Instant::now();
        readers.stop(1);
        assert!(started.elapsed() < Duration::from_secs(1), "外すのに {:?}", started.elapsed());
        assert_eq!(readers.targets(), vec![2], "外した窓は、もう数えない");
        assert_eq!(ended.load(std::sync::atomic::Ordering::SeqCst), 0);
        // すぐ終わる係は、終わるまで待つ（ふだんの外し方は変えない）
        b.send(()).unwrap();
        readers.stop(2);
        assert_eq!(ended.load(std::sync::atomic::Ordering::SeqCst), 1);
        // kasane を終わるときは、手放した係も終わるのを待つ
        a.send(()).unwrap();
        drop(readers);
        assert_eq!(ended.load(std::sync::atomic::Ordering::SeqCst), 2);
    }

    /// 試験が告げた結果を、依頼ごとに 1 つずつ返すエンジン（`Ok` なら訳を 1 つ届ける）。告げるまでは、訳している途中
    struct Told(mpsc::Receiver<Result<(), engine::Failure>>);

    impl engine::Engine for Told {
        fn name(&self) -> &'static str {
            "mock"
        }

        fn translate(
            &mut self,
            req: &engine::Request,
            on: &mut dyn FnMut(&[u32], &str, bool),
        ) -> Result<(), engine::Failure> {
            let told = self.0.recv_timeout(Duration::from_secs(5)).expect("試験が結果を告げる");
            if told.is_ok() {
                on(&[req.blocks[0].id], "訳", false);
            }
            told
        }
    }

    fn told_engine() -> (Sender<Result<(), engine::Failure>>, EngineHandle) {
        let (tell, told) = mpsc::channel();
        let told = Mutex::new(Some(told));
        let make: MakeEngine = Arc::new(move || {
            let told = told.lock().unwrap().take().expect("作るのは 1 度だけ");
            Ok(Box::new(Told(told)) as Box<dyn engine::Engine>)
        });
        (tell, Translator::spawn_with(make, false).unwrap())
    }

    fn ask_for(text: &str) -> engine::Request {
        let block = engine::ReqBlock { id: 1, role: "text", text: text.into(), max: None, ctx: false, ja: None };
        engine::Request {
            process: "a.exe".into(),
            title: String::new(),
            kind: "desktop",
            blocks: vec![block],
            context: false,
            source: crate::lang::Source::En,
            terms: Vec::new(),
            again: 0,
        }
    }

    fn refuse(refusal: engine::Refusal) -> Result<(), engine::Failure> {
        Err(engine::Failure { text: "断られた".into(), refusal: Some(refusal) })
    }

    #[test]
    fn a_refusal_stays_until_a_translation_arrives() {
        let (tell, handle) = told_engine();
        let translator = Translator::with(handle);
        let after = |result: Result<(), engine::Failure>| {
            tell.send(result).unwrap();
            let _ = translator.translate_wait(ask_for("Save"));
            translator.refused()
        };
        assert_eq!(after(Err("応答がありません".into())), None, "通信の途切れは、断りではない");
        let key = Some(engine::Refusal::Key.message());
        assert_eq!(after(refuse(engine::Refusal::Key)), key);
        assert_eq!(after(Err("応答がありません".into())), key, "あとの途切れで、断られた理由を忘れない");
        assert_eq!(after(Ok(())), None, "訳が 1 つ届いた");
    }

    /// 数を落とした訳は、読み手に届けずに訳し直す。それでも、サービスは断っていない
    #[test]
    fn a_translation_without_its_number_still_ends_the_refusal() {
        let (tell, handle) = told_engine();
        let translator = Translator::with(handle);
        tell.send(refuse(engine::Refusal::Quota)).unwrap();
        let _ = translator.translate_wait(ask_for("Save 5 files"));
        assert_eq!(translator.refused(), Some(engine::Refusal::Quota.message()));
        for _ in ["訳", "訳し直し"] {
            tell.send(Ok(())).unwrap();
        }
        translator.translate_wait(ask_for("Save 5 files")).unwrap();
        assert_eq!(translator.refused(), None);
    }

    /// 決めた訳を、頼まれた順に返すエンジン（1 回目の訳、数を目印にした訳し直し）
    struct Says(std::collections::VecDeque<&'static str>);

    impl engine::Engine for Says {
        fn name(&self) -> &'static str {
            "mock"
        }

        fn translate(
            &mut self,
            req: &engine::Request,
            on: &mut dyn FnMut(&[u32], &str, bool),
        ) -> Result<(), engine::Failure> {
            on(&[req.blocks[0].id], self.0.pop_front().expect("頼まれた数だけ用意する"), false);
            Ok(())
        }
    }

    #[test]
    fn missing_sign_alone_does_not_trigger_a_second_translation() {
        let make: MakeEngine =
            Arc::new(|| Ok(Box::new(Says(["現在の温度:10度。昨日:+ 10度。"].into())) as Box<dyn engine::Engine>));
        let translator = Translator::with(Translator::spawn_with(make, false).unwrap());
        let replies =
            translator.translate_wait(ask_for("Current temperature: -10 degrees. Yesterday: +10 degrees.")).unwrap();
        assert_eq!(replies[0].1, "現在の温度:-10度。昨日:+ 10度。");
    }

    /// 訳し直しても数がそろわないときは、最初の訳と訳し直しのうち、数の合い方が良い方を届ける
    #[test]
    fn the_retry_is_used_only_when_its_numbers_are_closer() {
        let src = "Your 1.6 saves load on 1.7, and 1.7 saves also work on 1.6.";
        let said = |first: &'static str, again: &'static str| {
            let says = Mutex::new(Some(Says([first, again].into())));
            let make: MakeEngine =
                Arc::new(move || Ok(Box::new(says.lock().unwrap().take().expect("作るのは 1 度だけ")) as Box<dyn engine::Engine>));
            let translator = Translator::with(Translator::spawn_with(make, false).unwrap());
            translator.translate_wait(ask_for(src)).unwrap().pop().unwrap().1
        };
        let all = "1.6 のセーブは 1.7 で読め、1.7 のセーブも 1.6 で動く。";
        // 数の個数が同じで、丸めると同じ値になる誤訳でも訳し直す。
        assert_eq!(said("1.6 は 1.8 で読め、1.7 は 1.6 で動く。", "X1 のセーブは X2 で読め、X3 のセーブも X4 で動く。"), all);
        assert_eq!(said("1.6 のセーブは 1.7 で読める。", "X1 のセーブは X2 で読め、X3 のセーブも X4 で動く。"), all);
        // 目印が欠けた訳し直しでも、数を 2 つ落とした最初の訳よりは近い
        assert_eq!(said("1.6.7 で動く。", "X1 のセーブは X2 で読める。"), "1.6 のセーブは 1.7 で読める。");
        // 同じか悪ければ、最初の訳（目印の無い、自然な文）
        assert_eq!(said("1.6 のセーブは 1.7 で読める。", "X1 を X2 へ。"), "1.6 のセーブは 1.7 で読める。");
        assert_eq!(said("1.6 のセーブは 1.7 で読める。", "X のセーブ。"), "1.6 のセーブは 1.7 で読める。");
    }

    #[test]
    fn numbers_are_checked_when_a_draft_is_replaced() {
        use crate::panel::ChangedNumbers::{Show, Source};
        let src = "Version 1.7 costs 19.99";
        let right = "1.7 は 19.99 です";
        let wrong = "1.8 は 19.99 です";
        assert!(!allow_numbers(src, None, wrong, Source));
        assert!(allow_numbers(src, None, wrong, Show));
        for rule in [Show, Source] {
            assert!(!allow_numbers(src, Some(right), wrong, rule));
            assert!(allow_numbers(src, Some(wrong), right, rule));
            assert!(!allow_numbers("10 dollars", Some("10ドル"), "10万ドル", rule));
        }
        assert!(allow_numbers(src, Some("有料"), wrong, Show));
        assert!(!allow_numbers(src, Some("有料"), wrong, Source));
    }

    #[test]
    fn a_translation_with_changed_numbers_is_withheld_only_by_choice() {
        use crate::panel::ChangedNumbers::{Show, Source};
        let (src, wrong) = ("Restores 50 HP and costs 20 gold", "HP を 20 回復する");
        assert!(!withheld(src, wrong, Show));
        assert!(withheld(src, wrong, Source));
        assert!(!withheld(src, "HP を 50 回復し、20 ゴールドかかる", Source));
        assert_eq!(crate::panel::options_from(None).changed_numbers, Show);
        let set = serde_json::json!({ "changed_numbers": "source" });
        assert_eq!(crate::panel::options_from(Some(&set)).changed_numbers, Source);
    }

    #[test]
    fn a_new_engine_or_key_starts_without_the_old_refusal() {
        let (tell, old) = told_engine();
        let translator = Translator::with(old);
        tell.send(refuse(engine::Refusal::Key)).unwrap();
        let _ = translator.translate_wait(ask_for("Save"));
        assert!(translator.refused().is_some());
        // 前のエンジンが訳している途中で差し替える（鍵を入れ直したときも、作り直して差し替える: main.rs の reload_engine）
        let (reply, late) = mpsc::channel();
        translator.submit(Job { req: ask_for("Open"), gen: 2, reply, finished: Arc::default() }).unwrap();
        let (_tell_new, new) = told_engine();
        translator.replace(new);
        assert_eq!(translator.refused(), None);
        tell.send(refuse(engine::Refusal::Key)).unwrap();
        let done = late.recv_timeout(Duration::from_secs(5));
        assert!(matches!(done, Ok(ReaderMsg::Done { gen: 2, error: Some(_) })));
        assert_eq!(translator.refused(), None, "前のエンジンに遅れて届いた断りは、いまのエンジンの物ではない");
    }

    /// 送りすぎ（429）は、混んでいるだけのこともある。1 度では出さず、訳が 1 つも来ないまま続いたら出す
    #[test]
    fn too_many_requests_is_told_only_when_it_goes_on() {
        let (refused, start) = (Refused::default(), Instant::now());
        let at = |secs: f32| start + Duration::from_secs_f32(secs);
        let rate = Some(engine::Refusal::Rate);
        // 1 回で返す DeepL: 5 秒あけて（BACKOFF）頼み直しても、まだ断られた
        refused.refuse(engine::Refusal::Rate, at(0.0), at(0.2));
        refused.refuse(engine::Refusal::Rate, at(0.1), at(0.4));
        assert_eq!(refused.at(at(4.9)), None, "ほとんど同時に頼んだ 2 つが断られただけ");
        refused.refuse(engine::Refusal::Rate, at(5.2), at(5.4));
        assert_eq!(refused.at(at(5.4)), rate);
        // 訳が届いたら、数え直す
        refused.clear(at(7.0));
        refused.refuse(engine::Refusal::Rate, at(8.0), at(8.2));
        assert_eq!(refused.at(at(8.2)), None);
        // 自分で間をあけて送り直す Azure・Sarashina: 1 つの依頼の間に続いた
        refused.clear(at(9.0));
        refused.refuse(engine::Refusal::Rate, at(10.0), at(16.4));
        assert_eq!(refused.at(at(16.4)), rate);
        // 鍵と今月分は、待っても変わらないので、すぐ出す
        for refusal in [engine::Refusal::Key, engine::Refusal::Quota] {
            refused.refuse(refusal, at(20.0), at(20.2));
            assert_eq!(refused.at(at(20.2)), Some(refusal));
        }
    }

    /// 長い依頼の途中まで訳が届いていて、最後に 1 度だけ断られたのは、続いたうちに入らない
    #[test]
    fn a_translation_in_the_middle_of_a_request_starts_the_count_again() {
        let (refused, start) = (Refused::default(), Instant::now());
        let at = |secs: f32| start + Duration::from_secs_f32(secs);
        refused.clear(at(6.0));
        refused.refuse(engine::Refusal::Rate, at(0.0), at(6.2));
        assert_eq!(refused.at(at(6.2)), None);
        refused.refuse(engine::Refusal::Rate, at(11.2), at(11.4));
        assert_eq!(refused.at(at(11.4)), Some(engine::Refusal::Rate));
    }

    /// 鍵が違うと分かったあとの 429 は、鍵が通った印ではない
    #[test]
    fn too_many_requests_does_not_hide_a_bad_key() {
        let (refused, start) = (Refused::default(), Instant::now());
        let at = |secs: f32| start + Duration::from_secs_f32(secs);
        for refusal in [engine::Refusal::Key, engine::Refusal::Quota] {
            refused.refuse(refusal, at(0.0), at(0.2));
            for t in [5.0, 10.0, 15.0] {
                refused.refuse(engine::Refusal::Rate, at(t), at(t + 0.2));
                assert_eq!(refused.at(at(t + 0.2)), Some(refusal));
            }
        }
    }

    /// 訳す窓が無くなると、次の訳も来ない。1 分ごとに戻る上限を、いつまでも出しておかない
    #[test]
    fn too_many_requests_is_forgotten_after_a_minute() {
        let (refused, start) = (Refused::default(), Instant::now());
        let at = |secs: f32| start + Duration::from_secs_f32(secs);
        refused.refuse(engine::Refusal::Rate, at(0.0), at(10.0));
        assert_eq!(refused.at(at(69.0)), Some(engine::Refusal::Rate));
        assert_eq!(refused.at(at(70.0)), None);
        refused.refuse(engine::Refusal::Rate, at(600.0), at(600.2));
        assert_eq!(refused.at(at(600.2)), None, "前に断られたときの続きではない");
        refused.refuse(engine::Refusal::Quota, at(700.0), at(700.2));
        assert_eq!(refused.at(at(7000.0)), Some(engine::Refusal::Quota), "今月分は、1 分では戻らない");
    }

    /// 1 つの依頼の中で送り直していた間（Azure・Sarashina）も、断られていた長さに数える
    #[test]
    fn the_time_spent_inside_a_request_counts() {
        let (tell, handle) = told_engine();
        let refused = handle.refused.clone();
        let translator = Translator::with(handle);
        let wait = Duration::from_millis(60);
        let telling = std::thread::spawn(move || {
            std::thread::sleep(wait);
            tell.send(refuse(engine::Refusal::Rate)).unwrap();
        });
        let _ = translator.translate_wait(ask_for("Save"));
        telling.join().unwrap();
        let r = refused.0.lock().unwrap().refusing.expect("断られた");
        assert!(r.last.duration_since(r.from) >= wait, "{:?}", r.last.duration_since(r.from));
    }

    #[test]
    fn a_frame_without_the_expected_move_means_it_stopped() {
        let frame = 166_667i64;
        // 1 コマに 2.7 px 動いていた字が、次の絵で動いていない: その 1 枚で止まったと分かる
        let mut p = Pace::new(0);
        (1..=4).for_each(|k| p.moved(k * frame, 2.7));
        assert!(p.stopped_in_frame(5 * frame));
        // 1 コマに 0.5 px の字は、動いていても 1 px 単位では動いて見えない回がある: 1 枚では決めない
        let mut p = Pace::new(0);
        (1..=4).for_each(|k| p.moved(k * 2 * frame, 1.0));
        assert!(!p.stopped_in_frame(9 * frame));
        assert!(p.stopped_in_frame(11 * frame));
        // 同じ絵から続けて測った、間の短すぎる絵では決めない
        let mut p = Pace::new(0);
        (1..=4).for_each(|k| p.moved(k * frame, 40.0));
        assert!(!p.stopped_in_frame(4 * frame + 50_000));
    }

    /// 画面が止まると絵が届かない。次の絵が来るはずの頃を過ぎたら、止まったと決める
    #[test]
    fn silence_after_a_move_means_it_stopped() {
        let ms = |v: f64| (v * 10_000.0) as i64;
        let silent = |p: &Pace, at: f64, floor: i64| p.stopped_by_silence(ms(at), ms(7.0), floor);
        // 全力: 16.7 ms おきに届く。撮ってから届くまで 7 ms。続けて 2 枚抜けて 50 ms 空くことがある（実測）ので、
        // そこまでは待つ（動いている最中に止めると、動きが荒れる）
        let mut p = Pace::new(ms(0.0));
        p.moved(ms(16.7), 3.0);
        p.moved(ms(33.4), 3.0);
        assert!(!silent(&p, 33.4 + 50.0 + 7.0, FRAME_FLOOR_FAST), "2 枚抜けただけでは、決めない");
        assert!(silent(&p, 33.4 + 68.0, FRAME_FLOOR_FAST), "4 コマのうちに気づく");
        // もっと間のあく動きは、その間だけ待つ
        p.moved(ms(113.4), 3.0);
        p.moved(ms(130.1), 3.0);
        assert!(!silent(&p, 130.1 + 80.0 + 7.0, FRAME_FLOOR_FAST));
        // ふつうの設定: 絵は 50〜67 ms おきまで。間隔が短く見えても、それより早くは決めない
        let mut p = Pace::new(ms(0.0));
        p.moved(ms(33.4), 3.0);
        assert!(!silent(&p, 33.4 + 66.7 + 7.0, FRAME_FLOOR));
        assert!(silent(&p, 33.4 + 84.0, FRAME_FLOOR));
    }

    /// 届くまでの遅れは、時計のずれで負に見えたり、混んで長く見えたりする
    #[test]
    fn silence_does_not_trust_an_odd_delivery_time() {
        let p = Pace::new(0);
        assert!(!p.stopped_by_silence(250_000 + 40_000, -20_000, 166_667), "負でも、5 ms は見込む");
        assert!(p.stopped_by_silence(600_000, 5_000_000, 166_667), "長くても、30 ms まで");
    }

    #[test]
    fn context_nearest_to_the_new_text_comes_first() {
        let at = |x, y| Rect { x, y, w: 100, h: 20 };
        let new = [at(0, 500)];
        // 上の帯・すぐ上の行・離れた右の欄・重なる物
        let around = [at(0, 0), at(0, 470), at(400, 500), at(50, 505)];
        assert_eq!(nearest_first(&around, &new), [3, 1, 2, 0]);
        // 新しい文が 2 つなら、近い方からの距離
        assert_eq!(nearest_first(&around, &[at(0, 500), at(0, 30)]), [3, 0, 1, 2]);
    }

    #[test]
    fn without_capture_or_ocr_the_default_reads_with_uia_and_says_why() {
        // ふつう: 設定どおり（書いていなければ切）、知らせ無し
        assert_eq!(read_plan(None, None, None), (false, None));
        assert_eq!(read_plan(Some(true), None, None), (true, None));
        // OCR が使えない窓: 書いていなければ UIA で読む。切と書いてあれば読まないが、理由を知らせる
        let (on, note) = read_plan(None, None, Some("no English OCR"));
        assert!(on && note.as_deref().is_some_and(|n| n.contains("no English OCR") && n.contains("代わりに")));
        let (on, note) = read_plan(Some(false), None, Some("no English OCR"));
        assert!(!on && note.as_deref().is_some_and(|n| n.contains("訳せません")));
        // 窓の取り込みが使えない窓も同じ（OCR に渡す絵が無い）
        let (on, note) = read_plan(None, Some("WGC unavailable"), None);
        assert!(on && note.as_deref().is_some_and(|n| n.contains("WGC unavailable")));
        assert!(read_plan(Some(true), Some("x"), None).0);
    }

    #[test]
    fn read_notes_are_per_window_and_cleared() {
        set_read_note(-7, Some("note a"));
        set_read_note(-8, Some("note b"));
        let notes = read_notes();
        assert!(notes.contains(&(-7, "note a".into())) && notes.contains(&(-8, "note b".into())));
        set_read_note(-7, None);
        set_read_note(-8, None);
        assert!(!read_notes().iter().any(|(k, _)| *k == -7 || *k == -8));
    }

    /// 掘る係が終わるまで待つ（試験用。5 秒まで）
    fn wait_mined(cache: &GlossaryCache) {
        let until = Instant::now() + Duration::from_secs(5);
        while !cache.job.as_ref().is_some_and(|j| j.is_finished()) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn a_glossary_from_before_the_memory_was_cleared_is_not_used() {
        use std::sync::atomic::Ordering;
        let mut tm = Tm::in_memory();
        tm.put("game.exe", "line", "Bruno left", "ブルーノは去った", "deepl");
        tm.put("game.exe", "line", "Ask Bruno", "ブルーノに聞いて", "deepl");
        let generation = tm.generation();
        let tm = Arc::new(Mutex::new(tm));
        let mut cache = GlossaryCache::default();
        let first = generation.load(Ordering::Acquire);
        assert!(cache.due(first) && cache.get(first).is_none());
        // 掘っているあいだに翻訳メモリを消した: その結果は使わず、すぐ掘り直す
        cache.start(tm.clone(), "game.exe".into());
        wait_mined(&cache);
        tm.lock().unwrap().clear();
        let cleared = generation.load(Ordering::Acquire);
        assert_eq!(cleared, first + 1);
        assert_eq!(cache.collect(cleared), None);
        assert!(cache.get(cleared).is_none() && cache.due(cleared));
        // いまの世代から掘った用語帳は使う（掘り直すのは GLOSSARY_EVERY のあと）
        tm.lock().unwrap().put("game.exe", "line", "Bruno left", "ブルーノは去った", "deepl");
        tm.lock().unwrap().put("game.exe", "line", "Ask Bruno", "ブルーノに聞いて", "deepl");
        cache.start(tm.clone(), "game.exe".into());
        wait_mined(&cache);
        let note = cache.collect(cleared);
        // 綴り辞書が使えない環境でも、空の用語帳を採用し、世代が変われば捨てる。
        let expected = if crate::spell::known("bruno").is_none() { None } else { Some("ブルーノ") };
        let count = usize::from(expected.is_some());
        assert!(note.is_some_and(|(rows, names, _)| rows == 2 && names == count), "{note:?}");
        let glossary = cache.get(cleared).unwrap();
        assert_eq!(glossary.len(), count);
        assert_eq!(glossary.get("Bruno"), expected);
        assert!(!cache.due(cleared));
        // もう一度消すと、手元の用語帳も捨てる
        tm.lock().unwrap().clear();
        let again = generation.load(Ordering::Acquire);
        assert_eq!(cache.collect(again), None);
        assert!(cache.get(again).is_none() && cache.get(cleared).is_none() && cache.due(again));
    }

    #[test]
    fn only_engines_that_settle_names_or_draft_mine_a_glossary() {
        assert!(needs_glossary("local-light") && needs_glossary("local") && needs_glossary("local-npu"));
        // 7B は画面の全文を読むので名前をそろえない。ローカルのエンジンに下訳の係は付かない
        assert!(!needs_glossary("local-quality"));
    }

    #[test]
    fn a_moving_label_waits_briefly_for_a_near_shift_the_stake_check_refused() {
        let now = Some(Instant::now());
        // 揺れる項目: 少し前に動かし、近くに見つけたずれだけが確かめで通らなかった → 待つ
        assert_eq!(grace_shift(true, false, now, None, [(-1, 0)]), Some((-1, 0)));
        assert_eq!(grace_shift(true, false, now, None, [(0, 0), (2, -1)]), Some((2, -1)));
        // 続けて通らなくても、待ち始めから `GRACE_FOR` までは待つ
        assert_eq!(grace_shift(true, false, now, now, [(-2, 0)]), Some((-2, 0)));
        let waited = Instant::now().checked_sub(GRACE_FOR + Duration::from_millis(10));
        assert_eq!(grace_shift(true, false, now, waited, [(-2, 0)]), None);
        // stake_keep 切（確かめをしない）・端から出ていく・その場で字が変わった（動いていない）・遠いずれは待たない
        assert_eq!(grace_shift(false, false, now, None, [(-1, 0)]), None);
        assert_eq!(grace_shift(true, true, now, None, [(-1, 0)]), None);
        assert_eq!(grace_shift(true, false, None, None, [(-1, 0)]), None);
        let long_ago = Instant::now().checked_sub(RETRY_FOR + Duration::from_millis(10));
        assert_eq!(grace_shift(true, false, long_ago, None, [(-1, 0)]), None);
        assert_eq!(grace_shift(true, false, now, None, [(0, GRACE_STEP + 1)]), None);
        assert_eq!(grace_shift(true, false, now, None, std::iter::empty()), None);
    }

    #[test]
    fn typing_box_whole_row_covers_the_next_row_head() {
        // 1 行を OCR が 2 つに切った右の欠片。打ち出しは次の行の左端（x=380）へ移る
        let right = Rect { x: 725, y: 816, w: 314, h: 26 };
        let left = Rect { x: 382, y: 816, w: 333, h: 26 };
        let b = UiaBlock {
            role: "line",
            text: "and it's a yellow".into(),
            lines: vec![right],
            font: None,
            fg: None,
            bg: None,
            ocr: true,
            clip: None,
            hints: Vec::new(),
            guard: Vec::new(),
            words: Vec::new(),
            inline_color: None,
        };
        let next_head = Rect { x: 384, y: 852, w: 20, h: 21 };
        let inside = |r: Rect, o: Rect| r.x <= o.x && o.x + o.w <= r.x + r.w && r.y <= o.y && o.y < r.y + r.h;
        assert!(!inside(typing_box(&b, 1.0, &[left, right], false), next_head));
        let whole = typing_box(&b, 1.0, &[left, right], true);
        assert!(inside(whole, next_head), "{whole:?}");
        // 字が増えるのを見る行の終わりは、右の欠片の右端。ほかの行・離れた行までは広げない
        let (far, below) = (Rect { x: 1200, ..right }, Rect { x: 384, y: 852, w: 900, h: 26 });
        let b_left = UiaBlock { lines: vec![left], ..b.clone() };
        assert_eq!(last_row(&b_left, 1.0, &[left, right, far, below]), Some(Rect { w: right.x + right.w - left.x, ..left }));
        assert_eq!(last_row(&b, 1.0, &[left, right, far, below]), Some(right));
        // 右は 1 本のときと同じ（行の先まで）
        assert_eq!(whole.x + whole.w, typing_box(&b, 1.0, &[left, right], false).x + typing_box(&b, 1.0, &[left, right], false).w);
    }

    #[test]
    fn par_first_matches_the_one_thread_search() {
        for seed in 0..60u64 {
            let n = 300 + (seed as usize * 37) % 900;
            let outcome = |i: usize| -> Option<Result<(), usize>> {
                let h = (i as u64 ^ seed.wrapping_mul(0xD1B5_4A32_D192_ED03)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
                match (h >> 7) % 1000 {
                    0..=1 if seed % 3 != 0 => Some(Ok(())),
                    x if x < 700 => Some(Err((h >> 33) as usize % 40)),
                    _ => None,
                }
            };
            let (mut first, mut near) = (None, None);
            for i in 0..n {
                match outcome(i) {
                    Some(Ok(())) => {
                        first = Some(i);
                        break;
                    }
                    Some(Err(m)) if near.is_none_or(|(_, b)| m > b) => near = Some((i, m)),
                    _ => {}
                }
            }
            for threads in [2, 3, 8] {
                let (f, got) = par_first(n, threads, outcome);
                assert_eq!(f, first, "seed {seed} threads {threads}");
                if first.is_none() {
                    assert_eq!(got, near, "seed {seed} threads {threads}");
                }
            }
        }
    }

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

    /// 前の形の `compare_at`（画素ごとに 3 回なめる。2026-12-11 に行ごとの形にした: 結果が同じことを確かめる）
    #[allow(clippy::too_many_arguments)]
    fn compare_at_reference(
        core: Rect,
        region: Rect,
        sample: &[u8],
        mask: &[u8],
        now: &[u8],
        part: Rect,
        view: Rect,
    ) -> Option<Change> {
        let v = clip(clip(core, view), part);
        if v.w <= 0 || v.h <= 0 || (v.w * v.h) * 4 < core.w * core.h {
            return None;
        }
        let n = (region.w * region.h) as usize;
        if sample.len() != n * 4 || now.len() != (part.w * part.h * 4) as usize {
            return Some(Change { ink: 1.0, ground: 1.0, shift: 0.0, gained: 0.0, by_ink: false });
        }
        let by_ink = mask.len() == n;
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
            let (p, q) = (&now[i..i + 3], &sample[j * 4..j * 4 + 3]);
            let d = (0..3).map(|k| (p[k] as i32 - q[k] as i32).abs()).max().unwrap_or(0);
            all += 1;
            all_bad += usize::from(d > 40);
            if by_ink && mask[j] == 0 {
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
            .filter(|&j| mask[j] != 0)
            .map(|j| (luma(&sample[j * 4..j * 4 + 3]) - bg_then as i32) as i64)
            .sum::<i64>()
            .signum();
        let (mut ink, mut lost, mut gained) = (0usize, 0usize, 0usize);
        for (x, y) in pixels() {
            let (i, j) = at(x, y);
            let then = luma(&sample[j * 4..j * 4 + 3]) - bg_then as i32;
            let now_d = luma(&now[i..i + 3]) - bg_now as i32;
            if mask[j] == 0 {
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

    #[test]
    fn the_row_wise_compare_gives_the_same_change() {
        let mut seed = 99u32;
        let mut rnd = |m: u32| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            (seed >> 16) % m
        };
        for case in 0..300 {
            let region = Rect { x: 10 + rnd(20) as i32, y: 5 + rnd(20) as i32, w: 20 + rnd(60) as i32, h: 8 + rnd(30) as i32 };
            let core = Rect { x: region.x + rnd(6) as i32, y: region.y + rnd(4) as i32, w: region.w - 8, h: region.h - 5 };
            let part = Rect { x: region.x - rnd(3) as i32, y: region.y - rnd(3) as i32, w: region.w + 4, h: region.h + 4 };
            let view = if case % 3 == 0 { Rect { x: core.x + 3, y: core.y, w: core.w, h: core.h } } else { part };
            let n = (region.w * region.h) as usize;
            let (bg, fg) = if case % 2 == 0 { (230u32, 30u32) } else { (20, 220) };
            let mut sample = vec![0u8; n * 4];
            let mut mask = vec![0u8; n];
            for j in 0..n {
                let ink = rnd(10) < 3;
                let base = if ink { fg } else { bg };
                for k in 0..3 {
                    sample[j * 4 + k] = (base + rnd(20)).min(255) as u8;
                }
                mask[j] = u8::from(ink && rnd(10) < 9);
            }
            let mut now = vec![0u8; (part.w * part.h * 4) as usize];
            for (i, b) in now.iter_mut().enumerate() {
                *b = if i % 4 == 3 { 255 } else if rnd(10) < 3 { fg as u8 } else { (bg + rnd(30)).min(255) as u8 };
            }
            let mask = if case % 5 == 0 { Vec::new() } else { mask };
            let got = compare_at(core, region, &sample, &mask, &now, part, view);
            let want = compare_at_reference(core, region, &sample, &mask, &now, part, view);
            assert_eq!(format!("{got:?}"), format!("{want:?}"), "case {case}");
        }
    }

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

    /// 速くした `local_shift` は、前の作りと同じ答えを出す: 字のような絵を少しずらした物・別の絵・絵の端にかかる箱・
    /// 見えている範囲で切れる箱。
    #[test]
    fn the_fast_fine_search_gives_the_same_answers_as_the_old_one() {
        let (w, h) = (240u32, 160u32);
        let mut seed = 12345u32;
        let mut next = move || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            seed >> 16
        };
        // 明るい地に、暗い小さな塊を散らす（字の代わり）
        let picture = |next: &mut dyn FnMut() -> u32, shift: (i32, i32)| {
            let mut px = vec![225u8; (w * h * 4) as usize];
            let mut rng = 777u32;
            for _ in 0..900 {
                rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
                let (x, y) = ((rng >> 8) % w, (rng >> 20) % h);
                let (bw, bh) = (1 + (rng >> 3) % 3, 2 + (rng >> 5) % 6);
                for yy in y..(y + bh).min(h) {
                    for xx in x..(x + bw).min(w) {
                        let (sx, sy) = (xx as i32 + shift.0, yy as i32 + shift.1);
                        if sx >= 0 && sy >= 0 && sx < w as i32 && sy < h as i32 {
                            let i = ((sy as u32 * w + sx as u32) * 4) as usize;
                            px[i..i + 3].copy_from_slice(&[30, 40, 35]);
                        }
                    }
                }
            }
            // 少しの揺らぎ（端数の位置のにじみの代わり）
            for v in px.iter_mut().step_by(7) {
                *v = v.saturating_sub((next() % 9) as u8);
            }
            crate::wgc::Frame { w, h, bgra: px, origin: (300, 200), id: 1, time: 0, dirty: None }
        };
        let base = picture(&mut next, (0, 0));
        let frames = [
            picture(&mut next, (0, 0)),
            picture(&mut next, (2, -1)),
            picture(&mut next, (-4, 4)),
            picture(&mut next, (7, 0)),
            picture(&mut next, (60, 33)),
        ];
        let whole = base.bounds();
        let boxes = [
            Rect { x: 340, y: 240, w: 120, h: 30 },
            Rect { x: 300, y: 200, w: 90, h: 21 },
            Rect { x: 451, y: 331, w: 89, h: 29 },
            Rect { x: 302, y: 203, w: 9, h: 5 },
            Rect { x: 420, y: 260, w: 33, h: 64 },
        ];
        let areas = [whole, Rect { x: 320, y: 230, w: 150, h: 60 }, Rect { x: 300, y: 200, w: 100, h: 24 }];
        let mut checked = 0;
        for at in boxes {
            let Some(sample) = base.crop(at) else { continue };
            for f in &frames {
                for area in areas {
                    assert_eq!(
                        local_shift(f, at, &sample, area),
                        local_shift_reference(f, at, &sample, area),
                        "{at:?} {area:?}"
                    );
                    checked += 1;
                }
            }
        }
        assert_eq!(checked, 75);
        // ちゃんと動きを見つける場面が入っている
        assert_eq!(local_shift(&frames[1], boxes[0], &base.crop(boxes[0]).unwrap(), whole), Some((2, -1)));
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
    fn a_label_searched_before_the_shift_was_known_is_tried_again_with_it() {
        let (area, window) = (Rect { x: 0, y: 0, w: 800, h: 600 }, Rect { x: 0, y: 0, w: 900, h: 700 });
        let gone = 0;
        let mut shifts = [None, None, Some((0, 570)), None, Some((0, -30)), Some((0, -31)), None];
        let areas = [area, area, area, area, area, area, window];
        let mut tried = Vec::new();
        retry_with_found(&areas, &mut shifts, |k, d| {
            tried.push((k, d));
            // 動いた先に本当に字があるのは -30 だけ。字の無くなった訳には、合う所が無い
            (k != gone && d == (0, -30)).then_some(d)
        });
        let up = Some((0, -30));
        assert_eq!(shifts, [None, up, Some((0, 570)), up, up, Some((0, -31)), None]);
        // 票の多いずれから試す（1 つだけ遠くへ跳んだ訳のずれは後）。ほかの範囲の訳には試さない
        assert_eq!(tried.iter().find(|t| t.0 == 1), Some(&(1, (0, -30))));
        assert!(tried.iter().all(|t| t.0 != 6 && shifts[t.0].is_none_or(|d| d == (0, -30))), "{tried:?}");
        assert_eq!(tried.iter().filter(|t| t.0 == gone).count(), 2, "{tried:?}");
    }

    #[test]
    fn labels_that_all_move_apart_are_not_tried_with_every_shift() {
        // 項目が別々に揺れるメニュー: 見つかったずれがばらばらでも、試す数は RETRY_SHIFTS まで
        let area = Rect { x: 0, y: 0, w: 800, h: 600 };
        let mut shifts: Vec<_> = (0..20).map(|i| (i > 0).then_some((i * 4, i * 3))).collect();
        let mut n = 0;
        retry_with_found(&[area; 20], &mut shifts, |_, _| {
            n += 1;
            None
        });
        assert_eq!((n, shifts[0]), (RETRY_SHIFTS, None));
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
        // 英語の文のあとに日本語のリンクが続く行（K2 は行ごと日本語と見る）: OCR の文がはっきり英語なら残す
        if crate::spell::known("started").is_some() {
            assert!(clearly_english("I've started the full documentation rewrite in its own session:"));
            assert!(!clearly_english("ON) ."));
            assert!(!clearly_english("lIl Ul ON) ..."));
        }
        // 英語の行の中の、日本語の所に OCR が読んだ語（「の動き）」→「ON)」）と、そのあとの記号だけの語は外す
        let word = |text: &str, x: i32, w: i32| ocr::Word { text: text.into(), rect: Rect { x, y: 104, w, h: 16 }, sure: false };
        let mut ws = vec![vec![word("ON)", 104, 55), word(".", 171, 3), word("I'll", 181, 16), word("pass", 204, 36)]];
        let ja = seen(Rect { x: 100, y: 100, w: 70, h: 24 }, Script::Japanese);
        let en = seen(Rect { x: 176, y: 100, w: 300, h: 24 }, Script::Latin);
        drop_words_on_japanese(&mut ws, &[ja, en]);
        let kept: Vec<&str> = ws[0].iter().filter(|w| !w.text.is_empty()).map(|w| w.text.as_str()).collect();
        assert_eq!(kept, ["I'll", "pass"]);
        // 英語の行に乗る語が無い行（K2 が行ごと日本語と見た行）は、ここでは触らない
        let mut alone = vec![vec![word("started", 104, 50)]];
        drop_words_on_japanese(&mut alone, &[ja]);
        assert_eq!(alone[0][0].text, "started");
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
            &|_, _| false,
        );
        assert_eq!(n, 1);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].text, "\"Destroy you all!\" In the alley by the Tide Tower, a shadowy");
        // K2 の行に乗らない行はそのまま
        let (lines, n) = join_on_k2_lines(vec![piece("Give up", 640, 70)], &[], &|_, _| false);
        assert_eq!((lines.len(), n), (1, 0));
    }

    #[test]
    fn labels_off_a_tilted_k2_line_are_not_joined_by_its_enclosing_box() {
        // 図の斜めの線に沿った長い字（右上がり）。外接矩形は広く、離れた高さの別の札も中に入る（2026-12-25 の Web の図）
        let geometry = crate::geom::LineGeometry {
            quad: crate::geom::Quad([[984.0, 584.0], [1384.0, 304.0], [1402.0, 330.0], [1002.0, 610.0]]),
            baseline: [[1000.0, 606.0], [1400.0, 326.0]],
        };
        assert!(geometry.plane().is_some());
        let k2 = K2Seen {
            rect: Rect { x: 984, y: 304, w: 418, h: 306 },
            script: crate::k2::decode::Script::Latin,
            x_height: 14.0,
            geometry: Some(geometry),
        };
        let piece = |text: &str, x: i32, y: i32| ocr::Line { text: text.into(), rect: Rect { x, y, w: 60, h: 30 } };
        // 線の上の切れ端 2 つは 1 本に、線から外れた札は別のまま
        let (on, off) = ([piece("has former", 1010, 550), piece("location", 1310, 340)], piece("Move", 1320, 560));
        let (lines, n) = join_on_k2_lines(on.iter().cloned().chain([off]).collect(), &[k2], &|_, _| false);
        let mut texts: Vec<&str> = lines.iter().map(|l| l.text.as_str()).collect();
        texts.sort();
        assert_eq!((texts, n), (vec!["Move", "has former location"], 1));
    }

    #[test]
    fn a_level_label_is_not_joined_to_pieces_of_a_tilted_line() {
        // 斜めの行の切れ端 2 つを囲む箱は高さ 207 px になり、「隙間は行の高さの 3 倍まで」が 621 px を許して、150 px 右の
        // 水平の札「(moved by)」までつないだ（2026-12-25 の Web の図。箱は実際の値）
        let at = |x, y, w, h| Rect { x, y, w, h };
        let line = |quad: [[f32; 2]; 4]| K2Seen {
            rect: quad_bounds(&quad),
            script: crate::k2::decode::Script::Latin,
            x_height: 14.0,
            geometry: Some(crate::geom::LineGeometry { quad: crate::geom::Quad(quad), baseline: [quad[3], quad[2]] }),
        };
        let seen = [
            line([[981.0, 316.0], [1446.0, 659.0], [1428.0, 685.0], [963.0, 342.0]]),
            line([[1470.0, 416.0], [1670.0, 416.0], [1670.0, 454.0], [1470.0, 454.0]]),
        ];
        assert!(seen.iter().all(|s| s.geometry.unwrap().plane().is_some()));
        let area = at(0, 0, 1700, 700);
        let mut px = ocr::tests::page(1700, 700, [255, 255, 255]);
        let pieces = [
            ("3 has form", at(965, 374, 174, 33)),
            (".36", at(1257, 533, 69, 48)),
            ("(moved", at(1476, 418, 121, 34)),
            ("by)", at(1608, 418, 52, 34)),
        ];
        for (_, r) in pieces {
            for y in r.y..r.y + r.h {
                for x in (r.x..r.x + r.w).filter(|x| x / 4 % 2 == 0) {
                    px[((y * 1700 + x) * 4) as usize..][..3].fill(0);
                }
            }
        }
        let lines = pieces.map(|(t, r)| ocr::Line { text: t.into(), rect: r }).to_vec();
        let (lines, _) = join_rows(lines, &seen, &px, area);
        assert!(lines.iter().any(|l| l.text == "(moved by)" && l.rect == at(1476, 418, 184, 34)), "{lines:?}");
        assert!(lines.iter().all(|l| l.rect.h < 50 || !l.text.contains("moved")), "{lines:?}");
    }

    /// R1 の読み（字ごとの x は `x0` から `pitch` おき、確からしさは `conf`）
    fn reading_at(text: &str, x0: f32, pitch: f32, conf: f32) -> crate::k2::Reading {
        let n = text.chars().count();
        crate::k2::Reading {
            text: text.into(),
            conf: vec![conf; n],
            runs: 1,
            xs: (0..n).map(|i| x0 + i as f32 * pitch).collect(),
            logits: None,
        }
    }

    fn word_at(text: &str, x: i32, pitch: i32) -> ocr::Word {
        ocr::Word {
            text: text.into(),
            rect: Rect { x: x - pitch / 2, y: 100, w: pitch * text.chars().count() as i32, h: 20 },
            sure: false,
        }
    }

    #[test]
    fn two_readers_are_matched_by_position() {
        // 字の間 10 px、x 高さ 10。R1「Drunk Point :43」、OCR「Orunk」「Paint」（ドットの書体。2026-11-13 175212）
        let r = reading_at("Drunk Point :43", 100.0, 10.0, 0.97);
        let words = [word_at("Orunk", 100, 10), word_at("Paint", 160, 10)];
        let ws: Vec<&ocr::Word> = words.iter().collect();
        let (calls, holes) = align_line(&ws, &r, 10.0, (95.0, 260.0), &[(95, 205)], &|_| false, &|_| false);
        // 辞書が無ければ、どちらも 5 字の英字の語なので OCR のまま（不確か）
        assert!(calls.iter().all(|c| matches!(c, WordCall::Differed { took_r1: false, .. })), "{calls:?}");
        // R1 にしか無い「:43」は数字を含むので穴埋めしない（数は §2 の守る区間）
        assert!(holes.is_empty(), "{holes:?}");
        // 「Drunk」がこの画面で合った語なら、辞書の語の方を採る
        let (calls, _) = align_line(&ws, &r, 10.0, (95.0, 260.0), &[(95, 205)], &|k| k == "drunk", &|_| false);
        assert_eq!(calls[0], WordCall::Differed { text: "Drunk".into(), took_r1: true, by_dict: true, digits: false });
        // 同じ読みは一致（大文字小文字・空白は見ない）
        let r = reading_at("Drunk Point", 100.0, 10.0, 0.97);
        let words = [word_at("drunk", 100, 10), word_at("Point", 160, 10)];
        let ws: Vec<&ocr::Word> = words.iter().collect();
        let (calls, _) = align_line(&ws, &r, 10.0, (95.0, 220.0), &[], &|_| false, &|_| false);
        assert_eq!(calls, [WordCall::Agreed, WordCall::Agreed]);
    }

    #[test]
    fn a_filled_word_keeps_the_places_of_the_words_already_read() {
        // OCR の 1 行「turret walls Armour 90 mm」に K2 の行が 2 本（左の「turret side walls」と右の「Armour 90 mm」）乗る。
        // 左の行で「side」を入れても、右の行が覚えている語の番号（2 = Armour）は変わらない
        let read = [ocr::Line { text: "turret walls Armour 90 mm".into(), rect: Rect { x: 100, y: 100, w: 400, h: 20 } }];
        let words = vec![vec![word_at("turret", 100, 10), word_at("walls", 220, 10), word_at("Armour", 350, 10)]];
        let mut revised = words.clone();
        let outside = fill_lines(&read, &mut revised, vec![word_at("side", 170, 10), word_at("far", 900, 10)]);
        assert_eq!(outside.iter().map(|w| w.text.as_str()).collect::<Vec<_>>(), ["far"]);
        assert_eq!((revised[0][1].text.as_str(), revised[0][2].text.as_str()), ("walls", "Armour"));
        // 入れた語の後でも、行の中と外を同じに見分ける（終わりの語が、行のいちばん右とは限らない）
        let outside = fill_lines(&read, &mut revised, vec![word_at("the", 300, 10)]);
        assert!(outside.is_empty(), "{outside:?}");
        // 全部の行を見た後に、左から並べる
        in_reading_order(&words, &mut revised);
        let line: Vec<&str> = revised[0].iter().map(|w| w.text.as_str()).collect();
        assert_eq!(line, ["turret", "side", "walls", "the", "Armour"]);
    }

    #[test]
    fn a_short_ocr_word_gives_way_to_a_sure_r1_reading() {
        // OCR の 3 字以下の語・記号まじりの語は、R1 の字が全部 0.9 以上なら R1 を採る
        let r = reading_at("Apply", 100.0, 10.0, 0.95);
        let words = [ocr::Word { text: "ADD".into(), rect: Rect { x: 95, y: 100, w: 50, h: 20 }, sure: false }];
        let (calls, _) = align_line(&[&words[0]], &r, 10.0, (90.0, 150.0), &[], &|_| false, &|_| false);
        assert!(matches!(&calls[0], WordCall::Differed { text, took_r1: true, .. } if text == "Apply"), "{calls:?}");
        // R1 に自信が無ければ OCR のまま
        let r = reading_at("Apply", 100.0, 10.0, 0.6);
        let (calls, _) = align_line(&[&words[0]], &r, 10.0, (90.0, 150.0), &[], &|_| false, &|_| false);
        assert!(matches!(&calls[0], WordCall::Differed { text, took_r1: false, .. } if text == "ADD"));
        // R1 が数字を読んだ所の食い違いは、数の食い違い（大きな「15」を OCR が「IEI」と読んだ）
        let r = reading_at("15", 110.0, 20.0, 0.67);
        let words = [word_at("IEI", 110, 10)];
        let (calls, _) = align_line(&[&words[0]], &r, 23.0, (100.0, 150.0), &[], &|_| false, &|_| false);
        assert!(matches!(calls[0], WordCall::Differed { digits: true, .. }));
    }

    #[test]
    fn an_r1_line_is_taken_when_most_of_its_words_are_sure_or_known() {
        let words = ["you", "to", "talk", "about", "her", "she", "your", "dog"];
        let known = |w: &str| words.contains(&w.to_lowercase().as_str());
        let text = "De you heve to talk about her Iike she s your dog?.";
        let mut r = reading_at(text, 0.0, 5.0, 0.7);
        assert!(mostly_words(&r, &known));
        // 辞書の語が少なく、確かでもない行は受け入れない（切り出して OCR で読む）
        let r2 = reading_at("Qx vbn tlk zzq prr", 0.0, 5.0, 0.7);
        assert!(!mostly_words(&r2, &known));
        // 確かな語（確からしさ 0.95）なら辞書に無くても数える
        let r3 = reading_at("Qx vbn tlk zzq prr", 0.0, 5.0, 0.95);
        assert!(mostly_words(&r3, &known));
        // 数の語・かな漢字の印のある行、短い行は、ここでは受け入れない
        assert!(!mostly_words(&reading_at("you have 15 talk about", 0.0, 5.0, 0.95), &known));
        assert!(!mostly_words(&reading_at("you have 〓〓 talk about", 0.0, 5.0, 0.95), &known));
        assert!(!mostly_words(&reading_at("to her", 0.0, 5.0, 0.95), &known));
        r.conf.pop();
        assert!(!mostly_words(&r, &known), "字と確からしさの数が合わない読みは受け入れない");
    }

    #[test]
    fn japanese_marks_from_r1_never_reach_the_text() {
        // 本物の窓（2026-11-14、図の「オンチップSRAM / Memory Tile」）: OCR は「-jSRAM」、R1 は「〓SRAM」。R1 を採っても
        // 〓 は落とす（訳す側が 〓 をそのまま返し、太い「＝」が描かれていた）
        let r = reading_at("〓SRAM", 100.0, 10.0, 0.97);
        let words = [word_at("-jSRAM", 100, 10)];
        let (calls, _) = align_line(&[&words[0]], &r, 10.0, (90.0, 160.0), &[], &|_| false, &|_| false);
        assert!(matches!(&calls[0], WordCall::Differed { text, took_r1: true, .. } if text == "SRAM"), "{calls:?}");
        // R1 が 〓 だけを読んだ語は、R1 を採らない
        let r = reading_at("〓〓〓", 100.0, 10.0, 0.97);
        let words = [word_at("-j", 100, 10)];
        let (calls, _) = align_line(&[&words[0]], &r, 10.0, (90.0, 140.0), &[], &|_| false, &|_| false);
        assert!(matches!(&calls[0], WordCall::Differed { took_r1: false, .. }), "{calls:?}");
        // 穴埋めは 〓 で切り、英字の所だけ（「〓SRAM」→「SRAM」）
        let r = reading_at("Tile 〓SRAM", 100.0, 10.0, 0.97);
        let words = [word_at("Tile", 100, 10)];
        let (_, holes) = align_line(&[&words[0]], &r, 10.0, (95.0, 220.0), &[(95, 140)], &|_| false, &|_| false);
        assert_eq!(holes.iter().map(|h| h.0.as_str()).collect::<Vec<_>>(), ["SRAM"]);
        // かな・漢字の多い行（R1 で 〓 5 字・英字 14 字）は日本語の行。英字が 3 倍あれば英語の行
        assert!(r1_japanese_line(&reading_at("〓〓〓〓〓SRAM / Memory Tile", 90.0, 12.0, 1.0)));
        assert!(!r1_japanese_line(&reading_at("〓〓〓〓〓SRAM / Memory Tile and more", 90.0, 12.0, 1.0)));
        // 離れた 1 字の印（アイコンを読んだ物）・確かでない印は数えない
        assert!(!r1_japanese_line(&reading_at("〓 Go 〓 Up", 90.0, 12.0, 1.0)));
        assert!(!r1_japanese_line(&reading_at("〓〓〓〓〓SRAM / Memory Tile", 90.0, 12.0, 0.6)));
    }

    #[test]
    fn r1_fills_holes_and_ocr_words_outside_the_k2_core_are_dropped() {
        // OCR「P.M.」「Residential」、R1「P.M. Residential Area」: 「Area」は OCR の行の外の穴（穴埋め）
        let r = reading_at("P.M. Residential Area", 100.0, 10.0, 0.97);
        let words = [word_at("P.M.", 100, 10), word_at("Residential", 150, 10)];
        let ws: Vec<&ocr::Word> = words.iter().collect();
        let (calls, holes) = align_line(&ws, &r, 10.0, (95.0, 310.0), &[(95, 255)], &|_| false, &|_| false);
        assert_eq!(calls, [WordCall::Agreed, WordCall::Agreed]);
        assert_eq!(holes.len(), 1);
        assert_eq!(holes[0].0, "Area");
        assert!(holes[0].1 >= 255.0 && holes[0].2 <= 310.0, "{holes:?}");
        // 自信の無い穴は、英語の辞書の語でなければ埋めない（設計 wave3 §5.2）。自信がとても無ければ、辞書の語でも埋めない
        let r = reading_at("P.M. Residential Arqz", 100.0, 10.0, 0.7);
        assert!(align_line(&ws, &r, 10.0, (95.0, 310.0), &[(95, 255)], &|_| false, &|_| false).1.is_empty());
        let r = reading_at("P.M. Residential Area", 100.0, 10.0, 0.5);
        assert!(align_line(&ws, &r, 10.0, (95.0, 310.0), &[(95, 255)], &|_| false, &|_| false).1.is_empty());
        if crate::spell::known("area").is_some() {
            let r = reading_at("P.M. Residential Area", 100.0, 10.0, 0.7);
            assert_eq!(align_line(&ws, &r, 10.0, (95.0, 310.0), &[(95, 255)], &|_| false, &|_| false).1.len(), 1);
        }
        // 行の終わりのアイコンを「e」と読んだ語: R1 は何も読まず、K2 の字の芯の外 → 捨てる。芯の中なら残す
        let r = reading_at("Orunk", 100.0, 10.0, 0.97);
        let words = [word_at("Orunk", 100, 10), word_at("e", 300, 10)];
        let ws: Vec<&ocr::Word> = words.iter().collect();
        let (calls, _) = align_line(&ws, &r, 10.0, (95.0, 150.0), &[], &|_| false, &|_| false);
        assert_eq!(calls[1], WordCall::NoR1 { drop: true });
        let (calls, _) = align_line(&ws, &r, 10.0, (95.0, 320.0), &[], &|_| false, &|_| false);
        assert_eq!(calls[1], WordCall::NoR1 { drop: false });
    }

    #[test]
    fn a_reading_is_replaced_only_when_its_pixels_change_or_it_grows_surer() {
        let block = |text: &str, sure: &[bool]| UiaBlock {
            role: "line",
            text: text.into(),
            lines: vec![Rect { x: 700, y: 520, w: 61, h: 23 }],
            font: None,
            fg: None,
            bg: None,
            ocr: true,
            clip: None,
            guard: Vec::new(),
            words: sure.iter().map(|s| (Rect { x: 700, y: 520, w: 61, h: 23 }, *s)).collect(),
            inline_color: None,
            hints: Vec::new(),
        };
        let keep_reading = |a: &UiaBlock, b: &UiaBlock, same_px: bool| super::keep_reading(a, b, same_px, false);
        // 止まった設定の画面: 「Apply」と描いたあと、同じ画素を「ADDIY」と読んだ → 差し替えない
        let shown = block("Apply", &[false]);
        assert!(keep_reading(&shown, &block("ADDIY", &[false]), true));
        // 画素が変わった → 差し替える
        assert!(!keep_reading(&shown, &block("ADDIY", &[false]), false));
        // 2 人の読みが合った（不確か → 確か）→ 差し替える
        let first = block("ADDIY", &[false]);
        assert!(!keep_reading(&first, &block("Apply", &[true]), true));
        // 確かな読みを、確かさの下がった読みでは替えない
        assert!(keep_reading(&block("Next Unit", &[true, true]), &block("Next Unfl", &[true, false]), true));
        // 読み落とした語を R1 が足した（伸びた）読みには替える。足した語がまた落ちた（縮んだ）読みには替えない
        assert!(!keep_reading(&block("ontr", &[false]), &block("ontr os", &[false, false]), true));
        assert!(keep_reading(&block("ontr os", &[false, false]), &block("ontr", &[false]), true));
        // UIA の文は対象外（読み違えない）
        let uia = UiaBlock { ocr: false, ..block("Apply", &[]) };
        assert!(!keep_reading(&uia, &UiaBlock { ocr: false, ..block("Apply now", &[]) }, true));
        // 間の語を読み落とした読み（`fills_gap`）は、確かさが同じでも差し替える
        let gap = block("The storm swept the as you held on", &[]);
        let whole = block("The storm swept the deck as you held on", &[]);
        assert!(keep_reading(&gap, &whole, true));
        assert!(!super::keep_reading(&gap, &whole, true, true));
        // 2 人の読みが合った語が減るなら、語が増えて見えても替えない
        assert!(super::keep_reading(&block("held on", &[true, true]), &block("held ill on", &[true, false, false]), true, true));
    }

    #[test]
    fn a_reading_reaches_past_the_translations_only_with_letters_under_none_of_them() {
        let r = |x, y, w, h| Rect { x, y, w, h };
        // 2 行の台詞がそろって読めた。出ている訳は、1 行目の右のほうの数語だけ
        let page = [r(381, 816, 983, 26), r(383, 852, 658, 26)];
        assert!(reaches_past(&page, &[r(896, 816, 72, 26), r(992, 816, 243, 26), r(1313, 822, 54, 15)]));
        // 頭の数語だけが出ている・1 行目だけが出ている・何も出ていない
        assert!(reaches_past(&page, &[r(382, 816, 282, 26)]));
        assert!(reaches_past(&page, &[page[0]]));
        assert!(reaches_past(&page, &[]));
        // 行ごと・切れ端ごとに全部出ている（語の間だけがあいている）: 新しい字は無い
        assert!(!reaches_past(&page, &page));
        assert!(!reaches_past(&page, &[r(381, 816, 500, 26), r(895, 816, 469, 26), page[1]]));
        assert!(!reaches_past(&page, &[r(381, 816, 983, 62)]));
        // 名前の横のマイクの絵を字と読んで、箱が右へ 29 px 広がった（行の高さの 1.6 倍）
        assert!(!reaches_past(&[r(67, 42, 110, 18)], &[r(67, 45, 81, 13)]));
        // 同じくらいの広さでも、4 字ほど足されていれば新しい字
        assert!(reaches_past(&[r(915, 537, 70, 14)], &[r(916, 539, 36, 13)]));
        assert!(!reaches_past(&[], &[]));
    }

    #[test]
    fn a_new_text_ends_the_longer_waits_whichever_reading_found_it() {
        // 点滅する所だけが変わる: 早めに読んでも新しい文が無いたびに、間を延ばす
        assert_eq!(misses_after(0, true, false), 1);
        assert_eq!(misses_after(3, true, false), 4);
        assert_eq!(misses_after(3, false, false), 3, "早めでない読みは数えない");
        assert_eq!(misses_after(3, true, true), 0);
        // 台詞の続きは、出きったかを確かめる読みで見つかることもある
        assert_eq!(misses_after(3, false, true), 0);
    }

    #[test]
    fn a_few_translated_words_do_not_hold_back_the_whole_sentence() {
        let frame = Rect { x: 100, y: 50, w: 1818, h: 1022 };
        let r = |x, y, w, h| Rect { x, y, w, h };
        // 台詞の途中で、1 行目の数語だけの訳が出た（`placed` の箱を、その語の所へ）
        let words = |rel: Rect, text: &str| {
            let mut s = placed(vec![0; 40 * 20 * 4], Vec::new());
            (s.rel, s.text, s.block.lines) = (rel, text.into(), vec![abs_of(rel, frame)]);
            s.block.text = s.text.clone();
            s
        };
        let read = |rows: &[Rect], text: &str| UiaBlock {
            text: text.into(),
            lines: rows.iter().map(|q| abs_of(*q, frame)).collect(),
            ..placed(Vec::new(), Vec::new()).block
        };
        let find = |shown: &[Placement], b: &UiaBlock| reread_of(shown, &vec![false; shown.len()], b, frame, true);
        let few = words(r(992, 816, 243, 26), "asleep all day");
        // そのあと、同じ所を「asleep a11 day」と読んだ: 読み直し
        assert_eq!(find(std::slice::from_ref(&few), &read(&[r(992, 816, 243, 26)], "asleep a11 day")), Some(0));
        // 2 行の全部が読めた（読みの揺れで、数語の所の綴りは少し違う）: 読み直しではない
        let rows = [r(381, 816, 983, 26), r(383, 852, 658, 26)];
        let whole = read(&rows, "The old cat was just lying as1eep all day in the sun, what with the long summer.");
        assert_eq!(find(std::slice::from_ref(&few), &whole), None);
        // 残りの字にも訳が出ていれば、1 つの段落に読んだだけ: 今の訳のまま
        let rest = [words(r(381, 816, 600, 26), "The old cat was just lying"), words(r(1250, 816, 114, 26), "in the sun,"), words(rows[1], "what with the long summer.")];
        let mut all = vec![few];
        all.extend(rest);
        assert_eq!(find(&all, &whole), Some(0));
        // 隠している（字が変わって見えた）訳の所は、訳が出ているとは数えない
        all[3].paused = true;
        assert_eq!(find(&all, &whole), None);
    }

    #[test]
    fn a_translation_drawn_over_an_unchecked_picture_yields_to_what_is_read_there() {
        // 「Health」を読んでから描くまでに、動く地の上の字が「Mana」に替わっていた: 描いたときの画素は「Mana」の物なので、
        // 画素が同じままでも、次の読みを退けない
        let mut s = placed(vec![0; 40 * 20 * 4], Vec::new());
        let next = UiaBlock { text: "Mana".into(), ..s.block.clone() };
        assert!(keeps_shown(&s, &next, true, false, false));
        let shown = Instant::now();
        s.unproven = Some(shown);
        assert!(!keeps_shown(&s, &next, true, false, false));
        // 出す前に取り込んだ絵の読みでは、確かめたことにならない
        s.read_again(None);
        s.read_again(shown.checked_sub(Duration::from_millis(40)));
        assert!(!keeps_shown(&s, &next, true, false, false));
        // 出したあとの絵からも「Health」と読めた: それからは前と同じ
        s.read_again(Some(shown + Duration::from_millis(40)));
        assert!(keeps_shown(&s, &next, true, false, false));
        assert!(!keeps_shown(&s, &next, false, false, false));
    }

    /// まだ確かめていない（`Placement::unproven`）、「The captain is waiting」の訳
    fn unproven_captain() -> Placement {
        let mut s = placed(vec![0; 40 * 20 * 4], Vec::new());
        s.text = "The captain is waiting".into();
        s.block.text = s.text.clone();
        s.unproven = Some(Instant::now());
        s
    }

    #[test]
    fn an_unproven_translation_is_not_swapped_for_a_shaky_reading_of_the_same_text() {
        let s = unproven_captain();
        let keeps = |text: &str, repeated: bool| {
            keeps_shown(&s, &UiaBlock { text: text.into(), ..s.block.clone() }, true, false, repeated)
        };
        // 動く地の上では、止まった字の読みも回ごとに揺れる。画素が同じなら、そのたびに差し替えない
        for shaky in ["' The captain is waiting", "The captaln is waiting", "Thecaptain is waiting"] {
            assert!(keeps(shaky, false) && keeps(shaky, true), "{shaky}");
        }
        // 一部だけの読みは読み落としのことが多い。続けて同じに読めたら、短い文に替わっている
        assert!(keeps("The captain", false));
        assert!(!keeps("The captain", true));
        assert!(!keeps("Our supplies are low", false));
    }

    #[test]
    fn a_translation_redrawn_over_other_letters_is_unproven() {
        // 明るさ `ground` の地に、明るい縦の線を `xs`（絵の x）に引いた 40 x 20 の絵と、その字の画素
        let picture = |xs: &[i32], ground: u8| {
            let lit = |i: i32| (6..14).contains(&(i / 40)) && xs.contains(&(i % 40));
            let px = (0..800).flat_map(|i| if lit(i) { [230, 230, 230, 255] } else { [ground, ground, ground, 255] });
            (px.collect::<Vec<u8>>(), (0..800).map(|i| u8::from(lit(i))).collect::<Vec<u8>>())
        };
        let (health, mana) = ([6, 9, 12, 16, 20, 23, 28, 31], [7, 10, 14, 18, 22, 25, 29, 33]);
        let (px, ink) = picture(&health, 24);
        let s = placed(px, ink);
        let (now, region) = (Instant::now(), s.region);
        // 「Health」の訳を、「Mana」に替わったばかりの所へ描き直した。まだ読み直していない
        assert_eq!(unproven_after(&s, &picture(&mana, 24).0, region, false, now), Some(now));
        assert_eq!(unproven_after(&s, &picture(&mana, 24).0, region, true, now), None, "その絵からも同じ文が読めた");
        // 字はそのままで、地だけが変わった・少しずれた範囲を描き直した
        assert_eq!(unproven_after(&s, &picture(&health, 90).0, region, false, now), None);
        let part = Rect { x: 2, y: 2, w: 36, h: 16 };
        assert_eq!(unproven_after(&s, &sub_image(&picture(&health, 24).0, region, part), part, false, now), None);
        // 描き直しただけでは、確かめたことにならない
        let before = now.checked_sub(Duration::from_millis(90)).unwrap();
        let waiting = Placement { unproven: Some(before), ..s };
        assert_eq!(unproven_after(&waiting, &picture(&health, 24).0, region, false, now), Some(before));
    }

    #[test]
    fn an_unproven_translation_gives_way_when_another_text_is_read_there() {
        let mut s = unproven_captain();
        let there = |s: &Placement, unchanged: bool, text: &str, x: i32| {
            let lines = vec![Rect { x, ..s.block.lines[0] }];
            let mut map = Map::new();
            map.read(vec![UiaBlock { text: text.into(), lines, ..s.block.clone() }], Rect { x: 0, y: 0, w: 300, h: 200 }, 1.0);
            map.pieces[0].id = s.piece + 1;
            still_there(s, unchanged, &map.pieces)
        };
        // 同じ所に別の文が読めたなら、描いたときから変わっていない画素は、その別の文の物
        assert!(!there(&s, true, "Our supplies are low", 5));
        // 読みのゆれ・読み落とし・ほかの所の文では消さない
        for text in ["' The captain is waiting", "The captain", "is waiting"] {
            assert!(there(&s, true, text, 5), "{text}");
        }
        assert!(there(&s, true, "Our supplies are low", 200));
        assert!(still_there(&s, true, &[]));
        assert!(!still_there(&s, false, &[]));
        // 確かめた訳の上の違う読みは、止まった字の読み違い
        s.unproven = None;
        assert!(there(&s, true, "Our supplies are low", 5));
    }

    #[test]
    fn a_finished_drawing_is_checked_against_the_newest_reading() {
        let frame = Rect { x: 0, y: 0, w: 960, h: 540 };
        let row = |text: &str, y: i32| {
            let lines = vec![Rect { x: 72, y, w: 11 * text.len() as i32, h: 24 }];
            UiaBlock { text: text.into(), lines, ..placed(Vec::new(), Vec::new()).block }
        };
        let text = "Follow the river east";
        let mut map = Map::new();
        map.read(vec![row(text, 206)], frame, 1.0);
        let (key, rel) = (map.pieces[0].id, map.pieces[0].rel);
        let mut then = |blocks: Vec<UiaBlock>| {
            map.read(blocks, frame, 1.0);
            reread(&map.pieces, key, text, rel)
        };
        assert_eq!(then(vec![row("Open the red gate", 128), row(text, 206)]), Reread::Read);
        // 読み落とした・読みが揺れた・切れ端だけ読めた・続きまで読めた
        for next in [vec![], vec![row("Open the red gate", 128)], vec![row("Follow the rivar east", 206)]] {
            assert_eq!(then(next), Reread::Missed);
        }
        for next in ["Follow the river", "the river east", "Follow the river east and light the torch"] {
            assert_eq!(then(vec![row(next, 206)]), Reread::Missed, "{next}");
        }
        assert_eq!(then(vec![row("Rest until morning", 206)]), Reread::Replaced);
    }

    #[test]
    fn a_word_missed_by_the_shown_reading_is_noticed() {
        let known = |w: &str| ["deck", "old", "ship", "began"].contains(&w);
        let gap = |shown: &str, next: &str, twice: bool| fills_gap(shown, next, twice, &known);
        let whole = "The storm swept the deck as you held on, and the old ship began to sink.";
        // 間の語を 1 つ・2 つ落とした読みのあとに、全部読めた
        assert!(gap("The storm swept the as you held on, and the old ship began to sink.", whole, false));
        assert!(gap("The storm swept the deck as you held on, and the began to sink.", whole, false));
        // 語の切れ目と記号の違いは見ない
        assert!(gap("The storm swept thedeck as you heldon and the ship began to sink", whole, false));
        // 行の端で語が切れた読み（2 行目の頭の「and」が落ち、終わりの「sink.」が「si」になった）のあとに、全部読めた
        assert!(gap("The storm swept the deck as you held on, the old ship began to si", whole, true));
        assert!(gap("The orm swept the deck as you held on, and the old ship began to si", whole, true));
        // 切れた語が 3 つある・半分も残っていない読みは、別の文かもしれない。数は、切れたとみなさない
        assert!(!gap("The orm swept the de as you held on, and the old ship began to si", whole, true));
        assert!(!gap("The s swept the deck as you held on, and the old ship began to sink.", whole, true));
        assert!(!gap("HP", "Have patience", true));
        assert!(!gap("Gold 20 left", "Gold 2000 left", true));
        // 逆向き（全部読めたあとに落とした）・同じ語だけ・語が違う読みは当たらない
        assert!(!gap(whole, "The storm swept the as you held on, and the old ship began to sink.", true));
        assert!(!gap(whole, "the storm swept the deck as you held on and the old ship began to sink", true));
        assert!(!gap("The storm swapt the as you held on", "The storm swept the deck as you held on", true));
        // 辞書に無い語（名前）が増えたときは、同じ読みが 2 回続いてから信じる。記号・短い字の読み違いは信じない
        let (a, b) = ("You meet by the gate", "You meet Marrowick by the gate");
        assert!(!gap(a, b, false));
        assert!(gap(a, b, true));
        assert!(!gap(a, "You meet II by the gate", true));
        assert!(!gap(a, "You meet | by the gate", true));
        // 数が増えただけの読み（20 → 120）は、読み落としではない
        assert!(!gap("Gold 20 left", "Gold 120 left", true));
        assert!(!gap("", "Save", true));
    }

    #[test]
    fn a_line_only_r1_read_is_cut_at_face_boundaries() {
        // K2 がタブを 1 本の行に見つけ、OCR は読まず、R1 が行ぜんぶを読んだ: タブごとの札にする
        let (px, w, words) = ocr::tests::tab_strip();
        let text = words.iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ");
        // 字の位置: 語の箱の中に、字の数で等分
        let mut xs = Vec::new();
        for (k, wd) in words.iter().enumerate() {
            let n = wd.text.chars().count() as f32;
            xs.extend((0..wd.text.chars().count()).map(|i| wd.rect.x as f32 + (i as f32 + 0.5) * wd.rect.w as f32 / n));
            if k + 1 < words.len() {
                xs.push((wd.rect.x + wd.rect.w) as f32 + 4.0);
            }
        }
        let r = crate::k2::Reading { conf: vec![0.99; xs.len()], runs: 1, xs, text, logits: None };
        let words = r1_words(&r, 0..r.xs.len(), 12.0, [[0.0, 41.0], [640.0, 41.0]], (0.0, 640.0));
        let labels = r1_labels(&px, w, words);
        let texts: Vec<&str> = labels.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(texts, ["Video", "Audio", "Game", "Controls", "Multiplayer"]);
    }

    #[test]
    fn a_dim_line_under_a_bright_one_and_a_double_reading_are_dropped() {
        // 暗い板の下の字（明るさの差 20）と、その上に重なる明るい説明（差 200）。別の所の同じ文が 2 回
        let (w, h) = (400usize, 100usize);
        let mut px = vec![0u8; w * h * 4];
        let paint = |px: &mut Vec<u8>, r: Rect, v: u8| {
            for y in r.y..r.y + r.h {
                for x in r.x..r.x + r.w {
                    let i = (y as usize * w + x as usize) * 4;
                    px[i..i + 3].copy_from_slice(&[v, v, v]);
                }
            }
        };
        paint(&mut px, Rect { x: 0, y: 0, w: 400, h: 100 }, 30);
        // 暗い字の線（地 30 に 50）と、明るい字の線（地 30 に 230）
        for k in 0..20 {
            paint(&mut px, Rect { x: 20 + k * 9, y: 14, w: 2, h: 14 }, 50);
            paint(&mut px, Rect { x: 25 + k * 9, y: 20, w: 2, h: 14 }, 230);
        }
        let area = Rect { x: 0, y: 0, w: w as i32, h: h as i32 };
        let line = |t: &str, x, y, lw| ocr::Line { text: t.into(), rect: Rect { x, y, w: lw, h: 16 } };
        let lines = vec![
            line("in the alley a little", 18, 13, 180),
            line("The game simulates lives", 22, 19, 180),
            line("selecting options", 200, 60, 120),
            line("selecting options", 206, 66, 118),
        ];
        let (kept, n) = drop_hidden_layers(lines, &px, area);
        assert_eq!(n, 2);
        assert_eq!(
            kept.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(),
            ["The game simulates lives", "selecting options"]
        );
        // 重ならない暗い行は残す（使えない項目の灰色の字なども訳す）
        let alone = vec![line("in the alley a little", 18, 13, 180), line("Other text", 200, 60, 100)];
        assert_eq!(drop_hidden_layers(alone, &px, area).1, 0);
    }

    #[test]
    fn tabs_on_one_k2_line_are_not_joined() {
        // K2 がタブ 5 つを 1 本の行にした（設定の画面 2026-11-14）
        let (px, w, words) = ocr::tests::tab_strip();
        let area = Rect { x: 0, y: 0, w: w as i32, h: (px.len() / 4 / w) as i32 };
        let as_lines = || words.iter().map(|w| ocr::Line { text: w.text.clone(), rect: w.rect }).collect::<Vec<_>>();
        let k2 = K2Seen {
            rect: Rect { x: 0, y: 14, w: 640, h: 32 },
            script: crate::k2::decode::Script::Latin,
            x_height: 12.0,
            geometry: None,
        };
        let apart = |a: &ocr::Line, b: &ocr::Line| faces_apart(&px, area, a, b);
        let (lines, n) = join_on_k2_lines(as_lines(), &[k2], &apart);
        assert_eq!((lines.len(), n), (5, 0));
        let (lines, n) = join_by_pixels(lines, &px, area);
        assert_eq!((lines.len(), n), (5, 0));
        // 面の境目が無ければ（同じ K2 の行の切れ端）、前と同じくつなぐ
        let flat = ocr::tests::page(w, 60, [150, 146, 138]);
        let apart = |a: &ocr::Line, b: &ocr::Line| faces_apart(&flat, area, a, b);
        assert_eq!(join_on_k2_lines(as_lines(), &[k2], &apart).0.len(), 1);
    }

    #[test]
    fn english_lines_are_read_ahead_of_the_ocr() {
        use crate::k2::decode::{Line, Polarity, Script};
        let (w, h) = (400usize, 200usize);
        let px: Vec<u8> = (0..w * h * 4).map(|i| (i / 7 % 251) as u8).collect();
        let line = |y: f32, script, score| {
            let (quad, baseline) = ([[10.0, y], [210.0, y], [210.0, y + 16.0], [10.0, y + 16.0]], [[12.0, y + 12.0], [208.0, y + 12.0]]);
            Line {
                quad, baseline, x_height: 8.0, angle_deg: 0.0, script, polarity: Polarity::DarkOnLight, polarity_p: 1.0, score,
                touches: 0, cells: 20, script_counts: [20, 0, 0], quad_window: quad, baseline_window: baseline,
                x_height_window: 8.0, stitched: false,
            }
        };
        // 英語の行だけを点数の高い順に。日本語・ほかの書き・点数の低い行・同じ行の 2 本目は読まない
        let found = [
            line(20.0, Script::Latin, 0.80),
            line(50.0, Script::Latin, 0.95),
            line(52.0, Script::Latin, 0.90),
            line(80.0, Script::Japanese, 0.95),
            line(110.0, Script::Other, 0.95),
            line(140.0, Script::Latin, crate::k2::MIN_SCORE - 0.05),
        ];
        let mut memo = ReadMemo::default();
        let ys = |memo: &ReadMemo| -> Vec<f32> {
            ahead_lines(&px, w, &found, memo, false).iter().map(|(_, l)| l.baseline[0][1] - 12.0).collect()
        };
        assert_eq!(ys(&memo), [50.0, 20.0]);
        // 前の回の読みを使える行は、先に読まない: 画素が同じ行と、OCR の語が全部合っていた所の行
        let first = crate::k2::ReadLine::of(&found[1]);
        memo.cache.insert(line_key(&px, w, &first), reading_at("Hello", 12.0, 8.0, 0.9));
        assert_eq!(ys(&memo), [20.0]);
        memo.agreed_at.insert(soft_key(&crate::k2::ReadLine::of(&found[0]), &[]));
        assert_eq!(ys(&memo), [0.0; 0]);
        // OCR が先に終わっていれば読まない
        let done = std::sync::atomic::AtomicBool::new(true);
        assert!(read_ahead(&px, w, &found, &ReadMemo::default(), &done).is_empty());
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
    fn ocr_words_are_kept_where_k2_sees_no_text() {
        use crate::k2::decode::Script;
        if crate::spell::known("hello").is_none() {
            return; // 英語の綴りの辞書が無い PC では、前と同じく捨てる
        }
        let line = |text: &str| ocr::Line { text: text.into(), rect: Rect { x: 50, y: 260, w: 220, h: 14 } };
        let other = K2Seen { rect: Rect { x: 48, y: 256, w: 230, h: 20 }, script: Script::Other, x_height: 7.0, geometry: None };
        // K2 が字を見落とした所の、本物の文（画面の題のメニュー・段落の終わりの 1 語・数の付いた札・1 字読み違えた文）
        for text in [
            "New colony",
            "Load game",
            "Options",
            "spots.",
            "counter-",
            "+1 Food",
            "E to use",
            "to the garden. The new model launched recentl is a ma\u{2022}or",
        ] {
            assert!(!without_text(&[], &line(text)), "{text}");
        }
        assert!(!without_text(&[other], &line("+1 5 0 0 0 0 Gold")));
        // 模様・ゲージ・ほかの書きの字を英字に読んだ物は、今までどおり捨てる
        for text in ["I \u{2014}\u{2022}\u{2022}VV\u{d8}\u{d8}\u{d8}C\u{2014}U", "fJt3#fi-Z", "lIl Ul ON) lll", "BIIBHKOC", "vvv nnn uuu"] {
            assert!(without_text(&[], &line(text)), "{text}");
        }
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

    /// 数の扱い（設計 wave3 §2）のテスト用: 1 行の OCR の段落と、その語（左から、語の幅は字数 x 10 px・間 6 px）。
    fn number_block(text: &str, y: i32) -> (UiaBlock, Vec<ocr::Word>) {
        let mut x = 100;
        let words: Vec<ocr::Word> = text
            .split_whitespace()
            .map(|t| {
                let w = ocr::Word {
                    text: t.into(),
                    rect: Rect { x, y, w: 10 * t.chars().count() as i32, h: 16 },
                    sure: false,
                };
                x += w.rect.w + 6;
                w
            })
            .collect();
        let line = words.iter().skip(1).fold(words[0].rect, |a, w| ocr::union(a, w.rect));
        let hint = LineHint { bounds: Rect { y: y - 2, h: 20, ..line }, geometry: None, x_height: 8.0 };
        let b = UiaBlock {
            role: "line",
            text: text.into(),
            lines: vec![line],
            font: None,
            fg: None,
            bg: None,
            ocr: true,
            clip: None,
            inline_color: None,
            hints: vec![Some(hint)],
            guard: Vec::new(),
            words: Vec::new(),
        };
        (b, words)
    }

    /// `words` のうち数の語の箱を、判定 `verdict` の突き合わせにする。
    fn number_check(words: &[ocr::Word], verdict: NumberVerdict) -> NumberCheck {
        let texts: Vec<&str> = words.iter().map(|w| w.text.as_str()).collect();
        let marks = number_words(&texts);
        NumberCheck {
            line: words.iter().skip(1).fold(words[0].rect, |a, w| ocr::union(a, w.rect)),
            words: words.iter().zip(&marks).filter(|(_, m)| **m).map(|(w, _)| w.rect).collect(),
            verdict,
            ocr: texts.join(" "),
            r1: None,
        }
    }

    #[test]
    fn number_words_include_digit_lookalikes_next_to_separators() {
        let marks = |t: &str| number_words(&t.split_whitespace().collect::<Vec<_>>());
        assert_eq!(marks("Willpower : 95 / 100"), [false, false, true, false, true]);
        // ドットの書体の「95 / 100」を OCR が読み違えた形
        assert_eq!(marks("Willpower : SS / IEIEI"), [false, false, true, false, true]);
        assert_eq!(marks("Willpower: SS/IEIEI"), [false, true]);
        assert_eq!(marks("P.M. 09:37 Residential Area"), [false, true, false, false]);
        // 区切りの隣でなければ、大文字の語は数ではない
        assert_eq!(marks("IS THIS OK"), [false, false, false]);
        assert!(marks("Open the settings").iter().all(|m| !m));
    }

    #[test]
    fn numbers_are_sure_only_when_both_readers_agree() {
        let r1 = |text: &str, conf: f32| crate::k2::Reading {
            text: text.into(),
            conf: vec![conf; text.chars().count()],
            runs: 1,
            ..Default::default()
        };
        assert_eq!(
            compare_numbers("P.M. 09:37 Residential Area", false, &r1("P.M. 09:37 Residential Area", 0.95)),
            NumberVerdict::Sure
        );
        // 空白の読み方の違いは数の違いではない
        assert_eq!(compare_numbers("Willpower : 95 / 100", false, &r1("Willpower: 95/100", 0.9)), NumberVerdict::Sure);
        assert_eq!(
            compare_numbers("Willpower : 95 / 100", false, &r1("Willpower : 96 / 100", 0.9)),
            NumberVerdict::Unsure
        );
        assert_eq!(compare_numbers("Costs 1,200 G", false, &r1("Costs 1.200 G", 0.9)), NumberVerdict::Unsure);
        // R1 の数字の確からしさが低い・片方にしか無い・OCR の語が数字の見間違いらしい
        assert_eq!(compare_numbers("Drunk Point : 43", false, &r1("Drunk Point : 43", 0.4)), NumberVerdict::Unsure);
        assert_eq!(
            compare_numbers("P.M. 09:37 Residential Area", false, &r1("P.M. Residential Area", 0.95)),
            NumberVerdict::Unsure
        );
        assert_eq!(
            compare_numbers("Willpower : SS / IEIEI", true, &r1("Willpower : SS / IEIEI", 0.95)),
            NumberVerdict::Unsure
        );
    }

    #[test]
    fn unsure_numbers_are_cut_out_of_short_labels() {
        // 「Willpower : 95 / 100」の数が食い違った: 「Willpower :」だけを訳し、数の語の箱は守る（消す範囲・置く範囲の外）
        let (b, words) = number_block("Willpower : 95 / 100", 200);
        let checks = [number_check(&words, NumberVerdict::Unsure)];
        let (out, plan) = guard_numbers(vec![b], &words, &checks, false);
        assert_eq!(plan.trimmed, 1);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].text, "Willpower :");
        assert_eq!(out[0].lines, [ocr::union(words[0].rect, words[1].rect)]);
        assert_eq!(out[0].guard, [words[2].rect, words[4].rect]);
        for g in &out[0].guard {
            assert!(!out[0].lines.iter().any(|l| clip(*l, *g).w > 0), "数の箱は消す行に入らない");
            assert!(
                out[0].hints.iter().flatten().all(|h| clip(h.bounds, *g).w <= 0),
                "K2 の手がかりも数の箱の手前まで"
            );
        }
        // 時刻が食い違った: 前後を別々の札に（時刻は元の絵）
        let (b, words) = number_block("P.M. 09:37 Residential Area", 300);
        let (out, _) = guard_numbers(vec![b], &words, &[number_check(&words, NumberVerdict::Unsure)], false);
        let texts: Vec<&str> = out.iter().map(|b| b.text.as_str()).collect();
        assert_eq!(texts, ["P.M.", "Residential Area"]);
        assert!(out.iter().all(|b| b.guard == [words[1].rect]));
        // OCR が時刻を読み落とした（「P.M. Residential Area」の間に、語の覆わない区間）: 前後を別々の札に
        let (b, mut words) = number_block("P.M. 09:37 Residential Area", 400);
        let time = words.remove(1);
        let b = UiaBlock { text: "P.M. Residential Area".into(), ..b };
        let check = NumberCheck {
            line: b.lines[0],
            words: vec![time.rect],
            verdict: NumberVerdict::Unsure,
            ocr: "P.M. Residential Area".into(),
            r1: None,
        };
        let (out, _) = guard_numbers(vec![b], &words, &[check.clone()], false);
        let texts: Vec<&str> = out.iter().map(|b| b.text.as_str()).collect();
        assert_eq!(texts, ["P.M.", "Residential Area"]);
        assert!(out.iter().all(|b| b.guard == [time.rect] && !b.lines.iter().any(|l| clip(*l, time.rect).w > 0)));
        // 行の箱のすぐ右で読み落とした数（「Drunk Point」と「: 43」）: 札はそのまま訳し、数の区間を守る
        let (b, words) = number_block("Drunk Point", 500);
        let number = Rect { x: b.lines[0].x + b.lines[0].w + 6, y: 500, w: 30, h: 16 };
        let check = NumberCheck {
            line: ocr::union(b.lines[0], number),
            words: vec![number],
            verdict: NumberVerdict::Unsure,
            ocr: "Drunk Point".into(),
            r1: None,
        };
        let (out, _) = guard_numbers(vec![b.clone()], &words, &[check], false);
        assert_eq!((out.len(), out[0].text.as_str(), out[0].lines.clone()), (1, "Drunk Point", b.lines.clone()));
        assert_eq!(out[0].guard, [number]);
        // 確かな数は、いまどおり 1 つの文で訳す
        let (b, words) = number_block("P.M. 09:37 Residential Area", 300);
        let (out, plan) = guard_numbers(vec![b.clone()], &words, &[number_check(&words, NumberVerdict::Sure)], false);
        assert_eq!((out.len(), out[0].text.as_str(), plan.trimmed), (1, b.text.as_str(), 0));
        assert!(out[0].guard.is_empty());
    }

    #[test]
    fn long_sentences_with_unsure_numbers_are_still_translated() {
        // 長い文は、確かでない数があっても OCR の読みのまま訳す（台詞が英語のまま残らないように。2026-11-15）
        let (long, lw) = number_block("Increases damage by 1 after each selection.", 200);
        let (other, ow) = number_block("Open the settings", 260);
        let words: Vec<ocr::Word> = lw.iter().chain(&ow).cloned().collect();
        let (out, plan) =
            guard_numbers(vec![long.clone(), other], &words, &[number_check(&lw, NumberVerdict::Unsure)], false);
        assert_eq!(
            out.iter().map(|b| b.text.as_str()).collect::<Vec<_>>(),
            ["Increases damage by 1 after each selection.", "Open the settings"]
        );
        assert_eq!(plan.skipped, [long.bounds()]);
        // 数字の無い行・数の突き合わせの無い行には触らない
        let (out, plan) = guard_numbers(vec![long.clone()], &words, &[], false);
        assert_eq!((out.len(), plan.skipped.len(), plan.held.len()), (1, 0, 0));
    }

    #[test]
    fn short_labels_with_numbers_wait_when_r1_cannot_read() {
        let (label, lw) = number_block("Drunk Point : 43", 200);
        let (long, gw) = number_block("Increases damage by 1 after each selection.", 260);
        let (plain, pw) = number_block("Residential Area", 320);
        let words: Vec<ocr::Word> = lw.iter().chain(&gw).chain(&pw).cloned().collect();
        let blocks = vec![label.clone(), long.clone(), plain.clone()];
        // R1 が読めなかった回: 数を含む短い札だけ待つ。長い文と、数の無い札はいまのまま
        let (out, plan) = guard_numbers(blocks.clone(), &words, &[], true);
        assert_eq!(out.iter().map(|b| b.text.as_str()).collect::<Vec<_>>(), [long.text.as_str(), plain.text.as_str()]);
        assert_eq!(plan.held, [label.bounds()]);
        // その行だけ R1 で読めなかった（枠が足りない）ときも同じ
        let checks = [number_check(&lw, NumberVerdict::Unread), number_check(&gw, NumberVerdict::Unread)];
        let (out, plan) = guard_numbers(blocks, &words, &checks, false);
        assert_eq!(out.len(), 2);
        assert_eq!(plan.held, [label.bounds()]);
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
    fn review_input_disappears_between_dispatch_and_completion() {
        let area = Rect { x: -45, y: 60, w: 100, h: 40 };
        let private = Rect { x: -47, y: 58, w: 54, h: 24 };
        let line = Rect { x: 3, y: 3, w: 46, h: 16 };
        let mut px = vec![230; 100 * 40 * 4];
        let mut masks = vec![private];
        mask_ocr_pixels(&mut px, area, &masks);
        assert!(px[..52 * 4].iter().all(|v| *v == 0));
        assert_eq!(px[52 * 4], 230);
        let done: &[Rect] = &[];
        masks.extend_from_slice(done);
        let shaped = shape_read(
            vec![ocr::Line { rect: line, text: "Synthetic sample".into() }],
            vec![],
            None,
            false,
            &px,
            area,
            area,
            "game",
            &[],
            &[],
            &[],
            &masks,
        );
        assert!(shaped.blocks.is_empty());
        assert_eq!(shaped.dropped[2], 1);
    }

    #[test]
    fn bulleted_items_are_shaped_as_hanging_paragraphs() {
        let area = Rect { x: -200, y: 40, w: 900, h: 300 };
        let px = vec![40; 900 * 300 * 4];
        let row = |x: i32, y: i32, right: i32, text: &str| {
            let rect = Rect { x, y, w: right - x, h: 18 };
            let words = match text.strip_prefix("• ") {
                Some(rest) => vec![
                    ocr::Word { text: "•".into(), rect: Rect { x, y: y + 6, w: 6, h: 6 }, sure: false },
                    ocr::Word { text: rest.into(), rect: Rect { x: x + 18, w: right - x - 18, ..rect }, sure: false },
                ],
                None => vec![ocr::Word { text: text.into(), rect, sure: false }],
            };
            (ocr::Line { text: text.into(), rect }, words)
        };
        for kind in ["game", "web"] {
            let (lines, words) = [
                row(12, 27, 767, "• Mods: Most mods work on 1.7 without changes from their authors. Some"),
                row(30, 53, 786, "will be shown in yellow as potentially unsupported. This is only because the"),
                row(30, 79, 160, "version changed"),
                row(12, 112, 700, "• Old PCs: The game may not run on a computer without support for the"),
                row(30, 138, 400, "graphics interface that it needs."),
            ]
            .into_iter()
            .unzip();
            let shaped = shape_read(lines, words, None, false, &px, area, area, kind, &[], &[], &[], &[]);
            let got: Vec<(&str, usize, i32)> =
                shaped.blocks.iter().map(|b| (b.text.split(' ').next().unwrap(), b.lines.len(), b.bounds().x)).collect();
            assert_eq!(got, [("Mods:", 3, 30), ("Old", 2, 30)], "{kind}");
            assert!(shaped.blocks.iter().all(|b| b.lines.iter().all(|l| l.x == 30)), "{kind}");
        }
    }

    #[test]
    fn review_pending_uia_allows_watches_until_a_scan_can_consume_ocr() {
        assert!(result_can_advance(false, false, true)); // first wake requests UIA
        for _ in 0..12 {
            assert!(!result_can_advance(false, true, true));
        }
        assert!(result_can_advance(true, false, true));
        assert!(!result_can_advance(false, false, false)); // consumed
        assert!(result_can_advance(false, false, true)); // OCR-only window
    }

    #[test]
    fn review_support_compares_screen_coordinates_once() {
        for origin in [(-350, 120), (400, 220)] {
            let mut f =
                crate::wgc::Frame { w: 120, h: 80, origin, id: 2, time: 0, bgra: vec![0; 120 * 80 * 4], dirty: None };
            let area = f.bounds();
            let r = Rect { x: origin.0 + 30, y: origin.1 + 10, w: 18, h: 14 };
            let px = f.bgra.clone();
            let drift = (0, 23);
            let mut support = [r];
            follow_support(&mut support, drift, |at| since_read(&px, area, &f, at, drift));
            assert_eq!(support, [r]);
            for y in 10..24 {
                f.bgra[(120 * y + 30) * 4..(120 * y + 48) * 4].fill(255);
            }
            follow_support(&mut support, drift, |at| since_read(&px, area, &f, at, drift));
            assert_eq!(support[0].y, r.y + 23);
        }
    }

    /// 描いているあいだの読み直しで文が 1 つも読めず、訳も片付いて、置く入れ物が無くなった。入れ物のずれを 0 とみなすと、
    /// それまでにスクロールした量だけ逆へ飛ぶ（録画 real-pan: y=758 で読んだ訳を、窓の外の y=2618 に出した）。
    #[test]
    fn a_translation_does_not_jump_when_its_container_is_gone() {
        let frame = Rect { x: 0, y: 0, w: 1920, h: 1080 };
        let mut b = placed(vec![], vec![]).block;
        (b.lines, b.clip) = (vec![Rect { x: 978, y: 758, w: 800, h: 275 }], Some(frame));
        let mut map = Map::new();
        map.read(vec![b.clone()], frame, 1.0);
        let (key, container) = (map.pieces[0].id, map.pieces[0].container);
        assert_ne!(container, ROOT);
        map.container_mut(container).unwrap().offset = (0, -1860);
        let t = Ticket {
            seq: 1,
            epoch: 0,
            want: Want::Show,
            key,
            role: b.role,
            text: b.text.clone(),
            ja: "体力".into(),
            frame,
            scale: 1.0,
            bounds: b.bounds(),
            target: None,
            container,
            offset: (0, -1860),
            newer: None,
            again: 0,
            asked: Instant::now(),
            read_patch: None,
        };
        // 入れ物があるあいだは、頼んでからずれた分だけ動かす
        map.container_mut(container).unwrap().offset = (0, -2020);
        assert_eq!(moved_since_asked(&map, &t), (0, -160));
        map.read(Vec::new(), frame, 1.0);
        assert!(map.container(container).is_none());
        assert_eq!(moved_since_asked(&map, &t), (0, 0), "読んだ所のまま、いまの絵で確かめる");
        // 同じ範囲をまた読めても、入れ物は新しい物（前のずれは引き継がない）
        map.read(vec![b], frame, 1.0);
        assert_ne!(map.pieces[0].container, container);
        assert_eq!(moved_since_asked(&map, &t), (0, 0));
    }

    #[test]
    fn inline_color_delayed_paint_requires_current_view_and_piece() {
        let mut b = placed(vec![], vec![]).block;
        b.text = "Use USB".into();
        let area = Rect { x: 0, y: 0, w: 64, h: 20 };
        let mut px = vec![255; 64 * 20 * 4];
        let mut words = Vec::new();
        for (i, word) in ["Use", "USB"].iter().enumerate() {
            let r = Rect { x: 2 + i as i32 * 24, y: 3, w: 17, h: 12 };
            for y in r.y..r.y + r.h {
                for x in (r.x..r.x + r.w).step_by(3) {
                    let o = (y * 64 + x) as usize * 4;
                    px[o..o + 3].copy_from_slice(if i == 1 { &[145, 125, 0] } else { &[30; 3] });
                }
            }
            words.push(ocr::Word { text: word.to_string(), rect: r, sure: true });
        }
        b.inline_color = Some(crate::inline_color::detect(&b.text, words.iter(), &px, area).unwrap());
        let ticket = Ticket {
            seq: 3,
            epoch: 4,
            want: Want::Show,
            key: 9,
            role: b.role,
            text: b.text.clone(),
            ja: "USBを使う".into(),
            frame: area,
            scale: 1.0,
            bounds: b.bounds(),
            target: None,
            container: 5,
            offset: (0, 0),
            newer: None,
            again: 0,
            asked: Instant::now(),
            read_patch: None,
        };
        let piece = || crate::map::Piece { id: 9, container: 5, block: b.clone(), rel: b.bounds(), age: 1 };
        assert!(ticket.current_view(4, area, 1.0));
        assert!(!ticket.current_view(5, area, 1.0));
        assert!(!ticket.current_view(4, Rect { x: 20, ..area }, 1.0));
        assert!(!ticket.current_view(4, area, 1.5));
        assert!(ticket.current_color_target(&b, &[piece()]));
        assert!(!ticket.current_color_target(&b, &[]));
        for change in 0..5 {
            let mut p = piece();
            match change {
                0 => p.id += 1,
                1 => p.container += 1,
                2 => p.block.text.push('s'),
                3 => p.block.inline_color = None,
                _ => p.block.move_lines(10, 0),
            }
            assert!(!ticket.current_color_target(&b, &[p]));
        }
    }

    #[test]
    fn inline_color_redraw_snapshot_shares_same_frame_and_copies_new_frame() {
        let mut f = crate::wgc::Frame {
            w: 1920,
            h: 1080,
            origin: (0, 0),
            id: 1,
            time: 0,
            bgra: vec![185; 1920 * 1080 * 4],
            dirty: None,
        };
        let (mut cache, mut spare) = (None, Vec::new());
        let mut times = Vec::new();
        for id in 1..=101 {
            f.id = id;
            let t = Instant::now();
            let first = paint_snapshot(&f, &mut cache, &mut spare);
            let copy = t.elapsed();
            let t = Instant::now();
            let same = paint_snapshot(&f, &mut cache, &mut spare);
            let share = t.elapsed();
            assert!(Arc::ptr_eq(&first, &same));
            assert_ne!(first.bgra.as_ptr(), f.bgra.as_ptr());
            if id > 1 {
                times.push((copy, share));
            }
        }
        times.sort_by_key(|t| t.0);
        let (p50, p95) = (times[49].0, times[94].0);
        times.sort_by_key(|t| t.1);
        println!(
            "painter snapshot n=100 new_bytes={} copy p50={p50:?} p95={p95:?}, same_bytes=0 share p50={:?} p95={:?}",
            f.bgra.len(),
            times[49].1,
            times[94].1
        );
    }

    #[test]
    fn review_ground_over_budget_survives_next_watch() {
        let mut due = (1..=10).collect();
        assert_eq!(ground_batch(&mut due).collect::<Vec<_>>(), [1, 2, 3, 4, 5, 6]);
        assert_eq!(ground_batch(&mut due).collect::<Vec<_>>(), [7, 8, 9, 10]);
        assert!(due.is_empty());
    }

    #[test]
    fn wrap_tail_requires_the_same_text_in_the_last_source_row() {
        let rect = |x, y, w, h| Rect { x, y, w, h };
        let base = placed(vec![], vec![]).block;
        for (text, tail, last, noisy, words) in [
            ("You won't be able to get your head around it not just yet.", "not just yet.",
                rect(373, 699, 140, 26), rect(350, 697, 163, 47),
                vec![rect(373, 701, 39, 18), rect(417, 699, 46, 26), rect(470, 701, 43, 24)]),
            ("You seem to be in doubt. Let me ask you one question.", "question.",
                rect(372, 734, 112, 26), rect(350, 719, 133, 60), vec![rect(372, 734, 111, 26)]),
        ] {
            let head = rect(371, last.y - 36, 550, 27);
            let shown = UiaBlock { text: text.into(), lines: vec![head, last], ..base.clone() };
            let clean = UiaBlock { text: tail.into(), lines: vec![last], ..base.clone() };
            let mut piece = UiaBlock { text: format!("i. {tail}"), lines: vec![noisy], ..base.clone() };
            piece.words.push((Rect { w: 12, ..noisy }, false));
            piece.words.extend(words.iter().map(|r| (*r, false)));
            assert!(wrap_tail(&shown, &piece));
            assert!(wrap_tail(&shown, &clean));
            // The same words in a neighbouring bubble, on the preceding row, or
            // deliberately drawn larger at the same origin keep their own translation.
            for r in [Rect { y: last.y + 80, ..last }, Rect { y: head.y, ..last },
                      Rect { h: last.h * 2, w: last.w * 2, ..last }] {
                assert!(!wrap_tail(&shown, &UiaBlock { lines: vec![r], ..clean.clone() }));
            }
            for changed in [tail.to_uppercase(), tail.replace('.', "?"), format!("new {tail}")] {
                assert!(!wrap_tail(&shown, &UiaBlock { text: changed, ..clean.clone() }));
            }
            assert!(!wrap_tail(&shown, &UiaBlock { ocr: false, ..clean.clone() }));
            assert!(!wrap_tail(&shown, &UiaBlock { text: tail[1..].into(), ..clean.clone() }));
            piece.words[0].1 = true;
            assert!(!wrap_tail(&shown, &piece));
            piece.words[0] = (Rect { x: noisy.x, w: 12, ..last }, false);
            assert!(!wrap_tail(&shown, &piece)); // a real, aligned list marker
        }
    }

    #[test]
    fn wrap_tail_requires_live_ink_on_every_source_row() {
        let frame = Rect { x: -100, y: 80, w: 40, h: 20 };
        let rows = [Rect { x: 5, y: 2, w: 30, h: 7 }, Rect { x: 5, y: 11, w: 20, h: 7 }];
        let bars = |x, y| rows.iter().any(|r| x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h) && x % 3 == 0;
        let sample = bar_picture(20, bars);
        let ink = sample.chunks_exact(4).map(|p| u8::from(p[0] == 240)).collect();
        let mut p = placed(sample.clone(), ink);
        p.block.lines = rows.iter().map(|r| abs_of(*r, frame)).collect();
        p.rel = relative(p.block.bounds(), frame);
        assert!(source_lines_still_present(&p, &sample, p.region, frame));
        for row in rows {
            let missing = bar_picture(20, |x, y| bars(x, y) && !(row.y..row.y + row.h).contains(&y));
            assert!(!source_lines_still_present(&p, &missing, p.region, frame));
        }
        p.block.clip = Some(abs_of(rows[1], frame));
        assert!(!source_lines_still_present(&p, &sample, p.region, frame));
        p.block.clip = None;
        p.ink.clear();
        assert!(!source_lines_still_present(&p, &sample, p.region, frame));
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
            guard: Vec::new(),
            words: Vec::new(),
            inline_color: None,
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

    #[test]
    fn lost_read_rechecks_the_original_row_and_its_continuation_before_display() {
        let at = Rect { x: -60, y: 39, w: 80, h: 16 };
        let block = UiaBlock { lines: vec![at], ..placed(vec![], vec![]).block };
        let frame = |id, grain| {
            let mut bgra = Vec::new();
            for y in 0..80 {
                for x in 0..160 {
                    let glyph = (40..120).contains(&x) && (19..35).contains(&y)
                        && ((x % 9 == 2 && y > 20 + x / 9 % 4) || (x % 9 < 7 && y == 22 + x / 9 % 7));
                    let v = if glyph { 220 } else { 40 };
                    let noise = if grain && (x + y) % 3 == 0 { 9 } else { 0 };
                    bgra.extend([v + noise, v + noise, v + noise, 255]);
                }
            }
            crate::wgc::Frame { w: 160, h: 80, bgra, origin: (-100, 20), id, time: 0, dirty: None }
        };
        let read = frame(1, false);
        let now = frame(2, true);
        let view = read.bounds();
        let shape = crate::stake_keep::PaintedStakes::plant(&read.bgra, view, at, &[at]).unwrap();
        let mut anchor = crate::stake_keep::ReadStake {
            text: block.text.clone(), at, view, frame_id: 1, lost: false, moved: false, confirmations: 0, shape,
        };
        anchor.follow(&now);
        assert!(anchor.lost);
        // OCR input can be a client crop within a larger WGC frame.
        anchor.view = Rect { x: -98, y: 21, w: 156, h: 78 };
        let px = read.crop(anchor.view).unwrap();
        let area = calm_box(&block, 1.0);
        let patch = anchor.recheck(&block.lines, area, &px, &now).unwrap();
        assert!(anchor.recheck(&block.lines, area, &[], &now).is_none()); // input already in the OCR worker
        for (x, y) in [(48, 27), (121, 27), (44, 40)] {
            let mut changed = frame(3, true);
            changed.bgra[(y * 160 + x) * 4] ^= 128; // one stroke, appended punctuation, wrapped row
            assert!(!patch.matches(&changed));
            assert!(anchor.recheck(&block.lines, area, &px, &changed).is_none());
        }
        let mut moved = frame(3, true);
        moved.origin.1 += 1;
        assert!(!patch.matches(&moved));
        moved.bgra.fill(40);
        assert!(!patch.matches(&moved));
        anchor.moved = true;
        assert!(anchor.recheck(&block.lines, area, &px, &now).is_none());
    }

    #[test]
    fn stake_keep_confirms_stationary_recolour_but_yields_to_a_changed_digit_or_clip() {
        // Two rows of seven-segment eights. A missing stroke turns one 8 into a 9.
        let glyphs = |x: i32, y: i32| {
            let (x, y) = ((x - 6).rem_euclid(8), (y - 2).rem_euclid(9));
            (x < 5 && matches!(y, 0 | 3 | 6)) || (matches!(x, 0 | 4) && y <= 6)
        };
        let picture = |bg, fg, digit_change, dx| {
            let mut px = Vec::new();
            for y in 0..20 {
                for x in 0..40 {
                    let x = x - dx;
                    let stroke = (6..35).contains(&x) && (2..18).contains(&y) && glyphs(x, y)
                        && !(digit_change && x == 22 && (15..17).contains(&y));
                    let v = if stroke { fg } else { bg };
                    px.extend([v, v, v, 255]);
                }
            }
            px
        };
        let mut p = placed(picture(20, 200, false, 0), Vec::new());
        p.rel = Rect { x: 4, y: 1, w: 32, h: 18 };
        p.block.lines = vec![Rect { h: 9, ..p.rel }, Rect { y: 10, h: 9, ..p.rel }];
        p.stakes = crate::stake_keep::PaintedStakes::plant(&p.sample, p.region, p.rel, &p.block.lines);
        let pixels = picture(90, 225, false, 0);
        let enough = || Duration::from_secs(1);
        assert!(compare(&p, &pixels, p.region, p.region).unwrap().text_changed());
        assert!(stake_confirms(&p, &pixels, p.region, p.region, &mut enough()));
        assert!(!stake_confirms(&p, &picture(90, 225, true, 0), p.region, p.region, &mut enough()));
        assert!(!stake_confirms(&p, &picture(90, 225, false, 1), p.region, p.region, &mut enough()));
        assert!(!stake_confirms(&p, &picture(90, 95, false, 0), p.region, p.region, &mut enough()));
        // Add a coloured mark with the same luminance as the gray background.
        let mut marked = pixels.clone();
        let at = (10 * 40 + 20) * 4;
        marked[at..at + 3].copy_from_slice(&[155, 57, 130]);
        assert!(!stake_confirms(&p, &marked, p.region, p.region, &mut enough()));
        assert!(!stake_confirms(&p, &pixels, p.region, Rect { h: 14, ..p.region }, &mut enough()));
        let mut exhausted = Duration::ZERO;
        assert!(!stake_confirms(&p, &pixels, p.region, p.region, &mut exhausted));
        // Coordinates follow a translated placement, even when the crop is narrower than the painted region.
        p.move_by(-31, 17);
        let core_pixels = sub_image(&pixels, p.region, p.rel);
        assert!(stake_confirms(&p, &core_pixels, p.rel, p.region, &mut enough()));
        p.paused = true;
        assert!(!stake_confirms(&p, &core_pixels, p.rel, p.region, &mut enough()));
    }

    #[test]
    fn a_word_the_ocr_skipped_inside_a_line_is_found_as_a_hole() {
        // 黒い地に明るい「語」が 4 つ（x 20..60・80..120・140..160・180..240）。3 つめを OCR が読み落とした
        let (w, h) = (260usize, 40usize);
        let mut px = vec![10u8; w * h * 4];
        for (a, b) in [(20, 60), (80, 120), (140, 160), (180, 240)] {
            for y in 12..28 {
                for x in (a..b).filter(|x| x % 4 < 2) {
                    px[(y * w + x) * 4..(y * w + x) * 4 + 3].copy_from_slice(&[200, 200, 200]);
                }
            }
        }
        let core = Rect { x: 18, y: 10, w: 224, h: 20 };
        let holes = line_holes(&px, w, core, &[(20, 60), (80, 120), (180, 240)], 12.0);
        assert_eq!(holes.len(), 1, "{holes:?}");
        assert!(holes[0].0 <= 140 && holes[0].1 >= 160 && holes[0].0 > 120 && holes[0].1 < 180, "{holes:?}");
        // 全部読めていれば穴は無い。読めた語の端のにじみ（2〜3 px）も穴にしない
        assert!(line_holes(&px, w, core, &[(20, 60), (80, 120), (140, 160), (180, 240)], 12.0).is_empty());
        assert!(line_holes(&px, w, core, &[(22, 58), (80, 120), (140, 160), (181, 238)], 12.0).is_empty());
    }

    #[test]
    fn two_lines_inside_one_bar_are_one_item() {
        // 明るい紙（230）の上の、少し暗い帯（色の差は小さい）。帯は y0..y1。行は x 40..140
        let (w, h) = (240usize, 200usize);
        let scene = |bars: &[(usize, usize)]| {
            let mut px = Vec::with_capacity(w * h * 4);
            for y in 0..h {
                for _ in 0..w {
                    let on = bars.iter().any(|&(a, b)| (a..b).contains(&y));
                    px.extend(if on { [213u8, 203, 185, 255] } else { [230, 222, 202, 255] });
                }
            }
            px
        };
        let area = Rect { x: 1000, y: 500, w: w as i32, h: h as i32 };
        let (a, b) = (Rect { x: 1040, y: 560, w: 100, h: 24 }, Rect { x: 1040, y: 594, w: 60, h: 24 });
        // 2 行をちょうど囲む帯: 同じ項目
        assert!(same_item(&scene(&[(52, 124)]), area, a, b));
        // 字が帯から少しはみ出していても（帯が字の箱より低い）同じ項目
        assert!(same_item(&scene(&[(64, 114)]), area, a, b));
        // 行ごとの帯（間に境目）・面が上下に広く続く（メニュー）・帯が無い: 別
        assert!(!same_item(&scene(&[(52, 88), (92, 124)]), area, a, b));
        assert!(!same_item(&scene(&[(0, 200)]), area, a, b));
        assert!(!same_item(&scene(&[]), area, a, b));
    }

    #[test]
    fn a_read_line_is_shifted_only_if_its_own_pixels_moved() {
        // 読んだ絵: 左の列（x 20..120）と右の列（x 220..320）に、行ごとに違う縞の「字」。いまの絵: 右の列だけ 30 px 上へ
        let (w, h) = (360usize, 200usize);
        let draw = |right_dy: i32| {
            let mut px = vec![230u8; w * h * 4];
            let mut line = |x0: usize, y0: i32, step: usize| {
                for y in y0.max(0)..(y0 + 14).min(h as i32) {
                    for x in (x0..x0 + 100).filter(|x| (x - x0) % step < 2) {
                        px[(y as usize * w + x) * 4..(y as usize * w + x) * 4 + 3].copy_from_slice(&[30, 30, 30]);
                    }
                }
            };
            for (i, y) in [40, 80, 120, 160].into_iter().enumerate() {
                line(20, y, 4 + i);
                line(220, y + right_dy, 5 + i);
            }
            px
        };
        let area = Rect { x: 1000, y: 500, w: w as i32, h: h as i32 };
        let read = draw(0);
        let cur = crate::wgc::Frame {
            w: w as u32,
            h: h as u32,
            bgra: draw(-30),
            origin: (1000, 500),
            id: 2,
            time: 0,
            dirty: None,
        };
        let at = |x: i32, y: i32| Rect { x: 1000 + x, y: 500 + y, w: 100, h: 14 };
        // 左の列はそのまま、右の列は動いた
        assert_eq!(since_read(&read, area, &cur, at(20, 80), (0, -30)), Since::Stayed);
        assert_eq!(since_read(&read, area, &cur, at(220, 80), (0, -30)), Since::Moved);
        // 端数で 1 px 違うずれでも動いたと分かる
        assert_eq!(since_read(&read, area, &cur, at(220, 120), (0, -29)), Since::Moved);
        // 上の端から出ていった行（動いた先が見えない）と、別の字に替わった所は、どちらでもない
        assert_eq!(since_read(&read, area, &cur, at(220, 10 + 30), (0, -60)), Since::Neither);
        let mut other = cur;
        for y in 80..94 {
            for x in 20..120 {
                other.bgra[(y * w + x) * 4..(y * w + x) * 4 + 3].copy_from_slice(&[230, 60, 60]);
            }
        }
        assert_eq!(since_read(&read, area, &other, at(20, 80), (0, -30)), Since::Neither);
    }

    #[test]
    fn siblings_in_a_list_share_one_size_and_weight() {
        let look = |piece: u64, x: i32, y: i32, em: f32, weight: i32| Look {
            piece: piece as PieceId,
            at: Rect { x, y, w: 200, h: 24 },
            em_of: 30.0,
            em,
            weight,
            drawn: (em, weight),
            container: ROOT,
            seen: Instant::now(),
        };
        // 一覧の左の列（x 100）に 3 つ、右の列（x 600）に 1 つ、左の列の見出し（字が 2 倍）
        let looks = [look(1, 100, 100, 28.0, 700), look(2, 100, 150, 31.0, 600), look(3, 102, 200, 32.4, 400)];
        let members: Vec<&Look> =
            looks.iter().filter(|l| family_of(l, Rect { x: 100, y: 250, w: 180, h: 24 }, 30.0)).collect();
        assert_eq!(members.len(), 3);
        assert_eq!(family_look(&members), (31.0, 600));
        assert!(!family_of(&look(4, 600, 100, 30.0, 400), Rect { x: 100, y: 250, w: 180, h: 24 }, 30.0));
        assert!(!family_of(&looks[0], Rect { x: 100, y: 250, w: 180, h: 48 }, 60.0));
        assert!(family_of(&looks[0], Rect { x: 100, y: 250, w: 180, h: 22 }, 23.7));
        // 中央がそろう札（ボタンの列）も仲間
        assert!(family_of(&look(5, 300, 100, 30.0, 400), Rect { x: 320, y: 160, w: 160, h: 24 }, 30.0));
    }

    #[test]
    fn a_translation_equal_to_its_source_is_not_drawn() {
        assert!(same_as_source("OK", "ＯＫ"));
        assert!(same_as_source("Steam", "Steam"));
        assert!(same_as_source("v1.2.3 (beta)", "v1.2.3（beta）"));
        assert!(same_as_source("HP 100", "HP100"));
        assert!(!same_as_source("Nancy", "ナンシー"));
        assert!(!same_as_source("Settings", "設定"));
        assert!(!same_as_source("Level 3", "レベル 3"));
        assert!(!same_as_source("...", "…"));
    }

    #[test]
    fn an_ocr_box_must_look_different_twice_before_the_translation_is_set_again() {
        let mut p = placed(Vec::new(), Vec::new());
        let scale = p.raster_scale;
        let mut wider = p.block.clone();
        wider.lines[0].w += 6;
        assert!(p.needs_retypeset(&wider, scale));
        // 1 回だけでは組み直さない
        assert!(!p.confirm_retypeset(&wider, scale));
        // 元の形に読めたら、見た形は忘れる（呼ぶ側が消す）。また 1 回目から
        p.resize_seen = None;
        assert!(!p.confirm_retypeset(&wider, scale));
        // 次の読みもほぼ同じ形: 組み直す
        let mut again = wider.clone();
        again.lines[0].w += 1;
        assert!(p.confirm_retypeset(&again, scale));
        // 行の数・DPI が変わったら、すぐ
        let mut two = p.block.clone();
        two.lines.push(two.lines[0]);
        assert!(p.confirm_retypeset(&two, scale));
        assert!(p.confirm_retypeset(&wider, scale + 0.25));
        // UIA で読んだ字の箱は、ゆれないので、すぐ
        let mut uia = wider.clone();
        uia.ocr = false;
        assert!(p.confirm_retypeset(&uia, scale));
    }

    mod edit_cases {
        include!("pipeline/edit_cases.rs");
    }

    mod w2_cases {
        include!("pipeline/w2_cases.rs");
    }

    mod zero_digit_cases {
        include!("pipeline/zero_digit_cases.rs");
    }

    #[test]
    fn zero_displacement_needs_a_fresh_unambiguous_digit_read() {
        let mut s = placed(Vec::new(), Vec::new());
        s.text = "Gate 18".into();
        s.block.text = s.text.clone();
        let change = Change { ink: 0.2, gained: 0.1, ground: 0.0, shift: 0.0, by_ink: true };
        assert!(needs_zero_digit_read(&s, change));
        assert!(!needs_zero_digit_read(&s, Change { gained: 0.0, ..change }));
        assert!(!needs_zero_digit_read(&s, Change { ground: 1.0, ..change }));
        s.zero_digit_frame = Some(8);
        assert!(!needs_zero_digit_read(&s, change));

        let area = Rect { x: -50, y: 100, w: 40, h: 20 };
        let now = crate::wgc::Frame {
            origin: (area.x, area.y), w: 40, h: 20, bgra: vec![128; 40 * 20 * 4], id: 10, time: 0, dirty: None,
        };
        let mut new = s.block.clone();
        new.text = "Gate 19".into();
        let check = NumberCheck {
            line: s.rel, words: vec![s.rel], verdict: NumberVerdict::Sure, ocr: new.text.clone(), r1: None,
        };
        let confirms = |rows: &[UiaBlock], checks: &[NumberCheck], id, bytes: &[u8]| {
            confirmed_zero_digit(&s, rows, checks, id, bytes, area, area, &now)
        };
        let rows = std::slice::from_ref(&new);
        let sure = std::slice::from_ref(&check);
        assert!(confirms(rows, sure, 8, &now.bgra));
        assert!(!confirms(rows, sure, 7, &now.bgra));
        assert!(!confirms(rows, sure, 11, &now.bgra));
        assert!(!confirms(&[new.clone(), new.clone()], sure, 9, &now.bgra));
        assert!(!confirms(rows, &[check.clone(), check.clone()], 9, &now.bgra));
        assert!(!confirms(rows, &[NumberCheck { verdict: NumberVerdict::Unsure, ..check.clone() }], 9, &now.bgra));
        let mut stale = now.bgra.clone();
        stale[((s.rel.y * area.w + s.rel.x) * 4) as usize] = 0;
        assert!(!confirms(rows, sure, 9, &stale));
        assert!(!confirms(rows, sure, 9, &[]));
        for different in ["Gate 18", "Gates 19", "Gate 29", "Gate 1B"] {
            assert!(!one_digit_changed(&s.text, different));
        }
    }

    pub(super) fn placed(sample: Vec<u8>, ink: Vec<u8>) -> Placement {
        let rel = Rect { x: 5, y: 5, w: 30, h: 10 };
        Placement {
            unread: 0,
            unproven: None,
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
                guard: Vec::new(),
                words: Vec::new(),
                inline_color: None,
                hints: Vec::new(),
            },
            ja: "体力".into(),
            region: Rect { x: 0, y: 0, w: 40, h: 20 },
            footprint: rel,
            ink_light: crate::map::InkLight::read(&ink, &sample),
            sample,
            ink,
            stakes: None,
            ground_history: GroundHistory::default(),
            recipe: None,
            careful_at: None,
            drawn_at: Instant::now(),
            raster_scale: 1.0,
            verify_until: None,
            note: false,
            paused: false,
            paused_at: None,
            moved_at: None,
            last_step: (0, 0),
            edit: None,
            zero_digit_frame: None,
            held_at: None,
            shift_grace: None,
            cut: None,
            cut_seen: None,
            occluded_at: None,
            covered: false,
            edge: None,
            resize_seen: None,
            ground: Vec::new(),
            seen: true,
            shift: (0, 0),
        }
    }

    #[test]
    fn a_ground_refresh_does_not_latch_the_original_ink_brightness() {
        let mask = (0..800).map(|i| u8::from(bars(i % 40, i / 40))).collect::<Vec<_>>();
        let picture = |fg: u8, bg: u8| {
            mask.iter()
                .flat_map(|m| {
                    let v = if *m != 0 { fg } else { bg };
                    [v, v, v, 255]
                })
                .collect::<Vec<_>>()
        };
        let region = Rect { x: -80, y: 24, w: 40, h: 20 };
        let dim = picture(115, 24);
        let light = picture(235, 24);
        let old = crate::map::InkLight::read(&mask, &dim);
        assert!(!old.changed(region, &picture(115, 68), region));
        assert!(old.changed(region, &light, region));
        let repainted = crate::map::InkLight::read(&mask, &light);
        assert!(!repainted.changed(region, &light, region));
        assert!(repainted.changed(region, &dim, region));
    }

    #[test]
    fn a_text_is_no_longer_watched_for_letters_once_it_is_shown() {
        let (mut map, now) = (Map::new(), Instant::now());
        let s = placed(Vec::new(), Vec::new());
        map.ocr_reads = 1;
        map.read(vec![s.block.clone()], Rect { x: 0, y: 0, w: 800, h: 600 }, 1.0);
        map.count_reads(now, |a, b| a == b, |_, _| true);
        assert_eq!(map.typed_rows(1.0, now).len(), 1, "訳を待っている");
        map.placements.push(Placement { piece: map.pieces[0].id, ..s });
        assert!(map.typed_rows(1.0, now).is_empty());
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
        // 最後に変わった時刻は、かかる升のうちいちばん新しい物
        assert_eq!(calm.last_change(Rect { x: 100, y: 50, w: 125, h: 10 }), Some(t1));
        assert_eq!(calm.last_change(Rect { x: 100, y: 50, w: 40, h: 30 }), Some(t0));
        assert_eq!(calm.last_change(Rect { x: 100, y: 50, w: 0, h: 30 }), None);
        // 窓が動いた（左上が変わった）: 全部の升が変わったとする
        calm.update(&thumb(&[]), (110, 50), t1);
        assert!(!calm.still_since(Rect { x: 110, y: 50, w: 10, h: 10 }, after));
    }

    #[test]
    fn a_touched_place_counts_as_changed() {
        // 間引いた絵では同じに見える小さな変化（点）も、その升だけは変わったと数える
        let blank = Thumb { frame_id: 0, w: 40, h: 20, px: vec![0; 40 * 20] };
        let (t0, t1) = (Instant::now() - Duration::from_millis(900), Instant::now() - Duration::from_millis(300));
        let mut calm = Calm::new();
        calm.touch(Rect { x: 110, y: 60, w: 3, h: 3 }, t0); // 升がまだ無い
        calm.update(&blank, (100, 50), t0);
        calm.update(&blank, (100, 50), t1);
        calm.touch(Rect { x: 100 + 30, y: 50 + 20, w: 3, h: 3 }, t1);
        assert_eq!(calm.last_change(Rect { x: 120, y: 66, w: 20, h: 10 }), Some(t1));
        assert_eq!(calm.last_change(Rect { x: 160, y: 66, w: 20, h: 10 }), Some(t0));
        assert_eq!(calm.changed.iter().filter(|c| **c).count(), 2, "点が 2 つの升にかかる");
        assert!(calm.settled_since(t0, Duration::from_millis(100)) && !calm.settled_since(t0, Duration::from_secs(1)));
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

    #[test]
    fn cells_under_a_translation_notice_one_small_change() {
        // 升 2 x 1（間引いた絵 8x4）。どちらの升も、間引いた画素 1 つが 20 だけ変わる（暗い地の上の小さな数が 1 つ
        // 変わったくらい）。訳を出している升（左）だけが変わったとする
        let px = |v: u8| {
            let mut p = vec![40u8; 8 * 4];
            p[8 + 1] = v;
            p[8 + 5] = v;
            Thumb { frame_id: 0, w: 8, h: 4, px: p }
        };
        let mut calm = Calm::new();
        let t0 = Instant::now();
        calm.update_fine(&px(40), (0, 0), t0, &[true, false]);
        calm.update_fine(&px(60), (0, 0), t0 + Duration::from_millis(50), &[true, false]);
        assert_eq!(calm.changed, vec![true, false]);
        // 細かく見ない升は、これまでどおり 24 を超える画素が 2 つ要る
        let mut calm = Calm::new();
        calm.update(&px(40), (0, 0), t0);
        calm.update(&px(60), (0, 0), t0 + Duration::from_millis(50));
        assert_eq!(calm.changed, vec![false, false]);
    }

    #[test]
    fn a_cut_leads_a_moving_cover() {
        let f = Rect { x: 0, y: 0, w: 600, h: 40 };
        let r = |x: i32, w: i32| Rect { x, y: 0, w, h: 40 };
        // 右へ 20 px 動いた物: 右へ 20 px 先まで切り抜く
        assert_eq!(lead(r(100, 120), r(120, 120), f), r(120, 140));
        // 左の端から入ってくる物（左は訳の端に着いたまま）
        assert_eq!(lead(r(0, 60), r(0, 80), f), r(0, 100));
        // 大きくなっただけ（両端が逆に動いた）: 広げない
        assert_eq!(lead(r(100, 120), r(90, 140), f), r(90, 140));
        // 訳の端より先へは広げない
        assert_eq!(lead(r(460, 120), r(480, 120), f), r(480, 120));
    }
}
