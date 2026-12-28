package io.github.zakuro.android;

public final class SecondScreenCheck {
    private static final int UNKNOWN = 0, BUILT_IN = 1, DIRECT = 2, TRANSITIVE = 3;
    private static final int EXTERNAL = 2, WIFI = 3, OVERLAY = 4, VIRTUAL = 5;
    private static final int PRESENTATION = 8, PRIVATE = 4, PANEL = 3;
    private static void require(boolean ok) { if (!ok) throw new AssertionError(); }
    private static int choose(boolean any, int own, int[] ids, boolean... builtIn) {
        boolean[] presents = new boolean[ids.length]; java.util.Arrays.fill(presents, true); presents[0] = false;
        return SecondScreen.choose(any, own, ids, builtIn, presents);
    }

    public static void main(String[] args) {
        require(SecondScreen.builtIn(null, UNKNOWN, SecondScreen.INTERNAL, PANEL | PRESENTATION));
        require(SecondScreen.builtIn(null, BUILT_IN, SecondScreen.INTERNAL, PANEL) && SecondScreen.builtIn(null, UNKNOWN, SecondScreen.INTERNAL, PANEL));
        for (int sink : new int[]{UNKNOWN, DIRECT, TRANSITIVE}) require(!SecondScreen.builtIn(null, sink, EXTERNAL, PANEL | PRESENTATION));
        for (int type : new int[]{WIFI, OVERLAY, VIRTUAL}) require(!SecondScreen.builtIn(null, UNKNOWN, type, PRESENTATION));
        require(!SecondScreen.builtIn(null, UNKNOWN, SecondScreen.UNREADABLE, PANEL | PRESENTATION) && !SecondScreen.builtIn(null, UNKNOWN, SecondScreen.UNREADABLE, PANEL));
        require(SecondScreen.builtIn(null, BUILT_IN, SecondScreen.UNREADABLE, PANEL) && !SecondScreen.builtIn(null, DIRECT, SecondScreen.UNREADABLE, PANEL));
        require(!SecondScreen.builtIn(null, DIRECT, SecondScreen.INTERNAL, PANEL));
        require(SecondScreen.builtIn(true, DIRECT, EXTERNAL, PANEL) && !SecondScreen.builtIn(false, BUILT_IN, SecondScreen.INTERNAL, PANEL));
        require(!SecondScreen.builtIn(true, BUILT_IN, SecondScreen.INTERNAL, PRIVATE));

        int[] ids = {0, 2, 4};
        for (boolean any : new boolean[]{false, true}) require(choose(any, 0, ids, true, false, true) == 2 && choose(any, 4, ids, true, false, true) == 0);
        require(choose(false, 0, new int[]{0, 2}, true, false) == -1 && choose(true, 0, new int[]{0, 2}, true, false) == 1 && choose(false, 2, new int[]{0, 2}, true, false) == 0);
        require(choose(true, 0, new int[]{0}, true) == -1);
        require(SecondScreen.choose(true, 0, new int[]{0, 5, 6}, new boolean[]{true, false, false}, new boolean[]{false, false, true}) == 2);
        int failures = 0;
        for (long wait : new long[]{1000, 2000, 4000, 8000, 16000, -1, -1}) require(SecondScreen.retryDelay(failures = SecondScreen.failures(failures, 0)) == wait);
        require(SecondScreen.failures(failures, SecondScreen.STOOD_MS - 1) == failures + 1 && SecondScreen.failures(failures, SecondScreen.STOOD_MS) == 1);
        System.out.println("Second screen checks passed");
    }
}
