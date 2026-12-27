package io.github.zakuro.android;

import java.io.*;
import java.nio.charset.StandardCharsets;
import java.nio.file.*;
import java.security.MessageDigest;
import java.security.NoSuchAlgorithmException;
import java.util.*;
import java.util.zip.ZipEntry;
import java.util.zip.ZipInputStream;

/**
 * Copies of the in-game saves in a folder the user chose: TITLE_ID.zip, the same ZIP "Export ZIP" makes. It only ever reads
 * the saves, under their lock, which it holds just while it packs them into a file of its own; the slow folder comes after.
 * No Android here: SaveAutoExport supplies the folder and the memory.
 */
final class SaveExport {
    /** The chosen folder. A document is named by a string of the folder's own. */
    interface Folder {
        /** Null when there is no such document; FolderGone when the folder itself cannot be read. */
        String find(String name) throws IOException;
        String create(String name) throws IOException;
        OutputStream write(String document) throws IOException;
        InputStream read(String document) throws IOException;
        boolean canRename(String document) throws IOException;
        /** Fails unless the document then has exactly this name. */
        String rename(String document, String name) throws IOException;
        void delete(String document) throws IOException;
    }
    /** What was exported last, by title. Empty again when another folder is chosen. */
    interface Store { String get(String key); void put(String key, String value); }

    static final class FolderGone extends IOException { FolderGone(Throwable cause) { super("The export folder cannot be opened.", cause); } }

    private static final class Stopped extends IOException { }
    private static final class Unfinished extends IOException { }

    static final class Result {
        int exported, unchanged, busy, stopped, failed; // stopped: not looked at, as a game was about to start or the library was left
        int unfinished; // left while the game was saving: the ZIP in the folder is the better one
        boolean gone;
        String why; // the first failure, for the export the user asked for
    }

    /** What "Export all saves now" says. */
    static String line(Result r) {
        String line = "Saves exported: " + r.exported + ". Unchanged: " + r.unchanged + ".";
        if (r.busy > 0) line += " In use: " + r.busy + ". Exit the game to the library, then export again.";
        if (r.stopped > 0) line += " Stopped before: " + r.stopped + ". Export again for the rest.";
        if (r.unfinished > 0) line += " Left while saving: " + r.unfinished + ". Save again in the game, then export again.";
        if (r.failed > 0) line += " Failed: " + r.failed + ".\n\n" + r.why;
        return line;
    }

    // ---- telling the user, once ----

    static final String GONE = "gone", FAILED = "failed";
    /** Remembers what a run ran into. Only a run that left nothing undone clears it. */
    static void note(Result result, Store store) {
        String problem = result.gone ? GONE : result.failed > 0 ? FAILED : result.busy + result.stopped + result.unfinished > 0 ? null : "";
        if (problem == null || problem.equals(problem(store))) return;
        store.put("problem", problem);
        if (problem.isEmpty()) store.put("told", "");
    }
    /** The user chose the same folder once more: it may have been emptied, so the next run looks there for every ZIP. */
    static void lookAgain(File filesDir, Store store) {
        for (String id : titles(filesDir)) store.put(id + ".stamp", ""); // not .content: a ZIP there is still our own
        store.put("problem", ""); store.put("told", "");
    }
    /** GONE, FAILED or "". */
    static String problem(Store store) { String problem = store.get("problem"); return problem == null ? "" : problem; }
    /** The same, but each problem only once until an export goes well again. */
    static String untold(Store store) {
        String problem = problem(store);
        if (problem.isEmpty() || problem.equals(store.get("told"))) return "";
        store.put("told", problem);
        return problem;
    }

    // ---- a game about to start goes first ----

    private static final Object GATE = new Object();
    private static String reading; // the title whose save lock this class holds
    private static volatile long quietUntil = System.nanoTime();
    private static volatile File wanted; // set by run()
    private static boolean leaving() {
        if (System.nanoTime() - quietUntil < 0) return true;
        long asked = wanted == null ? 0 : wanted.lastModified(); // 0: no such file
        return asked != 0 && Math.abs(System.currentTimeMillis() - asked) < 10_000; // an old one is from a game that was killed while it waited
    }

    interface Attempt { void run() throws IOException; }
    /**
     * For a game's own process, around taking the save lock: while the lock is busy, asks the export (by a file in the cache
     * folder, as it runs in another process) to let go, and tries again for two seconds. Anything else fails at once, as does
     * a lock still busy after that, with the lock's own message. A lock that is free costs nothing here.
     */
    static void forGame(File cacheDir, Attempt attempt) throws IOException {
        long until = System.nanoTime() + 2_000_000_000L;
        File ask = null;
        try {
            while (true) {
                try { attempt.run(); return; }
                catch (IOException e) {
                    if (!SaveArchive.IN_USE.equals(e.getMessage()) || System.nanoTime() - until >= 0) throw e;
                    if (ask == null) {
                        ask = new File(cacheDir, WANTED);
                        try (FileOutputStream touch = new FileOutputStream(ask)) { touch.write(1); } catch (IOException full) { /* then it only waits */ }
                    }
                    try { Thread.sleep(25); } catch (InterruptedException stop) { Thread.currentThread().interrupt(); throw e; }
                }
            }
        } finally { if (ask != null) ask.delete(); }
    }
    private static final String WANTED = "save-export.wanted";

    /**
     * Stops reading saves, for the next ten seconds too: a game is about to start or saves are about to be restored. Never waits.
     * True while the lock of this title is still held here, for some milliseconds more; that also means no game holds it.
     */
    static boolean giveWay(String id) {
        synchronized (GATE) { quietUntil = System.nanoTime() + 10_000_000_000L; return id != null && id.equals(reading); }
    }
    /** The user asked for an export: what was about to start has started, or did not. */
    static void resume() { synchronized (GATE) { quietUntil = System.nanoTime(); } }
    /** For background threads that need the title's lock next. */
    static void waitAside(String id) throws IOException {
        try { while (giveWay(id)) Thread.sleep(10); }
        catch (InterruptedException e) { Thread.currentThread().interrupt(); throw new InterruptedIOException(); }
    }

    // ---- all titles ----

    static List<String> titles(File filesDir) {
        String[] names = new File(filesDir, "savedata").list((dir, name) -> name.matches("[0-9A-F]{16}"));
        List<String> found = names == null ? new ArrayList<>() : new ArrayList<>(Arrays.asList(names));
        Collections.sort(found);
        return found;
    }

    /** checkThere also exports an unchanged save whose ZIP is no longer in the folder. One run at a time; off the UI thread. */
    static synchronized Result run(File filesDir, File work, Folder folder, Store store, boolean checkThere) {
        Result result = new Result();
        wanted = new File(work.getParentFile(), WANTED);
        for (String id : titles(filesDir)) {
            try {
                Boolean done = export(filesDir, work, folder, store, id, checkThere);
                if (done != null) { if (done) result.exported++; else result.unchanged++; }
            } catch (FolderGone e) {
                result.gone = true; result.why = e.getMessage();
                return result; // the same for every other title
            } catch (Stopped e) { result.stopped++;
            } catch (Unfinished e) { result.unfinished++;
            } catch (IOException | RuntimeException e) {
                if (SaveArchive.IN_USE.equals(e.getMessage())) { result.busy++; continue; }
                result.failed++;
                if (result.why == null) result.why = e.getMessage() == null ? e.getClass().getSimpleName() : e.getMessage();
            }
        }
        return result;
    }

    /** True: exported. False: the folder already has this save. Null: the title has no save. */
    private static Boolean export(File filesDir, File work, Folder folder, Store store, String id, boolean checkThere) throws IOException {
        String stamp = null;
        try { stamp = stamp(filesDir, id); } catch (IOException | RuntimeException changing) { /* a game may be writing: the lock decides */ }
        if ("".equals(stamp)) return null;
        boolean same = stamp != null && stamp.equals(store.get(id + ".stamp"));
        if (same && !checkThere) return false;
        if (leaving()) throw new Stopped(); // before the folder is asked anything
        boolean there = folder.find(id + ".zip") != null; // before the lock: without the folder there is no reason to take it
        if (same && there) return false;
        if (!work.isDirectory() && !work.mkdirs()) throw new IOException("There is no space to prepare the ZIP.");
        File zip = new File(work, id + ".zip");
        try {
            stamp = pack(filesDir, id, zip);
            if (stamp == null) return null;
            String content = content(zip), before = store.get(id + ".content");
            same = there && content.equals(before); // rewritten with the same bytes: nothing for a sync app to carry
            if (!same) replace(folder, id, zip, before == null);
            store.put(id + ".content", content);
            store.put(id + ".stamp", stamp);
            return !same;
        } finally { zip.delete(); }
    }

    /**
     * Names, sizes and times of the save's files, "" without a nonempty one. Only ever compared for being equal, so a clock
     * set back cannot hide a change.
     */
    static String stamp(File filesDir, String id) throws IOException {
        Path user = SaveArchive.userDir(filesDir, id);
        if (!Files.isDirectory(user, LinkOption.NOFOLLOW_LINKS)) return "";
        List<String> lines = new ArrayList<>();
        boolean any = false;
        try (java.util.stream.Stream<Path> all = Files.walk(user)) { // links are not followed
            for (Path path : (Iterable<Path>) all::iterator) {
                if (Files.isDirectory(path, LinkOption.NOFOLLOW_LINKS)) continue;
                long size = Files.size(path); any |= size > 0;
                lines.add(user.relativize(path) + "\0" + size + "\0" + Files.getLastModifiedTime(path, LinkOption.NOFOLLOW_LINKS));
            }
        } catch (UncheckedIOException e) { throw e.getCause(); }
        if (!any) return "";
        Collections.sort(lines);
        MessageDigest sha = sha();
        for (String line : lines) sha.update((line + "\n").getBytes(StandardCharsets.UTF_8));
        return hex(sha);
    }

    /** The only part that holds the save lock. Returns the stamp of what it packed, null without a save. */
    private static String pack(File filesDir, String id, File zip) throws IOException {
        SaveArchive.Guard guard;
        synchronized (GATE) {
            if (leaving()) throw new Stopped();
            guard = SaveArchive.lock(filesDir, id);
            reading = id;
        }
        try {
            // a restore was cut off: exportZip would finish it by moving folders, which is for the game's next start to do
            Path saves = filesDir.toPath().toRealPath().resolve("savedata").resolve(id);
            if (!Files.exists(saves.resolve("user"), LinkOption.NOFOLLOW_LINKS) && Files.exists(saves.resolve("user.previous"), LinkOption.NOFOLLOW_LINKS))
                throw new IOException(SaveArchive.IN_USE);
            String stamp = stamp(filesDir, id);
            if (stamp.isEmpty()) return null;
            if (QuickResume.unfinishedSave(filesDir, id)) throw new Unfinished();
            try (FileOutputStream file = new FileOutputStream(zip)) {
                OutputStream out = new BufferedOutputStream(new OutputStream() {
                    @Override public void write(int b) throws IOException { write(new byte[]{(byte) b}, 0, 1); }
                    @Override public void write(byte[] bytes, int from, int count) throws IOException {
                        if (leaving()) throw new Stopped();
                        file.write(bytes, from, count);
                    }
                }, 8192);
                SaveArchive.exportZip(filesDir, id, out);
                out.flush();
            }
            return stamp;
        } finally {
            synchronized (GATE) { try { guard.close(); } finally { reading = null; } }
        }
    }

    /** SHA-256 over the save files in the ZIP, whatever their order and times. Reading it all also proves the ZIP is whole. */
    private static String content(File zip) throws IOException {
        SortedMap<String, String> files = new TreeMap<>();
        byte[] buffer = new byte[32768];
        try (ZipInputStream in = new ZipInputStream(new BufferedInputStream(new FileInputStream(zip)))) {
            for (ZipEntry entry; (entry = in.getNextEntry()) != null; ) {
                MessageDigest sha = sha();
                for (int n; (n = in.read(buffer)) != -1; ) sha.update(buffer, 0, n);
                files.put(entry.getName(), hex(sha));
            }
        }
        MessageDigest sha = sha();
        for (Map.Entry<String, String> file : files.entrySet()) sha.update((file.getKey() + "\0" + file.getValue() + "\n").getBytes(StandardCharsets.UTF_8));
        return hex(sha);
    }

    // ---- the folder ----

    /**
     * Puts zip in the folder as TITLE_ID.zip. The new one is complete under another name before the old one is touched.
     * first: nothing was exported here yet, so a ZIP of that name is someone else's (another device, an earlier install) and stays, renamed.
     */
    static void replace(Folder folder, String id, File zip, boolean first) throws IOException {
        String name = id + ".zip", part = name + ".part", old = name + ".old";
        String there = folder.find(name), aside = folder.find(old), left = folder.find(part);
        if (aside != null) { // killed between the renames below, or just after them
            if (there == null) there = folder.rename(aside, name); else folder.delete(aside);
        }
        boolean rename = there == null || folder.canRename(there);
        // left: our own overwrite below was cut off, so the ZIP there is ours after all
        if (!rename && first && left == null)
            throw new IOException("The folder already has a ZIP for a game that did not come from this app. Choose an empty folder.");
        if (left != null) folder.delete(left);

        String made = folder.create(part);
        try { write(folder, made, zip); } catch (IOException | RuntimeException e) { drop(folder, made); throw e; }
        if (there == null) {
            if (folder.canRename(made)) { folder.rename(made, name); return; }
            String direct = folder.create(name);
            try { write(folder, direct, zip); } catch (IOException | RuntimeException e) { drop(folder, direct); drop(folder, made); throw e; }
            drop(folder, made);
        } else if (rename) {
            String away = first ? free(folder, id) : old;
            try { aside = folder.rename(there, away); } catch (IOException | RuntimeException e) { drop(folder, made); throw e; }
            try { folder.rename(made, name); }
            catch (IOException | RuntimeException e) {
                try { folder.rename(aside, name); } catch (IOException | RuntimeException back) { e.addSuppressed(back); }
                drop(folder, made);
                throw e;
            }
            if (!first) drop(folder, aside);
        } else {
            write(folder, there, zip); // if this is cut off, the complete new ZIP is still there as .part
            drop(folder, made);
        }
    }
    private static String free(Folder folder, String id) throws IOException {
        for (int i = 1; ; i++) {
            String name = id + (i == 1 ? ".kept.zip" : ".kept-" + i + ".zip");
            if (folder.find(name) == null) return name;
        }
    }
    private static void drop(Folder folder, String document) {
        try { folder.delete(document); } catch (IOException | RuntimeException e) { /* the next export removes it */ }
    }
    /** Writes and reads back: some folders report a full disk late or not at all. */
    private static void write(Folder folder, String document, File zip) throws IOException {
        try (OutputStream out = folder.write(document)) { copy(zip, out); }
        try (InputStream got = folder.read(document)) { if (!same(zip, got)) throw new IOException("The folder did not keep the whole ZIP. It may be full."); }
    }
    private static void copy(File zip, OutputStream out) throws IOException {
        byte[] buffer = new byte[32768];
        try (InputStream in = new FileInputStream(zip)) { for (int n; (n = in.read(buffer)) != -1; ) out.write(buffer, 0, n); }
    }
    private static boolean same(File zip, InputStream document) throws IOException {
        try (InputStream want = new BufferedInputStream(new FileInputStream(zip)); InputStream got = new BufferedInputStream(document)) {
            int a;
            do { a = want.read(); if (a != got.read()) return false; } while (a != -1);
        }
        return true;
    }

    // ---- "Export ZIP" ----

    /** The file chosen for one ZIP: a new, empty one, or one that was there before. write empties it first. */
    interface Target {
        OutputStream write() throws IOException;
        InputStream read() throws IOException;
        void delete() throws IOException;
    }
    /**
     * One title's ZIP to a chosen file. It is complete in the cache before that file is touched, and the save lock is held only
     * until then. A failure deletes the file only when it was empty, as the picker makes it: any other is the user's own.
     */
    static void toFile(File filesDir, String id, File cacheDir, Target target) throws IOException {
        File zip = File.createTempFile("export-", ".zip", cacheDir);
        boolean ours = false, written = false;
        try {
            try (InputStream in = target.read()) { ours = in.read() == -1; } catch (IOException | RuntimeException unknown) { /* then it stays */ }
            waitAside(id);
            try (SaveArchive.Guard ignored = SaveArchive.lock(filesDir, id); OutputStream out = new BufferedOutputStream(new FileOutputStream(zip))) {
                SaveArchive.exportZip(filesDir, id, out);
            }
            written = true;
            try (OutputStream out = target.write()) { copy(zip, out); }
            try (InputStream in = target.read()) { if (!same(zip, in)) throw new IOException("The file does not hold the whole ZIP. There may be no space left."); }
        } catch (IOException | RuntimeException e) {
            boolean gone = false;
            if (ours) try { target.delete(); gone = true; } catch (IOException | RuntimeException stays) { /* said below */ }
            throw new IOException("Export failed. " + (written && !gone ? "The chosen file may hold only a part of the ZIP; do not use it. " : ours ? "" : "The chosen file was not changed. ") + e.getMessage(), e);
        } finally { zip.delete(); }
    }

    private static MessageDigest sha() throws IOException {
        try { return MessageDigest.getInstance("SHA-256"); } catch (NoSuchAlgorithmException e) { throw new IOException(e); }
    }
    private static String hex(MessageDigest sha) { return String.format(Locale.ROOT, "%064x", new java.math.BigInteger(1, sha.digest())); }
}
