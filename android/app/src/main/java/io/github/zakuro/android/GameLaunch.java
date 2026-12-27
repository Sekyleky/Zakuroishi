package io.github.zakuro.android;

import android.content.Context;
import android.content.Intent;
import java.io.File;
import java.io.FileInputStream;

/** Both launchers resolve installed files here; external Intents cannot select native code. */
final class GameLaunch {
    static Intent intent(Context context, String id) throws Exception {
        if (id == null || !id.matches("[0-9A-F]{16}")) throw new java.io.IOException("Invalid game ID");
        SaveExport.giveWay(id); // the game needs the save lock next
        File version = GameImport.active(context,id);
        GameSettings settings = GameSettings.load(context,id);
        if (settings.flag("low_power")) return lowPower(context,id,version,settings);
        boolean customDriver = settings.flag("custom_driver") && !settings.driver.isEmpty(); // the driver itself says whether it has 1.3
        if (!DeviceSpecs.normalAllowed(DeviceSpecs.vulkan(context), customDriver))
            throw new java.io.IOException("This device has no Vulkan 1.3, which the normal mode needs. "
                    + (DeviceSpecs.adreno() ? "Import a newer driver in this game's Performance settings, or turn on Low-performance mode there."
                    : "Turn on Low-performance mode in this game's Performance settings."));
        // No library: the game runs in the interpreter, so there is nothing to check.
        if (settings.flag("aot") && new File(version,"code/title.so").isFile()) try (java.nio.channels.FileChannel code = new FileInputStream(new File(version,"code/title.so")).getChannel()) {
            NativeLibrary.inspect(code).requireCompatible();
        }
        Intent intent = new Intent(context,Game.class);
        intent.putExtra("game",new File(version,"game").getAbsolutePath());
        intent.putExtra("code",new File(version,"code/title.so").getAbsolutePath());
        intent.putExtra("data",new File(version,"data").getAbsolutePath());
        intent.putExtra("console_id",consoleId(context)); // the game uses it only in a local wireless room
        intent.putExtra("addons",GameImport.addonsDir(context,id).getAbsolutePath()); // updates and DLC, kept across re-imports
        intent.putExtra("camera",GameImport.cameraFile(context,id).getAbsolutePath()); // the cameras' picture, when one was chosen
        // stable has no network permission: no rooms. An extra, not the settings, so a restart from the game (a copy of this intent) keeps it
        intent.putExtra("rooms",GameImport.nightly(context));
        settings.apply(context,intent,version);
        return intent;
    }
    /** Quick Resume: asks when there is a kept spot, then starts: true = load resume.state, null = the game looks itself (see resume()).
     *  Closing the question without a choice (B, Back, Close, a tap outside) or removing the spot runs cancel and starts nothing. */
    static void askResume(android.app.Activity a, String id, java.util.function.Consumer<Boolean> start, Runnable cancel) {
        QuickResume.starting(id); // before the look: from here on the clean-up leaves this spot alone
        Boolean can = canResume(a, id);
        if (can == null || !can) { start.accept(can); return; }
        Boolean[] resume = {null};
        String saving = QuickResume.midSave(QuickResume.header(spot(a, id))) ? "The game was saving when you left. Resuming may let it finish.\n\n" : "";
        new android.app.AlertDialog.Builder(a).setTitle("Quick Resume")
                .setMessage(saving + "Start fresh starts from the title screen. The kept spot is replaced when you leave.")
                .setPositiveButton("Resume", (d, w) -> resume[0] = true).setNegativeButton("Start fresh", (d, w) -> resume[0] = false)
                .setNeutralButton("Remove from Quick Resume", (d, w) -> {
                    boolean gone;
                    try { gone = QuickResume.remove(a.getFilesDir(), id); } catch (java.io.IOException e) { gone = false; }
                    android.widget.Toast.makeText(a, gone ? "Removed. Your saves are kept." : "The kept spot could not be removed.", android.widget.Toast.LENGTH_SHORT).show();
                })
                .setOnDismissListener(d -> { if (resume[0] != null) start.accept(resume[0]); else { QuickResume.starting(null); cancel.run(); } }).show();
    }
    /** Above this much save data the native side keeps no spot (MOST_KEPT_SAVES in zakuro-core's clip.rs). */
    static final long MOST_KEPT_SAVES = 512L << 20;
    /** What leaving a game costs, for the question before it. kept: a spot is asked for; saving: the game may still be writing its save. */
    static String leaving(boolean kept, long saveBytes, boolean saving, String lost) {
        kept &= saveBytes <= MOST_KEPT_SAVES;
        if (saving) return "The game is still saving. " + (kept ? "Your spot is kept: resume it next time so that the save can finish."
                : "Leaving now can damage the in-game save. Choose Cancel and let the game run for a moment first.");
        return kept ? "Your spot is kept, so you can continue next time. Saving inside the game is still the safe way." : lost;
    }
    /** Puts askResume's answer into the game's intent. */
    static Intent resume(Intent game, Boolean answer) {
        return answer == null ? game.putExtra("resume_if_kept", true) : game.putExtra("resume", (boolean) answer);
    }
    /**
     * Whether to ask at a launch. The native side has the last word: it compares the saves themselves before it loads a spot.
     * Null while a game still holds the saves, as just after Exit: it may be writing its spot, so the next one looks once it has them.
     */
    static Boolean canResume(Context context, String id) {
        if (!on(context, id)) return false;
        try { QuickResume.forBuild(context.getFilesDir(), build(context)); } // before the lock below, which would keep this game's old spot
        catch (Exception e) { return false; }
        // an export that is reading the save holds the lock itself, and then no game does
        try (SaveArchive.Guard guard = SaveExport.giveWay(id) ? null : SaveArchive.lock(context.getFilesDir(), id)) {
            return kept(context, id);
        } catch (Exception e) {
            if (SaveArchive.IN_USE.equals(e.getMessage())) return null;
            return false; // start normally
        }
    }
    private static boolean on(Context context, String id) {
        try {
            GameSettings settings = GameSettings.load(context, id);
            return settings.flag("resume_state") && !settings.flag("low_power");
        } catch (Exception e) { return false; }
    }
    /** Whether the game seems to have a usable kept spot: Quick Resume is on for it, and the spot has its header and is newer than the saves. */
    static boolean kept(Context context, String id) {
        try {
            if (!on(context, id)) return false;
            // the spot belongs to the built-in mods it was kept with: with others the native side looks in another folder
            if (!mods(context, id).equals(context.getSharedPreferences("played", Context.MODE_MULTI_PROCESS).getString(id + ".stateMods", ""))) return false;
            QuickResume.forBuild(context.getFilesDir(), build(context));
            File spot = spot(context, id);
            return QuickResume.header(spot) != null && newer(spot, SaveArchive.userDir(context.getFilesDir(), id));
        } catch (Exception e) { return false; }
    }
    /** The built-in mods chosen for a game, in one order. Game stores it as .stateMods beside the folder they make, .stateKey. */
    static String mods(Context context, String id) { return String.join("+", new java.util.TreeSet<>(GameSettings.load(context, id).gameMods)); }
    /** resume.state of the mod selection the game last ran with. */
    private static File spot(Context context, String id) {
        try {
            File states = new File(GameImport.active(context, id), "data/states/" + id);
            String key = context.getSharedPreferences("played", Context.MODE_MULTI_PROCESS).getString(id + ".stateKey", "");
            if (key.matches("[a-f0-9]{64}")) states = new File(states, key); // as Game.stateFile
            return new File(states, "resume.state");
        } catch (java.io.IOException e) { throw new IllegalStateException(e); }
    }
    /** Drops the spots of another build and of games with the setting off, then the ones past "Games kept". Off the UI thread, and not as a game ends: it is still writing its spot. True when an app update cleared some. */
    static boolean tidySpots(Context context) {
        boolean cleared = false;
        try {
            cleared = QuickResume.forBuild(context.getFilesDir(), build(context));
            QuickResume.dropOff(context.getFilesDir(), id -> GameSettings.load(context, id).flag("resume_state"));
            QuickResume.prune(context.getFilesDir(), (int) GameSettings.load(context, GameSettings.DEFAULTS).number("resume_keep"));
        } catch (Exception e) { android.util.Log.w("Zakuro", "Quick Resume clean-up", e); }
        return cleared;
    }
    /** The install time too: nightlies and local builds share a version code. */
    static String build(Context context) {
        try {
            android.content.pm.PackageInfo app = context.getPackageManager().getPackageInfo(context.getPackageName(), 0);
            return app.getLongVersionCode() + " " + app.lastUpdateTime;
        } catch (android.content.pm.PackageManager.NameNotFoundException e) { throw new IllegalStateException(e); }
    }
    /**
     * Only a state newer than everything in the game's saves is offered, so an old one never hides newer progress. No save
     * folder means no: the import and every normal start make it, so a state without one outlived saves that were deleted.
     */
    static boolean newer(File state, java.nio.file.Path saves) {
        if (!state.isFile() || state.length() == 0 || !java.nio.file.Files.exists(saves)) return false;
        long time = state.lastModified();
        try (java.util.stream.Stream<java.nio.file.Path> all = java.nio.file.Files.walk(saves)) { // links are not followed
            return all.allMatch(path -> path.toFile().lastModified() < time);
        } catch (java.io.IOException | java.io.UncheckedIOException e) { return false; }
    }
    /** Low-performance mode: Pocket Native's engine in its own process, with code built for it and the same saves. */
    private static Intent lowPower(Context context, String id, File version, GameSettings settings) throws Exception {
        File code = new File(version, NativeLibrary.LOW_POWER);
        if (!code.isFile()) throw new java.io.IOException("Low-performance mode needs its own game code. With the mode on, choose Build on device in this game's settings "
                + "(or Add or replace native game code with a title.so built for it), or turn the mode off in Performance settings.");
        boolean unchecked;
        try (java.nio.channels.FileChannel file = new FileInputStream(code).getChannel()) {
            NativeLibrary.Info info = NativeLibrary.inspect(file); info.requireUsable();
            if (!info.fastMemory) throw new java.io.IOException("This game code is not for low-performance mode. Import it again.");
            try { NativeLibrary.requireTitle(info.title, id); } catch (java.io.IOException anotherGame) {
                return new Intent(Intent.ACTION_VIEW, android.net.Uri.parse("zakuro://game/" + id), context, FrontendLaunch.class).putExtra("stale", true);
            }
            unchecked = info.title == 0;
        }
        // it runs the base game on the same save: a game with an update or DLC gets a copy of the save and a question first
        // FrontendLaunch makes the copy, off the UI thread
        if (SaveArchive.lowMayAsk(context.getFilesDir(), id, SaveArchive.addonsUsed(GameImport.addonsDir(context, id))))
            return new Intent(Intent.ACTION_VIEW, android.net.Uri.parse("zakuro://game/" + id), context, FrontendLaunch.class);
        // its own settings, states and log. LowPowerGame links user/ in it to the saves, once it holds their lock
        File data = new File(context.getFilesDir(), "lowpower/" + id);
        java.nio.file.Files.createDirectories(data.toPath());
        Intent intent = new Intent(context, LowPowerGame.class);
        settings.apply(intent, version);
        if (unchecked) intent.putExtra("unchecked_code", true);
        if (DeviceSpecs.slow(context)) intent.putExtra("weak", "1"); // the engine's light profile, else it judges the device itself
        return intent.putExtra("rom", new File(version, "game/game.3ds").getAbsolutePath()).putExtra("code", code.getAbsolutePath())
                .putExtra("root", new File(version, "data").getAbsolutePath()).putExtra("data", data.getAbsolutePath())
                .putExtra("hooks", context.getApplicationInfo().nativeLibraryDir).putExtra("orientation", String.valueOf(settings.values.get("orientation")))
                .putExtra("second_screen", String.valueOf(settings.values.get("dual_display")));
    }
    /**
     * This install's console number, made once and kept, as the desktop does: in a room, consoles tell each other apart by it.
     * Outside a room the game keeps the core's shared default, so saves never see a new console.
     */
    static String consoleId(Context context) {
        android.content.SharedPreferences console = context.getSharedPreferences("console", Context.MODE_PRIVATE);
        long id = console.getLong("id", 0);
        if (id == 0) { id = new java.security.SecureRandom().nextLong() | 1; console.edit().putLong("id", id).commit(); }
        return Long.toHexString(id);
    }
}
