//! Windows の見た目の設定（いまはアプリのダーク・ライトだけ。待ちの薄い矩形の色 `pending_tone = system` などで使う）。

use std::ffi::c_void;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows::core::w;
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};

/// 読み直す間。Windows のモードを切り替えたら、遅くともこれだけ後に出す矩形から変わる
const RECHECK: Duration = Duration::from_secs(2);

static CACHE: Mutex<Option<(Instant, bool)>> = Mutex::new(None);

/// Windows のアプリのモードがダークか（設定 → 個人用設定 → 色 →「既定のアプリ モード」。
/// HKCU の Themes\Personalize\AppsUseLightTheme が 0 ならダーク）。読めなければライト（Windows の既定）。
/// 読むのは `RECHECK` に 1 回だけ（それまでは覚えた答えを返す）。
pub fn apps_dark_mode() -> bool {
    let now = Instant::now();
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, dark)) = *cache {
        if now.saturating_duration_since(at) < RECHECK {
            return dark;
        }
    }
    let dark = apps_use_light_theme().is_some_and(|light| light == 0);
    *cache = Some((now, dark));
    dark
}

fn apps_use_light_theme() -> Option<u32> {
    let mut value = 0u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    let failed = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut value as *mut u32 as *mut c_void),
            Some(&mut size),
        )
        .is_err()
    };
    (!failed).then_some(value)
}
