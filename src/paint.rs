//! 描く係（docs/architecture-next.md §5.7、M2）: 訳す単位 1 つ（今はブロック）を、取り込んだ窓の絵の上に描く。
//!
//! - 読み取りの状態（出している訳・翻訳の待ち・諦めたブロック・試した回数）は持たない。要るものは `Input` で受け取り、
//!   描けなかったときは理由の符号と説明を付けて返す（記録・諦める・数え直すのは読み取りの係: pipeline.rs）
//! - 中身: 伸ばしてよい所を決める（`room`）→ 消す範囲と取り込む範囲を決める → 取り込む → 消して詰めて描く
//!   （look::render::Painter）。吹き出しの絵と置き場所（`note`）もここ
//! - あとで「割り付け」「背景を作る」「和文を描く」の 3 つに分ける（architecture-next §5.7）

use crate::geom::{clip, expand, relative, Rect};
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
    /// 取り込んだときの画素（あとで背景が変わったかを確かめる）
    pub pixels: Vec<u8>,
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

impl Paint {
    pub fn new() -> Result<Self, String> {
        Ok(Self { painter: Painter::new().map_err(|e| format!("描画の準備ができません: {e}"))? })
    }

    /// 待ちの線など、形の決まった小さな絵を描くとき用。
    pub fn painter(&self) -> &Painter {
        &self.painter
    }

    /// 1 ブロックを描く（取り込み → 消す → 詰める → 描く）。縮める・行を増やす・右へ伸ばす・下へ伸ばすは、
    /// 描くときに 1 回で同時に探す（look::render）。ここでは伸ばしてよい所まで取り込んで渡す。
    pub fn block(&self, i: &Input) -> Result<Rendered, Missed> {
        let (spill, right) = room(i.block, i.frame, i.scale, i.obstacles, i.options);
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
        let (standard, region) = if face {
            let r = expand(own, -((2.0 * scale).round() as i32));
            (clip(r, area), clip(Rect { w: r.w + right, h: r.h + spill, ..r }, area))
        } else {
            let r = Rect { x: own.x - pad, y: own.y - up, w: own.w + 2 * pad, h: own.h + up + down };
            let wide_down = if spill > 0 { pad + spill } else { down };
            (clip(r, area), clip(Rect { w: r.w + right, h: own.h + up + wide_down, ..r }, area))
        };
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
        let (inner, mut layout) = if is_doc {
            (rel(bounds), rel(text_box))
        } else {
            let o = rel(own);
            let margin = if face { 0 } else { o.0.min(o.1).min(w - o.2).min(h - o.3).max(1) };
            let Some(ink) = render::ink_box(&pixels, w, h, margin, 3) else {
                // 何回やっても見つからなければ、その場には描かず吹き出しで見せる
                let n = i.tries + 1;
                let miss = if n >= 3 { Miss::NoFit } else { Miss::Later };
                return Err(Missed::new(miss, "no_ink_box", "部品の中に文字の箱が見つからない", format!("tries={n}")));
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
        // はみ出してよい分だけ、和文を置く箱を下に伸ばす（取り込んだ範囲まで）
        let spill_px = if spill > 0 { (spill as usize).min(h.saturating_sub(layout.3)) } else { 0 };
        layout.3 += spill_px;
        let right_px = if right > 0 { (right as usize).min(w.saturating_sub(layout.2)) } else { 0 };
        layout.2 += right_px;
        // 文字の行の箱（消す処理は、これに触れる文字の塊だけを消す）。文書の段落と OCR は行の矩形（OCR は消す
        // 範囲と同じく上下に広げる）、部品は画素から決めた文字の箱
        let boxes: Vec<_> = if is_doc {
            b.lines
                .iter()
                .map(|l| {
                    let (up, down) =
                        if b.ocr { ((0.08 * l.h as f32) as i32, (0.3 * l.h as f32) as i32) } else { (0, 0) };
                    rel(Rect { y: l.y - up, h: l.h + up + down, ..*l })
                })
                .collect()
        } else {
            vec![inner]
        };
        let src = Source {
            pixels: &pixels,
            w,
            h,
            inner,
            boxes: &boxes,
            analysis: rel(standard),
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
            size: i.options.scale,
            shrink: Some(i.options.fit).filter(|f| f.shrink).map(|f| f.min_scale),
            spill: spill_px,
            spill_right: right_px,
            scale,
            web: i.web,
        };
        // 描画の不具合で読み取りのスレッドごと止まらないように、この 1 ブロックだけ諦める
        let painted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.painter.paint(&src, i.ja)))
            .unwrap_or_else(|_| {
                Err(windows::core::Error::new(windows::core::HRESULT(0x8000FFFFu32 as i32), "描画の途中で落ちた"))
            });
        match painted {
            Ok(Some(painted)) => {
                let top = painted.spilled;
                Ok(Rendered { painted, region, pixels, top })
            }
            Ok(None) => {
                let detail = format!("room_right={right_px} room_down={spill_px} ja_chars={}", i.ja.chars().count());
                Err(Missed::new(Miss::NoFit, "no_fit", "縮めても・伸ばしても入らない（吹き出しか英語のまま）", detail))
            }
            Err(e) => Err(Missed::new(Miss::Fail, "paint_error", "", e.to_string())),
        }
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

/// ブロックの文字の大きさ（em の物理 px）: UIA の pt があればそれ、OCR なら行の高さから、部品なら矩形の高さから。
pub fn em_px(b: &UiaBlock, scale: f32) -> f32 {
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
        }
    }

    const FRAME: Rect = Rect { x: 0, y: 0, w: 800, h: 600 };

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
    fn room_respects_the_switches_and_buttons() {
        let b = line("Settings", Rect { x: 100, y: 100, w: 80, h: 20 });
        let off = Options { fit: Fit { extend: false, wrap: false, ..Fit::default() }, ..Options::default() };
        assert_eq!(room(&b, FRAME, 1.0, &[], &off), (0, 0));
        let button = UiaBlock { role: "button", ..b.clone() };
        assert_eq!(room(&button, FRAME, 1.0, &[], &Options::default()), (0, 0));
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
        assert!(r.painted.fit.ends_with("down=false"), "{}", r.painted.fit);
    }
}
