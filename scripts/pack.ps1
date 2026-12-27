# Packs the whole project into bridge-source.tar.gz, to carry it to another computer without GitHub.
#   powershell -ExecutionPolicy Bypass -File scripts\pack.ps1
# Unpack it there and run scripts/install.sh or scripts/release.sh (Mac), or the .ps1 ones (Windows).
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$out = Join-Path $root 'bridge-source.tar.gz'
$tar = "$env:SystemRoot\System32\tar.exe"

if ((Test-Path (Join-Path $root '.git')) -and (Get-Command git -ErrorAction Ignore)) {
    # Every project file, also new ones that are not committed yet. Builds and archives are ignored.
    $files = git -C $root -c core.quotepath=off ls-files --cached --others --exclude-standard | Where-Object { Test-Path -LiteralPath (Join-Path $root $_) }
    $list = [IO.Path]::GetTempFileName()
    [IO.File]::WriteAllLines($list, [string[]]$files)
    & $tar -czf $out -C $root -T $list
    $failed = $LASTEXITCODE -ne 0
    Remove-Item $list
} else {
    & $tar -czf $out -C $root --exclude ./target --exclude ./target-mac --exclude ./dist --exclude ./.git --exclude '*.tar.gz' --exclude '*.zip' --exclude '*.log' .
    $failed = $LASTEXITCODE -ne 0
}
if ($failed) { exit 1 }
Write-Host "Created $out ($([math]::Round((Get-Item $out).Length / 1KB)) KB, $(@(& $tar -tzf $out | Where-Object { $_ -notmatch '/$' }).Count) files)"
