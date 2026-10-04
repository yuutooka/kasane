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
    /// 和文を置いてよい箱（ボタンなら面いっぱい。ふつうは inner と同じか、それより広い）
    pub layout: Bx,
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
    /// 1 行の文: 右の空いている所まで和文がはみ出してよい（取り込んだ範囲の右端まで）
    pub grow_right: bool,
}

/// 描き上がった画素（premultiplied BGRA、上から下）。
pub struct Painted {
    pub w: u32,
    pub h: u32,
    pub pixels: Vec<u8>,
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

    /// 訳 `ja` で 1 ブロックを描く。0.8 倍まで縮めても入らなければ None（英語のまま残す）。
    pub fn paint(&self, src: &Source, ja: &str) -> Result<Option<Painted>> {
        let img = Rgb::from_bgra(src.w, src.h, src.pixels);
        let er = erase::erase(&img, src.inner, 1);
        let (ink, plane, _, _) = erase::residual_mask(&img, src.inner);
        let plane_at =
            |x: usize, y: usize| [0, 1, 2].map(|k| plane[k][0] + plane[k][1] * x as f32 + plane[k][2] * y as f32);
        let st = style::estimate(&img, &ink, src.inner, plane_at);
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
        let (cleartype, _) = style::looks_cleartype(&img, &ink, bg, fg);

        // 和文を置く箱。1 行の文は、右に地だけが続く所まで広げてよい（表の欄の短い語・ターミナルの行）
        let mut layout = src.layout;
        if src.grow_right {
            let gap = (0.5 * inner_h_of(src)).max(4.0) as usize;
            layout.2 = free_right(&img, layout, gap, plane_at).max(layout.2);
        }
        // 高さは和文を置く箱で測る（OCR では消す箱を下に広げてあるので、それより低い）
        let inner_h = (layout.3 - layout.1) as f32;
        // 大きさ: UIA の pt があればそれ、無ければ画素から（cap 高 / 0.71、誤差の中央値 7%）
        let mut em = match src.font {
            Some(f) if f.size_pt > 0.0 => f.size_pt * src.scale * 96.0 / 72.0,
            _ if st.em > 4.0 => st.em,
            _ => inner_h / src.lines.max(1) as f32 * 0.7,
        };
        if src.lines >= 3 {
            em *= 0.92; // 3 行以上の段落は少し小さく（ユーザーの判定）
        }
        let latin = src.font.map(|f| f.family.clone()).unwrap_or_else(|| "Segoe UI".into());
        let ja_family = typeset::map_family(&latin, src.web).to_string();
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
            // 太さは画素からだと当たらない（22 例中 8 例が外れ: 調査 A）。UIA で分からなければ普通の太さ
            weight: src.font.map(|f| f.weight).unwrap_or(400),
            italic: src.font.map(|f| f.italic).unwrap_or(st.italic),
            em,
            align,
            pitch,
            ja_scale: 1.0,
            fill: src.paragraph,
        };
        let max_w = (layout.2 - layout.0) as f32;
        let max_h = if src.lines > 1 { inner_h + 0.3 * em } else { inner_h + 0.6 * em };
        let fit = typeset::fit(&self.dw, ja, &style, max_w, max_h, src.lines, 0.8)?;
        if fit.overflow {
            return Ok(None);
        }
        // 縦の位置: 欧文の cap の中心（ベースライン − 0.35 em）と和文の em 箱の中心（− 0.38 em）を揃える
        let line_h = inner_h / src.lines.max(1) as f32;
        let orig_base = st.lines.first().map(|l| l.base as f32).unwrap_or(src.inner.1 as f32 + 0.8 * line_h);
        let em_ja = style.em * fit.scale;
        let mut base = orig_base - 0.35 * em + 0.38 * em_ja;
        if fit.lines < src.lines && !src.paragraph {
            base += (src.lines - fit.lines) as f32 * pitch.unwrap_or(1.4 * em) / 2.0;
        }
        let x = match align {
            Align::Left => layout.0 as f32,
            Align::Right => layout.2 as f32 - max_w,
            Align::Center => (layout.0 + layout.2) as f32 / 2.0 - max_w / 2.0,
        };
        unsafe { fit.layout.SetMaxWidth(max_w)? };
        let origin = block::snap_origin(Vector2 { X: x, Y: base - fit.first_baseline }, fit.first_baseline);
        let colour = |c: [f32; 3]| D2D1_COLOR_F { r: c[2] / 255.0, g: c[1] / 255.0, b: c[0] / 255.0, a: 1.0 };
        let b = Block {
            erased: &er.out,
            mask: &er.mask,
            layout: &fit.layout,
            origin,
            fg: colour(fg),
            text: &fit.text,
            latin_cleartype: cleartype,
            ja_cleartype: false,
            outline: st.outline.filter(|_| src.ocr).map(|c| (colour(c), src.scale.max(1.0))),
            runs: &[],
        };
        self.draw(src.w as u32, src.h as u32, &b).map(Some)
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
            self.ctx.EndDraw(None, None)?;
            self.ctx.SetTarget(None::<&ID2D1Image>);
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
            Ok(Painted { w, h, pixels })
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
mod tests {
    use super::*;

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
}
