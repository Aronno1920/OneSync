# 100,000 files: times, memory and a comparison with robocopy. Then the same in the window.
. "$PSScriptRoot\common.ps1"
$g = "$work\large"
New-EmptyFolder $g
New-Item -ItemType Directory -Force "$g\data", "$g\A", "$g\B" | Out-Null
Save-Profile "$g\data" @{ id = 'large'; name = 'Large'; roots = @((Get-Root 'a' "$g\A"), (Get-Root 'b' "$g\B")) }
node "$PSScriptRoot\make-files.mjs" "$g\A" 1000 100
$cli = "$bin\onesync-cli.exe"
$data = "--data-dir `"$g\data`""
Measure-Run 'first analysis' $cli "-a $data" 0
Measure-Run 'copy everything' $cli "-s $data" 0
Measure-Run 'analysis without changes' $cli "-a $data" 0
Measure-Run 'robocopy /MT:4 for comparison' 'robocopy.exe' "`"$g\A`" `"$g\R`" /E /MT:4 /NFL /NDL /NJH /NP" 1

New-EmptyFolder "$window\data"
New-Item -ItemType Directory -Force "$g\Empty", "$window\shots" | Out-Null
Save-Profile "$window\data" @{ id = 'many'; name = '100,000 files'; roots = @((Get-Root 'a' "$g\A"), (Get-Root 'b' "$g\Empty")) }
$p = Start-TestApp '-m'
Invoke-WindowScript '5-many-files'
Stop-TestApp $p
