On two-screen handhelds your games can now sit on the bottom screen, laid out like a 3DS HOME menu, and A
works again on every confirmation. The emulator itself is unchanged since 0.7.0.

## Before you update

- It installs over 0.8.2 and keeps games, settings, in-game saves and save states.
- Going back to an older version needs an uninstall, which can delete saves. Export your saves first.

## What's new

- **Games on the bottom screen.** Press L3 in the library to swap the screens. The bottom screen gets a
  toolbar, rows that scroll sideways and an Options | Play bar. The top screen shows the selected game's
  scene, name, saves and play time. Menu > Swap screens and Settings > Interface > Bottom screen do the same,
  and the choice is remembered.
- **Search ignores accents.** "poke" finds "Pokémon".

## Fixed

- **A confirms again.** In Exit, Restart, Load, Overwrite and the other questions, A pressed Cancel instead of
  the button it was shown on. A now confirms and B cancels.

## Not in this build

The stable APK has no network permission. Finding artwork online (GameTDB, libretro and, with your own free
keys, SteamGridDB and TheGamesDB), local wireless rooms, the in-app updater, importing a game from a folder
with only a ROM, and Pin to home screen are in the nightly build only. In stable, you can choose a
background from a picture on the device.

## Closed-source interface

The interface is closed source since 0.8.0. The emulator stays open under the MIT license in
[this repository](https://github.com/Sekyleky/Zakuroishi), which keeps the last open interface (0.7.0).
The source archives attached by GitHub below therefore do not contain the new interface.

## Known limits

- One test device, an AYN Thor. The on-screen console from 0.8.2 is still untried on a real phone or foldable.
- The known issues still apply, see
  [known issues](https://github.com/Sekyleky/Zakuroishi/blob/android-handheld/docs/known-issues.md).

## Install

Download **Zakuroishi-0.8.3.apk** below and install over the existing app; do not uninstall first.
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
