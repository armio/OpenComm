#!/bin/bash
# Says what a test run proved, from the output of `cargo test -- --show-output`.
#
#   scripts/test-evidence.sh test.log          the skipped tests
#   scripts/test-evidence.sh test.log --mac    also what the tests with CoreAudio devices printed.
#                                              Fails when they did not test every input, or no output
#
# A skipped test counts as passed, so a green run alone does not show that a device or a speech model was
# tested.
# Without a test that passed in the log it always fails. scripts/test-checks.py tests this script.
set -euo pipefail
log="$1"

missing=0
need() {
    grep -qE "$1" "$log" || { echo "::error title=nothing proven::$2" >&2; missing=1; }
}
need '^test result: ok\. [1-9]' "no test passed in $log"

echo "### Skipped tests"
# With --show-output the lines of each test follow its name: "---- name stdout ----". One test can give
# several reasons. The names repeat between crates, so the blocks are counted.
[[ ! -r "$log" ]] || awk '
    /^---- .* stdout ----$/ { counted = 0; inside = 1 }
    /^(successes|failures):$/ { inside = 0 }
    /^test result: / { passed += $4 }
    inside && !counted && tolower($0) ~ /skipped:/ { counted = 1; skipped++ }
    END { printf "%d of %d tests that count as passed skipped their work or a part of it:\n", skipped, passed }
' "$log"
grep -ohi 'skipped:.*' "$log" | sort | uniq -c || echo "none"
if grep -qi 'skipped: OPENCOMM_TEST_MODELS is not set' "$log"; then
    echo "No speech model ran in these tests: they prove nothing about speech on this computer."
fi
[[ "${2:-}" == --mac ]] || exit "$missing"

echo "### Tests of macOS audio and of the system"
grep -E '^test .*(coreaudio|auhal|alert::device|macos).* \.\.\. ' "$log" || echo "none ran"
echo "### Settings of the devices before and after (input, then output)"
grep -F '[read-only input]' "$log" || echo "no input was tested"
grep -E '^coreaudio:.*: ' "$log" || echo "no output was tested"

# "2 of 2": both virtual inputs of the runner opened in every run so far.
opened=$(sed -n 's/.*\[read-only input\] \([0-9]*\) of \([0-9]*\) inputs opened and unchanged.*/\1 \2/p' "$log" | tail -1)
read -r proven inputs <<< "${opened:-0 0}"
if [[ "$proven" -eq 0 || "$proven" -ne "$inputs" ]]; then
    what="$proven of $inputs audio inputs were opened"
    echo "::error title=nothing proven::$what, so it is not shown that OpenComm leaves the settings of each alone" >&2
    missing=1
fi
need '^test auhal::tests::opening_an_input_changes_nothing_on_the_device \.\.\. ok' \
    "the test of the input settings did not run"
need '\[read-only input\] .* [1-9][0-9]* channels, buffer limit of the unit [1-9][0-9]* frames' \
    "no audio input was opened to read its buffer limit, so large buffers are not shown to work"
need '^test auhal::tests::every_input_is_listed_with_all_channels_and_a_large_buffer_limit \.\.\. ok' \
    "the test of the input list and the buffer limit did not run"
need '^coreaudio:.*: Settings' \
    "no audio output was opened, so it is not shown that an alert tone leaves its settings alone"
need '^test alert::device::tests::a_tone_changes_no_setting_of_the_device \.\.\. ok' \
    "the test of the output settings did not run"
exit "$missing"
