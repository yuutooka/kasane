//! 訳す対象の窓を選ぶ。M0 では「カーソルの下の窓」をホットキーで選ぶ。

use windows::core::{BOOL, PWSTR};
use windows::Win32::Foundation::{CloseHandle, FALSE, HWND, LPARAM, POINT, TRUE};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetAncestor, GetClassNameW, GetCursorPos, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible,
    WindowFromPoint, GA_ROOT,
};

use crate::geom;

/// カーソルの下にあるトップレベルの窓。オーバーレイはクリック透過なので選ばれない。
pub fn window_under_cursor() -> Option<HWND> {
    let mut p = POINT::default();
    unsafe {
        GetCursorPos(&mut p).ok()?;
        let h = WindowFromPoint(p);
        if h.is_invalid() {
            return None;
        }
        let root = GetAncestor(h, GA_ROOT);
        (!root.is_invalid()).then_some(root)
    }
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
