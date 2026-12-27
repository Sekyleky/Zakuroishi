package io.github.zakuro.android;

import java.io.*;
import java.nio.charset.StandardCharsets;
import java.nio.file.*;
import java.util.*;
import java.util.zip.*;

/** Mods added from ZIPs: the layouts taken, every safety rule (one hostile ZIP each, built here) and the list. */
public final class ModArchiveCheck {
    private static final String ID = "0004000000055D00", OTHER = "0004000000030800";
    private static Path top, mods;
    private static int stages;

    public static void main(String[] args) throws Exception {
        top = Files.createTempDirectory("zakuro-mod-zip-");
        mods = top.resolve("mods");
        try { layouts(); hostile(); installs(); origins(); spots(); } finally { SaveArchive.deleteTree(top); }
        System.out.println("Mod archive checks passed");
    }

    private static void layout(String want, String... files) throws Exception {
        String got = new TreeSet<>(ModArchive.layout(Arrays.asList(files), ID).values()).toString();
        if (!got.equals(want)) throw new AssertionError(Arrays.toString(files) + ": " + got + " instead of " + want);
    }

    private static void refused(String part, String... files) throws Exception {
        try { layout("?", files); }
        catch (IOException e) { check(e.getMessage().contains(part), e.getMessage()); return; }
        throw new AssertionError("Accepted " + Arrays.toString(files));
    }

    private static void layouts() throws Exception {
        layout("[romfs/a/b.bin]", "romfs/a/b.bin", "readme.txt");
        layout("[code.ips, romfs/A.bin]", "Cool Mod/RomFS/A.bin", "Cool Mod/exefs/Code.IPS", "Cool Mod/preview.png");
        layout("[romfs_ext/a.ips]", ID + "/romfs_ext/a.ips");
        layout("[exheader.bin, romfs/x]", "Mod/luma/titles/" + ID + "/romfs/x", "Mod/luma/titles/" + ID + "/exheader.bin",
                "Mod/luma/titles/" + OTHER + "/romfs/y");
        layout("[code.bps]", "code.bps");
        layout("[code.bin]", "wrap/exefs/code.bin", "wrap/exefs/banner.bin");
        layout("[textures/pack.json, textures/ui/tex1_8x8_1_12.png]", "My Pack/pack.json", "My Pack/ui/tex1_8x8_1_12.png", "My Pack/notes.txt");
        layout("[textures/a/tex1_1.png, textures/b/tex1_2.png]", "load/textures/" + ID + "/a/tex1_1.png", "load/textures/" + ID + "/b/tex1_2.png");
        layout("[romfs/x, textures/tex1_1.png]", "M/romfs/x", "M/textures/tex1_1.png");
        refused("No mod found", "readme.txt", "photo.png");
        refused("No mod found", "plugin.3gx", "cheats/code.txt");
        refused("other games", OTHER + "/romfs/a");
        refused("Several mods", "A/romfs/a", "B/romfs/a");
        refused("twice", "code.ips", "exefs/code.ips");
        refused("twice", "romfs/a", "romfs/A");
    }

    /** name, bytes pairs; a name ending in / is a folder. */
    private static File zip(String... entries) throws IOException {
        File file = Files.createTempFile(top, "mod", ".zip").toFile();
        try (ZipOutputStream out = new ZipOutputStream(new FileOutputStream(file))) {
            for (int i = 0; i < entries.length; i += 2) {
                out.putNextEntry(new ZipEntry(entries[i]));
                out.write(entries[i + 1].getBytes(StandardCharsets.UTF_8));
                out.closeEntry();
            }
        }
        return file;
    }

    private static File install(File archive, String name, long free) throws IOException {
        Path stage = Files.createDirectory(top.resolve("stage" + stages++));
        try { return ModArchive.install(archive, stage.toFile(), mods.toFile(), ID, name, ModArchive.Origin.NONE, free); }
        finally { SaveArchive.deleteTree(stage); }
    }

    private static void rejected(String rule, File archive) throws Exception {
        try { install(archive, "bad", 1L << 40); }
        catch (IOException e) {
            check(!Files.exists(mods) || mods.toFile().list().length == 0, rule + " left something installed");
            return;
        }
        throw new AssertionError("Installed: " + rule);
    }

    /** Overwrites a field of the first central directory entry. */
    private static File patched(File archive, int offset, long value, int bytes) throws IOException {
        byte[] data = Files.readAllBytes(archive.toPath());
        for (int i = 0; i + 4 <= data.length; i++)
            if (data[i] == 0x50 && data[i + 1] == 0x4b && data[i + 2] == 1 && data[i + 3] == 2) {
                for (int b = 0; b < bytes; b++) data[i + offset + b] = (byte)(value >>> (8 * b));
                Files.write(archive.toPath(), data);
                return archive;
            }
        throw new AssertionError("no central entry");
    }

    private static void hostile() throws Exception {
        // every name sits beside a good file, so only the rule under test can refuse it
        for (String name : new String[]{"/romfs/abs", "romfs/../../escape", "..\\romfs\\up", "romfs\\..\\..\\up", "C:/romfs/drive", "romfs/C:x",
                "romfs/nul\0x", "romfs//empty", "romfs/dot.", "romfs/con", "\\\\server\\share"})
            rejected(name.replace("\0", "NUL"), zip("romfs/good", "g", name, "x"));
        rejected("symlink", patched(patched(zip("romfs/link", "/etc"), 4, 0x0314, 2), 38, 0120777L << 16, 4));
        rejected("single file size", patched(zip("romfs/big", "x"), 24, ModArchive.MAX_FILE + 1, 4));
        rejected("size mismatch (bomb)", patched(zip("romfs/bomb", new String(new char[100000])), 24, 1, 4));
        File two = zip("romfs/a", "1", "romfs/b", "2");
        try { SaveArchive.entries(two.toPath(), 1, 10, 10); throw new AssertionError("entry count"); } catch (IOException expected) { }
        try { SaveArchive.entries(two.toPath(), 10, 10, 1); throw new AssertionError("total size"); } catch (IOException expected) { }
        try { install(zip("romfs/a", "1"), "full", ModArchive.MARGIN); throw new AssertionError("free space"); }
        catch (IOException e) { check(e.getMessage().contains("free space"), e.getMessage()); }
        try { install(patched(zip("romfs/a", "1"), 10, 9, 2), "d64", 1L << 40); throw new AssertionError("deflate64"); }
        catch (IOException e) { check(e.getMessage().contains("Deflate64"), e.getMessage()); }
        rejected("not a ZIP", Files.write(top.resolve("x.zip"), "7z".getBytes()).toFile());
        rejected("unknown layout", zip("readme.txt", "x"));
        check(!Files.exists(top.resolve("escape")), "escaped");
    }

    private static String read(File mod, String path) throws IOException {
        return new String(Files.readAllBytes(mod.toPath().resolve(path)), StandardCharsets.UTF_8);
    }

    private static void installs() throws Exception {
        File plain = install(zip("romfs/", "", "romfs/a.bin", "one", "__MACOSX/romfs/a.bin", "junk", "romfs/.DS_Store", "junk",
                "romfs/Thumbs.db", "junk"), "Zed.zip", 1L << 40);
        check(plain.getName().equals("Zed") && read(plain, "romfs/a.bin").equals("one"), "plain zip");
        check(new File(plain, "romfs").list().length == 1, "junk kept");
        File wrapped = install(zip("Wrap/romfs/b.bin", "two", "Wrap/exefs/code.ips", "PATCHEOF"), "Alpha.zip", 1L << 40);
        check(read(wrapped, "romfs/b.bin").equals("two") && read(wrapped, "code.ips").equals("PATCHEOF"), "wrapper zip");
        File again = install(zip("romfs/a.bin", "new"), "zed.ZIP", 1L << 40);
        check(again.getName().equals("zed 2") && read(again, "romfs/a.bin").equals("new") && read(plain, "romfs/a.bin").equals("one"), "re-install");
        check(ModArchive.folderName(mods.toFile(), "romfs.zip").equals("Mod romfs"), "reserved name");
        check(ModArchive.folderName(mods.toFile(), "../..\\x:y").indexOf('/') < 0, "unsafe name");
        for (String name : new String[]{null, "", " .. ", "con", "textures", ".hidden", "a.previous-1", "code.ips"}) {
            String folder = ModArchive.folderName(mods.toFile(), name);
            check(ModArchive.modName(folder), name + " -> " + folder);
            SaveArchive.validateParts(folder);
        }

        Files.createDirectories(mods.resolve("romfs"));
        Files.createDirectories(mods.resolve("textures"));
        List<ModArchive.Mod> list = ModArchive.list(mods.toFile());
        check(list.size() == 3 && list.get(0).name.equals("Alpha") && list.get(1).name.equals("Zed") && list.get(2).name.equals("zed 2"), "order");
        check(list.get(0).code && !list.get(1).code && list.get(1).bytes > 3 && list.get(1).source == null && list.get(0).on, "details");
        ModArchive.setOn(wrapped, false);
        check(!ModArchive.list(mods.toFile()).get(0).on && new File(wrapped, "off").isFile(), "off");
        ModArchive.setOn(wrapped, true);
        check(ModArchive.list(mods.toFile()).get(0).on, "on");
        File pack = install(zip("tex1_8x8_1_12.png", "png"), "Pack.zip", 1L << 40);
        check(ModArchive.textured(mods.toFile()), "textured");
        ModArchive.setOn(pack, false);
        check(!ModArchive.textured(mods.toFile()), "textured off");
        ModArchive.delete(plain);
        check(!plain.exists() && ModArchive.list(mods.toFile()).size() == 3 && mods.toFile().list().length == 5, "delete");
    }

    /** Changing a mod drops the game's kept spot, and while a game holds its saves nothing changes. */
    private static void spots() throws Exception {
        File files = Files.createTempDirectory("mod-spots").toFile(); String id = "0004000000123400";
        try {
            Path spot = files.toPath().resolve("imports/01234567-89ab-cdef-0123-456789abcdef/data/states/" + id + "/resume.state");
            File mod = new File(files, "mod"); Files.createDirectories(spot.getParent()); Files.createDirectory(mod.toPath());
            Files.write(spot, new byte[1]); GameImport.switchMod(files, id, mod, false); check(!Files.exists(spot) && new File(mod, "off").isFile(), "spot after switching");
            Files.write(spot, new byte[1]);
            try (SaveArchive.Guard playing = SaveArchive.lock(files, id)) {
                boolean stopped = false;
                try { GameImport.deleteMod(files, id, mod); } catch (java.io.IOException inUse) { stopped = true; }
                check(stopped && mod.isDirectory() && Files.exists(spot), "nothing changes under a running game");
            }
            GameImport.deleteMod(files, id, mod); check(!Files.exists(spot) && !mod.exists(), "spot after deleting");
            // what a killed update import left goes at the next start, the add-ons stay
            Path addons = files.toPath().resolve("addons/" + id); Files.createDirectories(addons);
            Files.write(addons.resolve(".import-1"), new byte[1]); Files.write(addons.resolve("update.cia"), new byte[1]);
            GameImport.sweep(files);
            for (int i = 0; i < 200 && Files.exists(addons.resolve(".import-1")); i++) Thread.sleep(10);
            check(!Files.exists(addons.resolve(".import-1")) && Files.exists(addons.resolve("update.cia")), "stale import swept");
        } finally { SaveArchive.deleteTree(files.toPath()); }
    }

    /** The downloader's path: size and MD5 checked before unpacking, source and version kept with the mod. */
    private static void origins() throws Exception {
        File out = top.resolve("got.zip").toFile();
        byte[] bytes = "abc".getBytes(StandardCharsets.UTF_8);
        String md5 = "900150983cd24fb0d6963f7d28e17f72";
        ModArchive.receive(new ByteArrayInputStream(bytes), out, 10, new ModArchive.Origin(3, md5.toUpperCase(Locale.ROOT), null, null));
        check(out.length() == 3, "received");
        for (ModArchive.Origin wrong : new ModArchive.Origin[]{new ModArchive.Origin(4, null, null, null), new ModArchive.Origin(-1, md5.replace('9', '8'), null, null)})
            try { ModArchive.receive(new ByteArrayInputStream(bytes), out, 10, wrong); throw new AssertionError("accepted a damaged file"); }
            catch (IOException e) { check(e.getMessage().contains("damaged"), e.getMessage()); }
        try { ModArchive.receive(new ByteArrayInputStream(bytes), out, 2, ModArchive.Origin.NONE); throw new AssertionError("limit"); }
        catch (IOException expected) { }
        Path stage = Files.createDirectory(top.resolve("stage" + stages++));
        ModArchive.install(zip("romfs/a", "1", "mod.properties", "source=hostile"), stage.toFile(), mods.toFile(), ID, "Named: one",
                new ModArchive.Origin(-1, null, "mod/42", "1.2"), 1L << 40);
        ModArchive.Mod mod = ModArchive.list(mods.toFile()).stream().filter(m -> m.name.startsWith("Named")).findFirst().get();
        check("mod/42".equals(mod.source) && "1.2".equals(mod.version), "origin kept");
    }

    private static void check(boolean ok, String what) {
        if (!ok) throw new AssertionError(what);
    }
}
