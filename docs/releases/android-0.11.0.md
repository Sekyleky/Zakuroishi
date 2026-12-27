Zakuroishi 0.11.0 adds menu music, makes saves safer and removes stutters.

- Menu music in the library: four built-in tracks or your own song, with a volume setting. It is on by default; turn it off in **Menu → Appearance**.
- Smoother play: on a 120 Hz screen, 60 FPS games now show every picture evenly while they hold full speed. A short stall that came about every 5 seconds in one tested game on a 60 Hz screen is gone. Both were measured on an AYN Thor.
- The sound output stays open over the menu and state loads.
- If you leave a game while it is saving, the app lets the save finish first, for up to four seconds, and warns you if it may still be running.
- Saving or loading a state is refused while the game writes its own save. Try again a moment later.
- Exported save ZIPs are checked after writing, and a failed export no longer deletes a file you already had.
- Sound catches up within a second after fast-forward and no longer runs dry in slow motion.
- On devices with a built-in second screen, games now show the bottom screen there without any setup. To play on a TV or other display too, set **Bottom screen on second display** to **On**; with **Off**, games keep both screens on one display. The library keeps its own **Bottom screen** setting.
- Low-performance mode: play time shows in the library, and the app shows only the settings this mode uses. Its shortcuts now use one button, not combinations.
- The app is smaller: about 40 MB instead of 51.9 MB.

**Before you update:** save inside your game. The update clears Quick Resume spots, and low-performance mode does not accept save states from an older version.

Install **Zakuroishi-0.11.0.apk** over your existing app (64-bit ARM, Android 11+; normal mode needs Vulkan 1.3).

Verify with `SHA256SUMS.txt`; certificate SHA-256 `56d7615f627991436670380ccbb8b061b7bca717044d209607a98d44e4a82b0e`.

Provided as is, without warranty; use at your own risk. See the [licence](https://github.com/Sekyleky/Zakuroishi/blob/android-handheld/LICENSE).
