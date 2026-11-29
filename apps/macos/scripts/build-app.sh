#!/usr/bin/env zsh
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
MACOS_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
REPO_ROOT="$(cd "$MACOS_DIR/../.." && pwd)"

SKIP_RUST=0
for arg in "$@"; do
    if [[ "$arg" == "--skip-rust" ]]; then
        SKIP_RUST=1
    fi
done

if [[ -z "${DEVELOPER_DIR:-}" && -d "/Applications/Xcode.app/Contents/Developer" ]]; then
    export DEVELOPER_DIR="/Applications/Xcode.app/Contents/Developer"
fi

if [[ "$SKIP_RUST" == "1" && -x "$REPO_ROOT/target/release/qiao" ]]; then
    echo "==> Reusing existing Rust backend ($REPO_ROOT/target/release/qiao)..."
else
    echo "==> Building Rust backend (qiao --release)..."
    cargo build --locked --release --manifest-path "$REPO_ROOT/Cargo.toml"
fi

echo "==> Building Swift macOS app (Qiao --configuration release)..."
SWIFT_EXTRA_ARGS=()
if [[ -n "${SWIFTPM_MODULECACHE_OVERRIDE:-}" ]]; then
    SWIFT_EXTRA_ARGS+=(--cache-path /tmp/qiao-spm-cache -Xswiftc -module-cache-path -Xswiftc /tmp/qiao-swift-modcache)
fi
xcrun swift build --disable-sandbox --configuration release --package-path "$MACOS_DIR" "${SWIFT_EXTRA_ARGS[@]}"

APP_DIR="$MACOS_DIR/dist/Qiao.app"
rm -rf "$APP_DIR"
mkdir -p "$APP_DIR/Contents/MacOS" "$APP_DIR/Contents/Helpers" "$APP_DIR/Contents/Resources" "$MACOS_DIR/.build"

cp "$MACOS_DIR/Resources/Info.plist" "$APP_DIR/Contents/Info.plist"
if [[ -d "$MACOS_DIR/Resources/AppIcon.icon" ]] && xcrun --find actool >/dev/null 2>&1 \
   && xcrun actool --compile "$APP_DIR/Contents/Resources" --platform macosx --minimum-deployment-target 15.0 --app-icon AppIcon --output-partial-info-plist "$MACOS_DIR/.build/assetcatalog-info.plist" "$MACOS_DIR/Resources/AppIcon.icon" >/dev/null 2>&1; then
    echo "==> Compiled AppIcon.icon via Icon Composer (actool)"
else
    [[ -f "$MACOS_DIR/Resources/AppIcon.icns" ]] && cp "$MACOS_DIR/Resources/AppIcon.icns" "$APP_DIR/Contents/Resources/"
    [[ -f "$MACOS_DIR/Resources/Assets.car" ]] && cp "$MACOS_DIR/Resources/Assets.car" "$APP_DIR/Contents/Resources/"
fi
cp "$MACOS_DIR/.build/release/Qiao" "$APP_DIR/Contents/MacOS/Qiao"
cp "$REPO_ROOT/target/release/qiao" "$APP_DIR/Contents/Helpers/qiao"
chmod 755 "$APP_DIR/Contents/MacOS/Qiao" "$APP_DIR/Contents/Helpers/qiao"

echo "==> Signing Qiao.app bundle..."
codesign --force --sign - "$APP_DIR/Contents/Helpers/qiao"
codesign --force --deep --sign - "$APP_DIR"
codesign --verify --deep --strict "$APP_DIR"

echo "==> Built and verified: $APP_DIR"
