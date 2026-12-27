# Packs the source code into bridge-source.tar.gz, to carry it to the Mac.
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$out = Join-Path $root 'bridge-source.tar.gz'
& "$env:SystemRoot\System32\tar.exe" -czf $out -C $root Cargo.toml Cargo.lock README.md LICENSE src THIRD-PARTY.txt .cargo scripts docs
if ($LASTEXITCODE -ne 0) { exit 1 }
Write-Host "Created $out"
