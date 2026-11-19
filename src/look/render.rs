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
    /// ほかの行の文字の箱（取り込んだ範囲の座標）。地を不透明にしない（隣の行の英語を描き戻さない）
    pub keep_out: &'a [Bx],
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

/// 割り付けの費用（typeset::fit の費用に足す）。縮小は 12 x (1 − 倍率)、元より増えた行は 1 行 1.5 なので、
/// 0.9 倍に縮める（1.2）≒ 右へ 3 em 伸ばす ≒ 下へ 1 行増やす（1.5 + 0.5）くらいの釣り合い。
/// 右へ 1 em 伸ばすごと
const RIGHT_COST: f32 = 0.4;
/// 元の文字の箱より下へはみ出した 1 行ごと
const DOWN_COST: f32 = 0.5;
/// 和字は em のほぼ全高を使い、欧文の cap 高より大きく見える。原字サイズ優先では、この差を
/// 実際の原字より少し小さめに補正して、狭い HUD・会話欄でも組版の余白を残す。
const MATCH_ORIGINAL_SIZE: f32 = 0.72;

fn japanese_em(em: f32, size: f32, match_original_size: bool) -> f32 {
    em * size.clamp(0.6, 1.5) * if match_original_size { MATCH_ORIGINAL_SIZE } else { 1.0 }
}

/// 文字の箱 `inner` の右にある、地だけが続く所の右端（和文がはみ出してよい所。次の文字や線の
/// `gap` 手前まで）。地の色は背景の推定（`bg`）と比べる。
fn free_right(img: &Rgb, inner: Bx, gap: usize, bg: impl Fn(usize, usize) -> [f32; 3]) -> usize {
    let (_, y0, x1, y1) = inner;
    let w = img.w;
    if x1 >= w || y1 > img.h {
        return x1.min(w);
    }
    let ink = |x: usize| {
        (y0..y1).any(|y| {
            let (p, r) = (img.at(x, y), bg(x, y));
            (0..3).map(|k| (p[k] - r[k]).abs()).sum::<f32>() > 48.0
        })
    };
    match (x1 + 1..w).find(|&x| ink(x)) {
        Some(x) => x.saturating_sub(gap).max(x1),
        None => w,
    }
}

/// 列 `x0..x1` で、行 `y_from` より下に地だけが続く所の下端（和文が下へはみ出してよい所。次の文字や線の
/// `gap` 手前まで）。
fn free_below(
    img: &Rgb,
    (x0, y_from, x1): (usize, usize, usize),
    gap: usize,
    bg: impl Fn(usize, usize) -> [f32; 3],
) -> usize {
    let h = img.h;
    let x1 = x1.min(img.w);
    if y_from >= h || x0 >= x1 {
        return y_from.min(h);
    }
    let ink = |y: usize| {
        (x0..x1).any(|x| {
            let (p, r) = (img.at(x, y), bg(x, y));
            (0..3).map(|k| (p[k] - r[k]).abs()).sum::<f32>() > 48.0
        })
    };
    match (y_from + 1..h).find(|&y| ink(y)) {
        Some(y) => y.saturating_sub(gap).max(y_from),
        None => h,
    }
}

/// 絵 `img` の `b`（x0, y0, x1, y1）の部分。はみ出す分は詰める。
fn crop(img: &Rgb, (x0, y0, x1, y1): Bx) -> Rgb {
    let (x1, y1) = (x1.min(img.w), y1.min(img.h));
    let (x0, y0) = (x0.min(x1), y0.min(y1));
    let px = (y0..y1).flat_map(|y| (x0..x1).map(move |x| (x, y))).map(|(x, y)| img.at(x, y)).collect();
    Rgb { w: x1 - x0, h: y1 - y0, px }
}

/// 和文を置く箱の高さ（px）。
fn inner_h_of(src: &Source) -> f32 {
    (src.layout.3 - src.layout.1) as f32
}

pub struct Painter {
    ctx: ID2D1DeviceContext,
    dw: IDWriteFactory,
    _d3d: ID3D11Device,
}

impl Painter {
    pub fn new() -> Result<Self> {
        let d3d = create_d3d(D3D_DRIVER_TYPE_HARDWARE).or_else(|_| create_d3d(D3D_DRIVER_TYPE_WARP))?;
        let dxgi: IDXGIDevice = d3d.cast()?;
        unsafe {
            let factory: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let ctx = factory.CreateDevice(&dxgi)?.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            Ok(Self { ctx, dw, _d3d: d3d })
        }
    }

    /// 訳 `ja` で 1 ブロックを描く。縮めても・伸ばしても入らなければ None（吹き出しか英語のまま）。
    pub fn paint(&self, src: &Source, ja: &str) -> Result<Option<Painted>> {
        if src.analysis.0 >= src.analysis.2
            || src.analysis.1 >= src.analysis.3
            || src.analysis.2 > src.w
            || src.analysis.3 > src.h
        {
            return Ok(None);
        }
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
        let mut er = erase::erase_with(&img, inner_a, 1, erase::Hint::Lines(&boxes, near));
        let (ink, plane, sigma, _) = erase::residual_mask_lines(&img, inner_a, &boxes);
        // 地が平らでない（絵・半透明の帯の上）: 面からの外れでは字を拾えないので、字の色から拾う
        let in_boxes = |m: &[u8]| -> (usize, usize) {
            let mut n = (0, 0);
            for b in &boxes {
                for y in b.1.min(img.h)..b.3.min(img.h) {
                    for x in b.0.min(img.w)..b.2.min(img.w) {
                        n = (n.0 + (m[y * img.w + x] != 0) as usize, n.1 + 1);
                    }
                }
            }
            n
        };
        let (found, area) = in_boxes(&ink);
        let by_colour = if sigma > 25.0 || found * 200 < area * 3 { erase::text_colour_mask(&img, &boxes) } else { None };
        // 字の色から拾った画素は、消す所にも足す（模様のある紙・むらのある地の上の字: 面からの外れでは字の一部しか
        // 拾えず、「Remaining AP:」がほとんど消えずに訳の下に残った。Depersonalization 2026-11-18）
        if let Some(colour) = &by_colour {
            let more: Vec<u8> = er.mask.iter().zip(colour).map(|(a, b)| u8::from(*a != 0 || *b != 0)).collect();
            if more.iter().filter(|&&v| v != 0).count() > er.mask.iter().filter(|&&v| v != 0).count() {
                er = erase::erase_with(&img, inner_a, 1, erase::Hint::Only(&more));
            }
        }
        let ink = by_colour.unwrap_or(ink);
        // 地の面は広い絵の座標でも使う（伸ばした先の空き具合を見るとき。面をそのまま延ばす）
        let plane_at = |x: usize, y: usize| {
            let (fx, fy) = (x as f32 - ax as f32, y as f32 - ay as f32);
            [0, 1, 2].map(|k| plane[k][0] + plane[k][1] * fx + plane[k][2] * fy)
        };
        // 行の高さを測る箱: 読んだ行の箱（消すために下へ広げてある）を、元の行の高さの 1.25 倍までに戻す
        // （広げた分に下の行の頭が入り、字の高さを大きく見ていた）
        let line_boxes: Vec<Bx> = if src.boxes.is_empty() {
            Vec::new()
        } else {
            let lh = (1.25 * src.source_height as f32 / boxes.len() as f32).round().max(4.0) as usize;
            boxes.iter().map(|b| (b.0, b.1, b.2, b.3.min(b.1 + lh))).collect()
        };
        let st = style::estimate_lines(&img, &ink, inner_a, &line_boxes, |x, y| plane_at(x + ax, y + ay));
        // 消した絵と文字のマスクを、広い絵に戻す（推し量る範囲の外は元の絵のまま）
        let mut erased = full.clone();
        let mut mask = vec![0u8; src.w * src.h];
        for y in 0..img.h {
            for x in 0..img.w {
                let (i, j) = ((y + ay) * src.w + x + ax, y * img.w + x);
                erased.px[i] = er.out.px[j];
                mask[i] = er.mask[j];
            }
        }
        let (cx, cy) = ((src.inner.0 + src.inner.2) / 2, (src.inner.1 + src.inner.3) / 2);
        let bg = plane_at(cx, cy);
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
                        let v = if ink[y * w + x] != 0 { 255 } else if edge { 110 } else if er.mask[y * w + x] != 0 { 60 } else { 0 };
                        let o = (y * w * 2 + w + x) * 3;
                        rgb[o..o + 3].copy_from_slice(&[v, v, v]);
                    }
                }
                let path = std::path::PathBuf::from(dir).join(format!("mask_{k:02}.png"));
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
        // 和文を置く箱。右・下へ伸ばしてよい分（src.spill_right / src.spill）は、画素で地だけが続くと確かめられた
        // 所までに詰める（隣の文字・線・アイコンにかけない）。1 行の文は、もともと右の空いている所まで広げてよい
        let mut layout = src.layout;
        let base_right = src.layout.2 - src.spill_right;
        let base_bottom = src.layout.3 - src.spill;
        let gap = (0.5 * inner_h_of(src)).max(4.0) as usize;
        if src.grow_right || src.spill_right > 0 {
            // 空いているかは元の行の高さだけで見る（下にはみ出してよい所には、下の行の文字がある）
            let free = free_right(&full, (layout.0, layout.1, base_right, base_bottom), gap, plane_at).max(base_right);
            layout.2 = if src.grow_right { free } else { free.min(layout.2) };
        }
        if src.spill > 0 {
            // 自分の文字（OCR では g・p・y の下の部分を含めて消す箱を広げてある）より下から見る
            let from = base_bottom.max(src.inner.3);
            let free = free_below(&full, (layout.0, from, layout.2), gap, plane_at).max(base_bottom);
            layout.3 = free.min(layout.3);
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
        // 縮めてよい下限（設定の大きさに対する倍率）。大きめの文字を選んでいれば、そこから 0.8 倍までは縮めてよい
        let min_scale = match src.shrink {
            Some(m) => (m / src.size.max(0.1)).clamp(0.4, 0.8),
            None => 1.0,
        };
        // 短い札（元が 1 行、和文 8 字まで）は、1 行が 3 字に満たないように縦に積まない（flashback の「Skip >/」が
        // 「ス/キッ/プ」と 3 行に積まれた）。縮めてよい設定なら、代わりに 0.5 倍まで縮めて 1 行に収めてよい
        let chars = ja.chars().filter(|c| !c.is_whitespace()).count();
        let short = src.lines == 1 && chars <= 8;
        let min_scale = if short && src.shrink.is_some() { min_scale.min(0.5) } else { min_scale };
        // 縮める・行数・右へ伸ばす・下へ伸ばすを 1 回で探す: 幅と高さの組ごとに typeset::fit（倍率と行数は
        // その中で探す）を呼び、伸ばした分の費用を足して、いちばん安いものを採る
        let base_w = ((base_right - layout.0) as f32).max(em);
        let full_w = ((layout.2 - layout.0) as f32).max(base_w);
        let box_h = if src.placed {
            (layout.3 - layout.1) as f32
        } else if src.lines > 1 {
            inner_h + 0.3 * em
        } else {
            inner_h + 0.6 * em
        };
        let down_h = (layout.3 - layout.1) as f32;
        let widths: Vec<f32> = if full_w > base_w + 0.5 * em {
            (0..=5).map(|j| base_w + (full_w - base_w) * j as f32 / 5.0).collect()
        } else {
            vec![full_w]
        };
        let mut heights = vec![(box_h, false)];
        if down_h > box_h + 0.5 * em {
            heights.push((down_h, true));
        }
        // 1 行の文は右へ伸ばすのが自然（表の欄の短い語・ターミナルの行。前から縮めずに伸ばしていた）
        let right_cost = if src.grow_right { 0.4 * RIGHT_COST } else { RIGHT_COST };
        let line_pitch = pitch.unwrap_or(1.4 * em);
        let fit_text = if src.placed { typeset::fit_bounded } else { typeset::fit };
        let mut best: Option<(f32, typeset::Fit, f32, bool)> = None;
        for &(mh, down) in &heights {
            for &wd in &widths {
                let f = fit_text(&self.dw, ja, if down { &style_down } else { &style }, wd, mh, src.lines, min_scale)?;
                if f.overflow || (short && f.lines > 1 && chars < 3 * f.lines) {
                    continue;
                }
                let extra_w = (f.width - base_w).max(0.0) / em;
                let extra_lines = if down { ((f.height - box_h).max(0.0) / line_pitch).ceil() } else { 0.0 };
                let total = f.cost + right_cost * extra_w + DOWN_COST * extra_lines;
                if best.as_ref().is_none_or(|b| total < b.0) {
                    best = Some((total, f, wd, down));
                }
            }
        }
        let best = match best {
            // どの手でも入らない:「その場に描く」なら、いちばん広い所に、いちばん小さく詰めて描く（はみ出してよい）
            None if src.force => {
                let &(mh, down) = heights.last().unwrap_or(&(box_h, false));
                let f = fit_text(&self.dw, ja, if down { &style_down } else { &style }, full_w, mh, src.lines, 0.4)?;
                Some((0.0, f, full_w, down))
            }
            b => b,
        };
        let Some((_, fit, max_w, chose_down)) = best else {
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
        if std::env::var_os("KASANE_DEBUG").is_some() {
            eprintln!(
                "    （割り付け: {:.2} 倍 {} 行、右へ {:.1} em、高さ {:.0}/{:.0}）",
                fit.scale,
                fit.lines,
                (fit.width - base_w).max(0.0) / em,
                fit.height,
                box_h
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
        // 右揃え・中央揃えは元の箱で合わせる（横に伸ばした分は右にしか取り込んでいないので、左へははみ出さない）
        let right = base_right as f32;
        let x = match align {
            Align::Left => layout.0 as f32,
            Align::Right => (right - max_w).max(layout.0 as f32),
            Align::Center => ((layout.0 as f32 + right) / 2.0 - max_w / 2.0).max(layout.0 as f32),
        };
        unsafe { fit.layout.SetMaxWidth(max_w)? };
        let origin = block::snap_origin(Vector2 { X: x, Y: base - fit.first_baseline }, fit.first_baseline);
        let colour = |c: [f32; 3]| D2D1_COLOR_F { r: c[2] / 255.0, g: c[1] / 255.0, b: c[0] / 255.0, a: 1.0 };
        // 元の箱より右・下へ伸ばして描いたときは、和文の外接矩形をまるごと不透明にする（ほかの訳より手前に置く）。
        // 伸ばした先は画素で地だけと確かめてあるので、地の色で塗り直さず、取り込んだ元の絵のまま見せる
        // （面で塗ると、グラデーションや模様の地で四角く浮く）
        let x0 = (origin.X - 3.0).floor().max(0.0) as usize;
        let y0 = (origin.Y - 2.0).floor().max(0.0) as usize;
        let x1 = ((origin.X + fit.width + 3.0).ceil() as usize).min(src.w);
        let y1 = ((origin.Y + fit.height + 3.0).ceil() as usize).min(src.h);
        // 伸ばしたか: 和文の幅が元の箱の幅を超えた、または下へ伸ばす候補を選んで元の箱の高さの許容（box_h）を
        // 超えた。和文の行の箱は元の行の矩形より少し背が高いので、元の箱の下端とは比べない
        let grew_right = fit.width > base_w + 1.0;
        let grew_down = chose_down && fit.height > box_h + 1.0;
        let spilled = src.placed || (src.spill_right > 0 || src.spill > 0) && (grew_right || grew_down);
        let solid = spilled.then_some((x0, y0, x1, y1));
        // 元の字の画素: 消したマスクのうち、地から字の色の方へ 6 割以上寄っていて、地と 40 を超えて違う所。
        // 字の縁（地と混ざった画素）は、地が変わると一緒に変わるので入れない
        let far = |a: [f32; 3], b: [f32; 3]| (0..3).map(|k| (a[k] - b[k]).abs()).fold(0.0, f32::max);
        let ink: Vec<u8> = (0..src.w * src.h)
            .map(|i| {
                let (d, c) = (far(full.px[i], erased.px[i]), far(fg, erased.px[i]));
                u8::from(mask[i] != 0 && d > 40.0 && d >= 0.6 * c)
            })
            .collect();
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
            outline: (src.ocr || src.outline == crate::panel::Outline::Always)
                .then(|| outline::plan(src.outline, fg, st.outline.filter(|_| src.ocr), bg, sigma, em_ja))
                .flatten()
                .map(|(c, w)| (colour(c), w)),
            runs: &[],
        };
        // 地の層: 消した絵を、選んだ形で切り抜く（四角なら和文の行の四角と、伸ばした訳の外接矩形も塗る）
        let ja_boxes = if src.shape == Shape::Rect { block::line_boxes(&b)? } else { Vec::new() };
        let lines: Vec<Bx> = if src.boxes.is_empty() { vec![src.inner] } else { src.boxes.to_vec() };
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
        let mut painted = self.draw(src.w as u32, src.h as u32, &b)?;
        painted.ground = ground::compose(&erased, &shape);
        painted.recipe =
            Some(Recipe { oriented: None, w: src.w, h: src.h, shape, mask, inner: src.inner, analysis, em });
        painted.spilled = spilled;
        painted.look = look;
        painted.ink = ink;
        painted.fit = format!(
            "s={:.2} k={} source_em={em:.2} em={em_ja:.2} source_h={} uia_font={} placed={} right={:.1}em down={}",
            fit.scale,
            fit.lines,
            src.source_height,
            src.font.is_some_and(|f| f.size_pt > 0.0),
            src.placed,
            (fit.width - base_w).max(0.0) / em,
            grew_down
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
            keep_out: &[],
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
            keep_out: &[],
            // 割り付けの試験は、前の作り（和文の行の四角まで塗る）の形で測る
            shape: Shape::Rect,
            seed: 1,
            force: false,
            family: None,
        };
        Painter::new().unwrap().paint(&src, ja).unwrap()
    }

    #[test]
    fn shrinks_by_default_and_can_be_turned_off() {
        let px = canvas(None);
        assert!(paint(&px, MID, Some(0.7), 0, 0).is_some_and(|p| !p.spilled));
        assert!(paint(&px, MID, None, 0, 0).is_none()); // 縮めないなら、伸ばせる所が無いと入らない
    }

    #[test]
    fn short_labels_are_shrunk_rather_than_stacked() {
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
            shrink: Some(0.7),
            spill: 40,
            spill_right: 0,
            keep_out: &[],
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
    /// 重ねた絵を PPM で書く（shape_rect / shape_soft / shape_brush と、元の絵 shape_source）。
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
        for (shape, name) in [(Shape::Rect, "rect"), (Shape::Soft, "soft"), (Shape::Brush, "brush")] {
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
                keep_out: &[],
                shape,
                seed: 3,
                force: false,
                family: None,
            };
            let painted = p.paint(&src, "足を速めて彼を避けようとする。体力 -20").unwrap().unwrap();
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
