//! setup.exe と MSI の両方に埋め込む。ファイルを置く前、対話ユーザーの権限で実行する。
use std::{
    ffi::OsString,
    fs,
    os::windows::{ffi::OsStringExt, process::CommandExt},
    path::{Path, PathBuf},
    process::Command,
    ptr::{null, null_mut},
    time::{Duration, Instant},
};
use windows_sys::{
    core::w,
    Win32::{
        Foundation::*,
        System::{ApplicationInstallationAndServicing::*, Registry::*},
        UI::{Shell::*, WindowsAndMessaging::*},
    },
};
mod running;

type Result<T> = std::result::Result<T, &'static str>;
const BLOCKED: &str = "以前の kasane の登録を確認できません。インストール先と種類を確認してください。";
const FAILED: &str =
    "以前の kasane を削除できませんでした。Windows の「インストールされているアプリ」を確認してください。";
const BUSY: &str = "kasane の本体と操作パネルを終了してから、もう一度お試しください。";
const CANCEL: &str = "更新を取り消しました。";
const SETUP_KEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{6F0B7A52-3C1E-4D8B-9A47-2E5C0B1D8F63}_is1";
const UPGRADE: &str = "{3B8C5D21-7A4E-4F0C-B6D2-91E8A3C47F10}";

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}
fn string(s: &[u16]) -> Result<String> {
    String::from_utf16(s.split(|&c| c == 0).next().unwrap_or_default()).map_err(|_| BLOCKED)
}
fn folder(id: u32) -> Result<PathBuf> {
    let mut buf = [0; 260];
    if unsafe { SHGetFolderPathW(null_mut(), id as i32, null_mut(), 0, buf.as_mut_ptr()) } != 0 {
        return Err(BLOCKED);
    }
    Ok(PathBuf::from(string(&buf)?))
}
fn same(a: &Path, b: &Path) -> bool {
    a == b
        || a.components().count() == b.components().count()
            && a.components().zip(b.components()).all(|(x, y)| x.as_os_str().eq_ignore_ascii_case(y.as_os_str()))
}

fn registry(hive: HKEY, key: &str, field: &str) -> Result<Option<String>> {
    let mut buf = vec![0u16; 32768];
    let mut len = (buf.len() * 2) as u32;
    match unsafe {
        RegGetValueW(
            hive,
            wide(key).as_ptr(),
            wide(field).as_ptr(),
            RRF_RT_REG_SZ | RRF_SUBKEY_WOW6464KEY,
            null_mut(),
            buf.as_mut_ptr().cast(),
            &mut len,
        )
    } {
        ERROR_SUCCESS => Ok(Some(string(&buf)?)),
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => Ok(None),
        _ => Err(BLOCKED),
    }
}

#[derive(PartialEq)]
struct Setup {
    dir: PathBuf,
    version: String,
    uninstall: PathBuf,
}

fn setup() -> Result<Option<Setup>> {
    if registry(HKEY_LOCAL_MACHINE, SETUP_KEY, "UninstallString")?.is_some() {
        return Err(BLOCKED);
    }
    let read = |name| registry(HKEY_CURRENT_USER, SETUP_KEY, name);
    let Some(raw) = read("UninstallString")? else { return Ok(None) };
    let dir = PathBuf::from(read("InstallLocation")?.ok_or(BLOCKED)?);
    let uninstall = PathBuf::from(raw.trim_matches('"'));
    // 登録にあるコマンドをそのまま実行しない。Inno の削除プログラム本体だけを指定する。
    if read("DisplayName")?.as_deref() != Some("kasane")
        || !valid_uninstaller(&dir, &uninstall)
        || !uninstall.is_file()
        || !uninstall.with_extension("dat").is_file()
    {
        return Err(BLOCKED);
    }
    Ok(Some(Setup { dir, version: read("DisplayVersion")?.ok_or(BLOCKED)?, uninstall }))
}

fn valid_uninstaller(dir: &Path, exe: &Path) -> bool {
    use std::path::{Component, Prefix};
    let Some(Component::Prefix(prefix)) = dir.components().next() else { return false };
    matches!(prefix.kind(), Prefix::Disk(_))
        && dir.is_absolute()
        && !dir.components().any(|c| c == Component::ParentDir)
        && exe.parent().is_some_and(|p| same(p, dir))
        && exe
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.strip_prefix("unins"))
            .and_then(|n| n.strip_suffix(".exe"))
            .is_some_and(|n| n.len() == 3 && n.bytes().all(|b| b.is_ascii_digit()))
}

// MSI を削除するのは Inno 側だけ。別ユーザー・マシン全体の登録は触らない。
fn installed_msi() -> Result<Option<(String, String)>> {
    let mut code = [0; 39];
    let upgrade = wide(UPGRADE);
    unsafe {
        match MsiEnumRelatedProductsW(upgrade.as_ptr(), 0, 0, code.as_mut_ptr()) {
            ERROR_NO_MORE_ITEMS => return Ok(None),
            ERROR_SUCCESS => (),
            _ => return Err(BLOCKED),
        }
        if MsiEnumRelatedProductsW(upgrade.as_ptr(), 0, 1, [0; 39].as_mut_ptr()) != ERROR_NO_MORE_ITEMS {
            return Err(BLOCKED);
        }
        let mut version = [0; 64];
        let mut len = version.len() as u32;
        if MsiGetProductInfoExW(
            code.as_ptr(),
            null(),
            MSIINSTALLCONTEXT_USERUNMANAGED,
            w!("VersionString"),
            version.as_mut_ptr(),
            &mut len,
        ) != ERROR_SUCCESS
        {
            return Err(BLOCKED);
        }
        Ok(Some((string(&code)?, string(&version)?)))
    }
}

fn version(s: &str) -> Result<[u32; 3]> {
    let mut out = [0; 3];
    let mut parts = s.split('.');
    for part in &mut out {
        *part = parts.next().ok_or(BLOCKED)?.parse().map_err(|_| BLOCKED)?;
    }
    if parts.next().is_some() {
        return Err(BLOCKED);
    }
    Ok(out)
}

enum Installer {
    Inno(HWND),
    Msi(MSIHANDLE),
}
impl Installer {
    fn message(&self, text: &str, ask: bool) -> i32 {
        let flags = if ask { MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2 } else { MB_OK | MB_ICONERROR };
        let text = wide(text);
        unsafe {
            match *self {
                Self::Inno(hwnd) => MessageBoxW(hwnd, text.as_ptr(), w!("kasane"), flags),
                Self::Msi(h) => {
                    let record = MsiCreateRecord(0);
                    if record == 0 {
                        return -1;
                    }
                    MsiRecordSetStringW(record, 0, text.as_ptr());
                    let kind = if ask { INSTALLMESSAGE_USER } else { INSTALLMESSAGE_ERROR };
                    let answer = MsiProcessMessage(h, kind | flags as i32, record);
                    MsiCloseHandle(record);
                    answer
                }
            }
        }
    }
}

fn run(installer: &Installer, dest: &Path, target: &str, silent: bool) -> Result<()> {
    let inno = matches!(installer, Installer::Inno(_));
    let old = setup()?;
    let msi = if inno { installed_msi()? } else { None };
    if old.is_some() && msi.is_some() {
        return Err(BLOCKED);
    }
    let standard = folder(CSIDL_LOCAL_APPDATA)?.join(r"Programs\kasane");
    let original = old.as_ref().map(|s| &s.dir).unwrap_or(&standard);
    let switch = msi.is_some() || (!inno && old.is_some());
    // 全ユーザー向けの配布は個人の登録を置き換えない。
    if let Installer::Msi(h) = installer {
        if property(*h, "ALLUSERS")? == "1" {
            return if old.is_some() { Err(BLOCKED) } else { Ok(()) };
        }
    }
    if let Some(prev) = old.as_ref().map(|s| &s.version).or_else(|| msi.as_ref().map(|v| &v.1)) {
        if version(prev)? > version(target)? {
            return Err("新しい版の kasane が入っています。");
        }
    }
    if (inno && old.is_some() && !same(original, dest))
        || original.join("portable.txt").exists()
        || dest.join("portable.txt").exists()
    {
        return Err("以前のインストール先を指定してください。ポータブル版には上書きできません。");
    }
    let roots = [original.as_path(), dest];
    let processes = running::find(&roots)?;
    if !processes.is_empty() {
        if silent {
            return Err(BUSY);
        }
        let detail = if !switch {
            ""
        } else if inno {
            "\nMSI 版から setup.exe 版に切り替えます。"
        } else {
            "\nsetup.exe 版から MSI 版に切り替えます。"
        };
        let question = format!("起動中の kasane を終了して更新しますか？{detail}\n設定と翻訳メモリは引き継がれます。");
        if installer.message(&question, true) != IDYES {
            return Err(CANCEL);
        }
        running::close(&processes)?;
        if !running::find(&roots)?.is_empty() {
            return Err(BUSY);
        }
    }
    if !switch {
        return Ok(());
    }
    // 確認中に別のインストーラーが起動した場合は、変更された登録に触れない。
    let status = if let Some((code, _)) = &msi {
        if installed_msi()? != msi {
            return Err(BLOCKED);
        }
        Command::new(folder(CSIDL_SYSTEM)?.join("msiexec.exe"))
            .args(["/x", code, "/qn", "/norestart"])
            .creation_flags(0x08000000)
            .status()
    } else {
        let previous = old.ok_or(BLOCKED)?;
        if setup()?.as_ref() != Some(&previous) {
            return Err(BLOCKED);
        }
        Command::new(previous.uninstall).args(["/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART"]).status()
    };
    if !status.map_err(|_| FAILED)?.success() {
        return Err(FAILED);
    }
    let remains = if inno { installed_msi()?.is_some() } else { setup()?.is_some() };
    if remains {
        return Err(FAILED);
    }
    Ok(())
}

fn property(h: MSIHANDLE, key: &str) -> Result<String> {
    let mut buf = vec![0; 32768];
    let mut size = buf.len() as u32;
    if unsafe { MsiGetPropertyW(h, wide(key).as_ptr(), buf.as_mut_ptr(), &mut size) } != ERROR_SUCCESS {
        return Err(BLOCKED);
    }
    string(&buf)
}

#[no_mangle]
pub extern "system" fn KasaneMsi(h: MSIHANDLE) -> u32 {
    let installer = Installer::Msi(h);
    let attempt = || {
        let dest = folder(CSIDL_LOCAL_APPDATA)?.join(r"Programs\kasane");
        let silent = property(h, "UILevel")?.parse::<u32>().unwrap_or(2) <= 2;
        run(&installer, &dest, &property(h, "ProductVersion")?, silent)
    };
    match std::panic::catch_unwind(attempt).unwrap_or(Err(BLOCKED)) {
        Ok(()) => ERROR_SUCCESS,
        Err(CANCEL) => ERROR_INSTALL_USEREXIT,
        Err(msg) => {
            installer.message(msg, false);
            ERROR_INSTALL_FAILURE
        }
    }
}

/// # Safety
/// Inno からの引数は呼び出しの間有効な NUL 終端 UTF-16 文字列。
#[no_mangle]
pub unsafe extern "system" fn KasaneSetup(hwnd: HWND, path: *const u16, target: *const u16, silent: i32) -> i32 {
    unsafe fn input(p: *const u16) -> Result<String> {
        if p.is_null() {
            return Err(BLOCKED);
        }
        let n = (0..32768).find(|&n| *p.add(n) == 0).ok_or(BLOCKED)?;
        string(std::slice::from_raw_parts(p, n))
    }
    let installer = Installer::Inno(hwnd);
    let attempt = || run(&installer, Path::new(&input(path)?), &input(target)?, silent != 0);
    match std::panic::catch_unwind(attempt).unwrap_or(Err(BLOCKED)) {
        Ok(()) => 0,
        Err(CANCEL) => 1,
        Err(BUSY) => 2,
        Err(FAILED) => 3,
        Err(BLOCKED) => 4,
        Err(msg) => {
            if silent == 0 {
                installer.message(msg, false);
            }
            5
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn versions_are_numeric() {
        assert!(version("0.2.10").unwrap() > version("0.2.9").unwrap());
        for s in ["", "0.2", "0.2.4.1", "0.2.a"] {
            assert!(version(s).is_err());
        }
    }

    #[test]
    fn uninstall_only_the_registered_inno_copy() {
        let dir = Path::new(r"C:\Apps\kasane\");
        assert!(valid_uninstaller(dir, Path::new(r"c:\apps\kasane\unins001.exe")));
        for name in [
            r"C:\Apps\kasane-test\unins000.exe",
            r"C:\Apps\kasane\unins000.exe /arg",
            r"C:\Apps\kasane\other.exe",
            r"unins000.exe",
            r"C:\Apps\kasane\uninsXYZ.exe",
        ] {
            assert!(!valid_uninstaller(dir, Path::new(name)));
        }
    }

    #[test]
    fn quit_requires_matching_path_and_pid() {
        let exe = Path::new(r"C:\Programs\kasane\kasane.exe");
        let mut s = serde_json::json!({"running":true,"pid":42,"exe":exe});
        assert!(running::matches_status(&s, 42, exe));
        assert!(!running::matches_status(&s, 43, exe));
        assert!(!running::matches_status(&s, 42, Path::new(r"C:\portable\kasane.exe")));
        s["running"] = false.into();
        assert!(!running::matches_status(&s, 42, exe));
    }
}
