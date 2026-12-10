//! 描画: DirectComposition の窓に絵を載せる。
//!
//! 1 つの絵（訳 1 つや画面の隅の括弧）が DComp の surface 1 枚と visual 1 つになる。動かすときは
//! visual の位置を変えて Commit するだけで、描き直さない。デバイスはオーバーレイのスレッドごとに持つ。
//! 訳の絵そのものは読み取りのスレッドが描いて（look::render）、ここでは画素を貼るだけ。

use windows::core::{Interface, Result};
use windows::Win32::Foundation::{HMODULE, HWND, POINT};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_COMPOSITE_MODE_SOURCE_COPY, D2D1_PIXEL_FORMAT, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1DeviceContext, ID2D1Factory1, D2D1_BITMAP_PROPERTIES1, D2D1_FACTORY_TYPE_SINGLE_THREADED,
    D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION,
};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice2, IDCompositionDesktopDevice, IDCompositionSurface, IDCompositionTarget,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows_numerics::{Matrix3x2, Vector2};

pub const fn rgba(r: f32, g: f32, b: f32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r, g, b, a }
}

/// 描き終えた絵。visual に載せて使う。
pub struct Surface {
    pub surface: IDCompositionSurface,
    pub w: u32,
}

#[derive(Clone, Copy)]
pub enum Corner {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

pub struct Gfx {
    pub dcomp: IDCompositionDesktopDevice,
    _d3d: ID3D11Device,
}

impl Gfx {
    pub fn new() -> Result<Self> {
        // KASANE_WARP=1: GPU を使わず、CPU の描き手（WARP）で描く（GPU の弱い・無い PC の試し）
        let d3d = if warp() {
            create_d3d(D3D_DRIVER_TYPE_WARP)?
        } else {
            create_d3d(D3D_DRIVER_TYPE_HARDWARE).or_else(|_| create_d3d(D3D_DRIVER_TYPE_WARP))?
        };
        let dxgi: IDXGIDevice = d3d.cast()?;
        unsafe {
            let factory: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let d2d = factory.CreateDevice(&dxgi)?;
            let dcomp: IDCompositionDesktopDevice = DCompositionCreateDevice2(&d2d)?;
            Ok(Self { dcomp, _d3d: d3d })
        }
    }

    pub fn target_for(&self, hwnd: HWND) -> Result<IDCompositionTarget> {
        unsafe { self.dcomp.CreateTargetForHwnd(hwnd, true) }
    }

    /// 描き上がった画素（premultiplied BGRA、上から下）を surface に貼る。
    pub fn upload(&self, w: u32, h: u32, pixels: &[u8]) -> Result<IDCompositionSurface> {
        unsafe {
            let surface = self.dcomp.CreateSurface(w, h, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_ALPHA_MODE_PREMULTIPLIED)?;
            let mut offset = POINT::default();
            let dc: ID2D1DeviceContext = surface.BeginDraw(None, &mut offset)?;
            let bitmap = dc.CreateBitmap(
                D2D_SIZE_U { width: w, height: h },
                Some(pixels.as_ptr() as *const _),
                w * 4,
                &D2D1_BITMAP_PROPERTIES1 {
                    pixelFormat: D2D1_PIXEL_FORMAT {
                        format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                    },
                    dpiX: 96.0,
                    dpiY: 96.0,
                    ..Default::default()
                },
            );
            let drawn = bitmap.map(|b| {
                dc.SetTransform(&Matrix3x2::identity());
                dc.DrawImage(
                    &b,
                    Some(&Vector2 { X: offset.x as f32, Y: offset.y as f32 }),
                    None,
                    D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                    D2D1_COMPOSITE_MODE_SOURCE_COPY,
                );
            });
            surface.EndDraw()?;
            drawn?;
            Ok(surface)
        }
    }

    /// 画面の隅の括弧（L 字）。追いかけている範囲の目印。
    pub fn corner(&self, which: Corner, scale: f32, color: D2D1_COLOR_F) -> Result<Surface> {
        let len = (16.0 * scale).round();
        let stroke = (2.0 * scale).round().max(1.0);
        let size = len as u32;
        unsafe {
            let surface =
                self.dcomp.CreateSurface(size, size, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_ALPHA_MODE_PREMULTIPLIED)?;
            let mut offset = POINT::default();
            let dc: ID2D1DeviceContext = surface.BeginDraw(None, &mut offset)?;
            dc.SetTransform(&Matrix3x2::translation(offset.x as f32, offset.y as f32));
            dc.Clear(Some(&rgba(0.0, 0.0, 0.0, 0.0)));
            let brush = dc.CreateSolidColorBrush(&color, None);
            if let Ok(brush) = &brush {
                let (near, far) = (stroke / 2.0, len);
                let (x0, x1, y0, y1) = match which {
                    Corner::TopLeft => (near, far, near, far),
                    Corner::TopRight => (len - near, 0.0, near, far),
                    Corner::BottomLeft => (near, far, len - near, 0.0),
                    Corner::BottomRight => (len - near, 0.0, len - near, 0.0),
                };
                dc.DrawLine(Vector2 { X: x0, Y: y0 }, Vector2 { X: x1, Y: y0 }, brush, stroke, None);
                dc.DrawLine(Vector2 { X: x0, Y: y0 }, Vector2 { X: x0, Y: y1 }, brush, stroke, None);
            }
            surface.EndDraw()?;
            brush?;
            Ok(Surface { surface, w: size })
        }
    }
}

/// 試し用: 環境変数 `KASANE_WARP=1` なら、描く所と窓の取り込みの D3D を CPU の描き手（WARP）で作る。
pub fn warp() -> bool {
    std::env::var("KASANE_WARP").is_ok_and(|v| v == "1")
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
