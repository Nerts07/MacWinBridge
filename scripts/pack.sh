#!/bin/sh
# Packs the whole project into bridge-source.tar.gz, to carry it to another computer without GitHub.
#   sh scripts/pack.sh
# Unpack it there and run scripts/install.sh or scripts/release.sh (Mac), or the .ps1 ones (Windows).
set -eu
cd "$(dirname "$0")/.."
OUT=bridge-source.tar.gz
# Keeps the Mac's tar from adding a hidden "._" twin of every file.
export COPYFILE_DISABLE=1

if [ -d .git ] && command -v git >/dev/null; then
    # Every project file, also new ones that are not committed yet. Builds and archives are ignored.
    LIST=$(mktemp)
    trap 'rm -f "$LIST"' EXIT
    git -c core.quotepath=off ls-files --cached --others --exclude-standard | while IFS= read -r F; do
        [ ! -f "$F" ] || printf '%s\n' "$F"
    done > "$LIST"
    tar -czf "$OUT" -T "$LIST"
else
    # Written outside first, so that the archive does not pack itself.
    TMP=$(mktemp)
    trap 'rm -f "$TMP"' EXIT
    tar -czf "$TMP" --exclude ./target --exclude ./target-mac --exclude ./dist --exclude ./.git --exclude '*.tar.gz' --exclude '*.zip' --exclude '*.log' .
    cp "$TMP" "$OUT"
fi
echo "Created $(pwd)/$OUT ($(($(wc -c < "$OUT") / 1024)) KB, $(tar -tzf "$OUT" | grep -vc '/$') files)"
