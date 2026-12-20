# Zakuroishi 0.8.1

Choose the artwork for each game, pick one of six colour schemes, and hear the interface sounds. This
version also fixes the settings problems of 0.8.0. The emulator itself is unchanged since 0.7.0.

**Not run on a real device yet.** The new interface parts were checked on an Android emulator only, at the
AYN Thor's two screen sizes, at 640×480 and on a phone in both orientations. The emulator cannot run games,
so no game was started in this version. If something breaks, please
[open an issue](https://github.com/Sekyleky/Zakuroishi/issues/new/choose).

## Before you update

- It installs over 0.8.0 and keeps games, settings, in-game saves and save states.
- Going back to an older version needs an uninstall, which can delete saves. Export your saves first.

## What's new

- **Choose each game's artwork.** A game's options (X) > Artwork sets its icon, cover, logo and background
  from pictures on your device.
- **Covers as tiles.** Menu > Appearance > Tile pictures shows covers instead of the game icons.
- **Six colour schemes.** Menu > Appearance > Colour: Garnet (as before), Sapphire, Emerald, Amethyst,
  Amber and Onyx, each in light and dark.

## Fixed

- **Game files** in a game's options opens the Files page; it opened Quick settings before.
- **Settings no longer stack.** On two screens, tapping the bottom screen while settings were open opened
  them again and again.
- **Interface sounds can be heard.** They were about 16 dB too quiet and followed the ring volume; they
  now follow the media volume. Menu > Appearance has Soft, Full and off.

## Not in this build

The stable APK has no network permission. Finding artwork online (GameTDB, libretro and, with your own free
key, SteamGridDB), local wireless rooms, the in-app updater, importing a game from a folder with only a
ROM, and Pin to home screen are in the nightly build only.

## Closed-source interface

The interface is closed source since 0.8.0. The emulator stays open under the MIT license in
[this repository](https://github.com/Sekyleky/Zakuroishi), which keeps the last open interface (0.7.0).
The source archives attached by GitHub below therefore do not contain the new interface.

## Known limits

- One test device, an AYN Thor.
- The known issues still apply, see
  [known issues](https://github.com/Sekyleky/Zakuroishi/blob/android-handheld/docs/known-issues.md).

## Install

Download **Zakuroishi-0.8.1.apk** below and install over the existing app; do not uninstall first.
Requires 64-bit ARM, Android 11+ and Vulkan 1.3. New users: see the
[setup guide](https://github.com/Sekyleky/Zakuroishi/blob/android-handheld/docs/android.md). Each game
needs separately built native game code; see the
[native library guide](https://github.com/Sekyleky/Zakuroishi/blob/android-handheld/docs/native-library.md).
Texture packs are optional.

## Verify

Check the APK against `SHA256SUMS.txt`, which comes with it. Signing certificate:
`CN=Zakuroishi Release, O=Zakuroishi`, SHA-256
`56d7615f627991436670380ccbb8b061b7bca717044d209607a98d44e4a82b0e`. No games, compiled game
libraries, saves, keys, firmware, texture packs or `Lossless.dll` files are distributed. Credits to
the upstream Zakuro, 3dsrecomp, libadrenotools, lsfg-vk, DXVK, pe-parse and volk projects and their
contributors.
