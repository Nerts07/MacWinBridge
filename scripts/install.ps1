# Builds Bridge and installs it for the current user. Run again to update.
#   powershell -ExecutionPolicy Bypass -File scripts\install.ps1
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$bin = Join-Path $env:USERPROFILE '.bridge\bin'

if (-not (Get-Command cargo -ErrorAction Ignore)) {
    Write-Host 'Rust is missing. Install it from https://rustup.rs, open a new terminal and run this again.'
    exit 1
}

Write-Host 'Building (a few minutes the first time)...'
cargo build --release --manifest-path (Join-Path $root 'Cargo.toml')
if ($LASTEXITCODE -ne 0) { exit 1 }

# A running program cannot be replaced.
$installed = Join-Path $bin 'bridge.exe'
if (Test-Path $installed) { & $installed stop }

New-Item -ItemType Directory -Force $bin | Out-Null
foreach ($f in 'bridge.exe', 'bridgew.exe') {
    Copy-Item (Join-Path $root "target\release\$f") $bin -Force
}

# Through the registry, because the simpler way would destroy entries like %USERPROFILE%\bin.
$key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment', $true)
$path = [string]$key.GetValue('Path', '', 'DoNotExpandEnvironmentNames')
if (($path -split ';') -notcontains $bin) {
    $kind = if ($key.GetValueNames() -contains 'Path') { $key.GetValueKind('Path') } else { 'ExpandString' }
    $key.SetValue('Path', ($path.TrimEnd(';') + ';' + $bin).TrimStart(';'), $kind)
    # Setting any variable this way makes Windows tell running programs about the change.
    [Environment]::SetEnvironmentVariable('BRIDGE_INSTALL', $null, 'User')
    Write-Host "Added $bin to your PATH."
}
$key.Close()

& $installed autostart on
Write-Host ''
Write-Host 'Installed. Open a NEW terminal and run:  bridge pair'
Write-Host 'Bridge starts at login; `bridge autostart off` changes that.'
