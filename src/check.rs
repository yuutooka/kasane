//! `kasane check`: この PC で kasane が動く用意ができているかを出す（配った PC で流して、出た文を貼って返してもらう用）。
//! 鍵の中身は出さない（あるか無いかだけ）。直す物は「[--]」の行に、どうすればよいかを添える。

use crate::{k2, keys, local, marian, ocr, panel, panel_path};

fn line(ok: bool, name: &str, detail: impl AsRef<str>) {
    println!("{} {name}: {}", if ok { "[ok]" } else { "[--]" }, detail.as_ref());
}

pub fn run() -> i32 {
    let exe = std::env::current_exe().ok();
    println!(
        "kasane {}（{}）",
        env!("CARGO_PKG_VERSION"),
        exe.as_deref().map_or("?".into(), |p| p.display().to_string())
    );
    let portable = panel::portable_data().is_some_and(|d| d == panel::dir());
    println!("データの置き場所: {}{}", panel::dir().display(), if portable { "（ポータブル）" } else { "" });
    if let Ok(out) = std::process::Command::new("cmd").args(["/c", "ver"]).output() {
        println!("Windows: {}", String::from_utf8_lossy(&out.stdout).trim());
    }

    match ocr::Ocr::new() {
        Ok(o) => line(true, "英語の OCR", o.language),
        Err(e) => line(
            false,
            "英語の OCR",
            format!(
                "{}。設定 > 時刻と言語 > 言語と地域 で英語（米国）を追加するか、管理者の PowerShell で \
                 Add-WindowsCapability -Online -Name Language.OCR~~~en-US~0.0.1.0",
                e.message()
            ),
        ),
    }

    let dll = marian::ort_dll();
    line(dll.exists(), "ONNX Runtime", dll.display().to_string());
    let models = k2::model_paths();
    let names: Vec<String> =
        models.iter().map(|p| p.file_name().unwrap_or_default().to_string_lossy().to_string()).collect();
    line(
        !models.is_empty(),
        "K2・R1・W1 のモデル",
        if names.is_empty() { "見つかりません".into() } else { names.join("・") },
    );
    match k2::npu::vitisai_ep() {
        Ok((path, version)) => line(true, "NPU（AMD の VitisAI EP）", format!("{version}（{}）", path.display())),
        Err(e) => {
            line(false, "NPU（AMD の VitisAI EP）", format!("{e}。NPU が無い PC では K2 を使わず、OCR だけで動きます"))
        }
    }
    // 同じ機器が画面の数だけ並ぶことがある（仮想の画面）: 名前と大きさが同じ物はまとめる
    let mut seen: Vec<(String, u64, bool)> = Vec::new();
    for g in gpus() {
        if !seen.contains(&g) {
            seen.push(g);
        }
    }
    // ソフトウェアの描き手（Microsoft Basic Render Driver）はどの PC にもあるので、本物の GPU が無いときだけ出す
    let hardware = seen.iter().any(|(_, _, software)| !software);
    for (name, vram, software) in seen.into_iter().filter(|(_, _, software)| !hardware || !software) {
        line(
            !software,
            "GPU",
            format!("{name}（専用メモリ {} MB{}）", vram / (1 << 20), if software { "、ソフトウェア" } else { "" }),
        );
    }

    let engine = panel::engine().unwrap_or_else(|| "（未設定: 初めての起動で決める）".into());
    println!("翻訳エンジン: {engine}");
    // あれば読んだ所も添える（資格情報マネージャーが環境変数より先: keys.rs）
    for (label, names) in [
        ("DeepL の鍵（DEEPL_API_KEY）", &["DEEPL_API_KEY"][..]),
        (
            "Azure の鍵と地域（AZURE_TRANSLATOR_KEY・AZURE_TRANSLATOR_REGION）",
            &["AZURE_TRANSLATOR_KEY", "AZURE_TRANSLATOR_REGION"][..],
        ),
        ("sarashina の鍵（SARASHINA_API_KEY）", &["SARASHINA_API_KEY"][..]),
    ] {
        let found: Vec<_> = names.iter().map(|n| keys::source(n)).collect();
        let ok = found.iter().all(Option::is_some);
        let mut places: Vec<&str> = found.iter().flatten().map(|s| s.label()).collect();
        places.dedup();
        let detail = if ok { format!("あり（{}）", places.join("・")) } else { "なし".into() };
        line(ok, label, detail);
    }
    line(
        local::light_ready(),
        "鍵なしで訳せる local-light のモデル",
        if local::light_ready() { "あり" } else { "なし" },
    );
    // 同梱しない物: 無くても困らないので、[--] ではなく、ただ書く
    let more: Vec<&str> = ["local", "local-npu", "local-quality"].into_iter().filter(|e| local::ready(e)).collect();
    println!(
        "あとから足したローカルのエンジン: {}",
        if more.is_empty() { "なし（操作パネルの「翻訳エンジン」からダウンロードできます）".into() } else { more.join("・") }
    );

    let roots = panel_path::app_roots(exe.as_deref());
    match panel_path::winui(&roots) {
        Some(p) => line(true, "操作パネル", p.display().to_string()),
        None => line(false, "操作パネル", "見つかりません"),
    }
    0
}

/// DXGI の機器（名前・専用メモリ・ソフトウェアか）。
fn gpus() -> Vec<(String, u64, bool)> {
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE};
    let mut out = Vec::new();
    unsafe {
        let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else { return out };
        let mut i = 0;
        while let Ok(adapter) = factory.EnumAdapters1(i) {
            if let Ok(d) = adapter.GetDesc1() {
                let name = String::from_utf16_lossy(&d.Description).trim_end_matches('\0').to_string();
                let software = d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0;
                out.push((name, d.DedicatedVideoMemory as u64, software));
            }
            i += 1;
        }
    }
    out
}
