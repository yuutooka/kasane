# Windows x64、PowerShell 7。通常の設定や起動中の kasane に触れずに WinUI を検査する。
# pwsh -File tools/test-panel.ps1
# -Only languages,neo … その検査だけ（組み立てたあとなら、-NoBuild と合わせて別々に同時に動かせる）
[CmdletBinding()]
param([switch]$NoBuild, [string[]]$Only = @('closed', 'open', 'languages', 'samples', 'looks', 'neo'))

$ErrorActionPreference = 'Stop'
$panel = Join-Path $PSScriptRoot '../panel-winui'
if (-not $NoBuild) {
    dotnet build $panel -c Release -p:Platform=x64 -p:PanelChecks=true
    if ($LASTEXITCODE) { throw 'パネルのテストビルドに失敗しました' }
}
$exe = @(Get-ChildItem "$panel/bin/panel-checks" -Filter kasane-panel.exe -File -Recurse)
if ($exe.Count -ne 1) { throw 'テスト用の kasane-panel.exe が見つかりません' }
$failures = @()
foreach ($case in $Only) {
    $dir = Join-Path $PSScriptRoot "../target/panel-checks/$([guid]::NewGuid())"
    $dir = (New-Item -ItemType Directory -Path $dir).FullName
    New-Item -ItemType File -Path "$dir/panel-test.tmp" | Out-Null
    @{ pane_open = ($case -eq 'open'); trials = $true } |
        ConvertTo-Json | Set-Content -LiteralPath "$dir/panel-winui.json" -Encoding utf8
    $start = [Diagnostics.ProcessStartInfo]::new($exe[0].FullName)
    $start.UseShellExecute = $false
    $start.WindowStyle = 'Hidden'
    $start.Environment['KASANE_HOME'] = $dir
    $start.Environment['KASANE_TEST_AT'] = '-4500,100'
    $start.Environment['KASANE_TRY'] = '1'
    $start.Arguments = switch ($case) {
        'closed' { '--size 872x656' }
        'open'   { '--size 1040x720 --initial-open' }
        'languages' { '--languages --size 1040x720' }
        'samples' { '--samples --size 1040x720' }
        'looks'  { '--looks --size 1040x720' }
        'neo'    { '--neo --size 568x256' }
    }
    $p = [Diagnostics.Process]::Start($start)
    if (-not $p.WaitForExit(120000)) {
        $p.Kill()
        throw "$case が終了しません。$dir"
    }
    $lines = @(Get-Content -LiteralPath "$dir/result.txt" -ErrorAction SilentlyContinue)
    $lines | Write-Output
    $expected = switch ($case) { 'neo' { 43 } 'languages' { 162 } 'samples' { 92 } 'looks' { 135 } default { 7 } }
    if ($p.ExitCode -ne 0 -or $lines -match '^FAIL' -or $lines[-1] -ne 'DONE' -or
        @($lines -match '^OK ').Count -ne $expected) {
        $failures += "$case (exit=$($p.ExitCode)) $dir"
    }
}
if ($failures) { throw ($failures -join [Environment]::NewLine) }
