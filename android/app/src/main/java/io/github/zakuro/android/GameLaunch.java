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
    /** Asks "Continue where you left off?" when there is something to continue, then starts: true = load resume.state.
     *  Closing the question without a choice (B, Back, Close, a tap outside) runs cancel and starts nothing. */
    static void askResume(android.app.Activity a, String id, java.util.function.Consumer<Boolean> start, Runnable cancel) {
        if (!canResume(a, id)) { start.accept(false); return; }
        Boolean[] resume = {null};
        new android.app.AlertDialog.Builder(a).setTitle("Continue where you left off?")
                .setMessage("Start normally starts the game as usual; the kept state stays until you leave again.")
                .setPositiveButton("Continue", (d, w) -> resume[0] = true).setNegativeButton("Start normally", (d, w) -> resume[0] = false)
                .setOnDismissListener(d -> { if (resume[0] != null) start.accept(resume[0]); else cancel.run(); }).show();
    }
    private static boolean canResume(Context context, String id) {
        try {
            GameSettings settings = GameSettings.load(context, id);
            if (!settings.flag("resume_state") || settings.flag("low_power")) return false;
            File states = new File(GameImport.active(context, id), "data/states/" + id);
            String key = context.getSharedPreferences("played", Context.MODE_MULTI_PROCESS).getString(id + ".stateKey", "");
            if (key.matches("[a-f0-9]{64}")) states = new File(states, key); // as Game.stateFile
            // an export that is reading the save holds the lock itself, and then no game does
            try (SaveArchive.Guard guard = SaveExport.giveWay(id) ? null : SaveArchive.lock(context.getFilesDir(), id)) { // held while the game runs: then nothing to ask
                return newer(new File(states, "resume.state"), SaveArchive.userDir(context.getFilesDir(), id));
            }
        } catch (Exception e) { return false; } // start normally
    }
    /** Only a state newer than everything in the game's saves is offered, so an old one never hides newer progress. */
    static boolean newer(File state, java.nio.file.Path saves) {
        if (!state.isFile() || state.length() == 0) return false;
        if (!java.nio.file.Files.exists(saves)) return true;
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
                .putExtra("hooks", context.getApplicationInfo().nativeLibraryDir).putExtra("orientation", String.valueOf(settings.values.get("orientation")));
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
