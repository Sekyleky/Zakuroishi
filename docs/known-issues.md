# Known issues and untested areas

As of 0.6.0 and the 2026-11-15/16 Thor checks ([testing notes](testing.md)). Update this
page with each release. Nothing here has been measured on more than one device, an AYN Thor.
Entries that name an older version describe the build tested at the time.

## Known risks and limits

As of 0.12.0. Zakuroishi comes [without warranty](../README.md#no-warranty), and you use it at your own risk.
Each line says what can happen and what you can do about it.

### Saves

- **Automatic copies of in-game saves are limited.** The app copies a changed save when its game starts and keeps the
  newest three, but not for saves over 8 MB or with less than 256 MB of storage free, and a copy that fails does not
  stop the game. Progress since the last start is not in them. A crash, a forced stop or a flat battery while a game
  is saving can still damage the save. Export your saves regularly and keep a copy off the device.
- **Uninstalling deletes everything in the app:** saves, their automatic copies, save states, imported games and
  settings. So does clearing the app's data. Some Android versions offer to keep the data, but do not rely on it.
  Export first.
- **Restoring a save** first copies the one it replaces, and the newest three of these copies are kept. To go back,
  choose Restore ZIP and open Zakuroishi saves, the game, then Automatic copies. If no copy can be made, nothing is
  restored. More restores push out the oldest. Export the current save before you restore.
- **Editing saves through a file manager:** the app keeps three backups. Several edits in a row can push out the
  original. Copy the save somewhere else before you edit it.
- **Automatic export keeps one copy per game.** A damaged or reset save can replace the good one, and so can another
  device that exports to the same folder. Give each device its own folder and keep older copies yourself.
- **Save states and Quick Resume are not backups.** An update can refuse save states from an older version and clears
  Quick Resume spots. Save inside the game before you update.
- **Low-performance mode** saves over a used state slot, and loads a state, without asking. Check the slot first.
- **Low-performance mode:** when a game reads its depth buffer back, some depth values may be off by the smallest
  step (1 in 16.7 million) on some graphics chips. Not checked on phones.
- **Importing settings or cheats** replaces the current ones without a backup. Export your settings first.
- **Removing the camera picture** does not ask first. Keep the original image.

### Files you add

- **Native code (`title.so`)** is a program that runs with everything the app can reach: your saves, your games, the
  network and, if you allowed it, the microphone. If a game folder already holds one, the app asks before it copies
  it. Choose "Skip it" unless you built it yourself or trust its source.
- **Custom GPU drivers** are programs too, with the same access. A bad driver can crash or freeze the game or the
  device, and it is loaded again at the next start. Use only drivers you trust. If a game no longer starts, turn off
  "Use selected custom Vulkan driver" in that game's Performance settings.
- **Damaged games, updates or patches** can freeze or close the app. The normal mode refuses many of them with an error;
  low-performance mode does not have these checks. Use files you made from your own games.
- **Updates and DLC** have no size limit when you add them, so a very large one can fill the storage. Check the free
  space first.
- **The frame generation library** (`Lossless.dll`) is read by the app, and a fake or damaged file can crash it or do
  worse. Use only the genuine file from your own copy.

### Network and privacy

- **Wireless rooms are not encrypted.** The password is optional and is sent as plain text, and a short one can be
  guessed. Others on the network may read it. Do not reuse a password from somewhere else.
- **Hosting is open to every network the device is on,** including public Wi-Fi and a VPN. Without a password, anyone
  who can reach the device can join, see nicknames and disturb the game. Host only on a network you trust, set a
  password and turn hosting off afterwards; the setting stays on for the next start.
- **In a room the game keeps running** while another window is in front, and so does the microphone if the game uses
  it. Leave the room when you stop playing.
- **Settings files exported before 0.11.1** contain the room password, address and nickname. Export again before you
  share one.
- **Diagnostics can contain nicknames, game IDs and file names.** IPv4 addresses are removed. Read the file before you
  share it.
- **The update check** contacts GitHub, which then sees your IP address. It never runs at the first start, and you can
  turn it off under "Check for updates" in the Menu.
- **Screenshots and videos** go to the device's gallery. If a photo app uploads your gallery, it may upload them too.
- **Other apps can start a game** you have imported. If that game is set to host a room, it hosts again.

### Device, heat and battery

- **The screen stays on** while a game runs, also when nobody is playing, and behind the menu while the game is in a
  wireless room. That uses battery, and a still picture can mark an OLED screen. Open the menu or turn the screen off
  when you take a break.
- **The app does not react to heat warnings.** Android's own protection still applies. If the device gets hot, stop
  playing and let it cool down.
- **Fast-forward, unlimited speed and frame generation** use more battery and make the device hotter. Turn them off
  for long sessions.
- **Storage:** shader caches have no size limit, and each Quick Resume spot can be large. Check free space, clear a
  game's shader cache if needed, and keep fewer Quick Resume spots.
- **Flashing pictures:** some games flash, and fast-forward and frame generation can make it stronger. Do not use them
  if you are sensitive to flashing light, and stop if you feel unwell.

### Display

- **60 Hz screens:** on some, one picture is shown twice every few seconds. This comes from the system's timing. If
  your screen has a 120 Hz mode, use it.
- **Follow the screen** (off by default) does not remove these repeats for a 60 FPS game at 60 Hz on a device whose two
  screens run on different clocks.
- **Preparing shaders before the game starts** (on by default) has not been tried on a device with the loading bar.
  Preparing from the game's files was tried in one game only, with no drop in visible stutter measured. If a game starts
  badly, turn it off.
- **Stock Qualcomm driver:** it can write to memory it already freed, which may crash a game or garble its picture. The
  setting "Stock driver: safer resource binding" is a precaution against that. Its default is Auto, which uses it on that driver.
- **Skip the unseen right eye** (off by default) can drop pictures or make them flicker. Turn it off if you see that.
- **120 Hz screens:** a game too heavy to hold full speed falls back to the older frame timing and can look less even.
  Lower the resolution or turn off extra effects.

## Not tested in 0.10.0

- Redraw text: the latest changes, for typed dialogue and text with a border, were tried on test letters and
  not in a game. Very short words, very heavy fonts and pixel fonts stay as they are.
- All the new picture options turned on together.
- With Rewind on, heavier games can pause for a few milliseconds each time a point is saved.

## Not tested in 0.9.0

- A real update downloaded and installed by the in-app updater.
- Two players in a local wireless game, and live online artwork.
- Starting a game from a pinned home screen icon.
- Low-performance mode and its setup on weak hardware; low-performance mode with updates or DLC on a handheld.
- Automatic drop to 60 and native mod code were tried only in Super Mario 3D
  Land World 1-1 at 1x: it holds full speed at 60, but does not reach 120 (CPU 11.0 ms per frame, 8.3
  needed).
- With very large system text, some descriptions are cut off.
- The slower-device suggestion at first launch is an estimate.
- Native code for mods is built from the base game. With a game update installed it may not be used; the
  mod then runs as before, without the speed-up.
- Built-in mods were tried in one scene or a short stretch of play, not every game. 16:9 in Super Mario 3D
  Land slightly stretches the 2D HUD. Mario Kart 7 16:9 was refused on the version tried, and its 120 FPS
  was not checked.
- True widescreen was not checked across games; things can pop in at the edges. You can turn it off.
- Rhythm Paradise Megamix was tried up to the first drum tutorial, which dips below full speed at 3x and
  held 60 FPS at 1x.
- Run-ahead has shown no measured gain.
- Not checked: Cancel build from the Menu (the notification's Cancel is the other way), some Appearance
  choices, and a real full-storage save failure.

## Not tested

- **The software keyboard dialog** (0.5.0). Ocarina of Time 3D's file name screen uses the game's
  own keyboard, so the dialog was not seen on a device.
- **Mod stacking** (0.5.0) on a device. Remove mods only appeared on the Game files page.
- **Release APKs, smoke test only (2026-11-16):** installing over the released 0.5.0, play past
  the first screen, saves, and a game with the second screen on were not run with them.
- **Pin to home screen:** it opens the launcher's pin prompt with the game's
  name and icon on the AYN Thor (cancelled there, so starting a game from the icon was not run).
  Not run: importing a ROM-only folder and adding native code later.
- **Updates from inside the app (not run):** the GitHub check, download,
  checksum and signer checks, the Install / Later prompt, the system install confirmation, the
  skipped confirmation on Android 12+ after a self-installed update, and the refusal while a game
  is running. Only the version comparison, release choice, checksum-line parsing and allowed hosts
  are host-checked (`UpdaterCheck`); reading GitHub's JSON needs a device.
- **0.6.0, not run:** touch on the second-screen buttons, light theme, large font, and saving
  settings while only the HUD changed in a running game. For cheats: keeping the file across a
  re-import of the game, a rejected (invalid) file, and a cheat that really changes game memory.
- **Local wireless rooms:** checked on the AYN Thor against a PC test client
  (2026-11-18): hosting (LAN address shown), a PC joining and seeing the room name and game,
  joining a PC room, the lost-room message, every "Room not …" message, the pause menu's room
  dialog (status line, Leave, Join, controller), joining in the background with the game at full
  speed. Not run on device: two consoles playing a
  game's local wireless together, and two Zakuroishi consoles in one room (each its own console
  number). A game that read the console number before the room was joined may keep the default
  one. A PC hosting a room may need its firewall to let the port in.
- **Switching cheats in a running game:** the in-game Cheats… list and the reload were checked
  on the AYN Thor (the log counts the cheats on at once); a cheat that visibly changes a game
  was not tried.
- **Updates and DLC:** on the AYN Thor with a generated test file: import, the "not a CIA"
  refusal, "Not used" for another game's update, Remove, and the Storage entry (refused while a
  game is open, deleted after). An open Game files page now rebuilds when an import finishes
  (host-checked, not run on device).
  Not run on device: a real update or DLC, a game seeing them, an update with a matching or
  mismatched title.so, and space running out mid-copy. Sizes under 1 MB show as 0 MB.
- **Add cheat…:** typing a cheat in Game files and in game, and both refusals, were checked on
  the AYN Thor; a cheat that visibly works in game was not tried.
- **Mods…:** the list was checked on the AYN Thor; removing one part and Remove all mods were not run on device. Parts under 0.1 MB show as 0.0 MB.
- **Camera picture:** on the AYN Thor a 1000×700 PNG was chosen, the game started with "the
  cameras see the chosen picture", and Remove went back to black. Not run on device: a game
  scanning a QR code from it, and unusual images (HEIC, CMYK JPEG). There is no live camera.
- **Presets** (Battery, Balanced, Quality): their values are a first guess, not measured.
- **Storage screen:** the "A game is open" refusal and deleting an item were seen on the AYN Thor
  for an imported update; deleting the other kinds of item was not run on device.
- **Save editor backups** (`user.backup-<ms>`, `:backups` in the picker) in a real editor.
- **The SHA-256 dialogs** for new games, replaced native code and drivers.
- **A real out-of-space failure** during import.
- **Battery watts while discharging.** On AC at 80% the HUD showed 0.1 W.
- **A long thermal run.**
- **The stock Qualcomm driver** with frame generation, beyond one field scene.
- **120 Hz on the upstream 0.2.32 merge.** The panel stayed at 60 Hz for that test.
- **A Link Between Worlds**, not installed here, so upstream's cecd change has not been run.
- **Touch on wide layouts**, beyond one tap.
- Other devices (only one is available for testing), other games (Ultra Moon is the main one), a Mali GPU, a panel that cannot
  reach 120 Hz, and any `Lossless.dll` other than 3.2.2.0 and 3.3.0.0.
- Code mods: only the Ocarina of Time 3D free camera was run, and not its L + R overlay.

## Known problems

- **Seen once on the Thor on 2026-11-16:** with injected key presses held 150 ms the library
  highlight moved unexpectedly and one A press started the neighbouring game (plain presses
  worked; not tried with physical buttons). A now acts on what had focus when it went down, not
  when it was released, in the library, its dialogs, the pause menu and settings, which removes
  the likely cause (host-checked; the held-press case not run on device). A game run for about 40 s still showed
  "Not played yet". In Setup help `title.so` is drawn as an underlined link. The HUD text is
  slightly overlapped by the corner of the pause dialog.

- **Slow intro with frame generation:** Ultra Moon's intro ran at 75-80% speed with frame
  generation at x4 and at 97-100% with it off (one launch each). On 2026-11-16 at x4 (120 Hz panel) the intro stayed at
  88.7-93.8% after the first two windows with the new Rest switch off, and held 100.1-100.5% with
  it on (two launches per side). With it on the panel shows about 60 distinct pictures a second
  in the intro instead of about 107. The switch is on by default, so the slow intro at x4 now only
  applies with the switch turned off (or a game that has it stored off). It was the better side in
  every measured window and changed nothing in 30 FPS scenes.
- **Drop to the home screen:** Back in a game, or Save state in the pause menu, dropped to the home
  screen twice on 2026-11-15 with builds before 0.6.0. It was not reproduced in 4 runs on
  2026-11-16 (full logs, no crash or ANR); cause unknown. A code review found no path to the home
  screen.
- **Play time** is saved every minute while a game is in front and when it is left; a game that
  is killed loses at most its last minute (on the AYN Thor a killed 2-minute session added 2 min).
- **Save slot list in 0.5.0:** press the D-pad once before A; no row is selected when the list
  opens. Fixed in 0.6.0.
- **Town Map lines** show on the Town Map in Ultra Moon, with the second-display sharing
  switch on or off. That switch was dropped (see the testing record) and the lines remain.
- **Second display:** the bottom screen shows the game's native 320x240 picture, upscaled,
  not your render scale. Frame generation is top screen only.
- **Portrait:** `orientation=portrait` left the picture landscape on the Thor. Not yet compared with
  a build before the upstream merge, which doesn't change that code.
- **First five seconds with frame generation on a 60 Hz panel:** about 56% speed, 40-50 audio
  underruns and one stall of about 400 ms while it switches from x4 to x2. Likely that switch; not
  confirmed.
- **Anaglyph stereo** showed no red/cyan fringing in the one scene tried, before and after the
  upstream merge. Side by side does show parallax. Cause unknown.
- **Frame generation** is experimental. It needs your own `Lossless.dll` and is mostly measured on
  Turnip (one field scene on the stock driver ran at x2, 100.4%), adds
  input delay (not measured end to end), can smear text and menus, and screens that draw at
  60 reach about 80% speed at x4.
- **Per-app CPU profiles:** a tuner may have been active during the last test, so speeds
  may not match a stock device.
- **Signing:** APKs published up to 0.3.1 use a development certificate; later ones use the release
  certificate with a lineage from the old one. See the [security notes](../SECURITY.md#verify-the-signing-certificate).
- **Games without native code:** a game can be imported without native code. It then runs in the
  interpreter and is slower
  (interpreter only, one scene each, one device: New Super Mario Bros. 2 100%, Super Mario 3D Land
  97-98%, Ultra Moon about 74%). Other games and scenes were not run, and the import itself was
  not run on a device.
