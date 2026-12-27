# Checks the finished files in "dist": the folder that runs without installation, then the
# installer. It installs OneSync into target\tests and uninstalls it again. Does nothing if
# OneSync is installed or running for this user. Run it after scripts\build-release.ps1. The
# window of OneSync and its splash screen appear a few times, because they are tested as well.
# Do not use the computer in the meantime, but keep Remote Desktop connected: it takes about a
# minute. Without a screen, two of the checks are left out.
#
# -From  the installer of an older version. It is installed and used first, to test the update.
param([string]$From)
. "$PSScriptRoot\common.ps1"
Add-Type -AssemblyName System.Drawing
$native = [OneSyncTest.Native]
$developer = 'bdSpark'
$portable = "$root\dist\OneSync"
$g = "$work\release"
$installed = "$g\installed"
$menu = 'HKCU:\Software\Classes\Directory\shell\OneSync'
$sender = 'HKCU:\Software\Classes\AppUserModelId\app.onesync.desktop'
$entry = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\OneSync'
$run = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$remembered = "HKCU:\Software\$developer\OneSync"     # keeps the language for the next installation
$outdated = 'HKCU:\Software\onesync'                  # the same for version 1.0
$links = 'Programs', 'Desktop' | ForEach-Object { "$([Environment]::GetFolderPath($_))\OneSync.lnk" }
$window = "$env:LOCALAPPDATA\app.onesync.desktop", "$env:APPDATA\app.onesync.desktop"   # cache and position
$personal = "$env:APPDATA\OneSync"

function Test-Logon { $null -ne (Get-ItemProperty $run -Name OneSync -ErrorAction SilentlyContinue) }
$found = @(@($menu, $entry, $remembered, $outdated) + $links | Where-Object { Test-Path $_ })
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
function Install-Older {
    $setup = Start-Process $From -ArgumentList "/S /D=$installed" -PassThru -Wait
    $older = (Get-ItemProperty $entry -ErrorAction SilentlyContinue).DisplayVersion
    New-EmptyFolder "$g\older", "$g\older\A", "$g\older\B"
    Save-Text "$g\older\settings.json" (@{ name = 'Test'; settings = @{ explorer_menu = $true }; jobs = @(New-TestJob "$g\older"); groups = @() } | ConvertTo-Json -Depth 9)
    foreach ($n in 'one', 'two', 'three', 'four', 'five') { Save-Text "$g\older\A\$n.txt" $n }
    $good = Invoke-TestJob $installed "$g\older"
    Write-Check "update: version $older works" ($setup.ExitCode -eq 0 -and $older -and $older -ne $version -and $good -and (Test-Path "$g\older\B\two.txt")) "code $($setup.ExitCode), ended well $good"
    if (([version]$older).Minor -eq 0) { Write-Check 'update: it left its own entry' (Test-Path $outdated) }
}

function Test-Update {
    $listed = @(Get-ChildItem (Split-Path $entry) | Where-Object { $_.GetValue('DisplayName') -like 'OneSync*' })
    Write-Check 'update: Windows lists the program once' ($listed.Count -eq 1) $listed.Count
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

# The middle of a window as it is on the screen now.
function Get-Picture([IntPtr]$Handle) {
    $x, $y, $width, $height = $native::Place($Handle) -split ',' | ForEach-Object { [int]$_ }
    $picture = New-Object Drawing.Bitmap ([int]($width * 0.8)), ([int]($height * 0.7))
    $draw = [Drawing.Graphics]::FromImage($picture)
    $draw.CopyFromScreen($x + [int]($width * 0.1), $y + [int]($height * 0.15), 0, 0, $picture.Size)
    $draw.Dispose()
    $file = New-Object IO.MemoryStream
    $picture.Save($file, [Drawing.Imaging.ImageFormat]::Png)
    $picture.Dispose()
    [Convert]::ToBase64String($file.ToArray())
}

# A start, step by step: first the splash screen, then the window.
function Test-Splash([string]$Folder) {
    $clock = [Diagnostics.Stopwatch]::StartNew()
    $script:p = Start-Process "$Folder\OneSync.exe" -PassThru
    $null = $p.Handle
    function Test-Main { $native::Visible($native::WindowOf($p.Id, 'OneSync')) }
    do { $splash = $native::SplashOf($p.Id); $opened = $clock.ElapsedMilliseconds } while ($splash -eq [IntPtr]::Zero -and $opened -lt 10000)
    Write-Check "the splash screen appears after $opened ms, before the window" ($opened -lt 4000 -and -not (Test-Main))
    Write-Check 'it is small, in the middle of the screen and does not take the focus' ($native::SmallInMiddle($splash) -and -not $native::InFront($splash)) ($native::Place($splash))
    $screen = $native::HasScreen()
    if ($screen) {
        $pictures = @(1..4 | ForEach-Object { Get-Picture $splash; Start-Sleep -Milliseconds 150 } | Sort-Object -Unique)
        Write-Check 'it is animated' ($pictures.Count -ge 3) "$($pictures.Count) different pictures of 4"
    } else { "skip it is animated: $noScreen" }
    while (-not (Test-Main) -and $clock.ElapsedMilliseconds -lt 20000) { Start-Sleep -Milliseconds 5 }
    $shown = $clock.ElapsedMilliseconds
    $h = $native::WindowOf($p.Id, 'OneSync')
    $front = $gone = $false
    while (-not ($front -and $gone) -and $clock.ElapsedMilliseconds -lt $shown + 2000) {
        $front = $front -or $native::InFront($h)
        $gone = $gone -or $native::SplashOf($p.Id) -eq [IntPtr]::Zero
        Start-Sleep -Milliseconds 5
    }
    Write-Check "the window follows after $shown ms and is maximized" ($shown - $opened -ge 1500 -and $native::Fills($h)) ($native::Place($h))
    if ($screen) { Write-Check 'it is in front of all others' $front } else { "skip it is in front of all others: $noScreen" }
    Write-Check 'and the splash screen goes' $gone
    Stop-TestApp $p
}

# The window as people get it. With settings of its own, but without --data-dir, so that a second
# start brings the first one to the front.
function Test-Window([string]$Folder) {
    New-EmptyFolder "$g\roaming"
    New-Item -ItemType Directory -Force "$g\roaming\OneSync" | Out-Null
    $mine = $env:APPDATA
    $env:APPDATA = "$g\roaming"
    $place = "$mine\app.onesync.desktop\.window-state.json"    # Windows knows this folder without the variable
    $before = if (Test-Path $place) { Get-Content $place -Raw }
    $script:p = $null; $script:h = [IntPtr]::Zero; $script:splash = $false
    # Waits for the end of a program, and notes whether it shows a splash screen in the meantime.
    function Wait-Program($Program, [int]$Milliseconds) {
        $clock = [Diagnostics.Stopwatch]::StartNew()
        while (-not $Program.WaitForExit(10) -and $clock.ElapsedMilliseconds -lt $Milliseconds) {
            if ($native::SplashOf($Program.Id) -ne [IntPtr]::Zero) { $script:splash = $true }
        }
    }
    function Start-Window([switch]$Hidden, [int]$Then = 2000) {
        $script:p = if ($Hidden) { Start-Process "$Folder\OneSync.exe" -ArgumentList '-m' -PassThru } else { Start-Process "$Folder\OneSync.exe" -PassThru }
        $null = $script:p.Handle
        for ($i = 0; $i -lt 1000; $i++) {
            Wait-Program $script:p 20
            $script:h = $native::WindowOf($script:p.Id, 'OneSync')
            if ($script:h -ne [IntPtr]::Zero -and ($Hidden -or $native::Visible($script:h))) { break }
        }
        Wait-Program $script:p $Then
    }
    # Starting OneSync again opens the window that exists already, like a click on its icon next to the clock.
    function Open-Window {
        $second = Start-Process "$Folder\OneSync.exe" -PassThru
        Wait-Program $second 15000
        Stop-TestApp $second
        for ($i = 0; $i -lt 200 -and (-not $native::Visible($script:h) -or $native::Minimized($script:h)); $i++) { Start-Sleep -Milliseconds 100 }
        Start-Sleep 1
    }
    # The page in the window has to be ready before it can answer, so it is asked again.
    function Exit-Window {
        for ($i = 0; $i -lt 20 -and -not $script:p.HasExited; $i++) { $native::Close($script:h); [void]$script:p.WaitForExit(1000) }
    }
    try {
        Save-Profile "$g\roaming\OneSync" @()
        Test-Splash $Folder
        # Windows draws the window with WebView2. If that is missing, nothing may cover the message.
        $env:WEBVIEW2_BROWSER_EXECUTABLE_FOLDER = "$g\roaming"
        $script:p = Start-Process "$Folder\OneSync.exe" -PassThru
        Remove-Item Env:WEBVIEW2_BROWSER_EXECUTABLE_FOLDER
        for ($i = 0; $i -lt 100 -and $native::DialogOf($p.Id) -eq [IntPtr]::Zero; $i++) { Wait-Program $p 100 }
        Wait-Program $p 1000
        Write-Check 'without WebView2, a message appears instead of the splash screen' ($native::DialogOf($p.Id) -ne [IntPtr]::Zero -and -not $splash) "splash screen $splash"
        Stop-TestApp $p

        $script:splash = $false
        foreach ($case in @{ name = 'started hidden, as at logon, the window is maximized once it is opened'; then = 2000 },
            @{ name = 'also when it is opened while OneSync is still starting'; then = 0 }) {
            Start-Window -Hidden -Then $case.then
            $hidden = -not $native::Visible($h)
            Open-Window
            Write-Check $case.name ($hidden -and $native::Visible($h) -and $native::Fills($h)) "hidden $hidden, visible $($native::Visible($h)), $($native::Place($h))"
            Stop-TestApp $p
        }
        Write-Check 'there is no splash screen then' (-not $splash)

        # People who start it twice in a row should always see something.
        $clock = [Diagnostics.Stopwatch]::StartNew()
        $script:p = Start-Process "$Folder\OneSync.exe" -PassThru
        $null = $p.Handle
        while ($native::SplashOf($p.Id) -eq [IntPtr]::Zero -and $clock.ElapsedMilliseconds -lt 10000) { Start-Sleep -Milliseconds 5 }
        $second = Start-Process "$Folder\OneSync.exe" -PassThru
        $always = $true
        do {
            $gone = $native::SplashOf($p.Id) -eq [IntPtr]::Zero
            $there = $native::Visible($native::WindowOf($p.Id, 'OneSync'))
            if ($gone -and -not $there) { $always = $false }
        } while (-not $there -and $clock.ElapsedMilliseconds -lt 20000)
        Write-Check 'started twice in a row, the splash screen stays until the window is there' ($there -and $always)
        Stop-TestApp $second
        Stop-TestApp $p

        Start-Window
        $seen, $script:splash = $splash, $false
        Open-Window
        Write-Check 'nor when OneSync is started again while it is running' ($seen -and -not $splash) "first start $seen, second start $splash"
        Write-Check 'the window starts maximized and leaves the taskbar free' ($native::Fills($h)) ($native::Place($h))
        Write-Check 'it has buttons to minimize, restore and close' ($native::HasButtons($h))
        $native::Minimize($h); Start-Sleep 1
        $small = $native::Minimized($h)
        Open-Window
        Write-Check 'minimized and opened again, it is still maximized' ($small -and $native::Fills($h)) "minimized $small, $($native::Place($h))"
        $native::Restore($h); Start-Sleep 1
        Write-Check 'it can be restored' (-not $native::Place($h).StartsWith('max')) ($native::Place($h))
        $native::Move($h, 130, 90, 1000, 700); Start-Sleep 1
        $native::Minimize($h); Start-Sleep 1
        Open-Window
        Write-Check 'then it keeps its size, also after minimizing' ($native::Place($h) -eq '130,90,1000,700') ($native::Place($h))
        $native::Close($h); Start-Sleep 1
        $hidden = -not $native::Visible($h)
        Open-Window
        Write-Check 'and after closing it to the notification area' ($hidden -and $native::Visible($h) -and $native::Place($h) -eq '130,90,1000,700') "hidden $hidden, $($native::Place($h))"
        Stop-TestApp $p

        Save-Profile "$g\roaming\OneSync" @() @() @{ close_to_tray = $false }
        Start-Window
        $native::Restore($h); Start-Sleep 1; $native::Move($h, 140, 80, 1040, 720); Start-Sleep 1
        Exit-Window
        Write-Check 'closing the window can end the program' ($p.HasExited -and $p.ExitCode -eq 0)
        # Two sessions in which nobody restores the window must not make it forget the place.
        foreach ($n in 1, 2) {
            Start-Window
            $first = $native::Fills($h)
            Exit-Window
            Write-Check "start $($n): maximized again" ($first -and $p.HasExited)
        }
        Start-Window
        $native::Restore($h); Start-Sleep 1
        Write-Check 'restoring brings back the last size and position' ($native::Place($h) -eq '140,80,1040,720') ($native::Place($h))
        $native::Maximize($h); Start-Sleep 1
        Write-Check 'and it can be maximized again' ($native::Fills($h)) ($native::Place($h))
        Exit-Window
        $kept = Get-Content $place -Raw
        Save-Text $place '[9000,9000,10000,9700]'
        Start-Window
        $native::Restore($h); Start-Sleep 1
        Write-Check 'if its screen is no longer there, it comes to another one' ($kept -match '^\[\d+(,\d+){3}\]$' -and $native::OnScreen($h)) "$kept, $($native::Place($h))"
        Exit-Window
    } finally {
        Stop-TestApp $p
        $env:APPDATA = $mine
        if ($before) { Save-Text $place $before }
    }
}

$names = 'OneSync.exe', 'onesync-cli.exe', 'user-guide.html', 'WebView2Loader.dll'
$present = (Get-ChildItem $portable -Recurse -Force | Sort-Object Name | ForEach-Object Name) -join ', '
Write-Check 'the folder holds exactly the files of the program' ($present -eq ($names -join ', ')) $present
function Get-Bytes([string]$File) { [Text.Encoding]::GetEncoding(28591).GetString([IO.File]::ReadAllBytes($File)) }
# Settings of the test copy, such as an open debugging port, must never be delivered.
function Test-Marks([string]$File) {
    $text = Get-Bytes $File
    $text.Contains('remote-debugging-port=9333') -or $text.Contains($testId)
}
# The installer marks the program as installed with these three letters. Nothing else may differ.
function Test-Same([string]$File) {
    if (-not (Test-Path "$installed\$File")) { return $false }
    $a, $b = "$portable\$File", "$installed\$File" | ForEach-Object { (Get-Bytes $_) -creplace '(?<=__TAURI_BUNDLE_TYPE_VAR_)(UNK|NSS)', '' }
    [string]::Equals($a, $b, 'Ordinal')
}
Write-Check 'it is not the test copy' (-not (Test-Marks "$portable\OneSync.exe"))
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
$setup = Start-Process "$root\dist\OneSync_${version}_x64-setup.exe" -ArgumentList "/S /D=$installed" -PassThru -Wait
Write-Check 'the installer ends with code 0' ($setup.ExitCode -eq 0) $setup.ExitCode
$different = $names | Where-Object { -not (Test-Same $_) }
Write-Check 'it installs the same files' (-not $different) ($different -join ', ')
$listed = Get-ItemProperty $entry -ErrorAction SilentlyContinue
Write-Check 'Windows lists the program, its version and the developer' ($listed.DisplayVersion -eq $version -and $listed.Publisher -eq $developer) "$($listed.DisplayVersion), $($listed.Publisher)"
$shell = New-Object -ComObject WScript.Shell
$wrong = $links | Where-Object { -not (Test-Path $_) -or $shell.CreateShortcut($_).TargetPath -ne "$installed\OneSync.exe" }
Write-Check 'start menu and desktop entries' (-not $wrong) ($wrong -join ', ')
if ($From) { Test-Update }
Test-Program 'installed' $installed @{ explorer_menu = $true; start_at_logon = $true }
Write-Check 'entries that the program adds on request' ((Test-Path $menu) -and (Test-Logon))
Test-Window $installed
New-Item $sender -Force | Out-Null      # added by the first notification

# The option to delete application data is tried only if nobody has used OneSync here before.
$option = if ($firstUse) { '/S /DELETEAPPDATA' } else { '/S' }
for ($i = 0; $i -lt 20 -and (Get-CimInstance Win32_Process -Filter "Name='msedgewebview2.exe' AND CommandLine LIKE '%app.onesync.desktop%'"); $i++) { Start-Sleep -Milliseconds 500 }
if (Test-Path "$installed\uninstall.exe") { Start-Process "$installed\uninstall.exe" -ArgumentList $option -Wait }
for ($i = 0; $i -lt 40 -and (Test-Path $installed); $i++) { Start-Sleep -Milliseconds 500 }
$left = @(@($installed, $entry, $menu, $sender) + $links | Where-Object { Test-Path $_ })
if (Test-Logon) { $left += "$run, OneSync" }
Write-Check 'uninstalling removes everything it added' (-not $left) ($left -join '; ')
if ($firstUse) { Write-Check 'also cache and window position, if wanted' (-not ($window | Where-Object { Test-Path $_ })) }
Write-Check 'but keeps settings and history' ((Test-Path "$g\data\settings.json") -and (Test-Path "$g\data\state.db"))
Write-Check 'personal settings were not touched' ($hadPersonal -eq (Test-Path $personal))

# Other programs of the developer may have entries next to this one.
Remove-Item $remembered -Recurse -Force -ErrorAction SilentlyContinue
$parent = Get-Item (Split-Path $remembered) -ErrorAction SilentlyContinue
if ($parent -and $parent.SubKeyCount + $parent.ValueCount -eq 0) { Remove-Item $parent.PSPath }
if ($firstUse) {
    Clear-Notifications (Split-Path $sender -Leaf)
    $window | Where-Object { Test-Path $_ } | ForEach-Object { cmd /c "rd /s /q `"$_`"" }
}
