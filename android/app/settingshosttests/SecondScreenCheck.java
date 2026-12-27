package io.github.zakuro.android;

/** Host checks of which display counts as built in, which one is used, and the setting's old true/false values. */
public final class SecondScreenCheck {
    private static final int UNKNOWN = 0, BUILT_IN = 1, DIRECT = 2, TRANSITIVE = 3; // DeviceProductInfo.CONNECTION_TO_SINK_*
    private static final int EXTERNAL = 2, WIFI = 3, OVERLAY = 4, VIRTUAL = 5; // Display.TYPE_*
    private static final int PRESENTATION = 8, PRIVATE = 4, PANEL = 3; // Display.FLAG_*; PANEL: secure, protected buffers
    private static void require(boolean ok) { if (!ok) throw new AssertionError(); }
    private static int choose(boolean any, int own, int[] ids, boolean... builtIn) {
        boolean[] presents = new boolean[ids.length]; java.util.Arrays.fill(presents, true); presents[0] = false;
        return SecondScreen.choose(any, own, ids, builtIn, presents);
    }

    public static void main(String[] args) {
        // read from a two-screen handheld on Android 13: internal, but with the presentation flag and no known connection
        require(SecondScreen.builtIn(null, UNKNOWN, SecondScreen.INTERNAL, PANEL | PRESENTATION));
        // a foldable's inner second panel on stock Android, with and without its connection
        require(SecondScreen.builtIn(null, BUILT_IN, SecondScreen.INTERNAL, PANEL) && SecondScreen.builtIn(null, UNKNOWN, SecondScreen.INTERNAL, PANEL));
        // HDMI, direct, through a receiver or not said; a cast; simulated; another app's
        for (int sink : new int[]{UNKNOWN, DIRECT, TRANSITIVE}) require(!SecondScreen.builtIn(null, sink, EXTERNAL, PANEL | PRESENTATION));
        for (int type : new int[]{WIFI, OVERLAY, VIRTUAL}) require(!SecondScreen.builtIn(null, UNKNOWN, type, PRESENTATION));
        // the type cannot be read: only the connection can say yes
        require(!SecondScreen.builtIn(null, UNKNOWN, SecondScreen.UNREADABLE, PANEL | PRESENTATION) && !SecondScreen.builtIn(null, UNKNOWN, SecondScreen.UNREADABLE, PANEL));
        require(SecondScreen.builtIn(null, BUILT_IN, SecondScreen.UNREADABLE, PANEL) && !SecondScreen.builtIn(null, DIRECT, SecondScreen.UNREADABLE, PANEL));
        // the connection goes before the type, Android's own list before both, and a private display is never one
        require(!SecondScreen.builtIn(null, DIRECT, SecondScreen.INTERNAL, PANEL));
        require(SecondScreen.builtIn(true, DIRECT, EXTERNAL, PANEL) && !SecondScreen.builtIn(false, BUILT_IN, SecondScreen.INTERNAL, PANEL));
        require(!SecondScreen.builtIn(true, BUILT_IN, SecondScreen.INTERNAL, PRIVATE));

        // the handheld's panels 0 and 4 with a TV on 2: the panel wins over the TV from either of them
        int[] ids = {0, 2, 4};
        for (boolean any : new boolean[]{false, true}) require(choose(any, 0, ids, true, false, true) == 2 && choose(any, 4, ids, true, false, true) == 0);
        // one panel and a TV: only On uses the TV; on the TV itself the panel is the other one
        require(choose(false, 0, new int[]{0, 2}, true, false) == -1 && choose(true, 0, new int[]{0, 2}, true, false) == 1 && choose(false, 2, new int[]{0, 2}, true, false) == 0);
        require(choose(true, 0, new int[]{0}, true) == -1);
        require(SecondScreen.choose(true, 0, new int[]{0, 5, 6}, new boolean[]{true, false, false}, new boolean[]{false, false, true}) == 2); // a TV before another app's display
        // a failed display is tried again after 1, 2, 4, 8 and 16 s and then not; one that stood a minute starts over
        int failures = 0;
        for (long wait : new long[]{1000, 2000, 4000, 8000, 16000, -1, -1}) require(SecondScreen.retryDelay(failures = SecondScreen.failures(failures, 0)) == wait);
        require(SecondScreen.failures(failures, SecondScreen.STOOD_MS - 1) == failures + 1 && SecondScreen.failures(failures, SecondScreen.STOOD_MS) == 1);
        System.out.println("Second screen checks passed");
    }
}
