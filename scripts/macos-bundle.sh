#!/usr/bin/env bash
# Wrap a built botabot binary in Botabot.app.
# Usage: scripts/macos-bundle.sh <binary> <out-dir>
# The version comes from Cargo.toml.
set -euo pipefail

bin=${1:?usage: macos-bundle.sh <binary> <out-dir>}
out=${2:?usage: macos-bundle.sh <binary> <out-dir>}
root=$(cd "$(dirname "$0")/.." && pwd)
version=$(sed -n 's/^version = "\(.*\)"/\1/p' "$root/Cargo.toml" | head -1)

app="$out/Botabot.app"
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$bin" "$app/Contents/MacOS/botabot"
chmod +x "$app/Contents/MacOS/botabot"
cp "$root/assets/icon.icns" "$app/Contents/Resources/icon.icns"

cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>Botabot</string>
  <key>CFBundleDisplayName</key><string>Botabot</string>
  <key>CFBundleIdentifier</key><string>dev.botabot.Botabot</string>
  <key>CFBundleExecutable</key><string>botabot</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleIconFile</key><string>icon</string>
  <key>CFBundleVersion</key><string>$version</string>
  <key>CFBundleShortVersionString</key><string>$version</string>
  <key>LSMinimumSystemVersion</key><string>13.0</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>LSApplicationCategoryType</key><string>public.app-category.developer-tools</string>
</dict>
</plist>
PLIST

echo "$app ($version)"
