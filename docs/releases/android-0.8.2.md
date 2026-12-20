Phones and foldables now get an on-screen console: the app draws a handheld around the game, with both
screens and every button. The emulator itself is unchanged since 0.7.0.

**Not yet played on a real phone or foldable.** The console ran on an AYN Thor with Super Mario 3D Land, with
the Thor's own buttons ignored. Phone and foldable sizes were only checked on an Android emulator, without a
game, and folding or turning the device during a game is untested. If something breaks, please
[open an issue](https://github.com/Sekyleky/Zakuroishi/issues/new/choose) and name your device.

## Before you update

- It installs over 0.8.1 and keeps games, settings, in-game saves and save states.
- Going back to an older version needs an uninstall, which can delete saves. Export your saves first.

## What's new

- **On-screen console.** A foldable gets a hinge with one screen on each half. A phone held upright has both
  screens on top and the buttons below, and held sideways it becomes a wide console. It replaces the old touch
  buttons and hides while a gamepad is connected or built in. Settings > Controls turns it off.
- **Four styles.** Settings > Controls > Console style: Zakuroishi, Classic (inspired by the first 3DS, so
  without C-stick, ZL and ZR), New (inspired by the New 3DS) and Simple, which is only see-through buttons.
- **The bottom screen stays live.** On two-screen devices, tapping Game settings, Artwork, Game files or Saves
  while another window is open switches to it. Unsaved changes are asked about first.

## Fixed

- **Back no longer flashes** when L and R switch settings pages.

## Not in this build

The stable APK has no network permission. Finding artwork online (GameTDB, libretro and, with your own free
key, SteamGridDB), local wireless rooms, the in-app updater, importing a game from a folder with only a
ROM, and Pin to home screen are in the nightly build only.

## Closed-source interface

The interface is closed source since 0.8.0. The emulator stays open under the MIT license in
[this repository](https://github.com/Sekyleky/Zakuroishi), which keeps the last open interface (0.7.0).
The source archives attached by GitHub below therefore do not contain the new interface.

## Known limits

- One test device, an AYN Thor. No real phone or foldable has been tried.
- The known issues still apply, see
  [known issues](https://github.com/Sekyleky/Zakuroishi/blob/android-handheld/docs/known-issues.md).

## Install

Download **Zakuroishi-0.8.2.apk** below and install over the existing app; do not uninstall first.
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
