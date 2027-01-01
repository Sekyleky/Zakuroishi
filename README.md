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

## Measured on the handheld

Frame times measured on real hardware, not estimated. A frame has 16.7 ms at 60 Hz; the table shows how much of that emulation takes.

| Game | Resolution | Emulation time per frame |
| --- | --- | --- |
| Ocarina of Time 3D (a 30 fps game) | 1x | 3.5–3.7 ms |
| Mario Kart 7 | 1x | 8.4–8.5 ms |
| Super Mario 3D Land | 2x | 12.1–12.2 ms |

AYN Thor, stock driver, replayed recordings of 58–107 s, on test builds leading to 0.10.0. The display held 60.0–60.2 fps with no audio underruns; the worst single frames took 18–26 ms.

Measured fixes, all on an AYN Thor, with builds before and after each change:

- Super Mario 3D Land, 1x and 2x, stock driver (test builds before 0.10.0): CPU time per frame down from 14.5 to 12.1 ms, and slow frames from about 1,000 to 30–85 per run
- Pokémon Ultra Moon, 3x with HD textures, Turnip driver (0.1.x builds, averages of 3 runs): worst frame at the start of a battle down from 66.7 to 41.3 ms with shader warm-up, and in a separate test from 53.8 to 37.6 ms with faster texture decoding
- Same game and settings (0.1.x, average of 3 runs): the hitch on entering the field down from 58.9 to 46.8 ms
- Experimental frame generation, Ultra Moon 3x with HD textures, Turnip, 120 Hz (0.3.1): 119 frames per second on screen from the game's 30, at 99.7% speed

## What it does

- Turns each game's code into native ARM64 code, on your device or a PC, using [3dsrecomp](https://github.com/fearkov/3dsrecomp). Nothing is decompiled
- **Picture:** 0.5x to 5x resolution (4x and 5x not yet tried on a device), HD texture packs, screen layouts for one or two displays, optional [frame rate, widescreen and camera mods](docs/android.md#built-in-game-mods) for 13 games
- **Smoother motion:** experimental [frame generation](docs/android.md#performance) (needs your own copy of the library) and optional frame interpolation for 30 fps games. Both are off by default and need a Turnip driver
- **Saves:** save states, rewind, Quick Resume (new in 0.10.4) and automatic save export to a folder. The last three are off by default
- **Controls:** gamepads with remapping, on-screen controls, motion controls, and a quick menu whose entries you choose and can swipe in during a game
- **Weaker devices:** a [low-performance mode](docs/android.md#low-performance-mode) that does not need Vulkan 1.3 (not yet tried on weak hardware)

Not measured yet: input latency, battery life and devices other than the AYN Thor.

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

**Saves:** they are kept inside the app, so uninstalling it deletes them. Export them first (**Saves → Export ZIP…**).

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
- Contact: [zakuroishi@protonmail.com](mailto:zakuroishi@protonmail.com)

## No warranty

Zakuroishi is free software, provided as is, without warranty of any kind. You use it at your own risk.

To the extent the law allows, the maintainer and contributors are not liable for any damage or loss from using it. That includes damage to your device or battery, damage from heat or from custom GPU drivers, and lost or damaged saves and other files.

This applies to the source code and to every released APK as a whole, including the interface. See the [licence](LICENSE).

What can go wrong, and what you can do about it, is listed under [known risks and limits](docs/known-issues.md#known-risks-and-limits).

## Licence and credits

[MIT licence](LICENSE). Zakuroishi is an unofficial community fork of [Zakuro](https://github.com/fearkov/zakuro), not a release from the Zakuro developers. Low-performance mode comes from [Pocket Native](https://github.com/whovian64/pocket-native), with its authors listed in [credits](lowpower/CREDITS.md). Some fixes in 0.11.2 are adapted from MIT-licensed forks of this project; thanks to their authors. Thanks also to the 3dsrecomp, libadrenotools, lsfg-vk, DXVK, pe-parse and volk projects. Sources are in the [feature matrix](docs/feature-parity.md#sources-and-counting). Desktop game reports from upstream are in [COMPATIBILITY.md](COMPATIBILITY.md); they are not Android test results.

### Name, icon and artwork

The MIT licence covers the code. The Zakuroishi name, icon, logo and interface artwork are not part of it: they are for official releases and for forks the maintainer has approved. A fork should use its own name and icon; to ask for approval, open an [issue](https://github.com/Sekyleky/Zakuroishi/issues). The files are listed in [branding](branding/README.md#what-the-code-licence-does-not-cover).
