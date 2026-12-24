package io.github.zakuro.android;

import java.io.*;
import java.nio.charset.StandardCharsets;
import java.util.*;

/**
 * One game's clips, files/clips/<TITLE ID>/<name>.clip with a picture <name>.png beside it. The native side writes them.
 * They hold game memory: never shared, exported or copied off the device.
 */
final class Clips {
    static final class Clip {
        final File file; final long ticks, date;
        Clip(File file, long ticks) { this.file = file; this.ticks = ticks; this.date = file.lastModified(); }
        String name() { return file.getName().substring(0, file.getName().length() - 5); }
        File picture() { return new File(file.getParentFile(), name() + ".png"); }
    }
    static File folder(File files, String id) { return new File(files, "clips/" + id); }
    /** Newest first; a file without the header is not listed. */
    static List<Clip> list(File folder) {
        List<Clip> clips = new ArrayList<>();
        File[] files = folder.listFiles(f -> f.isFile() && f.getName().length() > 5 && f.getName().endsWith(".clip"));
        if (files != null) for (File f : files) { long ticks = ticks(f); if (ticks >= 0) clips.add(new Clip(f, ticks)); }
        clips.sort((a, b) -> a.date != b.date ? Long.compare(b.date, a.date) : a.name().compareTo(b.name()));
        return clips;
    }
    /** The length in 1/60 s from the 20-byte first line "ZKCLIP 1 0000001234\n"; 0 = unknown (cut off), -1 = not a clip. */
    static long ticks(File clip) {
        byte[] head = new byte[20];
        try (DataInputStream in = new DataInputStream(new FileInputStream(clip))) { in.readFully(head); }
        catch (IOException e) { return -1; }
        String line = new String(head, StandardCharsets.US_ASCII);
        return line.matches("ZKCLIP 1 [0-9]{10}\n") ? Long.parseLong(line.substring(9, 19)) : -1;
    }
    /** "1:05"; empty when unknown. */
    static String length(long ticks) { if (ticks <= 0) return ""; long s = (ticks + 30) / 60; return String.format(Locale.ROOT, "%d:%02d", s / 60, s % 60); }
    /** Renames the clip and its picture; false for a name a file can't have or one already taken. */
    static boolean rename(Clip clip, String to) {
        String name = to.trim();
        if (name.isEmpty() || name.length() > 40 || name.startsWith(".") || name.matches("(?s).*[\\\\/:*?\"<>|\\p{Cntrl}].*")) return false;
        if (name.equals(clip.name())) return true;
        File folder = clip.file.getParentFile(), target = new File(folder, name + ".clip"), picture = clip.picture();
        if (target.exists() || !clip.file.renameTo(target)) return false;
        if (picture.isFile()) picture.renameTo(new File(folder, name + ".png"));
        return true;
    }
    static void delete(Clip clip) { clip.picture().delete(); clip.file.delete(); }
}
