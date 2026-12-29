package io.github.zakuro.android;

import java.io.File;
import java.io.FileOutputStream;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.LinkOption;
import java.nio.file.StandardCopyOption;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import java.util.UUID;
import java.util.function.Supplier;

final class GameStorage {
    private static final String TITLE = "[0-9A-F]{16}", ASIDE = "\\.deleting-[0-9a-f-]{36}";
    private static final String LOW_STATE = "state-[0-9]+\\.bin(\\.new)?", LOW_FILES = LOW_STATE + "|rom-blocks|shaders\\.txt|title\\.hints|log\\.txt";

    static void deleteGame(File filesDir, String id, Supplier<String> blocked) throws IOException {
        SaveExport.waitAside(id);
        List<File> versions;
        synchronized (GameImport.POINTER_LOCK) {
            refuse(blocked);
            try (SaveArchive.Guard ignored = SaveArchive.lock(filesDir, id)) {
                versions = versions(filesDir, id);
                if (versions.isEmpty()) throw new IOException("This game is no longer installed, so nothing was deleted.");
                List<File> leftovers = leftovers(filesDir, id);
                takeSavesOut(filesDir, id, versions);
                GameMetadata.store(own(filesDir, "savedata/" + id + "/user").getParentFile(), GameMetadata.name(versions.get(0), id));
                forgetGame(filesDir, id, versions);
                leftovers.forEach(GameImport::remove);
                StorageUse.clearShaderCache(filesDir, id);
            }
        }
        versions.forEach(GameImport::remove);
    }
    private static void takeSavesOut(File filesDir, String id, List<File> versions) throws IOException {
        SaveArchive.recover(filesDir, id);
        List<File> holding = new ArrayList<>();
        for (File version : versions) if (StorageUse.holdsSaves(version)) holding.add(version);
        if (holding.size() > 1) throw new IOException(SaveArchive.INSIDE_IMPORT);
        for (File version : holding) {
            SaveArchive.takeSavesOutOf(filesDir, id, new File(version, "data"));
            if (StorageUse.holdsSaves(version)) throw new IOException(SaveArchive.INSIDE_IMPORT);
        }
    }
    private static void forgetGame(File filesDir, String id, List<File> versions) throws IOException {
        try {
            for (File version : versions) try (FileOutputStream mark = new FileOutputStream(new File(version, GameImport.UNFINISHED))) {
                mark.write(id.getBytes(StandardCharsets.UTF_8)); mark.getFD().sync();
            }
            for (String pointer : new String[]{".active.bak", ".active.new", ".active"}) Files.deleteIfExists(own(filesDir, "imports/" + id + pointer).toPath());
        } catch (IOException kept) {
            if (own(filesDir, "imports/" + id + ".active").isFile()) for (File version : versions) new File(version, GameImport.UNFINISHED).delete();
            throw kept;
        }
    }
    private static List<File> leftovers(File filesDir, String id) throws IOException {
        List<File> found = new ArrayList<>();
        found.add(own(filesDir, "addons/" + id)); found.add(own(filesDir, "camera/" + id + ".rgb"));
        found.addAll(lowPower(filesDir, id, LOW_FILES));
        File link = own(filesDir, "lowpower/" + id + "/user");
        if (SaveArchive.links.is(link.toPath())) found.add(link);
        return found;
    }

    static void deleteStates(File filesDir, String id, Supplier<String> blocked) throws IOException {
        deleteParts(filesDir, id, blocked, (version, parts) -> { parts.add(new File(version, "data/states")); });
    }
    static void deleteTextures(File filesDir, String id, Supplier<String> blocked) throws IOException {
        deleteParts(filesDir, id, blocked, (version, parts) -> parts.add(new File(GameImport.modsDir(version, id), "textures")));
    }
    static void deleteMods(File filesDir, String id, Supplier<String> blocked) throws IOException {
        deleteParts(filesDir, id, blocked, (version, parts) -> {
            File mods = GameImport.modsDir(version, id);
            QuickResume.drop(filesDir, id);
            for (String part : GameImport.MOD_PARTS) parts.add(new File(mods, part));
            for (ModArchive.Mod mod : ModArchive.list(mods)) parts.add(mod.dir);
        });
    }
    private interface Choice { void parts(File version, List<File> parts) throws IOException; }
    private static void deleteParts(File filesDir, String id, Supplier<String> blocked, Choice choice) throws IOException {
        SaveExport.waitAside(id);
        List<File> aside = new ArrayList<>();
        try {
            synchronized (GameImport.POINTER_LOCK) {
                refuse(blocked);
                try (SaveArchive.Guard ignored = SaveArchive.lock(filesDir, id)) {
                    List<File> parts = new ArrayList<>();
                    for (File version : versions(filesDir, id)) choice.parts(version, parts);
                    for (File part : parts) moveAside(filesDir, part, aside);
                    if (parts.stream().anyMatch(part -> part.getName().equals("states"))) lowPower(filesDir, id, LOW_STATE).forEach(GameImport::remove);
                }
            }
        } finally { aside.forEach(GameImport::remove); }
    }
    private static void moveAside(File filesDir, File part, List<File> aside) throws IOException {
        if (!Files.exists(part.toPath(), LinkOption.NOFOLLOW_LINKS)) return;
        File file = own(filesDir, filesDir.getCanonicalFile().toPath().relativize(part.toPath()).toString()), gone = new File(file.getParentFile(), ".deleting-" + UUID.randomUUID());
        Files.move(file.toPath(), gone.toPath(), StandardCopyOption.ATOMIC_MOVE);
        aside.add(gone);
    }

    static void deleteSaves(File filesDir, String id, Supplier<String> blocked) throws IOException {
        SaveExport.waitAside(id); refuse(blocked);
        try (SaveArchive.Guard ignored = SaveArchive.lock(filesDir, id)) { SaveArchive.deleteSaves(filesDir, id); }
    }
    static void deleteCopies(File filesDir, String id, Supplier<String> blocked) throws IOException {
        SaveExport.waitAside(id); refuse(blocked);
        try (SaveArchive.Guard ignored = SaveArchive.lock(filesDir, id)) { SaveArchive.deleteCopies(filesDir, id); }
    }

    /* Call only while no import or build runs. */
    static void sweep(File filesDir) {
        synchronized (GameImport.POINTER_LOCK) {
            try { finishDeletedGames(filesDir); } catch (IOException unsure) { return; }
        }
        for (String id : SaveExport.titles(filesDir)) {
            String[] deleted = new File(filesDir, "savedata/" + id).list((dir, name) -> name.startsWith("user.deleted-"));
            if (deleted == null || deleted.length == 0) continue;
            try (SaveArchive.Guard ignored = SaveArchive.lock(filesDir, id)) { SaveArchive.recover(filesDir, id); } catch (IOException inUse) { }
        }
    }
    private static void finishDeletedGames(File filesDir) throws IOException {
        File root = filesDir.getCanonicalFile();
        Map<String, String> live = StorageUse.referenced(new File(root, "imports"));
        File[] versions = new File(root, "imports").listFiles((dir, name) -> name.matches("[0-9a-f-]{36}"));
        if (versions != null) for (File version : versions) {
            if (!Files.isDirectory(version.toPath(), LinkOption.NOFOLLOW_LINKS)) continue;
            File mark = new File(version, GameImport.UNFINISHED);
            String id = Files.isRegularFile(mark.toPath(), LinkOption.NOFOLLOW_LINKS) && mark.length() == 16 ? new String(Files.readAllBytes(mark.toPath()), StandardCharsets.UTF_8) : "";
            if (!live.containsKey(version.getName())) {
                if (!id.matches(TITLE) || live.containsValue(id)) continue;
                leftovers(filesDir, id).forEach(GameImport::remove);
                StorageUse.clearShaderCache(filesDir, id);
                continue;
            }
            if (id.matches(TITLE)) mark.delete();
            File data = own(filesDir, "imports/" + version.getName() + "/data/states").getParentFile();
            removeAside(data);
            removeAside(own(filesDir, "imports/" + version.getName() + "/data/mods/" + live.get(version.getName()) + "/textures").getParentFile());
        }
    }
    private static void removeAside(File folder) {
        File[] aside = folder.listFiles((dir, name) -> name.matches(ASIDE));
        if (aside != null) for (File file : aside) GameImport.remove(file);
    }

    private static void refuse(Supplier<String> blocked) throws IOException {
        String reason = blocked.get();
        if (reason != null) throw new IOException(reason);
    }
    private static List<File> versions(File filesDir, String id) throws IOException {
        if (!id.matches(TITLE)) throw new IOException("Invalid title ID");
        List<File> found = new ArrayList<>();
        for (Map.Entry<String, String> version : StorageUse.referenced(own(filesDir, "imports/" + id + ".active").getParentFile()).entrySet())
            if (version.getValue().equals(id)) {
                File dir = own(filesDir, "imports/" + version.getKey());
                if (Files.isDirectory(dir.toPath(), LinkOption.NOFOLLOW_LINKS)) found.add(own(filesDir, "imports/" + version.getKey() + "/data/states").getParentFile().getParentFile());
                else if (Files.exists(dir.toPath(), LinkOption.NOFOLLOW_LINKS)) throw new IOException(MISPLACED);
            }
        return found;
    }
    private static List<File> lowPower(File filesDir, String id, String names) throws IOException {
        List<File> found = new ArrayList<>();
        File[] files = own(filesDir, "lowpower/" + id + "/settings.toml").getParentFile().listFiles((dir, name) -> name.matches(names));
        if (files != null) for (File file : files) found.add(file);
        return found;
    }
    private static final String MISPLACED = "A folder of this game is not where it should be, so nothing was deleted.";
    private static File own(File filesDir, String path) throws IOException {
        File root = filesDir.getCanonicalFile(), file = new File(root, path), folder = file.getParentFile();
        if (!folder.toPath().normalize().startsWith(root.toPath()) || !folder.getCanonicalFile().equals(folder)) throw new IOException(MISPLACED);
        return file;
    }

    private GameStorage() { throw new AssertionError(); }
}
