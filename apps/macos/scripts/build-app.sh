#!/usr/bin/env zsh
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
MACOS_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
REPO_ROOT="$(cd "$MACOS_DIR/../.." && pwd)"

if [[ -z "${DEVELOPER_DIR:-}" && -d "/Applications/Xcode.app/Contents/Developer" ]]; then
    export DEVELOPER_DIR="/Applications/Xcode.app/Contents/Developer"
fi

echo "==> Building Rust backend (qiao --release)..."
cargo build --locked --release --manifest-path "$REPO_ROOT/Cargo.toml"

echo "==> Building Swift macOS app (Qiao --configuration release)..."
xcrun swift build --disable-sandbox --configuration release --package-path "$MACOS_DIR"

APP_DIR="$MACOS_DIR/dist/Qiao.app"
rm -rf "$APP_DIR"
mkdir -p "$APP_DIR/Contents/MacOS" "$APP_DIR/Contents/Helpers" "$APP_DIR/Contents/Resources"

cp "$MACOS_DIR/Resources/Info.plist" "$APP_DIR/Contents/Info.plist"
cp "$MACOS_DIR/Resources/QiaoSpan.icns" "$APP_DIR/Contents/Resources/"
cp "$MACOS_DIR/.build/release/Qiao" "$APP_DIR/Contents/MacOS/Qiao"
cp "$REPO_ROOT/target/release/qiao" "$APP_DIR/Contents/Helpers/qiao"
chmod 755 "$APP_DIR/Contents/MacOS/Qiao" "$APP_DIR/Contents/Helpers/qiao"

echo "==> Signing Qiao.app bundle..."
codesign --force --sign - "$APP_DIR/Contents/Helpers/qiao"
codesign --force --deep --sign - "$APP_DIR"
codesign --verify --deep --strict "$APP_DIR"

echo "==> Built and verified: $APP_DIR"
