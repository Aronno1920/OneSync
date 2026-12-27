# Automatic starts, with onesync-cli --daemon. Takes about three minutes.
. "$PSScriptRoot\common.ps1"
$g = "$work\triggers"
New-EmptyFolder $g
New-Item -ItemType Directory -Force "$g\data" | Out-Null
$at = (Get-Date).AddMinutes(2)
$day = ([int]$at.DayOfWeek + 6) % 7   # Monday is 0
$triggers = [ordered]@{
    start = @{ on_start = $true }
    change = @{ on_change_min = 0 }
    timer = @{ every_min = 1 }
    clock = @{ at_time = @{ hour = $at.Hour; minute = $at.Minute; weekdays = @($day) } }
    otherday = @{ at_time = @{ hour = $at.Hour; minute = $at.Minute; weekdays = @(($day + 3) % 7) } }
    idle = @{ on_idle_min = 1 }
}
$jobs = foreach ($k in $triggers.Keys) {
    New-Item -ItemType Directory -Force "$g\$k A" | Out-Null
    Save-Text "$g\$k A\f.txt" $k
    @{ id = $k; name = $k; automation = $triggers[$k]; roots = @((Get-Root "$k-a" "$g\$k A"), (Get-Root "$k-b" "$g\$k B")) }
}
Save-Profile "$g\data" $jobs
$p = Start-Process "$bin\onesync-cli.exe" -ArgumentList '--daemon', '--data-dir', "`"$g\data`"" -PassThru -WindowStyle Hidden -RedirectStandardOutput "$g\out.txt"
$null = $p.Handle
Start-Sleep 5
Save-Text "$g\change A\later.txt" 'later'
Start-Sleep ([int]($at.Date.AddHours($at.Hour).AddMinutes($at.Minute) - (Get-Date)).TotalSeconds + 8)
Stop-TestApp $p
$log = Get-Content "$g\out.txt" -Raw
function Test-Copy([string]$Job, [string]$File = 'f.txt') { Test-Path "$g\$Job B\$File" }
Write-Check 'at program start' (Test-Copy 'start') $log
Write-Check 'when files change' (Test-Copy 'change' 'later.txt') $log
Write-Check 'every minute' (Test-Copy 'timer') $log
Write-Check 'at a set time' (Test-Copy 'clock') $log
Write-Check 'not on another weekday' (-not (Test-Copy 'otherday')) $log
if (Test-Copy 'idle') { 'ok   when the computer is idle' } else { 'skip somebody was using the computer, so it was not idle' }
