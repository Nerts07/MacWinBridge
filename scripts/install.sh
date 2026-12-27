#!/bin/sh
# Installs Bridge for the current user. Run again to update.
# From a download it uses the Bridge.app next to it; in the source folder it builds first:
#   sh scripts/install.sh
set -eu
HERE=$(cd "$(dirname "$0")" && pwd)

ID=local.bridge
APP="$HOME/Applications/Bridge.app"
LINK="$HOME/.local/bin/bridge"

[ "$(uname)" = Darwin ] || { echo "This script is for the Mac."; exit 1; }
if [ "$(printf '14.4\n%s\n' "$(sw_vers -productVersion)" | sort -V | head -1)" != 14.4 ]; then
    echo "Bridge needs macOS 14.4 or later. This Mac has $(sw_vers -productVersion)."
    exit 1
fi

if [ -d "$HERE/Bridge.app" ]; then
    NEW="$HERE/Bridge.app"
    # Bridge has no paid Apple signature, so macOS would refuse to open it as a download.
    xattr -dr com.apple.quarantine "$NEW" 2>/dev/null || true
else
    cd "$HERE/.."
    if ! xcode-select -p >/dev/null 2>&1; then
        echo "Apple's Command Line Tools are missing. Run:  xcode-select --install"
        exit 1
    fi
    command -v cargo >/dev/null || PATH="$HOME/.cargo/bin:$PATH"
    if ! command -v cargo >/dev/null; then
        echo "Rust is missing. Install it from https://rustup.rs, open a new terminal and run this again."
        exit 1
    fi
    echo "Building (a few minutes the first time)..."
    MACOSX_DEPLOYMENT_TARGET=14.4 cargo build --release --bin bridge
    NEW=target/Bridge.app
    rm -rf "$NEW"
    sh scripts/bundle.sh target/release/bridge "$NEW"
fi

UPDATE=no
if [ -d "$APP" ]; then
    UPDATE=yes
    "$APP/Contents/MacOS/bridge" stop || true
    rm -rf "$APP"
fi
mkdir -p "$(dirname "$APP")" "$(dirname "$LINK")"
ditto "$NEW" "$APP"

if [ $UPDATE = yes ]; then
    # macOS ties permissions to the exact build. Old entries would look granted without working.
    tccutil reset All "$ID" >/dev/null 2>&1 || true
    echo "macOS will ask for the permissions again, because the program changed."
fi

ln -sf "$APP/Contents/MacOS/bridge" "$LINK"
case ":$PATH:" in
    *":$HOME/.local/bin:"*) ;;
    *)
        if ! grep -qs '\.local/bin' "$HOME/.zshrc"; then
            printf '\nexport PATH="$HOME/.local/bin:$PATH"\n' >> "$HOME/.zshrc"
            echo "Added ~/.local/bin to your PATH in ~/.zshrc."
        fi
        ;;
esac

"$LINK" autostart on
echo
echo "Installed. Open a NEW terminal and run:  bridge pair"
echo "Bridge starts at login; \`bridge autostart off\` changes that."
