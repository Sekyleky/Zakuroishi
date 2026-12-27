package io.github.zakuro.android;

import android.app.Activity;
import android.app.Presentation;
import android.hardware.display.DisplayManager;
import android.os.Handler;
import android.os.Looper;
import android.util.Log;
import android.view.Display;
import android.view.MotionEvent;
import android.view.Surface;
import android.view.SurfaceHolder;
import android.view.SurfaceView;
import android.view.View;
import android.view.Window;
import android.view.WindowManager;

/**
 * The low-performance mode's second screen, from Pocket Native (MIT, lowpower/LICENSE).
 * One of the 3DS's screens on the handheld's second display, the bottom one
 * on the RG DS: a Presentation holding a SurfaceView, whose surface the
 * renderer draws into and whose touches go to the 3DS's touch screen. The
 * native methods are registered by lowpower/android/src/lib.rs.
 */
public final class LowPowerScreen implements SurfaceHolder.Callback, View.OnTouchListener {
    static native void surfaceReady(Surface surface);

    static native void surfaceGone();

    static native void touched(boolean pressed, float x, float y, int width, int height);

    /** kept so that it is not collected while it shows. */
    private static Presentation shown;

    /** whether the game asked for it, so that it can come back after a stop. */
    private static boolean asked;

    /** whether the activity is in front: a display that comes meanwhile waits for it. */
    private static boolean front = true;

    private static boolean awake = true;

    /** the activity's keep-screen-on, for this window too; on the UI thread. */
    static void stayAwake(boolean on) {
        awake = on;
        Window window = shown == null ? null : shown.getWindow();
        if (window == null) return;
        if (on) window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
        else window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
    }

    /**
     * shows the screen on the display the game's setting picks, from the
     * activity's own thread, and says whether there was such a display.
     */
    public static boolean show(final Activity activity) {
        asked = true;
        activity.getSystemService(DisplayManager.class).registerDisplayListener(new DisplayManager.DisplayListener() {
            @Override
            public void onDisplayAdded(int id) {
                open(activity);
            }

            @Override
            public void onDisplayRemoved(int id) {
                open(activity);
            }

            @Override
            public void onDisplayChanged(int id) {
            }
        }, new Handler(Looper.getMainLooper())); // until the process ends, as every game of this mode does
        Display other = pick(activity);
        if (other == null) {
            return false;
        }
        Log.i("Zakuro", "second screen on display " + other.getDisplayId() + ", " + other.getName());
        open(activity);
        return true;
    }

    private static Display pick(Activity activity) {
        String choice = activity.getIntent().getStringExtra("second_screen");
        return SecondScreen.pick(activity, choice == null ? SecondScreen.AUTO : choice);
    }

    /** the activity went to the background: the window goes, its surface with it. */
    public static void hide(Activity activity) {
        activity.runOnUiThread(new Runnable() {
            @Override
            public void run() {
                front = false;
                if (shown != null) {
                    shown.dismiss();
                    shown = null;
                }
            }
        });
    }

    /** the activity is back: the window comes up again if it was asked for. */
    public static void back(Activity activity) {
        front = true;
        if (asked) {
            open(activity);
        }
    }

    private static void open(final Activity activity) {
        activity.runOnUiThread(new Runnable() {
            @Override
            public void run() {
                if (!front || activity.isFinishing() || activity.isDestroyed()) {
                    return;
                }
                Display target = pick(activity);
                if (shown != null) {
                    if (target != null && shown.isShowing() && shown.getDisplay().getDisplayId() == target.getDisplayId()) {
                        return;
                    }
                    shown.dismiss();
                    shown = null;
                }
                if (target == null) {
                    return;
                }
                Presentation presentation = new Presentation(activity, target);
                SurfaceView view = new SurfaceView(presentation.getContext());
                LowPowerScreen screen = new LowPowerScreen();
                view.getHolder().addCallback(screen);
                view.setOnTouchListener(screen);
                presentation.setContentView(view);
                presentation.setCancelable(false);
                Window window = presentation.getWindow();
                if (window != null) {
                    // touchable, but never taking the buttons from the game
                    window.addFlags(WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE
                            | WindowManager.LayoutParams.FLAG_FULLSCREEN
                            | (awake ? WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON : 0));
                    window.getDecorView().setSystemUiVisibility(View.SYSTEM_UI_FLAG_FULLSCREEN
                            | View.SYSTEM_UI_FLAG_HIDE_NAVIGATION
                            | View.SYSTEM_UI_FLAG_IMMERSIVE_STICKY);
                }
                try {
                    presentation.show();
                    shown = presentation;
                } catch (WindowManager.InvalidDisplayException error) {
                    Log.w("Zakuro", "could not show the second screen", error);
                }
            }
        });
    }

    @Override
    public void surfaceCreated(SurfaceHolder holder) {
    }

    @Override
    public void surfaceChanged(SurfaceHolder holder, int format, int width, int height) {
        surfaceReady(holder.getSurface());
    }

    @Override
    public void surfaceDestroyed(SurfaceHolder holder) {
        surfaceGone();
    }

    @Override
    public boolean onTouch(View view, MotionEvent event) {
        int action = event.getActionMasked();
        boolean pressed = action == MotionEvent.ACTION_DOWN || action == MotionEvent.ACTION_MOVE
                || action == MotionEvent.ACTION_POINTER_DOWN;
        touched(pressed, event.getX(), event.getY(), view.getWidth(), view.getHeight());
        return true;
    }
}
