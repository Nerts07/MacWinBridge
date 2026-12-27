# Installs Bridge for the current user. Run again to update.
# From a download it uses the finished program next to it; in the source folder it builds first:
#   powershell -ExecutionPolicy Bypass -File scripts\install.ps1
param(
    [string]$Destination = (Join-Path $env:USERPROFILE '.bridge\bin'),
    # Only copy the program: no PATH, no start at login.
    [switch]$FilesOnly
)
$ErrorActionPreference = 'Stop'

if (Test-Path (Join-Path $PSScriptRoot 'bridge.exe')) {
    $from = $PSScriptRoot
} else {
    $root = Split-Path -Parent $PSScriptRoot
    if (-not (Get-Command cargo -ErrorAction Ignore)) {
        Write-Host 'Rust is missing. Install it from https://rustup.rs, open a new terminal and run this again.'
        exit 1
    }
    Write-Host 'Building (a few minutes the first time)...'
    Push-Location $root # For the settings in .cargo
    try { cargo build --release } finally { Pop-Location }
    if ($LASTEXITCODE -ne 0) { exit 1 }
    $from = Join-Path $root 'target\release'
}

# A running program cannot be replaced.
$installed = Join-Path $Destination 'bridge.exe'
if (Test-Path $installed) { & $installed stop }

New-Item -ItemType Directory -Force $Destination | Out-Null
foreach ($f in 'bridge.exe', 'bridgew.exe') {
    Copy-Item (Join-Path $from $f) $Destination -Force
    # Otherwise Windows would ask about the download at every login.
    Unblock-File (Join-Path $Destination $f)
}
if ($FilesOnly) {
    Write-Host "Copied to $Destination"
    exit 0
}

# Through the registry, because the simpler way would destroy entries like %USERPROFILE%\bin.
$key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment', $true)
$path = [string]$key.GetValue('Path', '', 'DoNotExpandEnvironmentNames')
if (($path -split ';') -notcontains $Destination) {
    $kind = if ($key.GetValueNames() -contains 'Path') { $key.GetValueKind('Path') } else { 'ExpandString' }
    $key.SetValue('Path', ($path.TrimEnd(';') + ';' + $Destination).TrimStart(';'), $kind)
    # Setting any variable this way makes Windows tell running programs about the change.
    [Environment]::SetEnvironmentVariable('BRIDGE_INSTALL', $null, 'User')
    Write-Host "Added $Destination to your PATH."
}
$key.Close()

& $installed autostart on
Write-Host ''
Write-Host 'Installed. Open a NEW terminal and run:  bridge pair'
Write-Host 'Bridge starts at login; `bridge autostart off` changes that.'
