Zakuroishi 0.12.2 sorts the settings in a new order, fixes the menus and turns display pacing off by default.

- **Settings in a new order:** Graphics, Screen, Performance, Controls, Button mapping, Audio, System and Troubleshooting. Your values stay.
- **Skip right eye** is now under Performance. It helps a lot in some games and breaks others.
- **Pace to display refresh** (Performance) is now off by default, also in installs that never changed it. Turn it on if motion looks uneven. **Follow the screen** no longer needs it.
- **Menus do less work:** parts that stand still are drawn once and reused while the background moves. The picture is the same.
- **A background video** pauses while Settings covers it.
- **Library:** icons are read again when a game's file changes, and games with equal sort values keep a fixed order.
- **Artwork:** the newest choice wins when an earlier download finishes late.
- **Settings:** taps during the slide between tabs hit the right tab, and the focus lands on the right row.
- Clearing the shader cache and listing drivers no longer hold up the menu.

**Known issues**

- The gain in heat and battery from the lighter menus was not measured.
- The new pacing default was not measured on a device in this version.
- At 60 Hz, Follow the screen does not remove the repeated pictures of a 60 FPS game on a device whose two screens run on different clocks.

Checked with automated tests on a PC; the new library drawing was also looked at on an AYN Thor in a test build. See the [changelog](https://github.com/Sekyleky/Zakuroishi/blob/android-handheld/docs/changelog.md) and [known risks and limits](https://github.com/Sekyleky/Zakuroishi/blob/android-handheld/docs/known-issues.md#known-risks-and-limits).

**Before you update:** save inside your game and export your saves. The update clears Quick Resume spots.

Install **Zakuroishi-0.12.2.apk** over your existing app (64-bit ARM, Android 11+; normal mode needs Vulkan 1.3).

Verify with `SHA256SUMS.txt`; certificate SHA-256 `56d7615f627991436670380ccbb8b061b7bca717044d209607a98d44e4a82b0e`.

Provided as is, without warranty; use at your own risk. See the [licence](https://github.com/Sekyleky/Zakuroishi/blob/android-handheld/LICENSE).
