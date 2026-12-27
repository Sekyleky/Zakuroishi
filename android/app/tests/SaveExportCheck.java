package io.github.zakuro.android;

import java.io.*;
import java.nio.charset.StandardCharsets;
import java.nio.file.*;
import java.nio.file.attribute.FileTime;
import java.util.*;

/** The automatic export against a folder that can fail, or take the app down with it, at every single step. */
public final class SaveExportCheck {
    private static final String TITLE = "000400000012ABCD", OTHER = "000400000012ABCE", NAME = TITLE + ".zip";
    private static int checks;
    private static void require(boolean value, String what) { checks++; if (!value) throw new AssertionError(what); }

    /** Documents have IDs of their own, and a taken name gets a number, as in Android's storage provider. */
    private static class Fake implements SaveExport.Folder {
        final Map<String, String> names = new LinkedHashMap<>();
        final Map<String, byte[]> data = new HashMap<>();
        boolean renames = true, gone, dead, dies;
        int next, step, failAt = -1; // failAt: the step that fails; dies: and everything after it, as when the app is killed
        String log = "";
        private void step(String what) throws IOException {
            if (dead) throw new IOException("dead");
            if (gone) throw new SaveExport.FolderGone(null);
            log += what + " ";
            if (step++ == failAt) { dead = dies; throw new IOException("step " + failAt + " " + what); }
        }
        private String free(String name) {
            String result = name;
            for (int i = 1; names.containsValue(result); i++) result = name + " (" + i + ")";
            return result;
        }
        void put(String name, byte[] bytes) { String id = "d" + next++; names.put(id, name); data.put(id, bytes); }
        byte[] get(String name) { for (String id : names.keySet()) if (names.get(id).equals(name)) return data.get(id); return null; }
        public String find(String name) throws IOException { step("find"); for (String id : names.keySet()) if (names.get(id).equals(name)) return id; return null; }
        public String create(String name) throws IOException { step("create"); put(free(name), new byte[0]); return "d" + (next - 1); }
        public OutputStream write(String id) throws IOException {
            step("open"); data.put(id, new byte[0]); // truncated at once
            return new ByteArrayOutputStream() {
                @Override public void write(byte[] b, int from, int count) {
                    super.write(b, from, count); data.put(id, Arrays.copyOf(toByteArray(), size() / 2)); // half of it until it is closed
                }
                @Override public void close() throws IOException { step("close"); data.put(id, toByteArray()); }
            };
        }
        public InputStream read(String id) throws IOException { step("read"); return new ByteArrayInputStream(data.get(id)); }
        public boolean canRename(String id) throws IOException { step("flags"); return renames; }
        public String rename(String id, String name) throws IOException {
            step("rename"); if (!renames) throw new IOException("unsupported");
            String got = free(name); names.put(id, got); if (!got.equals(name)) throw new IOException("other name"); return id;
        }
        public void delete(String id) throws IOException { step("delete"); if (names.remove(id) == null) throw new IOException("missing"); data.remove(id); }
        Fake copy() {
            Fake f = new Fake(); f.names.putAll(names); f.data.putAll(data); f.renames = renames; f.next = next; return f;
        }
    }
    private static final class Memory implements SaveExport.Store {
        final Map<String, String> map = new HashMap<>();
        public String get(String key) { return map.get(key); }
        public void put(String key, String value) { map.put(key, value); }
        Memory copy() { Memory m = new Memory(); m.map.putAll(map); return m; }
    }

    private static File files, work;
    private static Path save(String title) { return files.toPath().resolve("savedata/" + title + "/user/savedata/main"); }
    private static void write(String title, String text) throws IOException {
        Files.createDirectories(save(title).getParent()); Files.write(save(title), text.getBytes(StandardCharsets.UTF_8));
    }
    private static SaveExport.Result run(Fake folder, Memory memory, boolean all) { SaveExport.resume(); return SaveExport.run(files, work, folder, memory, all); }
    private static void result(SaveExport.Result r, int exported, int unchanged, int busy, int failed, String what) {
        require(r.exported == exported && r.unchanged == unchanged && r.busy == busy && r.failed == failed && !r.gone,
                what + ": " + r.exported + "/" + r.unchanged + "/" + r.busy + "/" + r.failed + " " + r.gone + " " + r.why + " stopped " + r.stopped);
    }
    /** The save a ZIP restores to with the app's own import, in an app of its own; null when the import refuses it. */
    private static String restored(byte[] zip) throws IOException {
        if (zip == null) return null;
        Path other = Files.createTempDirectory("save-export-restore-");
        try {
            SaveArchive.restoreZip(other.toFile(), TITLE, new ByteArrayInputStream(zip));
            return new String(Files.readAllBytes(other.resolve("savedata/" + TITLE + "/user/savedata/main")), StandardCharsets.UTF_8);
        } catch (IOException refused) { return null; }
        finally { SaveArchive.deleteTree(other); }
    }
    /** Everything under savedata but the lock file: names, bytes and times. */
    private static Map<String, String> live() throws IOException {
        Map<String, String> all = new TreeMap<>();
        Path root = files.toPath().resolve("savedata");
        try (java.util.stream.Stream<Path> walk = Files.walk(root)) {
            for (Path p : (Iterable<Path>) walk::iterator) {
                if (p.endsWith("save.lock")) continue;
                boolean dir = Files.isDirectory(p);
                all.put(root.relativize(p).toString(), dir ? "dir" : Files.getLastModifiedTime(p) + " " + Base64.getEncoder().encodeToString(Files.readAllBytes(p)));
            }
        }
        return all;
    }

    /** Fails or kills one export at every step in turn; before is null when the folder had no ZIP. */
    private static void everyStep(Fake start, Memory known, String before, String after, boolean kept) throws IOException {
        Map<String, String> saves = live();
        for (boolean dies : new boolean[]{false, true}) for (int at = 0; ; at++) {
            Fake folder = start.copy(); Memory memory = known.copy();
            folder.failAt = at; folder.dies = dies;
            SaveExport.Result r = run(folder, memory, false);
            boolean reached = folder.step > at;
            String where = (dies ? "killed" : "failed") + " at " + at + (start.renames ? "" : " without rename") + ": " + folder.log + folder.names;
            require(live().equals(saves), "live saves changed, " + where);
            String now = restored(folder.get(NAME)), old = restored(folder.get(NAME + ".old")), part = restored(folder.get(NAME + ".part")), aside = restored(folder.get(TITLE + ".kept.zip"));
            if (before != null) {
                require(before.equals(now) || after.equals(now) || before.equals(old) || before.equals(aside) || after.equals(part), "no good ZIP left, " + where);
                // with rename, the old bytes are never touched until the new ZIP has its name
                if (start.renames && !after.equals(now)) require(before.equals(now) || before.equals(old) || before.equals(aside), "old ZIP lost, " + where);
                // and without the app being killed, or two failures, it keeps its name
                if (start.renames && !dies) require(before.equals(now) || after.equals(now), "ZIP not under its name, " + where);
                if (kept) require(before.equals(now) || before.equals(aside), "foreign ZIP lost, " + where);
            }
            if (r.exported == 1) require(after.equals(now), "exported but not there, " + where);
            else require(memory.map.equals(known.map) && r.failed == 1, "failure recorded as done, " + where);
            // the next opportunity finishes the job
            folder.failAt = -1; folder.dead = false;
            SaveExport.Result again = run(folder, memory, false);
            require(again.failed == 0 && after.equals(restored(folder.get(NAME))), "next export, " + where + " -> " + again.why);
            memory.map.put(TITLE + ".stamp", "x"); memory.map.put(TITLE + ".content", "x"); // the save changes once more
            result(run(folder, memory, false), 1, 0, 0, 0, "after " + where);
            require(folder.get(NAME + ".old") == null && folder.get(NAME + ".part") == null, "leftover part, " + where + " -> " + folder.names);
            if (!reached) break;
            require(at < 100, "endless");
        }
    }

    /** Export all to a folder that hangs, and a game started meanwhile: the save is free, and the titles left are "stopped", not "in use". */
    private static void hangingFolder() throws Exception {
        write(TITLE, "five"); write(OTHER, "six");
        java.util.concurrent.CountDownLatch stuck = new java.util.concurrent.CountDownLatch(1), answers = new java.util.concurrent.CountDownLatch(1);
        Fake folder = new Fake() {
            @Override public String create(String name) throws IOException {
                stuck.countDown();
                try { answers.await(); } catch (InterruptedException e) { throw new IOException(e); }
                return super.create(name);
            }
        };
        SaveExport.Result[] r = {null};
        SaveExport.resume();
        Thread all = new Thread(() -> r[0] = SaveExport.run(files, work, folder, new Memory(), true)); all.start();
        stuck.await();
        for (String title : new String[]{TITLE, OTHER}) {
            require(!SaveExport.giveWay(title), "no save is held while the folder hangs");
            try (SaveArchive.Guard game = SaveArchive.lock(files, title)) { checks++; }
        }
        require(all.isAlive(), "the folder still hangs");
        answers.countDown(); all.join();
        result(r[0], 1, 0, 0, 0, "the one under way ends");
        require(r[0].stopped == 1 && SaveExport.line(r[0]).equals("Saves exported: 1. Unchanged: 0. Stopped before: 1. Export again for the rest."), SaveExport.line(r[0]));
        Memory memory = new Memory(); SaveExport.note(r[0], memory);
        require(memory.map.isEmpty(), "stopping is no problem to report");
        SaveArchive.deleteTree(files.toPath().resolve("savedata/" + OTHER));
    }
    /** Every file of a varied save, through the export and the app's own import into a fresh app, byte for byte. */
    private static void everyFileComesBack() throws IOException {
        Path user = files.toPath().resolve("savedata/" + TITLE + "/user");
        byte[] large = new byte[(5 << 20) + 123]; new Random(3).nextBytes(large);
        byte[] every = new byte[256]; for (int i = 0; i < 256; i++) every[i] = (byte) i;
        Map<String, byte[]> source = new TreeMap<>();
        source.put("savedata/main", every);
        source.put("savedata/backup/slot 1/deep.bin", large);
        source.put("savedata/empty", new byte[0]);
        source.put("savedata/zeros", new byte[70000]);
        source.put("extdata/00000000/0000abcd/user/\u30dd\u30b1.dat", "nested".getBytes(StandardCharsets.UTF_8));
        source.put("sdmc/one", new byte[]{-1});
        SaveArchive.deleteTree(user);
        for (Map.Entry<String, byte[]> file : source.entrySet()) {
            Path path = user.resolve(file.getKey()); Files.createDirectories(path.getParent()); Files.write(path, file.getValue());
        }
        Files.createDirectories(user.resolve("savedata/empty folder"));
        Fake folder = new Fake();
        result(run(folder, new Memory(), false), 1, 0, 0, 0, "varied save");
        Path other = Files.createTempDirectory("save-export-restore-");
        try {
            SaveArchive.restoreZip(other.toFile(), TITLE, new ByteArrayInputStream(folder.get(NAME)));
            Path back = other.resolve("savedata/" + TITLE + "/user");
            Set<String> found = new TreeSet<>();
            try (java.util.stream.Stream<Path> walk = Files.walk(back)) {
                for (Path path : (Iterable<Path>) walk::iterator) if (Files.isRegularFile(path)) found.add(back.relativize(path).toString().replace(File.separatorChar, '/'));
            }
            require(found.equals(source.keySet()), "the same files, no more: " + found);
            for (Map.Entry<String, byte[]> file : source.entrySet()) {
                require(Arrays.equals(file.getValue(), Files.readAllBytes(back.resolve(file.getKey()))), "restored " + file.getKey());
                require(Arrays.equals(file.getValue(), Files.readAllBytes(user.resolve(file.getKey()))), "source untouched " + file.getKey());
            }
            require(Files.isDirectory(back.resolve("savedata/empty folder")), "the empty folder too");
        } finally { SaveArchive.deleteTree(other); }
        SaveArchive.deleteTree(user);
    }
    /** A save cut in two by leaving never replaces the ZIP; the next write in the game, or a later clean exit, lets it through. */
    private static void leftWhileSaving() throws IOException {
        write(TITLE, "whole"); Fake folder = new Fake(); Memory memory = new Memory();
        result(run(folder, memory, false), 1, 0, 0, 0, "whole save");
        Path spots = files.toPath().resolve("imports/01234567-89ab-cdef-0123-456789abcdef/data/states/" + TITLE), marker = files.toPath().resolve("savedata/" + TITLE + "/left.saving");
        Files.createDirectories(spots);
        long now = System.currentTimeMillis() + 60_000; // after the folders made here
        for (String name : new String[]{"resume.state", "resume.used", "left.saving"}) {
            write(TITLE, "half " + name); Files.setLastModifiedTime(save(TITLE), FileTime.fromMillis(now));
            Path mark = name.equals("left.saving") ? marker : spots.resolve(name);
            if (mark == marker) QuickResume.leftSaving(files, TITLE); else Files.write(mark, spot(true));
            Files.setLastModifiedTime(mark, FileTime.fromMillis(now + 1000));
            SaveExport.Result r = run(folder, memory, true);
            result(r, 0, 0, 0, 0, "half a save, " + name);
            require(r.unfinished == 1 && "whole".equals(restored(folder.get(NAME))) && folder.names.size() == 1, "the good ZIP stays, " + name + ": " + folder.names);
            require(SaveExport.line(r).endsWith("Left while saving: 1. Save again in the game, then export again."), SaveExport.line(r));
            // left once more, not saving: that spot is the newer one
            Path clean = spots.resolve(name.equals("resume.state") ? "resume.used" : "resume.state");
            Files.write(clean, spot(false)); Files.setLastModifiedTime(clean, FileTime.fromMillis(now + 2000));
            require(!QuickResume.unfinishedSave(files, TITLE), "left again after " + name);
            Files.delete(clean);
            require(QuickResume.unfinishedSave(files, TITLE), "still half, " + name);
            write(TITLE, "whole"); Files.setLastModifiedTime(save(TITLE), FileTime.fromMillis(now + 3000));
            require(run(folder, memory, true).unfinished == 0, "finished, " + name);
            Files.delete(mark);
        }
        SaveArchive.deleteTree(files.toPath().resolve("imports"));
    }
    private static byte[] spot(boolean saving) {
        byte[] json = ("{\"mid_save\":" + saving + "}").getBytes(StandardCharsets.UTF_8);
        return java.nio.ByteBuffer.allocate(12 + json.length).order(java.nio.ByteOrder.LITTLE_ENDIAN).put("ZKRESUM1".getBytes(StandardCharsets.UTF_8)).putInt(json.length).put(json).array();
    }

    /** Export ZIP to a file the user chose: null = just made by the picker. */
    private static final class Chosen implements SaveExport.Target {
        byte[] data; boolean deleted; int room = Integer.MAX_VALUE; boolean opened;
        Chosen(byte[] data) { this.data = data; }
        public OutputStream write() {
            opened = true; data = new byte[0];
            return new ByteArrayOutputStream() { @Override public void close() { data = Arrays.copyOf(toByteArray(), Math.min(size(), room)); } };
        }
        public InputStream read() { return new ByteArrayInputStream(data); }
        public void delete() { deleted = true; }
    }
    private static String refused(Chosen chosen) {
        try { SaveExport.toFile(files, TITLE, work.getParentFile(), chosen); } catch (IOException e) { return e.getMessage(); }
        throw new AssertionError("exported");
    }
    private static void chosenFile() throws IOException {
        write(TITLE, "manual"); byte[] longer = new byte[100_000];
        for (byte[] before : new byte[][]{new byte[0], longer}) {
            Chosen chosen = new Chosen(before); SaveExport.toFile(files, TITLE, work.getParentFile(), chosen);
            require("manual".equals(restored(chosen.data)) && !chosen.deleted, "exported over " + before.length);
            Chosen full = new Chosen(before); full.room = 10; String why = refused(full);
            require(full.deleted == (before.length == 0) && why.contains("only a part") == (before.length > 0), "cut off over " + before.length + ": " + why);
        }
        byte[] noise = new byte[100_000]; new Random(4).nextBytes(noise); Files.write(save(TITLE), noise);
        int[] single = new int[1]; // the data goes on in blocks; only the ZIP's own headers come byte by byte
        SaveArchive.exportZip(files, TITLE, new OutputStream() {
            @Override public void write(int b) { single[0]++; }
            @Override public void write(byte[] b, int from, int count) { }
        });
        require(single[0] < 2000, single[0] + " single bytes");
        write(TITLE, ""); // nothing to export
        Chosen backup = new Chosen(longer), fresh = new Chosen(new byte[0]);
        String why = refused(backup);
        require(!backup.deleted && !backup.opened && backup.data == longer && why.startsWith("Export failed. The chosen file was not changed. "), "an older backup survives: " + why);
        refused(fresh); require(fresh.deleted, "the picker's empty file goes");
        require(work.getParentFile().list((dir, name) -> name.startsWith("export-")).length == 0, "nothing left in the cache");
        try (SaveArchive.Guard free = SaveArchive.lock(files, TITLE)) { checks++; }
    }

    /** The same folder chosen again after it was emptied, or not. */
    private static void sameFolderAgain() throws IOException {
        write(TITLE, "seven"); Fake folder = new Fake(); Memory memory = new Memory();
        result(run(folder, memory, false), 1, 0, 0, 0, "before");
        SaveExport.lookAgain(files, memory);
        result(run(folder, memory, false), 0, 1, 0, 0, "chosen again, ZIP still there");
        folder.names.clear();
        result(run(folder, memory, false), 0, 1, 0, 0, "emptied, not chosen again");
        SaveExport.lookAgain(files, memory);
        result(run(folder, memory, false), 1, 0, 0, 0, "emptied and chosen again");
        write(TITLE, "eight"); SaveExport.lookAgain(files, memory);
        result(run(folder, memory, false), 1, 0, 0, 0, "changed and chosen again");
        require(folder.names.size() == 1 && "eight".equals(restored(folder.get(NAME))), "our own ZIP is replaced, not kept aside: " + folder.names);
    }

    /** The game's process: takes the lock again and again while the other process exports. */
    private static void game(File filesDir, File cacheDir) throws Exception {
        int busy = 0; long longest = 0;
        for (int i = 0; i < 25; i++) {
            int[] tries = {0}; SaveArchive.Guard[] guard = {null};
            long start = System.nanoTime();
            SaveExport.forGame(cacheDir, () -> { tries[0]++; guard[0] = SaveArchive.lock(filesDir, TITLE); });
            longest = Math.max(longest, (System.nanoTime() - start) / 1_000_000);
            if (tries[0] > 1) busy++;
            guard[0].close();
            Thread.sleep(40);
        }
        System.out.println(busy + " " + longest);
    }
    private static void gameStartsWhilePacking() throws Exception {
        byte[] noise = new byte[48 << 20]; new Random(2).nextBytes(noise); Files.write(save(TITLE), noise);
        File cache = work.getParentFile();
        SaveExport.resume();
        Process game = new ProcessBuilder(Paths.get(System.getProperty("java.home"), "bin", "java").toString(), "-cp", System.getProperty("java.class.path"),
                SaveExportCheck.class.getName(), files.getPath(), cache.getPath()).redirectError(ProcessBuilder.Redirect.INHERIT).start();
        while (game.isAlive()) { SaveExport.run(files, work, new Fake(), new Memory(), false); Thread.sleep(1); }
        String line = new BufferedReader(new InputStreamReader(game.getInputStream())).readLine();
        require(game.exitValue() == 0 && line != null, "every start in another process got the lock");
        int busy = Integer.parseInt(line.split(" ")[0]), longest = Integer.parseInt(line.split(" ")[1]);
        require(busy > 0 && longest < 1500, "busy " + busy + " times, longest wait " + longest + " ms");
        System.out.println("game started during an export " + busy + " of 25 times, longest wait " + longest + " ms");

        // never let go: the usual message, after the bound and not before
        File wanted = new File(cache, "save-export.wanted");
        try (SaveArchive.Guard other = SaveArchive.lock(files, TITLE)) {
            long start = System.nanoTime(); String message = null; SaveArchive.Guard[] guard = {null};
            try { SaveExport.forGame(cache, () -> guard[0] = SaveArchive.lock(files, TITLE)); } catch (IOException e) { message = e.getMessage(); }
            long ms = (System.nanoTime() - start) / 1_000_000;
            require(SaveArchive.IN_USE.equals(message) && guard[0] == null && ms >= 1900 && ms < 3000, "bound: " + message + " after " + ms + " ms");
        }
        require(!wanted.exists(), "the request is taken back");
        // free, or failing for another reason: one attempt, no file
        int[] tries = {0};
        SaveExport.forGame(cache, () -> { tries[0]++; require(!wanted.exists(), "no request when free"); });
        String other = null;
        try { SaveExport.forGame(cache, () -> { tries[0]++; throw new IOException("Unsafe file"); }); } catch (IOException e) { other = e.getMessage(); }
        require(tries[0] == 2 && "Unsafe file".equals(other) && !wanted.exists(), "other failures are immediate");
        // a request left by a killed game stops exports for ten seconds, not for good
        Files.write(wanted.toPath(), new byte[]{1});
        result(run(new Fake(), new Memory(), false), 0, 0, 0, 0, "a game asked");
        wanted.setLastModified(System.currentTimeMillis() - 11_000);
        result(run(new Fake(), new Memory(), false), 1, 0, 0, 0, "an old request");
        wanted.delete();
    }

    public static void main(String[] args) throws Exception {
        if (args.length == 2) { game(new File(args[0]), new File(args[1])); return; }
        Path root = Files.createTempDirectory("save-export-check-");
        try {
            files = root.resolve("files").toFile(); work = root.resolve("cache/save-export").toFile();
            Files.createDirectories(files.toPath());
            Fake folder = new Fake(); Memory memory = new Memory();
            result(run(folder, memory, true), 0, 0, 0, 0, "no saves at all");
            write(TITLE, "one"); write(OTHER, ""); // OTHER: a folder without a real save
            Map<String, String> saves = live();
            result(run(folder, memory, false), 1, 0, 0, 0, "first export");
            require("one".equals(restored(folder.get(NAME))) && folder.names.size() == 1, "one importable ZIP: " + folder.names);
            require(live().equals(saves), "live saves untouched");
            require(work.list().length == 0, "nothing left in the cache");

            // the same entries as Export ZIP
            ByteArrayOutputStream manual = new ByteArrayOutputStream(); SaveArchive.exportZip(files, TITLE, manual);
            require(entries(manual.toByteArray()).equals(entries(folder.get(NAME))), "same ZIP as Export ZIP");

            // changed or not
            int steps = folder.step;
            result(run(folder, memory, false), 0, 1, 0, 0, "unchanged");
            require(folder.step == steps, "an unchanged save does not even open the folder");
            FileTime time = Files.getLastModifiedTime(save(TITLE));
            Files.setLastModifiedTime(save(TITLE), FileTime.fromMillis(time.toMillis() + 5000));
            byte[] before = folder.get(NAME);
            result(run(folder, memory, false), 0, 1, 0, 0, "touched, same bytes");
            require(folder.get(NAME) == before, "same bytes are not written again");
            write(TITLE, "two"); Files.setLastModifiedTime(save(TITLE), FileTime.fromMillis(time.toMillis() - 86400000L * 365)); // the clock was set back a year
            result(run(folder, memory, false), 1, 0, 0, 0, "changed under an older clock");
            require("two".equals(restored(folder.get(NAME))), "the older-dated change is there");
            folder.names.clear();
            result(run(folder, memory, false), 0, 1, 0, 0, "ZIP removed by hand, automatic");
            result(run(folder, memory, true), 1, 0, 0, 0, "ZIP removed by hand, export all");
            result(run(folder, memory, true), 0, 1, 0, 0, "export all, unchanged");

            // the game holds its save
            write(TITLE, "three");
            try (SaveArchive.Guard game = SaveArchive.lock(files, TITLE)) {
                result(run(folder, memory, false), 0, 0, 1, 0, "save in use");
                require("two".equals(restored(folder.get(NAME))) && folder.names.size() == 1, "nothing written while in use");
            }
            // a game about to start
            require(!SaveExport.giveWay(TITLE), "nothing is being read");
            result(SaveExport.run(files, work, folder, memory, false), 0, 0, 0, 0, "gave way");
            try (SaveArchive.Guard game = SaveArchive.lock(files, TITLE)) { checks++; }
            result(run(folder, memory, false), 1, 0, 0, 0, "retried after the game");
            require("three".equals(restored(folder.get(NAME))), "the retry has the new save");
            // the lock is free again while the folder is being written
            write(TITLE, "four");
            boolean[] free = {false};
            Fake slow = new Fake();
            SaveExport.Folder probe = new SaveExport.Folder() {
                public String find(String n) throws IOException { return slow.find(n); }
                public String create(String n) throws IOException { return slow.create(n); }
                public OutputStream write(String d) throws IOException { try (SaveArchive.Guard game = SaveArchive.lock(files, TITLE)) { free[0] = true; } return slow.write(d); }
                public InputStream read(String d) throws IOException { return slow.read(d); }
                public boolean canRename(String d) throws IOException { return slow.canRename(d); }
                public String rename(String d, String n) throws IOException { return slow.rename(d, n); }
                public void delete(String d) throws IOException { slow.delete(d); }
            };
            SaveExport.resume(); SaveExport.run(files, work, probe, new Memory(), false);
            require(free[0], "the save lock is not held while the folder is written");
            stopsWhilePacking();
            gameStartsWhilePacking();
            hangingFolder();
            everyFileComesBack();
            sameFolderAgain();
            leftWhileSaving();
            chosenFile();
            write(TITLE, "four");

            // a restore that was cut off is left for the game's next start
            Path user = files.toPath().resolve("savedata/" + TITLE + "/user"), previous = user.resolveSibling("user.previous");
            Files.move(user, previous); saves = live();
            result(run(folder, memory, true), 0, 0, 0, 0, "unfinished restore");
            require(live().equals(saves), "export finishes no restore");
            Files.move(previous, user);

            // the folder is gone: one answer for all titles, and nothing recorded
            write(OTHER, "other"); folder.gone = true;
            SaveExport.Result lost = run(folder, memory, false);
            require(lost.gone && lost.failed == 0 && lost.exported == 0, "folder gone");
            SaveExport.note(lost, memory);
            require(SaveExport.untold(memory).equals("gone"), "told");
            SaveExport.note(run(folder, memory, false), memory);
            require(SaveExport.untold(memory).isEmpty() && SaveExport.problem(memory).equals("gone"), "told once, still shown in the menu");
            folder.gone = false;
            SaveExport.Result back = run(folder, memory, false);
            result(back, 2, 0, 0, 0, "folder back");
            SaveExport.note(back, memory);
            require(SaveExport.problem(memory).isEmpty(), "cleared");
            SaveExport.note(lost, memory);
            require(SaveExport.untold(memory).equals("gone"), "a new loss is told again");
            SaveExport.note(back, memory);
            SaveArchive.deleteTree(files.toPath().resolve("savedata/" + OTHER));

            // every step, with and without rename: a new folder, our own older ZIP, someone else's ZIP
            for (boolean renames : new boolean[]{true, false}) {
                write(TITLE, "older"); Fake start = new Fake(); start.renames = renames; Memory known = new Memory();
                everyStep(start, known, null, "older", false);
                result(run(start, known, false), 1, 0, 0, 0, "older");
                write(TITLE, "newer save");
                everyStep(start, known, "older", "newer save", false);
                if (renames) everyStep(start, new Memory(), "older", "newer save", true);
            }
            // someone else's ZIP: kept under another name, or refused where nothing can be renamed
            Fake shared = new Fake(); shared.put(NAME, "theirs".getBytes(StandardCharsets.UTF_8)); shared.put(TITLE + ".kept.zip", "older theirs".getBytes(StandardCharsets.UTF_8));
            result(run(shared, new Memory(), false), 1, 0, 0, 0, "someone else's ZIP");
            require(new String(shared.get(TITLE + ".kept-2.zip"), StandardCharsets.UTF_8).equals("theirs") && new String(shared.get(TITLE + ".kept.zip"), StandardCharsets.UTF_8).equals("older theirs"), "kept: " + shared.names);
            Fake fixed = new Fake(); fixed.renames = false; fixed.put(NAME, "theirs".getBytes(StandardCharsets.UTF_8));
            result(run(fixed, new Memory(), false), 0, 0, 0, 1, "someone else's ZIP without rename");
            require(new String(fixed.get(NAME), StandardCharsets.UTF_8).equals("theirs") && fixed.names.size() == 1, "refused, untouched");

            // a folder that loses bytes without an error, as a full one may
            Fake full = new Fake() ; Memory m = new Memory(); run(full, m, false); write(TITLE, "does not fit");
            byte[] good = full.get(NAME);
            SaveExport.Folder lossy = new SaveExport.Folder() {
                public String find(String n) throws IOException { return full.find(n); }
                public String create(String n) throws IOException { return full.create(n); }
                public OutputStream write(String d) { return new ByteArrayOutputStream() { @Override public void close() { full.data.put(d, Arrays.copyOf(toByteArray(), 10)); } }; }
                public InputStream read(String d) throws IOException { return full.read(d); }
                public boolean canRename(String d) throws IOException { return full.canRename(d); }
                public String rename(String d, String n) throws IOException { return full.rename(d, n); }
                public void delete(String d) throws IOException { full.delete(d); }
            };
            SaveExport.resume();
            result(SaveExport.run(files, work, lossy, m, false), 0, 0, 0, 1, "silently cut off");
            require(full.get(NAME) == good && full.names.size() == 1, "the old ZIP survives a full folder: " + full.names);
        } finally { SaveArchive.deleteTree(root); }
        System.out.println("SaveExport checks passed: " + checks);
    }

    /** A game starts while a large save is being packed: the lock is let go at once and the next run exports it. */
    private static void stopsWhilePacking() throws Exception {
        byte[] noise = new byte[48 << 20]; new Random(1).nextBytes(noise); Files.write(save(TITLE), noise);
        Fake folder = new Fake(); Memory memory = new Memory();
        SaveExport.Result[] r = {null};
        SaveExport.resume();
        Thread export = new Thread(() -> r[0] = SaveExport.run(files, work, folder, memory, false)); export.start();
        File zip = new File(work, NAME);
        while (export.isAlive() && zip.length() == 0) Thread.sleep(1);
        boolean holding = SaveExport.giveWay(TITLE);
        long asked = System.nanoTime();
        SaveExport.waitAside(TITLE);
        long waited = (System.nanoTime() - asked) / 1_000_000;
        try (SaveArchive.Guard game = SaveArchive.lock(files, TITLE)) { checks++; }
        export.join();
        require(holding, "the test caught the export while it was packing");
        require(waited < 500, "lock let go after " + waited + " ms");
        result(r[0], 0, 0, 0, 0, "stopped while packing");
        require(r[0].stopped == 1, "counted as stopped");
        require(folder.names.isEmpty() && !zip.exists(), "nothing half-made is left");
    }

    private static Map<String, String> entries(byte[] zip) throws IOException {
        Map<String, String> found = new LinkedHashMap<>();
        try (java.util.zip.ZipInputStream in = new java.util.zip.ZipInputStream(new ByteArrayInputStream(zip))) {
            for (java.util.zip.ZipEntry e; (e = in.getNextEntry()) != null; ) {
                ByteArrayOutputStream content = new ByteArrayOutputStream(); int c; while ((c = in.read()) >= 0) content.write(c);
                found.put(e.getName(), e.getMethod() + ":" + content);
            }
        }
        return found;
    }
}
