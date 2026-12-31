# build.ps1 の成果物をインストールし、起動・更新・アンインストールと、別形式がある場合の中止を検証する。
# 実行環境を変更するため、GitHub Actions の使い捨ての Windows でのみ実行できる。
#   pwsh tools/dist/preview/test-install.ps1 -Tag preview-2026-12-26
[CmdletBinding()]
param([Parameter(Mandatory)][string]$Tag)
$ErrorActionPreference = 'Stop'
if (-not $env:GITHUB_ACTIONS) { throw 'この PC の kasane を変更するため、GitHub Actions 以外では実行できません' }
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$out = (Resolve-Path "$PSScriptRoot/../../../target/preview").Path
$version = (Select-String -Path "$PSScriptRoot/../../../Cargo.toml" -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1).Matches[0].Groups[1].Value
$app = "$env:LOCALAPPDATA\Programs\kasane"
$data = "$env:USERPROFILE\.kasane"
$link = "$env:APPDATA\Microsoft\Windows\Start Menu\Programs\kasane.lnk"
$log = "$env:RUNNER_TEMP\install.log"
$told = '先に今の kasane をアンインストールしてください。設定は残ります'
$settings = '{"engine":"local-light"}'

function Check([string]$what, [bool]$ok) {
    if (-not $ok) {
        if (Test-Path $log) { Get-Content $log -Tail 60 | Write-Host }
        throw "失敗: $what"
    }
    Write-Host "  [ok] $what"
}
function Run([string]$exe, [string[]]$with) { (Start-Process $exe $with -Wait -PassThru).ExitCode }
function Entries {
    @(Get-ItemProperty 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\*', 'HKLM:\Software\Microsoft\Windows\CurrentVersion\Uninstall\*' -ErrorAction SilentlyContinue |
        Where-Object { $_.PSObject.Properties['DisplayName'] -and $_.DisplayName -eq 'kasane' } | ForEach-Object DisplayVersion)
}
function Files([string]$dir) {
    $list = @{}
    Get-ChildItem $dir -Recurse -File | ForEach-Object { $list[$_.FullName.Substring($dir.Length + 1)] = (Get-FileHash $_.FullName).Hash }
    $list
}
$want = Files "$out\stage\kasane"

function Works([string]$dir, [string]$where) {
    $said = & "$dir\kasane.exe" check
    Check "データフォルダー: $where" ("$said" -match ('データの置き場所: ' + [regex]::Escape($where)))
    $own = @(Get-ChildItem "$dir\k2" -Filter *.onnx | ForEach-Object Name)
    Check "認識モデルの検出（$($own.Count) 個）" ($own.Count -eq 4 -and -not ($own | Where-Object { -not "$said".Contains($_) }))
    $ja = & "$dir\kasane.exe" translate local-light 'The door is open.' | Where-Object { $_ -match '^\s*\[1\]' }
    Check "ローカル翻訳: The door is open. →$ja" ($LASTEXITCODE -eq 0 -and "$ja" -match '[ぁ-ん一-龠]')
    $panel = Start-Process "$dir\panel\kasane-panel.exe" -PassThru
    if ($panel.WaitForExit(8000)) { Write-Host "::warning::操作パネルが終了しました（終了コード $($panel.ExitCode)）" } else {
        $panel.Refresh()
        Write-Host "  操作パネル: 起動から 8 秒後も動作中（ウィンドウタイトル「$($panel.MainWindowTitle)」）"
        $panel.Kill($true)
        $panel.WaitForExit()
    }
}
function Installed {
    $have = @(Entries)
    Check "アンインストール情報は 1 件（$version）" ($have.Count -eq 1 -and $have[0] -eq $version)
    $got = Files $app
    $bad = @($want.Keys | Where-Object { $got[$_] -ne $want[$_] }) + @($got.Keys | Where-Object { -not $want.ContainsKey($_) -and $_ -notlike 'unins000.*' })
    Check "$($want.Count) ファイルがパッケージと一致$(if ($bad) { "（不一致: $($bad[0..9] -join '、')）" })" ($bad.Count -eq 0)
    $to = (New-Object -ComObject WScript.Shell).CreateShortcut($link)
    Check 'スタートメニューのショートカット' ((Test-Path $link) -and $to.TargetPath -eq "$app\panel\kasane-panel.exe" -and $to.Arguments -eq '--start')
}
function Gone {
    foreach ($i in 1..20) { if (Test-Path $app) { Start-Sleep -Milliseconds 500 } }
    Check 'フォルダー・アンインストール情報・ショートカットの削除' (-not (Test-Path $app) -and @(Entries).Count -eq 0 -and -not (Test-Path $link))
    Check '設定の保持' ((Get-Content "$data\settings.json" -Raw) -eq $settings)
}

$kinds = @(@{
    Name = 'setup.exe'; New = "$out\kasane-$Tag-setup.exe"; Old = Get-ChildItem "$out\old\setup-*.exe" | Sort-Object Name
    Install = { param($file) Run $file '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', "/LOG=`"$log`"" }
    Remove = { Run "$app\unins000.exe" '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART' }
})
$msi = "$out\kasane-$Tag.msi"
if (Test-Path $msi) {
    $kinds += @{
        Name = 'MSI'; New = $msi; Old = Get-ChildItem "$out\old\kasane-*.msi" | Sort-Object Name
        Install = { param($file) Run 'msiexec.exe' '/i', "`"$file`"", '/qn', '/norestart', '/l*v', "`"$log`"" }
        Remove = { Run 'msiexec.exe' '/x', "`"$msi`"", '/qn', '/norestart' }
    }
}

Write-Host '== ポータブル版（zip）'
if (Test-Path $data) { Remove-Item $data -Recurse -Force }   # 単体テストが作っていることがある
New-Item -ItemType Directory "$out\zip" | Out-Null
& "$env:WINDIR\System32\tar.exe" -x -f "$out\kasane-$Tag-portable.zip" -C "$out\zip"
Works "$out\zip\kasane" "$out\zip\kasane\data"
Check 'フォルダー外に設定を作成しない' (-not (Test-Path $data))

New-Item -ItemType Directory $data | Out-Null
Set-Content "$data\settings.json" $settings -NoNewline
foreach ($k in $kinds) {
    Write-Host "== $($k.Name): 新規インストールとアンインストール"
    Check 'インストール' ((& $k.Install $k.New) -eq 0)
    Installed
    Works $app $data
    # 起動すると kasane が設定を追記するため、アンインストール後の比較に備えて元に戻す
    Set-Content "$data\settings.json" $settings -NoNewline
    Check 'アンインストール' ((& $k.Remove) -eq 0)
    Gone

    Write-Host "== $($k.Name): 旧バージョンからの更新"
    foreach ($f in $k.Old) {
        Check "$($f.Name) のインストール" ((& $k.Install $f.FullName) -eq 0)
        Check 'アンインストール情報は 1 件' (@(Entries).Count -eq 1)
    }
    Check '旧バージョンだけのファイルが存在' (Test-Path "$app\panel\old-only.txt")
    Check '更新' ((& $k.Install $k.New) -eq 0)
    Installed

    foreach ($other in $kinds | Where-Object { $_.Name -ne $k.Name }) {
        Write-Host "== $($k.Name) がある状態での $($other.Name) のインストール"
        $code = & $other.Install $other.New
        Check "インストール前に中止（終了コード $code）" ($code -ne 0)
        Check "メッセージ「$told」" ((Get-Content $log -Raw).Contains($told))
        Installed
    }
    Check 'アンインストール' ((& $k.Remove) -eq 0)
    Gone
}
Write-Host '== すべて合格'
