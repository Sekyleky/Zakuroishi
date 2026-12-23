# Zakuroishi: 3DS emulator for Android handhelds

[![Support Zakuroishi on Ko-fi](https://img.shields.io/badge/Ko--fi-Support%20Zakuroishi-B3203F?style=for-the-badge&logo=ko-fi&logoColor=white)](https://ko-fi.com/sekyleky)

A Nintendo 3DS emulator for Android built on static recompilation, made for dual-screen handhelds such as the
**AYN Thor**. Games run as ahead-of-time recompiled native ARM64 code, with a Vulkan renderer, HD
texture packs, frame generation and each screen on its own display. Nothing is decompiled: each
game's code is recompiled on your device or a PC with [3dsrecomp](https://github.com/fearkov/3dsrecomp).

**[Download the latest Android release](https://github.com/Sekyleky/Zakuroishi/releases/latest)** ·
[Setup guide](docs/android.md) · [Report a problem](https://github.com/Sekyleky/Zakuroishi/issues/new/choose)

| A good fit if | Not for you yet if |
| --- | --- |
| You have a dual-screen handheld like the AYN Thor | Your device has little free storage for compilation |
| You want HD texture packs at up to 3x, frame generation, and native recompiled game code | You need broad, tested game compatibility |

An unofficial community fork, not an official release from the Zakuro developers.

## About this project

We use AI to help develop Zakuroishi, and we're open about it. What matters to us is how well your games run, so the release notes say what we tested and what we didn't.

Our aim is to make a great open-source app that people enjoy using. The emulator is open source, so anyone can read it, build it and change it. Only the interface is closed source, because it isn't the aim of the project. The emulator is.

If AI-assisted code isn't for you, that's fine. The source is here, so you can judge it for yourself.

## Overview

Previously named Zakuro Android. Existing installs update in place; the Android
package, imported games and save locations are unchanged.
Requires **64-bit ARM Android 11+**. The normal mode also needs **Vulkan 1.3**;
[Low-performance mode](docs/android.md#low-performance-mode) does not. Choose **Add games** and select
a folder with a decrypted ROM. Leave **Build native code if missing** on for an experimental
offline ARM64 build, or include matching Android native code. **HD texture packs are optional.**

Android frontend for [Zakuro](https://github.com/fearkov/zakuro), merged with
upstream v0.2.32 (`c856685`). It runs legally obtained
decrypted 3DS games with native game code. It includes no games,
firmware, keys or texture packs.

[Built-in game mods](docs/android.md#built-in-game-mods) include optional frame-rate,
widescreen, free-camera and model-detail patches for 13 games. Select **Settings → Mods**
on a supported title. Matching revisions are required.

**This is a developer preview.** On-device compilation needs time, memory and several GB of
free storage. It builds the base game, for the standard engine or for low-performance mode as the
game's setting asks. A build carries on when you leave the app, shows its progress in a notification and can
be cancelled. Code-changing updates or mods still need a matching external build. You can also
import a ROM without native code and run it in the slower
[interpreter mode](docs/native-library.md#importing-without-native-code).
Earlier builds were tested on one device (an AYN Thor), mostly with one game
(Pokémon Ultra Moon).
See [known issues](docs/known-issues.md) and the [security notes](SECURITY.md): native
game code and drivers you import run with the app's access.

**Start here:** [Install, import and play](docs/android.md). For an existing import
that reports an incompatible native library, use the
[native-code compatibility and repair guide](docs/native-library.md). An ARM64
file from Pocket Native runs only in
[Low-performance mode](docs/android.md#low-performance-mode), which uses Pocket Native's engine. In-game saves are shared between the two modes.

A fresh install on a device that looks too slow is offered the low-performance setup.
[Appearance](docs/android.md#appearance) has a Glass or Simple look and a choice of backgrounds. The app
[asks before it downloads an update](docs/android.md#updates-from-inside-the-app). From 0.9.0 it has
[network permission](SECURITY.md#network).

## Documentation

- [Controller mapping, fast-forward and frontend setup](docs/frontends.md)

| Need | Canonical page |
| --- | --- |
| Requirements, game folder, optional textures, controls and saves | [Android user guide](docs/android.md) |
| Build a matching Android game library; repair without recopying a ROM | [Native library contract](docs/native-library.md) |
| Every audited Pocket Native setting and upstream Zakuro feature | [Feature parity matrix](docs/feature-parity.md) |
| Architecture, APK toolchains, developer tests | [Development](docs/development.md) |
| How changes are checked | [Testing](docs/testing.md) |
| Versioned changes, limitations and integration status | [Changelog](docs/changelog.md) |
| What is not tested or not working | [Known issues](docs/known-issues.md) |
| What you trust, what the app checks, how to report | [Security](SECURITY.md) |
| Controlled performance measurement without claims | [Benchmark protocol](docs/benchmark.md) |
| Desktop Zakuro usage from the pinned upstream baseline | [Upstream desktop reference](docs/upstream-desktop.md) |

## Current scope

The Android app is `io.github.zakuro.android`, with a native Android library UI,
validate-first game import (with or without native code) and the existing Zakuro Vulkan renderer. Per-game
settings control HD texture replacement, display layout/stretch/stereo, compiled
code, supported shader/debug paths, motion, controllers, audio and console mode.
A pause menu provides save/load, restart, screen swap and gyro recalibration.

Dual-display Presentation routing and optional custom Adreno Vulkan driver packs
are implemented, with system-driver recovery. The external display uses a
readback path; physical Thor routing, sensors and driver compatibility still need
device verification. Original ROMs and Pocket Native installations are separate.

Version 0.1.7 presented 60 refreshes per second in Pokémon Ultra Moon at 3× with HD
textures on an AYN Thor, while that game draws 30 pictures per second; it also fixed the
Ultra Wormhole grey screen and made save restore accept ZIPs re-made on any computer.
The 0.1.3 foundation repairs the ABI mismatch through a pinned Android game-code builder
and code-only replacement. Texture packs are optional at import and can be
attached later without copying a ROM again. In-game saves stay at a stable
per-title path. Settings are saved only on confirmation.

The [feature matrix](docs/feature-parity.md) maps every audited source setting to
its actual consumer or an explicit limitation. Pocket Native's GLES-specific
speed hacks are not automatically equivalent to this Vulkan backend; unsupported
heuristics are not presented as working controls. This is a preview
build, with [host and device checks](docs/testing.md). No performance
claim is made beyond what the changelog and release notes record.

## Verify the signing certificate

APKs published up to 0.3.1 are signed with a **development certificate**, `CN=Zakuro Android Windows Test`:

```text
5821ce1e0d2c1aa009bc1d269ae3865d50ce1448854d067203ce406dea967228
```

Releases after 0.3.1 are signed with the release certificate, `CN=Zakuroishi Release, O=Zakuroishi`:

```text
56d7615f627991436670380ccbb8b061b7bca717044d209607a98d44e4a82b0e
```

Check it with `apksigner verify --print-certs APK`. Android only updates an installed app from an
APK whose certificate matches or descends from the installed one. New APKs carry a signed lineage
from the old certificate to the new one (`android/signing/lineage.bin`), so they install over the
old ones and keep your data. See [Development](docs/development.md#release-key).

## Build the APK

From this repository in PowerShell, with the documented tools installed:

```powershell
./android/scripts/build-windows.ps1
# Or Docker Desktop with a working Linux engine:
./android/scripts/build.ps1
```

These build the emulator APK, not a game's `title.so`. Both use the lockfile and
write uniquely named signed test APKs. Tool versions, signing identities and the
separate native game-code build are explained in [Development](docs/development.md)
and [Native library contract](docs/native-library.md). No publication or installation
on a physical device is performed by these commands. A self-built APK is signed with a
different key than the published ones and does not update over them.

Zakuro and the upstream Pocket Native work are credited in the source-backed
[matrix source inventory](docs/feature-parity.md#sources-and-counting). This repository retains the
[MIT license](LICENSE). **From 0.8.0 the interface in the published APKs is closed source** and not in this
repository (see [About this project](#about-this-project)): the source here is the emulator with the last open interface (0.7.0), so an APK built from it
looks different from the published one. Upstream desktop game reports remain in
[COMPATIBILITY.md](COMPATIBILITY.md); they are not Android device-test results.

## Support the project

Zakuroishi is free. If you want to support it, you can [buy us a coffee on Ko-fi](https://ko-fi.com/sekyleky).
Donations don't buy features or game support, and are never needed to use the app.
