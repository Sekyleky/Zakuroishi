#!/bin/sh
export EGL_PLATFORM=surfaceless LIBGL_ALWAYS_SOFTWARE=1 ZAKURO_TESTS_SKIP_NOTHING=1
cd "$(dirname "$0")" || exit 1
[ -d ../crates/zakuro-common ] || { echo "mount the whole repository, not lowpower/ alone" >&2; exit 1; }
failed=0
cargo test --release --locked --workspace --no-fail-fast "$@" -- --show-output || failed=1
cargo test --release --locked --package recomp3ds "$@" -- --ignored --show-output || failed=1
exit $failed
