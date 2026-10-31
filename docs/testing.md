# Testing

How changes are checked. Results worth quoting are in the [changelog](changelog.md) and the release notes.

## Host checks

- `cargo test --release --workspace` runs the Rust tests. CI runs the same.
- `android/app/settingshosttests/run.ps1` checks settings, the Java/native contract, drivers and frontends.
- `android/app/tests/run-save-archive-tests.ps1` checks save import and export.

Host checks do not run a game on an Android GPU.

## Device checks

`android/scripts/device-test.sh` starts a game over adb, drives it and prints frame times. Run it without arguments for its options.

- Compare on the same build, save and scene, and change one setting at a time.
- Repeat each side at least twice, alternating.
- Say which device model, driver and game you used, and what you did not check.
- Leave out serial numbers, account names, local paths and anything else that identifies a person or machine.
