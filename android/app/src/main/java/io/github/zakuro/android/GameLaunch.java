package io.github.zakuro.android;

import android.content.Context;
import android.content.Intent;
import java.io.File;
import java.io.FileInputStream;

/** Both launchers resolve installed files here; external Intents cannot select native code. */
final class GameLaunch {
    static Intent intent(Context context, String id) throws Exception {
        if (id == null || !id.matches("[0-9A-F]{16}")) throw new java.io.IOException("Invalid game ID");
        File version = GameImport.active(context,id);
        GameSettings settings = GameSettings.load(context,id);
        if (settings.flag("low_power")) return lowPower(context,id,version,settings);
        if (!context.getPackageManager().hasSystemFeature("android.hardware.vulkan.version", 0x00403000))
            throw new java.io.IOException("This device has no Vulkan 1.3, which the normal mode needs. Turn on Low-performance mode in this game's Performance settings.");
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
        settings.apply(intent,version);
        return intent;
    }
    /** Low-performance mode: Pocket Native's engine in its own process, with code built for it and the same saves. */
    private static Intent lowPower(Context context, String id, File version, GameSettings settings) throws Exception {
        File code = new File(version, NativeLibrary.LOW_POWER);
        if (!code.isFile()) throw new java.io.IOException("Low-performance mode needs its own game code. Import a title.so built for it (or by Pocket Native) "
                + "with Add or replace native game code, or turn the mode off in Performance settings.");
        try (java.nio.channels.FileChannel file = new FileInputStream(code).getChannel()) {
            NativeLibrary.Info info = NativeLibrary.inspect(file); info.requireUsable();
            if (!info.fastMemory) throw new java.io.IOException("This game code is not for low-performance mode. Import it again.");
        }
        // its own settings, states and log; user/ is the saves both engines share, as in an import's data folder
        File data = new File(context.getFilesDir(), "lowpower/" + id), saves = new File(context.getFilesDir(), "savedata/" + id + "/user");
        java.nio.file.Files.createDirectories(data.toPath()); java.nio.file.Files.createDirectories(saves.toPath());
        java.nio.file.Path link = new File(data, "user").toPath();
        if (!java.nio.file.Files.isSymbolicLink(link)) java.nio.file.Files.createSymbolicLink(link, saves.toPath());
        Intent intent = new Intent(context, LowPowerGame.class);
        settings.apply(intent, version);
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
