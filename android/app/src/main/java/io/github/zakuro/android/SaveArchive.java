package io.github.zakuro.android;

import java.io.*;
import java.nio.channels.FileChannel;
import java.nio.channels.FileLock;
import java.nio.channels.OverlappingFileLockException;
import java.nio.charset.StandardCharsets;
import java.nio.file.*;
import java.util.*;
import java.util.zip.*;

/** In-game saves only. Callers hold Guard across recovery and every save/native operation. */
final class SaveArchive {
    static final int MAX_ENTRIES = 10000, MAX_DEPTH = 32;
    static final long MAX_BYTES = 1024L * 1024 * 1024, MAX_ZIP_BYTES = MAX_BYTES + 16 * 1024 * 1024;
    private static final String MANIFEST = "save-manifest.txt";
    private static final LinkOption[] NOFOLLOW = {LinkOption.NOFOLLOW_LINKS};

    static final String IN_USE = "Saves are in use. Exit the game to the library (not just Home), then try again.";
    // POSIX drops every lock a process holds on a file when any handle to it closes, so never open a second one.
    private static final Set<Path> HELD = new HashSet<>();

    static final class Guard implements AutoCloseable {
        private final FileChannel channel;
        private final FileLock lock;
        private final Path path;
        private Guard(FileChannel channel, FileLock lock, Path path) { this.channel = channel; this.lock = lock; this.path = path; }
        public void close() throws IOException {
            try { lock.release(); } finally { channel.close(); synchronized (HELD) { HELD.remove(path); } }
        }
    }

    static Guard lock(File filesDir, String titleId) throws IOException {
        Path parent = parent(filesDir, titleId);
        Path path = parent.resolve("save.lock");
        checkFile(path);
        synchronized (HELD) { if (!HELD.add(path)) throw new IOException(IN_USE); }
        FileChannel channel = null;
        try {
            channel = FileChannel.open(path, StandardOpenOption.CREATE, StandardOpenOption.WRITE, LinkOption.NOFOLLOW_LINKS);
            FileLock lock = channel.tryLock();
            if (lock == null) throw new IOException(IN_USE);
            return new Guard(channel, lock, path);
        } catch (IOException | RuntimeException e) {
            if (channel != null) channel.close();
            synchronized (HELD) { HELD.remove(path); }
            if (e instanceof OverlappingFileLockException) throw new IOException(IN_USE, e);
            throw e;
        }
    }

    static void recover(File filesDir, String titleId) throws IOException {
        Path parent = parent(filesDir, titleId), user = parent.resolve("user"), previous = parent.resolve("user.previous");
        checkDirectory(user); checkDirectory(previous);
        if (!exists(user) && exists(previous)) Files.move(previous, user);
        // Unknown staging/retired directories may be the only surviving copy: never sweep them.
    }

    /** The symlink calls shareSaves makes; a host that cannot make symlinks stands in for them in the check. */
    interface Links {
        boolean is(Path path);
        Path target(Path link) throws IOException;
        Path real(Path path) throws IOException;
        void create(Path link, Path target) throws IOException;
    }
    static Links links = new Links() {
        public boolean is(Path path) { return Files.isSymbolicLink(path); }
        public Path target(Path link) throws IOException { return Files.readSymbolicLink(link); }
        public Path real(Path path) throws IOException { return path.toRealPath(); }
        public void create(Path link, Path target) throws IOException { Files.createSymbolicLink(link, target); }
    };

    /**
     * The folder the normal mode saves in for one import. data/user there is a link to savedata/ID/user (every import made
     * by the app), a real folder (an older or hand-made import), or not there yet (savedata/ID/user). Any other link is refused.
     */
    private static Path userOf(File filesDir, String titleId, Path data) throws IOException {
        Path saves = parent(filesDir, titleId).resolve("user"), user = data.resolve("user");
        checkDirectory(saves);
        if (links.is(user)) {
            Path target = data.resolve(links.target(user));
            // the link dangles between the two moves of a restore; recover() ends that
            Path real = exists(saves) ? links.real(user) : links.real(target.getParent()).resolve(target.getFileName());
            if (!real.equals(saves)) throw new IOException("Unsafe save link: " + user);
            return saves;
        }
        if (!exists(user)) return saves;
        checkDirectory(user);
        return user;
    }

    /** An import's data folder, checked to be an ordinary folder below imports/. */
    private static Path dataOf(File filesDir, Path data) throws IOException {
        Path version = links.real(data.getParent());
        if (!version.startsWith(filesDir.toPath().toRealPath().resolve("imports"))) throw new IOException("Unsafe directory: " + version);
        data = version.resolve("data");
        checkDirectory(data);
        return data;
    }

    /** The one answer to "which folder are this game's saves in", for every reader and writer: that of its active import. */
    static Path userDir(File filesDir, String titleId) throws IOException {
        Path saves = parent(filesDir, titleId).resolve("user");
        Path imports = filesDir.toPath().toRealPath().resolve("imports");
        Path pointer = imports.resolve(titleId + ".active"), older = imports.resolve(titleId + ".active.bak");
        if (exists(older)) pointer = older; // as AtomicFile reads it: an unfinished write left the previous pointer here
        checkFile(pointer);
        // no usable import: nothing but savedata/ can be meant
        if (!exists(pointer) || Files.size(pointer) > 128) return saves;
        String name = new String(Files.readAllBytes(pointer), StandardCharsets.UTF_8);
        if (!name.matches("[0-9a-f-]{36}") || !Files.isDirectory(imports.resolve(name), NOFOLLOW)) return saves;
        Path data = imports.resolve(name).resolve("data");
        checkDirectory(data);
        return userOf(filesDir, titleId, data);
    }

    /**
     * Before a game starts: gives an import without data/user the link every import gets, so no empty folder hides a save
     * already in savedata/. Call holding the title's Guard, after recover(). Nothing that exists is touched.
     */
    static void linkSaves(File filesDir, String titleId, File importData) throws IOException {
        Path saves = parent(filesDir, titleId).resolve("user"), data = dataOf(filesDir, importData.toPath()), user = data.resolve("user");
        if (links.is(user) || exists(user)) return;
        if (!exists(data)) Files.createDirectory(data);
        checkDirectory(saves);
        if (!exists(saves)) Files.createDirectory(saves);
        links.create(user, saves);
    }

    /** Points a low-performance game's user/ at the folder the normal mode saves in. Same conditions as linkSaves. */
    static void shareSaves(File filesDir, String titleId, File importData, File lowData) throws IOException {
        linkSaves(filesDir, titleId, importData);
        Path shared = userOf(filesDir, titleId, dataOf(filesDir, importData.toPath()));
        if (!exists(shared)) Files.createDirectory(shared);
        Path link = lowData.toPath().resolve("user");
        if (links.is(link)) {
            if (links.target(link).equals(shared)) return;
            Files.delete(link);
        } else checkAbsent(link);
        links.create(link, shared);
    }

    /**
     * savedata/ID/user while the game saves elsewhere and it holds saves of the game itself (the console's shared data does
     * not count): what an earlier build of low-performance mode wrote. It is only ever read. Null when there is none.
     */
    static Path olderCopy(File filesDir, String titleId) throws IOException {
        Path saves = parent(filesDir, titleId).resolve("user");
        if (!Files.isDirectory(saves, NOFOLLOW) || userDir(filesDir, titleId).equals(saves)) return null;
        for (String kind : new String[]{"savedata", "extdata", "sdmc"}) if (holdsFile(saves.resolve(kind), kind.equals("extdata"))) return saves;
        return null;
    }
    private static boolean holdsFile(Path dir, boolean skipShared) throws IOException {
        if (!Files.isDirectory(dir, NOFOLLOW)) return false;
        try (DirectoryStream<Path> children = Files.newDirectoryStream(dir)) {
            for (Path child : children) {
                if (skipShared && child.getFileName().toString().equals("shared")) continue;
                if (Files.isRegularFile(child, NOFOLLOW) ? Files.size(child) > 0 : holdsFile(child, false)) return true;
            }
        }
        return false;
    }
    static Path olderFile(File filesDir, String titleId, String relative) throws IOException {
        Path older = olderCopy(filesDir, titleId);
        if (older == null) throw new IOException("No older save");
        return below(older, relative);
    }

    // ---- low-performance mode runs a game without its update and DLC, on the save the normal mode uses ----

    private static final String ADDONS_USED = "addons.used", LOW_STATE = "lowmode.confirmed", COPY_PREFIX = "before-low-";
    /** The check makes a copy fail here, as a full disk does. */
    static java.util.function.UnaryOperator<OutputStream> copyOutput = out -> out;

    /** Whether an addons folder holds more than Download Play children: an update, DLC, or a .cia that cannot be read. */
    static boolean addonsUsed(File dir) {
        File[] files = dir.listFiles((folder, name) -> name.toLowerCase(Locale.ROOT).endsWith(".cia"));
        if (files == null) return false;
        for (File file : files) if (ciaKind(file) != 0x00040001) return true;
        // only importing makes this folder, and removing add-ons leaves it: empty means they were here
        return files.length == 0;
    }

    /** The high half of a CIA's title ID, as zakuro-fs's Cia::read finds it; -1 when it cannot be read. */
    private static int ciaKind(File cia) {
        try (RandomAccessFile file = new RandomAccessFile(cia, "r")) {
            file.seek(8);
            long certificates = u32(file), ticket = u32(file);
            long tmd = align(align(align(0x2020) + certificates) + ticket);
            file.seek(tmd);
            int signature = file.readInt() & 0xFFFF;
            if (signature > 5) return -1;
            int header = signature % 3 == 0 ? 0x240 : signature % 3 == 1 ? 0x140 : 0x80;
            file.seek(tmd + header + 0x4C);
            return file.readInt();
        } catch (IOException e) { return -1; }
    }
    private static long align(long n) { return (n + 63) & ~63L; }

    /** Before the normal mode starts a game, under its Guard: it has an update or DLC, and it may change the save. */
    static void normalModeStarts(File filesDir, String titleId, boolean addons) throws IOException {
        Path parent = parent(filesDir, titleId);
        if (addons) markAddons(parent);
        if (!"ok".equals(lowState(parent))) return;
        // a save that cannot be read is asked about again, never a reason for the normal mode not to start
        try { setLowState(parent, "normal " + digest(userDir(filesDir, titleId))); }
        catch (IOException unreadable) { forgetLowConsent(parent); }
    }

    /**
     * Before low-performance mode starts a game, under its Guard. Null when it may start. Else the save is copied aside (a
     * ZIP the ordinary restore takes, which nothing rotates or overwrites) and the player has to say yes: pass what this
     * returns to confirmLowMode. Throws when the copy cannot be made, and then the game must not start.
     */
    /** Whether lowModeCheck has to look at the save, for the UI thread: it reads two small marks only. */
    static boolean lowMayAsk(File filesDir, String titleId, boolean addons) throws IOException {
        Path parent = parent(filesDir, titleId);
        return (addons || exists(parent.resolve(ADDONS_USED))) && !"ok".equals(lowState(parent));
    }

    static String lowModeCheck(File filesDir, String titleId, boolean addons) throws IOException {
        Path parent = parent(filesDir, titleId);
        if (addons) markAddons(parent);
        else if (!exists(parent.resolve(ADDONS_USED))) return null;
        recover(filesDir, titleId);
        String state = lowState(parent);
        if ("ok".equals(state)) return null;
        String save = digest(userDir(filesDir, titleId));
        // no save to lose, or the normal mode left it as it was
        if (save.equals("none") || ("normal " + save).equals(state)) { setLowState(parent, "ok"); return null; }
        keepCopy(filesDir, titleId, userDir(filesDir, titleId), save);
        return save;
    }

    /** The player's yes, under the Guard. False when the save changed since it was asked about. */
    static boolean confirmLowMode(File filesDir, String titleId, String save) throws IOException {
        if (!digest(userDir(filesDir, titleId)).equals(save)) return false;
        setLowState(parent(filesDir, titleId), "ok");
        return true;
    }

    private static void markAddons(Path parent) throws IOException {
        Path mark = parent.resolve(ADDONS_USED);
        checkFile(mark);
        if (!exists(mark)) Files.createFile(mark);
    }
    private static String lowState(Path parent) throws IOException {
        Path file = parent.resolve(LOW_STATE);
        checkFile(file);
        return exists(file) && Files.size(file) <= 128 ? new String(Files.readAllBytes(file), StandardCharsets.UTF_8) : "";
    }
    private static void setLowState(Path parent, String state) throws IOException {
        Path file = parent.resolve(LOW_STATE);
        checkFile(file);
        Files.write(file, state.getBytes(StandardCharsets.UTF_8));
    }
    /** The save was put there from outside the game: the next low-performance start asks again. */
    private static void forgetLowConsent(Path parent) throws IOException {
        Path file = parent.resolve(LOW_STATE);
        checkFile(file);
        Files.deleteIfExists(file);
    }

    /** SHA-256 over the save's names and bytes, "none" when there is no nonempty file. */
    private static String digest(Path user) throws IOException {
        if (!exists(user)) return "none";
        List<Path> paths = new ArrayList<>();
        long[] totals = new long[2];
        collect(user, user, paths, totals);
        if (totals[1] == 0) return "none";
        Collections.sort(paths);
        try {
            java.security.MessageDigest sha = java.security.MessageDigest.getInstance("SHA-256");
            byte[] buffer = new byte[32768];
            for (Path path : paths) {
                if (Files.isDirectory(path, NOFOLLOW)) continue;
                sha.update((user.relativize(path).toString().replace(File.separatorChar, '/') + "\0" + Files.size(path) + "\0").getBytes(StandardCharsets.UTF_8));
                try (InputStream input = Files.newInputStream(path, LinkOption.NOFOLLOW_LINKS)) {
                    for (int n; (n = input.read(buffer)) != -1; ) sha.update(buffer, 0, n);
                }
            }
            return String.format(Locale.ROOT, "%064x", new java.math.BigInteger(1, sha.digest()));
        } catch (java.security.NoSuchAlgorithmException e) { throw new IOException(e); }
    }

    /** One copy per distinct save; complete once it has its name. */
    private static void keepCopy(File filesDir, String titleId, Path user, String save) throws IOException {
        for (Path copy : lowCopies(filesDir, titleId)) if (copy.getFileName().toString().endsWith(end(save))) return;
        writeCopy(filesDir, titleId, user, COPY_PREFIX, System.currentTimeMillis(), save);
    }
    private static String end(String save) { return "-" + save.substring(0, 16) + ".zip"; }
    private static void writeCopy(File filesDir, String titleId, Path user, String prefix, long stamp, String save) throws IOException {
        Path parent = parent(filesDir, titleId);
        // one a kill cut off; no other copy is being written under this Guard
        try (DirectoryStream<Path> old = Files.newDirectoryStream(parent, prefix + "*.part")) {
            for (Path cut : old) Files.delete(cut);
        }
        Path part = Files.createTempFile(parent, prefix, ".part");
        try {
            try (FileOutputStream file = new FileOutputStream(part.toFile())) {
                OutputStream out = new BufferedOutputStream(copyOutput.apply(file), 1 << 16);
                zip(user, titleId, out);
                out.flush();
                file.getFD().sync();
            }
            Files.move(part, parent.resolve(String.format(Locale.ROOT, prefix + "%015d", stamp) + end(save)), StandardCopyOption.ATOMIC_MOVE);
            try (FileChannel folder = FileChannel.open(parent, StandardOpenOption.READ)) { folder.force(true); }
            catch (IOException notOnThisHost) { /* Windows opens no folders; the file itself is synced */ }
        } finally { Files.deleteIfExists(part); }
    }

    /** The copies made before low-performance mode, newest first. */
    static List<Path> lowCopies(File filesDir, String titleId) throws IOException { return copies(filesDir, titleId, COPY_PREFIX); }
    static Path lowCopy(File filesDir, String titleId, String name) throws IOException { return named(lowCopies(filesDir, titleId), name); }
    private static List<Path> copies(File filesDir, String titleId, String prefix) throws IOException {
        List<Path> found = new ArrayList<>();
        try (DirectoryStream<Path> children = Files.newDirectoryStream(parent(filesDir, titleId), prefix + "*.zip")) {
            for (Path child : children)
                if (child.getFileName().toString().matches(prefix + "\\d{15}-[0-9a-f]{16}\\.zip") && Files.isRegularFile(child, NOFOLLOW)) found.add(child);
        }
        Collections.sort(found, Collections.reverseOrder());
        return found;
    }
    private static Path named(List<Path> copies, String name) throws IOException {
        for (Path copy : copies) if (copy.getFileName().toString().equals(name)) return copy;
        throw new IOException("No such copy");
    }

    // ---- automatic copies: the save as it was when a game started, and as it was before a restore replaced it ----

    static final String START_PREFIX = "before-start-", RESTORE_PREFIX = "before-restore-";
    /** ponytail: a bigger save is not copied at game start, it would hold up the launch (low-performance mode copies on the UI thread); copy in the background if one turns up. */
    static long maxStartBytes = 8L << 20;
    /** With less free space than this, none is made at game start: the game's own save needs what is left. */
    static long minFreeBytes = 256L << 20;

    /** A ZIP the ordinary restore takes, when the save differs from the newest one of its kind; the newest 3 of each kind are kept. */
    private static void autoCopy(File filesDir, String titleId, Path user, String prefix) throws IOException {
        String save = digest(user);
        if (save.equals("none")) return;
        List<Path> old = copies(filesDir, titleId, prefix);
        long stamp = System.currentTimeMillis();
        if (!old.isEmpty()) {
            String newest = old.get(0).getFileName().toString();
            if (newest.endsWith(end(save))) return;
            // names sort by time; never go below the newest, even if the clock was set back
            stamp = Math.max(stamp, Long.parseLong(newest.substring(prefix.length(), prefix.length() + 15)) + 1);
        }
        writeCopy(filesDir, titleId, user, prefix, stamp, save);
        List<Path> all = copies(filesDir, titleId, prefix);
        for (int i = KEEP_BACKUPS; i < all.size(); i++) Files.delete(all.get(i));
    }
    /** Under the Guard, after recover(), before the game can write. Never fails or delays a launch for long, never touches the save. */
    static void copyAtStart(File filesDir, String titleId) {
        try {
            if (filesDir.getUsableSpace() >= minFreeBytes && lastChange(filesDir, titleId)[1] <= maxStartBytes) autoCopy(filesDir, titleId, userDir(filesDir, titleId), START_PREFIX);
        } catch (Throwable ignored) { /* a full disk or an unreadable save must not keep the game from starting */ }
    }
    /** Both kinds, newest first within each. */
    static List<Path> autoCopies(File filesDir, String titleId) throws IOException {
        List<Path> found = new ArrayList<>(copies(filesDir, titleId, START_PREFIX));
        found.addAll(copies(filesDir, titleId, RESTORE_PREFIX));
        return found;
    }
    static Path autoCopy(File filesDir, String titleId, String name) throws IOException { return named(autoCopies(filesDir, titleId), name); }

    /** The locks of the games this process has played, held until it ends: each game its own. */
    private static final Map<String, Guard> PLAYING = new HashMap<>();
    static synchronized void hold(File filesDir, String titleId) throws IOException {
        if (!PLAYING.containsKey(titleId)) PLAYING.put(titleId, lock(filesDir, titleId));
    }

    /** When anything in the saves last changed, in milliseconds, and how many bytes they are; zeros without any. Links are not followed. */
    static long[] lastChange(File filesDir, String titleId) throws IOException {
        long[] found = new long[2];
        Path user = userDir(filesDir, titleId);
        if (!exists(user)) return found;
        try (java.util.stream.Stream<Path> all = Files.walk(user)) {
            for (Path path : (Iterable<Path>) all::iterator) {
                found[0] = Math.max(found[0], Files.getLastModifiedTime(path, NOFOLLOW).toMillis());
                if (Files.isRegularFile(path, NOFOLLOW)) found[1] += Files.size(path);
            }
        } catch (UncheckedIOException e) { throw e.getCause(); }
        return found;
    }

    static void exportZip(File filesDir, String titleId, OutputStream out) throws IOException {
        recover(filesDir, titleId);
        zip(userDir(filesDir, titleId), titleId, out);
    }
    private static void zip(Path user, String titleId, OutputStream out) throws IOException {
        List<Path> paths = new ArrayList<>();
        long[] totals = new long[2];
        collect(user, user, paths, totals);
        if (totals[1] == 0) throw new IOException("No nonempty save files");
        try (ZipOutputStream zip = new ZipOutputStream(new FilterOutputStream(out) {
            @Override public void write(byte[] bytes, int from, int count) throws IOException { out.write(bytes, from, count); } // the inherited one goes byte by byte
            public void close() throws IOException { flush(); }
        })) {
            zip.putNextEntry(new ZipEntry(MANIFEST)); zip.write(manifest(titleId)); zip.closeEntry();
            byte[] buffer = new byte[32768];
            long bytes = 0;
            for (Path path : paths) {
                String name = "user/" + user.relativize(path).toString().replace(File.separatorChar, '/');
                if (Files.isDirectory(path, NOFOLLOW) && !name.endsWith("/")) name += "/";
                validateName(name);
                zip.putNextEntry(new ZipEntry(name));
                if (!name.endsWith("/")) {
                    checkFile(path);
                    try (InputStream input = Files.newInputStream(path, LinkOption.NOFOLLOW_LINKS)) {
                        int n;
                        while ((n = input.read(buffer)) != -1) {
                            bytes += n; if (bytes > MAX_BYTES) throw new IOException("Save data too large");
                            zip.write(buffer, 0, n);
                        }
                    }
                }
                zip.closeEntry();
            }
        }
    }

    static void restoreZip(File filesDir, String titleId, InputStream in) throws IOException {
        Path parent = parent(filesDir, titleId);
        // the swap and recover() below only cover savedata/: a game that saves elsewhere would never see the result
        if (!userDir(filesDir, titleId).equals(parent.resolve("user")))
            throw new IOException("This game keeps its saves inside its imported files, where restoring is not safe. Nothing was changed. "
                    + "Export a backup of them, add the game again, then restore.");
        Path work = Files.createTempDirectory(parent, "save-stage-");
        try {
            Path archive = work.resolve("archive.zip"), staged = work.resolve("user");
            try (FileOutputStream output = new FileOutputStream(archive.toFile())) {
                copy(in, output, MAX_ZIP_BYTES); output.getFD().sync();
            }
            List<CentralEntry> entries = centralDirectory(archive);
            Files.createDirectory(staged);
            extract(archive, staged, titleId, entries);
            // Validation finishes before recovery or any change to the live save/backup.
            recover(filesDir, titleId);
            Path user = parent.resolve("user"), previous = parent.resolve("user.previous");
            Path retired = null;
            boolean movedOld = false, keepRetired = false;
            // user.previous from a version that made no ZIP copies may be the only copy of that save
            if (exists(previous) && copies(filesDir, titleId, RESTORE_PREFIX).isEmpty()) {
                try { autoCopy(filesDir, titleId, previous, RESTORE_PREFIX); }
                catch (IOException uncopied) { keepRetired = true; }
            }
            // the save about to be replaced must survive any number of later restores, or nothing is replaced
            if (exists(user)) {
                try { autoCopy(filesDir, titleId, user, RESTORE_PREFIX); }
                catch (IOException e) { throw new IOException("Could not keep a copy of your current saves, so nothing was changed. " + e.getMessage(), e); }
            }
            forgetLowConsent(parent); // before the swap: a kill in between must still bring the question
            QuickResume.drop(filesDir, titleId); // it holds the replaced save
            try {
                if (exists(previous)) {
                    retired = parent.resolve("user.retired-" + UUID.randomUUID());
                    Files.move(previous, retired);
                }
                if (exists(user)) { Files.move(user, previous); movedOld = true; }
                Files.move(staged, user);
            } catch (IOException failure) {
                try {
                    if (movedOld && !exists(user)) Files.move(previous, user);
                    if (retired != null && !exists(previous)) Files.move(retired, previous);
                } catch (IOException rollback) { failure.addSuppressed(rollback); }
                throw failure;
            }
            // Commit succeeded. A cleanup failure leaves an extra backup, not a failed restore.
            if (retired != null && !keepRetired) cleanup(retired);
        } finally { cleanup(work); }
    }

    /** A file or folder of a game's in-game saves, by its path below user/; refuses paths that leave it or pass a link. */
    static Path saveFile(File filesDir, String titleId, String relative) throws IOException {
        Path user = userDir(filesDir, titleId);
        checkDirectory(user);
        return below(user, relative);
    }

    private static Path below(Path root, String relative) throws IOException {
        if (relative.isEmpty()) return root;
        validateName("user/" + relative);
        Path path = root;
        for (String part : relative.split("/")) {
            path = path.resolve(part);
            if (Files.isSymbolicLink(path)) throw new IOException("Symlink in saves");
        }
        return path;
    }

    private static final int KEEP_BACKUPS = 3;
    private static final String BACKUP_PREFIX = "user.backup-";

    /** The game's backup folders, newest first. Only exact "user.backup-" + 15 digits names count; nothing else there is ours to touch. */
    static List<Path> backups(File filesDir, String titleId) throws IOException {
        List<Path> found = new ArrayList<>();
        try (DirectoryStream<Path> children = Files.newDirectoryStream(parent(filesDir, titleId), BACKUP_PREFIX + "*")) {
            for (Path child : children)
                if (child.getFileName().toString().matches("user\\.backup-\\d{15}") && Files.isDirectory(child, NOFOLLOW)) found.add(child);
        }
        Collections.sort(found, Collections.reverseOrder());
        return found;
    }

    /** A file or folder inside a backup, by "NAME/path" (NAME = the 15 digits after "user.backup-"); same refusals as saveFile. */
    static Path backupFile(File filesDir, String titleId, String relative) throws IOException {
        int slash = relative.indexOf('/');
        String name = slash < 0 ? relative : relative.substring(0, slash);
        if (!name.matches("\\d{15}")) throw new IOException("Not a backup");
        Path root = parent(filesDir, titleId).resolve(BACKUP_PREFIX + name);
        if (!Files.isDirectory(root, NOFOLLOW)) throw new IOException("No such backup");
        return below(root, slash < 0 ? "" : relative.substring(slash + 1));
    }

    /**
     * Copies the in-game saves to a new user.backup-<millis> folder before an external editor changes them, keeping the
     * newest 3. Skipped when user is byte-identical to the newest one, so reopening can't rotate good copies out.
     * user.previous is left alone: recover() and restoreZip() own it.
     */
    static void backup(File filesDir, String titleId) throws IOException {
        Path parent = parent(filesDir, titleId), user = userDir(filesDir, titleId);
        forgetLowConsent(parent); // an editor is about to write
        QuickResume.drop(filesDir, titleId); // it holds the save as it was
        List<Path> paths = new ArrayList<>();
        collect(user, user, paths, new long[2]);
        List<Path> old = backups(filesDir, titleId);
        if (!old.isEmpty() && sameTree(user, paths, old.get(0))) return;
        Path staged = Files.createTempDirectory(parent, "save-backup-");
        try {
            for (Path path : paths) {
                Path target = staged.resolve(user.relativize(path).toString());
                if (Files.isDirectory(path, NOFOLLOW)) Files.createDirectories(target);
                else Files.copy(path, target, LinkOption.NOFOLLOW_LINKS);
            }
            // Names sort by time; never go below the newest, even if the clock was set back.
            long stamp = System.currentTimeMillis();
            if (!old.isEmpty()) stamp = Math.max(stamp, Long.parseLong(old.get(0).getFileName().toString().substring(BACKUP_PREFIX.length())) + 1);
            Files.move(staged, parent.resolve(String.format(Locale.ROOT, BACKUP_PREFIX + "%015d", stamp)));
        } finally { cleanup(staged); }
        List<Path> all = backups(filesDir, titleId);
        for (int i = KEEP_BACKUPS; i < all.size(); i++) cleanup(all.get(i));
    }

    private static boolean sameTree(Path user, List<Path> paths, Path other) throws IOException {
        List<Path> theirs = new ArrayList<>();
        try { collect(other, other, theirs, new long[2]); } catch (IOException unreadable) { return false; }
        if (theirs.size() != paths.size()) return false;
        Map<String, Path> byName = new HashMap<>();
        for (Path path : theirs) byName.put(other.relativize(path).toString(), path);
        for (Path path : paths) {
            Path match = byName.get(user.relativize(path).toString());
            if (match == null || Files.isDirectory(path, NOFOLLOW) != Files.isDirectory(match, NOFOLLOW)) return false;
            if (!Files.isDirectory(path, NOFOLLOW) && !sameBytes(path, match)) return false;
        }
        return true;
    }

    private static boolean sameBytes(Path a, Path b) throws IOException {
        if (Files.size(a) != Files.size(b)) return false;
        try (InputStream x = Files.newInputStream(a, LinkOption.NOFOLLOW_LINKS); InputStream y = Files.newInputStream(b, LinkOption.NOFOLLOW_LINKS)) {
            byte[] p = new byte[32768], q = new byte[32768];
            int n;
            while ((n = x.read(p)) != -1) {
                int got = 0;
                while (got < n) { int r = y.read(q, got, n - got); if (r < 0) return false; got += r; }
                if (!Arrays.equals(Arrays.copyOf(p, n), Arrays.copyOf(q, n))) return false;
            }
            return true;
        }
    }

    private static byte[] manifest(String title) {
        return ("zakuro-save-archive=1\ntitle=" + title + "\n").getBytes(StandardCharsets.UTF_8);
    }

    private static Path parent(File filesDir, String title) throws IOException {
        if (title == null || !title.matches("[0-9A-F]{16}")) throw new IOException("Invalid title ID");
        // Android's own filesDir goes through symlinks (/data/user/0 -> /data/data); only our folders must not.
        Path root = filesDir.toPath().toRealPath();
        Path saves = root.resolve("savedata"), parent = saves.resolve(title);
        for (Path dir : Arrays.asList(saves, parent)) {
            checkDirectory(dir);
            if (!exists(dir)) Files.createDirectory(dir);
        }
        return parent;
    }

    private static boolean exists(Path path) { return Files.exists(path, NOFOLLOW); }
    private static void checkDirectory(Path path) throws IOException {
        if (exists(path) && !Files.isDirectory(path, NOFOLLOW)) throw new IOException("Unsafe directory: " + path);
    }
    private static void checkAbsent(Path path) throws IOException {
        if (exists(path)) throw new IOException("Unsafe directory: " + path);
    }
    private static void checkFile(Path path) throws IOException {
        if (exists(path) && !Files.isRegularFile(path, NOFOLLOW)) throw new IOException("Unsafe file: " + path);
    }
    private static void collect(Path root, Path path, List<Path> paths, long[] totals) throws IOException {
        if (Files.isSymbolicLink(path)) throw new IOException("Symlink in saves");
        if (!exists(path)) throw new IOException("No saves");
        String name = "user/" + root.relativize(path).toString().replace(File.separatorChar, '/');
        validateName(name);
        if (paths.size() >= MAX_ENTRIES - 1) throw new IOException("Too many save entries");
        paths.add(path);
        if (Files.isDirectory(path, NOFOLLOW)) {
            try (DirectoryStream<Path> children = Files.newDirectoryStream(path)) {
                for (Path child : children) collect(root, child, paths, totals);
            }
        } else {
            checkFile(path);
            long size = Files.size(path); totals[0] += size;
            if (totals[0] > MAX_BYTES) throw new IOException("Save data too large");
            if (size > 0) totals[1]++;
        }
    }

    private static void validateName(String name) throws IOException {
        if (name.equals(MANIFEST)) return;
        if (!name.startsWith("user/") || name.length() > 4096 || name.indexOf('\\') >= 0)
            throw new IOException("Not a Zakuro save path: " + name + ". The ZIP must contain save-manifest.txt and the user folder from an exported backup.");
        validateParts(name.endsWith("/") ? name.substring(0, name.length() - 1) : name);
    }

    /** The rules every ZIP path from outside passes, saves and mods alike: no empty, "..", absolute, drive or device names. */
    static void validateParts(String bare) throws IOException {
        String[] parts = bare.split("/", -1);
        if (parts.length > MAX_DEPTH + 1) throw new IOException("ZIP path too deep");
        for (String part : parts) {
            if (part.isEmpty() || part.equals(".") || part.equals("..") || part.endsWith(".") || part.endsWith(" "))
                throw new IOException("Unsafe ZIP component");
            for (int i = 0; i < part.length(); i++)
                if (part.charAt(i) < 32 || ":*?\"<>|".indexOf(part.charAt(i)) >= 0)
                    throw new IOException("Unsafe ZIP character");
            if (part.matches("(?i)(CON|PRN|AUX|NUL|COM[1-9]|LPT[1-9])(\\..*)?"))
                throw new IOException("Reserved ZIP component");
        }
    }

    private static long copy(InputStream in, OutputStream out, long limit) throws IOException {
        byte[] buffer = new byte[32768]; long count = 0; int n;
        while ((n = in.read(buffer)) != -1) {
            count += n; if (count > limit) throw new IOException("Archive size limit exceeded");
            out.write(buffer, 0, n);
        }
        return count;
    }

    static final class CentralEntry {
        String raw, name; long size, crc, offset; int type; boolean skip;
    }

    // ZipInputStream alone accepts missing central directories and hides Unix symlink attributes.
    static List<CentralEntry> entries(Path archive, int maxEntries, long maxEntry, long maxTotal) throws IOException {
        try (RandomAccessFile file = new RandomAccessFile(archive.toFile(), "r")) {
            long length = file.length(), end = -1;
            for (long p = length - 22; p >= Math.max(0, length - 65557); p--) {
                file.seek(p);
                if (u32(file) == 0x06054b50L) {
                    file.seek(p + 20);
                    if (p + 22 + u16(file) == length) { end = p; break; }
                }
            }
            if (end < 0) throw new IOException("Missing ZIP end record");
            file.seek(end + 4);
            if (u16(file) != 0 || u16(file) != 0) throw new IOException("Split ZIP unsupported");
            int count = u16(file);
            if (count != u16(file) || count == 0 || count > maxEntries) throw new IOException("Invalid ZIP count");
            long size = u32(file), start = u32(file);
            if (start + size != end) throw new IOException("Invalid ZIP directory");
            file.seek(start);
            List<CentralEntry> entries = new ArrayList<>(); Set<String> names = new HashSet<>();
            long bytes = 0;
            for (int i = 0; i < count; i++) {
                if (u32(file) != 0x02014b50L) throw new IOException("Invalid ZIP entry");
                u16(file); u16(file);
                int flags = u16(file), method = u16(file);
                if (method == 9) throw new IOException("This ZIP uses Deflate64, which cannot be read. Extract it and zip it again with normal compression.");
                if ((flags & ~0x808) != 0 || (method != 0 && method != 8)) throw new IOException("Unsupported ZIP encoding");
                u32(file);
                CentralEntry entry = new CentralEntry(); entry.crc = u32(file);
                long compressed = u32(file); entry.size = u32(file);
                int nameLength = u16(file), extra = u16(file), comment = u16(file);
                if (u16(file) != 0) throw new IOException("Split ZIP entry");
                u16(file); long attributes = u32(file); entry.offset = u32(file);
                int type = (int)(attributes >>> 16) & 0170000;
                if (type != 0 && type != 0100000 && type != 0040000) throw new IOException("Non-regular ZIP entry");
                if (nameLength == 0 || nameLength > 4096 || compressed > maxTotal + 16 * 1024 * 1024 || entry.size > maxEntry
                        || entry.offset >= start || (i == 0 && entry.offset != 0)
                        || (i > 0 && entry.offset <= entries.get(i - 1).offset)) throw new IOException("Invalid ZIP bounds");
                byte[] name = new byte[nameLength]; file.readFully(name);
                entry.raw = new String(name, StandardCharsets.UTF_8);
                if (!Arrays.equals(name, entry.raw.getBytes(StandardCharsets.UTF_8))) throw new IOException("Invalid UTF-8");
                // Windows PowerShell's Compress-Archive writes backslash separators.
                entry.name = entry.raw.replace('\\', '/'); entry.type = type;
                bytes += entry.size;
                if (bytes > maxTotal) throw new IOException("ZIP too large");
                file.seek(file.getFilePointer() + extra + comment);
                if (file.getFilePointer() > end) throw new IOException("Truncated ZIP directory");
                entries.add(entry);
            }
            if (file.getFilePointer() != end) throw new IOException("Invalid ZIP directory size");
            return entries;
        }
    }
    private static List<CentralEntry> centralDirectory(Path archive) throws IOException {
            List<CentralEntry> entries = entries(archive, MAX_ENTRIES, MAX_BYTES, MAX_BYTES);
            Set<String> names = new HashSet<>();
            // Re-zipping the extracted folder itself adds one wrapper folder; strip it.
            String wrapper = "";
            boolean topManifest = false;
            for (CentralEntry entry : entries) if (entry.name.equals(MANIFEST)) topManifest = true;
            if (!topManifest) for (CentralEntry entry : entries)
                if (entry.name.endsWith("/" + MANIFEST) && entry.name.indexOf('/') == entry.name.length() - MANIFEST.length() - 1)
                    wrapper = entry.name.substring(0, entry.name.length() - MANIFEST.length());
            for (CentralEntry entry : entries) {
                String base = entry.name.substring(entry.name.lastIndexOf('/', entry.name.length() - 2) + 1);
                if (entry.name.startsWith("__MACOSX/") || base.equals(".DS_Store") || base.startsWith("._")
                        || entry.name.equals(wrapper) || !entry.name.startsWith(wrapper)) { entry.skip = true; continue; }
                entry.name = entry.name.substring(wrapper.length());
                validateName(entry.name);
                boolean directory = entry.name.endsWith("/");
                if ((entry.type == 0040000 && !directory) || (entry.type == 0100000 && directory)
                        || (directory && entry.size != 0)) throw new IOException("Invalid ZIP directory entry: " + entry.raw);
                String key = directory ? entry.name.substring(0, entry.name.length() - 1) : entry.name;
                if (!names.add(key.toLowerCase(Locale.ROOT))) throw new IOException("Duplicate ZIP path: " + entry.raw);
                if (entry.name.equals(MANIFEST) && entry.size > 128) throw new IOException("ZIP too large");
            }
            return entries;
    }
    private static int u16(RandomAccessFile f) throws IOException { return f.readUnsignedByte() | (f.readUnsignedByte() << 8); }
    private static long u32(RandomAccessFile f) throws IOException { return u16(f) | ((long)u16(f) << 16); }

    private static void extract(Path archive, Path staged, String title, List<CentralEntry> entries) throws IOException {
        boolean manifestSeen = false, meaningful = false;
        try (ZipInputStream zip = new ZipInputStream(Files.newInputStream(archive))) {
            for (CentralEntry expected : entries) {
                ZipEntry entry = zip.getNextEntry();
                if (entry == null || !entry.getName().equals(expected.raw)) throw new IOException("ZIP headers disagree");
                if (expected.skip) { zip.closeEntry(); continue; }
                boolean isManifest = expected.name.equals(MANIFEST);
                ByteArrayOutputStream metadata = isManifest ? new ByteArrayOutputStream() : null;
                FileOutputStream output = null;
                if (!isManifest) {
                    String relative = expected.name.substring(5);
                    Path target = staged.resolve(relative).normalize();
                    if (!target.startsWith(staged)) throw new IOException("Unsafe ZIP destination");
                    if (expected.name.endsWith("/")) Files.createDirectories(target);
                    else {
                        Files.createDirectories(target.getParent());
                        Files.createFile(target);
                        output = new FileOutputStream(target.toFile());
                    }
                }
                try {
                    long bytes = inflate(zip, expected, metadata != null ? metadata : output);
                    if (output != null) { output.getFD().sync(); if (bytes > 0) meaningful = true; }
                } finally { if (output != null) output.close(); }
                if (isManifest) {
                    // Tolerate Notepad's CRLF if someone opened the manifest.
                    String found = new String(metadata.toByteArray(), StandardCharsets.UTF_8).replace("\r", "");
                    if (!found.equals(new String(manifest(title), StandardCharsets.UTF_8)))
                        throw new IOException("This backup belongs to a different game (or a newer app version). Export from this game first and put your save file into that ZIP.");
                    manifestSeen = true;
                }
                zip.closeEntry();
            }
            if (zip.getNextEntry() != null) throw new IOException("Incomplete save archive");
            if (!manifestSeen) throw new IOException("Not a Zakuro save backup: save-manifest.txt is missing. Start from a ZIP made with Export ZIP.");
            if (!meaningful) throw new IOException("The backup contains no save files.");
        }
    }

    /** Copies the open entry to out (null for a folder), never past its listed size, and checks size and checksum. */
    static long inflate(InputStream zip, CentralEntry expected, OutputStream out) throws IOException {
        byte[] buffer = new byte[32768]; CRC32 crc = new CRC32(); long bytes = 0; int n;
        while ((n = zip.read(buffer)) != -1) {
            bytes += n;
            if (bytes > expected.size) throw new IOException("ZIP size mismatch");
            crc.update(buffer, 0, n);
            if (out != null) out.write(buffer, 0, n);
        }
        if (bytes != expected.size || crc.getValue() != expected.crc) throw new IOException("ZIP checksum mismatch");
        return bytes;
    }

    private static void cleanup(Path path) {
        try { deleteTree(path); } catch (IOException ignored) { /* Retain remnants if cleanup cannot finish. */ }
    }
    static void deleteTree(Path path) throws IOException {
        if (Files.isDirectory(path, NOFOLLOW)) {
            try (DirectoryStream<Path> children = Files.newDirectoryStream(path)) {
                for (Path child : children) deleteTree(child);
            }
        }
        Files.deleteIfExists(path);
    }
}
