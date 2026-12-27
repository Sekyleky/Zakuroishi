# Security

Zakuroishi runs native code that you build or download yourself. This page says what that
means and what the app does and does not check.

## What you are trusting

These run or load with the app's own access (its private files, including every game's
saves) and nothing more:

- **A game's `title.so`.** It is machine code that executes inside the app's `:game` process.
- **A custom Vulkan driver ZIP.** It is loaded into the same process as a graphics driver.
- **Mods.** Code mods (`code.ips`, `code.bps`, `code.bin`) change the code the game runs,
  and file mods change its files.
- **Frame generation.** The shaders it uses are translated on the device from your own
  `Lossless.dll`. The output is stored and run as GPU code.

Use only files you built yourself or got from someone you trust. A `title.so` found in a
game folder you add is copied only after you choose to use it.

## What the app checks

Structure, not safety. Import checks that a ROM header, ELF exports and ABI value, PNG
chunks and driver metadata are well formed and fit the free space, before copying anything.
A file that passes is not shown to be harmless: the app never runs a library to inspect it,
and a well-formed library can still do anything the app can do.

## What it cannot check

- Whether a `title.so`, driver or mod is malicious.
- Whether a `title.so` was built from the ROM you imported, or with the generator you
  think you used.
- Whether a `Lossless.dll` is the genuine one.

## Network

The manifest (`android/app/src/main/AndroidManifest.xml`) declares only `RECORD_AUDIO`, which
Android grants only after you allow it when a game set to Microphone > Handheld microphone
starts; once allowed, a `title.so` could listen too. The published APK is built with
`POST_NOTIFICATIONS`, foreground-service and `WAKE_LOCK` permissions for on-device builds, and
from 0.9.0 with `INTERNET`, `ACCESS_NETWORK_STATE`, `REQUEST_INSTALL_PACKAGES` and
`UPDATE_PACKAGES_WITHOUT_USER_ACTION`. Stable releases before 0.9.0 had no network permission.

Android grants a permission to the whole app. Native game code you import or build (`title.so`)
and imported drivers run with the app's access, which now includes the network, so a bad library
could send away anything the app can reach. Only use code you trust. It could also damage or delete what the app can reach, such as saves and imported
games, or crash the device's graphics driver. Android's sandbox still applies.

The app's own code uses the network for three things. The updater asks `api.github.com` for new
releases when the library opens, at most once a day and not on the first start; this check is on
by default and can be turned off, and nothing is downloaded until you choose Install. Local
wireless rooms are off by default. Joining connects to the address you set. Hosting listens on
every IPv4 network the device is connected to, and with no room password anyone who can reach
the port can join. Room traffic, including the password, is not encrypted: use rooms only on a
network you trust. Exported settings leave room settings out. Online artwork, below, is the third.

Online artwork is off until you turn on Interface > Online artwork or choose
Menu > Download artwork. It then requests pictures over HTTPS from `art.gametdb.com` (the URL
holds the game's 4-character code) and `raw.githubusercontent.com` (the game's public name; if
that fails, `cdn.jsdelivr.net`), plus a public game list from GitHub. A search in a game's Artwork
screen asks the same servers. If you add your own SteamGridDB or TheGamesDB key, downloads and searches
also send the game's name and that site's key to `www.steamgriddb.com` or `api.thegamesdb.net`, and load
pictures from their image servers without the key. Keys are stored in the app's private files and left out of exported settings and diagnostics. Those servers see that
and your IP address, with the app's name and version. No device ID, account, save or file is sent.

## Saves and the file picker

Each game's in-game saves are offered as **Zakuroishi saves** in Android's file picker, for
save editors. The provider needs a system permission, so only the picker can open it, and
you choose each file. An app you give a save file to can read and change that save. Writes
are refused while the game runs; files cannot be created, renamed or deleted from the
picker. Releases up to 0.3.1 copy the saves to `user.previous` before an editor writes.
After that, the app keeps the 3 newest backups as `user.backup-<ms>`, shown read-only under
`:backups` in the picker. Export a ZIP first if the save matters.

## Check a build

- **APK.** Compare the download with `SHA256SUMS.txt` from the release. Check the signer
  with `apksigner verify --print-certs`, against the fingerprints [below](#verify-the-signing-certificate).
- **Native code and drivers.** The app shows a SHA-256 when you add a game, replace native
  code or import a driver (from the next release). Compare it with the hash of the file you
  built or downloaded, for example `Get-FileHash` or `sha256sum`.
- **Build it yourself.** [Development](docs/development.md) has the steps. A self-built APK
  has a different signing key and will not update over a published one.

## Verify the signing certificate

APKs published up to 0.3.1 are signed with a development certificate, `CN=Zakuro Android Windows Test`:

```text
5821ce1e0d2c1aa009bc1d269ae3865d50ce1448854d067203ce406dea967228
```

Releases after 0.3.1 are signed with the release certificate, `CN=Zakuroishi Release, O=Zakuroishi`:

```text
56d7615f627991436670380ccbb8b061b7bca717044d209607a98d44e4a82b0e
```

Check it with `apksigner verify --print-certs APK`. Android only updates an installed app from an
APK whose certificate matches or descends from the installed one. New APKs carry a signed lineage
from the old certificate to the new one (`android/signing/lineage.bin`), so they install over the
old ones and keep your data. See [Development](docs/development.md#release-key).

## Report a problem

Open an issue at <https://github.com/Sekyleky/Zakuroishi/issues/new/choose>. GitHub's private
vulnerability reporting is not switched on for this repository. For a security problem,
say so in the title and leave out exploit details, keys and personal data; a way to share
the details privately can be arranged in the issue.
