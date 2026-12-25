#!/bin/bash
# Runs bundle-macos.sh with stand-ins for cargo and Apple's tools, on any system, and checks the
# app folder that it assembles.
set -euo pipefail
cd "$(dirname "$0")/.."
# Settings of the caller change the calls that this test expects.
unset TRANSCRIBE_CMAKE_ARGS SIGN_IDENTITY CARGO_FEATURES FOREIGN_LIBRARY

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/bin" "$work/repo"
cp -R scripts packaging LICENSE THIRD-PARTY-NOTICES.txt "$work/repo/"
export WORK="$work"

stub() { { echo '#!/bin/bash'; cat; } >"$work/bin/$1"; chmod +x "$work/bin/$1"; }
stub uname <<'S'
[[ "$1" == -s ]] && echo Darwin || echo arm64
S
stub cargo <<'S'
echo "cargo $* [$MACOSX_DEPLOYMENT_TARGET $TRANSCRIBE_CMAKE_ARGS]" >>"$WORK/calls"
case "$1" in
    pkgid) echo 'path+file:///repo/crates/opencomm#1.2.3' ;;
    metadata) echo "{\"packages\":[],\"target_directory\":\"$WORK/target\",\"version\":1}" ;;
    build)
        while [[ "$1" != --target ]]; do shift; done
        mkdir -p "$WORK/target/$2/release"
        echo "$2" >"$WORK/target/$2/release/opencomm" ;;
esac
S
stub lipo <<'S'
shift
: >"${*: -1}"
while [[ "$1" != -output ]]; do cat "$1" >>"${*: -1}"; shift; done
S
stub otool <<'S'
echo "$2:"
echo "	/usr/lib/libSystem.B.dylib (compatibility version 1.0.0)"
echo "	/System/Library/Frameworks/Metal.framework/Versions/A/Metal (compatibility version 1.0.0)"
[[ -z "${FOREIGN_LIBRARY:-}" ]] || echo "	$FOREIGN_LIBRARY (compatibility version 1.0.0)"
S
stub hdiutil <<'S'
echo "hdiutil $*" >>"$WORK/calls"
# The first call fails, as it sometimes does on a busy Mac.
[[ "$(grep -c '^hdiutil' "$WORK/calls")" -gt 1 ]] || exit 1
: >"${*: -1}"
S
for tool in cmake rustup codesign plutil; do
    stub "$tool" <<<"echo \"$tool \$*\" >>\"\$WORK/calls\""
done

bundle() { : >"$work/calls"; PATH="$work/bin:$PATH" "$work/repo/scripts/bundle-macos.sh" "$@"; }
fail() { echo "FAILED: $1" >&2; cat "$work/calls" >&2; exit 1; }
called() { grep -qF -- "$1" "$work/calls" || fail "no call with: $1"; }

contents="$work/repo/dist/OpenComm.app/Contents"
bundle >/dev/null
[[ "$(cat "$contents/MacOS/opencomm")" == aarch64-apple-darwin ]] || fail "executable"
[[ -x "$contents/MacOS/opencomm" ]] || fail "executable bit"
cmp -s packaging/AppIcon.icns "$contents/Resources/AppIcon.icns" || fail "icon"
cmp -s LICENSE "$contents/Resources/LICENSE" || fail "license"
notices="$contents/Resources/THIRD-PARTY-NOTICES.txt"
cmp -s THIRD-PARTY-NOTICES.txt "$notices" || fail "third-party notices"
for owner in "Silero Team" "The ggml authors" "transcribe.cpp" "Rich Geldreich" "Lucide Icons" \
    "Cole Bemis" "Mozilla Foundation" "Mozilla Public License" "The Rust Project"; do
    grep -qF -- "$owner" "$notices" || fail "third-party notices without: $owner"
done
called "[14.2 -DGGML_NATIVE=OFF]"
called "codesign --force --options runtime --sign - --entitlements packaging/entitlements.plist"
! grep -q -e --timestamp "$work/calls" || fail "ad-hoc signature with a timestamp"

python3 - "$contents/Info.plist" packaging/entitlements.plist crates/opencomm-core/src/lib.rs <<'P'
import plistlib, re, sys
info = plistlib.load(open(sys.argv[1], "rb"))
bundle_id = re.search(r'BUNDLE_ID: &str = "([^"]+)"', open(sys.argv[3]).read()).group(1)
assert info["CFBundleIdentifier"] == bundle_id, info
assert info["CFBundleExecutable"] == "opencomm"
assert info["CFBundleShortVersionString"] == info["CFBundleVersion"] == "1.2.3"
assert info["LSMinimumSystemVersion"] == "14.2"
assert info["NSMicrophoneUsageDescription"].startswith("OpenComm listens")
assert "@" not in repr(info), info
entitlements = plistlib.load(open(sys.argv[2], "rb"))
assert entitlements == {"com.apple.security.device.audio-input": True}
P

SIGN_IDENTITY="Developer ID Application: X (Y)" CARGO_FEATURES=a,b bundle --universal --dmg >/dev/null
[[ "$(wc -l <"$contents/MacOS/opencomm")" -eq 2 ]] || fail "universal executable"
called "--features a,b"
called "--sign Developer ID Application: X (Y) --timestamp"
called "OpenComm-1.2.3.dmg"
[[ -e "$work/repo/dist/OpenComm-1.2.3.dmg" ]] || fail "image after a second try"

! bundle --nonsense >/dev/null 2>&1 || fail "unknown option accepted"
if output="$(FOREIGN_LIBRARY=/opt/homebrew/lib/libomp.dylib bundle 2>&1)"; then
    fail "foreign library accepted"
fi
[[ "$output" == *libomp* ]] || fail "foreign library not named"
echo "bundle script: ok"
