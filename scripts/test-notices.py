#!/usr/bin/env python3
"""Tests how scripts/notices.py handles crates that were published without a licence text."""

import importlib.util
import tempfile
import unittest
from pathlib import Path

spec = importlib.util.spec_from_file_location("notices", Path(__file__).with_name("notices.py"))
notices = importlib.util.module_from_spec(spec)
spec.loader.exec_module(notices)

APACHE = "Apache License\nVersion 2.0"


class Texts(unittest.TestCase):
    def texts(self, licence, files):
        with tempfile.TemporaryDirectory() as folder:
            for name, text in files.items():
                (Path(folder) / name).write_text(text)
            package = {
                "manifest_path": f"{folder}/Cargo.toml", "license": licence,
                "name": "some-crate", "version": "1.0.0", "authors": ["Ana"],
            }  # fmt: skip
            return notices.texts(package, APACHE)

    def test_a_broken_link_is_no_licence_text(self):
        for content in ("../LICENSE", "MIT OR Apache-2.0", ""):
            (text,) = self.texts("MIT", {"LICENSE": content})
            self.assertIn("Copyright (c) Ana", text)
            self.assertIn("Permission is hereby granted", text)

    def test_a_page_about_the_licences_is_no_licence_text(self):
        page = "This crate is under the MIT license. The texts are in the folder .licenses."
        texts = self.texts("MIT", {"LICENSE.md": page})
        self.assertIn("Permission is hereby granted", texts[0])
        self.assertIn(page, texts)

    def test_a_real_text_is_taken_as_it_is(self):
        real = f"Copyright (c) Eva\n\n{notices.MIT}"
        self.assertEqual(self.texts("MIT", {"LICENSE": real}), [real])

    def test_the_apache_text_is_added_when_it_is_missing(self):
        self.assertEqual(self.texts("Apache-2.0", {}), [f"Copyright (c) Ana\n\n{APACHE}"])

    def test_no_text_for_another_licence_is_an_error(self):
        for files in ({}, {"LICENSE": "../LICENSE"}):
            with self.assertRaises(SystemExit):
                self.texts("BSD-3-Clause", files)


if __name__ == "__main__":
    unittest.main()
