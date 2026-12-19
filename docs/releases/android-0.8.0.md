# Zakuroishi 0.8.0

A completely new interface: opening the app now feels like opening a 3DS. It installs over 0.7.0 and
keeps games, settings and saves. The emulator itself is unchanged since 0.7.0.

Release smoke test on an AYN Thor: the library on both screens, settings, starting Pokémon Ultra Moon
(60 fps at its title screen), button input, the pause menu and exiting to the library. **Not tested in this
release:** importing games, saving and loading states from the new menus, sounds and vibration. Phone,
foldable, tablet and small dual-screen sizes were checked on an emulator only.

## Before you update

- It installs over 0.7.0 and keeps games, settings, in-game saves and save states.
- Going back to 0.7.0 needs an uninstall, which can delete saves. Export your saves first.
- **Some buttons moved.** In the library, X now opens a game's options and Y moves to its card and saves.
  Before, Y opened Settings and X opened Saves.

## What's new

- **Opening animation.** A garnet hinge light comes on, the screens tilt up and your games fall into place.
- **New library.** Thick, light-catching tiles; the selected one lifts and tilts. L2 and R2 change the
  tile size, Select searches.
- **A card for each game** on the second screen, or beside or below the grid on one screen: last
  scene, play time, save states and Play.
- **Made for more devices.** The layout follows dual screens, phones in portrait and landscape,
  foldables, tablets and small dual-screen handhelds.
- **New settings, Menu, pause menu and save-state pages** in the same style, with a light and a dark theme.
- **New logo colours.**

## Closed-source interface

From 0.8.0 the interface is closed source. The emulator stays open under the MIT license in
[this repository](https://github.com/Sekyleky/Zakuroishi), which keeps the last open interface (0.7.0).
The source archives attached by GitHub below therefore do not contain the new interface.

## Not in this build

The stable APK has no network permission. Online artwork (covers and title screens), local wireless
rooms, the in-app updater, importing a game from a folder with only a ROM, and Pin to home screen are
in the nightly build only.

## Known limits

- One test device, an AYN Thor.
- The known issues still apply, see
  [known issues](https://github.com/Sekyleky/Zakuroishi/blob/android-handheld/docs/known-issues.md).

## Install

Download **Zakuroishi-0.8.0.apk** below and install over the existing app; do not uninstall first.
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
