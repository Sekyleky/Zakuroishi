Zakuroishi 0.11.1 keeps automatic copies of your in-game saves and asks before it runs code from a game folder.

- When a game starts, its save is copied if it changed. The newest 3 copies are kept. Saves over 8 MB are not copied, nor is any save when less than 256 MB of storage is free.
- **Restore ZIP** first copies the save it replaces. To go back, choose **Restore ZIP…** and open **Zakuroishi saves**, the game, then **Automatic copies**. If the current save cannot be copied first, nothing is replaced.
- Where Android supports it, uninstalling now offers to keep the app's data.
- If a game folder holds a `title.so`, the app asks before it copies it.
- Exported settings no longer hold wireless room settings, and diagnostics no longer contain IPv4 addresses.
- Damaged game files and patches give an error in more cases, instead of freezing the app. This does not cover low-performance mode.
- The update check no longer runs at the first start.
- The screen can turn off while a game is held by the menu, except in a wireless room.
- Clearer warnings about custom drivers, wireless rooms, heat and battery use. **Menu → About** shows the warranty note and the licences.

The changes were checked with automated tests on a PC; none of them was run on a device. See [known risks and limits](https://github.com/Sekyleky/Zakuroishi/blob/android-handheld/docs/known-issues.md#known-risks-and-limits).

**Before you update:** save inside your game and export your saves. The update clears Quick Resume spots, and low-performance mode does not accept save states from an older version.

Install **Zakuroishi-0.11.1.apk** over your existing app (64-bit ARM, Android 11+; normal mode needs Vulkan 1.3).

Verify with `SHA256SUMS.txt`; certificate SHA-256 `56d7615f627991436670380ccbb8b061b7bca717044d209607a98d44e4a82b0e`.

Provided as is, without warranty; use at your own risk. See the [licence](https://github.com/Sekyleky/Zakuroishi/blob/android-handheld/LICENSE).
