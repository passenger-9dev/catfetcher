#!/usr/bin/env bash
# Build a universal (arm64 + x86_64) CatFetcher.app and pack it as .zip and .dmg in target/dist.
# Needs rustup with: rustup target add aarch64-apple-darwin x86_64-apple-darwin
set -euo pipefail
cd "$(dirname "$0")/.."
VERSION=$(grep -m1 '^version' Cargo.toml | cut -d'"' -f2)
export MACOSX_DEPLOYMENT_TARGET=11.0
# Keep this computer's folder names (and so the account name) out of the published binary.
export CARGO_ENCODED_RUSTFLAGS=$(printf '%s\x1f%s\x1f%s\x1f%s\x1f%s' "--remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo" "--remap-path-prefix=$HOME/.rustup=/rustup" "--remap-path-prefix=$PWD=." "-C" "strip=symbols")
for t in aarch64-apple-darwin x86_64-apple-darwin; do cargo build --release --target "$t"; done

D=target/dist; APP=$D/CatFetcher.app
rm -rf "$D"; mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources" "$D/icon.iconset"
lipo -create target/aarch64-apple-darwin/release/catfetcher target/x86_64-apple-darwin/release/catfetcher \
  -output "$APP/Contents/MacOS/catfetcher"

target/aarch64-apple-darwin/release/catfetcher --write-icon "$D/icon1024.png"
for s in 16 32 128 256 512; do
  sips -z $s $s "$D/icon1024.png" --out "$D/icon.iconset/icon_${s}x${s}.png" >/dev/null
  sips -z $((s*2)) $((s*2)) "$D/icon1024.png" --out "$D/icon.iconset/icon_${s}x${s}@2x.png" >/dev/null
done
iconutil -c icns "$D/icon.iconset" -o "$APP/Contents/Resources/AppIcon.icns"

cat > "$APP/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>CatFetcher</string>
  <key>CFBundleDisplayName</key><string>CatFetcher</string>
  <key>CFBundleIdentifier</key><string>io.github.passenger-9dev.catfetcher</string>
  <key>CFBundleExecutable</key><string>catfetcher</string>
  <key>CFBundleIconFile</key><string>AppIcon</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>${VERSION}</string>
  <key>CFBundleVersion</key><string>${VERSION}</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.utilities</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSHumanReadableCopyright</key><string>© 2026 passenger-9dev · MIT License</string>
</dict>
</plist>
EOF

codesign --force --deep -s - "$APP"   # ad-hoc signature (not notarized)
NAME="CatFetcher-${VERSION}-macOS-universal"
(cd "$D" && ditto -c -k --keepParent CatFetcher.app "$NAME.zip")
hdiutil create -quiet -volname CatFetcher -srcfolder "$APP" -ov -format UDZO "$D/$NAME.dmg"
(cd "$D" && shasum -a 256 "$NAME".*)
