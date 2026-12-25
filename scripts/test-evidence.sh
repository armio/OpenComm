#!/bin/bash
# Says what a test run proved, from the output of `cargo test -- --show-output`.
#
#   scripts/test-evidence.sh test.log          the skipped tests
#   scripts/test-evidence.sh test.log --mac    also what the tests with CoreAudio devices printed.
#                                              Fails when they tested no input or no output
#
# A skipped test counts as passed, so a green run alone does not show that a device was tested.
# Without a test that passed in the log it always fails. scripts/test-checks.py tests this script.
set -euo pipefail
log="$1"

missing=0
need() {
    grep -qE "$1" "$log" || { echo "::error title=nothing proven::$2" >&2; missing=1; }
}
need '^test result: ok\. [1-9]' "no test passed in $log"

echo "### Skipped tests"
grep -ohi 'skipped:.*' "$log" | sort | uniq -c || echo "none"
[[ "${2:-}" == --mac ]] || exit "$missing"

echo "### Tests of macOS audio and of the system"
grep -E '^test .*(coreaudio|auhal|alert::device|macos).* \.\.\. ' "$log" || echo "none ran"
echo "### Settings of the devices before and after (input, then output)"
grep -F '[read-only input]' "$log" || echo "no input was tested"
grep -E '^coreaudio:.*: ' "$log" || echo "no output was tested"

need '\[read-only input\] [1-9][0-9]* of [0-9]+ inputs opened and unchanged' \
    "no audio input was opened, so it is not shown that OpenComm leaves its settings alone"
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
