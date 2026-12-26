#!/bin/sh
# Builds Bridge.app and installs it for the current user. Run again to update.
#   sh scripts/install.sh
set -eu
cd "$(dirname "$0")/.."

ID=local.bridge
APP="$HOME/Applications/Bridge.app"
LINK="$HOME/.local/bin/bridge"
export MACOSX_DEPLOYMENT_TARGET=14.4

[ "$(uname)" = Darwin ] || { echo "This script is for the Mac. On Windows use scripts\\install.ps1."; exit 1; }
if [ "$(printf '14.4\n%s\n' "$(sw_vers -productVersion)" | sort -V | head -1)" != 14.4 ]; then
    echo "Bridge needs macOS 14.4 or later. This Mac has $(sw_vers -productVersion)."
    exit 1
fi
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
cargo build --release --bin bridge

UPDATE=no
if [ -d "$APP" ]; then
    UPDATE=yes
    "$APP/Contents/MacOS/bridge" stop || true
    rm -rf "$APP"
fi

mkdir -p "$APP/Contents/MacOS" "$(dirname "$LINK")"
cp target/release/bridge "$APP/Contents/MacOS/bridge"
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleIdentifier</key><string>$ID</string>
    <key>CFBundleName</key><string>Bridge</string>
    <key>CFBundleExecutable</key><string>bridge</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>$VERSION</string>
    <key>CFBundleVersion</key><string>$VERSION</string>
    <key>LSMinimumSystemVersion</key><string>14.4</string>
    <key>LSUIElement</key><true/>
    <key>NSHighResolutionCapable</key><true/>
    <key>NSAudioCaptureUsageDescription</key><string>Bridge plays this Mac's sound on your Windows laptop.</string>
    <key>NSLocalNetworkUsageDescription</key><string>Bridge connects to your Windows laptop over the home network.</string>
    <key>NSAppleEventsUsageDescription</key><string>Bridge asks Finder which folder is open, to paste files from Windows there.</string>
    <key>NSDesktopFolderUsageDescription</key><string>Bridge copies files between here and your Windows laptop when you paste them.</string>
    <key>NSDocumentsFolderUsageDescription</key><string>Bridge copies files between here and your Windows laptop when you paste them.</string>
    <key>NSDownloadsFolderUsageDescription</key><string>Bridge copies files between here and your Windows laptop when you paste them.</string>
    <key>NSRemovableVolumesUsageDescription</key><string>Bridge copies files between here and your Windows laptop when you paste them.</string>
    <key>NSNetworkVolumesUsageDescription</key><string>Bridge copies files between here and your Windows laptop when you paste them.</string>
</dict>
</plist>
PLIST
codesign --force --sign - --identifier "$ID" "$APP"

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
