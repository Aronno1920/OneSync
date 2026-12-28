# Closing, exiting, starting with options, the folder dialog and the Explorer menu.
. "$PSScriptRoot\common.ps1"
$native = [OneSyncTest.Native]
$stop = @{ manual = 'stop'; auto = 'stop' }
function Read-EventLog([string]$DataDir) { @(node "$PSScriptRoot\log.mjs" "$DataDir\onesync-log.db") -join "`n" }

Reset-WindowFolders
New-EmptyFolder "$window\left"
Save-Profile "$window\data" @(
    @{ id = 'good'; name = 'Good job'; roots = @((Get-Root 'a' "$window\A"), (Get-Root 'b' "$window\C")) },
    @{ id = 'leaving'; name = 'On exit'; automation = @{ on_exit = $true }; roots = @((Get-Root 'e' "$window\A"), (Get-Root 'f' "$window\left")) },
    @{ id = 'bad'; name = 'Bad job'; source = 0; handling = @{ device_not_found = $stop; other_error = $stop }; roots = @((Get-Root 'c' "$window\none"), (Get-Root 'd' "$window\none2")) }
)

'-- close button and Exit'
$p = Start-TestApp '-m'
$h = [IntPtr]::Zero
for ($i = 0; $i -lt 100 -and $h -eq [IntPtr]::Zero; $i++) { Start-Sleep -Milliseconds 200; $h = $native::WindowOf($p.Id, $title) }
Write-Check 'the window opens' ($h -ne [IntPtr]::Zero)
Invoke-WindowScript 'ready'
Clear-Notifications $testId    # those of other tests
$native::Close($h)
for ($i = 0; $i -lt 60 -and -not (Get-Notifications $testId); $i++) { Start-Sleep -Milliseconds 100 }
Write-Check 'the close button hides it, the program goes on' (-not $native::Visible($h) -and -not $p.HasExited)
if ((Get-ItemProperty HKCU:\Software\Microsoft\Windows\CurrentVersion\PushNotifications -ErrorAction SilentlyContinue).ToastEnabled -eq 0) {
    'skip a notification says so: they are switched off in Windows'
} else {
    $told = (Get-Notifications $testId) -join '; '
    Write-Check 'a notification says so' ($told -like '*OneSync keeps running*') $told
}
Invoke-WindowScript 'exit'
Write-Check 'Exit ends the program with code 0' ($p.WaitForExit(15000) -and $p.ExitCode -eq 0)
Write-Check 'after running the jobs that are set to run at exit' (Test-Path "$window\left\Docs\readme.txt")
Stop-TestApp $p

'-- started with options'
foreach ($t in @(
        @{ name = '-s "Good job" -e: code 0'; options = '-s', '"Good job"', '-e', '-m'; code = 0 },
        @{ name = 'job fails, -e: code 1'; options = '-s', 'bad', '-e', '-m'; code = 1 },
        @{ name = 'no such job, -e: code 2'; options = '-s', 'nope', '-e', '-m'; code = 2 },
        @{ name = 'all jobs, one fails, -e: code 1'; options = '-s', '-e', '-m'; code = 1 },
        @{ name = 'success, -es: ends'; options = '--nonsense', '-s', 'good', '-es', '-m'; code = 0 })) {
    $p = Start-TestApp $t.options
    $ended = $p.WaitForExit(40000)
    Write-Check $t.name ($ended -and $p.ExitCode -eq $t.code) $(if ($ended) { "code $($p.ExitCode)" } else { 'still running' })
    Stop-TestApp $p
}
Write-Check 'the good job was carried out' (Test-Path "$window\C\Docs\readme.txt")
Write-Check 'unknown options are reported in the log' ((Read-EventLog "$window\data") -match 'unknown option --nonsense')
$p = Start-TestApp '-s', 'bad', '-es', '-m'
Start-Sleep 6
Write-Check 'failure, -es: stays open' (-not $p.HasExited)
Stop-TestApp $p
$p = Start-TestApp '-setcur_job', 'bad', '-m'
Invoke-WindowScript 'shown-job'
Stop-TestApp $p

'-- the free edition ends while the window is hidden'
Reset-WindowFolders
$p = Start-TestApp '-m'
Invoke-WindowScript 'ready'
$native::Close($native::WindowOf($p.Id, $title))
Start-Sleep 2
Clear-Notifications $testId
& "$bin\onesync-keys.exe" --free-edition 10 "$window\data"
$over = '10 days of the free edition are over'
for ($i = 0; $i -lt 80 -and (Read-EventLog "$window\data") -notmatch $over; $i++) { Start-Sleep 1 }
Write-Check 'the log says so' ((Read-EventLog "$window\data") -match $over)
if ((Get-ItemProperty HKCU:\Software\Microsoft\Windows\CurrentVersion\PushNotifications -ErrorAction SilentlyContinue).ToastEnabled -eq 0) {
    'skip a notification says so: they are switched off in Windows'
} else {
    for ($i = 0; $i -lt 50 -and -not (Get-Notifications $testId); $i++) { Start-Sleep -Milliseconds 100 }
    $told = (Get-Notifications $testId) -join '; '
    Write-Check 'a notification says so' ($told -match $over) $told
}
Stop-TestApp $p

'-- folder dialog and Explorer menu'
Reset-WindowFolders
$p = Start-TestApp '-m'
$script = Start-Process node -ArgumentList "`"$PSScriptRoot\window\driver.mjs`"", "`"$PSScriptRoot\window\browse.mjs`"" -PassThru -WindowStyle Hidden -RedirectStandardOutput "$window\browse.txt"
$null = $script.Handle
$dialog = [IntPtr]::Zero
for ($i = 0; $i -lt 150 -and $dialog -eq [IntPtr]::Zero; $i++) { Start-Sleep -Milliseconds 200; $dialog = $native::DialogOf($p.Id) }
Start-Sleep -Milliseconds 700
$null = $native::ChooseFolder($dialog, "$window\A")
[void]$script.WaitForExit(60000)
Get-Content "$window\browse.txt"
Stop-TestApp $p
Reset-WindowFolders
$p = Start-TestApp '--folder', "`"$window\A`""
Invoke-WindowScript 'explorer-menu'
Stop-TestApp $p

# Without --data-dir, as people start it, but with a personal folder that belongs to the test.
$mine = $env:APPDATA
$env:APPDATA = "$window\data"
try {
    foreach ($phase in 'running', 'still starting') {
        "-- second start while OneSync is $phase"
        Reset-WindowFolders
        New-Item -ItemType Directory -Force "$window\data\OneSync" | Out-Null
        Save-Profile "$window\data\OneSync" @{ id = 'good'; name = 'Good job'; roots = @((Get-Root 'a' "$window\A"), (Get-Root 'b' "$window\C")) }
        $first = Start-Process "$bin\OneSync.exe" -ArgumentList '-m' -PassThru
        $null = $first.Handle
        for ($i = 0; $i -lt 4000 -and $native::WindowOf($first.Id, $title) -eq [IntPtr]::Zero; $i++) { Start-Sleep -Milliseconds 5 }
        if ($phase -eq 'running') { Invoke-WindowScript 'ready' }
        $second = Start-Process "$bin\OneSync.exe" -ArgumentList '-s', '"Good job"', '-m' -PassThru
        $null = $second.Handle
        Write-Check 'it hands over and ends' ($second.WaitForExit(15000) -and -not $first.HasExited)
        Stop-TestApp $second
        $third = Start-Process "$bin\OneSync.exe" -ArgumentList '--folder', "`"$window\B`"" -PassThru
        $null = $third.Handle
        [void]$third.WaitForExit(15000)
        Stop-TestApp $third
        for ($i = 0; $i -lt 100 -and -not (Test-Path "$window\C\Docs\readme.txt"); $i++) { Start-Sleep -Milliseconds 100 }
        $log = Read-EventLog "$window\data\OneSync"
        Write-Check 'the first program does the job' ((Test-Path "$window\C\Docs\readme.txt") -and ([regex]::Matches($log, 'OneSync started')).Count -le 1) $log
        Invoke-WindowScript 'explorer-menu-second'
        Stop-TestApp $first
    }
} finally {
    $env:APPDATA = $mine
}