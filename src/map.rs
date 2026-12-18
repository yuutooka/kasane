//! 地図（M3・M5）: 読み取りの結果のうち、フレームをまたいで残す物の入れ物。
//!
//! - 入れ物（Container）: 窓そのもの（Root）と、見えている範囲ごとの入れ物（View: UIA の文書・ブラウザの表示域、
//!   OCR で読んだ窓の中身）。オーバーレイでは入れ物ごとに親の visual を作り、見えている範囲で切る
//! - 欠片（Piece）: この回に読んだブロック。番号は位置に依らない（動いても同じ番号）
//! - 訳す単位（Unit）: いまは欠片 1 つ = 単位 1 つ。諦めた・やり直しの回数・翻訳待ち・記録の済み
//! - 置いた物（Placement）: オーバーレイに出している訳（描く単位）
//!
//! 書くのは読み取りのスレッドだけ（鍵は要らない）。設計: docs/architecture-next.md §3・§4・§7 の M3。
use std::collections::{HashMap, HashSet};
use std::time::Instant;

use crate::geom::{clip, iou, relative, Rect};
use crate::paint::em_px;
use crate::uia::UiaBlock;

/// 欠片の番号。フレームをまたいで同じ物に同じ番号を付ける（今までの key_of は位置と文から作ったので、
/// 動くと変わり、諦めた・やり直しの回数・翻訳待ちがそのたびに消えていた）。
pub type PieceId = u64;

/// 入れ物の番号（0 = 窓そのもの）。
pub type ContainerId = u32;
pub const ROOT: ContainerId = 0;

/// 入れ物の種類。一覧（行の並び）・フロート（メニューなど）は後で足す。
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    /// 窓そのもの（見えている範囲を持たないブロック）
    Root,
    /// 見えている範囲（UIA の文書・ブラウザの表示域、OCR で読んだ窓の中身）。中身がこの中でスクロールする
    View,
}

pub struct Container {
    pub id: ContainerId,
    pub kind: Kind,
    /// 見えている外枠（窓の枠からの相対）
    pub clip: Rect,
    /// 中身の座標 → 窓の座標のずれ（入れ物ごとずらした量の積み上げ。architecture-next §2.1）
    #[allow(dead_code)] // 中身の座標で欠片を覚える（M6 の単位作り）ときに使う
    pub offset: (i32, i32),
}

/// 入れ物の増減（オーバーレイに伝える）。外枠は窓の枠からの相対。
#[derive(Debug, PartialEq)]
pub enum ContainerChange {
    Add(ContainerId, Rect),
    Clip(ContainerId, Rect),
    Remove(ContainerId),
}

/// 地図に残る、追い続ける物（この回に読んだブロック 1 つ）。
pub struct Piece {
    pub id: PieceId,
    pub container: ContainerId,
    /// 読んだブロック（画面の座標）
    pub block: UiaBlock,
    /// 文字の箱（窓の枠からの相対）
    pub rel: Rect,
    /// 何回続けて読めているか（学習の組の persist。1 = この回はじめて）
    pub age: u32,
}

/// 訳す単位の状態（いまは欠片 1 つ = 単位 1 つ。番号は欠片と同じ）。
#[derive(Default)]
pub struct Unit {
    /// 描けなかった（小さすぎる・「英語のまま」を選んでいて入らない）。消えるまで頼み直さない
    pub gave_up: bool,
    /// 低遅延の下訳（`DraftLane`）を描こうとした。下訳で諦めても、確定の訳が届けば描き直す
    pub drafted: bool,
    /// 文字の箱が取れなかった回数（取り込みが描き直しと重なることがあるので、何回かやり直す）
    pub retries: u8,
    /// 翻訳を待っている（待ちの線を出すため）
    pub waiting: Option<Waiting>,
    /// 判定の記録に「新しく読んだ」と残した（見えている間は同じ記録を繰り返さない）
    pub traced: bool,
    /// 最後に記録した「描かなかった理由」（読み直しのたびに同じ理由を繰り返し残さない）
    pub last_miss: Option<&'static str>,
    /// OCR の欠片: 何回の OCR で続けて読めたか（同じ文が同じ所に。2 回なら、地が動いていても字は止まっている）
    pub reads: u32,
    /// OCR の欠片: はじめて読んだとき、辺り（字が少しずつ出る先も含む）が止まっていた
    pub calm: bool,
    /// はじめて読んだ時刻（読んでから描くまでの遅れを数える）
    pub first_seen: Option<std::time::Instant>,
}

impl Unit {
    /// OCR で読んだ文が出きっている（字が少しずつ出ている途中の文を訳さない: architecture-next §17.1）。
    pub fn steady(&self) -> bool {
        self.calm || self.reads >= 2
    }
}

/// 翻訳を待っている単位。
pub struct Waiting {
    pub since: Instant,
    pub bar: Option<Mark>,
}

/// 待ち印は窓の直下に置く。寸法の比較は毎回、実際に描いた大きさを使う。
#[derive(Clone, Copy, Debug)]
pub struct Mark {
    pub key: u64,
    pub rel: Rect,
    pub container: ContainerId,
}

impl Mark {
    pub fn fits(&self, p: &Piece) -> bool {
        self.container == p.container && self.rel.w.abs_diff(p.rel.w) <= 2 && self.rel.h.abs_diff(p.rel.h) <= 2
    }

    pub fn follow(&mut self, p: &Piece) -> (i32, i32) {
        let delta = (p.rel.x - self.rel.x, p.rel.y - self.rel.y);
        self.rel.x = p.rel.x;
        self.rel.y = p.rel.y;
        delta
    }
}

/// オーバーレイに出している訳 1 つ（描く単位）。
pub struct Placement {
    /// An in-place edit awaiting an independent reading of the new pixels.
    pub edit: Option<PendingEdit>,
    /// オーバーレイでの番号
    pub id: u64,
    /// 描いた欠片（読み直して同じ物と分かったら、その欠片の番号に付け替える）
    pub piece: PieceId,
    /// 置いた入れ物（オーバーレイでは、その入れ物の visual の子。見えている範囲で切れる）
    pub container: ContainerId,
    pub role: &'static str,
    pub text: String,
    /// 元の文字の箱（窓の枠からの相対位置）
    pub rel: Rect,
    pub misses: u8,
    /// 続けて「読めなかったが、K2 がまだ字の行を見ていて、同じ所に別の文も読めなかった」回数（杭の段 2: 読み落としに
    /// 数えずに残した回数。`UNREAD_KEEP` まで）
    pub unread: u8,
    /// 描き直すときの材料
    pub block: UiaBlock,
    /// DPI scale used for this raster (not the reader's latest observation).
    pub raster_scale: f32,
    pub ja: String,
    /// 取り込んだ範囲（窓の枠からの相対位置）と、そのときの画素
    pub region: Rect,
    /// 実際に描いた和文の不透明部分（窓の枠からの相対位置）。配置探索では、透明な取り込み余白ではなくこれを避ける。
    pub footprint: Rect,
    pub sample: Vec<u8>,
    pub stakes: Option<crate::stake_keep::PaintedStakes>,
    pub ground_history: crate::look::temporal::History,
    /// 元の字の画素（`region` の大きさ、1 = 字）。字が変わったかはここだけで、地が変わったかはそれ以外で比べる。
    /// 空なら（吹き出し・字の画素が少なすぎる）文字の箱の中の全部の画素で比べる
    pub ink: Vec<u8>,
    /// Original ink colours from the last full paint; a ground refresh must not reset them.
    pub ink_light: InkLight,
    /// 地を作り直すのに要る物（形・元の字のマスク。§17.2。吹き出しには無い）
    pub recipe: Option<crate::look::ground::Recipe>,
    /// すぐの地にした訳を、じっくりの地にする時刻（すぐの地のあいだだけ）
    pub careful_at: Option<Instant>,
    /// 最後に描いた（地を作り直した）時刻。地だけが変わったときの作り直しの間をあける
    pub drawn_at: Instant,
    /// この時刻まで、背景が変わっていないか確かめる
    pub verify_until: Option<Instant>,
    /// 吹き出しで見せているもの（背景の確かめ直しはしない）
    pub note: bool,
    /// 下の画素が変わったので隠している（読み直して確かめたら戻すか描き直す）
    pub paused: bool,
    /// 動きの段が隠した時刻。少しの間は、次の絵でも動いた先を探し直す（描き直しの途中の絵が届いて、動いた文が
    /// 見えなかっただけのことがある）
    pub paused_at: Option<Instant>,
    /// 最後に読み直したとき、この文が読めた（同じ場所・同じ文）
    pub seen: bool,
    /// 最後に動かした時刻（動きの段・読み直しで別の場所に見つけた）。動いている間は OCR の読み落としを数えない
    pub moved_at: Option<Instant>,
    pub last_step: (i32, i32),
    /// Earliest capture in the current changed-ink / zero-displacement episode.
    pub zero_digit_frame: Option<u64>,
    /// 字が少しだけ変わって見えたが、隠さずに待っている（読み直しで同じ文と分かれば、その場で描き直す）
    pub held_at: Option<Instant>,
    /// 動いている訳で、近くに見つけたずれが杭の段 2 の確かめ（`same_after_shift`）だけ通らなかったので、隠さずに
    /// 次の絵を待ち始めた時（揺れる項目の端数の位置で、1〜4 フレーム通らないことがある）。ずらせた・字が同じに見えたら
    /// 外す。待ち始めから `GRACE_FOR` を過ぎてもまだ通らなければ、前どおり隠す
    pub shift_grace: Option<Instant>,
    /// 手前の物に字の一部が隠れているので、訳のその所を切り抜いている（窓の枠からの相対。pipeline/occlusion.rs）
    pub cut: Option<Rect>,
    /// 前の回に、手前の物に隠れていると見た所（先まで広げる前。物の動きを測る）
    pub cut_seen: Option<Rect>,
    /// 手前の物に隠れた形を最後に見た時刻（一部でも全部でも）。隠れている間は、読めなくても消さない（`COVER_KEEP` まで）
    pub occluded_at: Option<Instant>,
    /// 手前の物に字が全部隠れたので隠している（物がどいて同じ字が見えたら、読み直さずに戻す）
    pub covered: bool,
    /// 文字の箱の一部か全部が、見えている範囲の端の外にある（端から出ていく・出た）ので、自分の画素ではなく入れ物の
    /// ずれで運んでいる（その始まりの時刻。pipeline/edge.rs）。見えている所はオーバーレイが入れ物の外枠で切り、
    /// 全部出たら隠し、戻ってきたら出す。手前の物に隠れた（`cut`・`covered`）とは別の理由
    pub edge: Option<Instant>,
    /// 描いたときと形が違って見えた読み（1 回だけでは組み直さない。次の読みも同じ形なら組み直す: `confirm_retypeset`）
    pub resize_seen: Option<UiaBlock>,
    /// 描いた地（BGRA、premultiplied、`region` の大きさ）。地を作り直したら差し替える（開発用の書き出し:
    /// `kasane probe --ground` の erased.png）
    pub ground: Vec<u8>,
    /// これまでに動かした量の合計（`move_by`）。描き手が描き直している間に動いた分を、描き上がった絵に足す
    pub shift: (i32, i32),
}

pub struct PendingEdit {
    pub frame: u64,
    pub since: Instant,
    pub area: Rect,
    pub pixels: Vec<u8>,
    pub chroma: bool,
    pub verified: bool,
    pub retried: bool,
}

impl Placement {
    pub fn needs_retypeset(&self, next: &UiaBlock, scale: f32) -> bool {
        !self.note && ((self.raster_scale - scale).abs() > 0.001 || self.block.raster_changed(next))
    }

    /// 組み直すと決めてよいか（`needs_retypeset` のとき）。書体・色・行の数・DPI が変わった、UIA で読んだ字の形が
    /// 変わったなら、すぐ。OCR で読んだ字の箱が変わって見えただけなら、続けて 2 回、同じ形に見えたときだけ
    /// （OCR の箱は読むたびに数 px ゆれる。1 回の読みで組み直すと、同じ文の字の大きさが跳ねていた: 記録では、同じ文の
    /// 大きさの見立てが 1.5 倍以上ぶれた文が 3 割。docs/review-speed-quality-model-2026-11-12.md §3）。
    pub fn confirm_retypeset(&mut self, next: &UiaBlock, scale: f32) -> bool {
        let hard = (self.raster_scale - scale).abs() > 0.001 || self.block.raster_kind_changed(next) || !next.ocr;
        if hard || self.resize_seen.as_ref().is_some_and(|seen| !seen.raster_changed(next)) {
            self.resize_seen = None;
            return true;
        }
        self.resize_seen = Some(next.clone());
        false
    }

    /// 表示・監視・次の配置判定で使う位置を、同じ移動量で更新する。
    pub fn move_by(&mut self, dx: i32, dy: i32) {
        if (dx, dy) != (0, 0) {
            self.ground_history = Default::default();
        }
        self.region.x += dx;
        self.region.y += dy;
        self.footprint.x += dx;
        self.footprint.y += dy;
        self.rel.x += dx;
        self.rel.y += dy;
        self.block.move_lines(dx, dy);
        self.moved_at = Some(Instant::now());
        self.last_step = (dx, dy);
        self.shift_grace = None;
        self.zero_digit_frame = None;
        self.edit = None;
        self.shift = (self.shift.0 + dx, self.shift.1 + dy);
    }
}

#[derive(Default)]
pub struct InkLight(Vec<(usize, i16)>);

impl InkLight {
    fn value(p: &[u8]) -> i16 {
        ((29 * i32::from(p[0]) + 150 * i32::from(p[1]) + 77 * i32::from(p[2])) / 256) as i16
    }

    pub fn read(mask: &[u8], bgra: &[u8]) -> Self {
        let count = mask.iter().filter(|&&m| m != 0).count();
        if count < 8 || mask.len() != bgra.len() / 4 {
            return Self::default();
        }
        Self(
            mask.iter()
                .enumerate()
                .filter(|(_, m)| **m != 0)
                .step_by(count.div_ceil(48))
                .map(|(i, _)| (i, Self::value(&bgra[4 * i..4 * i + 3])))
                .collect(),
        )
    }

    pub fn changed(&self, region: Rect, pixels: &[u8], part: Rect) -> bool {
        if self.0.is_empty() || region.w <= 0 || part.w <= 0 {
            return false;
        }
        let mut brighter = 0;
        let mut darker = 0;
        for &(i, previous) in &self.0 {
            let x = region.x + (i % region.w as usize) as i32 - part.x;
            let y = region.y + (i / region.w as usize) as i32 - part.y;
            if !(0..part.w).contains(&x) || !(0..part.h).contains(&y) {
                continue;
            }
            let at = 4 * (y as usize * part.w as usize + x as usize);
            let delta = Self::value(&pixels[at..at + 3]) - previous;
            brighter += usize::from(delta >= 40);
            darker += usize::from(delta <= -40);
        }
        brighter.max(darker) * 4 >= self.0.len() * 3
    }
}

pub struct Map {
    /// 入れ物（先頭が窓そのもの）
    pub containers: Vec<Container>,
    /// この回に読めた欠片
    pub pieces: Vec<Piece>,
    /// 読めていて、まだ出していない欠片（訳が届いたら描く）
    pub fresh: Vec<(PieceId, UiaBlock)>,
    /// 欠片ごとの訳す単位の状態
    pub units: HashMap<PieceId, Unit>,
    /// オーバーレイに出している訳
    pub placements: Vec<Placement>,
    /// OCR で読んだブロック（窓の枠からの相対位置で覚える。窓が動いても読み直さない）
    pub ocr: Vec<UiaBlock>,
    /// OCR で読んだ回数（読み直すたびに 1 増える。欠片の `Unit::reads` を数える）
    pub ocr_reads: u64,
    /// 欠片の `reads` を最後に数えたときの `ocr_reads`
    counted: u64,
    /// 前の 2 回の OCR で読めた文（何回目の OCR か・文字の箱・文・続けて読めた回数）。読みのゆれ・読み落としで
    /// 欠片が新しくなっても、似た文が同じ所にあれば続きとして数える
    history: Vec<(u64, Rect, String, u32)>,
    next: PieceId,
    next_container: ContainerId,
}

impl Map {
    pub fn new() -> Self {
        Map {
            containers: vec![Container { id: ROOT, kind: Kind::Root, clip: Rect::default(), offset: (0, 0) }],
            pieces: Vec::new(),
            fresh: Vec::new(),
            units: HashMap::new(),
            placements: Vec::new(),
            ocr: Vec::new(),
            ocr_reads: 0,
            counted: 0,
            history: Vec::new(),
            next: 0,
            next_container: ROOT,
        }
    }

    /// 読み直しのたびに呼ぶ: まだ出きったと分からない OCR の欠片のうち、`calm`（読んでから辺りが変わっていない）
    /// の物は、読んだとき出きっていた（止まった窓は OCR で読み直さないので、ここで確かめる）。
    pub fn calm_ocr(&mut self, calm: impl Fn(&Piece) -> bool) {
        for p in self.pieces.iter().filter(|p| p.block.ocr) {
            let u = self.units.entry(p.id).or_default();
            if !u.calm && calm(p) {
                u.calm = true;
            }
        }
    }

    /// 動く背景でも、直前の OCR が同じ位置で同じ全文を返していれば表示できる。
    pub fn repeated_ocr(&self, text: &str, rel: Rect) -> bool {
        self.history.iter().any(|(read, at, previous, _)| {
            read + 1 == self.ocr_reads && previous == text && iou(*at, rel) >= 0.5
        })
    }

    /// OCR で読み直したあとの最初の `read` のあとに呼ぶ: OCR の欠片の、続けて読めた回数を 1 増やす。はじめて
    /// 読めた欠片は、前の 2 回に似た文（`similar`。伸びていない: 字が少しずつ出ているのではない）が同じ所に
    /// あれば、その続きとして数える。`calm` で辺りが止まっていたかも決める。読み直していなければ何もしない。
    pub fn count_reads(&mut self, similar: impl Fn(&str, &str) -> bool, calm: impl Fn(&Piece) -> bool) {
        if self.counted == self.ocr_reads {
            return;
        }
        let n = self.ocr_reads;
        self.counted = n;
        self.history.retain(|h| h.0 + 2 >= n);
        let mut now = Vec::new();
        // 前の読みより 1 字長いのは、OCR の揺れとして続きに数える。低遅延では数えない: 読む間が 0.1 秒ほどと短く、
        // 1 字ずつ打ち出される行は、読むたびに 1 字ずつ伸びる（伸びている途中を「2 回同じに読めた」と取り違えた）
        let grow = usize::from(!crate::lag::low_latency());
        for p in self.pieces.iter().filter(|p| p.block.ocr) {
            let u = self.units.entry(p.id).or_default();
            u.reads += 1;
            if u.reads == 1 {
                let len = p.block.text.chars().count();
                let before = self.history.iter().filter(|h| {
                    iou(h.1, p.rel) >= 0.5 && len <= h.2.chars().count() + grow && similar(&h.2, &p.block.text)
                });
                if let Some(r) = before.map(|h| h.3).max() {
                    u.reads = r + 1;
                }
                u.calm = calm(p);
            }
            now.push((n, p.rel, p.block.text.clone(), u.reads));
        }
        self.history.extend(now);
    }

    pub fn read(&mut self, blocks: Vec<UiaBlock>, frame: Rect, scale: f32) -> (Vec<u64>, Vec<ContainerChange>) {
        self.containers[0].clip = Rect { x: 0, y: 0, w: frame.w, h: frame.h };
        let mut changes = Vec::new();
        // Reserve every exact clip in this scan before matching last scan's resized views.
        let mut clips = Vec::new();
        for c in blocks.iter().filter_map(|b| b.clip).map(|c| relative(c, frame)) {
            if !clips.contains(&c) { clips.push(c); }
        }
        let boxes: Vec<ContainerId> = blocks.iter()
            .map(|b| self.container_for(b.clip.map(|c| relative(c, frame)), &clips, &mut changes)).collect();
        let prev = std::mem::take(&mut self.pieces);
        let rels: Vec<Rect> = blocks.iter().map(|b| relative(b.bounds(), frame)).collect();
        let tols: Vec<i32> = blocks.iter().map(|b| ((0.25 * em_px(b, scale)) as i32).max(3)).collect();
        let same = |p: &Piece, b: &UiaBlock| p.block.role == b.role && p.block.text == b.text;
        let mut taken = vec![false; prev.len()];
        let mut found: Vec<Option<usize>> = vec![None; blocks.len()];
        // ほぼ同じ場所を先に全部つなぐ（動いた物が、その場に残った別の同じ文の番号を取らないように）
        for (i, b) in blocks.iter().enumerate() {
            if let Some(j) =
                (0..prev.len()).find(|&j| !taken[j] && same(&prev[j], b) && near(prev[j].rel, rels[i], tols[i]))
            {
                taken[j] = true;
                found[i] = Some(j);
            }
        }
        for (i, b) in blocks.iter().enumerate() {
            if found[i].is_some() {
                continue;
            }
            let dist = |r: Rect| (r.x - rels[i].x).abs() + (r.y - rels[i].y).abs();
            if let Some(j) = (0..prev.len())
                .filter(|&j| !taken[j] && same(&prev[j], b) && same_size(prev[j].rel, rels[i], tols[i]))
                .min_by_key(|&j| dist(prev[j].rel))
            {
                taken[j] = true;
                found[i] = Some(j);
            }
        }
        let mut bars = Vec::new();
        let mut pieces = Vec::with_capacity(blocks.len());
        for (((block, rel), j), container) in blocks.into_iter().zip(rels).zip(found).zip(boxes) {
            let age = j.map_or(1, |j| prev[j].age + 1);
            let id = match j {
                Some(j) => prev[j].id,
                None => {
                    self.next += 1;
                    self.next
                }
            };
            pieces.push(Piece { id, container, block, rel, age });
        }
        let alive: HashSet<PieceId> = pieces.iter().map(|p| p.id).collect();
        self.units.retain(|id, u| {
            if !alive.contains(id) {
                bars.extend(u.waiting.as_ref().and_then(|w| w.bar).map(|m| m.key));
            }
            alive.contains(id)
        });
        self.pieces = pieces;
        // 欠片も置いた訳も無くなった入れ物を片付ける（OCR の位置が古くて読み直しを待っている間も、訳があれば残す）
        let used: HashSet<ContainerId> =
            self.pieces.iter().map(|p| p.container).chain(self.placements.iter().map(|p| p.container)).collect();
        self.containers.retain(|c| {
            let keep = c.id == ROOT || used.contains(&c.id);
            if !keep {
                changes.push(ContainerChange::Remove(c.id));
            }
            keep
        });
        (bars, changes)
    }

    /// 見えている範囲 `clip_rel`（窓の枠からの相対）の入れ物。同じ範囲（大きさが変わったものは、重なりの多いもの）が
    /// あればそれ、無ければ作る。範囲が無ければ窓そのもの。
    fn container_for(&mut self, clip_rel: Option<Rect>, current: &[Rect], changes: &mut Vec<ContainerChange>) -> ContainerId {
        let Some(c) = clip_rel.filter(|c| c.w > 0 && c.h > 0) else { return ROOT };
        let overlap = |a: Rect, b: Rect| {
            let i = clip(a, b);
            (i.w * i.h) as f32 / ((a.w * a.h).min(b.w * b.h).max(1)) as f32
        };
        if let Some(k) = self.containers.iter().position(|k| k.kind == Kind::View && k.clip == c) {
            return self.containers[k].id;
        }
        if let Some(k) = self.containers.iter().position(|k| k.kind == Kind::View && !current.contains(&k.clip) && overlap(k.clip, c) > 0.8) {
            // 窓の大きさが変わった・表示域が少し動いた: 同じ入れ物の外枠を直す
            self.containers[k].clip = c;
            changes.push(ContainerChange::Clip(self.containers[k].id, c));
            return self.containers[k].id;
        }
        self.next_container += 1;
        let id = self.next_container;
        self.containers.push(Container { id, kind: Kind::View, clip: c, offset: (0, 0) });
        changes.push(ContainerChange::Add(id, c));
        id
    }

    #[cfg(test)]
    pub fn container(&self, id: ContainerId) -> Option<&Container> {
        self.containers.iter().find(|c| c.id == id)
    }

    pub fn container_mut(&mut self, id: ContainerId) -> Option<&mut Container> {
        self.containers.iter_mut().find(|c| c.id == id)
    }

    /// 単位の状態（無ければ作る）。
    pub fn unit(&mut self, id: PieceId) -> &mut Unit {
        self.units.entry(id).or_default()
    }

    pub fn gave_up(&self, id: PieceId) -> bool {
        self.units.get(&id).is_some_and(|u| u.gave_up)
    }

    pub fn retries(&self, id: PieceId) -> u8 {
        self.units.get(&id).map_or(0, |u| u.retries)
    }
}

pub fn same_size(a: Rect, b: Rect, tol: i32) -> bool {
    (a.w - b.w).abs() <= tol && (a.h - b.h).abs() <= tol
}

pub fn near(a: Rect, b: Rect, tol: i32) -> bool {
    same_size(a, b, tol) && (a.x - b.x).abs() <= tol && (a.y - b.y).abs() <= tol
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block(text: &str, x: i32, y: i32) -> UiaBlock {
        UiaBlock {
            role: "label",
            text: text.into(),
            lines: vec![Rect { x, y, w: 80, h: 16 }],
            font: None,
            fg: None,
            bg: None,
            ocr: false,
            clip: None,
            guard: Vec::new(),
            words: Vec::new(),
            inline_color: None,
            hints: Vec::new(),
        }
    }

    const FRAME: Rect = Rect { x: 100, y: 100, w: 800, h: 600 };

    #[test]
    fn a_piece_keeps_its_number_when_it_moves() {
        let mut m = Map::new();
        m.read(vec![block("Save", 110, 120), block("Open", 110, 150)], FRAME, 1.0);
        let (save, open) = (m.pieces[0].id, m.pieces[1].id);
        m.unit(save).gave_up = true;
        // 少しずれた（1 px）・スクロールで 40 px 上へ動いた
        m.read(vec![block("Open", 110, 110), block("Save", 111, 120)], FRAME, 1.0);
        assert_eq!(m.pieces[0].id, open);
        assert_eq!(m.pieces[1].id, save);
        assert!(m.gave_up(save), "動いても諦めた印は残る");
        // 消えたら単位も片付く。また出てきたら新しい番号
        m.read(vec![block("Open", 110, 110)], FRAME, 1.0);
        assert!(!m.units.contains_key(&save));
        m.read(vec![block("Open", 110, 110), block("Save", 111, 120)], FRAME, 1.0);
        assert_ne!(m.pieces[1].id, save);
    }

    #[test]
    fn the_same_text_twice_keeps_both_numbers() {
        // 同じ「Save」が 2 つ。1 つが動いても、その場に残った方の番号を取らない
        let mut m = Map::new();
        m.read(vec![block("Save", 110, 120), block("Save", 110, 300)], FRAME, 1.0);
        let (a, b) = (m.pieces[0].id, m.pieces[1].id);
        m.read(vec![block("Save", 110, 200), block("Save", 110, 300)], FRAME, 1.0);
        assert_eq!(m.pieces[0].id, a);
        assert_eq!(m.pieces[1].id, b);
    }

    #[test]
    fn review_concurrent_nested_clips_keep_separate_ids_in_both_orders() {
        let outer = UiaBlock { clip: Some(FRAME), ocr: true, ..block("Title", 120, 120) };
        let inner = UiaBlock { clip: Some(Rect { x: 120, y: 180, w: 600, h: 300 }), ..block("Page", 150, 210) };
        for pair in [[outer.clone(), inner.clone()], [inner.clone(), outer.clone()]] {
            let mut m = Map::new();
            m.read(vec![pair[1].clone()], FRAME, 1.0);
            let original = m.pieces[0].container;
            m.read(pair.to_vec(), FRAME, 1.0);
            let ids = [m.pieces[0].container, m.pieces[1].container];
            assert_ne!(ids[0], ids[1]);
            assert_eq!(ids[1], original);
            m.read(vec![pair[1].clone(), pair[0].clone()], FRAME, 1.0);
            assert_eq!([m.pieces[0].container, m.pieces[1].container], [ids[1], ids[0]]);
        }
    }

    #[test]
    fn pieces_go_into_the_container_of_their_view() {
        let page = Rect { x: 100, y: 180, w: 800, h: 500 };
        let in_page = |text: &str, y: i32| UiaBlock { clip: Some(page), ..block(text, 110, y) };
        let mut m = Map::new();
        let (_, ch) = m.read(vec![block("File", 110, 120), in_page("Hello", 300), in_page("World", 340)], FRAME, 1.0);
        let view = m.pieces[1].container;
        assert_eq!(m.pieces[0].container, ROOT);
        assert_eq!(m.pieces[2].container, view);
        assert_eq!(ch, vec![ContainerChange::Add(view, relative(page, FRAME))]);
        // 同じ表示域なら同じ入れ物（増減なし）。表示域が少し大きくなったら、外枠を直す
        let (_, ch) = m.read(vec![in_page("Hello", 280)], FRAME, 1.0);
        assert!(ch.is_empty());
        let wider = Rect { w: 820, ..page };
        let (_, ch) = m.read(vec![UiaBlock { clip: Some(wider), ..block("Hello", 110, 280) }], FRAME, 1.0);
        assert_eq!(m.pieces[0].container, view);
        assert_eq!(ch, vec![ContainerChange::Clip(view, relative(wider, FRAME))]);
        // 欠片が無くなり、置いた訳も無ければ片付ける
        let (_, ch) = m.read(vec![block("File", 110, 120)], FRAME, 1.0);
        assert_eq!(ch, vec![ContainerChange::Remove(view)]);
        assert!(m.container(view).is_none());
    }

    #[test]
    fn ocr_text_is_steady_when_read_twice_or_read_while_calm() {
        let ocr = |text: &str| UiaBlock { ocr: true, ..block(text, 110, 120) };
        let same = |a: &str, b: &str| a == b;
        // 似ていると答える物（伸びた文は、似ていても続きにしない）
        let any = |_: &str, _: &str| true;
        let mut m = Map::new();
        // 字が少しずつ出ている対話: 読むたびに文が伸びるので、どれも 1 回しか読めない
        for text in ["You quicken", "You quicken your pace", "You quicken your pace and try"] {
            m.ocr_reads += 1;
            m.read(vec![ocr(text)], FRAME, 1.0);
            m.count_reads(any, |_| false);
            assert!(!m.units[&m.pieces[0].id].steady(), "{text}");
            assert!(!m.repeated_ocr(text, m.pieces[0].rel));
        }
        // 出きった文を 2 回読めた
        m.ocr_reads += 1;
        m.read(vec![ocr("You quicken your pace and try")], FRAME, 1.0);
        m.count_reads(same, |_| false);
        assert!(m.units[&m.pieces[0].id].steady());
        let rel = m.pieces[0].rel;
        assert!(m.repeated_ocr("You quicken your pace and try", rel));
        assert!(!m.repeated_ocr("You quicken your pace and try", Rect { y: rel.y + 50, ..rel }));
        // 読み直していない回（前の OCR の結果をまた使う）は数えない
        m.read(vec![ocr("Health-20")], FRAME, 1.0);
        m.count_reads(same, |_| false);
        assert!(!m.units.contains_key(&m.pieces[0].id) || m.units[&m.pieces[0].id].reads == 0);
        // 辺りが止まっているときに読めた文は、1 回で出きっている
        m.ocr_reads += 1;
        m.read(vec![ocr("Health-20")], FRAME, 1.0);
        m.count_reads(same, |_| true);
        assert!(m.units[&m.pieces[0].id].steady());
        // 読みのゆれ（Settinqs / Settings）と 1 回の読み落としをはさんでも、同じ所の似た文は続きとして数える
        let misread = |a: &str, b: &str| a.replace('q', "g") == b.replace('q', "g");
        for (text, steady) in [("Settinqs", false), ("", false), ("Settings", true)] {
            m.ocr_reads += 1;
            m.read(if text.is_empty() { vec![] } else { vec![ocr(text)] }, FRAME, 1.0);
            m.count_reads(misread, |_| false);
            if !text.is_empty() {
                assert_eq!(m.units[&m.pieces[0].id].steady(), steady, "{text}");
            }
        }
        // 読んでから辺りが止まっていると分かれば、あとから出きったとする
        m.ocr_reads += 1;
        m.read(vec![ocr("Inventory full")], FRAME, 1.0);
        m.count_reads(same, |_| false);
        assert!(!m.units[&m.pieces[0].id].steady());
        m.calm_ocr(|_| true);
        assert!(m.units[&m.pieces[0].id].steady());
    }

    #[test]
    fn only_lost_pieces_return_marks_and_resize_is_measured_from_the_art() {
        let mut m = Map::new();
        m.read(vec![block("Save", 110, 120), block("Open", 110, 150)], FRAME, 1.0);
        let (save, open) = (m.pieces[0].id, m.pieces[1].id);
        for (id, key) in [(save, 7), (open, 8)] {
            let p = m.pieces.iter().find(|p| p.id == id).unwrap();
            let bar = Some(Mark { key, rel: p.rel, container: p.container });
            m.unit(id).waiting = Some(Waiting { since: Instant::now(), bar });
        }
        let (bars, _) = m.read(vec![block("Save", 110, 220)], FRAME, 1.0);
        assert_eq!(bars, vec![8]);
        let mut mark = m.units[&save].waiting.as_ref().unwrap().bar.unwrap();
        let p = &mut m.pieces[0];
        p.rel.w += 2;
        assert!(mark.fits(p));
        assert_eq!(mark.follow(p), (0, 100));
        assert_eq!(mark.follow(p), (0, 0));
        p.rel.w += 1;
        assert!(!mark.fits(p));
        p.rel.w -= 3;
        p.container += 1;
        assert!(!mark.fits(p));
    }
}
