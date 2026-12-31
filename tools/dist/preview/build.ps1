# 公開する版を組み立てる（Windows、PowerShell 7）。.github/workflows/release-preview.yml が呼ぶ。手元でも同じ物が作れる。
#   pwsh tools/dist/preview/build.ps1 -Tag preview-2026-12-26
# 要る物: Rust（MSVC）と Visual Studio の C++ の道具、.NET 10 SDK、Python 3、GitHub CLI、Inno Setup 7（ISCC.exe）
# できる物（target\preview\）:
#   kasane-<タグ>-portable.zip、kasane-<タグ>-setup.exe、SHA256SUMS.txt。-Wix を渡したときは kasane-<タグ>.msi も
#   old\ …… 上書きの更新を試すための、小さなインストーラー（配らない。test-install.ps1 が使う）
# -Wix は MSI を作る WiX の版。7.0.1 には規約（https://docs.firegiant.com/wix/osmf/）があり、同意した人が -WixEula wix7 も渡す
[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidatePattern('\Apreview-[0-9A-Za-z.-]+\z')][string]$Tag,
    [ValidateSet('', '5.0.2', '7.0.1')][string]$Wix = '',
    [ValidateSet('', 'wix7')][string]$WixEula = ''
)
$ErrorActionPreference = 'Stop'
# 取ってくるだけでも規約に従うことになるので、ダウンロードの前に止める
if ($Wix -like '7.*' -and -not $WixEula) { throw 'WiX 7 は、規約に同意した人が -WixEula wix7 を渡したときだけ使います' }
$PSNativeCommandUseErrorActionPreference = $true
$root = (Resolve-Path "$PSScriptRoot/../../..").Path
$dist = Join-Path $root 'tools\dist'
$out = Join-Path $root 'target\preview'
if (Test-Path $out) { throw "先に $out を片付けてください" }
New-Item -ItemType Directory $out | Out-Null
Set-Location $root
function Step([string]$text) { Write-Host "== $text" -ForegroundColor Cyan }

$version = (Select-String -Path Cargo.toml -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1).Matches[0].Groups[1].Value
$commit = git rev-parse --short HEAD
if ((Get-Content "$PSScriptRoot/README.txt" -TotalCount 1) -notlike "kasane $version*") { throw "README.txt の 1 行目が、Cargo.toml の版（$version）と違います" }
Write-Host "kasane $version（$commit、$Tag）"

Step '本体'
# C の実行環境を組み込む（まっさらな Windows に VCRUNTIME140.dll は無い）。パスにユーザー名が残らないように置き換える
$cargoHome = $env:CARGO_HOME ?? "$HOME\.cargo"
$rustupHome = $env:RUSTUP_HOME ?? "$HOME\.rustup"
$env:CARGO_ENCODED_RUSTFLAGS = @('-Ctarget-feature=+crt-static', "--remap-path-prefix=$cargoHome=cargo", "--remap-path-prefix=$rustupHome=rustup", "--remap-path-prefix=$root=kasane") -join [char]0x1f
$previousCommit = $env:KASANE_DIST_COMMIT
try {
    $env:KASANE_DIST_COMMIT = $commit
    cargo build --locked --release --bin kasane --target-dir "$out\cargo"
    cargo test --locked --release --manifest-path "$dist\update\Cargo.toml" --target-dir "$out\cargo"
    cargo build --locked --release --manifest-path "$dist\update\Cargo.toml" --target-dir "$out\cargo"
    $updateDll = "$out\cargo\release\kasane_update.dll"
} finally {
    $env:KASANE_DIST_COMMIT = $previousCommit
}

Step '操作パネル（.NET と Windows App SDK を同梱）'
dotnet publish panel-winui -c Release -r win-x64 --self-contained -p:Platform=x64 -p:DebugType=none -p:DebugSymbols=false -o "$out\panel"

Step 'モデルと ONNX Runtime'
$manifest = Get-Content "$PSScriptRoot/models.json" -Raw | ConvertFrom-Json
$src = Join-Path $out 'src'
New-Item -ItemType Directory $src | Out-Null
foreach ($a in $manifest.assets) {
    $file = Join-Path $out $a.name
    if ($a.url) { Invoke-WebRequest $a.url -OutFile $file } else { gh release download ($a.release ?? $manifest.release) -p $a.name -D $out }
    if ((Get-FileHash $file).Hash -ne $a.sha256) { throw "SHA-256 が目録と違います: $($a.name)" }
    & "$env:WINDIR\System32\tar.exe" -x -f $file -C $src
}

Step '中身をそろえて、zip を作る'
$zip = "kasane-$Tag-portable.zip"
python -X utf8 "$PSScriptRoot/pack.py" $out "$out\cargo\release\kasane.exe" "$out\panel" $src $zip
$stage = Join-Path $out 'stage\kasane'

Step '読み込む DLL（まっさらな Windows に無い物を読んでいないか）'
$dumpbin = Get-ChildItem "$env:ProgramFiles\Microsoft Visual Studio\*\*\VC\Tools\MSVC\*\bin\Hostx64\x64\dumpbin.exe",
    "${env:ProgramFiles(x86)}\Microsoft Visual Studio\*\*\VC\Tools\MSVC\*\bin\Hostx64\x64\dumpbin.exe" -ErrorAction SilentlyContinue | Select-Object -Last 1
if (-not $dumpbin) { throw 'dumpbin.exe がありません（Visual Studio の「C++ によるデスクトップ開発」に入っています）' }
# 再頒布の物は、入っている PC と入っていない PC がある
$redist = '^(vcruntime140.*|msvcp140.*|concrt140|vccorlib140|ucrtbased|msvcr\d+|msvcp\d+|mfc\d+.*|vcomp140.*)\.dll$'
$binaries = Get-ChildItem $stage -Recurse -Include *.exe, *.dll
$missing = foreach ($f in $binaries) {
    foreach ($d in (& $dumpbin.FullName -nologo -dependents $f.FullName | Where-Object { $_ -match '^\s+\S+\.dll\s*$' })) {
        $d = $d.Trim()
        if ($d -match '^(api|ext)-ms-win-' -or (Test-Path (Join-Path $f.DirectoryName $d))) { continue }
        if ($d -match $redist -or -not (Test-Path "$env:WINDIR\System32\$d")) { "$($f.Name) → $d" }
    }
}
if ($missing) { throw "まっさらな Windows に無い DLL を読んでいます:`n$($missing | Sort-Object -Unique | Out-String)" }
Write-Host "$($binaries.Count) 個の exe・DLL: 問題なし"

# 更新の試しに使う小さな中身。新しい版に無いファイルを 1 つ入れ、古い番号と、同じ番号（番号を変えずに出し直したとき）の 2 つを作る
$old = Join-Path $out 'old'
$oldStage = Join-Path $old 'stage'
$oldVersions = '0.0.1', $version
New-Item -ItemType Directory "$oldStage\panel" | Out-Null
Copy-Item "$stage\kasane.exe" $oldStage
Copy-Item "$stage\panel\kasane-panel.exe" "$oldStage\panel"
Set-Content "$oldStage\panel\old-only.txt" 'old'

Step 'setup.exe'
$iscc = (Get-Command ISCC.exe).Source
function Setup([string]$v, [string]$from, [string]$to, [string]$name) {
    & $iscc /Q "/DAppVersion=$v" "/DCommit=$commit" "/DStageDir=$from" "/DUpdateDll=$updateDll" "/DOutputDir=$to" "/DOutputName=$name" "$dist\kasane.iss"
}
Setup $version $stage $out "kasane-$Tag-setup"
$oldVersions | ForEach-Object { Setup $_ $oldStage $old "setup-$_" }
$made = @($zip, "kasane-$Tag-setup.exe")

if ($Wix) {
    Step "MSI（WiX $Wix）"
    dotnet tool install wix --version $Wix --tool-path "$out\wix"
    $eula = if ($WixEula) { '-acceptEula', $WixEula } else { @() }
    function Msi([string]$v, [string]$from, [string]$to) {
        & "$out\wix\wix.exe" build @eula "$dist\kasane.wxs" -arch x64 -d "StageDir=$from" -d "UpdateDll=$updateDll" -d "Version=$v" -pdbtype none -o $to
    }
    Msi $version $stage "$out\kasane-$Tag.msi"
    $oldVersions | ForEach-Object { Msi $_ $oldStage "$old\kasane-$_.msi" }
    $made += "kasane-$Tag.msi"
}

$sums = $made | ForEach-Object { "{0}  {1}`n" -f (Get-FileHash "$out\$_").Hash.ToLower(), $_ }
Set-Content "$out\SHA256SUMS.txt" ($sums -join '') -NoNewline
Step "できた物: $out"
Get-Content "$out\SHA256SUMS.txt"
