package io.github.zakuro.android;

import android.app.Activity;

/**
 * What must happen to a game's save before the normal mode opens it. The native side calls this right after
 * Game.prepareSaves has taken the save lock, so it holds on every way Game starts and whatever Game.java looks like.
 */
public final class SaveSafety {
    private SaveSafety() {}

    /** Null, or why the game must not start. Harmless to run twice. */
    public static String beforeNormalGame(Activity game) {
        try {
            String id = game.getIntent().getStringExtra("game_id");
            SaveArchive.linkSaves(game.getFilesDir(), id, new java.io.File(game.getIntent().getStringExtra("data")));
            SaveArchive.normalModeStarts(game.getFilesDir(), id, SaveArchive.addonsUsed(GameImport.addonsDir(game, id))); // low-performance mode asks first
            SaveArchive.copyAtStart(game.getFilesDir(), id); // never throws
            return null;
        } catch (Throwable e) {
            return e.getMessage() == null ? "Couldn't protect this save, so the game wasn't started." : "Cannot open saves. " + e.getMessage();
        }
    }
}
