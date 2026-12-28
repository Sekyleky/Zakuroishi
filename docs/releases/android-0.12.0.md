Zakuroishi 0.12.0 can run games in step with your screen, gives low-performance mode the app's own menu, and makes save states of that mode load again after an update.

- **Follow the screen** (Settings, Display; off by default) makes motion more even. On a 120 Hz screen no picture was repeated in 3 minutes in either mode, at 99 % speed or more. In low-performance mode at 60 Hz with the 30 FPS frame cap, 0.6 pictures a minute were repeated, against 45.7 without it.
- **Low-performance mode** now has the same pause menu, quick menu, Settings page and on-screen info as the normal mode. It draws with OpenGL ES only.
- **Save states of low-performance mode** made by 0.9.0 or later load again. Two earlier updates refused them.
- **Low-performance mode:** leaving a game no longer ends in a crash.
- **Low-performance mode:** when leaving a game, an older background save can no longer hide a newer one still being written.
- A notice when a game is too slow above 1x, and a guide to which resolution to start with.
- **Storage** shows what each game takes and can clear its shader cache. Adding a game again frees the earlier copy.
- Fixes for gamepads that disconnect, very short taps, and touch controls that hid for the wrong device.
- Experimental and off by default: **shaders prepared before play** (not tried on a device yet), and new **speed experiments** (Advanced). Those measured so far showed no gain in a light scene.

**Known issues**

- At 60 Hz, Follow the screen does not remove the repeated pictures of a 60 FPS game on a device whose two screens run on different clocks.
- **Skip the unseen right eye** now turns itself off in more games, to avoid wrong pictures. The gain given for 0.11.2 no longer holds.

Checked with automated tests on a PC. Test builds were run on an AYN Thor; the numbers above are from that device. Longer play was not tested. See the [changelog](https://github.com/Sekyleky/Zakuroishi/blob/android-handheld/docs/changelog.md) and [known risks and limits](https://github.com/Sekyleky/Zakuroishi/blob/android-handheld/docs/known-issues.md#known-risks-and-limits).

**Before you update:** save inside your game and export your saves. The update clears Quick Resume spots.

Install **Zakuroishi-0.12.0.apk** over your existing app (64-bit ARM, Android 11+; normal mode needs Vulkan 1.3).

Verify with `SHA256SUMS.txt`; certificate SHA-256 `56d7615f627991436670380ccbb8b061b7bca717044d209607a98d44e4a82b0e`.

Provided as is, without warranty; use at your own risk. See the [licence](https://github.com/Sekyleky/Zakuroishi/blob/android-handheld/LICENSE).
