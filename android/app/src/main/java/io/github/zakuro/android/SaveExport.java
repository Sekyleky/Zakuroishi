package io.github.zakuro.android;

import java.io.*;
import java.nio.charset.StandardCharsets;
import java.nio.file.*;
import java.security.MessageDigest;
import java.security.NoSuchAlgorithmException;
import java.util.*;
import java.util.zip.ZipEntry;
import java.util.zip.ZipInputStream;

final class SaveExport {
    interface Folder {
        String find(String name) throws IOException;
        String create(String name) throws IOException;
        OutputStream write(String document) throws IOException;
        InputStream read(String document) throws IOException;
        boolean canRename(String document) throws IOException;
        String rename(String document, String name) throws IOException;
        void delete(String document) throws IOException;
    }
    interface Store { String get(String key); void put(String key, String value); }

    static final class FolderGone extends IOException { FolderGone(Throwable cause) { super("The export folder cannot be opened.", cause); } }

    private static final class Stopped extends IOException { }
    private static final class Unfinished extends IOException { }

    static final class Result {
        int exported, unchanged, busy, stopped, failed;
        int unfinished;
        boolean gone;
        String why;
    }

    static String line(Result r) {
        String line = "Saves exported: " + r.exported + ". Unchanged: " + r.unchanged + ".";
        if (r.busy > 0) line += " In use: " + r.busy + ". Exit the game to the library, then export again.";
        if (r.stopped > 0) line += " Stopped before: " + r.stopped + ". Export again for the rest.";
        if (r.unfinished > 0) line += " Left while saving: " + r.unfinished + ". Save again in the game, then export again.";
        if (r.failed > 0) line += " Failed: " + r.failed + ".\n\n" + r.why;
        return line;
    }

    static final String GONE = "gone", FAILED = "failed";
    static void note(Result result, Store store) {
        String problem = result.gone ? GONE : result.failed > 0 ? FAILED : result.busy + result.stopped + result.unfinished > 0 ? null : "";
        if (problem == null || problem.equals(problem(store))) return;
        store.put("problem", problem);
        if (problem.isEmpty()) store.put("told", "");
    }
    static void lookAgain(File filesDir, Store store) {
        for (String id : titles(filesDir)) store.put(id + ".stamp", "");
        store.put("problem", ""); store.put("told", "");
    }
    static String problem(Store store) { String problem = store.get("problem"); return problem == null ? "" : problem; }
    static String untold(Store store) {
        String problem = problem(store);
        if (problem.isEmpty() || problem.equals(store.get("told"))) return "";
        store.put("told", problem);
        return problem;
    }

    private static final Object GATE = new Object();
    private static String reading;
    private static volatile long quietUntil = System.nanoTime();
    private static volatile File wanted;
    private static boolean leaving() {
        if (System.nanoTime() - quietUntil < 0) return true;
        long asked = wanted == null ? 0 : wanted.lastModified();
        return asked != 0 && Math.abs(System.currentTimeMillis() - asked) < 10_000;
    }

    interface Attempt { void run() throws IOException; }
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
                        try (FileOutputStream touch = new FileOutputStream(ask)) { touch.write(1); } catch (IOException full) { }
                    }
                    try { Thread.sleep(25); } catch (InterruptedException stop) { Thread.currentThread().interrupt(); throw e; }
                }
            }
        } finally { if (ask != null) ask.delete(); }
    }
    private static final String WANTED = "save-export.wanted";

    static boolean giveWay(String id) {
        synchronized (GATE) { quietUntil = System.nanoTime() + 10_000_000_000L; return id != null && id.equals(reading); }
    }
    static void resume() { synchronized (GATE) { quietUntil = System.nanoTime(); } }
    static void waitAside(String id) throws IOException {
        try { while (giveWay(id)) Thread.sleep(10); }
        catch (InterruptedException e) { Thread.currentThread().interrupt(); throw new InterruptedIOException(); }
    }

    static List<String> titles(File filesDir) {
        String[] names = new File(filesDir, "savedata").list((dir, name) -> name.matches("[0-9A-F]{16}"));
        List<String> found = names == null ? new ArrayList<>() : new ArrayList<>(Arrays.asList(names));
        Collections.sort(found);
        return found;
    }

    static synchronized Result run(File filesDir, File work, Folder folder, Store store, boolean checkThere) {
        Result result = new Result();
        wanted = new File(work.getParentFile(), WANTED);
        for (String id : titles(filesDir)) {
            try {
                Boolean done = export(filesDir, work, folder, store, id, checkThere);
                if (done != null) { if (done) result.exported++; else result.unchanged++; }
            } catch (FolderGone e) {
                result.gone = true; result.why = e.getMessage();
                return result;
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

    private static Boolean export(File filesDir, File work, Folder folder, Store store, String id, boolean checkThere) throws IOException {
        String stamp = null;
        try { stamp = stamp(filesDir, id); } catch (IOException | RuntimeException changing) { }
        if ("".equals(stamp)) return null;
        boolean same = stamp != null && stamp.equals(store.get(id + ".stamp"));
        if (same && !checkThere) return false;
        if (leaving()) throw new Stopped();
        boolean there = folder.find(id + ".zip") != null;
        if (same && there) return false;
        if (!work.isDirectory() && !work.mkdirs()) throw new IOException("There is no space to prepare the ZIP.");
        File zip = new File(work, id + ".zip");
        try {
            stamp = pack(filesDir, id, zip);
            if (stamp == null) return null;
            String content = content(zip), before = store.get(id + ".content");
            same = there && content.equals(before);
            if (!same) replace(folder, id, zip, before == null);
            store.put(id + ".content", content);
            store.put(id + ".stamp", stamp);
            return !same;
        } finally { zip.delete(); }
    }

    static String stamp(File filesDir, String id) throws IOException {
        Path user = SaveArchive.userDir(filesDir, id);
        if (!Files.isDirectory(user, LinkOption.NOFOLLOW_LINKS)) return "";
        List<String> lines = new ArrayList<>();
        boolean any = false;
        try (java.util.stream.Stream<Path> all = Files.walk(user)) {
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

    private static String pack(File filesDir, String id, File zip) throws IOException {
        SaveArchive.Guard guard;
        synchronized (GATE) {
            if (leaving()) throw new Stopped();
            guard = SaveArchive.lock(filesDir, id);
            reading = id;
        }
        try {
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

    /* The new ZIP must be complete under another name before the old one is touched. */
    static void replace(Folder folder, String id, File zip, boolean first) throws IOException {
        String name = id + ".zip", part = name + ".part", old = name + ".old";
        String there = folder.find(name), aside = folder.find(old), left = folder.find(part);
        if (aside != null) {
            if (there == null) there = folder.rename(aside, name); else folder.delete(aside);
        }
        boolean rename = there == null || folder.canRename(there);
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
            write(folder, there, zip);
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
        try { folder.delete(document); } catch (IOException | RuntimeException e) { }
    }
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

    interface Target {
        OutputStream write() throws IOException;
        InputStream read() throws IOException;
        void delete() throws IOException;
    }
    static void toFile(File filesDir, String id, File cacheDir, Target target) throws IOException {
        File zip = File.createTempFile("export-", ".zip", cacheDir);
        boolean ours = false, written = false;
        try {
            try (InputStream in = target.read()) { ours = in.read() == -1; } catch (IOException | RuntimeException unknown) { }
            waitAside(id);
            try (SaveArchive.Guard ignored = SaveArchive.lock(filesDir, id); OutputStream out = new BufferedOutputStream(new FileOutputStream(zip))) {
                SaveArchive.exportZip(filesDir, id, out);
            }
            written = true;
            try (OutputStream out = target.write()) { copy(zip, out); }
            try (InputStream in = target.read()) { if (!same(zip, in)) throw new IOException("The file does not hold the whole ZIP. There may be no space left."); }
        } catch (IOException | RuntimeException e) {
            boolean gone = false;
            if (ours) try { target.delete(); gone = true; } catch (IOException | RuntimeException stays) { }
            throw new IOException("Export failed. " + (written && !gone ? "The chosen file may hold only a part of the ZIP; do not use it. " : ours ? "" : "The chosen file was not changed. ") + e.getMessage(), e);
        } finally { zip.delete(); }
    }

    private static MessageDigest sha() throws IOException {
        try { return MessageDigest.getInstance("SHA-256"); } catch (NoSuchAlgorithmException e) { throw new IOException(e); }
    }
    private static String hex(MessageDigest sha) { return String.format(Locale.ROOT, "%064x", new java.math.BigInteger(1, sha.digest())); }
}
