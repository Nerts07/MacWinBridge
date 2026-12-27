#!/bin/sh
# Builds the Mac download, dist/Bridge-<version>-mac.zip, for Apple Silicon and Intel. If GitHub's
# command line tool is installed and signed in, it also adds the file to the release.
#   sh scripts/release.sh
set -eu
cd "$(dirname "$0")/.."
[ "$(uname)" = Darwin ] || { echo "Run this on a Mac."; exit 1; }
command -v cargo >/dev/null || PATH="$HOME/.cargo/bin:$PATH"

ROOT=$(pwd)
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
NAME="Bridge-$VERSION-mac"
OUT="dist/$NAME"
REPO=Nerts07/MacWinBridge
export MACOSX_DEPLOYMENT_TARGET=14.4
# Compilers write file paths into programs. These options keep the user name out of them.
SEP=$(printf '\037')
export CARGO_ENCODED_RUSTFLAGS="--remap-path-prefix=$HOME=~${SEP}--remap-path-prefix=$ROOT=bridge"

rustup target add aarch64-apple-darwin x86_64-apple-darwin
for T in aarch64-apple-darwin x86_64-apple-darwin; do
    echo "Building for $T..."
    cargo build --release --locked --bin bridge --target $T --target-dir target/dist
done

lipo -create -output target/dist/bridge target/dist/aarch64-apple-darwin/release/bridge target/dist/x86_64-apple-darwin/release/bridge
# Only whole paths count. A short name such as "max" also occurs in ordinary words.
if strings -a target/dist/bridge | grep -F "$HOME/" | head -5 | grep .; then
    echo "Stopped: the program contains the paths above, which show your user name."
    exit 1
fi

# From here on, an error must not leave half a package behind.
rm -rf "$OUT" "$OUT.zip" "$OUT.zip.sha256"
trap '[ $? = 0 ] || { rm -rf "$OUT" "$OUT.zip"; echo "Stopped because of the error above. Nothing was packed."; }' EXIT
mkdir -p "$OUT"
sh scripts/bundle.sh target/dist/bridge "$OUT/Bridge.app"
codesign --verify --strict "$OUT/Bridge.app"
cp scripts/install.sh "$OUT/install.sh"
cp scripts/package/README-mac.txt "$OUT/README.txt"
cp THIRD-PARTY.txt "$OUT/"
[ ! -f LICENSE ] || cp LICENSE "$OUT/LICENSE.txt"
# ditto keeps the signature intact, which zip does not always do.
(cd dist && ditto -c -k --norsrc --keepParent "$NAME" "$NAME.zip" && shasum -a 256 "$NAME.zip" > "$NAME.zip.sha256")
echo "Created $ROOT/$OUT.zip"
lipo -archs "$OUT/Bridge.app/Contents/MacOS/bridge"

if command -v gh >/dev/null && gh release view "v$VERSION" -R "$REPO" >/dev/null 2>&1; then
    gh release upload "v$VERSION" -R "$REPO" "$OUT.zip" "$OUT.zip.sha256" --clobber
    echo "Added to the release v$VERSION on GitHub."
else
    echo
    echo "To add it to the release, open https://github.com/$REPO/releases, edit v$VERSION"
    echo "and drag these two files in:"
    echo "  $OUT.zip"
    echo "  $OUT.zip.sha256"
    open dist
fi
