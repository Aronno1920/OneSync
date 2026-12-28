# Builds everything people need to run OneSync into the folder "dist":
#   dist\OneSync\                     the program, ready to run without installation
#   dist\OneSync_<version>_x64-setup.exe   the installer, for all users of a computer
# Usage: powershell -ExecutionPolicy Bypass -File scripts\build-release.ps1
$root = Split-Path $PSScriptRoot -Parent
. "$PSScriptRoot\env.ps1"
Remove-Item Env:TAURI_CONFIG -ErrorAction SilentlyContinue   # only used by automated tests
Remove-Item Env:ONESYNC_TEST_COPY -ErrorAction SilentlyContinue   # as above
Remove-Item Env:CARGO_TARGET_DIR -ErrorAction SilentlyContinue

function Invoke-Step([string]$Title, [string]$Folder, [string]$Command) {
    Write-Host "== $Title"
    Push-Location $Folder
    # Through cmd, because Windows PowerShell takes progress messages for errors.
    cmd /c "$Command 2>&1"
    $code = $LASTEXITCODE
    Pop-Location
    if ($code -ne 0) { Write-Host "FAILED: $Title (exit code $code)"; exit $code }
}

Invoke-Step 'Console program' $root 'cargo build --release --locked -p onesync-cli'
Invoke-Step 'Desktop program and installer' "$root\crates\onesync-app" 'cargo tauri build --config tauri.installer.json -- --locked'

$release = "$root\target\release"
$portable = "$root\dist\OneSync"
# Installers of older versions may still be in the build folder. Those in "dist" stay as they are.
$version = (Get-Content "$root\crates\onesync-app\tauri.conf.json" -Raw | ConvertFrom-Json).version
New-Item -ItemType Directory -Force $portable | Out-Null
try {
    foreach ($f in 'OneSync.exe', 'onesync-cli.exe', 'WebView2Loader.dll') {
        Copy-Item "$release\$f" $portable -Force -ErrorAction Stop
    }
    Copy-Item "$root\docs\user-guide.html" $portable -Force -ErrorAction Stop
    Copy-Item "$release\bundle\nsis\*_$($version)_*-setup.exe" "$root\dist" -Force -ErrorAction Stop
} catch {
    Write-Host "FAILED: $($_.Exception.Message) Is OneSync still running from the dist folder?"
    exit 1
}
Write-Host '== Ready'
Get-ChildItem "$root\dist" -Recurse -File | ForEach-Object { '{0,10:N1} MB  {1}' -f ($_.Length / 1MB), $_.FullName }