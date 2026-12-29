# onesync-cli.exe: options, exit codes and names, from PowerShell and from cmd.
. "$PSScriptRoot\common.ps1"
$cli = "$bin\onesync-cli.exe"
$g = "$work\console"
$d = "$g\data"
New-EmptyFolder $g
New-Item -ItemType Directory -Force $d, "$g\Docs A", "$g\Docs B", "$g\Pics A", "$g\Pics B", "$g\Slow A", "$g\Slow B" | Out-Null
[Console]::OutputEncoding = New-Object Text.UTF8Encoding $false
$foreign = -join [char[]](0x0986, 0x09AE, 0x09BE, 0x09B0, 0x20, 0x00FC, 0x6587)   # Bengali, German, Chinese
Save-Text "$g\Docs A\d.txt" 'd'
Save-Text "$g\Docs A\$foreign.txt" 'f'
Save-Text "$g\Pics A\p.txt" 'p'
$stop = @{ manual = 'stop'; auto = 'stop' }
Save-Profile $d @(
    @{ id = 'docs'; name = 'My Documents'; roots = @((Get-Root 'a' "$g\Docs A"), (Get-Root 'b' "$g\Docs B")) },
    @{ id = 'pics'; name = 'My Pictures'; roots = @((Get-Root 'c' "$g\Pics A"), (Get-Root 'd' "$g\Pics B")) },
    @{ id = 'slow'; name = $foreign; roots = @((Get-Root 'e' "$g\Slow A"), (Get-Root 'f' "$g\Slow B")) },
    @{ id = 'bad'; name = 'Broken'; source = 0; handling = @{ other_error = $stop; device_not_found = $stop }; roots = @((Get-Root 'g' "$g\none"), (Get-Root 'h' "$g\none2")) }
) @(@{ id = 'g1'; name = 'Nightly run'; jobs = @('docs', 'pics') })

function Clear-Copies {
    New-EmptyFolder "$g\Docs B", "$g\Pics B"
    Remove-Item "$d\state.db*" -Force -ErrorAction SilentlyContinue
}
function Test-Copies { (Test-Path "$g\Docs B\d.txt") -and (Test-Path "$g\Pics B\p.txt") }
# Exactly this command line, typed into cmd.
function Invoke-Cmd([string]$Arguments) {
    [IO.File]::WriteAllText("$g\line.cmd", "@`"$cli`" --data-dir `"$d`" $Arguments 2>&1`r`n@exit /b %errorlevel%`r`n", [Text.Encoding]::ASCII)
    (cmd /c "$g\line.cmd") -join "`n"
}

$o = (& $cli --version) -join ''; Write-Check '--version' ($LASTEXITCODE -eq 0 -and $o -match '^OneSync \d') $o
$o = (& $cli --help) -join "`n"; Write-Check '--help' ($LASTEXITCODE -eq 0 -and $o -match '--no-window' -and $o -match 'Exit codes') $o
$o = Invoke-Cmd ''; Write-Check 'nothing to do: help and code 1' ($LASTEXITCODE -eq 1 -and $o -match '--list') $o
$o = (& $cli --data-dir $d --list) -join "`n"; Write-Check '--list, foreign letters' ($LASTEXITCODE -eq 0 -and $o.Contains($foreign) -and $o -match 'group Nightly run: 2 jobs') $o
$o = Invoke-Cmd '-a "My Documents"'; Write-Check '-a counts and changes nothing' ($LASTEXITCODE -eq 0 -and $o -match 'My Documents: 2 new' -and -not (Get-ChildItem "$g\Docs B")) $o
$o = (& $cli --data-dir $d -s 'My Documents, My Pictures') -join "`n"; Write-Check 'PowerShell: "A, B"' ($LASTEXITCODE -eq 0 -and (Test-Copies)) $o
Write-Check 'foreign letters in a file name' (Test-Path "$g\Docs B\$foreign.txt")
Clear-Copies; $o = (& $cli --data-dir $d -s 'My Documents', 'My Pictures') -join "`n"; Write-Check 'PowerShell: "A","B"' ($LASTEXITCODE -eq 0 -and (Test-Copies)) $o
Clear-Copies; $o = Invoke-Cmd '-s "My Documents","My Pictures"'; Write-Check 'cmd: "A","B"' ($LASTEXITCODE -eq 0 -and (Test-Copies)) $o
Clear-Copies; $o = Invoke-Cmd '-s "My Documents", docs, pics'; Write-Check 'names and IDs mixed, one job twice' ($LASTEXITCODE -eq 0 -and (Test-Copies)) $o
Clear-Copies; $o = Invoke-Cmd '-sg "nightly RUN"'; Write-Check '-sg group, any case' ($LASTEXITCODE -eq 0 -and (Test-Copies)) $o
$o = Invoke-Cmd '-s Nope'; Write-Check 'unknown job: code 2 and its name' ($LASTEXITCODE -eq 2 -and $o -match 'no job named "Nope"') $o
$o = Invoke-Cmd '--frobnicate'; Write-Check 'unknown option: code 2' ($LASTEXITCODE -eq 2 -and $o -match 'Unknown option --frobnicate') $o
$o = Invoke-Cmd '-s'; Write-Check 'one of all jobs fails: code 1, the others are done' ($LASTEXITCODE -eq 1 -and $o -match 'Broken: Not found' -and $o -match 'Summary: job "My Pictures"; Files processed: \d+; Files copied: \d+; Bytes processed: [\d,]+; Bytes copied: [\d,]+\.(\n|$)') $o
$o = Invoke-Cmd '-s docs --quiet'; Write-Check '--quiet prints nothing' ($LASTEXITCODE -eq 0 -and -not $o) $o
$o = Invoke-Cmd "-s docs -lf `"$g`" -e -m"; Write-Check '-lf; -e and -m are accepted' ($LASTEXITCODE -eq 0 -and @(node "$PSScriptRoot\log.mjs" "$g\onesync-log.db") -contains 'Synchronizing finished, job: "My Documents"') $o

# Checking files: a changed byte, with the same size and time as before.
$o = Invoke-Cmd '--check docs'; Write-Check '--check: nothing found, code 0' ($LASTEXITCODE -eq 0 -and $o -match 'Checking files finished, job: "My Documents"; Files checked: 2;') $o
$time = (Get-Item "$g\Docs B\d.txt").LastWriteTimeUtc; Save-Text "$g\Docs B\d.txt" 'x'; (Get-Item "$g\Docs B\d.txt").LastWriteTimeUtc = $time
$o = Invoke-Cmd '-s docs'; Write-Check 'a synchronization does not notice the damage' ($LASTEXITCODE -eq 0 -and [IO.File]::ReadAllText("$g\Docs B\d.txt") -eq 'x') $o
$o = Invoke-Cmd '--check "My Documents"'; Write-Check '--check finds it, names the file and the folder, changes nothing: code 1' ($LASTEXITCODE -eq 1 -and $o -match '\\d\.txt: The contents have changed in .*Docs B' -and [IO.File]::ReadAllText("$g\Docs B\d.txt") -eq 'x') $o
Clear-Copies; $o = Invoke-Cmd '-s docs'

# Copies without a job.
New-Item -ItemType Directory -Force "$g\Tree\sub" | Out-Null
Save-Text "$g\Tree\one.txt" 'one'; Save-Text "$g\Tree\sub\two.txt" 'two'
$settings = [IO.File]::ReadAllText("$d\settings.json")
$o = Invoke-Cmd "--copy `"$g\Tree`" `"$g\Once\new folder`""; Write-Check '--copy: a folder with everything in it' ($LASTEXITCODE -eq 0 -and (Test-Path "$g\Once\new folder\one.txt") -and (Test-Path "$g\Once\new folder\sub\two.txt")) $o
$o = Invoke-Cmd "--copy `"$g\Tree\one.txt`" `"$g\Tree\backup`""; Write-Check '--copy: one file, into a folder beside it' ($LASTEXITCODE -eq 0 -and "$((Get-ChildItem "$g\Tree\backup" -Force).Name)" -eq 'one.txt') $o
Push-Location $g; $o = Invoke-Cmd '--copy Tree\sub Once\relative -s docs'; Pop-Location; Write-Check '--copy: relative paths, together with a job' ($LASTEXITCODE -eq 0 -and (Test-Path "$g\Once\relative\two.txt") -and $o -match 'Synchronizing finished, job: "My Documents"') $o
$o = Invoke-Cmd "--copy `"$g\Tree`" `"$g\Tree\sub\inside`""; Write-Check '--copy: a folder into itself is refused' ($LASTEXITCODE -eq 1 -and $o -match 'must not contain each other' -and -not (Test-Path "$g\Tree\sub\inside")) $o
$o = Invoke-Cmd "--copy `"$g\Tree`""; Write-Check '--copy with one path: code 2' ($LASTEXITCODE -eq 2 -and $o -match '--copy needs two paths') $o
$o = Invoke-Cmd "--copy `"$g\Tree\`" `"$g\Once\b`""; Write-Check '--copy: \ before the quotation mark is explained' ($LASTEXITCODE -eq 2 -and $o -match 'must not end with \\') $o
$o = Invoke-Cmd "--copy `"$g\nowhere`" `"$g\Once\c`""; Write-Check '--copy: the source does not exist: code 2' ($LASTEXITCODE -eq 2 -and $o -match 'Not found: .*nowhere' -and -not (Test-Path "$g\Once\c")) $o
$o = Invoke-Cmd '--list'; Write-Check '--copy leaves no job behind' ($o -notmatch 'Tree' -and [IO.File]::ReadAllText("$d\settings.json") -ceq $settings) $o

# Killed after 15 seconds, and then the same command again. What has arrived is written down every five seconds.
New-Item -ItemType Directory -Force "$g\slowly" | Out-Null
Save-Profile "$g\slowly" @() @() @{ transfers = @{ limit = @{ on = $true; kb_per_sec = 20480 } } }
$block = New-Object byte[] (8MB); $random = New-Object Random 5
$file = [IO.File]::Create("$g\Tree\sub\large.bin"); 1..50 | ForEach-Object { $random.NextBytes($block); $file.Write($block, 0, $block.Length) }; $file.Close()
function Copy-Large([long]$Until) {
    $p = Start-Process $cli -ArgumentList '--copy', "`"$g\Tree\sub`"", "`"$g\Once\large`"", '--data-dir', "`"$g\slowly`"" -PassThru -WindowStyle Hidden
    $null = $p.Handle
    $written = 0
    while (-not $p.HasExited -and $written -lt $Until) {
        $seen = (Get-CimInstance Win32_Process -Filter "ProcessId=$($p.Id)").WriteTransferCount
        if ($seen) { $written = $seen }
    }
    $ended = $p.HasExited
    if (-not $ended) { Stop-Process -Id $p.Id -Force }
    [void]$p.WaitForExit(5000)
    [pscustomobject]@{ Ended = $ended; Code = $p.ExitCode; Megabytes = [int]($written / 1MB) }
}
$first = Copy-Large 300MB
Write-Check '--copy: killed, the unfinished file does not have its name yet' (-not $first.Ended -and -not (Test-Path "$g\Once\large\large.bin")) $first
$second = Copy-Large ([long]::MaxValue)
$same = (Get-FileHash "$g\Once\large\large.bin").Hash -eq (Get-FileHash "$g\Tree\sub\large.bin").Hash
Write-Check '--copy: the same command continues it' ($second.Code -eq 0 -and $same -and $second.Megabytes -lt 300 -and -not (Get-ChildItem "$g\Once\large" -Filter *.onesync-tmp -Force)) "$first $second same: $same"
# A file that another program has locked comes from a shadow copy, which only administrators get.
$user = New-Object Security.Principal.WindowsPrincipal ([Security.Principal.WindowsIdentity]::GetCurrent())
if ($user.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    function Get-Shadows { @(Get-CimInstance Win32_ShadowCopy | ForEach-Object { $_.ID }) }
    function Wait-Until([scriptblock]$What) { for ($i = 0; $i -lt 300; $i++) { if (& $What) { return $true }; Start-Sleep -Milliseconds 200 }; $false }
    $before = Get-Shadows
    $hash = (Get-FileHash "$g\Tree\sub\large.bin").Hash
    (Get-Item "$g\Tree\sub\large.bin").CreationTime = (Get-Date).AddDays(-2)
    $lock = [IO.File]::Open("$g\Tree\sub\large.bin", 'Open', 'ReadWrite', 'None')
    try {
        $o = Invoke-Cmd "--copy `"$g\Tree\sub`" `"$g\Once\locked`""
        $arrived = (Test-Path "$g\Once\locked\large.bin") -and (Get-FileHash "$g\Once\locked\large.bin").Hash -eq $hash
        Write-Check 'a file that another program has locked is copied from a shadow copy' ($LASTEXITCODE -eq 0 -and $arrived -and $o -match 'read from a shadow copy: large.bin') $o
        Write-Check 'the shadow copy is gone afterwards' (Wait-Until { (Get-Shadows).Count -eq $before.Count }) "$(Get-Shadows)"
        $p = Start-Process $cli -ArgumentList '--copy', "`"$g\Tree\sub`"", "`"$g\Once\killed`"", '--data-dir', "`"$g\slowly`"" -PassThru -WindowStyle Hidden
        $null = $p.Handle
        $made = Wait-Until { (Get-Shadows).Count -gt $before.Count }
        if (-not $p.HasExited) { Stop-Process -Id $p.Id -Force }
        [void]$p.WaitForExit(5000)
        # Windows would keep it until the computer starts again.
        $left = (Get-Shadows).Count - $before.Count
        $null = & $cli --list --data-dir "$g\slowly"
        Write-Check 'if the program is killed, the next start removes it' ($made -and $left -eq 1 -and (Get-Shadows).Count -eq $before.Count) "made: $made, left: $left, now: $(Get-Shadows)"
    } finally { $lock.Close() }
} else { 'skip locked files: only administrators get shadow copies' }
New-EmptyFolder "$g\Once", "$g\Tree"

$mb = New-Object byte[] (1MB)
1..600 | ForEach-Object { [IO.File]::WriteAllBytes("$g\Slow A\$_.bin", $mb) }
$both = 1..2 | ForEach-Object {
    $p = Start-Process $cli -ArgumentList '-s', 'slow', '--data-dir', "`"$d`"" -PassThru -WindowStyle Hidden -RedirectStandardError "$g\e$_.txt" -RedirectStandardOutput "$g\o$_.txt"
    $null = $p.Handle
    $p
}
$both | ForEach-Object { $_.WaitForExit() }
$codes = ($both.ExitCode | Sort-Object) -join ','
$said = (Get-Content "$g\e1.txt", "$g\e2.txt" -Raw) -join ''
Write-Check 'started twice at once: one works, the other says why not' ($codes -eq '0,1' -and $said -match 'already running in another OneSync process') "$codes $said"
Write-Check 'all 600 files arrived' (@(Get-ChildItem "$g\Slow B" -File).Count -eq 600)

# Portable: a folder named OneSyncData next to the program is used by itself.
New-Item -ItemType Directory -Force "$g\stick\OneSyncData" | Out-Null
Copy-Item $cli "$g\stick"
Save-Profile "$g\stick\OneSyncData" @{ id = 'stick'; name = 'On the stick'; roots = @((Get-Root 'a' "$g\Docs A"), (Get-Root 'b' "$g\stick\copy")) }
$real = Get-Item "$env:APPDATA\OneSync" -ErrorAction SilentlyContinue | Select-Object LastWriteTime
$o = (& "$g\stick\onesync-cli.exe" -s) -join "`n"
Write-Check 'portable: settings and state stay next to the program' ($LASTEXITCODE -eq 0 -and $o -match 'Synchronizing finished, job: "On the stick"' -and (Test-Path "$g\stick\copy\d.txt") -and (Test-Path "$g\stick\OneSyncData\state.db")) $o
Write-Check 'portable: the personal settings folder is not touched' ("$real" -eq "$(Get-Item "$env:APPDATA\OneSync" -ErrorAction SilentlyContinue | Select-Object LastWriteTime)")

# A folder for other computers. Here, the job that uses it runs on the same one.
Save-Text "$g\Docs A\shared.txt" 'shared'
function Start-Offer([string]$Options) {
    $script:offer = Start-Process $cli "--serve `"$g\Offered`" --port 48202 --data-dir `"$g\offer`" $Options" -WindowStyle Hidden -PassThru -RedirectStandardOutput "$g\offer.txt" -RedirectStandardError "$g\offer-errors.txt"
    for ($i = 0; $i -lt 100 -and "$(Get-Content "$g\offer.txt" -Raw)" -notmatch 'Ctrl\+C'; $i++) { Start-Sleep -Milliseconds 100 }
    if ("$(Get-Content "$g\offer.txt" -Raw)" -match '[\w-]{70}') { $Matches[0] }
}
function Stop-Offer { if (-not $offer.HasExited) { Stop-Process -Id $offer.Id -Force; [void]$offer.WaitForExit(5000) } }
New-EmptyFolder "$g\Offered", "$g\client"
$code = Start-Offer ''
$far = @{ id = 'j'; location = @{ type = 'onesync'; host = '127.0.0.1'; port = 48202; folder = 'inside'; code = 'plain:' + [Convert]::ToBase64String([Text.Encoding]::ASCII.GetBytes($code)) } }
Save-Profile "$g\client" @{ id = 'far'; name = 'Far'; source = 0; handling = @{ network = $stop; access_denied = $stop; other_error = $stop }; roots = @((Get-Root 'i' "$g\Docs A"), $far) }
$o = (& $cli --data-dir "$g\client" -s Far) -join "`n"
Write-Check '--serve: files arrive in the offered folder' ($LASTEXITCODE -eq 0 -and [IO.File]::ReadAllText("$g\Offered\inside\shared.txt") -eq 'shared') "$o $(Get-Content "$g\offer.txt", "$g\offer-errors.txt" -Raw)"
Stop-Offer
$again = Start-Offer '--read-only'
Write-Check '--serve: the access code stays the same' ($code -and $again -ceq $code)
Save-Text "$g\Docs A\shared.txt" 'changed later'
$o = (& $cli --data-dir "$g\client" -s Far) -join "`n"
Write-Check '--serve --read-only: nothing changes there' ($LASTEXITCODE -eq 1 -and [IO.File]::ReadAllText("$g\Offered\inside\shared.txt") -eq 'shared') $o
Stop-Offer
$new = Start-Offer '--new-code'
$o = (& $cli --data-dir "$g\client" -s Far) -join "`n"
Write-Check '--serve --new-code: the old access code is refused' ($new -and $new -cne $code -and $LASTEXITCODE -eq 1) $o
Stop-Offer
$o = Invoke-Cmd '--serve'; Write-Check '--serve without a folder: code 2' ($LASTEXITCODE -eq 2) $o

# The Windows service, without setting one up. What the service does is the same with --daemon.
$o = Invoke-Cmd '--service status'; Write-Check '--service status: there is none, code 1' ($LASTEXITCODE -eq 1 -and $o -match 'not set up') $o
$o = Invoke-Cmd '--service'; Write-Check '--service without a word: code 2 and the words' ($LASTEXITCODE -eq 2 -and $o -match 'install, remove, start, stop, status') $o
$o = Invoke-Cmd '--service install --account'; Write-Check '--account without a name: code 2' ($LASTEXITCODE -eq 2 -and $o -match '--account') $o
$o = Invoke-Cmd '--service run'; Write-Check '--service run is only for Windows: code 2' ($LASTEXITCODE -eq 2 -and $o -match 'Only Windows') $o
$o = Invoke-Cmd '--service start'; Write-Check '--service start: there is none, code 2' ($LASTEXITCODE -eq 2 -and $o -match 'not set up') $o
$daemon = Start-Process $cli "--daemon --data-dir `"$g\client`"" -WindowStyle Hidden -PassThru
Start-Sleep 2
$o = (& $cli --daemon --data-dir "$g\client" 2>&1) -join "`n"
Write-Check 'a second --daemon with the same settings: code 2' ($LASTEXITCODE -eq 2 -and $o -match 'already works in the background') $o
Stop-Process -Id $daemon.Id -Force; [void]$daemon.WaitForExit(5000)

# After ten days without a key. A job, a folder for others, and what still works.
& "$bin\onesync-keys.exe" --free-edition 9 $d
$o = Invoke-Cmd '-s docs'; Write-Check 'free edition: jobs run on the tenth day' ($LASTEXITCODE -eq 0) $o
& "$bin\onesync-keys.exe" --free-edition 10 $d
Clear-Copies; $o = Invoke-Cmd '-s docs'
Write-Check 'then they do not: code 2 and the reason' ($LASTEXITCODE -eq 2 -and $o -match '10 days of the free edition are over' -and -not (Test-Path "$g\Docs B\d.txt")) $o
$last = @(node "$PSScriptRoot\log.mjs" "$d\onesync-log.db")[-1]; Write-Check 'the reason is in the log as well' ($last -match '10 days of the free edition are over') $last
$o = Invoke-Cmd "--serve `"$g\Offered`" --port 48202"; Write-Check '--serve does not start either' ($LASTEXITCODE -eq 2 -and $o -match 'free edition are over') $o
$o = Invoke-Cmd "--copy ""$g\Docs A"" ""$g\Once\free"""; Write-Check 'neither does --copy' ($LASTEXITCODE -eq 2 -and $o -match 'free edition are over' -and -not (Test-Path "$g\Once\free")) $o
$o = Invoke-Cmd '--list'; Write-Check '--list still works' ($LASTEXITCODE -eq 0 -and $o -match 'My Documents') $o
Remove-Item "$d\free-edition.txt"; $o = Invoke-Cmd '-s docs'; Write-Check 'deleting the record does not help' ($LASTEXITCODE -eq 2) $o
$key = "$(& "$bin\onesync-keys.exe" --this-computer 2>$null)"
if ($key) {
    Save-Text "$d\activation.txt" $key
    $o = Invoke-Cmd '-s docs'; Write-Check 'with an activation key, jobs run again' ($LASTEXITCODE -eq 0 -and (Test-Path "$g\Docs B\d.txt")) $o
} else { 'skip with an activation key: the private key of the developer is not on this computer' }

Save-Text "$d\settings.json" '{ damaged'
$o = Invoke-Cmd '--list'; Write-Check 'damaged settings: code 2, the file is left alone' ($LASTEXITCODE -eq 2 -and $o -match 'settings file is damaged' -and [IO.File]::ReadAllText("$d\settings.json") -eq '{ damaged') $o
