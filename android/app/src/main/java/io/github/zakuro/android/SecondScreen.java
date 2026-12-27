package io.github.zakuro.android;

import android.app.Activity;
import android.hardware.display.DeviceProductInfo;
import android.hardware.display.DisplayManager;
import android.os.Build;
import android.view.Display;
import java.util.Arrays;
import java.util.List;

/**
 * Which other display the app uses, for the library, a game, low-performance mode and the settings alike. Built in means the
 * device's own second panel; a TV, a cast or a display another app made is not.
 */
final class SecondScreen {
    /** The choices of "dual_display". */
    static final String AUTO = "auto", ON = "on", OFF = "off";
    /** Display.getType() as builtIn takes it when it cannot be read, and its value for a panel of the device (the same since API 30). */
    static final int UNREADABLE = -1, INTERNAL = 1;
    private SecondScreen() {}

    /** A second display that stood this long before it failed starts the tries anew. */
    static final long STOOD_MS = 60_000;
    /** The failures in a row, this one included, for a display that stood this long. */
    static int failures(int before, long stoodMs) { return stoodMs >= STOOD_MS ? 1 : before + 1; }
    /** When to try again after so many failures: 1, 2, 4, 8, 16 s, then -1: not before a display comes or goes, or a resume. */
    static long retryDelay(int failures) { return failures <= 5 ? 1000L << (failures - 1) : -1; }

    /** The display to use besides the activity's own, or null: a built-in one first, any other only for ON. */
    static Display pick(Activity activity, String choice) {
        if (OFF.equals(choice)) return null;
        DisplayManager manager = activity.getSystemService(DisplayManager.class);
        if (manager == null) return null;
        int own = activity.getDisplay() == null ? Display.DEFAULT_DISPLAY : activity.getDisplay().getDisplayId();
        // API 36.1 lists the built-in ones itself
        List<Display> listed = Build.VERSION.SDK_INT >= 36 && Build.VERSION.SDK_INT_FULL >= Build.VERSION_CODES_FULL.BAKLAVA_1
                ? Arrays.asList(manager.getDisplays(DisplayManager.DISPLAY_CATEGORY_BUILT_IN_DISPLAYS)) : Arrays.asList();
        Display[] all = manager.getDisplays();
        int[] ids = new int[all.length]; boolean[] builtIn = new boolean[all.length], presents = new boolean[all.length];
        for (int i = 0; i < all.length; i++) {
            Display display = all[i];
            ids[i] = display.isValid() ? display.getDisplayId() : own; // one that is gone is skipped like our own
            Boolean known = null;
            if (!listed.isEmpty()) { known = false; for (Display one : listed) known |= one.getDisplayId() == display.getDisplayId(); }
            DeviceProductInfo product = Build.VERSION.SDK_INT >= 31 ? display.getDeviceProductInfo() : null;
            builtIn[i] = builtIn(known, product == null ? DeviceProductInfo.CONNECTION_TO_SINK_UNKNOWN : product.getConnectionToSinkType(),
                    type(display), display.getFlags());
            presents[i] = (display.getFlags() & Display.FLAG_PRESENTATION) != 0;
        }
        int index = choose(ON.equals(choice), own, ids, builtIn, presents);
        return index < 0 ? null : all[index];
    }

    /**
     * Whether a display is a panel of the device. The first that answers wins: Android's own list (null: this version has
     * none), how the panel is connected, the display's type. The presentation flag says nothing: a two-screen handheld sets it
     * on its own second panel, whose connection is unknown too. With no answer it counts as plugged in.
     */
    static boolean builtIn(Boolean listed, int sink, int type, int flags) {
        if ((flags & Display.FLAG_PRIVATE) != 0) return false;
        if (listed != null) return listed;
        if (sink == DeviceProductInfo.CONNECTION_TO_SINK_BUILT_IN) return true;
        if (sink == DeviceProductInfo.CONNECTION_TO_SINK_DIRECT || sink == DeviceProductInfo.CONNECTION_TO_SINK_TRANSITIVE) return false;
        return type == INTERNAL;
    }
    /** The index to use, -1 for none: built in, then (any) one meant for presentations, then any other; never own. */
    static int choose(boolean any, int own, int[] ids, boolean[] builtIn, boolean[] presents) {
        int found = -1, best = 0;
        for (int i = 0; i < ids.length; i++) {
            int rank = ids[i] == own ? 0 : builtIn[i] ? 3 : !any ? 0 : presents[i] ? 2 : 1;
            if (rank > best) { best = rank; found = i; }
        }
        return found;
    }

    /** Display.getType() is no public API, but open to every app: @UnsupportedAppUsage without a target limit, Android 11 to 16. */
    private static int type(Display display) {
        try { return (Integer) Display.class.getMethod("getType").invoke(display); }
        catch (ReflectiveOperationException | RuntimeException e) { return UNREADABLE; }
    }
}
