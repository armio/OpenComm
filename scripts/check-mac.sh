#!/bin/bash
# Type-checks the macOS code on Linux, tests included. It does not link or run anything.
#
#   scripts/check-mac.sh                      cargo check, each crate of the workspace
#   scripts/check-mac.sh clippy               cargo clippy instead; a warning is an error
#   scripts/check-mac.sh check opencomm-stt   only the named crates
#
# TARGET  x86_64-apple-darwin for an Intel Mac. Default aarch64-apple-darwin.
#
# Some dependencies build C, C++ or shaders with Apple's tools. Placeholders stand in for the
# results: a type check does not read them. They stay in their own target folder, so that no real
# build can use them.
set -euo pipefail

command="${1:-check}"
shift || true
case "$command" in
    check | clippy) ;;
    *) sed -n '2,8p' "$0" | sed 's/^# \{0,1\}//' >&2; exit 2 ;;
esac
target="${TARGET:-aarch64-apple-darwin}"

cd "$(dirname "$0")/.."
crates=("$@")
if [[ ${#crates[@]} == 0 ]]; then
    for manifest in crates/*/Cargo.toml; do
        crates+=("$(basename "$(dirname "$manifest")")")
    done
fi

if command -v rustup >/dev/null; then
    rustup target add "$target" 2>/dev/null
fi
base="$(cargo metadata --no-deps --format-version 1 |
    sed -E 's/.*"target_directory":"([^"]+)".*/\1/')"
export CARGO_TARGET_DIR="$base/check-mac"
# A type check needs neither, and they take gigabytes.
export CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 CARGO_INCREMENTAL=0
fakes="$CARGO_TARGET_DIR/fakes"
mkdir -p "$fakes/transcribe/lib"

# transcribe-cpp: an "installed library" without content.
echo '{}' >"$fakes/transcribe/lib/transcribe-link.json"
export TRANSCRIBE_DIR="$fakes/transcribe"

# Crates that use the cc crate: a compiler that writes empty files.
cat >"$fakes/tool" <<'TOOL'
#!/bin/bash
previous=""
for argument in "$@"; do
    [[ "$previous" == -o ]] && : >"$argument"
    # ar: cq archive.a files
    [[ "$argument" == *.a ]] && : >"$argument"
    previous="$argument"
done
exit 0
TOOL
chmod +x "$fakes/tool"
suffix="${target//-/_}"
export "CC_$suffix=$fakes/tool" "CXX_$suffix=$fakes/tool" "AR_$suffix=$fakes/tool"
export "RANLIB_$suffix=$fakes/tool"

lints=()
[[ "$command" == clippy ]] && lints=(-- -D warnings)
run() {
    cargo "$command" --target "$target" --package "$1" --all-targets ${lints[@]+"${lints[@]}"}
}

# GPUI writes its shader file only on a macOS host. The first run fails and leaves the folder.
shader_placeholders() {
    local out found=1
    while IFS= read -r out; do
        if [[ ! -e "$out/stitched_shaders.metal" ]]; then
            echo "// placeholder" >"$out/stitched_shaders.metal"
            found=0
        fi
    done < <(find "$CARGO_TARGET_DIR/$target" -type d -path '*gpui_platform_apple*' -name out)
    return $found
}

failed=()
for crate in "${crates[@]}"; do
    log="$fakes/$crate.log"
    if ! run "$crate" >"$log" 2>&1; then
        if ! shader_placeholders || ! run "$crate" >"$log" 2>&1; then
            failed+=("$crate")
            grep -v '^ *\(Checking\|Compiling\|Fresh\) ' "$log" || true
            echo "FAILED  $crate"
            continue
        fi
    fi
    warnings="$(grep -c "^ *--> crates/$crate/" "$log" || true)"
    [[ "$warnings" == 0 ]] || grep -B1 -A15 "^ *--> crates/$crate/" "$log"
    echo "ok      $crate ($warnings warnings)"
done

if [[ ${#failed[@]} -gt 0 ]]; then
    echo "$command for $target failed: ${failed[*]}" >&2
    exit 1
fi
