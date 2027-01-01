//! サブの言語（mixed.rs）を、窓の読み取りにつなぐ: メインの言語を読み終わるたびに、同じ絵をサブの言語の OCR で裏で
//! 読み（別のスレッド）、届いたら足す。メインの訳は待たせない。サブの読みは、次の読みが届くまで使い続け、訳が動いたら
//! その分ずらす。ずらした所に同じ字が無ければ捨てる。

use super::*;
use crate::lang::{Source, SourceLang, Subs};
use crate::mixed::{self, Found, Judges};
use crate::wgc::Frame;

/// サブの読みを終えてから、次に読み始めるまでの間（動き続ける画面で、CPU を使い続けないため）
const EVERY: Duration = Duration::from_millis(700);
/// サブの文字の読み違いかもしれない行の訳を、サブの読みが届くまで待つ上限
const WAIT: Duration = Duration::from_millis(1500);

/// 読んだ絵の、画面での場所と時点
#[derive(Clone)]
struct Shot {
    area: Rect,
    frame: Rect,
    epoch: u64,
    masks: Vec<Rect>,
    /// メインの言語の読みで確かな行（読んだ絵の中の座標。`mixed::sure_lines`）
    sure: Vec<Rect>,
    /// メインの読みの何回目の絵か（`Map::ocr_reads`）
    read: u64,
}

struct Done {
    px: Vec<u8>,
    found: Vec<Found>,
    ms: f64,
}

/// サブの言語で読んだ段落・日本語の所（窓の枠からの相対）。`moved` は、読んだ所からずらした分
struct Piece {
    block: Option<UiaBlock>,
    lines: Vec<Rect>,
    moved: (i32, i32),
}

/// 裏で読む係と、いま使っている読み。設定を変えたら作り直す
#[derive(Default)]
pub(super) struct SubReads {
    lang: Option<SourceLang>,
    /// OCR の入っていないサブがある
    lacking: bool,
    link: Option<(Sender<(Vec<u8>, Vec<Rect>)>, Receiver<Done>)>,
    size: Arc<Mutex<(u32, u32)>>,
    /// 読んでいる途中の絵・次に読む絵（画素は `Reader::ocr_spare`）・いま使っている読みの絵
    busy: Option<Shot>,
    want: Option<Shot>,
    used: Option<Shot>,
    px: Vec<u8>,
    spare: Vec<u8>,
    ended: Option<Instant>,
    /// 届いて、まだ使っていない読み
    done: Option<Done>,
    pieces: Vec<Piece>,
    /// 訳を待たせた文と、待ち始めた時刻・そのときのメインの読みの回（None は、サブの読みと見比べ終わった文）
    held: HashMap<String, Option<(Instant, u64)>>,
}

impl SubReads {
    fn start(lang: SourceLang) -> Self {
        let (main, subs) = match lang {
            SourceLang::Mixed(main, subs) => (main, subs),
            _ => return Self::default(),
        };
        let (tx, jobs) = std::sync::mpsc::channel::<(Vec<u8>, Vec<Rect>)>();
        let (out, rx) = std::sync::mpsc::channel::<Done>();
        let size = Arc::new(Mutex::new((0, 0)));
        let shared = size.clone();
        let spawned = std::thread::Builder::new().name("kasane-ocr-sub".into()).spawn(move || {
            let _ = unsafe {
                windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED)
            };
            // サブの OCR が 1 つも無ければ終わる（読み手は、送れないことで気づく）
            let Some(judges) = Judges::new(main, subs) else { return };
            while let Ok((px, sure)) = jobs.recv() {
                let started = Instant::now();
                let (w, h) = shared.lock().map(|s| *s).unwrap_or_default();
                let found = judges.read(&px, w, h, &sure);
                if out.send(Done { px, found, ms: started.elapsed().as_secs_f64() * 1000.0 }).is_err() {
                    break;
                }
            }
        });
        let lacking = subs.into_iter().flatten().any(|s| !Ocr::available(s));
        Self { lang: Some(lang), lacking, link: spawned.is_ok().then_some((tx, rx)), size, ..Self::default() }
    }

    /// やり直し: OCR の入っていないサブがあれば、次の読みで開き直す（あとから入れた言語パックを使う）
    pub(super) fn refresh(&mut self) {
        if self.lacking {
            *self = Self::default();
        }
    }

    /// 読み直しの回を待たずに `read_subs` を呼ぶ時か: 読みが届いた・次を読む時刻になった（`px`: 読む絵の画素が手元にある）
    pub(super) fn due(&mut self, px: bool) -> bool {
        let Some((_, rx)) = &self.link else { return false };
        if self.done.is_none() {
            self.done = rx.try_recv().ok();
        }
        self.done.is_some() || (px && self.busy.is_none() && self.want.is_some() && self.rested())
    }

    fn rested(&self) -> bool {
        self.ended.is_none_or(|t| t.elapsed() >= EVERY)
    }

    /// サブの読みを、これから待つか
    fn pending(&self) -> bool {
        self.link.is_some() && (self.busy.is_some() || self.want.is_some())
    }

    /// 読んだ所（サブの言語と日本語）の行
    fn lines(&self) -> impl Iterator<Item = &Rect> {
        self.pieces.iter().flat_map(|p| &p.lines)
    }

    /// サブの読みの所を、絵 `now` に合わせる（訳が動いた・画面が替わったかもしれない）: 出している訳と同じだけずらし、同じ字が
    /// もう無い所は捨てる。残すと、消えた文の訳を次の画面に出し、そこに出たメインの言語の行を「サブの文字」として読み捨てる
    fn follow(&mut self, placements: &[Placement], frame: Rect, epoch: u64, now: &Frame) {
        let (Some(shot), px) = (self.used.as_mut(), &self.px) else { return };
        let moving = shot.epoch != epoch;
        self.pieces.retain_mut(|p| {
            let bounds = p.block.as_ref().filter(|_| moving).map(|b| (b.text.as_str(), b.bounds()));
            let step = bounds
                .and_then(|(t, r)| placements.iter().find(|s| s.text == t).map(|s| (s.rel.x - r.x, s.rel.y - r.y)))
                .unwrap_or((0, 0));
            let to = (p.moved.0 + step.0, p.moved.1 + step.1);
            let vote = |l: &Rect| {
                let at = abs_of(Rect { x: l.x - p.moved.0, y: l.y - p.moved.1, ..*l }, frame);
                match since_read(px, shot.area, now, at, to) {
                    Since::Neither if !still_written(px, shot.area, now, at, to) => Since::Neither,
                    Since::Stayed => Since::Stayed,
                    _ if to == (0, 0) => Since::Stayed,
                    _ => Since::Moved,
                }
            };
            let votes: Vec<Since> = p.lines.iter().map(vote).collect();
            let go = if votes.iter().all(|v| *v == Since::Stayed) {
                (0, 0)
            } else if votes.iter().all(|v| *v == Since::Moved) {
                to
            } else {
                return false;
            };
            let (dx, dy) = (go.0 - p.moved.0, go.1 - p.moved.1);
            p.lines.iter_mut().for_each(|l| (l.x, l.y) = (l.x + dx, l.y + dy));
            if let Some(b) = &mut p.block {
                b.move_lines(dx, dy);
            }
            p.moved = go;
            true
        });
        shot.epoch = epoch;
    }
}

/// メインの読みの行 `line` が、サブの言語か日本語の所 `places` を読んだ物か（行の 4 割より多くが重なる）
fn reads_over(line: Rect, places: &[Rect]) -> bool {
    let area = |r: Rect| i64::from(r.w.max(0)) * i64::from(r.h.max(0));
    places.iter().any(|p| 10 * area(clip(line, *p)) > 4 * area(line))
}

/// 読んだ絵 `px`（画面の `area` の所）の行 `r` の字が、絵 `now` の `d` だけずれた所にもあるか。画素の違う所（`since_read` で
/// どちらでもない行）について、字の後ろの景色だけが動いたのか、字が消えた・替わったのかを見分ける: 行のまわりも変わって
/// いて、字の画素の 7 割が、地との明るさの差を読んだときの半分以上保っていれば、字はある。まわりが同じなら、変わったのは字
fn still_written(px: &[u8], area: Rect, now: &Frame, r: Rect, d: (i32, i32)) -> bool {
    let to = now.bounds();
    let seen = clip(area, Rect { x: to.x - d.0, y: to.y - d.1, ..to });
    let pad = (r.h / 2).max(6);
    let around = clip(Rect { x: r.x - pad, y: r.y - pad, w: r.w + 2 * pad, h: r.h + 2 * pad }, seen);
    let r = clip(r, seen);
    if r.w < 4 || r.h < 4 || px.len() < (area.w * area.h * 4) as usize {
        return false;
    }
    let then = |x: i32, y: i32| &px[(((y - area.y) * area.w + x - area.x) * 4) as usize..][..3];
    let cur = |x: i32, y: i32| &now.bgra[(((y + d.1 - to.y) * to.w + x + d.0 - to.x) * 4) as usize..][..3];
    let (mut all, mut changed) = (0, 0);
    for y in (around.y..around.y + around.h).step_by(2) {
        for x in (around.x..around.x + around.w).step_by(2) {
            if x < r.x - 2 || x >= r.x + r.w + 2 || y < r.y - 2 || y >= r.y + r.h + 2 {
                all += 1;
                changed += i32::from(then(x, y).iter().zip(cur(x, y)).any(|(a, b)| a.abs_diff(*b) > 24));
            }
        }
    }
    if changed * 20 <= all {
        return false;
    }
    let luma = |p: &[u8]| (i32::from(p[0]) * 29 + i32::from(p[1]) * 150 + i32::from(p[2]) * 77) >> 8;
    let points = (r.y..r.y + r.h).flat_map(|y| (r.x..r.x + r.w).map(move |x| (x, y)));
    let levels: Vec<(i32, i32)> = points.map(|(x, y)| (luma(then(x, y)), luma(cur(x, y)))).collect();
    let rank = |mut v: Vec<i32>, percent: usize| {
        let n = (v.len() - 1) * percent / 100;
        *v.select_nth_unstable(n).1
    };
    let before: Vec<i32> = levels.iter().map(|l| l.0).collect();
    let (low, ground, high) = (rank(before.clone(), 5), rank(before.clone(), 50), rank(before, 95));
    // 字は、地（中央値）から遠い側にある
    let (side, reach) = if high - ground >= ground - low { (1, high - ground) } else { (-1, ground - low) };
    let ink = |then: i32| (then - ground) * side >= (reach * 6 / 10).max(24);
    let rest: Vec<i32> = levels.iter().filter(|l| !ink(l.0)).map(|l| l.1).collect();
    let strokes = levels.len() - rest.len();
    if strokes < 24 || rest.is_empty() {
        return false;
    }
    let ground_now = rank(rest, 50);
    let kept = levels.iter().filter(|l| ink(l.0) && (l.1 - ground_now) * side * 2 >= (l.0 - ground) * side).count();
    kept * 10 >= strokes * 7
}

impl Reader {
    /// サブの言語（設定 `source_lang` の 2 つ目から）
    pub(super) fn subs(&self) -> Subs {
        self.sub.lang.map_or([None; 2], SourceLang::subs)
    }

    /// 文の言語（サブがあれば、文の字から選ぶ）
    pub(super) fn source_for(&self, text: &str) -> Source {
        crate::lang::of_mixed(text, self.source, self.subs())
    }

    /// メインの言語を読み終わった: 同じ絵を、サブの言語でも読む
    pub(super) fn want_subs(&mut self, area: Rect, frame: Rect, epoch: u64, masks: Vec<Rect>, sure: Vec<Rect>) {
        if self.sub.link.is_some() {
            self.sub.want = Some(Shot { area, frame, epoch, masks, sure, read: self.map.ocr_reads });
            if self.sub.used.as_ref().is_some_and(|s| s.epoch != self.motion_epoch) {
                self.follow_subs();
            }
        }
    }

    /// サブの読みの受け取りと、次の依頼（読み直しのたびに呼ぶ）
    pub(super) fn read_subs(&mut self, uia_blocks: &[UiaBlock], documents: &[Rect], covered: &[Rect]) {
        let lang = Some(crate::panel::options().source_lang).filter(|l| l.subs()[0].is_some());
        if lang != self.sub.lang {
            self.sub = lang.map(SubReads::start).unwrap_or_default();
            self.early |= lang.is_some();
        }
        self.sub.due(true);
        if let Some(done) = self.sub.done.take() {
            self.sub.ended = Some(Instant::now());
            if let Some(shot) = self.sub.busy.take() {
                self.use_subs(done, shot, uia_blocks, documents, covered);
            }
        }
        self.next_subs();
    }

    /// 休み終わっていれば、次の絵をサブの言語で読み始める
    fn next_subs(&mut self) {
        if self.sub.link.is_none() || self.sub.busy.is_some() || !self.sub.rested() {
            return;
        }
        // 画素は、メインが読み終えた絵。次の読みに渡したあとなら、その読みが終わるのを待つ（`want` は残す: 忘れると、
        // 訳を待たせている行が、サブの読みを待たずに頼まれる）
        let px = self.ocr_spare.len();
        let here = |s: &mut Shot| px > 0 && px == (s.area.w.max(0) * s.area.h.max(0) * 4) as usize;
        let Some(shot) = self.sub.want.take_if(here) else { return };
        // 前に読んだ絵と同じなら、読みも同じ
        if self.sub.used.as_ref().is_some_and(|u| u.area == shot.area && u.epoch == shot.epoch)
            && self.sub.px == self.ocr_spare
        {
            return;
        }
        let mut px = std::mem::take(&mut self.sub.spare);
        px.clear();
        px.extend_from_slice(&self.ocr_spare);
        if let Ok(mut size) = self.sub.size.lock() {
            *size = (shot.area.w as u32, shot.area.h as u32);
        }
        let sent = self.sub.link.as_ref().is_some_and(|(tx, _)| tx.send((px, shot.sure.clone())).is_ok());
        if sent {
            self.sub.busy = Some(shot);
        } else {
            self.sub.link = None; // サブの OCR が無い: メインだけで続ける
        }
    }

    fn use_subs(&mut self, done: Done, shot: Shot, uia_blocks: &[UiaBlock], documents: &[Rect], covered: &[Rect]) {
        let Done { px, found, ms } = done;
        if shot.frame != self.frame {
            self.sub.spare = px;
            return;
        }
        let rel = |r: Rect| relative(Rect { x: r.x + shot.area.x, y: r.y + shot.area.y, ..r }, shot.frame);
        let mut pieces = Vec::new();
        for (_, lines, words) in mixed::by_source(&found) {
            let shaped = shape_read(
                lines,
                words,
                None,
                false,
                &px,
                shot.area,
                shot.frame,
                self.kind,
                uia_blocks,
                documents,
                covered,
                &shot.masks,
            );
            pieces.extend(shaped.blocks.into_iter().map(|b| Piece {
                lines: b.lines.clone(),
                block: Some(b),
                moved: (0, 0),
            }));
        }
        // 訳さない所（日本語・数だけの行）も、メインの読み違いを捨てるために覚えておく
        for f in &found {
            let at = rel(f.area);
            if !pieces.iter().any(|p| p.lines.iter().any(|l| overlaps(*l, at))) {
                pieces.push(Piece { block: None, lines: vec![at], moved: (0, 0) });
            }
        }
        let count = |s: Option<Source>| found.iter().filter(|f| f.source == s).count();
        let detail = format!(
            "places={} japanese={} blocks={} ms={ms:.0}",
            found.len(),
            count(None),
            pieces.iter().filter(|p| p.block.is_some()).count()
        );
        if std::env::var_os("KASANE_DEBUG").is_some() {
            eprintln!("  （サブの言語の OCR: {detail}）");
        }
        self.record(Stage::Read, "subs", 0, "", Some(relative(shot.area, self.frame)), detail);
        // 読んでいる間に、訳が動いたか、メインが次の絵を読んだ: いまの絵と比べてから使う
        let stale = shot.epoch != self.motion_epoch || shot.read != self.map.ocr_reads;
        let known = self.sub_places();
        self.sub.pieces = pieces;
        self.sub.spare = std::mem::replace(&mut self.sub.px, px);
        for since in self.sub.held.values_mut() {
            since.take_if(|(_, read)| *read <= shot.read);
        }
        self.sub.used = Some(shot);
        if stale {
            self.follow_subs();
        }
        let places: Vec<Rect> = self.sub.lines().copied().collect();
        // 読み違いと分かった行は忘れる（次に出たときも、サブの読みを待つ）
        for b in self.map.ocr.iter().filter(|b| Self::over_subs(b, &places)) {
            self.sub.held.remove(&b.text);
        }
        // サブの文字を読み違えた行と一緒に段落になっていた、メインの言語の行を読み直す。サブの文字の所として読み捨てて
        // いた所が、そうではなかったときも
        let mixed_up = |b: &UiaBlock| b.lines.len() > 1 && b.lines.iter().any(|l| reads_over(*l, &places));
        let freed = |k: &Rect| !places.iter().any(|p| overlaps(*p, *k));
        self.early |= self.map.ocr.iter().any(mixed_up) || known.iter().any(freed);
    }

    /// サブの読みを、窓のいまの絵に合わせる
    fn follow_subs(&mut self) {
        match self.wgc.as_ref().and_then(|c| c.last()) {
            Some(now) => self.sub.follow(&self.map.placements, self.frame, self.motion_epoch, now),
            None => self.sub.pieces.clear(),
        }
    }

    /// メインの言語で絵 `px`（画面の `area` の所）を読み終えた: サブの読みを、その絵に合わせる
    pub(super) fn subs_in(&mut self, px: &mut Vec<u8>, area: Rect) {
        let bgra = std::mem::take(px);
        let (w, h, origin) = (area.w as u32, area.h as u32, (area.x, area.y));
        let now = Frame { w, h, bgra, origin, id: 0, time: 0, dirty: None };
        self.sub.follow(&self.map.placements, self.frame, self.motion_epoch, &now);
        *px = now.bgra;
    }

    /// いまの画面に当てはまる、サブの読みの行（窓の枠からの相対。無ければ空）
    pub(super) fn sub_places(&self) -> Vec<Rect> {
        let fits = self.sub.used.as_ref().is_some_and(|s| s.frame == self.frame && s.epoch == self.motion_epoch);
        if fits {
            self.sub.lines().copied().collect()
        } else {
            Vec::new()
        }
    }

    /// サブの読みの段落（`places` = `sub_places` が空でないときに使う）
    pub(super) fn sub_blocks(&self) -> impl Iterator<Item = &UiaBlock> {
        self.sub.pieces.iter().filter_map(|p| p.block.as_ref())
    }

    /// メインの読みの段落が、サブの言語か日本語の所を読み違えた物か
    pub(super) fn over_subs(b: &UiaBlock, places: &[Rect]) -> bool {
        b.lines.iter().any(|l| reads_over(*l, places))
    }

    /// サブの言語か日本語の所 `places` に、メインの読み違いの訳を出していたら片付ける（サブの読みは訳より遅く届くことが
    /// ある）。下の字は描いたときのままなので、残すと、正しい読みのほうを読みのゆれとして退け続ける（`keeps_shown`）。
    /// オーバーレイが終わっていれば false
    pub(super) fn clear_misreads(&mut self, places: &[Rect]) -> bool {
        if places.is_empty() {
            return true;
        }
        let misread = |s: &&Placement| {
            let at = s.block.bounds();
            let (dx, dy) = (s.rel.x - at.x, s.rel.y - at.y);
            s.block.ocr
                && s.block.lines.iter().any(|l| reads_over(Rect { x: l.x + dx, y: l.y + dy, ..*l }, places))
                && self.source_for(&s.text) == self.source
        };
        let wrong: Vec<(u64, String, Rect)> =
            self.map.placements.iter().filter(misread).map(|s| (s.id, s.text.clone(), s.rel)).collect();
        self.map.placements.retain(|s| !wrong.iter().any(|(id, ..)| *id == s.id));
        wrong.into_iter().all(|(id, text, rel)| {
            self.record(Stage::Fuse, "misread_gone", id, &text, Some(rel), String::new());
            self.feeder.send(Cmd::Remove { key: id })
        })
    }

    /// サブの文字の読み違いかもしれないので、サブの読みが届くまで訳を頼まないか
    pub(super) fn waits_for_subs(&mut self, text: &str) -> bool {
        if !self.sub.pending() || self.source_for(text) != self.source || !mixed::doubtful(text, self.source) {
            return false;
        }
        if self.sub.held.len() > 512 {
            self.sub.held.clear();
        }
        let read = self.map.ocr_reads;
        self.sub
            .held
            .entry(text.to_string())
            .or_insert_with(|| Some((Instant::now(), read)))
            .is_some_and(|(t, _)| t.elapsed() < WAIT)
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::placed;
    use super::*;
    use crate::ocr::Line;

    const HALF: &str = "Al 7Il4"; // 「시작」などを英語の OCR が読み違えた行（辞書の語が無い）

    fn at(y: i32) -> Rect {
        Rect { x: 10, y, w: 160, h: 20 }
    }

    fn block(text: &str, y: i32) -> UiaBlock {
        UiaBlock { lines: vec![at(y)], ocr: true, ..hint_block("line", text.into()) }
    }

    fn shot() -> Shot {
        let area = Rect { x: 0, y: 0, w: 200, h: 120 };
        Shot { area, frame: Rect::default(), epoch: 0, masks: Vec::new(), sure: Vec::new(), read: 1 }
    }

    /// サブの OCR が、`y` の行を韓国語と読んだ
    fn korean(y: i32) -> Done {
        let lines = vec![Line { text: "문이 잠겨 있다".into(), rect: at(y) }];
        let found = Found { source: Some(Source::Ko), words: vec![Vec::new()], lines, area: at(y) };
        Done { px: vec![0; 200 * 120 * 4], found: vec![found], ms: 0.0 }
    }

    /// 窓の無い読み手（英語 + 韓国語、翻訳は模擬、翻訳メモリは空）。サブの言語で 1 枚目を読んでいるところ
    fn reader() -> (Reader, Receiver<crate::overlay::Cmd>) {
        // UIA の係を同時にいくつも始めると、始められないことがある（試験は並んで走る）
        static ONE: Mutex<()> = Mutex::new(());
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let (feeder, sent) = Feeder::to_here();
        let tm = Arc::new(Mutex::new(Tm::in_memory()));
        let mut r =
            Reader::new(0, feeder, Translator::start("mock").unwrap(), tm, std::sync::mpsc::channel().0).unwrap();
        r.guard.answer_from_scan(Instant::now(), r.frame, 0, &[]);
        let lang = Some(SourceLang::Mixed(Source::En, [Some(Source::Ko), None]));
        let link = Some((std::sync::mpsc::channel().0, std::sync::mpsc::channel().1));
        r.sub = SubReads { lang, link, busy: Some(shot()), ..SubReads::default() };
        r.map.ocr_reads = 1;
        (r, sent)
    }

    fn asked(r: &Reader) -> Vec<&str> {
        let mut v: Vec<&str> = r.inflight.iter().flat_map(|f| f.ids.values()).map(|(_, t)| t.as_str()).collect();
        v.sort_unstable();
        v
    }

    #[test]
    fn a_doubtful_line_is_not_asked_when_another_reply_arrives_before_the_sub_reads_it() {
        let (mut r, _sent) = reader();
        r.map.fresh = vec![(1, block("The door is locked from the inside", 10)), (2, block(HALF, 40))];
        r.map.unit(1).calm = true;
        r.map.unit(2).calm = true;
        r.ask_waiting(&IdMap::new());
        assert_eq!(asked(&r), ["The door is locked from the inside"], "確かな英語の行だけを頼む");
        // サブの読みが済んで、サブの文字ではなかった
        (r.sub.busy, r.inflight) = (None, Vec::new());
        r.ask_waiting(&IdMap::new());
        assert!(asked(&r).contains(&HALF));
    }

    #[test]
    fn a_line_known_to_be_a_misread_waits_again_the_next_time_it_appears() {
        let (mut r, _sent) = reader();
        r.map.ocr = vec![block(HALF, 10), block("HP 50", 60)];
        assert!(r.waits_for_subs(HALF) && r.waits_for_subs("HP 50"));
        let read = r.sub.busy.take().unwrap();
        r.use_subs(korean(10), read, &[], &[], &[]);
        r.sub.busy = Some(shot()); // 次の絵を読んでいるところ
        assert!(!r.waits_for_subs("HP 50"), "メインの文字と分かった行は、もう待たない");
        assert!(r.waits_for_subs(HALF), "読み違いと分かった行は、次に出たときも待つ");
    }

    #[test]
    fn a_misread_translation_gives_way_when_the_sub_reads_that_place() {
        let (mut r, sent) = reader();
        for (id, text, y) in [(1, HALF, 10), (2, "The door is locked", 60), (3, "문이 잠겨 있다", 10)] {
            let base = placed(Vec::new(), Vec::new());
            r.map.placements.push(Placement { id, text: text.into(), rel: at(y), block: block(text, y), ..base });
        }
        assert!(r.clear_misreads(&[]));
        assert_eq!(r.map.placements.len(), 3, "サブの読みが無い");
        assert!(r.clear_misreads(&[at(10)]));
        assert_eq!(r.map.placements.iter().map(|s| s.id).collect::<Vec<_>>(), [2, 3]);
        assert!(matches!(sent.try_recv(), Ok(crate::overlay::Cmd::Remove { key: 1 })));
        assert!(sent.try_recv().is_err(), "ほかの訳には触らない");
    }

    #[test]
    fn the_picture_waits_for_its_pixels_while_the_main_reading_has_them() {
        let (mut r, _sent) = reader();
        (r.sub.want, r.sub.busy) = (r.sub.busy.take(), None);
        r.next_subs(); // 画素は、メインの次の読みに渡してある
        assert!(r.sub.pending(), "読むつもりの絵を忘れると、待っている行をそのまま頼む");
        r.ocr_spare = vec![0; 200 * 120 * 4];
        r.next_subs();
        assert!(r.sub.want.is_none(), "画素が戻ったら読み始める");
    }

    /// 200x120 の絵。`text` があれば、その行（`at`）に字の形の線を書く（番号ごとに違う形）。`ground` は地の明るさ
    fn picture(text: Option<(u32, i32)>, ground: fn(i32, i32) -> i32) -> Frame {
        let ink = |x: i32, y: i32| {
            text.is_some_and(|(seed, top)| {
                let (cx, cy) = (x - at(top).x, y - at(top).y);
                // 10 px に 1 字: 縦の線と横の線を、字ごとに違う所へ 1 本ずつ
                let n = (seed * 977 + (cx / 10) as u32 * 131).wrapping_mul(2_654_435_761) >> 20;
                let (v, h) = ((n % 4) as i32 * 2, 2 + (n / 4 % 7) as i32 * 2);
                (0..at(top).w).contains(&cx)
                    && (2..18).contains(&cy)
                    && ((v..v + 2).contains(&(cx % 10)) || (cx % 10 < 8 && (h..h + 2).contains(&cy)))
            })
        };
        let level = |x: i32, y: i32| if ink(x, y) { 235 } else { ground(x, y) as u8 };
        let bgra = (0..120).flat_map(|y| (0..200).flat_map(move |x| [x, y])).collect::<Vec<i32>>();
        let bgra = bgra.chunks(2).flat_map(|p| [level(p[0], p[1]), level(p[0], p[1]), level(p[0], p[1]), 255]).collect();
        Frame { w: 200, h: 120, bgra, origin: (0, 0), id: 1, time: 0, dirty: None }
    }

    /// 止まった地と、字の後ろの景色（2 枚目は動いたあと）
    const FLAT: fn(i32, i32) -> i32 = |_, _| 30;
    const SCENE: fn(i32, i32) -> i32 = |x, y| 50 + (x / 9 + y / 7) % 4 * 30;
    const SCENE_LATER: fn(i32, i32) -> i32 = |x, y| 50 + ((x + 14) / 9 + (y + 5) / 7) % 4 * 30;

    /// メインの OCR が絵 `seen` を読み終え、`y` の行を `text` と読んだ
    fn main_reads(r: &mut Reader, seen: &Frame, text: &str, y: i32) {
        let done = OcrDone {
            px: seen.bgra.clone(),
            lifted: Vec::new(),
            lines: Ok(vec![Line { text: text.into(), rect: at(y) }]),
            words: vec![vec![crate::ocr::Word { text: text.into(), rect: at(y), sure: true }]],
            k2: None,
            k2_loading: false,
            source: Source::En,
            ocr_ms: 1.0,
            total_ms: 1.0,
        };
        let (tx, rx) = (std::sync::mpsc::channel().0, std::sync::mpsc::channel().1);
        r.ocr = Some(OcrWorker { tx, rx, busy: false, done: Some(done) });
        let (now, Shot { area, frame, epoch, .. }) = (Instant::now(), shot());
        r.ocr_job = Some(OcrPending {
            input_masks: Vec::new(),
            frame_id: 1,
            thumb: Thumb::of(seen),
            area,
            frame,
            stable: true,
            early: false,
            stopped: false,
            started: now,
            seen: now,
            epoch,
        });
        r.read_ocr(&[], &[], &[], &[]);
    }

    /// `picture(Some((1, 10)), ground)` の行を、サブが韓国語と読み終えた読み手
    fn reader_with_korean(ground: fn(i32, i32) -> i32) -> (Reader, Receiver<crate::overlay::Cmd>) {
        let (mut r, sent) = reader();
        let read = r.sub.busy.take().unwrap();
        r.use_subs(Done { px: picture(Some((1, 10)), ground).bgra, ..korean(10) }, read, &[], &[], &[]);
        assert_eq!(r.sub_places(), [at(10)]);
        (r, sent)
    }

    #[test]
    fn letters_are_told_from_the_scenery_behind_them() {
        let area = Rect { x: 0, y: 0, w: 200, h: 120 };
        let there = |then: Frame, now: Frame, d| still_written(&then.bgra, area, &now, at(40), d);
        let then = || picture(Some((1, 40)), SCENE);
        assert!(there(then(), picture(Some((1, 40)), SCENE_LATER), (0, 0)), "字の後ろの景色だけが動いた");
        assert!(there(then(), picture(Some((1, 60)), SCENE_LATER), (0, 20)), "字も 20 px 動いた");
        assert!(!there(then(), picture(None, SCENE_LATER), (0, 0)), "景色の上の字が消えた");
        assert!(!there(then(), picture(Some((2, 40)), SCENE_LATER), (0, 0)), "景色の上で別の字に替わった");
        let flat = |n| picture(Some((n, 40)), FLAT);
        assert!(!there(flat(1), flat(2), (0, 0)), "止まった地の上で別の字に替わった");
    }

    #[test]
    fn the_next_screen_is_not_taken_for_the_subs_text() {
        let (mut r, _sent) = reader_with_korean(FLAT);
        main_reads(&mut r, &picture(Some((1, 10)), FLAT), "Al 7Il4 door", 10);
        assert!(r.map.ocr.is_empty(), "まだ同じ韓国語がある所は、メインの言語としては読まない");
        assert_eq!(r.sub_places(), [at(10)]);
        main_reads(&mut r, &picture(Some((2, 10)), FLAT), "Open the door", 10);
        let read: Vec<&str> = r.map.ocr.iter().map(|b| b.text.as_str()).collect();
        assert_eq!(read, ["Open the door"], "次の画面で、同じ所に出た英語");
        assert!(r.sub_places().is_empty() && r.sub_blocks().next().is_none(), "消えた韓国語は使わない");
    }

    #[test]
    fn the_subs_text_stays_known_while_the_scenery_behind_it_moves() {
        let (mut r, _sent) = reader_with_korean(SCENE);
        main_reads(&mut r, &picture(Some((1, 10)), SCENE_LATER), "Al 7Il4 door", 10);
        assert!(r.map.ocr.is_empty());
        assert_eq!(r.sub_places(), [at(10)]);
    }

    #[test]
    fn a_line_skipped_as_the_subs_text_is_read_again_once_the_sub_finds_none() {
        let (mut r, _sent) = reader_with_korean(FLAT);
        r.early = false;
        r.use_subs(Done { px: picture(Some((1, 10)), FLAT).bgra, ..korean(10) }, shot(), &[], &[], &[]);
        assert!(!r.early, "同じ所にサブの文字がある");
        r.use_subs(Done { found: Vec::new(), ..korean(10) }, shot(), &[], &[], &[]);
        assert!(r.early, "サブの文字として読み捨てていた行を、メインの言語で読み直す");
    }

    #[test]
    fn a_sub_reading_older_than_the_main_one_needs_the_current_picture() {
        let (mut r, _sent) = reader();
        let read = r.sub.busy.take().unwrap();
        r.map.ocr_reads = read.read + 1; // サブが読んでいる間に、メインは次の絵を読んだ
        r.use_subs(korean(10), read, &[], &[], &[]);
        assert!(r.sub_places().is_empty(), "いまの絵と比べられない（窓の取り込みが無い）なら使わない");
    }

    #[test]
    fn a_sub_without_its_ocr_is_opened_again_on_refresh() {
        let lang = Some(SourceLang::Mixed(Source::En, [Some(Source::Ko), None]));
        let mut subs = SubReads { lang, lacking: true, ..SubReads::default() };
        subs.refresh();
        assert_eq!(subs.lang, None, "次の読みで、開き直す");
        let mut subs = SubReads { lang, ..SubReads::default() };
        subs.refresh();
        assert_eq!(subs.lang, lang, "そろっていれば、今の読みを使い続ける");
    }

    #[test]
    fn a_main_line_read_over_a_sub_place_is_dropped() {
        let r = |x, y, w, h| Rect { x, y, w, h };
        let places = [r(100, 100, 200, 24)];
        assert!(reads_over(r(104, 98, 180, 26), &places), "同じ行の読み違い");
        assert!(!reads_over(r(100, 130, 200, 24), &places), "下の行");
        assert!(!reads_over(r(100, 100, 900, 24), &places), "行のほんの一部だけがサブの文字");
    }
}
