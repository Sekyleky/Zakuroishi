# Known issues and untested areas

As of 0.6.0 and the 2026-11-15/16 Thor checks ([testing notes](testing.md)). Update this
page with each release. Nothing here has been measured on more than one device, an AYN Thor.
Entries that name an older version describe the build tested at the time.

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
