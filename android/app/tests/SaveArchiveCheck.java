package io.github.zakuro.android;

import java.io.*;
import java.nio.charset.StandardCharsets;
import java.nio.file.*;
import java.util.*;
import java.util.zip.*;

public final class SaveArchiveCheck {
    private static final String TITLE = "000400000012ABCD";
    private static int checks;
    private interface Action { void run() throws Exception; }
    private static void require(boolean value) { checks++; if (!value) throw new AssertionError("Check " + checks); }
    private static void fails(Action action) throws Exception {
        try { action.run(); } catch (IOException expected) { checks++; return; }
        throw new AssertionError("Expected IOException");
    }
    private static byte[] text(String s) { return s.getBytes(StandardCharsets.UTF_8); }
    private static byte[] archive(String title, String... names) throws IOException {
        ByteArrayOutputStream bytes = new ByteArrayOutputStream();
        try (ZipOutputStream zip = new ZipOutputStream(bytes)) {
            zip.putNextEntry(new ZipEntry("save-manifest.txt"));
            zip.write(text("zakuro-save-archive=1\ntitle=" + title + "\n")); zip.closeEntry();
            for (String name : names) {
                ZipEntry entry = new ZipEntry(name);
                byte[] data = name.endsWith("/") ? new byte[0] : text("new save");
                CRC32 crc = new CRC32(); crc.update(data);
                entry.setMethod(ZipEntry.STORED); entry.setSize(data.length); entry.setCrc(crc.getValue());
                zip.putNextEntry(entry); zip.write(data); zip.closeEntry();
            }
        }
        return bytes.toByteArray();
    }
    // Name/data pairs as real tools write them; null data = manifest.
    private static byte[] raw(String... pairs) throws IOException {
        ByteArrayOutputStream bytes = new ByteArrayOutputStream();
        try (ZipOutputStream zip = new ZipOutputStream(bytes)) {
            for (int i = 0; i < pairs.length; i += 2) {
                zip.putNextEntry(new ZipEntry(pairs[i]));
                zip.write(text(pairs[i + 1] == null ? "zakuro-save-archive=1\ntitle=" + TITLE + "\n" : pairs[i + 1]));
                zip.closeEntry();
            }
        }
        return bytes.toByteArray();
    }
    private static String read(Path path) throws IOException { return new String(Files.readAllBytes(path), StandardCharsets.UTF_8); }
    private static void restore(File root, byte[] bytes) throws IOException {
        SaveArchive.restoreZip(root, TITLE, new ByteArrayInputStream(bytes));
    }
    private static void replace(byte[] bytes, String before, String after) {
        byte[] a = text(before), b = text(after);
        require(a.length == b.length);
        for (int i = 0; i <= bytes.length - a.length; i++) {
            boolean match = true;
            for (int j = 0; j < a.length; j++) if (bytes[i + j] != a[j]) match = false;
            if (match) { System.arraycopy(b, 0, bytes, i, b.length); i += b.length - 1; }
        }
    }
    private static Map<String, String> snapshot(Path path) throws IOException {
        Map<String, String> result = new TreeMap<>();
        if (!Files.exists(path)) return result;
        try (java.util.stream.Stream<Path> walk = Files.walk(path)) {
            for (Path p : (Iterable<Path>)walk::iterator)
                result.put(path.relativize(p).toString(), Files.isDirectory(p) ? "dir" : Base64.getEncoder().encodeToString(Files.readAllBytes(p)));
        }
        return result;
    }
    private static void delete(Path path) throws IOException {
        if (Files.isDirectory(path, LinkOption.NOFOLLOW_LINKS)) {
            try (DirectoryStream<Path> children = Files.newDirectoryStream(path)) {
                for (Path child : children) delete(child);
            }
        }
        Files.deleteIfExists(path);
    }
    /** Where symlinks cannot be made (Windows without the right), a link is a file holding its target. */
    static final SaveArchive.Links FAKE = new SaveArchive.Links() {
        public boolean is(Path path) {
            try { return Files.isRegularFile(path, LinkOption.NOFOLLOW_LINKS) && new String(Files.readAllBytes(path), StandardCharsets.UTF_8).startsWith("link:"); }
            catch (IOException e) { throw new UncheckedIOException(e); }
        }
        public Path target(Path link) throws IOException { return Paths.get(new String(Files.readAllBytes(link), StandardCharsets.UTF_8).substring(5)); }
        public Path real(Path path) throws IOException {
            if (is(path)) return real(target(path));
            // "alias" in a path stands for Android's /data/user/0, another name for the same folder
            String name = path.toString(), alias = File.separator + "alias";
            if (name.contains(alias)) return Paths.get(name.replace(alias, File.separator + "real")).toRealPath();
            return path.toRealPath();
        }
        public void create(Path link, Path target) throws IOException { Files.write(link, ("link:" + target).getBytes(StandardCharsets.UTF_8), StandardOpenOption.CREATE_NEW); }
    };

    private static String textOf(Path file) throws IOException { return new String(Files.readAllBytes(file), StandardCharsets.UTF_8); }
    private static Path write(Path file, String value) throws IOException {
        Files.createDirectories(file.getParent()); return Files.write(file, text(value));
    }
    private static Path install(Path files, String title, String name) throws IOException {
        Files.createDirectories(files.resolve("imports"));
        write(files.resolve("imports/" + title + ".active"), name);
        return Files.createDirectories(files.resolve("imports/" + name + "/data"));
    }
    private static Set<String> zipped(Path files, String title) throws IOException {
        ByteArrayOutputStream bytes = new ByteArrayOutputStream(); SaveArchive.exportZip(files.toFile(), title, bytes);
        Set<String> found = new TreeSet<>();
        try (ZipInputStream zip = new ZipInputStream(new ByteArrayInputStream(bytes.toByteArray()))) {
            for (ZipEntry e; (e = zip.getNextEntry()) != null; ) if (e.getName().startsWith("user/") && !e.isDirectory()) {
                ByteArrayOutputStream content = new ByteArrayOutputStream(); int c; while ((c = zip.read()) >= 0) content.write(c);
                found.add(e.getName() + "=" + content);
            }
        }
        return found;
    }
    private static byte[] zip(Path files, String title) throws IOException {
        ByteArrayOutputStream bytes = new ByteArrayOutputStream(); SaveArchive.exportZip(files.toFile(), title, bytes); return bytes.toByteArray();
    }

    /** Which folder a game's saves are in, and that every route reaches that one. */
    private static void shared(Path temp) throws Exception {
        try { Files.createSymbolicLink(temp.resolve("probe"), temp); }
        catch (IOException | UnsupportedOperationException e) {
            SaveArchive.links = FAKE; System.out.println("(symlinks unavailable here; saves sharing checked with stand-in links)");
        }
        boolean fake = SaveArchive.links == FAKE;
        SaveArchive.Links links = SaveArchive.links;
        Path files = Files.createDirectories(temp.resolve("real"));
        // the app's filesDir goes through a symlink, and import links are written with that name
        Path named = temp.resolve("alias");
        if (!fake) Files.createSymbolicLink(named, files);
        File alias = fake ? files.toFile() : named.toFile();
        Path low = Files.createDirectories(files.resolve("lowpower/" + TITLE)), link = low.resolve("user");
        Path saves = files.resolve("savedata/" + TITLE + "/user");

        // every way of adding a game through the app (folder, single ROM, with or without a build; shortcuts and
        // frontend links only name an installed one) installs data/user as a link to savedata/
        Path data = install(files, TITLE, "11111111-1111-1111-1111-111111111111");
        write(saves.resolve("savedata/slot"), "normal");
        links.create(data.resolve("user"), named.resolve("savedata/" + TITLE + "/user"));
        SaveArchive.shareSaves(alias, TITLE, data.toFile(), low.toFile());
        require(links.real(links.target(link)).equals(saves.toRealPath()));
        SaveArchive.shareSaves(files.toFile(), TITLE, data.toFile(), low.toFile()); // again, by the other name
        require(links.real(links.target(link)).equals(saves.toRealPath()));
        require(SaveArchive.olderCopy(alias, TITLE) == null);
        require(zipped(files, TITLE).equals(Collections.singleton("user/savedata/slot=normal")));
        // the link dangles (a restore that stopped half way): recover() brings the folder back
        Files.move(saves, saves.resolveSibling("user.previous"));
        SaveArchive.recover(alias, TITLE);
        SaveArchive.shareSaves(alias, TITLE, data.toFile(), low.toFile());
        require(textOf(saves.resolve("savedata/slot")).equals("normal"));

        // no data/user at all (a ROM placed by hand) with a save an earlier build of this mode left in savedata/:
        // it is linked, as an import is, not hidden behind a new empty folder
        Path bare = install(files, TITLE, "33333333-3333-3333-3333-333333333333");
        SaveArchive.shareSaves(alias, TITLE, bare.toFile(), low.toFile());
        require(links.is(bare.resolve("user")) && links.real(bare.resolve("user")).equals(saves.toRealPath()));
        require(links.real(links.target(link)).equals(saves.toRealPath()));
        Files.delete(bare.resolve("user")); Files.delete(bare); // not even data/
        SaveArchive.linkSaves(alias, TITLE, bare.toFile()); // the normal mode's start does the same
        require(links.real(bare.resolve("user")).equals(saves.toRealPath()));

        // an older or hand-made import: data/user is a real folder and the normal mode saves there. savedata/ holds what
        // an earlier build of low-performance mode wrote: that stays as it is and stays reachable
        Path old = install(files, TITLE, "22222222-2222-2222-2222-222222222222");
        Path real = old.resolve("user");
        write(real.resolve("savedata/slot"), "real folder");
        write(saves.resolve("savedata/slot"), "old low save");
        SaveArchive.shareSaves(alias, TITLE, old.toFile(), low.toFile());
        require(links.target(link).equals(real.toRealPath()));
        require(textOf(saves.resolve("savedata/slot")).equals("old low save"));
        require(zipped(files, TITLE).equals(Collections.singleton("user/savedata/slot=real folder")));
        require(SaveArchive.saveFile(alias, TITLE, "savedata/slot").equals(real.toRealPath().resolve("savedata/slot")));
        require(textOf(SaveArchive.olderFile(alias, TITLE, "savedata/slot")).equals("old low save"));
        SaveArchive.backup(alias, TITLE);
        require(textOf(SaveArchive.backups(alias, TITLE).get(0).resolve("savedata/slot")).equals("real folder"));
        byte[] archive = zip(files, TITLE);
        fails(() -> SaveArchive.restoreZip(alias, TITLE, new ByteArrayInputStream(archive)));
        require(textOf(real.resolve("savedata/slot")).equals("real folder") && textOf(saves.resolve("savedata/slot")).equals("old low save"));
        // only the console's shared data in savedata/ is not an older save
        Files.delete(saves.resolve("savedata/slot")); write(saves.resolve("extdata/shared/x/coin"), "1");
        require(SaveArchive.olderCopy(alias, TITLE) == null);

        // back to the linked import: follows it again, and restore works there
        write(files.resolve("imports/" + TITLE + ".active"), "11111111-1111-1111-1111-111111111111");
        SaveArchive.shareSaves(alias, TITLE, data.toFile(), low.toFile());
        require(links.real(links.target(link)).equals(saves.toRealPath()));
        SaveArchive.restoreZip(alias, TITLE, new ByteArrayInputStream(archive));
        require(textOf(saves.resolve("savedata/slot")).equals("real folder"));

        // refused: another game's saves, a link loop, data outside imports/, something else where our link goes
        String other = "0004000000000002";
        Path theirs = Files.createDirectories(files.resolve("savedata/" + other + "/user"));
        write(theirs.resolve("savedata/slot"), "theirs");
        Path wrong = install(files, TITLE, "44444444-4444-4444-4444-444444444444");
        links.create(wrong.resolve("user"), named.resolve("savedata/" + other + "/user"));
        fails(() -> SaveArchive.shareSaves(alias, TITLE, wrong.toFile(), low.toFile()));
        fails(() -> zip(files, TITLE));
        fails(() -> SaveArchive.restoreZip(alias, TITLE, new ByteArrayInputStream(archive)));
        fails(() -> SaveArchive.saveFile(alias, TITLE, "savedata/slot"));
        require(textOf(theirs.resolve("savedata/slot")).equals("theirs"));
        if (!fake) {
            Path loop = install(files, TITLE, "55555555-5555-5555-5555-555555555555");
            Files.createSymbolicLink(loop.resolve("user"), loop.resolve("again"));
            Files.createSymbolicLink(loop.resolve("again"), loop.resolve("user"));
            fails(() -> SaveArchive.shareSaves(alias, TITLE, loop.toFile(), low.toFile()));
            fails(() -> zip(files, TITLE));
        }
        Path outside = Files.createDirectories(files.resolve("notimports/data"));
        fails(() -> SaveArchive.shareSaves(alias, TITLE, outside.toFile(), low.toFile()));
        write(files.resolve("imports/" + TITLE + ".active"), "11111111-1111-1111-1111-111111111111");
        Files.delete(link); write(link.resolve("keep"), "x");
        fails(() -> SaveArchive.shareSaves(alias, TITLE, data.toFile(), low.toFile()));
        require(Files.exists(link.resolve("keep")));
        Files.delete(link.resolve("keep")); Files.delete(link);

        // the process dies between two steps: the next start puts it right and no save changes
        for (String name : new String[]{"11111111-1111-1111-1111-111111111111", "66666666-6666-6666-6666-666666666666"}) {
            Path at = install(files, TITLE, name);
            Path stale = files.resolve("imports/nowhere");
            if (!links.is(link)) links.create(link, stale);
            // 1: data/user just linked (or the old low link just removed), ours not yet made
            require(child(files, "die", at.toString(), low.toString(), fake ? "fake" : "real") == 9);
            SaveArchive.shareSaves(alias, TITLE, at.toFile(), low.toFile());
            require(links.real(links.target(link)).equals(saves.toRealPath()));
            require(textOf(saves.resolve("savedata/slot")).equals("real folder"));
            Files.delete(link);
        }

        // two processes: the one holding the lock keeps others out, and a killed holder frees it
        Process holder = start(files, "hold", TITLE);
        require(new BufferedReader(new InputStreamReader(holder.getInputStream())).readLine().equals("held"));
        fails(() -> SaveArchive.lock(files.toFile(), TITLE));
        holder.destroyForcibly().waitFor();
        SaveArchive.lock(files.toFile(), TITLE).close();
        // a process that plays a second game holds that game's lock too
        SaveArchive.hold(files.toFile(), TITLE); SaveArchive.hold(files.toFile(), TITLE);
        SaveArchive.hold(files.toFile(), other);
        require(child(files, "locked", other) == 0 && child(files, "locked", TITLE) == 0);
    }

    private static Process start(Path files, String... more) throws IOException {
        // on a device this check runs under app_process, with its dex in CLASSPATH
        List<String> command = new ArrayList<>(System.getProperty("java.vm.name").equals("Dalvik")
                ? Arrays.asList("/system/bin/app_process", "/system/bin")
                : Arrays.asList(Paths.get(System.getProperty("java.home"), "bin", "java").toString(), "-cp", System.getProperty("java.class.path")));
        command.add(SaveArchiveCheck.class.getName()); command.add(files.toString()); command.addAll(Arrays.asList(more));
        ProcessBuilder builder = new ProcessBuilder(command).redirectError(ProcessBuilder.Redirect.INHERIT);
        if (System.getProperty("java.vm.name").equals("Dalvik")) builder.environment().put("CLASSPATH", System.getProperty("java.class.path"));
        return builder.start();
    }
    private static int child(Path files, String... more) throws Exception {
        Process process = start(files, more);
        InputStream out = process.getInputStream(); while (out.read() >= 0) { }
        return process.waitFor();
    }
    /** The other process of the two-process and kill checks. */
    private static void child(String[] args) throws Exception {
        File files = new File(args[0]);
        switch (args[1]) {
            case "hold": SaveArchive.lock(files, args[2]); System.out.println("held"); System.out.flush(); Thread.sleep(60_000); break;
            case "locked": fails(() -> SaveArchive.lock(files, args[2])); break;
            default: // die: the process ends as it is about to make the low-performance link
                SaveArchive.Links real = args[4].equals("fake") ? FAKE : SaveArchive.links;
                Path low = Paths.get(args[3]);
                SaveArchive.links = new SaveArchive.Links() {
                    public boolean is(Path path) { return real.is(path); }
                    public Path target(Path link) throws IOException { return real.target(link); }
                    public Path real(Path path) throws IOException { return real.real(path); }
                    public void create(Path link, Path target) throws IOException {
                        if (link.getParent().toRealPath().equals(low.toRealPath())) Runtime.getRuntime().halt(9);
                        real.create(link, target);
                    }
                };
                SaveArchive.shareSaves(files, TITLE, new File(args[2]), low.toFile());
        }
    }
    /** A minimal CIA whose title ID starts with the given half: 0004000E update, 0004008C DLC, 00040001 Download Play. */
    private static byte[] cia(int high) {
        java.nio.ByteBuffer out = java.nio.ByteBuffer.allocate(0x2400);
        out.order(java.nio.ByteOrder.LITTLE_ENDIAN).putInt(0, 0x2020).putInt(8, 0x40).putInt(12, 0x40);
        out.order(java.nio.ByteOrder.BIG_ENDIAN).putInt(0x20C0, 0x00010004).putLong(0x20C0 + 0x140 + 0x4C, ((long) high << 32) | 0x12ABCD);
        return out.array();
    }
    private static String savesOf(Path user) throws IOException { return snapshot(user).toString(); }
    /** Low-performance mode on a game with an update or DLC: a lasting copy of the save, then a question. */
    private static void lowMode(Path temp) throws Exception {
        Path addons = Files.createDirectories(temp.resolve("addons"));
        require(!SaveArchive.addonsUsed(temp.resolve("none").toFile()));
        // an emptied folder: the add-ons were removed, possibly before there was a marker
        require(SaveArchive.addonsUsed(addons.toFile()));
        Files.write(addons.resolve("child.cia"), cia(0x00040001));
        require(!SaveArchive.addonsUsed(addons.toFile()));
        Files.write(addons.resolve("update.CIA"), cia(0x0004000E));
        require(SaveArchive.addonsUsed(addons.toFile()));
        Files.write(addons.resolve("update.CIA"), cia(0x0004008C));
        require(SaveArchive.addonsUsed(addons.toFile()));
        Files.write(addons.resolve("update.CIA"), text("unreadable"));
        require(SaveArchive.addonsUsed(addons.toFile()));

        Path files = Files.createDirectories(temp.resolve("gate"));
        File root = files.toFile();
        Path parent = files.resolve("savedata/" + TITLE), user = parent.resolve("user");
        // no add-ons: no question and nothing written
        write(user.resolve("savedata/slot"), "one");
        require(SaveArchive.lowModeCheck(root, TITLE, false) == null && SaveArchive.lowCopies(root, TITLE).isEmpty());
        try (java.util.stream.Stream<Path> children = Files.list(parent)) { require(children.count() == 1); }
        // no save yet: no copy, no question, and what low mode then writes asks nothing either
        delete(user);
        require(SaveArchive.lowModeCheck(root, TITLE, true) == null && SaveArchive.lowCopies(root, TITLE).isEmpty());
        write(user.resolve("savedata/slot"), "made by low mode");
        require(SaveArchive.lowModeCheck(root, TITLE, true) == null && SaveArchive.lowCopies(root, TITLE).isEmpty());
        // the normal mode saved since: a copy, then the question, until it is answered
        SaveArchive.normalModeStarts(root, TITLE, true);
        write(user.resolve("savedata/slot"), "updated game");
        // the launch itself only looks: no copy on the calling thread
        require(SaveArchive.lowMayAsk(root, TITLE, true) && SaveArchive.lowCopies(root, TITLE).isEmpty());
        String live = savesOf(user), asked = SaveArchive.lowModeCheck(root, TITLE, true);
        require(asked != null && savesOf(user).equals(live) && SaveArchive.lowCopies(root, TITLE).size() == 1);
        Path first = SaveArchive.lowCopies(root, TITLE).get(0);
        byte[] copy = Files.readAllBytes(first);
        require(asked.equals(SaveArchive.lowModeCheck(root, TITLE, true)) && SaveArchive.lowCopies(root, TITLE).size() == 1);
        require(SaveArchive.confirmLowMode(root, TITLE, asked) && SaveArchive.lowModeCheck(root, TITLE, true) == null && !SaveArchive.lowMayAsk(root, TITLE, true));
        // a copy cut off by a kill is cleared away by the next one
        write(parent.resolve("before-low-123.part"), "cut off");
        // what low mode writes neither asks again nor replaces the copy
        write(user.resolve("savedata/slot"), "written by low mode");
        require(SaveArchive.lowModeCheck(root, TITLE, true) == null && SaveArchive.lowCopies(root, TITLE).size() == 1);
        // the normal mode ran and saved nothing: no question
        SaveArchive.normalModeStarts(root, TITLE, true);
        require(SaveArchive.lowModeCheck(root, TITLE, true) == null && SaveArchive.lowCopies(root, TITLE).size() == 1);
        // it saved: the question again and a second copy, the first untouched; the add-ons removed since change nothing
        SaveArchive.normalModeStarts(root, TITLE, false);
        SaveArchive.normalModeStarts(root, TITLE, false);
        write(user.resolve("savedata/slot"), "updated game, later");
        String again = SaveArchive.lowModeCheck(root, TITLE, false);
        require(again != null && !again.equals(asked) && SaveArchive.lowCopies(root, TITLE).size() == 2);
        require(Arrays.equals(Files.readAllBytes(first), copy) && !Files.exists(parent.resolve("before-low-123.part")));
        // a save that changed while the question was open is not confirmed
        write(user.resolve("savedata/slot"), "changed meanwhile");
        require(!SaveArchive.confirmLowMode(root, TITLE, again) && SaveArchive.lowModeCheck(root, TITLE, false) != null);
        // the ordinary backups' rotation leaves the copies
        int kept = SaveArchive.lowCopies(root, TITLE).size();
        for (int i = 0; i < 5; i++) { write(user.resolve("savedata/slot"), "edit " + i); SaveArchive.backup(root, TITLE); }
        require(SaveArchive.backups(root, TITLE).size() == 3 && SaveArchive.lowCopies(root, TITLE).size() == kept);
        // and each copy restores through the ordinary restore, after which the question comes again
        require(SaveArchive.confirmLowMode(root, TITLE, SaveArchive.lowModeCheck(root, TITLE, false)));
        restore(root, copy);
        require(read(user.resolve("savedata/slot")).equals("updated game"));
        write(user.resolve("savedata/slot"), "after restore");
        require(SaveArchive.lowModeCheck(root, TITLE, false) != null);
        require(SaveArchive.lowCopy(root, TITLE, first.getFileName().toString()).equals(first.toRealPath()));
        fails(() -> SaveArchive.lowCopy(root, TITLE, "../save.lock"));

        // no room, or any other failure: no copy, no start, the save untouched
        write(user.resolve("savedata/slot"), "no room");
        String before = savesOf(user);
        int copies = SaveArchive.lowCopies(root, TITLE).size();
        SaveArchive.copyOutput = out -> new FilterOutputStream(out) {
            @Override public void write(byte[] b, int off, int len) throws IOException { throw new IOException("No space left on device"); }
        };
        try { fails(() -> SaveArchive.lowModeCheck(root, TITLE, true)); fails(() -> SaveArchive.lowModeCheck(root, TITLE, true)); }
        finally { SaveArchive.copyOutput = out -> out; }
        require(savesOf(user).equals(before) && SaveArchive.lowCopies(root, TITLE).size() == copies);
        try (java.util.stream.Stream<Path> children = Files.list(parent)) { require(children.noneMatch(p -> p.toString().endsWith(".part"))); }
        try {
            Files.createSymbolicLink(user.resolve("link"), temp);
            fails(() -> SaveArchive.lowModeCheck(root, TITLE, true));
            Files.delete(user.resolve("link"));
        } catch (IOException | UnsupportedOperationException noSymlinks) { }

        // an older or hand-placed import saves inside its own files: copied from there, and restore still refuses it
        Path placed = Files.createDirectories(temp.resolve("placed"));
        Path own = install(placed, TITLE, "22222222-2222-2222-2222-222222222222").resolve("user");
        write(own.resolve("savedata/slot"), "hand-placed");
        String hand = savesOf(own);
        require(SaveArchive.lowModeCheck(placed.toFile(), TITLE, true) != null && savesOf(own).equals(hand));
        byte[] handCopy = Files.readAllBytes(SaveArchive.lowCopies(placed.toFile(), TITLE).get(0));
        fails(() -> restore(placed.toFile(), handCopy));
        require(savesOf(own).equals(hand));
    }
    private static final String MODS = String.join("", Collections.nCopies(64, "a"));
    private static Path spot(Path root, int game, String place, long time) throws IOException {
        Path file = root.resolve(String.format("imports/%08d-0000-0000-0000-000000000000/data/states/%016X/%s", game, game, place));
        Files.createDirectories(file.getParent()); Files.write(file, text("state"));
        require(file.toFile().setLastModified(time)); return file;
    }
    private static byte[] header(String magic, int length, String rest) throws IOException {
        ByteArrayOutputStream bytes = new ByteArrayOutputStream();
        new DataOutputStream(bytes).writeInt(Integer.reverseBytes(length));
        return (magic + new String(bytes.toByteArray(), StandardCharsets.ISO_8859_1) + rest).getBytes(StandardCharsets.ISO_8859_1);
    }
    private static String read(Path root, byte[] bytes) throws IOException {
        Files.write(root.resolve("header"), bytes); return QuickResume.header(root.resolve("header").toFile());
    }
    /** Quick Resume: which kept spots go, and that nothing else does. */
    private static void quickResume(Path root) throws Exception {
        File files = root.toFile();
        // the header the native side writes: magic, length, JSON, then the state
        String json = "{\"app\":\"29\",\"code\":[0,0],\"saves\":\"\",\"identity\":\"\",\"mid_save\":false}";
        byte[] whole = header("ZKRESUM1", json.length(), json + "ZAKUROST");
        require(json.equals(read(root, whole)) && !QuickResume.midSave(json) && !QuickResume.midSave(null) && QuickResume.midSave(json.replace("false", "true")));
        for (int cut = 0; cut < 12 + json.length(); cut++) require(read(root, Arrays.copyOf(whole, cut)) == null);
        require(read(root, header("ZAKUROST", json.length(), json)) == null && read(root, header("ZKRESUM1", 0, json)) == null && read(root, header("ZKRESUM1", -1, json)) == null);
        String most = String.join("", Collections.nCopies(4096, " "));
        require(most.equals(read(root, header("ZKRESUM1", 4096, most))) && read(root, header("ZKRESUM1", 4097, most + " ")) == null);
        Files.delete(root.resolve("header")); require(QuickResume.header(root.resolve("header").toFile()) == null);
        // never used: nothing to drop, nothing made but the build note
        require(!QuickResume.forBuild(files, "1")); QuickResume.prune(files, 3); QuickResume.drop(files, TITLE);
        require(snapshot(root).keySet().stream().noneMatch(name -> name.contains("imports") || name.contains("savedata")));
        // four games, the newest with two mod selections: it counts once, and the game left longest ago goes with all of its spots
        Path[] spots = new Path[5];
        for (int game = 1; game <= 4; game++) spots[game] = spot(root, game, "resume.state", 1_000_000_000_000L + game * 1_000_000L);
        Path modded = spot(root, 4, MODS + "/resume.state", 1_000_000_000_000L), oldModded = spot(root, 1, MODS + "/resume.state", 1_000_000_000_000L);
        Path slot = spot(root, 1, "1.state", 1_000_000_000_000L), quick = spot(root, 1, MODS + "/0.state", 1_000_000_000_000L);
        Path save = root.resolve("savedata/0000000000000001/user/slot"); Files.createDirectories(save.getParent()); Files.write(save, text("save"));
        QuickResume.prune(files, 4);
        require(Files.exists(spots[1]) && Files.exists(oldModded));
        QuickResume.starting("0000000000000001"); QuickResume.prune(files, 3); // asked about or starting: stays, and no other goes for it
        require(Files.exists(spots[1]) && Files.exists(oldModded) && Files.exists(spots[2]));
        QuickResume.starting(null); QuickResume.prune(files, 3);
        require(!Files.exists(spots[1]) && !Files.exists(oldModded) && Files.exists(spots[2]) && Files.exists(spots[3]) && Files.exists(spots[4]) && Files.exists(modded));
        // a consumed spot does not count as one: the leftovers of a game without a spot go before any spot
        Path used = spot(root, 5, "resume.used", 3_000_000_000_000L), usedModded = spot(root, 2, MODS + "/resume.used", 1_000_000_000_000L);
        QuickResume.prune(files, 3);
        require(!Files.exists(used) && Files.exists(spots[2]) && Files.exists(spots[3]) && Files.exists(spots[4]) && Files.exists(usedModded));
        // a running game writes its own files: its lock keeps every removal but the lock holder's away
        try (SaveArchive.Guard playing = SaveArchive.lock(files, "0000000000000002")) {
            QuickResume.prune(files, 0);
            require(!QuickResume.removeAll(files) && !QuickResume.remove(files, "0000000000000002") && Files.exists(spots[2]) && Files.exists(usedModded) && !Files.exists(spots[3]));
            boolean[] imported = new boolean[1]; // an import that must drop the spot first stops, with the reason
            try { QuickResume.removeOrStop(files, "0000000000000002"); imported[0] = true; } catch (IOException e) { require(SaveArchive.IN_USE.equals(e.getMessage())); }
            require(!imported[0] && Files.exists(spots[2]));
        }
        // turned off for a game: its spot goes, unless the game is just starting
        Path off = spot(root, 7, "resume.state", 1_000_000_000_000L);
        QuickResume.starting("0000000000000007"); QuickResume.dropOff(files, id -> !id.endsWith("7")); require(Files.exists(off));
        QuickResume.starting(null); QuickResume.dropOff(files, id -> !id.endsWith("7")); require(!Files.exists(off) && Files.exists(spots[2]));
        Path free = spot(root, 6, "resume.state", 1_000_000_000_000L); QuickResume.removeOrStop(files, "0000000000000006"); require(!Files.exists(free));
        spots[3] = spot(root, 3, "resume.state", 1_000_000_000_000L); spots[4] = spot(root, 4, "resume.state", 1_000_000_000_000L); modded = spot(root, 4, MODS + "/resume.bad", 1_000_000_000_000L);
        // the same build keeps them; another one, or none noted, drops all
        require(!QuickResume.forBuild(files, "1") && Files.exists(spots[2]));
        require(QuickResume.forBuild(files, "2") && !Files.exists(spots[2]) && !Files.exists(spots[3]) && !Files.exists(spots[4]) && !Files.exists(modded) && !Files.exists(usedModded));
        require(Files.exists(slot) && Files.exists(quick) && read(save).equals("save"));
        // a restore and an edit of the saves drop that game's spots only; a refused restore changes nothing
        int title = 0xABCD; String id = String.format("%016X", title);
        Path other = spot(root, 2, "resume.state", 1_000_000_000_000L);
        for (int way = 0; way < 2; way++) {
            Path kept = spot(root, title, "resume.state", 4_000_000_000_000L), keptModded = spot(root, title, MODS + "/resume.state", 4_000_000_000_000L);
            if (way == 0) {
                fails(() -> SaveArchive.restoreZip(files, id, new ByteArrayInputStream(archive(TITLE, "user/new.bin"))));
                require(Files.exists(kept) && Files.exists(keptModded));
                SaveArchive.restoreZip(files, id, new ByteArrayInputStream(archive(id, "user/new.bin")));
            } else SaveArchive.backup(files, id);
            require(!Files.exists(kept) && !Files.exists(keptModded) && Files.exists(other));
        }
    }
    public static void main(String[] args) throws Exception {
        if (args.length > 1) { child(args); return; }
        if (args.length == 1) {
            fails(() -> { try (SaveArchive.Guard ignored = SaveArchive.lock(new File(args[0]), TITLE)) { } });
            return;
        }
        Path temp = Files.createTempDirectory("save-archive-check-").toRealPath();
        try { shared(Files.createDirectory(temp.resolve("shared"))); run(Files.createDirectory(temp.resolve("archive"))); lowMode(Files.createDirectory(temp.resolve("low"))); quickResume(Files.createDirectory(temp.resolve("spots"))); copies(Files.createDirectory(temp.resolve("auto"))); } finally { delete(temp); }
        System.out.println("SaveArchive: " + checks + " checks passed");
    }
    private static String zipped(Path zip) throws IOException {
        try (java.util.zip.ZipFile file = new java.util.zip.ZipFile(zip.toFile())) {
            return new BufferedReader(new InputStreamReader(file.getInputStream(file.getEntry("user/main")), StandardCharsets.UTF_8)).readLine();
        }
    }
    private static List<Path> ofKind(File files, String prefix) throws IOException {
        List<Path> found = new ArrayList<>();
        for (Path copy : SaveArchive.autoCopies(files, TITLE)) if (copy.getFileName().toString().startsWith(prefix)) found.add(copy);
        return found;
    }
    /** The copies made at game start and before a restore. */
    private static void copies(Path root) throws Exception {
        File files = root.toFile();
        Path user = root.resolve("savedata/" + TITLE + "/user"), main = user.resolve("main");
        try (SaveArchive.Guard guard = SaveArchive.lock(files, TITLE)) {
            SaveArchive.copyAtStart(files, TITLE); // no save yet
            require(SaveArchive.autoCopies(files, TITLE).isEmpty());
            Files.createDirectories(user);
            Files.write(main, text("mine"));

            // two restores in a row: what the player had before the first one is still there, and restores
            restore(files, archive(TITLE, "user/main"));
            restore(files, raw("save-manifest.txt", null, "user/main", "third"));
            List<Path> kept = ofKind(files, SaveArchive.RESTORE_PREFIX);
            require(kept.size() == 2 && zipped(kept.get(1)).equals("mine") && zipped(kept.get(0)).equals("new save"));
            restore(files, Files.readAllBytes(kept.get(1)));
            require(read(main).equals("mine"));

            // at start: one per changed save, the newest 3
            SaveArchive.copyAtStart(files, TITLE);
            SaveArchive.copyAtStart(files, TITLE);
            require(ofKind(files, SaveArchive.START_PREFIX).size() == 1);
            for (int i = 0; i < 4; i++) { Files.write(main, text("play " + i)); SaveArchive.copyAtStart(files, TITLE); }
            List<Path> starts = ofKind(files, SaveArchive.START_PREFIX);
            require(starts.size() == 3 && zipped(starts.get(0)).equals("play 3") && zipped(starts.get(2)).equals("play 1"));
            require(ofKind(files, SaveArchive.RESTORE_PREFIX).size() == 3); // launches never rotate these
            require(SaveArchive.autoCopy(files, TITLE, starts.get(0).getFileName().toString()).equals(starts.get(0)));
            fails(() -> SaveArchive.autoCopy(files, TITLE, "../user/main"));

            // a copy that cannot be written: the launch goes on, nothing is lost; a restore changes nothing
            Files.write(main, text("unsaved elsewhere"));
            Map<String, String> before = snapshot(user);
            List<Path> all = SaveArchive.autoCopies(files, TITLE);
            SaveArchive.copyOutput = out -> new FilterOutputStream(out) {
                @Override public void write(int b) throws IOException { throw new IOException("disk full"); }
            };
            try {
                SaveArchive.copyAtStart(files, TITLE);
                fails(() -> restore(files, archive(TITLE, "user/main")));
            } finally { SaveArchive.copyOutput = out -> out; }
            require(snapshot(user).equals(before) && SaveArchive.autoCopies(files, TITLE).equals(all));
            try (DirectoryStream<Path> parts = Files.newDirectoryStream(user.getParent(), "*.part")) { require(!parts.iterator().hasNext()); }

            // too big to copy while the player waits
            long max = SaveArchive.maxStartBytes;
            SaveArchive.maxStartBytes = 1;
            try { SaveArchive.copyAtStart(files, TITLE); } finally { SaveArchive.maxStartBytes = max; }
            long free = SaveArchive.minFreeBytes;
            SaveArchive.minFreeBytes = Long.MAX_VALUE; // storage nearly full: left to the game
            try { SaveArchive.copyAtStart(files, TITLE); } finally { SaveArchive.minFreeBytes = free; }
            require(SaveArchive.autoCopies(files, TITLE).equals(all));

            // user.previous left by an older version is copied before a restore lets go of it
            for (Path copy : ofKind(files, SaveArchive.RESTORE_PREFIX)) Files.delete(copy);
            Path previous = user.resolveSibling("user.previous");
            delete(previous); Files.createDirectory(previous);
            Files.write(previous.resolve("main"), text("older"));
            restore(files, archive(TITLE, "user/main"));
            kept = ofKind(files, SaveArchive.RESTORE_PREFIX);
            require(kept.size() == 2 && zipped(kept.get(1)).equals("older"));
        }
    }
    private static void run(Path root) throws Exception {
        File files = root.toFile();
        fails(() -> SaveArchive.lock(files, "../../invalid"));
        fails(() -> SaveArchive.lock(files, TITLE.toLowerCase(Locale.ROOT)));
        Path parent = root.resolve("savedata/" + TITLE), user = parent.resolve("user"), previous = parent.resolve("user.previous");
        try (SaveArchive.Guard guard = SaveArchive.lock(files, TITLE)) {
            fails(() -> SaveArchive.lock(files, TITLE));
            Process process = start(root);
            process.getInputStream().close();
            require(process.waitFor() == 0);
            fails(() -> SaveArchive.exportZip(files, TITLE, new ByteArrayOutputStream()));
            Files.createDirectories(user.resolve("empty/nested"));
            Files.write(user.resolve("zero"), new byte[0]);
            fails(() -> SaveArchive.exportZip(files, TITLE, new ByteArrayOutputStream()));
            Files.write(user.resolve("slot.bin"), text("original save"));
            Map<String, String> original = snapshot(user);
            ByteArrayOutputStream output = new ByteArrayOutputStream();
            SaveArchive.exportZip(files, TITLE, output);
            byte[] exported = output.toByteArray();
            restore(files, archive(TITLE, "user/new.bin"));
            require(snapshot(previous).equals(original));
            require(Files.readAllBytes(user.resolve("new.bin")).length > 0);
            restore(files, exported);
            require(snapshot(user).equals(original));
            require(Files.exists(previous.resolve("new.bin")));
            // Real re-zips: wrapper folder, Windows backslashes, macOS metadata.
            restore(files, raw("x/", "", "x/save-manifest.txt", null, "x/user/savedata/main", "wrapped"));
            require(read(user.resolve("savedata/main")).equals("wrapped"));
            restore(files, raw("user\\savedata\\", "", "save-manifest.txt", null, "user\\savedata\\main", "backslash"));
            require(read(user.resolve("savedata/main")).equals("backslash"));
            restore(files, raw("save-manifest.txt", null, "user/main", "mac", "__MACOSX/._user", "x", "user/.DS_Store", "x"));
            require(read(user.resolve("main")).equals("mac") && !Files.exists(user.resolve(".DS_Store")));
            restore(files, raw("save-manifest.txt", "zakuro-save-archive=1\r\ntitle=" + TITLE + "\r\n", "user/main", "crlf"));
            require(read(user.resolve("main")).equals("crlf"));
            restore(files, exported);
            restore(files, exported);
            require(snapshot(user).equals(original) && snapshot(previous).equals(original));

            List<byte[]> invalid = new ArrayList<>();
            invalid.add(archive("000400000012ABCE", "user/new.bin"));
            invalid.add(archive(TITLE, "user/../escape"));
            invalid.add(archive(TITLE, "/user/absolute"));
            invalid.add(archive(TITLE, "user\\..\\escape"));
            invalid.add(raw("w/save-manifest.txt", null, "other/user/new.bin", "outside wrapper"));
            invalid.add(archive(TITLE, "user/C:drive"));
            invalid.add(archive(TITLE, "user/empty/"));
            invalid.add(archive(TITLE, "user/a", "user/a/child"));
            invalid.add(archive(TITLE, "user/A", "user/a"));
            invalid.add(archive(TITLE, "user/" + String.join("/", Collections.nCopies(33, "d")) + "/file"));
            byte[] duplicate = archive(TITLE, "user/one", "user/two"); replace(duplicate, "user/two", "user/one"); invalid.add(duplicate);
            byte[] corrupt = archive(TITLE, "user/new.bin"); replace(corrupt, "new save", "bad save"); invalid.add(corrupt);
            byte[] symlink = archive(TITLE, "user/link");
            for (int i = 0; i < symlink.length - 46; i++) {
                if (symlink[i] == 0x50 && symlink[i+1] == 0x4b && symlink[i+2] == 1 && symlink[i+3] == 2) {
                    symlink[i+40] = (byte)0xff; symlink[i+41] = (byte)0xa1; // Unix mode 0120777, high half of external attributes.
                }
            }
            invalid.add(symlink);
            for (int length : new int[]{0, 10, exported.length / 2, exported.length - 1, exported.length - 22})
                invalid.add(Arrays.copyOf(exported, length));
            Map<String, String> before = snapshot(user), backup = snapshot(previous);
            for (int i = 0; i < invalid.size(); i++) {
                byte[] bad = invalid.get(i);
                try { fails(() -> restore(files, bad)); }
                catch (AssertionError e) { throw new AssertionError("Invalid archive " + i + " was accepted", e); }
                require(snapshot(user).equals(before)); require(snapshot(previous).equals(backup));
            }
            fails(() -> SaveArchive.restoreZip(files, TITLE, new InputStream() {
                public int read() throws IOException { throw new IOException("Injected read failure"); }
            }));
            require(snapshot(user).equals(before)); require(snapshot(previous).equals(backup));

            // Crash after old -> previous: recovery restores the original, leaving staged data alone.
            delete(previous); Files.move(user, previous);
            Path abandoned = Files.createDirectories(parent.resolve("save-stage-abandoned/user"));
            Files.write(abandoned.resolve("candidate"), text("uncommitted"));
            fails(() -> restore(files, corrupt));
            require(!Files.exists(user)); require(snapshot(previous).equals(before));
            SaveArchive.recover(files, TITLE);
            require(snapshot(user).equals(before)); require(Files.exists(abandoned.resolve("candidate")));
            SaveArchive.recover(files, TITLE); require(snapshot(user).equals(before));
            restore(files, exported);
            SaveArchive.recover(files, TITLE);
            require(snapshot(user).equals(before)); require(snapshot(previous).equals(before));

            // A blocked backup path must fail without touching the live save.
            delete(previous); Files.write(previous, text("do not remove"));
            fails(() -> restore(files, exported)); require(snapshot(user).equals(before));
            require(Arrays.equals(Files.readAllBytes(previous), text("do not remove"))); Files.delete(previous);
            testEditorAccess(files, root, user, previous);
            testLinks(files, root, user, exported);
            try (DirectoryStream<Path> children = Files.newDirectoryStream(parent, "user.retired-*")) {
                require(!children.iterator().hasNext());
            }
        }
        try (SaveArchive.Guard again = SaveArchive.lock(files, TITLE)) { require(true); }
    }
    // The file picker's saves: paths stay inside user/, and an edit is preceded by a backup.
    private static void testEditorAccess(File files, Path root, Path user, Path previous) throws Exception {
        require(SaveArchive.saveFile(files, TITLE, "").equals(user));
        require(SaveArchive.saveFile(files, TITLE, "empty/nested").equals(user.resolve("empty/nested")));
        for (String escape : new String[] {"..", "../user.previous", "empty/../../x", "/abs", "a//b", "a\\b", "a:b"})
            fails(() -> SaveArchive.saveFile(files, TITLE, escape));
        fails(() -> SaveArchive.saveFile(files, "../../invalid", "slot.bin"));
        Path link = user.resolve("linked");
        try { Files.createSymbolicLink(link, root); } catch (IOException | UnsupportedOperationException noLinks) { link = null; }
        if (link != null) { final Path through = link; fails(() -> SaveArchive.saveFile(files, TITLE, "linked/x")); Files.delete(through); }
        // user.previous belongs to restore/recover: an editor backup must not touch it.
        Files.createDirectories(previous); Files.write(previous.resolve("keep"), text("restore copy"));
        SaveArchive.backup(files, TITLE);
        List<Path> ring = SaveArchive.backups(files, TITLE);
        require(ring.size() == 1);
        require(Arrays.equals(Files.readAllBytes(ring.get(0).resolve("slot.bin")), text("original save")));
        require(Files.isDirectory(ring.get(0).resolve("empty/nested")));
        require(Arrays.equals(Files.readAllBytes(previous.resolve("keep")), text("restore copy")));
        // Reopening an unchanged save must not add a copy (or rotate a good one out).
        for (int i = 0; i < 5; i++) SaveArchive.backup(files, TITLE);
        require(SaveArchive.backups(files, TITLE).size() == 1);
        String[] edits = {"edit 1", "edit 2", "edit 3"};
        for (String edit : edits) { Files.write(user.resolve("slot.bin"), text(edit)); SaveArchive.backup(files, TITLE); }
        ring = SaveArchive.backups(files, TITLE);
        require(ring.size() == 3); // "original save" was the oldest of 4 and was pruned
        require(Arrays.equals(Files.readAllBytes(ring.get(0).resolve("slot.bin")), text("edit 3")));
        require(Arrays.equals(Files.readAllBytes(ring.get(2).resolve("slot.bin")), text("edit 1")));
        // Only exactly named folders are pruned; look-alikes stay.
        Path lookalike = Files.createDirectory(user.getParent().resolve("user.backup-keepme"));
        Files.write(user.resolve("slot.bin"), text("edit 4")); SaveArchive.backup(files, TITLE);
        require(SaveArchive.backups(files, TITLE).size() == 3 && Files.isDirectory(lookalike));
        Files.delete(lookalike);
        // The provider's read-only view of a backup resolves inside it only.
        String name = SaveArchive.backups(files, TITLE).get(0).getFileName().toString().substring("user.backup-".length());
        require(SaveArchive.backupFile(files, TITLE, name + "/slot.bin").equals(SaveArchive.backups(files, TITLE).get(0).resolve("slot.bin")));
        for (String bad : new String[] {"", "x", name + "/../slot.bin", "000000000000000", name.replace('0', '9') + "/slot.bin", "../user"})
            fails(() -> SaveArchive.backupFile(files, TITLE, bad));
        Files.write(user.resolve("slot.bin"), text("original save"));
        try (DirectoryStream<Path> stale = Files.newDirectoryStream(user.getParent(), "save-backup-*")) { require(!stale.iterator().hasNext()); }
        for (Path backup : SaveArchive.backups(files, TITLE)) delete(backup);
        delete(previous);
    }
    private static void testLinks(File files, Path root, Path user, byte[] exported) throws Exception {
        Path outside = Files.createDirectory(root.resolve("outside"));
        Files.write(outside.resolve("safe"), text("untouched"));
        Path link = user.resolve("link");
        try { Files.createSymbolicLink(link, outside); }
        catch (IOException | UnsupportedOperationException | SecurityException unsupported) {
            System.out.println("SKIP filesystem symlinks: " + unsupported.getMessage()); return;
        }
        fails(() -> SaveArchive.exportZip(files, TITLE, new ByteArrayOutputStream()));
        Files.delete(link);
        // Android's filesDir is reached through a system symlink; that must be accepted.
        Path aliased = Files.createSymbolicLink(root.resolve("alias"), root);
        try (SaveArchive.Guard ignored = SaveArchive.lock(aliased.toFile(), TITLE)) { require(false); }
        catch (IOException inUse) { require(inUse.getMessage().equals(SaveArchive.IN_USE)); }
        // The backup ring goes through the aliased filesDir to the same real folders.
        SaveArchive.backup(aliased.toFile(), TITLE);
        require(SaveArchive.backups(files, TITLE).size() == 1 && SaveArchive.backups(aliased.toFile(), TITLE).size() == 1);
        SaveArchive.backup(files, TITLE);
        require(SaveArchive.backups(files, TITLE).size() == 1);
        delete(SaveArchive.backups(files, TITLE).get(0));
        Files.delete(aliased);
        Path previous = user.resolveSibling("user.previous");
        Files.createSymbolicLink(previous, outside);
        fails(() -> restore(files, exported)); fails(() -> SaveArchive.recover(files, TITLE));
        require(Arrays.equals(Files.readAllBytes(outside.resolve("safe")), text("untouched")));
        Files.delete(previous);
    }
}
