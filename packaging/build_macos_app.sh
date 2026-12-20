#!/usr/bin/env bash
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(dirname "$HERE")"
VERSION="${CLINGX_VERSION:-$(awk -F'"' '/^version = /{print $2; exit}' "$ROOT/rust/Cargo.toml")}"
BUNDLE_ID="${CLINGX_BUNDLE_ID:-io.github.yxuan18.clingx}"
DIST="$ROOT/dist"
STAGE="$(mktemp -d "${TMPDIR:-/tmp}/clingx-pack.XXXXXX")"
trap 'rm -rf "$STAGE"' EXIT

CLINGX_VERSION="$VERSION" "$ROOT/rust/build.sh"
"$ROOT/helper/build.sh"

APP="$STAGE/dmg/clingx.app"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
install -m 755 "$ROOT/bin/ClingXHelper" "$APP/Contents/MacOS/ClingXHelper"
install -m 755 "$ROOT/bin/clingx" "$APP/Contents/Resources/clingx"
cp "$ROOT/examples/filters.json" "$APP/Contents/Resources/filters.json"
cp "$ROOT/LICENSE" "$APP/Contents/Resources/LICENSE"

cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleDevelopmentRegion</key><string>zh_CN</string>
    <key>CFBundleDisplayName</key><string>clingx</string>
    <key>CFBundleExecutable</key><string>ClingXHelper</string>
    <key>CFBundleIconFile</key><string>AppIcon</string>
    <key>CFBundleIdentifier</key><string>${BUNDLE_ID}</string>
    <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
    <key>CFBundleName</key><string>clingx</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>${VERSION}</string>
    <key>CFBundleVersion</key><string>${VERSION}</string>
    <key>LSApplicationCategoryType</key><string>public.app-category.utilities</string>
    <key>LSMinimumSystemVersion</key><string>14.0</string>
    <key>LSUIElement</key><true/>
    <key>NSHighResolutionCapable</key><true/>
    <key>NSPrincipalClass</key><string>NSApplication</string>
</dict>
</plist>
PLIST

swift "$ROOT/packaging/make_icon.swift" "$STAGE/AppIcon.png"
ICONSET="$STAGE/AppIcon.iconset"
mkdir -p "$ICONSET"
for size in 16 32 128 256 512; do
    sips -z "$size" "$size" "$STAGE/AppIcon.png" --out "$ICONSET/icon_${size}x${size}.png" >/dev/null
    double=$((size * 2))
    sips -z "$double" "$double" "$STAGE/AppIcon.png" --out "$ICONSET/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$ICONSET" -o "$APP/Contents/Resources/AppIcon.icns"

# 清掉可能存在的 quarantine 等扩展属性（系统保护的 com.apple.provenance 无法移除）
xattr -cr "$APP"

codesign --force --sign - "$APP/Contents/Resources/clingx" >/dev/null
codesign --force --deep --sign - --identifier "$BUNDLE_ID" "$APP" >/dev/null
codesign --verify --deep --strict "$APP"

mkdir -p "$DIST"
rm -f "$DIST/clingx-v${VERSION}-macos-arm64.dmg" \
      "$DIST/clingx-v${VERSION}-macos-arm64.pkg" \
      "$DIST/clingx-v${VERSION}-macos-arm64.zip" "$DIST/SHA256SUMS"

DMG_STAGE="$STAGE/dmg-stage"
mkdir -p "$DMG_STAGE"
cp -R "$APP" "$DMG_STAGE/clingx.app"
ln -s /Applications "$DMG_STAGE/Applications"
hdiutil create -volname "clingx ${VERSION}" -srcfolder "$DMG_STAGE" \
    -ov -format UDZO "$DIST/clingx-v${VERSION}-macos-arm64.dmg" >/dev/null

ditto -c -k --norsrc --noextattr --keepParent "$APP" "$DIST/clingx-v${VERSION}-macos-arm64.zip"

pkgbuild --component "$APP" --install-location "/Applications" \
    --identifier "${BUNDLE_ID}.pkg" --version "$VERSION" \
    --ownership recommended "$STAGE/clingx-component.pkg" >/dev/null
productbuild --package "$STAGE/clingx-component.pkg" \
    "$DIST/clingx-v${VERSION}-macos-arm64.pkg" >/dev/null

(
    cd "$DIST"
    shasum -a 256 \
        "clingx-v${VERSION}-macos-arm64.dmg" \
        "clingx-v${VERSION}-macos-arm64.pkg" \
        "clingx-v${VERSION}-macos-arm64.zip" > SHA256SUMS
)

echo "已生成双击安装/运行资产："
ls -lh "$DIST"/clingx-v"${VERSION}"-macos-arm64.* "$DIST/SHA256SUMS"
