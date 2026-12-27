package io.github.zakuro.android;

import java.io.*;
import java.util.*;

/** Pure host checks of the menu music: what should sound when, the settings file entry, the song size limit. */
public final class MenuMusicCheck {
    private static void require(boolean ok) { if (!ok) throw new AssertionError(); }
    private static int want(int track, boolean visible, boolean game, boolean lost, boolean paused, boolean song) {
        return MenuMusic.want(track, 40, visible, game, lost, paused, song);
    }

    public static void main(String[] args) throws IOException {
        for (int t = 1; t < MenuMusic.CUSTOM; t++) require(want(t, true, false, false, false, false) == t);
        require(want(MenuMusic.CUSTOM, true, false, false, false, true) == MenuMusic.CUSTOM);
        require(want(MenuMusic.CUSTOM, true, false, false, false, false) == MenuMusic.LOFI); // no song: the default
        require(want(MenuMusic.OFF, true, false, false, false, true) == MenuMusic.QUIET);
        require(MenuMusic.want(MenuMusic.LOFI, 0, true, false, false, false, false) == MenuMusic.QUIET); // silent is off
        require(want(MenuMusic.LOFI, false, false, false, false, false) == MenuMusic.QUIET); // background, screen off, a game
        require(want(MenuMusic.LOFI, true, true, false, false, false) == MenuMusic.QUIET);  // a game on another display
        require(want(MenuMusic.LOFI, true, false, true, false, false) == MenuMusic.QUIET);  // focus gone for good
        require(want(MenuMusic.LOFI, true, false, false, true, false) == MenuMusic.PAUSE);  // focus gone for a moment
        require(want(MenuMusic.LOFI, false, false, false, true, false) == MenuMusic.QUIET);

        // where a start gets the track: the decoded loop if there is one, else the player at once, decoding only if nothing does yet
        for (int i = 0; i < 8; i++) {
            boolean memory = (i & 1) != 0, cached = (i & 2) != 0, decoding = (i & 4) != 0;
            require(MenuMusic.source(memory, cached, decoding)
                    == (memory ? MenuMusic.MEMORY : cached ? MenuMusic.CACHE : decoding ? MenuMusic.PLAYER : MenuMusic.PLAYER_AND_DECODE));
        }
        File folder = java.nio.file.Files.createTempDirectory("menu-music-check").toFile(), file = new File(folder, "pcm");
        byte[] pcm = new byte[(1 << 20) * 2 + 12], back = new byte[pcm.length];
        new Random(1).nextBytes(pcm);
        require(MenuMusic.readCache(file, "a", back) == 0); // none yet
        require(MenuMusic.writeCache(file, "a", 48000, pcm, () -> true) && MenuMusic.readCache(file, "a", back) == 48000 && Arrays.equals(pcm, back));
        require(MenuMusic.readCache(file, "b", back) == 0 && MenuMusic.readCache(file, "a", new byte[pcm.length - 4]) == 0); // another track or length
        require(!MenuMusic.writeCache(file, "b", 48000, pcm, () -> false) && folder.list().length == 1 && MenuMusic.readCache(file, "a", back) == 48000); // stopped
        try (RandomAccessFile cut = new RandomAccessFile(file, "rw")) { cut.setLength(cut.length() - 1); }
        require(MenuMusic.readCache(file, "a", back) == 0);
        try (RandomAccessFile zero = new RandomAccessFile(file, "rw")) { zero.write(new byte[64]); }
        require(MenuMusic.readCache(file, "a", back) == 0);
        require(!MenuMusic.writeCache(new File(folder, "none/pcm"), "a", 48000, pcm, () -> true)); // no folder
        require(file.delete() && folder.delete());

        Map<String, Object> entry = new LinkedHashMap<>();
        entry.put("track", "galaxy"); entry.put("volume", 55);
        require(Arrays.equals(MenuMusic.parse(entry), new int[]{4, 55}));
        for (Object[] bad : new Object[][]{{"track", "other"}, {"volume", 101}, {"volume", "40"}, {"extra", 1}}) {
            Map<String, Object> wrong = new LinkedHashMap<>(entry); wrong.put((String) bad[0], bad[1]);
            try { MenuMusic.parse(wrong); throw new AssertionError("Accepted " + bad[0]); } catch (IllegalArgumentException refused) { }
        }

        ByteArrayOutputStream out = new ByteArrayOutputStream();
        require(MenuMusic.copy(new ByteArrayInputStream(new byte[100]), out, 100) && out.size() == 100);
        require(!MenuMusic.copy(new ByteArrayInputStream(new byte[101]), new ByteArrayOutputStream(), 100));
    }
}
