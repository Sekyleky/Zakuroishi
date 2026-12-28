package io.github.zakuro.android;

public final class LowPowerBridge {
    static { System.loadLibrary("zakuro_lowpower"); }

    public static final int PAUSE = 0, SAVE = 1, LOAD = 2, RESTART = 3, SWAP = 5, RESUME = 6, EXIT = 7, CYCLELAYOUT = 11;

    public static final int ROWS = 0, SAVED = 1, LOADED = 2, SAID = 3, STATUS = 4, PREPARING = 5, SWIPED = 6, OWN_MENU = 7;

    private LowPowerBridge() { }

    public static native void nativeHosted(boolean on);

    public static native void nativeCommand(int command);

    public static native void nativeSpeed(int percent);

    public static native void nativeMute(boolean on);

    public static native void nativeButtons(int mask);

    public static native void nativeStick(int stick, float x, float y);

    public static native void nativeTouch(float x, float y);

    public static native void nativeEdgeSwipe(float edge, float drag);

    public static native void nativeScreens(float topX, float topY, float topWidth, float bottomX, float bottomY, float bottomWidth);

    public static native void nativeRows();

    public static native void nativeSet(String id, int at);

    public static native void nativeOwnMenu();
}
