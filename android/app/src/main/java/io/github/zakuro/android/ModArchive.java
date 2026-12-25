package io.github.zakuro.android;

import java.io.*;
import java.nio.charset.StandardCharsets;
import java.nio.file.*;
import java.security.MessageDigest;
import java.security.NoSuchAlgorithmException;
import java.util.*;
import java.util.zip.*;

/**
 * Mods installed from ZIP files: data/mods/ID/NAME/ each, holding romfs/, romfs_ext/, code.bin|ips|bps, exheader.bin and
 * textures/, with a file called off when the mod is switched off. The engines lay them over the game in name order, a later
 * one winning (crates/zakuro-core/src/mods.rs). Plain Java, so it is checked on a PC.
 */
final class ModArchive {
    static final long MAX_FILE = 2L << 30, MAX_TOTAL = 4L << 30, MARGIN = 200L << 20;
    static final int MAX_ENTRIES = 65534;
    static final String OFF = "off";
    /** What is known about an installed mod: name, installed (ms), and source and version when a downloader gave them. */
    static final String INFO = "mod.properties";
    private static final List<String> CODE = Arrays.asList("code.bin", "code.ips", "code.bps", "exheader.bin");
    static final String UNKNOWN = "No mod found in this ZIP. It needs a romfs or romfs_ext folder, a code.bin, code.ips or code.bps "
            + "patch, or a texture pack. Nothing was installed.";

    /** What a downloader knows about the archive; every part is optional. size and md5 are checked before unpacking. */
    static final class Origin {
        final long size; final String md5, source, version;
        Origin(long size, String md5, String source, String version) { this.size = size; this.md5 = md5; this.source = source; this.version = version; }
        static final Origin NONE = new Origin(-1, null, null, null);
    }

    static final class Mod {
        final String name, source, version; final File dir; final boolean on, code, textures; final long bytes;
        Mod(File dir) {
            this.dir = dir; name = dir.getName(); on = !new File(dir, OFF).exists();
            boolean changes = false;
            for (String file : CODE) changes |= new File(dir, file).isFile();
            Properties info = new Properties();
            File file = new File(dir, INFO);
            if (file.isFile() && file.length() < 65536)
                try (InputStream in = new FileInputStream(file)) { info.load(in); }
                catch (IOException | IllegalArgumentException unreadable) { info.clear(); } // the mod works without it
            source = info.getProperty("source"); version = info.getProperty("version");
            code = changes; textures = new File(dir, "textures").isDirectory(); bytes = size(dir);
        }
    }

    /** Copies in to archive, never past limit, and checks it against what origin expects. in is not closed. */
    static void receive(InputStream in, File archive, long limit, Origin origin) throws IOException {
        MessageDigest md5;
        try { md5 = MessageDigest.getInstance("MD5"); } catch (NoSuchAlgorithmException e) { throw new IOException(e); }
        long copied = 0;
        try (OutputStream out = new FileOutputStream(archive)) {
            byte[] buffer = new byte[65536]; int n;
            while ((n = in.read(buffer)) != -1) {
                if ((copied += n) > limit) throw new IOException("This ZIP is too large for the free space. Nothing was installed.");
                md5.update(buffer, 0, n);
                out.write(buffer, 0, n);
            }
        }
        String got = String.format("%032x", new java.math.BigInteger(1, md5.digest()));
        if (origin.size >= 0 && copied != origin.size || origin.md5 != null && !got.equalsIgnoreCase(origin.md5))
            throw new IOException("The file is damaged or incomplete. Nothing was installed. Download it again.");
    }

    private static long size(File file) {
        if (Files.isSymbolicLink(file.toPath())) return 0;
        if (!file.isDirectory()) return file.length();
        long total = 0; File[] children = file.listFiles();
        if (children != null) for (File child : children) total += size(child);
        return total;
    }

    /** Whether a folder of data/mods/ID is an installed mod, not a part of a folder import or a leftover. Same rule as mods.rs. */
    static boolean modName(String name) {
        String lower = name.toLowerCase(Locale.ROOT);
        return !name.startsWith(".") && !lower.contains(".previous-") && !CODE.contains(lower)
                && !lower.equals("romfs") && !lower.equals("romfs_ext") && !lower.equals("exefs") && !lower.equals("textures");
    }

    /** The game's installed mods, in the order they are applied. */
    static List<Mod> list(File mods) {
        List<Mod> found = new ArrayList<>();
        File[] dirs = mods.listFiles();
        if (dirs != null) for (File dir : dirs)
            if (modName(dir.getName()) && dir.isDirectory() && !Files.isSymbolicLink(dir.toPath())) found.add(new Mod(dir));
        found.sort(Comparator.comparing(mod -> mod.name));
        return found;
    }

    /** Whether a mod that is on brings a texture pack. */
    static boolean textured(File mods) {
        for (Mod mod : list(mods)) if (mod.on && mod.textures) return true;
        return false;
    }

    static void setOn(File dir, boolean on) throws IOException {
        Path off = dir.toPath().resolve(OFF);
        if (on) Files.deleteIfExists(off);
        else if (!Files.exists(off)) Files.createFile(off);
    }

    /** Gone at once from the list and the game: renamed to a hidden name first, so a cut-off delete leaves no half mod. */
    static void delete(File dir) throws IOException {
        Path gone = dir.toPath().resolveSibling(".deleting-" + UUID.randomUUID());
        Files.move(dir.toPath(), gone, StandardCopyOption.ATOMIC_MOVE);
        SaveArchive.deleteTree(gone);
    }

    /** A folder name from the archive's name, safe and not taken in mods, in any letter case. */
    static String folderName(File mods, String displayName) {
        String name = displayName == null ? "" : displayName.trim();
        if (name.toLowerCase(Locale.ROOT).endsWith(".zip")) name = name.substring(0, name.length() - 4);
        name = name.replaceAll("[\\x00-\\x1f/\\\\:*?\"<>|]", " ").trim();
        if (name.length() > 64) name = name.substring(0, 64);
        name = name.replaceAll("^[ .]+|[ .]+$", "");
        if (name.isEmpty()) name = "Mod";
        boolean usable = modName(name);
        try { SaveArchive.validateParts(name); } catch (IOException reserved) { usable = false; }
        if (!usable) name = "Mod " + name.replace('.', ' ').trim();
        Set<String> taken = new HashSet<>();
        String[] there = mods.list();
        if (there != null) for (String other : there) taken.add(other.toLowerCase(Locale.ROOT));
        String free = name;
        for (int n = 2; taken.contains(free.toLowerCase(Locale.ROOT)); n++) free = name + " " + n;
        return free;
    }

    /**
     * Unpacks archive into its own new folder of mods and returns that folder. Everything is written under stage (a new
     * empty folder on the same filesystem as mods; the caller removes it) and moved into place in one rename, so a failure
     * installs nothing. usable is the free space there.
     */
    static File install(File archive, File stage, File mods, String titleId, String displayName, Origin origin, long usable) throws IOException {
        List<SaveArchive.CentralEntry> entries = SaveArchive.entries(archive.toPath(), MAX_ENTRIES, MAX_FILE, MAX_TOTAL);
        List<String> files = new ArrayList<>();
        for (SaveArchive.CentralEntry entry : entries) {
            boolean folder = entry.name.endsWith("/");
            if (junk(entry.name)) continue;
            SaveArchive.validateParts(folder ? entry.name.substring(0, entry.name.length() - 1) : entry.name);
            if ((entry.type == 0040000 && !folder) || (entry.type == 0100000 && folder) || (folder && entry.size != 0))
                throw new IOException("Invalid ZIP directory entry: " + entry.raw);
            if (!folder) files.add(entry.name);
        }
        Map<String, String> layout = layout(files, titleId);
        long total = 0;
        for (SaveArchive.CentralEntry entry : entries) if (layout.containsKey(entry.name)) total += entry.size;
        if (total > usable - MARGIN) throw new IOException("Not enough free space to unpack this mod. Nothing was installed.");

        Path out = stage.toPath().resolve("mod");
        Files.createDirectory(out);
        out = out.toRealPath();
        try (ZipInputStream zip = new ZipInputStream(new BufferedInputStream(new FileInputStream(archive)))) {
            for (SaveArchive.CentralEntry expected : entries) {
                ZipEntry entry = zip.getNextEntry();
                if (entry == null || !entry.getName().equals(expected.raw)) throw new IOException("ZIP headers disagree");
                String to = layout.get(expected.name);
                if (to != null) {
                    Path target = out.resolve(to).normalize();
                    if (!target.startsWith(out)) throw new IOException("Unsafe ZIP destination");
                    Files.createDirectories(target.getParent());
                    if (!target.getParent().toRealPath().startsWith(out)) throw new IOException("Unsafe ZIP destination");
                    try (OutputStream file = Files.newOutputStream(target, StandardOpenOption.CREATE_NEW)) {
                        SaveArchive.inflate(zip, expected, file);
                    }
                }
                zip.closeEntry();
            }
        }
        Properties info = new Properties();
        if (displayName != null) info.setProperty("name", displayName);
        if (origin.source != null) info.setProperty("source", origin.source);
        if (origin.version != null) info.setProperty("version", origin.version);
        info.setProperty("installed", String.valueOf(System.currentTimeMillis()));
        try (OutputStream file = Files.newOutputStream(out.resolve(INFO), StandardOpenOption.CREATE_NEW)) { info.store(file, null); }
        Files.createDirectories(mods.toPath());
        File installed = new File(mods, folderName(mods, displayName));
        // without REPLACE_EXISTING a folder that appeared meanwhile is never written over
        Files.move(out, installed.toPath());
        return installed;
    }

    private static boolean junk(String name) {
        for (String part : name.split("/")) {
            if (part.equals("__MACOSX") || part.equals(".DS_Store") || part.startsWith("._")
                    || part.equalsIgnoreCase("Thumbs.db") || part.equalsIgnoreCase("desktop.ini")) return true;
        }
        return false;
    }

    /**
     * Which files of the archive to unpack, and where in the mod's folder. The mod is found at the top, under a wrapper
     * folder, a title-id folder or Luma's luma/titles/ID; folders of other games are never taken.
     */
    static Map<String, String> layout(List<String> files, String titleId) throws IOException {
        Set<String> roots = new TreeSet<>(), packs = new TreeSet<>(), dumped = new TreeSet<>();
        boolean otherGame = false;
        for (String file : files) {
            String[] parts = file.split("/");
            String lower = parts[parts.length - 1].toLowerCase(Locale.ROOT);
            int marker = -1;
            for (int i = 0; i < parts.length - 1 && marker < 0; i++) {
                String dir = parts[i].toLowerCase(Locale.ROOT);
                if (dir.equals("romfs") || dir.equals("romfs_ext")) marker = i;
                else if (dir.equals("exefs") && i == parts.length - 2 && CODE.contains(lower)) marker = i;
            }
            if (marker < 0 && CODE.contains(lower)) marker = parts.length - 1;
            boolean pack = marker < 0 && lower.equals("pack.json"), picture = marker < 0 && lower.startsWith("tex1_") && lower.endsWith(".png");
            if (marker < 0 && !pack && !picture) continue;
            int depth = marker >= 0 ? marker : parts.length - 1;
            if (otherGame(parts, depth, titleId)) { otherGame = true; continue; }
            (marker >= 0 ? roots : pack ? packs : dumped).add(prefix(parts, depth));
        }
        String mod = choose(roots, titleId);
        // a pack says where it starts with pack.json; without one it starts where all its pictures meet
        String textures = null;
        if (!packs.isEmpty()) textures = choose(packs, titleId);
        else if (!dumped.isEmpty()) {
            textures = dumped.iterator().next();
            for (String dir : dumped) while (!dir.startsWith(textures)) textures = textures.substring(0, textures.lastIndexOf('/', textures.length() - 2) + 1);
        }
        Map<String, String> layout = new LinkedHashMap<>();
        Set<String> taken = new HashSet<>();
        for (String file : files) {
            String to = null;
            if (mod != null && file.startsWith(mod)) {
                String rest = file.substring(mod.length()), lower = rest.toLowerCase(Locale.ROOT);
                int slash = rest.indexOf('/');
                String top = slash < 0 ? "" : lower.substring(0, slash);
                if (top.equals("romfs") || top.equals("romfs_ext")) to = top + rest.substring(slash);
                else if (top.equals("exefs")) { if (CODE.contains(lower.substring(6))) to = lower.substring(6); }
                else if (CODE.contains(lower)) to = lower;
                else if (top.equals("textures")) to = "textures" + rest.substring(slash);
            }
            if (to == null && textures != null && file.startsWith(textures)) {
                String rest = file.substring(textures.length()), lower = rest.toLowerCase(Locale.ROOT);
                // not the mod's own files again, when both start in the same folder
                boolean part = mod != null && (lower.startsWith("romfs/") || lower.startsWith("romfs_ext/") || lower.startsWith("exefs/") || CODE.contains(lower));
                if (!part && (lower.endsWith(".png") || lower.equals("pack.json") || lower.endsWith("/pack.json")))
                    to = "textures/" + (lower.startsWith("textures/") ? rest.substring(9) : rest);
            }
            if (to == null) continue;
            if (!taken.add(to.toLowerCase(Locale.ROOT)))
                throw new IOException("The ZIP has " + to + " twice. Nothing was installed.");
            layout.put(file, to);
        }
        if (layout.isEmpty()) throw new IOException(otherGame ? "This ZIP only has mods for other games. Nothing was installed." : UNKNOWN);
        return layout;
    }

    private static boolean otherGame(String[] parts, int depth, String titleId) {
        for (int i = 0; i < depth; i++)
            if (parts[i].matches("(?i)[0-9a-f]{16}") && !parts[i].equalsIgnoreCase(titleId)) return true;
        return false;
    }

    private static String prefix(String[] parts, int depth) {
        StringBuilder path = new StringBuilder();
        for (int i = 0; i < depth; i++) path.append(parts[i]).append('/');
        return path.toString();
    }

    /** The one folder the mod starts in: the shallowest, the one named for the game among several, or none at all. */
    private static String choose(Set<String> found, String titleId) throws IOException {
        if (found.isEmpty()) return null;
        int best = Integer.MAX_VALUE;
        for (String dir : found) best = Math.min(best, dir.split("/", -1).length);
        List<String> shallow = new ArrayList<>(), named = new ArrayList<>();
        for (String dir : found) if (dir.split("/", -1).length == best) {
            shallow.add(dir);
            if (dir.toUpperCase(Locale.ROOT).endsWith(titleId.toUpperCase(Locale.ROOT) + "/")) named.add(dir);
        }
        if (named.size() == 1) return named.get(0);
        if (shallow.size() > 1) throw new IOException("Several mods are in this ZIP. Add one mod per ZIP. Nothing was installed.");
        return shallow.get(0);
    }
}
