# Runs all automated tests of OneSync on a test copy of the program and prints a summary.
#   powershell -ExecutionPolicy Bypass -File tests\run-all.ps1 [-Full] [-SkipBuild]
#
# -Full       also tests automatic starts, a file of 5 GB and 100,000 files (takes about ten
#             minutes longer and needs 20 GB of free space)
# -SkipBuild  uses the test copy from last time
#
# Needs Node.js 22.13 or later. Works in target\tests only. The test copy has its own name, does
# not take the focus and opens its window outside the screen; the folder dialog and one
# notification of Windows appear briefly.
param([switch]$Full, [switch]$SkipBuild)
. "$PSScriptRoot\common.ps1"
. "$root\scripts\env.ps1"
Set-Location $root
$env:CARGO_TERM_COLOR = 'never'
if (Get-CimInstance Win32_Process -Filter "Name='OneSync.exe'" | Where-Object { $_.ExecutablePath -eq "$bin\OneSync.exe" }) {
    'FAIL a test copy is still running. End it first.'; exit 1
}

if (-not $SkipBuild) {
    'Building the test copy...'
    $env:TAURI_CONFIG = '{"identifier":"' + $testId + '","app":{"windows":[{"label":"main","title":"' + $title + '","width":1180,"height":780,"minWidth":860,"minHeight":560,"x":-6000,"y":100,"visible":true,"focus":false,"skipTaskbar":true,"additionalBrowserArgs":"--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection,CalculateNativeWinOcclusion --disable-backgrounding-occluded-windows --disable-renderer-backgrounding --remote-debugging-port=9333"}]}}'
    $env:ONESYNC_TEST_COPY = 'yes'   # it does not use up the days of the free edition on this computer
    # A target folder of its own, so that a test copy can never be delivered.
    $build = cmd /c "cargo build --release --target-dir target\tests\build -p onesync-app -p onesync-cli -p onesync-keys --features tauri/custom-protocol 2>&1"
    $failed = $LASTEXITCODE -ne 0
    Remove-Item Env:TAURI_CONFIG, Env:ONESYNC_TEST_COPY
    if ($failed) { $build | Select-Object -Last 40; 'FAIL build'; exit 1 }
    New-Item -ItemType Directory -Force $bin | Out-Null
    foreach ($f in 'OneSync.exe', 'onesync-cli.exe', 'onesync-keys.exe', 'WebView2Loader.dll') { Copy-Item "$work\build\release\$f" $bin -Force }
    Copy-Item "$root\docs\user-guide.html" $bin -Force
}

$summary = @()
function Invoke-Part([string]$Name, [scriptblock]$Run) {
    "`n=== $Name"
    $watch = [Diagnostics.Stopwatch]::StartNew()
    $lines = @(& $Run | ForEach-Object { "$_" })
    $lines
    $script:summary += [pscustomobject]@{
        Part = $Name
        Passed = @($lines -match '^ok ').Count + (($lines -match '^test result: ' | ForEach-Object { [int]($_ -replace '.* (\d+) passed.*', '$1') } | Measure-Object -Sum).Sum)
        Failed = @($lines -match '^(FAIL|ERROR|error)').Count
        Skipped = @($lines -match '^skip').Count
        Seconds = [int]$watch.Elapsed.TotalSeconds
    }
}

Invoke-Part 'Engine' { cmd /c "cargo test --workspace --locked 2>&1" | Where-Object { $_ -match '^(test result: .* [1-9]\d* passed|error|FAIL)|panicked|FAILED' } }
Invoke-Part 'Texts' { node "$PSScriptRoot\texts.mjs" }
Invoke-Part 'Console program' { & "$PSScriptRoot\console.ps1" }
Invoke-Part 'Interruption' { Reset-Days; New-EmptyFolder "$work\kill"; node "$PSScriptRoot\interruption.mjs" "$bin\onesync-cli.exe" "$work\kill".Replace('\', '/') 25 }
foreach ($w in '1-review', '2-questions', '3-options', '4-windows', '6-filters', '10-sizes', '11-servers', '12-activation', '13-background') {
    Invoke-Part "Window: $w" { Reset-WindowFolders; $p = Start-TestApp '-m'; try { Invoke-WindowScript $w } finally { Stop-TestApp $p } }
}
Invoke-Part 'Languages' { & "$PSScriptRoot\languages.ps1" }
Invoke-Part 'Life cycle' { & "$PSScriptRoot\lifecycle.ps1" }
if ($Full) {
    Invoke-Part 'Automatic starts' { & "$PSScriptRoot\triggers.ps1" }
    Invoke-Part 'One file of 5 GB' { & "$PSScriptRoot\big-file.ps1" }
    Invoke-Part '100,000 files' { & "$PSScriptRoot\large.ps1" }
}

# What Windows and WebView2 keep for the test copy. The browser processes need a moment to end.
Clear-Notifications $testId
Reset-Days
Remove-Item "HKCU:\Software\Classes\AppUserModelId\$testId" -Recurse -Force -ErrorAction SilentlyContinue
foreach ($d in "$env:LOCALAPPDATA\$testId", "$env:APPDATA\$testId") {
    for ($i = 0; $i -lt 20 -and (Test-Path $d); $i++) {
        cmd /c "rd /s /q `"$d`" 2>nul"
        if (Test-Path $d) { Start-Sleep -Milliseconds 500 }
    }
}

$summary | Format-Table -AutoSize
$bad = ($summary | Measure-Object Failed -Sum).Sum
"Passed: $(($summary | Measure-Object Passed -Sum).Sum)  Failed: $bad  Screenshots: $window\shots"
exit $bad
