package io.github.zakuro.android;

import android.app.ActivityManager;
import android.content.Context;
import android.content.SharedPreferences;
import android.os.Process;
import android.os.SystemClock;
import android.util.Log;
import java.io.File;
import java.io.IOException;
import java.io.InputStream;
import java.nio.charset.StandardCharsets;
import java.nio.channels.FileChannel;
import java.nio.channels.FileLock;
import java.nio.file.StandardOpenOption;
import java.nio.file.Files;
import java.util.ArrayDeque;
import java.util.ArrayList;
import java.util.Deque;
import java.util.List;
import java.util.Map;
import java.util.TreeMap;

final class ShaderScan {
    private static final String HEADER = "zakuro-scan 1";
    private static final long LONGEST_SCAN_MS = 5 * 60_000, LOOK_MS = 100, BUILD_WAIT_MS = 1000;
    private static final long LARGEST_FILE = 512L << 20;
    private static final int MOST_TRIES = 2, STACK_BYTES = 8 << 20;

    private static final Deque<Game> waiting = new ArrayDeque<>();
    private static Thread worker, scanner;
    private static Game scanned;
    private static volatile boolean libraryOpen;

    private ShaderScan() {}

    private static final class Game {
        final String id;
        final File version;
        final boolean justImported;
        volatile boolean gaveWay;
        Game(String id, File version, boolean justImported) { this.id = id; this.version = version; this.justImported = justImported; }
    }

    private static native String scan(String rom, String lists, String out, long largest) throws IOException;

    static Thread atLaunch(Context context, File rom, File data) {
        Context app = context.getApplicationContext();
        File out = new File(data, "vertex"), tries = new File(data, "vertex.tries");
        String build = GameLaunch.build(app);
        if (!rom.isFile() || !data.isDirectory() && !data.mkdirs() || done(rom, out) || readTries(tries, build) >= MOST_TRIES) return null;
        Thread task = new Thread(null, () -> {
            try {
                lockedScan(app, rom, out, tries, new File(app.getCacheDir(), "launch-shader-lists"), build, true);
            } catch (Exception | LinkageError failure) {
                if (!Thread.currentThread().isInterrupted()) Log.w("Zakuro", "Launch shader scan could not finish: " + failure.getClass().getSimpleName());
            }
        }, "launch-shader-scan", STACK_BYTES);
        task.start();
        return task;
    }

    static void ensure(Context context, String id, File version) {
        try {
            if (!switchedOn(settings(context), id)) return;
            synchronized (waiting) {
                waiting.removeIf(game -> game.id.equals(id));
                waiting.addFirst(new Game(id, version, true));
                startWorker(context.getApplicationContext());
            }
        } catch (Throwable scanIsOptional) { Log.w("Zakuro", "Shader scan did not start", scanIsOptional); }
    }

    static void libraryOpened(Context context) {
        libraryOpen = true;
        Context app = context.getApplicationContext();
        new Thread(() -> {
            try {
                List<Game> unscanned = unscanned(app);
                synchronized (waiting) {
                    for (Game game : unscanned) if (waiting.stream().noneMatch(other -> other.id.equals(game.id))) waiting.addLast(game);
                    startWorker(app);
                }
            } catch (Exception e) { Log.w("Zakuro", "Shader scan did not start", e); }
        }, "shader-scan-list").start();
    }

    static void libraryClosed() {
        libraryOpen = false;
        synchronized (waiting) {
            if (scanned == null || scanned.justImported) return;
            scanned.gaveWay = true;
            scanner.interrupt();
        }
    }

    private static List<Game> unscanned(Context app) {
        SharedPreferences normal = app.getSharedPreferences("played", Context.MODE_MULTI_PROCESS), low = app.getSharedPreferences("played_low", Context.MODE_MULTI_PROCESS);
        Map<String, Long> lastPlayed = new TreeMap<>();
        for (String id : GameImport.importedIds(app.getFilesDir())) lastPlayed.put(id, Math.max(normal.getLong(id + ".last", 0), low.getLong(id + ".last", 0)));
        String build = GameLaunch.build(app);
        Map<String, ?> settings = settings(app);
        List<Game> found = new ArrayList<>();
        for (String id : lastPlayedFirst(lastPlayed)) {
            try {
                File version = GameImport.active(app, id);
                if (needed(settings, id, version, build)) found.add(new Game(id, version, false));
            } catch (IOException notPlayable) { }
        }
        return found;
    }

    static List<String> lastPlayedFirst(Map<String, Long> lastPlayed) {
        List<String> ids = new ArrayList<>(lastPlayed.keySet());
        ids.sort((a, b) -> Long.compare(lastPlayed.get(b), lastPlayed.get(a)));
        return ids;
    }

    private static void startWorker(Context app) {
        if (worker != null || waiting.isEmpty()) return;
        Thread fresh = new Thread(() -> work(app), "shader-scan");
        fresh.start();
        worker = fresh;
    }

    private static void work(Context app) {
        File lists = new File(app.getCacheDir(), "shader-lists");
        GameImport.remove(lists);
        try {
            for (Game game; (game = next(app, lists)) != null; ) {
                try { scanGame(app, game, lists); }
                catch (Exception e) { Log.w("Zakuro", "Shader scan failed", e); }
            }
        } catch (Throwable scanIsOptional) {
            Log.w("Zakuro", "Shader scans stopped", scanIsOptional);
            synchronized (waiting) { worker = null; }
        }
    }

    private static Game next(Context app, File lists) {
        for (;;) {
            synchronized (waiting) {
                Game game = waiting.peekFirst();
                if (game == null || !allowed(app, game)) { GameImport.remove(lists); worker = null; return null; }
                if (!BuildService.running()) return waiting.pollFirst();
            }
            SystemClock.sleep(BUILD_WAIT_MS);
        }
    }

    private static boolean allowed(Context app, Game game) { return (game.justImported || libraryOpen) && !gameShown(app); }

    private static boolean gameShown(Context app) {
        List<ActivityManager.RunningAppProcessInfo> all = app.getSystemService(ActivityManager.class).getRunningAppProcesses();
        if (all != null) for (ActivityManager.RunningAppProcessInfo process : all)
            if ((process.processName.endsWith(":game") || process.processName.endsWith(":lowpower"))
                    && process.importance <= ActivityManager.RunningAppProcessInfo.IMPORTANCE_VISIBLE) return true;
        return false;
    }

    private static void scanGame(Context app, Game game, File lists) throws Exception {
        String build = GameLaunch.build(app);
        if (!needed(settings(app), game.id, game.version, build)) return;
        Throwable[] failure = {null};
        Thread scanning = new Thread(null, () -> {
            try {
                lockedScan(app, rom(game.version), folder(game.version), triesFile(game.version), lists, build, false);
            } catch (Throwable e) { failure[0] = e; }
        }, "shader-scanner", STACK_BYTES);
        long started = SystemClock.elapsedRealtime();
        game.gaveWay = false;
        synchronized (waiting) { scanning.start(); scanner = scanning; scanned = game; }
        while (scanning.isAlive()) {
            scanning.join(LOOK_MS);
            if (!allowed(app, game) || BuildService.running()) game.gaveWay = true;
            if (game.gaveWay || SystemClock.elapsedRealtime() - started > LONGEST_SCAN_MS) scanning.interrupt();
        }
        synchronized (waiting) { scanner = null; scanned = null; }
        long took = SystemClock.elapsedRealtime() - started;
        if (game.gaveWay) {
            synchronized (waiting) { if (waiting.stream().noneMatch(other -> other.id.equals(game.id))) waiting.addFirst(game); }
        } else if (failure[0] != null) {
            Log.w("Zakuro", "Shader scan gave up after " + took + " ms: " + (failure[0] instanceof IOException ? failure[0].getMessage() : failure[0].getClass().getSimpleName()));
        }
    }

    private static void lockedScan(Context app, File rom, File out, File tries, File lists, String build, boolean atLaunch) throws Exception {
        Process.setThreadPriority(Process.THREAD_PRIORITY_BACKGROUND);
        File lockFile = new File(app.getCacheDir(), "shader-scan.lock");
        try (FileChannel channel = FileChannel.open(lockFile.toPath(), StandardOpenOption.CREATE, StandardOpenOption.WRITE)) {
            FileLock acquired = channel.tryLock();
            while (acquired == null && atLaunch) {
                Thread.sleep(LOOK_MS);
                acquired = channel.tryLock();
            }
            if (acquired == null) return;
            try (FileLock held = acquired) {
                ActivityManager.MemoryInfo memory = new ActivityManager.MemoryInfo();
                app.getSystemService(ActivityManager.class).getMemoryInfo(memory);
                int count = readTries(tries, build);
                if (memory.lowMemory || out.getParentFile().getUsableSpace() < (128L << 20)
                        || count >= MOST_TRIES || done(rom, out) || Thread.currentThread().isInterrupted()) return;
                copyLists(app, lists);
                System.loadLibrary("zakuro_lowpower");
                if (Thread.currentThread().isInterrupted()) return;
                writeAttempt(tries, build, count + 1);
                long started = SystemClock.elapsedRealtime();
                try {
                    String summary = scan(rom.getPath(), lists.getPath(), out.getPath(), largestFile(memory.availMem));
                    Files.deleteIfExists(tries.toPath());
                    Log.i("Zakuro", "Shader scan in " + (SystemClock.elapsedRealtime() - started) + " ms: " + summary);
                } catch (IOException e) {
                    if (!Thread.interrupted()) throw e;
                    try {
                        writeAttempt(tries, build, count);
                        Log.i("Zakuro", "Shader scan deferred");
                    } finally {
                        Thread.currentThread().interrupt();
                    }
                }
            }
        }
    }

    private static void copyLists(Context app, File lists) throws IOException {
        if (lists.isDirectory()) return;
        String[] titles = app.getAssets().list("titles");
        Files.createDirectories(lists.toPath());
        if (titles != null) for (String title : titles) {
            if (!title.matches("[0-9A-F]{16}")) continue;
            try (InputStream shipped = app.getAssets().open("titles/" + title + "/shaders.txt")) {
                File list = new File(lists, title + "/shaders.txt");
                Files.createDirectories(list.getParentFile().toPath());
                Files.copy(shipped, list.toPath());
            } catch (java.io.FileNotFoundException titleHasNoList) { }
        }
    }

    static long largestFile(long freeMemory) { return Math.min(LARGEST_FILE, freeMemory / 4); }

    private static Map<String, ?> settings(Context context) { return GameSettings.preferences(context).getAll(); }

    static boolean switchedOn(Map<String, ?> settings, String id) { return GameSettings.from(settings, id).prepareFromGame(); }

    static boolean needed(Map<String, ?> settings, String id, File version, String build) {
        return switchedOn(settings, id) && !done(version) && tries(version, build) < MOST_TRIES;
    }

    static boolean done(File version) {
        return done(rom(version), folder(version));
    }

    private static boolean done(File rom, File folder) {
        String[] lines = read(new File(folder, "scan.txt")).split("\n", -1);
        return lines.length == 5 && lines[0].equals(HEADER) && lines[1].equals(Long.toString(rom.length()));
    }

    static int tries(File version, String build) {
        return readTries(triesFile(version), build);
    }

    private static int readTries(File file, String build) {
        String[] lines = read(file).split("\n", -1);
        return lines.length == 2 && lines[0].equals(build) && lines[1].matches("[0-9]") ? Integer.parseInt(lines[1]) : 0;
    }

    static void writeTries(File version, String build, int tries) throws IOException {
        writeAttempt(triesFile(version), build, tries);
    }

    private static void writeAttempt(File file, String build, int tries) throws IOException {
        Files.write(file.toPath(), (build + "\n" + tries).getBytes(StandardCharsets.UTF_8));
    }

    static boolean owns(String nameInImport) { return nameInImport.matches("data/vertex(\\.new)?/[^/]+|data/vertex\\.tries"); }

    private static File rom(File version) { return new File(version, "game/game.3ds"); }
    private static File folder(File version) { return new File(version, "data/vertex"); }
    private static File triesFile(File version) { return new File(version, "data/vertex.tries"); }

    private static String read(File file) {
        try (InputStream in = Files.newInputStream(file.toPath())) { return new String(GameImport.readUpTo(in, 256), StandardCharsets.UTF_8); }
        catch (IOException missing) { return ""; }
    }
}
