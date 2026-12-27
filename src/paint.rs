//! 描く係（docs/architecture-next.md §5.7、M2）: 訳す単位 1 つ（今はブロック）を、取り込んだ窓の絵の上に描く。
//!
//! - 読み取りの状態（出している訳・翻訳の待ち・諦めたブロック・試した回数）は持たない。要るものは `Input` で受け取り、
//!   描けなかったときは理由の符号と説明を付けて返す（記録・諦める・数え直すのは読み取りの係: pipeline.rs）
//! - 中身: 伸ばしてよい所を決める（`room`）→ 消す範囲と取り込む範囲を決める → 取り込む → 消して詰めて描く
//!   （look::render::Painter）。吹き出しの絵と置き場所（`note`）もここ
//! - あとで「割り付け」「背景を作る」「和文を描く」の 3 つに分ける（architecture-next §5.7）

use crate::geom::{clip, expand, relative, Rect};
use crate::look::ground::Recipe;
use crate::look::render::{self, Painted, Painter, Source};
use crate::look::typeset::Align;
use crate::panel::Options;
use crate::uia::UiaBlock;

/// 描けなかったときの扱い。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Miss {
    /// いまは描けない（隠れている・取り込めない・文字の箱がまだ取れない）: 次に読んだときにやり直す
    Later,
    /// その場に描けない（縮めても伸ばしても入らない・文字の箱が取れない）: 吹き出しで見せる
    NoFit,
    /// 描けない（小さすぎる・描画の失敗）: 消えるまで諦める
    Fail,
}

/// 描けなかった理由（判定の記録の符号・KASANE_DEBUG で出す説明・補足）。
#[derive(Debug)]
pub struct Missed {
    pub miss: Miss,
    /// 判定の記録の理由の符号（architecture-next §10 の place の段）
    pub code: &'static str,
    /// KASANE_DEBUG で出す説明（前と同じ文。前に出していなかった理由は空）
    pub say: &'static str,
    pub detail: String,
}

impl Missed {
    fn new(miss: Miss, code: &'static str, say: &'static str, detail: String) -> Self {
        Self { miss, code, say, detail }
    }
}

/// 描き上がった 1 ブロック。
pub struct Rendered {
    pub painted: Painted,
    /// 取り込んだ範囲（画面の座標）
    pub region: Rect,
    /// 透明な取り込み余白を除いた、実際に表示する和文の矩形（画面座標）。
    pub footprint: Rect,
    /// 取り込んだときの画素（あとで背景が変わったかを確かめる）
    pub pixels: Vec<u8>,
    /// 元の字の画素（取り込んだ範囲の大きさ、1 = 字。look::render::Painted::ink）
    pub ink: Vec<u8>,
    /// 地を作り直すのに要る物（形・元の字のマスク。architecture-next §17.2）
    pub recipe: Option<Recipe>,
    /// 文字の箱の外まで伸ばして描いた（ほかの訳より手前に置く）
    pub top: bool,
}

/// 描くのに要るもの（読み取りの係が渡す）。
pub struct Input<'a> {
    pub block: &'a UiaBlock,
    pub ja: &'a str,
    /// 窓の枠（画面の座標）
    pub frame: Rect,
    /// 画面の拡大率（150% なら 1.5）
    pub scale: f32,
    /// Web ページか（和文の書体の選び方が変わる）
    pub web: bool,
    /// いま見えている文字の矩形（訳すもの・訳さないもの。画面の座標）。消す範囲・伸ばす範囲を隣の文字にかけない
    pub obstacles: &'a [Rect],
    /// すでに表示している和文の実際の矩形（画面の座標）。Normal の候補はこれを避ける。
    pub occupied: &'a [Rect],
    /// 同じ訳を差し替える前の位置。Normal の候補を急に飛ばしすぎないために使う。
    pub previous: Option<Rect>,
    /// 仲間の見た目（字の大きさ em px・太さ。設計 review §8.3）。読み取りの係が、同じ一覧のほかの訳から決める
    pub family: Option<(f32, i32)>,
    pub options: &'a Options,
    /// これまでに、部品の中に文字の箱が見つからなかった回数
    pub tries: u8,
    /// 画面の矩形の画素（窓の取り込みから。取れなければ None）
    pub grab: &'a dyn Fn(Rect) -> Option<Vec<u8>>,
    /// その範囲が画面に見えているか（窓の取り込みが無く、画面から読むときだけ意味がある）
    pub visible: &'a dyn Fn(Rect) -> bool,
}

/// 吹き出し（文の右上の印と、マウスを乗せると出る和訳）の絵と置き場所（窓の枠からの相対）。
pub struct NotePlan {
    pub marker: Painted,
    pub x: i32,
    pub y: i32,
    pub chip: Painted,
    pub chip_x: i32,
    pub chip_y: i32,
    /// マウスを乗せると吹き出しが出る範囲
    pub hover: Rect,
    /// 文の位置
    pub rel: Rect,
}

pub struct Paint {
    painter: Painter,
}

fn intersects(a: Rect, b: Rect) -> bool {
    let c = clip(a, b);
    c.w > 0 && c.h > 0
}

fn same_source(line: &Rect, other: &Rect) -> bool {
    let c = clip(*line, *other);
    c.w > 0 && c.h > 0 && c.w * c.h * 2 >= (line.w * line.h).min(other.w * other.h)
}

fn cover(a: Rect, b: Rect) -> Rect {
    let x0 = a.x.min(b.x);
    let y0 = a.y.min(b.y);
    let x1 = (a.x + a.w).max(b.x + b.w);
    let y1 = (a.y + a.h).max(b.y + b.h);
    Rect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 }
}

/// 透明な余白を除いた、和文の画素範囲（左上を含み右下を含まない）。
fn alpha_bounds(pixels: &[u8], w: usize, h: usize) -> Option<(usize, usize, usize, usize)> {
    let mut x0 = w;
    let mut y0 = h;
    let mut x1 = 0;
    let mut y1 = 0;
    for y in 0..h {
        for x in 0..w {
            if pixels[(y * w + x) * 4 + 3] < 48 {
                continue;
            }
            x0 = x0.min(x);
            y0 = y0.min(y);
            x1 = x1.max(x + 1);
            y1 = y1.max(y + 1);
        }
    }
    (x0 < x1 && y0 < y1).then_some((x0, y0, x1, y1))
}

impl Paint {
    pub fn new() -> Result<Self, String> {
        Ok(Self { painter: Painter::new().map_err(|e| format!("描画の準備ができません: {e}"))? })
    }

    /// 待ちの線など、形の決まった小さな絵を描くとき用。
    pub fn painter(&self) -> &Painter {
        &self.painter
    }

    /// 1 ブロックを描く（取り込み → 消す → 詰める → 描く）。Normal は完成済みの絵を動かさず、
    /// 描画前に原位置と空き領域の候補を決め、それぞれに対応する取り込み範囲で描く。
    pub fn block(&self, i: &Input) -> Result<Rendered, Missed> {
        if i.options.tilted_text
            && i.block.hints.iter().flatten().filter_map(|h| h.geometry).any(|g| g.quad.angle().abs() >= 6.0)
        {
            return self.tilted(i);
        }
        let conflict = |r: Rect| {
            i.occupied.iter().any(|other| intersects(r, *other))
                || i.obstacles
                    .iter()
                    .any(|other| !i.block.lines.iter().any(|line| same_source(line, other)) && intersects(r, *other))
        };
        let no_fit = |r: Rect| {
            let other = i.occupied.iter().find(|other| intersects(r, **other)).or_else(|| {
                i.obstacles
                    .iter()
                    .find(|other| !i.block.lines.iter().any(|line| same_source(line, other)) && intersects(r, **other))
            });
            let detail = other.map_or_else(String::new, |other| {
                format!(
                    "text=[{},{},{},{}] other=[{},{},{},{}]",
                    r.x, r.y, r.w, r.h, other.x, other.y, other.w, other.h
                )
            });
            Missed::new(Miss::NoFit, "translation_overlap", "ほかの文字と重なるため、その場には描かない", detail)
        };
        // 置き場所をいくつ試しても、消す処理と書式の見立ては 1 度で済ませる（訳の置き場所では変わらない）
        let studies = render::Studies::new(i.options.tight_erase && i.block.ocr);
        if i.options.fit.fallback != crate::panel::Fallback::Normal {
            let r = self.block_at(i, None, i.options.fit.fallback == crate::panel::Fallback::Here, &studies)?;
            return if i.options.fit.fallback == crate::panel::Fallback::Here || !conflict(r.footprint) {
                Ok(r)
            } else {
                Err(no_fit(r.footprint))
            };
        }

        // 収まる元位置は一度だけ描く。候補ごとの背景解析・D2D 描画を毎回走らせない。
        match self.block_at(i, None, false, &studies) {
            Ok(r) if !conflict(r.footprint) => return Ok(r),
            Err(e) if e.miss != Miss::NoFit => return Err(e),
            _ => {}
        }
        let candidates = normal_candidates(i);
        let mut unavailable = None;
        // 距離と前回位置で安い順に試し、最初に収まった所を使う。
        for &layout in &candidates {
            match self.block_at(i, Some(layout), false, &studies) {
                Ok(r) if !conflict(r.footprint) => return Ok(r),
                Err(e) if e.miss == Miss::Later => unavailable = Some(e),
                _ => {}
            }
        }
        // 空き候補を先に縮めて試す。強制組版でも、候補の外や他の文字との重なりは許さない。
        for &layout in &candidates {
            match self.block_at(i, Some(layout), true, &studies) {
                Ok(r) if !conflict(r.footprint) => return Ok(r),
                Err(e) if e.miss == Miss::Later => unavailable = Some(e),
                _ => {}
            }
        }
        // 候補の一部を取り込めなかった場合は、空きがないとはまだ言えない。
        // 他の窓に隠れた候補が見えるまで待ち、元位置へ重ねて描く最後の手は使わない。
        if let Some(e) = unavailable {
            return Err(e);
        }
        // 画面全体に空きがない場合にも訳を消さない、という Normal の最後の手。
        // Here と同じく元位置に出すが、候補探索を尽くした場合だけ。制限は fit の記録に残す。
        let mut r = self.block_at(i, None, true, &studies)?;
        r.painted.fit.push_str(" normal_crowded");
        Ok(r)
    }

    fn block_at(
        &self,
        i: &Input,
        target: Option<Rect>,
        force: bool,
        studies: &render::Studies,
    ) -> Result<Rendered, Missed> {
        let (spill, right) =
            if target.is_some() { (0, 0) } else { room(i.block, i.frame, i.scale, i.obstacles, i.options) };
        let left = if target.is_some() { 0 } else { room_left(i.block, i.frame, i.scale, i.obstacles, i.options) };
        if std::env::var_os("KASANE_DEBUG").is_some() && target.is_none() {
            let b = i.block.bounds();
            let near: Vec<_> = i.obstacles.iter().filter(|o| o.y < b.y + b.h && b.y < o.y + o.h).map(|o| (o.x, o.y, o.w, o.h)).collect();
            eprintln!("    （余地: 左 {left} 右 {right} 下 {spill}、箱 {:?}、clip {:?}、同じ高さの物 {near:?}）", (b.x, b.y, b.w, b.h), i.block.clip.map(|c| (c.x, c.y, c.w, c.h)));
        }
        let b = i.block;
        let (frame, scale) = (i.frame, i.scale);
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
            // K2 の四辺形（字の上端〜下端）の上下まで広げる（左右は変えない: 左のアイコンを消さないため）
            for h in b.hints.iter().flatten() {
                bounds = taller(bounds, h.bounds);
            }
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
            let a = relative(area, frame);
            let detail = format!("view=[{},{},{},{}]", a.x, a.y, a.w, a.h);
            return Err(Missed::new(Miss::Later, "cut_by_view", "表示域の端で切れている", detail));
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
        for o in i.obstacles {
            if o.x >= own.x + own.w || own.x >= o.x + o.w {
                continue; // 横に重ならない
            }
            if o.y + o.h <= own.y {
                up = up.min(((own.y - (o.y + o.h)) / 2).max(1));
            } else if o.y >= own.y + own.h {
                down = down.min(((o.y - (own.y + own.h)) / 2).max(1));
            }
        }
        // 背景と書式を推し量る範囲は、伸ばしてよい所を足す前のもの（文字の箱 + 余白）。取り込むのは、伸ばして
        // よい所まで含めた広い範囲
        let (standard, mut region) = if face {
            let r = expand(own, -((2.0 * scale).round() as i32));
            (clip(r, area), clip(Rect { w: r.w + right, h: r.h + spill, ..r }, area))
        } else {
            let r = Rect { x: own.x - pad, y: own.y - up, w: own.w + 2 * pad, h: own.h + up + down };
            let wide_down = if spill > 0 { pad + spill } else { down };
            // 左は、枠を見つけて中央揃えか確かめ、訳を枠の中へずらして収めるための分（room_left）
            let wide = Rect { x: r.x - left, w: r.w + right + left, h: own.h + up + wide_down, ..r };
            (clip(r, area), clip(wide, area))
        };
        if let Some(target) = target {
            // 原文を消す分析範囲と、訳を置く候補を同じ一枚の取り込みに含める。
            // 後から DirectComposition の座標だけをずらさないため、ground・recipe・監視用 sample もこの座標系になる。
            region = clip(cover(region, target), area);
        }
        if region.w < 8 || region.h < 8 || own.w < 4 {
            let detail = format!("region={}x{} own_w={}", region.w, region.h, own.w);
            return Err(Missed::new(Miss::Fail, "too_small", "小さすぎる", detail));
        }
        if !(i.visible)(region) {
            // 画面から読むときは、ほかの窓に隠れていると読めない: 見えてから描く
            return Err(Missed::new(Miss::Later, "hidden", "隠れている", String::new()));
        }
        let Some(pixels) = (i.grab)(region) else {
            return Err(Missed::new(Miss::Later, "no_pixels", "", String::new()));
        };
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
        let (mut inner, mut layout) = if is_doc {
            (rel(bounds), rel(text_box))
        } else {
            let o = rel(own);
            let margin = if face { 0 } else { o.0.min(o.1).min(w - o.2).min(h - o.3).max(1) };
            // 移設候補まで含む大きな取り込みから、別のラベルを「元の字」と誤認しない。
            let source_pixels;
            let source_ink = if target.is_some() {
                let (x0, y0, x1, y1) = rel(standard);
                source_pixels = (y0..y1)
                    .flat_map(|y| pixels[(y * w + x0) * 4..(y * w + x1) * 4].iter().copied())
                    .collect::<Vec<_>>();
                render::ink_box(&source_pixels, x1 - x0, y1 - y0, margin, 3)
                    .map(|(a, b, c, d)| (a + x0, b + y0, c + x0, d + y0))
            } else {
                render::ink_box(&pixels, w, h, margin, 3)
            };
            let ink = match source_ink {
                Some(ink) => ink,
                // Normal の最後の手は訳を消さない。文字の外接箱だけが取れない部品でも、候補領域を
                // 取り込んだ状態で部品の文字箱を使い、原文の位置に訳を出す。
                None if force => o,
                None => {
                    let n = i.tries + 1;
                    let miss = if n >= 3 { Miss::NoFit } else { Miss::Later };
                    return Err(Missed::new(
                        miss,
                        "no_ink_box",
                        "部品の中に文字の箱が見つからない",
                        format!("tries={n}"),
                    ));
                }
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
        let source_height = layout.3 - layout.1;
        // はみ出してよい分だけ、和文を置く箱を下に伸ばす（取り込んだ範囲まで）
        let spill_px = if spill > 0 { (spill as usize).min(h.saturating_sub(layout.3)) } else { 0 };
        layout.3 += spill_px;
        let right_px = if right > 0 { (right as usize).min(w.saturating_sub(layout.2)) } else { 0 };
        layout.2 += right_px;
        let left_px = if left > 0 && !face { (left as usize).min(layout.0) } else { 0 };
        layout.0 -= left_px;
        if let Some(target) = target {
            layout = rel(expand(target, -4));
        }
        // 訳を横へ広げるのは、先に置いた訳の手前まで（掛かると、その場に置けず離れた所へ移る）。枠を探すために見る広さは
        // 詰めない（枠が見えなくなり、中央揃えとわからなくなる）
        let mut between = (0, w);
        if target.is_none() {
            let gap = (0.5 * em) as i32;
            for o in i.occupied.iter().filter(|o| o.y < text_box.y + text_box.h && text_box.y < o.y + o.h) {
                if o.x + o.w <= text_box.x {
                    between.0 = between.0.max((o.x + o.w + gap - region.x).max(0) as usize);
                } else if o.x >= text_box.x + text_box.w {
                    between.1 = between.1.min((o.x - gap - region.x).max(0) as usize);
                }
            }
        }
        // 文字の行の箱（消す処理は、これに触れる文字の塊だけを消す）。文書の段落と OCR は行の矩形（OCR は消す
        // 範囲と同じく上下に広げる）、部品は画素から決めた文字の箱
        let boxes: Vec<_> = if is_doc {
            b.lines
                .iter()
                .enumerate()
                .map(|(k, l)| {
                    let (up, down) =
                        if b.ocr { ((0.08 * l.h as f32) as i32, (0.3 * l.h as f32) as i32) } else { (0, 0) };
                    let r = Rect { y: l.y - up, h: l.h + up + down, ..*l };
                    rel(match b.hints.get(k) {
                        Some(Some(h)) => taller(r, h.bounds),
                        _ => r,
                    })
                })
                .collect()
        } else {
            vec![inner]
        };
        // OCR が行の終わりの語・句読点を読み落とすと、その字は行の箱の外に残る（「…in the Keep slot.」の「slot.」）。
        // 行の箱の右に、語の間くらいの隙間（0.6 em）で字の画素が続いていれば、そこまで消す箱を広げる（背景を推し量る
        // 範囲の中で、隣の文字の箱の手前まで。和文を置く所は変えない）
        // 絵を行末の続きと取り違えて塗りつぶさないよう、試験設定では延長しない。
        let boxes: Vec<_> = if b.ocr && !i.options.tight_erase {
            let analysis_right = rel(standard).2;
            boxes
                .into_iter()
                .map(|bx| {
                    let limit = i
                        .obstacles
                        .iter()
                        .filter(|o| !b.lines.contains(o))
                        .map(|o| rel(*o))
                        .filter(|o| o.1 < bx.3 && bx.1 < o.3 && o.0 >= bx.2)
                        .map(|o| o.0.saturating_sub(2))
                        .fold(analysis_right, usize::min);
                    extend_right(&pixels, w, bx, (0.6 * em) as usize, limit)
                })
                .collect()
        } else {
            boxes
        };
        if b.ocr {
            inner.2 = boxes.iter().map(|b| b.2).fold(inner.2, usize::max);
        }
        // ほかの行の文字の箱（自分の行と半分以上重なる物は除く: 訳さない所として読んだ自分の矩形など）
        let half_inside = |o: &Rect, l: &Rect| {
            let c = clip(*o, *l);
            c.w > 0 && c.h > 0 && c.w * c.h * 2 >= (o.w * o.h).min(l.w * l.h)
        };
        let keep_out: Vec<_> = i
            .obstacles
            .iter()
            .filter(|o| !b.lines.iter().any(|l| half_inside(o, l)))
            .filter(|o| clip(**o, region).w > 0 && clip(**o, region).h > 0)
            .map(|o| rel(*o))
            .collect();
        let src = Source {
            pixels: &pixels,
            w,
            h,
            inner,
            boxes: &boxes,
            analysis: rel(standard),
            layout,
            source_height,
            // 英字と見かけの高さを近づけるのは英字の文だけ（ハングル・漢字は、もとから和文と同じ高さで見立てる）
            match_original_size: i.options.match_original_size && !crate::lang::mostly_wide(&b.text),
            ink_em: crate::lang::ink_em(&b.text),
            lines: if is_doc { b.lines.len().max(1) } else { 1 },
            font: b.font.as_ref(),
            fg: b.fg,
            align: match b.role {
                "button" | "tab" => Align::Center,
                _ => align_of(b, i.obstacles),
            },
            // 2 行以上の本文は、和文の本文のように行いっぱいに詰める（文の切れ目で改行しない）。OCR で読んだ短い 2 行
            // （一覧の項目・見出し・ボタンが幅で折れた物）は本文ではない: 文節で折り、1 行に収まれば縦の真ん中に置く
            // （前は「復元され/たメッセージ」と字の途中で折り、1 行の訳を上の行に寄せていた）
            paragraph: if b.ocr { running_text(b) } else { b.lines.len() >= 2 && is_doc && b.role == "text" },
            ocr: b.ocr,
            outline: i.options.outline,
            grow_right: single && target.is_none(),
            size: i.options.scale,
            shrink: Some(i.options.fit).filter(|f| f.shrink).map(|f| f.min_scale),
            spill: spill_px,
            spill_right: right_px,
            spill_left: left_px,
            weights: i.options.fit.weights(),
            align_known: b.lines.len() >= 2 || matches!(b.role, "button" | "tab") || left_siblings(b, i.obstacles),
            scale,
            web: i.web,
            keep_out: &keep_out,
            between,
            shape: i.options.shape,
            seed: crate::trace::fingerprint(&b.text),
            force,
            placed: target.is_some(),
            family: i.family,
        };
        // 描画の不具合で読み取りのスレッドごと止まらないように、この 1 ブロックだけ諦める
        let painted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let accent = b
                .inline_color
                .filter(|_| crate::inline_color::enabled_for(i.options.inline_color))
                .and_then(|c| c.translation(&b.text, b.role, i.ja));
            self.painter.paint_with_color(&src, i.ja, accent, studies)
        }))
            .unwrap_or_else(|_| {
                Err(windows::core::Error::new(windows::core::HRESULT(0x8000FFFFu32 as i32), "描画の途中で落ちた"))
            });
        match painted {
            Ok(Some(mut painted)) => {
                let footprint = alpha_bounds(&painted.pixels, painted.w as usize, painted.h as usize)
                    .map(|text| Rect {
                        x: region.x + text.0 as i32,
                        y: region.y + text.1 as i32,
                        w: (text.2 - text.0) as i32,
                        h: (text.3 - text.1) as i32,
                    })
                    .unwrap_or(region);
                if target.is_some_and(|target| {
                    let visible = clip(footprint, target);
                    visible != footprint
                }) {
                    return Err(Missed::new(Miss::NoFit, "candidate_overflow", "候補の外へはみ出した", String::new()));
                }
                let top = painted.spilled;
                let ink = std::mem::take(&mut painted.ink);
                let recipe = painted.recipe.take();
                Ok(Rendered { painted, region, footprint, pixels, ink, recipe, top })
            }
            Ok(None) => {
                let detail = format!("room_right={right_px} room_down={spill_px} ja_chars={}", i.ja.chars().count());
                Err(Missed::new(Miss::NoFit, "no_fit", "縮めても・伸ばしても入らない（吹き出しか英語のまま）", detail))
            }
            Err(e) => Err(Missed::new(Miss::Fail, "paint_error", "", e.to_string())),
        }
    }

    /// Development opt-in: one rotated OCR line on a background whose local plane is reliable.
    fn tilted(&self, i: &Input) -> Result<Rendered, Missed> {
        use crate::look::{oriented, style, typeset};
        use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
        let miss = |code| Missed::new(Miss::Later, code, "傾斜行を安全に描けない", String::new());
        use crate::look::ground::Shape;
        if !i.block.ocr || i.block.lines.len() != 1 || !matches!(i.options.shape, Shape::Soft | Shape::Rect) {
            return Err(miss("tilt_scope"));
        }
        let geometry =
            i.block.hints.first().and_then(|h| *h).and_then(|h| h.geometry).ok_or_else(|| miss("tilt_geometry"))?;
        if !(6.0..=30.0).contains(&geometry.quad.angle().abs()) {
            return Err(miss("tilt_angle"));
        }
        let basis = geometry.plane().ok_or_else(|| miss("tilt_geometry"))?;
        let source = i.block.lines[0];
        let covered = clip(source, geometry.quad.bounds());
        if source.w <= 0
            || source.h <= 0
            || covered.w as i64 * covered.h as i64 * 10 < source.w as i64 * source.h as i64 * 9
        {
            return Err(miss("tilt_association"));
        }
        let size = geometry.size().ok_or_else(|| miss("tilt_geometry"))?;
        let approximate_em = (size[1] * 0.9).clamp(6.0, 128.0);
        let region = expand(geometry.quad.bounds(), (approximate_em * 2.0).ceil() as i32);
        let view = i.block.clip.map_or(i.frame, |v| clip(v, i.frame));
        if clip(region, view) != region || region.w as i64 * region.h as i64 > 1_048_576 {
            return Err(miss("tilt_clip"));
        }
        if !(i.visible)(region) {
            return Err(miss("hidden"));
        }
        let pixels = (i.grab)(region).ok_or_else(|| miss("no_pixels"))?;
        let line = geometry.translated(-(region.x as f32), -(region.y as f32));
        let forbidden = i
            .obstacles
            .iter()
            .filter(|o| **o != i.block.lines[0])
            .chain(i.occupied.iter())
            .map(|&r| relative(r, region))
            .collect();
        let spec = oriented::Spec { line, forbidden, em: approximate_em };
        let (w, h) = (region.w as usize, region.h as usize);
        let a = oriented::analyze(&pixels, w, h, &spec).ok_or_else(|| miss("tilt_background"))?;
        let (ink, _, sigma, _) = crate::look::erase::residual_mask(&a.local, a.inner);
        let st = style::estimate(&a.local, &ink, a.inner, |x, y| {
            [0, 1, 2].map(|k| a.plane[k][0] + a.plane[k][1] * x as f32 + a.plane[k][2] * y as f32)
        });
        let em = i
            .block
            .font
            .as_ref()
            .filter(|f| f.size_pt > 0.0)
            .map(|f| f.size_pt * i.scale * 96.0 / 72.0)
            .unwrap_or(st.em.clamp(0.5 * size[1], 1.6 * size[1]));
        let latin = i.block.font.as_ref().map(|f| f.family.clone()).unwrap_or_else(|| "Segoe UI".into());
        let mut text_style = typeset::Style {
            ja: typeset::map_family(&latin, i.web).into(),
            latin,
            weight: i.block.font.as_ref().map_or(400, |f| f.weight),
            italic: st.italic,
            em: em * i.options.scale * if i.options.match_original_size { 0.72 } else { 1.0 },
            align: Align::Left,
            pitch: None,
            ja_scale: 1.0,
            fill: false,
        };
        let color = |c: [f32; 3]| D2D1_COLOR_F { r: c[2] / 255.0, g: c[1] / 255.0, b: c[0] / 255.0, a: 1.0 };
        let room = [size[0], size[1] + 0.6 * em];
        let original_em = text_style.em;
        let minimum = crate::look::render::fit_floor(
            em, original_em, i.options.fit.shrink.then_some(i.options.fit.min_scale),
        );
        let (cx, cy) = ((a.inner.0 + a.inner.2) as f32 / 2.0, (a.inner.1 + a.inner.3) as f32 / 2.0);
        let bg = [0, 1, 2].map(|k| a.plane[k][0] + a.plane[k][1] * cx + a.plane[k][2] * cy);
        let mut drawn = None;
        for step in 0..=10 {
            text_style.em = original_em * (1.0 - (1.0 - minimum) * step as f32 / 10.0);
            let outline = crate::look::outline::plan(i.options.outline, st.fg, st.outline, bg, sigma, text_style.em)
                .map(|(c, w)| (color(c), w));
            drawn = self
                .painter
                .text_on_plane(
                    i.ja,
                    &text_style,
                    room,
                    basis,
                    color(st.fg),
                    outline,
                )
                .map_err(|_| miss("paint_error"))?;
            if drawn.is_some() {
                break;
            }
        }
        let (glyphs, gr) =
            drawn.ok_or_else(|| Missed::new(Miss::NoFit, "tilt_no_fit", "傾斜行に訳が入らない", String::new()))?;
        if clip(gr, region) != gr {
            return Err(miss("tilt_overhang"));
        }
        let mut painted = crate::look::render::Painted {
            w: w as u32,
            h: h as u32,
            pixels: vec![0; w * h * 4],
            ground: Vec::new(),
            recipe: None,
            spilled: false,
            look: None,
            fit: format!("tilt source_em={em:.2} {}", glyphs.fit),
            ink: a
                .mask
                .iter()
                .enumerate()
                .map(|(n, &m)| {
                    let difference =
                        (0..3).map(|k| (pixels[n * 4 + k] as f32 - a.repaired.px[n][k]).abs()).fold(0.0, f32::max);
                    u8::from(m != 0 && difference > 40.0)
                })
                .collect(),
        };
        for y in 0..glyphs.h as usize {
            let to = ((gr.y - region.y) as usize + y) * w * 4 + (gr.x - region.x) as usize * 4;
            let from = y * glyphs.w as usize * 4;
            painted.pixels[to..to + glyphs.w as usize * 4]
                .copy_from_slice(&glyphs.pixels[from..from + glyphs.w as usize * 4]);
        }
        let (x0, y0, x1, y1) = alpha_bounds(&painted.pixels, w, h).ok_or_else(|| miss("tilt_empty"))?;
        let footprint =
            Rect { x: region.x + x0 as i32, y: region.y + y0 as i32, w: (x1 - x0) as i32, h: (y1 - y0) as i32 };
        if i.occupied.iter().any(|r| intersects(*r, footprint))
            || i.obstacles.iter().any(|r| *r != i.block.lines[0] && intersects(*r, footprint))
        {
            return Err(miss("tilt_overlap"));
        }
        let recipe = oriented::recipe(w, h, spec, &a);
        painted.ground = crate::look::ground::compose(&a.repaired, &recipe.shape);
        let ink = painted.ink.clone();
        Ok(Rendered { painted, region, footprint, pixels, ink, recipe: Some(recipe), top: false })
    }

    /// その場に描けない訳の吹き出し: 文の右上に印、マウスを乗せると下（入らなければ上）に和訳。絵が描けなければ None。
    pub fn note(&self, b: &UiaBlock, ja: &str, frame: Rect, scale: f32) -> Option<NotePlan> {
        let (Ok(marker), Ok(chip)) = (self.painter.marker(scale), self.painter.note(ja, scale)) else { return None };
        let rel = relative(b.bounds(), frame);
        let (mw, mh, cw, ch) = (marker.w as i32, marker.h as i32, chip.w as i32, chip.h as i32);
        let x = (rel.x + rel.w - mw / 2).clamp(0, (frame.w - mw).max(0));
        let y = (rel.y - mh / 2).clamp(0, (frame.h - mh).max(0));
        let gap = (4.0 * scale) as i32;
        let chip_x = rel.x.clamp(0, (frame.w - cw).max(0));
        let below = rel.y + rel.h + gap;
        let chip_y = if below + ch <= frame.h { below } else { (rel.y - gap - ch).max(0) };
        let hover = expand(rel, (2.0 * scale) as i32);
        Some(NotePlan { marker, x, y, chip, chip_x, chip_y, hover, rel })
    }
}

/// Normal の候補の優先度。原文に近いことを最優先にし、同じ訳を差し替えるときは前回位置にも寄せる。
fn normal_score(at: Rect, source: Rect, previous: Option<Rect>) -> i64 {
    let centre = |r: Rect| (r.x * 2 + r.w, r.y * 2 + r.h);
    let (x, y) = centre(at);
    let (sx, sy) = centre(source);
    let mut score = 4 * ((x - sx).abs() as i64 + (y - sy).abs() as i64);
    if let Some(previous) = previous {
        let (px, py) = centre(previous);
        score += 2 * ((x - px).abs() as i64 + (y - py).abs() as i64);
    }
    // 同じ距離なら広い候補を少し優先する（字幕帯など、無理な縮小を避ける）。
    score - (at.w.max(0) as i64 * at.h.max(0) as i64) / 4096
}

/// 原位置の次に試す、空いている訳の箱。候補は原文/UI/既存訳と交わらない物だけに絞る。
/// 実際の字の外接矩形は描画後にもう一度検査するが、選択と背景の取り込みはここで決める。
fn normal_candidates(i: &Input) -> Vec<Rect> {
    let b = i.block;
    let area = b.clip.map_or(i.frame, |c| clip(c, i.frame));
    let source = b.bounds();
    if area.w <= 0 || area.h <= 0 || source.w <= 0 || source.h <= 0 {
        return Vec::new();
    }
    let em = em_px(b, i.scale).max(6.0);
    let pad = (0.35 * em).round().max(3.0) as i32;
    let mut blocked: Vec<Rect> = i
        .obstacles
        .iter()
        .copied()
        .filter(|other| !b.lines.iter().any(|line| same_source(line, other)))
        .chain(i.occupied.iter().copied())
        .filter(|r| intersects(*r, area))
        .collect();
    blocked.sort_by_key(|r| {
        let cx = r.x * 2 + r.w - (source.x * 2 + source.w);
        let cy = r.y * 2 + r.h - (source.y * 2 + source.h);
        cx.abs() + cy.abs()
    });
    // 周辺の障害物の辺だけで十分に候補を分けられる。全 UI を使うと、候補数だけが増えて描画が遅くなる。
    let edges: Vec<Rect> = blocked.iter().copied().take(24).collect();

    let fit = i.options.fit;
    let mut widths = vec![source.w];
    if fit.extend {
        widths.extend([(source.w as f32 * 1.35).round() as i32, area.w - 2 * pad]);
    }
    let mut heights = vec![source.h];
    if fit.wrap {
        heights.extend([(1.7 * em).round() as i32, (3.0 * em).round() as i32, (4.4 * em).round() as i32]);
    }
    widths.sort_unstable();
    widths.dedup();
    heights.sort_unstable();
    heights.dedup();

    let mut ranked: Vec<(i64, Rect)> = Vec::new();
    for w in widths.into_iter().filter(|w| *w >= 8 && *w <= area.w - 2 * pad) {
        let mut xs = vec![
            source.x,
            source.x + source.w - w,
            source.x + source.w / 2 - w / 2,
            area.x + pad,
            area.x + area.w - pad - w,
        ];
        for other in &edges {
            xs.extend([other.x - w, other.x + other.w]);
        }
        xs.sort_unstable();
        xs.dedup();
        for h in heights.iter().copied().filter(|h| *h >= 8 && *h <= area.h - 2 * pad) {
            let mut ys =
                vec![source.y, source.y + source.h - h, source.y + source.h, area.y + pad, area.y + area.h - pad - h];
            for other in &edges {
                ys.extend([other.y - h, other.y + other.h]);
            }
            ys.sort_unstable();
            ys.dedup();
            for &x in &xs {
                for &y in &ys {
                    let r = Rect { x, y, w, h };
                    if r.x < area.x + pad
                        || r.y < area.y + pad
                        || r.x + r.w > area.x + area.w - pad
                        || r.y + r.h > area.y + area.h - pad
                        || blocked.iter().any(|other| intersects(r, *other))
                    {
                        continue;
                    }
                    ranked.push((normal_score(r, source, i.previous), r));
                }
            }
        }
    }
    ranked.sort_by_key(|(score, _)| *score);
    let mut out = Vec::new();
    if let Some(previous) = i.previous {
        let r = expand(previous, 4);
        if (fit.extend || r.w <= source.w)
            && (fit.wrap || r.h <= source.h)
            && clip(r, area) == r
            && !blocked.iter().any(|other| intersects(r, *other))
        {
            out.push(r);
        }
    }
    // 小さい候補だけで予算を使い切らない。各幅・高さの最良候補を一つずつ試す。
    let mut sizes = Vec::new();
    ranked.retain(|(_, r)| {
        if sizes.contains(&(r.w, r.h)) {
            return false;
        }
        sizes.push((r.w, r.h));
        true
    });
    for (_, r) in ranked {
        if out.iter().any(|old: &Rect| old.x == r.x && old.y == r.y && old.w == r.w && old.h == r.h) {
            continue;
        }
        out.push(r);
        if out.len() >= 13 {
            break;
        }
    }
    out
}

/// 和文を下・右へ伸ばしてよい量（px）: 見えている範囲の中で、読めている隣の文字（obstacles）の手前まで。
/// ボタン・タブは枠の外へ出さない。線やアイコンなど文字でない物は、描くときに画素で確かめて避ける。
pub fn room(b: &UiaBlock, frame: Rect, scale: f32, obstacles: &[Rect], options: &Options) -> (i32, i32) {
    let fit = options.fit;
    if matches!(b.role, "button" | "tab") {
        return (0, 0);
    }
    let area = b.clip.map_or(frame, |c| clip(c, frame));
    let bounds = b.bounds();
    let em = em_px(b, scale);
    let gap = (0.5 * em) as i32;
    let (bx1, by1) = (bounds.x + bounds.w, bounds.y + bounds.h);
    // 自分の行（obstacles には自分の行の矩形も入っている）は除く
    let others =
        || obstacles.iter().filter(move |o| !(o.x < bx1 && bounds.x < o.x + o.w && o.y < by1 && bounds.y < o.y + o.h));
    let mut right = if fit.extend { (area.x + area.w) - bx1 } else { 0 };
    for o in others().filter(|o| o.x >= bx1 && o.y < by1 && bounds.y < o.y + o.h) {
        right = right.min(o.x - gap - bx1);
    }
    let right = right.max(0);
    // 下は 7 行ぶんまで（前の「改行してでもその場に」と同じ）
    let mut down =
        if fit.wrap { (7 * ((em * 1.6 * options.scale) as i32).max(8)).min(area.y + area.h - by1) } else { 0 };
    for o in others().filter(|o| o.y >= by1 && o.x < bx1 + right && bounds.x < o.x + o.w) {
        down = down.min(o.y - gap - by1);
    }
    (down.max(0), right)
}

/// 和文を左へ広げてよい量（px）: 見えている範囲の中で、読めている左隣の文字の手前まで。左揃えの文は、ふつうは左へ
/// 広げない（描く係が、枠の真ん中にある 1 行を中央揃えとみなしたとき・枠の中へずらすときに使う）。取り込みを広げ
/// すぎないよう、文字の幅か 6 em の大きい方まで。ボタン・タブは枠の外へ出さない。
pub fn room_left(b: &UiaBlock, frame: Rect, scale: f32, obstacles: &[Rect], options: &Options) -> i32 {
    if !options.fit.extend || matches!(b.role, "button" | "tab") {
        return 0;
    }
    let area = b.clip.map_or(frame, |c| clip(c, frame));
    let bounds = b.bounds();
    let em = em_px(b, scale);
    let gap = (0.5 * em) as i32;
    let (bx1, by1) = (bounds.x + bounds.w, bounds.y + bounds.h);
    let mut left = bounds.x - area.x;
    for o in obstacles.iter().filter(|o| {
        let mine = o.x < bx1 && bounds.x < o.x + o.w && o.y < by1 && bounds.y < o.y + o.h;
        !mine && o.x + o.w <= bounds.x && o.y < by1 && bounds.y < o.y + o.h
    }) {
        left = left.min(bounds.x - (o.x + o.w) - gap);
    }
    left.clamp(0, bounds.w.max((6.0 * em) as i32))
}

/// OCR で読んだブロックが本文（行いっぱいに詰めて組む文章）か: 3 行以上、または 2 行で 48 字以上。
/// 2 行で短い物は、幅で折れた見出し・項目の名前。
fn running_text(b: &UiaBlock) -> bool {
    b.lines.len() >= 3 || b.lines.len() == 2 && b.text.chars().count() >= 48
}

/// 行のすぐ右の物が、字でなく色の絵（絵文字・アイコン）か。絵文字の種類や絵柄はアプリで違うので当てず、形と色だけで
/// 見る: ひと続きの塊が、行の箱の半分以上の幅と高さで、半分より多く塗られ、内側の色が 1 色（地との間の濃淡）に収まらない。
/// 2026-12-22 の実測で、絵文字の塗りは 0.71〜0.80。読み落とした語は、細い線の字が並び、色は 1 つ
struct PictureTest<'a> {
    px: &'a [u8],
    w: usize,
    rows: (usize, usize),
    ground: [i32; 3],
}

impl<'a> PictureTest<'a> {
    /// `is_ground`: 行の箱の中の地の画素か。地の色はその画素の平均
    fn new(px: &'a [u8], w: usize, bx: (usize, usize, usize, usize), is_ground: impl Fn(usize, usize) -> bool) -> Option<Self> {
        let (x0, y0, x1, y1) = bx;
        let y1 = y1.min(px.len() / (w * 4));
        let (mut sum, mut n) = ([0i32; 3], 0);
        for y in y0..y1 {
            for x in (x0..x1).filter(|&x| is_ground(x, y)) {
                let i = (y * w + x) * 4;
                (0..3).for_each(|k| sum[k] += px[i + k] as i32);
                n += 1;
            }
        }
        (n > 0).then(|| Self { px, w, rows: (y0, y1), ground: sum.map(|v| v / n) })
    }

    /// 地からの色のずれ（地と見分けがつかなければ None）
    fn ink(&self, x: usize, y: usize) -> Option<[f32; 3]> {
        let i = (y * self.w + x) * 4;
        let d = [0, 1, 2].map(|k| self.px[i + k] as i32 - self.ground[k]);
        d.iter().any(|v| v.abs() > 40).then(|| d.map(|v| v as f32))
    }

    /// `x` の列から、色の絵が始まるか（塊の途中の列では false）
    fn starts_at(&self, x: usize) -> bool {
        let (y0, y1) = self.rows;
        let any = |x: usize| (y0..y1).any(|y| self.ink(x, y).is_some());
        if x == 0 || !any(x) || any(x - 1) {
            return false;
        }
        let half = (y1 - y0).div_ceil(2);
        let end = (x..self.w).find(|&x| !any(x)).unwrap_or(self.w);
        let inked = |y: usize| (x..end).any(|x| self.ink(x, y).is_some());
        let (Some(top), Some(bottom)) = ((y0..y1).find(|&y| inked(y)), (y0..y1).rfind(|&y| inked(y))) else { return false };
        let (bw, bh) = (end - x, bottom + 1 - top);
        if bw < half || bh < half {
            return false;
        }
        let spots = || (top..=bottom).flat_map(|y| (x..end).map(move |x| (x, y)));
        let filled = spots().filter(|&(x, y)| self.ink(x, y).is_some()).count();
        // 色は塗りの内側だけで見る（左右 2 px まで塗り）。ClearType の字は、縁の 1〜2 px が赤・青ににじむ
        let inks: Vec<[f32; 3]> = spots()
            .filter(|&(u, y)| u >= x + 2 && u + 2 < end && (u - 2..=u + 2).all(|u| self.ink(u, y).is_some()))
            .filter_map(|(u, y)| self.ink(u, y))
            .collect();
        // 1 色の字なら、どの画素のずれも同じ向き（縁は短いだけ）。平均の向きから 30 を超えて外れた画素を数える
        let mean = [0, 1, 2].map(|k| inks.iter().map(|d| d[k]).sum::<f32>());
        let len = mean.iter().map(|v| v * v).sum::<f32>().sqrt().max(1.0);
        let off = |d: &&[f32; 3]| {
            let along = (0..3).map(|k| d[k] * mean[k]).sum::<f32>() / len;
            d.iter().map(|v| v * v).sum::<f32>() - along * along > 900.0
        };
        filled * 20 > bw * bh * 11 && inks.len() * 10 >= bw * bh * 3 && inks.iter().filter(off).count() * 5 >= inks.len()
    }
}

/// OCR の行の箱 `bx`（取り込んだ範囲 `px` の中。幅 `w`）の右に字の画素が続いていれば、その右端まで広げた箱。
/// 字の画素 = 行の高さの真ん中 6 割の帯で、帯の右側の明るさの中央値（地）から 40 を超えて離れた画素。字の画素の無い
/// 列が `gap` を超えて続いたら、そこで止める。`limit` より右へは広げない。
fn extend_right(
    px: &[u8],
    w: usize,
    bx: (usize, usize, usize, usize),
    gap: usize,
    limit: usize,
) -> (usize, usize, usize, usize) {
    let (x0, y0, x1, y1) = bx;
    let limit = limit.min(w);
    let (top, bottom) = (y0 + (y1 - y0) / 5, y1 - (y1 - y0) / 5);
    if limit <= x1 || bottom <= top || px.len() < w * bottom * 4 {
        return bx;
    }
    let luma = |x: usize, y: usize| {
        let i = (y * w + x) * 4;
        (px[i] as i32 * 29 + px[i + 1] as i32 * 150 + px[i + 2] as i32 * 77) >> 8
    };
    // 地の明るさは、行のすぐ右（語の間の 2 倍まで）だけで決める。右端まで見ると、ボタンの面より外の暗い枠・まわりの
    // 地が多くなって地と取り違え、明るい面を字の続きとみなして、消す箱を枠まで広げていた（ゲームのメニュー）
    let near = limit.min(x1 + (2 * gap).max(8));
    let mut hist = [0u32; 256];
    for y in top..bottom {
        for x in x1..near {
            hist[luma(x, y) as usize] += 1;
        }
    }
    let half = (hist.iter().sum::<u32>() + 1) / 2;
    let mut acc = 0;
    let ground = (0..256).find(|&k| {
        acc += hist[k];
        acc >= half
    });
    let Some(mut ground) = ground.map(|g| g as i32) else { return bx };
    // 行の箱のすぐ右の 3 列（字が終わった所）でいちばん多い明るさが、箱の中でも半分近くを占めていれば（字の乗っている
    // 面）、それを地にする。字のすぐ右がアイコンだと、右側の中央値はアイコンの色になり、地を取り違えていた
    let (mut inside, mut after) = ([0u32; 256], [0u32; 256]);
    for y in top..bottom {
        (x0..x1).for_each(|x| inside[luma(x, y) as usize] += 1);
        (x1..limit.min(x1 + 3)).for_each(|x| after[luma(x, y) as usize] += 1);
    }
    let around = |h: &[u32; 256], k: i32| (k - 6..=k + 6).filter(|v| (0..256).contains(v)).map(|v| h[v as usize]).sum::<u32>();
    if let Some(face) = (0..256).max_by_key(|&k| around(&after, k)) {
        if around(&inside, face) * 100 >= inside.iter().sum::<u32>() * 45 {
            ground = face;
        }
    }
    // 字の濃さ: 行の箱の中で、地から 40 を超えて離れた画素の明るさの中央値。続きとみなすのは、同じくらいの濃さの画素が
    // ある列だけ（字のすぐ右のアイコンは、字と濃さが違えば続きに数えない。前は、地と違えば何でも字の続きとみなし、
    // 一覧の項目の右のアイコンまで消す箱を広げて、アイコンを消していた）
    let mut inks: Vec<i32> = (top..bottom)
        .flat_map(|y| (x0..x1).map(move |x| (x, y)))
        .map(|(x, y)| luma(x, y))
        .filter(|l| (l - ground).abs() > 40)
        .collect();
    inks.sort_unstable();
    let like_ink = |l: i32| match inks.get(inks.len() / 2) {
        Some(&ink) if inks.len() >= 8 => (l - ink).abs() <= ((ink - ground).abs() * 35 / 100).max(20),
        _ => true,
    };
    // 字の乗っている面の外へは広げない: 地の明るさの画素が 1 つも無い列（面の外・面の枠）が、字の線の太さより長く
    // （語の間の半分を超えて）続いたら止める（2026-11-18 Depersonalization の地図の名札: 字の右の名札の枠の線と、
    // その先の地図の明るい模様を字の続きとみなし、消す箱を地図の上まで広げて、建物を名札の黒で塗った）
    // 字の縦線の列（地の画素が無い）は、短いうちは字の続きに数える。長く続いたら面の外: その手前まで戻して止める
    let (mut end, mut blank, mut off_face, mut before_off) = (x1, 0, 0, x1);
    let picture = PictureTest::new(px, w, bx, |x, y| (luma(x, y) - ground).abs() <= 6);
    for x in x1..limit {
        // 絵文字・色の絵の手前で止める（字に近い濃さの所があると、字の続きに見える）
        if picture.as_ref().is_some_and(|p| p.starts_at(x)) {
            break;
        }
        if (top..bottom).any(|y| (luma(x, y) - ground).abs() <= 25) {
            off_face = 0;
        } else {
            if off_face == 0 {
                before_off = end;
            }
            off_face += 1;
            if off_face > (gap / 2).max(3) {
                end = before_off;
                break;
            }
        }
        if (top..bottom).any(|y| (luma(x, y) - ground).abs() > 40 && like_ink(luma(x, y))) {
            end = x + 1;
            blank = 0;
        } else {
            blank += 1;
            if blank > gap {
                break;
            }
        }
    }
    (x0, y0, end, y1)
}

/// ブロックの揃え方（和文を置く位置。M6）。
/// - 2 行以上: 行の矩形の左端・中心・右端のうち、いちばんそろっている物（左端が 0.3 行高以内でそろえば左）
/// - OCR の 1 行: すぐ上か下の行（ほかのブロック）と、中心だけがそろっていれば中央（中央揃えの対話の最後の短い行・
///   字幕など）。描く係は画素からも揃え方を推し量り、中央・右と見えればそちらを使う（look::render）
pub fn align_of(b: &UiaBlock, obstacles: &[Rect]) -> Align {
    let lh = |ls: &[Rect]| {
        let mut hs: Vec<i32> = ls.iter().map(|r| r.h).collect();
        hs.sort_unstable();
        hs[hs.len() / 2].max(1) as f32
    };
    let spread = |v: &[i32]| (v.iter().max().unwrap_or(&0) - v.iter().min().unwrap_or(&0)) as f32;
    let edges = |ls: &[Rect]| {
        let left: Vec<i32> = ls.iter().map(|r| 2 * r.x).collect();
        let centre: Vec<i32> = ls.iter().map(|r| 2 * r.x + r.w).collect();
        let right: Vec<i32> = ls.iter().map(|r| 2 * (r.x + r.w)).collect();
        (spread(&left), spread(&centre), spread(&right))
    };
    if b.lines.len() >= 2 {
        let h = lh(&b.lines);
        let (l, c, r) = edges(&b.lines);
        // 1 行目だけ字下げした段落（両端揃えの本文など）は左揃え。右端だけがそろって見えるので、右揃えと取り違える
        let indent = (b.lines[0].x - b.lines[1].x) as f32;
        let indented = b.lines.len() > 2 && indent > 0.0 && indent <= 3.0 * h && edges(&b.lines[1..]).0 <= 0.6 * h;
        return if indented || l <= 0.6 * h || (l <= c && l <= r) {
            Align::Left
        } else if c <= r {
            Align::Center
        } else {
            Align::Right
        };
    }
    let Some(&me) = b.lines.first().filter(|_| b.ocr) else { return Align::Left };
    let h = me.h.max(1) as f32;
    let beside = |o: &&Rect| {
        let gap = if o.y > me.y { o.y - (me.y + me.h) } else { me.y - (o.y + o.h) };
        gap >= 0 && (gap as f32) <= 1.6 * h && (o.h - me.h).abs() as f32 <= 0.5 * h
    };
    let centred = obstacles.iter().filter(beside).any(|o| {
        let (l, c, r) = edges(&[me, *o]);
        c <= 1.2 * h && l > 1.2 * h && r > 1.2 * h
    });
    if centred {
        return Align::Center;
    }
    // Spaced menu buttons have a shared axis even when their OCR boxes are far apart.
    // Require distinct rows and different widths to distinguish a left-aligned list.
    let mut rows = (me.y, me.y);
    let mut widths = (me.w, me.w);
    let mut nearest = i32::MAX;
    for o in obstacles {
        let dy = (o.y - me.y).abs();
        let centre_error = (2 * (o.x - me.x) + o.w - me.w).abs();
        if (dy as f32) < h || dy as f32 > 9.0 * h || (o.h - me.h).abs() as f32 > 0.5 * h
            || centre_error as f32 > 0.55 * h {
            continue;
        }
        if rows == (me.y, me.y) {
            rows = (o.y, o.y);
        } else {
            rows = (rows.0.min(o.y), rows.1.max(o.y));
        }
        widths = (widths.0.min(o.w), widths.1.max(o.w));
        nearest = nearest.min(dy);
    }
    if nearest as f32 <= 4.5 * h && (rows.1 - rows.0) as f32 >= h && (widths.1 - widths.0) as f32 >= h {
        Align::Center
    } else {
        Align::Left
    }
}

/// 1 行のブロックの左端が、上か下の近い行（ほかのブロック）の左端とそろっているか（一覧の項目・ステータスの行）。
/// そろっていれば左揃えと分かるので、描く係は枠の真ん中にあっても中央揃えとみなさない（2026-11-27 手がかりの一覧:
/// 欄の左の縁と右のアイコンのちょうど真ん中に来た短い項目だけが中央に寄り、一覧の揃えがばらばらになった）。
/// 幅も同じ行は数えない（中央揃えでも左端がそろう）。高さは 2.2 倍まで違ってよい（2 行の項目を、OCR が背の高い
/// 1 行として読むことがある）
pub fn left_siblings(b: &UiaBlock, obstacles: &[Rect]) -> bool {
    let Some(&me) = b.lines.first().filter(|_| b.lines.len() == 1) else { return false };
    obstacles.iter().any(|o| {
        let (lo, hi) = (o.h.min(me.h).max(1) as f32, o.h.max(me.h) as f32);
        let dy = (o.y - me.y).abs() as f32;
        hi <= 2.2 * lo
            && dy >= 0.5 * lo
            && dy <= 6.0 * hi
            && (o.x - me.x).abs() as f32 <= 0.3 * lo
            && (o.w - me.w).abs() as f32 > 0.5 * lo
    })
}

/// UI の書体の x 高さ（em に対して）。Segoe UI 0.54・Arial 0.52・Roboto 0.53・Verdana 0.55
const X_HEIGHT_PER_EM: f32 = 0.52;

/// `a` の上下を `b` の上下まで広げる（左右は `a` のまま）。
fn taller(a: Rect, b: Rect) -> Rect {
    let (top, bottom) = (a.y.min(b.y), (a.y + a.h).max(b.y + b.h));
    Rect { y: top, h: bottom - top, ..a }
}

/// ブロックの文字の大きさ（em の物理 px）: UIA の pt があればそれ、OCR なら K2 の x 高さか行の高さから、部品なら矩形の高さから。
pub fn em_px(b: &UiaBlock, scale: f32) -> f32 {
    match &b.font {
        Some(f) if f.size_pt > 0.0 => f.size_pt * scale * 96.0 / 72.0,
        _ if b.ocr && !b.lines.is_empty() => {
            let h: i32 = b.lines.iter().map(|r| r.h).sum();
            let line_h = h as f32 / b.lines.len() as f32;
            // K2 の x 高さがあれば、それから（OCR の行の箱は、上・下の出っ張りが無い語で低くなる: ocean は x 高さだけ）。
            // 行の高さの 0.9〜2.1 倍に収める（x 高さだけの行で 1.9 倍、大文字と g・p・y のある行で 1.1 倍）
            let mut xs: Vec<f32> = b.hints.iter().flatten().map(|h| h.x_height).collect();
            if !xs.is_empty() {
                xs.sort_by(f32::total_cmp);
                return (xs[xs.len() / 2] / X_HEIGHT_PER_EM).clamp(0.9 * line_h, 2.1 * line_h).max(6.0);
            }
            (line_h * 0.95).max(6.0)
        }
        _ => {
            let r = b.bounds();
            (r.h as f32 * 0.55).clamp(9.0 * scale, 40.0 * scale)
        }
    }
}

/// 訳の長さの目安（全角の字数）: 行の幅の合計 ÷ 文字の大きさ。
pub fn width_budget(b: &UiaBlock, scale: f32) -> u32 {
    let em = em_px(b, scale).max(1.0);
    let total: i32 = b.lines.iter().map(|r| r.w).sum();
    ((total as f32 / em).floor() as u32).max(1)
}

/// KASANE_DUMP: ブロックごとに、取り込んだ元の画素と、描いた絵を重ねた画素を BMP で保存する。
pub fn dump(dir: &std::path::Path, b: &UiaBlock, r: &Rendered) {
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

#[cfg(test)]
#[path = "paint/inline_color_test.rs"]
mod inline_color_test;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panel::Fit;
    use crate::uia::Font;

    fn line(text: &str, r: Rect) -> UiaBlock {
        UiaBlock {
            role: "text",
            text: text.into(),
            lines: vec![r],
            font: Some(Font { family: "Segoe UI".into(), size_pt: 12.0, weight: 400, italic: false }),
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

    const FRAME: Rect = Rect { x: 0, y: 0, w: 800, h: 600 };

    #[test]
    fn tilted_source_is_replaced_with_screen_space_ground_and_native_glyphs() {
        use crate::geom::{LineGeometry, Quad, TextPlane};
        use crate::look::{ground, typeset};
        use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
        let p = Paint::new().unwrap();
        let t = 15.0f32.to_radians();
        let basis =
            TextPlane::from_baseline([[150.0, 180.0], [150.0 + 240.0 * t.cos(), 180.0 + 240.0 * t.sin()]]).unwrap();
        let g = LineGeometry {
            quad: Quad([[0.0, -20.0], [240.0, -20.0], [240.0, 6.0], [0.0, 6.0]].map(|v| basis.to_image(v))),
            baseline: [basis.origin, basis.to_image([240.0, 0.0])],
        };
        let style = typeset::Style {
            latin: "Segoe UI".into(),
            ja: typeset::map_family("Segoe UI", false).into(),
            em: 20.0,
            weight: 400,
            italic: false,
            align: Align::Left,
            pitch: None,
            ja_scale: 1.0,
            fill: false,
        };
        let (source, sr) = p
            .painter
            .text_on_plane(
                "Save settings",
                &style,
                [240.0, 40.0],
                basis,
                D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 1.0 },
                None,
            )
            .unwrap()
            .unwrap();
        let mut img = crate::wgc::Frame {
            w: 800,
            h: 600,
            bgra: vec![80; 800 * 600 * 4],
            origin: (0, 0),
            id: 1,
            time: 0,
            dirty: None,
        };
        for y in 0..source.h as usize {
            for x in 0..source.w as usize {
                let from = (y * source.w as usize + x) * 4;
                let to = ((sr.y as usize + y) * 800 + sr.x as usize + x) * 4;
                let a = source.pixels[from + 3] as f32 / 255.0;
                for k in 0..3 {
                    img.bgra[to + k] = (80.0 * (1.0 - a) + source.pixels[from + k] as f32).round() as u8;
                }
            }
        }
        let b = UiaBlock {
            ocr: true,
            font: None,
            guard: Vec::new(),
            words: Vec::new(),
            hints: vec![Some(crate::uia::LineHint { bounds: g.quad.bounds(), geometry: Some(g), x_height: 10.0 })],
            ..line("Save settings", g.quad.bounds())
        };
        let options = Options { tilted_text: true, ..Options::default() };
        let obstacles = b.lines.clone();
        let grab = |r| img.crop(r);
        let input = Input {
            block: &b,
            ja: "設定を保存",
            frame: FRAME,
            scale: 1.0,
            web: false,
            obstacles: &obstacles,
            occupied: &[],
            previous: None,
            family: None,
            options: &options,
            tries: 0,
            grab: &grab,
            visible: &|_| true,
        };
        let r = p.block(&input).unwrap();
        let recipe = r.recipe.as_ref().unwrap();
        assert!(recipe.oriented.is_some());
        assert!(r.ink.iter().any(|&v| v != 0));
        assert!(r.painted.pixels.chunks_exact(4).any(|v| v[3] != 0));
        for q in r.painted.ground.chunks_exact(4).filter(|q| q[3] != 0) {
            assert!((q[0] as i32 - 80).abs() <= 3);
        }
        let newer = vec![110; r.pixels.len()];
        let newground = ground::rebuild(&newer, recipe, false);
        for q in newground.chunks_exact(4).filter(|q| q[3] != 0) {
            assert!((q[0] as i32 - 110).abs() <= 3);
        }
        let mut ambiguous = b.clone();
        ambiguous.lines[0].h *= 2;
        let bad = Input { block: &ambiguous, ..input };
        assert_eq!(p.block(&bad).err().unwrap().code, "tilt_association");
    }

    fn flat_source(paint: &Paint, frame: Rect, b: &UiaBlock) -> Vec<u8> {
        let mut pixels = vec![255; (frame.w * frame.h * 4) as usize];
        let cov = paint
            .painter()
            .coverage(
                &b.text,
                16.0,
                400,
                false,
                (frame.w as u32, frame.h as u32),
                (b.bounds().x as f32, b.bounds().y as f32),
            )
            .unwrap();
        for (px, c) in pixels.chunks_exact_mut(4).zip(cov) {
            for k in 0..3 {
                px[k] = (255.0 * (1.0 - c[k])) as u8;
            }
        }
        pixels
    }

    #[test]
    fn guarded_numbers_are_neither_erased_nor_covered() {
        // 「Willpower : 95 / 100」の数を確かめられなかった（設計 wave3 §2）: 「Willpower :」だけを訳し、数の箱（guard）の
        // 画素は元のまま見せる。数は「:」のすぐ右（語の間 1 つ）にあるので、守らなければ消す箱が右へ伸びて数も消える
        let paint = Paint::new().unwrap();
        let at = Rect { x: 100, y: 100, w: 10, h: 20 };
        let pixels = flat_source(&paint, FRAME, &line("Willpower : 95 / 100", at));
        let label_px = flat_source(&paint, FRAME, &line("Willpower :", at));
        let ink = |px: &[u8], x: i32| (95..130).any(|y| px[((y * FRAME.w + x) * 4) as usize] < 128);
        let rows: Vec<i32> = (95..130).filter(|&y| (100..400).any(|x| pixels[((y * FRAME.w + x) * 4) as usize] < 128)).collect();
        let (top, bottom) = (rows[0], *rows.last().unwrap());
        let label_cols: Vec<i32> = (100..400).filter(|&x| ink(&label_px, x)).collect();
        let (left, label_right) = (label_cols[0], *label_cols.last().unwrap());
        let number_cols: Vec<i32> = (label_right + 2..400).filter(|&x| ink(&pixels, x)).collect();
        let (number_left, number_right) = (number_cols[0], *number_cols.last().unwrap());
        assert!(number_left - label_right < 10, "数は語の間 1 つぶん右: {label_right} → {number_left}");
        let label = Rect { x: left, y: top, w: label_right - left + 1, h: bottom - top + 1 };
        let number = Rect { x: number_left, y: top, w: number_right - number_left + 1, h: bottom - top + 1 };
        let img = crate::wgc::Frame { w: 800, h: 600, bgra: pixels, origin: (0, 0), id: 1, time: 0, dirty: None };
        let grab = |r| img.crop(r);
        // 数の箱の中で、訳の絵（字の層と地の層）が不透明な画素の数
        let covered = |guard: Vec<Rect>| {
            let b = UiaBlock { role: "line", ocr: true, font: None, guard: guard.clone(), ..line("Willpower :", label) };
            let obstacles: Vec<Rect> = b.lines.iter().chain(&b.guard).copied().collect();
            let input = Input {
                block: &b,
                ja: "意志力 :",
                frame: FRAME,
                scale: 1.0,
                web: false,
                obstacles: &obstacles,
                occupied: &[],
                previous: None,
                family: None,
                options: &Options::default(),
                tries: 0,
                grab: &grab,
                visible: &|_| true,
            };
            let r = paint.block(&input).unwrap();
            let p = &r.painted;
            let mut n = 0;
            for y in number.y..number.y + number.h {
                for x in number.x..number.x + number.w {
                    let (rx, ry) = (x - r.region.x, y - r.region.y);
                    if rx < 0 || ry < 0 || rx >= p.w as i32 || ry >= p.h as i32 {
                        continue;
                    }
                    let i = ((ry * p.w as i32 + rx) * 4 + 3) as usize;
                    if p.pixels[i] > 0 || p.ground.get(i).is_some_and(|a| *a > 0) {
                        n += 1;
                    }
                }
            }
            (n, r.footprint)
        };
        let (n, footprint) = covered(vec![number]);
        assert_eq!(n, 0, "守る箱の画素は消さない・訳を重ねない");
        assert!(!intersects(footprint, number), "訳は数の箱に掛からない: {footprint:?} {number:?}");
        // 守らなければ（前の作り）、消す箱が数まで伸びる
        assert!(covered(Vec::new()).0 > 0, "守る箱が無ければ数も消していた");
    }

    #[test]
    fn normal_renders_a_fitting_label_only_once() {
        let paint = Paint::new().unwrap();
        let b = line("Settings", Rect { x: 100, y: 100, w: 100, h: 20 });
        let pixels = flat_source(&paint, FRAME, &b);
        let img = crate::wgc::Frame { w: 800, h: 600, bgra: pixels, origin: (0, 0), id: 1, time: 0, dirty: None };
        let calls = std::cell::Cell::new(0);
        let grab = |r| {
            calls.set(calls.get() + 1);
            img.crop(r)
        };
        let input = Input {
            block: &b,
            ja: "設定",
            frame: FRAME,
            scale: 1.0,
            web: false,
            obstacles: &b.lines,
            occupied: &[],
            previous: None,
            family: None,
            options: &Options::default(),
            tries: 0,
            grab: &grab,
            visible: &|_| true,
        };
        let r = paint.block(&input).unwrap();
        assert!(r.footprint.w > 0 && r.footprint.h > 0);
        assert_eq!(calls.get(), 1, "元位置に収まる訳では候補の描画をしない");
    }

    #[test]
    fn normal_tries_visible_candidates_after_an_occluded_candidate() {
        let paint = Paint::new().unwrap();
        let b = line("Settings", Rect { x: 100, y: 100, w: 100, h: 20 });
        let img = crate::wgc::Frame {
            w: 800,
            h: 600,
            bgra: flat_source(&paint, FRAME, &b),
            origin: (0, 0),
            id: 1,
            time: 0,
            dirty: None,
        };
        let grab = |r| img.crop(r);
        let occupied = [b.bounds()];
        for all_candidates_hidden in [false, true] {
            let checks = std::cell::Cell::new(0);
            // 原位置は見えているが、最初の移設候補だけ（または全候補）が他の窓に隠れている。
            let visible = |_| {
                let call = checks.get() + 1;
                checks.set(call);
                call == 1 || (!all_candidates_hidden && call > 2)
            };
            let input = Input {
                block: &b,
                ja: "設定",
                frame: FRAME,
                scale: 1.0,
                web: false,
                obstacles: &b.lines,
                occupied: &occupied,
                previous: None,
                family: None,
                options: &Options::default(),
                tries: 0,
                grab: &grab,
                visible: &visible,
            };
            let result = paint.block(&input);
            assert!(checks.get() > 2, "見えない候補だけで探索を打ち切らない");
            if all_candidates_hidden {
                let missed = result.err().expect("見える空きがないときは待つ");
                assert_eq!((missed.miss, missed.code), (Miss::Later, "hidden"));
            } else {
                let r = result.unwrap();
                assert!(!intersects(r.footprint, occupied[0]));
                assert!(!r.painted.fit.contains("normal_crowded"));
            }
        }
    }

    #[test]
    fn normal_relocates_a_long_translation_and_preserves_capture_coordinates() {
        let paint = Paint::new().unwrap();
        let frame = Rect { x: 0, y: 0, w: 800, h: 240 };
        let b = line("A long subtitle", Rect { x: 100, y: 80, w: 120, h: 20 });
        let img = crate::wgc::Frame {
            w: 800,
            h: 240,
            bgra: flat_source(&paint, frame, &b),
            origin: (0, 0),
            id: 1,
            time: 0,
            dirty: None,
        };
        let occupied = [Rect { x: 225, y: 60, w: 550, h: 70 }];
        let grab = |r| img.crop(r);
        let input = Input {
            block: &b,
            ja: "帰宅途中、突然天候が変わりました。荒れ狂う海に船が飲み込まれてしまいました。",
            frame,
            scale: 1.0,
            web: false,
            obstacles: &b.lines,
            occupied: &occupied,
            previous: None,
            family: None,
            options: &Options::default(),
            tries: 0,
            grab: &grab,
            visible: &|_| true,
        };
        let r = paint.block(&input).unwrap();
        assert!(!r.painted.fit.contains("normal_crowded"), "{}", r.painted.fit);
        assert!(!intersects(r.footprint, occupied[0]), "{:?}", r.footprint);
        assert_eq!(clip(r.footprint, frame), r.footprint);
        assert_eq!(clip(b.bounds(), r.region), b.bounds());
        assert_eq!(r.pixels.len(), (r.region.w * r.region.h * 4) as usize);
        assert_eq!((r.painted.w as i32, r.painted.h as i32), (r.region.w, r.region.h));
        let recipe = r.recipe.as_ref().unwrap();
        assert_eq!((recipe.w, recipe.h), (r.region.w as usize, r.region.h as usize));
        // 実際の合成絵を任意で保存。ネット翻訳も本物の窓の取り込みも使わない。
        if let Some(path) = std::env::var_os("KASANE_QUALITY_SNAPSHOT") {
            let mut out = img.bgra.clone();
            for y in 0..r.region.h as usize {
                for x in 0..r.region.w as usize {
                    let from = (y * r.region.w as usize + x) * 4;
                    let to = ((y + r.region.y as usize) * 800 + x + r.region.x as usize) * 4;
                    for layer in [&r.painted.ground, &r.painted.pixels] {
                        let alpha = layer[from + 3] as f32 / 255.0;
                        for k in 0..3 {
                            out[to + k] =
                                (out[to + k] as f32 * (1.0 - alpha) + layer[from + k] as f32).min(255.0) as u8;
                        }
                    }
                }
            }
            for px in out.chunks_exact_mut(4) {
                px.swap(0, 2);
            }
            let mut enc = png::Encoder::new(std::fs::File::create(path).unwrap(), 800, 240);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            enc.write_header().unwrap().write_image_data(&out).unwrap();
        }
    }

    /// KASANE_LAYOUT_CASE = {image, output, blocks: [{text, ja, lines: [[x,y,w,h], ...]}]} の JSON。
    /// 画像と訳を明示して、OCR・ネット翻訳に依存せず配置と背景復元を目で確認する。
    #[test]
    #[ignore = "画像と固定訳を指定して描画する手動検証"]
    fn layout_image_case() {
        let path = std::env::var_os("KASANE_LAYOUT_CASE").expect("KASANE_LAYOUT_CASE");
        let case: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        let decoder =
            png::Decoder::new(std::io::BufReader::new(std::fs::File::open(case["image"].as_str().unwrap()).unwrap()));
        let mut reader = decoder.read_info().unwrap();
        let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut pixels).unwrap();
        assert_eq!(info.bit_depth, png::BitDepth::Eight);
        let channels = match info.color_type {
            png::ColorType::Rgb => 3,
            png::ColorType::Rgba => 4,
            _ => panic!("RGB/RGBA PNG が必要"),
        };
        let bgra: Vec<u8> =
            pixels[..info.buffer_size()].chunks_exact(channels).flat_map(|p| [p[2], p[1], p[0], 255]).collect();
        let img =
            crate::wgc::Frame { w: info.width, h: info.height, bgra, origin: (0, 0), id: 1, time: 0, dirty: None };
        let rows = case["blocks"].as_array().unwrap();
        let blocks: Vec<UiaBlock> = rows
            .iter()
            .map(|row| UiaBlock {
                text: row["text"].as_str().unwrap().into(),
                role: "text",
                font: None,
                fg: None,
                bg: None,
                ocr: true,
                clip: Some(img.bounds()),
                guard: Vec::new(),
                words: Vec::new(),
                inline_color: None,
                hints: row["hints"]
                    .as_array()
                    .map(|hints| {
                        hints
                            .iter()
                            .map(|hint| {
                                if hint.is_null() {
                                    return None;
                                }
                                let geometry: crate::geom::LineGeometry = serde_json::from_value(hint.clone()).unwrap();
                                assert!(geometry.plane().is_some(), "invalid line geometry");
                                let x_height = hint["x_height"].as_f64().unwrap() as f32;
                                assert!(x_height.is_finite() && x_height > 0.0);
                                Some(crate::uia::LineHint {
                                    bounds: geometry.quad.bounds(),
                                    geometry: Some(geometry),
                                    x_height,
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
                lines: row["lines"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|r| Rect {
                        x: r[0].as_i64().unwrap() as i32,
                        y: r[1].as_i64().unwrap() as i32,
                        w: r[2].as_i64().unwrap() as i32,
                        h: r[3].as_i64().unwrap() as i32,
                    })
                    .collect(),
            })
            .collect();
        let obstacles: Vec<Rect> = blocks.iter().flat_map(|b| b.lines.clone()).collect();
        let paint = Paint::new().unwrap();
        // `outline`（auto / none / always）で縁取りの設定を試せる
        let opts = Options {
            outline: case["outline"].as_str().and_then(crate::panel::Outline::from_name).unwrap_or_default(),
            ..Options::default()
        };
        let grab = |r| img.crop(r);
        let mut out = img.bgra.clone();
        let mut occupied = Vec::new();
        let mut metrics = Vec::new();
        for (b, row) in blocks.iter().zip(rows) {
            assert!(b.hints.is_empty() || b.hints.len() == b.lines.len(), "one hint per source line is required");
            let input = Input {
                block: b,
                ja: row["ja"].as_str().unwrap(),
                frame: img.bounds(),
                scale: 1.0,
                web: false,
                obstacles: &obstacles,
                occupied: &occupied,
                previous: None,
                family: None,
                options: &opts,
                tries: 0,
                grab: &grab,
                visible: &|_| true,
            };
            let r = if row["text_only"].as_bool() == Some(true) {
                let geometry =
                    b.hints.first().and_then(|h| *h).and_then(|h| h.geometry).expect("text_only needs geometry");
                let room = geometry.size().unwrap();
                let style = crate::look::typeset::Style {
                    latin: "Segoe UI".into(),
                    ja: crate::look::typeset::map_family("Segoe UI", false).into(),
                    weight: 400,
                    italic: false,
                    em: row["source_em"].as_f64().expect("source_em") as f32,
                    align: Align::Left,
                    pitch: None,
                    ja_scale: 1.0,
                    fill: false,
                };
                let (painted, region) = paint
                    .painter
                    .text_on_plane(
                        input.ja,
                        &style,
                        room,
                        geometry.plane().unwrap(),
                        windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 1.0 },
                        None,
                    )
                    .unwrap()
                    .expect("text does not fit the local box");
                let (x0, y0, x1, y1) = alpha_bounds(&painted.pixels, painted.w as usize, painted.h as usize).unwrap();
                let footprint =
                    Rect { x: region.x + x0 as i32, y: region.y + y0 as i32, w: (x1 - x0) as i32, h: (y1 - y0) as i32 };
                Rendered { painted, region, footprint, pixels: Vec::new(), ink: Vec::new(), recipe: None, top: false }
            } else {
                assert!(
                    b.hints.iter().flatten().filter_map(|h| h.geometry).all(|g| g.quad.angle().abs() < 0.01),
                    "tilted background is not enabled; use text_only to verify native glyph rendering"
                );
                paint.block(&input).unwrap()
            };
            metrics.push(
                serde_json::json!({"fit": r.painted.fit, "region": [r.region.x,r.region.y,r.region.w,r.region.h],
                "geometry": b.hints.iter().map(|h| h.and_then(|h| h.geometry)).collect::<Vec<_>>() }),
            );
            assert!(!r.painted.fit.contains("normal_crowded"), "{}: {}", b.text, r.painted.fit);
            assert!(occupied.iter().all(|other| !intersects(r.footprint, *other)));
            assert_eq!(clip(r.footprint, img.bounds()), r.footprint);
            println!("{} -> {:?} {}", b.text, r.footprint, r.painted.fit);
            occupied.push(r.footprint);
            for y in 0..r.region.h as usize {
                for x in 0..r.region.w as usize {
                    let from = (y * r.region.w as usize + x) * 4;
                    let (ox, oy) = (r.region.x + x as i32, r.region.y + y as i32);
                    if !(0..img.w as i32).contains(&ox) || !(0..img.h as i32).contains(&oy) {
                        continue;
                    }
                    let to = (oy as usize * img.w as usize + ox as usize) * 4;
                    for layer in [&r.painted.ground, &r.painted.pixels].into_iter().filter(|p| !p.is_empty()) {
                        let alpha = layer[from + 3] as f32 / 255.0;
                        for k in 0..3 {
                            out[to + k] =
                                (out[to + k] as f32 * (1.0 - alpha) + layer[from + k] as f32).min(255.0) as u8;
                        }
                    }
                }
            }
        }
        if let Some(path) = case["metrics"].as_str() {
            std::fs::write(path, serde_json::to_vec_pretty(&metrics).unwrap()).unwrap();
        }
        for px in out.chunks_exact_mut(4) {
            px.swap(0, 2);
        }
        let mut enc = png::Encoder::new(std::fs::File::create(case["output"].as_str().unwrap()).unwrap(), img.w, img.h);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.write_header().unwrap().write_image_data(&out).unwrap();
    }

    /// 先に置いた訳（読めている文字ではないので `obstacles` には無い）が横にあれば、そこへは広げず、その場に収める
    /// （2026-12-25 qview の本: 横へ広げた訳が隣の訳に掛かり、離れた所へ小さく移されていた）
    #[test]
    fn a_translation_does_not_spread_over_one_already_placed() {
        let paint = Paint::new().unwrap();
        let frame = Rect { x: 0, y: 0, w: 800, h: 240 };
        // 左右とも広く空いている 1 行
        let b = line("Centred heading text", Rect { x: 300, y: 80, w: 200, h: 20 });
        let img = crate::wgc::Frame {
            w: 800,
            h: 240,
            bgra: flat_source(&paint, frame, &b),
            origin: (0, 0),
            id: 1,
            time: 0,
            dirty: None,
        };
        let grab = |r| img.crop(r);
        let draw = |occupied: &[Rect]| {
            let input = Input {
                block: &b,
                ja: "中央に置いた見出しの長い訳がここに入ります。左右に広く伸びる文です",
                frame,
                scale: 1.0,
                web: false,
                obstacles: &b.lines,
                occupied,
                previous: None,
                family: None,
                options: &Options::default(),
                tries: 0,
                grab: &grab,
                visible: &|_| true,
            };
            paint.block(&input).unwrap()
        };
        let placed = [Rect { x: 640, y: 78, w: 90, h: 24 }];
        let free = draw(&[]);
        assert!(intersects(free.footprint, placed[0]), "何も無ければ右へ広がる: {:?}", free.footprint);
        let r = draw(&placed);
        assert!(!intersects(r.footprint, placed[0]), "{:?}", r.footprint);
        assert!(r.painted.fit.contains("placed=false"), "その場に置く: {:?} {}", r.footprint, r.painted.fit);
    }

    #[test]
    fn room_stops_before_the_neighbours() {
        // 16 px の文字（12pt）。右に 300 px 先の文字、下に 60 px 先の文字
        let b = line("Settings", Rect { x: 100, y: 100, w: 80, h: 20 });
        let obstacles = [b.lines[0], Rect { x: 480, y: 102, w: 50, h: 16 }, Rect { x: 100, y: 180, w: 200, h: 16 }];
        let opts = Options::default();
        let (down, right) = room(&b, FRAME, 1.0, &obstacles, &opts);
        assert_eq!(right, 480 - 8 - 180); // 隣の文字の 0.5 em（8 px）手前まで
        assert_eq!(down, 180 - 8 - 120);
        // 自分の行は隣とみなさない: 隣が無ければ窓の端まで、下は 7 行ぶんまで
        let (down, right) = room(&b, FRAME, 1.0, &obstacles[..1], &opts);
        assert_eq!(right, 800 - 180);
        assert_eq!(down, 7 * 25);
    }

    #[test]
    fn k2_sets_the_size_of_an_ocr_line_without_ascenders() {
        use crate::uia::LineHint;
        // 「ocean」: OCR の箱は x 高さだけ（10 px）。行の高さからだと 9.5 px と小さすぎる
        let r = Rect { x: 0, y: 0, w: 60, h: 10 };
        let plain = UiaBlock { ocr: true, font: None, ..line("ocean", r) };
        assert!((em_px(&plain, 1.0) - 9.5).abs() < 0.01);
        // K2 の x 高さ 10 px → em 19.2 px（行の高さの 2.1 倍まで）
        let hinted =
            UiaBlock { hints: vec![Some(LineHint { bounds: r, geometry: None, x_height: 10.0 })], ..plain.clone() };
        assert!((em_px(&hinted, 1.0) - 10.0 / X_HEIGHT_PER_EM).abs() < 0.01);
        // K2 の行が別の物に付いていても、行の高さから外れすぎない
        let wild = UiaBlock { hints: vec![Some(LineHint { bounds: r, geometry: None, x_height: 40.0 })], ..plain };
        assert!((em_px(&wild, 1.0) - 21.0).abs() < 0.01);
        // 上下を広げるのは上下だけ
        assert_eq!(
            taller(Rect { x: 10, y: 10, w: 50, h: 10 }, Rect { x: 0, y: 6, w: 80, h: 20 }),
            Rect { x: 10, y: 6, w: 50, h: 20 }
        );
    }

    #[test]
    fn an_ocr_box_does_not_grow_over_an_icon_of_another_darkness() {
        // 明るい地に黒い「字」（x 10..60）と、すぐ右（間 5 px）に茶色のアイコン（x 65..85）
        let (w, h) = (120usize, 30usize);
        let mut px = vec![220u8; w * h * 4];
        for y in 8..22 {
            for x in (10..60).filter(|x| x % 5 < 2) {
                px[(y * w + x) * 4..(y * w + x) * 4 + 3].copy_from_slice(&[30, 30, 30]);
            }
            for x in 65..85 {
                px[(y * w + x) * 4..(y * w + x) * 4 + 3].copy_from_slice(&[70, 110, 150]);
            }
        }
        assert_eq!(extend_right(&px, w, (10, 6, 60, 24), 9, w), (10, 6, 60, 24));
    }

    /// 白地に濃い灰の「字」（x 10..60）を置いた絵と、色を置く手
    fn text_row(w: usize, h: usize) -> (Vec<u8>, impl Fn(&mut [u8], usize, usize, [u8; 3])) {
        let mut px = vec![255u8; w * h * 4];
        let put = move |px: &mut [u8], x: usize, y: usize, rgb: [u8; 3]| {
            px[(y * w + x) * 4..(y * w + x) * 4 + 3].copy_from_slice(&[rgb[2], rgb[1], rgb[0]]);
        };
        for y in 8..22 {
            for x in (10..60).filter(|x| x % 5 < 2) {
                put(&mut px, x, y, [62, 62, 62]);
            }
        }
        (px, put)
    }

    /// 行の終わりの絵文字（2026-12-22: 「Thanks for your help everyone 🙏🔥」の絵文字を、読み落とした語とみなして
    /// 消していた）。絵の外側が字に近い濃さでも、字の続きに数えない
    #[test]
    fn an_ocr_box_does_not_grow_over_an_emoji_with_pixels_as_dark_as_the_text() {
        let (w, h) = (160usize, 30usize);
        let (mut px, put) = text_row(w, h);
        // 炎のような丸（径 20）: 外は赤橙（字に近い濃さ）、中は黄。2 つ続く
        for left in [68usize, 92] {
            for y in 5..25 {
                for x in left..left + 20 {
                    let (dx, dy) = (x as f32 - left as f32 - 9.5, y as f32 - 14.5);
                    match dx * dx + dy * dy {
                        r if r <= 30.0 => put(&mut px, x, y, [255, 200, 60]),
                        r if r <= 100.0 => put(&mut px, x, y, [225, 60, 40]),
                        _ => {}
                    }
                }
            }
        }
        assert_eq!(extend_right(&px, w, (10, 6, 60, 24), 9, w), (10, 6, 60, 24));
    }

    /// 読み落とした語が色の付いたリンクでも、今までどおり広げる（色が違うだけでは絵文字にしない）
    #[test]
    fn an_ocr_box_still_grows_over_a_missed_word_in_another_colour() {
        let (w, h) = (160usize, 30usize);
        let (mut px, put) = text_row(w, h);
        // 青い語（x 66..90）: 縦線と、つながった字（線の間に横棒）。縁は地との間の色
        for y in 8..22 {
            for x in 66..90 {
                match (x - 66) % 6 {
                    0 | 1 => put(&mut px, x, y, [20, 80, 200]),
                    2 => put(&mut px, x, y, [138, 168, 228]),
                    _ if y == 8 || y == 14 => put(&mut px, x, y, [20, 80, 200]),
                    _ => {}
                }
            }
        }
        assert_eq!(extend_right(&px, w, (10, 6, 60, 24), 9, w), (10, 6, 90, 24));
    }

    /// ClearType の太い字は、縦線の左右の縁が赤・青ににじむ（2026-12-22: IntelliJ の「view the file at C:\\Users…」の
    /// 「C」を絵文字とみなし、手前で止まった）。にじみは色の数に入れない
    #[test]
    fn an_ocr_box_still_grows_over_bold_letters_with_colour_fringes() {
        let (w, h) = (160usize, 30usize);
        let (mut px, put) = text_row(w, h);
        // 太い「E」のような字（幅 12）を 2 つ: 縦線 2 px と横棒 3 本。左の縁は赤く、右の縁は青くにじむ
        for left in [68usize, 84] {
            for y in 6..24 {
                let bar = matches!(y, 6..=9 | 13..=16 | 20..=23);
                for x in left..left + 12 {
                    match x - left {
                        0 => put(&mut px, x, y, [230, 140, 70]),
                        1..=2 => put(&mut px, x, y, [62, 62, 62]),
                        3 if !bar => put(&mut px, x, y, [70, 140, 230]),
                        11 if bar => put(&mut px, x, y, [70, 140, 230]),
                        _ if bar => put(&mut px, x, y, [62, 62, 62]),
                        _ => {}
                    }
                }
            }
        }
        assert_eq!(extend_right(&px, w, (10, 6, 60, 24), 9, w), (10, 6, 96, 24));
    }

    #[test]
    fn an_ocr_box_grows_over_a_last_word_that_the_ocr_missed() {
        // 白地に黒い「字」: 行の箱は x 10..60、読み落とした語が x 66..80（間 6 px）、離れた別の物が x 120..130
        let (w, h) = (160usize, 30usize);
        let mut px = vec![255u8; w * h * 4];
        for y in 8..22 {
            for x in (10..60).chain(66..80).chain(120..130) {
                if x % 3 != 0 {
                    px[(y * w + x) * 4..(y * w + x) * 4 + 3].copy_from_slice(&[20, 20, 20]);
                }
            }
        }
        let bx = (10, 6, 60, 24);
        assert_eq!(extend_right(&px, w, bx, 9, w), (10, 6, 80, 24), "語の間くらいなら広げ、離れた物の手前で止める");
        assert_eq!(extend_right(&px, w, bx, 3, w), bx, "間が広ければ広げない");
        assert_eq!(extend_right(&px, w, bx, 9, 70), (10, 6, 69, 24), "隣の文字の箱の手前まで（69 は字の間の空き）");
    }

    #[test]
    fn alignment_comes_from_the_lines() {
        let ocr = |lines: Vec<Rect>| UiaBlock { ocr: true, lines, font: None, ..line("x", Rect::default()) };
        let at = |cx: i32, w: i32, y: i32| Rect { x: cx - w / 2, y, w, h: 36 };
        // 中央揃えの対話 2 行・左揃えの段落 2 行・右揃えの 2 行
        let dialogue = ocr(vec![at(960, 1500, 800), at(960, 1460, 840)]);
        assert_eq!(align_of(&dialogue, &[]), Align::Center);
        let left = ocr(vec![Rect { x: 100, y: 0, w: 900, h: 36 }, Rect { x: 101, y: 40, w: 500, h: 36 }]);
        assert_eq!(align_of(&left, &[]), Align::Left);
        let right = ocr(vec![Rect { x: 100, y: 0, w: 900, h: 36 }, Rect { x: 500, y: 40, w: 500, h: 36 }]);
        assert_eq!(align_of(&right, &[]), Align::Right);
        // 1 行目だけ字下げした両端揃えの本文: 最後の短い行が見えていなくても左。行ごとに左端が違えば右揃え
        let book = |xs: [i32; 3]| ocr(xs.iter().zip([0, 40, 80]).map(|(&x, y)| Rect { x, y, w: 1000 - x, h: 36 }).collect());
        assert_eq!(align_of(&book([130, 100, 101]), &[]), Align::Left);
        assert_eq!(align_of(&book([130, 100, 400]), &[]), Align::Right);
        assert_eq!(align_of(&book([600, 100, 101]), &[]), Align::Right);
        // 対話の下の短い 1 行（Health-20）: すぐ上の行と中心がそろうので中央。離れていれば左
        let short = ocr(vec![at(960, 150, 880)]);
        assert_eq!(align_of(&short, &dialogue.lines), Align::Center);
        assert_eq!(align_of(&ocr(vec![at(960, 150, 1100)]), &dialogue.lines), Align::Left);
        // UIA の 1 行は左のまま
        let uia = UiaBlock { lines: vec![at(960, 150, 880)], ..line("x", Rect::default()) };
        assert_eq!(align_of(&uia, &dialogue.lines), Align::Left);
        let achievements = ocr(vec![at(959, 308, 610)]);
        let neighbours = [at(958, 162, 507), at(960, 165, 713)];
        assert_eq!(align_of(&achievements, &neighbours), Align::Center);
        let left_list = neighbours.map(|r| Rect { x: 805, ..r });
        assert_eq!(align_of(&achievements, &left_list), Align::Left);
        assert_eq!(align_of(&achievements, &[neighbours[0]; 2]), Align::Left);
    }

    #[test]
    fn room_respects_the_switches_and_buttons() {
        let b = line("Settings", Rect { x: 100, y: 100, w: 80, h: 20 });
        let off = Options { fit: Fit { extend: false, wrap: false, ..Fit::default() }, ..Options::default() };
        assert_eq!(room(&b, FRAME, 1.0, &[], &off), (0, 0));
        let button = UiaBlock { role: "button", ..b.clone() };
        assert_eq!(room(&button, FRAME, 1.0, &[], &Options::default()), (0, 0));
    }

    #[test]
    fn normal_candidates_respect_extent_switches_when_moving() {
        let source = Rect { x: 100, y: 100, w: 80, h: 20 };
        let b = line("Settings", source);
        let grab = |_| None;
        let visible = |_| true;
        for extend in [false, true] {
            for wrap in [false, true] {
                let opts = Options { fit: Fit { extend, wrap, ..Fit::default() }, ..Options::default() };
                let input = Input {
                    block: &b,
                    ja: "設定",
                    frame: FRAME,
                    scale: 1.0,
                    web: false,
                    obstacles: &[source],
                    occupied: &[source],
                    // 前回の大きな箱も、切り替えたあとの設定を守る。
                    previous: Some(Rect { x: 200, y: 200, w: 200, h: 100 }),
                    family: None,
                    options: &opts,
                    tries: 0,
                    grab: &grab,
                    visible: &visible,
                };
                let candidates = normal_candidates(&input);
                assert!(!candidates.is_empty(), "移動は許す: extend={extend} wrap={wrap}");
                assert!(candidates.iter().all(|r| !intersects(*r, source)));
                assert!(candidates.iter().all(|r| extend || r.w <= source.w));
                assert!(candidates.iter().all(|r| wrap || r.h <= source.h));
                assert_eq!(candidates.iter().any(|r| r.w > source.w), extend);
                assert_eq!(candidates.iter().any(|r| r.h > source.h), wrap);
            }
        }
    }

    #[test]
    fn alpha_bounds_ignores_transparent_padding() {
        let mut px = vec![0u8; 8 * 6 * 4];
        for y in 2..5 {
            for x in 3..6 {
                px[(y * 8 + x) * 4 + 3] = 255;
            }
        }
        assert_eq!(alpha_bounds(&px, 8, 6), Some((3, 2, 6, 5)));
        assert_eq!(alpha_bounds(&vec![0; 8 * 6 * 4], 8, 6), None);
    }

    #[test]
    fn normal_candidates_use_a_wide_subtitle_lane_without_covering_labels() {
        let frame = Rect { x: 0, y: 0, w: 1600, h: 900 };
        let source = Rect { x: 140, y: 612, w: 1320, h: 37 };
        let health_money = Rect { x: 650, y: 680, w: 300, h: 32 };
        let shown_elsewhere = Rect { x: 700, y: 755, w: 200, h: 32 };
        let b = UiaBlock { ocr: true, font: None, ..line("A long subtitle", source) };
        let opts = Options::default();
        let grab = |_| None;
        let visible = |_| true;
        let input = Input {
            block: &b,
            ja: "長い字幕の翻訳です。体力やお金の表示とは別の空き領域に収めます。",
            frame,
            scale: 1.0,
            web: false,
            obstacles: &[source, health_money],
            occupied: &[shown_elsewhere],
            previous: None,
            family: None,
            options: &opts,
            tries: 0,
            grab: &grab,
            visible: &visible,
        };
        let candidates = normal_candidates(&input);
        assert!(!candidates.is_empty());
        assert!(candidates.iter().all(|r| !intersects(*r, health_money) && !intersects(*r, shown_elsewhere)));
        let best = candidates[0];
        assert!(
            best.w >= source.w && (best.y * 2 + best.h - (source.y * 2 + source.h)).abs() <= source.h,
            "字幕帯の横幅と原位置の近さを先に使う: {best:?}"
        );
    }

    #[test]
    fn blocks_cut_by_the_view_wait_until_fully_visible() {
        let paint = Paint::new().unwrap();
        let b = UiaBlock {
            clip: Some(Rect { x: 0, y: 0, w: 800, h: 110 }),
            ..line("Settings", Rect { x: 100, y: 100, w: 80, h: 20 })
        };
        let opts = Options::default();
        let grab = |_: Rect| -> Option<Vec<u8>> { panic!("切れているブロックは取り込まない") };
        let visible = |_: Rect| true;
        let input = Input {
            block: &b,
            ja: "設定",
            frame: FRAME,
            scale: 1.0,
            web: false,
            obstacles: &[],
            occupied: &[],
            previous: None,
            family: None,
            options: &opts,
            tries: 0,
            grab: &grab,
            visible: &visible,
        };
        let m = paint.block(&input).err().unwrap();
        assert_eq!((m.miss, m.code), (Miss::Later, "cut_by_view"));
    }

    #[test]
    fn a_label_is_painted_from_the_grabbed_pixels() {
        // 白地に黒い縦線の「文字」（UIA の 12pt の 1 行）。取り込みは渡した絵から切り出す
        let paint = Paint::new().unwrap();
        let b = line("Settings", Rect { x: 100, y: 100, w: 80, h: 20 });
        let screen = |r: Rect| -> Option<Vec<u8>> {
            let mut px = vec![255u8; (r.w * r.h * 4) as usize];
            for y in 0..r.h {
                for x in 0..r.w {
                    let (sx, sy) = (r.x + x, r.y + y);
                    if (100..180).contains(&sx) && (103..117).contains(&sy) && sx % 3 == 0 {
                        px[((y * r.w + x) * 4) as usize..((y * r.w + x) * 4 + 3) as usize].copy_from_slice(&[0, 0, 0]);
                    }
                }
            }
            Some(px)
        };
        let visible = |_: Rect| true;
        let opts = Options::default();
        let input = Input {
            block: &b,
            ja: "設定",
            frame: FRAME,
            scale: 1.0,
            web: false,
            obstacles: &b.lines,
            occupied: &[],
            previous: None,
            family: None,
            options: &opts,
            tries: 0,
            grab: &screen,
            visible: &visible,
        };
        let r = paint.block(&input).unwrap();
        assert!(r.region.x < 100 && r.region.y < 100 && r.region.x + r.region.w > 180);
        assert_eq!(r.pixels.len(), (r.region.w * r.region.h * 4) as usize);
        assert!(r.painted.pixels.chunks(4).any(|p| p[3] != 0), "何も描いていない");
        // 短い訳は元の箱の中に収まる: 伸ばしていない（手前の層にも置かない）
        assert!(!r.top, "{}", r.painted.fit);
        assert!(r.painted.fit.contains("down=false"), "{}", r.painted.fit);
    }

}
