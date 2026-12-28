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

# After ten days without a key. A job, a folder for others, and what still works.
& "$bin\onesync-keys.exe" --free-edition 9 $d
$o = Invoke-Cmd '-s docs'; Write-Check 'free edition: jobs run on the tenth day' ($LASTEXITCODE -eq 0) $o
& "$bin\onesync-keys.exe" --free-edition 10 $d
Clear-Copies; $o = Invoke-Cmd '-s docs'
Write-Check 'then they do not: code 2 and the reason' ($LASTEXITCODE -eq 2 -and $o -match '10 days of the free edition are over' -and -not (Test-Path "$g\Docs B\d.txt")) $o
$last = @(node "$PSScriptRoot\log.mjs" "$d\onesync-log.db")[-1]; Write-Check 'the reason is in the log as well' ($last -match '10 days of the free edition are over') $last
$o = Invoke-Cmd "--serve `"$g\Offered`" --port 48202"; Write-Check '--serve does not start either' ($LASTEXITCODE -eq 2 -and $o -match 'free edition are over') $o
$o = Invoke-Cmd '--list'; Write-Check '--list still works' ($LASTEXITCODE -eq 0 -and $o -match 'My Documents') $o
Remove-Item "$d\free-edition.txt"; $o = Invoke-Cmd '-s docs'; Write-Check 'deleting the record does not help' ($LASTEXITCODE -eq 2) $o
$key = "$(& "$bin\onesync-keys.exe" --this-computer 2>$null)"
if ($key) {
    Save-Text "$d\activation.txt" $key
    $o = Invoke-Cmd '-s docs'; Write-Check 'with an activation key, jobs run again' ($LASTEXITCODE -eq 0 -and (Test-Path "$g\Docs B\d.txt")) $o
} else { 'skip with an activation key: the private key of the developer is not on this computer' }

Save-Text "$d\settings.json" '{ damaged'
$o = Invoke-Cmd '--list'; Write-Check 'damaged settings: code 2, the file is left alone' ($LASTEXITCODE -eq 2 -and $o -match 'settings file is damaged' -and [IO.File]::ReadAllText("$d\settings.json") -eq '{ damaged') $o
