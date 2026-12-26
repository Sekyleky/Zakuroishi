<p align="center">
  <img src="docs/zakuroishi.svg" width="96" alt="Zakuroishi logo" />
</p>

<h1 align="center">Zakuroishi</h1>

<p align="center">
  <a href="https://github.com/Sekyleky/Zakuroishi/releases/latest"><img src="https://img.shields.io/github/v/release/Sekyleky/Zakuroishi" alt="Latest release" /></a>
  <a href="https://github.com/Sekyleky/Zakuroishi/releases"><img src="https://img.shields.io/github/downloads/Sekyleky/Zakuroishi/total" alt="Downloads" /></a>
  <a href="https://github.com/Sekyleky/Zakuroishi/actions/workflows/android-ci.yml"><img src="https://github.com/Sekyleky/Zakuroishi/actions/workflows/android-ci.yml/badge.svg?branch=android-handheld" alt="Android CI status" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/code-MIT-lightgrey" alt="Code licence: MIT" /></a>
</p>

An open-source Nintendo 3DS emulator for Android phones, tablets and handhelds. It runs your own games as native ARM64 code, on one screen or two.

**[Download the latest release](https://github.com/Sekyleky/Zakuroishi/releases/latest)** · [Setup guide](docs/android.md) · [Report a problem](https://github.com/Sekyleky/Zakuroishi/issues/new/choose)

<p align="center">
  <img align="top" width="49%" src="docs/pictures/swapped.webp" alt="The library on two screens: the selected game's artwork above, all games below" />
  <img align="top" width="49%" src="docs/pictures/game.webp" alt="Super Mario 3D Land running in Zakuroishi, with both 3DS screens" />
</p>

## What it does

- Turns each game's code into native ARM64 code, on your device or a PC, using [3dsrecomp](https://github.com/fearkov/3dsrecomp). Nothing is decompiled
- Renders at up to 3x resolution, with optional HD texture packs
- Offers experimental [frame generation](docs/android.md#performance), with your own `Lossless.dll`
- Has optional [frame rate, widescreen and camera mods](docs/android.md#built-in-game-mods) for 13 games
- Shows both 3DS screens on one display, or on two
- Includes a [low-performance mode](docs/android.md#low-performance-mode) that does not need Vulkan 1.3
- Supports save states, gamepads and on-screen controls

<p align="center">
  <img align="top" width="49%" src="docs/pictures/library.webp" alt="The library on one screen" />
  <img align="top" width="49%" src="docs/pictures/pause.webp" alt="The pause menu over a running game" />
</p>

## What you need

- Android 11 or newer on a 64-bit ARM device
- Vulkan 1.3 for the normal mode
- Several GB of free storage for building game code
- Your own decrypted games

No games, keys or firmware are included.

## Good to know

This is a developer preview. Most testing was done on one device, an AYN Thor, with few games. On-screen controls have not been tried on a real phone or foldable. See [known issues](docs/known-issues.md) before you rely on it.

The app has [network access](SECURITY.md#network). Game code and drivers you import run with the app's access, so only use ones you trust.

## About this project

Zakuroishi is for everyone who wants their 3DS games to play well on Android. The aim is a great open-source app that people enjoy using.

We use AI to help develop it, and we say so openly. If that isn't for you, that's fine. The source is here, so you can judge the code for yourself.

Only the interface is closed source, because it isn't what this project is about. The emulator is, and it's open. The source here includes the last open interface (0.7.0), so an APK you build yourself looks different from the published one.

## More

- [User guide](docs/android.md) and [controls and frontends](docs/frontends.md)
- [Native code](docs/native-library.md)
- [Development](docs/development.md) and [testing](docs/testing.md)
- [Changelog](docs/changelog.md)
- [Security](SECURITY.md), including [signing certificates](SECURITY.md#verify-the-signing-certificate)
- [Feature matrix](docs/feature-parity.md) and [benchmark protocol](docs/benchmark.md)

## Licence and credits

[MIT licence](LICENSE). Zakuroishi is an unofficial community fork of [Zakuro](https://github.com/fearkov/zakuro), not a release from the Zakuro developers. Low-performance mode comes from [Pocket Native](https://github.com/whovian64/pocket-native), with its authors listed in [credits](lowpower/CREDITS.md). Thanks also to the 3dsrecomp, libadrenotools, lsfg-vk, DXVK, pe-parse and volk projects. Sources are in the [feature matrix](docs/feature-parity.md#sources-and-counting). Desktop game reports from upstream are in [COMPATIBILITY.md](COMPATIBILITY.md); they are not Android test results.

### Name, icon and artwork

The MIT licence covers the code. The Zakuroishi name, icon, logo and interface artwork are not part of it: they are for official releases and for forks the maintainer has approved. A fork should use its own name and icon; to ask for approval, open an [issue](https://github.com/Sekyleky/Zakuroishi/issues). The files are listed in [branding](branding/README.md#what-the-code-licence-does-not-cover).
