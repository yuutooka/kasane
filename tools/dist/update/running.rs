use super::*;
use std::{
    mem::{size_of, zeroed},
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    thread,
};
use windows_sys::Win32::System::{Diagnostics::ToolHelp::*, Threading::*};

pub struct Process {
    pid: u32,
    handle: OwnedHandle,
    core: bool,
    path: PathBuf,
}

pub fn find(roots: &[&Path]) -> Result<Vec<Process>> {
    let mut found = Vec::new();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return Err(BUSY);
        }
        let snap = OwnedHandle::from_raw_handle(snap);
        let mut p: PROCESSENTRY32W = zeroed();
        p.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let mut ok = Process32FirstW(snap.as_raw_handle(), &mut p);
        while ok != 0 {
            let name = String::from_utf16_lossy(p.szExeFile.split(|&u| u == 0).next().unwrap_or_default());
            let core = name.eq_ignore_ascii_case("kasane.exe");
            if core || name.eq_ignore_ascii_case("kasane-panel.exe") {
                let pid = p.th32ProcessID;
                let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE, 0, pid);
                if h.is_null() {
                    if GetLastError() != ERROR_INVALID_PARAMETER {
                        return Err(BUSY);
                    }
                } else {
                    let handle = OwnedHandle::from_raw_handle(h);
                    let mut buf = vec![0; 32768];
                    let mut n = buf.len() as u32;
                    if QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut n) == 0 {
                        return Err(BUSY);
                    }
                    let path = PathBuf::from(OsString::from_wide(&buf[..n as usize]));
                    let relative = if core { "kasane.exe" } else { r"panel\kasane-panel.exe" };
                    if roots.iter().any(|root| same(&path, &root.join(relative))) {
                        found.push(Process { pid, handle, core, path });
                    }
                }
            }
            ok = Process32NextW(snap.as_raw_handle(), &mut p);
        }
        if GetLastError() != ERROR_NO_MORE_FILES {
            return Err(BUSY);
        }
    }
    Ok(found)
}

impl Process {
    fn alive(&self) -> bool {
        unsafe { WaitForSingleObject(self.handle.as_raw_handle(), 0) != WAIT_OBJECT_0 }
    }
}

unsafe extern "system" fn close_window(hwnd: HWND, process: isize) -> i32 {
    let app = &*(process as *const Process);
    let mut pid = 0;
    GetWindowThreadProcessId(hwnd, &mut pid);
    if pid == app.pid && app.alive() && IsWindowVisible(hwnd) != 0 && GetWindow(hwnd, GW_OWNER).is_null() {
        PostMessageW(hwnd, WM_CLOSE, 0, 0);
    }
    1
}

fn owns_status(data: &Path, process: &Process) -> bool {
    let Ok(bytes) = fs::read(data.join("status.json")) else { return false };
    let Ok(s) = serde_json::from_slice::<serde_json::Value>(&bytes) else { return false };
    matches_status(&s, process.pid, &process.path)
}

pub(super) fn matches_status(s: &serde_json::Value, pid: u32, exe: &Path) -> bool {
    s["running"] == true && s["pid"] == pid && s["exe"].as_str().is_some_and(|p| same(Path::new(p), exe))
}

pub fn close(processes: &[Process]) -> Result<()> {
    let start = Instant::now();
    let data = folder(CSIDL_PROFILE)?.join(".kasane");
    let mut cores = processes.iter().filter(|p| p.core && p.alive());
    if let Some(core) = cores.next() {
        // パネルの「停止」と同じ経路。別の版のデータや起動直後の古い記録には送らない。
        if cores.next().is_some() || !owns_status(&data, core) {
            return Err(BUSY);
        }
        let id = std::time::UNIX_EPOCH.elapsed().map_err(|_| BUSY)?.as_millis();
        let tmp = data.join(format!("update-{}-{id}.tmp", std::process::id()));
        let send = || -> std::io::Result<()> {
            use std::io::Write;
            let mut f = fs::File::create_new(&tmp)?;
            writeln!(f, r#"{{"id":{id},"cmd":"quit"}}"#)?;
            drop(f);
            fs::rename(&tmp, data.join("command.json"))
        };
        if core.alive() && (!owns_status(&data, core) || send().is_err()) {
            return Err(BUSY);
        }
    }
    for p in processes.iter().filter(|p| !p.core && p.alive()) {
        unsafe {
            EnumWindows(Some(close_window), p as *const _ as isize);
        }
    }
    while processes.iter().any(Process::alive) {
        if start.elapsed() > Duration::from_secs(15) {
            return Err(BUSY);
        }
        thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}
