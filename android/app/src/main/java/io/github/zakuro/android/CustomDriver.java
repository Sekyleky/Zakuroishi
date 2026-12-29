package io.github.zakuro.android;

import java.io.File;
import java.io.FileInputStream;
import java.io.IOException;
import java.io.InputStream;

final class CustomDriver {
    static final String UNUSABLE = "The chosen Vulkan driver is missing or damaged. The game runs on the system driver.";
    static final String STOPPED = "The chosen Vulkan driver stopped this game before its first picture last time. The game now runs on the system driver. To try again, choose the driver again under Performance.";
    static final String NEXT_START = "The next start of this game uses the system driver. To try this driver again, choose it again under Performance.";
    interface LibraryReader { String library(File folder) throws Exception; }
    static final class Start {
        final File folder; final String library, notice;
        private Start(File folder, String library, String notice) { this.folder = folder; this.library = library; this.notice = notice; }
    }

    static Start start(File files, String driver, String game) { return start(files, driver, game, GameSettings::driverLibrary); }
    static Start start(File files, String driver, String game, LibraryReader reader) {
        if (driver.isEmpty()) return new Start(null, null, null);
        if (stopped(files, driver, game)) return new Start(null, null, STOPPED);
        try {
            File home = new File(files, "drivers").getCanonicalFile(), folder = new File(home, driver).getCanonicalFile();
            if (!home.equals(folder.getParentFile()) || !folder.isDirectory()) throw new IOException("Driver folder is missing");
            String library = reader.library(folder);
            try (InputStream input = new FileInputStream(new File(folder, library))) {
                if (!arm64(GameImport.readUpTo(input, 64))) throw new IOException("Driver library is not for ARM64");
            }
            return new Start(folder, library, null);
        } catch (Exception e) { return new Start(null, null, UNUSABLE); }
    }
    static boolean arm64(byte[] h) {
        return h.length >= 64 && h[0]==127 && h[1]=='E' && h[2]=='L' && h[3]=='F'
                && h[4]==2 && h[5]==1 && h[16]==3 && h[17]==0 && (h[18]&255)==183 && h[19]==0;
    }

    static final class Watch {
        private final File files; private final String driver, game;
        private volatile boolean over;
        Watch(File files, String driver, String game) { this.files = files; this.driver = driver; this.game = game; }
        void waiting() { if (!over) waitingForPicture(files, driver, game, true); }
        void left() { waitingForPicture(files, driver, game, false); }
        void reached() { over = true; left(); }
        void failed() { waitingForPicture(files, driver, game, true); }
    }

    static void waitingForPicture(File files, String driver, String game, boolean waiting) {
        File mark = mark(files, driver, game);
        if (!waiting) { mark.delete(); return; }
        mark.getParentFile().mkdirs();
        try { mark.createNewFile(); } catch (IOException e) { android.util.Log.w("Zakuro", "Driver start not marked", e); }
    }
    static boolean stopped(File files, String driver, String game) { return mark(files, driver, game).exists(); }
    static void tryAgain(File files, String driver) {
        File[] marks = new File(files, "driver-starts").listFiles((folder, name) -> name.startsWith(driver + "."));
        if (marks != null) for (File mark : marks) mark.delete();
    }
    static boolean blamesDriver(String error) {
        String text = error == null ? "" : error.toLowerCase(java.util.Locale.ROOT);
        return text.contains("driver") || text.contains("vulkan");
    }
    private static File mark(File files, String driver, String game) { return new File(files, "driver-starts/" + driver + "." + game); }
}
