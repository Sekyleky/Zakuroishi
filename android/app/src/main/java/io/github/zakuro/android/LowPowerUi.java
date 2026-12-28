package io.github.zakuro.android;

import android.util.Log;
import android.view.SurfaceHolder;
import java.lang.reflect.Constructor;

public interface LowPowerUi {
    String MENU = "io.github.zakuro.android.LowPowerMenu";

    static boolean present() {
        try {
            Class.forName(MENU, false, LowPowerUi.class.getClassLoader());
            return true;
        } catch (ClassNotFoundException | LinkageError absent) {
            return false;
        }
    }

    static LowPowerUi attach(LowPowerGame game) {
        if (!present()) return null;
        try {
            Constructor<?> menu = Class.forName(MENU).getDeclaredConstructor(game.getClass());
            menu.setAccessible(true);
            return (LowPowerUi) menu.newInstance(game);
        } catch (ReflectiveOperationException | RuntimeException | LinkageError failed) {
            Log.e("Zakuro", "the low-performance menu could not start", failed);
            return null;
        }
    }

    void open();

    void event(int kind, int value, String text);

    void surface(SurfaceHolder holder, int width, int height);

    void focus(boolean on);

    void resumed(boolean on);

    void moved();

    void destroy();
}
