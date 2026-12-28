# Changing the language, keeping it between starts, and a walk through every window in one or more
# languages. "qps-ploc" is an artificial language that makes texts longer and shows which ones
# do not come from the files in "locales".
#   languages.ps1            walks through the artificial language only
#   languages.ps1 -All       walks through all languages as well (takes more than an hour)
#   languages.ps1 [codes]    walks through these languages and does nothing else
param([string[]]$Codes, [switch]$All)
. "$PSScriptRoot\common.ps1"
$cli = "$bin\onesync-cli.exe"

function Invoke-Window([string]$Script) {
    $p = Start-TestApp '-m'
    try { Invoke-WindowScript $Script } finally { Stop-TestApp $p }
}
function Get-Texts([string]$Code) {
    $texts = [IO.File]::ReadAllText("$root\locales\$Code.json") | ConvertFrom-Json
    # The file of a region contains only what differs from the general language.
    if (-not $texts.'cli.title') {
        $general = Get-Texts ($Code -replace '-.*')
        foreach ($p in $texts.PSObject.Properties) { $general | Add-Member $p.Name $p.Value -Force }
        $texts = $general
    }
    $texts
}

if (-not $Codes) {
    $Codes = @('qps-ploc')
    if ($All) { $Codes += Get-ChildItem "$root\locales\*.json" | ForEach-Object BaseName | Where-Object { $_ -ne 'en' } }

    '-- choose a language'
    Reset-WindowFolders
    Invoke-Window '7-language'
    '-- start again'
    Invoke-Window '8-language-kept'

    '-- the console program uses the same setting'
    [Console]::OutputEncoding = New-Object Text.UTF8Encoding $false
    foreach ($c in (Get-ChildItem "$root\locales\*.json").BaseName) {
        $data = "$work\console-$c"
        New-EmptyFolder $data
        Save-Profile $data @() @() @{ language = $c }
        $help = (& $cli --data-dir $data --help) -join "`n"
        $texts = Get-Texts $c
        Write-Check "--help in $($texts.'language.name')" ($LASTEXITCODE -eq 0 -and $help.Contains($texts.'cli.title') -and $help.Contains($texts.'cli.option.s')) $help
        $list = (& $cli --data-dir $data -s Nope 2>&1 | ForEach-Object { "$_" }) -join "`n"
        Write-Check "an error in $($texts.'language.name')" ($LASTEXITCODE -eq 2 -and $list.Contains($texts.'error.no_job'.Replace('{name}', 'Nope'))) $list
    }
}

$hour = @{ hour = (Get-Date).AddHours(-2).Hour; minute = 0; weekdays = @(0, 2, 4) }   # not now
foreach ($c in $Codes) {
    "-- every window: $c"
    Reset-WindowFolders
    Save-Profile "$window\data" @(
        @{
            id = 'docs'; name = 'Documents'; roots = @((Get-Root 'a' "$window\A"), (Get-Root 'b' "$window\B"))
            include = @(@{ pattern = '*' }); automation = @{ at_time = $hour; on_exit = $true }
            exclude = @(
                @{ pattern = '*.bak'; apply_to = 'files'; on_deleted = $false; modified_within_min = 90; min_size = 1536; attributes = @{ hidden = 'set'; system = 'unset' } },
                @{ pattern = '\Backup' })
        },
        @{ id = 'pics'; name = 'Pictures'; roots = @((Get-Root 'c' "$window\nowhere"), @{ id = 'd'; location = @{ type = 'removable'; path = '\Pictures'; serial = '1234-ABCD'; label = 'Backup' } }) }
    ) @(@{ id = 'g'; name = 'Nightly'; jobs = @('docs') }) @{ language = $c }
    $env:ONESYNC_LANGUAGE = $c
    Invoke-Window '9-every-text'
}
