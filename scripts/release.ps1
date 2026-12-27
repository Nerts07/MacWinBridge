# Builds the Windows download: dist\Bridge-<version>-windows-x64.zip
#   powershell -ExecutionPolicy Bypass -File scripts\release.ps1
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$version = [regex]::Match((Get-Content (Join-Path $root 'Cargo.toml') -Raw), '(?m)^version = "(.+?)"').Groups[1].Value
$name = "Bridge-$version-windows-x64"
$dist = Join-Path $root 'dist'
$folder = Join-Path $dist $name

# Compilers write file paths into programs. These options keep the user name out of them.
$flags = @('-Ctarget-feature=+crt-static', "--remap-path-prefix=$env:USERPROFILE=~", "--remap-path-prefix=$root=bridge")
$env:CARGO_ENCODED_RUSTFLAGS = $flags -join [char]0x1f
Push-Location $root
try { cargo build --release --locked --target-dir target\dist } finally { Pop-Location; $env:CARGO_ENCODED_RUSTFLAGS = $null }
if ($LASTEXITCODE -ne 0) { exit 1 }

if (Test-Path $folder) { Remove-Item -Recurse -Force $folder }
New-Item -ItemType Directory -Force $folder | Out-Null
Copy-Item (Join-Path $root 'target\dist\release\bridge.exe'), (Join-Path $root 'target\dist\release\bridgew.exe'), (Join-Path $PSScriptRoot 'install.ps1'), (Join-Path $PSScriptRoot 'package\install.cmd'), (Join-Path $root 'THIRD-PARTY.txt') $folder
Copy-Item (Join-Path $PSScriptRoot 'package\README-windows.txt') (Join-Path $folder 'README.txt')
if (Test-Path (Join-Path $root 'LICENSE')) { Copy-Item (Join-Path $root 'LICENSE') (Join-Path $folder 'LICENSE.txt') }

# No personal path may slip through.
foreach ($f in 'bridge.exe', 'bridgew.exe') {
    $text = [Text.Encoding]::GetEncoding(28591).GetString([IO.File]::ReadAllBytes((Join-Path $folder $f)))
    # Only whole paths count. A short name such as "max" also occurs in ordinary words.
    if ($text.Contains("$env:USERPROFILE\")) { throw "$f contains paths with your user name" }
}

$zip = Join-Path $dist "$name.zip"
if (Test-Path $zip) { Remove-Item $zip }
& "$env:SystemRoot\System32\tar.exe" -a -cf $zip -C $dist $name
if ($LASTEXITCODE -ne 0) { exit 1 }
$hash = (Get-FileHash $zip -Algorithm SHA256).Hash.ToLower()
[IO.File]::WriteAllText("$zip.sha256", "$hash  $name.zip`n")
Write-Host "Created $zip"
Write-Host "SHA-256 $hash"
