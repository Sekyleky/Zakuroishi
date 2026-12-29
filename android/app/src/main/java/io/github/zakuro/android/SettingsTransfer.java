package io.github.zakuro.android;

import android.content.Context;
import java.io.IOException;
import java.util.*;
import java.util.function.Function;
import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;

/* Imported files are untrusted: accept only known keys with valid values. */
final class SettingsTransfer {
    static final int MAX_BYTES = 1 << 20;
    static final String FORMAT = "zakuroishi-settings";
    private static final int MAX_GAMES = 64, MOST_NAMED = 10;
    private static final List<String> NEVER_IN_THIS_LIST = Arrays.asList("custom_driver", "driver", "game_mods", "resolution", "textures", "controller_bindings", "touch_bindings", "enhancements");
    private SettingsTransfer() {}

    static Map<String, Object> toMap(Collection<GameSettings> games) {
        Map<String, Object> all = new LinkedHashMap<>();
        for (GameSettings s : games) {
            Map<String, Object> advanced = new LinkedHashMap<>();
            for (GameSettings.Setting setting : GameSettings.ALL) if (!setting.key.equals("custom_driver") && !room(setting.key)) advanced.put(setting.key, s.values.get(setting.key));
            Map<String, Object> game = new LinkedHashMap<>();
            if (!s.automaticResolution()) game.put("resolution", s.resolution);
            game.put("textures", s.textures); game.put("advanced", advanced);
            game.put("controller_bindings", new LinkedHashMap<>(s.controllerBindings)); game.put("touch_bindings", new LinkedHashMap<>(s.touchBindings)); game.put("enhancements", new ArrayList<>(s.enhancements));
            all.put(s.id, game);
        }
        Map<String, Object> root = new LinkedHashMap<>();
        root.put("format", FORMAT); root.put("version", 1); root.put("games", all);
        return root;
    }

    static Map<String, GameSettings> parse(Map<String, Object> root, Function<String, GameSettings> current) { return parse(root, current, new TreeSet<>()); }
    static Map<String, GameSettings> parse(Map<String, Object> root, Function<String, GameSettings> current, Set<String> skipped) {
        only(root, "settings file", "format", "version", "games", "menu_music");
        if (root.containsKey("menu_music")) MenuMusic.parse(root.get("menu_music"));
        if (!FORMAT.equals(root.get("format"))) throw new IllegalArgumentException("This is not a Zakuroishi settings file.");
        if (!(root.get("version") instanceof Number) || ((Number) root.get("version")).doubleValue() != 1) throw new IllegalArgumentException("This settings file has an unsupported version.");
        Map<String, Object> games = object(root.get("games"), "games");
        if (games.size() - (games.containsKey(GameSettings.DEFAULTS) ? 1 : 0) > MAX_GAMES) throw new IllegalArgumentException("Too many games in the settings file.");
        Map<String, GameSettings> result = new LinkedHashMap<>();
        for (Map.Entry<String, Object> entry : games.entrySet()) {
            String id = entry.getKey();
            if (!id.matches("[0-9A-F]{16}")) throw new IllegalArgumentException("Invalid game ID " + id);
            Map<String, Object> game = object(entry.getValue(), id);
            only(game, id, "resolution", "textures", "advanced", "controller_bindings", "touch_bindings", "enhancements");
            GameSettings s = current.apply(id).copy();
            Map<String, Object> changes = new LinkedHashMap<>();
            for (String key : new String[]{"resolution", "textures"}) if (game.containsKey(key)) changes.put(key, game.get(key));
            if (game.containsKey("advanced")) for (Map.Entry<String, Object> setting : object(game.get("advanced"), "advanced").entrySet()) {
                String key = setting.getKey();
                if (NEVER_IN_THIS_LIST.contains(key) || !key.matches("[a-z0-9_]{1,64}")) throw new IllegalArgumentException("Unknown setting " + key);
                GameSettings.Setting known = null;
                for (GameSettings.Setting candidate : GameSettings.ALL) if (candidate.key.equals(key)) known = candidate;
                if (known == null) skipped.add(key);
                else if (!room(key)) changes.put(key, switchNowChoice(known, setting.getValue()));
            }
            if (game.containsKey("touch_bindings")) changes.put("touch_bindings", object(game.get("touch_bindings"), "touch_bindings"));
            DebugSettings.apply(s, changes);
            if (game.containsKey("controller_bindings")) {
                Map<String, String> staged = new LinkedHashMap<>();
                for (Map.Entry<String, Object> binding : object(game.get("controller_bindings"), "controller_bindings").entrySet()) {
                    String code = binding.getKey();
                    if (!ButtonChord.valid(code) || !(binding.getValue() instanceof String)
                            || !Arrays.asList(GameSettings.BINDING_TARGETS).contains(binding.getValue()))
                        throw new IllegalArgumentException("Invalid controller mapping " + code);
                    staged.put(code, (String) binding.getValue());
                }
                s.controllerBindings.clear(); s.controllerBindings.putAll(staged);
            }
            if (game.containsKey("enhancements")) {
                if (!(game.get("enhancements") instanceof List<?>) || ((List<?>) game.get("enhancements")).size() > 32) throw new IllegalArgumentException("Invalid enhancements list");
                Set<String> staged = new LinkedHashSet<>();
                for (Object name : (List<?>) game.get("enhancements")) {
                    if (!(name instanceof String) || ((String) name).isEmpty() || ((String) name).length() > 120) throw new IllegalArgumentException("Invalid enhancement name");
                    staged.add((String) name);
                }
                s.enhancements.clear(); s.enhancements.addAll(staged);
            }
            result.put(id, s);
        }
        return result;
    }
    private static Object switchNowChoice(GameSettings.Setting setting, Object value) {
        if (!(value instanceof Boolean) || setting.choices == null || !Arrays.asList(setting.choices).containsAll(Arrays.asList("on", "off"))) return value;
        if (setting.key.equals("dual_display") && !(Boolean) value) return SecondScreen.AUTO;
        return (Boolean) value ? "on" : "off";
    }
    private static boolean room(String key) { return key.startsWith("room_"); }
    @SuppressWarnings("unchecked")
    private static Map<String, Object> object(Object value, String what) {
        if (!(value instanceof Map<?, ?>)) throw new IllegalArgumentException(what + " must be an object");
        return (Map<String, Object>) value;
    }
    private static void only(Map<String, Object> object, String what, String... allowed) {
        for (String key : object.keySet()) if (!Arrays.asList(allowed).contains(key)) throw new IllegalArgumentException("Unknown entry " + key + " in " + what);
    }

    static String export(Context context) throws JSONException {
        List<GameSettings> games = new ArrayList<>();
        games.add(GameSettings.load(context, GameSettings.DEFAULTS));
        for (String id : GameImport.importedIds(context.getFilesDir())) games.add(GameSettings.load(context, id));
        Map<String, Object> root = toMap(games);
        root.put("menu_music", MenuMusic.exported(context));
        return ((JSONObject) wrap(root)).toString(2);
    }
    static int importJson(Context context, String text) throws IOException { return importJson(context, text, new TreeSet<>()); }
    static String importReport(Context context, String text) throws IOException {
        Set<String> skipped = new TreeSet<>();
        return imported(importJson(context, text, skipped), skipped);
    }
    private static int importJson(Context context, String text, Set<String> skipped) throws IOException {
        try {
            return save(context, object(unwrap(new JSONObject(text)), "file"), skipped);
        }
        catch (JSONException | IllegalArgumentException e) {
            throw new IOException("Nothing was changed. " + (e instanceof JSONException ? "This is not a valid settings file." : e.getMessage()), e);
        }
    }
    static String imported(int games, Set<String> skipped) {
        String done = "Settings imported for " + (games == 0 ? "All games" : games + (games == 1 ? " game" : " games")) + ". They apply the next time each game starts.";
        if (skipped.isEmpty()) return done;
        String names = skipped.stream().limit(MOST_NAMED).collect(java.util.stream.Collectors.joining(", ")) + (skipped.size() > MOST_NAMED ? ", \u2026" : "");
        return done + "\n\n" + (skipped.size() == 1 ? "1 setting was skipped, because this version does not have it: " : skipped.size() + " settings were skipped, because this version does not have them: ") + names;
    }
    static int save(Context context, Map<String, Object> root) { return save(context, root, new TreeSet<>()); }
    private static int save(Context context, Map<String, Object> root, Set<String> skipped) {
        Function<String, GameSettings> stored = id -> GameSettings.load(context, id);
        Map<String, GameSettings> parsed = parse(root, stored, skipped);
        GameSettings all = parsed.remove(GameSettings.DEFAULTS);
        if (all != null) { all.save(context); parsed = parse(root, stored); parsed.remove(GameSettings.DEFAULTS); }
        for (GameSettings s : parsed.values()) s.save(context);
        if (root.containsKey("menu_music")) MenuMusic.restore(context, root.get("menu_music"));
        return parsed.size();
    }
    private static Object wrap(Object value) throws JSONException {
        if (value instanceof Map<?, ?>) {
            JSONObject out = new JSONObject();
            for (Map.Entry<?, ?> entry : ((Map<?, ?>) value).entrySet()) out.put((String) entry.getKey(), wrap(entry.getValue()));
            return out;
        }
        if (value instanceof Collection<?>) {
            JSONArray out = new JSONArray();
            for (Object item : (Collection<?>) value) out.put(wrap(item));
            return out;
        }
        return value instanceof Float ? Double.valueOf(Float.toString((Float) value)) : value;
    }
    static Object unwrap(Object value) throws JSONException {
        if (value instanceof JSONObject) {
            Map<String, Object> out = new LinkedHashMap<>(); JSONObject object = (JSONObject) value;
            for (Iterator<String> keys = object.keys(); keys.hasNext();) { String key = keys.next(); out.put(key, unwrap(object.get(key))); }
            return out;
        }
        if (value instanceof JSONArray) {
            List<Object> out = new ArrayList<>(); JSONArray array = (JSONArray) value;
            for (int i = 0; i < array.length(); i++) out.add(unwrap(array.get(i)));
            return out;
        }
        return value == JSONObject.NULL ? null : value;
    }
}
