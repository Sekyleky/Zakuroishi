package io.github.zakuro.android;

import java.io.File;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.nio.file.FileVisitResult;
import java.nio.file.Files;
import java.nio.file.LinkOption;
import java.nio.file.Path;
import java.nio.file.SimpleFileVisitor;
import java.nio.file.attribute.BasicFileAttributes;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.TreeMap;

final class StorageUse {
    private static final LinkOption NOFOLLOW = LinkOption.NOFOLLOW_LINKS;
    private static final String UUID = "[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}";
    private StorageUse() {}

    static Map<String, String> referenced(File imports) throws IOException {
        Map<String, String> names = new HashMap<>();
        File[] files = imports.listFiles();
        if (files != null) for (File file : files) {
            String name = file.getName();
            if (!name.matches("[0-9A-F]{16}\\.active(\\.bak)?")) continue;
            if (!file.isFile() || file.length() > 128) throw new IOException("Cannot read the list of imported games, so nothing can be safely deleted.");
            String target = new String(Files.readAllBytes(file.toPath()), StandardCharsets.UTF_8);
            if (!target.matches(UUID)) throw new IOException("Cannot read the list of imported games, so nothing can be safely deleted.");
            names.put(target, name.substring(0, 16));
        }
        return names;
    }
    private static boolean plainDir(File dir) { return Files.isDirectory(dir.toPath(), NOFOLLOW); }
    /* An import whose data/user is a real folder may hold the only saves: never offer it. */
    static boolean holdsSaves(File import_) {
        File[] data = new File(import_, "data").listFiles();
        if (data != null) for (File file : data) if (file.getName().startsWith("user") && !Files.isSymbolicLink(file.toPath())) return true;
        return false;
    }

    static final class Usage {
        final String id, name;
        long rom, code, states, mods, cache, addons, saves, other;
        Usage(String id, String name) { this.id = id; this.name = name; }
        long total() { return rom + code + states + mods + cache + addons + saves + other; }
    }
    private static List<File> shaderCache(File filesDir, String id) throws IOException {
        List<File> found = new ArrayList<>();
        if (!id.matches("[0-9A-F]{16}")) return found;
        File root = new File(filesDir.getCanonicalFile(), "cache/zakuro");
        for (String name : new String[]{"pipelines/" + id + ".bin", "pipelines/" + id + ".keys", "programs/" + id + ".bin"}) {
            File file = new File(root, name);
            if (file.getParentFile().getCanonicalFile().equals(file.getParentFile()) && Files.isRegularFile(file.toPath(), NOFOLLOW)) found.add(file);
        }
        return found;
    }
    static long clearShaderCache(File filesDir, String id) {
        long freed = -1;
        try {
            for (File file : shaderCache(filesDir, id)) { long length = file.length(); if (file.delete()) freed = Math.max(0, freed) + length; }
        } catch (IOException ignored) { }
        return freed;
    }
    private static long used(File file) throws IOException {
        if (!Files.exists(file.toPath(), NOFOLLOW)) return 0;
        long[] total = {0};
        Files.walkFileTree(file.toPath(), new SimpleFileVisitor<Path>() {
            @Override public FileVisitResult visitFile(Path path, BasicFileAttributes attrs) { if (attrs.isRegularFile()) total[0] += attrs.size(); return FileVisitResult.CONTINUE; }
            @Override public FileVisitResult visitFileFailed(Path path, IOException error) { return FileVisitResult.CONTINUE; }
        });
        return total[0];
    }
    static List<Usage> usage(File filesDir) throws IOException {
        File root = filesDir.getCanonicalFile(), imports = new File(root, "imports");
        Map<String, Usage> games = new TreeMap<>();
        for (Map.Entry<String, String> entry : referenced(imports).entrySet()) {
            File dir = new File(imports, entry.getKey());
            String id = entry.getValue();
            if (!plainDir(dir)) continue;
            File pointer = new File(imports, id + ".active");
            if (pointer.isFile() && !entry.getKey().equals(new String(Files.readAllBytes(pointer.toPath()), StandardCharsets.UTF_8))) continue;
            Usage game = new Usage(id, GameMetadata.name(dir, id));
            game.rom = used(new File(dir, "game"));
            game.code = used(new File(dir, "code"));
            game.states = used(new File(dir, "data/states"));
            game.mods = used(new File(dir, "data/mods"));
            game.other = Math.max(0, used(dir) - game.rom - game.code - game.states - game.mods);
            for (File file : shaderCache(root, id)) game.cache += file.length();
            game.addons = used(new File(root, "addons/" + id));
            game.saves = used(new File(root, "savedata/" + id));
            games.put(id, game);
        }
        List<Usage> found = new ArrayList<>(games.values());
        found.sort((a, b) -> Long.compare(b.total(), a.total()));
        return found;
    }
}
