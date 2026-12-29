# Changelog

## 0.12.2 — Settings in a new order, and menu fixes (2026-12-30)

Release notes: [0.12.2](releases/android-0.12.2.md). Installs over 0.12.1 and keeps games, settings and saves. Quick Resume spots are cleared, as with every update. Apart from the menus, only the display pacing default changes; emulation is the same as in 0.12.1.

- **Settings are sorted by what you want to do:** Graphics, Screen, Performance, Controls, Button mapping, Audio, System and Troubleshooting. Your values stay.
- **Skip right eye** is now under Performance and no longer called experimental: it helps a lot in some games and breaks others.
- **Pace to display refresh** (Performance) is now off by default, also in installs that never changed it. Pictures are shown without waiting for the display. Turn it on if motion looks uneven. **Follow the screen** no longer needs it.
- **Menus do less work:** parts that stand still are drawn once and reused while the background moves. The picture is the same. The gain in heat and battery was not measured.
- **A background video** pauses while Settings covers it.
- **Library:** a game's icon and publisher are read again when its file changes, games with equal sort values keep a fixed order, and changing the sorting no longer reads the storage again.
- **Artwork:** the newest choice wins when an earlier download finishes late, and downloads no longer hold up other file work.
- **Settings:** a tap during the slide between tabs hits the tab you see, the focus lands on the right row after a tab change, and empty text settings show the value in effect.
- Clearing the shader cache and listing drivers no longer hold up the menu.
- The button on a save picture says **Play**, and safe questions no longer show a controller hint on the button that confirms.

## 0.12.1 — Storage, resets and a loading bar (2026-12-29)

Release notes: [0.12.1](releases/android-0.12.1.md). Installs over 0.12.0 and keeps games, settings and saves. Quick Resume spots are cleared, as with every update. Checked on a PC; this version as released was not run on a real graphics chip.

- **Storage** (Menu) lists every game with its size. You can delete a game, its save, quick states, texture pack, mods or shader cache, and back up or restore a save. Deleting a game keeps its save.
- **Restore defaults** for one game, for every game, or for the whole app. Games and saves are not touched.
- **One Vulkan driver for all games.** A game can still pick its own. If the driver is missing, damaged or stopped a game before its first picture, that game starts with the system driver and says so.
- **Loading bar:** a game prepares its shaders before it starts, for 20 seconds at most; **Start now** skips it. On by default, off in low-performance mode.
- **Shorter input delay with Turnip:** **Vsync: show frames sooner** is now Auto, On or Off, and Auto turns it on for Turnip drivers. About 17 ms less was measured on one device, with the setting turned on by hand.
- **Resolution:** new installations get 2x on an Adreno 740 and 1x elsewhere. Your own choice stays.
- **Low-performance mode:** language and region follow the device and the game, and with a 30 FPS cap motion is kept even by following the screen. Your own choices stay.
- **Battery preset** now shows every second game frame at its 30 FPS cap.
- **DualSense touchpad as the stylus** (off by default, experimental, not tried on a controller).
- A game started from a shortcut or another frontend **returns there** when it ends.
- **Old settings backups** import again; unknown settings are skipped and named.
- **Removed** settings that showed no gain or did nothing: Skip hidden triangles early, Queue a third frame, Performance hints: helper threads, Raised thread priority, Game textures: pooled memory, Wait for the fallback shaders at launch.
- **New experiments, off by default and not measured:** Prepare picture memory early, Build shaders in the background (both against stutter), Show pictures on time.
- **Pause added pictures when too slow** is now on by default.

## 0.12.0 — Follow the screen, and one menu for both modes (2026-12-28)

Release notes: [0.12.0](releases/android-0.12.0.md). Installs over 0.11.2 and keeps games, settings and saves. Quick Resume spots are cleared, as with every update. Checked with automated tests on a PC, and in part with test builds on an AYN Thor.

- **Follow the screen** (Settings, Display; off by default): runs the game in step with the screen so motion is more even, using 120 Hz where the screen has it. Game speed changes by less than 1 %. On an AYN Thor at 120 Hz, no picture was repeated in 3 minutes, at 99.7 % speed. Known limit: at 60 Hz it does not remove the repeated pictures of a 60 FPS game on a device whose two screens run on different clocks.
- **Shaders before play** (Advanced; all off by default, experimental): prepare them from the game's files, share matching vertex programs, and build pipelines from the game's materials. Not tried on a device yet.
- **Low-performance mode, menu and settings:** during play it now opens the same pause card, quick menu and Settings page as the normal mode, with its own options sorted into the usual tabs, an on-screen console, on-screen info (the clock is off until you turn it on), a game speed limit and Mute. The mode draws with OpenGL ES only. The other menu stays reachable from the last row of the Settings page.
- **Low-performance mode, save states:** states made by version 0.9.0 or later load again. Two earlier updates refused them although nothing in them had changed. On an AYN Thor, a state made by a test build from before this change loaded; one made by 0.9.0 was checked on a PC only.
- **Low-performance mode:** leaving a game no longer ends in a crash.
- **Low-performance mode:** when leaving a game, an older background save can no longer hide a newer one still being written.
- **Slow above 1x:** when a game stays below full speed at a resolution above 1x, the app says once that a lower resolution may help. It changes no setting.
- **Measure graphics chip time** (Advanced, off): adds `gpu_ms`, the graphics chip's busy time per frame, to the benchmark line in the log.
- **Speed experiments** (Advanced): seven new switches for testing, all off. **Queue a third frame**, **Leaner render passes** and **Fewer helper threads on small processors**: no gain measured in a light scene on an AYN Thor. The others are not measured yet.
- **Add half a resolution step** (Advanced, Speed experiments; off by default): draws at 1.5x instead of 1x, or 2.5x instead of 2x, for graphics chips where the next whole step is too slow. Text or edges may shift by a pixel. On an AYN Thor the picture was whole on both screens at 1.5x; the speed is not measured.
- **Low-performance mode, depth fix:** with its OpenGL ES renderer, a depth buffer that a game reads back could come back as all zeros after some drawing. Found and fixed by a test on a PC; which games it affected is not known.
- **Low-performance mode, Follow the screen** (its in-game menu, Speed; off by default): runs the game in step with a 60 or 120 Hz screen for more even motion. Speed changes by less than 1 %. On an AYN Thor at 60 Hz with the 30 FPS frame cap, 0.6 pictures a minute were repeated, against 45.7 without it, and none in a later 3-minute run; at 120 Hz none in 3 minutes, at 99 % speed. At a full 60 FPS it has the same known limit as above.
- **Low-performance mode, shaders before play** (Prepare shaders from the game's files; off by default, experimental): this mode can use the setting too. After 60 seconds of preparing, the game starts and the next start does the rest. Not tried on a device yet.
- **Low-performance mode, Game threads first** (same place; off by default): keeps the game's main threads off the slowest cores and builds shaders in fewer threads during play. New effects may appear later. No gain measured in a light scene.
- **Low-performance mode, Draw display copies** (the game's Advanced settings, Graphics; off by default): for Mali graphics chips with OpenGL ES, another way to copy finished pictures. Untested on a device.
- **Vertex work** on the processor is lighter: on a PC a test frame took 16% less time, with the same output. It uses up to about 10 MB more memory. Not measured on a device.
- **Vertex programs** run as shorter machine code with the same results: on a PC, 6 to 10% less time a vertex in long draws and 16 to 28% in short ones. Not measured on a device.
- **Skip the unseen right eye** (Advanced, off by default, experimental), picture fix: in a game that never clears its drawing buffer, some pictures came out slightly wrong with it on. It now turns itself off for the session in such games, and when a game reads or copies the right eye's picture. It also stays off with run-ahead on. It helps in fewer games than before: in PC runs, the game measured for 0.11.2 now leaves out nothing, and another went from 49% of its draws to 1.5%.
- **Skip the unseen right eye: follow copies** (Advanced, off by default, experimental): with the setting above on, a game may copy the right eye's picture without ending the skip, as long as only the right eye uses the copy. In PC runs of 13 games, one gained from it, with 49% of its draws left out and no differing picture. Not measured on a device.
- **On-screen buttons:** a tap shorter than a frame now counts, as it already did for gamepad buttons.
- **Touch controls** hide only for a real gamepad: one with A and B buttons and a stick or d-pad. A short message names the gamepad and says how to show them again.
- **Gamepads:** a gamepad that disconnects lets go of everything it held. A very quick trigger or d-pad tap is no longer missed. The right stick also works on gamepads that report it on other axes. Stick movement is read as it arrives, not once a display frame; what that does to the delay is not measured.
- **Guide:** which resolution to start with, by graphics chip.
- **Adding a game again** now frees the earlier copy of the game and its native code once the new one is in place. Save states, mods and textures of the earlier copy stay until you delete them in **Storage**, and in-game saves are not touched. If the new copy has no native code, the old code stays too.
- **Building native code on the device** no longer keeps the previous library, also not one you imported yourself. Keep your own copy of an imported library.
- **Storage** shows what each game takes and can clear its shader cache.
- **Native code** is built without its symbol table, which makes it a little smaller.
- After you add a game, the app says that it keeps its own copy, so it no longer needs the files you added it from.

## 0.11.2 — Driver workaround and safer storage (2026-12-27)

Release notes: [0.11.2](releases/android-0.11.2.md). Installs over 0.11.1 and keeps games, settings and saves. Checked with automated tests on a PC. A test build was run on an AYN Thor: six games start, saves load in three games, save states made by the previous version load, and a save survived a forced stop.

- **Stock Qualcomm driver:** it can write to memory it already freed, which may crash a game or garble its picture. The new setting **Stock driver: safer resource binding** (Advanced) is a precaution against that; it is not shown to fix a particular crash. Auto uses it on that driver only; On and Off are for comparing. The default is Auto. On an AYN Thor, on two title screens, the work per frame was 4.13 ms with it and 4.06 ms without, and 5.83 and 5.75 ms, with the same picture and no driver errors. Longer play was not compared.
- **Storage errors:** when the device cannot read or check a save or a mod file, the game now gets an error. Before, it could look like an empty, damaged or missing save.
- **Second display:** if it is lost, the app tries again after 1, 2, 4, 8 and 16 seconds, and when a display is connected or you return to the game. The message shows once. On an AYN Thor the second screen stayed after going Home and back; turning the screen off and on was not tried.
- **Starting games:** fixes for games that waited forever at the start, or lost their picture memory when they set up the graphics a second time.
- **Sound:** a voice that a game resets keeps its volume and other settings. Without this, some music or sounds could stay silent.
- **Motion controls** now also calibrate on handhelds whose sensor reads up to 15% too high or too low while lying still. On an AYN Thor, where this did not work before, it took about a second in four games.
- **120 Hz screens:** a slow first 15 seconds, or 5 after loading a state, no longer makes the app fall back to the older frame timing. On an AYN Thor, two heavy games still fell back later, after 17.7 and 25.8 seconds; a light one never did.
- **Skip the unseen right eye** (new setting, Advanced, off by default, experimental): with 3D off, leaves out the second picture some games still draw. It can drop pictures or make them flicker. In one game's title demo on an AYN Thor, draws per frame went from 150 to 84 and the work per frame from 6.10 to 5.12 ms, with the same top picture. It was not tried in play.
- **Save states** that point to files outside the app's save data are refused.
- Some fixes in 0.11.2 are adapted from MIT-licensed forks of this project; thanks to their authors.

## 0.11.1 — Save copies and clearer warnings (2026-12-27)

Release notes: [0.11.1](releases/android-0.11.1.md). Installs over 0.11.0 and keeps games, settings and saves. The changes were checked with automated tests on a PC; none of them was run on a device.

- **Automatic copies of in-game saves:** when a game starts, its save is copied if it changed since the last copy. The newest 3 are kept. Saves over 8 MB are not copied, nor is any save when less than 256 MB of storage is free.
- **Restore ZIP** first copies the save it replaces, and the newest 3 of these are kept too. If that copy cannot be made, nothing is replaced. To go back, choose **Restore ZIP…** and open **Zakuroishi saves**, the game, then **Automatic copies**.
- **Uninstalling:** where Android supports it, it now offers to keep the app's data. Export your saves first anyway.
- **Adding a game:** if the folder holds a `title.so`, the app shows its SHA-256 and asks before it copies it: Skip it, Use it or Cancel.
- **Settings files** no longer hold wireless room settings (password, address, names), and those in older files are ignored.
- **Diagnostics** no longer contain IPv4 addresses.
- **Update check:** it no longer runs at the first start, so you can turn it off first.
- **Screen:** it can turn off while a game is held by the menu, a dialog or a paused clip. It stays on in a wireless room.
- **Warnings** about custom drivers, wireless rooms, and the heat and battery use of fast-forward, unlimited speed and frame generation.
- **Damaged game files and patches** are refused in more cases, instead of freezing the app or using up its memory. This does not cover low-performance mode.
- **About** in the Menu shows the version, the warranty note and the licences.
- [Known risks and limits](known-issues.md#known-risks-and-limits) lists what can go wrong and what you can do about it.

## 0.11.0 — Menu music, safer saves and fewer stutters (2026-12-27)

Release notes: [0.11.0](releases/android-0.11.0.md). Installs over 0.10.4 and keeps games, settings and saves.

**When you update:** Quick Resume spots kept by 0.10.4 are cleared, and low-performance mode does not accept save states made by an older version. Saves made inside a game are not affected, but save inside your game before you update.

- **Menu music** in the library: four built-in tracks or your own song, with a volume setting. It is on by default; turn it off in Appearance.
- **Leaving a game while it saves:** the app lets the save finish first, for up to four seconds, and warns you if it may still be running.
- Saving or loading a state, and rewinding, are refused while the game writes its own save. A refused state save keeps the slot's old picture.
- **Save states in the background** (new option, off by default): the game goes on while a state is packed and written. "Saved" shows once the state is on the storage.
- While a kept spot is still loading, loading a state or starting a clip is refused, and leaving keeps the spot, so it is not lost.
- Changing a game's mods drops its kept Quick Resume spot, which belonged to the old mods.
- **Export ZIP** checks the written file and no longer deletes a file you already had when an export fails. Automatic export keeps the older ZIP when a game was left in the middle of saving.
- **Export settings** now includes the All games settings and the menu music choice.
- The handheld's microphone is closed while the game is paused.
- Fast-forward (toggle) and Enlarge small screen stay on after a pause.
- **Sound** catches up within a second after fast-forward and no longer runs dry in slow motion.
- **Low-performance mode:** play time and last played show in the library, and the app shows only the settings this mode uses. Saving or loading a state is refused while the game saves, and an error that ends the game is now reported. Button combinations are off; shortcuts use one button.
- **Two screens:** on devices with a built-in second screen, games now show the bottom screen there without any setup. The game setting **Bottom screen on second display** has the choices Auto (the default), On, which also uses a TV or other display, and Off. Games in low-performance mode follow it too. The library keeps its own **Bottom screen** setting.
- **Smoother at 120 Hz:** with Screen refresh rate on Auto, 60 FPS games that hold full speed now show every picture evenly on a 120 Hz screen. On an AYN Thor, 2,917 pictures came late in three minutes of one tested game before, and none now. A game that cannot hold full speed this way goes back to the old, less even way, and the app tries again later.
- **Fewer stutters:** a stall of 20 to 50 ms, about every 5 seconds in one tested game on a 60 Hz screen, is gone (32 and 37 in two three-minute runs on an AYN Thor before, none now). Emulation work per frame in that game fell by about 10%.
- Shaders a game needed once are prepared at its next launch. Texture memory is freed and reused in smaller steps, and shader and texture work in the background gives way to the game.
- The sound output stays open over the menu and state loads, instead of being opened again each time.
- Save files are synced to the storage only when the game wrote to them. Window events that change nothing no longer rebuild the picture output.
- **Low-performance mode, smoother play:** fewer writes to the storage while you play, and small draws no longer wait for a shader. If you skip the preparing screen, it stays a little longer until the basic shaders are ready.
- New options to try, all off by default, are described in the [Android guide](android.md): Wait for the fallback shaders at launch, Catch up further after a stutter, Pause added pictures when too slow, Game textures: pooled memory, and Read game data ahead.
- **Picture:** fixes for rare cases of a stale picture or tearing.
- The home screen redraws less during an import, and a video background pauses when the library is idle.
- The app is smaller: about 40 MB instead of 51.9 MB.

Known issue: on a 60 Hz screen, one picture is shown twice about every 4 to 5 seconds. If your screen has a 120 Hz mode, use that.

## 0.10.4 — Quick Resume and speed (2026-12-26)

Release notes: [0.10.4](releases/android-0.10.4.md). Installs over 0.10.3 and keeps games, settings and saves.

- **Quick Resume** (System, off by default) replaces "Continue where you left off". It keeps your spot in the last 3, 5 or 10 games you left. Those games get a mark in the library, and their button says **Resume**.
- You can remove one game's spot when you start it, or clear them all in the All games settings.
- A kept spot is used once. It is dropped when the game's saves have changed since you left, and after an app update, so it can't bring back an old save. Saving inside the game is still the safe way.
- Spots kept by the old setting are removed by this update; your saves are not touched.
- **Speed, same output:** unchanged CPU-drawn screens are no longer processed again each frame, picture copies and texture decoding are faster, and the game thread allocates and re-checks less.
- Sound stretching, used when a game runs slow, is several times cheaper and no longer stalls the sound output.
- Game data reads, HD texture pack indexing and game start are faster.
- A save state that fails to load no longer leaves the running game half-changed.
- The interface does less work: with a game's options card open, the shelf behind it is no longer redrawn, and returning to the home screen allocates less.

## 0.10.3 — Save export, quick menu and settings (2026-12-26)

Release notes: [0.10.3](releases/android-0.10.3.md). Installs over 0.10.2 and keeps games, settings and saves.

- **Settings:** rows no longer carry a "restart" mark; in a game the button says **Save** unless a change needs a restart.
- Most control settings, including button mapping and motion, now apply during a game.
- **Quick menu:** choose its entries, and swipe it in from the left edge without pausing. The swipe can be switched off, or set to pause.
- Rewind: the bound button and the quick menu entry now open the same "Seconds back" choice as the pause menu, instead of jumping back 5 seconds at once.
- **Save exports:** optional automatic export to a folder you choose after a game's saves change (off by default), plus **Export all saves now**.

## 0.10.2 — Home screen fix (2026-12-26)

Release notes: [0.10.2](releases/android-0.10.2.md). Installs over 0.10.1 and keeps games, settings and saves.

- The focused game on the home screen no longer loses its glass backing each time its sway passes through the middle.

## 0.10.1 — Safer saves, a quick menu and fixes (2026-12-25)

Release notes: [0.10.1](releases/android-0.10.1.md). Installs over 0.10.0 and keeps games, settings and saves.

- Fixed stretched polygons in some games when a texture copy uses different line widths.
- **Quick menu:** in a game, set the game speed in percent and switch the frame counter, clock, battery and on-screen controls.
- **Rewind:** choose how many seconds to go back.
- Loading or rewinding is refused while the game is saving, and your resume spot is kept when you leave during clip playback. If a resume spot is lost, you are told once.
- Saving the last moments says when it could not be saved because the game closed too soon, and waits up to 4 seconds when you exit while a clip is being saved.
- Closing **Continue where you left off?** now starts nothing.
- Opening the menu no longer pauses a local wireless room, and members who drop out are removed from it.
- **Mods:** add mods from ZIP files, switch each on or off, and see when a mod's code is not built.
- A failed frame-generation file import keeps the previous shaders.
- **Screen refresh rate:** Auto, 60 or 120 Hz, with Auto as the default.
- **Console language** can follow the device, which is now the default.
- Experimental, off by default: performance hints for helper threads and fast cores, and raised thread priority.
- **Frozen-game log:** after a game has been frozen for 10 seconds, the app logs what it was doing.
- **Crash report:** after a crash, a report file is saved, and you can share it.
- **Button mapping** shows each row's default button.
- Interface fixes: the picture picker works with the D-pad or stick, the stray square on some focused settings rows is gone, and a focused game in the library keeps its glass plate.

## 0.10.0 — Rewind, clips, videos and sharper pictures (2026-12-24)

Release notes: [0.10.0](releases/android-0.10.0.md). Installs over 0.9.1 and keeps games, settings and saves.

- **Rewind** a few seconds, and save the last moments as a clip.
- **Clips:** record what you play and play it back without touching your save. Clips keep the 3D view they were recorded with.
- **Videos:** save a clip as an MP4, or record one while you play, with both screens and the sound.
- **Continue where you left off** and slow motion.
- **Inset** screen layout: one screen small in a corner of the other.
- Gamepad buttons can enlarge the small screen, hold and drag the stylus, or tap a chosen spot of the bottom screen.
- **Redraw text** (off by default): a game's own letters are drawn again as smooth outlines, sharp at any resolution. Very small text stays as before.
- **Texture upscaling** (off by default): Smooth, Crisp or Crisp 4x for the game's own textures where no HD pack has one.
- Anisotropic filtering and an Upscale picture effect, both off by default.
- **Field of view** for the top screen's 3D (80 to 130 percent) and experimental **ambient occlusion**, both off by default.
- **Faster with a second display:** the bottom screen's picture stays on the graphics chip. Super Mario 3D Land at 2x went from 39 to 60 FPS in our test.
- **Lighter 3D:** working out a game's shapes takes less processor time. Super Mario 3D Land needed about a sixth less per frame in our test.
- **Steadier light games:** the emulation stays off a device's slow processor cores, which caused late frames.
- A player with a stalled connection no longer blocks others from joining or playing in a local wireless room.
- Game titles no longer have a striped shadow over bright background pictures, and the side panel's title is fully bright.
- Debug mode can now drive a running game over adb.

## 0.9.1 — Glass on the bottom screen, lighter menus (2026-12-24)

- Fixed a crash that could happen when the app started with the screens swapped.
- **Look** is Glass or Flat (was Simple), changes only panels and buttons, and works with every background; swapped screens now get Glass on the bottom screen too.
- **Low-performance interface** (Auto, On, Off) for the menus, separate from per-game Low-performance mode.
- **Video background** set to Play now plays on slow devices; Auto no longer depends on the look or a game's setting.

## 0.9.0 — Low-performance mode, built-in mods and one full build (2026-12-24)

Release notes: [0.9.0](releases/android-0.9.0.md). Installs over 0.8.3 and keeps games, settings and saves.
Low-performance mode comes from [Pocket Native](https://github.com/whovian64/pocket-native) (MIT), whose
authors are credited in `lowpower/CREDITS.md` and in the app.

- **One full build:** online artwork, local wireless rooms, the in-app updater, interpreter mode and Pin to home screen are in; the app now has [network permission](../SECURITY.md#network).
- **Low-performance mode** (per game, off by default) for slower handhelds or those without Vulkan 1.3, offered on first launch on slower devices.
- **Build native code on the device**, for either mode, no PC needed.
- **Shared in-game saves** between the two modes, with a save copy and a warning for games with updates or DLC.
- **Built-in game mods** (frame rate, 16:9, free camera, model detail) for 13 games, with 60 FPS and No Outlines for more game versions.
- **Native code for mods** (Compile built-in mods, default Auto).
- **120 FPS mods that can run at 60** drop to 60 when the device cannot keep up.
- **True widescreen** for 16:9 and 21:9 top screens.
- **Amiibo** from your own dumps.
- **Run-ahead** (off by default) and **Delay second display by one frame** (off by default).
- **Lighter render passes** for mobile GPUs.
- **Glass or Simple look** and new backgrounds, also in the in-game pause menu.
- **Ocarina of Time 3D at 120 FPS** holds full speed outdoors.
- **Rhythm Paradise Megamix** no longer returns to save selection.
- **Game fixes** for Mario Kart 7 (Mii), Monster Hunter 3 Ultimate, Fantasy Life, homebrew and system applets.
- **Saves:** you are told when storage is full.
- **Controls:** Settings stays open when you press A after using touch.

## 0.8.3 — Games on the bottom screen (2026-12-20)

Release notes: [0.8.3](releases/android-0.8.3.md). It installs over 0.8.2 and keeps games, settings
and saves.

Checked on an AYN Thor (swap, library, exit from Super Mario 3D Land with A, SteamGridDB artwork for ten games) and on an Android emulator in both themes. TheGamesDB was not tried with a real key.

- **Games on the bottom screen:** on two-screen devices, **L3** swaps the screens. The games move to the bottom screen, laid out like a 3DS HOME menu: a toolbar, rows that scroll sideways and an Options | Play bar. The top screen shows the selected game's scene, name, saves and play time. Also in the Menu (Swap screens) and Settings > Interface > Bottom screen, and remembered.
- **Real backgrounds (nightly build only, optional):** with your own free SteamGridDB or TheGamesDB key, downloaded backgrounds are artwork at up to 1920 pixels instead of a 400 × 240 screenshot, and missing logos are filled in. Add a key under Menu > Appearance. Each key stays on the device and goes only to its own site.
- **A confirms again:** in Exit, Restart, Load, Overwrite and the other questions, **A** pressed Cancel instead of the button it was shown on. **A** now confirms and **B** cancels.
- **Search ignores accents:** "poke" finds "Pokémon".

## 0.8.2 — On-screen console for phones and foldables (2026-12-20)

Release notes: [0.8.2](releases/android-0.8.2.md). It installs over 0.8.1 and keeps games, settings
and saves.

Checked on an AYN Thor with Super Mario 3D Land (the console forced on, held sideways) and on an Android emulator at phone, foldable and tablet sizes without a game; not yet played on a phone or a foldable.

- **On-screen console for phones and foldables:** without a gamepad, the app draws a handheld around the game: a foldable becomes a clamshell with a hinge, a phone held upright a pocket console, and a phone on its side a wide one. Both screens, Circle Pad, D-pad, C-stick, ABXY, L, R, ZL, ZR, Select, Start and Home (the pause menu) are there, several fingers work at once, and it follows folding and turning. It replaces the old touch buttons, is on by default and hides while a gamepad is connected or built in. Both are in Settings > Controls.
- **Four console styles:** Settings > Controls > Console style has Zakuroishi (jewel buttons in your theme colour), Classic (after the first 3DS, so without C-stick, ZL and ZR), New (after the New 3DS, with coloured buttons) and Simple (only see-through buttons and bigger screens).
- **The bottom screen stays live:** on two-screen devices, tapping Game settings, Artwork, Game files or Saves while another window is open now switches to it. Unsaved changes are asked about first.
- **Back no longer flashes** when L and R switch settings pages.

## 0.8.1 — Choose your artwork, six colour schemes, interface fixes (2026-12-20)

Release notes: [0.8.1](releases/android-0.8.1.md). It installs over 0.8.0 and keeps games, settings
and saves.

Checked on an Android emulator at the AYN Thor's two screen sizes, at 640×480 and on a phone; not yet run on a device.

- **Choose each game's artwork:** a game's options > Artwork picks its icon, cover, logo and background, from a picture on the device or, in the nightly build, from GameTDB and libretro. Icons are up to 512×512 instead of the game's own 48×48. Your choices survive a later Download artwork.
- **Covers as tiles:** Menu > Appearance > Tile pictures shows covers instead of the game icons across the library.
- **Download artwork asks first (nightly build only):** choose covers, logos and backgrounds, and whether covers become the tiles. It moved up in the Menu.
- **SteamGridDB (nightly build only, optional):** add your own free key under Menu > Appearance for more pictures. The key stays on the device and goes only to SteamGridDB.
- **Six colour schemes:** Menu > Appearance > Colour has Garnet (as before), Sapphire, Emerald, Amethyst, Amber and Onyx, in light and dark.
- **Game files opens the Files page:** it opened Quick settings before.
- **Settings no longer stack:** on two-screen devices, tapping the bottom screen while settings were open opened them again and again.
- **Interface sounds can be heard:** they were about 16 dB too quiet and followed the ring volume; they now follow the media volume.

## 0.8.0 — New 3DS-style interface (2026-12-19)

Release notes: [0.8.0](releases/android-0.8.0.md). It installs over 0.7.0 and keeps games, settings
and saves.

- **The interface is closed source from this version on.** The emulator stays open under MIT. This
  repository keeps the emulator and the last open interface (0.7.0); the published APKs add the new one.
- **New 3DS HOME:** the library has been rebuilt from scratch. Opening the app is like opening a 3DS: a garnet hinge light comes on, both screens tilt up, and your games cascade out from the one you played last. The top screen is a shelf of thick, light-catching tiles; the selected tile lifts, tilts and is ringed in garnet. The bottom screen (or a panel, sheet or strip on single-screen devices) is a card for that game: your last scene, play time, save states and a Play button. The layout adapts live to dual screens, phones in portrait and landscape, foldables (unfolded, a foldable becomes a 3DS with a hinge band), tablets and small dual-screen handhelds, keeping your place when you rotate or fold. The app now runs full screen with its own clock and battery. **Controller change:** X now opens a game's options (the card flips over) and Y moves into the card and its saves; before, Y opened Settings and X opened Saves. Select searches, L2 and R2 change the grid size, L and R turn pages. B never leaves the app.
- **New logo colours:** the garnet stone is redrawn as clean facets in the colours of the new interface, in the app, the launcher icon and the docs.
- **Online artwork (nightly build only):** off by default; Menu > Appearance > Online artwork shows each game's cover, logo and title screen on its card, and Menu > Download artwork fetches them for the whole library. It sends the game's code to GameTDB and its name to libretro on GitHub, so the nightly APK also has `ACCESS_NETWORK_STATE` for the Wi-Fi only choice.

## 0.7.0 — Custom and Hybrid layouts, screen rotation, microphone, picture effects, 0.5× to 5× resolution (2026-11-26)

Release notes: [0.7.0](releases/android-0.7.0.md). It installs over 0.6.1 and keeps games, settings
and saves. Items marked "host-checked, not run on device" were checked on a PC only.

- **Characters no longer tear with frame interpolation (upstream Zakuro, not run on device):** when a bone turned fast or the camera slowed down, the pictures in between tore characters and their outlines, as seen in Pokémon Ultra Moon. Each part now moves as one.
- **Bloom glows when drawn scaled up (upstream Zakuro, not run on device):** above 1×, Ultra Moon's bloom showed copies next to bright things instead of a glow. It now glows; 1× is unchanged.
- **Faster copies out of drawn pictures (upstream Zakuro, not run on device):** a game that copies a texture out of a drawn picture now does it on the GPU, so games that do this every frame run faster.
- **Pick colour (host-checked, not run on device):** Background colour → Custom has a Pick colour button with Red, Green and Blue sliders and a swatch, so the colour can be set with the D-pad, without a keyboard.
- **Faster ETC1 HD-pack hashing (host-measured, not run on device):** looking up an ETC1 texture in an HD pack is about 18% faster; on a PC a 512×512 lookup went from 737 to 611 µs. Matches are unchanged.
- **Desktop build:** rustix updated to 1.1.6. The Android app does not use it.
- **Settings that depend on another choice hide until it applies (host-checked, not run on device):** the Custom layout numbers show only for Screen layout Custom, the custom colour only for Background Custom, the shader file only for Custom shader and Effect strength only with an effect; hidden values are kept
- **0.5× rendering resolution (host-checked, not run on device):** Rendering resolution offers 0.5× below 1×, drawing the screens at half the console's size for the lowest GPU load; a GPU that can't blit depth buffers draws at 1× instead and logs it. 1× to 5× draw exactly as before.
- **Display settings are easier on a gamepad (host-checked, not run on device):** percent and gap sliders move one unit per D-pad press instead of a quarter; Background colour and the Custom layout numbers have their own headings
- **D-pad mode (host-checked, not run on device):** Controls → D-pad mode → Circle Pad makes the D-pad drive the Circle Pad at full tilt, for games that only read the stick
- **Swap screens with a sideways screen rotation (host-checked, not run on device):** with Screen rotation set upright (clockwise or counter-clockwise), swapped screens are no longer squashed to a landscape shape; each keeps its own shape on its side, in every layout.
- **Microphone (host-checked, not run on device):** Audio → Microphone → Handheld microphone lets games that listen hear the handheld's microphone while they sample it; Android asks for the microphone permission the first time. Off, the default, keeps the silence of before; Blow into microphone still works with both.
- **Custom screen layout (host-checked, not run on device):** Display → Screen layout → Custom places each screen by six settings in percent of the display (left, top and width of the top and the bottom screen), set with the controller, no drag editor; screens keep their shape, stay inside the display and may overlap with the bottom screen on top; touch uses the bottom screen and Cycle layout includes it after Hybrid.
- **Background colour (host-checked, not run on device):** Display → Background colour sets the colour around the screens (black, dark grey, grey, white or a custom #RRGGBB)
- **Screen rotation (host-checked, not run on device):** Display → Screen rotation turns both screens upright (clockwise or counter-clockwise) or upside down inside the display, for book-style games held sideways; touch turns with the screens.
- **Screenshot of both screens (host-checked, not run on device):** Screenshot (pause menu or button) saves the top screen above the bottom screen in one PNG at the current resolution, as before in `Pictures/Zakuroishi`.
- **Hybrid screen layout (host-checked, not run on device):** Display → Screen layout → Hybrid shows the top screen large with a small copy of it above the small bottom screen in a column beside it; touch uses the small bottom screen, Small screen size sets the column, and Cycle layout includes it after Large top.
- **Fast-forward toggle button (host-checked, not run on device):** Button mapping can bind Fast-forward (toggle): one press turns fast-forward on, the next turns it off; the hold-to-run Fast-forward button works as before.
- **Library sorting (host-checked, not run on device):** Menu → Sort switches the library between Last played (default, as before), Name and Play time, and remembers the choice.
- **Turbo and Blow into microphone (host-checked, not run on device):** Button mapping can bind Turbo (held, it repeats the A, B, X and Y you hold about 15 times a second) and Blow into microphone (held, the game hears blowing, for games that ask you to blow).
- **Less work per draw on the CPU vertex path (host-measured, not run on device):** each worker thread reuses its vertex input buffer instead of allocating about 1 MB per large draw; on a PC a 4096-vertex draw's copy and decode went from 172 to 46 µs.
- **Clearer feedback (host-checked, not run on device):** pressing Play or another import while an import runs says why nothing happens; the progress line says to keep the app open and its numbers no longer jitter; on the Storage screen a failed delete is shown in a dialog, Cancel returns to the list without scanning again, and small items show their size in KB.
- **Games start only from the app, frontends and shortcuts (host-checked):** a `zakuro://game/…` link in a web page no longer opens Zakuroishi; frontends and home-screen shortcuts are unaffected.
- **Cycle layout button (host-checked, not run on device):** Button mapping can bind Cycle layout, which switches between the screen layouts while playing (not with two displays); the saved layout is unchanged.
- **Faster HD-pack lookups (host-measured, not run on device):** a texture whose size and format no pack picture is named for skips both pack hashes (on a PC 45-820 µs to 0 per miss); matches are unchanged. Turning off Fast texture decoding also turns this filter off.
- **Easier to read on a handheld (host-checked, not run on device):** setting descriptions are 16sp instead of 14sp, and at large font the library's details line keeps two lines so the game name is not cut.
- **4× and 5× rendering resolution (host-checked, not run on device):** the Rendering resolution setting offers 4× and 5× besides 1× to 3×; they need much more GPU memory and can slow the game.
- **Custom picture shaders (host-checked, not run on device):** Display → Picture effect → Custom shader draws the screens with your own GLSL function from the app's `shaders` folder (see docs/android.md for the interface and an example); a file that is missing, too large or does not compile shows the normal picture and a message with the first error. 2D only.
- **Picture effects (host-checked, not run on device):** Display → Picture effect applies Sharpen, Vivid colours, Scanlines or Smooth edges to the screens, with a strength setting; off by default, and off costs nothing extra.
- **Texture packs with extra bytes in their pictures import (host-checked, not run on device):** a PNG with bytes after its end marker, which some pack tools leave, was refused as "Incomplete PNG image"; such bytes are now ignored, while truncated pictures, a missing end and bad checksums are still refused. Found with a Majora's Mask 3D HD pack where 89 of 1,624 pictures had them.
- **Dump textures (host-checked, not run on device):** an Advanced setting saves each new texture a game uses as a PNG named for a texture pack, in the app's folder under `Android/data`, as a start for making HD packs.
- **Controller polish (host-checked, not run on device):** Add cheat opens with the name field selected; L1/R1 in library dialogs scroll without moving the selection off the button; an open Game files page shows a finished import (update or DLC, camera picture, cheats) without reopening it; button-hint chips grow with large font instead of clipping.
- **Updater and rooms hardening (host-checked):** the in-app updater talks only to the exact GitHub hosts a release download uses; a room closes connections beyond 64 that have not said hello yet.
- **Screen gap and small-screen size:** Display settings add space between the screens in Stacked and Side by side, and set the size of the small screen in Large top (gap seen on the AYN Thor; Large top sizes and touch not run on device).
- **Faster texture decoding:** textures are decoded tile by tile, 1.4 to 3.3 times faster on a PC test per format; on the AYN Thor Ultra Moon draws correctly at 60 fps. Device frame-time gains not measured yet.
- **Sturdier rooms (tests on Windows and Linux; on the AYN Thor a hosted room took a 10-emoji nickname and cut a 300-character game name to 64):** a room now turns away nicknames over 40 bytes and cuts game names to 64 bytes, drops a member that stops receiving instead of waiting on it, caps what a console keeps unread at 4 MiB, and a console refuses a malformed answer from a host instead of stopping.
- **Controller fixes (checked on the AYN Thor):** A on a text field (Add cheat, Game name, room settings) opens the on-screen keyboard; Start no longer confirms a destructive dialog such as Discard changes or Remove cheats; L1/R1 scroll long library dialogs such as Setup help; A acts on what had focus when it was pressed, not when it was released; the pause menu scrolls when it does not fit (large font not run on device).
- **Play time survives a crash (checked on the AYN Thor):** it is saved every minute while a game plays, so a game that is killed loses at most a minute instead of the whole session.
- **Camera picture (loading checked on the AYN Thor; a game scanning it not run on device):** Game files → Camera picture… chooses a picture, such as a QR code, that the game's cameras see instead of black. See [android](android.md#camera-picture).
- **Cheat log:** when cheats change a game's code, the log names the first cheat or enhancement and the address it wrote, and the enhancements a game's settings switch on are logged. On the AYN Thor this showed that Ultra Moon's "1 functions run in the interpreter" line came from its No Outlines enhancement patching code, as it should, not from a player's cheat.
- **Local wireless (nightly build only; on the AYN Thor with a PC test client, not yet with two consoles in a game):** a game can join or host a room in Settings → Advanced → Local wireless, to play with another Zakuroishi or the Zakuro PC build. A hosted room can be given a name, and the pause menu can leave the room or join it again. A room that cannot be opened or joined says what to change. See [android](android.md#local-wireless).
- **Cheats in a running game (checked on the AYN Thor):** pause menu → Settings… → Cheats… switches the imported cheats, and a switch applies at once instead of at the next start. See [android](android.md#cheats).
- **Add cheat… (checked on the AYN Thor):** type a cheat's name and codes in Game files or the Cheats… list; it is added switched on.
- **Stick directions on buttons (checked on the AYN Thor):** Button mapping can bind a button to a Circle Pad or C-stick direction.
- **Mods… in Game files (list checked on the AYN Thor; removing a part not run on device):** lists what a game's mods change with their size, and removes one part (for example only the code patch) or all of them.
- **Updates and DLC (import, refusal, removal and Storage checked on the AYN Thor with a test file; a real update or DLC not run on device):** Game files → Import update or DLC… adds a game's decrypted update, DLC or Download Play child; the game uses them from its next start. See [android](android.md#updates-and-dlc).
- **Fixed (host-checked, not run on device):** importing cheats or settings, reading a driver's header and exporting or patching frontend files used Java stream methods that exist only from Android 13; on Android 11 and 12 they would have stopped with an error. A host check now refuses those methods in the app's source.

## 0.6.1 — Faster intro with frame generation, upstream Zakuro merge, clearer save-state messages (2026-11-17)

Release notes: [0.6.1](releases/android-0.6.1.md). Tested on one device, an AYN Thor; see
[testing](testing.md). Make an in-game save before updating: save states from 0.6.0 and earlier no
longer load.

- **Updater (nightly build only):** more than one nightly a day is now offered (tag
  `nightly-YYYYMMDD.N`); builds from before this see only the next day's nightly.
- **Frame generation:** new switch **Prepare while the game loads**
  (`frame_generation_prebuild`, Advanced, on by default) builds the generation graph before the
  game's first picture instead of at it. On the Thor the build took 465 ms and stalled Ultra Moon's
  intro (window 1 at ~91% speed vs 98.5% with generation off); now it happens during loading. On
  the Thor, intro window 1 ran at 99.5% / 98.2% instead of 90.8% / 90.4%, and the worst frame fell
  from 526 ms to 46-122 ms; loading takes about 0.4-0.5 s longer.
- **Fixes:** Exit to library no longer crashes the game process (which also lost the play time), and "title.so" in the help text is no longer a link.
- **Updates from inside the app (nightly build only; on the Thor it found, downloaded and verified a newer nightly, install not tested):** Menu → Check for
  updates… finds a newer release on GitHub, downloads it, checks it against the release's
  `SHA256SUMS` and the app's own package name and signing key, and offers Install / Later.
  Check for updates when the app opens (on by default) does this at most once a day and stays
  silent on failure. Nothing older is offered. Install is refused while a game is running.
  See [android](android.md#updates-from-inside-the-app).
- **Nightly builds contact GitHub (nightly build only):** the nightly APK now has `INTERNET`,
  `REQUEST_INSTALL_PACKAGES` and `UPDATE_PACKAGES_WITHOUT_USER_ACTION`; the stable APK still
  has no permissions. `build-windows.ps1` adds them only when the version name contains
  `-nightly` and fails if a stable APK has `INTERNET`.
- **Build (affects nightly builds only):** nightly version names carry their tag date, `-VersionName 0.6.0-nightly.YYYYMMDD`
  for tag `nightly-YYYYMMDD`, so the updater can tell nightlies apart. A name containing
  `-nightly` (no longer only ending in it) turns on the nightly features.
- **Upstream Zakuro after 0.2.32 (run on the Thor, build `3fc4ad1`):** merged `fearkov/zakuro` up to `3fe7b15`:
  recompiled code that reads the clock, takes and lets go of a mutex and skips clock-polling loops
  itself (`spin.rs`); GPU draws that set, copy and hash only what changed (vertex arrays kept across
  batches, strips drawn as strips, lighting tables found by hash, descriptors pushed only when they
  change); multiply hashes instead of SipHash; Cranelift stack probes; the 3DS microphone service
  (games hear silence; there is no Android microphone input). 3dsrecomp moves from `73b8f9c` to
  `730fbac` (ABI 8, generation 6). Existing ABI 4/5 `title.so` files still load and run: 3dsrecomp
  accepts ABI 4 to 8 and the mutex lending is used only for ABI 8 code; rebuilding with
  `build-title` gets the new speedups. Import and Replace native game code now accept ABI 4 to 8.
  Left out: the macOS Pro Controller reader (`4bae63f`), desktop only. On the Thor, the
  `kept_arrays` A/B showed no difference and an old state was refused.
- **Save states from earlier versions no longer load:** the microphone service changed what a state
  holds, so loading an older state shows "Quick state not loaded: it was made by another version
  of Zakuroishi" (or "Slot N …") and changes nothing; the file is kept. In-game saves are not
  affected. Save and load messages now name the quick state instead of calling it slot 0.
- **New switch, Advanced → Keep vertex arrays on the GPU** (`kept_arrays`, on): upstream's
  vertex-array heap; turn off to compare. See [android](android.md).

## 0.6.0 — Library tiles, simple settings, pause menu lists, hotkeys, cheats, Rest in 60 FPS scenes (2026-11-16)

The release APKs were published without a device run and smoke-tested on the Thor afterwards on
2026-11-16: install over an earlier test build (version code 15), the stable and nightly builds
over each other, the library, and Pokémon X on its first screen. Installing over the released 0.5.0,
play past the first screen, saves, the Pin action, a ROM-only import and the second screen were not
run ([testing](testing.md)). The
features were checked on one device, an AYN Thor, on 2026-11-15 and 2026-11-16 with earlier builds
of this branch, see
[testing](testing.md) and
[testing](testing.md). Release notes:
[0.6.0](releases/android-0.6.0.md). Two features were not run on the device beyond that and are only in the
nightly build (version name `0.6.0-nightly`): importing a game without native code, and Pin to
home screen. 0.6.0 refuses a folder without native code and hides Pin to home screen.

- **Library:** games are tiles with their own icon, most recently played first, with play time.
  The focused game's details show under the header and, on a second screen, large with Play,
  Settings and Saves buttons. The header is Add game and Menu (Start); Setup help, Frontends,
  Storage and the exports are in Menu. In the nightly build only, a game can be pinned to the
  home screen.
- **Settings:** a game's settings open on a short page with a preset (Battery, Balanced, Quality),
  resolution, the texture pack and twelve common settings; everything else is under
  All settings. **Default settings** in Menu apply to every game until a game changes them, and
  changed rows are marked. The comparison switches moved to Advanced. Preset values are a first
  guess, not measured.
- **Pause menu:** Save state and Load state each open one list (quick slot, then slots 1-9);
  X saves and Y loads the quick slot (seen on the Thor). Cancel or B goes back to the pause menu instead of
  resuming. New tiles: HUD on/off (clock and battery, no restart) and Screenshot (top screen,
  saved to Pictures/Zakuroishi).
- **Games without native code (nightly build only):** a folder with only a decrypted ROM can be
  imported and runs in the interpreter; native code can be added later from the game's settings.
  Not run on a device. 0.6.0 refuses such a folder before copying anything and says the nightly
  build can import it. See [native library](native-library.md#importing-without-native-code).
- **Build:** `build-windows.ps1 -VersionName 0.6.0-nightly` builds the nightly from the same
  tree. A version name ending in `-nightly` turns on the features above that were not run on a
  device; the stable and nightly APKs share version code 16 and the signing key, so either
  installs over the other.
- **Hotkeys:** a controller key can be mapped to quick save, quick load (asks first), swap
  screens, screenshot or the pause menu. Swap screens, screenshot, quick load, the pause menu
  and quick save were seen on the Thor.
- **Save-state thumbnails:** each slot shows a small picture of where it was saved. Seen on the
  Thor for a new save and in the Load state list; an older state shows a blank tile.
- **Cheats:** Game files has Import cheats (one text file in the common cheat format), a switch
  per cheat and Remove cheats; the file is kept when the game is imported again. Seen on the
  Thor with a harmless two-cheat file: import through the file picker, the Cheats… list with a
  switch each, the core logging "2 cheats in <file>, 1 of them on" at the next start, and Remove
  cheats (no cheat line at the next start). Not run: keeping the file across a re-import of the game, a rejected (invalid) file, and a cheat that really changes game memory.
- **Frame generation:** new switch **Rest in 60 FPS scenes** (`frame_generation_rest`, on by
  default; it is on because it was the better side in every measured window and changed nothing in 30 FPS scenes; a game with the setting stored keeps its value). At 4× a title or intro the game draws at 60 ran at 75-80% speed; with the switch the
  game's own pictures are shown there. On the Thor with the panel at 120 Hz and 4×, Ultra Moon's intro held 100.1-100.5% with it on and
  stayed at 88.7-93.8% with it off (two launches per side, after the first two windows); the panel
  then shows about 60 distinct pictures a second there instead of about 107. At 2× on a 60 Hz
  panel the first window was 88.4% on and 52.9% off, one launch each. Other games, the stock
  driver and input delay are not measured.
- **Fixed:** confirmation dialogs inside game settings (Discard changes?, Remove cheats?, Clear
  shader cache?) opened with no button lit; they now select Cancel or Keep editing on opening. Seen on
  the Thor for Discard changes?.
- **Fixed:** importing your Lossless.dll from the in-game settings closed the game; the button
  is now only in the library.
- **Build:** the Windows APK build passes the classes to the dexer as one jar. The class list
  had outgrown the command line limit.
- **Save slots:** the slot list now opens with its first row selected. In 0.5.0 nothing was
  selected until the D-pad moved, so A did nothing at first. Checked on the Thor, see
  [testing](testing.md).
- 0.5.0 was checked on the Thor on 2026-11-15: launch, play, save slots and the
  `request_wait_idle` switch. The software keyboard dialog and mod stacking were not reached.

## 0.5.0 — Save slots, stacking mods, the software keyboard, Pocket Native core fixes (2026-11-09)

Released without a device test: host checks and CI only, see the [release notes](releases/android-0.5.0.md).

- **Software keyboard:** a game asking for a name or other text (Ocarina of Time 3D's file name)
  now gets an Android text dialog with the game's own buttons. Before, nothing appeared and the game
  waited forever.
- **Save states:** **Save to slot…** and **Load from slot…** in the game menu keep up to 9 states
  per game, listed with the time they were saved. **Save state** and **Load state** still use the
  quick slot, slot 0, as before.
- **Mods:** a mod can be added on top of a game's current mods or replace them; files from the
  newer mod win, and two mods that both change game code are refused. **Remove mods** deletes a
  game's mods and keeps its texture pack. A mod folder is found when you pick a folder above it.
  An `exefs/` banner, icon or logo is ignored. ZIPs still need extracting first.
- **Ported from Pocket Native:**
  - A request to a system service no longer waits when no other thread is ready to run, so an
    idle core doesn't wait for the GPU on every request. The old wait is the Performance switch
    `request_wait_idle`, off by default.
  - Closed timers leave the timer list, and a timer is never listed twice.
  - Country code lookups in the system settings service.
  - Writing a sound voice's filter settings no longer turns the filter on.
  - Geometry shaders in fixed primitive mode (Kid Icarus: Uprising).
- Quick states saved by 0.4.0 may fail to load, with a message, because a sound filter's state
  changed. Saves are not affected.

## 0.4.0 — Upstream 0.2.32, Tools menu, save-editor backups, release signing key (2026-11-07)

Checked on the Thor on 2026-11-07, see
[testing](testing.md). Release notes:
[0.4.0](releases/android-0.4.0.md).

- **Merged upstream Zakuro 0.2.32** (`c856685`), so upstream's history is part of this branch instead
  of ported commits. The fork's shader, texture and upload switches stay. Checked against the build
  without it, see [testing](testing.md).
- **Quick states** made before this are refused with a message naming both versions, because the
  emulator's version changed. Make new ones. In-game saves are not affected.
- **CI:** the container APK build works again. It had failed on Java source encoding and on reading
  the APK a root container wrote, and the checksum file now holds a bare file name.
- **Tools menu** in the library header.
  - **Storage** lists old imports, previous native code, texture and mod backups and unfinished
    imports with sizes, and deletes one at a time after a confirm. It never lists an active
    import or anything in `savedata`. Deleting an old import also deletes its quick states. It
    refuses while a game or import runs (that refusal has not been tried on a device).
  - **Export diagnostics** writes app, device and log details to a text file. Picker addresses
    are removed; file paths remain.
  - **Export settings** and **Import settings** use a JSON file of per-game settings, controller
    mappings and enhancements. No drivers, saves or ROMs. Import refuses the whole file on any
    invalid value.
- **Imports** keep the larger of 256 MiB and 5% free and report running out of space plainly.
  Replacing mod parts is all-or-nothing.
- New games, replaced native code and drivers show a SHA-256. Libraries from an older generator get
  a rebuild hint. Damaged table counts are rejected at import. A library built for Pocket Native is
  named as such.
- **Save editors:** the 3 newest backups of the in-game saves are kept before an editor writes,
  skipping unchanged ones, as `savedata/TITLE_ID/user.backup-<ms>`, browsable read-only under
  `:backups` in each game's folder in the file picker. `user.previous` is now only the recovery
  copy from Restore ZIP.
- **HUD:** battery watts appear only once the unit is certain (a reading of 20000 or more means
  microamps for that session); a device reporting milliamps never shows watts. One message appears
  if the HUD can't be shown.
- **Texture packs:** a failing reader no longer aborts or leaves an HD texture stuck; the original
  texture is used.
- **Frontends:** `file://` launch URIs are no longer accepted. `zakuro://game/ID` still launches.
- **Signing:** new builds use a release key, with a lineage from the old development key, so they
  install over published APKs and keep your data. Fingerprints are in the README.
- **Build:** CI compiles the Android code and builds the APK. Container downloads are verified. The
  3dsrecomp dependency is pinned.
- Tried and dropped: a switch sharing the second display's picture with the main renderer. It
  removed the CPU copy (`cpu_bottom` 300 to 0 per window) but changed no speed, present, latency or
  gap figure within noise, so it is not in the code (it stays on the `framegen-lsfg` branch).
- Docs: `SECURITY.md`, [known issues](known-issues.md), the signing fingerprint in the README, a list of
  [ported upstream changes](upstream-desktop.md#ported-upstream-changes), and corrections to the
  "60 FPS" wording in the 0.1.7 and 0.2.0 notes (display refreshes, not new game pictures).

## 0.3.1 — Optional frame generation with your own Lossless Scaling, code mods, 120 Hz pacing fix (2026-11-07)

- **Mods that change game code can be imported.** **Import mod…** now takes `code.ips`, `code.bps`,
  `code.bin` and `exheader.bin`, and `zakuro-build-title` takes a data folder to build a `title.so` with them.
  `svcOpenProcess` and `svcControlProcessMemory` exist now, which Magikoopa-style mod loaders call first;
  without them the Ocarina of Time 3D free camera mod stopped the game on its first frame.
- **Games no longer run fast on a panel that stays at 120 Hz.** With vsync pacing on such a
  panel, games ran at 102% with the sound lag sawing between 100 and 450 ms. The loop's 61 Hz
  ceiling set the pace; it now measures its pace and uses exactly 60 Hz once it runs faster
  than a 60 Hz panel could show. 0.3.0 was affected. A 60 Hz panel keeps the old ceiling.
- **Frame generation, experimental and off by default** (`frame_generation`,
  `frame_generation_multiplier`, `frame_generation_flow`). Shows pictures made between the
  game's own with the MIT lsfg-vk 1.0 code and the shaders of **your own Lossless.dll**, which is
  never included or downloaded. Performance settings → **Import your Lossless.dll…** translates
  it on the device and deletes the app's copy. Needs Turnip. Unaffiliated with Lossless Scaling
  and its developer. On the Thor, Ultra Moon: 119 presents/s from 30 game fps at 99.7% speed;
  screens that draw at 60, such as the title and intro, reach only about 95 fps at about 80%
  speed with x4. With Android holding the screen at 60 Hz, x4 ran the game at half speed, so it
  now switches itself to x2 and says so (that switch not yet run on a 60 Hz screen). Numbers in
  `testing.md`.
- With the switch on and no imported shaders the game starts normally without it and says so.
  Frame generation and frame interpolation turn each other off in settings.

## 0.3.0 — Orange controller menus, romfs mods, sound in step, frame interpolation measured (2026-11-04)

- **Frame generation measured on the Thor.** The existing Frame interpolation setting
  takes Ultra Moon from 30 to 58-60 distinct pictures per second on Turnip at unchanged
  game speed. It stays off by default: on the stock Qualcomm driver the game fell to
  65-77% speed. The HUD and the benchmark line show `distinct` pictures per second
  (`game_fps distinct_fps between rough off_beat`); `device-test.sh latency` and `shots`
  are added.

- Settings reorganised: everyday options first; troubleshooting switches moved to a new Advanced page.
- **Optional: finish shader warm-up before the game starts** (`warm_before_start`, off).
  The first frame waits, 30 s at most, for the remembered vertex programs and GPU
  pipelines; the log says how long it waited and how many were warmed.
- **Sound stays in step with the picture.** Under vsync the game runs 0.3% fast and
  0.2.0's sound queue filled to its 250 ms cap; Android now uses the desktop queue
  (time stretch, fade instead of hard silence, no silent buffer on a busy lock)
  with a learned rate trim: 100–125 ms behind instead of ~230 ms
  (`audio_queue_managed`). The benchmark line logs `audio_queue_ms`/`audio_underruns`.
- **Low-latency sound switch, off.** `low_latency_audio` asks AAudio for a FAST track
  without the RAW flag the Thor's output lacks; the Thor still gets a normal track,
  because a system-wide software Equalizer on the output mix denies FAST to every app.
- **Quick taps are no longer lost.** A button pressed and released between two frames
  used to never reach the game; it now counts as pressed for one frame
  (`latch_short_presses`, controller keys, hat, triggers and touch). The benchmark
  line counts such presses as `short_presses`.
- **Vsync queue switch, off.** `short_vsync_queue` asks for the surface's minimum
  swapchain images (3 instead of 4 on the Thor) under vsync pacing: on Turnip a frame
  reaches the screen 40 ms after it is ready instead of 57 ms, with no extra late frames;
  on the stock driver it changes nothing (16 ms) and adds a few late frames, so it is off.
  The image count is logged with the present mode.
- **Menus.** One orange palette from the logo for dark and light mode, used by the
  library, settings and in-game menus. Every control shows focus (solid orange with
  a ring; rows get an orange outline). The pause menu is a 2x4 grid with Resume
  focused; Load state and Exit ask first with Cancel focused. The library opens
  with Play focused; L1/R1 page, Y opens Settings, X Saves, B no longer exits.
  Settings: Start = Done, "Discard changes?" on B, X clears a binding, defaults
  marked, Performance grouped with everyday options first.
- **Romfs mods on Android.** Game settings → **Import romfs mod…** takes a Luma3DS
  or Citra mod folder and copies its `romfs/` and `romfs_ext/` into the game's mods
  folder, which the core already lays over the game's files at launch. Mods with
  code changes (exefs, code.bin/ips/bps, exheader.bin) are refused, since the game
  runs its prebuilt native code; a folder named for another title id is refused.

## 0.2.0 — ABI-5 game code, upstream 0.2.31 renderer, save editors (2026-11-03)

- **Upstream Zakuro 0.2.31 renderer and CPU work.** Draws are shaded on other
  threads ahead of the walk that draws them (`shade_ahead` renderer option),
  decoded textures are read again only once memory was written over them,
  mipmapped textures sample their smaller sizes, and the CPU vertex JIT compiles
  quickly first and again in full once a program is hot (both through the two
  queued `shader jit` workers; warm-up compiles in full). Plus framebuffer flip,
  projected texture and stencil fixes.
- **Recompiled code runs svcs in place (3dsrecomp ABI 5).** The pinned generator
  moves to `73b8f9c` (ABI 5, generation 5); `build-title` now makes ABI-5 code.
  ABI-4 libraries still load and run; rebuild them for the faster code. Memory
  access is unchanged (page tables and callbacks, no fast memory). Pocket Native
  fast-memory libraries stay rejected.
- **Save editors can open saves directly.** Zakuroishi lists each game's in-game saves
  in Android's file picker (**Zakuroishi saves**), so editors such as PKForge open and
  write them in place without root or a copy. Writes are refused while the game runs
  and back the saves up to `user.previous` first; nothing can be created, renamed or
  deleted there.

## 0.1.9 — Zakuroishi, shader warm-up and hitch fixes (2026-11-01)

- Rename the app to **Zakuroishi** and add the supplied logo to the library
  header, launcher and recent-app identity. Preserve the original SVG alongside
  Android vector/adaptive-icon resources; both APK build paths compile them.
- Keep the Android package, signing identity, JNI interface, game/save storage,
  deep links and frontend reference identifiers compatible with existing installs.
- Restore vsync pacing at normal speed (**Performance → Pace to display refresh**,
  on by default). 0.1.8 used mailbox at every speed; on the Thor at 3× + HD that
  held 365 of 375 presents on 16.7 ms versus 374 of 376 with vsync. Fast-forward
  still uses mailbox, and the presenter switches live when it starts or stops.
- Guard GPU vertex shaders on the system driver (**Guard GPU vertex shaders**, on
  by default): the stock Qualcomm driver throws from pipeline creation and the
  process aborts, so the game starts on Auto with a message instead.
- Persist compiled GPU pipelines on Android. The per-title pipeline cache only
  resolved `XDG_CACHE_HOME`/`HOME`, which Android apps lack, so every session
  recompiled every pipeline. It now lives in `files/cache/zakuro/pipelines/
  <TITLE>.bin` (2.2 MB for Ultra Moon after a battle). **Settings → Clear shader
  cache** deletes it for one game.
- Compile CPU vertex programs on two queued worker threads instead of a thread
  per program. A battle start compiled ~10 programs (7–70 ms each) at once, which
  starved the emulation thread; the worst battle-start frame fell from 113 to 71 ms.
- The hitch log line reports GPU pipelines and CPU vertex programs compiled since
  the previous line; module loads log their code-check time.
- Add **Turnip: render in system memory** (off by default), which sets Mesa's
  `TU_DEBUG=sysmem` for custom drivers to test the corner-block artifact.
- Cut HD-texture upload cost at battle start. Profiling on the Thor showed battle-start
  frames were spent uploading HD pictures on the emulation thread: a driver memory
  allocation per picture plus a large staging copy, and a 2 ms budget that let one big
  picture through every frame. Four switches under **Performance**, all on by default:
  pooled upload memory, a per-frame upload size limit, background picture copies and
  block-wise ETC1 decoding with HD-pack size pre-checks. Same build on the Thor, one
  battle each: worst battle-start frame 73 ms with all four off, 55 ms with them on.
- **Fast texture decoding** now covers every 3DS texture format, not only ETC1: whole
  textures decode tile by tile with the format chosen once (RGBA8 4.7×, RGB565 2.3× on
  a desktop CPU, bit-identical). On the Thor the worst battle-start frame fell from a
  mean of 53.8 ms to 37.6 ms (3 alternating runs each, 46–64 ms vs 37–38 ms).
- Fix the in-game HUD: clock, battery and FPS were collected but never drawn, because
  NativeActivity takes the game window's surface and views added to it don't render. The
  HUD now has a window of its own (touches pass through). It also shows battery
  temperature and power draw, and with **Show native FPS** the emulation time per frame,
  the worst frame and slow frames (> 20 ms) of the last second, and shader compiles.
  The on-screen Pause button is now **Controls → Show pause button**, off by default
  (Back or the controller's menu button pauses). The touch controls (button bar, Circle
  Pad, C-stick) had the same problem and now get windows of their own too; when they
  auto-hide for a gamepad their windows also stop taking touches.
- **Warm up shaders at launch** from earlier sessions (two switches, on by default).
  Gameplay monitoring showed the worst spikes (38–67 ms) were CPU vertex processing on
  the interpreter while new vertex programs compiled. Each game's vertex program
  sources (`files/cache/zakuro/programs/<ID>.bin`, the game's shader words, never
  machine code) and the GPU pipelines it used (`pipelines/<ID>.keys`) are now saved and
  compiled in the background at the next launch, behind anything the game asks for.
  Files are validated on load and rewritten when bad; **Clear shader cache** removes
  them too. Thor, 3 alternating runs each after one recording session: worst
  battle-start frame 66.7 → 41.3 ms mean, biggest vertex spikes 24–43 → 12–18 ms.
- Look textures up in the HD pack on a background thread (**HD textures: look up
  pictures in the background**, on by default). The lookup decodes each new texture a
  second time, as Citra laid it out, to hash it; the first field frame after the title
  screen brings ~28 new textures at once. Thor, 3 alternating runs each: field-entry
  frame 58.9 ms → 46.8 ms mean. Battle start unchanged (45.9 vs 45.0 ms mean): its HD
  pictures now arrive a little later and upload during the battle start instead.
- A second `frame hitch parts` log line splits a hitch frame's emulation time into GPU
  command lists, texture decode, HD-pack lookup, vertex processing, texture upload,
  submit and flush.
- Add an adb-only settings hook (`.DebugSettings`, protected by the `DUMP` permission)
  and `android/scripts/device-test.sh`, which lists games, reads and changes settings,
  launches a game and runs a scripted grass-to-battle test with A/B comparison.

## 0.1.8 — controller mapping, frontend launching and pacing

- Add a dedicated per-game Button mapping menu with visible custom assignments,
  reset/clear actions and a held fast-forward binding. The hotkey defaults to
  150% speed and restores the configured emulation limit on release. ADPF work
  targets follow the active speed; no physical button is reassigned by default.
- Export a scan-ready frontend folder containing small `.zkr` game references,
  a Cocoon platform definition and an iiSU emulator-entry example. Public
  ACTION_VIEW launches resolve only games already installed in Zakuro, sharing
  the library's native-code validation, settings and saves. Original decrypted
  ROM URIs can also identify installed games. Repeated launches reuse the active
  game; switching titles asks before discarding unsaved progress. See
  [frontend setup](frontends.md) for custom-player requirements.
- Add an iiSU configuration assistant: choose the existing emulator catalog and
  save an edited copy that retains other consoles/players, adds Zakuro and allows
  `.zkr` files. It does not overwrite the original or silently import the copy
  into iiSU. Oversized, missing-3DS and ambiguous catalogs are rejected.

- Use the default preferred mailbox presenter at normal speed too. Previously
  100% speed plus a 60 FPS cap forced FIFO, while 150% used mailbox. This removes
  that presentation-path difference without accelerating the 100% game clock.
  A short Thor check at Mount Hokulani retained full normal speed and 3x HD
  rendering; isolated missed refreshes remain. See the verification record.
- Add a per-game emulation speed limit: normal (100%), 1.5×, 2×, 3×, 4× or
  unlimited. Presentation remains independently capped; fast-forward does not
  wait for the normal-speed timer gate. Performance hints follow the speed
  target, aiming at 4× work intervals when unlimited is selected.
- Measure emulation FPS and percentage of real-time speed from guest cycles;
  report presentation submissions separately in the overlay and benchmark log.
- Preserve up to one refresh of scheduling debt so a slow guest tick does not
  delay the following cheap tick by another full interval. Lifecycle transitions
  still reset the deadline; the frame-rate ceiling remains.
- Reuse unchanged CPU screen images in each Android presenter instead of
  uploading them again. GPU transitions, size changes and failed presents force
  a fresh upload.
- Avoid copying the final 2 KiB of output registers into the vertex batch's
  divergence list. Shader arithmetic and divergent-path ordering are unchanged.
- Apply the HD texture upload allowance per emulated refresh rather than per GPU
  submission, including incoming picture bytes in the remaining allowance.
  One oversized picture may upload into an empty allowance so it can progress.
- Log frames longer than 25 ms with separate emulation/presentation times, at
  most once per second, to distinguish remaining stalls without flooding logcat.
- Keep full resolution after an app switch: the presenter keeps its Vulkan device
  and only replaces the window surface, so screens stay shared with the renderer
  instead of falling back to 1× copies read from guest memory.

## 0.1.7 — frame pacing, performance and fixes (2026-10-31)

Performance (measured on AYN Thor, Ultra Moon; see [testing](testing.md)):

- Stop rebuilding both swapchains every frame. The 0.1.4 identity pre-transform
  made Android report every present as `SUBOPTIMAL`, and each was answered with
  `device_wait_idle` plus a rebuild (~65 per second). An intentional transform
  mismatch is now ignored; resizes still rebuild through window events.
- Pace the main screen to vsync: request a fixed 60 Hz source rate per window
  (`ANativeWindow_setFrameRate`, linked from `libnativewindow`) and present in FIFO
  at the default 60 FPS cap, with the timer kept only as a 61 Hz ceiling.
- Report each frame's emulation work to Android's performance-hint API (ADPF, API
  31+) against a 16.7 ms target so the governor holds CPU clocks. The vsync wait is
  excluded from the report so it does not over-boost.
- Stop the JIT flood: `cranelift_jit` logged every shader's IR at info level (35k
  lines in 40 s). Only Zakuro crates log at info; others at warning.
- Cap rayon at 3 workers (8 idle-spun in the kernel on the emulation thread's
  cores), skip the spin-wait under FIFO, reuse clipping buffers per draw, and reuse
  a CPU-drawn screen's upscaled picture while it is unchanged.
- The benchmark log line now reports worst frame, frames over budget, CPU screen
  fallbacks and GPU waits per caller. The app is `profileable` from the shell.

Fixes:

- Pokémon Ultra Sun/Moon: the Ultra Wormhole showed a grey top screen. HID
  `GetGyroscopeLowCalibrateParam` returned zeros; the game divides by the unit
  range, so its camera matrices became NaN. It now returns the console's ±6700.
- Turning HD textures off now holds: pause-menu Restart relaunches from saved
  settings, and the library reads settings across processes.
- Save restore accepts ZIPs re-made by Windows PowerShell/.NET (backslash paths),
  with one wrapper folder, macOS metadata or a CRLF manifest; all safety checks run
  on the normalized names, and errors say what is wrong.
- Save lock: a second in-process lock attempt no longer drops the held POSIX lock.
- Export opens the new document in plain write mode for cloud providers.

Known issue: on the stock Qualcomm driver, Performance → Vertex shader processing →
GPU crashes the game (the driver throws inside pipeline creation). Keep it on Auto.

## 0.1.6 — save folder hotfix (2026-10-31)

- Fix "Cannot open saves. Unsafe directory" on devices, which blocked game launch
  and the Saves button: resolve Android's symlinked files directory before checking
  Zakuro's own save folders.

## 0.1.5 — accessible save backups (2026-10-31)

- Add a per-game Saves button and Settings shortcut to export in-game saves as
  ZIPs to Android's file picker and restore a matching backup with confirmation.
- Keep the previous save on restore and recover an interrupted directory switch
  before the next game starts. Validate backups before replacing live files.
- Lock save access across the game and library processes so transfers cannot race
  a paused or running game. Quick save states remain separate from in-game saves.

## 0.1.4 — display rotation fix (2026-10-31)

- Use identity presentation transform when supported: the renderer draws in
  window coordinates and Android handles the panel rotation. Previously the
  swapchain claimed pre-rotated content without rotating it, leaving game screens
  sideways on rotated panels. Applies to primary and external Vulkan presenters.
- Keep logical window dimensions and touch coordinates unchanged. Android may
  incur an extra composition pass on devices without hardware rotation support.
- No game-code rebuild or reimport needed. Physical Thor verification is pending.

## 0.1.3 — signed test build (2026-10-31)

- Reject incompatible ABI-5/fast-memory game libraries before copying a ROM.
  Preserve the real loader error for compatible-but-unloadable native code.
- Add pinned Android ABI-4 game-code builder and code-only repair, preserving
  existing ROMs and in-game saves. Keep the previous native library for recovery.
- Make texture packs explicitly optional. Skip pack inspection/copy when excluded;
  attach or replace only a pack later without reimporting the game.
- Add grouped per-game display, performance, motion, controls, audio and system
  settings, plus pause actions, native FPS/clock and optional touch controls.
- Wire actual sensor calibration, axis/sensitivity controls, stick motion,
  controller mappings, layout/stretch/filter/stereo, volume, game enhancements,
  save/load and restart to the runtime. Unsupported backend features are tracked
  in the feature matrix rather than represented by ineffective controls.
- Add second-display routing, custom Vulkan driver import/loading, battery HUD,
  orientation and automatic gamepad touch-overlay hiding.
- Add real Vulkan shader/debug controls and a version-gated Ultra Moon v1.0
  outline toggle, preserving the existing frame-rate warning.
- Add source-backed compatibility, architecture, feature and verification docs.

Exact build and verification results are in [Testing](testing.md). A release
number records packaging; it does not certify device or game compatibility.

## 0.1.2

Validate ROM/native/selected asset headers and sizes before destination staging;
check capacity, copy selected files only, and activate an immutable import version
through a synced/read-back AtomicFile pointer. Preserve stable in-game save links.

## 0.1.1

Native Android library UI with light/dark palette, accessible focus and font
scaling, responsive game rows, title extraction, search, progress and safe dialogs.

## 0.1.0

Separate ARM64 Android Vulkan frontend based on Zakuro v0.2.30, NativeActivity
lifecycle, Android audio and physical input, raw motion bridge and signed APK
builds. Original Pocket Native and game folders remain separate.
