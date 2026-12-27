//! ビルド時の一時フォルダーではなく、いまの exe の置き場所からパネルを探す。

use std::path::{Path, PathBuf};

pub fn app_roots(executable: Option<&Path>) -> Vec<PathBuf> {
    if crate::DIST_COMMIT.is_some() {
        return executable.and_then(Path::parent).map(Path::to_path_buf).into_iter().collect();
    }
    roots(executable, Path::new(env!("CARGO_MANIFEST_DIR")))
}

fn roots(executable: Option<&Path>, build_root: &Path) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> =
        executable.and_then(Path::parent).into_iter().flat_map(Path::ancestors).map(Path::to_path_buf).collect();
    if !roots.iter().any(|root| root == build_root) {
        roots.push(build_root.to_path_buf());
    }
    roots
}

pub fn winui(roots: &[PathBuf]) -> Option<PathBuf> {
    // 配った形: exe の隣の panel\kasane-panel.exe
    if let Some(p) = roots.first().map(|r| r.join("panel").join("kasane-panel.exe")).filter(|p| p.is_file()) {
        return Some(p);
    }
    roots
        .iter()
        .flat_map(|root| {
            ["Release", "Debug"].map(|kind| {
                root.join(format!("panel-winui/bin/x64/{kind}/net10.0-windows10.0.19041.0/win-x64/kasane-panel.exe"))
            })
        })
        .find(|path| path.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moved_executable_uses_its_current_repository_before_build_repository() {
        let temp = std::env::temp_dir().join(format!("kasane-panel-path-{}", std::process::id()));
        let current = temp.join("current");
        let original = temp.join("original");
        let output = "panel-winui/bin/x64/Release/net10.0-windows10.0.19041.0/win-x64/kasane-panel.exe";
        for root in [&current, &original] {
            let panel = root.join(output);
            std::fs::create_dir_all(panel.parent().unwrap()).unwrap();
            std::fs::write(panel, b"test").unwrap();
        }

        let executable = current.join("target/release/kasane.exe");
        assert_eq!(winui(&roots(Some(&executable), &original)), Some(current.join(output)));
        assert_eq!(winui(&roots(None, &original)), Some(original.join(output)));

        std::fs::remove_dir_all(temp).unwrap();
    }
}
