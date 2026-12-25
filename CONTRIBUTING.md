# Contributing to OpenComm

OpenComm runs during live shows. A crash, a stall, a lost message without a notice, or a changed
setting of the audio device is worse than a missing feature.

Read [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) first, above all "Rules that keep the audio safe".
Contributions are accepted under GPL-3.0-or-later.

## Build

You need Rust 1.100 or newer, CMake and a C++ compiler. On Linux you also need the packages listed in
[ci.yml](.github/workflows/ci.yml). On a Mac: `xcode-select --install` and `brew install cmake`.

```sh
cargo run -p opencomm -- --demo     # the interface with invented messages
```

## Before a pull request

CI runs these, and a warning is an error:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
scripts/check-mac.sh clippy         # the macOS code, on Linux too
scripts/test-bundle.sh              # when you change packaging
scripts/test-checks.py              # when you change test-evidence.sh or smoke.py
scripts/notices.py                  # when Cargo.lock or a feature changes; commit the new file
```

- Fix a bug together with a test that fails without the fix.
- Code that is not a test has no `unwrap`, `expect`, `panic!` or indexing that can fail.
- The audio callback does not allocate, lock, log or block.
- Texts for the user exist in English and in Latin American Spanish, in
  `crates/opencomm/src/ui/i18n.rs`.
- The interface works with a finger: targets of at least 44 by 44 px, 8 px apart, and nothing that
  needs a keyboard, a right click, a double click, hovering or dragging.
- Say in the pull request what you tried on a real Mac, and what you did not.
  [docs/first-run-on-a-mac.md](docs/first-run-on-a-mac.md) is a list of checks for it. Nobody has done them
  yet, and a report of only one helps.

## Tests with recorded speech and models

Without recordings and models `cargo test` passes, because those tests skip themselves. To see which
ones, run `cargo test --workspace -- --show-output` and look for `skipped:`. If you change the voice
detection, the text filter, the queue or a model, run them:

```sh
export OPENCOMM_TEST_CORPUS=/path/to/corpus
export OPENCOMM_TEST_MODELS=/path/to/models    # the .gguf files that the app downloads
cargo test --release --workspace --exclude opencomm -- --show-output
cargo test --release -p opencomm --test headless -- --show-output
cargo build --release
scripts/e2e.py                                 # word errors, delay, processor time
```

The tests of the window need a build without `--release`: only there does GPUI record where things are drawn.

With `OPENCOMM_TEST_MODELS` set, a test fails when its model is not in that folder. Put all models in one folder;
links are enough.

The recordings are not in the repository. [scripts/corpus](scripts/corpus/README.md) makes them with a
speech synthesizer. That folder also describes `manifest.json`, so that you can use your own
recordings. Never commit recordings of a real crew, and no model files.

## MCP and agents

`crates/opencomm-control/tests/scripts/run.sh PYTHON` tests the MCP server with a client from another
project. `PYTHON` is a Python that has the package `mcp`:

```sh
python3 -m venv /tmp/mcp && /tmp/mcp/bin/pip install mcp==2.4.0
crates/opencomm-control/tests/scripts/run.sh /tmp/mcp/bin/python
```

When you change a tool, a key of the configuration or an error, change
[docs/agent-guide.md](docs/agent-guide.md) too. The app gives that file to agents.

## Releases

There has been no release. CI builds only for Apple Silicon and signs ad hoc, which is good enough for
testing: other Macs block the app until the user allows it. No step below has been tried.

1. Do the checks in [docs/first-run-on-a-mac.md](docs/first-run-on-a-mac.md) on a real Mac, and correct the
   README where it says that something is unproven.
2. Set the version in `Cargo.toml` under `[workspace.package]`, run `cargo check` so that
   `Cargo.lock` follows, run `scripts/notices.py`, and give the section "Unreleased" in
   [CHANGELOG.md](CHANGELOG.md) its version and date.
3. Get a "Developer ID Application" certificate. It needs a membership in the Apple Developer Program.
4. Build and sign the image. With such a certificate the script adds the timestamp that Apple wants:
   ```sh
   SIGN_IDENTITY="Developer ID Application: NAME (TEAM)" scripts/bundle-macos.sh --dmg
   ```
   `--universal` adds Intel. It has been tested only with stand-ins for Apple's tools.
5. Notarize the image and attach the answer to it. `PROFILE` comes from
   `xcrun notarytool store-credentials`:
   ```sh
   xcrun notarytool submit dist/OpenComm-VERSION.dmg --keychain-profile PROFILE --wait
   xcrun stapler staple dist/OpenComm-VERSION.dmg
   spctl --assess --type open --context context:primary-signature -v dist/OpenComm-VERSION.dmg
   ```
6. Install it from the image on a Mac that has never seen the app. Check the microphone question, the
   notifications, and `Contents/Resources` for `LICENSE` and `THIRD-PARTY-NOTICES.txt`.
7. Tag the commit `vVERSION`, push the tag, and publish the image with the notes from the changelog.
   The GPL requires the source of exactly this version to be available: the tag does that.
