package io.github.zakuro.android;

import java.io.*;
import java.nio.charset.StandardCharsets;
import java.nio.file.*;
import java.util.*;

final class QuickResume {
    private static final String SPOT = "resume.state", FILES = "resume\\.(state|used|bad|lost|tmp)", BUILD = "resume.build";
    private static final String MAGIC = "ZKRESUM1";
    private static final int MAX_HEADER = 4096;
    private static final LinkOption[] NOFOLLOW = {LinkOption.NOFOLLOW_LINKS};
    private QuickResume() {}

    /* File format, must match storage.rs: magic, JSON length (u32 LE), JSON. */
    static String header(File spot) {
        try (DataInputStream in = new DataInputStream(new FileInputStream(spot))) {
            byte[] magic = new byte[MAGIC.length()]; in.readFully(magic);
            int length = Integer.reverseBytes(in.readInt());
            if (!new String(magic, StandardCharsets.US_ASCII).equals(MAGIC) || length <= 0 || length > MAX_HEADER) return null;
            byte[] json = new byte[length]; in.readFully(json);
            return new String(json, StandardCharsets.UTF_8);
        } catch (IOException missingOrCut) { return null; }
    }
    static boolean midSave(String header) { return header != null && header.matches("(?s).*\"mid_save\"\\s*:\\s*true.*"); }

    private static final String LEFT_SAVING = "left.saving";
    /* The caller must hold the save lock. */
    static void leftSaving(File filesDir, String id) throws IOException {
        Files.write(filesDir.toPath().resolve("savedata").resolve(id).resolve(LEFT_SAVING), new byte[]{1});
    }
    static boolean unfinishedSave(File filesDir, String id) throws IOException {
        Path left = filesDir.toPath().resolve("savedata").resolve(id).resolve(LEFT_SAVING);
        long newest = Files.isRegularFile(left, NOFOLLOW) ? left.toFile().lastModified() : 0;
        boolean saving = newest > 0;
        for (Path file : files(filesDir).getOrDefault(id, Collections.emptyList())) {
            if (!file.endsWith(SPOT) && !file.endsWith("resume.used")) continue;
            String header = header(file.toFile()); long time = file.toFile().lastModified();
            if (header != null && time >= newest) { newest = time; saving = midSave(header); }
        }
        return saving && newest >= SaveArchive.lastChange(filesDir, id)[0];
    }

    private static Map<String, List<Path>> files(File filesDir) throws IOException {
        Map<String, List<Path>> found = new HashMap<>();
        for (Path version : children(filesDir.toPath().resolve("imports"), "[0-9a-f-]{36}", true))
            for (Path game : children(version.resolve("data/states"), "[0-9A-F]{16}", true)) {
                List<Path> places = children(game, "[a-f0-9]{64}", true);
                places.add(game);
                for (Path place : places)
                    for (Path file : children(place, FILES, false)) found.computeIfAbsent(game.getFileName().toString(), id -> new ArrayList<>()).add(file);
            }
        return found;
    }
    private static List<Path> children(Path dir, String name, boolean folders) throws IOException {
        List<Path> found = new ArrayList<>();
        if (!Files.isDirectory(dir, NOFOLLOW)) return found;
        try (DirectoryStream<Path> children = Files.newDirectoryStream(dir)) {
            for (Path child : children)
                if (child.getFileName().toString().matches(name) && (folders ? Files.isDirectory(child, NOFOLLOW) : Files.isRegularFile(child, NOFOLLOW))) found.add(child);
        }
        return found;
    }

    /* The caller must hold the save lock. */
    static void drop(File filesDir, String id) throws IOException {
        for (Path file : files(filesDir).getOrDefault(id, Collections.emptyList())) Files.deleteIfExists(file);
    }
    static boolean remove(File filesDir, String id) throws IOException {
        SaveArchive.Guard guard;
        try { guard = SaveArchive.lock(filesDir, id); }
        catch (IOException e) { if (SaveArchive.IN_USE.equals(e.getMessage())) return false; throw e; }
        try { drop(filesDir, id); } finally { guard.close(); }
        return true;
    }
    static void removeOrStop(File filesDir, String id) throws IOException {
        SaveExport.waitAside(id);
        if (!remove(filesDir, id)) throw new IOException(SaveArchive.IN_USE);
    }
    static boolean removeAll(File filesDir) throws IOException {
        boolean all = true;
        for (String id : files(filesDir).keySet()) all &= remove(filesDir, id);
        return all;
    }

    private static String starting;
    static synchronized void starting(String id) { starting = id; }

    static void dropOff(File filesDir, java.util.function.Predicate<String> on) throws IOException {
        for (String id : files(filesDir).keySet())
            synchronized (QuickResume.class) { if (!on.test(id) && !id.equals(starting)) remove(filesDir, id); }
    }
    static void prune(File filesDir, int keep) throws IOException {
        Map<String, Long> left = new HashMap<>();
        for (Map.Entry<String, List<Path>> game : files(filesDir).entrySet())
            left.put(game.getKey(), game.getValue().stream().filter(file -> file.endsWith(SPOT)).mapToLong(file -> file.toFile().lastModified()).max().orElse(0));
        List<String> games = new ArrayList<>(left.keySet());
        games.sort((a, b) -> Long.compare(left.get(b), left.get(a)));
        for (int i = keep; i < games.size(); i++)
            synchronized (QuickResume.class) { if (!games.get(i).equals(starting)) remove(filesDir, games.get(i)); }
    }

    static synchronized boolean forBuild(File filesDir, String build) throws IOException {
        Path stamp = filesDir.toPath().resolve(BUILD);
        if (Files.isRegularFile(stamp, NOFOLLOW) && new String(Files.readAllBytes(stamp), StandardCharsets.UTF_8).equals(build)) return false;
        boolean any = files(filesDir).values().stream().flatMap(List::stream).anyMatch(file -> file.endsWith(SPOT));
        removeAll(filesDir);
        Files.write(stamp, build.getBytes(StandardCharsets.UTF_8));
        return any;
    }
}
