package io.github.zakuro.android;

import java.io.File;
import java.nio.file.Files;
import java.util.*;

public final class GameSettingsCheck {
    private static void require(boolean value) { if (!value) throw new AssertionError(); }
    private static Set<String> keysOf() { Set<String> keys=new HashSet<>(); for(GameSettings.Setting s:GameSettings.ALL) keys.add(s.key); return keys; }
    static Map<String,Object> persisted;
    static boolean commitOK = true;
    static final Map<String,Object> upgrades = new HashMap<>();
    public static final class HostContext extends android.content.ContextWrapper {
        HostContext() { super(null); }
        @Override public android.content.SharedPreferences getSharedPreferences(String name,int mode) {
            require(name.equals("games") || name.equals("upgrades"));
            Map<String,Object> pending=new HashMap<>();
            android.content.SharedPreferences.Editor editor=(android.content.SharedPreferences.Editor)java.lang.reflect.Proxy.newProxyInstance(
                getClass().getClassLoader(),new Class[]{android.content.SharedPreferences.Editor.class},(proxy,method,args) -> {
                    if(method.getName().equals("commit")) {
                        Map<String,Object> target = name.equals("games") ? persisted : upgrades;
                        if(commitOK) for(Map.Entry<String,Object> e:pending.entrySet()) { if(e.getValue()==null) target.remove(e.getKey()); else target.put(e.getKey(),e.getValue()); }
                        return commitOK;
                    }
                    if(method.getName().startsWith("put")) { pending.put((String)args[0],args[1]); return proxy; }
                    if(method.getName().equals("remove")) { pending.put((String)args[0],null); return proxy; }
                    throw new UnsupportedOperationException(method.getName());
                });
            return (android.content.SharedPreferences)java.lang.reflect.Proxy.newProxyInstance(getClass().getClassLoader(),
                new Class[]{android.content.SharedPreferences.class},(proxy,method,args) -> {
                    if(method.getName().equals("edit")) return editor;
                    if(method.getName().equals("getAll")) return name.equals("games") ? persisted : upgrades;
                    throw new UnsupportedOperationException(method.getName());
                });
        }
    }
    private static File shaderSet(File folder, int count, int bytes) throws java.io.IOException {
        File set = new File(folder, "new/spv" + bytes);
        require(set.mkdirs());
        for (int i = 0; i < count; i++) Files.write(new File(set, "s" + i + ".spv").toPath(), new byte[bytes]);
        return set;
    }
    public static void main(String[] args) throws Exception {
        Map<String,Object> shown=new HashMap<>(); shown.put("layout","custom"); shown.put("background","custom"); shown.put("picture_effect","scanlines");
        Map<String,Object> hidden=new HashMap<>(); hidden.put("layout","stacked"); hidden.put("background","black"); hidden.put("picture_effect","none"); hidden.put("effect_strength",70f);
        for(String key:new String[]{"top_x","top_y","top_size","bottom_x","bottom_y","bottom_size","background_hex"}) require(GameSettings.visible(key,shown) && !GameSettings.visible(key,hidden));
        require(GameSettings.visible("effect_strength",shown) && !GameSettings.visible("effect_strength",hidden) && hidden.get("effect_strength").equals(70f));
        require(!GameSettings.visible("custom_shader",hidden) && !GameSettings.visible("custom_shader",Collections.singletonMap("picture_effect","sharpen")));
        shown.put("picture_effect","custom"); require(GameSettings.visible("custom_shader",shown) && GameSettings.visible("effect_strength",shown));
        require(GameSettings.visible("layout",hidden) && GameSettings.visible("filter",hidden) && GameSettings.visible("unknown",hidden));
        GameSettings played = GameSettings.from(Map.of(), "0004000000175E00"), edited = played.copy();
        require(played.json().contains("\"short_vsync_queue\":\"auto\"") && !played.flag("timed_presents"));
        String queueKey = "0004000000175E00.advanced.short_vsync_queue";
        for (boolean legacy : new boolean[]{true, false}) {
            Map<String, Object> saved = Map.of(queueKey, legacy);
            require(GameSettings.stale(saved).isEmpty());
            GameSettings explicit = GameSettings.from(saved, "0004000000175E00");
            require(played.liveChanges(explicit).contains("\"short_vsync_queue\":\"" + (legacy ? "on" : "off") + "\""));
        }
        require("Save".equals(GameSettings.saveLabel(played, edited)));
        edited.values.put("volume", .5f); require("Save".equals(GameSettings.saveLabel(played, edited)));
        Object before = edited.values.get("anisotropy");
        edited.values.put("anisotropy", 4); require("Save & restart".equals(GameSettings.saveLabel(played, edited)));
        edited.values.put("anisotropy", before); require("Save".equals(GameSettings.saveLabel(played, edited)));
        require("Save & restart".equals(GameSettings.saveLabel(null, edited)));
        GameSettings bound = GameSettings.from(Map.of(), "0004000000175E00"), rebound = bound.copy();
        rebound.controllerBindings.put("96", "b"); rebound.values.put("deadzone", .3f);
        require("Save".equals(GameSettings.saveLabel(bound, rebound)));
        require(bound.liveChanges(rebound).contains("\"controller_bindings\":{\"96\":\"b\"}") && bound.liveChanges(rebound).contains("\"deadzone\":0.3"));
        require(rebound.liveChanges(bound).contains("\"controller_bindings\":{}"));
        rebound.values.put("right_stick", "cursor"); require("Save & restart".equals(GameSettings.saveLabel(bound, rebound)));
        require(Arrays.equals(GameSettings.hexRgb("#203040"), new int[]{32, 48, 64}) && GameSettings.rgbHex(32, 48, 64).equals("#203040"));
        require(GameSettings.rgbHex(255, 0, 171).equals("#FF00AB") && Arrays.equals(GameSettings.hexRgb("#ff00ab"), new int[]{255, 0, 171}));
        for (String bad : new String[]{null, "", "203040", "#20304", "#2030400", "#20304g", " #203040", "#+20304"}) require(Arrays.equals(GameSettings.hexRgb(bad), new int[]{0, 0, 0}));
        byte[] pe = new byte[128]; pe[0] = 'M'; pe[1] = 'Z'; pe[60] = 64; pe[64] = 'P'; pe[65] = 'E';
        require(LosslessImport.looksLikePe(pe, pe.length) && !LosslessImport.looksLikePe(pe, 66) && !LosslessImport.looksLikePe(new byte[128], 128));
        pe[60] = -1; pe[63] = -1; require(!LosslessImport.looksLikePe(pe, pe.length));
        File appFiles = Files.createTempDirectory("lsfg").toFile(), lsfg = new File(appFiles, "lsfg"), spv = new File(lsfg, "spv");
        require(lsfg.mkdir());
        LosslessImport.replace(lsfg, shaderSet(lsfg, 26, 1));
        LosslessImport.replace(lsfg, shaderSet(lsfg, 26, 2));
        require(spv.list().length == 26 && new File(spv, "s0.spv").length() == 2 && !new File(lsfg, "spv.old").exists());
        try { LosslessImport.replace(lsfg, shaderSet(lsfg, 25, 3)); throw new AssertionError("a short set was accepted"); } catch (java.io.IOException expected) {}
        require(spv.list().length == 26 && new File(spv, "s0.spv").length() == 2);
        require(spv.renameTo(new File(lsfg, "spv.old"))); LosslessImport.clean(appFiles);
        require(spv.list().length == 26 && new File(spv, "s0.spv").length() == 2);
        String id = "0004000000123400";
        Map<String,Object> prefs = new HashMap<>();
        prefs.put(id + ".name", "Existing title");
        prefs.put(id + ".resolution", 3);
        prefs.put(id + ".textures", false);
        GameSettings original = GameSettings.from(prefs,id);
        require(original.name.equals("Existing title") && original.resolution == 3 && !original.textures);
        require(original.gameMods.isEmpty());
        original.toggleMod("fps60", true);
        original.toggleMod("freecam", true);
        original.toggleMod("fps120", true);
        require(original.gameMods.equals(Set.of("freecam", "fps120")));
        require(original.json().contains("\"game_mods\":\"freecam+fps120\""));
        require(original.copy().gameMods.equals(original.gameMods));
        GameSettings modBuild = original.copy();
        require(!modBuild.flag("late_screens") && modBuild.modsToBuild(false).equals("freecam+fps120"));
        require(modBuild.modsToBuild(true).isEmpty() && modBuild.json(true, true).contains("\"native_mods\":false"));
        modBuild.values.put("native_mods", "on");
        modBuild.values.put("late_screens", true);
        require(modBuild.modsToBuild(true).equals("freecam+fps120") && modBuild.json(true, true).contains("\"native_mods\":true"));
        require(modBuild.json(true, true).contains("\"late_screens\":true") && modBuild.json(false, false).contains("\"native_mods\":false"));
        require(GameSettings.modCodeMissing("fps60", true, false, null) && GameSettings.modCodeMissing("fps120", true, true, "fps60"));
        require(!GameSettings.modCodeMissing("fps120+freecam", true, true, "freecam+fps120\n") && !GameSettings.modCodeMissing("fps60", true, true, null));
        require(!GameSettings.modCodeMissing("", true, false, null) && !GameSettings.modCodeMissing("fps60", false, false, null));
        modBuild.values.put("low_power", true);
        require(modBuild.modsToBuild(false).isEmpty());
        modBuild.values.put("low_power", false);
        modBuild.values.put("native_mods", "off");
        require(modBuild.modsToBuild(false).isEmpty() && modBuild.json(true, false).contains("\"native_mods\":false"));
        prefs.put(id + ".advanced.game_mods", "fps60+unknown+fps120+freecam");
        require(GameSettings.from(prefs, id).gameMods.equals(original.gameMods));
        require(GameSettings.from(prefs, GameSettings.DEFAULTS).gameMods.isEmpty());
        prefs.remove(id + ".advanced.game_mods");
        Map<String,Object> scaled = new HashMap<>(); scaled.put(id + ".resolution", 5);
        require(GameSettings.from(scaled, id).resolution == 5);
        scaled.put(id + ".resolution", 9); require(GameSettings.from(scaled, id).resolution == GameSettings.MAX_RESOLUTION);
        scaled.put(id + ".resolution", 0); require(GameSettings.from(scaled, id).resolution == 0 && GameSettings.resolutionName(0).equals("0.5×"));
        scaled.put(id + ".resolution", -2); require(GameSettings.from(scaled, id).resolution == 1 && GameSettings.resolutionName(3).equals("3×"));
        require(original.values.get("shader_mode").equals("auto") && original.values.get("shader_execution").equals("compiled"));
        require(original.values.get("shader_compilation").equals("async"));
        require(original.flag("cpu_shader_jit") && original.flag("depth_blits") && !original.flag("generic_shaders") && !original.flag("float_depth") && !original.flag("static_blend"));
        GameSettings shaders=original.copy();
        shaders.values.put("shader_mode","cpu"); shaders.values.put("shader_execution","interpreted"); shaders.values.put("cpu_shader_jit",false);
        require(shaders.json().contains("\"shader_execution\":\"interpreted\"") && shaders.json().contains("\"cpu_shader_jit\":false"));
        require(original.values.get("shader_execution").equals("compiled") && original.flag("cpu_shader_jit"));
        require(original.flag("aot") && original.flag("motion_enabled"));
        require(original.values.get("speed_limit").equals(100) && original.json().contains("\"speed_limit\":100"));
        require(original.values.get("fast_forward_speed").equals(150));
        require(!original.flag("run_ahead") && original.json().contains("\"run_ahead\":false"));
        GameSettings ahead=original.copy();
        ahead.values.put("run_ahead",true);
        require(ahead.flag("run_ahead") && ahead.json().contains("\"run_ahead\":true"));
        require(Arrays.stream(GameSettings.ALL).anyMatch(setting->setting.key.equals("run_ahead") && setting.group.equals("Performance") && setting.initial.equals(false)));
        GameSettings hotkey=original.copy();
        hotkey.controllerBindings.put("107","fast_forward");
        require(hotkey.json().contains("\"107\":\"fast_forward\""));
        require(ButtonChord.valid("96") && ButtonChord.valid("0096") && ButtonChord.valid("96+97") && !ButtonChord.valid("97+96"));
        require(!ButtonChord.valid("96+96") && !ButtonChord.valid("96+") && !ButtonChord.valid("96+2048") && !ButtonChord.valid(""));
        ButtonChord.Capture capture = new ButtonChord.Capture();
        require(capture.event(97, false) == null && capture.event(96, false) == null);
        require(capture.current().equals("97") && capture.event(96, true) == null);
        Set<Integer> drain = capture.held();
        require(drain.equals(Set.of(97)));
        drain.remove(97); require(drain.isEmpty());
        require(capture.event(97, true).equals("97"));
        capture = new ButtonChord.Capture();
        require(capture.event(96, false) == null && capture.event(96, false) == null && capture.event(96, true).equals("96"));
        require(capture.event(96, true) == null);
        hotkey.controllerBindings.put("96+97", "quick_save");
        require(hotkey.json().contains("\"96+97\":\"quick_save\""));
        GameSettings.Setting speedLimit = null;
        for (GameSettings.Setting setting : GameSettings.ALL) if (setting.key.equals("speed_limit")) speedLimit = setting;
        require(speedLimit != null && speedLimit.group.equals("Performance") && speedLimit.initial.equals(100));
        require(speedLimit.normalize(-1).equals(0) && speedLimit.normalize(999).equals(400));
        require(speedLimit.normalize(0).equals(0) && speedLimit.normalize(400).equals(400));
        for (GameSettings.Setting setting : GameSettings.ALL) if (setting.key.equals("room_password")) {
            String most = "x".repeat(64);
            require(setting.normalize(most).equals(most) && setting.normalize(most + "x").equals("") && setting.normalize(5).equals(""));
            GameSettings quoted = original.copy(); quoted.values.put("room_password", "a\"b\\c");
            require(quoted.json().contains("\"room_password\":\"a\\\"b\\\\c\""));
        }
        GameSettings cancelled = original.copy();
        cancelled.values.put("volume",0f); cancelled.resolution=1; cancelled.textures=true;
        cancelled.enhancements.add("test");
        cancelled.controllerBindings.put("96","b");
        require(original.controllerBindings.isEmpty());
        require(original.number("volume")==1f && original.resolution==3 && !original.textures && original.enhancements.isEmpty());
        require(prefs.size()==3);
        java.lang.reflect.Field field=sun.misc.Unsafe.class.getDeclaredField("theUnsafe"); field.setAccessible(true);
        HostContext context=(HostContext)((sun.misc.Unsafe)field.get(null)).allocateInstance(HostContext.class);
        Map<String,Object> kept = persisted; GameSettings fresh = GameSettings.from(new HashMap<>(), "0004000000123400");
        require(!fresh.flag("rewind") && "off".equals(fresh.values.get("texture_upscale")) && "off".equals(fresh.values.get("ambient_occlusion")) && fresh.number("anisotropy") == 1 && fresh.number("field_of_view") == 100 && fresh.touchBindings.isEmpty());
        for (String key : new String[]{"inset_corner", "inset_size", "inset_opacity", "occlusion_strength", "rewind_seconds"}) require(!GameSettings.visible(key, fresh.values));
        Map<String,Object> onValues = new HashMap<>(); onValues.put("layout", "inset"); onValues.put("ambient_occlusion", "low"); onValues.put("rewind", true);
        for (String key : new String[]{"inset_corner", "inset_size", "inset_opacity", "occlusion_strength", "rewind_seconds"}) require(GameSettings.visible(key, onValues));
        persisted = new HashMap<>(); fresh.touchBindings.put("96", Arrays.asList(319, 0)); fresh.save(context);
        persisted.put("0004000000123400.advanced.touch_bindings", new HashSet<>(Arrays.asList("96=319,0", "97=320,0", "x=1,1")));
        GameSettings touched = GameSettings.from(persisted, "0004000000123400");
        require(touched.touchBindings.equals(Collections.singletonMap("96", Arrays.asList(319, 0))) && touched.json().contains("\"touch_bindings\":{\"96\":[319,0]}"));
        require(SettingsTransfer.parse(SettingsTransfer.toMap(Collections.singletonList(touched)), key -> GameSettings.from(new HashMap<>(), key)).get("0004000000123400").touchBindings.equals(touched.touchBindings));
        persisted = new HashMap<>();
        GameSettings shared = GameSettings.from(new HashMap<>(), GameSettings.DEFAULTS), own = GameSettings.from(new HashMap<>(), "0004000000123400");
        shared.values.put("volume", 0.5f);
        require(SettingsTransfer.save(context, SettingsTransfer.toMap(Arrays.asList(shared, own))) == 1);
        require(GameSettings.from(persisted, GameSettings.DEFAULTS).number("volume") == 0.5f && GameSettings.from(persisted, "0004000000123400").number("volume") == 1f);
        require(GameSettings.from(persisted, "0004000000123500").number("volume") == 0.5f);
        require(SettingsTransfer.save(context, SettingsTransfer.toMap(Collections.singletonList(own))) == 1 && GameSettings.from(persisted, GameSettings.DEFAULTS).number("volume") == 0.5f);
        GameSettings roomy = GameSettings.from(new HashMap<>(), "0004000000123400");
        roomy.values.put("room_password", "secret"); roomy.values.put("room_mode", "host");
        require(!SettingsTransfer.toMap(Collections.singletonList(roomy)).toString().contains("room_"));
        Map<String,Object> older = SettingsTransfer.toMap(Collections.singletonList(roomy));
        @SuppressWarnings("unchecked") Map<String,Object> oldAdvanced = (Map<String,Object>) ((Map<?,?>) ((Map<?,?>) older.get("games")).get("0004000000123400")).get("advanced");
        oldAdvanced.put("room_mode", "join"); oldAdvanced.put("room_address", "192.0.2.1:24873");
        GameSettings read = SettingsTransfer.parse(older, key -> GameSettings.from(new HashMap<>(), key)).get("0004000000123400");
        require("off".equals(read.values.get("room_mode")) && "".equals(read.values.get("room_address")));
        long most = GameLaunch.MOST_KEPT_SAVES;
        require(GameLaunch.leaving(true, most, false, "lost").startsWith("Your spot is kept") && GameLaunch.leaving(true, most + 1, false, "lost").equals("lost") && GameLaunch.leaving(false, 0, false, "lost").equals("lost"));
        require(GameLaunch.leaving(true, most, true, "lost").contains("Your spot is kept") && GameLaunch.leaving(true, most + 1, true, "lost").contains("can damage") && GameLaunch.leaving(false, 0, true, "lost").contains("can damage"));
        File root = Files.createTempDirectory("resume").toFile(), saves = new File(root, "user"), save = new File(saves, "savedata/main"), state = new File(root, "resume.state");
        save.getParentFile().mkdirs(); Files.write(save.toPath(), new byte[1]);
        require(!GameLaunch.newer(state, saves.toPath()));
        Files.write(state.toPath(), new byte[1]); state.setLastModified(2_000_000_000_000L);
        for (File f : new File[]{save, save.getParentFile(), saves}) f.setLastModified(1_900_000_000_000L);
        require(GameLaunch.newer(state, saves.toPath()) && !GameLaunch.newer(state, new File(root, "none").toPath()));
        save.setLastModified(2_000_000_000_000L); require(!GameLaunch.newer(state, saves.toPath()));
        save.setLastModified(2_100_000_000_000L); require(!GameLaunch.newer(state, saves.toPath()));
        save.delete(); save.getParentFile().delete(); saves.delete(); state.delete(); root.delete();
        require(fresh.number("resume_keep") == 3 && !GameSettings.visible("resume_keep", Collections.singletonMap("low_power", true)));
        require(!fresh.flag("resume_state") && !GameSettings.visible("resume_state", fresh.values) && !GameSettings.visible("resume_keep", fresh.values));
        require(GameSettings.visible("ambient_occlusion", fresh.values) && GameSettings.visible("field_of_view", fresh.values));
        for (String key : new String[]{"follow_screen", "share_vertex_code"}) require(!fresh.flag(key) && GameSettings.visible(key, fresh.values));
        for (String key : new String[]{"prepare_from_game", "exact_ahead"}) require(!fresh.flag(key) && !GameSettings.visible(key, fresh.values));
        require(GameSettings.visible("prepare_from_game", Collections.singletonMap("low_power", true)) && fresh.flag("warm_before_start"));
        { String game = "0004000000123400"; Map<String,Object> stored = new HashMap<>();
            java.util.function.BiConsumer<Boolean, Boolean> prepared = (files, materials) -> {
                String json = GameSettings.from(stored, game).json();
                require(json.contains("\"prepare_from_game\":" + files) && json.contains("\"exact_ahead\":" + materials));
            };
            prepared.accept(true, true);
            stored.put(game + ".advanced.low_power", true); prepared.accept(false, false);
            stored.put(game + ".advanced.prepare_from_game", true); prepared.accept(true, true);
            stored.clear(); stored.put(game + ".advanced.warm_before_start", false); prepared.accept(false, false);
            stored.clear(); stored.put(game + ".advanced.prepare_from_game", false); prepared.accept(false, false);
            stored.clear(); stored.put(game + ".advanced.exact_ahead", false); prepared.accept(true, false);
            stored.clear(); stored.put(GameSettings.DEFAULTS + ".advanced.prepare_from_game", false); prepared.accept(false, false); }
        require(GameSettings.LIVE.contains("follow_screen") && Collections.disjoint(GameSettings.LIVE, Arrays.asList("prepare_from_game", "share_vertex_code", "exact_ahead")));
        for (String key : new String[]{"stereo", "slider_3d", "stereo_swap"}) require(GameSettings.visible(key, fresh.values) && !GameSettings.visible(key, Collections.singletonMap("low_power", true)));
        Map<String,Object> eyes = new HashMap<>(); eyes.put("stereo", "side_by_side"); eyes.put("slider_3d", 0f);
        require(GameSettings.stereoDepth(eyes, false) && eyes.get("slider_3d").equals(.5f));
        eyes.put("stereo", "off"); require(!GameSettings.stereoDepth(eyes, true) && eyes.get("slider_3d").equals(0f));
        eyes.put("stereo", "anaglyph"); eyes.put("slider_3d", .8f); require(!GameSettings.stereoDepth(eyes, false) && eyes.get("slider_3d").equals(.8f));
        eyes.put("stereo", "off"); require(!GameSettings.stereoDepth(eyes, false) && eyes.get("slider_3d").equals(.8f));
        for (String off : new String[]{"low_power", "hardware_renderer"}) { Map<String,Object> other = new HashMap<>(onValues); other.put(off, off.equals("low_power"));
            require(!GameSettings.visible("ambient_occlusion", other) && !GameSettings.visible("occlusion_strength", other) && GameSettings.visible("field_of_view", other) == off.equals("hardware_renderer")); }
        for (String key : new String[]{"inset_corner", "inset_size", "inset_opacity", "texture_upscale", "redraw_text", "anisotropy", "rewind", "rewind_seconds", "slow_motion_speed",
                "room_mode", "room_address", "room_nickname", "room_name", "room_password"}) {
            Map<String,Object> on = new HashMap<>(onValues); on.put("layout", "inset"); on.put("rewind", true); on.put("low_power", false);
            require(GameSettings.visible(key, on)); on.put("low_power", true); require(!GameSettings.visible(key, on)); }
        { String game = "0004000000123400", key = ".advanced.dual_display"; Map<String,Object> stored = new HashMap<>();
            java.util.function.Supplier<Object> second = () -> GameSettings.from(stored, game).values.get("dual_display");
            require(second.get().equals("auto"));
            stored.put(game + key, true); require(second.get().equals("on") && GameSettings.stale(stored).isEmpty());
            stored.put(game + key, false); require(second.get().equals("off") && GameSettings.stale(stored).equals(Collections.singletonList(game + key)));
            stored.clear(); stored.put(GameSettings.DEFAULTS + key, true); require(second.get().equals("on"));
            GameSettings two = GameSettings.from(new HashMap<>(), game);
            for (String choice : new String[]{"auto", "on", "off"}) { two.values.put("dual_display", choice);
                require(two.flag("dual_display") == choice.equals("on"));
                require(two.json(true, false).contains("\"dual_display\":" + !choice.equals("off")) && two.json().contains("\"dual_display\":\"" + choice + "\"")); }
            for (boolean on : new boolean[]{true, false}) {
                Map<String,Object> file = SettingsTransfer.toMap(Collections.singletonList(two));
                @SuppressWarnings("unchecked") Map<String,Object> advanced = (Map<String,Object>) ((Map<String,Map<String,Object>>) file.get("games")).get(game).get("advanced");
                advanced.put("dual_display", on);
                require(SettingsTransfer.parse(file, one -> GameSettings.from(new HashMap<>(), one)).get(game).values.get("dual_display").equals(on ? "on" : "auto"));
            } }
        { Map<String,Object> low = new HashMap<>(fresh.values); low.put("low_power", true);
            List<String> without = Arrays.asList("low_power", "orientation", "dual_display", "prepare_from_game", "dualsense_touchpad");
            List<String> with = new ArrayList<>(without);
            with.addAll(Arrays.asList("touch_controls", "console_style", "touch_auto_hide", "show_pause_button", "show_fps", "show_clock", "show_battery", "speed_limit", "mute"));
            for (GameSettings.Setting setting : GameSettings.ALL) {
                require(GameSettings.visible(setting.key, low, false) == without.contains(setting.key));
                require(GameSettings.visible(setting.key, low, true) == with.contains(setting.key));
                require(GameSettings.visible(setting.key, low) == GameSettings.visible(setting.key, low, LowPowerUi.present()));
            }
            require(Arrays.stream(GameSettings.ALL).map(setting -> setting.key).collect(java.util.stream.Collectors.toSet()).containsAll(with));
            require(!GameSettings.visible("resolution", low) && !GameSettings.visible("texture_packs", low)); }
        { String one = "0004000000175E00", clock = ".advanced.show_clock", mode = ".advanced.low_power";
            Map<String,Object> saved = new HashMap<>();
            require(GameSettings.from(saved, one).flag("show_clock") && GameSettings.from(saved, GameSettings.DEFAULTS).flag("show_clock"));
            saved.put(one + mode, true);
            GameSettings low = GameSettings.from(saved, one);
            require(!low.flag("show_clock") && GameSettings.from(saved, GameSettings.DEFAULTS).flag("show_clock"));
            require(!low.changed(Arrays.stream(GameSettings.ALL).filter(setting -> setting.key.equals("show_clock")).findFirst().get()));
            saved.put(one + clock, true); require(GameSettings.from(saved, one).flag("show_clock"));
            saved.clear(); saved.put(GameSettings.DEFAULTS + mode, true);
            require(!GameSettings.from(saved, one).flag("show_clock") && !GameSettings.from(saved, GameSettings.DEFAULTS).flag("show_clock"));
            saved.put(GameSettings.DEFAULTS + clock, true); require(GameSettings.from(saved, one).flag("show_clock"));
            saved.clear();
            GameSettings turned = GameSettings.from(saved, one);
            turned.values.put("low_power", true); turned.followClockDefault(); require(!turned.flag("show_clock"));
            turned.values.put("low_power", false); turned.followClockDefault(); require(turned.flag("show_clock")); }
        { GameSettings chosen = GameSettings.from(new HashMap<>(), "0004000000175E00");
            chosen.chooseDriver("01234567-89ab-cdef-0123-456789abcdef"); require(chosen.loadsCustomDriver());
            chosen.values.put("low_power", true); require(!chosen.loadsCustomDriver()); }
        { String one = "0004000000175E00", clock = one + ".advanced.show_clock";
            persisted = new HashMap<>(); persisted.put(clock, false);
            GameSettings low = GameSettings.load(context, one); low.values.put("low_power", true); low.save(context);
            require(Boolean.FALSE.equals(persisted.get(clock)));
            GameSettings.load(context, one).save(context);
            GameSettings back = GameSettings.load(context, one); back.values.put("low_power", false); back.save(context);
            require(!GameSettings.load(context, one).flag("show_clock"));
            persisted = new HashMap<>();
            GameSettings both = GameSettings.load(context, one); both.values.put("show_clock", false); both.values.put("low_power", true); both.save(context);
            require(Boolean.FALSE.equals(persisted.get(clock)));
            persisted = new HashMap<>();
            GameSettings untouched = GameSettings.load(context, one); untouched.values.put("low_power", true); untouched.save(context);
            require(!persisted.containsKey(clock));
            persisted.put(clock, false);
            GameSettings reset = GameSettings.load(context, one); reset.values.put("low_power", true); reset.save(context); persisted.keySet().removeIf(key -> key.startsWith(one + "."));
            require(!persisted.containsKey(clock));
            persisted = new HashMap<>();
            GameSettings on = GameSettings.load(context, one); on.values.put("low_power", true); on.followClockDefault(); on.values.put("show_clock", true); on.save(context);
            GameSettings normal = GameSettings.load(context, one); normal.values.put("low_power", false); normal.save(context);
            GameSettings again = GameSettings.load(context, one); again.values.put("low_power", true); again.save(context);
            require(GameSettings.load(context, one).flag("show_clock")); }
        persisted = kept;
        File clips = Files.createTempDirectory("clips").toFile();
        Files.write(new File(clips, "one.clip").toPath(), "ZKCLIP 1 0000002520\nstate".getBytes("US-ASCII"));
        Files.write(new File(clips, "cut.clip").toPath(), "ZKCLIP 1 0000000000\n".getBytes("US-ASCII"));
        Files.write(new File(clips, "bad.clip").toPath(), "ZKCLIP 1 00".getBytes("US-ASCII"));
        Files.write(new File(clips, "one.png").toPath(), new byte[1]);
        require(Clips.list(clips).size() == 2 && Clips.length(2520).equals("0:42") && Clips.length(3900).equals("1:05") && Clips.length(0).isEmpty());
        Clips.Clip one = Clips.list(clips).stream().filter(c -> c.name().equals("one")).findFirst().get();
        require(one.ticks == 2520 && !Clips.rename(one, "../x") && !Clips.rename(one, "cut") && !Clips.rename(one, " ") && !Clips.rename(one, ".x"));
        require(Clips.rename(one, " Boss fight ") && new File(clips, "Boss fight.png").isFile() && !new File(clips, "one.clip").exists());
        for (Clips.Clip c : Clips.list(clips)) Clips.delete(c);
        require(clips.list().length == 1); new File(clips, "bad.clip").delete(); clips.delete();
        persisted=new HashMap<>(prefs);
        Map<String,Object> shaderValues=new LinkedHashMap<>();
        shaderValues.put("shader_mode","cpu"); shaderValues.put("shader_execution","interpreted");
        shaderValues.put("cpu_shader_jit",false); shaderValues.put("shader_compilation","wait");
        shaderValues.put("generic_shaders",true); shaderValues.put("depth_blits",false);
        shaderValues.put("float_depth",true); shaderValues.put("static_blend",true);
        shaders.values.putAll(shaderValues); shaders.save(context);
        GameSettings shaderRoundtrip=GameSettings.from(persisted,id);
        for(Map.Entry<String,Object> entry:shaderValues.entrySet()) {
            require(shaderRoundtrip.values.get(entry.getKey()).equals(entry.getValue()));
            String encoded=entry.getValue() instanceof String ? "\""+entry.getValue()+"\"" : entry.getValue().toString();
            require(shaderRoundtrip.json().contains("\""+entry.getKey()+"\":"+encoded));
        }
        require(shaderRoundtrip.flag("aot"));
        shaders.values.put("speed_limit", 400);
        shaders.save(context);
        require(persisted.get(id + ".advanced.speed_limit").equals(400));
        require(GameSettings.from(persisted,id).json().contains("\"speed_limit\":400"));
        for(GameSettings.Setting setting:GameSettings.ALL) if(shaderValues.containsKey(setting.key))
            require(setting.normalize("invalid").equals(setting.initial));
        original.save(context);
        require(persisted.get(id+".resolution").equals(3) && persisted.get(id+".textures").equals(false));
        require(persisted.get(id+".name").equals("Existing title") && !persisted.containsKey(id+".advanced.volume"));
        require(!persisted.containsKey(id+".advanced.aot") && !persisted.containsKey(id+".advanced.controller_bindings"));
        cancelled.save(context);
        require(!persisted.containsKey(id+".resolution") && persisted.get(id+".textures").equals(true));
        require(persisted.get(id+".advanced.volume").equals(0f));
        GameSettings roundtrip=GameSettings.from(persisted,id);
        require(roundtrip.controllerBindings.get("96").equals("b"));
        require(roundtrip.json().contains("\"controller_bindings\":{\"96\":\"b\"}"));
        Map<String,Object> hotkeys=new HashMap<>(persisted);
        hotkeys.put(id+".advanced.controller_bindings",new HashSet<>(Arrays.asList("1=quick_save","2=quick_load","3=swap_screens","4=screenshot","5=pause_menu","6=teleport","96+97=quick_save","97+96=quick_load")));
        require(GameSettings.from(hotkeys,id).controllerBindings.keySet().equals(new HashSet<>(Arrays.asList("1","2","3","4","5","96+97"))));
        commitOK=false;
        try { original.save(context); throw new AssertionError("Failed commit accepted"); }
        catch(IllegalStateException expected) {}
        commitOK=true;
        String D=GameSettings.DEFAULTS, other="0004000000BEEF00";
        persisted=new HashMap<>();
        GameSettings all=GameSettings.load(context,D);
        require(all.resolution==1 && all.number("volume")==1f && !all.changed(GameSettings.ALL[0]) && Boolean.TRUE.equals(persisted.get(GameSettings.MIGRATED)));
        all.resolution=2; all.values.put("frame_cap",30); all.values.put("layout","side_by_side"); all.controllerBindings.put("99","a"); all.save(context);
        require(persisted.get(D+".resolution").equals(2) && persisted.get(D+".advanced.frame_cap").equals(30) && !persisted.containsKey(D+".advanced.volume"));
        GameSettings game=GameSettings.load(context,other);
        require(game.resolution==2 && game.values.get("frame_cap").equals(30) && game.values.get("layout").equals("side_by_side"));
        require(game.controllerBindings.equals(Collections.singletonMap("99","a")) && !game.changedResolution() && !game.changedBindings());
        game.values.put("frame_cap",60); game.values.put("layout","side_by_side"); game.save(context);
        require(persisted.get(other+".advanced.frame_cap").equals(60) && !persisted.containsKey(other+".advanced.layout") && !persisted.containsKey(other+".resolution"));
        GameSettings.Setting cap=null; for(GameSettings.Setting s:GameSettings.ALL) if(s.key.equals("frame_cap")) cap=s;
        game=GameSettings.load(context,other); require(game.values.get("frame_cap").equals(60) && game.changed(cap));
        all=GameSettings.load(context,D); all.values.put("layout","top_only"); all.save(context);
        require(GameSettings.load(context,other).values.get("layout").equals("top_only"));
        persisted.keySet().removeIf(key -> key.startsWith(other + ".")); game=GameSettings.load(context,other); require(game.values.get("frame_cap").equals(30) && !game.changed(cap)); game.save(context);
        require(!persisted.containsKey(other+".advanced.frame_cap"));
        for (boolean on : new boolean[]{true, false}) {
            GameSettings draft=GameSettings.load(context,other); draft.values.put("low_power",on);
            boolean[] built={false};
            draft.saveThen(context,() -> { built[0]=true; require(GameSettings.load(context,other).flag("low_power")==on); });
            require(built[0]);
        }
        commitOK=false;
        try { GameSettings.load(context,other).saveThen(context,() -> { throw new AssertionError("Built without saving"); }); throw new AssertionError("Failed commit accepted"); }
        catch(IllegalStateException expected) {}
        commitOK=true;
        require(GameSettings.SIMPLE.size()==12 && keysOf().containsAll(GameSettings.SIMPLE));
        GameSettings tuned=game.copy();
        for(int i=0;i<GameSettings.PRESETS.length;i++) { tuned.preset(i); require(tuned.preset(true)==i && tuned.preset(false)==i); }
        tuned.preset(0); require(tuned.resolution==1 && !tuned.textures && tuned.values.get("frame_cap").equals(30));
        tuned.textures=true; require(tuned.preset(true)==-1 && tuned.preset(false)==0);
        tuned.values.put("interpolate",true); require(tuned.preset(false)==-1);
        all.values.put("custom_driver",true); all.save(context); require(!GameSettings.load(context,other).flag("custom_driver"));
        persisted=new HashMap<>();
        persisted.put(other+".resolution",1); persisted.put(other+".advanced.volume",1f); persisted.put(other+".advanced.frame_cap",30);
        persisted.put(other+".advanced.controller_bindings",new HashSet<String>()); persisted.put(other+".name","Kept"); persisted.put(other+".textures",true);
        persisted.put(D+".advanced.frame_cap",60);
        GameSettings migrated=GameSettings.load(context,other);
        require(persisted.get(other+".resolution").equals(1) && !persisted.containsKey(other+".advanced.volume") && !persisted.containsKey(other+".advanced.controller_bindings"));
        require(persisted.get(other+".advanced.frame_cap").equals(30) && persisted.get(other+".name").equals("Kept") && persisted.containsKey(other+".textures"));
        require(persisted.get(D+".advanced.frame_cap").equals(60) && migrated.values.get("frame_cap").equals(30));
        persisted.put(other+".advanced.volume",1f); GameSettings.load(context,other);
        require(persisted.containsKey(other+".advanced.volume"));
        persisted=new HashMap<>(prefs);
        prefs.put(id + ".advanced.volume",Float.NaN);
        prefs.put(id + ".advanced.deadzone",99f);
        prefs.put(id + ".advanced.layout","invalid");
        prefs.put(id + ".advanced.speed_limit", 999);
        GameSettings bounded=GameSettings.from(prefs,id);
        require(bounded.number("volume")==1f && bounded.number("deadzone")==0.9f);
        require(bounded.values.get("speed_limit").equals(400));
        require(bounded.values.get("layout").equals("stacked"));
        bounded.enhancements.add("Quoted \"name\"\n");
        String json=bounded.json();
        require(json.contains("\"aot\":true") && json.contains("\"frame_cap\":60"));
        require(json.contains("Quoted \\\"name\\\"\\u000a"));
        require(bounded.flag("aot") && bounded.json(false).contains("\"aot\":false") && bounded.json(true).contains("\"aot\":true"));
        Set<String> groups=new HashSet<>(Arrays.asList(GameSettings.GROUPS));
        Set<String> keys=new HashSet<>();
        for(GameSettings.Setting setting:GameSettings.ALL) {
            require(groups.contains(setting.group) && keys.add(setting.key));
            require(setting.normalize(setting.initial).equals(setting.initial));
        }
        File version=Files.createTempDirectory("settings-pack-").toFile();
        File pack=new File(version,"data/mods/"+id+"/textures");
        require(!GameSettings.hasTextures(version,id)); require(pack.mkdirs());
        require(GameSettings.hasTextures(version,id));
        require(!GameSettings.hasNativeCode(version) && !GameSettings.hasNativeCode(null));
        File code=new File(version,"code/title.so"); require(code.getParentFile().mkdirs() && code.createNewFile());
        require(GameSettings.hasNativeCode(version)); code.delete(); code.getParentFile().delete();
        require(original.textures==false);
        pack.delete(); pack.getParentFile().delete(); pack.getParentFile().getParentFile().delete();
        new File(version,"data").delete(); version.delete();
        try { GameSettings.from(prefs,"../bad"); throw new AssertionError(); }
        catch(IllegalArgumentException expected) {}
        String[] removed={"cull_first","third_frame_in_flight","performance_hints_helpers","raised_thread_priority","pooled_textures","ready_fallbacks"};
        Map<String,Object> withRemoved=new HashMap<>();
        for(String key:removed) { withRemoved.put(GameSettings.DEFAULTS+".advanced."+key,true); withRemoved.put(id+".advanced."+key,true); }
        withRemoved.put(GameSettings.DEFAULTS+".advanced.lean_passes",true); withRemoved.put(id+".advanced.volume",.5f); withRemoved.put(id+".advanced.rest_added_pictures",false);
        GameSettings loaded=GameSettings.from(withRemoved,id);
        require(loaded.flag("lean_passes") && loaded.number("volume")==.5f && !loaded.flag("rest_added_pictures"));
        for(String key:removed) require(!keysOf().contains(key) && !loaded.json().contains("\""+key+"\""));
        loaded.preset(0); require(loaded.preset(false)==0 && loaded.flag("lean_passes"));
        require(GameSettings.from(new HashMap<>(),id).flag("rest_added_pictures"));
        for (String strong : new String[]{"Adreno (TM) 740", "Turnip Adreno (TM) 740", "Turnip Adreno (TM) 740v2"}) require(DeviceSpecs.automaticResolution(strong) == 2);
        for (String weaker : new String[]{"", "Adreno (TM) 730", "Adreno (TM) 7400", "Mali-G715", "llvmpipe"}) require(DeviceSpecs.automaticResolution(weaker) == 1);
        android.content.SharedPreferences games = GameSettings.preferences(context), done = context.getSharedPreferences("upgrades", 0);
        DeviceSpecs.gpu = "Adreno (TM) 740";
        persisted = new HashMap<>(); upgrades.clear();
        GameSettings.keepOldResolution(games, done, () -> true);
        GameSettings.keepOldResolution(games, done, () -> false);
        require(!persisted.containsKey(D + ".resolution"));
        GameSettings automatic = GameSettings.from(persisted, id);
        require(automatic.resolution == 2 && automatic.automaticResolution() && automatic.preset(true) == 1);
        require(!((Map<?, ?>) ((Map<?, ?>) SettingsTransfer.toMap(Collections.singletonList(GameSettings.from(persisted, D))).get("games")).get(D)).containsKey("resolution"));
        GameSettings everyGame = GameSettings.from(persisted, D);
        everyGame.save(context); require(!persisted.containsKey(D + ".resolution"));
        everyGame.chooseResolution(2); everyGame.save(context);
        require(persisted.get(D + ".resolution").equals(2) && !GameSettings.from(persisted, D).automaticResolution() && !GameSettings.from(persisted, id).automaticResolution());
        everyGame.resetResolution(); everyGame.save(context); require(!persisted.containsKey(D + ".resolution"));
        persisted = new HashMap<>(); upgrades.clear();
        GameSettings.keepOldResolution(games, done, () -> false);
        require(persisted.get(D + ".resolution").equals(1) && GameSettings.from(persisted, id).resolution == 1);
        persisted.remove(D + ".resolution");
        GameSettings.keepOldResolution(games, done, () -> false);
        require(!persisted.containsKey(D + ".resolution"));
        persisted = new HashMap<>(); upgrades.clear(); persisted.put(D + ".resolution", 3); persisted.put(id + ".resolution", 4);
        GameSettings.keepOldResolution(games, done, () -> false);
        require(persisted.get(D + ".resolution").equals(3) && GameSettings.from(persisted, id).resolution == 4);
        for (String gpu : new String[]{"Adreno (TM) 740", ""}) {
            DeviceSpecs.gpu = gpu;
            require(GameSettings.from(new HashMap<>(), id).preset(true) == 1 && GameSettings.from(new HashMap<>(), D).preset(false) == 1);
        }
        DeviceSpecs.gpu = null;
        System.out.println("GameSettings host checks passed: legacy preferences, draft isolation/cancel, types, JSON, optional pack, eight shader settings round-trip, all-games defaults (inherit, override, reset, migration, diff-only save), presets, ROM-only aot.");
    }
}
