Zakuroishi 0.9.0: one full build. Low-performance mode builds its game code on the handheld and shares saves
with the normal mode, built-in game mods arrive, and online artwork, local wireless and in-app updates are in.

## Before you update

- It installs over 0.8.3 and keeps games, settings, in-game saves and save states.
- Going back to an older version needs an uninstall, which can delete saves. Export your saves first.
- This version has network permission. Read "Network permission" below.

## What's new

- **Low-performance mode** (per game, off by default), with Pocket Native's engine, for handhelds too slow
  for the normal mode or without Vulkan 1.3. Slower devices are offered it on first launch.
- **Build native code on the device.** **Build on device** and **Add games** make a game's code from your
  decrypted ROM, no PC needed, in either mode. A build carries on when you leave the app, shows a
  notification you can cancel it from, and tells you when it is done.
- **One set of saves.** Normal and low-performance mode use the same in-game saves. Save states are still
  separate. A game with an update or DLC gets a copy of its save and a question before low-performance mode
  starts it.
- **Built-in game mods:** frame-rate, 16:9, free-camera and model-detail patches for 13 games, off by
  default, in a game's **Settings > Mods**. 60 FPS and No Outlines cover more game versions.
- **Native code for mods:** **Advanced > Compile built-in mods** (default Auto, which skips slower devices).
- **120 FPS mods that can also run at 60** drop to 60 until the next start if the device cannot keep up,
  so the game holds full speed instead of running in slow motion.
- **True widescreen:** with a 16:9 or 21:9 top screen, 3D scenes show more at the sides. Menus and text
  still stretch. On by default for wide shapes.
- **Amiibo:** use your own dumps, picked in the pause menu. Your dump files never change.
- **Run-ahead (1 frame)**, off by default, at extra CPU and GPU cost.
- **Delay second display by one frame**, off by default, to wait less for the GPU. Recommended for Rhythm
  Paradise Megamix at 3x.
- **Lighter render passes** for mobile GPUs, on by default.
- **Appearance:** Glass or Simple look, a choice of backgrounds including your own picture or video, and a
  separate background for the bottom screen. The in-game pause menu and its windows follow the look.
- **Online artwork:** covers, logos and backgrounds from GameTDB and libretro, plus SteamGridDB and
  TheGamesDB with your own free keys.
- **Local wireless rooms** to play with another Zakuroishi or the Zakuro PC build.
- **In-app updates** that ask before downloading.
- **Interpreter mode:** import a ROM without native code and play it, more slowly.
- **Pin to home screen.**

## Fixed

- **Rhythm Paradise Megamix** no longer returns to save selection after you pick a slot.
- **Low-performance mode showing empty save files** for games added by an older version.
- **Ocarina of Time 3D at 120 FPS** now holds full speed outdoors.
- **Settings** stays open when you press A after using touch. Long descriptions in Game options and Saves
  wrap onto more lines.
- **Saves:** when storage is full, the game and you are told, instead of carrying on as if it saved.
- **Games:** Mario Kart 7 finds a Mii, Monster Hunter 3 Ultimate's extra data calls work, games can read
  other games' saves (Fantasy Life), homebrew sees a missing SD card file as missing, and some requests for
  system applets no longer leave a game waiting.

## Network permission

Earlier stable versions had no network permission. This one does. The app uses it for:

- **Updates.** It checks GitHub for a new version at most once a day when the library opens. You can turn
  that off. It asks before it downloads anything.
- **Online artwork.** Off until you turn it on or start a download, and it asks before its first use. It
  sends game codes and names to the artwork sites.
- **Local wireless.** Only when you set a game to join or host a room.

Android gives a permission to the whole app. Native game code you import or build, and drivers you import,
run with the app's access, which now includes the network. Only use code you trust. More in
[SECURITY](https://github.com/Sekyleky/Zakuroishi/blob/android-handheld/SECURITY.md#network).

## Closed-source interface

The interface is closed source since 0.8.0, because it isn't the aim of the project. The emulator is, and it
stays open under the MIT license in
[this repository](https://github.com/Sekyleky/Zakuroishi), which keeps the last open interface (0.7.0).
The source archives attached by GitHub below therefore do not contain the new interface.

## Known limits

- Tested on one device only, an AYN Thor.
- Not tested on a real device yet: installing an update from inside the app, local wireless play between two
  players, live online artwork, and Pin to home screen.
- Low-performance mode and its setup have not been tried on weak hardware. The slower-device suggestion is an
  estimate. Its copy-and-warn step for games with updates or DLC still needs a check on a handheld.
- Super Mario 3D Land does not reach 120 FPS on the test device (tried in World 1-1 at 1x). It drops to 60
  and holds full speed. Native mod code (about 2 minutes to build) lowers the CPU time per frame from 14.8 to
  11.0 ms; 120 FPS needs 8.3 ms.
- Native code for mods is built from the base game. With a game update installed it may not be used; the mod
  then runs as before, without the speed-up (safe, just slower).
- Built-in mods were tried in one scene or a short stretch of play, and not every game has been tried. 16:9
  in Super Mario 3D Land slightly stretches the 2D HUD. Mario Kart 7 16:9 was refused on the game version
  tried, and its 120 FPS was not checked.
- True widescreen was not checked across games. Some things can pop in at the edges; you can turn it off.
- Rhythm Paradise Megamix was tried up to the first drum tutorial, which dips below full speed at 3x and held
  60 FPS at 1x. At 3x the second display delay helps: 59.1 FPS with 321 slow frames off, 59.4 FPS with 80
  on (30 s each).
- Run-ahead has shown no measured gain.
- Cancel build from the Menu has not been checked. The notification's Cancel is the other way.
- With very large system text, some descriptions are cut off.
- The pause menu was checked in both looks. Other new Appearance choices have not all been checked.
- A real full-storage save failure has not been tried.
- The known issues still apply, see
  [known issues](https://github.com/Sekyleky/Zakuroishi/blob/android-handheld/docs/known-issues.md).

## Install

Download **Zakuroishi-0.9.0.apk** below and install over the existing app; do not uninstall first.
Requires 64-bit ARM and Android 11+. The normal mode needs Vulkan 1.3; low-performance mode does not.
New users: see the
[setup guide](https://github.com/Sekyleky/Zakuroishi/blob/android-handheld/docs/android.md). Native game code
is built on the device or on a PC; see the
[native library guide](https://github.com/Sekyleky/Zakuroishi/blob/android-handheld/docs/native-library.md).
Texture packs are optional.

## Verify

Check the APK against `SHA256SUMS.txt`, which comes with it. Signing certificate:
`CN=Zakuroishi Release, O=Zakuroishi`, SHA-256
`56d7615f627991436670380ccbb8b061b7bca717044d209607a98d44e4a82b0e`. No games, compiled game
libraries, saves, keys, firmware, texture packs or `Lossless.dll` files are distributed. Credits to
Pocket Native, the upstream Zakuro, 3dsrecomp, libadrenotools, lsfg-vk, DXVK, pe-parse and volk projects and
their contributors.
