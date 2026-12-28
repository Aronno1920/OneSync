# Makes an activation key for OneSync Pro. For the developer only.
#   powershell -ExecutionPolicy Bypass -File scripts\activation-key.ps1 <Computer Hardware ID>
# The customer finds the ID under Help > Pro activation. Without an ID, all options are shown.
# The program that makes the keys is kept next to the private key. So this still works after
# ".toolchain" and "target" have been deleted. It is only built if it is missing, or older than
# the sources that decide which keys are valid.
$root = Split-Path $PSScriptRoot -Parent
$program = "$env:APPDATA\OneSync-keys\onesync-keys.exe"
$sources = "$root\crates\onesync-keys\src\main.rs", "$root\crates\onesync-core\src\activation.rs"
$isCurrent = (Test-Path $program) -and -not (Get-Item $sources | Where-Object { $_.LastWriteTime -gt (Get-Item $program).LastWriteTime })
if (-not $isCurrent -and (Test-Path "$root\.toolchain\cargo\bin\cargo.exe")) {
    Write-Host 'Building the program that makes keys. This can take a few minutes...'
    . "$PSScriptRoot\env.ps1"
    Remove-Item Env:CARGO_TARGET_DIR -ErrorAction SilentlyContinue
    # Through cmd, because Windows PowerShell takes progress messages for errors.
    cmd /c "cargo build --quiet --release --locked --manifest-path `"$root\Cargo.toml`" -p onesync-keys 2>&1"
    if ($LASTEXITCODE -ne 0) { Write-Host 'FAILED: could not build the program that makes keys'; exit $LASTEXITCODE }
    New-Item -ItemType Directory -Force (Split-Path $program) | Out-Null
    Copy-Item "$root\target\release\onesync-keys.exe" $program -Force
}
if (-not (Test-Path $program)) { Write-Host "FAILED: $program is missing. Set up .toolchain as described in README.md, then it is built."; exit 1 }
& $program @args
exit $LASTEXITCODE
