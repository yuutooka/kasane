//! 窓ごとの画面の取り込み（Windows Graphics Capture）。M1 の BitBlt の代わり。
//!
//! 窓そのものの絵を取るので、ほかの窓に隠れていても、開く途中のアニメーションで下の窓が透けていても、
//! 窓の本当の中身が取れる。オーバーレイは写らない（owned の窓を含めない設定。さらに WDA でも外してある）。
//! 黄色い枠は出さない（非パッケージの exe でも RequestAccessAsync(Borderless) が通る: 2026-10-03 実測）。
//!
//! フレームは窓の中身が変わったときにだけ届き、プールには 2 枚までたまる。使うたびに全部取り出して
//! 一番新しいものを使う（たまったままだと古い絵になる）。
//!
//! 変わった所（DirtyRegions、Windows 11 24H2 から）も受け取る。取り出したフレーム全部の分を合わせて、
//! 使う 1 枚に付ける（間のフレームを読み戻さずに捨てても、そこで変わった所を取りこぼさない）。
//!
//! 読み戻しは GPU を待たない: 届いたフレームを 2 枚の読み戻し用の板に交互に写し、写し終わった板だけを読む
//! （`D3D11_MAP_FLAG_DO_NOT_WAIT`）。写し終わっていなければ前の絵を使い、次に見るときに読む。前は写して
//! すぐ読んでいたので、ゲームが GPU を使っている間、1 枚ごとに 50 ms ほど待っていた（7 Days、1920x1080）。

use std::sync::Once;
use std::time::{Duration, Instant};

use windows::core::{factory, Interface, Result};
use windows::Foundation::TimeSpan;
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureAccess, GraphicsCaptureAccessKind,
    GraphicsCaptureDirtyRegionMode, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{HMODULE, HWND, RECT};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_CPU_ACCESS_READ,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_FLAG_DO_NOT_WAIT, D3D11_MAP_READ,
    D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::{IDXGIDevice, DXGI_ERROR_WAS_STILL_DRAWING};
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;

use crate::geom::{self, Rect};

/// 取り込んだ 1 枚（BGRA、上から下）。`origin` はこの絵の左上が画面のどこか（物理 px）。
pub struct Frame {
    pub w: u32,
    pub h: u32,
    pub bgra: Vec<u8>,
    pub origin: (i32, i32),
    /// この取り込みで読み戻した何枚目か（1 から。判定の記録・観測の時刻に使う）
    pub id: u64,
    /// 撮った時刻（WGC の SystemRelativeTime、100 ns 単位）
    pub time: i64,
    /// 前に読み戻した 1 枚から変わった所（画面の座標）。分からなければ None（全部変わったかもしれない）
    pub dirty: Option<Vec<Rect>>,
}

/// 撮った時刻 `time`（`clock` が `now` にあたる物差し。どちらも 100 ns 単位）。画面に出る予定の時刻が付いていて、今より少し
/// 先のことがある。
fn taken_at(time: i64, clock: i64, now: Instant) -> Instant {
    let ago = if time > 0 { (clock - time).max(0) as u64 } else { 0 };
    now.checked_sub(Duration::from_nanos(ago * 100)).unwrap_or(now)
}

impl Frame {
    /// 画面の矩形 `r` を切り出す。絵からはみ出す部分があれば None。
    pub fn crop(&self, r: Rect) -> Option<Vec<u8>> {
        let (x0, y0) = (r.x - self.origin.0, r.y - self.origin.1);
        if r.w <= 0 || r.h <= 0 || x0 < 0 || y0 < 0 || x0 + r.w > self.w as i32 || y0 + r.h > self.h as i32 {
            return None;
        }
        let row = (r.w * 4) as usize;
        let mut out = Vec::with_capacity(row * r.h as usize);
        for y in 0..r.h {
            let start = (((y0 + y) as u32 * self.w + x0 as u32) * 4) as usize;
            out.extend_from_slice(&self.bgra[start..start + row]);
        }
        Some(out)
    }

    /// `crop` と同じ切り出しを、渡されたバッファへ（中身は入れ替える。確保し直さない）。はみ出せば false。
    pub fn crop_into(&self, r: Rect, out: &mut Vec<u8>) -> bool {
        let (x0, y0) = (r.x - self.origin.0, r.y - self.origin.1);
        if r.w <= 0 || r.h <= 0 || x0 < 0 || y0 < 0 || x0 + r.w > self.w as i32 || y0 + r.h > self.h as i32 {
            return false;
        }
        let row = (r.w * 4) as usize;
        out.clear();
        out.reserve(row * r.h as usize);
        for y in 0..r.h {
            let start = (((y0 + y) as u32 * self.w + x0 as u32) * 4) as usize;
            out.extend_from_slice(&self.bgra[start..start + row]);
        }
        true
    }

    /// この絵を撮った時刻（`now` は今の時刻）。分からなければ `now`。
    pub fn taken(&self, now: Instant) -> Instant {
        taken_at(self.time, crate::lag::now_100ns(), now)
    }

    /// 絵が覆っている画面の矩形。
    pub fn bounds(&self) -> Rect {
        Rect { x: self.origin.0, y: self.origin.1, w: self.w as i32, h: self.h as i32 }
    }
}

pub struct WindowCapture {
    hwnd: HWND,
    d3d: ID3D11Device,
    ctx: ID3D11DeviceContext,
    device: IDirect3DDevice,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    pool_size: SizeInt32,
    /// 読み戻し用の板 2 枚（大きさと板）。届いたフレームを交互に写す
    staging: [Option<(u32, u32, ID3D11Texture2D)>; 2],
    /// 写したが、まだ読んでいないフレーム
    copies: Copies,
    /// 最後に読んだ絵の、プールから取り出した時刻と読み終えた時刻
    timing: (i64, i64),
    /// 最後に読み戻した絵。杭の影（stake_shadow.rs）が別のスレッドで同じ絵を読むので、写さずに分け合う
    last: Option<std::sync::Arc<Frame>>,
    /// 使い終えた絵のバッファ（分け合った絵が返ってきた物。毎回 9 MB を確保して 0 で埋めると数 ms かかる）
    spare: Vec<Vec<u8>>,
    /// 前に読み戻してから取り出したフレームの、変わった所（絵の座標）。None = 分からない所があった
    dirty: Option<Vec<Rect>>,
    /// 読み戻した枚数
    count: u64,
    /// 全力（lag.rs）: 毎フレーム届けてもらい、プールがいっぱいでも待たない
    fast: bool,
    /// プールの板の数（ふつう 2。低遅延 `LOW_LATENCY_BUFFERS`: `set_buffers`）
    buffers: i32,
}

/// 読み戻し用の板 2 枚に写したフレームのうち、まだ読んでいない物（古い順）。
#[derive(Default)]
struct Copies(Vec<Pending>);

impl Copies {
    /// 次のフレームを写す板と、それに替えて捨てるフレーム（`count`: これまでに読んだ枚数）。2 枚とも読んでいなければ、
    /// 新しい方を替える。古い方まで替えていたときは、写し終わる前に次のフレームが届く（GPU が混んでいる）あいだ、1 枚も
    /// 読めなかった。
    fn next(&mut self, count: u64) -> (usize, Option<Pending>) {
        let replaced = if self.0.len() == 2 { self.0.pop() } else { None };
        (self.0.first().map_or((count as usize + 1) % 2, |p| 1 - p.slot), replaced)
    }

    /// 写し終わっている（`done`）フレームのうち、いちばん新しい物（`newest`: いちばん新しいフレームだけを見る）。それより古い
    /// フレームは、変わった所を引き継いで捨てる。
    fn take(&mut self, newest: bool, mut done: impl FnMut(usize) -> Result<bool>) -> Result<Option<Pending>> {
        for i in (0..self.0.len()).rev().take(if newest { 1 } else { 2 }) {
            if done(self.0[i].slot)? {
                let newer = self.0.split_off(i + 1);
                let read = std::mem::replace(&mut self.0, newer);
                return Ok(read.into_iter().reduce(|old, p| Pending { dirty: merged(old.dirty, p.dirty), ..p }));
            }
        }
        Ok(None)
    }
}

/// 続けて届いた 2 枚の、変わった所を合わせる（どちらかが分からなければ None）。
fn merged(older: Option<Vec<Rect>>, newer: Option<Vec<Rect>>) -> Option<Vec<Rect>> {
    let (mut all, more) = (older?, newer?);
    all.extend(more);
    Some(all)
}

/// 読み戻し用の板に写したが、まだ読んでいないフレーム。
struct Pending {
    slot: usize,
    w: u32,
    h: u32,
    time: i64,
    /// プールから取り出した時刻（lag::now_100ns）
    taken: i64,
    origin: (i32, i32),
    /// 前に読んだ 1 枚から変わった所（絵の座標）。None = 分からない
    dirty: Option<Vec<Rect>>,
}

/// 写したばかりの板を読めるか試す長さ（GPU が空いていれば写し終わる。ゲームが GPU を使っていれば待たない）
const READ_SPIN: Duration = Duration::from_millis(3);

static BORDERLESS: Once = Once::new();
/// 届く間隔の下限（100 ns 単位。50 ms）
const MIN_INTERVAL_100NS: i64 = 500_000;

impl WindowCapture {
    /// 窓 `hwnd` の取り込みを始める。COM（MTA）を初期化したスレッドで呼ぶ。
    pub fn new(hwnd: HWND) -> Result<Self> {
        BORDERLESS.call_once(|| {
            // 黄色い枠を出さない許可（プロセスで 1 回）。断られても取り込み自体はできる
            if let Ok(op) = GraphicsCaptureAccess::RequestAccessAsync(GraphicsCaptureAccessKind::Borderless) {
                let _ = op.get();
            }
        });
        unsafe {
            let mut d3d = None;
            let mut ctx = None;
            D3D11CreateDevice(
                None,
                if crate::gfx::warp() { D3D_DRIVER_TYPE_WARP } else { D3D_DRIVER_TYPE_HARDWARE },
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut d3d),
                None,
                Some(&mut ctx),
            )?;
            let (d3d, ctx): (ID3D11Device, ID3D11DeviceContext) =
                (d3d.expect("D3D11 device"), ctx.expect("D3D11 context"));
            let dxgi: IDXGIDevice = d3d.cast()?;
            let device: IDirect3DDevice = CreateDirect3D11DeviceFromDXGIDevice(&dxgi)?.cast()?;
            let item: GraphicsCaptureItem =
                factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?.CreateForWindow(hwnd)?;
            let pool_size = item.Size()?;
            // 閉じた・大きさの無い窓（すぐ消えたツールチップなど）の絵の溜め場は作らない（2026-11-16: 上に開いた窓に
            // 次々と重ねていた間に、溜め場を作る所で落ちた）
            if !windows::Win32::UI::WindowsAndMessaging::IsWindow(Some(hwnd)).as_bool()
                || pool_size.Width <= 0
                || pool_size.Height <= 0
            {
                return Err(windows::core::Error::new(
                    windows::core::HRESULT(0x80070578u32 as i32),
                    "窓が閉じたか、大きさがありません",
                ));
            }
            let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
                &device,
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                2,
                pool_size,
            )?;
            let session = pool.CreateCaptureSession(&item)?;
            let _ = session.SetIsBorderRequired(false);
            let _ = session.SetIsCursorCaptureEnabled(false);
            let _ = session.SetIncludeSecondaryWindows(false);
            // 60 fps も要らない。届く間隔の下限 50 ms（全力の設定では毎フレーム: `set_fast`）
            let _ = session.SetMinUpdateInterval(TimeSpan { Duration: MIN_INTERVAL_100NS });
            // 変わった所を知らせてもらう（絵はいつも全体が届く）
            let _ = session.SetDirtyRegionMode(GraphicsCaptureDirtyRegionMode::ReportOnly);
            session.StartCapture()?;
            Ok(Self {
                hwnd,
                d3d,
                ctx,
                device,
                pool,
                session,
                pool_size,
                staging: [None, None],
                copies: Copies::default(),
                timing: (0, 0),
                last: None,
                spare: Vec::new(),
                dirty: None,
                count: 0,
                fast: false,
                buffers: 2,
            })
        }
    }

    /// 最後に読み戻した絵（新しいフレームは取りに行かない）。
    pub fn last(&self) -> Option<&Frame> {
        self.last.as_deref()
    }

    /// 最後に読み戻した絵を、写さずに分け合う（別のスレッドで読む物）。使い終えたら `recycle` で返す。
    pub fn shared(&self) -> Option<std::sync::Arc<Frame>> {
        self.last.clone()
    }

    /// 分け合った絵を返す（ほかに持つ者がいなければ、そのバッファを次の読み戻しに使う）。
    pub fn recycle(&mut self, f: std::sync::Arc<Frame>) {
        if let Ok(f) = std::sync::Arc::try_unwrap(f) {
            if self.spare.is_empty() {
                self.spare.push(f.bgra);
            }
        }
    }

    /// 一番新しい絵（届いていなければ前の絵）。最初の 1 枚は少し待つ。
    pub fn latest(&mut self) -> Option<&Frame> {
        let first = self.last.is_none();
        let deadline = Instant::now() + Duration::from_millis(if first { 500 } else { 0 });
        loop {
            match self.drain() {
                Ok(true) => break,
                Ok(false) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
                Ok(false) => break,
                Err(e) => {
                    eprintln!("窓の取り込みに失敗しました: {e}");
                    break;
                }
            }
        }
        self.last.as_deref()
    }

    /// 全力の設定を当てる（毎フレーム届けてもらう。切れば 50 ms ごと）。変わったときだけ何かする。
    pub fn set_fast(&mut self, fast: bool) {
        if self.fast != fast {
            self.fast = fast;
            let every = if fast { 0 } else { MIN_INTERVAL_100NS };
            let _ = self.session.SetMinUpdateInterval(TimeSpan { Duration: every });
        }
    }

    /// プールの板の数を変える（変わったときだけ作り直す）。プールの板が全部埋まっている間（読み取りのスレッドが OCR の
    /// 結果を当てはめている・動いた先を探している）に届いた絵は捨てられ、あとで取り出す一番新しい絵は、埋まったときの
    /// 古い絵になる（全力の再生の試しで、撮ってから取り出すまで中央値 50〜70 ms の区間があった）。板を増やせば、止まって
    /// いた間の新しい絵まで残る。低遅延の設定で増やす（窓の大きさの板 1 枚 = 1920x1080 で 8 MB の GPU のメモリ）
    pub fn set_buffers(&mut self, n: i32) {
        if self.buffers != n
            && n >= 1
            && self.pool.Recreate(&self.device, DirectXPixelFormat::B8G8R8A8UIntNormalized, n, self.pool_size).is_ok()
        {
            self.buffers = n;
            self.dirty = None;
        }
    }

    /// 最後に読んだ絵を、プールから取り出した時刻と読み終えた時刻（lag::now_100ns）。遅れの内訳を測る
    pub fn timing(&self) -> (i64, i64) {
        self.timing
    }

    /// 届いた絵を写したが、まだ読めていないか。
    pub fn reading(&self) -> bool {
        !self.copies.0.is_empty()
    }

    /// 新しい絵が届いていれば読み戻して true（待たない）。
    pub fn poll(&mut self) -> bool {
        self.drain().unwrap_or(false)
    }

    /// プールにたまったフレームを全部取り出し、一番新しいものを読み戻し用の板に写す。写し終わった板があれば
    /// 読んで、新しい絵があれば true（GPU は待たない）。
    fn drain(&mut self) -> Result<bool> {
        let mut prof = crate::lag::Prof::new();
        let mut newest = None;
        let mut taken = 0;
        while let Ok(f) = self.pool.TryGetNextFrame() {
            self.add_dirty(&f);
            newest = Some(f);
            taken += 1;
        }
        if taken >= 2 {
            // プールがいっぱいだった: 取りこぼした間に、どこが変わったかは分からない（前は次の 1 枚を 40 ms 待って
            // いたが、待つほど見張りが遅れて、またプールがいっぱいになっていた）
            self.dirty = None;
        }
        prof.mark("take");
        let copied = newest.is_some();
        if let Some(frame) = newest {
            self.copy(&frame)?;
        }
        prof.mark("copy");
        // 写したばかりなら、GPU が空いていれば写し終わるのは一瞬: 少しだけ（`READ_SPIN`）読めるか試す。ゲームが
        // GPU を使っていて写し終わらなければ、待たずに次に見るときに読む（前に写した物が写し終わっていれば、それを読む）
        let mut r = self.read_copy(copied);
        if copied {
            let until = Instant::now() + READ_SPIN;
            while matches!(r, Ok(false)) && Instant::now() < until {
                std::thread::yield_now();
                r = self.read_copy(true);
            }
            if matches!(r, Ok(false)) {
                r = self.read_copy(false);
            }
        }
        prof.mark("read");
        prof.report("wgc");
        r
    }

    /// フレームを、読み戻し用の板に写す（どちらの板に写すかは `Copies::next`）。
    fn copy(&mut self, frame: &Direct3D11CaptureFrame) -> Result<()> {
        let time = frame.SystemRelativeTime().map(|t| t.Duration).unwrap_or(0);
        let content = frame.ContentSize()?;
        if content.Width != self.pool_size.Width || content.Height != self.pool_size.Height {
            // 窓の大きさが変わった: プールを作り直す（この 1 枚は使える範囲だけ使う）
            self.pool.Recreate(&self.device, DirectXPixelFormat::B8G8R8A8UIntNormalized, self.buffers, content)?;
            self.pool_size = content;
            self.dirty = None;
        }
        unsafe {
            let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
            let tex: ID3D11Texture2D = access.GetInterface()?;
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            tex.GetDesc(&mut desc);
            let w = (content.Width as u32).min(desc.Width);
            let h = (content.Height as u32).min(desc.Height);
            let (slot, replaced) = self.copies.next(self.count);
            let staging = self.staging_for(slot, &desc)?;
            self.ctx.CopyResource(&staging, &tex);
            // すぐ GPU に送る（送らないと、読みに行くまで写し始めない）
            self.ctx.Flush();
            // 最初の 1 枚は全部が新しい。読んでいないまま替えた物の変わった所も合わせる
            let mut dirty = if self.last.is_none() { None } else { self.dirty.take() };
            if let Some(old) = replaced {
                dirty = merged(old.dirty, dirty);
            }
            self.dirty = Some(Vec::new());
            let origin = self.origin_for(w, h);
            let taken = crate::lag::now_100ns();
            self.copies.0.push(Pending { slot, w, h, time, taken, origin, dirty });
        }
        Ok(())
    }

    /// 写し終わった板があれば読んで、新しい絵にする（写し終わっていなければ false。待たない。`newest` は `Copies::take`）。
    fn read_copy(&mut self, newest: bool) -> Result<bool> {
        let mut map = D3D11_MAPPED_SUBRESOURCE::default();
        let (ctx, boards) = (&self.ctx, &self.staging);
        let done = |slot: usize| {
            let Some((_, _, board)) = &boards[slot] else { return Ok(false) };
            match unsafe { ctx.Map(board, 0, D3D11_MAP_READ, D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32, Some(&mut map)) } {
                Ok(()) => Ok(true),
                Err(e) if e.code() == DXGI_ERROR_WAS_STILL_DRAWING => Ok(false),
                Err(e) => Err(e),
            }
        };
        let Some(p) = self.copies.take(newest, done)? else { return Ok(false) };
        unsafe {
            let row = (p.w * 4) as usize;
            // 前の絵のバッファを使い回す。毎回 9 MB（1920x1200）を確保して 0 で埋めると、それだけで 4 ms かかり
            // （コピーそのものは 0.4 ms）、メモリも毎フレーム触り直していた（docs/review-speed-quality-model §1.3）
            // 前の絵を分け合っている者がいれば（杭の影）、返ってきたバッファを使う
            let mut bgra = match self.last.take().map(std::sync::Arc::try_unwrap) {
                Some(Ok(f)) => f.bgra,
                _ => self.spare.pop().unwrap_or_default(),
            };
            bgra.resize(row * p.h as usize, 0);
            let pitch = map.RowPitch as usize;
            if pitch == row {
                let n = bgra.len();
                bgra.copy_from_slice(std::slice::from_raw_parts(map.pData as *const u8, n));
            } else {
                for y in 0..p.h as usize {
                    let src = std::slice::from_raw_parts((map.pData as *const u8).add(y * pitch), row);
                    bgra[y * row..(y + 1) * row].copy_from_slice(src);
                }
            }
            if let Some((_, _, board)) = &self.staging[p.slot] {
                self.ctx.Unmap(board, 0);
            }
            self.count += 1;
            // 変わった所は画面の座標にして渡す
            let dirty = p
                .dirty
                .map(|v| v.into_iter().map(|r| Rect { x: r.x + p.origin.0, y: r.y + p.origin.1, ..r }).collect());
            self.last =
                Some(std::sync::Arc::new(Frame { w: p.w, h: p.h, bgra, origin: p.origin, id: self.count, time: p.time, dirty }));
            self.timing = (p.taken, crate::lag::now_100ns());
        }
        Ok(true)
    }

    /// 取り出したフレームの変わった所を足す。教えてもらえなければ「分からない」にする。
    fn add_dirty(&mut self, f: &Direct3D11CaptureFrame) {
        let Some(acc) = self.dirty.as_mut() else { return };
        match f.DirtyRegions().and_then(|v| v.into_iter().map(Ok).collect::<Result<Vec<_>>>()) {
            Ok(rs) => {
                acc.extend(rs.into_iter().map(|r| Rect { x: r.X, y: r.Y, w: r.Width, h: r.Height }));
                // 細かい矩形が増えすぎたら、外接矩形 1 つにまとめる
                if acc.len() > 64 {
                    let u = acc.iter().skip(1).fold(acc[0], |u, r| geom::union(u, *r));
                    *acc = vec![u];
                }
            }
            Err(_) => self.dirty = None,
        }
    }

    fn staging_for(&mut self, slot: usize, desc: &D3D11_TEXTURE2D_DESC) -> Result<ID3D11Texture2D> {
        if let Some((w, h, t)) = &self.staging[slot] {
            if (*w, *h) == (desc.Width, desc.Height) {
                return Ok(t.clone());
            }
        }
        let mut d = *desc;
        d.Usage = D3D11_USAGE_STAGING;
        d.BindFlags = 0;
        d.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        d.MiscFlags = 0;
        let mut t = None;
        unsafe { self.d3d.CreateTexture2D(&d, None, Some(&mut t))? };
        let t = t.expect("CreateTexture2D returned no texture");
        self.staging[slot] = Some((desc.Width, desc.Height, t.clone()));
        Ok(t)
    }

    /// 絵の左上が画面のどこか。絵の大きさが DWM の枠（影を除いた外形）と同じならその左上、
    /// GetWindowRect と同じならその左上（どちらに合わせて取り込まれるかは窓の種類による）。
    fn origin_for(&self, w: u32, h: u32) -> (i32, i32) {
        let size = (w as i32, h as i32);
        if let Some(f) = geom::frame_bounds(self.hwnd) {
            if (f.w, f.h) == size {
                return (f.x, f.y);
            }
        }
        let mut r = RECT::default();
        unsafe {
            let _ = GetWindowRect(self.hwnd, &mut r);
        }
        if (r.right - r.left, r.bottom - r.top) == size {
            return (r.left, r.top);
        }
        // どちらとも違う（大きさが変わる途中など）: 枠の中央に合わせる
        let f = geom::frame_bounds(self.hwnd).unwrap_or_default();
        if std::env::var_os("KASANE_DEBUG").is_some() {
            eprintln!("  （取り込みの大きさ {size:?} が枠 {f:?} とも GetWindowRect {r:?} とも違う）");
        }
        (f.x + (f.w - size.0) / 2, f.y + (f.h - size.1) / 2)
    }
}

impl Drop for WindowCapture {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_time_a_picture_was_taken_is_put_on_our_clock() {
        let (now, clock) = (Instant::now(), 50_000_000_000);
        let ago = |time: i64| now - taken_at(time, clock, now);
        assert_eq!(ago(clock - 300_000), Duration::from_millis(30));
        assert_eq!(ago(clock + 40_000), Duration::ZERO, "画面に出る予定の時刻");
        assert_eq!(ago(0), Duration::ZERO, "時刻の付いていない絵");
    }

    fn pending(slot: usize, time: i64, dirty: Option<Vec<Rect>>) -> Pending {
        Pending { slot, w: 0, h: 0, time, taken: 0, origin: (0, 0), dirty }
    }

    /// `every` ms おきに届くフレームを、写すのに `busy` ms かかる GPU で、`poll` ms おきに見に行ったときに読めた
    /// （いつ、いつ届いたフレーム）
    fn read_back(every: i64, busy: i64, poll: i64) -> Vec<(i64, i64)> {
        let (mut copies, mut ready, mut newest, mut read) = (Copies::default(), [0; 2], -1, Vec::new());
        for t in (0..1000).step_by(poll as usize) {
            let came = t / every * every;
            if came > newest {
                let (slot, _) = copies.next(read.len() as u64);
                copies.0.push(pending(slot, came, None));
                (ready[slot], newest) = (t + busy, came);
            }
            if let Some(p) = copies.take(false, |slot| Ok(ready[slot] <= t)).unwrap() {
                read.push((t, p.time));
            }
        }
        read
    }

    #[test]
    fn a_busy_gpu_does_not_starve_the_reader() {
        // 標準は 50 ms、低遅延は 16 ms おきに届く。写し終わる前に次が届いても、途切れずに読める
        for (every, busy, poll) in [(50, 28, 31), (50, 45, 31), (16, 12, 15), (16, 20, 4), (16, 40, 4)] {
            let read = read_back(every, busy, poll);
            let gap = read.windows(2).map(|p| p[1].0 - p[0].0).max().unwrap_or(1000);
            let late = read.iter().map(|(at, came)| at - came).max().unwrap_or(1000);
            let what = format!("{every} ms おき・写すのに {busy} ms: {} 枚・間 {gap}・遅れ {late}", read.len());
            assert!(gap <= busy.max(every) + 2 * poll && late <= 2 * busy.max(every) + poll, "{what}");
            assert!(read.windows(2).all(|p| p[0].1 < p[1].1), "{what}: 古い順に読む");
        }
        // すぐ写し終わるなら、届いた物を全部、届いたときに読む
        let read = read_back(50, 0, 10);
        assert!(read.len() == 20 && read.iter().all(|(at, came)| at == came), "{read:?}");
    }

    #[test]
    fn changes_of_a_skipped_picture_are_handed_to_the_next() {
        let r = |x: i32| Rect { x, y: 0, w: 5, h: 5 };
        let two = |a: Option<Vec<Rect>>| Copies(vec![pending(0, 1, a), pending(1, 2, Some(vec![r(20)]))]);
        // 古い方だけ写し終わっていれば、それを読んで、新しい方は残す
        let mut copies = two(Some(vec![r(10)]));
        assert!(copies.take(true, |slot| Ok(slot == 0)).unwrap().is_none(), "新しい方はまだ");
        let p = copies.take(false, |slot| Ok(slot == 0)).unwrap().unwrap();
        assert_eq!((p.time, p.dirty, copies.0.len()), (1, Some(vec![r(10)]), 1));
        // どちらも写し終わっていれば、新しい方を読む。変わった所は、古い方の分も
        let mut copies = two(Some(vec![r(10)]));
        let p = copies.take(false, |_| Ok(true)).unwrap().unwrap();
        assert_eq!((p.time, p.dirty, copies.0.len()), (2, Some(vec![r(10), r(20)]), 0));
        assert_eq!(two(None).take(false, |_| Ok(true)).unwrap().unwrap().dirty, None, "分からない所があった");
    }
}
