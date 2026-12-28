package io.github.zakuro.android;

import android.app.Activity;

/* Runs right after Game.prepareSaves has taken the save lock. */
public final class SaveSafety {
    private SaveSafety() {}

    public static String beforeNormalGame(Activity game) {
        try {
            String id = game.getIntent().getStringExtra("game_id");
            SaveArchive.linkSaves(game.getFilesDir(), id, new java.io.File(game.getIntent().getStringExtra("data")));
            SaveArchive.normalModeStarts(game.getFilesDir(), id, SaveArchive.addonsUsed(GameImport.addonsDir(game, id)));
            SaveArchive.copyAtStart(game.getFilesDir(), id);
            return null;
        } catch (Throwable e) {
            return e.getMessage() == null ? "Couldn't protect this save, so the game wasn't started." : "Cannot open saves. " + e.getMessage();
        }
    }
}
