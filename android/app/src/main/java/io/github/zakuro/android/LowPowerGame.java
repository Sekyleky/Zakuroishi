package io.github.zakuro.android;

import android.app.NativeActivity;
import android.content.Intent;
import android.content.SharedPreferences;
import android.content.pm.ActivityInfo;
import android.net.Uri;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.os.SystemClock;
import android.view.Display;
import android.view.WindowInsets;
import android.view.WindowInsetsController;
import android.view.WindowManager;
import android.widget.Toast;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;

/**
 * A game in low-performance mode, in a process of its own: Pocket Native's engine (lowpower/) with the activity it had there
 * (MIT, lowpower/LICENSE), fitted to this app's imports and saves. GameLaunch puts the files in the intent, android_main reads them.
 */
public final class LowPowerGame extends NativeActivity {
    @Override
    protected void onCreate(Bundle state) {
        String orientation = getIntent().getStringExtra("orientation"), id = getIntent().getStringExtra("game_id");
        // with a second screen built in, the sensor is in the other half
        boolean hinged = SecondScreen.pick(this, SecondScreen.AUTO) != null;
        setRequestedOrientation("portrait".equals(orientation) ? ActivityInfo.SCREEN_ORIENTATION_SENSOR_PORTRAIT
                : hinged ? ActivityInfo.SCREEN_ORIENTATION_LANDSCAPE
                : "landscape".equals(orientation) ? ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE : ActivityInfo.SCREEN_ORIENTATION_FULL_SENSOR);
        getWindow().addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
        // before super.onCreate, which starts the native side: it opens the save files
        try {
            SaveExport.forGame(getCacheDir(), () -> SaveArchive.hold(getFilesDir(), id)); // until the process ends, which is how every game of this activity ends
            SaveArchive.recover(getFilesDir(), id);
            SaveArchive.copyAtStart(getFilesDir(), id); // never throws
            SaveArchive.shareSaves(getFilesDir(), id, new java.io.File(getIntent().getStringExtra("root")),
                    new java.io.File(getIntent().getStringExtra("data")));
            if (SaveArchive.lowMayAsk(getFilesDir(), id, SaveArchive.addonsUsed(GameImport.addonsDir(this, id)))) {
                // here without the question (recreated from Recents, or the save changed since): to it, once this process ends
                startActivity(new Intent(Intent.ACTION_VIEW, Uri.parse("zakuro://game/" + id), this, FrontendLaunch.class).putExtra("again", true));
                getIntent().removeExtra("rom");
            }
        } catch (Exception e) {
            Toast.makeText(this, "Cannot open saves. " + e.getMessage(), Toast.LENGTH_LONG).show();
            getIntent().removeExtra("rom"); // the native side ends the process without a game
        }
        if (getIntent().getBooleanExtra("unchecked_code", false))
            Toast.makeText(this, "This game code is from an older build and cannot be checked against the game. If it misbehaves, use Build on device again.", Toast.LENGTH_LONG).show();
        super.onCreate(state);
        hideBars();
    }

    /** Another game chosen while one plays: this one stays, its progress may be unsaved. */
    @Override
    protected void onNewIntent(Intent next) {
        super.onNewIntent(next);
        if (!java.util.Objects.equals(getIntent().getStringExtra("game_id"), next.getStringExtra("game_id")))
            Toast.makeText(this, "Quit this game from its menu first.", Toast.LENGTH_LONG).show();
    }

    /** when the play time not yet recorded began, 0 while not in front. */
    private long playStart;
    private final Handler playClock = new Handler(Looper.getMainLooper());
    // a game that is killed loses at most the last minute of play time
    private final Runnable playCheckpoint = new Runnable() {
        @Override
        public void run() {
            recordPlay(false);
            playClock.postDelayed(this, 60_000);
        }
    };

    /** Play time and last played for the library, in a file only this process writes: the normal game's "played" has its own. */
    private void recordPlay(boolean now) {
        String id = getIntent().getStringExtra("game_id");
        if (id == null || playStart == 0) return;
        long time = SystemClock.elapsedRealtime();
        SharedPreferences played = getSharedPreferences("played_low", MODE_MULTI_PROCESS);
        SharedPreferences.Editor edit = played.edit().putLong(id + ".ms", played.getLong(id + ".ms", 0) + time - playStart)
                .putLong(id + ".last", System.currentTimeMillis());
        if (now) edit.commit(); else edit.apply();
        playStart = time;
    }

    @Override
    protected void onResume() {
        super.onResume();
        if (getIntent().getStringExtra("rom") == null) return; // no game started
        playStart = SystemClock.elapsedRealtime();
        playClock.postDelayed(playCheckpoint, 60_000);
    }

    @Override
    protected void onPause() {
        playClock.removeCallbacks(playCheckpoint);
        recordPlay(true);
        playStart = 0;
        super.onPause();
    }

    @Override
    protected void onStop() {
        LowPowerScreen.hide(this);
        super.onStop();
    }

    @Override
    protected void onStart() {
        super.onStart();
        LowPowerScreen.back(this);
    }

    @Override
    public void onWindowFocusChanged(boolean focused) {
        super.onWindowFocusChanged(focused);
        if (focused) {
            hideBars();
        }
    }

    private void hideBars() {
        WindowInsetsController bars = getWindow().getInsetsController();
        if (bars != null) {
            bars.hide(WindowInsets.Type.systemBars());
            bars.setSystemBarsBehavior(WindowInsetsController.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE);
        }
    }

    /**
     * the display's mode at its size refreshing at least so many times a
     * second, the fastest where none does, from the game's thread; 0 for the
     * one the system picks. A rate the window only asks for, some displays
     * keep at 60.
     */
    public void refreshAt(float rate) {
        runOnUiThread(() -> {
            Display display = getDisplay();
            if (display == null) {
                return;
            }
            Display.Mode current = display.getMode();
            Display.Mode chosen = null;
            for (Display.Mode mode : rate > 0 ? display.getSupportedModes() : new Display.Mode[0]) {
                if (mode.getPhysicalWidth() != current.getPhysicalWidth() || mode.getPhysicalHeight() != current.getPhysicalHeight()) {
                    continue;
                }
                boolean enough = mode.getRefreshRate() >= rate - 1;
                if (chosen == null
                        || enough && (chosen.getRefreshRate() < rate - 1 || mode.getRefreshRate() < chosen.getRefreshRate())
                        || !enough && chosen.getRefreshRate() < rate - 1 && mode.getRefreshRate() > chosen.getRefreshRate()) {
                    chosen = mode;
                }
            }
            WindowManager.LayoutParams attributes = getWindow().getAttributes();
            int id = chosen == null ? 0 : chosen.getModeId();
            if (attributes.preferredDisplayModeId != id) {
                attributes.preferredDisplayModeId = id;
                getWindow().setAttributes(attributes);
            }
        });
    }

    /** from the game's thread: off while its menu holds the game, so a handheld put down there can sleep. */
    public void keepScreenOn(boolean on) {
        runOnUiThread(() -> {
            if (on) getWindow().addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
            else getWindow().clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
            LowPowerScreen.stayAwake(on);
        });
    }

    /**
     * ends the game, from the game's thread, its exit code 3 asking for it
     * again: waits until the activity is finishing, so that the process may
     * end right after.
     */
    public void finishWith(int code) {
        CountDownLatch done = new CountDownLatch(1);
        runOnUiThread(() -> {
            recordPlay(true); // the process ends right after, maybe before onPause
            // 1: the engine stopped on an error of its own
            if (code == 1) Toast.makeText(this, "The game stopped because of an error. Unsaved progress is lost.", Toast.LENGTH_LONG).show();
            // FrontendLaunch, in the app's own process, waits for this one to let go of the saves
            if (code == 3) startActivity(new Intent(Intent.ACTION_VIEW, Uri.parse("zakuro://game/" + getIntent().getStringExtra("game_id")), this, FrontendLaunch.class).putExtra("again", true));
            // the engine found the code is for another version of the game
            if (code == 4) startActivity(new Intent(Intent.ACTION_VIEW, Uri.parse("zakuro://game/" + getIntent().getStringExtra("game_id")), this, FrontendLaunch.class).putExtra("stale", true));
            if (code != 3 && code != 4) SaveAutoExport.gameEnded(this);
            finish();
            done.countDown();
        });
        try { done.await(1, TimeUnit.SECONDS); } catch (InterruptedException ignored) { }
    }
}
