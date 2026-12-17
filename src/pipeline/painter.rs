//! 描き手: 訳を描く（元の字を消す・地を作る・和文を組む・Direct2D で描く）スレッド。窓ごとに 1 本。
//!
//! 優先度（`Painter::guard`）: ふだんは「ふつうより 1 つ下」（`THREAD_PRIORITY_BELOW_NORMAL`）。ふつうの優先度で動く
//! ゲームのスレッドが CPU を使いたいときは、いつも譲る。ただし頼みが残ったまま `STARVE` のあいだ 1 つも描き終わらなければ
//! （CPU が全部の論理コアで埋まっていて動けない）、頼みが片付くまで「ふつう」に上げる（ほかと同じ割合で動く）。全力の
//! 設定では下げない。準備（D3D・D2D・DirectWrite の `Paint::new`）は、立てたときの「ふつう」のまま済ませ、読み取りの係は
//! その準備を待たない（頼みは準備ができるまで口にたまる）。前は準備の前から裏の仕事の扱い（`THREAD_MODE_BACKGROUND_BEGIN`。
//! 優先度 4、メモリ・I/O の優先度も下がる）にしていて、読み取りの係はその準備を待ってから動き出したので、CPU を使い切る
//! 処理の裏では読み取りが始まらない・訳が 1 つも描けないことがあった（docs/load-2026-11-16.md §4 の 1・§7）。
//!
//! 前は読み取りのスレッドが描いていて、訳がまとまって届くと、1 つずつ描くあいだ見張り（訳を字に付けていく）が
//! 止まっていた（再生で最大 0.2〜1.2 秒。docs/review-speed-quality-model-2026-11-12.md §7）。いまは:
//! - 読み取りの係が、描くのに要る物（ブロック・訳・その時の窓の絵の写し・設定・ほかの訳の場所と見立て）を写して頼み、
//!   待たずに見張りを続ける
//! - 描き手は頼まれた順に描いて、描けた絵を読み取りの係の口（`ReaderMsg::Painted`）へ返す
//! - 読み取りの係が受け取って、描いている間に字が動いた分をずらして出す（消えた・読み直した物は捨てる。pipeline.rs
//!   `on_painted`）
//!
//! 頼んだ順に 1 つずつその場で描いたときと同じ絵になるように、読み取りの係がまだ受け取っていない前の結果（和文の場所と
//! 字の大きさの見立て）は、描き手が自分で重ねてから描く（ほかの訳を避ける・仲間で大きさをそろえる: `view`）。

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Threading::{THREAD_PRIORITY, THREAD_PRIORITY_BELOW_NORMAL, THREAD_PRIORITY_NORMAL};

use super::{family_among, look_of, put_look, Look, ReaderMsg};
use crate::geom::Rect;
use crate::look::render::Painted;
use crate::map::{ContainerId, PieceId};
use crate::overlay::Feeder;
use crate::paint::{self, Miss, Missed, NotePlan, Paint, Rendered};
use crate::panel::Options;
use crate::uia::UiaBlock;

/// 描くときに読む画素の出どころ。
pub enum Pixels {
    /// 窓の取り込みの絵の写し（読み取りのスレッドの絵は次のフレームで上書きされるので写して渡す）
    Frame(Arc<crate::wgc::Frame>),
    /// 窓の取り込みが使えない: 画面から読む（オーバーレイが取り込みから外れている間だけ。見えている所だけ）
    Screen { hwnd: isize, feeder: Feeder },
    /// まだ絵が無い（描けない: 次に読んだときにやり直す）
    Nothing,
}

impl Pixels {
    fn grab(&self, r: Rect) -> Option<Vec<u8>> {
        match self {
            Pixels::Frame(f) => f.crop(r),
            Pixels::Screen { feeder, .. } => {
                if !feeder.capture_safe() {
                    return None;
                }
                let px = crate::capture::grab(r)?;
                feeder.capture_safe().then_some(px)
            }
            Pixels::Nothing => None,
        }
    }

    fn visible(&self, r: Rect) -> bool {
        match self {
            Pixels::Screen { hwnd, .. } => crate::capture::visible(HWND(*hwnd as *mut _), r),
            _ => true,
        }
    }

    /// 写した絵の番号（画面から読むなら 0）。
    fn frame_id(&self) -> u64 {
        match self {
            Pixels::Frame(f) => f.id,
            _ => 0,
        }
    }
}

/// 1 ブロックを描く頼み（paint.rs `Input` の中身を、読み取りの状態から写した物）。
pub struct BlockJob {
    pub key: PieceId,
    pub container: ContainerId,
    pub block: UiaBlock,
    pub ja: String,
    pub frame: Rect,
    pub scale: f32,
    pub web: bool,
    pub obstacles: Arc<Vec<Rect>>,
    /// 出している訳の和文の矩形（画面の座標）と、その欠片。自分の欠片の物は描き手が除く
    pub occupied: Vec<(PieceId, Rect)>,
    pub previous: Option<Rect>,
    /// 描いた訳の見立て（仲間の見た目を決める）
    pub looks: Vec<Look>,
    pub options: Options,
    pub tries: u8,
    pub pixels: Pixels,
    /// 描けなければ（`Miss::Later` のほか）、その訳は片付けられる（あとの頼みの避ける所から外す）
    pub drop_on_miss: bool,
}

pub enum Work {
    Block(Box<BlockJob>),
    /// 吹き出しの印と和訳の絵
    Note { block: UiaBlock, ja: String, frame: Rect, scale: f32 },
    /// 翻訳を待っている印（文の下の細い線）
    Bar { w: u32, scale: f32 },
    /// 翻訳を待っている印（文に重ねる薄い矩形。設定 `pending_style = "veil"`。`sharp` なら角のある縁なしの札:
    /// `pending_style = "slip"`）
    Veil { w: u32, h: u32, scale: f32, tone: crate::look::veil::Tone, sharp: bool },
}

pub struct Job {
    seq: u64,
    /// この番号までの結果は、頼んだときに読み取りの係が受け取り済み（それより後で、この頼みより前の結果は、描き手が重ねる）
    after: u64,
    work: Work,
}

/// 描いた物（読み取りの係へ）。
pub enum Out {
    Block {
        block: UiaBlock,
        ja: String,
        result: Result<Rendered, Missed>,
        /// 描くのに使った仲間の見た目
        family: Option<(f32, i32)>,
        /// 描くのに使った窓の絵の番号（画面から読んだなら 0）
        frame_id: u64,
    },
    Note {
        block: UiaBlock,
        ja: String,
        plan: Option<NotePlan>,
    },
    Bar(Option<Painted>),
    Veil(crate::look::veil::VeilArt),
    /// 頼み直し・やり直しで要らなくなったので描かなかった
    Skipped,
}

pub struct Done {
    pub seq: u64,
    pub out: Out,
}

/// 頼みが残ったまま、この間 1 つも描き終わらなければ、描き手の優先度を「ふつう」に上げる。ほかに空いている論理コアが
/// あれば優先度は効かない（そのまま動く）ので、上げて効くのは CPU が全部埋まっているときだけ。描き手の 1 つの頼みは
/// ふつう数十 ms で、負荷なしの「読んでから描くまで」の中央値は 150 ms ほど（load-2026-11-16 §3.1）
const STARVE: Duration = Duration::from_millis(150);

/// 描き手への口（読み取りの係が持つ）。
pub struct Painter {
    tx: Sender<Job>,
    /// この番号までの頼みは、まだ描いていなければ描かない（やり直し・表示の設定が変わった）
    skip: Arc<AtomicU64>,
    seq: u64,
    /// 受け取った結果の番号（頼んだ順に返ってくる）
    received: u64,
    /// この番号までの結果は、受け取っても使わない（やり直し・表示の設定が変わった）
    floor: u64,
    /// 描き手のスレッド（優先度を変える）。優先度を変えるのは読み取りの係だけ（描き手は自分の優先度を触らない）
    thread: JoinHandle<()>,
    /// 描き手が描き終えた頼みの番号（描き手が書く）
    done: Arc<AtomicU64>,
    /// 描き手の準備（`Paint::new`）ができた（描き手が書く）。それまでは優先度を触らない
    ready: Arc<AtomicBool>,
    starve: Starve,
    /// いま当てている優先度
    applied: THREAD_PRIORITY,
}

/// 描き手が待たされているか（頼みが残ったまま描き終わらない）を見る。
#[derive(Default)]
struct Starve {
    /// 最後に見た、描き終えた頼みの番号
    seen_done: u64,
    /// 頼みが残ったまま描き終わらなくなった時刻（頼みが無ければ None）
    since: Option<Instant>,
    /// 待たされたので「ふつう」に上げている（頼みが片付いたら戻す）
    raised: bool,
}

impl Starve {
    /// 頼んだ。頼みが無かったなら、ここから待ちを数える（残っていたなら、最後に描き終えた時から数えたまま）。
    fn submitted(&mut self, now: Instant) {
        self.since.get_or_insert(now);
    }

    /// 描き終えた番号 `done`・頼んだ番号 `seq` を見て決め直す。いま上げたなら true。
    fn step(&mut self, done: u64, seq: u64, now: Instant) -> bool {
        if done != self.seen_done {
            self.seen_done = done;
            self.since = (done < seq).then_some(now);
        }
        if done >= seq {
            self.since = None;
            self.raised = false;
            return false;
        }
        if !self.raised && self.since.is_some_and(|t| now.saturating_duration_since(t) >= STARVE) {
            self.raised = true;
            return true;
        }
        false
    }
}

impl Painter {
    /// 描き手のスレッドを立てる（D3D・D2D・DirectWrite の準備は待たない）。結果は `reply` へ `ReaderMsg::Painted` で届き、
    /// 準備ができなければ `ReaderMsg::PainterFailed` が届く。準備は立てたときの「ふつう」の優先度で済ませ、できてから
    /// 下げる（`guard`）。
    pub fn start(reply: Sender<ReaderMsg>) -> Result<Self, String> {
        let (tx, jobs) = mpsc::channel::<Job>();
        let skip = Arc::new(AtomicU64::new(0));
        let skipped = skip.clone();
        let done = Arc::new(AtomicU64::new(0));
        let finished = done.clone();
        let ready = Arc::new(AtomicBool::new(false));
        let prepared = ready.clone();
        let thread = std::thread::Builder::new()
            .name("kasane-painter".into())
            .spawn(move || {
                let _ = unsafe {
                    windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED)
                };
                let paint = match Paint::new() {
                    Ok(p) => p,
                    Err(e) => {
                        let _ = reply.send(ReaderMsg::PainterFailed(e));
                        return;
                    }
                };
                prepared.store(true, Ordering::Release);
                run(&paint, jobs, reply, skipped, finished);
            })
            .map_err(|e| e.to_string())?;
        Ok(Self {
            tx,
            skip,
            seq: 0,
            received: 0,
            floor: 0,
            thread,
            done,
            ready,
            starve: Starve::default(),
            applied: THREAD_PRIORITY_NORMAL,
        })
    }

    /// 頼む（待たない）。頼みの番号（描き手が終わっていれば None）。
    pub fn submit(&mut self, work: Work) -> Option<u64> {
        let seq = self.seq + 1;
        let job = Job { seq, after: self.received.max(self.floor), work };
        self.tx.send(job).ok()?;
        self.seq = seq;
        self.starve.submitted(Instant::now());
        Some(seq)
    }

    /// 描き手の優先度を決め直す（読み取りの係が、回るたびに呼ぶ。軽い）。ふだんは「ふつうより 1 つ下」、全力の設定と、
    /// 頼みが残ったまま `STARVE` のあいだ描き終わらなかったときは「ふつう」（頼みが片付いたら戻す）。準備ができるまでは
    /// 触らない（立てたときの「ふつう」のまま）。待たされて下げていたのを上げたときは true（遅れの記録に数える）。
    pub fn guard(&mut self) -> bool {
        if !self.ready.load(Ordering::Acquire) {
            return false;
        }
        let starved = self.starve.step(self.done.load(Ordering::Acquire), self.seq, Instant::now());
        let lifted = starved && self.applied == THREAD_PRIORITY_BELOW_NORMAL;
        let want = priority(self.starve.raised || crate::lag::all_out());
        if want != self.applied {
            use std::os::windows::io::AsRawHandle;
            use windows::Win32::Foundation::HANDLE;
            use windows::Win32::System::Threading::SetThreadPriority;
            // 描き手のスレッドが終わっていれば失敗する（それでよい）
            let _ = unsafe { SetThreadPriority(HANDLE(self.thread.as_raw_handle()), want) };
            self.applied = want;
        }
        lifted
    }

    /// 結果を受け取った（使ったか捨てたか）。
    pub fn received(&mut self, seq: u64) {
        self.received = self.received.max(seq);
    }

    /// ここまでに頼んだ物を、まだ描いていなければ描かない。描いた結果も、あとの頼みに重ねない。
    pub fn skip_all(&mut self) {
        self.skip.store(self.seq, Ordering::Release);
        self.floor = self.seq;
    }
}

/// 描き手の優先度: 上げる（全力の設定・待たされた）なら「ふつう」、そうでなければ「ふつうより 1 つ下」。どちらもプロセスの
/// 優先度からの相対（ふつうのプロセスで 8・7、全力の「高」で 13・12）。裏の仕事の扱い（`THREAD_MODE_BACKGROUND_BEGIN`）は
/// 使わない: 優先度 4 に落ちて、CPU が全部埋まると何十秒も動けない（Windows の飢え防ぎは数秒に 1 回、少しだけ）。
fn priority(lift: bool) -> THREAD_PRIORITY {
    if lift {
        THREAD_PRIORITY_NORMAL
    } else {
        THREAD_PRIORITY_BELOW_NORMAL
    }
}

/// 描いた結果のうち、あとの頼みに重ねる物（読み取りの係がまだ受け取っていない物）。
struct Recent {
    seq: u64,
    piece: PieceId,
    /// 出す和文の矩形（画面の座標）。None なら、その欠片の訳は片付けられる
    footprint: Option<Rect>,
    look: Option<Look>,
}

fn run(paint: &Paint, jobs: Receiver<Job>, reply: Sender<ReaderMsg>, skip: Arc<AtomicU64>, done: Arc<AtomicU64>) {
    let mut recent: Vec<Recent> = Vec::new();
    while let Ok(job) = jobs.recv() {
        recent.retain(|r| r.seq > job.after);
        let out = if job.seq <= skip.load(Ordering::Acquire) {
            Out::Skipped
        } else {
            match job.work {
                Work::Block(b) => block(paint, *b, job.seq, &mut recent),
                Work::Note { block, ja, frame, scale } => {
                    let plan = paint.note(&block, &ja, frame, scale);
                    Out::Note { block, ja, plan }
                }
                Work::Bar { w, scale } => Out::Bar(paint.painter().pending_bar(w, scale).ok()),
                Work::Veil { w, h, scale, tone, sharp: false } => Out::Veil(crate::look::veil::art(w, h, scale, tone)),
                Work::Veil { w, h, scale, tone, sharp: true } => {
                    Out::Veil(crate::look::veil::slip_art(w, h, scale, tone))
                }
            }
        };
        done.store(job.seq, Ordering::Release);
        if reply.send(ReaderMsg::Painted(Box::new(Done { seq: job.seq, out }))).is_err() {
            break;
        }
    }
}

fn block(paint: &Paint, mut job: BlockJob, seq: u64, recent: &mut Vec<Recent>) -> Out {
    let looks = std::mem::take(&mut job.looks);
    let (occupied, previous, looks) = view(&job, looks, recent);
    let family = family_among(&looks, job.key, job.container, &job.block, job.frame);
    let pixels = &job.pixels;
    let grab = |r: Rect| pixels.grab(r);
    let visible = |r: Rect| pixels.visible(r);
    let result = paint.block(&paint::Input {
        family,
        block: &job.block,
        ja: &job.ja,
        frame: job.frame,
        scale: job.scale,
        web: job.web,
        obstacles: &job.obstacles,
        occupied: &occupied,
        previous,
        options: &job.options,
        tries: job.tries,
        grab: &grab,
        visible: &visible,
    });
    match &result {
        Ok(r) => recent.push(Recent {
            seq,
            piece: job.key,
            footprint: Some(r.footprint),
            look: look_of(job.key, &job.block, job.frame, job.container, r.painted.look, family),
        }),
        Err(m) if job.drop_on_miss && m.miss != Miss::Later => {
            recent.push(Recent { seq, piece: job.key, footprint: None, look: None })
        }
        Err(_) => {}
    }
    let frame_id = job.pixels.frame_id();
    Out::Block { block: job.block, ja: job.ja, result, family, frame_id }
}

/// 頼まれたときの様子に、読み取りの係がまだ受け取っていない前の結果を重ねる: ほかの訳の和文の矩形（自分の欠片の物は除く）・
/// 同じ欠片の前の和文の矩形・描いた訳の見立て。頼んだ順にその場で描いていれば、前の訳はもう出ていた。
fn view(job: &BlockJob, mut looks: Vec<Look>, recent: &[Recent]) -> (Vec<Rect>, Option<Rect>, Vec<Look>) {
    let mut occupied = job.occupied.clone();
    let mut previous = job.previous;
    for r in recent {
        occupied.retain(|(p, _)| *p != r.piece);
        if let Some(f) = r.footprint {
            occupied.push((r.piece, f));
        }
        if r.piece == job.key {
            previous = r.footprint;
        }
        if let Some(l) = &r.look {
            put_look(&mut looks, l.clone());
        }
    }
    let rects = occupied.into_iter().filter(|(p, _)| *p != job.key).map(|(_, r)| r).collect();
    (rects, previous, looks)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn line_block(text: &str, at: Rect) -> UiaBlock {
        UiaBlock {
            role: "text",
            text: text.into(),
            lines: vec![at],
            font: None,
            fg: None,
            bg: None,
            ocr: true,
            clip: None,
            inline_color: None,
            hints: Vec::new(),
            guard: Vec::new(),
            words: Vec::new(),
        }
    }

    fn job(key: PieceId, at: Rect, occupied: Vec<(PieceId, Rect)>) -> BlockJob {
        BlockJob {
            key,
            container: crate::map::ROOT,
            block: line_block("Settings", at),
            ja: "設定".into(),
            frame: Rect { x: 0, y: 0, w: 800, h: 600 },
            scale: 1.0,
            web: false,
            obstacles: Arc::new(Vec::new()),
            occupied,
            previous: None,
            looks: Vec::new(),
            options: Options::default(),
            tries: 0,
            pixels: Pixels::Nothing,
            drop_on_miss: false,
        }
    }

    fn look(piece: PieceId, y: i32, em: f32) -> Look {
        Look {
            piece,
            at: Rect { x: 40, y, w: 120, h: 20 },
            em_of: crate::ocr::em_of("Settings", 20),
            em,
            weight: 400,
            drawn: (em, 400),
            container: crate::map::ROOT,
            seen: Instant::now(),
        }
    }

    #[test]
    fn a_later_job_sees_earlier_results_the_reader_has_not_taken_yet() {
        let a = Rect { x: 40, y: 40, w: 120, h: 20 };
        let shown = Rect { x: 300, y: 300, w: 50, h: 20 };
        // 頼んだときに出ていた訳（欠片 7）は、前の結果（欠片 7 の描き直し）で場所が替わる。欠片 8 は前の結果で新しく出る。
        // 自分（欠片 9）の前の和文は、前の結果のもの
        let j = job(9, a, vec![(7, shown), (9, Rect { x: 1, y: 1, w: 5, h: 5 })]);
        let recent = vec![
            Recent { seq: 4, piece: 7, footprint: Some(Rect { x: 310, y: 300, w: 60, h: 20 }), look: Some(look(7, 80, 15.0)) },
            Recent { seq: 5, piece: 8, footprint: Some(Rect { x: 40, y: 120, w: 70, h: 20 }), look: Some(look(8, 120, 16.0)) },
            Recent { seq: 6, piece: 9, footprint: Some(Rect { x: 40, y: 40, w: 60, h: 20 }), look: None },
        ];
        let (occupied, previous, looks) = view(&j, vec![look(7, 80, 14.0)], &recent);
        assert_eq!(occupied, vec![Rect { x: 310, y: 300, w: 60, h: 20 }, Rect { x: 40, y: 120, w: 70, h: 20 }]);
        assert_eq!(previous, Some(Rect { x: 40, y: 40, w: 60, h: 20 }));
        // 見立ては欠片ごとに差し替える（7 は描き直しの 15、8 は足す）
        let ems: Vec<(PieceId, f32)> = looks.iter().map(|l| (l.piece, l.em)).collect();
        assert_eq!(ems, vec![(7, 15.0), (8, 16.0)]);
    }

    #[test]
    fn the_painter_is_lifted_only_when_nothing_finishes_for_a_while_and_dropped_back_when_the_queue_empties() {
        let t = Instant::now();
        let ms = |n: u64| t + Duration::from_millis(n);
        let mut s = Starve::default();
        // 頼みが無い間は上げない
        assert!(!s.step(0, 0, ms(1000)));
        // 1 つ頼んで、描き終わらないまま STARVE の手前では上げず、過ぎたら上げる（1 回だけ数える）
        s.submitted(ms(1000));
        assert!(!s.step(0, 1, ms(1100)));
        assert!(s.step(0, 1, ms(1150)));
        assert!(!s.step(0, 1, ms(1400)) && s.raised);
        // 片付いたら戻す
        assert!(!s.step(1, 1, ms(1410)) && !s.raised);
        // 続けて描き終えている間は（頼みが残っていても）上げない: 待ちは最後に描き終えた時から数える
        s.submitted(ms(2000));
        assert!(!s.step(1, 4, ms(2100)));
        assert!(!s.step(2, 4, ms(2200)));
        assert!(!s.step(3, 4, ms(2300)));
        assert!(!s.step(3, 4, ms(2440)));
        assert!(s.step(3, 4, ms(2450)));
    }

    #[test]
    fn a_job_sent_after_the_queue_emptied_starts_its_own_wait() {
        let t = Instant::now();
        let ms = |n: u64| t + Duration::from_millis(n);
        let mut s = Starve::default();
        s.submitted(ms(0));
        assert!(!s.step(1, 1, ms(50)));
        // 片付いてから長くたって頼んでも、すぐには上げない
        s.submitted(ms(5000));
        assert!(!s.step(1, 2, ms(5010)));
        assert!(s.step(1, 2, ms(5150)));
    }

    #[test]
    fn a_result_that_will_be_dropped_no_longer_blocks_later_jobs() {
        let a = Rect { x: 40, y: 40, w: 120, h: 20 };
        let j = job(9, a, vec![(7, Rect { x: 300, y: 300, w: 50, h: 20 })]);
        let recent = vec![Recent { seq: 3, piece: 7, footprint: None, look: None }];
        let (occupied, previous, _) = view(&j, Vec::new(), &recent);
        assert!(occupied.is_empty());
        assert_eq!(previous, None);
    }
}
