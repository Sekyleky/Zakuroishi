package io.github.zakuro.android;

import java.util.Collections;
import java.util.Set;
import java.util.TreeSet;

/** Canonical Android key-code chords and the press/release state of one capture. */
final class ButtonChord {
    private ButtonChord() { }

    static String of(Set<Integer> codes) {
        if (codes.isEmpty() || codes.size() > 8) return null;
        StringBuilder out = new StringBuilder();
        for (int code : new TreeSet<>(codes)) {
            if (code < 0 || code > 1024) return null;
            if (out.length() > 0) out.append('+');
            out.append(code);
        }
        return out.toString();
    }

    static boolean valid(String chord) {
        if (chord == null || chord.length() > 39) return false;
        // Keep accepting the non-canonical single-code keys older saves allowed.
        if (!chord.contains("+")) return chord.matches("[0-9]{1,4}") && Integer.parseInt(chord) <= 1024;
        Set<Integer> codes = new TreeSet<>();
        for (String part : chord.split("\\+", -1)) {
            if (!part.matches("[0-9]{1,4}")) return false;
            int code = Integer.parseInt(part);
            if (code > 1024 || !codes.add(code)) return false;
        }
        return codes.size() <= 8 && of(codes).equals(chord);
    }

    static final class Capture {
        private final Set<Integer> pressed = new TreeSet<>(), released = new TreeSet<>();
        private int first; // combinations are off: only this button is bound, the others are just waited for

        /** Returns the completed chord on its last release, otherwise null. */
        String event(int code, boolean up) {
            if (!up) {
                if (pressed.size() == 8) return null;
                if (pressed.isEmpty()) first = code;
                pressed.add(code);
                released.remove(code);
                return null;
            }
            if (!pressed.contains(code)) return null;
            released.add(code);
            if (!released.containsAll(pressed)) return null;
            String complete = of(Collections.singleton(first));
            pressed.clear();
            released.clear();
            return complete;
        }

        String current() {
            String chord = pressed.isEmpty() ? null : of(Collections.singleton(first));
            return chord == null ? "" : chord;
        }

        Set<Integer> held() {
            Set<Integer> held = new TreeSet<>(pressed);
            held.removeAll(released);
            return held;
        }
    }
}
