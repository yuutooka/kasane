# 配布パッケージをビルドする（Windows、PowerShell 7）。.github/workflows/release-preview.yml から呼び出す。ローカルでも実行できる。
#   pwsh tools/dist/preview/build.ps1 -Tag preview-2026-12-26
# 必要な環境: Rust（MSVC）、Visual Studio の C++ ビルドツール、.NET 10 SDK、Python 3、GitHub CLI、Inno Setup 7（ISCC.exe）
# 出力（target\preview\）:
#   kasane-<タグ>-portable.zip、kasane-<タグ>-setup.exe、SHA256SUMS.txt。-Wix を渡したときは kasane-<タグ>.msi も
#   old\ …… 更新テスト用の最小構成のインストーラー（配布しない。test-install.ps1 が使う）
# -Wix は MSI を作る WiX の版。7.0.1 には規約（https://docs.firegiant.com/wix/osmf/）があり、同意した人が -WixEula wix7 も渡す
[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidatePattern('\Apreview-[0-9A-Za-z.-]+\z')][string]$Tag,
    [ValidateSet('', '5.0.2', '7.0.1')][string]$Wix = '',
    [ValidateSet('', 'wix7')][string]$WixEula = ''
)
$ErrorActionPreference = 'Stop'
# ダウンロードした時点で規約が適用されるため、取得前に中断する
if ($Wix -like '7.*' -and -not $WixEula) { throw 'WiX 7 は、規約に同意した人が -WixEula wix7 を渡したときだけ使います' }
$PSNativeCommandUseErrorActionPreference = $true
$root = (Resolve-Path "$PSScriptRoot/../../..").Path
$dist = Join-Path $root 'tools\dist'
$out = Join-Path $root 'target\preview'
if (Test-Path $out) { throw "出力先が既に存在します。削除してから実行してください: $out" }
New-Item -ItemType Directory $out | Out-Null
Set-Location $root
function Step([string]$text) { Write-Host "== $text" -ForegroundColor Cyan }

$version = (Select-String -Path Cargo.toml -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1).Matches[0].Groups[1].Value
$commit = git rev-parse --short HEAD
if ((Get-Content "$PSScriptRoot/README.txt" -TotalCount 1) -notlike "kasane $version*") { throw "README.txt の 1 行目のバージョンが、Cargo.toml（$version）と一致しません" }
Write-Host "kasane $version（$commit、$Tag）"

Step '本体のビルド'
# C ランタイムを静的リンクする（VCRUNTIME140.dll は Windows に標準では含まれない）。ビルドパスはユーザー名が残らないように置き換える
$cargoHome = $env:CARGO_HOME ?? "$HOME\.cargo"
$rustupHome = $env:RUSTUP_HOME ?? "$HOME\.rustup"
$env:CARGO_ENCODED_RUSTFLAGS = @('-Ctarget-feature=+crt-static', "--remap-path-prefix=$cargoHome=cargo", "--remap-path-prefix=$rustupHome=rustup", "--remap-path-prefix=$root=kasane") -join [char]0x1f
$previousCommit = $env:KASANE_DIST_COMMIT
try {
    $env:KASANE_DIST_COMMIT = $commit
    cargo build --locked --release --bin kasane --target-dir "$out\cargo"
} finally {
    $env:KASANE_DIST_COMMIT = $previousCommit
}

Step '操作パネルのビルド（.NET と Windows App SDK を同梱）'
dotnet publish panel-winui -c Release -r win-x64 --self-contained -p:Platform=x64 -p:DebugType=none -p:DebugSymbols=false -o "$out\panel"

Step 'モデルと ONNX Runtime の取得'
$manifest = Get-Content "$PSScriptRoot/models.json" -Raw | ConvertFrom-Json
$src = Join-Path $out 'src'
New-Item -ItemType Directory $src | Out-Null
foreach ($a in $manifest.assets) {
    $file = Join-Path $out $a.name
    if ($a.url) { Invoke-WebRequest $a.url -OutFile $file } else { gh release download ($a.release ?? $manifest.release) -p $a.name -D $out }
    if ((Get-FileHash $file).Hash -ne $a.sha256) { throw "SHA-256 が models.json と一致しません: $($a.name)" }
    & "$env:WINDIR\System32\tar.exe" -x -f $file -C $src
}

Step 'ポータブル版（zip）の作成'
$zip = "kasane-$Tag-portable.zip"
python -X utf8 "$PSScriptRoot/pack.py" $out "$out\cargo\release\kasane.exe" "$out\panel" $src $zip
$stage = Join-Path $out 'stage\kasane'

Step '依存 DLL の検査'
$dumpbin = Get-ChildItem "$env:ProgramFiles\Microsoft Visual Studio\*\*\VC\Tools\MSVC\*\bin\Hostx64\x64\dumpbin.exe",
    "${env:ProgramFiles(x86)}\Microsoft Visual Studio\*\*\VC\Tools\MSVC\*\bin\Hostx64\x64\dumpbin.exe" -ErrorAction SilentlyContinue | Select-Object -Last 1
if (-not $dumpbin) { throw 'dumpbin.exe が見つかりません（Visual Studio の「C++ によるデスクトップ開発」が必要です）' }
# 再頒布可能パッケージの DLL は、環境によって有無が異なる
$redist = '^(vcruntime140.*|msvcp140.*|concrt140|vccorlib140|ucrtbased|msvcr\d+|msvcp\d+|mfc\d+.*|vcomp140.*)\.dll$'
$binaries = Get-ChildItem $stage -Recurse -Include *.exe, *.dll
$missing = foreach ($f in $binaries) {
    foreach ($d in (& $dumpbin.FullName -nologo -dependents $f.FullName | Where-Object { $_ -match '^\s+\S+\.dll\s*$' })) {
        $d = $d.Trim()
        if ($d -match '^(api|ext)-ms-win-' -or (Test-Path (Join-Path $f.DirectoryName $d))) { continue }
        if ($d -match $redist -or -not (Test-Path "$env:WINDIR\System32\$d")) { "$($f.Name) → $d" }
    }
}
if ($missing) { throw "Windows に標準で含まれない DLL に依存しています:`n$($missing | Sort-Object -Unique | Out-String)" }
Write-Host "$($binaries.Count) 個の exe・DLL: 不足なし"

# 更新テスト用の最小構成。現行版に無いファイルを 1 つ含め、旧バージョンと、同一バージョン（番号を変えずに再公開した場合）の 2 種類を作る
$old = Join-Path $out 'old'
$oldStage = Join-Path $old 'stage'
$oldVersions = '0.0.1', $version
New-Item -ItemType Directory "$oldStage\panel" | Out-Null
Copy-Item "$stage\kasane.exe" $oldStage
Copy-Item "$stage\panel\kasane-panel.exe" "$oldStage\panel"
Set-Content "$oldStage\panel\old-only.txt" 'old'

Step 'setup.exe の作成'
$iscc = (Get-Command ISCC.exe).Source
function Setup([string]$v, [string]$from, [string]$to, [string]$name) {
    & $iscc /Q "/DAppVersion=$v" "/DCommit=$commit" "/DStageDir=$from" "/DOutputDir=$to" "/DOutputName=$name" "$dist\kasane.iss"
}
Setup $version $stage $out "kasane-$Tag-setup"
$oldVersions | ForEach-Object { Setup $_ $oldStage $old "setup-$_" }
$made = @($zip, "kasane-$Tag-setup.exe")

if ($Wix) {
    Step "MSI の作成（WiX $Wix）"
    dotnet tool install wix --version $Wix --tool-path "$out\wix"
    $eula = if ($WixEula) { '-acceptEula', $WixEula } else { @() }
    function Msi([string]$v, [string]$from, [string]$to) {
        & "$out\wix\wix.exe" build @eula "$dist\kasane.wxs" -arch x64 -d "StageDir=$from" -d "Version=$v" -pdbtype none -o $to
    }
    Msi $version $stage "$out\kasane-$Tag.msi"
    $oldVersions | ForEach-Object { Msi $_ $oldStage "$old\kasane-$_.msi" }
    $made += "kasane-$Tag.msi"
}

$sums = $made | ForEach-Object { "{0}  {1}`n" -f (Get-FileHash "$out\$_").Hash.ToLower(), $_ }
Set-Content "$out\SHA256SUMS.txt" ($sums -join '') -NoNewline
Step "出力: $out"
Get-Content "$out\SHA256SUMS.txt"
