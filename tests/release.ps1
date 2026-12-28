# Checks the finished files in "dist": the folder that runs without installation, then the
# installer. It installs OneSync for all users, as people do, and uninstalls it again. For that,
# it has to run as administrator. Does nothing if OneSync is installed or running already. Run it
# after scripts\build-release.ps1. The window of OneSync and its splash screen appear a few times,
# because they are tested as well, with the functions of opening.ps1. Do not use the computer in
# the meantime, but keep the window of Remote Desktop open: it takes about two minutes. Without a
# screen, three of the checks are left out.
#
# -From  the installer of an older version. It is installed and used first, to test the update.
#        Up to 1.3.0, OneSync was installed for one user only; the update has to replace that.
param([string]$From)
. "$PSScriptRoot\opening.ps1"
$developer = 'bdSpark'
$portable = "$root\dist\OneSync"
$g = "$work\release"
$installed = "$env:ProgramFiles\OneSync"
$menu = 'HKCU:\Software\Classes\Directory\shell\OneSync'
$sender = 'HKCU:\Software\Classes\AppUserModelId\app.onesync.desktop'
$entry = 'HKLM:\Software\Microsoft\Windows\CurrentVersion\Uninstall\OneSync'
$run = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$remembered = "HKLM:\Software\$developer\OneSync", "HKCU:\Software\$developer\OneSync"   # what the installer keeps
$outdated = 'HKCU:\Software\onesync'                  # the same for version 1.0
$links = 'CommonPrograms', 'CommonDesktopDirectory' | ForEach-Object { "$([Environment]::GetFolderPath($_))\OneSync.lnk" }
# A copy for one user, as older versions were installed.
$userInstalled = "$env:LOCALAPPDATA\OneSync"
$userEntry = $entry.Replace('HKLM:', 'HKCU:')
$userLinks = 'Programs', 'Desktop' | ForEach-Object { "$([Environment]::GetFolderPath($_))\OneSync.lnk" }
$task = 'OneSync_release-test'
$window = "$env:LOCALAPPDATA\app.onesync.desktop", "$env:APPDATA\app.onesync.desktop"   # cache and position
$personal = "$env:APPDATA\OneSync"

# With a key, the finished program does not begin the days of the free edition on this computer.
$free = "HKCU:\Software\$developer\OneSync free edition"
$hadFree = Test-Path $free
$keys = "$root\target\release\onesync-keys.exe", "$bin\onesync-keys.exe" | Where-Object { Test-Path $_ } | Select-Object -First 1
if ($keys) { $activation = "$(& $keys --this-computer 2>$null)" }

function Test-Logon { $null -ne (Get-ItemProperty $run -Name OneSync -ErrorAction SilentlyContinue) }
$me = [Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()
if (-not $me.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) { 'FAIL run this as administrator, the installer needs it'; exit 1 }
$all = @($installed, $userInstalled, $entry, $userEntry, $menu) + $links + $userLinks
$found = @($all + $remembered + $outdated | Where-Object { Test-Path $_ })
if (Test-Logon) { $found += "$run, OneSync" }
if (Get-Process OneSync -ErrorAction SilentlyContinue) { $found += 'the running program' }
if ($found) { "skip OneSync is already in use here: $($found -join '; ')"; exit 0 }
$firstUse = -not ($window | Where-Object { Test-Path $_ })
$hadPersonal = Test-Path $personal

function New-TestJob([string]$Folder) { @{ id = 'job'; name = 'Job'; roots = @((Get-Root 'a' "$Folder\A"), (Get-Root 'b' "$Folder\B")) } }

# Runs the job without showing the window. Returns whether the program ended with code 0.
function Invoke-TestJob([string]$Folder, [string]$DataDir) {
    $p = Start-Process "$Folder\OneSync.exe" -ArgumentList '--data-dir', "`"$DataDir`"", '-s', 'Job', '-m', '-e' -PassThru
    $null = $p.Handle
    $p.WaitForExit(60000) -and $p.ExitCode -eq 0
    Stop-TestApp $p
}

function Test-Program([string]$Name, [string]$Folder, $Settings = @{}) {
    New-EmptyFolder "$g\data", "$g\A", "$g\B"
    Save-Profile "$g\data" (New-TestJob $g) @() $Settings
    Save-Text "$g\A\one.txt" 'one'
    $good = Invoke-TestJob $Folder "$g\data"
    Write-Check "${Name}: OneSync.exe synchronizes and ends" ($good -and (Test-Path "$g\B\one.txt"))
    Save-Text "$g\B\two.txt" 'two'
    $text = & "$Folder\onesync-cli.exe" --data-dir "$g\data" -s Job
    Write-Check "${Name}: onesync-cli.exe synchronizes" ($LASTEXITCODE -eq 0 -and (Test-Path "$g\A\two.txt")) $text
}

# An older version and a job that it has run. The settings are as 1.0.0 saved them, without a language.
# It is still running when the update begins, and a task of the user starts its console program.
function Install-Older {
    $setup = Start-Process $From -ArgumentList '/S' -PassThru -Wait
    $listed = Get-ItemProperty $userEntry, $entry -ErrorAction SilentlyContinue | Select-Object -First 1
    $older = $listed.DisplayVersion
    $folder = "$($listed.InstallLocation)".Trim('"')
    New-EmptyFolder "$g\older", "$g\older\A", "$g\older\B"
    Save-Text "$g\older\settings.json" (@{ name = 'Test'; settings = @{ explorer_menu = $true; start_at_logon = $true }; jobs = @(New-TestJob "$g\older"); groups = @() } | ConvertTo-Json -Depth 9)
    if ($activation) { Save-Text "$g\older\activation.txt" $activation }
    foreach ($n in 'one', 'two', 'three', 'four', 'five') { Save-Text "$g\older\A\$n.txt" $n }
    $good = Invoke-TestJob $folder "$g\older"
    $null = Register-ScheduledTask $task -Trigger (New-ScheduledTaskTrigger -Daily -At '03:17') -Action (New-ScheduledTaskAction "$folder\onesync-cli.exe" "-s job --data-dir `"$g\older`"")
    $script:p = Start-Process "$folder\OneSync.exe" -ArgumentList '--data-dir', "`"$g\older`"", '-m' -PassThru
    $null = $p.Handle
    Start-Sleep 3
    Write-Check "update: version $older works" ($setup.ExitCode -eq 0 -and $older -and $older -ne $version -and $good -and (Test-Path "$g\older\B\two.txt")) "code $($setup.ExitCode), ended well $good"
    if (([version]$older).Minor -eq 0) { Write-Check 'update: it left its own entry' (Test-Path $outdated) }
}

function Test-Update {
    Write-Check 'update: the older program, which was running, has ended' $p.HasExited
    Stop-TestApp $p
    $listed = @(Get-ChildItem (Split-Path $entry), (Split-Path $userEntry) -ErrorAction SilentlyContinue | Where-Object { $_.GetValue('DisplayName') -like 'OneSync*' })
    Write-Check 'update: Windows lists the program once' ($listed.Count -eq 1) $listed.Count
    $left = @(@($userInstalled) + $userLinks | Where-Object { Test-Path $_ })
    Write-Check 'update: nothing is left of a copy for one user' (-not $left) ($left -join '; ')
    # Before the program is started, which would correct the first two.
    $starts = (Get-ItemProperty $run).OneSync, (Get-Item "$menu\command").GetValue(''), (Get-Item $menu).GetValue('Icon')
    $wrong = @($starts | Where-Object { -not $_.StartsWith("`"$installed\OneSync.exe`"") })
    Write-Check 'update: logon and the Explorer menu start the new program' (-not $wrong) ($wrong -join '; ')
    $moved = Get-ScheduledTask $task
    Write-Check 'update: so does the task, at the same time as before' ($moved.Actions[0].Execute -eq "$installed\onesync-cli.exe" -and $moved.Actions[0].Arguments -like '-s job *' -and $moved.Triggers[0].StartBoundary -like '*T03:17:00*') "$($moved.Actions[0].Execute) $($moved.Actions[0].Arguments), $($moved.Triggers[0].StartBoundary)"
    Write-Check 'update: the entry of version 1.0 is gone' (-not (Test-Path $outdated))
    # Only a program that knows the last run can tell a deletion from a new file.
    Remove-Item "$g\older\A\two.txt"
    Save-Text "$g\older\B\three.txt" 'three, changed'
    $good = Invoke-TestJob $installed "$g\older"
    $names = (Get-ChildItem "$g\older\A", "$g\older\B" -Filter *.txt | ForEach-Object BaseName) -join ' '
    Write-Check 'update: the job goes on where the older version stopped' ($good -and $names -eq 'five four one three five four one three' -and (Get-Content "$g\older\A\three.txt" -Raw) -eq 'three, changed') "ended well $good, $names"
    $kept = Get-Content "$g\older\settings.json" -Raw -Encoding UTF8 | ConvertFrom-Json
    Write-Check 'update: jobs and settings are kept' (@($kept.jobs).Count -eq 1 -and $kept.jobs[0].name -eq 'Job' -and $kept.settings.explorer_menu -and (Test-Path $menu))
}

$names = 'OneSync.exe', 'onesync-cli.exe', 'user-guide.html', 'WebView2Loader.dll'
$present = (Get-ChildItem $portable -Recurse -Force | Sort-Object Name | ForEach-Object Name) -join ', '
Write-Check 'the folder holds exactly the files of the program' ($present -eq ($names -join ', ')) $present
function Get-Bytes([string]$File) { [Text.Encoding]::GetEncoding(28591).GetString([IO.File]::ReadAllBytes($File)) }
# Settings of the test copy, such as an open debugging port, must never be delivered.
function Test-Marks([string]$File) {
    $text = Get-Bytes $File
    $text.Contains('remote-debugging-port=9333') -or $text.Contains($testId) -or $text.Contains((Split-Path $days -Leaf))
}
# The installer marks the program as installed with these three letters. Nothing else may differ.
function Test-Same([string]$File) {
    if (-not (Test-Path "$installed\$File")) { return $false }
    $a, $b = "$portable\$File", "$installed\$File" | ForEach-Object { (Get-Bytes $_) -creplace '(?<=__TAURI_BUNDLE_TYPE_VAR_)(UNK|NSS)', '' }
    [string]::Equals($a, $b, 'Ordinal')
}
Write-Check 'it is not the test copy' (-not (Test-Marks "$portable\OneSync.exe") -and -not (Test-Marks "$portable\onesync-cli.exe"))
if (Test-Path "$bin\OneSync.exe") { Write-Check 'a test copy would have been noticed' (Test-Marks "$bin\OneSync.exe") }
$version = (Get-Item "$portable\OneSync.exe").VersionInfo.ProductVersion
Write-Check "version $version" (Test-Path "$root\dist\OneSync_${version}_x64-setup.exe")
$details = "$portable\OneSync.exe", "$portable\onesync-cli.exe", "$root\dist\OneSync_${version}_x64-setup.exe" | ForEach-Object {
    $v = (Get-Item $_).VersionInfo
    "$($v.ProductName), $($v.ProductVersion), $($v.CompanyName), $($v.LegalCopyright)".Trim()
}
Write-Check "$developer is named in the properties of all programs" (@($details | Sort-Object -Unique).Count -eq 1 -and $details[0] -match "^OneSync, $version, $developer, \S \d{4} $developer$") ($details -join '; ')
Test-Program 'portable' $portable

New-EmptyFolder $g
if ($From) { Install-Older }
$setup = Start-Process "$root\dist\OneSync_${version}_x64-setup.exe" -ArgumentList '/S' -PassThru -Wait
Write-Check 'the installer ends with code 0' ($setup.ExitCode -eq 0) $setup.ExitCode
$different = $names | Where-Object { -not (Test-Same $_) }
Write-Check "it installs the same files into $installed" (-not $different) ($different -join ', ')
$listed = Get-ItemProperty $entry -ErrorAction SilentlyContinue
Write-Check 'Windows lists the program, its version and the developer' ($listed.DisplayVersion -eq $version -and $listed.Publisher -eq $developer) "$($listed.DisplayVersion), $($listed.Publisher)"
$shell = New-Object -ComObject WScript.Shell
$wrong = $links | Where-Object { -not (Test-Path $_) -or $shell.CreateShortcut($_).TargetPath -ne "$installed\OneSync.exe" }
Write-Check 'start menu and desktop entries for all users' (-not $wrong) ($wrong -join ', ')
if ($From) { Test-Update }
Test-Program 'installed' $installed @{ explorer_menu = $true; start_at_logon = $true }
Write-Check 'entries that the program adds on request' ((Test-Path $menu) -and (Test-Logon))
Test-Window $installed 'app.onesync.desktop'
New-Item $sender -Force | Out-Null      # added by the first notification

# The option to delete application data is tried only if nobody has used OneSync here before.
$option = if ($firstUse) { '/S /DELETEAPPDATA' } else { '/S' }
for ($i = 0; $i -lt 20 -and (Get-CimInstance Win32_Process -Filter "Name='msedgewebview2.exe' AND CommandLine LIKE '%app.onesync.desktop%'"); $i++) { Start-Sleep -Milliseconds 500 }
if (Test-Path "$installed\uninstall.exe") { Start-Process "$installed\uninstall.exe" -ArgumentList $option -Wait }
for ($i = 0; $i -lt 40 -and (Test-Path $installed); $i++) { Start-Sleep -Milliseconds 500 }
$left = @($all + $sender | Where-Object { Test-Path $_ })
if (Test-Logon) { $left += "$run, OneSync" }
Write-Check 'uninstalling removes everything it added' (-not $left) ($left -join '; ')
if ($firstUse) { Write-Check 'also cache and window position, if wanted' (-not ($window | Where-Object { Test-Path $_ })) }
Write-Check 'but keeps settings and history' ((Test-Path "$g\data\settings.json") -and (Test-Path "$g\data\state.db"))
Write-Check 'personal settings were not touched' ($hadPersonal -eq (Test-Path $personal))

if (-not $hadFree) { Remove-Item $free -Recurse -Force -ErrorAction SilentlyContinue }
if ($From) { Unregister-ScheduledTask $task -Confirm:$false -ErrorAction SilentlyContinue }
# Other programs of the developer may have entries next to these.
foreach ($key in $remembered) {
    Remove-Item $key -Recurse -Force -ErrorAction SilentlyContinue
    $parent = Get-Item (Split-Path $key) -ErrorAction SilentlyContinue
    if ($parent -and $parent.SubKeyCount + $parent.ValueCount -eq 0) { Remove-Item $parent.PSPath }
}
if ($firstUse) {
    Clear-Notifications (Split-Path $sender -Leaf)
    $window | Where-Object { Test-Path $_ } | ForEach-Object { cmd /c "rd /s /q `"$_`"" }
}
