package io.github.zakuro.android;

import android.app.NativeActivity;
import android.content.Intent;
import android.content.SharedPreferences;
import android.content.pm.ActivityInfo;
import android.content.res.Configuration;
import android.net.Uri;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.os.SystemClock;
import android.view.Display;
import android.view.SurfaceHolder;
import android.view.WindowInsets;
import android.view.WindowInsetsController;
import android.view.WindowManager;
import android.widget.Toast;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;

/* Pocket Native's engine (lowpower/) with the activity it had there (MIT, lowpower/LICENSE), fitted to this app's imports and saves. */
public final class LowPowerGame extends NativeActivity {
    private volatile LowPowerUi ui;

    @Override
    protected void onCreate(Bundle state) {
        String orientation = getIntent().getStringExtra("orientation"), id = getIntent().getStringExtra("game_id");
        boolean hinged = SecondScreen.pick(this, SecondScreen.AUTO) != null;
        setRequestedOrientation("portrait".equals(orientation) ? ActivityInfo.SCREEN_ORIENTATION_SENSOR_PORTRAIT
                : hinged ? ActivityInfo.SCREEN_ORIENTATION_LANDSCAPE
                : "landscape".equals(orientation) ? ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE : ActivityInfo.SCREEN_ORIENTATION_FULL_SENSOR);
        getWindow().addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
        try {
            SaveExport.forGame(getCacheDir(), () -> SaveArchive.hold(getFilesDir(), id));
            SaveArchive.recover(getFilesDir(), id);
            SaveArchive.copyAtStart(getFilesDir(), id);
            SaveArchive.shareSaves(getFilesDir(), id, new java.io.File(getIntent().getStringExtra("root")),
                    new java.io.File(getIntent().getStringExtra("data")));
            if (SaveArchive.lowMayAsk(getFilesDir(), id, SaveArchive.addonsUsed(GameImport.addonsDir(this, id)))) {
                startActivity(new Intent(Intent.ACTION_VIEW, Uri.parse("zakuro://game/" + id), this, FrontendLaunch.class).putExtra("again", true));
                getIntent().removeExtra("rom");
            }
        } catch (Exception e) {
            Toast.makeText(this, "Cannot open saves. " + e.getMessage(), Toast.LENGTH_LONG).show();
            getIntent().removeExtra("rom");
        }
        if (getIntent().getBooleanExtra("unchecked_code", false))
            Toast.makeText(this, "This game code is from an older build and cannot be checked against the game. If it misbehaves, use Build on device again.", Toast.LENGTH_LONG).show();
        boolean hosted = LowPowerUi.present();
        if (hosted) LowPowerBridge.nativeHosted(true);
        super.onCreate(state);
        if (hosted) {
            ui = LowPowerUi.attach(this);
            if (ui == null) LowPowerBridge.nativeHosted(false);
        }
        unbuffered(getWindow().getDecorView());
        hideBars();
    }

    static void unbuffered(android.view.View view) { view.post(() -> view.requestUnbufferedDispatch(android.view.InputDevice.SOURCE_CLASS_JOYSTICK)); }

    @Override
    protected void onNewIntent(Intent next) {
        super.onNewIntent(next);
        if (!java.util.Objects.equals(getIntent().getStringExtra("game_id"), next.getStringExtra("game_id")))
            Toast.makeText(this, "Quit this game from its menu first.", Toast.LENGTH_LONG).show();
    }

    private long playStart;
    private final Handler playClock = new Handler(Looper.getMainLooper());
    private final Runnable playCheckpoint = new Runnable() {
        @Override
        public void run() {
            recordPlay(false);
            playClock.postDelayed(this, 60_000);
        }
    };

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
        if (ui != null) ui.resumed(true);
        if (getIntent().getStringExtra("rom") == null) return;
        playStart = SystemClock.elapsedRealtime();
        playClock.postDelayed(playCheckpoint, 60_000);
    }

    @Override
    protected void onPause() {
        if (ui != null) ui.resumed(false);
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
        if (ui != null) {
            LowPowerScreen.takeTouch(focused);
            ui.focus(focused);
        }
    }

    @Override
    public void onConfigurationChanged(Configuration next) {
        super.onConfigurationChanged(next);
        if (ui != null) ui.moved();
    }

    @Override
    public void surfaceChanged(SurfaceHolder holder, int format, int width, int height) {
        super.surfaceChanged(holder, format, width, height);
        if (ui != null) ui.surface(holder, width, height);
    }

    @Override
    public void surfaceDestroyed(SurfaceHolder holder) {
        if (ui != null) ui.surface(null, 0, 0);
        super.surfaceDestroyed(holder);
    }

    @Override
    protected void onDestroy() {
        LowPowerUi closing = ui;
        ui = null;
        if (closing != null) closing.destroy();
        super.onDestroy();
    }

    void screensMoved() {
        if (ui != null) ui.moved();
    }

    @Override
    public void onBackPressed() {
        if (!openMenu()) super.onBackPressed();
    }

    public boolean openMenu() {
        if (ui == null) return false;
        runOnUiThread(() -> { if (ui != null && !isFinishing()) ui.open(); });
        return true;
    }

    public void engineEvent(int kind, int value, String text) {
        runOnUiThread(() -> { if (ui != null) ui.event(kind, value, text); });
    }

    private void hideBars() {
        WindowInsetsController bars = getWindow().getInsetsController();
        if (bars != null) {
            bars.hide(WindowInsets.Type.systemBars());
            bars.setSystemBarsBehavior(WindowInsetsController.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE);
        }
    }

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

    public void keepScreenOn(boolean on) {
        runOnUiThread(() -> {
            if (on) getWindow().addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
            else getWindow().clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
            LowPowerScreen.stayAwake(on);
        });
    }

    public void finishWith(int code) {
        CountDownLatch done = new CountDownLatch(1);
        runOnUiThread(() -> {
            recordPlay(true);
            if (code == 1) Toast.makeText(this, "The game stopped because of an error. Unsaved progress is lost.", Toast.LENGTH_LONG).show();
            if (code == 3) startActivity(new Intent(Intent.ACTION_VIEW, Uri.parse("zakuro://game/" + getIntent().getStringExtra("game_id")), this, FrontendLaunch.class).putExtra("again", true));
            if (code == 4) startActivity(new Intent(Intent.ACTION_VIEW, Uri.parse("zakuro://game/" + getIntent().getStringExtra("game_id")), this, FrontendLaunch.class).putExtra("stale", true));
            if (code != 3 && code != 4) SaveAutoExport.gameEnded(this);
            finish();
            done.countDown();
        });
        try { done.await(1, TimeUnit.SECONDS); } catch (InterruptedException ignored) { }
    }
}
