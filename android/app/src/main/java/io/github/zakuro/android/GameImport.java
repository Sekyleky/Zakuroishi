package io.github.zakuro.android;

import android.content.ContentResolver;
import android.database.Cursor;
import android.net.Uri;
import android.os.ParcelFileDescriptor;
import android.os.StatFs;
import android.provider.DocumentsContract;
import android.system.Os;
import java.io.*;
import java.nio.ByteBuffer;
import java.nio.channels.SeekableByteChannel;
import java.nio.file.Files;
import java.nio.file.StandardCopyOption;
import java.security.MessageDigest;
import java.util.*;

final class GameImport {
    static final Object POINTER_LOCK = new Object();
    static final String NO_SPACE = "Ran out of free space while copying. No game files were changed.";
    static final String NEEDS_NATIVE_CODE = "No native code (title.so) found. "
            + "Add the folder with the game's title.so or enable Build native code. No files were copied.";
    static boolean nightly(android.content.Context context) { return true; }
    static boolean shouldBuild(ImportPlan plan, boolean nightly, boolean buildIfMissing) throws IOException {
        if (!needsBuild(plan)) return false;
        if (!buildIfMissing && !nightly) throw new IOException(NEEDS_NATIVE_CODE);
        return buildIfMissing;
    }
    static boolean needsBuild(ImportPlan plan) { return plan.nativeCode().isEmpty(); }
    static final class FolderCheck {
        final ImportPlan plan;
        final Map<String, String> code = new LinkedHashMap<>();
        FolderCheck(ImportPlan plan) { this.plan = plan; }
    }
    static FolderCheck check(android.content.Context context, Uri tree) throws Exception {
        DocumentsSource source = new DocumentsSource(context.getContentResolver(), tree);
        FolderCheck found = new FolderCheck(ImportPlan.inspect(source, DocumentsContract.getTreeDocumentId(tree), false));
        for (ImportPlan.Item item : found.plan.nativeCode()) try (SeekableByteChannel channel = source.open(item.source.id)) {
            found.code.put(item.destination.substring("code/".length()), sha256(java.nio.channels.Channels.newInputStream(channel)));
        }
        return found;
    }
    static long margin(long bytes) { return Math.max(256L << 20, bytes / 20); }
    static byte[] readUpTo(InputStream input, int max) throws IOException {
        ByteArrayOutputStream out = new ByteArrayOutputStream(Math.min(max, 1 << 16)); byte[] buffer = new byte[8192]; int n;
        while (out.size() < max && (n = input.read(buffer, 0, Math.min(buffer.length, max - out.size()))) > 0) out.write(buffer, 0, n);
        return out.toByteArray();
    }
    static boolean outOfSpace(Throwable error) {
        for (int depth = 0; error != null && depth < 8; depth++, error = error.getCause()) {
            String message = error.getMessage();
            if (message != null && (message.contains("ENOSPC") || message.contains("No space left on device"))) return true;
        }
        return false;
    }
    interface Progress { void update(long bytes, int files, String name); }
    static final class CopyProgress {
        private final Progress callback;
        long bytes;
        int files;
        private long last;
        private boolean reported;
        CopyProgress(Progress callback) { this.callback = callback; }
        void update(int added, boolean completed, String name) {
            bytes += added;
            if (completed) files++;
            report(System.nanoTime(), name);
        }
        void report(long now, String name) {
            if (callback != null && (!reported || now - last >= 250_000_000L)) {
                last = now; reported = true;
                callback.update(bytes, files, GameMetadata.clean(name));
            }
        }
    }
    static File child(File parent, String name) throws IOException {
        ImportPlan.safeName(name);
        File file = new File(parent, name);
        if (!file.getCanonicalFile().getParentFile().equals(parent.getCanonicalFile()))
            throw new IOException("Document escapes import folder");
        return file;
    }
    static void mkdir(File file) throws IOException {
        if (!file.isDirectory() && !file.mkdirs()) throw new IOException("Cannot create " + file.getName());
    }
    private static final class DocumentsSource implements ImportPlan.Source {
        final ContentResolver resolver;
        final Uri tree;
        DocumentsSource(ContentResolver resolver, Uri tree) { this.resolver = resolver; this.tree = tree; }
        public List<ImportPlan.Entry> children(String id) throws IOException {
            Uri uri = DocumentsContract.buildChildDocumentsUriUsingTree(tree, id);
            String[] columns = {DocumentsContract.Document.COLUMN_DOCUMENT_ID,
                DocumentsContract.Document.COLUMN_DISPLAY_NAME, DocumentsContract.Document.COLUMN_MIME_TYPE,
                DocumentsContract.Document.COLUMN_SIZE};
            List<ImportPlan.Entry> entries = new ArrayList<>();
            try (Cursor cursor = resolver.query(uri, columns, null, null, null)) {
                if (cursor == null) throw new IOException("Cannot read selected folder");
                while (cursor.moveToNext()) {
                    if (entries.size() >= 200000) throw new IOException("Too many documents");
                    entries.add(new ImportPlan.Entry(cursor.getString(0), cursor.getString(1),
                        DocumentsContract.Document.MIME_TYPE_DIR.equals(cursor.getString(2)), cursor.isNull(3) ? -1 : cursor.getLong(3)));
                }
            }
            return entries;
        }
        public SeekableByteChannel open(String id) throws IOException {
            return openDocument(resolver, DocumentsContract.buildDocumentUriUsingTree(tree, id));
        }
    }
    private static SeekableByteChannel openDocument(ContentResolver resolver, Uri uri) throws IOException {
        ParcelFileDescriptor descriptor = resolver.openFileDescriptor(uri, "r");
        if (descriptor == null) throw new IOException("Cannot open source document");
        ParcelFileDescriptor.AutoCloseInputStream stream = new ParcelFileDescriptor.AutoCloseInputStream(descriptor);
        try { SeekableByteChannel channel = stream.getChannel(); channel.position(0); return channel; }
        catch (IOException e) { stream.close(); throw new IOException("Cannot inspect this storage directly. Use a folder on device storage or the SD card.", e); }
    }
    static boolean arm64(File file) throws IOException {
        try (SeekableByteChannel channel = Files.newByteChannel(file.toPath())) { return ImportPlan.arm64(channel); }
    }
    static String title(File file) throws IOException {
        try (SeekableByteChannel channel = Files.newByteChannel(file.toPath())) { return ImportPlan.title(channel); }
    }
    static String install(android.content.Context context, Uri tree) throws Exception { return install(context, tree, null); }
    private static String folderName(ContentResolver resolver, Uri tree) {
        Uri document = DocumentsContract.buildDocumentUriUsingTree(tree, DocumentsContract.getTreeDocumentId(tree));
        try (Cursor cursor = resolver.query(document, new String[]{DocumentsContract.Document.COLUMN_DISPLAY_NAME}, null, null, null)) {
            return cursor != null && cursor.moveToFirst() ? cursor.getString(0) : "";
        } catch (Exception ignored) { return ""; }
    }
    private static void copy(ImportPlan.Source source, ImportPlan plan, File stage, Progress callback) throws IOException {
        try { copyFiles(source, plan, stage, callback); }
        catch (IOException e) { if (outOfSpace(e)) throw new IOException(NO_SPACE, e); throw e; }
    }
    private static void copyFiles(ImportPlan.Source source, ImportPlan plan, File stage, Progress callback) throws IOException {
        CopyProgress progress = new CopyProgress(callback);
        ByteBuffer buffer = ByteBuffer.allocate(65536);
        String root = stage.getCanonicalPath() + File.separator;
        for (ImportPlan.Item item : plan.files) {
            File dest = new File(stage, item.destination).getCanonicalFile();
            if (!dest.getPath().startsWith(root)) throw new IOException("Invalid import destination");
            try (SeekableByteChannel input = source.open(item.source.id)) {
                if (input.size() != item.source.size) throw new IOException("Source file changed: " + item.source.name);
                item.checkHeader(input);
                if (item.destination.equals("game/game.3ds") && !plan.titleId.equals(ImportPlan.title(input)))
                    throw new IOException("The game changed after inspection. Try adding it again.");
                if (item.destination.startsWith("code/")) {
                    NativeLibrary.Info info = NativeLibrary.inspect(input); info.requireUsable();
                    if (!item.destination.equals(info.file())) throw new IOException("The native library changed after inspection.");
                }
                input.position(0); mkdir(dest.getParentFile());
                try (FileOutputStream output = new FileOutputStream(dest)) {
                    long copied = 0;
                    for (;;) {
                        buffer.clear(); int n = input.read(buffer);
                        if (n < 0) break;
                        if (n == 0) throw new IOException("Cannot read " + item.source.name);
                        if (n > item.source.size - copied) throw new IOException("Source file grew: " + item.source.name);
                        output.write(buffer.array(), 0, n); copied += n;
                        progress.update(n, false, item.source.name);
                    }
                    if (copied != item.source.size || input.size() != item.source.size)
                        throw new IOException("Source file changed or was truncated: " + item.source.name);
                    output.getFD().sync(); progress.update(0, true, item.source.name);
                }
                try (SeekableByteChannel copied = Files.newByteChannel(dest.toPath())) {
                    item.checkHeader(copied);
                    if (item.destination.toLowerCase(Locale.ROOT).endsWith(".png")) ImportPlan.png(copied, item.source.name);
                }
            }
        }
    }
    static String install(android.content.Context context, Uri tree, Progress progress) throws Exception {
        return install(context, tree, true, progress);
    }
    static String install(android.content.Context context, Uri tree, boolean includeTextures, Progress progress) throws Exception {
        return install(context, tree, includeTextures, progress, null);
    }
    static String install(android.content.Context context, Uri tree, boolean includeTextures, Progress progress, java.util.function.Consumer<String> buildProgress) throws Exception {
        return install(context, tree, includeTextures, progress, buildProgress, Collections.emptySet());
    }
    static String install(android.content.Context context, Uri tree, boolean includeTextures, Progress progress, java.util.function.Consumer<String> buildProgress, Set<String> approvedCode) throws Exception {
        DocumentsSource source = new DocumentsSource(context.getContentResolver(), tree);
        ImportPlan plan = ImportPlan.inspect(source, DocumentsContract.getTreeDocumentId(tree), includeTextures);
        if (approvedCode.isEmpty()) plan = plan.withoutNativeCode();
        boolean build = shouldBuild(plan, nightly(context), buildProgress != null);
        if (build) DeviceCompiler.clearScratch(context);
        File imports = new File(context.getFilesDir(), "imports");
        File stage = new File(imports, UUID.randomUUID().toString());
        plan.checkDestination(stage);
        File previous; try { previous = active(context, plan.titleId); } catch (IOException none) { previous = null; }
        long available = new StatFs(context.getFilesDir().getAbsolutePath()).getAvailableBytes();
        if (plan.bytes > Math.max(0, available - margin(plan.bytes)))
            throw new IOException("Not enough free space for this game and its selected files. No files were copied.");
        if (build && buildSpace(plan.rom.size) > available - plan.bytes)
            throw new IOException("Not enough space for the game and build. No files were copied.");
        mkdir(imports); Files.createDirectory(stage.toPath());
        boolean keepStage = false;
        try {
            Files.createFile(new File(stage, UNFINISHED).toPath());
            copy(source, plan, stage, progress);
            for (ImportPlan.Item item : plan.nativeCode()) if (!approvedCode.contains(sha256(new File(stage, item.destination))))
                throw new IOException("The native code changed after you chose to use it. Add the game again.");
            File rom = new File(stage, "game/game.3ds"), executable = new File(stage, "code/title.so");
            if (!plan.titleId.equals(title(rom)) || (plan.code != null && !arm64(executable))) throw new IOException("The source changed during import");
            GameSettings settings = build ? GameSettings.load(context, plan.titleId) : null;
            boolean lowBuild = build && settings.flag("low_power");
            if (build) {
                checkBuildSpace(context, rom);
                mkdir(executable.getParentFile());
                File built = lowBuild ? new File(stage, NativeLibrary.LOW_POWER) : executable;
                DeviceCompiler.build(context, rom, built, settings, false, buildProgress);
                buildProgress.accept("Checking built native code…");
                // fsync before the earlier import's library goes
                try (FileOutputStream out = new FileOutputStream(built, true)) { out.getFD().sync(); }
                if (lowBuild) try (SeekableByteChannel channel = Files.newByteChannel(built.toPath())) {
                    NativeLibrary.Info info = NativeLibrary.inspect(channel); info.requireUsable();
                    if (!info.file().equals(NativeLibrary.LOW_POWER)) throw new IOException("Build did not produce low-performance native code.");
                }
            }
            if (build && !lowBuild || plan.code != null) {
                try (SeekableByteChannel channel = Files.newByteChannel(executable.toPath())) { NativeLibrary.inspect(channel).requireCompatible(); }
                if (!executable.setReadOnly()) throw new IOException("Cannot secure title.so");
            }
            File low = new File(stage, NativeLibrary.LOW_POWER);
            if (low.exists() && !low.setReadOnly()) throw new IOException("Cannot secure title-low.so");
            String name = GameMetadata.romTitle(rom);
            if (name.isEmpty()) name = GameMetadata.choose(plan.rom.name, folderName(context.getContentResolver(), tree), plan.titleId);
            GameMetadata.store(stage, name);
            Files.delete(new File(stage, UNFINISHED).toPath());
            File data = new File(stage, "data"); mkdir(data);
            File user = new File(context.getFilesDir(), "savedata/" + plan.titleId + "/user"); mkdir(user);
            Os.symlink(user.getAbsolutePath(), new File(data, "user").getAbsolutePath());
            File before; try { before = cheatsFile(active(context, plan.titleId), plan.titleId); } catch (IOException none) { before = null; }
            if (before != null && before.isFile() && before.length() <= CHEATS_MAX)
                try { writeCheats(stage, plan.titleId, Files.readAllBytes(before.toPath())); } catch (IOException lost) { }
            android.util.AtomicFile pointer = new android.util.AtomicFile(new File(imports, plan.titleId + ".active"));
            synchronized (POINTER_LOCK) {
                FileOutputStream stream = null;
                try {
                    stream = pointer.startWrite();
                    byte[] expected = stage.getName().getBytes(java.nio.charset.StandardCharsets.UTF_8);
                    stream.write(expected);
                    stream.getFD().sync();
                    if (build) buildProgress.accept("Activating game…");
                    keepStage = true;
                    pointer.finishWrite(stream);
                    stream = null;
                    try (InputStream saved = pointer.openRead()) {
                        for (byte value : expected) if (saved.read() != (value & 255)) throw new IOException("Could not confirm game activation");
                        if (saved.read() != -1) throw new IOException("Could not confirm game activation");
                    }
                } catch (Exception e) { if (stream != null) pointer.failWrite(stream); throw e; }
            }
            if (previous != null) try { dropSuperseded(context.getFilesDir(), plan.titleId, previous, stage); } catch (Exception kept) { }
            ShaderScan.ensure(context, plan.titleId, stage);
            return plan.titleId;
        } finally { if (!keepStage) remove(stage); }
    }
    private static File componentStage(android.content.Context context, ImportPlan plan) throws IOException {
        return componentStage(context, plan, 0);
    }
    private static File componentStage(android.content.Context context, ImportPlan plan, long backupBytes) throws IOException {
        File parent = new File(context.getFilesDir(), "component-imports");
        File stage = new File(parent, UUID.randomUUID().toString()); plan.checkDestination(stage);
        long available = new StatFs(context.getFilesDir().getAbsolutePath()).getAvailableBytes();
        long budget = Math.max(0, available - margin(plan.bytes));
        if (backupBytes < 0 || backupBytes > budget || plan.bytes > budget - backupBytes) throw new IOException("Not enough free space for the replacement and backup. No files were copied.");
        mkdir(parent); Files.createDirectory(stage.toPath()); return stage;
    }
    private static void validId(String id) throws IOException {
        if (id == null || !id.matches("[0-9A-F]{16}")) throw new IOException("Invalid game ID");
    }
    static String replaceCode(android.content.Context context, String id, Uri uri, Progress progress) throws Exception {
        validId(id); File version = active(context, id);
        ContentResolver resolver = context.getContentResolver();
        ImportPlan.Source source = new ImportPlan.Source() {
            public List<ImportPlan.Entry> children(String ignored) { return Collections.emptyList(); }
            public SeekableByteChannel open(String ignored) throws IOException { return openDocument(resolver, uri); }
        };
        return replaceCode(context, id, version, source, progress, null, null);
    }
    static long buildSpace(long romBytes) { return Math.max(2L << 30, romBytes); }
    private static void checkBuildSpace(android.content.Context context, File rom) throws IOException {
        if (context.getFilesDir().getUsableSpace() < buildSpace(rom.length()))
            throw new IOException("Not enough free space to build. Free at least 2 GB or the size of your ROM, whichever is larger.");
    }
    static synchronized String buildCode(android.content.Context context, String id, boolean modsOnly, java.util.function.Consumer<String> progress) throws Exception {
        validId(id); File version = active(context, id);
        File rom = new File(version, "game/game.3ds");
        if (!id.equals(title(rom))) throw new IOException("The imported ROM is invalid.");
        DeviceCompiler.clearScratch(context);
        GameSettings settings = GameSettings.load(context, id);
        boolean low = settings.flag("low_power");
        if (modsOnly && !GameSettings.hasNativeCode(version)) throw new IOException("Build native game code first.");
        File workspace = new File(context.getFilesDir(), low ? "device-build-low" : "device-build");
        remove(workspace);
        checkBuildSpace(context, rom);
        Files.createDirectory(workspace.toPath());
        Files.createFile(new File(workspace, UNFINISHED).toPath());
        File output = new File(workspace, low ? "title-low.so" : "title.so");
        try {
            boolean mods = DeviceCompiler.build(context, rom, output, settings, modsOnly, progress);
            ImportPlan.Source source = new ImportPlan.Source() {
                public List<ImportPlan.Entry> children(String ignored) { return Collections.emptyList(); }
                public SeekableByteChannel open(String ignored) throws IOException { return Files.newByteChannel(output.toPath()); }
            };
            progress.accept("Checking and installing built native code…");
            synchronized (POINTER_LOCK) {
                if (!active(context, id).equals(version)) throw new IOException("The game changed while building. Select it again.");
                if (!modsOnly) replaceCode(context, id, version, source, null, output, progress);
                if (mods) {
                    try {
                        Os.rename(new File(workspace, "mods.so").getAbsolutePath(), new File(version, "code/mods.so").getAbsolutePath());
                        try { Files.write(new File(version, "code/" + GameSettings.MODS_BUILT).toPath(), settings.modsToBuild(DeviceSpecs.slow(context)).getBytes(java.nio.charset.StandardCharsets.UTF_8)); }
                        catch (IOException ignored) { new File(version, "code/" + GameSettings.MODS_BUILT).delete(); }
                    } catch (android.system.ErrnoException e) {
                        if (modsOnly) throw e;
                        return "Game code installed. Could not install mod code.";
                    }
                    return modsOnly ? "Mod code installed. Restart the game to use it." : "Game and mod code installed. Restart the game to use them.";
                }
                return "Native code built and installed. Restart the game to use it.";
            }
        } finally { remove(workspace); }
    }
    static boolean sameLibrary(File target, File code) throws IOException {
        return target.isFile() && !Files.isSymbolicLink(target.toPath()) && target.length() == code.length()
            && sha256(target).equals(sha256(code));
    }
    private static String replaceCode(android.content.Context context, String id, File version, ImportPlan.Source source, Progress progress, File built,
                                      java.util.function.Consumer<String> buildProgress) throws Exception {
        ImportPlan plan = ImportPlan.nativeCode(source, new ImportPlan.Entry("code", "title.so", false, -1), id);
        if (built != null && !plan.files.get(0).destination.equals("code/" + built.getName()))
            throw new IOException("Build did not produce the native code asked for.");
        String slot = plan.files.get(0).destination;
        File target = new File(version, slot);
        File stage = built == null ? componentStage(context, plan, target.length()) : null;
        try {
            if (stage != null) copy(source, plan, stage, progress);
            File code = built == null ? new File(stage, slot) : built;
            try (SeekableByteChannel channel = Files.newByteChannel(code.toPath())) { NativeLibrary.inspect(channel).requireUsable(); }
            if (built != null) {
                try (FileOutputStream out = new FileOutputStream(code, true)) { out.getFD().sync(); }
            }
            if (!code.setReadOnly()) throw new IOException("Cannot secure native game code");
            synchronized (POINTER_LOCK) {
                if (!active(context, id).equals(version)) throw new IOException("The game changed while importing. Select it again.");
                if (built != null && sameLibrary(target, code)) return id;
                // Android may deny hard links: copy only the old library, so the replacement stays atomic.
                File backup = new File(target.getParentFile(), target.getName() + ".previous-" + UUID.randomUUID());
                boolean committed = false;
                try {
                    mkdir(target.getParentFile());
                    if (built == null && target.exists()) {
                        try (FileInputStream input = new FileInputStream(target); FileOutputStream output = new FileOutputStream(backup)) {
                            byte[] buffer = new byte[65536]; int n;
                            while ((n = input.read(buffer)) != -1) output.write(buffer, 0, n);
                            output.getFD().sync();
                        }
                        if (!backup.setReadOnly()) throw new IOException("Cannot secure native-code backup");
                    }
                    if (buildProgress != null) buildProgress.accept("Installing built native code…");
                    Os.rename(code.getAbsolutePath(), target.getAbsolutePath());
                    committed = true;
                    if (built != null) try { dropPreviousCode(target.getParentFile(), target.getName()); } catch (IOException kept) { }
                } finally {
                    if (!committed) backup.delete();
                }
            }
            return id;
        } finally { if (stage != null) remove(stage); }
    }
    static String replaceTextures(android.content.Context context, String id, Uri tree, Progress progress) throws Exception {
        validId(id); File version = active(context, id);
        DocumentsSource source = new DocumentsSource(context.getContentResolver(), tree);
        ImportPlan plan = ImportPlan.texturePack(source, DocumentsContract.getTreeDocumentId(tree), id);
        return swapIn(context, id, version, source, plan, progress, false, 0, false, "textures");
    }
    static final String[] MOD_PARTS = {"romfs", "romfs_ext", "code.ips", "code.bps", "code.bin", "exheader.bin"};
    private static final List<String> CODE_PARTS = Arrays.asList("code.ips", "code.bps", "code.bin", "exheader.bin");
    static volatile boolean addToMods;
    static File modsDir(File version, String id) { return new File(version, "data/mods/" + id); }
    static boolean hasMods(File version, String id) {
        for (String part : MOD_PARTS) if (new File(modsDir(version, id), part).exists()) return true;
        return false;
    }
    static String replaceRomfs(android.content.Context context, String id, Uri tree, Progress progress) throws Exception {
        validId(id); File version = active(context, id);
        boolean add = addToMods; addToMods = false;
        String folder = folderName(context.getContentResolver(), tree);
        if (folder.matches("[0-9A-Fa-f]{16}") && !folder.equalsIgnoreCase(id))
            throw new IOException("This mod folder is for game " + folder.toUpperCase(Locale.ROOT) + ", not this one.");
        DocumentsSource source = new DocumentsSource(context.getContentResolver(), tree);
        ImportPlan plan = ImportPlan.romfsMod(source, DocumentsContract.getTreeDocumentId(tree), folder, id);
        return installMod(context, id, version, source, plan, progress, add);
    }
    static String installModArchive(android.content.Context context, String id, InputStream in, String displayName, ModArchive.Origin origin) throws Exception {
        validId(id); File version = active(context, id);
        File parent = new File(context.getFilesDir(), "component-imports"), stage = new File(parent, UUID.randomUUID().toString());
        mkdir(parent); Files.createDirectory(stage.toPath());
        try {
            File archive = new File(stage, "mod.zip");
            ModArchive.receive(in, archive, Math.min(ModArchive.MAX_TOTAL, stage.getUsableSpace() - ModArchive.MARGIN), origin);
            QuickResume.removeOrStop(context.getFilesDir(), id);
            File installed = ModArchive.install(archive, stage, modsDir(version, id), id, displayName, origin, stage.getUsableSpace());
            if (!active(context, id).equals(version)) { remove(installed); throw new IOException("The game changed while installing. Add the mod again."); }
            return installed.getName();
        } finally { remove(stage); }
    }
    static void switchMod(File filesDir, String id, File mod, boolean on) throws IOException { QuickResume.removeOrStop(filesDir, id); ModArchive.setOn(mod, on); }
    static void deleteMod(File filesDir, String id, File mod) throws IOException { QuickResume.removeOrStop(filesDir, id); ModArchive.delete(mod); }
    static String installModArchive(android.content.Context context, String id, Uri uri) throws Exception {
        ContentResolver resolver = context.getContentResolver(); String picked = "";
        try (Cursor cursor = resolver.query(uri, new String[]{android.provider.OpenableColumns.DISPLAY_NAME}, null, null, null)) {
            if (cursor != null && cursor.moveToFirst()) picked = cursor.getString(0);
        } catch (Exception ignored) { }
        try (InputStream in = resolver.openInputStream(uri)) {
            if (in == null) throw new IOException("Cannot read the selected file.");
            return installModArchive(context, id, in, picked, ModArchive.Origin.NONE);
        }
    }
    static String modPartLabel(String part) {
        switch (part) {
            case "romfs": return "Game data (romfs)";
            case "romfs_ext": return "Extra data (romfs_ext)";
            case "code.bin": return "Replaced code (code.bin)";
            case "exheader.bin": return "Exheader (exheader.bin)";
            default: return "Code patch (" + part + ")";
        }
    }
    static List<String> modParts(File version, String id) {
        List<String> parts = new ArrayList<>();
        for (String part : MOD_PARTS) if (new File(modsDir(version, id), part).exists()) parts.add(part);
        return parts;
    }
    static String removeMods(android.content.Context context, String id) throws Exception { return removeMods(context, id, MOD_PARTS); }
    static String removeMods(android.content.Context context, String id, String... parts) throws Exception {
        validId(id); File version = active(context, id);
        QuickResume.removeOrStop(context.getFilesDir(), id);
        synchronized (POINTER_LOCK) {
            if (!active(context, id).equals(version)) throw new IOException("The game changed. Open its settings again.");
            dropModParts(modsDir(version, id), parts);
        }
        return id;
    }
    static void dropModParts(File parent, String... parts) throws IOException {
        for (String part : parts) if (!Arrays.asList(MOD_PARTS).contains(part)) throw new IOException("Not a part of a mod: " + part);
        swapParts(new File(parent, ".none"), parent, parts, true, MOVE, new boolean[1]);
    }
    static final int CHEATS_MAX = 1 << 20;
    private static final String CHEAT_ON = "*citra_enabled";
    static File addonsDir(android.content.Context context, String id) { return new File(context.getFilesDir(), "addons/" + id); }
    static final String NOT_CIA = "This is not a CIA file. Choose a decrypted update, DLC or Download Play file (.cia) for this game.";
    static String addonFileName(String picked) {
        String name = picked == null ? "" : picked.replaceAll("[^A-Za-z0-9 ._()-]", "_").trim();
        if (name.toLowerCase(Locale.ROOT).endsWith(".cia")) name = name.substring(0, name.length() - 4);
        name = name.replaceAll("^[ ._]+", "");
        if (name.length() > 96) name = name.substring(0, 96);
        return (name.isEmpty() ? "addon" : name) + ".cia";
    }
    static boolean ciaHeader(byte[] head) { return head.length >= 4 && head[0] == 0x20 && head[1] == 0x20 && head[2] == 0 && head[3] == 0; }
    static List<String> addonNames(android.content.Context context, String id) {
        String[] names = addonsDir(context, id).list((dir, name) -> name.toLowerCase(Locale.ROOT).endsWith(".cia"));
        List<String> sorted = new ArrayList<>(names == null ? Collections.<String>emptyList() : Arrays.asList(names)); Collections.sort(sorted); return sorted;
    }
    private static final String ADDON_TEMP = ".import-";
    static List<File> unfinishedAddons(File filesDir) {
        List<File> found = new ArrayList<>(); File[] games = new File(filesDir, "addons").listFiles();
        if (games != null) for (File game : games) {
            File[] left = game.listFiles((dir, name) -> name.startsWith(ADDON_TEMP)); if (left != null) found.addAll(Arrays.asList(left));
        }
        return found;
    }
    static String importAddon(android.content.Context context, String id, Uri uri, Progress progress) throws Exception {
        validId(id); ContentResolver resolver = context.getContentResolver(); String picked = "";
        try (Cursor cursor = resolver.query(uri, new String[]{android.provider.OpenableColumns.DISPLAY_NAME}, null, null, null)) {
            if (cursor != null && cursor.moveToFirst()) picked = cursor.getString(0);
        } catch (Exception ignored) { }
        File dir = addonsDir(context, id); mkdir(dir);
        File target = new File(dir, addonFileName(picked)), temp = new File(dir, ADDON_TEMP + UUID.randomUUID());
        try (InputStream input = resolver.openInputStream(uri)) {
            if (input == null) throw new IOException("Cannot read the selected file.");
            byte[] head = readUpTo(input, 4);
            if (!ciaHeader(head)) throw new IOException(NOT_CIA);
            try (FileOutputStream output = new FileOutputStream(temp)) {
                output.write(head); long total = head.length; byte[] buffer = new byte[1 << 20]; int n;
                while ((n = input.read(buffer)) > 0) { output.write(buffer, 0, n); total += n; progress.update(total, 1, target.getName()); }
                output.getFD().sync();
            }
            Files.move(temp.toPath(), target.toPath(), StandardCopyOption.ATOMIC_MOVE);
        } catch (IOException e) { if (outOfSpace(e)) throw new IOException("Ran out of free space while copying. Nothing was changed.", e); throw e; }
        finally { temp.delete(); }
        return target.getName();
    }
    static final int CAMERA_LARGEST = 640;
    static File cameraFile(android.content.Context context, String id) { return new File(context.getFilesDir(), "camera/" + id + ".rgb"); }
    static byte[] cameraBytes(int width, int height, int[] argb) {
        if (width < 1 || height < 1 || width > CAMERA_LARGEST || height > CAMERA_LARGEST || argb.length != width * height)
            throw new IllegalArgumentException("picture size");
        java.nio.ByteBuffer out = java.nio.ByteBuffer.allocate(14 + argb.length * 3).order(java.nio.ByteOrder.LITTLE_ENDIAN);
        out.put("ZKCAM1".getBytes(java.nio.charset.StandardCharsets.US_ASCII)).putInt(width).putInt(height);
        for (int pixel : argb) out.put((byte) (pixel >> 16)).put((byte) (pixel >> 8)).put((byte) pixel);
        return out.array();
    }
    static void importCamera(android.content.Context context, String id, android.net.Uri uri) throws IOException {
        validId(id);
        android.content.ContentResolver resolver = context.getContentResolver();
        android.graphics.BitmapFactory.Options bounds = new android.graphics.BitmapFactory.Options(); bounds.inJustDecodeBounds = true;
        try (InputStream input = resolver.openInputStream(uri)) { android.graphics.BitmapFactory.decodeStream(input, null, bounds); }
        if (bounds.outWidth <= 0 || bounds.outHeight <= 0) throw new IOException("This is not a picture Android can open. Choose a PNG or JPEG.");
        android.graphics.BitmapFactory.Options decode = new android.graphics.BitmapFactory.Options();
        decode.inSampleSize = 1;
        while (Math.max(bounds.outWidth, bounds.outHeight) / (decode.inSampleSize * 2) >= CAMERA_LARGEST) decode.inSampleSize *= 2;
        android.graphics.Bitmap bitmap;
        try (InputStream input = resolver.openInputStream(uri)) { bitmap = android.graphics.BitmapFactory.decodeStream(input, null, decode); }
        if (bitmap == null) throw new IOException("This is not a picture Android can open. Choose a PNG or JPEG.");
        float scale = Math.min(1f, (float) CAMERA_LARGEST / Math.max(bitmap.getWidth(), bitmap.getHeight()));
        int width = Math.max(1, Math.round(bitmap.getWidth() * scale)), height = Math.max(1, Math.round(bitmap.getHeight() * scale));
        android.graphics.Bitmap sized = android.graphics.Bitmap.createScaledBitmap(bitmap, width, height, true);
        int[] pixels = new int[width * height]; sized.getPixels(pixels, 0, width, 0, 0, width, height);
        File target = cameraFile(context, id); mkdir(target.getParentFile());
        File temp = new File(target.getParentFile(), id + ".rgb.tmp-" + UUID.randomUUID());
        try {
            Files.write(temp.toPath(), cameraBytes(width, height, pixels));
            Files.move(temp.toPath(), target.toPath(), StandardCopyOption.REPLACE_EXISTING, StandardCopyOption.ATOMIC_MOVE);
        } catch (IOException e) { if (outOfSpace(e)) throw new IOException("Ran out of free space. Nothing was changed.", e); throw e; }
        finally { temp.delete(); }
    }
    static void removeAddons(android.content.Context context, String id) throws Exception {
        validId(id); File[] files = addonsDir(context, id).listFiles();
        if (files != null) for (File file : files) Files.deleteIfExists(file.toPath());
    }
    static File cheatsFile(File version, String id) { return new File(version, "data/cheats/" + id + ".txt"); }
    private static boolean cheatCode(String t) {
        if (t.length() != 17 || t.charAt(8) != ' ') return false;
        for (int i = 0; i < 17; i++) if (i != 8 && "0123456789abcdefABCDEF".indexOf(t.charAt(i)) < 0) return false;
        return true;
    }
    private static boolean cheatHeader(String t) { return t.length() >= 2 && t.charAt(0) == '['; }
    private static String cheatName(String t) { return t.substring(1, t.length() - 1); }
    static String cheatText(byte[] bytes) throws IOException {
        if (bytes.length > CHEATS_MAX) throw new IOException("This file is larger than 1 MiB, so it is not a cheat file.");
        String text;
        try { text = java.nio.charset.StandardCharsets.UTF_8.newDecoder().decode(ByteBuffer.wrap(bytes)).toString(); }
        catch (java.nio.charset.CharacterCodingException e) { throw new IOException("This file is not valid UTF-8 text."); }
        if (text.indexOf('\0') >= 0) throw new IOException("This file is not a text file.");
        if (text.startsWith("﻿")) text = text.substring(1);
        boolean open = false; int codes = 0, n = 0;
        for (String line : text.split("\n", -1)) {
            String t = line.trim(); n++;
            if (t.isEmpty() || t.charAt(0) == '*') continue;
            if (t.charAt(0) == '[') {
                if (t.length() < 3 || t.charAt(t.length() - 1) != ']') throw new IOException("Line " + n + " should be a cheat name in square brackets, like [Infinite money].");
                open = true;
            } else if (!cheatCode(t)) throw new IOException("Line " + n + " is not a cheat code. Codes look like 0123ABCD 0123ABCD, one per line.");
            else if (!open) throw new IOException("Line " + n + " is a code before any [cheat name].");
            else codes++;
        }
        if (codes == 0) throw new IOException("No cheats found. A cheat is a [name] line followed by code lines.");
        return text;
    }
    private static List<String> cheatLines(String text) {
        List<String> lines = new ArrayList<>(); int from = 0, at;
        while ((at = text.indexOf('\n', from)) >= 0) { lines.add(text.substring(from, at + 1)); from = at + 1; }
        if (from < text.length()) lines.add(text.substring(from));
        return lines;
    }
    static String withCheat(String existing, String name, String codes) throws IOException {
        name = name == null ? "" : name.trim();
        if (name.isEmpty() || name.length() > 64 || name.matches(".*[\\[\\]\\r\\n].*")) throw new IOException("Give the cheat a name of up to 64 characters, without [ or ].");
        if (existing != null && cheatNames(existing).contains(name)) throw new IOException("This game already has a cheat named " + name + ".");
        StringBuilder out = new StringBuilder(existing == null ? "" : existing);
        if (out.length() > 0 && out.charAt(out.length() - 1) != '\n') out.append('\n');
        out.append('[').append(name).append("]\n").append(CHEAT_ON).append('\n');
        int n = 0, count = 0;
        for (String line : (codes == null ? "" : codes).split("\n")) {
            String t = line.trim().replaceAll("\\s+", " "); n++;
            if (t.isEmpty()) continue;
            if (t.length() == 16 && t.indexOf(' ') < 0) t = t.substring(0, 8) + " " + t.substring(8);
            if (!cheatCode(t)) throw new IOException("Line " + n + " is not a cheat code. Codes look like 0123ABCD 0123ABCD, one per line.");
            out.append(t.toUpperCase(Locale.ROOT)).append('\n'); count++;
        }
        if (count == 0) throw new IOException("Type at least one code line.");
        return cheatText(out.toString().getBytes(java.nio.charset.StandardCharsets.UTF_8));
    }
    static void addCheat(android.content.Context context, String id, String name, String codes) throws Exception {
        validId(id); File version = active(context, id);
        synchronized (POINTER_LOCK) {
            if (!active(context, id).equals(version)) throw new IOException("The game changed. Open its settings again.");
            writeCheats(version, id, withCheat(readCheats(version, id), name, codes).getBytes(java.nio.charset.StandardCharsets.UTF_8));
        }
    }
    static List<String> cheatNames(String text) {
        Set<String> names = new LinkedHashSet<>(); String name = null;
        for (String line : cheatLines(text)) {
            String t = line.trim();
            if (cheatHeader(t)) name = cheatName(t);
            else if (name != null && cheatCode(t)) names.add(name);
        }
        return new ArrayList<>(names);
    }
    static boolean cheatEnabled(String text, String name) {
        String current = null;
        for (String line : cheatLines(text)) {
            String t = line.trim();
            if (cheatHeader(t)) current = cheatName(t); else if (t.equals(CHEAT_ON) && name.equals(current)) return true;
        }
        return false;
    }
    static String setCheatEnabled(String text, String name, boolean on) {
        List<String> lines = cheatLines(text); StringBuilder out = new StringBuilder(); boolean mine = false;
        for (int i = 0; i < lines.size(); i++) {
            String line = lines.get(i), t = line.trim();
            if (cheatHeader(t)) {
                mine = cheatName(t).equals(name); out.append(line);
                boolean marked = false;
                for (int j = i + 1; mine && on && j < lines.size() && !cheatHeader(lines.get(j).trim()); j++) marked |= lines.get(j).trim().equals(CHEAT_ON);
                if (mine && on && !marked) {
                    String eol = line.endsWith("\r\n") ? "\r\n" : "\n";
                    if (!line.endsWith("\n")) out.append(eol);
                    out.append(CHEAT_ON).append(eol);
                }
            } else if (!(mine && !on && t.equals(CHEAT_ON))) out.append(line);
        }
        return out.toString();
    }
    static String readCheats(File version, String id) throws IOException {
        File file = cheatsFile(version, id);
        return file.isFile() ? new String(Files.readAllBytes(file.toPath()), java.nio.charset.StandardCharsets.UTF_8) : null;
    }
    static void writeCheats(File version, String id, byte[] bytes) throws IOException {
        File file = cheatsFile(version, id), temp = new File(file.getParentFile(), id + ".txt.tmp-" + UUID.randomUUID());
        mkdir(file.getParentFile());
        try {
            try (FileOutputStream output = new FileOutputStream(temp)) { output.write(bytes); output.getFD().sync(); }
            Files.move(temp.toPath(), file.toPath(), StandardCopyOption.ATOMIC_MOVE);
        } finally { temp.delete(); }
    }
    static String importCheats(android.content.Context context, String id, Uri uri) throws Exception {
        validId(id); File version = active(context, id); byte[] bytes;
        try (InputStream input = context.getContentResolver().openInputStream(uri)) {
            if (input == null) throw new IOException("Cannot read the selected file.");
            bytes = readUpTo(input, CHEATS_MAX + 1);
        }
        byte[] text = cheatText(bytes).getBytes(java.nio.charset.StandardCharsets.UTF_8);
        synchronized (POINTER_LOCK) {
            if (!active(context, id).equals(version)) throw new IOException("The game changed while importing. Select it again.");
            writeCheats(version, id, text);
        }
        return id;
    }
    static void removeCheats(android.content.Context context, String id) throws Exception {
        validId(id); File version = active(context, id);
        synchronized (POINTER_LOCK) {
            if (!active(context, id).equals(version)) throw new IOException("The game changed. Open its settings again.");
            Files.deleteIfExists(cheatsFile(version, id).toPath());
        }
    }
    static void switchCheat(android.content.Context context, String id, String name, boolean on) throws Exception {
        validId(id); File version = active(context, id);
        synchronized (POINTER_LOCK) {
            if (!active(context, id).equals(version)) throw new IOException("The game changed. Open its settings again.");
            String text = readCheats(version, id);
            if (text == null) throw new IOException("This game has no cheat file any more.");
            writeCheats(version, id, setCheatEnabled(text, name, on).getBytes(java.nio.charset.StandardCharsets.UTF_8));
        }
    }
    private static String installMod(android.content.Context context, String id, File version, DocumentsSource source,
            ImportPlan plan, Progress progress, boolean add) throws Exception {
        File parent = modsDir(version, id);
        if (!add)
            return swapIn(context, id, version, source, plan, progress, true, 0, false, MOD_PARTS);
        String clash = codeClash(plan, parent);
        if (clash != null) throw new IOException(clash);
        return swapIn(context, id, version, source, plan, progress, true, size(parent, MOD_PARTS), true, MOD_PARTS);
    }
    static String codeClash(ImportPlan plan, File parent) {
        String incoming = null, existing = null;
        for (ImportPlan.Item item : plan.files) {
            String name = item.destination.substring(item.destination.lastIndexOf('/') + 1);
            if (item.destination.equals("data/mods/" + plan.titleId + "/" + name) && CODE_PARTS.contains(name)) { incoming = name; break; }
        }
        for (String name : CODE_PARTS) if (new File(parent, name).exists()) { existing = name; break; }
        return incoming == null || existing == null ? null
                : "Both the current mods and this one change the game's code (" + existing + " and " + incoming
                + "). Only one code mod can be active. Choose Replace current mods, or remove the mods first.";
    }
    static long size(File dir, String... parts) {
        long total = 0;
        for (String part : parts) total += size(new File(dir, part));
        return total;
    }
    private static long size(File file) {
        if (Files.isSymbolicLink(file.toPath())) return 0;
        if (!file.isDirectory()) return file.length();
        long total = 0; File[] children = file.listFiles();
        if (children != null) for (File child : children) total += size(child);
        return total;
    }
    static void copyTree(File from, File to) throws IOException {
        if (Files.isSymbolicLink(from.toPath())) return;
        if (from.isDirectory()) {
            mkdir(to); File[] children = from.listFiles();
            if (children != null) for (File child : children) copyTree(child, new File(to, child.getName()));
            return;
        }
        mkdir(to.getParentFile());
        try { Files.createLink(to.toPath(), from.toPath()); }
        catch (IOException | UnsupportedOperationException | SecurityException e) { Files.copy(from.toPath(), to.toPath()); }
    }
    private static File named(File dir, String name) {
        String[] names = dir.list(); File same = null;
        if (names != null) for (String other : names) {
            if (other.equals(name)) return new File(dir, other);
            if (same == null && other.equalsIgnoreCase(name)) same = new File(dir, other);
        }
        return same;
    }
    static void mergeTree(File from, File into) throws IOException {
        File[] children = from.listFiles();
        if (children != null) for (File child : children) {
            File old = named(into, child.getName());
            if (child.isDirectory() && old != null && old.isDirectory()) { mergeTree(child, old); continue; }
            if (old != null) remove(old);
            Files.move(child.toPath(), new File(into, child.getName()).toPath());
        }
    }
    private static String swapIn(android.content.Context context, String id, File version, DocumentsSource source,
            ImportPlan plan, Progress progress, boolean dropOld, long reserve, boolean add, String... parts) throws Exception {
        File stage = componentStage(context, plan, reserve); boolean[] uncertain = {false};
        try {
            copy(source, plan, stage, progress);
            File staged = new File(stage, "data/mods/" + id), parent = new File(version, "data/mods/" + id); mkdir(parent);
            if (add) parts = mergeStaged(stage, staged, parent, parts);
            synchronized (POINTER_LOCK) {
                if (!active(context, id).equals(version)) throw new IOException("The game changed while importing. Select it again.");
                swapParts(staged, parent, parts, dropOld, MOVE, uncertain);
            }
            return id;
        } finally { if (!uncertain[0]) remove(stage); }
    }
    static String[] mergeStaged(File stage, File staged, File parent, String[] parts) throws IOException {
        List<String> swap = new ArrayList<>();
        for (String part : parts) {
            File fresh = new File(staged, part), old = new File(parent, part);
            if (!fresh.exists()) continue;
            if (fresh.isDirectory() && old.isDirectory()) {
                File merged = new File(stage, "merged/" + part);
                copyTree(old, merged); mergeTree(fresh, merged); remove(fresh);
                Files.move(merged.toPath(), fresh.toPath());
            }
            swap.add(part);
        }
        return swap.toArray(new String[0]);
    }
    interface Mover { void move(File from, File to) throws IOException; }
    static final Mover MOVE = (from, to) -> Files.move(from.toPath(), to.toPath(), StandardCopyOption.ATOMIC_MOVE);
    private static final class Swap { File target, backup, pack; boolean moved, installed; }
    /* On any failure every swapped part is put back; old parts are deleted only once all have swapped. */
    static void swapParts(File staged, File parent, String[] parts, boolean dropOld, Mover move, boolean[] uncertain) throws IOException {
        List<Swap> done = new ArrayList<>();
        try {
            for (String part : parts) {
                Swap swap = new Swap(); swap.pack = new File(staged, part); swap.target = new File(parent, part);
                swap.backup = new File(parent, part + ".previous-" + UUID.randomUUID()); done.add(swap);
                if (swap.target.exists()) { move.move(swap.target, swap.backup); swap.moved = true; }
                if (swap.pack.exists()) { move.move(swap.pack, swap.target); swap.installed = true; }
            }
        } catch (Exception e) {
            for (int i = done.size() - 1; i >= 0; i--) {
                Swap swap = done.get(i);
                try {
                    if (swap.installed) move.move(swap.target, swap.pack);
                    if (swap.moved) move.move(swap.backup, swap.target);
                } catch (Exception restore) { uncertain[0] = true; e.addSuppressed(restore); }
            }
            throw e;
        }
        if (dropOld) for (Swap swap : done) if (swap.moved) remove(swap.backup);
    }
    static String sha256(File file) throws IOException {
        try (InputStream in = Files.newInputStream(file.toPath())) { return sha256(in); }
    }
    private static String sha256(InputStream in) throws IOException {
        MessageDigest digest;
        try { digest = MessageDigest.getInstance("SHA-256"); } catch (java.security.NoSuchAlgorithmException e) { throw new IllegalStateException(e); }
        byte[] buffer = new byte[65536]; int n;
        while ((n = in.read(buffer)) > 0) digest.update(buffer, 0, n);
        StringBuilder hex = new StringBuilder();
        for (byte value : digest.digest()) hex.append(String.format(Locale.ROOT, "%02x", value));
        return hex.toString();
    }
    static String identity(String what, String hash) {
        return "SHA-256 of " + what + ":\n" + hash.substring(0, 32) + "\n" + hash.substring(32)
                + "\n\nThis hash identifies the build. If you imported the library, compare it with the hash published by its author. "
                + "Imported native code runs inside Zakuroishi with the same access to its files and saves, so only keep builds you trust.";
    }
    static String codeReport(File code) throws IOException {
        NativeLibrary.Info info;
        try (SeekableByteChannel channel = Files.newByteChannel(code.toPath())) { info = NativeLibrary.inspect(channel); }
        if (info.fastMemory) return "For low-performance mode. Turn it on in this game's Performance settings.\n\n" + identity("title.so", sha256(code));
        String note = info.outdated() ? "This title.so was made by an older generator (generation " + info.generation + ", current " + NativeLibrary.GENERATION
                + "). It runs, but rebuild it with zakuro-build-title for better performance.\n\n" : "";
        return note + identity("title.so", sha256(code));
    }
    static final String OWN_COPY = "Zakuroishi keeps its own copy of the game, so it no longer needs the files you added it from.";
    private static final String BUILT_CODE = "title(-low)?\\.so(\\.previous-[0-9a-f-]{36})?|mods\\.so|" + java.util.regex.Pattern.quote(GameSettings.MODS_BUILT);
    static void dropSuperseded(File filesDir, String id, File old, File fresh) throws IOException {
        SaveExport.waitAside(id);
        try (SaveArchive.Guard held = SaveArchive.lock(filesDir, id)) {
            synchronized (POINTER_LOCK) {
                File imports = new File(filesDir.getCanonicalFile(), "imports");
                Map<String, String> named = StorageUse.referenced(imports);
                if (!id.equals(named.get(fresh.getName())) || named.containsKey(old.getName())) return;
                if (!importFolder(imports, old) || !importFolder(imports, fresh) || StorageUse.holdsSaves(old)) return;
                if (!plainDir(new File(fresh, "game")) || !plainFile(new File(fresh, "game/game.3ds"))) return;
                File rom = new File(old, "game/game.3ds");
                if (plainDir(rom.getParentFile()) && plainFile(rom)) Files.delete(rom.toPath());
                File code = new File(old, "code");
                if (plainDir(code)) {
                    boolean replaced = true;
                    for (String library : new String[]{"title.so", "title-low.so"})
                        if (plainFile(new File(code, library)) && !plainFile(new File(fresh, "code/" + library))) replaced = false;
                    File[] files = replaced ? code.listFiles() : null;
                    if (files != null) for (File file : files)
                        if (file.getName().matches(BUILT_CODE) && plainFile(file)) Files.delete(file.toPath());
                }
                if (nothingElse(old, fresh, id)) remove(old);
            }
        }
    }
    static void dropPreviousCode(File code, String name) throws IOException {
        if (!plainDir(code) || !plainFile(new File(code, name))) return;
        File[] files = code.listFiles();
        if (files != null) for (File file : files)
            if (file.getName().matches(java.util.regex.Pattern.quote(name) + "\\.previous-[0-9a-f-]{36}") && plainFile(file)) Files.delete(file.toPath());
    }
    private static boolean plainDir(File dir) { return Files.isDirectory(dir.toPath(), java.nio.file.LinkOption.NOFOLLOW_LINKS); }
    private static boolean plainFile(File file) { return Files.isRegularFile(file.toPath(), java.nio.file.LinkOption.NOFOLLOW_LINKS); }
    private static boolean importFolder(File imports, File dir) throws IOException {
        return dir.getName().matches("[0-9a-f-]{36}") && plainDir(dir) && dir.getCanonicalFile().equals(new File(imports, dir.getName()));
    }
    private static boolean nothingElse(File old, File fresh, String id) throws IOException {
        boolean[] only = {true};
        java.nio.file.Path root = old.toPath();
        Files.walkFileTree(root, new java.nio.file.SimpleFileVisitor<java.nio.file.Path>() {
            @Override public java.nio.file.FileVisitResult visitFile(java.nio.file.Path path, java.nio.file.attribute.BasicFileAttributes attrs) {
                String name = root.relativize(path).toString().replace(File.separatorChar, '/');
                File copy = new File(fresh, name);
                boolean spare = name.equals("display-name.txt")
                    || name.equals("data/user") && attrs.isSymbolicLink()
                    || ShaderScan.owns(name) && attrs.isRegularFile()
                    || name.equals("data/cheats/" + id + ".txt") && attrs.isRegularFile() && plainFile(copy) && sameBytes(path.toFile(), copy);
                if (!spare) only[0] = false;
                return java.nio.file.FileVisitResult.CONTINUE;
            }
        });
        return only[0];
    }
    private static boolean sameBytes(File one, File other) {
        try { return one.length() == other.length() && sha256(one).equals(sha256(other)); } catch (IOException unsure) { return false; }
    }
    static SortedSet<String> importedIds(File filesDir) {
        File[] files = new File(filesDir, "imports").listFiles(); SortedSet<String> found = new TreeSet<>();
        if (files != null) for (File file : files) if (file.getName().matches("[0-9A-F]{16}\\.active(\\.bak)?")) found.add(file.getName().substring(0, 16));
        return found;
    }
    static final String UNFINISHED = ".unfinished";
    static List<File> unfinished(File filesDir) throws IOException {
        File imports = new File(filesDir, "imports");
        File[] files = imports.listFiles();
        Set<String> live = new HashSet<>(); List<File> found = new ArrayList<>(), marked = new ArrayList<>();
        marked.add(new File(filesDir, "device-build")); marked.add(new File(filesDir, "device-build-low"));
        if (files != null) for (File file : files) {
            if (file.getName().matches("[0-9a-f-]{36}")) marked.add(file);
            if (!file.getName().matches("[0-9A-F]{16}\\.active(\\.bak)?")) continue;
            if (!file.isFile() || file.length() > 128) throw new IOException("Unreadable import pointer");
            String target = new String(Files.readAllBytes(file.toPath()), java.nio.charset.StandardCharsets.UTF_8);
            if (!target.matches("[0-9a-f-]{36}")) throw new IOException("Unreadable import pointer");
            live.add(target);
        }
        for (File dir : marked) if (!live.contains(dir.getName()) && !Files.isSymbolicLink(dir.toPath())
                && Files.isRegularFile(new File(dir, UNFINISHED).toPath(), java.nio.file.LinkOption.NOFOLLOW_LINKS) && !StorageUse.holdsSaves(dir)) found.add(dir);
        return found;
    }
    /* Call only while no import or build runs. */
    static void sweep(File filesDir) {
        List<File> left = unfinishedAddons(filesDir);
        try { left.addAll(unfinished(filesDir)); } catch (IOException unsure) { }
        new Thread(() -> { synchronized (GameImport.class) { GameStorage.sweep(filesDir); left.forEach(GameImport::remove); } }, "sweep").start();
    }
    static void remove(File file) {
        if (file.isDirectory() && !Files.isSymbolicLink(file.toPath())) {
            File mark = new File(file, UNFINISHED);
            File[] files = file.listFiles(); if (files != null) for (File child : files) if (!child.equals(mark)) remove(child);
            String[] left = file.list();
            if (left != null && left.length == 1) mark.delete();
        }
        file.delete();
    }
    static File active(android.content.Context context, String id) throws IOException {
        File imports = new File(context.getFilesDir(), "imports");
        android.util.AtomicFile pointer = new android.util.AtomicFile(new File(imports, id + ".active"));
        String name;
        synchronized (POINTER_LOCK) {
            try (InputStream in = pointer.openRead()) {
                byte[] bytes = new byte[128]; int n = in.read(bytes);
                if (n < 1 || in.read() != -1) throw new IOException("Invalid import pointer");
                name = new String(bytes, 0, n, java.nio.charset.StandardCharsets.UTF_8);
            }
        }
        if (!name.matches("[0-9a-f-]{36}")) throw new IOException("Invalid import pointer");
        File version = child(imports, name);
        File library = new File(version, "code/title.so");
        if (!new File(version, "game/game.3ds").isFile() || (library.exists() && !arm64(library)))
            throw new IOException("Imported files are missing; import this game again");
        return version;
    }
}
