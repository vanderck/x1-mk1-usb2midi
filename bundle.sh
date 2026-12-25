#!/bin/bash
# Builds the macOS app, and zips it.
# Usage: ./bundle.sh [build target] [OS version, only used to name the zip]
set -euo pipefail

cd "$(dirname "$0")"

BUILD_TARGET=${1:-$(rustc -vV | sed -n 's/^host: //p')}
OS_VERSION=${2:-local}

APP_NAME="X1Mk1 usb2midi"
BUNDLE_DIR="target/$BUILD_TARGET/release/bundle/osx"
APP_BUNDLE_PATH="$BUNDLE_DIR/$APP_NAME.app"
APP_EXECUTABLE="$APP_BUNDLE_PATH/Contents/MacOS/x1-mk1-usb2midi"
ZIP_NAME="X1Mk1-usb2midi_${BUILD_TARGET}_${OS_VERSION}.zip"

if command -v rustup > /dev/null; then
  rustup target add "$BUILD_TARGET"
fi

command -v cargo-bundle > /dev/null || cargo install cargo-bundle
cargo bundle --release --target="$BUILD_TARGET"

# When libusb is installed (e.g. with Homebrew), the app is linked to it so it has to be shipped.
# Otherwise it's compiled from sources and already part of the executable.
LIBUSB_DYLIB_PATH=$(otool -L "$APP_EXECUTABLE" | awk '/libusb.*\.dylib/ && !found++ {print $1}')
if [ -n "$LIBUSB_DYLIB_PATH" ]; then
  echo "Processing libusb: $LIBUSB_DYLIB_PATH"
  LIBUSB_DYLIB_NAME=$(basename "$LIBUSB_DYLIB_PATH")
  cp -f "$LIBUSB_DYLIB_PATH" "$APP_BUNDLE_PATH/Contents/MacOS/"
  chmod u+w "$APP_BUNDLE_PATH/Contents/MacOS/$LIBUSB_DYLIB_NAME"
  install_name_tool -change "$LIBUSB_DYLIB_PATH" "@executable_path/$LIBUSB_DYLIB_NAME" "$APP_EXECUTABLE"
else
  echo "libusb is statically linked"
fi

echo "Self-signing app"
codesign --force --deep --sign - "$APP_BUNDLE_PATH"
codesign --verify --deep "$APP_BUNDLE_PATH"

cd "$BUNDLE_DIR"
rm -f "$ZIP_NAME"
zip -qr "$ZIP_NAME" "$APP_NAME.app"
echo "Done: $BUNDLE_DIR/$ZIP_NAME"
