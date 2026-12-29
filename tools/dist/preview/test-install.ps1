# 新規インストール、同形式の更新、形式の切り替えと削除を確かめる。
# kasane を入れたり消したりするので、Actions の使い捨ての Windows でだけ動く。
#   pwsh tools/dist/preview/test-install.ps1 -Tag preview-2026-12-26
[CmdletBinding()]
param([Parameter(Mandatory)][string]$Tag)
$ErrorActionPreference = 'Stop'
if (-not $env:GITHUB_ACTIONS) { throw 'この PC に kasane を入れたり消したりするので、Actions の外では動かしません' }
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$out = (Resolve-Path "$PSScriptRoot/../../../target/preview").Path
$version = (Select-String -Path "$PSScriptRoot/../../../Cargo.toml" -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1).Matches[0].Groups[1].Value
$app = "$env:LOCALAPPDATA\Programs\kasane"
$data = "$env:USERPROFILE\.kasane"
$link = "$env:APPDATA\Microsoft\Windows\Start Menu\Programs\kasane.lnk"
$log = "$env:RUNNER_TEMP\install.log"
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
    Check "設定の置き場所は $where" ("$said" -match ('データの置き場所: ' + [regex]::Escape($where)))
    $own = @(Get-ChildItem "$dir\k2" -Filter *.onnx | ForEach-Object Name)
    Check "認識モデル $($own.Count) つを見つける" ($own.Count -eq 4 -and -not ($own | Where-Object { -not "$said".Contains($_) }))
    $ja = & "$dir\kasane.exe" translate local-light 'The door is open.' | Where-Object { $_ -match '^\s*\[1\]' }
    Check "訳せる: The door is open. →$ja" ($LASTEXITCODE -eq 0 -and "$ja" -match '[ぁ-ん一-龠]')
    $panel = Start-Process "$dir\panel\kasane-panel.exe" -PassThru
    if ($panel.WaitForExit(8000)) { Write-Host "::warning::操作パネルが閉じました（終了コード $($panel.ExitCode)）" } else {
        $panel.Refresh()
        Write-Host "  操作パネル: 8 秒後も動いている（窓の題名「$($panel.MainWindowTitle)」）"
        $panel.Kill($true)
        $panel.WaitForExit()
    }
}
function Installed {
    $have = @(Entries)
    Check "登録は 1 つ、版は $version" ($have.Count -eq 1 -and $have[0] -eq $version)
    $got = Files $app
    $bad = @($want.Keys | Where-Object { $got[$_] -ne $want[$_] }) + @($got.Keys | Where-Object { -not $want.ContainsKey($_) -and $_ -notlike 'unins000.*' })
    Check "中身 $($want.Count) ファイルが配る物と同じ$(if ($bad) { "（違う: $($bad[0..9] -join '、')）" })" ($bad.Count -eq 0)
    $to = (New-Object -ComObject WScript.Shell).CreateShortcut($link)
    Check 'スタートメニューから開ける' ((Test-Path $link) -and $to.TargetPath -eq "$app\panel\kasane-panel.exe" -and $to.Arguments -eq '--start')
}
function Gone {
    foreach ($i in 1..20) { if (Test-Path $app) { Start-Sleep -Milliseconds 500 } }
    Check 'フォルダー・登録・スタートメニューが消えた' (-not (Test-Path $app) -and @(Entries).Count -eq 0 -and -not (Test-Path $link))
    Check '設定は残っている' ((Get-Content "$data\settings.json" -Raw) -eq $settings)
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

Write-Host '== zip を展開して動かす'
if (Test-Path $data) { Remove-Item $data -Recurse -Force }   # 単体テストが作っていることがある
New-Item -ItemType Directory "$out\zip" | Out-Null
& "$env:WINDIR\System32\tar.exe" -x -f "$out\kasane-$Tag-portable.zip" -C "$out\zip"
Works "$out\zip\kasane" "$out\zip\kasane\data"
Check 'フォルダーの外に設定を作らない' (-not (Test-Path $data))

New-Item -ItemType Directory $data | Out-Null
Set-Content "$data\settings.json" $settings -NoNewline
foreach ($k in $kinds) {
    Write-Host "== $($k.Name): 新しく入れて、消す"
    Check '入る' ((& $k.Install $k.New) -eq 0)
    Installed
    Works $app $data
    # 動かすと kasane 自身が設定を書き足すので、消したあとと比べるために戻しておく
    Set-Content "$data\settings.json" $settings -NoNewline
    Check '消せる' ((& $k.Remove) -eq 0)
    Gone

    Write-Host "== $($k.Name): 前の版に上書きで入れて、更新する"
    foreach ($f in $k.Old) {
        Check "$($f.Name) が入る" ((& $k.Install $f.FullName) -eq 0)
        Check '登録は 1 つ' (@(Entries).Count -eq 1)
    }
    Check '前の版にだけあるファイルがある' (Test-Path "$app\panel\old-only.txt")
    Check '更新できる' ((& $k.Install $k.New) -eq 0)
    Installed

    $installedKind = $k
    foreach ($other in $kinds | Where-Object { $_.Name -ne $k.Name }) {
        Write-Host "== $($k.Name) から $($other.Name) へ切り替える"
        $panel = Start-Process "$app\panel\kasane-panel.exe" -PassThru
        try {
            Start-Sleep -Seconds 3
            Check 'パネルが起動した' (-not $panel.HasExited)
            Check '無人更新では起動中の版を終了しない' ((& $other.Install $other.New) -ne 0 -and -not $panel.HasExited)
            Installed
        } finally {
            if (-not $panel.HasExited) {
                [void]$panel.CloseMainWindow()
                if (-not $panel.WaitForExit(15000)) { $panel.Kill($true); throw 'パネルが終了しない' }
            }
        }
        $memory = "$data\tm.jsonl"
        Set-Content $memory '{"test":"keep"}' -NoNewline
        $saved = Get-FileHash "$data\settings.json", $memory
        Check '形式を切り替えられる' ((& $other.Install $other.New) -eq 0)
        $installedKind = $other
        Installed
        Check '削除の登録が新しい形式だけになった' ((Test-Path "$app\unins000.exe") -eq ($other.Name -eq 'setup.exe'))
        foreach ($f in $saved) { Check "引き継ぎ $($f.Path)" ((Get-FileHash $f.Path).Hash -eq $f.Hash) }
        Set-Content "$data\settings.json" $settings -NoNewline
    }
    Check '消せる' ((& $installedKind.Remove) -eq 0)
    Gone
}
Write-Host '== 全部通りました'
