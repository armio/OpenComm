#!/bin/bash
# Builds, assembles and signs the macOS app. Run on a Mac.
#
#   scripts/bundle-macos.sh                 app for the architecture of this Mac
#   scripts/bundle-macos.sh --universal     Apple Silicon and Intel in one app
#   scripts/bundle-macos.sh --dmg           also write a disk image
#
# The results are in dist/.
#
# The app contains THIRD-PARTY-NOTICES.txt. scripts/notices.py writes that file from Cargo.lock.
#
# SIGN_IDENTITY   codesign identity. The default "-" signs ad hoc. macOS then asks for the
#                 microphone again after every rebuild. Any certificate in the keychain avoids that.
# CARGO_FEATURES  extra cargo features, comma separated.
set -euo pipefail

APP_NAME="OpenComm"
BIN_NAME="opencomm"
# The same as BUNDLE_ID in crates/opencomm-core/src/lib.rs.
BUNDLE_ID="io.github.armio.OpenComm"
# cpal links CoreAudio process taps, which exist since macOS 14.2.
MIN_MACOS="14.2"

usage() { sed -n '2,/^set -euo/{/^set/d;s/^# \{0,1\}//;p;}' "$0"; }

universal=0
dmg=0
for arg in "$@"; do
    case "$arg" in
        --universal) universal=1 ;;
        --dmg) dmg=1 ;;
        -h | --help) usage; exit 0 ;;
        *) echo "unknown option: $arg" >&2; usage >&2; exit 2 ;;
    esac
done

[[ "$(uname -s)" == Darwin ]] || { echo "this script needs macOS" >&2; exit 1; }
missing=0
for tool in cargo cmake codesign lipo otool plutil; do
    command -v "$tool" >/dev/null || { echo "missing tool: $tool" >&2; missing=1; }
done
if [[ $missing == 1 ]]; then
    echo "install: xcode-select --install; brew install cmake; Rust from https://rustup.rs" >&2
    exit 1
fi

cd "$(dirname "$0")/.."
version="$(cargo pkgid --package "$BIN_NAME" | sed -E 's/.*[#@]//')"
target_dir="$(cargo metadata --no-deps --format-version 1 |
    sed -E 's/.*"target_directory":"([^"]+)".*/\1/')"

export MACOSX_DEPLOYMENT_TARGET="$MIN_MACOS"
# Never tune the speech engine to the processor of the build machine: the app would crash with an
# illegal instruction on an older Mac.
export TRANSCRIBE_CMAKE_ARGS="${TRANSCRIBE_CMAKE_ARGS:+$TRANSCRIBE_CMAKE_ARGS }-DGGML_NATIVE=OFF"

if [[ $universal == 1 ]]; then
    targets=(aarch64-apple-darwin x86_64-apple-darwin)
elif [[ "$(uname -m)" == arm64 ]]; then
    targets=(aarch64-apple-darwin)
else
    targets=(x86_64-apple-darwin)
fi

binaries=()
for target in "${targets[@]}"; do
    # Without rustup the installed toolchain has only the target of this Mac.
    if command -v rustup >/dev/null; then
        rustup target add "$target"
    fi
    cargo build --release --locked --target "$target" --package "$BIN_NAME" --bin "$BIN_NAME" \
        ${CARGO_FEATURES:+--features "$CARGO_FEATURES"}
    binaries+=("$target_dir/$target/release/$BIN_NAME")
done

dist="$PWD/dist"
app="$dist/$APP_NAME.app"
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"

executable="$app/Contents/MacOS/$BIN_NAME"
lipo -create "${binaries[@]}" -output "$executable"
chmod 755 "$executable"

# A library from Homebrew would be missing on every other Mac.
foreign="$(otool -L "$executable" | awk '/^[[:space:]]/ { print $1 }' |
    grep -Ev '^(/usr/lib/|/System/Library/)' | sort -u || true)"
if [[ -n "$foreign" ]]; then
    echo "the app needs libraries that are not part of macOS:" >&2
    echo "$foreign" >&2
    exit 1
fi

sed -e "s|@APP_NAME@|$APP_NAME|g" -e "s|@BIN_NAME@|$BIN_NAME|g" \
    -e "s|@BUNDLE_ID@|$BUNDLE_ID|g" -e "s|@VERSION@|$version|g" \
    -e "s|@MIN_MACOS@|$MIN_MACOS|g" \
    packaging/Info.plist >"$app/Contents/Info.plist"
plutil -lint "$app/Contents/Info.plist"
cp packaging/AppIcon.icns "$app/Contents/Resources/AppIcon.icns"
# The licences of the third-party code require that their texts travel with every copy.
cp LICENSE THIRD-PARTY-NOTICES.txt "$app/Contents/Resources/"

identity="${SIGN_IDENTITY:--}"
sign_flags=(--force --options runtime --sign "$identity")
# Notarization needs a secure timestamp, which needs a Developer ID.
if [[ "$identity" == "Developer ID"* ]]; then
    sign_flags+=(--timestamp)
fi
codesign "${sign_flags[@]}" --entitlements packaging/entitlements.plist "$app"
codesign --verify --strict --verbose=2 "$app"
codesign --display --entitlements - "$app"

if [[ $dmg == 1 ]]; then
    staging="$(mktemp -d)"
    trap 'rm -rf "$staging"' EXIT
    cp -R "$app" "$staging/"
    ln -s /Applications "$staging/Applications"
    image="$dist/$APP_NAME-$version.dmg"
    # On a busy Mac, hdiutil sometimes fails with "Resource busy" and works the next time.
    for attempt in 1 2 3; do
        hdiutil create -volname "$APP_NAME" -srcfolder "$staging" -ov -format UDZO "$image" && break
        [[ $attempt -lt 3 ]] || { echo "hdiutil failed three times" >&2; exit 1; }
        sleep 5
    done
    if [[ "$identity" == "Developer ID"* ]]; then
        codesign --timestamp --sign "$identity" "$image"
    fi
    echo "image: $image"
fi

echo "app: $app"
