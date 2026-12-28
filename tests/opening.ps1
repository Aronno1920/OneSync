# How OneSync opens: first the splash screen, then the window. It has to be maximized on the free
# part of the screen and complete from the first moment, whatever happened to it before.
#   powershell -ExecutionPolicy Bypass -File tests\opening.ps1 [-SkipBuild]
#
# Builds a copy with a name of its own, so OneSync may be installed and in use on this computer.
# release.ps1 checks the finished program with the same functions. The window comes to the front
# many times, and for some seconds the free part of the screen is smaller. So do not use the
# computer in the meantime, but keep the window of Remote Desktop open: it takes about two minutes.
# Without a screen, three of the checks are left out.
#
# -SkipBuild  uses the copy from last time
param([switch]$SkipBuild)
. "$PSScriptRoot\common.ps1"
Add-Type -AssemblyName System.Drawing
$native = [OneSyncTest.Native]
$g = "$work\opening"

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

# Windows draws nothing while the window of Remote Desktop is minimized.
function Test-Drawn {
    $picture = New-Object Drawing.Bitmap 1, 1
    $draw = [Drawing.Graphics]::FromImage($picture)
    try { $draw.CopyFromScreen(0, 0, 0, 0, $picture.Size); $true } catch { $false } finally { $draw.Dispose(); $picture.Dispose() }
}

# A start, step by step: first the splash screen, then the window.
function Test-Splash([string]$Folder) {
    $clock = [Diagnostics.Stopwatch]::StartNew()
    $script:p = Start-Process "$Folder\OneSync.exe" -PassThru
    $null = $p.Handle
    $native::Watch($p.Id)
    function Test-Main { $native::Visible($native::WindowOf($p.Id, 'OneSync')) }
    do { $splash = $native::SplashOf($p.Id); $opened = $clock.ElapsedMilliseconds } while ($splash -eq [IntPtr]::Zero -and $opened -lt 10000)
    Write-Check "the splash screen appears after $opened ms, before the window" ($opened -lt 4000 -and -not (Test-Main))
    Write-Check 'it is small, in the middle of the screen and does not take the focus' ($native::SmallInMiddle($splash) -and -not $native::InFront($splash)) ($native::Place($splash))
    $screen = $native::HasScreen()
    if ($screen -and (Test-Drawn)) {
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
    Start-Sleep 1
    $flaws = $native::Watched()
    Write-Check 'from the first moment, the window is maximized and its page fills it' (-not $flaws) $flaws
    Stop-TestApp $p
}

# The window as people get it. With settings of its own, but without --data-dir, so that a second
# start brings the first one to the front.
function Test-Window([string]$Folder, [string]$Id) {
    New-EmptyFolder "$g\roaming"
    New-Item -ItemType Directory -Force "$g\roaming\OneSync" | Out-Null
    $mine = $env:APPDATA
    $env:APPDATA = "$g\roaming"
    $place = "$mine\$Id\.window-state.json"    # Windows knows this folder without the variable
    $before = if (Test-Path $place) { Get-Content $place -Raw }
    $script:p = $null; $script:h = [IntPtr]::Zero; $script:splash = $false; $script:flaws = @(); $script:behind = 0
    # For the window, less space is the same as a smaller screen.
    $free = $native::Free()
    function Set-Free([double]$Part) {
        $native::SetFree($free[0], $free[1], $free[0] + [int](($free[2] - $free[0]) * $Part), $free[1] + [int](($free[3] - $free[1]) * $Part))
    }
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
        if (-not $Hidden) { $native::Watch($script:p.Id) }
        for ($i = 0; $i -lt 1000; $i++) {
            Wait-Program $script:p 20
            $script:h = $native::WindowOf($script:p.Id, 'OneSync')
            if ($script:h -ne [IntPtr]::Zero -and ($Hidden -or $native::Visible($script:h))) { break }
        }
        Wait-Program $script:p $Then
        if (-not $Hidden) { $script:flaws += @($native::Watched() | Where-Object { $_ }) }
    }
    # Starting OneSync again opens the window that exists already, like a click on its icon next to the clock.
    function Open-Window {
        $seen = $native::Visible($script:h) -and -not $native::Minimized($script:h)
        if (-not $seen) { $native::Watch($script:p.Id) }
        $second = Start-Process "$Folder\OneSync.exe" -PassThru
        Wait-Program $second 15000
        Stop-TestApp $second
        for ($i = 0; $i -lt 200 -and (-not $native::Visible($script:h) -or $native::Minimized($script:h)); $i++) { Start-Sleep -Milliseconds 100 }
        Start-Sleep 1
        if (-not $seen) { $script:flaws += @($native::Watched() | Where-Object { $_ }) }
        if (-not $native::InFront($script:h)) { $script:behind++ }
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
        Write-Check 'made smaller, minimized and opened again, it is maximized' ($native::Fills($h)) ($native::Place($h))
        $native::Restore($h); Start-Sleep 1
        Write-Check 'restoring it brings back that size' ($native::Place($h) -eq '130,90,1000,700') ($native::Place($h))
        Open-Window
        Write-Check 'opened again while it is visible, it is maximized' ($native::Fills($h)) ($native::Place($h))
        $native::Restore($h); Start-Sleep 1
        $native::Close($h); Start-Sleep 1
        $hidden = -not $native::Visible($h)
        Open-Window
        Write-Check 'also after closing it to the notification area' ($hidden -and $native::Visible($h) -and $native::Fills($h)) "hidden $hidden, $($native::Place($h))"
        $native::Restore($h); Start-Sleep 1; $native::Minimize($h); Start-Sleep 1; $native::Close($h); Start-Sleep 1
        $hidden = -not $native::Visible($h)
        Open-Window
        Write-Check 'and if it was minimized then' ($hidden -and $native::Visible($h) -and $native::Fills($h)) "hidden $hidden, $($native::Place($h))"

        # With several starts at once, one must not get into the middle of another.
        $kept = foreach ($n in 1..3) {
            $native::Restore($h); Start-Sleep 1; $native::Close($h); Start-Sleep 1
            $more = 1..4 | ForEach-Object { Start-Process "$Folder\OneSync.exe" -PassThru }
            Open-Window
            $more | ForEach-Object { [void]$_.WaitForExit(15000); Stop-TestApp $_ }
            $filled = $native::Fills($h)
            $native::Restore($h); Start-Sleep 1
            "$filled $($native::Place($h))"
        }
        Write-Check 'opened by five starts at once, it is maximized and does not forget its size' (@($kept | Where-Object { $_ -ne 'True 130,90,1000,700' }).Count -eq 0) ($kept -join '; ')
        Open-Window

        # Windows and other programs can leave it maximized with a size that is no longer right.
        $native::Move($h, $free[0], $free[1], 1000, 700); Start-Sleep 1
        $wrong = $native::Place($h)
        Open-Window
        Write-Check 'maximized with the size of another screen, it gets that of its own' ($wrong.StartsWith('max') -and $native::Fills($h)) "$wrong, $($native::Place($h))"
        Set-Free 0.7
        Open-Window
        $adapted = $native::Fills($h)
        $native::Close($h); Start-Sleep 1
        Set-Free 1
        Open-Window
        Write-Check 'if the screen gets smaller and larger again, it adapts' ($adapted -and $native::Fills($h)) "smaller $adapted, larger $($native::Place($h))"
        Stop-TestApp $p

        Save-Profile "$g\roaming\OneSync" @() @() @{ close_to_tray = $false }
        Start-Window
        $native::Restore($h); Start-Sleep 1; $native::Move($h, 140, 80, 1040, 720); Start-Sleep 1
        Exit-Window
        Write-Check 'closing the window can end the program' ($p.HasExited -and $p.ExitCode -eq 0)
        # Sessions in which nobody restores the window must not make it forget the place.
        foreach ($case in @{ name = 'started again, it is maximized'; part = 1 }, @{ name = 'on a smaller screen as well'; part = 0.7 }) {
            Set-Free $case.part
            Start-Window
            $first = $native::Fills($h)
            Exit-Window
            Write-Check $case.name ($first -and $p.HasExited)
        }
        Set-Free 1
        Start-Window
        $native::Restore($h); Start-Sleep 1
        Write-Check 'restoring brings back the last size and position' ($native::Place($h) -eq '140,80,1040,720') ($native::Place($h))
        $native::Maximize($h); Start-Sleep 1
        Write-Check 'and it can be maximized again' ($native::Fills($h)) ($native::Place($h))
        Exit-Window
        $kept = Get-Content $place -Raw
        Write-Check 'they are kept in a file' ($kept -match '^\[\d+(,\d+){3}\]$') $kept
        foreach ($case in @{ name = 'if their screen is no longer there'; text = '[9000,9000,10000,9700]' },
            @{ name = 'if they are much too small'; text = '[10,10,60,40]' }, @{ name = 'if nobody can read them'; text = 'nonsense' }) {
            Save-Text $place $case.text
            Start-Window
            $first = $native::Fills($h)
            $native::Restore($h); Start-Sleep 1
            $width, $height = ($native::Place($h) -split ',')[2, 3] | ForEach-Object { [int]$_ }
            $usable = $native::OnScreen($h) -and $width -ge 860 -and $height -ge 560
            Write-Check "$($case.name), it starts maximized and can be restored to a usable size" ($first -and $usable) "maximized $first, $($native::Place($h))"
            Exit-Window
        }
        Write-Check 'whenever it appeared, it was complete from the first moment' (-not $flaws) ($flaws -join '; ')
        if ($native::HasScreen()) { Write-Check 'and whenever it was opened again, it came to the front' ($behind -eq 0) "$behind times not" } else { "skip and it came to the front: $noScreen" }
    } finally {
        Set-Free 1
        Stop-TestApp $p
        $env:APPDATA = $mine
        if ($before) { Save-Text $place $before }
    }
}

if ($MyInvocation.InvocationName -eq '.') { return }    # release.ps1 only needs the functions

$copy = 'app.onesync.opening'
if (Get-Process OneSync -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq "$g\bin\OneSync.exe" }) {
    'FAIL a copy is still running. End it first.'; exit 1
}
if (-not $SkipBuild) {
    . "$root\scripts\env.ps1"
    Set-Location $root
    $env:CARGO_TERM_COLOR = 'never'
    $env:TAURI_CONFIG = '{"identifier":"' + $copy + '"}'
    $env:ONESYNC_TEST_COPY = 'yes'   # it does not use up the days of the free edition on this computer
    $build = cmd /c "cargo build --release --target-dir target\tests\build -p onesync-app --features tauri/custom-protocol 2>&1"
    $failed = $LASTEXITCODE -ne 0
    Remove-Item Env:TAURI_CONFIG, Env:ONESYNC_TEST_COPY
    if ($failed) { $build | Select-Object -Last 40; 'FAIL build'; exit 1 }
    New-Item -ItemType Directory -Force "$g\bin" | Out-Null
    foreach ($f in 'OneSync.exe', 'WebView2Loader.dll') { Copy-Item "$work\build\release\$f" "$g\bin" -Force }
}
Test-Window "$g\bin" $copy
Remove-Traces $copy
