package io.github.zakuro.android;

import java.io.*;
import java.nio.file.Files;

public final class GameImportCheck {
    interface Attempt { void run() throws Exception; }
    static void rejects(Attempt attempt) throws Exception {
        try { attempt.run(); } catch (IOException expected) { return; }
        throw new AssertionError("Invalid input accepted");
    }
    static void require(boolean ok) { if (!ok) throw new AssertionError(); }
    static void put32(byte[] bytes, int at, long value) {
        for (int i = 0; i < 4; i++) bytes[at + i] = (byte) (value >>> (8 * i));
    }
    static void putText(byte[] bytes, int at, String text) {
        byte[] encoded = text.getBytes(java.nio.charset.StandardCharsets.UTF_16LE);
        System.arraycopy(encoded, 0, bytes, at, encoded.length);
    }
    static byte[] smdhRom(boolean cartridge, String longTitle, String shortTitle) {
        int base = cartridge ? 512 : 0;
        byte[] bytes = new byte[base + 4096];
        if (cartridge) {
            System.arraycopy(new byte[]{'N','C','S','D'}, 0, bytes, 0x100, 4);
            put32(bytes, 0x104, 9); put32(bytes, 0x120, 1); put32(bytes, 0x124, 8);
        }
        System.arraycopy(new byte[]{'N','C','C','H'}, 0, bytes, base + 0x100, 4);
        put32(bytes, base + 0x104, 8); bytes[base + 0x18f] = 4;
        put32(bytes, base + 0x1a0, 1); put32(bytes, base + 0x1a4, 6);
        int entry = base + 512 + 3 * 16;
        System.arraycopy(new byte[]{'i','c','o','n'}, 0, bytes, entry, 4);
        put32(bytes, entry + 8, 0x80); put32(bytes, entry + 12, 0x388);
        int icon = base + 1024 + 0x80;
        System.arraycopy(new byte[]{'S','M','D','H'}, 0, bytes, icon, 4);
        putText(bytes, icon + 0x288, longTitle); putText(bytes, icon + 0x208, shortTitle);
        return bytes;
    }
    static void checkSmdh(File dir, String id) throws Exception {
        File rom = new File(dir, "smdh-game.3ds");
        byte[] ncch = smdhRom(false, "Pokémon\nUltra Moon", "Short title");
        Files.write(rom.toPath(), ncch);
        require(GameMetadata.romTitle(rom).equals("Pokémon Ultra Moon"));
        require(GameMetadata.choose(rom, "Folder title", id).equals("Pokémon Ultra Moon"));
        byte[] ncsd = smdhRom(true, "Mario Kart 7", "Short title");
        Files.write(rom.toPath(), ncsd);
        require(GameMetadata.romTitle(rom).equals("Mario Kart 7"));
        Files.write(rom.toPath(), smdhRom(false, "", "English short"));
        require(GameMetadata.romTitle(rom).equals("English short"));
        for (int at : new int[]{0x104, 0x1a0, 0x1a4, 512 + 3 * 16 + 8, 512 + 3 * 16 + 12}) {
            byte[] invalid = ncch.clone(); put32(invalid, at, 0xffffffffL);
            Files.write(rom.toPath(), invalid); require(GameMetadata.romTitle(rom).isEmpty());
        }
        for (int at : new int[]{0x120, 0x124}) {
            byte[] invalid = ncsd.clone(); put32(invalid, at, 0xffffffffL);
            Files.write(rom.toPath(), invalid); require(GameMetadata.romTitle(rom).isEmpty());
        }
        for (int length : new int[]{0, 511, 512, 1023, 0x807}) {
            Files.write(rom.toPath(), java.util.Arrays.copyOf(ncch, length));
            require(GameMetadata.romTitle(rom).isEmpty());
        }
        for (int at : new int[]{0x100, 0x18f, 512 + 3 * 16 + 4, 1024 + 0x80}) {
            byte[] invalid = ncch.clone(); invalid[at] ^= 4;
            Files.write(rom.toPath(), invalid); require(GameMetadata.romTitle(rom).isEmpty());
        }
        Files.write(rom.toPath(), new byte[10]);
        require(GameMetadata.choose(rom, "Folder title", id).equals("smdh-game"));
        File version = new File(dir, "legacy-version");
        File game = new File(version, "game/game.3ds"); GameImport.mkdir(game.getParentFile());
        Files.write(game.toPath(), ncsd);
        require(GameMetadata.name(version, id).equals("Mario Kart 7"));
        require(!new File(version, "display-name.txt").exists());
        GameMetadata.store(version, "Stored title");
        require(GameMetadata.name(version, id).equals("Stored title"));
    }
    static void write(File file, String text) throws IOException {
        file.getParentFile().mkdirs(); Files.write(file.toPath(), text.getBytes(java.nio.charset.StandardCharsets.UTF_8));
    }
    static String snapshot(File root) throws IOException {
        java.util.List<String> names = new java.util.ArrayList<>();
        try (java.util.stream.Stream<java.nio.file.Path> walk = Files.walk(root.toPath())) {
            walk.forEach(path -> names.add(root.toPath().relativize(path) + (Files.isRegularFile(path) ? "=" + path.toFile().length() : "")));
        }
        java.util.Collections.sort(names); return String.join("|", names);
    }
    static void checkSwap(File dir) throws Exception {
        String[] parts = {"romfs", "romfs_ext", "code.ips"};
        for (int fail = 1; fail <= 5; fail++) {
            File work = new File(dir, "swap" + fail), staged = new File(work, "staged"), parent = new File(work, "mods");
            write(new File(staged, "romfs/new.bin"), "new romfs"); write(new File(staged, "romfs_ext/new.bin"), "new ext");
            write(new File(parent, "romfs/old.bin"), "old romfs"); write(new File(parent, "romfs_ext/old.bin"), "old ext"); write(new File(parent, "code.ips"), "old ips");
            String before = snapshot(work);
            int[] calls = {0}; final int failAt = fail;
            GameImport.Mover failing = (from, to) -> { if (++calls[0] == failAt) throw new IOException("injected"); GameImport.MOVE.move(from, to); };
            boolean[] uncertain = {false};
            try { GameImport.swapParts(staged, parent, parts, true, failing, uncertain); throw new AssertionError("swap " + failAt + " should fail"); }
            catch (IOException expected) { require(expected.getMessage().equals("injected")); }
            require(!uncertain[0]);
            require(snapshot(work).equals(before));
        }
        File work = new File(dir, "swap-ok"), staged = new File(work, "staged"), parent = new File(work, "mods");
        write(new File(staged, "romfs/new.bin"), "new romfs"); write(new File(parent, "romfs/old.bin"), "old romfs"); write(new File(parent, "code.ips"), "old ips");
        GameImport.swapParts(staged, parent, parts, true, GameImport.MOVE, new boolean[1]);
        require(new File(parent, "romfs/new.bin").isFile() && !new File(parent, "romfs/old.bin").exists() && !new File(parent, "code.ips").exists());
        require(java.util.Arrays.stream(parent.list()).noneMatch(n -> n.contains(".previous-")));
        File keep = new File(dir, "swap-keep"); write(new File(keep, "staged/textures/a.png"), "n"); write(new File(keep, "mods/textures/b.png"), "o");
        GameImport.swapParts(new File(keep, "staged"), new File(keep, "mods"), new String[]{"textures"}, false, GameImport.MOVE, new boolean[1]);
        require(java.util.Arrays.stream(new File(keep, "mods").list()).anyMatch(n -> n.startsWith("textures.previous-")));
        File bad = new File(dir, "swap-bad"); write(new File(bad, "staged/romfs/n"), "n"); write(new File(bad, "mods/romfs/o"), "o"); write(new File(bad, "staged/romfs_ext/n"), "n");
        int[] n = {0}; boolean[] uncertain = {false};
        try {
            GameImport.swapParts(new File(bad, "staged"), new File(bad, "mods"), new String[]{"romfs", "romfs_ext"}, true,
                    (from, to) -> { if (++n[0] >= 3) throw new IOException("injected"); GameImport.MOVE.move(from, to); }, uncertain);
            throw new AssertionError();
        } catch (IOException expected) { require(uncertain[0]); }
    }
    static void checkAddMods(File dir) throws Exception {
        File version = new File(dir, "mod-parts"), mods = GameImport.modsDir(version, "00040000001B5100");
        write(new File(mods, "romfs/a.bin"), "a"); write(new File(mods, "code.ips"), "ips"); write(new File(mods, "textures/t.png"), "t");
        require(GameImport.modParts(version, "00040000001B5100").equals(java.util.Arrays.asList("romfs", "code.ips")));
        GameImport.dropModParts(mods, "code.ips");
        require(GameImport.modParts(version, "00040000001B5100").equals(java.util.Arrays.asList("romfs")) && new File(mods, "textures/t.png").isFile());
        require(mods.list().length == 2);
        rejects(() -> GameImport.dropModParts(mods, "textures")); rejects(() -> GameImport.dropModParts(mods, "../x"));
        require(GameImport.modPartLabel("code.bps").equals("Code patch (code.bps)") && GameImport.modPartLabel("romfs").startsWith("Game data"));
        File work = new File(dir, "add"), stage = new File(work, "stage"), staged = new File(stage, "mods"), parent = new File(work, "mods");
        write(new File(parent, "romfs/Data/old.bin"), "old"); write(new File(parent, "romfs/Data/both.bin"), "old"); write(new File(parent, "code.ips"), "ips");
        write(new File(parent, "romfs_ext/x.ips"), "ext");
        write(new File(staged, "romfs/data/BOTH.bin"), "new"); write(new File(staged, "romfs/data/new.bin"), "new");
        String before = snapshot(parent);
        String[] parts = GameImport.mergeStaged(stage, staged, parent, GameImport.MOD_PARTS);
        require(java.util.Arrays.equals(parts, new String[]{"romfs"}));
        require(snapshot(parent).equals(before));
        GameImport.swapParts(staged, parent, parts, true, GameImport.MOVE, new boolean[1]);
        File data = new File(parent, "romfs/Data");
        require(data.isDirectory() && new File(data, "old.bin").isFile() && new File(data, "new.bin").isFile());
        require(java.util.Arrays.asList(data.list()).contains("BOTH.bin") && !java.util.Arrays.asList(data.list()).contains("both.bin"));
        require(new File(parent, "code.ips").isFile() && new File(parent, "romfs_ext/x.ips").isFile());
        write(new File(parent, "textures/a.png"), "png");
        GameImport.swapParts(new File(parent, ".none"), parent, GameImport.MOD_PARTS, true, GameImport.MOVE, new boolean[1]);
        File v = new File(work, "v"); require(!GameImport.hasMods(v, "ID")); write(new File(v, "data/mods/ID/exheader.bin"), "x"); require(GameImport.hasMods(v, "ID"));
        require(new File(parent, "textures/a.png").isFile() && !new File(parent, "romfs").exists() && !new File(parent, "code.ips").exists());
        require(java.util.Arrays.stream(parent.list()).noneMatch(n -> n.contains(".previous-")));
    }
    static void checkStorage(File dir) throws Exception {
        File files = new File(dir, "storage-files"), imports = new File(files, "imports"), saves = new File(files, "savedata/00040000001B5100");
        String active = "11111111-1111-1111-1111-111111111111", old = "22222222-2222-2222-2222-222222222222", holds = "33333333-3333-3333-3333-333333333333",
                staging = "44444444-4444-4444-4444-444444444444", link = "55555555-5555-5555-5555-555555555555", u1 = "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa",
                u2 = "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb", u3 = "cccccccc-cccc-cccc-cccc-cccccccccccc";
        String mods = "/data/mods/00040000001B5100/";
        write(new File(saves, "user/save.bin"), "SAVE"); write(new File(saves, "user.previous/save.bin"), "SAVE0"); write(new File(saves, "user.retired-" + u1 + "/save.bin"), "SAVE1");
        write(new File(saves, "save-stage-x/user/save.bin"), "SAVE2"); write(new File(saves, "code/title.so.previous-" + u1), "bait");
        write(new File(imports, "00040000001B5100.active"), active);
        write(new File(imports, active + "/code/title.so"), "so"); write(new File(imports, active + "/code/title.so.previous-" + u1), "oldso");
        write(new File(imports, active + "/code/title.so.previous-nope"), "x"); write(new File(imports, active + "/code/title.so.bak"), "x");
        write(new File(imports, active + mods + "textures.previous-" + u2 + "/a.png"), "png");
        write(new File(imports, active + mods + "romfs.previous-" + u3 + "/a.bin"), "bin");
        write(new File(imports, active + mods + "textures/a.png"), "live");
        write(new File(imports, active + "/data/states/00040000001B5100/0.state"), "state");
        write(new File(imports, old + "/code/title.so"), "so"); write(new File(imports, old + "/data/states/00040000001B5100/0.state"), "state");
        write(new File(imports, holds + "/data/user/real.sav"), "REAL SAVE");
        write(new File(imports, "not-a-uuid/x"), "x");
        write(new File(files, "component-imports/" + staging + "/data/mods/x"), "stage");
        boolean links = true;
        try {
            Files.createSymbolicLink(new File(imports, old + "/data/user").toPath(), new File(saves, "user").toPath());
            Files.createSymbolicLink(new File(imports, active + "/data/user").toPath(), new File(saves, "user").toPath());
            Files.createSymbolicLink(new File(imports, link).toPath(), new File(files, "savedata").toPath());
        } catch (UnsupportedOperationException | IOException | SecurityException e) { links = false; System.out.println("(symlinks unavailable here; symlink cases skipped)"); }
        write(new File(files, "addons/00040000001B5100/update.cia"), "cia"); new File(files, "addons/0004000000AAAA00").mkdirs();
        String savesBefore = snapshot(new File(files, "savedata"));
        java.util.Set<String> listed = new java.util.TreeSet<>();
        for (StorageDialog.Item item : StorageDialog.scan(files)) listed.add(files.getCanonicalFile().toPath().relativize(item.file.toPath()).toString().replace('\\', '/'));
        java.util.Set<String> expected = new java.util.TreeSet<>(java.util.Arrays.asList(
                "imports/" + old, "imports/" + active + "/code/title.so.previous-" + u1,
                "imports/" + active + mods + "textures.previous-" + u2, "imports/" + active + mods + "romfs.previous-" + u3,
                "component-imports/" + staging, "addons/00040000001B5100"));
        require(listed.equals(expected));
        for (String path : listed) require(!path.startsWith("savedata") && !path.contains("/data/user") && !path.contains("user.") && !path.contains("/states"));
        for (StorageDialog.Item item : StorageDialog.scan(files)) if (item.file.getName().equals(old)) require(item.warning != null && item.warning.contains("quick save states") && item.bytes > 0);
        for (File refused : new File[]{new File(imports, active), new File(imports, active + "/code/title.so"), new File(imports, active + mods + "textures"),
                new File(files, "savedata"), saves, new File(saves, "user"), new File(saves, "code/title.so.previous-" + u1), new File(imports, holds), new File(imports, link), new File(imports, "not-a-uuid")}) {
            try { StorageDialog.delete(files, refused, () -> null); throw new AssertionError("Deleted " + refused); } catch (IOException expectedRefusal) { }
        }
        require(snapshot(new File(files, "savedata")).equals(savesBefore) && new File(imports, active + "/code/title.so").isFile() && new File(imports, holds + "/data/user/real.sav").isFile());
        try { StorageDialog.delete(files, new File(files.getCanonicalFile(), "imports/" + old), () -> "A game is open."); throw new AssertionError("Deleted while blocked"); }
        catch (IOException expectedRefusal) { require(expectedRefusal.getMessage().equals("A game is open.")); }
        require(new File(imports, old).isDirectory());
        for (String path : expected) StorageDialog.delete(files, new File(files.getCanonicalFile(), path), () -> null);
        for (String path : expected) require(!new File(files, path).exists());
        require(snapshot(new File(files, "savedata")).equals(savesBefore));
        require(new File(imports, active + "/code/title.so").isFile() && new File(imports, active + "/data/states/00040000001B5100/0.state").isFile());
        if (links) require(Files.isSymbolicLink(new File(imports, active + "/data/user").toPath()) && new File(saves, "user/save.bin").isFile());
        write(new File(imports, "00040000001B5100.active"), "garbage");
        try { StorageDialog.candidates(files); throw new AssertionError("Listed with a bad pointer"); } catch (IOException expectedRefusal) { }
    }
    static void checkSupersede(File dir) throws Exception {
        String id = "00040000001B5100", old = "22222222-2222-2222-2222-222222222222", fresh = "11111111-1111-1111-1111-111111111111",
                uuid = "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa";
        int[] n = {0};
        java.util.concurrent.Callable<File> pair = () -> {
            File files = new File(dir, "sup" + n[0]++), imports = new File(files, "imports");
            write(new File(files, "savedata/" + id + "/user/save.bin"), "SAVE"); write(new File(files, "savedata/" + id + "/before-start-1.zip"), "zip");
            SaveArchive.lock(files, id).close();
            write(new File(files, "outside/game.3ds"), "mine"); write(new File(files, "outside/title.so"), "mine");
            write(new File(imports, id + ".active"), fresh);
            for (String version : new String[]{old, fresh}) {
                write(new File(imports, version + "/game/game.3ds"), "rom"); write(new File(imports, version + "/code/title.so"), "so");
                write(new File(imports, version + "/display-name.txt"), "Game");
            }
            return files;
        };
        File files = pair.call(), was = new File(files, "imports/" + old), now = new File(files, "imports/" + fresh);
        write(new File(was, "code/title.so.previous-" + uuid), "older"); write(new File(was, "code/mods.so"), "m"); write(new File(was, "code/mods.txt"), "m");
        write(new File(was, "data/cheats/" + id + ".txt"), "[c]"); write(new File(now, "data/cheats/" + id + ".txt"), "[c]");
        String kept = snapshot(new File(files, "savedata")) + snapshot(now) + snapshot(new File(files, "outside"));
        GameImport.dropSuperseded(files, id, was, now);
        require(!was.exists() && kept.equals(snapshot(new File(files, "savedata")) + snapshot(now) + snapshot(new File(files, "outside"))));
        for (String extra : new String[]{"data/states/" + id + "/0.state", "data/states/" + id + "/resume.state", "data/mods/" + id + "/textures/a.png",
                "data/sdmc/extdata.bin", "data/cheats/" + id + ".txt", "code/notes.txt", "code/title.so.previous-nope", "odd name ..so", "game/game.3ds.bak"}) {
            files = pair.call(); was = new File(files, "imports/" + old); now = new File(files, "imports/" + fresh);
            write(new File(was, extra), "keep me");
            GameImport.dropSuperseded(files, id, was, now);
            require(new File(was, extra).isFile() && !new File(was, "game/game.3ds").exists() && !new File(was, "code/title.so").exists());
        }
        files = pair.call(); was = new File(files, "imports/" + old); now = new File(files, "imports/" + fresh);
        write(new File(was, "code/title-low.so"), "low");
        GameImport.dropSuperseded(files, id, was, now);
        require(new File(was, "code/title.so").isFile() && new File(was, "code/title-low.so").isFile() && !new File(was, "game/game.3ds").exists());
        for (int c = 0; c < 6; c++) {
            files = pair.call(); was = new File(files, "imports/" + old); now = new File(files, "imports/" + fresh);
            SaveArchive.Guard open = null;
            if (c == 0) write(new File(was, "data/user/real.sav"), "REAL");
            if (c == 1) require(new File(now, "game/game.3ds").delete());
            if (c == 2) write(new File(files, "imports/0004000000AAAA00.active.bak"), old);
            if (c == 3) { was = new File(files, "outside"); write(new File(was, "game/game.3ds"), "mine"); }
            if (c == 4) { File odd = new File(files, "imports/not-an-import"); write(new File(odd, "game/game.3ds"), "x"); was = odd; }
            if (c == 5) open = SaveArchive.lock(files, id);
            String before = snapshot(new File(files, "imports")) + snapshot(new File(files, "outside"));
            try { GameImport.dropSuperseded(files, id, was, now); require(c != 5); } catch (IOException inUse) { require(c == 5); }
            finally { if (open != null) open.close(); }
            require(before.equals(snapshot(new File(files, "imports")) + snapshot(new File(files, "outside"))));
        }
        boolean links = true;
        for (String at : new String[]{"game/game.3ds", "game", "code", "code/title.so", "data/states", "data/other", ""}) {
            files = pair.call(); was = new File(files, "imports/" + old); now = new File(files, "imports/" + fresh);
            File outside = new File(files, "outside"), link = at.isEmpty() ? was : new File(was, at);
            File target = at.equals("game/game.3ds") ? new File(outside, "game.3ds") : at.equals("code/title.so") ? new File(outside, "title.so") : outside;
            if (at.startsWith("data")) target = new File(files, "savedata");
            if (link.exists()) GameImport.remove(link);
            link.getParentFile().mkdirs();
            try { Files.createSymbolicLink(link.toPath(), target.toPath()); }
            catch (UnsupportedOperationException | IOException | SecurityException e) { links = false; break; }
            String before = snapshot(outside) + snapshot(new File(files, "savedata"));
            GameImport.dropSuperseded(files, id, was, now);
            require(before.equals(snapshot(outside) + snapshot(new File(files, "savedata"))));
            require(at.isEmpty() || at.startsWith("data") ? true : Files.exists(link.toPath(), java.nio.file.LinkOption.NOFOLLOW_LINKS));
        }
        if (!links) System.out.println("(symlinks unavailable here; symlink cases skipped)");
        File code = new File(dir, "rebuild/code");
        for (String name : new String[]{"title.so", "title.so.previous-" + uuid, "title-low.so.previous-" + uuid, "title.so.previous-nope", "title.so.bak", "xtitle.so.previous-" + uuid})
            write(new File(code, name), "x");
        new File(code, "title.so.previous-bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb").mkdirs();
        GameImport.dropPreviousCode(code, "title.so");
        require(!new File(code, "title.so.previous-" + uuid).exists() && code.list().length == 6);
        write(new File(code, "title.so.previous-" + uuid), "x"); require(new File(code, "title.so").delete());
        GameImport.dropPreviousCode(code, "title.so"); require(new File(code, "title.so.previous-" + uuid).isFile());
        if (links) {
            write(new File(code, "title.so"), "x");
            Files.createSymbolicLink(new File(dir, "rebuild/linked").toPath(), code.toPath());
            GameImport.dropPreviousCode(new File(dir, "rebuild/linked"), "title.so"); require(new File(code, "title.so.previous-" + uuid).isFile());
        }
        files = pair.call(); now = new File(files, "imports/" + fresh);
        write(new File(now, "data/states/" + id + "/0.state"), "state");
        write(new File(files, "cache/zakuro/pipelines/" + id + ".bin"), "1234"); write(new File(files, "cache/zakuro/programs/" + id + ".bin"), "12");
        write(new File(files, "cache/zakuro/pipelines/0004000000AAAA00.bin"), "other");
        java.util.List<StorageUse.Usage> games = StorageUse.usage(files);
        require(games.size() == 1);
        StorageUse.Usage game = games.get(0);
        require(game.name.equals("Game") && game.rom == 3 && game.code == 2 && game.states == 5 && game.cache == 6 && game.saves == 7 && game.other == 4);
        require(StorageUse.clearShaderCache(files, "../../savedata") == -1 && StorageUse.clearShaderCache(files, id) == 6 && StorageUse.clearShaderCache(files, id) == -1);
        require(new File(files, "cache/zakuro/pipelines/0004000000AAAA00.bin").isFile() && new File(files, "savedata/" + id + "/user/save.bin").isFile()
                && new File(now, "data/states/" + id + "/0.state").isFile());
        if (links) {
            Files.createSymbolicLink(new File(files, "cache/zakuro/pipelines/" + id + ".keys").toPath(), new File(files, "outside/title.so").toPath());
            require(StorageUse.clearShaderCache(files, id) == -1 && new File(files, "outside/title.so").isFile());
        }
        System.out.println("Superseded-file checks passed" + (links ? " (with symlinks)" : ""));
    }
    @SuppressWarnings("unchecked")
    static void checkSettings() throws Exception {
        java.util.function.Function<String, GameSettings> fresh = id -> GameSettings.from(java.util.Collections.emptyMap(), id);
        GameSettings a = fresh.apply("00040000001B5100");
        a.resolution = 3; a.textures = false; a.values.put("deadzone", 0.3f); a.values.put("filter", "sharp"); a.values.put("touch_controls", true); a.values.put("frame_cap", 144);
        a.controllerBindings.put("96", "a"); a.controllerBindings.put("97", "fast_forward"); a.enhancements.add("Some enhancement"); a.driver = "01234567-89ab-cdef-0123-456789abcdef";
        GameSettings b = fresh.apply("00040000001B5200"); b.values.put("custom_driver", true);
        java.util.Map<String, Object> exported = SettingsTransfer.toMap(java.util.Arrays.asList(a, b));
        require(!exported.toString().contains("01234567") && !exported.toString().contains("custom_driver"));
        java.util.Map<String, GameSettings> back = SettingsTransfer.parse(exported, fresh);
        GameSettings a2 = back.get("00040000001B5100");
        require(a2.resolution == 3 && !a2.textures && a2.values.equals(a.values) && a2.controllerBindings.equals(a.controllerBindings) && a2.enhancements.equals(a.enhancements));
        require(a2.driver.isEmpty() && !back.get("00040000001B5200").flag("custom_driver"));
        require(SettingsTransfer.toMap(back.values()).equals(exported));
        java.util.Map<String, Object> withAll = SettingsTransfer.toMap(java.util.Arrays.asList(fresh.apply(GameSettings.DEFAULTS), a));
        require(SettingsTransfer.parse(withAll, fresh).keySet().equals(new java.util.HashSet<>(java.util.Arrays.asList(GameSettings.DEFAULTS, a.id))));
        java.util.Map<String, Object> small = new java.util.LinkedHashMap<>(), games = new java.util.LinkedHashMap<>(), game = new java.util.LinkedHashMap<>(), advanced = new java.util.LinkedHashMap<>();
        advanced.put("volume", 0.5); game.put("advanced", advanced); games.put("00040000001B5100", game); small.put("format", "zakuroishi-settings"); small.put("version", 1); small.put("games", games);
        GameSettings current = fresh.apply("00040000001B5100"); current.resolution = 2; current.driver = "01234567-89ab-cdef-0123-456789abcdef";
        GameSettings merged = SettingsTransfer.parse(small, id -> current).get("00040000001B5100");
        require(merged.resolution == 2 && merged.driver.equals(current.driver) && merged.number("volume") == 0.5f && current.number("volume") == 1f);
        String[] bad = {"surprise", "resolution=6", "volume=2", "filter=blurry", "touch_controls=1", "nonsense=1", "custom_driver=true", "resolution=1", "binding 99999=a", "binding 5=teleport", "binding x=a", "enhancements=", "id"};
        for (String change : bad) {
            java.util.Map<String, Object> allGames = new java.util.LinkedHashMap<>((java.util.Map<String, Object>) exported.get("games")), root = new java.util.LinkedHashMap<>(exported);
            java.util.Map<String, Object> first = new java.util.LinkedHashMap<>((java.util.Map<String, Object>) allGames.get("00040000001B5100"));
            java.util.Map<String, Object> adv = new java.util.LinkedHashMap<>((java.util.Map<String, Object>) first.get("advanced"));
            if (change.equals("surprise")) first.put("surprise", 1);
            else if (change.equals("resolution=6")) first.put("resolution", 6);
            else if (change.equals("enhancements=")) first.put("enhancements", java.util.Collections.singletonList(""));
            else if (change.startsWith("binding ")) first.put("controller_bindings", java.util.Collections.singletonMap(change.substring(8).split("=")[0], change.split("=")[1]));
            else if (change.equals("id")) { allGames.remove("00040000001B5100"); allGames.put("00040000001b5100", first); }
            else {
                String[] kv = change.split("=");
                adv.put(kv[0], kv[1].equals("true") ? (Object) Boolean.TRUE : kv[1].matches("[0-9.]+") ? (Object) Double.valueOf(kv[1]) : kv[1]); first.put("advanced", adv);
            }
            if (!change.equals("id")) allGames.put("00040000001B5100", first);
            root.put("games", allGames);
            try { SettingsTransfer.parse(root, fresh); throw new AssertionError("Accepted " + change); }
            catch (IllegalArgumentException expectedRefusal) { }
        }
        java.util.Map<String, Object> wrong = new java.util.LinkedHashMap<>(exported); wrong.put("format", "other");
        try { SettingsTransfer.parse(wrong, fresh); throw new AssertionError(); } catch (IllegalArgumentException expectedRefusal) { }
    }
    static void checkCheats(File dir) throws Exception {
        require(GameImport.withCheat(null, " Money ", "04000000 00000001\n\n0400000000000002 \n").equals("[Money]\n*citra_enabled\n04000000 00000001\n04000000 00000002\n"));
        require(GameImport.withCheat("[A]\n04000000 00000001", "B", "0a000000   0000ffff").equals("[A]\n04000000 00000001\n[B]\n*citra_enabled\n0A000000 0000FFFF\n"));
        rejects(() -> GameImport.withCheat("[A]\n04000000 00000001\n", "A", "04000000 00000001"));
        rejects(() -> GameImport.withCheat(null, "x]", "04000000 00000001")); rejects(() -> GameImport.withCheat(null, "", "04000000 00000001"));
        rejects(() -> GameImport.withCheat(null, "Bad", "0400 0001")); rejects(() -> GameImport.withCheat(null, "None", " \n "));
        require(java.util.Arrays.equals(GameImport.cameraBytes(2, 1, new int[]{0xFF112233, 0x80445566}),
            new byte[]{'Z','K','C','A','M','1', 2,0,0,0, 1,0,0,0, 0x11,0x22,0x33, 0x44,0x55,0x66}));
        for (int[] bad : new int[][]{{0, 1, 0}, {641, 1, 641}, {2, 2, 3}}) {
            try { GameImport.cameraBytes(bad[0], bad[1], new int[bad[2]]); throw new AssertionError("camera size accepted"); }
            catch (IllegalArgumentException expected) { }
        }
        byte[] ten = "0123456789".getBytes("UTF-8");
        require(GameImport.readUpTo(new ByteArrayInputStream(ten), 4).length == 4 && GameImport.readUpTo(new ByteArrayInputStream(ten), 64).length == 10);
        InputStream trickle = new ByteArrayInputStream(ten) { @Override public synchronized int read(byte[] b, int off, int len) { return super.read(b, off, Math.min(len, 1)); } };
        require(new String(GameImport.readUpTo(trickle, 7), "UTF-8").equals("0123456") && GameImport.readUpTo(new ByteArrayInputStream(new byte[0]), 5).length == 0);
        require(GameImport.addonFileName("Pokemon UM v1.2 (Update).CIA").equals("Pokemon UM v1.2 (Update).cia"));
        require(GameImport.addonFileName("../../evil/x.cia").equals("evil_x.cia") && GameImport.addonFileName(null).equals("addon.cia"));
        require(GameImport.addonFileName("...").equals("addon.cia") && GameImport.addonFileName("dlcé.bin").equals("dlc_.bin.cia"));
        require(GameImport.addonFileName("a".repeat(200) + ".cia").length() == 100 && !GameImport.addonFileName("x/y\\z:*?").contains("/"));
        require(GameImport.ciaHeader(new byte[]{0x20, 0x20, 0, 0, 1}) && !GameImport.ciaHeader(new byte[]{0x20, 0x20, 0}) && !GameImport.ciaHeader("NCSD".getBytes("UTF-8")));
        String on = "*citra_enabled", a = "[Money]\r\n" + on + "\r\n*note\r\n04000000 00000001\r\n\r\n", b = "[Health]\r\n  0A000000 0000FFFF  \r\n# keep\r\n";
        String ok = "[Money]\n04000000 00000001\n";
        require(GameImport.cheatText(ok.getBytes("UTF-8")).equals(ok));
        require(GameImport.cheatText(("﻿" + ok).getBytes("UTF-8")).equals(ok));
        String[] bad = {"", "[Money]\n", "04000000 00000001\n[Money]\n", "[Money]\n0400000 00000001\n", "[Money]\n04000000-00000001\n", "[Money]\nhello\n", "[Money\n04000000 00000001\n", "[]\n04000000 00000001\n", "[Money]\n04000000 0000000G\n", "[Money]\0\n04000000 00000001\n"};
        for (String text : bad) { final String t = text; rejects(() -> GameImport.cheatText(t.getBytes("UTF-8"))); }
        rejects(() -> GameImport.cheatText(new byte[]{'[', 'a', ']', '\n', (byte) 0xff}));
        rejects(() -> GameImport.cheatText(new byte[GameImport.CHEATS_MAX + 1]));
        GameImport.cheatText((ok + " ".repeat(GameImport.CHEATS_MAX - ok.length())).getBytes("UTF-8"));
        String file = a + b;
        require(GameImport.cheatNames(file).equals(java.util.Arrays.asList("Money", "Health")) && GameImport.cheatNames("[Empty]\n*x\n" + ok).equals(java.util.Arrays.asList("Money")));
        require(GameImport.cheatEnabled(file, "Money") && !GameImport.cheatEnabled(file, "Health"));
        String both = GameImport.setCheatEnabled(file, "Health", true);
        require(both.equals(a + "[Health]\r\n" + on + "\r\n  0A000000 0000FFFF  \r\n# keep\r\n") && GameImport.cheatEnabled(both, "Health"));
        require(GameImport.setCheatEnabled(both, "Health", true).equals(both) && GameImport.setCheatEnabled(both, "Health", false).equals(file));
        require(GameImport.setCheatEnabled(file, "Money", false).equals(file.replace(on + "\r\n", "")) && GameImport.setCheatEnabled(file, "Nope", true).equals(file));
        require(GameImport.setCheatEnabled("[A]\n04000000 00000001", "A", true).equals("[A]\n" + on + "\n04000000 00000001"));
        File version = new File(dir, "cheat-version"); String id = "00040000001B0000";
        require(GameImport.readCheats(version, id) == null && GameImport.cheatsFile(version, id).getPath().replace('\\', '/').endsWith("data/cheats/" + id + ".txt"));
        GameImport.writeCheats(version, id, a.getBytes("UTF-8")); GameImport.writeCheats(version, id, file.getBytes("UTF-8"));
        require(GameImport.readCheats(version, id).equals(file) && GameImport.cheatsFile(version, id).getParentFile().list().length == 1);
        File carried = new File(dir, "cheat-new-import");
        GameImport.writeCheats(carried, id, Files.readAllBytes(GameImport.cheatsFile(version, id).toPath()));
        require(GameImport.readCheats(carried, id).equals(file));
    }
    static void checkSmallThings(File dir) throws Exception {
        require(GameImport.margin(0) == 256L << 20 && GameImport.margin(4L << 30) == 256L << 20 && GameImport.margin(10L << 30) == (10L << 30) / 20 && GameImport.margin(100L << 20) == 256L << 20);
        require(GameImport.outOfSpace(new IOException("write failed: ENOSPC (No space left on device)")) && GameImport.outOfSpace(new IOException("copy", new IOException("No space left on device")))
                && !GameImport.outOfSpace(new IOException("Source file changed")) && !GameImport.outOfSpace(new IOException()));
        String redacted = Diagnostics.redact("W/x: opened content://com.android.externalstorage.documents/tree/primary%3APrivate%20Folder/document/a and file:///storage/emulated/0/Roms/x.3ds done");
        require(!redacted.contains("Private") && !redacted.contains("Roms") && redacted.contains("opened <uri removed> and <uri removed> done"));
        require(Diagnostics.redact("joined 192.0.2.10:24873, Mesa 26.3.0").equals("joined <ip removed>:24873, Mesa 26.3.0"));
        File old = new File(dir, "old.so"), current = new File(dir, "current.so");
        Files.write(old.toPath(), NativeFixture.elf(4, false)); Files.write(current.toPath(), NativeFixture.elf(5, false, NativeLibrary.GENERATION));
        StringBuilder hex = new StringBuilder();
        for (byte value : java.security.MessageDigest.getInstance("SHA-256").digest(Files.readAllBytes(old.toPath()))) hex.append(String.format("%02x", value));
        require(GameImport.sha256(old).equals(hex.toString()) && hex.length() == 64);
        String report = GameImport.codeReport(old);
        require(report.contains(hex.substring(0, 32)) && report.contains(hex.substring(32)) && report.contains("zakuro-build-title") && report.contains("identifies the build") && report.contains("runs inside"));
        require(!GameImport.codeReport(current).contains("older generator"));
    }
    static void checkRecovery(File dir, String repo) throws Exception {
        File files = new File(dir, "recovery"), imports = new File(files, "imports");
        String id = "00040000001B5100", live = "11111111-1111-1111-1111-111111111111", half = "22222222-2222-2222-2222-222222222222", old = "33333333-3333-3333-3333-333333333333",
                unmarked = "44444444-4444-4444-4444-444444444444";
        for (String name : new String[]{live, half, old, unmarked}) require(new File(imports, name + "/game").mkdirs());
        require(new File(imports, live + "/data").mkdirs() && new File(imports, old + "/data").mkdirs());
        require(new File(files, "device-build").mkdirs() && new File(files, "device-build-low").mkdirs());
        for (String marked : new String[]{"imports/" + half, "imports/" + live, "device-build"}) require(new File(files, marked + "/.unfinished").createNewFile());
        require(GameImport.unfinished(files).size() == 3);
        Files.write(new File(imports, id + ".active").toPath(), live.getBytes("UTF-8"));
        java.util.Set<String> found = new java.util.HashSet<>();
        for (File file : GameImport.unfinished(files)) found.add(file.getName());
        require(found.equals(new java.util.HashSet<>(java.util.Arrays.asList(half, "device-build"))));
        Files.write(new File(imports, id + ".active").toPath(), "damaged".getBytes("UTF-8"));
        rejects(() -> GameImport.unfinished(files));
        if (repo == null) return;
        String source = repo + "/android/app/src/main/java/io/github/zakuro/android/";
        String launcher = new String(Files.readAllBytes(new File(source + "Launcher.java").toPath()), "UTF-8");
        String updater = new String(Files.readAllBytes(new File(source + "Updater.java").toPath()), "UTF-8");
        require(updater.contains("BuildService.running()"));
        if (!new File(source + "Backdrop.java").exists()) return;
        require(launcher.contains("static boolean busy"));
        require(launcher.contains("GameImport.needsBuild("));
        require(launcher.contains("\"Copying game files"));
        require(launcher.contains("Updater.confirmPending(this)"));
    }
    public static void main(String[] args) throws Exception {
        File dir = Files.createTempDirectory("zakuro-import-check").toFile();
        try {
            String id = "00040000001B0000";
            checkSmdh(dir, id);
            byte[] px = new byte[48 * 48 * 2];
            px[2] = 0; px[3] = (byte) 0xf8; px[4] = (byte) 0xe0; px[5] = 0x07; px[6] = 0x1f; px[64 * 2] = (byte) 0xff; px[64 * 2 + 1] = (byte) 0xff;
            int[] icon = GameMetadata.icon(px, 0);
            require(icon[1] == 0xffff0000 && icon[48] == 0xff00ff00 && icon[49] == 0xff0000ff && icon[8] == 0xffffffff && icon[0] == 0xff000000);
            require(GameMetadata.name(dir, id).equals("Game 1B0000"));
            require(GameMetadata.choose("Pokemon_Ultra_Moon.3DS", "Pocket Native", id).equals("Pokemon Ultra Moon"));
            require(GameMetadata.choose("game.3ds", "Mario Kart 7", id).equals("Mario Kart 7"));
            require(GameMetadata.choose(id + ".cci", "Pocket Native built", id).equals("Game 1B0000"));
            require(GameMetadata.choose("rom.cxi", id, id).equals("Game 1B0000"));
            GameMetadata.store(dir, "  Mario\nKart\u202e 7  ");
            require(GameMetadata.name(dir, id).equals("Mario Kart 7"));
            Files.write(new File(dir, "display-name.txt").toPath(), new byte[1025]);
            require(GameMetadata.name(dir, id).equals("Game 1B0000"));
            GameMetadata.store(dir, "x".repeat(10000));
            require(GameMetadata.name(dir, id).length() == 160);
            GameMetadata.store(dir, "\n\t");
            require(GameMetadata.name(dir, id).equals("Game 1B0000"));
            java.util.List<String> reports = new java.util.ArrayList<>();
            GameImport.CopyProgress throttle = new GameImport.CopyProgress(
                    (bytes, files, name) -> reports.add(bytes + ":" + files + ":" + name));
            throttle.report(1000, "game\n.3ds");
            throttle.report(250000999, "too soon");
            require(reports.size() == 1 && reports.get(0).equals("0:0:game .3ds"));
            throttle.report(250001000, "next");
            require(reports.size() == 2);
            GameImport.CopyProgress totals = new GameImport.CopyProgress(null);
            totals.update(65536, false, "game.3ds");
            totals.update(17, true, "game.3ds");
            totals.update(0, true, "empty texture");
            require(totals.bytes == 65553 && totals.files == 2);
            for (String name : new String[]{"..", ".", "../escape", "a/b", "a\\b", "", "x\0y"})
                rejects(() -> GameImport.child(dir, name));
            require(GameImport.child(dir, "texture.png").getParentFile().equals(dir));
            File elf = new File(dir, "title.so"); byte[] header = new byte[64];
            header[0] = 127; header[1] = 'E'; header[2] = 'L'; header[3] = 'F';
            header[4] = 2; header[5] = 1; header[16] = 3; header[18] = (byte) 183;
            Files.write(elf.toPath(), header); require(GameImport.arm64(elf));
            header[18] = 62; Files.write(elf.toPath(), header); require(!GameImport.arm64(elf));
            Files.write(elf.toPath(), NativeFixture.elf(4, false));
            require(GameImport.arm64(elf));
            try (java.nio.channels.SeekableByteChannel source = Files.newByteChannel(elf.toPath())) {
                NativeLibrary.inspect(source).requireCompatible();
            }
            File rom = new File(dir, "game.3ds");
            byte[] ncch = NativeFixture.rom(0xA00, Long.parseUnsignedLong(id, 16));
            byte[] cartridge = new byte[512 + ncch.length];
            put32(cartridge, 0x100, 0x4453434e); put32(cartridge, 0x120, 1); put32(cartridge, 0x124, ncch.length / 512);
            System.arraycopy(ncch, 0, cartridge, 512, ncch.length); Files.write(rom.toPath(), cartridge);
            require(GameImport.title(rom).equals("00040000001B0000"));
            try (RandomAccessFile f = new RandomAccessFile(rom, "rw")) { f.seek(0x38f); f.write(0); }
            rejects(() -> GameImport.title(rom));
            byte[] headerOnly = java.util.Arrays.copyOf(ncch, 512); put32(headerOnly, 0x104, 1);
            put32(headerOnly, 0x180, 0); put32(headerOnly, 0x1a0, 0); put32(headerOnly, 0x1a4, 0);
            Files.write(rom.toPath(), headerOnly); rejects(() -> GameImport.title(rom));
            try (RandomAccessFile f = new RandomAccessFile(rom, "rw")) { f.setLength(10); }
            rejects(() -> GameImport.title(rom));
            File saves = new File(dir, "saves"); saves.mkdir();
            Files.write(new File(saves, "keep").toPath(), new byte[]{1});
            File stage = new File(dir, "stage"); stage.mkdir();
            new File(stage, "user").mkdir();
            GameImport.remove(stage); require(!stage.exists()); require(new File(saves, "keep").exists());
            checkSwap(dir); checkAddMods(dir); checkStorage(dir); checkSupersede(dir); checkSettings(); checkCheats(dir); checkSmallThings(dir); checkRecovery(dir, args.length == 0 ? null : args[0]);
            System.out.println("Import boundary checks passed (swap rollback, storage selection, settings round trip, margin, hashes)");
        } finally { GameImport.remove(dir); }
    }
}
