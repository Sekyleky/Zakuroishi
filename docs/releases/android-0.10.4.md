Zakuroishi 0.10.4 adds Quick Resume and makes the emulator do less work.

- Quick Resume (off by default) replaces "Continue where you left off": it keeps your spot in the last 3, 5 or 10 games, and their button says **Resume**. Spots kept by the old setting are removed; your saves are not touched.
- Speed: less repeated work for screens, textures, sound and game data, with identical output. Sound stretching in slow games is about 5 times cheaper (measured on a PC, not on a handheld).
- A save state that fails to load no longer leaves the running game half-changed.
- The interface does less work: with a game's options card open, the shelf behind it is no longer redrawn, and returning to the home screen allocates less.

Install **Zakuroishi-0.10.4.apk** over your existing app (64-bit ARM, Android 11+; normal mode needs Vulkan 1.3).

Verify with `SHA256SUMS.txt`; certificate SHA-256 `56d7615f627991436670380ccbb8b061b7bca717044d209607a98d44e4a82b0e`.
