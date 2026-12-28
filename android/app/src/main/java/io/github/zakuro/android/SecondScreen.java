package io.github.zakuro.android;

import android.app.Activity;
import android.hardware.display.DeviceProductInfo;
import android.hardware.display.DisplayManager;
import android.os.Build;
import android.view.Display;
import java.util.Arrays;
import java.util.List;

final class SecondScreen {
    static final String AUTO = "auto", ON = "on", OFF = "off";
    static final int UNREADABLE = -1, INTERNAL = 1;
    private SecondScreen() {}

    static final long STOOD_MS = 60_000;
    static int failures(int before, long stoodMs) { return stoodMs >= STOOD_MS ? 1 : before + 1; }
    static long retryDelay(int failures) { return failures <= 5 ? 1000L << (failures - 1) : -1; }

    static Display pick(Activity activity, String choice) {
        if (OFF.equals(choice)) return null;
        DisplayManager manager = activity.getSystemService(DisplayManager.class);
        if (manager == null) return null;
        int own = activity.getDisplay() == null ? Display.DEFAULT_DISPLAY : activity.getDisplay().getDisplayId();
        List<Display> listed = Build.VERSION.SDK_INT >= 36 && Build.VERSION.SDK_INT_FULL >= Build.VERSION_CODES_FULL.BAKLAVA_1
                ? Arrays.asList(manager.getDisplays(DisplayManager.DISPLAY_CATEGORY_BUILT_IN_DISPLAYS)) : Arrays.asList();
        Display[] all = manager.getDisplays();
        int[] ids = new int[all.length]; boolean[] builtIn = new boolean[all.length], presents = new boolean[all.length];
        for (int i = 0; i < all.length; i++) {
            Display display = all[i];
            ids[i] = display.isValid() ? display.getDisplayId() : own;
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

    static boolean builtIn(Boolean listed, int sink, int type, int flags) {
        if ((flags & Display.FLAG_PRIVATE) != 0) return false;
        if (listed != null) return listed;
        if (sink == DeviceProductInfo.CONNECTION_TO_SINK_BUILT_IN) return true;
        if (sink == DeviceProductInfo.CONNECTION_TO_SINK_DIRECT || sink == DeviceProductInfo.CONNECTION_TO_SINK_TRANSITIVE) return false;
        return type == INTERNAL;
    }
    static int choose(boolean any, int own, int[] ids, boolean[] builtIn, boolean[] presents) {
        int found = -1, best = 0;
        for (int i = 0; i < ids.length; i++) {
            int rank = ids[i] == own ? 0 : builtIn[i] ? 3 : !any ? 0 : presents[i] ? 2 : 1;
            if (rank > best) { best = rank; found = i; }
        }
        return found;
    }

    private static int type(Display display) {
        try { return (Integer) Display.class.getMethod("getType").invoke(display); }
        catch (ReflectiveOperationException | RuntimeException e) { return UNREADABLE; }
    }
}
