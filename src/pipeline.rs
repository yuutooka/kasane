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
use windows::Win32::UI::WindowsAndMessaging::{IsIconic, IsWindow};

use crate::capture;
use crate::change;
use crate::engine::{self, ReqBlock, Request};
use crate::geom::{self, clip, relative, Rect};
use crate::learn;
use crate::map::{near, same_size, ContainerChange, ContainerId, Map, PieceId, Placement, Waiting, ROOT};
use crate::observe::Observation;
use crate::ocr::{self, Ocr};
use crate::overlay::{Cmd, Feeder};
use crate::paint::{self, em_px, width_budget, Miss, Paint, Rendered};
use crate::picker;
use crate::tl::jastyle;
use crate::tm::Tm;
use crate::trace::{self, Stage};
use crate::uia::{Uia, UiaBlock};
use crate::wgc::WindowCapture;

/// 読み直す間隔。
const SCAN_INTERVAL: Duration = Duration::from_millis(500);
/// 翻訳に失敗したら、しばらく頼まない。
const BACKOFF: Duration = Duration::from_secs(5);
/// 依頼に添える、訳し済みの文脈の数の上限。
const MAX_CONTEXT: usize = 40;
/// 描いたあと（や、窓が戻ってきた・動いたあと）、背景を確かめ直す長さ。窓が現れる途中のアニメーションで
/// 下の窓が透けた画素を読んでしまうことがあるので、変わっていたら描き直す。
const VERIFY_FOR: Duration = Duration::from_secs(3);
/// 背景の画素がこれだけ変わっていたら描き直す。
const VERIFY_DIFF: f32 = 0.03;
/// 出している訳の下の画素を見張る間隔（変わったらすぐ隠す: スクロールで訳がずれて残らないように）。
const WATCH_INTERVAL: Duration = Duration::from_millis(50);
/// 画面の動きが止まってから、隠した訳を置き直すまでの時間。
const SETTLE: Duration = Duration::from_millis(200);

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
    uia: Uia,
    paint: Paint,
    /// 窓の取り込み（使えなければ BitBlt で画面から読む）
    wgc: Option<WindowCapture>,
    /// OCR（英語が入っていなければ無し）
    ocr: Option<Ocr>,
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
    changed_at: Option<Instant>,
    /// 変わった所の大きさの集計（change.rs。一定時間ごとに記録へ）
    changes: change::Stats,
    /// 学習の組を貯める時を決める（learn.rs）
    sampler: learn::Sampler,
    /// 最後に OCR で読んだ範囲（画面の座標。学習の組の「見た範囲」）
    ocr_area: Option<Rect>,
    /// いま見えている文字の矩形（訳すもの・訳さないもの）。消す範囲を隣の文字にかからないように詰める
    obstacles: Vec<Rect>,
    /// 画面が動いてから、まだ OCR で読み直していない（OCR のブロックの位置が古い）
    ocr_stale: bool,
    /// 記録に残した OCR の読みのゆれ（訳の番号と読みの指紋。同じゆれを繰り返し残さない）
    misreads: HashSet<u64>,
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
        let uia = Uia::new().map_err(|e| format!("UI Automation を使えません: {e}"))?;
        let paint = Paint::new()?;
        let wgc = match WindowCapture::new(t) {
            Ok(c) => Some(c),
            Err(e) => {
                eprintln!("窓の取り込みを使えません（画面から読みます）: {e}");
                None
            }
        };
        let ocr = match Ocr::new() {
            Ok(o) => {
                if std::env::var_os("KASANE_DEBUG").is_some() {
                    eprintln!("  （OCR の言語: {}）", o.language);
                }
                Some(o)
            }
            Err(e) => {
                eprintln!("OCR を使えません: {e}");
                None
            }
        };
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
            changed_at: None,
            changes: change::Stats::new(),
            sampler: learn::Sampler::new(),
            ocr_area: None,
            obstacles: Vec::new(),
            ocr_stale: false,
            misreads: HashSet::new(),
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
            let wake = next.min(Instant::now() + WATCH_INTERVAL);
            match rx.recv_timeout(wake.saturating_duration_since(Instant::now())) {
                Ok(ReaderMsg::Stop) | Err(RecvTimeoutError::Disconnected) => break,
                Ok(ReaderMsg::Refresh) => {
                    self.refresh();
                    if !self.scan() {
                        break;
                    }
                    next = Instant::now() + SCAN_INTERVAL;
                }
                Ok(ReaderMsg::Restyle) => {
                    self.restyle();
                    if !self.scan() {
                        break;
                    }
                    next = Instant::now() + SCAN_INTERVAL;
                }
                Ok(ReaderMsg::Entry { gen, ids, ja, draft }) => self.on_entry(gen, &ids, &ja, draft),
                Ok(ReaderMsg::Done { gen, error }) => self.on_done(gen, error),
                Err(RecvTimeoutError::Timeout) if Instant::now() < next => {
                    // 見張り: 隠した訳があれば、動きが止まりしだい読み直して置き直す
                    if self.watch() || self.map.placements.iter().any(|s| s.paused) {
                        if let Some(t) = self.changed_at {
                            next = next.min((t + SETTLE).max(Instant::now()));
                        }
                    }
                }
                Err(RecvTimeoutError::Timeout) => {
                    if !self.scan() {
                        break;
                    }
                    next = Instant::now() + SCAN_INTERVAL;
                }
            }
        }
    }

    /// 窓の絵が動いてから SETTLE 以上たったか（スクロールの途中は、文字の位置と絵が食い違うので描かない）。
    fn settled(&self) -> bool {
        self.changed_at.is_none_or(|t| t.elapsed() >= SETTLE)
    }

    /// 新しい絵が届いていれば、出している訳の下の画素を描いたときと比べ、変わっていれば動いた先を探して
    /// ずらすか、見つからなければすぐ隠す。隠したものがあれば true。
    fn watch(&mut self) -> bool {
        let Some(cap) = self.wgc.as_mut() else { return false };
        cap.poll();
        // 読み直し（scan）が先に取り出したフレームも見る。間のフレームを見ていなければ、変わった所は分からない扱い
        let Some(img) = cap.last() else { return false };
        if img.id == self.watched {
            return false;
        }
        let skipped = img.id != self.watched + 1;
        self.watched = img.id;
        let thumb = Thumb::of(img);
        if let Some(d) = self.watch_thumb.as_ref().map(|p| p.diff(&thumb)).filter(|d| *d >= STABLE_DIFF) {
            if std::env::var_os("KASANE_DEBUG").is_some() {
                eprintln!("  （窓の絵が動いた: {:.2}%）", d * 100.0);
            }
            self.changed_at = Some(Instant::now());
        } else if self.watch_thumb.is_none() {
            self.changed_at = Some(Instant::now());
        }
        self.watch_thumb = Some(thumb);
        // 変化の段: 変わった所の大きさを数え、ときどき記録に残す
        let dirty = if skipped { None } else { img.dirty.as_deref() };
        self.changes.add(dirty, img.bounds());
        if let Some(detail) = self.changes.take_due() {
            trace::record(&self.app, img.id, Stage::Change, "change_stats", 0, "", None, detail);
        }
        // 窓が動いた・大きさが変わった直後は、次に読むまで位置が分からない
        let frame = self.frame;
        if geom::frame_bounds(self.t) != Some(frame) {
            return false;
        }
        // 1. 変わった所に重なる訳のうち、文字の箱の中の画素が描いたときと変わったものを集める
        //    （周りの余白のアニメーションでは反応しない。変わった所が分からなければ全部確かめる）。
        //    少し前に動きの段が隠した訳も見直す: 元どおりなら戻し、まだ違えば動いた先を探す
        let touched = |r: Rect| dirty.is_none_or(|d| d.iter().any(|x| clip(*x, r).w > 0 && clip(*x, r).h > 0));
        let retrying = |s: &Placement| s.paused && s.paused_at.is_some_and(|t| t.elapsed() < RETRY_FOR);
        let mut changed: Vec<usize> = Vec::new();
        let mut restored: Vec<usize> = Vec::new();
        for (i, s) in self.map.placements.iter().enumerate() {
            if (s.paused && !retrying(s)) || s.sample.is_empty() || !touched(abs_of(s.rel, frame)) {
                continue;
            }
            // 取り込んだ範囲のうち窓の絵の中にある所で、さらに入れ物の見えている所だけで比べる（端で切れた訳は、
            // 見えている所が描いたときと同じなら変わっていない。右へ伸ばした訳が窓の外へずれても比べられる）
            let Some(part) = inside(s.region, frame, img.bounds()) else { continue };
            let Some(px) = img.crop(abs_of(part, frame)) else { continue };
            match visible_diff(&px, &sample_part(s, part), part, s.rel, relative(area_of(s, frame), frame)) {
                Some(d) if d > VERIFY_DIFF => changed.push(i),
                Some(_) if s.paused => restored.push(i),
                _ => {}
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
        if changed.is_empty() {
            return false;
        }
        // 2. 動きの段: どこへ動いたかを縦横に探す（find_shift）。同じ回にほかの訳で見つけたずれを先に試す。
        //    同じ入れ物で見つからない訳が続いたら（中身が変わった）、その入れ物の残りはそのずれだけ試す
        //    （全部探すと 1 つ数 ms かかる）。入れ物ごとに数えるので、窓の部品が描き直しの途中で消えて見つからなくても、
        //    ページの中で動いた文は探せる（元の所が地だけになっても探す: 文が動いて行った跡もそうなる）
        let mut hint: Option<(i32, i32)> = None;
        let mut misses: Vec<(Rect, usize)> = Vec::new();
        let shifts: Vec<Option<(i32, i32)>> = changed
            .iter()
            .map(|&i| {
                let s = &self.map.placements[i];
                let core = clip(s.rel, s.region);
                let area = area_of(s, frame);
                let missed = misses.iter().find(|(a, _)| *a == area).map_or(0, |(_, n)| *n);
                let full = missed < FULL_SEARCHES;
                let d = find_shift(img, abs_of(core, frame), &sub_image(&s.sample, s.region, core), area, hint, full);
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
        let visible: Vec<usize> = areas
            .iter()
            .map(|a| {
                let shown = |s: &Placement| !s.paused || retrying(s);
                self.map.placements.iter().filter(|s| shown(s) && area_of(s, frame) == *a).count()
            })
            .collect();
        let moves = choose_moves(&areas, &shifts, &visible);
        let mut paused = false;
        let mut moved = false;
        // 4. 入れ物ごとまとめてずらす: 入れ物（窓そのもの以外）の見えている訳が全部変わり、全部が同じずれで
        //    動いたら、オーバーレイの入れ物ごと 1 回でずらす（隠している訳・吹き出しの印も一緒に）。そうでなければ
        //    訳ごとにずらす（入れ物の一部だけが動いた: OCR の入れ物は窓の中身全体なので、止まっている所もある）
        let mut done = vec![false; changed.len()];
        let mut groups: Vec<ContainerId> = changed.iter().map(|&i| self.map.placements[i].container).collect();
        groups.sort_unstable();
        groups.dedup();
        for c in groups.into_iter().filter(|&c| c != ROOT) {
            let members: Vec<usize> =
                (0..changed.len()).filter(|&k| self.map.placements[changed[k]].container == c).collect();
            let shown = self.map.placements.iter().filter(|s| s.container == c && (!s.paused || retrying(s))).count();
            let Some(d) = moves[members[0]] else { continue };
            if members.len() < 2 || members.len() != shown || members.iter().any(|&k| moves[k] != Some(d)) {
                continue;
            }
            let (dx, dy) = d;
            if !self.feeder.send(Cmd::ScrollContainer { id: c, dx, dy }) {
                continue;
            }
            moved = true;
            let detail = format!("dx={dx} dy={dy} support={} container={c}", members.len());
            trace::record(&app, fno, Stage::Motion, "scroll_container", c as u64, "", None, detail);
            if let Some(k) = self.map.container_mut(c) {
                k.offset = (k.offset.0 + dx, k.offset.1 + dy);
            }
            for s in self.map.placements.iter_mut().filter(|s| s.container == c) {
                s.region.x += dx;
                s.region.y += dy;
                s.rel.x += dx;
                s.rel.y += dy;
                for l in s.block.lines.iter_mut() {
                    l.x += dx;
                    l.y += dy;
                }
                // 吹き出しの印は入れ物の外（吹き出しの層）にあるので、1 つずつずらす
                if s.note {
                    self.feeder.send(Cmd::Move { key: s.id, dx, dy });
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
            let support =
                |d: (i32, i32)| (0..changed.len()).filter(|&j| areas[j] == areas[k] && shifts[j] == Some(d)).count();
            if let Some((dx, dy)) = moves[k] {
                if self.feeder.send(Cmd::Move { key: s.id, dx, dy }) {
                    event("ずらす", &s.text);
                    let detail = format!("dx={dx} dy={dy} support={}", support((dx, dy)));
                    trace::record(&app, fno, Stage::Motion, "scroll_move", s.id, &s.text, Some(s.rel), detail);
                    moved = true;
                    s.region.x += dx;
                    s.region.y += dy;
                    s.rel.x += dx;
                    s.rel.y += dy;
                    for l in s.block.lines.iter_mut() {
                        l.x += dx;
                        l.y += dy;
                    }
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
            if self.feeder.send(Cmd::Pause { key: s.id, paused: true }) {
                event("隠す", &s.text);
                // ずれが見つからない・同じ入れ物のほかの訳とずれがそろわない
                let detail = match shifts[k] {
                    Some((dx, dy)) => format!("dx={dx} dy={dy} support={}", support((dx, dy))),
                    None => "no_shift".into(),
                };
                trace::record(&app, fno, Stage::Motion, "pause_changed", s.id, &s.text, Some(s.rel), detail);
                s.paused = true;
                s.paused_at = Some(Instant::now());
                paused = true;
            }
        }
        if moved {
            // OCR で読んだ位置は古くなった（読み直すまで OCR のブロックは使わない）
            self.ocr_stale = true;
        }
        paused
    }

    /// 読み直して、増えた・減ったブロックを処理する。続けられなければ false。
    fn scan(&mut self) -> bool {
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
        let (mut blocks, documents, covered, masked) = match self.uia.scan(self.t, frame) {
            Ok(s) => {
                // UIA が遅い窓（Arc は 1 回 48 秒: research-2026-10-22-npu-cnn.md）を、あとで見える範囲だけの読み方に
                // 切り替える材料にする
                if s.ms > 300.0 {
                    let detail = format!("ms={:.0} blocks={}", s.ms, s.blocks.len());
                    self.record(Stage::Read, "uia_slow", 0, "", None, detail);
                }
                (s.blocks, s.documents, s.covered, s.masked)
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
        self.read_ocr(&blocks, &documents, &covered, &inputs);
        // 画面が動いてからまだ OCR で読み直していなければ、前の OCR の位置は当てにならないので使わない
        if !self.ocr_stale {
            blocks.extend(self.map.ocr.iter().map(|b| shift(b, frame.x, frame.y)));
        }
        self.obstacles = covered.iter().copied().chain(blocks.iter().flat_map(|b| b.lines.iter().copied())).collect();
        // 欠片に番号を付ける（前の回と同じ物は同じ番号）。消えた・動いた欠片の待ちの線は片付ける
        let (bars, containers) = self.map.read(blocks, frame, self.scale);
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
        for p in &self.map.pieces {
            let (key, b, rel) = (&p.id, &p.block, p.rel);
            let tol = ((0.25 * em_px(b, self.scale)) as i32).max(3);
            let same = |s: &Placement| s.role == b.role && s.text == b.text;
            if let Some(i) = (0..self.map.placements.len())
                .find(|&i| !matched[i] && same(&self.map.placements[i]) && near(self.map.placements[i].rel, rel, tol))
            {
                matched[i] = true;
                self.map.placements[i].misses = 0;
                self.map.placements[i].block = b.clone();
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
                !matched[i] && same(&self.map.placements[i]) && same_size(self.map.placements[i].rel, rel, tol)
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
                s.rel = rel;
                s.region.x += dx;
                s.region.y += dy;
                s.misses = 0;
                s.block = b.clone();
                s.piece = *key;
                // 動いた先の背景は違うかもしれないので確かめ直す
                s.verify_until = Some(Instant::now() + VERIFY_FOR);
                if !self.feeder.send(Cmd::Move { key: s.id, dx, dy }) {
                    return false;
                }
                continue;
            }
            fresh.push((*key, b.clone()));
        }
        let mut kept = Vec::with_capacity(self.map.placements.len());
        for (i, mut s) in std::mem::take(&mut self.map.placements).into_iter().enumerate() {
            s.seen = matched[i];
            // 読めなかった（OCR の取りこぼし・読み違い）が、訳の下の画素が描いたときと同じなら、文はまだそこにある
            let unchanged = |s: &Placement, me: &Self| {
                !s.paused
                    && !s.sample.is_empty()
                    && me
                        .grab_part(s.region)
                        .and_then(|(px, part)| {
                            visible_diff(&px, &sample_part(s, part), part, s.rel, relative(area_of(s, frame), frame))
                        })
                        .is_some_and(|d| d <= VERIFY_DIFF)
            };
            if !matched[i] && ((s.block.ocr && self.ocr_stale) || unchanged(&s, self)) {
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
            if !std::mem::replace(&mut self.map.units.entry(*key).or_default().traced, true) {
                let o = Observation::from_block(b, fno, frame, self.scale);
                trace::record(&self.app, fno, Stage::Fuse, "new", *key, &b.text, Some(o.quad.bounds()), o.summary());
            }
        }
        self.verify();
        if self.misreads.len() > 4096 {
            self.misreads.clear();
        }

        let mut misses: Vec<UiaBlock> = Vec::new();
        let todo: Vec<(PieceId, UiaBlock)> =
            self.map.fresh.iter().filter(|(k, _)| !self.map.gave_up(*k)).cloned().collect();
        let settled = self.settled();
        for (key, b) in todo {
            let min = crate::tm::rank(self.translator.engine());
            let known = self.tm.lock().ok().and_then(|tm| tm.get(&self.app, b.role, &b.text, min));
            match known {
                // 画面が動いている間は描かない（止まってから描く）
                Some(ja) if settled => self.show(key, &b, &ja),
                Some(_) => {}
                None => {
                    if !misses.iter().any(|m| m.role == b.role && m.text == b.text) {
                        misses.push(b);
                    }
                }
            }
        }
        let backing_off = self.backoff_until.is_some_and(|t| Instant::now() < t);
        if !misses.is_empty() && self.inflight.is_none() && !backing_off {
            self.request(misses);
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
            looked_ocr: self.ocr_area.filter(|_| !self.ocr_stale).into_iter().collect(),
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

    /// 訳の無いブロックを、画面の文脈といっしょに翻訳に頼む。
    fn request(&mut self, misses: Vec<UiaBlock>) {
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
                max: Some(width_budget(b, self.scale)),
                ctx: false,
                ja: None,
            });
        }
        // 訳し済みのブロックを文脈として添える（用語をそろえるため）
        if let Ok(tm) = self.tm.lock() {
            let mut n = 0;
            for b in self.map.pieces.iter().map(|p| &p.block) {
                if n >= MAX_CONTEXT || misses.iter().any(|m| m.role == b.role && m.text == b.text) {
                    continue;
                }
                if let Some(ja) = tm.get(&self.app, b.role, &b.text, crate::tm::rank(self.translator.engine())) {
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
        let req = Request { process: self.process.clone(), title: picker::title(self.t), kind: self.kind, blocks };
        println!("[{}] 新しく {} 件を {} で訳します", self.process, ids.len(), self.translator.engine());
        let detail = format!(
            "gen={} n={} ctx={} engine={}",
            self.gen,
            ids.len(),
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
                    let fit = r.painted.fit.clone();
                    let container = self.map.placements[i].container;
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
                        s.sample = r.pixels;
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
            let result = if s.note { Err(Miss::NoFit) } else { self.render(key, &block, &ja) };
            match result {
                Ok(r) => {
                    let (x, y) = (r.region.x - frame.x, r.region.y - frame.y);
                    let hover = Rect { x, y, w: r.region.w, h: r.region.h };
                    let container = self.map.placements[i].container;
                    if self.feeder.send(Cmd::Show { key: id, x, y, painted: r.painted, hover, top: r.top, container }) {
                        let s = &mut self.map.placements[i];
                        s.region = hover;
                        s.sample = r.pixels;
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
        if !self.settled() {
            debug(&b.text, "画面が動いている（止まってから描く）");
            self.miss(key, "moving", b, String::new());
            return; // 翻訳メモリに入ったので、止まってから読み直したときに描く
        }
        let r = match self.render(key, b, ja) {
            Ok(r) => r,
            // 訳はもう届いているので待ちの線は消す（描けるようになったら次に読んだときに描く）
            Err(Miss::Later) => return self.clear_waiting(key),
            // 最後の手が「英語のまま」なら描かない（消えるまで頼み直さない）。そうでなければ吹き出し
            Err(Miss::NoFit) if !crate::panel::options().fit.note => {
                self.miss(key, "english", b, String::new());
                self.map.unit(key).gave_up = true;
                return self.clear_waiting(key);
            }
            Err(Miss::NoFit) => return self.note(key, b, ja),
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
        let id = self.next_id;
        let fit = r.painted.fit.clone();
        let container = self.container_of(key);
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
                sample: r.pixels,
                verify_until: Some(Instant::now() + VERIFY_FOR),
                paused: false,
                paused_at: None,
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
                sample: sample.unwrap_or_default(),
                verify_until: None,
                paused: false,
                paused_at: None,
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

    /// 窓の取り込みの絵が落ち着いていて、前に OCR したときから変わっていれば、OCR で読み直す。
    /// UIA で読めた文字と重なる行は捨てる（UIA の方が正確）。ブラウザでは、ページの表示域の中だけ読む
    /// （タブ・アドレスバーなどブラウザ自身の部分は訳さない。表示域の中の画像の文字は読む）。
    fn read_ocr(&mut self, uia_blocks: &[UiaBlock], documents: &[Rect], covered: &[Rect], inputs: &[Rect]) {
        let (Some(cap), Some(engine)) = (self.wgc.as_ref(), self.ocr.as_ref()) else { return };
        let Some(img) = cap.last() else { return };
        let thumb = Thumb::of(img);
        // 落ち着いた: 前の回から変わっていないか、見張りで 0.2 秒以上動いていない
        let stable = self.prev_thumb.as_ref().is_some_and(|p| p.diff(&thumb) < STABLE_DIFF)
            || (self.watch_thumb.is_some() && self.settled());
        let changed = self.ocr_thumb.as_ref().is_none_or(|o| o.diff(&thumb) >= STABLE_DIFF);
        self.prev_thumb = Some(thumb.clone());
        if changed {
            self.ocr_stale = true;
        }
        if !(stable && changed) {
            if !changed {
                self.ocr_stale = false;
            }
            return;
        }
        // 窓の中身（クライアント領域）だけ読む。題名の帯は読まない
        let client = geom::client_on_screen(self.t).unwrap_or(img.bounds());
        let area = clip(client, img.bounds());
        self.ocr_area = Some(area);
        let Some(px) = img.crop(area) else { return };
        let started = Instant::now();
        let lines = match engine.read(&px, area.w as u32, area.h as u32) {
            Ok(l) => l,
            Err(e) => {
                eprintln!("[{}] OCR に失敗しました: {e}", self.process);
                return;
            }
        };
        self.ocr_thumb = Some(thumb);
        self.ocr_stale = false;
        let ocr_ms = started.elapsed().as_secs_f64() * 1000.0;
        // 画面の座標にして、UIA と重なる行・英語でない行を捨てる（捨てた理由ごとに数えて、判定の記録に残す）
        let total = lines.len();
        // 英字が少ない・コード・入力欄とパスワード欄（ユーザーが打った文字は訳さない）・UIA と重なる・UIA で読めて
        // 訳さない所・ページの外
        let mut dropped = [0usize; 6];
        let lines: Vec<ocr::Line> = lines
            .into_iter()
            .map(|mut l| {
                l.rect.x += area.x;
                l.rect.y += area.y;
                l
            })
            .filter(|l| {
                let reason = if l.text.chars().filter(|c| c.is_ascii_alphabetic()).count() < 2 {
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
                } else {
                    None
                };
                if let Some(k) = reason {
                    dropped[k] += 1;
                }
                reason.is_none()
            })
            .collect();
        let detail = format!(
            "lines={total} kept={} few_letters={} code={} input={} uia={} covered={} outside_page={} ms={ocr_ms:.0}",
            lines.len(),
            dropped[0],
            dropped[1],
            dropped[2],
            dropped[3],
            dropped[4],
            dropped[5]
        );
        self.record(Stage::Read, "ocr", 0, "", Some(relative(area, self.frame)), detail);
        let frame = self.frame;
        let client = relative(area, frame);
        self.map.ocr = ocr::group(&lines)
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
            })
            .collect();
        if std::env::var_os("KASANE_DEBUG").is_some() {
            eprintln!(
                "  （OCR {} 行 → {} 個、{:.0} ms）",
                lines.len(),
                self.map.ocr.len(),
                started.elapsed().as_secs_f64() * 1000.0
            );
        }
    }

    /// 描いたばかりの訳の背景を確かめ直し、描いたときと変わっていたら描き直す。
    /// 隠している訳（下の画素が変わった）は、画面が落ち着いていれば確かめて、戻すか描き直す。
    fn verify(&mut self) {
        let now = Instant::now();
        let frame = self.frame;
        let settled = self.settled();
        for i in 0..self.map.placements.len() {
            let paused = self.map.placements[i].paused;
            if paused && (!settled || (self.map.placements[i].block.ocr && self.ocr_stale)) {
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
            let Some(d) = visible_diff(&now_px, &sample_part(s, part), part, s.rel, view) else { continue };
            let whole = part == s.region;
            let same = d <= VERIFY_DIFF;
            // 今回読めなかった文（書き換わった・消えた）は、描き直さず隠したままにする（やがて消える）。
            // 古い訳を新しい文字の上に描き直すと、新しい訳と重なって残る
            if !same && !self.map.placements[i].seen {
                continue;
            }
            if self.map.placements[i].note || same {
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
            let s = &self.map.placements[i];
            let (block, ja, id, key) = (s.block.clone(), s.ja.clone(), s.id, s.piece);
            if let Ok(r) = self.render(key, &block, &ja) {
                let (x, y) = (r.region.x - frame.x, r.region.y - frame.y);
                let hover = Rect { x, y, w: r.region.w, h: r.region.h };
                debug(&block.text, "背景が変わったので描き直す");
                let detail = format!("id={id} was_paused={paused} {}", r.painted.fit);
                self.record(
                    Stage::Present,
                    "verify_redraw",
                    key,
                    &block.text,
                    Some(relative(block.bounds(), frame)),
                    detail,
                );
                let container = self.map.placements[i].container;
                if self.feeder.send(Cmd::Show { key: id, x, y, painted: r.painted, hover, top: r.top, container }) {
                    let s = &mut self.map.placements[i];
                    s.region = hover;
                    s.sample = r.pixels;
                    s.paused = false; // 差し替えると見える
                    s.paused_at = None;
                }
            }
        }
    }
}

/// 依頼の id → (役割, 原文)
type IdMap = HashMap<u32, (&'static str, String)>;

/// 窓の枠からの相対位置で覚えたブロックを、画面の座標に戻す。
fn shift(b: &UiaBlock, dx: i32, dy: i32) -> UiaBlock {
    let mut b = b.clone();
    for r in b.lines.iter_mut().chain(b.clip.as_mut()) {
        r.x += dx;
        r.y += dy;
    }
    b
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
        Self { w, h, px }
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

/// 窓の枠からの相対位置を画面の座標に戻す。
fn abs_of(r: Rect, frame: Rect) -> Rect {
    Rect { x: r.x + frame.x, y: r.y + frame.y, w: r.w, h: r.h }
}

/// 取り込んだ範囲 `region` の絵 2 枚を、文字の箱 `core`（どちらも窓の枠からの相対位置）の中だけで比べる。
/// 窓の枠からの相対の範囲 `region` のうち、画面の矩形 `bounds` の中にある所（窓の枠からの相対）。
fn inside(region: Rect, frame: Rect, bounds: Rect) -> Option<Rect> {
    let r = clip(abs_of(region, frame), bounds);
    (r.w > 0 && r.h > 0).then(|| relative(r, frame))
}

/// 訳を描いたときの画素のうち、範囲 `part`（取り込んだ範囲の中、窓の枠からの相対）の所。
fn sample_part(s: &Placement, part: Rect) -> std::borrow::Cow<'_, [u8]> {
    if part == s.region {
        std::borrow::Cow::Borrowed(&s.sample)
    } else {
        std::borrow::Cow::Owned(sub_image(&s.sample, s.region, part))
    }
}

/// 文字の箱 `core` のうち、入れ物の見えている所 `view` だけで比べた違いの割合（どれも窓の座標。`a` と `b` は
/// 取り込んだ範囲 `region` の画素）。見えている所が文字の箱の 4 分の 1 に満たなければ None（決めない）。
/// 入れ物の端で切れた訳は、外の画素（題名の帯など）が描いたときと違っても、変わったとは数えない。
fn visible_diff(a: &[u8], b: &[u8], region: Rect, core: Rect, view: Rect) -> Option<f32> {
    let v = clip(clip(core, view), region);
    if v.w <= 0 || v.h <= 0 || (v.w * v.h) * 4 < core.w * core.h {
        return None;
    }
    if v == clip(core, region) {
        return Some(core_diff(a, b, region, core));
    }
    Some(capture::diff_ratio(&sub_image(a, region, v), &sub_image(b, region, v)))
}

fn core_diff(a: &[u8], b: &[u8], region: Rect, core: Rect) -> f32 {
    let c = clip(core, region);
    if c.w <= 0 || c.h <= 0 || a.len() != b.len() {
        return capture::diff_ratio(a, b);
    }
    capture::diff_ratio(&sub_image(a, region, c), &sub_image(b, region, c))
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

/// 重なりの割合（共通部分 ÷ 合わせた面積）。
fn iou(a: Rect, b: Rect) -> f32 {
    let c = clip(a, b);
    let inter = (c.w * c.h) as f32;
    let union = (a.w * a.h + b.w * b.h) as f32 - inter;
    if union <= 0.0 {
        0.0
    } else {
        inter / union
    }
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
fn find_shift(
    img: &crate::wgc::Frame,
    at: Rect,
    sample: &[u8],
    area: Rect,
    hint: Option<(i32, i32)>,
    full: bool,
) -> Option<(i32, i32)> {
    let (w, h) = (at.w as usize, at.h as usize);
    if w < 8 || h < 4 || sample.len() < w * h * 4 {
        return None;
    }
    if ink_ratio(&sample[..w * h * 4]) < MIN_INK {
        return None;
    }
    let fits = |(dx, dy): (i32, i32)| {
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
        // 間引いて比べ、違う画素が 2% を超えたらすぐやめる
        let (mut n, mut bad) = (0usize, 0usize);
        let limit = ((bx1 - bx0) / 3 + 1) * ((by1 - by0) / 2 + 1) / 50 + 1;
        for y in (by0..by1).step_by(2) {
            for x in (bx0..bx1).step_by(3) {
                let s = (y * w + x) * 4;
                let f = (((oy + y as i64) as usize * img.w as usize) + (ox + x as i64) as usize) * 4;
                n += 1;
                if (0..3).any(|k| (sample[s + k] as i32 - img.bgra[f + k] as i32).abs() > 40) {
                    bad += 1;
                    if bad > limit {
                        return false;
                    }
                }
            }
        }
        n > 0
    };
    if let Some(d) = hint.filter(|&d| fits(d)) {
        return Some(d);
    }
    if !full {
        return None;
    }
    if let Some(&d) = ring_offsets().iter().find(|&&d| fits(d)) {
        return Some(d);
    }
    (SHIFT_XY + 1..area.h.max(1)).flat_map(|d| [(0, d), (0, -d)]).find(|&d| fits(d))
}

/// 変わった訳ごとに、ずらすずれを決める（None なら隠す）。同じ入れ物（`areas` が同じ）の中で、同じずれの訳が
/// 2 つ以上あるときだけ認める（1 つだけだと、同じ名前が別の行にあるのを取り違える）。その入れ物で見えている訳が
/// 1 つだけ（`visible` が 1）なら、それ 1 つで認める。
fn choose_moves(areas: &[Rect], shifts: &[Option<(i32, i32)>], visible: &[usize]) -> Vec<Option<(i32, i32)>> {
    (0..shifts.len())
        .map(|k| {
            let d = shifts[k]?;
            let support = (0..shifts.len()).filter(|&j| areas[j] == areas[k] && shifts[j] == Some(d)).count();
            (support >= 2 || visible[k] == 1).then_some(d)
        })
        .collect()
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
    fn follows_the_page_in_every_direction() {
        let p = crate::look::render::Painter::new().unwrap();
        let mut moves: Vec<(i32, i32)> = Vec::new();
        for v in [2, 8, 24] {
            for (sx, sy) in [(1, 0), (-1, 0), (0, 1), (0, -1), (1, 1), (1, -1), (-1, 1), (-1, -1)] {
                moves.push((sx * v, sy * v));
            }
        }
        // スクロールの大きな跳び（縦だけ）
        moves.extend([(0, 120), (0, -60)]);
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
                let moves = choose_moves(&areas, &moving, &visible);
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
        assert_eq!(choose_moves(&areas, &shifts, &[3, 3, 2]), vec![Some((0, -40)), Some((0, -40)), None]);
        // ずれがそろわない → 隠す。入れ物に見えている訳が 1 つだけなら、それ 1 つで動かす
        let shifts = [Some((0, -40)), Some((12, 0)), Some((5, 5))];
        assert_eq!(choose_moves(&areas, &shifts, &[2, 2, 1]), vec![None, None, Some((5, 5))]);
        assert_eq!(choose_moves(&areas, &[None, None, None], &[2, 2, 1]), vec![None, None, None]);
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
        };
        // 7.5 pt × 1.0 × 96/72 = 10 px → (200 + 100) / 10 = 30
        assert_eq!(width_budget(&b, 1.0), 30);
    }
}
