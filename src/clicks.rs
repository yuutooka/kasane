//! 訳している窓の上での、右ボタンのダブルクリック（やり直し: Ctrl+Alt+R と同じ）。
//!
//! マウスの入力は Raw Input で受け取る（`RIDEV_INPUTSINK`。メッセージだけの窓で、どの窓が前でも届く）。入力を
//! 横取りしないので、kasane が忙しくても、マウスの動きや相手のアプリの右クリックは遅れない（全体のマウスの
//! フック `WH_MOUSE_LL` は、kasane の返事が遅いとシステム全体のマウスが引っかかる）。
//! ダブルクリックの判定はシステムの設定（間隔 `GetDoubleClickTime`、ずれ `SM_CXDOUBLECLK`）に合わせる。
//! 標準では前にある窓の上で数える。設定を入れると、カーソルの下の翻訳対象（またはその所有窓）で数える。

use windows::core::{w, Result};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime;
use windows::Win32::UI::Input::{
    GetRawInputData, RegisterRawInputDevices, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER, RIDEV_INPUTSINK,
    RID_INPUT, RIM_TYPEMOUSE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, GetAncestor, GetCursorPos, GetForegroundWindow, GetSystemMetrics,
    RegisterClassExW, WindowFromPoint, GA_ROOT, GA_ROOTOWNER, HWND_MESSAGE, RI_MOUSE_RIGHT_BUTTON_DOWN, RI_MOUSE_WHEEL,
    SM_CXDOUBLECLK, SM_CYDOUBLECLK, WINDOW_EX_STYLE, WINDOW_STYLE, WNDCLASSEXW,
};

/// ホイールの段（時刻 ms・段の量・前の窓）。杭の影の記録（stake_shadow.rs）が取り出す（記録だけ。探す所には使わない）。
/// 取り出されなければ 1000 件で止める。
static WHEEL: std::sync::Mutex<Vec<(u64, i32, isize)>> = std::sync::Mutex::new(Vec::new());

/// 溜まったホイールの段を取り出す。
pub fn take_wheel() -> Vec<(u64, i32, isize)> {
    WHEEL.lock().map(|mut v| std::mem::take(&mut *v)).unwrap_or_default()
}

/// 右ボタンを押した 1 回（押した先の窓・位置・時刻）。
#[derive(Clone, Copy)]
struct RightClick {
    target: isize,
    x: i32,
    y: i32,
    time: u32,
}

/// 2 回の押しを組にする。組になったら次の押しから数え直す。
#[derive(Default)]
struct RightClickTracker(Option<RightClick>);

impl RightClickTracker {
    /// 押した。前の押しと同じ窓で、時間（`timeout` ms 以内）とずれ（幅 `width`・高さ `height` の中）がシステムの
    /// ダブルクリックの範囲なら true。
    fn down(&mut self, click: RightClick, timeout: u32, width: i32, height: i32) -> bool {
        let is_double = self.0.is_some_and(|first| {
            let dx = (click.x as i64 - first.x as i64).abs();
            let dy = (click.y as i64 - first.y as i64).abs();
            click.target == first.target
                && click.time.wrapping_sub(first.time) <= timeout
                && dx * 2 < i64::from(width.max(1))
                && dy * 2 < i64::from(height.max(1))
        });
        self.0 = (!is_double).then_some(click);
        is_double
    }
}

/// 右ボタンのダブルクリックを見る係（メインのスレッドで作り、`WM_INPUT` を渡す）。
pub struct RightDoubleClick {
    _sink: HWND,
    clicks: RightClickTracker,
    without_focus: bool,
}

/// ポインターの下を優先し、その窓に訳が無いときだけ所有窓を使う。
fn translated_target(under: isize, owner: isize, mut translating: impl FnMut(isize) -> bool) -> Option<isize> {
    if under != 0 && translating(under) {
        Some(under)
    } else if owner != 0 && owner != under && translating(owner) {
        Some(owner)
    } else {
        None
    }
}

impl RightDoubleClick {
    /// メッセージだけの窓を作り、マウスの Raw Input を受け取り始める。
    pub fn install() -> Result<Self> {
        unsafe {
            let instance = GetModuleHandleW(None)?;
            let class = w!("kasane_right_double_click");
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(sink_proc),
                hInstance: instance.into(),
                lpszClassName: class,
                ..Default::default()
            };
            RegisterClassExW(&wc);
            let sink = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class,
                w!("kasane input"),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                Some(instance.into()),
                None,
            )?;
            // 汎用デスクトップのマウス（usage page 1、usage 2）
            let device = RAWINPUTDEVICE { usUsagePage: 1, usUsage: 2, dwFlags: RIDEV_INPUTSINK, hwndTarget: sink };
            RegisterRawInputDevices(&[device], std::mem::size_of::<RAWINPUTDEVICE>() as u32)?;
            Ok(Self { _sink: sink, clicks: RightClickTracker::default(), without_focus: false })
        }
    }

    /// `WM_INPUT` を見て、右ボタンをダブルクリックした窓を返す。
    /// メッセージは呼び出し側で、いつもどおり DispatchMessage に渡すこと。
    pub fn on_input(&mut self, lparam: LPARAM, time: u32, translating: impl FnMut(isize) -> bool) -> Option<isize> {
        unsafe {
            let mut input = RAWINPUT::default();
            let mut size = std::mem::size_of::<RAWINPUT>() as u32;
            let header = std::mem::size_of::<RAWINPUTHEADER>() as u32;
            let read = GetRawInputData(
                HRAWINPUT(lparam.0 as *mut _),
                RID_INPUT,
                Some(&mut input as *mut _ as *mut _),
                &mut size,
                header,
            );
            if read == u32::MAX || input.header.dwType != RIM_TYPEMOUSE.0 {
                return None;
            }
            let flags = u32::from(input.data.mouse.Anonymous.Anonymous.usButtonFlags);
            if flags & RI_MOUSE_WHEEL != 0 {
                let delta = input.data.mouse.Anonymous.Anonymous.usButtonData as i16 as i32;
                let front = GetAncestor(GetForegroundWindow(), GA_ROOT).0 as isize;
                let ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_millis() as u64);
                if let Ok(mut v) = WHEEL.lock() {
                    if v.len() < 1000 {
                        v.push((ms, delta, front));
                    }
                }
            }
            if flags & RI_MOUSE_RIGHT_BUTTON_DOWN == 0 {
                return None;
            }
            let mut p = POINT::default();
            GetCursorPos(&mut p).ok()?;
            let under = GetAncestor(WindowFromPoint(p), GA_ROOT);
            let without_focus = crate::panel::right_click_without_focus();
            if self.without_focus != without_focus {
                self.clicks = RightClickTracker::default();
                self.without_focus = without_focus;
            }
            let target = if without_focus {
                let owner = GetAncestor(under, GA_ROOTOWNER);
                translated_target(under.0 as isize, owner.0 as isize, translating)
            } else {
                let front = GetAncestor(GetForegroundWindow(), GA_ROOT);
                (!front.is_invalid() && under == front).then_some(front.0 as isize)
            };
            let Some(target) = target else {
                self.clicks = RightClickTracker::default();
                return None;
            };
            let click = RightClick { target, x: p.x, y: p.y, time };
            let (width, height) = (GetSystemMetrics(SM_CXDOUBLECLK), GetSystemMetrics(SM_CYDOUBLECLK));
            let double = self.clicks.down(click, GetDoubleClickTime(), width, height);
            if double && std::env::var_os("KASANE_DEBUG").is_some() {
                eprintln!("  （右のダブルクリック: 窓 {:#x}）", click.target);
            }
            double.then_some(click.target)
        }
    }
}

/// なぞった所だけ訳す（設定 `rub`。rub.rs）: `WM_INPUT` のたびに、ポインターの位置を見る。
#[derive(Default)]
pub struct Rubbing {
    strokes: crate::rub::Strokes,
    last: u32,
}

impl Rubbing {
    /// なぞったと分かったら、なぞった点（画面の物理 px）を返す。ボタンを押している間（字の選択・ドラッグ）と、
    /// ポインターが見えない間（ゲームが視点を動かしている）は数えない。
    pub fn on_input(&mut self, time: u32) -> Option<Vec<(i32, i32)>> {
        use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_MBUTTON, VK_RBUTTON};
        use windows::Win32::UI::WindowsAndMessaging::{GetCursorInfo, CURSORINFO, CURSOR_SHOWING};
        // 1 秒に 1000 回知らせるマウスでも、見るのは 4 ms おき
        if time.wrapping_sub(self.last) < 4 || !crate::panel::rub() {
            return None;
        }
        self.last = time;
        unsafe {
            let mut c = CURSORINFO { cbSize: std::mem::size_of::<CURSORINFO>() as u32, ..Default::default() };
            GetCursorInfo(&mut c).ok()?;
            if c.flags != CURSOR_SHOWING
                || [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON].iter().any(|k| GetAsyncKeyState(k.0.into()) < 0)
            {
                self.strokes.reset();
                return None;
            }
            let scale = windows::Win32::UI::HiDpi::GetDpiForSystem() as f32 / 96.0;
            self.strokes.moved(c.ptScreenPos.x, c.ptScreenPos.y, time, scale)
        }
    }
}

unsafe extern "system" fn sink_proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    DefWindowProcW(h, m, w, l)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn click(target: isize, x: i32, y: i32, time: u32) -> RightClick {
        RightClick { target, x, y, time }
    }

    #[test]
    fn uses_the_translated_window_under_the_pointer_or_its_owner() {
        let translating = |window| [10, 20].contains(&window);
        assert_eq!(translated_target(20, 10, translating), Some(20));
        assert_eq!(translated_target(30, 10, translating), Some(10));
        assert_eq!(translated_target(40, 50, translating), None);
        assert_eq!(translated_target(0, 0, translating), None);
    }

    #[test]
    fn accepts_a_system_sized_double_click_and_starts_a_new_pair() {
        let mut tracker = RightClickTracker::default();
        assert!(!tracker.down(click(1, 100, 100, 10), 500, 8, 8));
        assert!(tracker.down(click(1, 103, 102, 300), 500, 8, 8));
        assert!(!tracker.down(click(1, 100, 100, 400), 500, 8, 8));
        assert!(tracker.down(click(1, 100, 100, 600), 500, 8, 8));
    }

    #[test]
    fn clicks_outside_time_distance_or_target_start_a_new_pair() {
        let mut timeout = RightClickTracker::default();
        assert!(!timeout.down(click(1, 100, 100, 10), 500, 8, 8));
        assert!(!timeout.down(click(1, 100, 100, 511), 500, 8, 8));

        let mut distance = RightClickTracker::default();
        assert!(!distance.down(click(1, 100, 100, 10), 500, 8, 8));
        assert!(!distance.down(click(1, 104, 100, 100), 500, 8, 8));
        assert!(distance.down(click(1, 104, 100, 200), 500, 8, 8));

        let mut target = RightClickTracker::default();
        assert!(!target.down(click(1, 100, 100, 10), 500, 8, 8));
        assert!(!target.down(click(2, 100, 100, 100), 500, 8, 8));
        assert!(target.down(click(2, 100, 100, 200), 500, 8, 8));
    }

    #[test]
    fn click_time_comparison_handles_tick_count_wraparound() {
        let mut tracker = RightClickTracker::default();
        assert!(!tracker.down(click(1, 100, 100, u32::MAX - 100), 500, 8, 8));
        assert!(tracker.down(click(1, 100, 100, 100), 500, 8, 8));
    }
}
