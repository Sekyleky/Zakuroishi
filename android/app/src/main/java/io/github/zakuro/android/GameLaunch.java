package io.github.zakuro.android;

import android.content.Context;
import android.content.Intent;
import java.io.File;
import java.io.FileInputStream;

final class GameLaunch {
    static Intent keepOrigin(android.app.Activity from, Intent next) {
        return next.putExtra("outside", from.getIntent().getBooleanExtra("outside", false));
    }
    static void backToOrigin(android.app.Activity game) {
        if (!game.isFinishing() && !game.isDestroyed() && game.getIntent().getBooleanExtra("outside", false)) game.moveTaskToBack(true);
    }
    static Intent intent(Context context, String id) throws Exception {
        if (id == null || !id.matches("[0-9A-F]{16}")) throw new java.io.IOException("Invalid game ID");
        SaveExport.giveWay(id);
        File version = GameImport.active(context,id);
        GameSettings settings = GameSettings.load(context,id);
        if (settings.flag("low_power")) return lowPower(context,id,version,settings);
        boolean customDriver = settings.driverStart(context.getFilesDir()).folder != null;
        if (!DeviceSpecs.normalAllowed(DeviceSpecs.vulkan(context), customDriver))
            throw new java.io.IOException("This device has no Vulkan 1.3, which the normal mode needs. "
                    + (DeviceSpecs.adreno() ? "Import a newer driver in this game's Performance settings, or turn on Low-performance mode there."
                    : "Turn on Low-performance mode in this game's Performance settings."));
        if (settings.flag("aot") && new File(version,"code/title.so").isFile()) try (java.nio.channels.FileChannel code = new FileInputStream(new File(version,"code/title.so")).getChannel()) {
            NativeLibrary.inspect(code).requireCompatible();
        }
        Intent intent = new Intent(context,Game.class);
        intent.putExtra("game",new File(version,"game").getAbsolutePath());
        intent.putExtra("code",new File(version,"code/title.so").getAbsolutePath());
        intent.putExtra("data",new File(version,"data").getAbsolutePath());
        intent.putExtra("console_id",consoleId(context));
        intent.putExtra("addons",GameImport.addonsDir(context,id).getAbsolutePath());
        intent.putExtra("camera",GameImport.cameraFile(context,id).getAbsolutePath());
        intent.putExtra("rooms",GameImport.nightly(context));
        settings.apply(context,intent,version);
        return intent;
    }
    static void askResume(android.app.Activity a, String id, java.util.function.Consumer<Boolean> start, Runnable cancel) {
        QuickResume.starting(id);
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
    static final long MOST_KEPT_SAVES = 512L << 20;
    static String leaving(boolean kept, long saveBytes, boolean saving, String lost) {
        kept &= saveBytes <= MOST_KEPT_SAVES;
        if (saving) return "The game is still saving. " + (kept ? "Your spot is kept: resume it next time so that the save can finish."
                : "Leaving now can damage the in-game save. Choose Cancel and let the game run for a moment first.");
        return kept ? "Your spot is kept, so you can continue next time. Saving inside the game is still the safe way." : lost;
    }
    static Intent resume(Intent game, Boolean answer) {
        return answer == null ? game.putExtra("resume_if_kept", true) : game.putExtra("resume", (boolean) answer);
    }
    static Boolean canResume(Context context, String id) {
        if (!on(context, id)) return false;
        try { QuickResume.forBuild(context.getFilesDir(), build(context)); }
        catch (Exception e) { return false; }
        try (SaveArchive.Guard guard = SaveExport.giveWay(id) ? null : SaveArchive.lock(context.getFilesDir(), id)) {
            return kept(context, id);
        } catch (Exception e) {
            if (SaveArchive.IN_USE.equals(e.getMessage())) return null;
            return false;
        }
    }
    private static boolean on(Context context, String id) {
        try {
            GameSettings settings = GameSettings.load(context, id);
            return settings.flag("resume_state") && !settings.flag("low_power");
        } catch (Exception e) { return false; }
    }
    static boolean kept(Context context, String id) {
        try {
            if (!on(context, id)) return false;
            if (!mods(context, id).equals(context.getSharedPreferences("played", Context.MODE_MULTI_PROCESS).getString(id + ".stateMods", ""))) return false;
            QuickResume.forBuild(context.getFilesDir(), build(context));
            File spot = spot(context, id);
            return QuickResume.header(spot) != null && newer(spot, SaveArchive.userDir(context.getFilesDir(), id));
        } catch (Exception e) { return false; }
    }
    static String mods(Context context, String id) { return String.join("+", new java.util.TreeSet<>(GameSettings.load(context, id).gameMods)); }
    private static File spot(Context context, String id) {
        try {
            File states = new File(GameImport.active(context, id), "data/states/" + id);
            String key = context.getSharedPreferences("played", Context.MODE_MULTI_PROCESS).getString(id + ".stateKey", "");
            if (key.matches("[a-f0-9]{64}")) states = new File(states, key);
            return new File(states, "resume.state");
        } catch (java.io.IOException e) { throw new IllegalStateException(e); }
    }
    static boolean tidySpots(Context context) {
        boolean cleared = false;
        try {
            cleared = QuickResume.forBuild(context.getFilesDir(), build(context));
            QuickResume.dropOff(context.getFilesDir(), id -> GameSettings.load(context, id).flag("resume_state"));
            QuickResume.prune(context.getFilesDir(), (int) GameSettings.load(context, GameSettings.DEFAULTS).number("resume_keep"));
        } catch (Exception e) { android.util.Log.w("Zakuro", "Quick Resume clean-up", e); }
        return cleared;
    }
    static String build(Context context) {
        try {
            android.content.pm.PackageInfo app = context.getPackageManager().getPackageInfo(context.getPackageName(), 0);
            return app.getLongVersionCode() + " " + app.lastUpdateTime;
        } catch (android.content.pm.PackageManager.NameNotFoundException e) { throw new IllegalStateException(e); }
    }
    /* Only a state newer than everything in the saves: an old one would hide newer progress. */
    static boolean newer(File state, java.nio.file.Path saves) {
        if (!state.isFile() || state.length() == 0 || !java.nio.file.Files.exists(saves)) return false;
        long time = state.lastModified();
        try (java.util.stream.Stream<java.nio.file.Path> all = java.nio.file.Files.walk(saves)) {
            return all.allMatch(path -> path.toFile().lastModified() < time);
        } catch (java.io.IOException | java.io.UncheckedIOException e) { return false; }
    }
    private static Intent lowPower(Context context, String id, File version, GameSettings settings) throws Exception {
        File code = new File(version, NativeLibrary.LOW_POWER);
        if (!code.isFile()) throw new java.io.IOException("Low-performance mode needs its own game code. With the mode on, choose Build on device in this game's settings "
                + "(or Add or replace native game code with a title.so built for it), or turn the mode off in Performance settings.");
        boolean unchecked;
        try (java.nio.channels.FileChannel file = new FileInputStream(code).getChannel()) {
            NativeLibrary.Info info = NativeLibrary.inspect(file); info.requireUsable();
            if (!info.fastMemory) throw new java.io.IOException("This game code is not for low-performance mode. Import it again.");
            try { NativeLibrary.requireTitle(info.title, id); } catch (java.io.IOException anotherGame) {
                return new Intent(Intent.ACTION_VIEW, android.net.Uri.parse("zakuro://game/" + id), context, FrontendLaunch.class).putExtra("stale", true).putExtra("outside", false);
            }
            unchecked = info.title == 0;
        }
        if (SaveArchive.lowMayAsk(context.getFilesDir(), id, SaveArchive.addonsUsed(GameImport.addonsDir(context, id))))
            return new Intent(Intent.ACTION_VIEW, android.net.Uri.parse("zakuro://game/" + id), context, FrontendLaunch.class).putExtra("outside", false);
        File data = new File(context.getFilesDir(), "lowpower/" + id);
        java.nio.file.Files.createDirectories(data.toPath());
        Intent intent = new Intent(context, LowPowerGame.class);
        settings.apply(intent, version);
        if (unchecked) intent.putExtra("unchecked_code", true);
        if (DeviceSpecs.slow(context)) intent.putExtra("weak", "1");
        return intent.putExtra("rom", new File(version, "game/game.3ds").getAbsolutePath()).putExtra("code", code.getAbsolutePath())
                .putExtra("root", new File(version, "data").getAbsolutePath()).putExtra("data", data.getAbsolutePath())
                .putExtra("hooks", context.getApplicationInfo().nativeLibraryDir).putExtra("orientation", String.valueOf(settings.values.get("orientation")))
                .putExtra("second_screen", String.valueOf(settings.values.get("dual_display")));
    }
    static String consoleId(Context context) {
        android.content.SharedPreferences console = context.getSharedPreferences("console", Context.MODE_PRIVATE);
        long id = console.getLong("id", 0);
        if (id == 0) { id = new java.security.SecureRandom().nextLong() | 1; console.edit().putLong("id", id).commit(); }
        return Long.toHexString(id);
    }
}
