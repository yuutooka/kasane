//! 読み取り → 翻訳 → 描画 → オーバーレイ、をつなぐ。
//!
//! - 翻訳のスレッド（`Translator`、アプリに 1 つ）: エンジンを持ち、依頼を順に処理する。
//! - 読み取りのスレッド（窓ごと）: UIA で文字を読み、翻訳メモリを引き、無い分を翻訳に頼む。
//!   訳がそろったブロックは、画面の画素を取って元の文字を消し、和文を詰めて描き、画素をオーバーレイへ送る。
//!   オーバーレイのスレッドは貼るだけ（相手のアプリと入力キューがつながっているので軽く保つ）。

use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{IsIconic, IsWindow};

use crate::capture;
use crate::engine::{self, ReqBlock, Request};
use crate::geom::{self, Rect};
use crate::look::render::{self, Painter, Source};
use crate::look::typeset::Align;
use crate::ocr::{self, Ocr};
use crate::overlay::{Cmd, Feeder};
use crate::picker;
use crate::tl::jastyle;
use crate::tm::Tm;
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
    Entry {
        gen: u64,
        ids: Vec<u32>,
        ja: String,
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
                    let result = engine.translate(&job.req, &mut |ids, ja| {
                        let _ = reply.send(ReaderMsg::Entry { gen, ids: ids.to_vec(), ja: ja.to_string() });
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
    painter: Painter,
    /// 窓の取り込み（使えなければ BitBlt で画面から読む）
    wgc: Option<WindowCapture>,
    /// OCR（英語が入っていなければ無し）
    ocr: Option<Ocr>,
    /// OCR で読んだブロック（窓の枠からの相対位置で覚える。窓が動いても読み直さない）
    ocr_blocks: Vec<UiaBlock>,
    /// 前の回の絵（間引いた灰色）と、最後に OCR した絵
    prev_thumb: Option<Thumb>,
    ocr_thumb: Option<Thumb>,
    process: String,
    app: String,
    kind: &'static str,
    frame: Rect,
    scale: f32,
    /// いま読めているブロック（キー付き）
    current: Vec<(u64, UiaBlock)>,
    /// いま読めていて、まだ出していないブロック（訳が届いたら描く）
    fresh: Vec<(u64, UiaBlock)>,
    /// オーバーレイに出している訳（窓の中での位置を覚えておく）
    shown: Vec<Shown>,
    /// オーバーレイでの訳の番号
    next_id: u64,
    /// 描けなかった（入らない・文字の箱が取れない）ブロック。消えるまで頼み直さない
    gave_up: HashSet<u64>,
    /// 文字の箱が取れなかった回数（取り込みが描き直しと重なることがあるので、何回かやり直す）
    retries: HashMap<u64, u8>,
    /// 翻訳を待っているブロック（待ちの線を出すため）
    waiting: HashMap<u64, Waiting>,
    /// 翻訳中の依頼（番号と、依頼の id → (役割, 原文)）
    inflight: Option<(u64, IdMap)>,
    gen: u64,
    backoff_until: Option<Instant>,
    /// 前の回、窓が最小化・別の仮想デスクトップで見えていなかったか
    was_hidden: bool,
    /// 見張りで最後に見た絵（間引いた灰色）と、最後に絵が動いた時刻
    watch_thumb: Option<Thumb>,
    changed_at: Option<Instant>,
    /// いま見えている文字の矩形（訳すもの・訳さないもの）。消す範囲を隣の文字にかからないように詰める
    obstacles: Vec<Rect>,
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
        let painter = Painter::new().map_err(|e| format!("描画の準備ができません: {e}"))?;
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
            painter,
            wgc,
            ocr,
            ocr_blocks: Vec::new(),
            prev_thumb: None,
            ocr_thumb: None,
            app: process.to_lowercase(),
            kind: kind_of(&process),
            process,
            frame: Rect::default(),
            scale: 1.0,
            current: Vec::new(),
            fresh: Vec::new(),
            shown: Vec::new(),
            next_id: 1,
            gave_up: HashSet::new(),
            retries: HashMap::new(),
            waiting: HashMap::new(),
            inflight: None,
            gen: 0,
            backoff_until: None,
            was_hidden: false,
            watch_thumb: None,
            changed_at: None,
            obstacles: Vec::new(),
        })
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
                Ok(ReaderMsg::Entry { gen, ids, ja }) => self.on_entry(gen, &ids, &ja),
                Ok(ReaderMsg::Done { gen, error }) => self.on_done(gen, error),
                Err(RecvTimeoutError::Timeout) if Instant::now() < next => {
                    // 見張り: 隠した訳があれば、動きが止まりしだい読み直して置き直す
                    if self.watch() || self.shown.iter().any(|s| s.paused) {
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

    /// 新しい絵が届いていれば、出している訳の下の画素を描いたときと比べ、変わっていればすぐ隠す。
    /// 隠したものがあれば true。
    fn watch(&mut self) -> bool {
        let Some(cap) = self.wgc.as_mut() else { return false };
        if !cap.poll() {
            return false;
        }
        let Some(img) = cap.last() else { return false };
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
        // 窓が動いた・大きさが変わった直後は、次に読むまで位置が分からない
        let frame = self.frame;
        if geom::frame_bounds(self.t) != Some(frame) {
            return false;
        }
        let mut paused = false;
        for s in self.shown.iter_mut().filter(|s| !s.paused && !s.sample.is_empty()) {
            let abs = Rect { x: s.region.x + frame.x, y: s.region.y + frame.y, w: s.region.w, h: s.region.h };
            let Some(px) = img.crop(abs) else { continue };
            if capture::diff_ratio(&px, &s.sample) > VERIFY_DIFF
                && self.feeder.send(Cmd::Pause { key: s.id, paused: true })
            {
                s.paused = true;
                paused = true;
            }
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
            for s in &mut self.shown {
                s.verify_until = Some(until);
            }
        }
        let Some(frame) = geom::frame_bounds(self.t) else { return true };
        let (mut blocks, documents, covered) = match self.uia.scan(self.t, frame) {
            Ok(s) => (s.blocks, s.documents, s.covered),
            Err(e) => {
                eprintln!("読み取りに失敗しました: {e}");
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
        self.read_ocr(&blocks, &documents, &covered);
        blocks.extend(self.ocr_blocks.iter().map(|b| shift(b, frame.x, frame.y)));
        self.obstacles = covered.iter().copied().chain(blocks.iter().flat_map(|b| b.lines.iter().copied())).collect();
        self.current = blocks.into_iter().map(|b| (key_of(&b, frame), b)).collect();
        let keys: HashSet<u64> = self.current.iter().map(|(k, _)| *k).collect();

        // 出している訳と突き合わせる。窓の中での位置は、動いたあともだいたい同じはず:
        // 1. 同じ文がほぼ同じ場所（文字の 1/4 以内）にある → そのまま（描き直さない・取り込まない）
        // 2. 同じ文・同じ大きさが別の場所にある（スクロールなど）→ 描き直さずに位置だけ動かす
        // 3. どこにも無い → 2 回続けて見えなかったら消す（一瞬の取りこぼしでちらつかない）
        let mut matched = vec![false; self.shown.len()];
        let mut fresh = Vec::new();
        for (key, b) in &self.current {
            let rel = relative(b.bounds(), frame);
            let tol = ((0.25 * em_px(b, self.scale)) as i32).max(3);
            let same = |s: &Shown| s.role == b.role && s.text == b.text;
            if let Some(i) = (0..self.shown.len())
                .find(|&i| !matched[i] && same(&self.shown[i]) && near(self.shown[i].rel, rel, tol))
            {
                matched[i] = true;
                self.shown[i].misses = 0;
                self.shown[i].block = b.clone();
                continue;
            }
            if let Some(i) = (0..self.shown.len())
                .find(|&i| !matched[i] && same(&self.shown[i]) && same_size(self.shown[i].rel, rel, tol))
            {
                matched[i] = true;
                let s = &mut self.shown[i];
                let (dx, dy) = (rel.x - s.rel.x, rel.y - s.rel.y);
                s.rel = rel;
                s.region.x += dx;
                s.region.y += dy;
                s.misses = 0;
                s.block = b.clone();
                // 動いた先の背景は違うかもしれないので確かめ直す
                s.verify_until = Some(Instant::now() + VERIFY_FOR);
                if !self.feeder.send(Cmd::Move { key: s.id, dx, dy }) {
                    return false;
                }
                continue;
            }
            fresh.push((*key, b.clone()));
        }
        let mut kept = Vec::with_capacity(self.shown.len());
        for (i, mut s) in std::mem::take(&mut self.shown).into_iter().enumerate() {
            if !matched[i] {
                s.misses += 1;
                if s.misses >= 2 {
                    if !self.feeder.send(Cmd::Remove { key: s.id }) {
                        return false;
                    }
                    continue;
                }
            }
            kept.push(s);
        }
        self.shown = kept;
        self.fresh = fresh;
        self.verify();
        self.gave_up.retain(|k| keys.contains(k));
        self.retries.retain(|k, _| keys.contains(k));

        let mut misses: Vec<UiaBlock> = Vec::new();
        let todo: Vec<(u64, UiaBlock)> =
            self.fresh.iter().filter(|(k, _)| !self.gave_up.contains(k)).cloned().collect();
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
        true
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
            for (_, b) in &self.current {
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
        // 待っているブロックを覚えておく（しばらく来なければ待ちの線を出す）
        let now = Instant::now();
        for (key, b) in &self.fresh {
            if misses.iter().any(|m| m.role == b.role && m.text == b.text) {
                self.waiting.entry(*key).or_insert(Waiting { since: now, bar: None });
            }
        }
        self.inflight = Some((self.gen, ids));
        if !self.translator.submit(Job { req, gen: self.gen, reply: self.reply.clone() }) {
            self.inflight = None;
        }
    }

    /// 待ちの線を出す・片付ける。読み直しのたびに呼ぶ。
    fn update_waiting(&mut self) {
        let fresh: HashSet<u64> = self.fresh.iter().map(|(k, _)| *k).collect();
        let gone: Vec<u64> = self.waiting.keys().filter(|k| !fresh.contains(k)).copied().collect();
        for k in gone {
            self.clear_waiting(k);
        }
        let frame = self.frame;
        let scale = self.scale;
        let due: Vec<(u64, Rect)> = self
            .fresh
            .iter()
            .filter(|(k, _)| self.waiting.get(k).is_some_and(|w| w.bar.is_none() && w.since.elapsed() >= PENDING_AFTER))
            .map(|(k, b)| (*k, relative(b.bounds(), frame)))
            .collect();
        for (key, rel) in due {
            let Ok(painted) = self.painter.pending_bar(rel.w.max(1) as u32, scale) else { continue };
            let bar = PENDING_BIT | (key & !PENDING_BIT);
            if self.feeder.send(Cmd::Pending { key: bar, x: rel.x, y: rel.y + rel.h + 1, painted }) {
                if let Some(w) = self.waiting.get_mut(&key) {
                    w.bar = Some(bar);
                }
            }
        }
    }

    fn clear_waiting(&mut self, key: u64) {
        if let Some(w) = self.waiting.remove(&key) {
            if let Some(bar) = w.bar {
                self.feeder.send(Cmd::Remove { key: bar });
            }
        }
    }

    /// やり直し: 出している訳・吹き出し・待ちの線を消し、諦めた記録も消して、OCR も読み直す。
    fn refresh(&mut self) {
        for s in std::mem::take(&mut self.shown) {
            self.feeder.send(Cmd::Remove { key: s.id });
        }
        let keys: Vec<u64> = self.waiting.keys().copied().collect();
        for k in keys {
            self.clear_waiting(k);
        }
        self.fresh.clear();
        self.gave_up.clear();
        self.retries.clear();
        self.ocr_thumb = None;
        self.backoff_until = None;
        println!("[{}] やり直します", self.process);
    }

    fn on_entry(&mut self, gen: u64, ids: &[u32], ja: &str) {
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
                    tm.put(&self.app, role, &text, &fixed, self.translator.engine());
                }
                ready.push((role, text, fixed));
            }
        }
        for (role, text, fixed) in ready {
            let targets: Vec<(u64, UiaBlock)> = self
                .fresh
                .iter()
                .filter(|(k, b)| b.role == role && b.text == text && !self.gave_up.contains(k))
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
                self.backoff_until = Some(Instant::now() + BACKOFF);
                let keys: Vec<u64> = self.waiting.keys().copied().collect();
                for k in keys {
                    self.clear_waiting(k);
                }
            }
        }
    }

    /// 1 ブロックを描く（取り込み → 消す → 詰める → 描く）。描けなければ理由を返す。
    fn render(&mut self, key: u64, b: &UiaBlock, ja: &str) -> Result<Rendered, Miss> {
        let frame = self.frame;
        let scale = self.scale;
        // 文書の段落と OCR の行は、行の矩形がそのまま文字の箱
        let is_doc = b.font.is_some() || b.ocr;
        let text_box = b.bounds();
        let mut bounds = text_box;
        let em = em_px(b, scale);
        if b.ocr {
            // OCR の単語の箱は g・p・y の下に伸びる部分を含まないことがあるので、消す範囲を上下に広げる
            let line_h = bounds.h as f32 / b.lines.len().max(1) as f32;
            let (up, down) = ((0.08 * line_h) as i32, (0.3 * line_h) as i32);
            bounds = Rect { x: bounds.x, y: bounds.y - up, w: bounds.w, h: bounds.h + up + down };
        }
        // ボタンとタブは面（枠線の内側）で消す。それ以外は周りの地（0.6 em 以上の余白）で消す
        let face = matches!(b.role, "button" | "tab");
        let mut own = bounds;
        if matches!(b.role, "checkbox" | "radio") {
            // 左のチェックの印は消さない（印は文字と同じくらいの大きさの四角、そのあとに少し隙間）
            let skip = ((em * 1.15) as i32 + (2.0 * scale) as i32).min(own.h);
            own.x += skip;
            own.w -= skip;
        }
        // 見えている範囲（ブラウザの表示域など）の端で切れているブロックは、全部見えてから描く
        let area = b.clip.map_or(frame, |c| clip(c, frame));
        // （行の矩形は文字の下に少し余白を含むので、高さの 85% 以上見えていればよい）
        let cut = |l: &Rect| {
            let c = clip(*l, area);
            c.w * 10 < l.w * 9 || c.h * 100 < l.h * 85
        };
        if b.clip.is_some() && b.lines.iter().any(cut) {
            debug(&b.text, "表示域の端で切れている");
            return Err(Miss::Later);
        }
        // 1 行の文（表の欄・短い段落・OCR の行）は、右の空いている所まで和文がはみ出してよい
        // （英語より長くなる短い語を縮めずに済む）。右の地も取り込んでおき、空いている幅は画素で確かめる
        let single = is_doc && b.lines.len() == 1;
        if single {
            own.w += ((2.5 * em) as i32).max(own.w * 6 / 10);
        }
        let pad = (0.6 * em).round().max(4.0) as i32;
        // 上下の余白は、すぐ上・すぐ下の文字（ターミナルの行は隙間なく並ぶ）までの半分に詰める。
        // 消す範囲の周りに隣の文字が入ると、地の色と文字の大きさの推定が狂う
        let (mut up, mut down) = (pad, pad);
        for o in &self.obstacles {
            if o.x >= own.x + own.w || own.x >= o.x + o.w {
                continue; // 横に重ならない
            }
            if o.y + o.h <= own.y {
                up = up.min(((own.y - (o.y + o.h)) / 2).max(1));
            } else if o.y >= own.y + own.h {
                down = down.min(((o.y - (own.y + own.h)) / 2).max(1));
            }
        }
        let region = if face {
            clip(expand(own, -((2.0 * scale).round() as i32)), area)
        } else {
            clip(Rect { x: own.x - pad, y: own.y - up, w: own.w + 2 * pad, h: own.h + up + down }, area)
        };
        if region.w < 8 || region.h < 8 || own.w < 4 {
            debug(&b.text, "小さすぎる");
            self.gave_up.insert(key);
            return Err(Miss::Fail);
        }
        if self.wgc.is_none() && !capture::visible(self.t, region) {
            debug(&b.text, "隠れている");
            return Err(Miss::Later); // 画面から読むときは、ほかの窓に隠れていると読めない: 見えてから描く
        }
        let pixels = self.grab(region).ok_or(Miss::Later)?;
        let (w, h) = (region.w as usize, region.h as usize);
        // 部品の矩形（取り込んだ範囲の中の座標）
        let rel = |r: Rect| {
            let x0 = (r.x - region.x).clamp(0, region.w) as usize;
            let y0 = (r.y - region.y).clamp(0, region.h) as usize;
            let x1 = (r.x + r.w - region.x).clamp(0, region.w) as usize;
            let y1 = (r.y + r.h - region.y).clamp(0, region.h) as usize;
            (x0, y0, x1, y1)
        };
        // inner = 消す文字の箱、layout = 和文を置いてよい箱
        let (inner, layout) = if is_doc {
            (rel(bounds), rel(text_box))
        } else {
            let o = rel(own);
            let margin = if face { 0 } else { o.0.min(o.1).min(w - o.2).min(h - o.3).max(1) };
            let Some(ink) = render::ink_box(&pixels, w, h, margin, 3) else {
                debug(&b.text, "部品の中に文字の箱が見つからない");
                let n = self.retries.entry(key).or_insert(0);
                *n += 1;
                // 何回やっても見つからなければ、その場には描かず吹き出しで見せる
                return Err(if *n >= 3 { Miss::NoFit } else { Miss::Later });
            };
            let side = (0.3 * em) as usize;
            let layout = if face {
                // ボタンの面いっぱい（左右に少し余白）まで使ってよい
                (side.min(ink.0), ink.1, w.saturating_sub(side).max(ink.2), ink.3)
            } else {
                // ラベルは部品の右端まで伸ばしてよい（左揃え）
                (ink.0, ink.1, o.2.max(ink.2), ink.3)
            };
            (ink, layout)
        };
        let src = Source {
            pixels: &pixels,
            w,
            h,
            inner,
            layout,
            lines: if is_doc { b.lines.len().max(1) } else { 1 },
            font: b.font.as_ref(),
            fg: b.fg,
            align: match b.role {
                "button" | "tab" => Align::Center,
                _ => Align::Left,
            },
            // 2 行以上の本文は、和文の本文のように行いっぱいに詰める（文の切れ目で改行しない）
            paragraph: b.lines.len() >= 2 && (b.ocr || (is_doc && b.role == "text")),
            ocr: b.ocr,
            grow_right: single,
            scale,
            web: self.kind == "web",
        };
        // 描画の不具合で読み取りのスレッドごと止まらないように、この 1 ブロックだけ諦める
        let painted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.painter.paint(&src, ja)))
            .unwrap_or_else(|_| {
                Err(windows::core::Error::new(windows::core::HRESULT(0x8000FFFFu32 as i32), "描画の途中で落ちた"))
            });
        match painted {
            Ok(Some(painted)) => Ok(Rendered { painted, region, pixels }),
            Ok(None) => {
                debug(&b.text, "0.8 倍でも入らない（吹き出しで見せる）");
                Err(Miss::NoFit)
            }
            Err(e) => {
                eprintln!("[{}] 描けません: {e}", self.process);
                self.gave_up.insert(key);
                Err(Miss::Fail)
            }
        }
    }

    /// 1 ブロックを描いてオーバーレイに出す。いま見えていなければ何もしない（次に読んだときにやり直す）。
    fn show(&mut self, key: u64, b: &UiaBlock, ja: &str) {
        if !self.settled() {
            debug(&b.text, "画面が動いている（止まってから描く）");
            return; // 翻訳メモリに入ったので、止まってから読み直したときに描く
        }
        let r = match self.render(key, b, ja) {
            Ok(r) => r,
            // 訳はもう届いているので待ちの線は消す（描けるようになったら次に読んだときに描く）
            Err(Miss::Later) => return self.clear_waiting(key),
            Err(Miss::NoFit) => return self.note(key, b, ja),
            Err(Miss::Fail) => return self.clear_waiting(key),
        };
        self.clear_waiting(key);
        if let Some(dir) = std::env::var_os("KASANE_DUMP") {
            dump(&std::path::PathBuf::from(dir), b, &r);
        }
        let frame = self.frame;
        let (x, y) = (r.region.x - frame.x, r.region.y - frame.y);
        let hover = Rect { x, y, w: r.region.w, h: r.region.h };
        let id = self.next_id;
        if self.feeder.send(Cmd::Show { key: id, x, y, painted: r.painted, hover }) {
            self.next_id += 1;
            self.shown.push(Shown {
                id,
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
                note: false,
            });
            self.fresh.retain(|(k, _)| *k != key);
            self.retries.remove(&key);
        }
    }

    /// その場に描けない訳を吹き出しで見せる: 文の右上に印、マウスを乗せると下（入らなければ上）に和訳。
    fn note(&mut self, key: u64, b: &UiaBlock, ja: &str) {
        self.clear_waiting(key);
        let (frame, scale) = (self.frame, self.scale);
        let (Ok(marker), Ok(chip)) = (self.painter.marker(scale), self.painter.note(ja, scale)) else {
            self.gave_up.insert(key);
            return;
        };
        let rel = relative(b.bounds(), frame);
        let (mw, mh, cw, ch) = (marker.w as i32, marker.h as i32, chip.w as i32, chip.h as i32);
        let mx = (rel.x + rel.w - mw / 2).clamp(0, (frame.w - mw).max(0));
        let my = (rel.y - mh / 2).clamp(0, (frame.h - mh).max(0));
        let gap = (4.0 * scale) as i32;
        let cx = rel.x.clamp(0, (frame.w - cw).max(0));
        let below = rel.y + rel.h + gap;
        let cy = if below + ch <= frame.h { below } else { (rel.y - gap - ch).max(0) };
        let hover = expand(rel, (2.0 * scale) as i32);
        // 文の辺りの画素を覚えておく（スクロールなどで変わったら印を隠す）
        let sample = self.grab(Rect { x: hover.x + frame.x, y: hover.y + frame.y, w: hover.w, h: hover.h });
        let id = self.next_id;
        if self.feeder.send(Cmd::Note { key: id, x: mx, y: my, marker, chip_x: cx, chip_y: cy, chip, hover }) {
            self.next_id += 1;
            self.shown.push(Shown {
                id,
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
                note: true,
            });
            self.fresh.retain(|(k, _)| *k != key);
            self.retries.remove(&key);
        }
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
    fn read_ocr(&mut self, uia_blocks: &[UiaBlock], documents: &[Rect], covered: &[Rect]) {
        let (Some(cap), Some(engine)) = (self.wgc.as_ref(), self.ocr.as_ref()) else { return };
        let Some(img) = cap.last() else { return };
        let thumb = Thumb::of(img);
        let stable = self.prev_thumb.as_ref().is_some_and(|p| p.diff(&thumb) < STABLE_DIFF);
        let changed = self.ocr_thumb.as_ref().is_none_or(|o| o.diff(&thumb) >= STABLE_DIFF);
        self.prev_thumb = Some(thumb.clone());
        if !(stable && changed) {
            return;
        }
        // 窓の中身（クライアント領域）だけ読む。題名の帯は読まない
        let client = geom::client_on_screen(self.t).unwrap_or(img.bounds());
        let area = clip(client, img.bounds());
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
        // 画面の座標にして、UIA と重なる行・英語でない行を捨てる
        let lines: Vec<ocr::Line> = lines
            .into_iter()
            .map(|mut l| {
                l.rect.x += area.x;
                l.rect.y += area.y;
                l
            })
            .filter(|l| {
                l.text.chars().filter(|c| c.is_ascii_alphabetic()).count() >= 2 && !ocr::looks_like_code(&l.text)
            })
            .filter(|l| !uia_blocks.iter().any(|b| b.lines.iter().any(|r| overlaps(*r, l.rect))))
            .filter(|l| !covered.iter().any(|r| overlaps(*r, l.rect)))
            .filter(|l| self.kind != "web" || documents.is_empty() || documents.iter().any(|d| overlaps(*d, l.rect)))
            .collect();
        let frame = self.frame;
        let client = relative(area, frame);
        self.ocr_blocks = ocr::group(&lines)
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
                self.ocr_blocks.len(),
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
        for i in 0..self.shown.len() {
            let paused = self.shown[i].paused;
            if paused && !settled {
                continue;
            }
            if !paused {
                if self.shown[i].note {
                    continue; // 吹き出しは元の文字を消していないので確かめ直さない
                }
                let Some(until) = self.shown[i].verify_until else { continue };
                if now >= until {
                    self.shown[i].verify_until = None;
                    continue;
                }
            }
            let rel = self.shown[i].region;
            let abs = Rect { x: rel.x + frame.x, y: rel.y + frame.y, w: rel.w, h: rel.h };
            if self.wgc.is_none() && !capture::visible(self.t, abs) {
                continue;
            }
            let Some(now_px) = self.grab(abs) else { continue };
            let same = capture::diff_ratio(&now_px, &self.shown[i].sample) <= VERIFY_DIFF;
            if self.shown[i].note || same {
                // 吹き出しの印は背景に関係なく戻せる（辺りの画素だけ覚え直す）
                let s = &mut self.shown[i];
                if paused && self.feeder.send(Cmd::Pause { key: s.id, paused: false }) {
                    s.paused = false;
                    s.sample = now_px;
                }
                continue;
            }
            let (block, ja, id) = (self.shown[i].block.clone(), self.shown[i].ja.clone(), self.shown[i].id);
            let key = key_of(&block, frame);
            if let Ok(r) = self.render(key, &block, &ja) {
                let (x, y) = (r.region.x - frame.x, r.region.y - frame.y);
                let hover = Rect { x, y, w: r.region.w, h: r.region.h };
                debug(&block.text, "背景が変わったので描き直す");
                if self.feeder.send(Cmd::Show { key: id, x, y, painted: r.painted, hover }) {
                    let s = &mut self.shown[i];
                    s.region = hover;
                    s.sample = r.pixels;
                    s.paused = false; // 差し替えると見える
                }
            }
        }
    }
}

/// 描けなかった理由。
enum Miss {
    /// いまは描けない（隠れている・取り込めない・文字の箱がまだ取れない）: 次に読んだときにやり直す
    Later,
    /// その場に描けない（0.8 倍でも入らない・文字の箱が取れない）: 吹き出しで見せる
    NoFit,
    /// 描けない（小さすぎる・描画の失敗）: 消えるまで諦める
    Fail,
}

/// 翻訳を待っているブロック。
struct Waiting {
    since: Instant,
    /// 出している待ちの線の番号
    bar: Option<u64>,
}

/// 描き上がった 1 ブロック。
struct Rendered {
    painted: render::Painted,
    /// 取り込んだ範囲（画面の座標）
    region: Rect,
    /// 取り込んだときの画素（あとで背景が変わったかを確かめる）
    pixels: Vec<u8>,
}

/// 依頼の id → (役割, 原文)
type IdMap = HashMap<u32, (&'static str, String)>;

/// オーバーレイに出している訳 1 つ。
struct Shown {
    id: u64,
    role: &'static str,
    text: String,
    /// 元の文字の箱（窓の枠からの相対位置）
    rel: Rect,
    misses: u8,
    /// 描き直すときの材料
    block: UiaBlock,
    ja: String,
    /// 取り込んだ範囲（窓の枠からの相対位置）と、そのときの画素
    region: Rect,
    sample: Vec<u8>,
    /// この時刻まで、背景が変わっていないか確かめる
    verify_until: Option<Instant>,
    /// 吹き出しで見せているもの（背景の確かめ直しはしない）
    note: bool,
    /// 下の画素が変わったので隠している（読み直して確かめたら戻すか描き直す）
    paused: bool,
}

fn relative(r: Rect, frame: Rect) -> Rect {
    Rect { x: r.x - frame.x, y: r.y - frame.y, w: r.w, h: r.h }
}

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

fn same_size(a: Rect, b: Rect, tol: i32) -> bool {
    (a.w - b.w).abs() <= tol && (a.h - b.h).abs() <= tol
}

fn near(a: Rect, b: Rect, tol: i32) -> bool {
    same_size(a, b, tol) && (a.x - b.x).abs() <= tol && (a.y - b.y).abs() <= tol
}

/// 調べる用（環境変数 KASANE_DUMP=フォルダ）: ブロックごとに、取り込んだ画素と描き上がった絵を BMP で書き出す。
fn dump(dir: &std::path::Path, b: &UiaBlock, r: &Rendered) {
    let name: String = b.text.chars().filter(|c| c.is_ascii_alphanumeric()).take(24).collect();
    let (w, h) = (r.region.w as u32, r.region.h as u32);
    let mut over = r.pixels.clone();
    // 元の画素の上に描き上がった絵を重ねた絵も（premultiplied: 下 × (1 − a) + 上）
    for (d, s) in over.as_chunks_mut::<4>().0.iter_mut().zip(r.painted.pixels.as_chunks::<4>().0) {
        let a = s[3] as u32;
        for k in 0..3 {
            d[k] = ((d[k] as u32 * (255 - a)) / 255 + s[k] as u32).min(255) as u8;
        }
        d[3] = 255;
    }
    for (suffix, px) in [("src", &r.pixels), ("out", &over)] {
        let mut f = Vec::with_capacity(54 + px.len());
        f.extend_from_slice(b"BM");
        f.extend_from_slice(&(54 + px.len() as u32).to_le_bytes());
        f.extend_from_slice(&0u32.to_le_bytes());
        f.extend_from_slice(&54u32.to_le_bytes());
        f.extend_from_slice(&40u32.to_le_bytes());
        f.extend_from_slice(&(w as i32).to_le_bytes());
        f.extend_from_slice(&(-(h as i32)).to_le_bytes());
        f.extend_from_slice(&1u16.to_le_bytes());
        f.extend_from_slice(&32u16.to_le_bytes());
        f.extend_from_slice(&[0u8; 24]);
        f.extend_from_slice(px);
        let _ = std::fs::write(dir.join(format!("{name}_{suffix}.bmp")), f);
    }
}

/// 環境変数 KASANE_DEBUG があれば、描かなかった理由を出す。
fn debug(text: &str, why: &str) {
    if std::env::var_os("KASANE_DEBUG").is_some() {
        eprintln!("  （描かない: {why}）{text}");
    }
}

/// ブロックの同一性: 役割・原文・位置（窓の枠からの相対、2 px 単位）。
fn key_of(b: &UiaBlock, frame: Rect) -> u64 {
    let mut h = DefaultHasher::new();
    b.role.hash(&mut h);
    b.text.hash(&mut h);
    for r in &b.lines {
        ((r.x - frame.x) / 2, (r.y - frame.y) / 2, r.w / 2, r.h / 2).hash(&mut h);
    }
    h.finish()
}

/// 元の文字の大きさ（px）。UIA の pt があればそれ、OCR なら行の箱の高さ、無ければ部品の高さから。
fn em_px(b: &UiaBlock, scale: f32) -> f32 {
    match &b.font {
        Some(f) if f.size_pt > 0.0 => f.size_pt * scale * 96.0 / 72.0,
        _ if b.ocr && !b.lines.is_empty() => {
            let h: i32 = b.lines.iter().map(|r| r.h).sum();
            (h as f32 / b.lines.len() as f32 * 0.95).max(6.0)
        }
        _ => {
            let r = b.bounds();
            (r.h as f32 * 0.55).clamp(9.0 * scale, 40.0 * scale)
        }
    }
}

/// 翻訳器に渡す幅の予算（全角の文字数）= 箱の幅 × 行数 ÷ 文字の大きさ（調査 B）。
fn width_budget(b: &UiaBlock, scale: f32) -> u32 {
    let em = em_px(b, scale).max(1.0);
    let total: i32 = b.lines.iter().map(|r| r.w).sum();
    ((total as f32 / em).floor() as u32).max(1)
}

fn expand(r: Rect, d: i32) -> Rect {
    Rect { x: r.x - d, y: r.y - d, w: r.w + 2 * d, h: r.h + 2 * d }
}

fn clip(a: Rect, b: Rect) -> Rect {
    let x0 = a.x.max(b.x);
    let y0 = a.y.max(b.y);
    let x1 = (a.x + a.w).min(b.x + b.w);
    let y1 = (a.y + a.h).min(b.y + b.h);
    Rect { x: x0, y: y0, w: (x1 - x0).max(0), h: (y1 - y0).max(0) }
}

#[cfg(test)]
mod tests {
    use super::*;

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
