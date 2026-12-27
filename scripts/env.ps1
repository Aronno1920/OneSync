# Dot-source this file to put the project-local toolchain on PATH for the current shell only.
#   . .\scripts\env.ps1
$root = Split-Path -Parent $PSScriptRoot
$env:RUSTUP_HOME = "$root\.toolchain\rustup"
$env:CARGO_HOME  = "$root\.toolchain\cargo"
$env:PATH = "$root\.toolchain\cargo\bin;$root\.toolchain\mingw\mingw64\bin;$env:PATH"
