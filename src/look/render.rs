//! 1 ブロックを「元の文字を消し → 書式を推し量り → 和文を詰め → 描く」までやって、画素にする。
//!
//! 読み取りのスレッドで動く（オーバーレイのスレッドは画素を貼るだけ）。画面には出さない D2D の
//! ビットマップに描いて、CPU に読み戻す。手順と数値は調査 A（docs/handoff/look/report.md）のとおり。

use windows::core::HSTRING;
use windows::core::{Interface, Result};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL,
    DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_METRICS, DWRITE_WORD_WRAPPING_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows_numerics::{Matrix3x2, Vector2};

use super::block::{self, Block};
use super::erase::{self, Bx, Rgb};
use super::ground::{self, Recipe, Shape};
use super::outline;
use super::style;
use super::typeset::{self, Align, Style};
use crate::uia::Font;

/// 描く材料。座標はすべて `pixels`（取り込んだ範囲）の中の px。
pub struct Source<'a> {
    /// 取り込んだ範囲の BGRA（上から下）
    pub pixels: &'a [u8],
    pub w: usize,
    pub h: usize,
    /// 元の文字の箱（この外側に消すための余白がある）
    pub inner: Bx,
    /// 文字の行の箱（取り込んだ範囲の座標）。消すのは、これに触れる文字の塊だけ（部品の箱に入ったアイコン・枠は
    /// 残す）。空なら inner
    pub boxes: &'a [Bx],
    /// 背景と書式を推し量る範囲（文字の箱 + 余白。右・下へ伸ばしてよい所は含めない）
    pub analysis: Bx,
    /// 和文を置いてよい箱（ボタンなら面いっぱい。ふつうは inner と同じか、それより広い）
    pub layout: Bx,
    /// 元の組版箱の高さ。移設・上下の消去余白を足す前の値を、字の大きさの推定に使う。
    pub source_height: usize,
    /// 原文の箱とは別に決めた空き領域へ置く。基線もこの箱の中に収める。
    pub placed: bool,
    /// 和文の全角高さを英字の見かけの高さへ寄せる。
    pub match_original_size: bool,
    /// 元の字の画素の高さの、和文の em に対する比（`lang::ink_em`: 英字は 0.71、ハングル・漢字は 0.92）。画素から見立てる
    /// 字の大きさをこれで割る（中国語・韓国語の字を英字の比で見ると、和文が 3 割大きくなる）
    pub ink_em: f32,
    /// 元の行数
    pub lines: usize,
    /// UIA の書体（あれば優先）と文字色（COLORREF）
    pub font: Option<&'a Font>,
    pub fg: Option<u32>,
    pub align: Align,
    /// 画面の拡大率（150% なら 1.5）
    pub scale: f32,
    /// Web ページか（和文の書体の選び方が変わる）
    pub web: bool,
    /// 本文の段落（行いっぱいに詰め、行数が減っても上に揃える）
    pub paragraph: bool,
    /// OCR で読んだ文字（縁取りがあり得るのはこれだけ: ゲームの字幕など）
    pub ocr: bool,
    /// 訳文の縁取りの設定（`outline`。決まりは look/outline.rs）
    pub outline: crate::panel::Outline,
    /// 1 行の文: 右の空いている所まで和文がはみ出してよい（取り込んだ範囲の右端まで）
    pub grow_right: bool,
    /// 訳の文字の大きさ（元の文字に対する比率。操作パネルで変える。1.0 が標準）
    pub size: f32,
    /// 縮めてよい下限（元の文字に対する倍率）。None なら縮めない（設定の大きさのまま）
    pub shrink: Option<f32>,
    /// 和文を置く箱のうち、元の文字の箱より下にはみ出してよい分（px。下の空いている所まで）。
    /// 使ったときは、はみ出した所を地の色で塗る
    pub spill: usize,
    /// 和文を置く箱のうち、右にはみ出してよい分（px。右の空いている所まで）
    pub spill_right: usize,
    /// 和文を置く箱のうち、左にはみ出してよい分（px）。枠を見つけて中央揃えか確かめ、中央・右揃えの訳を左へ広げ、
    /// 枠の中へずらして収めるのに使う
    pub spill_left: usize,
    /// 割り付けの手ごとの重み（設定の優先度。typeset::Weights）
    pub weights: typeset::Weights,
    /// 揃えが分かっている（2 行以上・ボタン・左端のそろった仲間の行がある）。分からない 1 行だけ、枠の真ん中にあれば
    /// 中央揃えとみなす
    pub align_known: bool,
    /// ほかの行の文字の箱（取り込んだ範囲の座標）。地を不透明にしない（隣の行の英語を描き戻さない）
    pub keep_out: &'a [Bx],
    /// 訳を横へ広げてよい左右の端（先に置いた訳の手前まで。取り込んだ範囲の座標、無ければ 0 と `w`）
    pub between: (usize, usize),
    /// 地の形（四角・柔らかい縁・刷毛。architecture-next §17.2）と、刷毛の揺らぎの種
    pub shape: Shape,
    pub seed: u64,
    /// どの手でも入らないとき、いちばん小さく詰めて、はみ出してでもその場に描く（パネルの「その場に描く」）
    pub force: bool,
    /// 仲間の見た目（設計 review §8.3）: 同じ一覧の訳の、字の大きさ（元の字の em、px）と太さ。UIA の大きさが無い訳だけに使う
    pub family: Option<(f32, i32)>,
}

/// 描き上がった画素（premultiplied BGRA、上から下）。訳のブロックは 2 つの層: 和文（`pixels`、透明な地に字だけ）と
/// 地（`ground`、元の字を隠す。architecture-next §17.2）。ほかの絵（吹き出し・待ちの線）は `pixels` だけ。
pub struct Painted {
    pub w: u32,
    pub h: u32,
    pub pixels: Vec<u8>,
    /// 地の層（`pixels` と同じ大きさ。空なら無し）
    pub ground: Vec<u8>,
    /// 地を作り直すのに要る物（訳のブロックだけ）
    pub recipe: Option<Recipe>,
    /// 元の文字の箱の外（右・下）まで和文を伸ばして描いた（ほかの訳より手前に置く）
    pub spilled: bool,
    /// どう割り付けたか（判定の記録に残す: 倍率・行数・右へ伸ばした em・下へはみ出したか）
    pub fit: String,
    /// 画素から見立てた元の字の大きさ（em、px）と太さ（仲間に使う。UIA の大きさが分かる訳・ブロック以外の絵では None）
    pub look: Option<(f32, i32)>,
    /// 元の字の画素（w x h、1 = 字。消したマスクのうち、字の色に近い所。縁の混ざった画素は入れない）。
    /// あとで「字が変わったか」をここだけで比べる（間の地の揺れでは隠さない）。ブロック以外の絵では空
    pub ink: Vec<u8>,
}

/// 1 つの訳の置き場所をいくつも試す間、消した字と書式の見立てを取っておく入れ物。原文の周りの画素と行の箱が前の試みと
/// 同じなら（取り込んだ範囲の中の位置は違ってよい）、消す処理からやり直さない。大きな塊では、この 2 つが 1 回 100 ms を
/// 超え、置き場所の数だけくり返していた（2026-12-25 の図の斜めの文。702×207 px の塊を 6 回）。
#[derive(Default)]
pub struct Studies {
    cached: std::cell::RefCell<Option<std::rc::Rc<Study>>>,
    tight_erase: bool,
}

struct Study {
    /// 見立てた材料: 推し量る範囲の絵・文字の箱・行の箱・高さを測る箱・はみ出しの幅・OCR の読みか
    img: Rgb,
    inner: Bx,
    boxes: Vec<Bx>,
    line_boxes: Vec<Bx>,
    near: usize,
    ocr: bool,
    cleared: erase::Cleared,
    /// 陰影のついたボタンの面なら、行間の画素から取り直した色の差
    gap_colour: [f32; 3],
    style: style::TextStyle,
}

/// 割り付けの費用（typeset::fit の費用に足す）。縮小は 12 x (1 − 倍率)、元より増えた行は 1 行 1.5 なので、
/// 0.9 倍に縮める（1.2）≒ 横へ 3 em 広げる ≒ 下へ 1 行増やす（1.5 + 0.5）≒ 左揃えの文を 0.6 em ずらす ≒ 中央揃えの
/// 文を 4 em ずらす くらいの釣り合い。それぞれに設定の優先度の重み（typeset::Weights）を掛ける。
/// 元の箱より横へ 1 em 広げるごと（1 行の文は 0.4 倍）
const WIDEN_COST: f32 = 0.4;
/// 元の文字の箱より下へはみ出した 1 行ごと
const DOWN_COST: f32 = 0.5;
/// 中央揃えの文を、元の中心から 1 em ずらすごと（枠の端に近い見出しを、枠の中へ寄せる）
const SHIFT_COST_CENTRE: f32 = 0.3;
/// 左・右揃えの文を、元の端から 1 em ずらすごと（隣の項目と端がそろわなくなる。1.0 では、手がかりの一覧で 0.97 倍に
/// 縮める代わりに項目を 5 px 左へずらし、一覧の左端がそろわなくなった）
const SHIFT_COST_EDGE: f32 = 2.0;
/// 「その場に表示」で、枠の外へ 1 em（下へは 1 行）はみ出すごと。枠の中に入る手があれば使わない
const OVERFLOW_COST: f32 = 2.0;
/// 和字は em のほぼ全高を使い、欧文の cap 高より大きく見える。原字サイズ優先では、この差を
/// 実際の原字より少し小さめに補正して、狭い HUD・会話欄でも組版の余白を残す。
const MATCH_ORIGINAL_SIZE: f32 = 0.72;

fn japanese_em(em: f32, size: f32, match_original_size: bool) -> f32 {
    em * size.clamp(0.6, 1.5) * if match_original_size { MATCH_ORIGINAL_SIZE } else { 1.0 }
}

/// Convert the panel's source-relative minimum into a fraction of the chosen
/// Japanese size. A floor above that size disables further shrinking.
pub(crate) fn fit_floor(source_em: f32, chosen_em: f32, minimum: Option<f32>) -> f32 {
    minimum.map_or(1.0, |m| (m * source_em / chosen_em).min(1.0))
}

/// 枠の縁: 文字の行の高さ（`rows`）で、文字の端の列 `from` から外へ（`right` なら右、でなければ左へ）なぞり、地から
/// 外れた最初の列（欄の縁・隣の文字・アイコン）。`img` は元の字を消した絵（字の縁の画素も地で埋めてある）。
/// - 地は行ごとに、文字のすぐ外の画素から始める。少しずつ変わる地（グラデーション）は追いかける（隣の列との差が
///   小さい間は基準を動かす）。基準から 3 つの色の差の和が 48 を超えたら縁。追いかけても、始めの色から 144 を超えて
///   離れたら縁（ぼかした縁・影を、地のグラデーションとして越えない）
/// - 基準から 48 を超えても、隣の列との段差（12 以上）の合計が 24 までなら縁としない。消し残った字のうすい縁や
///   ざらつきの段差 1 つで基準が止まり、そのあと地がなだらかに変わった分まで段差に数えていた（光のにじむ地）
/// - 取り込みの端まで地なら `edge` は None（枠が見えない）
/// - 文字のすぐ外の画素の多くが、文字の地 `bg` と大きく違えば（文字が縁に接している）、すぐ外を縁とする
fn face_edge(img: &Rgb, (y0, y1): (usize, usize), from: usize, right: bool, bg: [f32; 3]) -> Reach {
    let (y0, y1) = (y0.min(img.h), y1.min(img.h));
    let cut = y1.saturating_sub(y0) / 10;
    let lanes: Vec<usize> = (y0 + cut..y1.saturating_sub(cut)).collect();
    let first = if right { from + 1 } else { from.wrapping_sub(1) };
    if lanes.is_empty() || first >= img.w {
        return Reach::default();
    }
    let start: Vec<[f32; 3]> = lanes.iter().map(|&y| img.at(first, y)).collect();
    let next = |x: usize| if right { (x + 1 < img.w).then_some(x + 1) } else { x.checked_sub(1) };
    scan(start, bg, first, next, |x, k| img.at(x, lanes[k]))
}

/// 枠の下の縁: 列 `x0..x1` で、行 `from` から下へなぞり、地から外れた最初の行（決まりは `face_edge` と同じ）。
fn face_edge_down(img: &Rgb, (x0, x1): (usize, usize), from: usize, bg: [f32; 3]) -> Option<usize> {
    let x1 = x1.min(img.w);
    let first = from + 1;
    if x0 >= x1 || first >= img.h {
        return None;
    }
    let start: Vec<[f32; 3]> = (x0..x1).map(|x| img.at(x, first)).collect();
    scan(start, bg, first, |y| (y + 1 < img.h).then_some(y + 1), |y, k| img.at(x0 + k, y)).edge
}

/// 文字の端から外へなぞった結果。
#[derive(Clone, Copy, Default)]
struct Reach {
    /// 枠の縁（見えなければ None）
    edge: Option<usize>,
    /// 地の色が、文字のそばの色から離れた最初の列（なだらかな陰影の途中も含む。縁より遠くはならない）
    shade: Option<usize>,
}

/// `face_edge` のなぞり方: 筋 `k` ごとの基準 `refs` から始め、`next` で 1 列（行）ずつ進めて `at(位置, k)` と比べる。
fn scan(
    mut refs: Vec<[f32; 3]>,
    bg: [f32; 3],
    first: usize,
    next: impl Fn(usize) -> Option<usize>,
    at: impl Fn(usize, usize) -> [f32; 3],
) -> Reach {
    let diff = |a: [f32; 3], b: [f32; 3]| (0..3).map(|k| (a[k] - b[k]).abs()).sum::<f32>();
    if refs.iter().filter(|r| diff(**r, bg) > 72.0).count() * 2 > refs.len() {
        return Reach { edge: Some(first), shade: Some(first) };
    }
    let start = refs.clone();
    // 筋ごとの、1 つ前の画素と、基準が止まってからの段差の合計（色ごと。上がって戻れば消える）
    let mut last = refs.clone();
    let mut steps = vec![[0.0f32; 3]; refs.len()];
    let mut shade = None;
    let mut pos = first;
    while let Some(to) = next(pos) {
        pos = to;
        for (k, r) in refs.iter_mut().enumerate() {
            let p = at(pos, k);
            let d = diff(p, *r);
            let before = std::mem::replace(&mut last[k], p);
            if d < 12.0 {
                *r = p;
                steps[k] = [0.0; 3];
            } else if diff(p, before) >= 12.0 {
                (0..3).for_each(|c| steps[k][c] += p[c] - before[c]);
            }
            let (moved, gone) = (d > 48.0, diff(p, start[k]) > 144.0);
            if moved || gone {
                shade = shade.or(Some(pos));
            }
            if moved && diff(steps[k], [0.0; 3]) > 24.0 || gone {
                return Reach { edge: Some(pos), shade };
            }
        }
    }
    Reach { edge: None, shade }
}

/// 絵 `img` の `b`（x0, y0, x1, y1）の部分。はみ出す分は詰める。
fn crop(img: &Rgb, (x0, y0, x1, y1): Bx) -> Rgb {
    let (x1, y1) = (x1.min(img.w), y1.min(img.h));
    let (x0, y0) = (x0.min(x1), y0.min(y1));
    let px = (y0..y1).flat_map(|y| (x0..x1).map(move |x| (x, y))).map(|(x, y)| img.at(x, y)).collect();
    Rgb { w: x1 - x0, h: y1 - y0, px }
}

pub struct Painter {
    ctx: ID2D1DeviceContext,
    dw: IDWriteFactory,
    _d3d: ID3D11Device,
}

/// 消した絵の座標 (x, y) の地の面の色。絵の外（伸ばした先）では、面をそのまま延ばす。
fn ground_at(img: &Rgb, cleared: &erase::Cleared, gap_colour: [f32; 3], x: i32, y: i32) -> [f32; 3] {
    if let Some(face) = &cleared.face {
        let (x0, y0, x1, y1) = face.area;
        if (x0 as i32..x1 as i32).contains(&x) && (y0 as i32..y1 as i32).contains(&y) {
            return face.fill_colour(x as usize, y as usize, gap_colour, |u, v| img.at(u, v));
        }
    }
    let plane = &cleared.plane;
    [0, 1, 2].map(|k| plane[k][0] + plane[k][1] * x as f32 + plane[k][2] * y as f32)
}

impl Study {
    fn ground_at(&self, x: i32, y: i32) -> [f32; 3] {
        ground_at(&self.img, &self.cleared, self.gap_colour, x, y)
    }
}

impl Studies {
    pub fn new(tight_erase: bool) -> Self {
        Self { tight_erase, ..Self::default() }
    }

    /// 絵 `img` の行の箱 `boxes` の字を消し、書式を見立てる。前と同じ材料なら、前の結果を返す。
    fn of(
        &self,
        img: Rgb,
        inner: Bx,
        boxes: Vec<Bx>,
        line_boxes: Vec<Bx>,
        near: usize,
        ocr: bool,
    ) -> std::rc::Rc<Study> {
        if let Some(s) = self.cached.borrow().as_ref() {
            if (s.img.w, s.img.h, s.inner, s.near, s.ocr) == (img.w, img.h, inner, near, ocr)
                && s.boxes == boxes
                && s.line_boxes == line_boxes
                && s.img.px == img.px
            {
                return s.clone();
            }
        }
        let cleared = if self.tight_erase && !line_boxes.is_empty() {
            erase::clear_tight(&img, inner, &line_boxes, near)
        } else {
            erase::clear_lines(&img, inner, &boxes, near, ocr)
        };
        let gap_colour = cleared.face.as_ref().map_or([0.0; 3], |f| f.gap_correction(|x, y| img.at(x, y)));
        let style = style::estimate_lines(&img, &cleared.ink, inner, &line_boxes, |x, y| {
            ground_at(&img, &cleared, gap_colour, x as i32, y as i32)
        });
        let study = std::rc::Rc::new(Study { img, inner, boxes, line_boxes, near, ocr, cleared, gap_colour, style });
        *self.cached.borrow_mut() = Some(study.clone());
        study
    }
}

impl Painter {
    pub fn new() -> Result<Self> {
        // KASANE_WARP=1 なら CPU の描き手だけ（crate::gfx::warp）
        let d3d = if crate::gfx::warp() {
            create_d3d(D3D_DRIVER_TYPE_WARP)?
        } else {
            create_d3d(D3D_DRIVER_TYPE_HARDWARE).or_else(|_| create_d3d(D3D_DRIVER_TYPE_WARP))?
        };
        let dxgi: IDXGIDevice = d3d.cast()?;
        unsafe {
            let factory: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let ctx = factory.CreateDevice(&dxgi)?.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            Ok(Self { ctx, dw, _d3d: d3d })
        }
    }

    /// 訳 `ja` で 1 ブロックを描く。縮めても・伸ばしても入らなければ None（吹き出しか英語のまま）。
    #[cfg(test)]
    pub fn paint(&self, src: &Source, ja: &str) -> Result<Option<Painted>> {
        self.paint_with_color(src, ja, None, &Studies::default())
    }

    pub fn paint_with_color(
        &self,
        src: &Source,
        ja: &str,
        accent: Option<crate::inline_color::Accents>,
        studies: &Studies,
    ) -> Result<Option<Painted>> {
        if src.analysis.0 >= src.analysis.2
            || src.analysis.1 >= src.analysis.3
            || src.analysis.2 > src.w
            || src.analysis.3 > src.h
        {
            return Ok(None);
        }
        // 開発用（`KASANE_TICK_DEBUG=ms`）: 段ごとの時間（遅れの内訳）
        let mut prof = crate::lag::Prof::new();
        let full = Rgb::from_bgra(src.w, src.h, src.pixels);
        // 推し量る範囲の縁が、文字と同じ面（ボタンの面・ゲージの帯）の上にあるようにする
        let analysis = fit_analysis(&full, src.analysis, src.inner);
        let debug_fit = std::env::var_os("KASANE_FIT_DEBUG").is_some();
        // 背景と書式は、文字の箱 + 余白（analysis）だけで推し量る。地はその範囲の縁の画素から当てはめるので
        // （erase.rs）、右・下へ伸ばしてよい所まで取り込んだ広い絵で推し量ると、縁が文字から遠くなって別の物の
        // 色を拾い、ばらつきが大きくなって文字の薄い縁がマスクから漏れる（字がうっすら残る）
        let (ax, ay) = (analysis.0, analysis.1);
        let img = crop(&full, analysis);
        let inner_a = (
            src.inner.0.saturating_sub(ax).min(img.w),
            src.inner.1.saturating_sub(ay).min(img.h),
            src.inner.2.saturating_sub(ax).min(img.w),
            src.inner.3.saturating_sub(ay).min(img.h),
        );
        if inner_a.0 >= inner_a.2 || inner_a.1 >= inner_a.3 {
            return Ok(None);
        }
        // 消す: 行の箱に触れる文字の塊だけを消し、塊の縁では残差のしきい値を下げて、薄い縁と縁取りの外側まで消す
        // （docs/research-2026-10-23-ink-precision.md）。余白は行の高さの 1 割（2 px 以上）: 字は行の箱から
        // 上下に 2 px ほどはみ出すことがある（l・d の上端、i の点、縁取り）
        let to_a = |b: &Bx| {
            let x = |v: usize| v.saturating_sub(ax).min(img.w);
            let y = |v: usize| v.saturating_sub(ay).min(img.h);
            (x(b.0), y(b.1), x(b.2), y(b.3))
        };
        let boxes: Vec<Bx> = if src.boxes.is_empty() { vec![inner_a] } else { src.boxes.iter().map(to_a).collect() };
        let mut hs: Vec<usize> = boxes.iter().map(|b| b.3.saturating_sub(b.1)).collect();
        hs.sort_unstable();
        let near = (hs[hs.len() / 2] as f32 * 0.1).round().max(2.0) as usize;
        // 行の高さを測る箱: 読んだ行の箱（消すために下へ広げてある）を、元の行の高さの 1.25 倍までに戻す
        // （広げた分に下の行の頭が入り、字の高さを大きく見ていた）
        let line_boxes: Vec<Bx> = if src.boxes.is_empty() {
            Vec::new()
        } else {
            let lh = (1.25 * src.source_height as f32 / boxes.len() as f32).round().max(4.0) as usize;
            boxes.iter().map(|b| (b.0, b.1, b.2, b.3.min(b.1 + lh))).collect()
        };
        let study = studies.of(img, inner_a, boxes, line_boxes, near, src.ocr);
        let Study { img, cleared, .. } = &*study;
        let erase::Cleared { out: local_ground, mask: local_mask, ink, sigma, face, .. } = cleared;
        let sigma = *sigma;
        prof.mark("study");
        let mut st = study.style.clone();
        // 中国語・韓国語の字: 字の画素の高さは和文の em の 0.92（style の見立ては英字の 0.71 で割っている）
        if src.ink_em > 0.0 && (src.ink_em - crate::lang::LATIN_INK_EM).abs() > 1e-3 {
            st.em = st.cap_h / src.ink_em;
        }
        // 消した絵と文字のマスクを、広い絵に戻す（推し量る範囲の外は元の絵のまま）
        let mut erased = full.clone();
        let mut mask = vec![0u8; src.w * src.h];
        for y in 0..img.h {
            for x in 0..img.w {
                let (i, j) = ((y + ay) * src.w + x + ax, y * img.w + x);
                erased.px[i] = local_ground.px[j];
                mask[i] = local_mask[j];
            }
        }
        let (cx, cy) = ((src.inner.0 + src.inner.2) / 2, (src.inner.1 + src.inner.3) / 2);
        let bg = study.ground_at(cx as i32 - ax as i32, cy as i32 - ay as i32);
        // 色は画素の推定が正確（22 例中 21 例が一致: 調査 A）。読めなければ UIA の色、それも無ければ地との対比で
        // ただし Web ページは UIA の色（ブラウザが計算した色）を使う: リンクの混ざった行で、画素からだと
        // リンクの色や縁取りと取り違える
        let fg = if let (true, Some(c)) = (src.web && src.font.is_some(), src.fg) {
            [((c >> 16) & 255) as f32, ((c >> 8) & 255) as f32, (c & 255) as f32]
        } else if ink.iter().any(|&m| m != 0) {
            st.fg
        } else if let Some(c) = src.fg {
            [((c >> 16) & 255) as f32, ((c >> 8) & 255) as f32, (c & 255) as f32]
        } else if luma(bg) > 128.0 {
            [0.0; 3]
        } else {
            [255.0; 3]
        };

        if debug_fit {
            eprintln!(
                "fit inner={:?} analysis={:?}->{:?} sigma={sigma:.1} bg={:?} fg={:?} ink_px={}",
                src.inner,
                src.analysis,
                analysis,
                bg.map(|v| v as i32),
                fg.map(|v| v as i32),
                ink.iter().filter(|&&m| m != 0).count()
            );
            // 開発用（`KASANE_MASK_DUMP=フォルダ`）: 推し量る範囲の絵と、字と数えた画素を並べた PNG を残す
            if let Some(dir) = std::env::var_os("KASANE_MASK_DUMP") {
                static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
                let k = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                // 左: 推し量る範囲の絵、右: 字と数えた画素（白）と字の箱（灰の枠）
                let (w, h) = (img.w, img.h);
                let mut rgb = vec![0u8; w * 2 * h * 3];
                for y in 0..h {
                    for x in 0..w {
                        let p = img.at(x, y);
                        let o = (y * w * 2 + x) * 3;
                        rgb[o..o + 3].copy_from_slice(&[p[2] as u8, p[1] as u8, p[0] as u8]);
                        let edge = (x == inner_a.0 || x + 1 == inner_a.2 || y == inner_a.1 || y + 1 == inner_a.3)
                            && x >= inner_a.0 && x < inner_a.2 && y >= inner_a.1 && y < inner_a.3;
                        let v = if ink[y * w + x] != 0 { 255 } else if edge { 110 } else if local_mask[y * w + x] != 0 { 60 } else { 0 };
                        let o = (y * w * 2 + w + x) * 3;
                        rgb[o..o + 3].copy_from_slice(&[v, v, v]);
                    }
                }
                let dir = std::path::PathBuf::from(dir);
                // 消す所を求め直せるように、行の箱も残す（1 行目は、文字の箱・はみ出しの幅・OCR の読みか）
                let row = |b: &Bx| format!("{} {} {} {}", b.0, b.1, b.2, b.3);
                let mut rows = vec![format!("{} {near} {}", row(&inner_a), u8::from(src.ocr))];
                rows.extend(study.boxes.iter().map(row));
                let _ = std::fs::write(dir.join(format!("mask_{k:02}.txt")), rows.join("\n"));
                let path = dir.join(format!("mask_{k:02}.png"));
                if let Ok(f) = std::fs::File::create(path) {
                    let mut enc = png::Encoder::new(std::io::BufWriter::new(f), (w * 2) as u32, h as u32);
                    enc.set_color(png::ColorType::Rgb);
                    enc.set_depth(png::BitDepth::Eight);
                    if let Ok(mut wr) = enc.write_header() {
                        let _ = wr.write_image_data(&rgb);
                    }
                }
            }
            eprintln!(
                "style em={:.1} cap={:.0} xh={:.0} sxh={:.2} w={} outline={} lines={:?} img={}x{} inner_a={:?}",
                st.em, st.cap_h, st.x_h, st.stroke_over_xh, st.weight_class, st.outline.is_some(),
                st.lines.iter().map(|l| (l.top, l.asc, l.xtop, l.base, l.bottom)).collect::<Vec<_>>(), img.w, img.h, inner_a
            );
        }
        // 和文を置く箱。横・下へ伸ばしてよい分（src.spill_left / spill_right / spill）は、画素で地だけが続くと確かめ
        // られた所（枠）までに詰める（隣の文字・線・アイコン・欄の縁にかけない）。1 行の文は、もともと右の空いている所
        // まで広げてよい
        let mut layout = src.layout;
        let base_left = src.layout.0 + src.spill_left;
        let base_right = src.layout.2 - src.spill_right;
        let base_bottom = src.layout.3 - src.spill;
        // 枠の縁・隣の物からあける間: 元の行の高さの半分（前は和文を置く箱の高さの半分で、下へ伸ばしてよい分まで入り、
        // 2 行の文では欄の縁から 72 px もあけて、欄の中を広く使えなかった）
        let gap = (0.5 * src.source_height as f32 / src.lines.max(1) as f32).max(4.0) as usize;
        // 枠: 文字の行の高さで、消した絵（元の字の縁も地で埋めてある）を文字の左右から外へなぞり、地から外れた最初の
        // 列（欄の縁・隣の文字・アイコン）。前は地の面（plane_at）と比べていて、面の見積もりがずれると欄の途中で
        // 止まったり、縁を越えたりした（2026-11-27 ゲームの説明欄: 訳が欄の右の縁を越えた）
        let rows = (layout.1, base_bottom);
        let (text_l, text_r) = (base_left.min(src.inner.0), base_right.max(src.inner.2));
        let trace = |on: bool, from, right| if on { face_edge(&erased, rows, from, right, bg) } else { Reach::default() };
        let Reach { edge: edge_r, shade: shade_r } = trace(src.grow_right || src.spill_right > 0, text_r, true);
        let Reach { edge: edge_l, shade: shade_l } = trace(src.spill_left > 0, text_l, false);
        if src.grow_right || src.spill_right > 0 {
            let free = edge_r.map_or(src.w, |x| x.saturating_sub(gap)).max(base_right);
            layout.2 = if src.grow_right { free } else { free.min(layout.2) };
        }
        if src.spill_left > 0 {
            let free = edge_l.map_or(0, |x| x + 1 + gap).min(base_left);
            layout.0 = free.max(layout.0);
        }
        // 元の文字の幅より狭くはしない
        layout.0 = layout.0.max(src.between.0.min(base_left));
        layout.2 = layout.2.min(src.between.1.max(base_right));
        if std::env::var_os("KASANE_DEBUG").is_some() {
            let y = (rows.0 + rows.1) / 2;
            eprintln!(
                "    （枠: 文字 {text_l}〜{text_r} 縁 {edge_l:?}〜{edge_r:?} → {}〜{}、地 {:?}、外の画素 {:?} {:?}）",
                layout.0, layout.2, bg.map(|v| v as i32),
                erased.at(text_l.saturating_sub(1), y).map(|v| v as i32),
                erased.at((text_r + 1).min(src.w - 1), y).map(|v| v as i32)
            );
        }
        // 高さは和文を置く箱で測る（OCR では消す箱を下に広げてあるので、それより低い）
        let inner_h = src.source_height as f32;
        // 大きさ: UIA の pt があればそれ、無ければ画素から（cap 高 / 0.71、誤差の中央値 7%）。画素からの推定は、行の
        // 高さの 0.5〜1.6 倍に収める（推し量る範囲に入ったアイコン・飾りを字と取り違えて、和文がとても大きくなった）
        let line_h = inner_h / src.lines.max(1) as f32;
        let mut em = match src.font {
            Some(f) if f.size_pt > 0.0 => f.size_pt * src.scale * 96.0 / 72.0,
            _ if st.em > 4.0 => st.em.clamp(0.5 * line_h, 1.6 * line_h.max(4.0)),
            _ => inner_h / src.lines.max(1) as f32 * 0.7,
        };
        // 仲間（設計 review §8.3）: 同じ一覧の訳は、仲間の大きさ（見立ての中央値）と太さ（多数決）で描く。1 つずつ見立てると、
        // 同じ書体の項目でも大きさが 2 割ばらつき、隣と比べて目立つ。見立てが仲間から 2 割を超えて離れた訳（見出し・別の
        // 大きさの字）は自分の見立てのまま。
        // 太さ: UIA で分かればそれ。分からなければ、画素の見立てが太字（線の太さが x の高さの 0.26 倍以上）で、字が 10 px
        // 以上あるときだけ中太（600）。細かい段は当たらない（22 例中 8 例が外れ: 調査 A）ので 2 段だけ
        let uia_size = src.font.is_some_and(|f| f.size_pt > 0.0);
        let own_weight =
            src.font.map(|f| f.weight).unwrap_or(if st.weight_class >= 600 && st.cap_h >= 10.0 { 600 } else { 400 });
        let look = (!uia_size).then_some((em, own_weight));
        let weight = match src.family {
            Some((fe, fw)) if !uia_size && fe > 0.0 && (0.8..=1.25).contains(&(em / fe)) => {
                em = fe;
                if src.font.is_none() { fw } else { own_weight }
            }
            _ => own_weight,
        };
        if src.lines >= 3 {
            em *= 0.92; // 3 行以上の段落は少し小さく（ユーザーの判定）
        }
        let latin = src.font.map(|f| f.family.clone()).unwrap_or_else(|| "Segoe UI".into());
        // 設定で書体を決めてあればそれ（`font`）。無ければ元の字から選ぶ
        let fixed = crate::panel::options().font;
        let ja_family = if fixed.is_empty() { typeset::map_family(&latin, src.web).to_string() } else { fixed };
        let align = if src.lines > 1 {
            match st.align {
                Some('C') => Align::Center,
                Some('R') => Align::Right,
                _ => src.align,
            }
        } else {
            src.align
        };
        // 1 行の文は元の揃えが分からない（すぐ上・下の行と中心がそろわなければ左揃えとみなしている）。左右の枠が両方
        // 見えて、文字が枠の真ん中にあれば中央揃え（欄・札の真ん中に置いた見出し・説明の 1 行）。枠が見えない
        // （模様・動く地・取り込みの端まで地）ときは、地の陰影が左右で同じように変わるときだけ中央揃え
        let middle = |l: Option<usize>, r: Option<usize>| {
            l.zip(r).is_some_and(|(l, r)| {
                let (gl, gr) = (text_l.saturating_sub(l) as f32, r.saturating_sub(text_r) as f32);
                gl.min(gr) >= em && (gl - gr).abs() <= (0.6 * em).max(0.2 * gl.max(gr))
            })
        };
        let unknown = matches!(align, Align::Left) && src.lines == 1 && !src.placed && !src.align_known;
        let align =
            if unknown && (middle(edge_l, edge_r) || middle(shade_l, shade_r)) { Align::Center } else { align };
        let pitch = if src.lines > 1 { st.pitch } else { None };
        let style = Style {
            latin,
            ja: ja_family,
            // 太さは上で決めた（UIA・画素の見立て・仲間）。太い見出し・項目の名前の訳が細い字になると、元の画面と重みが
            // 変わって見える
            weight,
            italic: src.font.map(|f| f.italic).unwrap_or(st.italic),
            // 和文の字面は同じ em の欧文 cap 高より大きく見える。見た目を元の英字に寄せる選択では
            // その差だけを縮め、操作パネルの倍率はその上に掛ける。
            em: japanese_em(em, src.size, src.match_original_size),
            align,
            pitch,
            ja_scale: 1.0,
            fill: src.paragraph,
        };
        // 下へ行を増やすときは、どの文字の間でも折り返してよい（文節の区切りだけだと折り返せないことがある）
        let style_down = Style { fill: true, ..style.clone() };
        let min_scale = fit_floor(em, style.em, src.shrink);
        // 短い札（元が 1 行、和文 8 字まで）は、1 行が 3 字に満たないように縦に積まない（flashback の「Skip >/」が
        // 「ス/キッ/プ」と 3 行に積まれた）。
        let chars = ja.chars().filter(|c| !c.is_whitespace()).count();
        let short = src.lines == 1 && chars <= 8;
        // 縮める・行数・横へ広げる・ずらす・下へ伸ばすを 1 回で探す: 幅と高さの組ごとに typeset::fit（倍率と行数は
        // その中で探す）を呼び、置く位置（揃えの基準から枠の中へ寄せる）を決めて、手ごとの費用（設定の優先度の重みを
        // 掛ける。WIDEN_COST などの説明）を足し、いちばん安いものを採る
        let weights = src.weights;
        let (tl, tr) = (base_left as f32, base_right as f32);
        let base_w = (tr - tl).max(em);
        // 枠の中（横）。左揃えの文も枠の左端まで使えるが、元の左端から左へ寄せた分は「ずらす」費用を払う。揃えの
        // 分かっている左・右揃えの文（一覧の項目・2 行以上）は、そろえた端から動かさない（一覧の端がそろわなくなる）
        let (mut lo, mut hi) = (layout.0 as f32, (layout.2 as f32).max(tr));
        if src.align_known && !src.placed {
            match align {
                Align::Left => lo = lo.max(tl),
                Align::Right => hi = hi.min(tr),
                Align::Center => {}
            }
        }
        let full_w = (hi - lo).max(base_w);
        // 揃えの基準に置いたときの左端（幅 w の行）
        let ideal = |w: f32| match align {
            Align::Left => tl,
            Align::Center => (tl + tr - w) / 2.0,
            Align::Right => tr - w,
        };
        // 基準から [lo, hi] の中へ寄せた左端。入りきらなければ揃えの側に合わせる（中央なら真ん中、はみ出しは両側）
        let place = |w: f32, lo: f32, hi: f32| {
            if hi - lo >= w {
                ideal(w).clamp(lo, hi - w)
            } else {
                match align {
                    Align::Left => lo,
                    Align::Center => (lo + hi - w) / 2.0,
                    Align::Right => hi - w,
                }
            }
        };
        let box_h = if src.placed {
            (layout.3 - layout.1) as f32
        } else if src.lines > 1 {
            inner_h + 0.3 * em
        } else {
            inner_h + 0.6 * em
        };
        // 下へ伸ばすときに空いているかを見る列: 左揃えは元の左端から、中央・右揃えは枠の左端から枠の右端まで
        // （前は右へ伸ばしてよい所まで全部を見ていて、欄の外の縁を字とみなし、欄の中の下の空きを使えなかった）
        let down_x0 = if align == Align::Left { base_left } else { layout.0 };
        if src.spill > 0 {
            // 自分の文字（OCR では g・p・y の下の部分を含めて消す箱を広げてある）より下から見る
            let from = base_bottom.max(src.inner.3);
            let edge = face_edge_down(&erased, (down_x0, layout.2), from, bg);
            let free = edge.map_or(src.h, |y| y.saturating_sub(gap)).max(base_bottom);
            layout.3 = free.min(layout.3);
        }
        let down_h = (layout.3 - layout.1) as f32;
        // 幅の候補: 元の幅から枠いっぱいまでの 6 段と、ずらさずに入るいちばん広い幅
        let mut widths: Vec<f32> = if full_w > base_w + 0.5 * em {
            (0..=5).map(|j| base_w + (full_w - base_w) * j as f32 / 5.0).collect()
        } else {
            vec![full_w]
        };
        let unshifted = match align {
            Align::Left => hi - tl,
            Align::Center => 2.0 * ((tl + tr) / 2.0 - lo).min(hi - (tl + tr) / 2.0),
            Align::Right => tr - lo,
        };
        if unshifted > base_w + 0.5 * em && unshifted < full_w - 0.5 * em {
            widths.push(unshifted);
        }
        let mut heights = vec![(box_h, false)];
        if down_h > box_h + 0.5 * em {
            heights.push((down_h, true));
        }
        // 1 行の文は右へ伸ばすのが自然（表の欄の短い語・ターミナルの行。前から縮めずに伸ばしていた）
        let widen_cost = weights.widen * if src.grow_right { 0.4 * WIDEN_COST } else { WIDEN_COST };
        let shift_cost = weights.shift * if align == Align::Center { SHIFT_COST_CENTRE } else { SHIFT_COST_EDGE };
        let line_pitch = pitch.unwrap_or(1.4 * em);
        let fit_text = |down: bool, wd: f32, mh: f32| {
            let st = if down { &style_down } else { &style };
            typeset::fit_weighted(&self.dw, ja, st, wd, mh, src.lines, min_scale, src.placed, &weights)
        };
        // 費用（縮める・行は typeset の中。ここでは広げる・ずらす・下へ伸ばす・枠の外へはみ出す）
        let price = |f: &typeset::Fit, x: f32, down: bool, out: f32| {
            let extra_w = (f.width - base_w).max(0.0) / em;
            let shift = (x - ideal(f.width)).abs() / em;
            let extra_lines = if down { ((f.height - box_h).max(0.0) / line_pitch).ceil() } else { 0.0 };
            f.cost
                + widen_cost * extra_w
                + shift_cost * shift
                + weights.wrap * DOWN_COST * extra_lines
                + weights.overflow * OVERFLOW_COST * out
        };
        // 候補: (費用, 割り付け, 組む幅, 下へ伸ばしたか, 見える左端)
        let mut best: Option<(f32, typeset::Fit, f32, bool, f32)> = None;
        for &(mh, down) in &heights {
            for &wd in &widths {
                let f = fit_text(down, wd, mh)?;
                if f.overflow || (short && f.lines > 1 && chars < 3 * f.lines) {
                    continue;
                }
                let x = place(f.width, lo, hi);
                // 下へ伸ばした行が、空いていると確かめた列より左に出る置き方は採らない
                if down && x < down_x0 as f32 - 0.5 {
                    continue;
                }
                let total = price(&f, x, down, 0.0);
                if best.as_ref().is_none_or(|b| total < b.0) {
                    best = Some((total, f, wd, down, x));
                }
            }
        }
        // どの手でも枠の中に入らない:「その場に描く」なら、枠の外（隣の文字の手前まで。取り込んだ範囲）へはみ出して
        // よい候補も探す。はみ出した em・行ごとに OVERFLOW_COST（優先度「はみ出す」の重み）
        let (olo, ohi) = if src.placed {
            (lo, hi)
        } else {
            (src.layout.0.min(layout.0) as f32, (src.layout.2.max(layout.2).min(src.w) as f32).max(hi))
        };
        if best.is_none() && src.force && !src.placed {
            let ow = (ohi - olo).max(base_w);
            let oh = ((src.layout.3 - layout.1) as f32).max(box_h);
            let mut oheights = heights.clone();
            if oh > down_h.max(box_h) + 0.5 * em {
                oheights.push((oh, true));
            }
            for &(mh, down) in &oheights {
                for j in 0..=5 {
                    let wd = base_w + (ow - base_w) * j as f32 / 5.0;
                    let f = fit_text(down, wd, mh)?;
                    if f.overflow || (short && f.lines > 1 && chars < 3 * f.lines) {
                        continue;
                    }
                    let x = place(f.width, lo, hi).clamp(olo, (ohi - f.width).max(olo));
                    let out_w = ((lo - x).max(0.0) + (x + f.width - hi).max(0.0)) / em;
                    let inside = down && x >= down_x0 as f32 - 0.5 && x + f.width <= hi + 0.5;
                    let checked = if inside { down_h } else { box_h };
                    let out_h = ((f.height - checked.max(box_h)).max(0.0) / line_pitch).ceil();
                    let total = price(&f, x, down, out_w + out_h);
                    if best.as_ref().is_none_or(|b| total < b.0) {
                        best = Some((total, f, wd, down, x));
                    }
                }
            }
        }
        // それでも入らない（取り込んだ範囲より長い訳）: いちばん広い所に、いちばん小さく、行を増やして詰める
        // （下へははみ出してよい。前は 1 行のまま描き、左右が取り込みの端で切れた）
        if best.is_none() && src.force {
            let ow = (ohi - olo).max(base_w);
            let mut f = fit_text(true, ow, 8.0 * line_pitch.max(1.4 * style.em))?;
            // 8 行でも入らない長い文（大きな見出しから本文へ続く文を 1 つにまとめた物など）・前の枠に収めて描き直す訳
            // （`placed`: 確定の訳への差し替えなど。枠の中だけで組む）は、枠に縛らずに行を増やす。前は 1 行に戻して
            // 描き、文の大半が枠の右で切れて消えた（2026-12-07 の Web ページ「10,000+ Resources …」の描き直し）
            if f.overflow && !short {
                let free = |wd: f32, mh: f32| {
                    typeset::fit_weighted(&self.dw, ja, &style_down, wd, mh, src.lines, min_scale, false, &weights)
                };
                f = free(ow, 24.0 * line_pitch.max(1.4 * style.em))?;
            }
            // 短い札は縦に積まない（上の「短い札」）: いちばん小さく 1 行で（はみ出してよい）
            if f.overflow || (short && f.lines > 1 && chars < 3 * f.lines) {
                f = fit_text(false, ow, box_h)?;
            }
            let x = place(f.width, olo, ohi);
            best = Some((f32::INFINITY, f, ow, true, x));
        }
        let Some((total, fit, max_w, chose_down, vis_x)) = best else {
            if std::env::var_os("KASANE_DEBUG").is_some() {
                eprintln!(
                    "    （入らない: 幅 {base_w:.0}〜{full_w:.0} 高さ {box_h:.0}〜{down_h:.0} 下限 {min_scale:.2} 倍）"
                );
            }
            return Ok(None);
        };
        if src.placed && (fit.overflow || fit.width > full_w + 0.5 || fit.height > box_h + 0.5) {
            return Ok(None);
        }
        let shifted = (vis_x - ideal(fit.width)).abs() / em;
        if std::env::var_os("KASANE_DEBUG").is_some() {
            eprintln!(
                "    （割り付け: {:.2} 倍 {} 行、広げた {:.1} em・ずらした {:.1} em（{:?}、枠 {:.0}〜{:.0}）、高さ {:.0}/{:.0}、費用 {:.2}）",
                fit.scale,
                fit.lines,
                (fit.width - base_w).max(0.0) / em,
                shifted,
                align,
                lo,
                hi,
                fit.height,
                box_h,
                total
            );
        }
        // 縦の位置: 欧文の cap の中心（ベースライン − 0.35 em）と和文の em 箱の中心（− 0.38 em）を揃える
        let line_h = inner_h / src.lines.max(1) as f32;
        let orig_base = st.lines.first().map(|l| (l.base + ay) as f32).unwrap_or(src.inner.1 as f32 + 0.8 * line_h);
        let em_ja = style.em * fit.scale;
        let mut base = if src.placed {
            // 空き領域へ置くときは、原文の基線ではなく候補の中へ収める。候補は描画前に選び、
            // ここで初めて同じ取り込み・ground・recipe の座標系に載せる。
            src.layout.1 as f32
                + (((src.layout.3 - src.layout.1) as f32 - fit.height).max(0.0) / 2.0)
                + fit.first_baseline
        } else {
            orig_base - 0.35 * em + 0.38 * em_ja
        };
        if !src.placed && fit.lines < src.lines && !src.paragraph {
            base += (src.lines - fit.lines) as f32 * pitch.unwrap_or(1.4 * em) / 2.0;
        }
        // 組む箱（幅 max_w）の左端: いちばん長い行が vis_x から始まるように（中央・右揃えは箱の中で寄せて組まれる）
        let x = match align {
            Align::Left => vis_x,
            Align::Center => vis_x - (max_w - fit.width) / 2.0,
            Align::Right => vis_x - (max_w - fit.width),
        };
        unsafe { fit.layout.SetMaxWidth(max_w)? };
        let origin = block::snap_origin(Vector2 { X: x, Y: base - fit.first_baseline }, fit.first_baseline);
        let vis_x = vis_x + (origin.X - x);
        let colour = |c: [f32; 3]| D2D1_COLOR_F { r: c[2] / 255.0, g: c[1] / 255.0, b: c[0] / 255.0, a: 1.0 };
        // 元の箱より右・下へ伸ばして描いたときは、和文の外接矩形をまるごと不透明にする（ほかの訳より手前に置く）。
        // 伸ばした先は画素で地だけと確かめてあるので、地の色で塗り直さず、取り込んだ元の絵のまま見せる
        // （面で塗ると、グラデーションや模様の地で四角く浮く）
        let x0 = (vis_x - 3.0).floor().max(0.0) as usize;
        let y0 = (origin.Y - 2.0).floor().max(0.0) as usize;
        let x1 = ((vis_x + fit.width + 3.0).ceil().max(0.0) as usize).min(src.w);
        let y1 = ((origin.Y + fit.height + 3.0).ceil() as usize).min(src.h);
        // 伸ばしたか: 和文の幅が元の箱の幅を超えた、または下へ伸ばす候補を選んで元の箱の高さの許容（box_h）を
        // 超えた。和文の行の箱は元の行の矩形より少し背が高いので、元の箱の下端とは比べない
        let grew_wide = fit.width > base_w + 1.0;
        let grew_down = chose_down && fit.height > box_h + 1.0;
        let spilled = src.placed
            || (src.spill_right > 0 || src.spill_left > 0 || src.spill > 0 || src.force) && (grew_wide || grew_down);
        let solid = spilled.then_some((x0, y0, x1, y1));
        // 元の字の画素: 消したマスクのうち、地から字の色の方へ 6 割以上寄っていて、地と 40 を超えて違う所。
        // 字の縁（地と混ざった画素）は、地が変わると一緒に変わるので入れない
        let far = |a: [f32; 3], b: [f32; 3]| (0..3).map(|k| (a[k] - b[k]).abs()).fold(0.0, f32::max);
        let ink: Vec<u8> = (0..src.w * src.h)
            .map(|i| {
                if mask[i] == 0 {
                    return 0;
                }
                let (d, c) = (far(full.px[i], erased.px[i]), far(fg, erased.px[i]));
                u8::from(d > 40.0 && d >= 0.6 * c)
            })
            .collect();
        // Each placed span becomes coloured runs; a span the layout cannot map stays in the body colour.
        let runs = accent.and_then(|a| {
            let mut runs = Vec::new();
            for span in &a.spans {
                if let Some((ranges, n)) = crate::inline_color::layout_ranges(ja, &fit.text, span.bytes.clone()) {
                    let c = colour(span.bgr.map(f32::from));
                    runs.extend(ranges[..n].iter().map(|&r| (r, c, false)));
                }
            }
            runs.sort_by_key(|r: &(windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_RANGE, D2D1_COLOR_F, bool)| r.0.startPosition);
            (!runs.is_empty()).then_some((runs, a.body_bgr))
        });
        // A long accent can dominate the block-wide foreground estimator.
        let fg = runs.as_ref().map_or(fg, |(_, body)| body.map(f32::from));
        // 札（shape = slip）: 札の黒・白と字の色（look/ground.rs `slip_colours`）。札が字との明暗の差を作るので、縁取りは付けない
        let slip = match src.shape {
            Shape::Slip(s) => Some((s, ground::slip_colours(s.tone, fg).0)),
            _ => None,
        };
        let fg = match src.shape {
            Shape::Slip(s) => ground::slip_colours(s.tone, fg).1,
            _ => fg,
        };
        let b = Block {
            w: src.w,
            h: src.h,
            layout: &fit.layout,
            origin,
            fg: colour(fg),
            text: &fit.text,
            // 和文の層は透明な地なので ClearType では描けない（D2D は何も描かないことがある）: どの字も灰色のにじみで
            latin_cleartype: false,
            ja_cleartype: false,
            // 縁取りは OCR で読んだ字（ゲームの字幕など）だけ。見立てのままではなく、読みにくくなる組み合わせは付けず、
            // 太さは字の大きさで決める（look/outline.rs）。always は OCR 以外（UIA で読んだ字）にも付ける
            outline: (slip.is_none() && (src.ocr || src.outline == crate::panel::Outline::Always))
                .then(|| outline::plan(src.outline, fg, st.outline.filter(|_| src.ocr), bg, sigma, em_ja))
                .flatten()
                .map(|(c, w)| (colour(c), w)),
            runs: runs.as_ref().map_or(&[], |(r, _)| &r[..]),
        };
        // 地の層: 消した絵を、選んだ形で切り抜く（四角なら和文の行の四角と、伸ばした訳の外接矩形も塗る）
        // 札は、和文の行ごとに文字の幅ぴったり（左右に 0.2 em、上下に少し）。地も札の四角を不透明にする（札の下に元の字や
        // 生の画素が透けない）
        let ja_boxes = match src.shape {
            Shape::Rect => block::line_boxes(&b)?,
            Shape::Slip(_) => {
                let (pad_x, pad_y) = ((0.2 * em_ja).round().max(1.0) as usize, (0.06 * em_ja).round() as usize);
                ground::slip_boxes(&block::line_boxes(&b)?, src.w, src.h, pad_x, pad_y)
            }
            _ => Vec::new(),
        };
        let lines: Vec<Bx> = if src.boxes.is_empty() { vec![src.inner] } else { src.boxes.to_vec() };
        prof.mark("typeset");
        let shape = ground::shape(&ground::ShapeInput {
            w: src.w,
            h: src.h,
            mask: &mask,
            kind: src.shape,
            em,
            lines: &lines,
            ja_boxes: &ja_boxes,
            solid,
            keep_out: src.keep_out,
            seed: src.seed,
        });
        prof.mark("shape");
        let mut painted = match slip {
            Some((s, dark)) => self.draw_slip(src.w as u32, src.h as u32, &b, &ja_boxes, dark, s.opacity)?,
            None => self.draw(src.w as u32, src.h as u32, &b)?,
        };
        prof.mark("draw");
        painted.ground = ground::compose(&erased, &shape);
        prof.mark("compose");
        prof.report("paint");
        painted.recipe =
            Some(Recipe { oriented: None, face: face.clone(), w: src.w, h: src.h, shape, mask, inner: src.inner, analysis, em });
        painted.spilled = spilled;
        painted.look = look;
        painted.ink = ink;
        painted.fit = format!(
            "s={:.2} k={} source_em={em:.2} em={em_ja:.2} source_h={} uia_font={} placed={} right={:.1}em down={} shift={:.1}em align={}",
            fit.scale,
            fit.lines,
            src.source_height,
            src.font.is_some_and(|f| f.size_pt > 0.0),
            src.placed,
            (fit.width - base_w).max(0.0) / em,
            grew_down,
            shifted,
            match align {
                Align::Left => "left",
                Align::Center => "centre",
                Align::Right => "right",
            }
        );
        Ok(Some(painted))
    }

    /// 吹き出し（和訳を英語の近くに出す。0.8 倍でも入らなかった文などに使う）。
    pub fn note(&self, ja: &str, scale: f32) -> Result<Painted> {
        unsafe {
            let format = self.dw.CreateTextFormat(
                &HSTRING::from("Yu Gothic UI"),
                None,
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                14.0 * scale,
                &HSTRING::from("ja-JP"),
            )?;
            format.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP)?;
            let (pad_x, pad_y) = (10.0 * scale, 6.0 * scale);
            let utf16: Vec<u16> = ja.encode_utf16().collect();
            let layout = self.dw.CreateTextLayout(&utf16, &format, 420.0 * scale, f32::MAX)?;
            let mut m = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut m)?;
            let w = (m.width + 2.0 * pad_x).ceil() as u32;
            let h = (m.height + 2.0 * pad_y).ceil() as u32;
            self.render(w, h, |dc| {
                let radius = 6.0 * scale;
                let rect = D2D_RECT_F { left: 0.0, top: 0.0, right: w as f32, bottom: h as f32 };
                let bg = dc.CreateSolidColorBrush(&rgba(0.09, 0.10, 0.13, 0.95), None)?;
                dc.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect, radiusX: radius, radiusY: radius }, &bg);
                let edge = dc.CreateSolidColorBrush(&MINT, None)?;
                let half = scale.max(1.0) / 2.0;
                let inner = D2D_RECT_F { left: half, top: half, right: w as f32 - half, bottom: h as f32 - half };
                dc.DrawRoundedRectangle(
                    &D2D1_ROUNDED_RECT { rect: inner, radiusX: radius - half, radiusY: radius - half },
                    &edge,
                    scale.max(1.0),
                    None,
                );
                let fg = dc.CreateSolidColorBrush(&rgba(0.95, 0.96, 1.0, 1.0), None)?;
                dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
                dc.DrawTextLayout(Vector2 { X: pad_x, Y: pad_y }, &layout, &fg, D2D1_DRAW_TEXT_OPTIONS_NONE);
                Ok(())
            })
        }
    }

    /// 吹き出しがあることを示す小さな印（文の右上の点）。
    pub fn marker(&self, scale: f32) -> Result<Painted> {
        let d = (8.0 * scale).round().max(4.0);
        let size = (d + 2.0 * scale.max(1.0)).ceil() as u32;
        self.render(size, size, |dc| unsafe {
            let c = size as f32 / 2.0;
            let ring = dc.CreateSolidColorBrush(&rgba(0.05, 0.06, 0.09, 0.9), None)?;
            let dot = dc.CreateSolidColorBrush(&MINT, None)?;
            let e = |r: f32| D2D1_ELLIPSE { point: Vector2 { X: c, Y: c }, radiusX: r, radiusY: r };
            dc.FillEllipse(&e(c), &ring);
            dc.FillEllipse(&e(d / 2.0 - scale.max(1.0) * 0.5), &dot);
            Ok(())
        })
    }

    /// 翻訳を待っている文の下に出す細い線。
    pub fn pending_bar(&self, w: u32, scale: f32) -> Result<Painted> {
        let h = (2.0 * scale).round().max(1.0) as u32;
        self.render(w.max(1), h, |dc| unsafe {
            dc.Clear(Some(&rgba(0.25, 1.0, 0.68, 0.85)));
            Ok(())
        })
    }

    /// 画面に出さないビットマップに描いて、CPU に読み戻す。
    fn draw(&self, w: u32, h: u32, b: &Block) -> Result<Painted> {
        self.render(w, h, |dc| block::paint(dc, b))
    }

    /// 札（shape = slip）: 角のある半透明の四角を敷いてから和文を描く（和文の層に一緒に入れるので、地を作り直しても
    /// 札はそのまま）。四角は整数の px に、ぼかし無しで塗るので、角も辺もにじまない。縁は付けない。
    fn draw_slip(&self, w: u32, h: u32, b: &Block, slips: &[Bx], dark: bool, opacity: u8) -> Result<Painted> {
        let c = if dark { ground::SLIP_DARK } else { ground::SLIP_LIGHT };
        let a = f32::from(opacity.clamp(20, 95)) / 100.0;
        self.render(w, h, |dc| unsafe {
            let fill = dc.CreateSolidColorBrush(
                &rgba(f32::from(c[0]) / 255.0, f32::from(c[1]) / 255.0, f32::from(c[2]) / 255.0, a),
                None,
            )?;
            let mode = dc.GetAntialiasMode();
            dc.SetAntialiasMode(D2D1_ANTIALIAS_MODE_ALIASED);
            for &(x0, y0, x1, y1) in slips {
                let rect = D2D_RECT_F { left: x0 as f32, top: y0 as f32, right: x1 as f32, bottom: y1 as f32 };
                dc.FillRectangle(&rect, &fill);
            }
            dc.SetAntialiasMode(mode);
            block::paint(dc, b)
        })
    }

    /// Native glyph rasterization in a line's local frame. Ground is deliberately separate:
    /// callers must supply a screen-space erase mask before using this in the live overlay.
    pub fn text_on_plane(
        &self,
        text: &str,
        style: &Style,
        room: [f32; 2],
        plane: crate::geom::TextPlane,
        foreground: D2D1_COLOR_F,
        outline: Option<(D2D1_COLOR_F, f32)>,
    ) -> Result<Option<(Painted, crate::geom::Rect)>> {
        if !room.iter().all(|v| v.is_finite() && *v > 0.0 && *v <= 8192.0)
            || !style.em.is_finite()
            || !(1.0..=1024.0).contains(&style.em)
            || outline.is_some_and(|(_, r)| !r.is_finite() || !(0.0..=32.0).contains(&r))
        {
            return Ok(None);
        }
        let fit = typeset::fit_bounded(&self.dw, text, style, room[0], room[1], 1, 1.0)?;
        if fit.overflow || fit.width > room[0] + 0.5 || fit.height > room[1] + 0.5 {
            return Ok(None);
        }
        let overhang = unsafe { fit.layout.GetOverhangMetrics()? };
        let pad = outline.map_or(0.0, |(_, r)| r) + 2.0;
        let x0 = -overhang.left.max(0.0) - pad;
        let y0 = -fit.first_baseline - overhang.top.max(0.0) - pad;
        let x1 = room[0] + overhang.right.max(0.0) + pad;
        let y1 = room[1] - fit.first_baseline + overhang.bottom.max(0.0) + pad;
        let quad = crate::geom::Quad([[x0, y0], [x1, y0], [x1, y1], [x0, y1]].map(|p| plane.to_image(p)));
        let region = quad.bounds();
        if region.w <= 0 || region.h <= 0 || region.w as i64 * region.h as i64 > 4_194_304 {
            return Ok(None);
        }
        let transform = Matrix3x2 {
            M11: plane.along[0],
            M12: plane.along[1],
            M21: plane.down[0],
            M22: plane.down[1],
            M31: plane.origin[0] - region.x as f32,
            M32: plane.origin[1] - region.y as f32,
        };
        let b = Block {
            w: region.w as usize,
            h: region.h as usize,
            layout: &fit.layout,
            origin: Vector2 { X: 0.0, Y: -fit.first_baseline },
            fg: foreground,
            text: &fit.text,
            latin_cleartype: false,
            ja_cleartype: false,
            outline,
            runs: &[],
        };
        let mut painted = self.render(region.w as u32, region.h as u32, |dc| unsafe {
            dc.SetTransform(&transform);
            let result = block::paint(dc, &b);
            dc.SetTransform(&Matrix3x2::identity());
            result
        })?;
        painted.fit = format!("plane em={:.2} k={} s={:.2}", style.em, fit.lines, fit.scale);
        Ok(Some((painted, region)))
    }

    /// 透明なビットマップに `paint` で描かせて、画素（premultiplied BGRA）を読み戻す。
    fn render(&self, w: u32, h: u32, paint: impl FnOnce(&ID2D1DeviceContext) -> Result<()>) -> Result<Painted> {
        unsafe {
            let format =
                D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED };
            let size = D2D_SIZE_U { width: w, height: h };
            let target = self.ctx.CreateBitmap(
                size,
                None,
                0,
                &D2D1_BITMAP_PROPERTIES1 {
                    pixelFormat: format,
                    dpiX: 96.0,
                    dpiY: 96.0,
                    bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET,
                    ..Default::default()
                },
            )?;
            let readable = self.ctx.CreateBitmap(
                size,
                None,
                0,
                &D2D1_BITMAP_PROPERTIES1 {
                    pixelFormat: format,
                    dpiX: 96.0,
                    dpiY: 96.0,
                    bitmapOptions: D2D1_BITMAP_OPTIONS_CPU_READ | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                    ..Default::default()
                },
            )?;
            self.ctx.SetTarget(&target);
            self.ctx.BeginDraw();
            self.ctx.SetTransform(&Matrix3x2::identity());
            self.ctx.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
            let painted = paint(&self.ctx);
            let ended = self.ctx.EndDraw(None, None);
            self.ctx.SetTransform(&Matrix3x2::identity());
            self.ctx.SetTarget(None::<&ID2D1Image>);
            ended?;
            painted?;
            readable.CopyFromBitmap(None, &target, None)?;
            let map = readable.Map(D2D1_MAP_OPTIONS_READ)?;
            let row = (w * 4) as usize;
            let mut pixels = vec![0u8; row * h as usize];
            for y in 0..h as usize {
                let src = std::slice::from_raw_parts(map.bits.add(y * map.pitch as usize), row);
                pixels[y * row..(y + 1) * row].copy_from_slice(src);
            }
            readable.Unmap()?;
            Ok(Painted {
                w,
                h,
                pixels,
                ground: Vec::new(),
                recipe: None,
                spilled: false,
                look: None,
                fit: String::new(),
                ink: Vec::new(),
            })
        }
    }
}

const MINT: D2D1_COLOR_F = rgba(0.25, 1.0, 0.68, 0.95);

const fn rgba(r: f32, g: f32, b: f32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r, g, b, a }
}

/// 部品（ボタンなど）の中で、文字のある箱を探す。部品の地の色（中央値）から大きく外れる画素の外接箱。
/// `margin` px の縁（枠線）は見ない。消すための余白が取れない（縁に近すぎる）ときは None。
pub fn ink_box(pixels: &[u8], w: usize, h: usize, margin: usize, pad: usize) -> Option<Bx> {
    if w <= 2 * margin + 2 || h <= 2 * margin + 2 {
        return None;
    }
    let at = |x: usize, y: usize| {
        let i = (y * w + x) * 4;
        [pixels[i] as f32, pixels[i + 1] as f32, pixels[i + 2] as f32]
    };
    let mut chan: [Vec<f32>; 3] = Default::default();
    for y in margin..h - margin {
        for x in margin..w - margin {
            let p = at(x, y);
            for k in 0..3 {
                chan[k].push(p[k]);
            }
        }
    }
    let med = chan.map(|mut v| {
        let k = v.len() / 2;
        v.select_nth_unstable_by(k, |a, b| a.total_cmp(b));
        v[k]
    });
    let (mut x0, mut y0, mut x1, mut y1, mut n) = (usize::MAX, usize::MAX, 0, 0, 0);
    for y in margin..h - margin {
        for x in margin..w - margin {
            let p = at(x, y);
            let d = ((p[0] - med[0]).powi(2) + (p[1] - med[1]).powi(2) + (p[2] - med[2]).powi(2)).sqrt();
            if d > 48.0 {
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x + 1);
                y1 = y1.max(y + 1);
                n += 1;
            }
        }
    }
    if n < 6 || x0 < pad || y0 < pad || x1 + pad > w || y1 + pad > h {
        return None;
    }
    Some((x0, y0, x1, y1))
}

/// 背景を推し量る範囲 `a`（地の面は、その縁 3 px の画素から当てはめる: erase.rs）を、文字と同じ面（ボタンの面・
/// ゲージの帯）の上に収める。面の明るさは、文字の行の左右すぐ外（1〜4 px、行の高さの中だけ: 字は無い）の帯の明るさの
/// 中央値。左右それぞれ、帯の明るさがそろっている（四分位の幅が `FACE_DIFF` 以内）側だけを面とみなす（行の箱が
/// ボタンの端の飾りまで伸びている・ゲージの端に飾りがある側は使わない。両側が違う明るさなら、行のすぐ上の帯に近い方）。
/// そこから上下へ、行ごとの明るさの中央値が面と `FACE_DIFF` 以内で続く所まで、面とみなした側は左右へも列ごとに同じく
/// 続く所までを面とし、範囲をその内側に縮める。ゲームのメニューで、明るいボタン・ゲージの上の暗い字を、範囲の縁に
/// かかった暗い枠・縁取りを地と取り違えて暗い地に白い字で描き直したり、ばらつきが大きくなって字を 1 画素も拾えず
/// 英文を消せなかったりしていた。
fn fit_analysis(full: &Rgb, a: Bx, inner: Bx) -> Bx {
    const FACE_DIFF: f32 = 30.0;
    const SIDE: usize = 4;
    let stats = |mut v: Vec<f32>| -> Option<(f32, f32)> {
        if v.len() < 4 {
            return None;
        }
        v.sort_by(f32::total_cmp);
        let n = v.len();
        Some((v[n / 2], v[n * 3 / 4] - v[n / 4]))
    };
    let (x0, y0, x1, y1) = inner;
    if x0 >= x1 || y0 >= y1 || x1 > full.w || y1 > full.h {
        return a;
    }
    let left_xs: Vec<usize> = (1..=SIDE).filter_map(|d| x0.checked_sub(d).filter(|&x| x >= a.0)).collect();
    let right_xs: Vec<usize> = (0..SIDE).map(|d| x1 + d).filter(|&x| x < a.2).collect();
    let band = |xs: &[usize]| stats((y0..y1).flat_map(|y| xs.iter().map(move |&x| luma(full.at(x, y)))).collect());
    let even = |s: Option<(f32, f32)>| s.filter(|&(_, spread)| spread <= FACE_DIFF).map(|(m, _)| m);
    let (l, r) = (even(band(&left_xs)), even(band(&right_xs)));
    // 行のすぐ上の帯（真ん中の半分の列）: 両側が違う明るさのとき、どちらが面かを決める
    let above = || {
        let ys = y0.saturating_sub(3).max(a.1)..y0.max(a.1 + 1).min(y1);
        stats(ys.flat_map(|y| (x0 + (x1 - x0) / 4..x1 - (x1 - x0) / 4).map(move |x| luma(full.at(x, y)))).collect())
            .map(|(m, _)| m)
    };
    let (face, use_l, use_r) = match (l, r) {
        (Some(l), Some(r)) if (l - r).abs() <= FACE_DIFF => ((l + r) / 2.0, true, true),
        (Some(l), Some(r)) => match above() {
            Some(t) if (l - t).abs() <= (r - t).abs() => (l, true, false),
            Some(_) => (r, false, true),
            None => return a,
        },
        (Some(l), None) => (l, true, false),
        (None, Some(r)) => (r, false, true),
        (None, None) => return a,
    };
    let is_face = |v: Option<(f32, f32)>| v.is_some_and(|(m, _)| (m - face).abs() <= FACE_DIFF);
    // 上下: 面とみなした側の帯の列で、行ごとの明るさの中央値が面と同じ間
    let xs: Vec<usize> = if use_l { left_xs.clone() } else { Vec::new() }
        .into_iter()
        .chain(if use_r { right_xs.clone() } else { Vec::new() })
        .collect();
    let row = |y: usize| {
        stats(xs.iter().map(|&x| luma(full.at(x, y))).chain(xs.iter().map(|&x| luma(full.at(x, y)))).collect())
    };
    let mid = (y0 + y1) / 2;
    let mut top = mid;
    while top > a.1 && is_face(row(top - 1)) {
        top -= 1;
    }
    let mut bottom = mid + 1;
    while bottom < a.3 && is_face(row(bottom)) {
        bottom += 1;
    }
    if bottom <= top + 4 {
        return a;
    }
    // 左右: 面の高さの中で列ごとの明るさの中央値が面と同じ間。面の決まらなかった側も、決まった側の面の色で見る
    // （2026-11-18 Depersonalization の地図の名札: 字のすぐ右が名札の枠の線で、右側の面が決まらず、範囲を元のまま
    // 地図の上まで広げていた。建物の模様を字と見て、名札の黒で塗った）。字の箱のすぐ外が面でなければ、字の箱まで
    // 列が面の上か: 面の高さの中で 3 割以上の画素が面の明るさ（中央値で見ると、字の箱のすぐ外の字の縦線「B」「P」の
    // 列で止まり、範囲の端が縦線を切って「]」が残った。2026-11-18）。枠の線・面の外の模様の列は当たらない
    let col_face = |x: usize| {
        let n = (top..bottom).filter(|&y| (luma(full.at(x, y)) - face).abs() <= FACE_DIFF).count();
        n * 10 >= (bottom - top) * 3
    };
    let mut left = x0;
    while left > a.0 && col_face(left - 1) {
        left -= 1;
    }
    let mut right = x1;
    while right < a.2 && col_face(right) {
        right += 1;
    }
    // 上下の面の端が文字の箱の内側に来た（面が上下でなだらかに変わる: 上ほど明るい台詞の帯。Yog-Sothoth's Yard
    // 2026-11-16 で範囲の上の端が 1 行目の字の途中になり、字の上半分が消えずに残った）: その辺は面を当てにせず、元の範囲
    let (top, bottom) = (if top >= y0 { a.1 } else { top }, if bottom <= y1 { a.3 } else { bottom });
    // 見つけた面の端は、枠へ移る途中の画素（ぼけた縁）なので、2 px 内側にする（文字の箱は越えない）
    const INSET: usize = 2;
    let fitted = (
        if left > a.0 { (left + INSET).min(x0.saturating_sub(1)).max(left.min(x0.saturating_sub(1))) } else { left },
        if top > a.1 { (top + INSET).min(y0.saturating_sub(1)).max(top) } else { top },
        if right < a.2 { right.saturating_sub(INSET).max(x1 + 1).min(a.2) } else { right },
        if bottom < a.3 { bottom.saturating_sub(INSET).max(y1 + 1).min(bottom) } else { bottom },
    );
    if fitted.0 >= fitted.2 || fitted.1 >= fitted.3 || fitted == a {
        return a;
    }
    fitted
}

fn luma(p: [f32; 3]) -> f32 {
    0.114 * p[0] + 0.587 * p[1] + 0.299 * p[2]
}

fn create_d3d(driver: D3D_DRIVER_TYPE) -> Result<ID3D11Device> {
    let mut device = None;
    unsafe {
        D3D11CreateDevice(
            None,
            driver,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            None,
        )?;
    }
    Ok(device.expect("D3D11CreateDevice returned no device"))
}

#[cfg(test)]
impl Painter {
    /// 試験用: Segoe UI で描いた文字の被覆率の正解（B, G, R ごと、0..1）。ClearType は白地に黒で描いて色ごとに読み、
    /// そうでなければ透明な地に白で描いて不透明度から読む。`at` は書式の箱の左上
    pub(crate) fn coverage(
        &self,
        text: &str,
        px: f32,
        weight: i32,
        cleartype: bool,
        (w, h): (u32, u32),
        at: (f32, f32),
    ) -> Result<Vec<[f32; 3]>> {
        unsafe {
            let format = self.dw.CreateTextFormat(
                &HSTRING::from("Segoe UI"),
                None,
                windows::Win32::Graphics::DirectWrite::DWRITE_FONT_WEIGHT(weight),
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                px,
                &HSTRING::from("en-US"),
            )?;
            let utf16: Vec<u16> = text.encode_utf16().collect();
            let layout = self.dw.CreateTextLayout(&utf16, &format, w as f32, h as f32)?;
            let p = self.render(w, h, |dc| {
                let (colour, mode) = if cleartype {
                    dc.Clear(Some(&rgba(1.0, 1.0, 1.0, 1.0)));
                    (rgba(0.0, 0.0, 0.0, 1.0), D2D1_TEXT_ANTIALIAS_MODE_CLEARTYPE)
                } else {
                    (rgba(1.0, 1.0, 1.0, 1.0), D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE)
                };
                let brush = dc.CreateSolidColorBrush(&colour, None)?;
                dc.SetTextAntialiasMode(mode);
                dc.DrawTextLayout(Vector2 { X: at.0, Y: at.1 }, &layout, &brush, D2D1_DRAW_TEXT_OPTIONS_NONE);
                Ok(())
            })?;
            Ok(p.pixels
                .chunks(4)
                .map(
                    |q| if cleartype { [0, 1, 2].map(|c| 1.0 - q[c] as f32 / 255.0) } else { [q[3] as f32 / 255.0; 3] },
                )
                .collect())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_tilt_keeps_local_metrics_at_each_size() {
        let painter = Painter::new().unwrap();
        let output = std::env::var_os("KASANE_TILT_OUTPUT").map(std::path::PathBuf::from);
        if let Some(dir) = &output {
            std::fs::create_dir_all(dir).unwrap();
        }
        let mut metrics = Vec::new();
        for scale in [1.0f32, 1.25, 1.5, 2.0] {
            let st = Style {
                latin: "Segoe UI".into(),
                ja: typeset::map_family("Segoe UI", false).into(),
                weight: 400,
                italic: false,
                em: 20.0 * scale,
                align: Align::Left,
                pitch: None,
                ja_scale: 1.0,
                fill: false,
            };
            let mut reference = None;
            for angle in [0.0f32, -30.0, -15.0, -5.0, 5.0, 15.0, 30.0] {
                let t = angle.to_radians();
                let plane = crate::geom::TextPlane::from_baseline([
                    [0.25, 0.75],
                    [0.25 + t.cos() * 400.0, 0.75 + t.sin() * 400.0],
                ])
                .unwrap();
                let (p, r) = painter
                    .text_on_plane(
                        "設定を保存します。ABC",
                        &st,
                        [400.0 * scale, 50.0 * scale],
                        plane,
                        rgba(1.0, 1.0, 1.0, 1.0),
                        Some((rgba(0.0, 0.0, 0.0, 1.0), scale)),
                    )
                    .unwrap()
                    .unwrap();
                let mut coverage = 0u64;
                let mut low = f32::INFINITY;
                let mut high = f32::NEG_INFINITY;
                for y in 0..p.h as usize {
                    for x in 0..p.w as usize {
                        let alpha = p.pixels[(y * p.w as usize + x) * 4 + 3];
                        coverage += alpha as u64;
                        if alpha < 32 {
                            continue;
                        }
                        assert!(x > 0 && y > 0 && x + 1 < p.w as usize && y + 1 < p.h as usize, "clipped glyph");
                        let local = plane.to_local([r.x as f32 + x as f32 + 0.5, r.y as f32 + y as f32 + 0.5]);
                        low = low.min(local[1]);
                        high = high.max(local[1]);
                    }
                }
                assert!(coverage > 0 && high > low);
                if let Some((ref_fit, ref_coverage, ref_height)) = &reference {
                    assert_eq!(&p.fit, ref_fit, "rotation must not refit the text");
                    assert!(
                        (coverage as f64 / *ref_coverage as f64 - 1.0).abs() < 0.12,
                        "lost glyph coverage at {angle}"
                    );
                    assert!((high - low - ref_height).abs() < 2.5, "changed glyph height at {angle}");
                } else {
                    reference = Some((p.fit.clone(), coverage, high - low));
                }
                let file = format!("scale-{scale:.2}-angle-{angle:+.0}.png");
                if let Some(dir) = &output {
                    // Composite onto a known dark background for inspection; preserve native glyph pixels.
                    let rgb: Vec<u8> = p
                        .pixels
                        .chunks_exact(4)
                        .flat_map(|q| [2, 1, 0].map(|k| (q[k] as u16 + 48 * (255 - q[3] as u16) / 255).min(255) as u8))
                        .collect();
                    let mut enc = png::Encoder::new(std::fs::File::create(dir.join(&file)).unwrap(), p.w, p.h);
                    enc.set_color(png::ColorType::Rgb);
                    enc.write_header().unwrap().write_image_data(&rgb).unwrap();
                }
                metrics.push(serde_json::json!({"file": file, "scale": scale, "angle": angle,
                    "fit": p.fit, "local_ink_height": high-low, "alpha_sum": coverage}));
            }
        }
        if let Some(dir) = &output {
            std::fs::write(dir.join("metrics.json"), serde_json::to_vec_pretty(&metrics).unwrap()).unwrap();
        }
    }

    #[test]
    fn ink_box_finds_the_label_inside_a_button() {
        // 40x20 の灰色のボタンの中に、10..30 x 7..13 の黒い文字
        let (w, h) = (40, 20);
        let mut px = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let ink = (10..30).contains(&x) && (7..13).contains(&y) && (x + y) % 2 == 0;
                let v = if ink { 20 } else { 225 };
                px[(y * w + x) * 4..(y * w + x) * 4 + 4].copy_from_slice(&[v, v, v, 255]);
            }
        }
        assert_eq!(ink_box(&px, w, h, 2, 3), Some((10, 7, 30, 13)));
        assert_eq!(ink_box(&px, w, h, 2, 8), None); // 余白が足りない
    }

    // ---- 縮める・右へ伸ばす・下へ伸ばすを同時に探す割り付け ----

    const W: usize = 420;
    const H: usize = 80;
    /// 元の文字の箱（幅 100、高さ 20 の 1 行。UIA の 12pt = 16 px）
    const INNER: Bx = (10, 10, 110, 30);
    /// 8 字（16 px で 128 px）: 0.8 倍弱に縮めれば入る
    const MID: &str = "設定を保存します";
    /// 24 字: 0.7 倍に縮めても、元の箱には入らない
    const LONG: &str = "変更した内容をすべて保存してからこの画面を閉じます";

    #[test]
    fn matching_original_size_leaves_headroom_for_compact_ui() {
        assert_eq!(japanese_em(30.0, 1.0, false), 30.0);
        assert!((japanese_em(30.0, 1.0, true) - 21.6).abs() < 0.01);
        assert!(japanese_em(30.0, 1.0, true) < japanese_em(30.0, 1.0, false));
    }

    #[test]
    fn relocating_ocr_text_does_not_enlarge_its_font_from_the_erasure_margin() {
        let (w, h) = (420usize, 200usize);
        let mut px = vec![255u8; w * h * 4];
        // 消す箱には上下の余白や背景模様が含まれ、画素からの推定が原字より大きくなることがある。
        // その場合の大きさの上限も、配置を変える前後で同じでなければならない。
        for y in 10..45 {
            for x in 10..110 {
                if x % 3 == 0 {
                    px[(y * w + x) * 4..(y * w + x) * 4 + 3].fill(0);
                }
            }
        }
        let mut src = Source {
            pixels: &px,
            w,
            h,
            inner: (10, 10, 110, 50),
            boxes: &[],
            analysis: (0, 0, 120, 60),
            layout: (10, 10, 210, 30),
            source_height: 20,
            placed: false,
            match_original_size: false,
            ink_em: crate::lang::LATIN_INK_EM,
            lines: 1,
            font: None,
            fg: None,
            align: Align::Left,
            scale: 1.0,
            web: false,
            paragraph: false,
            ocr: true,
            outline: crate::panel::Outline::Auto,
            grow_right: false,
            size: 1.0,
            shrink: None,
            spill: 0,
            spill_right: 0,
            spill_left: 0,
            weights: Default::default(),
            align_known: false,
            keep_out: &[],
            between: (0, usize::MAX),
            shape: Shape::Soft,
            seed: 1,
            force: false,
            family: None,
        };
        let painter = Painter::new().unwrap();
        let before = painter.paint(&src, "設定").unwrap().unwrap();
        src.placed = true;
        src.layout = (180, 90, 380, 160);
        let after = painter.paint(&src, "設定").unwrap().unwrap();
        let ink_size = |p: &Painted| {
            let mut r = (w, h, 0usize, 0usize);
            for (k, px) in p.pixels.chunks_exact(4).enumerate() {
                if px[3] > 128 {
                    let (x, y) = (k % w, k / w);
                    r = (r.0.min(x), r.1.min(y), r.2.max(x + 1), r.3.max(y + 1));
                }
            }
            (r.2 - r.0, r.3 - r.1)
        };
        assert!(before.fit.contains("s=1.00") && after.fit.contains("s=1.00"));
        assert_eq!(ink_size(&before), ink_size(&after), "同じ原字を別の空き領域へ移しても和文の大きさは変えない");
    }

    /// 白地に、黒い縦線の「文字」が 1 行。`wall` があれば、その x に黒い線（右隣の別の物）。
    fn canvas(wall: Option<usize>) -> Vec<u8> {
        let mut px = vec![255u8; W * H * 4];
        for y in 0..H {
            for x in 0..W {
                let text = (INNER.0..INNER.2).contains(&x) && (INNER.1 + 3..INNER.3 - 3).contains(&y) && x % 3 == 0;
                if text || wall.is_some_and(|wx| (wx..wx + 2).contains(&x)) {
                    px[(y * W + x) * 4..(y * W + x) * 4 + 3].copy_from_slice(&[0, 0, 0]);
                }
            }
        }
        px
    }

    /// 和文と地の層を重ねた不透明度。
    fn alpha(p: &Painted, i: usize) -> u8 {
        p.pixels[i * 4 + 3].max(p.ground.get(i * 4 + 3).copied().unwrap_or(0))
    }

    fn paint(px: &[u8], ja: &str, shrink: Option<f32>, right: usize, down: usize) -> Option<Painted> {
        paint_with(px, ja, shrink, right, down, (0, 0, INNER.2 + 10, INNER.3 + 10))
    }

    fn paint_with(
        px: &[u8],
        ja: &str,
        shrink: Option<f32>,
        right: usize,
        down: usize,
        analysis: Bx,
    ) -> Option<Painted> {
        let font = Font { family: "Segoe UI".into(), size_pt: 12.0, weight: 400, italic: false };
        let src = Source {
            pixels: px,
            w: W,
            h: H,
            inner: INNER,
            boxes: &[],
            analysis,
            layout: (INNER.0, INNER.1, INNER.2 + right, INNER.3 + down),
            source_height: INNER.3 - INNER.1,
            placed: false,
            match_original_size: false,
            ink_em: crate::lang::LATIN_INK_EM,
            lines: 1,
            font: Some(&font),
            fg: None,
            align: Align::Left,
            scale: 1.0,
            web: false,
            paragraph: false,
            ocr: false,
            outline: crate::panel::Outline::Auto,
            grow_right: false,
            size: 1.0,
            shrink,
            spill: down,
            spill_right: right,
            spill_left: 0,
            weights: Default::default(),
            align_known: false,
            keep_out: &[],
            between: (0, usize::MAX),
            // 割り付けの試験は、前の作り（和文の行の四角まで塗る）の形で測る
            shape: Shape::Rect,
            seed: 1,
            force: false,
            family: None,
        };
        Painter::new().unwrap().paint(&src, ja).unwrap()
    }

    // ---- 枠（2026-11-27）: 欄の縁を見つけ、真ん中の 1 行は中央に置き、枠の中へ収める ----

    /// 地が少しずつ変わる面（グラデーション）は越え、欄の縁・ぼかした縁で止まる。縁が無ければ None
    #[test]
    fn face_edge_follows_gradients_and_stops_at_borders() {
        let (w, h) = (240usize, 20usize);
        let make = |v: &dyn Fn(usize) -> u8| {
            let mut px = vec![255u8; w * h * 4];
            for y in 0..h {
                for x in 0..w {
                    let c = v(x);
                    px[(y * w + x) * 4..(y * w + x) * 4 + 3].copy_from_slice(&[c, c, c]);
                }
            }
            Rgb::from_bgra(w, h, &px)
        };
        let bg = [200.0; 3];
        // 200 から 150 へゆるやかに暗くなる地、x = 180 から濃い縁
        let framed = make(&|x| if x >= 180 { 40 } else { (200 - x * 50 / 180) as u8 });
        assert_eq!(face_edge(&framed, (0, h), 20, true, bg).edge, Some(180));
        assert_eq!(face_edge(&framed, (0, h), 20, false, bg).edge, None, "左は取り込みの端まで地");
        // 20 px かけてぼかした縁（1 列ごとの差は小さいが、始めの色から大きく離れる）
        let soft = make(&|x| if x < 100 { 200 } else { 200u8.saturating_sub(((x - 100) * 8) as u8) });
        let edge = face_edge(&soft, (0, h), 20, true, bg).edge.expect("ぼかした縁も縁");
        assert!((100..=120).contains(&edge), "{edge}");
        // 文字が縁に接している（すぐ外が地と大きく違う）なら、すぐ外を縁とする
        assert_eq!(face_edge(&framed, (0, h), 179, true, bg).edge, Some(180));
    }

    /// 光のにじむ地に置いた字: 消し残った字のうすい縁（小さな段差）のあとで地がなだらかに暗くなっても、欄の縁まで
    /// 空いているとみる（2026-12-25 Stick Fight の設定: 何も無い所を縁とみて、訳が入らなくなった）。段差が重なる所
    /// （うすい印・縁のぼけた絵）では、前と同じく止まる
    #[test]
    fn a_small_step_beside_the_text_is_not_added_to_the_fading_of_the_ground() {
        let (w, h) = (240usize, 20usize);
        let make = |v: &dyn Fn(usize) -> usize| {
            let px = (0..w * h).flat_map(|i| [v(i % w) as u8, v(i % w) as u8, v(i % w) as u8, 255]).collect::<Vec<_>>();
            Rgb::from_bgra(w, h, &px)
        };
        // 文字は x = 20 まで。x = 21 に縁が残り（5 明るい）、そこから 2 px に 1 ずつ、20 だけ暗くなる。x = 180 から濃い縁
        let ground = |x: usize| 60 - x.saturating_sub(22).min(40) / 2;
        let glow = make(&|x| match x {
            180.. => 220,
            21 => 65,
            _ => ground(x),
        });
        assert_eq!(face_edge(&glow, (0, h), 20, true, [62.0; 3]).edge, Some(180));
        // 下へなぞるときも同じ
        let turned = (0..w * h).flat_map(|i| [glow.at(i / h, i % h)[0] as u8; 4]).collect::<Vec<_>>();
        assert_eq!(face_edge_down(&Rgb::from_bgra(h, w, &turned), (0, h), 20, [62.0; 3]), Some(180));
        // 縁のぼけたうすい印（x = 100 から 3 px かけて 18 明るい）は、地が暗くなったあとでも越えない
        let mark = make(&|x| ground(x) + 6 * (x.saturating_sub(99)).min(3));
        let edge = face_edge(&mark, (0, h), 20, true, [60.0; 3]).edge.expect("うすい印も縁");
        assert!((100..=102).contains(&edge), "{edge}");
    }

    /// 枠のある欄の真ん中の 1 行（白い欄、左右に黒い縁）。`frame` が偽なら縁を描かない（開いた地）
    fn framed_canvas(frame: bool) -> (Vec<u8>, Bx) {
        let inner = (160, 30, 260, 50);
        let mut px = vec![255u8; W * H * 4];
        for y in 0..H {
            for x in 0..W {
                let text = (inner.0..inner.2).contains(&x) && (inner.1 + 3..inner.3 - 3).contains(&y) && x % 3 == 0;
                let border = frame && ((18..22).contains(&x) || (398..402).contains(&x));
                if text || border {
                    px[(y * W + x) * 4..(y * W + x) * 4 + 3].copy_from_slice(&[0, 0, 0]);
                }
            }
        }
        (px, inner)
    }

    /// 和文の層（地は除く）の字の左右の端。
    fn text_span(p: &Painted) -> (usize, usize) {
        let w = p.w as usize;
        let xs: Vec<usize> = (0..p.pixels.len() / 4).filter(|i| p.pixels[i * 4 + 3] > 40).map(|i| i % w).collect();
        (*xs.iter().min().unwrap(), *xs.iter().max().unwrap() + 1)
    }

    fn paint_framed(px: &[u8], inner: Bx, ja: &str, force: bool) -> Option<Painted> {
        let font = Font { family: "Segoe UI".into(), size_pt: 12.0, weight: 400, italic: false };
        let room = 150;
        let src = Source {
            pixels: px,
            w: W,
            h: H,
            inner,
            boxes: &[],
            analysis: (inner.0 - 10, inner.1 - 10, inner.2 + 10, inner.3 + 10),
            layout: (inner.0 - room, inner.1, inner.2 + room, inner.3),
            source_height: inner.3 - inner.1,
            placed: false,
            match_original_size: false,
            ink_em: crate::lang::LATIN_INK_EM,
            lines: 1,
            font: Some(&font),
            fg: None,
            align: Align::Left,
            scale: 1.0,
            web: false,
            paragraph: false,
            ocr: false,
            outline: crate::panel::Outline::Auto,
            grow_right: false,
            size: 1.0,
            shrink: None,
            spill: 0,
            spill_right: room,
            spill_left: room,
            weights: Default::default(),
            align_known: false,
            keep_out: &[],
            between: (0, usize::MAX),
            shape: Shape::Rect,
            seed: 1,
            force,
            family: None,
        };
        Painter::new().unwrap().paint(&src, ja).unwrap()
    }

    #[test]
    fn a_line_in_the_middle_of_a_frame_is_centred_inside_it() {
        // 欄 22〜398 の真ん中（中心 210）の 100 px の行に、128 px の訳（縮めない）。前は左端を元の左端に合わせて右へ
        // だけ伸ばし、中心が 64 px ずれた
        let (px, inner) = framed_canvas(true);
        let p = paint_framed(&px, inner, MID, false).expect("欄の中に入る");
        assert!(p.fit.contains("align=centre"), "{}", p.fit);
        let (l, r) = text_span(&p);
        assert!(((l + r) as i32 - 420).abs() <= 6, "中心 {} 〜 {}", l, r);
        // 欄より長い訳は、欄の中へ寄せて収まる所まで（入らなければ描かない。「その場に」なら欄の外へも）
        let long = "変更した内容をすべて保存してからこの画面を閉じます";
        let p = paint_framed(&px, inner, long, false);
        assert!(p.as_ref().is_none_or(|p| {
            let (l, r) = text_span(p);
            l >= 22 && r <= 398
        }));
    }

    /// 左の縁が取り込みの外にあっても、地の陰影が文字の左右で同じように変わっていれば中央揃え（2026-12-25
    /// Civilization VI の「Amenities」: 縁を正しく遠くに見つけるようにしたら、中央とわからなくなった）
    #[test]
    fn a_line_in_the_middle_of_a_shaded_panel_is_centred_when_one_border_is_out_of_sight() {
        let (mut px, inner) = framed_canvas(false);
        for y in 0..H {
            for x in 0..W {
                // 文字の端から 4 px で 6 暗くなり（小さな段差）、そこから 3 px に 1 ずつ、30 まで暗くなる
                let away = if x < inner.0 { inner.0 - x } else { (x + 1).saturating_sub(inner.2) };
                let shade = if away < 4 { 0 } else { (6 + (away - 4) / 3).min(30) };
                let i = (y * W + x) * 4;
                if px[i] == 255 {
                    px[i..i + 3].fill(if x >= 398 { 0 } else { 240 - shade as u8 });
                }
            }
        }
        let p = paint_framed(&px, inner, MID, false).expect("欄の中に入る");
        assert!(p.fit.contains("align=centre"), "{}", p.fit);
    }

    #[test]
    fn a_line_without_a_frame_keeps_its_left_edge() {
        let (px, inner) = framed_canvas(false);
        let p = paint_framed(&px, inner, MID, false).expect("右の空きに入る");
        assert!(p.fit.contains("align=left"), "{}", p.fit);
        let (l, _) = text_span(&p);
        assert!((l as i32 - inner.0 as i32).abs() <= 3, "左端 {l}");
    }

    #[test]
    fn shrinks_by_default_and_can_be_turned_off() {
        let px = canvas(None);
        assert!(paint(&px, MID, Some(0.7), 0, 0).is_some_and(|p| !p.spilled));
        assert!(paint(&px, MID, None, 0, 0).is_none()); // 縮めないなら、伸ばせる所が無いと入らない
    }

    #[test]
    fn short_labels_and_forced_display_respect_the_selected_floor() {
        // 幅 40 px の札に「スキップ」（16 px の字で 64 px）。下には 40 px 空いている。前は「スキ/ップ」と縦に積んだ
        let px = canvas(None);
        let font = Font { family: "Segoe UI".into(), size_pt: 12.0, weight: 400, italic: false };
        let inner = (10, 10, 50, 30);
        let src = Source {
            pixels: &px,
            w: W,
            h: H,
            inner,
            boxes: &[],
            analysis: (0, 0, 60, 40),
            layout: (inner.0, inner.1, inner.2, inner.3 + 40),
            source_height: inner.3 - inner.1,
            placed: false,
            match_original_size: false,
            ink_em: crate::lang::LATIN_INK_EM,
            lines: 1,
            font: Some(&font),
            fg: None,
            align: Align::Left,
            scale: 1.0,
            web: false,
            paragraph: false,
            ocr: false,
            outline: crate::panel::Outline::Auto,
            grow_right: false,
            size: 1.0,
            shrink: Some(0.5),
            spill: 40,
            spill_right: 0,
            spill_left: 0,
            weights: Default::default(),
            align_known: false,
            keep_out: &[],
            between: (0, usize::MAX),
            shape: Shape::Rect,
            seed: 1,
            force: false,
            family: None,
        };
        let p = Painter::new().unwrap().paint(&src, "スキップ").unwrap().expect("描ける");
        assert!(p.fit.contains("k=1"), "{}", p.fit);
        // 長い文は、前と同じく下へ行を増やしてよい
        let p = Painter::new().unwrap().paint(&src, "変更した内容を保存します").unwrap();
        assert!(p.is_none_or(|p| !p.fit.contains("k=1")));
        let painter = Painter::new().unwrap();
        let strict = Source { shrink: Some(0.93), spill: 0, layout: inner, ..src };
        assert!(painter.paint(&strict, "スキップ").unwrap().is_none());
        let forced = Source { force: true, ..strict };
        let p = painter.paint(&forced, "スキップ").unwrap().unwrap();
        assert!(p.fit.contains("s=0.93"), "{}", p.fit);
        let fixed = Source { shrink: None, ..forced };
        let p = painter.paint(&fixed, "スキップ").unwrap().unwrap();
        assert!(p.fit.contains("s=1.00"), "{}", p.fit);
    }

    #[test]
    fn grows_right_or_down_when_shrinking_is_not_enough() {
        let px = canvas(None);
        assert!(paint(&px, LONG, Some(0.7), 0, 0).is_none());
        assert!(paint(&px, LONG, Some(0.7), 300, 0).is_some_and(|p| p.spilled));
        assert!(paint(&px, LONG, Some(0.7), 0, 40).is_some_and(|p| p.spilled));
    }

    #[test]
    fn background_is_read_only_around_the_text() {
        // 黒い芯の縦線と、その隣の薄い灰色（文字の縁のアンチエイリアス）。文字の箱 + 余白の外（伸ばしてよい所）は模様
        let mut px = vec![255u8; W * H * 4];
        let mut seed = 7u32;
        for y in 0..H {
            for x in 0..W {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
                let in_text = (INNER.0..INNER.2).contains(&x) && (INNER.1 + 3..INNER.3 - 3).contains(&y);
                let v = if in_text && x % 3 == 0 {
                    0
                } else if in_text && x % 3 == 1 {
                    200
                } else if x >= INNER.2 + 20 || y >= INNER.3 + 10 {
                    (seed >> 16) as u8
                } else {
                    255
                };
                px[(y * W + x) * 4..(y * W + x) * 4 + 3].copy_from_slice(&[v, v, v]);
            }
        }
        // 和文（2 字）が描かれない箱の右側で、薄い灰色の画素のうち訳で覆われず元の絵が透ける数
        let left_over = |p: &Painted| {
            (INNER.1 + 3..INNER.3 - 3)
                .flat_map(|y| (70..INNER.2).map(move |x| (x, y)))
                .filter(|&(x, y)| x % 3 == 1 && alpha(p, y * W + x) == 0)
                .count()
        };
        // 伸ばしてよい所まで含めた広い範囲で推し量っても、範囲を文字と同じ面（白い地）に収める（fit_analysis）ので、
        // 縁が模様にかからず、薄い灰色まで消える（前は縁が模様になって消し残った）
        let wide = paint_with(&px, "設定", Some(0.7), 300, 40, (0, 0, W, H)).unwrap();
        assert_eq!(left_over(&wide), 0);
        // 文字の箱 + 余白だけで推し量れば、薄い灰色まで消える
        let p = paint(&px, "設定", Some(0.7), 300, 40).unwrap();
        assert_eq!(left_over(&p), 0);
    }

    /// 見た目の確かめ用（KASANE_SHAPE_DUMP=フォルダ）: 暗いグラデーションの地の英語 2 行に、地の形ごとに和訳を
    /// 重ねた絵を PPM で書く（shape_rect / shape_soft / shape_brush / shape_slip / shape_slip_light と、元の絵
    /// shape_source）。
    #[test]
    #[ignore]
    fn shape_gallery() {
        let Some(dir) = std::env::var_os("KASANE_SHAPE_DUMP").map(std::path::PathBuf::from) else { return };
        let (w, h) = (520usize, 120usize);
        let p = Painter::new().unwrap();
        let mut px: Vec<[f32; 3]> = (0..w * h)
            .map(|i| {
                let (x, y) = ((i % w) as f32, (i / w) as f32);
                // ぼやけた窓枠のような縦の明暗（ゲームの場面の代わり）
                let bars = 40.0 * ((x / 37.0).sin() * (x / 11.0 + y / 50.0).cos()).max(0.0);
                [70.0 + 0.08 * x + 0.2 * y + bars, 60.0 + 0.06 * x + 0.15 * y + bars, 50.0 + 0.04 * x + bars]
            })
            .collect();
        let lines = [("You quicken your pace and try to bypass him.", 24.0f32, 28.0f32), ("Health-20", 24.0, 62.0)];
        for (text, x, y) in lines {
            let cov = p.coverage(text, 20.0, 400, false, (w as u32, h as u32), (x, y)).unwrap();
            for (q, c) in px.iter_mut().zip(&cov) {
                for k in 0..3 {
                    q[k] = q[k] * (1.0 - c[k]) + 235.0 * c[k];
                }
            }
        }
        let bgra: Vec<u8> = px.iter().flat_map(|q| [q[0] as u8, q[1] as u8, q[2] as u8, 255]).collect();
        let write = |name: &str, img: &[[f32; 3]]| {
            let mut f = format!("P6\n{w} {h}\n255\n").into_bytes();
            f.extend(img.iter().flat_map(|q| [q[2] as u8, q[1] as u8, q[0] as u8]));
            std::fs::write(dir.join(format!("{name}.ppm")), f).unwrap();
        };
        write("shape_source", &px);
        let line_box = |y: usize| (20usize, y, 20 + 410, y + 26);
        let boxes = [line_box(30), line_box(64)];
        let slip_light = ground::Slip { tone: ground::SlipTone::Light, ..Default::default() };
        for (shape, name) in [
            (Shape::Rect, "rect"),
            (Shape::Soft, "soft"),
            (Shape::Brush, "brush"),
            (Shape::Slip(ground::Slip::default()), "slip"),
            (Shape::Slip(slip_light), "slip_light"),
        ] {
            let src = Source {
                pixels: &bgra,
                w,
                h,
                inner: (20, 30, 430, 90),
                boxes: &boxes,
                analysis: (8, 18, 442, 102),
                layout: (20, 30, 500, 90),
                source_height: 60,
                placed: false,
                match_original_size: false,
                ink_em: crate::lang::LATIN_INK_EM,
                lines: 2,
                font: None,
                fg: None,
                align: Align::Left,
                scale: 1.0,
                web: false,
                paragraph: true,
                ocr: true,
                outline: crate::panel::Outline::Auto,
                grow_right: false,
                size: 1.0,
                shrink: Some(0.7),
                spill: 0,
                spill_right: 70,
                spill_left: 0,
                weights: Default::default(),
                align_known: false,
                keep_out: &[],
                between: (0, usize::MAX),
                shape,
                seed: 3,
                force: false,
                family: None,
            };
            let painted = p.paint(&src, "足を速めて彼を避けようとする。体力 -20").unwrap().unwrap();
            if let Shape::Slip(s) = shape {
                // 札: 字の無い所は札の濃さそのもの（ぼかしの途中の値が無い）。札の外は透明
                let want = (f32::from(s.opacity) / 100.0 * 255.0).round() as u8;
                let alphas: Vec<u8> = painted.pixels.chunks(4).map(|q| q[3]).collect();
                assert!(alphas.iter().filter(|&&a| a.abs_diff(want) <= 1).count() > 1000, "{name}: 札が無い");
                assert!(alphas.iter().all(|&a| a == 0 || a.saturating_add(1) >= want), "{name}: 札の縁がぼけている");
            }
            // 地を重ね、その上に和文を重ねる（どちらも premultiplied）
            let over = |base: &[f32; 3], top: &[u8]| {
                let a = top[3] as f32 / 255.0;
                [0, 1, 2].map(|k| base[k] * (1.0 - a) + top[k] as f32)
            };
            let out: Vec<[f32; 3]> = (0..w * h)
                .map(|i| over(&over(&px[i], &painted.ground[i * 4..i * 4 + 4]), &painted.pixels[i * 4..i * 4 + 4]))
                .collect();
            write(&format!("shape_{name}"), &out);
            // すぐの地（今の絵の、字の所を周りの平均で埋めた地）
            let quick = ground::rebuild(&bgra, painted.recipe.as_ref().unwrap(), false);
            let out: Vec<[f32; 3]> = (0..w * h)
                .map(|i| over(&over(&px[i], &quick[i * 4..i * 4 + 4]), &painted.pixels[i * 4..i * 4 + 4]))
                .collect();
            write(&format!("shape_{name}_quick"), &out);
        }
    }

    #[test]
    fn does_not_grow_over_the_neighbour() {
        // 線が無いときに描いた右端を測り、そのすぐ手前に線を置く（線が無ければ線の所まで描く、と確かめた上で）
        let rightmost = |p: &Painted| (0..W).rev().find(|&x| (0..H).any(|y| alpha(p, y * W + x) != 0));
        let free = paint(&canvas(None), LONG, Some(0.7), 300, 0).unwrap();
        let wall = rightmost(&free).unwrap() - 12;
        assert!(wall > INNER.2 + 20, "線を置く余地が無い: {wall}");
        // 右へ 300 px 伸ばしてよくても、線の手前で止める（もっと縮めるか、行を増やしてでも）
        let p = paint(&canvas(Some(wall)), LONG, Some(0.7), 300, 0).expect("縮めて、線の手前まで伸ばせば入る");
        assert!(rightmost(&p).unwrap() < wall, "線の上に描いた: {:?} >= {wall}", rightmost(&p));
    }
}
