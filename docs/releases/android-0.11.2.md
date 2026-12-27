Zakuroishi 0.11.2 adds a precaution against a memory fault in the stock Qualcomm driver, and games no longer see a save that cannot be read as empty.

- The stock Qualcomm driver can write to memory it already freed, which may crash a game or garble its picture. **Stock driver: safer resource binding** (Advanced) is a precaution against that; it is not shown to fix a particular crash. The default is Auto. On two title screens it cost less than 0.1 ms per frame.
- When the device cannot read a save or a mod file, the game now gets an error instead of empty data.
- A second screen that was lost comes back by itself in more cases.
- Fixes for games that waited forever at the start or lost their picture there, and for music or sounds that could stay silent.
- Motion controls now also calibrate on handhelds whose sensor reads too high at rest. It took about a second in four games.
- On 120 Hz screens, a slow start or state load no longer makes the app fall back to the older frame timing. Heavy games can still fall back later.
- Experimental and off by default: **Skip the unseen right eye** (Advanced) leaves out a second picture that some games draw even with 3D off. It can drop pictures. In one game's title demo, the work per frame went from 6.10 to 5.12 ms; it was not tried in play.
- Save states that point to files outside the app's save data are refused.

Some fixes in 0.11.2 are adapted from MIT-licensed forks of this project; thanks to their authors.

Checked with automated tests on a PC. A test build was run on an AYN Thor: six games start, saves load in three games, save states made by the previous version load, and a save survived a forced stop. The numbers above are from that device. Longer play was not tested. See [known risks and limits](https://github.com/Sekyleky/Zakuroishi/blob/android-handheld/docs/known-issues.md#known-risks-and-limits).

**Before you update:** save inside your game and export your saves. The update clears Quick Resume spots, and low-performance mode does not accept save states from an older version.

Install **Zakuroishi-0.11.2.apk** over your existing app (64-bit ARM, Android 11+; normal mode needs Vulkan 1.3).

Verify with `SHA256SUMS.txt`; certificate SHA-256 `56d7615f627991436670380ccbb8b061b7bca717044d209607a98d44e4a82b0e`.

Provided as is, without warranty; use at your own risk. See the [licence](https://github.com/Sekyleky/Zakuroishi/blob/android-handheld/LICENSE).
