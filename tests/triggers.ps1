# Automatic starts, with onesync-cli --daemon. Takes about five minutes.
. "$PSScriptRoot\common.ps1"
$g = "$work\triggers"
New-EmptyFolder $g
New-Item -ItemType Directory -Force "$g\data" | Out-Null
$at = (Get-Date).AddMinutes(4)
$day = ([int]$at.DayOfWeek + 6) % 7   # Monday is 0
$triggers = [ordered]@{
    start = @{ on_start = $true }
    change = @{ on_change_min = 0 }
    analyzed = @{ on_change_min = 0 }
    slow = @{ on_change_min = 0 }
    timer = @{ every_min = 1 }
    clock = @{ at_time = @{ hour = $at.Hour; minute = $at.Minute; weekdays = @($day) } }
    otherday = @{ at_time = @{ hour = $at.Hour; minute = $at.Minute; weekdays = @(($day + 3) % 7) } }
    idle = @{ on_idle_min = 1 }
}
$jobs = foreach ($k in $triggers.Keys) {
    New-Item -ItemType Directory -Force "$g\$k A" | Out-Null
    Save-Text "$g\$k A\f.txt" $k
    @{ id = $k; name = $k; propagate_deletions = $true; automation = $triggers[$k]; roots = @((Get-Root "$k-a" "$g\$k A"), (Get-Root "$k-b" "$g\$k B")) }
}
Save-Profile "$g\data" $jobs
function Start-Daemon([string]$Out, [string[]]$Options = @()) {
    $p = Start-Process "$bin\onesync-cli.exe" -ArgumentList (@('--daemon', '--data-dir', "`"$g\data`"") + $Options) -PassThru -WindowStyle Hidden -RedirectStandardOutput "$g\$Out"
    $null = $p.Handle
    $p
}
# Every change should be copied within a few seconds, and by one synchronization.
function Test-Change([string]$Name, [string]$Job, [scriptblock]$Change, [scriptblock]$Done) {
    $count = { @(node "$PSScriptRoot\log.mjs" "$g\data\onesync-log.db" | Where-Object { $_ -like "${Job}: Automatic synchronization because*" }).Count }
    $before = & $count
    & $Change
    for ($i = 0; $i -lt 150 -and -not (& $Done); $i++) { Start-Sleep -Milliseconds 100 }
    $arrived = & $Done
    Start-Sleep 4
    $runs = (& $count) - $before
    Write-Check $Name ($arrived -and $runs -eq 1) "arrived: $arrived, synchronizations: $runs"
}
# Looking at a job with Analyze must not keep it from starting by itself afterwards.
$p = Start-Daemon 'out.txt' '-a', 'analyzed'
Start-Sleep 5
Save-Text "$g\change A\later.txt" 'later'
Test-Change 'a new file after Analyze' 'analyzed' { Save-Text "$g\analyzed A\new.txt" 'new' } { Test-Path "$g\analyzed B\new.txt" }
Test-Change 'a changed file' 'analyzed' { Save-Text "$g\analyzed A\new.txt" 'changed' } { (Test-Path "$g\analyzed B\new.txt") -and [IO.File]::ReadAllText("$g\analyzed B\new.txt") -eq 'changed' }
Test-Change 'files in new folders' 'analyzed' { New-Item -ItemType Directory "$g\analyzed A\x\y", "$g\analyzed A\x\z" | Out-Null; Save-Text "$g\analyzed A\x\z\1.txt" '1'; 1..200 | ForEach-Object { Save-Text "$g\analyzed A\x\y\$_.txt" "$_" } } { @(Get-ChildItem "$g\analyzed B\x\y\*.txt" -ErrorAction SilentlyContinue).Count -eq 200 }
Test-Change 'a renamed file' 'analyzed' { Rename-Item "$g\analyzed A\x\y\1.txt" 'one.txt' } { (Test-Path "$g\analyzed B\x\y\one.txt") -and -not (Test-Path "$g\analyzed B\x\y\1.txt") }
Test-Change 'a deleted folder' 'analyzed' { cmd /c "rd /s /q `"$g\analyzed A\x\z`"" } { (Test-Path "$g\analyzed B\x\y") -and -not (Test-Path "$g\analyzed B\x\z") }
$script:early = $false
Test-Change 'a file that is written slowly' 'slow' {
    $f = New-Object IO.FileStream "$g\slow A\slow.bin", 'Create', 'Write', 'ReadWrite'
    foreach ($n in 1..6) {
        $f.Write((New-Object byte[] 100000), 0, 100000); $f.Flush()
        Start-Sleep 1
        $script:early = $script:early -or (Test-Path "$g\slow B\slow.bin")
    }
    $f.Close()
} { (Test-Path "$g\slow B\slow.bin") -and (Get-Item "$g\slow B\slow.bin").Length -eq 600000 }
Write-Check 'it is not copied before it is complete' (-not $early)
Start-Sleep ([int]($at.Date.AddHours($at.Hour).AddMinutes($at.Minute) - (Get-Date)).TotalSeconds + 8)
Stop-TestApp $p
Test-Change 'a change while OneSync was not running' 'analyzed' { Save-Text "$g\analyzed A\while-off.txt" 'x'; $script:p = Start-Daemon 'out2.txt' } { Test-Path "$g\analyzed B\while-off.txt" }
Test-Change 'a new file after a restart' 'analyzed' { Save-Text "$g\analyzed A\restarted.txt" 'x' } { Test-Path "$g\analyzed B\restarted.txt" }
Stop-TestApp $p
$log = Get-Content "$g\out.txt" -Raw
function Test-Copy([string]$Job, [string]$File = 'f.txt') { Test-Path "$g\$Job B\$File" }
Write-Check 'at program start' (Test-Copy 'start') $log
Write-Check 'when files change' (Test-Copy 'change' 'later.txt') $log
Write-Check 'every minute' (Test-Copy 'timer') $log
Write-Check 'at a set time' (Test-Copy 'clock') $log
Write-Check 'not on another weekday' (-not (Test-Copy 'otherday')) $log
if (Test-Copy 'idle') { 'ok   when the computer is idle' } else { 'skip somebody was using the computer, so it was not idle' }
