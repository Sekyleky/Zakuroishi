package io.github.zakuro.android;

import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Paths;
import java.util.*;

public final class SettingsTransferCheck {
    private static final String ALL = GameSettings.DEFAULTS, GAME = "0004000000123400";
    private static final Map<String, Set<String>> REMOVED_SINCE = new LinkedHashMap<>();
    static {
        REMOVED_SINCE.put("0.10.4", names("performance_hints_helpers", "raised_thread_priority"));
        REMOVED_SINCE.put("0.11.0", names("performance_hints_helpers", "raised_thread_priority", "pooled_textures", "ready_fallbacks"));
        REMOVED_SINCE.put("0.12.0", names("performance_hints_helpers", "raised_thread_priority", "pooled_textures", "ready_fallbacks", "cull_first", "third_frame_in_flight"));
    }
    private static Set<String> names(String... all) { return new TreeSet<>(Arrays.asList(all)); }

    public static void main(String[] args) throws Exception {
        for (Map.Entry<String, Set<String>> release : REMOVED_SINCE.entrySet()) {
            Map<String, Object> file = export(args[0], release.getKey());
            Set<String> skipped = new TreeSet<>();
            Map<String, GameSettings> read = SettingsTransfer.parse(file, SettingsTransferCheck::untouched, skipped);
            require(skipped.equals(release.getValue()), release.getKey() + " skipped " + skipped);
            require(read.keySet().equals(names(ALL, GAME)), "both entries are read");
            require(read.get(ALL).number("volume") == .5f && read.get(GAME).number("volume") == .25f && read.get(GAME).flag("rewind"), "known values are kept");
            require(read.get(GAME).resolution == 2 && "b".equals(read.get(GAME).controllerBindings.get("96")) && read.get(GAME).touchBindings.containsKey("99"), "the rest of the game is kept");
            require(read.get(GAME).flag("short_vsync_queue"), "an old true stays on");
            require(!read.get(ALL).flag("short_vsync_queue"), "an old false stays off");
            require(read.get(GAME).values.get("dual_display").equals(release.getKey().equals("0.10.4") ? "on" : "off"), "second screen");

            refused(args[0], release.getKey(), advanced -> advanced.put("volume", 99));
            refused(args[0], release.getKey(), advanced -> advanced.put("volume", "loud"));
            refused(args[0], release.getKey(), advanced -> advanced.put("rewind", "yes"));
            refused(args[0], release.getKey(), advanced -> advanced.put("layout", true));
            refused(args[0], release.getKey(), advanced -> advanced.put("custom_driver", true));
            refused(args[0], release.getKey(), advanced -> advanced.put("not a setting", 1));
        }
        Map<String, Object> foreign = export(args[0], "0.12.0"); foreign.put("format", "another-app"); refused(foreign);
        Map<String, Object> newer = export(args[0], "0.12.0"); newer.put("version", 2); refused(newer);
        Map<String, Object> cut = export(args[0], "0.12.0"); cut.put("games", "cut"); refused(cut);
        Map<String, Object> extra = export(args[0], "0.12.0"); extra.put("saves", 1); refused(extra);

        require(!SettingsTransfer.imported(1, names()).contains("skipped"), "nothing skipped, nothing said");
        require(SettingsTransfer.imported(1, names("cull_first")).endsWith("1 setting was skipped, because this version does not have it: cull_first"), "one named");
        require(SettingsTransfer.imported(0, REMOVED_SINCE.get("0.12.0")).contains("6 settings were skipped") && SettingsTransfer.imported(0, REMOVED_SINCE.get("0.12.0")).contains("ready_fallbacks"), "all named");
        System.out.println("Settings transfer checks passed");
    }

    private interface Damage { void to(Map<String, Object> advanced); }
    private static GameSettings untouched(String id) { return GameSettings.from(new HashMap<>(), id); }
    private static void refused(String repo, String release, Damage damage) throws Exception {
        Map<String, Object> file = export(repo, release);
        damage.to(map(map(map(file.get("games")).get(GAME)).get("advanced")));
        refused(file);
    }
    private static void refused(Map<String, Object> file) {
        try { SettingsTransfer.parse(file, SettingsTransferCheck::untouched); } catch (IllegalArgumentException expected) { return; }
        throw new AssertionError("a wrong file was accepted");
    }
    private static Map<String, Object> export(String repo, String release) throws Exception {
        return map(new Json(new String(Files.readAllBytes(Paths.get(repo, "android/app/settingshosttests/exports", release + ".json")), StandardCharsets.UTF_8)).value());
    }
    @SuppressWarnings("unchecked") private static Map<String, Object> map(Object value) { return (Map<String, Object>) value; }
    private static void require(boolean ok, String what) { if (!ok) throw new AssertionError(what); }

    private static final class Json {
        private final String text; private int at;
        Json(String text) { this.text = text; }
        private char next() { while (Character.isWhitespace(text.charAt(at))) at++; return text.charAt(at); }
        private boolean took(char wanted) { if (next() != wanted) return false; at++; return true; }
        Object value() {
            if (took('{')) {
                Map<String, Object> out = new LinkedHashMap<>();
                while (!took('}')) { String key = (String) value(); took(':'); out.put(key, value()); took(','); }
                return out;
            }
            if (took('[')) {
                List<Object> out = new ArrayList<>();
                while (!took(']')) { out.add(value()); took(','); }
                return out;
            }
            int from = at;
            if (took('"')) { at = text.indexOf('"', at) + 1; return text.substring(from + 1, at - 1); }
            while ("+-.eE0123456789truefalsn".indexOf(text.charAt(at)) >= 0) at++;
            String word = text.substring(from, at);
            if (word.equals("true") || word.equals("false")) return Boolean.valueOf(word);
            if (word.matches("-?[0-9]+")) return Integer.valueOf(word);
            return Double.valueOf(word);
        }
    }
}
