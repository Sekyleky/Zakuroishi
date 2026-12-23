package io.github.zakuro.android;

import android.app.*;
import android.content.Context;
import android.content.Intent;
import android.net.Uri;
import android.os.*;
import java.util.concurrent.CancellationException;

/** Keeps the launcher process active during a user-requested native build. */
public final class BuildService extends Service {
    private static final String CHANNEL = "native-build", CANCEL = "cancel", JOB = "job";
    private static final int NOTICE = 417;
    private static final Handler MAIN = new Handler(Looper.getMainLooper());
    private static volatile long active;
    private static volatile boolean cancelled;
    private static volatile String status;
    private static BuildService instance; // Main thread only
    private static Boolean result;
    private static int launchers;
    static Runnable cancelListener; // Main thread only: the visible library redraws its progress line
    private long job, lastNotice;
    private PowerManager.WakeLock wake;

    static void launcherStarted() { launchers++; }
    static void launcherStopped() { launchers = Math.max(0, launchers - 1); }

    // Called on the main thread before starting the worker.
    static boolean start(Context context) {
        if (active != 0) return false;
        long id; do { id = java.util.UUID.randomUUID().getMostSignificantBits(); } while (id == 0);
        active = id; cancelled = false; result = null; status = "Preparing build…";
        try {
            context.getSystemService(NotificationManager.class).cancel(NOTICE + 1);
            context.startForegroundService(new Intent(context, BuildService.class).putExtra(JOB, id));
            return true;
        } catch (RuntimeException e) {
            active = 0;
            throw e;
        }
    }

    /** Whether Cancel was chosen for the build now ending, or the one last ended. */
    static boolean cancelled() { return cancelled; }

    static boolean running() { return active != 0; }
    static boolean cancelling() { return active != 0 && cancelled; }
    /** The notification's Cancel, from inside the app. */
    static void cancel(Context context) {
        context.startService(new Intent(context, BuildService.class).setAction(CANCEL).putExtra(JOB, active));
    }

    static void progress(String text) {
        long id = active;
        if (cancelled || id == 0) throw new CancellationException("Build cancelled.");
        status = text;
        MAIN.post(() -> {
            BuildService service = instance;
            if (active != id || cancelled || service == null || service.job != id) return;
            long now = SystemClock.elapsedRealtime();
            if (now - service.lastNotice >= 1000) {
                service.lastNotice = now;
                NotificationManager manager = service.getSystemService(NotificationManager.class);
                if (manager.areNotificationsEnabled()) manager.notify(NOTICE, service.notice());
            }
        });
    }

    static void finish(Context context, boolean success) {
        long id = active;
        MAIN.post(() -> {
            if (id == 0 || active != id) return;
            result = success;
            // A fast failure can arrive before onStartCommand has promoted the service.
            if (instance != null && instance.job == id) instance.complete();
        });
    }

    private void complete() {
        long id = job;
        if (id == 0 || active != id || result == null) return;
        boolean success = result;
        NotificationManager manager = getSystemService(NotificationManager.class);
        stopForeground(STOP_FOREGROUND_REMOVE);
        stopSelf();
        active = 0; result = null; job = 0;
        if (launchers == 0 && manager.areNotificationsEnabled()) {
            PendingIntent content = PendingIntent.getActivity(this, 0, launchIntent(this),
                    PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_IMMUTABLE);
            Notification notification = new Notification.Builder(this, CHANNEL)
                    .setSmallIcon(android.R.drawable.stat_sys_download)
                    .setContentTitle(success ? "Native code build complete" : cancelled ? "Native code build cancelled" : "Native code build stopped")
                    .setContentText(success ? "Native code is ready to use." : cancelled ? "Nothing was changed." : "Open the app for build details.")
                    .setContentIntent(content).setAutoCancel(true).build();
            manager.notify(NOTICE + 1, notification);
        }
    }

    private static Intent launchIntent(Context context) {
        return new Intent(context, Launcher.class).setAction(Intent.ACTION_MAIN).addCategory(Intent.CATEGORY_LAUNCHER)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_ACTIVITY_RESET_TASK_IF_NEEDED);
    }

    private Notification notice() {
        PendingIntent content = PendingIntent.getActivity(this, 0, launchIntent(this),
                PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_IMMUTABLE);
        Intent action = new Intent(this, BuildService.class).setAction(CANCEL).putExtra(JOB, job)
                .setData(Uri.parse("zakuro-build://cancel/" + job));
        PendingIntent cancel = PendingIntent.getService(this, 1, action, PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_IMMUTABLE);
        String text = cancelled ? "Cancelling after the current step…" : status;
        Notification.Builder builder = new Notification.Builder(this, CHANNEL)
                .setSmallIcon(android.R.drawable.stat_sys_download)
                .setContentTitle("Building native code").setContentText(text)
                .setContentIntent(content).setOngoing(true).setOnlyAlertOnce(true);
        if (!cancelled) builder.addAction(new Notification.Action.Builder(null, "Cancel", cancel).build());
        java.util.regex.Matcher count = java.util.regex.Pattern.compile("(\\d+) of (\\d+)$").matcher(text == null ? "" : text);
        if (count.find()) builder.setProgress(Integer.parseInt(count.group(2)), Integer.parseInt(count.group(1)), false);
        else builder.setProgress(0, 0, true);
        return builder.build();
    }

    @Override public int onStartCommand(Intent intent, int flags, int startId) {
        long id = intent == null ? 0 : intent.getLongExtra(JOB, 0);
        if (intent != null && CANCEL.equals(intent.getAction())) {
            if (id != 0 && id == active && id == job) {
                cancelled = true;
                getSystemService(NotificationManager.class).notify(NOTICE, notice());
                if (cancelListener != null) cancelListener.run();
            } else if (active == 0) stopSelf(startId);
            return START_NOT_STICKY;
        }
        // Even an orphaned foreground-service start must promote before stopping.
        getSystemService(NotificationManager.class).createNotificationChannel(
                new NotificationChannel(CHANNEL, "Native code builds", NotificationManager.IMPORTANCE_LOW));
        job = id; instance = this;
        startForeground(NOTICE, notice());
        if (id == 0 || id != active) {
            stopForeground(STOP_FOREGROUND_REMOVE); stopSelf(startId); return START_NOT_STICKY;
        }
        if (wake == null) {
            wake = getSystemService(PowerManager.class).newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "Zakuroishi:native-build");
            wake.acquire();
        }
        if (result != null) complete();
        return START_NOT_STICKY;
    }

    @Override public void onDestroy() {
        if (instance == this) instance = null;
        if (wake != null && wake.isHeld()) wake.release();
        super.onDestroy();
    }
    @Override public IBinder onBind(Intent intent) { return null; }
}
