# One file of 5 GB: copied, then killed while it is being replaced, then finished by the next
# start. Needs 20 GB of free space and removes its files at the end. Takes about four minutes.
. "$PSScriptRoot\common.ps1"
$g = "$work\big"
New-EmptyFolder $g
New-Item -ItemType Directory -Force "$g\data", "$g\A", "$g\B" | Out-Null
Save-Profile "$g\data" @{ id = 'big'; name = 'Big'; roots = @((Get-Root 'a' "$g\A"), (Get-Root 'b' "$g\B")) }
$cli = "$bin\onesync-cli.exe"
$sync = "-s --data-dir `"$g\data`""

# Random data with a number in each block, so that a part in the wrong place is noticed.
function New-BigFile([int]$Seed) {
    $block = New-Object byte[] 16MB
    (New-Object Random $Seed).NextBytes($block)
    $file = [IO.File]::Create("$g\A\big.bin")
    for ($n = 0; $n -lt 5GB / 16MB; $n++) {
        [BitConverter]::GetBytes([long]$n).CopyTo($block, 0)
        $file.Write($block, 0, $block.Length)
    }
    $file.Close()
}
function Get-Sum([string]$Path) { (Get-FileHash -LiteralPath $Path -Algorithm MD5).Hash }
function Get-Unfinished { @(Get-ChildItem "$g\B" -Recurse -Force -Filter *.onesync-tmp) }

New-BigFile 1
$first = Get-Sum "$g\A\big.bin"
Measure-Run 'copy 5 GB' $cli $sync 0
Write-Check 'the copy is identical' ((Get-Sum "$g\B\big.bin") -eq $first)
Measure-Run 'robocopy for comparison' 'robocopy.exe' "`"$g\A`" `"$g\R`" /NFL /NDL /NJH /NP" 1
Remove-Item "$g\R" -Recurse -Force

New-BigFile 2
$second = Get-Sum "$g\A\big.bin"
$p = Start-Process $cli -ArgumentList $sync -PassThru -WindowStyle Hidden
$null = $p.Handle
# Goes by what has been written, because the speed of a disk changes from one minute to the next.
while (-not $p.HasExited -and (Get-CimInstance Win32_Process -Filter "ProcessId=$($p.Id)").WriteTransferCount -lt 1GB) { }
$running = -not $p.HasExited
Stop-TestApp $p
$unfinished = (Get-Unfinished).Count
Write-Check 'killed in the middle of the copy' ($running -and $unfinished -eq 1) "running $running, unfinished copies $unfinished"
Write-Check 'the old version is still in place' ((Get-Sum "$g\B\big.bin") -eq $first)
Measure-Run 'next start' $cli $sync 0
Write-Check 'the new version is complete' ((Get-Sum "$g\B\big.bin") -eq $second)
$kept = @(Get-ChildItem "$g\B\_ONESYNC\Versioning\Modified" -Recurse -Force -File)
Write-Check 'the old version was kept' ($kept.Count -eq 1 -and (Get-Sum $kept[0].FullName) -eq $first)
Write-Check 'the unfinished copy was removed' ((Get-Unfinished).Count -eq 0)
New-EmptyFolder $g
