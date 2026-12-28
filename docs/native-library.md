# Native game-code compatibility and repair

The APK's `libzakuro_android.so` is the emulator. A game's `title.so` is separate
ahead-of-time recompiled game code. A successful APK build does not produce it.
Use only trusted code built from the game/version you own; it executes inside
the app's private process and can access the app's files and saves.

## Importing without native code

With **Build native code if missing** enabled, the app compiles the decrypted base
ROM, for the standard engine or for low-performance mode as the game's setting asks, and validates the resulting library before activation.
The bundled LLVM tools come from [Pocket Native 0.7.1](https://github.com/whovian64/pocket-native/releases/tag/v0.7.1).
Translation uses Zakuroishi's pinned 3dsrecomp and its ABI 8 interface.

Turn that option off to import a ROM alone. The game then runs
in the slower interpreter. Measured once on
the single test device, one scene each, interpreter only (the `aot` switch off on games
that have native code):

| Game | Speed |
| --- | --- |
| New Super Mario Bros. 2 | 100% |
| Super Mario 3D Land | 97-98% |
| Pokémon Ultra Moon | about 74% |

Other games and scenes will differ. To add native code later, use the game's
"Build on device" action or choose "Replace native game code" and pick a `title.so` built for this game; it is
checked exactly like one imported with the game, and with no previous library there
is nothing to back up. A folder that contains a `title.so` that is the wrong
architecture, an incompatible ABI, or one of several is still refused; it is never
imported as ROM-only. Without `code/title.so` the `aot` setting is forced off.

## Compatibility contract

All of these must agree; filename and ELF machine alone are insufficient:

| Layer | Required for this Android host | Evidence |
| --- | --- | --- |
| OS/CPU | Android ELF64 little-endian AArch64 ET_DYN, Android API 30-compatible imports | `android/scripts/Containerfile`, `ImportPlan.java`, NDK readelf |
| Recompiler interface | Exported `recomp_abi` **value 4 to 8** (`OLDEST_ABI` to `ABI`), not merely a symbol with that name | Cargo.lock pins `recomp-abi` to `730fbac3b104a904d1a3d2faab8b3c903fad7a09`; abi/src/lib.rs:14-18 (`ABI = 8`, `OLDEST_ABI = 4`) |
| Generator contract | Compatible `recomp.h`, entry/module tables and generation/origin layout from that same revision; `recomp_generation` 6 is current, older generations still run | 3dsrecomp abi/src/lib.rs:25 and docs/interface.md |
| Memory access | Page tables plus host callbacks, as in ABI 4. Upstream ABI 5 only adds the `svc` host callback (svcs run in place) and the optional `recomp_natives` byte; it has **no** fast-memory context. A library exporting `recomp_fastmem` is Pocket Native's own ABI 5 and is rejected | `crates/zakuro-core/src/recompiled.rs` (`HOST`, `Library::run`); local PN recompiler/abi/src/lib.rs:85 adds `Context::fastmem` |
| Guest code | Same title ID, game region/version, update and code-changing mods as the input used to recompile | Loader code/origin checks; title ROM header |
| Native dependencies | All required dynamic symbols available in Android's public system libraries; no desktop glibc or host DLL imports | `llvm-readelf --dynamic --dyn-syms --version-info` |
| Page sizes | 16 KB-aligned LOAD segments for modern devices; runtime code must also avoid fixed-page assumptions | NDK linker `-Wl,-z,max-page-size=16384`; readelf program headers |

Two different interfaces are both numbered 5. Upstream 3dsrecomp's ABI 5 (pinned
here) keeps ABI 4's page-table memory model and adds the `svc` callback; the
runtime still accepts ABI-4 code, which simply never calls it. The inspected local
Pocket Native branch is `thor-textures`, HEAD `c16f4e3`, with additional dirty
Vulkan/driver changes. Its recompiler ABI is also **5**, but its `Context` has an
extra `fastmem` pointer and its Linux kit invokes `RECOMP_CFLAGS=-DRECOMP_FASTMEM`
with a Linux AArch64 compiler (`scripts/container/inside.sh:35`). Such a library
exports `recomp_fastmem` and reads memory through a pointer this host never
provides, so import and replacement reject it. The reported game failure is
consistent with this mismatch. Never change an
exported ABI number, remove a loader check, or rename Linux code as an Android
compatibility fix: these actions do not change structure layouts or memory access.

Import preflight is a rejection boundary, not a guarantee that arbitrary native
code is safe. The ELF/header/ABI checks can reject known incompatibilities before
copying gigabytes; only the actual Android loader and a controlled execution test
can establish that a particular library loads and runs on that architecture.

## App, ABI and generator

From the `Cargo.lock` of each release tag. The generator is `recomp-abi` and `recomp3ds`
from 3dsrecomp. From 0.4.0 on, the commit is also pinned in `Cargo.toml`.

| App versions | Generator commit | Libraries the app runs | `build-title` makes |
| --- | --- | --- | --- |
| 0.1.4 to 0.1.9 | `cec1270` | ABI 4 | ABI 4 |
| 0.2.0, 0.3.0, 0.3.1 | `73b8f9c` | ABI 5 and ABI 4 | ABI 5 (generation 5) |
| 0.4.0, 0.5.0, 0.6.0 | `73b8f9c` | ABI 5 and ABI 4 | ABI 5 (generation 5) |
| Unreleased | `730fbac` | ABI 4 to 8 | ABI 8 (generation 6) |

An ABI-4 library runs on 0.2.0 and later without svcs in place; rebuild it to get ABI 5.
Releases before 0.1.4 are not covered here. Pocket Native's own libraries (they export
`recomp_fastmem`) never run in the normal mode. Up to 0.8.3 they were rejected; later releases
import them as the code for
[Low-performance mode](android.md#low-performance-mode), interface 5 to 9, beside the normal code.
The app can also build that code itself: **Build on device** with the mode on.

## Build matching code safely

Use the exact generator revision pinned by this APK, not the current default
branch of Pocket Native or 3dsrecomp. The reference is
[3dsrecomp at 730fbac](https://github.com/fearkov/3dsrecomp/tree/730fbac3b104a904d1a3d2faab8b3c903fad7a09)
and its [interface contract](https://github.com/fearkov/3dsrecomp/blob/730fbac3b104a904d1a3d2faab8b3c903fad7a09/docs/interface.md).
Libraries built with the earlier pins (`cec1270`, ABI 4; `73b8f9c`, ABI 5) still load;
rebuilding them with this one gives generation-6 code (svcs run in place, divisions on the
host, the clock and a lent mutex answered in the code), which the runtime logs as an
outdated library otherwise.
If Cargo.lock changes, re-audit this instruction before generating more libraries.

The workspace tool uses that exact generator dependency and applies the Android
compiler flags directly, without a shell wrapper:

```powershell
cargo +1.95.0 build --locked --release -p zakuro-build-title
./target/release/zakuro-build-title.exe 'PATH_TO_DECRYPTED_ROM' 'NEW_OUTPUT_FOLDER' 'build/toolchain/android-ndk-r27c'
```

On Windows GNU, use an existing writable Cargo target path **without spaces**
(e.g. `$env:CARGO_TARGET_DIR='C:/build/zakuro-target'`) if dlltool rejects the
workspace path. Then run the executable from that target directory's `release/`.
The output directory must not already exist. The tool leaves the source ROM,
previous builds, textures and saves untouched and writes `title.so` plus generated
sources/objects in the new directory. It can take several minutes and substantial
disk space. No output directory is reused across ABI revisions.

The compiler target is `aarch64-linux-android30`; required generator flags include
`-O2 -ffp-contract=off -fno-math-errno`, PIC, hidden visibility, no undefined
symbols and 16 KB LOAD alignment. No `RECOMP_FASTMEM` is defined; the pinned
generator has no such mode. A Windows-hosted
generator may name its intermediate output `.dll`; the emitted format is Android
ELF because the compiler is the Android NDK. The tool copies the result to
`title.so`. Renaming an actual PE DLL or Linux/glibc library remains invalid.

### Verified local Ultra Moon rebuild

The original Ultra Moon dump was rebuilt successfully into
`build/ultra-moon-android-abi4/title.so` (286,066,048 bytes), using NDK r27c and the
pinned generator. SHA256:

```text
3f688826dbdc187c19d8d0cc9d25eac67de0f06e5a0b4ea4c6b9b961211cc475
```

Static inspection confirms ARM64 ELF, exported ABI **4**, no fastmem export,
Android `libm.so` / `libdl.so` / `libc.so` dependencies, and 0x4000 LOAD alignment.
The original supplied Pocket Native library was independently inspected as ABI
**5** with fastmem. This confirms a real mismatch and a separately built matching
replacement. It does **not** establish that the rebuilt game has executed on an
ARM64 Android device. Keep that distinction in support and release notes.

Useful static inspection with the workspace NDK on Windows:

```powershell
$ndkBin = './build/toolchain/android-ndk-r27c/toolchains/llvm/prebuilt/windows-x86_64/bin'
& "$ndkBin/llvm-readelf.exe" --file-header --program-headers './title.so'
& "$ndkBin/llvm-readelf.exe" --dynamic --dyn-syms --version-info './title.so'
Get-FileHash './title.so' -Algorithm SHA256
```

Expect AArch64, Android system dependencies, LOAD alignment at least `0x4000`,
the interface exports (`recomp_abi` 5, plus `recomp_generation` and, when the
title has the divisions, `recomp_natives`) and no host RPATH/RUNPATH. `readelf --dyn-syms` shows
that a data symbol exists, not the integer stored in it: use the tested ELF
inspection helper or a controlled loader probe to read `recomp_abi` and any
`recomp_fastmem` value. Do not execute an untrusted library merely to inspect it.

## Repair an existing import

Use version 0.1.3's **Replace native game code** action in the affected game's
Settings. Select the replacement Android `title.so`. Preflight runs before
staging and checks capacity for the new library plus a backup of the old one.
Only code is replaced: the ROM, optional pack and stable in-game saves remain.
The old library backup is synced before a single atomic replacement of title.so.
A build made on the device replaces title.so the same way but keeps no backup, since it can be built again.
Built libraries carry no symbol table (only the dynamic symbols the loader reads), so a native crash report or a
profiler cannot name functions inside the game code.
Restart the game after replacement.

Do not uninstall to work around an ABI error: uninstall can erase saves. Updating
the APK with the same signing identity is separate from replacing game code.

An actionable error report includes the APK version/hash, source/ABI revision,
title ID/version, library SHA256, detected ABI/fastmem fields and Android device
details. A user-visible error and repair path should come first; logcat is
additional diagnostic evidence, not the only recovery instruction.
