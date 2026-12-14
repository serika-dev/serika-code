#!/usr/bin/env bash
# Package the Qt desktop for macOS: a universal (Apple Silicon + Intel) "Serika Code.app" that
# carries its own Qt and the serika command line, in a .dmg.
#
#   packaging/macos/build.sh                                  # builds the CLI for both CPUs with cargo
#   packaging/macos/build.sh path/to/arm64/serika path/to/x86_64/serika   # CLIs built elsewhere (CI)
#   packaging/macos/build.sh path/to/universal/serika
#
# Needs Xcode's command line tools, CMake, and a universal Qt 6 for macOS (qmake on PATH, or
# QMAKE=/path/to/qmake). Building the CLI here needs both Rust targets:
#   rustup target add aarch64-apple-darwin x86_64-apple-darwin
#
# The app is signed ad hoc (no Apple Developer ID, no notarization). macOS therefore asks before
# opening a downloaded copy the first time: right-click (or Control-click) Serika Code in
# Applications and choose Open. install.sh installs it without that prompt.
#
# Writes into dist/:
#   serika-code-<version>-macos-universal.dmg (+ .sha256)
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/../.." && pwd)
cd "$ROOT"
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)
DIST="$ROOT/dist"
BUILD="$ROOT/build/macos-qt"
APP_NAME="Serika Code"
DMG="serika-code-$VERSION-macos-universal.dmg"

QMAKE=${QMAKE:-$(command -v qmake6 || command -v qmake || true)}
if [ -z "$QMAKE" ]; then
  echo "qmake not found: put Qt 6's bin folder on PATH or set QMAKE" >&2
  exit 1
fi
QT_PREFIX=$("$QMAKE" -query QT_INSTALL_PREFIX)
QT_BINS=$("$QMAKE" -query QT_INSTALL_BINS)
MACDEPLOYQT="$QT_BINS/macdeployqt"
echo "Serika Code $VERSION, Qt from $QT_PREFIX"

rm -rf "$BUILD"
mkdir -p "$BUILD" "$DIST"

# 1. The command line, one binary for both CPUs
case $# in
  0)
    cargo build --release --locked -p serika-cli --target aarch64-apple-darwin
    cargo build --release --locked -p serika-cli --target x86_64-apple-darwin
    lipo -create -output "$BUILD/serika" \
      target/aarch64-apple-darwin/release/serika target/x86_64-apple-darwin/release/serika
    ;;
  1) cp "$1" "$BUILD/serika" ;;
  *) lipo -create -output "$BUILD/serika" "$1" "$2" ;;
esac
chmod 755 "$BUILD/serika"
for arch in arm64 x86_64; do
  lipo "$BUILD/serika" -verify_arch "$arch" || { echo "serika lacks $arch" >&2; exit 1; }
done

# 2. The app, for both CPUs (the Qt for macOS from the Qt installer is universal)
cmake -S qt/serika-code -B "$BUILD/app" \
  -DCMAKE_BUILD_TYPE=Release \
  -DCMAKE_PREFIX_PATH="$QT_PREFIX" \
  -DCMAKE_OSX_ARCHITECTURES="arm64;x86_64"
cmake --build "$BUILD/app" --parallel

STAGE="$BUILD/dmg"
APP="$STAGE/$APP_NAME.app"
mkdir -p "$STAGE"
cp -R "$BUILD/app/serika-code.app" "$APP"
# The app starts `serika ipc` from beside its own executable (IpcClient::findSerika).
install -m 755 "$BUILD/serika" "$APP/Contents/MacOS/serika"

# 3. Qt frameworks, plugins and QML modules into the bundle (mac/ holds the menu bar's QML).
#    The icons are SVG, loaded through Qt's SVG image plugin. macdeployqt adds that plugin only
#    for apps that link Qt SVG, which this one does not, so copy it in first and have
#    macdeployqt bring in what it needs (Qt SVG) and fix its library paths.
SVG_PLUGIN="$APP/Contents/PlugIns/imageformats/libqsvg.dylib"
mkdir -p "$(dirname "$SVG_PLUGIN")"
cp "$("$QMAKE" -query QT_INSTALL_PLUGINS)/imageformats/libqsvg.dylib" "$SVG_PLUGIN"
"$MACDEPLOYQT" "$APP" -qmldir="$ROOT/qt/serika-code/qml" -qmldir="$ROOT/qt/serika-code/mac" \
  -executable="$SVG_PLUGIN" -verbose=1
test -d "$APP/Contents/Frameworks/QtSvg.framework" || { echo "Qt SVG is missing from the bundle" >&2; exit 1; }
test -f "$APP/Contents/PlugIns/platforms/libqcocoa.dylib" || { echo "the Cocoa platform plugin is missing" >&2; exit 1; }
# Debugger plugins are only for development.
rm -rf "$APP/Contents/PlugIns/qmltooling"

# 4. Sign ad hoc. Apple Silicon refuses unsigned code, and copying in serika and the plugin
#    above changed what an earlier signature covered. --deep signs the frameworks and plugins too.
codesign --force --deep --sign - --timestamp=none "$APP"
codesign --verify --deep --strict --verbose=2 "$APP"

# 5. The disk image: the app and a link to Applications to drag it onto
ln -s /Applications "$STAGE/Applications"
rm -f "$DIST/$DMG" "$DIST/$DMG.sha256"
# hdiutil now and then fails with "Resource busy" on build machines; try again.
for attempt in 1 2 3; do
  if hdiutil create -volname "$APP_NAME" -srcfolder "$STAGE" -fs HFS+ -format UDZO -ov "$DIST/$DMG"; then
    break
  fi
  if [ "$attempt" = 3 ]; then
    echo "hdiutil could not create $DMG" >&2
    exit 1
  fi
  sleep 10
done
(cd "$DIST" && shasum -a 256 "$DMG" > "$DMG.sha256")
ls -lh "$DIST/$DMG"
du -sh "$APP"
