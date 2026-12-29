Zakuroishi 0.12.1 adds a storage screen that can delete games, restore-defaults options, one Vulkan driver for all games and a loading bar for shaders.

- **Storage** (Menu) lists every game with its size. Delete a game, its save, quick states, texture pack, mods or shader cache, or back up and restore a save. Deleting a game keeps its save.
- **Restore defaults** for one game, for every game, or for the whole app. Games and saves are not touched.
- **One Vulkan driver for all games**, with a safe way back: if it is missing, damaged or stopped a game before its first picture, that game starts with the system driver and says so.
- **Loading bar:** shaders are prepared before the game starts, for 20 seconds at most; **Start now** skips it. On by default, off in low-performance mode.
- **Shorter input delay with Turnip drivers.** About 17 ms less was measured on one device, with the setting turned on by hand; it is now on automatically with Turnip.
- New installations get **2x resolution on an Adreno 740** and 1x elsewhere.
- **Low-performance mode:** language and region follow the device and the game, and motion at a 30 FPS cap is even.
- **DualSense touchpad as the stylus** (off by default, not tried on a controller).
- A game started from a shortcut or another frontend **returns there** when it ends.
- **Old settings backups** import again.
- Settings that showed no gain or did nothing are **removed**.

**Known issues**

- Two new switches against stutter are off by default and not measured.
- At 60 Hz, Follow the screen does not remove the repeated pictures of a 60 FPS game on a device whose two screens run on different clocks.

Checked with automated tests on a PC. This version as released was not run on a real graphics chip. See the [changelog](https://github.com/Sekyleky/Zakuroishi/blob/android-handheld/docs/changelog.md) and [known risks and limits](https://github.com/Sekyleky/Zakuroishi/blob/android-handheld/docs/known-issues.md#known-risks-and-limits).

**Before you update:** save inside your game and export your saves. The update clears Quick Resume spots.

Install **Zakuroishi-0.12.1.apk** over your existing app (64-bit ARM, Android 11+; normal mode needs Vulkan 1.3).

Verify with `SHA256SUMS.txt`; certificate SHA-256 `56d7615f627991436670380ccbb8b061b7bca717044d209607a98d44e4a82b0e`.

Provided as is, without warranty; use at your own risk. See the [licence](https://github.com/Sekyleky/Zakuroishi/blob/android-handheld/LICENSE).
