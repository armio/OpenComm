#!/usr/bin/env python3
"""Tests that the checks of CI fail when they have proven nothing: test-evidence.sh and smoke.py."""

import importlib.util
import os
import subprocess
import tempfile
import unittest
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("smoke", SCRIPTS / "smoke.py")
smoke = importlib.util.module_from_spec(spec)
spec.loader.exec_module(smoke)

# The lines of a real run on the CI Mac that count, shortened.
LOG = """\
[read-only input] 2 of 2 inputs opened and unchanged
test auhal::tests::opening_an_input_changes_nothing_on_the_device ... ok
[read-only input] "Null Audio Device": 2 channels, buffer limit of the unit 8192 frames
test auhal::tests::every_input_is_listed_with_all_channels_and_a_large_buffer_limit ... ok
test alert::device::tests::a_tone_changes_no_setting_of_the_device ... ok
coreaudio:AVIODevice 2: Settings { rate: [48000.0], buffer: [512] }
test result: ok. 51 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out
"""

# Two crates have a test with the same name, and one test gives two reasons.
SKIPPED = """\
test speech ... ok
test numbers ... ok

successes:

---- numbers stdout ----
42

---- speech stdout ----
skipped: OPENCOMM_TEST_MODELS is not set
skipped: OPENCOMM_TEST_CORPUS is not set


successes:
    numbers
    speech

test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out
test speech ... ok
test names ... ok

successes:

---- speech stdout ----
skipped: OPENCOMM_TEST_CORPUS is not set


successes:
    names
    speech

test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out
"""


class Evidence(unittest.TestCase):
    def run_on(self, text, *options):
        with tempfile.TemporaryDirectory() as folder:
            log = Path(folder) / "test.log"
            if text is not None:
                log.write_text(text)
            command = [SCRIPTS / "test-evidence.sh", log, *options]
            return subprocess.run(command, capture_output=True, text=True)

    def passes(self, text, *options):
        return self.run_on(text, *options).returncode == 0

    def test_a_complete_log_passes(self):
        self.assertTrue(self.passes(LOG, "--mac"))

    def test_each_line_is_needed_on_a_mac(self):
        lines = LOG.splitlines(keepends=True)
        for line in lines:
            with self.subTest(without=line):
                self.assertFalse(self.passes("".join(x for x in lines if x != line), "--mac"))

    def test_a_line_that_proves_nothing_does_not_count(self):
        for old, new in [
            ("2 of 2 inputs", "0 of 2 inputs"),
            ("2 of 2 inputs", "1 of 2 inputs"),
            ("2 of 2 inputs", "0 of 0 inputs"),
            ("limit of the unit 8192", "limit of the unit 0"),
            ("limit ... ok", "limit ... FAILED"),
        ]:
            self.assertIn(old, LOG)
            with self.subTest(new=new):
                self.assertFalse(self.passes(LOG.replace(old, new), "--mac"))

    def test_skipped_tests_are_counted_with_their_reasons(self):
        result = self.run_on(SKIPPED)
        self.assertEqual(result.returncode, 0)
        self.assertIn("\n2 of 4 tests that count as passed skipped", result.stdout)
        self.assertRegex(result.stdout, r"\n +2 skipped: OPENCOMM_TEST_CORPUS is not set\n")
        self.assertRegex(result.stdout, r"\n +1 skipped: OPENCOMM_TEST_MODELS is not set\n")
        self.assertIn("prove nothing about speech", result.stdout)

    def test_a_log_without_skipped_tests_says_so(self):
        result = self.run_on("test a ... ok\ntest result: ok. 1 passed; 0 failed\n")
        self.assertIn("\n0 of 1 tests that count as passed skipped", result.stdout)
        self.assertIn("\nnone\n", result.stdout)
        self.assertNotIn("about speech", result.stdout)

    def test_without_tests_nothing_is_proven_on_linux_either(self):
        self.assertTrue(self.passes("test result: ok. 3 passed; 0 failed\n"))
        for text in (None, "", "test result: ok. 0 passed; 0 failed\n"):
            with self.subTest(text=text):
                self.assertFalse(self.passes(text))


class Windows(unittest.TestCase):
    """With a stand-in for osascript. Only a Mac shows whether the real one gives this answer."""

    def answer(self, script):
        with tempfile.TemporaryDirectory() as folder:
            tool = Path(folder) / "osascript"
            tool.write_text(f"#!/bin/bash\n{script}\n")
            tool.chmod(0o755)
            path = os.environ["PATH"]
            os.environ["PATH"] = f"{folder}:{path}"
            try:
                return smoke.windows_on_screen(42)
            finally:
                os.environ["PATH"] = path

    def test_the_sizes_are_read(self):
        # The last argument is the number of the process.
        self.assertEqual(self.answer('[[ "${*: -1}" == 42 ]] && echo "[[1024,768]]"'), [[1024, 768]])
        self.assertEqual(self.answer('echo "[]"'), [])

    def test_no_answer_is_a_failure(self):
        with self.assertRaises(smoke.Failed):
            self.answer("exit 1")


if __name__ == "__main__":
    unittest.main()
