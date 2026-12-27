#!/bin/sh
# Wraps the program into an app, because macOS grants permissions to apps.
#   sh scripts/bundle.sh <program> <Bridge.app>
set -eu
PROGRAM=$1
APP=$2
VERSION=$("$PROGRAM" --version | awk '{print $2}')

mkdir -p "$APP/Contents/MacOS"
cp "$PROGRAM" "$APP/Contents/MacOS/bridge"
cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleIdentifier</key><string>local.bridge</string>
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
codesign --force --sign - --identifier local.bridge "$APP"
