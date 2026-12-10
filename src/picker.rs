//! 訳す対象の窓を選ぶ。M0 では「カーソルの下の窓」をホットキーで選ぶ。

use windows::core::{BOOL, PWSTR};
use windows::Win32::Foundation::{CloseHandle, FALSE, HWND, LPARAM, POINT, TRUE};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetAncestor, GetClassNameW, GetCursorPos, GetWindowLongW, GetWindowRect, GetWindowTextW,
    GetWindowThreadProcessId, IsIconic, IsWindowVisible, WindowFromPoint, GA_ROOT, GWL_EXSTYLE, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
};

use crate::geom;

/// カーソルの下にあるトップレベルの窓。kasane 自身の窓（パネルも）・クリックが透ける窓・最前面の重ね窓（Discord など
/// ほかのアプリのオーバーレイ）・設定 `pick_skip` のプロセスの窓は飛ばして、その下の窓を選ぶ。
pub fn window_under_cursor() -> Option<HWND> {
    let mut p = POINT::default();
    unsafe { GetCursorPos(&mut p).ok()? };
    let skip = crate::panel::options().pick_skip;
    // 上から順に（EnumWindows は手前から）、カーソルを含む見えている窓のうち、飛ばさない最初の物
    struct Seek {
        p: POINT,
        skip: Vec<String>,
        found: Option<HWND>,
    }
    unsafe extern "system" fn each(h: HWND, l: LPARAM) -> BOOL {
        let s = unsafe { &mut *(l.0 as *mut Seek) };
        let mut r = windows::Win32::Foundation::RECT::default();
        let inside = unsafe { GetWindowRect(h, &mut r) }.is_ok()
            && s.p.x >= r.left
            && s.p.x < r.right
            && s.p.y >= r.top
            && s.p.y < r.bottom;
        if !inside || !unsafe { IsWindowVisible(h) }.as_bool() || geom::is_cloaked(h) || passes_over(h, &s.skip) {
            return TRUE;
        }
        s.found = Some(h);
        FALSE
    }
    let mut seek = Seek { p, skip, found: None };
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut seek as *mut Seek as isize));
    }
    seek.found.or_else(|| unsafe {
        let h = WindowFromPoint(p);
        let root = GetAncestor(h, GA_ROOT);
        (!h.is_invalid() && !root.is_invalid()).then_some(root)
    })
}

/// 窓を選ぶときに飛ばす窓か: kasane 自身（パネルも）・クリックが透ける窓・最前面の重ね窓（ほかのアプリの
/// オーバーレイ: 最前面で、重ね窓で、道具窓か前に出ない窓）・Discord と Steam のオーバーレイ・`skip` のプロセス（小文字）。
fn passes_over(h: HWND, skip: &[String]) -> bool {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    let name = process_name(h).to_lowercase();
    if pid == unsafe { GetCurrentProcessId() }
        || name.starts_with("kasane")
        || crate::panel::matches_process(skip, &name)
    {
        return true;
    }
    let ex = unsafe { GetWindowLongW(h, GWL_EXSTYLE) } as u32;
    let has = |f: windows::Win32::UI::WindowsAndMessaging::WINDOW_EX_STYLE| ex & f.0 != 0;
    has(WS_EX_TRANSPARENT)
        || (has(WS_EX_TOPMOST) && has(WS_EX_LAYERED) && (has(WS_EX_TOOLWINDOW) || has(WS_EX_NOACTIVATE)))
        || overlay_of(&name, has(WS_EX_TOPMOST) || has(WS_EX_TOOLWINDOW))
}

fn overlay_of(process: &str, on_top: bool) -> bool {
    process.starts_with("gameoverlayui") || (process.starts_with("discord") && on_top)
}

/// 対象にできない窓なら理由を返す。
pub fn check(h: HWND) -> Result<(), &'static str> {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    if pid == unsafe { GetCurrentProcessId() } {
        return Err("kasane 自身の窓です");
    }
    if !unsafe { IsWindowVisible(h) }.as_bool() || geom::is_cloaked(h) {
        return Err("見えていない窓です");
    }
    match class_name(h).as_str() {
        "Progman" | "WorkerW" => Err("デスクトップです"),
        "Shell_TrayWnd" | "Shell_SecondaryTrayWnd" => Err("タスクバーです"),
        _ => Ok(()),
    }
}

/// 窓 `t` より手前（z 順で上）にある、同じプロセスの見えている窓で、`t` の枠に重なる物（上から順。`t` 自身は含まない）。
/// 選ぶたびに開く窓・吹き出し（ツールチップ）・右クリックのメニューなど（設定 `follow`）。小さすぎる物（8 px 未満）・
/// クリックが透ける物・最小化した物は除く。`t` が見つからなければ空。
pub fn windows_above(t: HWND) -> Vec<HWND> {
    struct Seek {
        t: HWND,
        pid: u32,
        frame: crate::geom::Rect,
        found: Vec<HWND>,
        reached: bool,
    }
    unsafe extern "system" fn each(h: HWND, l: LPARAM) -> BOOL {
        let s = unsafe { &mut *(l.0 as *mut Seek) };
        if h == s.t {
            s.reached = true;
            return FALSE;
        }
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
        if pid != s.pid
            || !unsafe { IsWindowVisible(h) }.as_bool()
            || unsafe { IsIconic(h) }.as_bool()
            || geom::is_cloaked(h)
        {
            return TRUE;
        }
        let ex = unsafe { GetWindowLongW(h, GWL_EXSTYLE) } as u32;
        if ex & WS_EX_TRANSPARENT.0 != 0 {
            return TRUE;
        }
        let Some(r) = geom::frame_bounds(h) else { return TRUE };
        let c = geom::clip(r, s.frame);
        if r.w >= 8 && r.h >= 8 && c.w > 0 && c.h > 0 {
            s.found.push(h);
        }
        TRUE
    }
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(t, Some(&mut pid)) };
    let Some(frame) = geom::frame_bounds(t) else { return Vec::new() };
    let mut seek = Seek { t, pid, frame, found: Vec::new(), reached: false };
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut seek as *mut Seek as isize));
    }
    if seek.reached {
        seek.found
    } else {
        Vec::new()
    }
}

/// 題名に `part` を含む、見えているトップレベルの窓。
pub fn find_by_title(part: &str) -> Option<HWND> {
    struct Search<'a> {
        part: &'a str,
        found: Option<HWND>,
    }
    unsafe extern "system" fn each(h: HWND, l: LPARAM) -> BOOL {
        let s = &mut *(l.0 as *mut Search);
        let mut buf = [0u16; 512];
        let n = GetWindowTextW(h, &mut buf).max(0) as usize;
        if IsWindowVisible(h).as_bool() && String::from_utf16_lossy(&buf[..n]).contains(s.part) {
            s.found = Some(h);
            return FALSE;
        }
        TRUE
    }
    let mut s = Search { part, found: None };
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut s as *mut Search as isize));
    }
    s.found
}

/// 窓の題名（相手が固まっていても待たされない: 別のプロセスの窓にはメッセージを送らずに読む）。
pub fn title(h: HWND) -> String {
    let mut buf = [0u16; 512];
    let n = unsafe { GetWindowTextW(h, &mut buf) }.max(0) as usize;
    String::from_utf16_lossy(&buf[..n])
}

/// 窓のプロセスの実行ファイル名（例: msedge.exe）。分からなければ空。
pub fn process_name(h: HWND) -> String {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    let Ok(process) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }) else {
        return String::new();
    };
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    let ok = unsafe { QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len) };
    unsafe {
        let _ = CloseHandle(process);
    }
    if ok.is_err() {
        return String::new();
    }
    let path = String::from_utf16_lossy(&buf[..len as usize]);
    path.rsplit('\\').next().unwrap_or_default().to_string()
}

/// ログ用の短い説明（題名とクラス名）。
pub fn describe(h: HWND) -> String {
    let mut buf = [0u16; 256];
    let n = unsafe { GetWindowTextW(h, &mut buf) }.max(0) as usize;
    let title = String::from_utf16_lossy(&buf[..n]);
    format!("「{}」({})", title, class_name(h))
}

fn class_name(h: HWND) -> String {
    let mut buf = [0u16; 128];
    let n = unsafe { GetClassNameW(h, &mut buf) }.max(0) as usize;
    String::from_utf16_lossy(&buf[..n])
}

#[cfg(test)]
mod overlay_tests {
    use super::overlay_of;

    #[test]
    fn discord_and_steam_overlays_are_skipped_but_not_the_discord_app() {
        assert!(overlay_of("discordcanary.exe", true));
        assert!(overlay_of("discord.exe", true));
        assert!(!overlay_of("discord.exe", false), "Discord の本体の窓は選べる");
        assert!(overlay_of("gameoverlayui64.exe", false));
        assert!(!overlay_of("game.exe", true));
    }
}
