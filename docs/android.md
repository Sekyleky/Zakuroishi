# Install, import and play

From 0.1.9 the app is named **Zakuroishi**, with a new launcher logo. It updates
the existing Zakuro Android installation in place; do not uninstall to rename it.
The package, game imports and save paths are unchanged.

Zakuro Android is an ARM64 frontend merged with upstream Zakuro v0.2.32
(`c856685`). It is a developer preview. It can build native game code offline. It requires Android 11 or newer. The normal mode needs a Vulkan 1.3 driver with the
renderer features described in [Development](development.md). The app includes
no ROMs, native game code, firmware, keys, or texture packs.

Version 0.1.8 includes **Settings → Button mapping** for controller actions and
held fast-forward, plus **Frontends → Export library** for Cocoon, iiSU and other
launchers. See [mapping and frontend setup](frontends.md) for the export folder,
custom-player configuration and direct-launch contract.

## Install or update

Download the latest `Zakuroishi-*.apk` from the
[GitHub releases page](https://github.com/Sekyleky/Zakuroishi/releases/latest)
and open it on the handheld. Allow installation from that browser or file manager
when Android asks. `SHA256SUMS.txt` is provided to verify the download. GitHub's
automatic source archives are for developers, not installable apps.
See the [testing notes](testing.md) for test details.
Update the existing app with the same signer (all published APKs share one certificate,
see the [security notes](../SECURITY.md#verify-the-signing-certificate); an APK you build yourself is
signed differently and will not update over them); do not uninstall to repair a game,
as uninstalling can delete saves. This app has its own package
`io.github.zakuro.android` and does not replace Pocket Native.

<a id="updates-from-inside-the-app-nightly-build-only"></a>

### Updates from inside the app

A real update installed this way has not been tested on a device yet. **Menu → Check for updates…** looks at this
project's GitHub releases. A release build is offered only a higher version number. A nightly build is offered the newest release (nightly or stable)
when it is newer. Nightly
builds are compared by the date in their version name (`0.6.0-nightly.20261116`, the date of
the `nightly-20261116` tag), then by build number; `0.6.0-nightly` without a date counts as
older than any dated nightly. Nothing older is ever offered. Nightly tags are
`nightly-YYYYMMDD`, or `nightly-YYYYMMDD.N` (N = 2, 3, …) for later builds the same day, and each
one is offered. To publish a nightly, build it with `-VersionName X.Y.Z-nightly.YYYYMMDD` (or
`.YYYYMMDD.N`) matching its tag; the updater refuses an APK whose version name differs from its
tag. Builds from before `.N` existed see only the next day's nightly.

The app asks first: the APK is downloaded only after you choose **Install**. It goes to the app's
cache over HTTPS from GitHub only (at most 64 MiB), is checked against the release's `SHA256SUMS`
file, and is checked to be Zakuroishi signed with the same key as the installed app. Only then is
it handed to Android's installer; **Later** downloads nothing. It installs over the app like any update, so games, saves and settings stay. Exit a running
game to the library first: the install is refused while a game holds its saves open. Android asks
once to allow installs from Zakuroishi and shows its own confirmation; on Android 12 and later
that confirmation may be skipped after the first update the app installed itself.

The same dialog has **Check for updates when the app opens**, on by default. Then the app
contacts `api.github.com` at most once a day when the library opens, says nothing on
failure, and when there is a newer version shows the same Install / Later prompt. The first start never checks; the first
check comes a day or more later. A check that
fails is tried again the next time the app opens. Untick it to stop the automatic check; the app then contacts
GitHub only when you choose **Check now**. Requests carry a generic user agent and no device,
game or account details. The APK declares `INTERNET`, `REQUEST_INSTALL_PACKAGES` and
`UPDATE_PACKAGES_WITHOUT_USER_ACTION` for this (see [SECURITY](../SECURITY.md#network)).

**Online artwork:** Menu > Appearance > Online artwork (Off by default, Wi-Fi only, Always) shows a game's cover, logo and background; Menu > Download artwork fetches them for the whole library once. It sends the game's code to [GameTDB](https://www.gametdb.com/) and its name to libretro on GitHub (see [SECURITY](../SECURITY.md#network)). It asks which kinds to fetch; that choice also applies to Online artwork.

**Choosing artwork:** a game's options > Artwork (or its Settings > Files > Artwork) picks the icon, cover, logo and background. You can use a picture from the device, or search GameTDB and libretro, and SteamGridDB or TheGamesDB if you add your own free key under Menu > Appearance. With a key, Online artwork and Download artwork also use those sites for backgrounds and missing logos, instead of a gameplay screenshot. Menu > Appearance > Tile pictures switches the library between game icons and covers; an icon you chose always wins.

With authorized USB debugging:

```powershell
adb -s DEVICE_SERIAL install -r 'PATH_TO_CURRENT_APK'
adb -s DEVICE_SERIAL shell am start -n io.github.zakuro.android/.Launcher
```

## Add a game

1. Prepare one folder containing your original decrypted `.3ds`, `.cci` or `.cxi`
   ROM. You can include a matching Android ARM64 **ABI 8** `title.so` (ABI 4 to 7 also work).
2. Choose **Add games**. Leave **Build native code if missing** on to compile the base
   game offline, for the standard engine or, with Low-performance mode on for all games, for that mode's
   engine. A supplied library for either engine skips
   compilation. Select the folder and leave **Include texture pack** off
   for the original graphics. Textures are optional and can be attached later.
3. The app inspects the ROM, native interface, selected asset headers and sizes,
   checks available space, then copies only the validated selection. Invalid
   inputs are rejected before staging. Copy progress shows actual bytes/files.
4. A build carries on when you leave the app: a notification shows its progress, has **Cancel**, and says
   when it is done. **Menu → Cancel build** does the same. After copying, allow at least 2 GiB free or the ROM
   size, whichever is larger. Large games may require more space or memory. A failed
   build leaves the previous import active. To rebuild an existing game, use
   **Settings → Game files → Native code → Build on device**. It builds from the base ROM, without code
   changes from mods and updates, and replaces the code of the game's current mode. The other mode's code stays.
5. Choose **Play**. Settings are saved per game. Resolution starts on
   **Automatic**: 2x on an Adreno 740 graphics chip, the only one measured for it, and 1x on every other chip. A value
   you choose stays. An update keeps an existing installation at 1x unless All games already holds another value.

The importer accepts a nested build folder but rejects multiple games or multiple
compatible native libraries. If the folder holds a usable `title.so`, the app shows its SHA-256 before
it copies anything and asks: **Skip it** (the game is added without it, or built on the device if that is on),
**Use it** or **Cancel**. Keep desktop, Linux and old Pocket Native builds out
of the selected folder. A folder with a `title.so` that is the wrong
architecture or ABI, or one of several, is refused, never imported as ROM-only. Native code
executes inside the app: use only builds you trust (see [Security](../SECURITY.md)).

Optional `textures/` PNGs and `pack.json` are imported only when selected;
`sysdata/shared_font.bin` and `sysdata/CFL_Res.dat` are recognized when supplied.
Other build outputs, source files and unrelated files are not copied.

## Without native code

Turn off **Build native code if missing** and select a folder
with only the decrypted ROM to run in the slower interpreter. Measured once on one device (an AYN Thor), one scene each, interpreter only: New Super
Mario Bros. 2 100%, Super Mario 3D Land 97-98%, Pokémon Ultra Moon about 74%. Other games and
scenes will differ. To add native code later, open the game's **Settings → Game files** and choose
**Build on device** or **Replace native game code** with a `title.so` built for that game (see
[native library](native-library.md#importing-without-native-code)).

<a id="local-wireless-nightly-build-only"></a>

## Local wireless

Two consoles play a game's local wireless mode together through a room: one hosts it, the other
joins it over the network. The other side can be another Zakuroishi or the Zakuro PC build. Both
need the same game. Host-checked, not run on device.

In a game's **Settings → System → Local wireless**:

- **Local wireless room**: Off, Join or Host. It takes effect when the game starts.
- **Room address**: to join, the host's address and port, like `192.168.0.10:24873` (no port
  means 24873). To host, a port from 1024 up, or empty for 24873.
- **Nickname**: the name others see, and the console's own while in a room. Empty is Player.
- **Room name**: when hosting, the name the room shows. Empty is "<nickname>'s room".
- **Room password**: empty for none; host and guests use the same one. Set one before you host: with none, anyone
  who can reach the device can join.

Rooms are not encrypted, and the password is sent as plain text. Use them only on a network you trust.

When hosting, the game shows "Hosting room on <address>:<port>"; enter that on the other console.
If the room cannot be opened or joined, the game says why and what to change (port in use,
wrong password, a nickname already in the room, an address it cannot reach) and runs without
local wireless; the same happens
if the room closes or the connection drops while playing. In the pause menu, **Local wireless
room…** shows the room's name and who is in it, playing what, and leaves the room, or joins (or hosts) it again with the room settings the game started
with; when the room was Off it joins Room address.

Joining happens in the background while the game loads or plays (up to about 10 seconds for an
address that does not answer); a message says when the room is joined. While in a room the
console uses this install's own console number, made once, so two Zakuroishi consoles in one
room are told apart, as on the PC build. Outside a room the game keeps the shared default number
it always had. Other members see the game's name.

## Mods

### Built-in game mods

Open a supported game's **Settings → Mods**, choose one frame rate and any
additional options, save and restart. All options start off. These mods run
on the standard engine. The original ROM and native library stay untouched.
The loader checks the effective decompressed executable, including any update,
against the patch's SHA-256. A different build or conflicting code mod skips
the entire selection with a message. The region list identifies candidate
games. Individual revisions still have to match. An active 16:9 mod forces
the 16:9 top shape and widening.

| Game | Options | Regions |
| --- | --- | --- |
| Dragon Quest VIII | 60 or 120 FPS | EUR, USA, JPN |
| Fire Emblem Awakening | 60 or 120 FPS, 16:9 | EUR, USA, JPN |
| Kid Icarus Uprising | 60 or 120 FPS | EUR, USA |
| Kirby Planet Robobot | 120 FPS | EUR, USA, JPN, KOR |
| Mario Kart 7 | 120 FPS, 16:9 | EUR, USA, JPN, KOR, TWN |
| Metroid Samus Returns | 60 or 120 FPS | EUR, USA, JPN |
| New Super Mario Bros. 2 | 120 FPS | EUR, USA, JPN, KOR |
| Super Mario 3D Land | 60 or 120 FPS, 16:9 | EUR, USA, JPN, KOR, TWN |
| Zelda A Link Between Worlds | 120 FPS | EUR, USA |
| Zelda Majora's Mask 3D | 60 or 120 FPS | EUR, USA, KOR |
| Zelda Ocarina of Time 3D | 60 or 120 FPS, right-stick free camera | EUR, USA, KOR |
| Theatrhythm Final Fantasy Curtain Call | High detail models | USA |
| Xenoblade Chronicles 3D | High detail models | EUR, JPN |

120 FPS doubles the guest display refresh rate. Frame generation and interpolation
are disabled at that rate. Actual performance depends on the device, display,
scene and game. Avoid combining these options with cheats that control frame rate
or camera position. Some native functions may fall back to interpretation.

Each combination of patches and game code has its own quick state and numbered
slots. Restore the same selection to use those states again. In-game saves are
shared. Back up your saves before testing.

The APK bundles patch data from [Azahar RF](https://github.com/rfandango/azahar-rf/tree/c6b535df8e9e157a91fa0f82ff7ab5872749cd73/src/android/app/src/main/assets/bundled_mods).
The data, its GPLv3 license and attribution are in `assets/mods/`.

### Adding mods from ZIP files

**Game files → Add mod…** takes a `.zip` with one mod and unpacks it into its own
folder, never over another one. It accepts `romfs/` and `romfs_ext/`, `code.bin`,
`code.ips` or `code.bps` (also in `exefs/`), `exheader.bin` and a texture pack,
with or without a wrapper folder, a title-ID folder or `luma/titles/`. 7z and rar
files are not read; extract them and zip the contents. Anything else is refused and
nothing is installed. ZIPs compressed with Deflate64 cannot be read.

Each added mod has an on/off switch and can be deleted. Mods apply in name order,
after the imported mod folders, and where two change the same thing the later one
wins. Changes apply at the next start. Low-performance mode reads the added mods'
`romfs/`, not their textures, `romfs_ext/` or `exheader.bin`; their code patches work
there only with game code built with them. Adding the game again does not carry mods
over. Not run on a device.

### Importing your own mods

Open a game's **Settings → Game files** and choose **Import mod folder…**, then select the mod's
folder. The importer finds the mod whichever level you pick: the folder that holds
`romfs/`, `exefs/` or the code patches, a folder above it (`luma/titles/`,
`load/mods/` or a wrapper from an extracted ZIP, where the folder named for the
game's title id is used, in any letter case), or a `romfs`/`romfs_ext` folder itself.
Folders for other games are skipped; two possible mods in one folder are refused.
Names such as `RomFS`, `ExeFS` and `Code.IPS` are accepted in any case. Its `romfs/`,
`romfs_ext/` (`.ips`, `.bps` patches and `.stub` removals), `code.bin`/`code.ips`/`code.bps`
(in the folder or its `exefs/`, IPS and IPS32) and `exheader.bin` are copied to the game's
mods folder and laid over the game the next time it starts. `exefs/banner.bin`,
`icon.bin` and `logo` files are ignored. It reads folders only; for a ZIP use **Add mod…**.

When the game already has mods, you choose **Add to current mods** or **Replace
current mods**. Adding lays the new files over the current ones (the newer mod
wins where they overlap) and, like replacing, changes nothing if anything fails.
Only one mod can change the game's code: if the current mods and the new one both
carry `code.*` or `exheader.bin`, adding is refused; replace instead. **Mod folder parts…** lists
what the imported folders change (game data `romfs`, extra data, a code patch, replaced code,
the exheader) with their size; remove one part, such as a code patch, or **Remove all
mods**. The texture pack, ROM and saves stay (the list checked on the AYN Thor; removing not run on device). Adding the
game again also removes them. A folder named for a different title id is refused.

Mods that change game code (`code.bin`, `code.ips`, `code.bps`, in the folder or its
`exefs/`, and `exheader.bin`) run best with a `title.so` built with them: pass a data
folder holding `mods/TITLE_ID/` as `zakuro-build-title`'s fourth argument and import
the result with **Replace native game code**. With a `title.so` built without them,
the functions they change run in the interpreter, and an ABI 4 library is refused.

## Updates and DLC

Open a game's **Settings → Game files** and choose **Import update or DLC…**, then select one
decrypted `.cia`: the game's update, a DLC, or its Download Play child. Repeat for each file;
Game files lists what is imported and **Remove updates and DLC** deletes them all. They are kept
when the game is added again. At the next start the game uses the newest update, every DLC and
the Download Play child (which a game hosting a local wireless room can then send to Download Play guests on the PC build; Zakuroishi itself cannot be a Download Play guest yet); a file for
another game, an encrypted one or one that is not a CIA is named in a "Not used" message. An
update that changes the game's code needs a title.so built from the game with that update;
otherwise the game says so and runs in the interpreter (or refuses when native code is required).
The Storage screen lists them per game with their size and can delete them. Import, removal and
the Storage entry were checked on the AYN Thor with a test file; a real update or DLC was not run
on device.

## Camera picture

A game's cameras see black unless a picture is chosen for them. Open the game's **Settings →
Game files** and choose **Camera picture…**, then pick a PNG or JPEG, for example a QR code a game
asks you to scan. It is shrunk to at most 640 pixels across, kept for that game (also when the
game is added again) and seen by both cameras, whole, from the next start. **Remove camera
picture** goes back to black. A damaged file is named in a "Camera picture not used" message and
the game runs with black cameras. There is no live camera. Loading was checked on the AYN Thor; a game scanning a QR code from it was not run on device.

## Cheats

Open a game's **Settings → Game files** and choose **Import cheats…**, then select one
text file in the common text cheat format: a `[name]` line for each cheat followed by its
code lines (`XXXXXXXX YYYYYYYY`), with optional `*` note lines. The file must be at most
1 MiB, valid UTF-8, and have at least one cheat with at least one code line; otherwise
nothing is changed and the message says what is wrong. Importing replaces the cheats
imported before. Once a game has cheats, **Game files** also shows **Cheats…**, a list
with a switch for each cheat, and **Remove cheats**. A switch changes the file at once and
applies the next time the game starts. Cheats are kept when the game is added again or
its native code, mods or texture pack are replaced. From the library they cannot be changed
while a game is open or an import is running. In a running game, **pause menu → Settings… →
Cheats…** switches them too, and a switch applies at once: the game reads the file again and
keeps its enhancements as they were. **Add cheat…** (in Game files, and at the top of the
Cheats… list, also in game) takes a name and code lines (`0123ABCD 0123ABCD`, the space may be
left out), checks them like an imported file, and adds the cheat switched on. Host-checked, not
run on device.

Cheats change the game's memory while it plays and can damage a save. Back the save up
first (**Saves**), and keep the backup until you are sure the cheat is safe.

## Fix an existing native-library error

Open the affected game's **Settings**, choose **Replace native game code**, and
select a matching Android `title.so`. This copies only the replacement library,
keeps a backup of the previous library (a build on the device keeps none), and preserves the ROM, pack and saves.
Restart the game afterward.

A Pocket Native library is numbered like upstream 3dsrecomp's but needs a
fast-memory context the normal mode does not provide. From the release after 0.8.3 it is imported
as the game code of [Low-performance mode](#low-performance-mode) instead; for the
normal mode, rebuild with the pinned
[build-title tool and compatibility guide](native-library.md).
Errors now include the native loader's reason instead of requiring logcat for
the basic diagnosis. `adb logcat` remains useful for detailed renderer failures.

## Low-performance mode

For handhelds too slow for the normal mode, and for GPUs without Vulkan 1.3. With
**Performance → Low-performance mode** on, the game runs with
[Pocket Native](https://github.com/whovian64/pocket-native)'s engine: an OpenGL ES 3.1
renderer tuned for Mali GPUs and game code written mostly as ARM64 instead of C. This
mode draws with OpenGL ES only: it has no renderer choice and does not use a custom driver. It is off by default and set per game.

1. Turn on **Low-performance mode** for the game (or for all games) and save the settings.
2. In the game's settings choose **Build on device**. With the mode on it builds this mode's code
   from your decrypted ROM; it can take a long time and needs at least 2 GB free. It needs no
   Vulkan 1.3. A game added with **Build native code if missing** is built this way too when the
   mode is on for all games.
3. Start the game.

The code can also be built on a PC with `pwsh tools/build-low-title.ps1 <rom> <new-folder>` (a
`title.so` that Pocket Native built, interface 5 to 9, works too) and added with **Add or replace
native game code**. Either way it is kept beside the normal game code; neither replaces the other.

On a fresh install, a device that looks too slow for the normal mode (no Vulkan 1.3, little memory
or a slow processor, by estimate) is offered this mode as the default for all games, with the
**Low-performance interface** set to On (a fast device with only an old graphics driver keeps its menus
as they were). Both can be changed later: **Menu → Settings** and
**Menu → Appearance → Low-performance interface** (see [Appearance](#appearance)).
On such devices in-app builds use fewer threads and less memory.

**Games with an update or DLC.** Low-performance mode runs the base game without them, on the same saves,
so playing may damage or reset a save. Before it starts such a game (one that has, or has had, an update or
DLC; Download Play children do not count), it copies the save and asks: **Cancel** or **Play anyway**. It
asks again after the normal mode has changed the save. If the copy cannot be made, the game does not start.
The copies are read-only under **Zakuroishi saves → the game → Copies made before low-performance mode**;
they are ordinary save ZIPs that **Restore ZIP** accepts.

In-game saves are shared with the normal mode: both read and write the same folder, and Export, the
backups and **Zakuroishi saves** in the Files app use that folder too. A few older or hand-placed imports
keep saves inside their own imported files: Restore and Delete save refuse there (export, add the game again, then
restore). **Delete game** first moves such a save to the shared folder, and refuses if another save is already there. If an earlier build of this mode wrote separate saves for such a game, they are kept and can be
copied out of **Zakuroishi saves → the game → Older low-performance saves**. Save states, updates, DLC, rooms and most
of the settings here are not: the app shows only the settings this mode uses.

**Menu and settings during play.** Back or the menu button opens the same pause card, quick menu and **Settings** page
as in the normal mode, with ten save state slots. The page has this mode's own options sorted into the usual tabs,
next to the on-screen console, the on-screen info, the game speed limit and Mute. A change applies at once. For a
setting that needs a restart the app asks **Restart now** or **Later** when you close the page. **Engine's own menu**,
the last row under **Troubleshooting**, opens the other menu for what is not on the page yet, such as typing cheats or names,
shortcuts and playing with others nearby. Rewind, clips, video, touch buttons and Reset motion are not part of this
mode. A build made without the app's interface files keeps the engine's menu instead.

**Follow the screen** (the game's menu, **Settings → Performance**, `follow_screen`; until you choose, on with a 30 FPS frame cap and off otherwise)
runs the game in step with the screen's measured refresh rate, for more even motion. Speed changes by less than 1 %. On a
120 Hz screen each picture of a 60 FPS game is held for two refreshes, and stronger devices ask for 120 Hz where the screen
has it, which costs some battery. With the 30 FPS frame cap on a 60 Hz screen, an AYN Thor repeated 0.6 pictures
a minute with it and 45.7 without. At a full 60 FPS on a 60 Hz screen it does not remove repeated pictures on a device
whose two screens run on different clocks. Other
refresh rates, fast-forward and playing with others nearby keep the fixed clock.

**Game threads first** (same place, `game_threads_first`; off by default, no gain measured in a light scene) keeps the game's
main threads off the slowest cores, tells the system about all of them, and builds shaders in fewer threads during
play. New effects may then appear later. With **Power** on Saver only the shader part applies. Restart the game to
apply it fully.

**Draw display copies** (the game's menu, **Settings → Graphics**, `drawn_transfers`; off by default)
draws finished pictures to the screen buffers instead of computing them, which may be faster on Mali graphics chips.
It is untested on a device and does nothing on other chips. On any chip it also writes a `draw counts` line to the log now
and then, for testing. Turn it off for wrong colors. Restart the game to apply it.

This mode runs the base game without its update or DLC, on the same save. For a game that has them,
or has been played with them since this check exists, the app first copies the save aside and asks.
The copies are ZIPs under **Zakuroishi saves → the game → Copies made before low-performance mode**;
restore one with **Manage saves → Restore**. Nothing deletes or overwrites them. A game that keeps its
saves inside its imported files has to be added again before a restore. The question comes back only
after the normal mode, a restore or a save editor changed the save. An update or DLC removed before
this check existed is only noticed where its empty import folder is still there.

## HD textures and game enhancements

Extract a Citra-format pack first. In game Settings choose the texture-pack
operation and select the folder containing its PNGs. Only pack files are copied;
the ROM is not rebaked or recopied. Enable the pack switch to use it, or disable
it to use the original textures. Packs consume host GPU memory; start at 1x/2x
resolution and compare gameplay before increasing it. Updating a pack retains
the previous pack directory for recovery.

Build-specific enhancements appear after the native runtime identifies the game.
Only enhancements supported for that title/build are applied. A presentation cap
of 120 is not a 120 FPS game patch: guest timing is unchanged. Games require
compatible enhancement codes to change their own frame rate or remove outlines.

Besides the codes made for one version of a game, **60 FPS** and **No Outlines** also show up
for games whose code has what three patterns from Pocket Native look for, whatever the version.
They are off until you turn them on, and not tested with every game they fit.

### True widescreen

With **Graphics → Top screen shape** at 16:9 or 21:9, 3D scenes are drawn wider instead of
stretched, so you see more at the sides. Menus, text and other 2D still stretch, and things a
game leaves out at the edge of the normal screen can pop in. **Show more 3D in wide shapes**
turns it off, for a game that looks wrong or one with an external widescreen code. Built-in 16:9
mods force 16:9 and widening while active. At 5:3 it does nothing.

### Amiibo

Put your own amiibo dumps (`.bin`, 532, 540 or 572 bytes) in
`Android/data/io.github.zakuro.android/files/amiibo`, open the game's amiibo screen, then
pause → **Amiibo…** and pick one. What a game writes to an amiibo is kept in `amiibo/data`;
the dump itself is never changed. No keys are needed.

## Library and menu (0.8.0)

Games are tiles with their own icon, most recently played first. The selected game's card, on the
second screen or beside, below or over the grid, shows its last scene, play time, save states and
**Play**. **A** plays, **X** opens the game's options (settings, files, save states), **Y** moves to the
card and its saves, **Select** searches, **Start** opens the Menu, **L2/R2** change the tile size,
**L/R** turn pages and **B** goes back. Touch works everywhere.

On two-screen devices **L3** swaps the screens: the games go to the bottom screen, like on a 3DS, and
the selected game's scene to the top one. Press it again to swap back.

The **Menu** holds Sort, Settings (the defaults for all games), Appearance (theme, colour scheme, look, background, tiles,
sounds, motion and hints), Add games, Setup help, Frontends, Storage, the diagnostics and settings files,
**Check for updates…** (see [Install or update](#updates-from-inside-the-app))
and **Download artwork**. Where the home screen supports it, a game's options also offer **Pin to home
screen**. **About**, the last entry, shows the version, the warranty note and the licences of the software and fonts
in the app.

While native code is building, the Menu also has **Cancel build**. On a device that looks too slow for the
normal mode it has **Device recommendation**, which offers the low-performance setup again.

## Appearance

**Menu → Appearance → Look** chooses **Glass** (see-through, with soft light) or **Flat** (solid). It
changes only panels and buttons; every background works with both.

**Menu → Appearance → Background** offers **Galaxy** (the default), **Gems** (cut gems on a field of
triangles), **Plain**, **OLED black** and **White**. **Choose picture or video…** (in the library) adds your
own, listed as **Custom**. If you used the old Simple look with Galaxy or Gems, you keep the plain
background. On two screens **Bottom background** is Paired with the top one unless you set it separately.

**Low-performance interface** (Auto, On or Off; default Auto) makes the menus lighter: no blur or moving
effects. Auto turns it on for slow devices. It is separate from the per-game **Low-performance mode**.

**Menu music** plays in the library only, never over a game or another app's music: Off, one of four built-in
tracks (Lofi is the default) or Custom. **Menu music volume** sets how loud it is. **Custom song** adds your own
audio file, up to 50 MB. The first time a built-in track plays it may have a slight hitch when it repeats; after
that it loops exactly. The app keeps about 14 MB in its cache for the current track.

A video plays muted. **Video background** sets Auto, Play or Still. Auto plays it unless the interface is in
low performance, Play always plays it, and reduced motion shows its first picture.

## Settings and controls

A game's settings open on a simple page: preset, resolution, HD pack, twelve
everyday settings, then **All settings…**, **Button mapping…** and **Game files…**
(texture pack, mods, native code, saves, shader cache, driver import).
Balanced uses this device's automatic resolution. Battery keeps its 30 FPS cap and, with **Pace to display refresh**
at normal speed, shows every second game frame (not measured on a device; it does not lock to the screen).
Presets (Battery, Balanced, Quality) set resolution, HD textures, frame cap and
in-between pictures at once and store nothing of their own; the row shows the
matching preset or Custom. Their values are proposals not yet measured on a device.
Rendering resolution goes from 0.5× to 5× the console's; 4× and 5× need much more GPU memory and can slow the game. 0.5× draws the screens at 200x120 and 160x120 for the lowest GPU load, blurrier; on a GPU that can't blit depth buffers it draws at 1× and the log says so (host-checked, not run on device).
**Default settings** (in **Menu**, also called Settings for all games) apply to every game; a game keeps only what it changes,
marked *changed*.

The **Restore** page puts settings back to default. It needs every game to be closed.

- In a game's settings, **Restore this game's settings to default** drops everything the game changed, with its
  driver choice, HD pack switch, built-in mods, enhancements and its own Low-performance mode settings. It follows All games again.
- In the settings for all games, **Restore every game's settings to default** does that for every game.
- In the settings for all games, **Restore all settings to default** resets the settings for all games, the interface, the
  update check and the settings and touch layout of Low-performance mode. Games keep what they changed themselves.

Never touched: games, saves, quick states, mods, texture packs, cheats, artwork, imported drivers, game names and play
time. **Restore all settings** also keeps the automatic save export and its folder, artwork keys, your own background files
and song, and in Low-performance mode your name, play coins, favourite and blocked players.

All settings are grouped as Graphics (resolution, HD pack, effects, widescreen view), Screen
(layout, second display, background, on-screen info, 3D), Performance (speed, skip right eye,
low-performance mode, frame generation, frame timing, custom driver), Controls (buttons, sticks,
touch screen, motion), Button mapping, Audio, System (saves and rewind, console, local wireless)
and Troubleshooting (switches for misbehaving games, experiments, texture dumping and, at the
very end, switches kept only for comparing). Save
applies changes; Cancel discards them. Runtime-affecting changes need a restart:
in a running game the button then says **Save & restart**. Display, sound, speed
and most control settings apply without one.

In a game, the **quick menu** sets speed and on-screen items. **Menu → Appearance**
chooses its entries. A swipe from the left edge, off the game's touch screen, opens
it without pausing; the swipe can be switched off, or set to pause the game.

If you leave, switch or restart a game while it is saving, the app first lets it finish, for up to four seconds.
If it may still be saving after that, the question before leaving says so.

**System → Console language** defaults to *Device*: at each start the game gets the
device's language if its region offers it, else English (Japanese for Japanese
games). A chosen language stays. Low-performance mode has its own language and region and ignores this; until you
choose them there, they follow the device and the game too. A game that already has them saved keeps them.

**Performance → Run-ahead (1 frame)** predicts the next picture using the current
input. If input changes, the game replays that frame before advancing. Sound stays
on the confirmed timeline. This costs extra CPU and GPU time and defaults to off.
Use normal speed with frame generation off. Run-ahead skips 120 Hz gameplay,
multiplayer, camera and microphone use, and frames that would write to storage.
When prediction is too slow, it pauses for 3 to 30 seconds before trying again.
Lowering rendering resolution can help.

**Troubleshooting → Compile built-in mods** (Auto, On or Off; default Auto) turns the code changed by
built-in mods into native code. Auto skips slower devices; Off runs the changed code in the
interpreter. After changing mods, use **Settings → Mods → Build mod code…** (also under **Files**). The Mods tab says when the code is not built, and the game says it once if a mod is running without it.
Not used in Low-performance mode. In Super Mario 3D Land (World 1-1, 1x, AYN Thor)
it lowered CPU time per frame from 14.8 to 11.0 ms.
This code is built from the base game. With a game update installed it may not be used; the mod then
runs as before, without the speed-up (safe, just slower).

Some 120 FPS mods can also run at 60. With such a mod, if the game stays below 95% speed for four
seconds at the 100% speed setting, it goes on at 60 FPS and says so; 120 FPS returns at the next
start. Tried on an AYN Thor with Super Mario 3D Land.

**Performance → Screen refresh rate** (Auto, 60 or 120; default Auto) asks the screen for that mode from the next game start. At 120 each picture of a 60 FPS game is held for two refreshes, as on Auto once the screen has stayed at 120 Hz for a second and a half; a game that cannot hold full speed that way goes back to showing each picture once, less evenly, and this is tried again after one to eight minutes; a screen without 120 Hz is left as it is, and 144 Hz is never asked for. On an AYN Thor at 120 Hz no picture came late in three minutes of one game, on Auto or with 120 chosen.

**Performance → Follow the screen** (`follow_screen`, off by default, applies without a restart) runs the game in step with the
screen's real refresh rate so motion is even. Game speed changes by less than 1 %. Where the screen has 120 Hz it asks for it,
which costs some battery, unless **Screen refresh rate** is 60; if Android holds the screen at 60 Hz, the app says so once.
It needs **Pace to display refresh** and the 60 FPS cap, and waits during fast-forward, slow motion, wireless rooms, clips and
frame generation. On an AYN Thor at 120 Hz no picture was repeated in 3 minutes, at 99.7 % speed. At 60 Hz it does not
remove the repeated pictures of a 60 FPS game on a device whose two screens run on different clocks.

**Screen → Delay second display by one frame** (off by default) lets the second display show the
previous frame, to wait less for the GPU. It helped in Rhythm Paradise Megamix at 3x
on an AYN Thor and is recommended for that game at 3x.

A game without native code runs in the interpreter whatever its compiled-code switch says.
The [feature matrix](feature-parity.md) identifies supported backend behavior
and settings still requiring a port.

- **Screen gap** (Screen, 0-40, default 0): space between the two screens, in console pixels, in Stacked and Side by side; touch follows the moved bottom screen. A 30 px gap was seen on the AYN Thor in Stacked; touch on it and Side by side were not run on device.
- **Dump textures** (Troubleshooting, default off): saves each new texture the game uses as a PNG, named as a texture pack names it (`tex1_WxH_HASH_FORMAT_mip0.png`), in `Android/data/io.github.zakuro.android/files/dump/textures/<title id>/`, which a computer reaches over USB. A start for making a pack; it uses storage and can slow the game. Host-checked, not run on device.
- **Microphone** (Audio, default Off): Off gives games silence, as before; Handheld microphone lets a game that listens (voice, blowing) hear the handheld's microphone through AAudio, open only while the game samples it. The app asks for the `RECORD_AUDIO` permission when such a game starts; refused, the game hears silence. A held Blow into microphone button replaces the sound with blowing either way. Host-checked, not run on device.
- **Small screen size** (Screen, 25-100%, default 50): size of the bottom screen in Large top and of both small screens in Hybrid; 100% is the console's 320x240. Host-checked, not run on device.
- **Hybrid** (Screen → Screen layout): the top screen large on the left and, in a column on the right, a small copy of it above the small bottom screen; touch uses the small bottom screen. Host-checked, not run on device.
- **Custom** (Screen → Screen layout): each screen where the six Custom settings put it, in percent of the display: left and top edge (0-100) and width (10-100) of the top and of the bottom screen; heights follow each screen's shape, a screen too big for the display shrinks to fit and is moved back inside, and the bottom screen is drawn over the top one where they overlap. Defaults are centred, top over bottom. Touch uses the bottom screen; Screen rotation turns the arrangement with the screens. Host-checked, not run on device.
- **Screen rotation** (Screen, default Normal): Upright (90° clockwise), Upright (counter-clockwise) or Upside down turns both screens inside the display, to hold the handheld sideways for book-style games; touch and the touch cursor turn with them, device motion does not. Host-checked, not run on device.
- **Picture effect** (Graphics, default None) and **Effect strength** (0-100%, default 50): Sharpen, Vivid colours, Scanlines or Smooth edges over the final picture, in the present shader's single pass; None leaves the picture as before. Host-checked, not run on device.
- **Background colour** (Screen, default Black): the colour around the screens, Black, Dark grey, Grey, White or Custom; Custom reads **Custom background colour** as exactly `#RRGGBB` and anything else shows black. This is not the library background under [Appearance](#appearance). Host-checked, not run on device.
- **D-pad mode** (Controls, default D-pad): Circle Pad makes the physical D-pad push the Circle Pad at full tilt (diagonals evened out) instead of pressing the 3DS D-pad, for games that only read the stick; a held D-pad direction wins over the real stick. Host-checked, not run on device.
- **Custom picture shaders** (Picture effect → Custom shader, plus **Custom shader file**): draws the screens with your own GLSL picture shader. Put a `.glsl` file in `Android/data/io.github.zakuro.android/files/shaders/` (reachable over USB) and type its file name (letters, digits, spaces, `.`, `-`, `_`, up to 64 characters, no folders) in Custom shader file. The file (up to 64 KiB) holds one function, with no `#version` line and no `main`:

  ```glsl
  // uv: 0,0 top left to 1,1 bottom right of the screen; texel: one screen pixel in uv;
  // strength: Effect strength, 0 to 1. screen_at(uv) reads the screen. Return RGB, 0 to 1.
  vec3 picture(vec2 uv, vec2 texel, float strength) {
      vec3 c = screen_at(uv);
      vec3 sepia = vec3(dot(c, vec3(0.393, 0.769, 0.189)),
                        dot(c, vec3(0.349, 0.686, 0.168)),
                        dot(c, vec3(0.272, 0.534, 0.131)));
      return mix(c, sepia, strength);
  }
  ```

  It is compiled when the game's window opens. If the file is missing, too large or does not compile, the normal picture shows and a message names the file and the first error with its line. The shader applies in 2D only: with 3D on, the 3D picture shows without it. The Picture filter setting does not apply to it (screen_at is plain bilinear). Host-checked (the example compiles to SPIR-V; broken and oversized files are refused), not run on device.

- **Inset** (Screen → Screen layout): one screen small in a corner of the other; **Inset corner**, **Inset size** and **Inset opacity** set where, how big and how see-through.
- **Texture upscaling** (Graphics: Off, Smooth, Crisp or Crisp 4x; default Off) makes the game's own textures twice as large (Crisp 4x: four times, for textures up to 512x256) where no HD pack has a picture; HD-pack pictures always win. It costs speed and memory.
- **Redraw text** (Graphics, default Off) traces the letters of a game's text textures and draws them as smooth, sharp outlines, with or without texture upscaling; text too small or thin to redraw well stays as it is.
- **Anisotropic filtering** (Graphics, 1 to 16, default 1) keeps floors and roads sharp at a distance.
- **Upscale** (Picture effect) redraws the edges of the finished picture more sharply.
- **Field of view** (Graphics, 80 to 130%, default 100) widens or narrows the top screen's 3D. Above 100, games can miss objects at the edges.
- **Ambient occlusion** (Graphics, experimental, default Off) adds soft shade where 3D surfaces meet. It needs the hardware renderer and applies from the next game start.

A selects and B cancels in the library. In play, open the pause menu for resume,
save and load states (quick slot and slots 1-9; X quick-saves and Y quick-loads),
restart, screen swap, motion reset and settings. B or Cancel in a list or
question goes back to the pause menu. **Reset motion** recalibrates device motion. The **HUD** tile shows or hides the clock and
battery at once and remembers it for the game. **Screenshot** saves both screens, the top
above the bottom, as one PNG in `Pictures/Zakuroishi` (host-checked, not run on device). Without a
gamepad an on-screen console draws a handheld around the game, with both screens, sticks and
buttons; **Settings > Controls** turns it off and picks its style (Zakuroishi, Classic, New or
Simple). The console hides only for a device with A and B buttons and a stick or d-pad axis
that reports itself as a gamepad; a short notice says so, and **Quick menu > On-screen controls**
brings it back. A gamepad that goes away lets go of everything it held. Joystick input is read
as it arrives, not once a display frame. Controller settings include
Nintendo/Xbox face layout, remapping, stick dead zone, C-stick/touch cursor and
stick-generated motion. Bottom-screen touch remains available on the game image.

Device motion uses the accelerometer and gyroscope when available. Hold the
handheld still briefly after resume, then use **Reset motion** if aiming drifts.
Sensitivity and axis inversion are per game. The Thor's physical sensor axes,
latency and calibration still require hardware verification.

## Performance

Pick the resolution by your device's graphics chip, and keep the **system Vulkan
driver**:

- **Entry-level and mid-range chips** (most phones, including fast-feeling ones with a
  modest GPU): stay at **1×**, the default.
- **Upper mid-range and older flagship chips**: try **2×** and go back to 1× if the
  game slows down.
- **Recent flagship chips**: **2×** or **3×**. On an AYN Thor (Adreno 740) a heavy
  game has reached about 60 emulation refreshes/s at both with HD textures in the
  tested scenes; occasional hitches remain.

Only the flagship line has been measured. Native code means the game's processor code is
translated ahead of time, which lowers the processor's work. It gives the graphics chip no
extra headroom: 2× still draws four
times the pixels of 1×, and 3× nine times. If a game above 1× stays below full
speed for a few seconds, the app says once for that game that a lower resolution may help; it changes
nothing itself.

Keep
Troubleshooting → Vertex shader processing on **Auto**: on the stock Qualcomm driver
**GPU** crashes the game, and on Turnip it was slower. Leave the presentation cap
at 60. At 100% speed frames are paced to the display refresh (FIFO); fast-forward
uses mailbox, with the guest timer controlling game speed. The app asks Android for
a 60 Hz panel mode and steady CPU clocks. Expect more battery use and heat at
3×. If a game stutters, report the logcat `benchmark` line (see the
[benchmark protocol](benchmark.md#reading-the-benchmark-line)).

**Lighter render passes** (Troubleshooting, on by default) joins the drawing a game splits up and
clears screens as a pass starts, which mobile GPUs do for free. The picture is the same; turn
it off only to compare or if something draws wrong.

For fast-forward, choose **Performance → Game speed limit (%) → Unlimited**
(or a 2×/3×/4× limit), then save and restart. Normal is 100%; a higher limit is a
ceiling, not a promise that the device can reach it. Keep **Presentation frame
cap** at 60 to display up to 60 pictures/s while the game advances faster.
Changing that presentation cap alone does not unlock the emulation clock.
The FPS overlay shows emulation FPS, percent of normal game-clock speed and
submitted presentation FPS separately. These are not counts of unique game
images. The HUD's `game` number counts game pictures per second; `distinct` counts new top-screen pictures per second, not repeats. Audio is not time-stretched for fast-forward; the bounded audio queue
can drop samples when emulation runs faster than playback.

Switches for A/B testing (all apply at the next launch). They are under
**Troubleshooting**, except vsync, warm-up before start and the custom driver (Performance):

- **Pace to display refresh (vsync)**, on: even frame times at normal speed. Off
  restores 0.1.8's mailbox presentation (more 33 ms hitches on the Thor).
- **Guard GPU vertex shaders on the system driver**, on: starts on Auto instead
  of crashing the stock Qualcomm driver. Turn off only to test GPU shaders.
- **Stock driver: safer resource binding** (`stock_driver_descriptor_sets`), Auto: gives the GPU
  its textures and buffers through descriptor sets on the stock Qualcomm driver, which can write
  to memory it already freed when they are pushed. Turnip keeps pushing. **On** and **Off** force
  one way on any driver, to compare. A precaution, not shown to fix a particular crash. On an AYN
  Thor it cost less than 0.1 ms per frame on two title screens; longer play was not compared.
- **Turnip: render in system memory**, off: custom Turnip drivers only
  (`TU_DEBUG=sysmem`); try it if a black block appears in a screen corner.
- **Frame generation** (`frame_generation`, Performance, off by default, experimental): whole
  pictures between the game's own from the MIT lsfg-vk 1.0 code and the shaders of your own
  `Lossless.dll`. You need a copy of Lossless Scaling, a paid app; nothing from it comes with
  Zakuroishi, which is not affiliated with it or its developer. Use a Turnip driver: the stock
  driver has not been measured. It adds input delay (about 25 ms by design plus queue, not
  measured end to end), and text and menus can smear. Top screen only. Screens that draw
  at 60, such as the title and intro, reach about 80% speed at 4×. Measured on one device
  (AYN Thor) and one game.
  - **Import once:** copy `Lossless.dll` from your Lossless Scaling folder to the device, then
    Game settings → Performance → **Import your Lossless.dll…** and choose it. It is checked,
    translated in the app's private storage and the app's copy deleted; you can delete yours from
    the device too. A file that isn't a usable DLL is refused and shaders already imported stay.
    Lossless.dll 3.2.2.0 and 3.3.0.0 are the versions tested; another may not fit, and the import
    then refuses it and keeps the shaders you had. No file is ever downloaded.
  - **On and off, per game:** the **Frame generation** switch, applied at the next launch.
    Turning it on turns off Frame interpolation in the same page, and the other way around.
    If it is on with nothing imported, the game starts normally without it and says so.
  - **Pictures per game picture** (`frame_generation_multiplier`): 4× runs the panel at 120 Hz,
    2× stays at 60 Hz. If Android holds the screen at 60 Hz, 4× switches itself to 2× and says so.
    On a 60 Hz panel on the Thor (Ultra Moon, 3× + HD, Turnip) the switch ran: about
    60 presents/s, game 30 fps, 100.4% speed, no audio underruns. Without it that
    setup ran at 15 game fps and 50.1% speed.
    **Motion search size**
    (`frame_generation_flow`): smaller costs the GPU less and follows motion less closely.
  - **Rest in 60 FPS scenes** (`frame_generation_rest`, on by default): where the game itself
    draws 60 pictures a second (titles, intros), show those and make none in between. Such
    scenes ran at 75-80% speed at 4× on the Thor with it off; with it on, Ultra Moon's intro held
    100.1-100.5% at 4× on a 120 Hz panel (two launches per side, one device; other games not
    measured). It is on by default because it was the better side in every measured window and changed nothing in 30 FPS scenes.
    A game that already had the setting stored keeps its stored value.
  - **Prepare while the game loads** (`frame_generation_prebuild`, Troubleshooting, on by default): builds the graph before the game's first picture (at 400x240 times the render scale; a first picture of another size rebuilds it there), so Ultra Moon's intro no longer stalls ~0.5 s on the build; the log shows `prebuilt before the first frame in N ms`. Off builds it at the first picture. Not yet A/B measured on a device.
- **Frame interpolation** (`interpolate`, Performance, off by default): for games that
  draw every other refresh, such as Ultra Moon, it draws a picture in between from the
  game's own draws with positions halfway, so game speed does not change. Use it with a
  Turnip driver: on the Thor, Ultra Moon held 58-60 distinct pictures per second on
  Turnip but fell to 65-77% speed on the stock Qualcomm driver. The newest picture waits
  about one refresh (16.7 ms). Camera cuts are refused. It needs hardware rendering, and
  it is disabled during GPU readback or when the top screen goes to the second display.
- **Fast texture decoding**, on: decodes every texture format tile by tile; the
  largest battle-start win (worst frame 53.8 → 37.6 ms on the Thor).
- **HD textures: look up pictures in the background**, on: field-entry frame
  58.9 → 46.8 ms; an HD picture may appear a frame later.
- **HD textures: pooled upload memory / limit upload size per frame / copy pictures
  in the background**, on: remove HD picture allocations and copies from the game
  thread; no single one measurably changes the worst frame.

- **Measure graphics chip time** (`gpu_timing`), off: adds `gpu_ms`, the graphics chip's busy time
  per frame, to the benchmark line in the log. For testing; with it off nothing is measured.

- **Speed experiments** (Troubleshooting; the half resolution step is under Graphics), all off:
  **Draw rotated for the screen** (`pre_rotate`),
  **Lower the resolution after a slow session** (`fit_resolution`),
  **Add half a resolution step** (`half_step_resolution`),
  **Leaner render passes** (`lean_passes`),
  **Fewer helper threads on small processors** (`lean_helpers`).
  In one game on an AYN Thor with the stock driver, **Leaner render passes** gained about half a point of speed in a
  heavy scene and **Fewer helper threads** gained nothing. The first two are not measured.
  **Draw rotated for the screen** only matters where the screen is mounted turned from the way the game is shown.
  **Lower the resolution after a slow session** needs **Measure graphics chip time** on, and a graphics chip that
  reports its time. After about a minute of play slowed down by the graphics chip, the next start is one step lower,
  never below 1x, and the app says so once. It never goes back up by itself: turning it off restores your resolution.
  It only works for a game with no resolution of its own set.
  **Leaner render passes** loads and stores less picture data in the graphics chip. It needs
  **Lighter render passes** (`tile_passes`) on, its default. If you see square blocks of old or random picture, turn it off.
  **Add half a resolution step** is a picture quality step, not a speed-up: it draws half a step above the chosen
  resolution, 1.5x instead of 1x, 2.5x instead of 2x, and needs more from the graphics chip.
  8x stays 8x. Text or edges may shift by a pixel.
  **Fewer helper threads on small processors** uses one to three helper threads, by the number of fast cores, and
  where one core is the fastest it keeps the helpers off it. On bigger processors the number stays three and only the
  cores they run on change. Off, there are always three, on any core. It may also cost speed: the game can end up
  waiting longer for the helpers.

- **Skip right eye** (`skip_unseen_right_eye`, Performance), off: some games draw a
  second picture for the right eye even with 3D off. Leaving it out makes some games much faster,
  but others flicker or lose parts of the picture; turn it off if that happens. It does nothing
  in games on a short built-in list whose second picture is something else, or with frame
  interpolation or run-ahead on. It turns itself off until the game is started again when the
  game reads or copies the right eye's picture, draws over it without clearing it first, or a
  wrong guess left something out. Many games gain nothing.
  **Skip right eye: follow copies** (`follow_right_eye_copies`), off, shown while the switch above
  is on: a game may copy the right eye's picture without ending the skip, as long as only the
  right eye uses the copy. In PC runs of 13 games one of them gained from it, leaving out 49% of
  its draws; no picture differed. In one game on an AYN Thor it added nothing to the setting above.

- **Warm up vertex programs / GPU pipelines at launch**, on: compiles what earlier
  sessions used in the background at start; battle-start worst frame 66.7 → 41.3 ms.
  The first session of a game still compiles as it goes.
- **Prepare shaders before the game starts** (`warm_before_start`, Performance), on: the game
  waits until the vertex programs and GPU pipelines from earlier runs and from the game's own
  files are ready, 20 s at most. A wait longer than a moment shows a loading bar with **Start now**
  and **Exit**; what is left is prepared in the background. The first start of a game reads its
  files first (step 1 of 2) if the library has not done it yet; a scan cut off by the limit
  starts again another time. It needs hardware rendering and does nothing with shader
  compilation set to Wait. In one game on an AYN Thor, a second start with the older wait had a
  worst frame of 43 to 44 ms, against 69 to 99 ms without it. The loading bar and the first start
  have not been tried on a device.
- **Low-performance mode:** preparing from the game's files (`prepare_from_game`) is off by
  default. When on, the game starts after 60 seconds of preparing even if shaders are left, and
  the next start goes on with them.
- **The list of GPU pipelines** is saved a few seconds after new ones stop appearing, at most every
  15 s (at least every 60 s while they keep coming), when the app goes to the background and on exit.
- **A pipeline from the game's files** is left out only after two starts ended while it was being
  made. An exit or going to the background does not count; Clear shader cache, a new app version or
  a new driver tries it again.
- **Share matching vertex programs** (`share_vertex_code`), off, experimental: vertex programs that differ only in unused code are compiled once. In one game on an AYN Thor, with the game's shaders prepared, draws no longer waited for vertex programs; no drop in visible stutter was measured.
- **Build pipelines from the game's materials** (`exact_ahead`, no switch of its own): comes with the preparation above unless it was turned off before. In one game on an AYN Thor, fewer draws used the general shaders; no drop in visible stutter was measured.
- **Shade draws on other threads**, on: the shade-ahead for the CPU vertex path,
  ported from upstream 0.2.31; off only to compare.
- **Keep vertex arrays on the GPU** (`kept_arrays`), on: upstream's vertex-array heap after 0.2.32,
  which keeps unchanged model data in GPU memory across batches; off stages every array each draw,
  to compare. With the stock driver on an AYN Thor it has no effect.
- **Keep sound in step with the picture** (`audio_queue_managed`), on: the desktop
  queue (~125 ms, drift trim, time stretch, fades); off is 0.2.0's, ~230 ms behind.
- **Low-latency sound output** (`low_latency_audio`), off: asks AAudio for a FAST track
  (allocated session, Game usage); on the Thor a global software equalizer denies FAST.
- **Never miss a quick tap** (`latch_short_presses`), on: a button or touch pressed and
  released between two frames counts as pressed for one frame, on-screen buttons included.
- **Vsync: show frames sooner** (`short_vsync_queue`), Auto: use the surface's minimum
  image count with Turnip. On and Off override Auto. Saved switches retain their values.
- **Show pictures on time** (`timed_presents`), off: experimental. Schedule the main
  display at normal speed with Vsync and driver timing feedback. Follow the screen,
  interpolation and frame generation use their own pacing. Applies when the game starts next.
- **Service requests wait for the reply even when idle** (`request_wait_idle`), off: a
  request to a system service is answered at once when no other game thread could run;
  on brings back the old wait on every request, to compare. No gain measured on an AYN Thor.
- **Performance hints: keep cores fast** (`performance_hints_tight`), off: the Android 12+ hint session's target
  is a quarter of the frame time, so the processor stays faster between frames. No gain on an AYN Thor in one
  game; it may help on devices with a Mali graphics chip (not tested by us). Uses more battery.
- **Catch up further after a stutter** (`refill_vsync_queue`), off: under vsync a slow frame is made up for by up to three frames at once, not one. It does nothing on a 120 Hz screen. Not measured yet.
- **Pause added pictures when too slow** (`rest_added_pictures`), on: interpolation and frame generation pause for 10 s or more after two seconds under 95% speed. It does nothing with both off. In a heavy scene of one game on an AYN Thor with interpolation, speed went from 37% to 76%.
- **Background work gives way to the game** (`helper_threads_give_way`), on: the warm-up and hot-recompile
  threads, pipeline compilers, and texture pack reading and lookup run at nice 4 and on any core
  (the texture upscaler, already lower, only gains the cores). Off only to compare. No difference measured on an AYN Thor.
- **Keep the sound output open** (`keep_audio_stream`), on: the menu, a lost focus, quick states
  and rewind pause or empty one output instead of closing it and opening it again; a changed output
  device still opens it anew. Off is the old way, to compare. On an AYN Thor one output lasted through a launch, a state save and load, and five menu visits.
- **Save states in the background** (`background_state_save`), off: saving a slot holds the game for a copy of
  its memory (135 MB, 266 MB as a New 3DS) while a thread packs and writes it; "saved" and the slot's picture come when it is
  on the storage. Off: the game waits for all of it. On an AYN Thor the game was held for about 36 ms; the wait with it off was not timed.

Scripted A/B on a device: `android/scripts/device-test.sh` (see its header).

For developers: the adb settings hook (`.DebugSettings`, see `DebugSettings.java`) also takes
`controller_bindings` in its `set` JSON, as an object of Android key code to target, for example
`{"controller_bindings":{"96":"a","102":"quick_save"}}`. Targets are `fast_forward`, `a`, `b`,
`x`, `y`, `l`, `r`, `zl`, `zr`, `start`, `select`, `up`, `down`, `left`, `right`, `none`,
`motion_gate`, `quick_save`, `quick_load`, `swap_screens`, `screenshot`, `pause_menu`, `cycle_layout`,
`circle_up`, `circle_down`, `circle_left`, `circle_right`, `c_up`, `c_down`, `c_left`, `c_right`, `turbo`, `blow` and `fast_forward_toggle`. The
object replaces the whole set, as Save on the Button mapping page does. A key code that is not
1-4 digits or an unknown target refuses the whole call and nothing is written. Changes apply at
the next launch. The hook ran no test on a device for this key.

Driver results depend on the scene and whether emulation is capped. Earlier
normal-speed tests on an AYN Thor (Ultra Moon, 3× + HD, 0.1.7) found:

| Driver | Result |
|---|---|
| System Qualcomm | 60 emulation refreshes/s, ~4.0 ms emulation per frame, no artifacts |
| Balemuni Apex Ultimate, Mesa 26.3.0-devel (Turnip) | 60 FPS, ~4.4 ms; a black block in the top screen's bottom-left corner |

A later uncapped comparison of the same saved Route 2 grass scene, 3× + HD,
measured **111.4 emulation FPS (1.86× speed) on system Qualcomm** and **170.9
(2.86×) on the imported Turnip build**. Each used 30 seconds warmup and a
60-second capture. Both submitted about 60 pictures/s; the presentation counter
alone hid the difference. The stock run showed more GPU queue waits.

Use the tested Turnip build when fast-forward headroom matters in that workload.
System Qualcomm remains the option for the observed Turnip corner artifact:
if a small black rectangle appears, disable the custom driver and restart.
These measurements do not rank every driver release, game or device; see
[the verification record](testing.md).

**Frozen-game log:** when a running game shows no new picture for 10 s, the app log (tag `Zakuro`, lines starting `freeze`) says what each emulated thread was doing: numbers and names only, at most three times a run.

## Two displays and custom drivers

**Bottom screen on second display** routes the top screen to the main display and the touch screen to
the second one. Auto, the default, uses only a second screen built into the device; On also uses a TV
or other display, the built-in one first; Off keeps both screens on the main display. Low-performance
mode follows the same setting. Swap exchanges the two screens;
external stretch is independent. Disconnecting the second display falls back to
the normal main-screen layout. The external presenter currently uses GPU
readback. Main/top and secondary/bottom routing have been checked on the Thor;
other display configurations still need device testing.

In Performance settings, import a trusted ARM64 Android Vulkan driver ZIP. Imported from a game's settings it is
chosen for that game; imported from the settings for all games it is chosen for every game without its own choice.
**Vulkan driver** then offers **Same as All games**, **System driver** and the imported ones. Imports are bounded and
private, with metadata/API and ELF checks; the system driver remains the default. A game starts with the system driver,
and says so, when the chosen driver is missing or damaged, or when it stopped that game before its first picture. To try
such a driver again, choose it again in the list. A driver that fails later in a game is not noticed: choose another one yourself. Driver/GPU compatibility still
requires testing on the handheld. No driver pack is included with the APK.
Imported drivers are made by third parties; you use them at your own risk.

## Saves and recovery

Press **X** on a game and choose **Saves**, or use **Settings → Manage saves**. You do not need root access or an app-data file manager.

- **Export ZIP…**: first save inside the game and exit to the library. Choose a
  destination in Android's file picker: Downloads, SD card, or an installed cloud
  provider. The ZIP contains ordinary files you can extract on a computer.
- **Restore ZIP…**: choose a Zakuro save backup for the same game and confirm
  replacement. The archive is checked before replacing the current saves. The
  previous saves are first kept as a recovery copy (see **Automatic copies**); if
  that copy cannot be made, nothing is replaced.
- **All games…** (also **Menu → Save exports**): choose a folder once, then the app
  writes `TITLE_ID.zip`, the same ZIP as Export ZIP, after you close a game whose
  saves changed. **Export all saves now** does it for every game. Off by default.
  These are copies and are never read back: restore one with Restore ZIP. A ZIP of
  that name already in the folder before the first export is kept as
  `TITLE_ID.kept.zip`. Give each device that syncs its exports its own folder.

**Automatic copies.** When a game starts, its in-game saves are copied if they
changed since the last such copy, and before Restore ZIP replaces them they are
copied too. The newest 3 of each kind are kept. To go back, choose **Restore ZIP…**,
open **Zakuroishi saves** in the picker, then the game, **Automatic copies**, and the
date you want. Saves over 8 MB are not copied at game start, nor is any save
when less than 256 MB of storage is free, and a copy at start that fails does not stop
the game. **Uninstalling the app deletes every save and
these copies** unless you export first (or tick the keep-data box, where Android
shows one).

**Save editors (file picker).** Zakuroishi appears as **Zakuroishi saves** in
Android's file picker (Open from → scroll the side drawer), with one folder per game
holding its in-game saves, e.g. `savedata/<TITLE_ID>/main` for the Pokémon games. An
editor that opens files through the picker (PKForge, PKHeX ports) can open and save
them in place; no extra permission is needed and other apps only get the file you
pick. Writes are refused while that game is running, and files can't be created,
renamed or deleted from the picker. Quick save states are not listed. Before a write,
0.3.1 and earlier copy the saves to `user.previous`. 0.4.0 and later instead keep
the 3 newest backups of the in-game saves as `user.backup-<ms>`, skipping a copy when
nothing changed; browse them read-only under `:backups` in the game's folder in the picker.

Save transfers are blocked while the game's runtime holds its saves open, including
when it is paused in the background. Exit the game rather than just pressing Home.
After restoring, launch normally; loading an older quick save state can overwrite
the restored progress. These backups cover **in-game saves**, not quick save states,
ROMs, native game code or texture packs. Keep exported ZIPs somewhere outside the
app before uninstalling or clearing its data. Restore accepts this app's backup
format, not arbitrary ZIPs from other emulators.

The app stores files privately beneath Android's app files directory:

| Path relative to `files/` | Purpose |
| --- | --- |
| `savedata/TITLE_ID/user/` | Stable in-game saves, linked into each import |
| `savedata/TITLE_ID/user.previous/` | Recovery copy retained by Restore ZIP (0.3.1 and earlier: also the save-editor backup) |
| `savedata/TITLE_ID/user.backup-<ms>/` | Save-editor backups, 3 newest kept (0.4.0 and later) |
| `savedata/TITLE_ID/before-start-*.zip`, `before-restore-*.zip` | Automatic copies, 3 newest of each |
| `imports/TITLE_ID.active` | Atomically activated version UUID |
| `imports/UUID/game/game.3ds` | Imported original ROM |
| `imports/UUID/code/title.so` | Read-only native game library |
| `imports/UUID/data/mods/TITLE_ID/textures/` | Optional replacement pack |
| `imports/UUID/data/mods/TITLE_ID/romfs/`, `romfs_ext/` | Optional mod (also `code.ips`, `code.bps`, `code.bin`, `exheader.bin`) |
| `imports/UUID/data/cheats/TITLE_ID.txt` | Optional imported cheat file (copied to a new import of the game) |
| `imports/UUID/data/states/TITLE_ID/0.state` | Quick-save slot for this import |
| `imports/UUID/data/states/TITLE_ID/1.state` to `9.state` | Numbered state slots (pause menu: Save state… / Load state…) |

Save state… and Load state… list the quick slot (slot 0, also X and Y in the pause menu) and slots 1-9
with their save time (file modified time); overwriting and loading ask first, and empty slots cannot be loaded.
While the game writes its own save, saving or loading a state is refused with a short message; try again a moment later. Deleting an old import
removes its whole `states` folder, so every slot goes with it.
Each save also writes a small `N.png` thumbnail beside `N.state` (the game as the state was saved; a save that is refused or fails leaves the old picture), shown in the slot list; states from older builds show a blank tile and load as before.
**Button mapping** can also bind Quick save, Quick load (asks first), Swap screens, Screenshot and Pause menu to controller buttons; they act once per press and never reach the game. It can also bind a button to a Circle Pad or C-stick direction (up, down, left, right): held, it pushes that stick all the way, over what the stick itself does; two opposite buttons cancel (checked on the AYN Thor).
**Cycle layout** (a Button mapping action) switches the screen layout live to the next of Top over bottom, Side by side, Large top, Hybrid, Inset, Custom, Top screen only and Bottom screen only, then back, with a short message naming it; like Swap screens it lasts for the session and does not change saved settings. With Bottom screen on second display and a second display connected it only says "Layout is fixed with two displays". Host-checked, not run on device.
**Turbo** (a Button mapping action): while held, A, B, X and Y that are also held repeat about 15 times a second (2 frames down, 2 up); alone it does nothing. Host-checked, not run on device.
**Blow into microphone** (a Button mapping action): while held, the game's microphone hears blowing (noise); otherwise it hears what **Microphone** (Audio) says: silence, or the handheld's own microphone. Host-checked, not run on device.
**Fast-forward (toggle)** (a Button mapping action): one press turns fast-forward on, the next turns it off, with a short message; it runs at the Fast-forward speed setting, and the hold-to-run Fast-forward button still works alongside it. Host-checked, not run on device.
**Button mapping** can also bind **Enlarge small screen**, **Stylus down (hold)** and **Slow motion** (speed: **Slow motion speed**, under Controls). Enlarge in Stacked or Side by side shows the bottom screen big. With **Right stick** set to stylus drag, the stick drags the stylus on the bottom screen. **Touch buttons…** makes a gamepad button tap a chosen spot of the bottom screen.

**Controls → DualSense touchpad** works in normal and low-performance mode when Android exposes the controller's touchpad. It defaults to **Off**. **Point and press** moves the cursor with one finger. Press the pad to hold the stylus down and release it to lift. **Direct** touches the bottom screen while your finger is on the pad. The middle of the pad maps to the 3DS screen and the sides stop at its edges. A finger on the touchscreen takes priority. Menus release capture. In low-performance mode a change applies at the next start. Untested on a real controller.

Reimport keeps in-game saves; quick states are not a substitute for in-game saving. Low-performance mode loads
states made by version 0.9.0 or later; if an update changes what a state holds, older ones are refused. Component replacement keeps the current import's
state files. Adding a game again frees the earlier import's copy of the game and its native code once the new one is
in place; its save states, mods and textures stay, as do old component backups. **Tools → Storage** lists what is left
and deletes one at a time after a confirm. Large imports need space for both old and new copies while they run.
The app keeps its own copy of an added game, so the files it was added from are no longer needed by it. App-private data is not ordinarily browsable in Android's
Files app. Back up saves before uninstalling or clearing app data.

## Rewind, clips, resume and videos

- **Rewind** (System, default off) adds Rewind to the pause menu and to Button mapping. Each press goes back about 5 seconds. It turns Run-ahead off, and in-game saves stay as they are.
- **Clips:** **Record clip** in the pause menu records, and **Clips…** plays a clip back without changing your save. With Rewind on, **Save the last moments** (Button mapping) keeps what just happened as a clip.
- **Quick Resume** (System, default off) keeps your spot when you leave a game and offers it at the next start. It keeps the 3, 5 or 10 games played last (**Games kept**, All games). A spot is used once. It is dropped when the game's saves have changed since you left, and all spots are dropped when the app is updated. Saving inside the game is still the safe way. Quick Resume needs the official build: a build from the public source does not have it.
- **Videos:** save a clip as a video, or choose **Record video** in the pause menu. Videos are 800x960 MP4 files with the top screen above the bottom one and the game's sound, without the clock or on-screen buttons. They hold only picture and sound. A 120 FPS game is saved at 60. They are saved in `Movies/Zakuroishi`.

## Tools menu

In 0.4.0 and 0.5.0 the library header has a **Tools** menu; from 0.6.0 the same items are in
**Menu**:

- **Storage** shows the free space and every installed game, largest first. Choose a game to see what takes the space
  (game files, native code, updates and DLC, texture pack, mods, shader cache, quick states, saves) and to
  clear or delete one part of it.
  - **Delete game** removes the app's copy of the game with its updates, DLC, cheats, mods, texture pack and quick states.
    Its in-game save and settings stay, and are there again after you import the game again. The file you added the game
    from is never touched. A delete that is cut off is finished at the next start of the app.
  - **Back up save**, **Restore save** and **Delete save** work with the in-game save. Deleting asks twice and offers a
    backup first. The automatic copies stay until you delete them too.
  - Saves of games that are no longer installed are listed below the games, with the same save actions.
  - Old imports, previous native code, texture and mod backups and unfinished imports are listed last, and deleted one at
    a time after a confirm. Deleting an old import also deletes its quick states.
  - Nothing is deleted while a game or an import runs.
- **Export diagnostics** writes app, device and log details to a text file. Picker
  and IPv4 addresses are removed; file paths, game IDs and nicknames can remain, so read it before sharing.
- **Crash reports**: when a panic in the emulator ends a game, a text file is written to the app's
  `files/reports` (newest 5: version, title id, a few settings, the error), and the library offers
  to share it once. Nothing is sent by itself. Native crashes (signals) and Low-performance mode
  write none.
- **Export settings** / **Import settings** use a JSON file of the All games settings, per-game settings,
  controller mappings, enhancements and the menu music choice (not your own song). No drivers, saves, ROMs or wireless room settings; room settings in an older file are ignored. Import refuses the
  whole file if any value is invalid. Settings that this version no longer has are skipped, and the message names them.

**Read game data ahead** (`read_ahead`, off until measured): large game reads and
the recompiled code are asked of the storage before they are used. The `frame
hitch` log line's `major_faults` counts the waits it is meant to remove.

## Verification limits

See [Testing](testing.md) for exact artifacts and checks. APK packaging, host
tests and emulator UI/import tests do not establish ARM64 gameplay, Thor dual
screen/sensor behavior, 16 KB device execution, or performance.
Use the [benchmark protocol](benchmark.md) for measurements.
