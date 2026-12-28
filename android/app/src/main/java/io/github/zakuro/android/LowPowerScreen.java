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

/* The low-performance mode's second screen, from Pocket Native (MIT, lowpower/LICENSE). */
public final class LowPowerScreen implements SurfaceHolder.Callback, View.OnTouchListener {
    static native void surfaceReady(Surface surface);

    static native void surfaceGone();

    static native void touched(boolean pressed, float x, float y, int width, int height);

    private static Presentation shown;

    private static boolean asked;

    private static boolean front = true;

    private static boolean awake = true;

    private static boolean takesTouch = true;

    static boolean showing() { return shown != null && shown.isShowing(); }

    static void takeTouch(boolean on) { takesTouch = on; }

    static void stayAwake(boolean on) {
        awake = on;
        Window window = shown == null ? null : shown.getWindow();
        if (window == null) return;
        if (on) window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
        else window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
    }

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
        }, new Handler(Looper.getMainLooper()));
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

    private static void tell(Activity activity) {
        if (activity instanceof LowPowerGame) ((LowPowerGame) activity).screensMoved();
    }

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
                    tell(activity);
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
                tell(activity);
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
        if (!takesTouch) return true;
        int action = event.getActionMasked();
        boolean pressed = action == MotionEvent.ACTION_DOWN || action == MotionEvent.ACTION_MOVE
                || action == MotionEvent.ACTION_POINTER_DOWN;
        touched(pressed, event.getX(), event.getY(), view.getWidth(), view.getHeight());
        return true;
    }
}
