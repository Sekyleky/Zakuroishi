package io.github.zakuro.android;

import java.nio.file.*;
import java.util.*;
import java.util.regex.*;

public final class SettingsBridgeCheck {
    public static void main(String[] args) throws Exception {
        Path root=Paths.get(args[0]);
        String java=Files.readString(root.resolve("android/app/src/main/java/io/github/zakuro/android/Game.java"));
        String rust=Files.readString(root.resolve("crates/zakuro-android/src/bridge.rs"));
        String platform=Files.readString(root.resolve("crates/zakuro-android/src/platform.rs"));
        String settings=Files.readString(root.resolve("crates/zakuro-android/src/settings.rs"));
        String runtime=Files.readString(root.resolve("crates/zakuro-android/src/runtime.rs"));
        boolean closed=Files.exists(root.resolve("android/app/src/main/java/io/github/zakuro/android/Sheet.java"));
        if(Files.readString(root.resolve("android/app/src/main/AndroidManifest.xml")).contains("android.intent.category.BROWSABLE"))
            throw new AssertionError("A web page could start a game: zakuro://game must not be BROWSABLE");
        String hardware=Files.readString(root.resolve("crates/zakuro-gpu/src/raster/hardware.rs"));
        String jit=Files.readString(root.resolve("crates/zakuro-gpu/src/shader/jit.rs"));
        try(java.util.stream.Stream<Path> sources=Files.list(root.resolve("android/app/src/main/java/io/github/zakuro/android"))) {
            for(Path source:(Iterable<Path>)sources::iterator) {
                java.util.regex.Matcher late=Pattern.compile("\\.readNBytes\\(|\\.transferTo\\(|(?<!Files)\\.readAllBytes\\(\\)").matcher(Files.readString(source));
                if(late.find()) throw new AssertionError(source.getFileName()+" calls an API 33 stream method: "+late.group());
            }
        }
        Matcher live=Pattern.compile("(?s)\nlive_settings!\\((.*?)\\);").matcher(settings);
        if(!live.find()) throw new AssertionError("settings.rs has no live_settings! list");
        Set<String> rustLive=new TreeSet<>(Arrays.asList(live.group(1).trim().split("\\s*,\\s*")));
        Set<String> javaLive=new TreeSet<>(GameSettings.LIVE); javaLive.removeAll(GameSettings.JAVA_LIVE);
        javaLive.add("controller_bindings");
        if(!rustLive.equals(javaLive)) throw new AssertionError("Live keys differ: Rust "+rustLive+", Java "+javaLive);
        for(String key:GameSettings.LIVE) if(Arrays.stream(GameSettings.ALL).noneMatch(s -> s.key.equals(key))) throw new AssertionError("Unknown live key "+key);
        GameSettings running=GameSettings.from(Map.of(),"0004000000175E00"), changed=running.copy();
        if(!"{}".equals(running.liveChanges(changed))) throw new AssertionError("No change must need nothing");
        changed.values.put("volume",0.5f); changed.values.put("layout","inset"); changed.values.put("show_clock",false);
        String sent=running.liveChanges(changed);
        if(sent==null || !sent.contains("\"volume\":0.5") || !sent.contains("\"layout\":\"inset\"")) throw new AssertionError("Live changes not sent: "+sent);
        changed.values.put("anisotropy",4);
        if(running.liveChanges(changed)!=null) throw new AssertionError("A restart-only change was taken live");
        if(!runtime.contains("settings.apply_live(&json)")) throw new AssertionError("Runtime does not apply live settings");
        for(GameSettings.Setting setting:GameSettings.ALL) if(setting.key.equals("language") && (!Integer.valueOf(-1).equals(setting.initial) || setting.min!=-1 || setting.max!=11))
            throw new AssertionError("language's default or range differs from Rust");
        if(!settings.contains("language: -1,") || !settings.contains("self.language.clamp(-1, 11)") || !settings.contains("pub device_language: String,")
                || !runtime.contains("language_for(&settings.device_language, loaded.config.region)")
                || !GameSettings.from(Map.of(),"0004000000175E00").json(true,false).contains("\"device_language\":\""))
            throw new AssertionError("The device's language is not sent, parsed or given to the console");
        if(GameSettings.stale(Map.of("0004000000175E00.advanced.language",1)).size()!=1 || !GameSettings.stale(Map.of("0004000000175E00.advanced.language",2)).isEmpty())
            throw new AssertionError("Migration must drop only the old English initial");
        if(!runtime.contains("set_renderer_options(settings.renderer_options())"))
            throw new AssertionError("Runtime does not install advanced renderer options");
        if(!runtime.contains("request_wait_idle: settings.request_wait_idle"))
            throw new AssertionError("Runtime does not pass request_wait_idle to the core config");
        if(!runtime.contains("ask == Ask::Save && settings.background_state_save"))
            throw new AssertionError("Runtime does not apply background_state_save");
        String settle="if matches!(command, Command::Save(_) | Command::Load(_) | Command::SaveResume | Command::Restart | Command::Exit) {";
        int settled=runtime.indexOf(settle);
        if(settled<0 || !runtime.substring(settled+settle.length()).stripLeading().startsWith("writer.wait();") || settled>runtime.indexOf("match command {",settled) || settled>runtime.indexOf("Command::SaveResume =>"))
            throw new AssertionError("A command can overtake a slot still being written");
        if(!runtime.contains("catch_up_steps(settings.refill_vsync_queue || locked, vsync, panel_outruns_60)") || !runtime.contains("if settings.rest_added_pictures && "))
            throw new AssertionError("Runtime does not apply refill_vsync_queue or rest_added_pictures");
        if(!runtime.contains("HELPERS_GIVE_WAY.store(settings.helper_threads_give_way"))
            throw new AssertionError("Runtime does not apply helper_threads_give_way");
        if(!runtime.contains("filter(|_| settings.dump_textures)") || !runtime.contains("zakuro_gpu::pack::set_dump_folder(dump);"))
            throw new AssertionError("Runtime does not give dump_textures' folder to the texture dump");
        if(!runtime.contains("geometry::spacing(settings)") || !settings.contains("self.screen_gap.clamp(0, 40)") || !settings.contains("self.small_screen.clamp(25, 100)"))
            throw new AssertionError("screen_gap/small_screen are not clamped like the Java ranges or not given to the presenter");
        for(GameSettings.Setting setting:GameSettings.ALL) if(setting.key.equals("layout") && !String.join("|",setting.choices).equals("stacked|side_by_side|large_top|hybrid|inset|custom|top_only|bottom_only"))
            throw new AssertionError("layout choices differ from Rust Layout");
        if(!settings.contains("choice!(Layout, Stacked, Stacked, SideBySide, TopOnly, BottomOnly, LargeTop, Hybrid, Custom, Inset);") || !settings.contains("Self::Hybrid => \"Hybrid\",") || !settings.contains("Self::Custom => \"Custom\","))
            throw new AssertionError("Layout is not the Java layout choices or Hybrid/Custom has no label");
        if(!settings.contains("*place = (*place).clamp(0, 100);") || !settings.contains("self.top_size = self.top_size.clamp(10, 100);") || !settings.contains("self.bottom_size = self.bottom_size.clamp(10, 100);")
                || !Files.readString(root.resolve("crates/zakuro-android/src/geometry.rs")).contains("custom: settings.console.unwrap_or([[settings.top_x, settings.top_y, settings.top_size], [settings.bottom_x, settings.bottom_y, settings.bottom_size]]"))
            throw new AssertionError("Custom layout places are not clamped like the Java ranges or not given to the presenter");
        for(GameSettings.Setting setting:GameSettings.ALL) if(setting.key.equals("display_refresh") && !String.join("|",setting.choices).equals("auto|60|120"))
            throw new AssertionError("display_refresh choices differ from Rust DisplayRefresh");
        if(!settings.contains("choice!(DisplayRefresh, Auto, Auto, #[serde(rename = \"60\")] Hz60, #[serde(rename = \"120\")] Hz120);")
                || (closed && !java.contains("float[] refreshRates()")) || !platform.contains("\"refreshRates\", \"()[F\"")
                || (closed && !java.contains("void preferRefresh(float hz)")) || !platform.contains("\"preferRefresh\", \"(F)V\""))
            throw new AssertionError("display_refresh is not wired: DisplayRefresh or Game's mode methods");
        for(GameSettings.Setting setting:GameSettings.ALL) if(setting.key.equals("screen_rotation") && !String.join("|",setting.choices).equals("normal|clockwise|counterclockwise|upside_down"))
            throw new AssertionError("screen_rotation choices differ from Rust ScreenRotation");
        if(!settings.contains("choice!(ScreenRotation, Normal, Normal, Clockwise, Counterclockwise, UpsideDown);") || !runtime.contains("set_orientation(geometry::orientation(settings))")
                || !runtime.contains("geometry::point(&self.settings, v, cursor)"))
            throw new AssertionError("screen_rotation is not ScreenRotation or not given to the presenter and the cursor");
        for(GameSettings.Setting setting:GameSettings.ALL) if(setting.key.equals("picture_effect") && !String.join("|",setting.choices).equals("none|sharpen|vivid_colours|scanlines|smooth_edges|upscale|custom"))
            throw new AssertionError("picture_effect choices differ from Rust PictureEffect");
        if(!settings.contains("choice!(PictureEffect, None, None, Sharpen, VividColours, Scanlines, SmoothEdges, Upscale, Custom);") || !settings.contains("self.effect_strength.clamp(0, 100)")
                || !runtime.contains("set_picture_effect(effect, strength)"))
            throw new AssertionError("Picture effect settings are not wired: PictureEffect, strength clamp or the presenter");
        if(!settings.contains("pub custom_shader: String,") || !settings.contains("self.custom_shader.clear();")
                || !runtime.contains("picture_shader::load(&base.join(\"shaders\"), name)") || !runtime.contains("set_custom_shader(Some(&spirv))")
                || !runtime.contains("s.load_picture_shader(app);") || !runtime.contains("external.load_picture_shader(app);"))
            throw new AssertionError("custom_shader is not validated, loaded from the shaders folder or given to the presenter");
        for(GameSettings.Setting setting:GameSettings.ALL) if(setting.key.equals("background") && !String.join("|",setting.choices).equals("black|dark_grey|grey|white|custom"))
            throw new AssertionError("background choices differ from Rust Background");
        if(!settings.contains("choice!(Background, Black, Black, DarkGrey, Grey, White, Custom);") || !settings.contains("pub background_hex: String,")
                || !runtime.contains("set_background(geometry::background(settings))"))
            throw new AssertionError("Background colour is not wired: Background, background_hex or the presenter");
        for(GameSettings.Setting setting:GameSettings.ALL) if(setting.key.equals("dpad_mode") && !String.join("|",setting.choices).equals("dpad|circle_pad"))
            throw new AssertionError("dpad_mode choices differ from Rust DpadMode");
        if(!settings.contains("choice!(DpadMode, Dpad, Dpad, CirclePad);") || !Files.readString(root.resolve("crates/zakuro-android/src/input.rs")).contains("settings.dpad_mode == DpadMode::CirclePad"))
            throw new AssertionError("dpad_mode is not DpadMode or not applied by the input mapping");
        String[][] choices={{"inset_corner","top_right|top_left|bottom_right|bottom_left","InsetCorner, TopRight, TopRight, TopLeft, BottomRight, BottomLeft"},
            {"right_stick","c_stick|cursor|stylus_drag","RightStick, CStick, CStick, Cursor, StylusDrag"},
            {"texture_upscale","off|smooth|crisp|crisp_4x","TextureUpscale, Off, Off, Smooth, Crisp, #[serde(rename = \"crisp_4x\")] Crisp4x"},
            {"ambient_occlusion","off|low|high","AmbientOcclusion, Off, Off, Low, High"},
            {"stock_driver_descriptor_sets","auto|on|off","DescriptorSets, Auto, Auto, On, Off"}};
        for(String[] choice:choices)
            if(Arrays.stream(GameSettings.ALL).noneMatch(setting->setting.key.equals(choice[0]) && String.join("|",setting.choices).equals(choice[1])) || !settings.contains("choice!("+choice[2]+");"))
                throw new AssertionError(choice[0]+" choices differ from Rust");
        if(!settings.contains("descriptor_sets: match self.stock_driver_descriptor_sets {") || !hardware.contains("uses_sets(chosen, driver.driver_id)"))
            throw new AssertionError("stock_driver_descriptor_sets is not given to the renderer");
        if(!settings.contains("pub redraw_text: bool,")) throw new AssertionError("redraw_text is not a Rust setting");
        if(!settings.contains("skip_unseen_right_eye: false,") || !runtime.contains("skip_unseen_right_eye = settings.skip_unseen_right_eye;"))
            throw new AssertionError("skip_unseen_right_eye is not off by default and given to the GPU");
        if(!settings.contains("follow_right_eye_copies: false,") || !runtime.contains("follow_right_eye_copies(settings.follow_right_eye_copies);"))
            throw new AssertionError("follow_right_eye_copies is not off by default or not given to the GPU");
        for(String key:new String[]{"follow_screen","prepare_from_game","share_vertex_code","exact_ahead"})
            if(Arrays.stream(GameSettings.ALL).noneMatch(setting->setting.key.equals(key) && Boolean.FALSE.equals(setting.initial)) || !settings.contains("pub "+key+": bool,") || !settings.contains(key+": false,"))
                throw new AssertionError(key+" is not off by default in both Java and Rust");
        if(Arrays.stream(GameSettings.ALL).noneMatch(setting->setting.key.equals("warm_before_start") && Boolean.TRUE.equals(setting.initial)) || !settings.contains("warm_before_start: true,"))
            throw new AssertionError("warm_before_start is not on by default in both Java and Rust");
        if(!settings.contains("self.follow_screen && self.vsync_pacing && self.frame_cap == 60") || !runtime.contains("follows_screen: settings.follows_screen(),"))
            throw new AssertionError("Runtime does not apply follow_screen");
        if(!settings.contains("(self.prepare_from_game && ") || !runtime.contains("zakuro_gpu::set_ahead_dir(shader_scan);")
                || !settings.contains("share_vertex_code: self.share_vertex_code,") || !settings.contains("exact_ahead: self.exact_ahead,"))
            throw new AssertionError("prepare_from_game, share_vertex_code or exact_ahead is not given to the renderer");
        if(!settings.contains("pub const MAX_RESOLUTION: u32 = "+GameSettings.MAX_RESOLUTION+";") || !platform.contains("crate::settings::resolution(resolution)"))
            throw new AssertionError("The resolution extra is not clamped to GameSettings.MAX_RESOLUTION");
        if(!settings.contains("if extra == 0 { 0 } else { extra.clamp(1, MAX_RESOLUTION as i32) as u32 }") || GameSettings.resolution(0)!=0 || GameSettings.resolution(-1)!=1)
            throw new AssertionError("The resolution extra does not keep 0 as 0.5x like GameSettings.resolution");
        String launch=Files.readString(root.resolve("android/app/src/main/java/io/github/zakuro/android/GameLaunch.java"));
        for(GameSettings.Setting setting:GameSettings.ALL) if(setting.key.equals("room_mode") && !String.join("|",setting.choices).equals("off|join|host"))
            throw new AssertionError("room_mode choices differ from Rust RoomMode");
        if(!settings.contains("choice!(RoomMode, Off, Off, Join, Host);") || !runtime.contains("system.room = Some(room.link());")
                || !launch.contains("intent.putExtra(\"rooms\",GameImport.nightly(context));") || !platform.contains("new_string(\"rooms\")")
                || !runtime.contains("if !launch.rooms {"))
            throw new AssertionError("Room settings are not wired: RoomMode, runtime room link or the stable gate");
        if(Arrays.stream(GameSettings.ALL).noneMatch(setting->setting.key.equals("microphone") && String.join("|",setting.choices).equals("off|device")))
            throw new AssertionError("microphone is missing or its choices differ from Rust MicrophoneSource");
        String audio=Files.readString(root.resolve("crates/zakuro-android/src/audio.rs"));
        if(!settings.contains("choice!(MicrophoneSource, Off, Off, Device);") || !runtime.contains("(settings.microphone == crate::settings::MicrophoneSource::Device).then_some(crate::audio::listen")
                || !audio.contains("pub fn listen(heard: Arc<Mutex<crate::input::Heard>>)") || !java.contains("requestPermissions(new String[]{android.Manifest.permission.RECORD_AUDIO},MICROPHONE)")
                || !Files.readString(root.resolve("android/app/src/main/AndroidManifest.xml")).contains("<uses-permission android:name=\"android.permission.RECORD_AUDIO\" />"))
            throw new AssertionError("The microphone setting is not wired: MicrophoneSource, the runtime, AAudio input, the permission request or the manifest");
        if(!launch.contains("intent.putExtra(\"console_id\",consoleId(context))") || !platform.contains("extra(\"console_id\")") || !runtime.contains("system.config.console_id = id;"))
            throw new AssertionError("The install's console number does not reach the core in a room");
        if(!launch.contains("intent.putExtra(\"camera\",GameImport.cameraFile(context,id)") || !platform.contains("extra(\"camera\")") || !runtime.contains("loaded.camera = Some(Box::new(picture));"))
            throw new AssertionError("The camera picture does not reach the core");
        String lowAndroid=Files.readString(root.resolve("lowpower/android/src/lib.rs")), lowSettings=Files.readString(root.resolve("lowpower/frontend/src/settings.rs"));
        String lowGame=Files.readString(root.resolve("android/app/src/main/java/io/github/zakuro/android/LowPowerGame.java"));
        String touchpadGame=closed ? Files.readString(root.resolve("android/app/src/main/java/io/github/zakuro/android/TouchpadGame.java")) : "";
        GameSettings lowTouchpad=GameSettings.from(Map.of(),"0004000000175E00");
        lowTouchpad.values.put("low_power",true);
        lowTouchpad.values.put("dualsense_touchpad","direct");
        if(Arrays.stream(GameSettings.ALL).noneMatch(s -> s.key.equals("dualsense_touchpad") && "off".equals(s.initial) && String.join("|",s.choices).equals("off|point_and_press|direct"))
                || !GameSettings.visible("dualsense_touchpad",lowTouchpad.values,false) || !lowTouchpad.json().contains("\"dualsense_touchpad\":\"direct\"")
                || !settings.contains("dualsense_touchpad: DualSenseTouchpad::Off,")
                || (closed && (!java.contains("extends TouchpadGame") || !lowGame.contains("extends TouchpadGame")
                        || !touchpadGame.contains("void captureTouchpad(boolean playing)") || !lowGame.contains("void nativeTouchpadDevice(")))
                || !platform.contains("\"captureTouchpad\", \"(Z)V\"") || !lowAndroid.contains("\"captureTouchpad\", \"(Z)V\"")
                || !lowAndroid.contains("LowPowerGame_nativeTouchpadDevice(")
                || !lowAndroid.contains("pocket_native::app_touchpad(&settings)") || !lowSettings.contains("dualsense_touchpad: crate::touchpad::Mode"))
            throw new AssertionError("DualSense touchpad setting or capture bridge differs between the engines");
        String entry=Files.readString(root.resolve("android/app/src/main/java/io/github/zakuro/android/FrontendLaunch.java"));
        String lowOrigin=Files.readString(root.resolve("android/app/src/main/java/io/github/zakuro/android/LowPowerGame.java"));
        if(!entry.contains("outside=request.getBooleanExtra(\"outside\",true);") || !entry.contains("game.putExtra(\"outside\",outside);")
                || (closed && lowOrigin.split("FrontendLaunch\\.class",-1).length!=lowOrigin.split("GameLaunch\\.keepOrigin\\(this",-1).length)
                || launch.split("context, FrontendLaunch\\.class",-1).length!=launch.split("putExtra\\(\"outside\", false\\)",-1).length
                || (closed && (!java.contains("if (pendingRestart == null) GameLaunch.backToOrigin(this);") || !lowOrigin.contains("if (!replaced) GameLaunch.backToOrigin(this);"))))
            throw new AssertionError("A restart or a library start can lose where the game was started from");
        if(!launch.contains("if (DeviceSpecs.slow(context)) intent.putExtra(\"weak\", \"1\");")
                || !lowAndroid.contains("extra(app, \"weak\")") || !lowAndroid.contains("set_var(\"ZAKURO_STRONG\", \"0\")"))
            throw new AssertionError("The weak-device verdict does not reach the low-performance engine");
        if(!lowSettings.contains("tier::resolution(self.resolution, self.resolution_follows, strong())") || !lowSettings.contains("skip_serializing_if = \"is_default_frame_cap\""))
            throw new AssertionError("The low-performance engine saves unchanged tier defaults, which would outlast the verdict");
        String[][] shaderFields={{"shader_mode","gpu_shaders"},{"shader_execution","translate_shaders"},
            {"cpu_shader_jit","cpu_shader_jit"},{"shader_compilation","wait_for_shaders"},
            {"generic_shaders","generic_shaders"},{"depth_blits","depth_blits"},
            {"float_depth","float_depth"},{"static_blend","static_blend"}};
        for(String[] pair:shaderFields) {
            if(!Pattern.compile("\\b"+pair[1]+"\\s*:\\s*(?:match\\s+)?self\\."+pair[0]+"\\b").matcher(settings).find()
                    || !(hardware+jit).contains("options."+pair[1]))
                throw new AssertionError("Missing native shader consumer: "+pair[0]);
        }
        if(!settings.contains("gpu_timing: false,") || !runtime.contains("zakuro_gpu::GPU_TIMING.store(settings.gpu_timing,"))
            throw new AssertionError("gpu_timing is not off by default and given to the GPU");
        if(!Files.readString(root.resolve("android/app/src/main/java/io/github/zakuro/android/GameSettings.java")).contains("putExtra(\"resolution_chosen\", changedResolution())") || !platform.contains("env.new_string(\"resolution_chosen\")"))
            throw new AssertionError("A resolution chosen for one game is not told to the runtime");
        if(!runtime.contains("zakuro_gpu::perf::set(settings.perf_switches());")) throw new AssertionError("The speed experiments do not reach the GPU");
        String perf=Files.readString(root.resolve("crates/zakuro-gpu/src/perf.rs"));
        for(String line:perf.substring(perf.indexOf("switches! {")+11,perf.indexOf("fn forced_in_tests")).split("\n")) {
            String key=line.trim();
            if(!key.matches("[a-z_]+")) continue;
            if(!settings.contains(key+": false,") || !settings.contains(key+": self."+key+",") || Arrays.stream(GameSettings.ALL).noneMatch(setting->setting.key.equals(key) && Boolean.FALSE.equals(setting.initial)))
                throw new AssertionError(key+" is not off by default and given to the GPU");
        }
        if(!runtime.contains("zakuro_fs::READ_AHEAD.store(settings.read_ahead,"))
            throw new AssertionError("The read_ahead setting does not reach the ROM reader");
        String[] commands={"Pause","Save","Load","Restart","Recalibrate","Swap","Resume","Exit","LeaveRoom","JoinRoom","ReloadCheats","CycleLayout","Screenshot","Clip","Rewind","SaveResume"};
        String[] constants={"PAUSE","SAVE","LOAD","RESTART","RECALIBRATE","SWAP","RESUME","EXIT","LEAVEROOM","JOINROOM","RELOADCHEATS","CYCLELAYOUT","SCREENSHOT","CLIP","REWIND","KEEP_RESUME"};
        for(int i=0;i<(closed?commands.length:13);i++) {
            if(!Pattern.compile("\\b"+constants[i]+"\\s*=\\s*"+i+"\\b").matcher(java).find()
                    || !Pattern.compile("\\b"+i+"(?:\\s+if\\s+slot\\s*(?:<=|==)\\s*[0-9](?:\\s*\\|\\|\\s*slot\\s*==\\s*[0-9])?)?\\s*=>\\s*Command::"+commands[i]+"\\b").matcher(rust).find())
                throw new AssertionError("Java/Rust command mismatch: "+commands[i]);
        }
        for(String callback:new String[]{"updateNativeStats","showNativeMessage","showNativeError","showPauseMenu","closeSecondDisplay","showKeyboard","runHotkey"})
            if(!java.contains("void "+callback+"(") || !platform.contains("\""+callback+"\""))
                throw new AssertionError("Missing callback: "+callback);
        for(String[] callback:new String[][]{{"clipState","(I)V","int state"},{"gameDrawn","()V",""},{"videoState","(IILjava/lang/String;)V","int state, int percent, String path"}})
            if(closed && (!java.contains("void "+callback[0]+"("+callback[2]+")") || !platform.contains("\""+callback[0]+"\", \""+callback[1]+"\"")))
                throw new AssertionError("Missing callback: "+callback[0]);
        if (!java.contains("String prepareSaves()") || !platform.contains("\"prepareSaves\", \"()Ljava/lang/String;\""))
            throw new AssertionError("Missing save-access startup callback");
        if (!java.contains("void startPerformanceHints(int[] tids, long targetNanos)")
                || !platform.contains("\"([IJ)V\"") || !platform.contains("JValue::Long(target_nanos)"))
            throw new AssertionError("Performance hint target signature mismatch");
        if (!runtime.contains("if let Some(speed) = bridge::speed_limit()") || !runtime.contains("settings.speed_limit = speed as i32;"))
            throw new AssertionError("Quick-menu speed must update the setting used by input.speed() before retiming");
        if (!runtime.contains("system.rewind_by(seconds)"))
            throw new AssertionError("The rewind duration does not reach the snapshot history");
        for(GameSettings.Setting setting:GameSettings.ALL) {
            if(setting.key.equals("show_clock") || Arrays.asList("touch_controls","console_style","touch_auto_hide","show_battery","show_pause_button","orientation","resume_keep").contains(setting.key)) continue;
            if(!Pattern.compile("pub\\s+"+setting.key+"\\s*:").matcher(settings).find())
                throw new AssertionError("No native advanced setting: "+setting.key);
        }
        Matcher enumMatch=Pattern.compile("choice!\\(\\s*Binding,\\s*None,([^)]*)\\)").matcher(settings);
        if(!enumMatch.find()) throw new AssertionError("No Rust Binding enum");
        Set<String> variants=new TreeSet<>();
        for(String variant:enumMatch.group(1).split(",")) if(!variant.isBlank()) variants.add(variant.trim().replaceAll("(?<=.)([A-Z])","_$1").toLowerCase(Locale.ROOT));
        if(!variants.equals(new TreeSet<>(Arrays.asList(GameSettings.BINDING_TARGETS))))
            throw new AssertionError("Binding targets differ: Java "+new TreeSet<>(Arrays.asList(GameSettings.BINDING_TARGETS))+" Rust "+variants);
        Matcher hotkey=Pattern.compile("=> Some\\(\"([a-z_]+)\"\\)").matcher(settings); int hotkeys=0;
        while(hotkey.find()) { hotkeys++; if((closed || !Arrays.asList("rewind","record_clip","save_moment").contains(hotkey.group(1))) && !java.contains("case \""+hotkey.group(1)+"\":")) throw new AssertionError("Game.runHotkey does not handle "+hotkey.group(1)); }
        if(hotkeys!=9) throw new AssertionError("Expected nine hotkeys, found "+hotkeys);
        for(String method:new String[]{"nativeCommand","nativeSpeedLimit","nativeRewind","nativeTouch","nativeStick","nativeButton","nativeSecondSurface","nativeSecondTouch","nativeKeyboard","nativeClip","nativeTouchBindings","nativeExport","nativeLiveSettings","nativeTouchpadDevice"})
            if((closed || !Arrays.asList("nativeLiveSettings","nativeSpeedLimit","nativeRewind","nativeClip","nativeTouchBindings","nativeExport","nativeTouchpadDevice").contains(method)) && (!java.contains("void "+method+"(") || !rust.contains("Game_"+method+"(")))
                throw new AssertionError("Missing JNI export: "+method);
        if(!java.contains("native String nativeRoomStatus(") || !rust.contains("Game_nativeRoomStatus("))
            throw new AssertionError("Missing JNI export: nativeRoomStatus");
        Path quick=root.resolve("android/app/src/main/java/io/github/zakuro/android/QuickMenu.java");
        boolean swipes=Files.exists(quick) && Files.readString(quick).contains("K_SWIPE");
        if(!Pattern.compile("Game_nativeEdgeSwipe\\([^)]*edge: jfloat, drag: jfloat\\)").matcher(rust).find() || !runtime.contains("\"quick_swipe\"")
                || swipes!=java.contains("native void nativeEdgeSwipe(float edge, float drag);") || swipes!=java.contains("case \"quick_swipe\":"))
            throw new AssertionError("The edge swipe differs between Java and native");
        Path app=root.resolve("android/app/src/main/java/io/github/zakuro/android");
        String provider=Files.readString(app.resolve("SavesProvider.java")), low=Files.readString(app.resolve("LowPowerGame.java"));
        String open=provider.substring(provider.indexOf("ParcelFileDescriptor openDocument("),provider.indexOf("private void add("));
        int refuse=open.indexOf("if (isBackup(id) || isOlder(id) || isCopy(id)) throw"), lock=open.indexOf("SaveArchive.lock("), write=open.indexOf("SaveArchive.backup(");
        if(refuse<0 || refuse>lock || !provider.contains("dir || isBackup(id) || isOlder(id) || isCopy(id) ? 0 : Document.FLAG_SUPPORTS_WRITE"))
            throw new AssertionError("Backups and older saves must stay read-only in the Files provider");
        if(lock<0 || open.indexOf("saveFile(id)",lock)<0 || open.indexOf("saveFile(id)",lock)>write || open.substring(refuse,lock).contains("saveFile(id)"))
            throw new AssertionError("A write must resolve the save file after taking the lock, or a re-import can redirect it");
        if(!low.contains("SaveArchive.hold(") || low.indexOf("SaveArchive.shareSaves(")<low.indexOf("SaveArchive.hold("))
            throw new AssertionError("LowPowerGame must hold the game's save lock, then share its saves");
        String gate=low.substring(low.indexOf("protected void onCreate("),low.indexOf("super.onCreate(state);"));
        if(gate.indexOf("SaveArchive.lowMayAsk(")<gate.indexOf("SaveArchive.shareSaves(") || !gate.contains("removeExtra(\"rom\")"))
            throw new AssertionError("LowPowerGame must check the save copy and the consent before its native side starts");
        String frontend=Files.readString(app.resolve("FrontendLaunch.java"));
        if(!frontend.contains("This game has an update or DLC that low-performance mode doesn't use. Playing may damage or reset your save. A backup was made.")
                || !frontend.contains("SaveArchive.confirmLowMode(") || !frontend.contains("BUTTON_NEGATIVE).requestFocus()")
                || !frontend.contains("SaveArchive.lowModeCheck(") || frontend.indexOf("SaveArchive.lowModeCheck(")>frontend.indexOf("SaveArchive.confirmLowMode("))
            throw new AssertionError("The question before low-performance mode is not wired");
        String gameLaunch=Files.readString(app.resolve("GameLaunch.java"));
        int look=gameLaunch.indexOf("SaveArchive.lowMayAsk(");
        if(look<0 || look>gameLaunch.indexOf("LowPowerGame.class") || gameLaunch.contains("lowModeCheck("))
            throw new AssertionError("GameLaunch must ask before low-performance mode, without copying on the UI thread");
        String game=Files.readString(app.resolve("Game.java"));
        String prepare=game.substring(game.indexOf("String prepareSaves()"),game.indexOf("public void onCreate("));
        String runtimeSide=Files.readString(root.resolve("crates/zakuro-android/src/platform.rs"));
        String safety=Files.exists(app.resolve("SaveSafety.java")) ? Files.readString(app.resolve("SaveSafety.java")) : "";
        if(!prepare.contains("SaveArchive.lock(") || safety.indexOf("SaveArchive.linkSaves(")<0 || safety.indexOf("SaveArchive.normalModeStarts(")<safety.indexOf("SaveArchive.linkSaves(")
                || runtimeSide.indexOf("\"beforeNormalGame\"")<runtimeSide.indexOf("\"prepareSaves\"") || !runtimeSide.contains("io.github.zakuro.android.SaveSafety"))
            throw new AssertionError("The normal mode must link the saves and record the launch, under its lock, before the game opens the save");
        if(!Files.readString(app.resolve("Launcher.java")).contains("GameLaunch.intent(") || !frontend.contains("GameLaunch.intent("))
            throw new AssertionError("The launcher and the frontend link must go through GameLaunch");
        try(java.util.stream.Stream<Path> files=Files.list(app)) {
            for(Path file:(Iterable<Path>)files::iterator) {
                String name=file.getFileName().toString(), text=Files.readString(file);
                if(!name.equals("GameLaunch.java") && (text.contains("LowPowerGame.class") || text.contains(",Game.class") || text.contains(", Game.class")))
                    throw new AssertionError("A game is started past GameLaunch: "+name);
            }
        }
        String stale=closed ? "This build is for another version of the game. Build it again." : "Replace native game code";
        if(!frontend.contains(stale) || !frontend.contains("getBooleanExtra(\"stale\"") || (closed && (!frontend.contains("\"Build\"") || !frontend.contains("putExtra(\"build\"")))
                || !low.contains("code == 4") || !gameLaunch.contains("putExtra(\"stale\"") || (closed && !Files.readString(app.resolve("Launcher.java")).contains("getStringExtra(\"build\""))
                || !Files.readString(root.resolve("lowpower/engine/core/src/loader.rs")).contains("error.contains(\"another version\")")
                || !Files.readString(root.resolve("lowpower/frontend/src/lib.rs")).contains("before(STALE_CODE)"))
            throw new AssertionError("Code for another version must stop with a message that offers a build");
        if(!runtimeSide.contains("Couldn't protect this save, so the game wasn't started.") || !safety.contains("catch (Throwable"))
            throw new AssertionError("A failed save protection must say why");
        if(!frontend.contains("Backing up save") || !frontend.contains("COPIES.execute("))
            throw new AssertionError("The copy must run off the UI thread, saying so");
        String archive=Files.readString(app.resolve("SaveArchive.java"));
        String imports=Files.readString(app.resolve("GameImport.java"));
        for(String[] change:new String[][]{{"static String installModArchive(","ModArchive.install("},{"static String removeMods(android.content.Context context, String id, String... parts)","dropModParts("}}) {
            String body=imports.substring(imports.indexOf(change[0])); int drop=body.indexOf("QuickResume.removeOrStop(");
            if(drop<0 || drop>body.indexOf(change[1])) throw new AssertionError("Mods change under a kept spot: "+change[0]);
        }
        String restore=archive.substring(archive.indexOf("static void restoreZip("),archive.indexOf("static Path saveFile("));
        if(restore.indexOf("forgetLowConsent(")<0 || restore.indexOf("forgetLowConsent(")>restore.indexOf("Files.move(user, previous)"))
            throw new AssertionError("A restore must drop the consent before it swaps the save");
        if(closed) {
        String launcher=Files.readString(app.resolve("Launcher.java")), updater=Files.readString(app.resolve("Updater.java"));
        String dialog=Files.readString(app.resolve("SettingsDialog.java"));
        if(!dialog.substring(dialog.indexOf("private void retheme(")).split("private Runnable look")[0].contains(".relook()"))
            throw new AssertionError("a look change must reach both screens at once");
        String checking=launcher.substring(launcher.indexOf("void checkUpdate("),launcher.indexOf("void install(Context context"));
        int asked=checking.indexOf("Updater.find("), marked=checking.indexOf("putLong(\"checked\"");
        if(asked<0 || marked<asked || !checking.substring(asked,marked).contains("if (problem == null)") && !checking.substring(asked,marked).contains("if (failure == null)"))
            throw new AssertionError("The update check counts as done only after it succeeded, so a failed one is retried");
        if(checking.contains("Updater.download(") || updater.substring(updater.indexOf("static Release find("),updater.indexOf("private static List<Release> releases(")).split("static File download\\(")[0].contains("apkUrl")
                || !launcher.substring(launcher.indexOf("void install(Context context")).contains("Updater.download("))
            throw new AssertionError("The update APK is downloaded only after the user taps Install");
        if(!Files.readString(app.resolve("BuildService.java")).contains("cancelListener") || !launcher.contains("DeviceCompiler.pill("))
            throw new AssertionError("Cancel must show on the build's progress pill at once");
        }
        if(!runtime.contains("Sound::<Audio>::new(settings.keep_audio_stream)"))
            throw new AssertionError("The keep_audio_stream setting is not wired into the runtime");
        lowPowerInterface(root, app, low, game);
        System.out.println("Java/native contracts passed: "+(closed?"sixteen":"thirteen")+" command IDs, JNI exports, platform callbacks, advanced keys, eight shader consumer mappings, binding targets, hotkeys and room settings.");
    }

    private static void lowPowerInterface(Path root, Path app, String low, String game) throws Exception {
        String bridge=Files.readString(app.resolve("LowPowerBridge.java")), ui=Files.readString(app.resolve("LowPowerUi.java"));
        String exports=Files.readString(root.resolve("lowpower/android/src/bridge.rs")), host=Files.readString(root.resolve("lowpower/frontend/src/host.rs"));
        Map<String,String> types=Map.of("int","jint","boolean","jboolean","float","jfloat","String","JString");
        Map<String,String> declared=new TreeMap<>(), exported=new TreeMap<>();
        Matcher method=Pattern.compile("native\\s+void\\s+(native\\w+)\\(([^)]*)\\)").matcher(bridge);
        while(method.find()) {
            List<String> arguments=new ArrayList<>();
            for(String argument:method.group(2).split(",")) if(!argument.isBlank()) arguments.add(types.get(argument.trim().split("\\s+")[0]));
            declared.put(method.group(1),arguments.toString());
        }
        Matcher export=Pattern.compile("Java_io_github_zakuro_android_LowPowerBridge_(native\\w+)\\(([^)]*)\\)").matcher(exports);
        while(export.find()) {
            List<String> arguments=new ArrayList<>();
            for(String argument:export.group(2).split(",")) if(!argument.isBlank()) arguments.add(argument.substring(argument.indexOf(':')+1).trim());
            exported.put(export.group(1),arguments.subList(2,arguments.size()).toString());
        }
        if(declared.size()!=12 || !declared.equals(exported) || !bridge.contains("System.loadLibrary(\"zakuro_lowpower\")"))
            throw new AssertionError("LowPowerBridge and its Rust exports differ: Java "+declared+", Rust "+exported);
        Map<String,Integer> javaNumbers=numbers(bridge,"\\b([A-Z_]+)\\s*=\\s*(\\d+)\\b"), rustNumbers=numbers(host,"pub const ([A-Z_]+): i32 = (\\d+);");
        if(javaNumbers.size()!=16 || !javaNumbers.equals(rustNumbers) || javaNumbers.getOrDefault("SWIPED",-1)!=6 || javaNumbers.getOrDefault("OWN_MENU",-1)!=7)
            throw new AssertionError("Low-performance command and event numbers differ: Java "+javaNumbers+", Rust "+rustNumbers);
        for(String command:new String[]{"PAUSE","SAVE","LOAD","RESTART","SWAP","RESUME","EXIT","CYCLELAYOUT"})
            if(!Pattern.compile("\\b"+command+"\\s*=\\s*"+javaNumbers.get(command)+"\\b").matcher(game).find())
                throw new AssertionError("The command numbers of the two engines differ: "+command);
        String shrink=Files.readString(root.resolve("android/scripts/shrink.ps1"));
        String kept=shrink.substring(shrink.indexOf("-keepclassmembers class io.github.zakuro.android.LowPowerGame")).split("\n")[0];
        if(!low.contains("public boolean openMenu()") || !exports.contains("\"openMenu\", \"()Z\"") || !kept.contains("openMenu(...)")
                || !low.contains("public void engineEvent(int kind, int value, String text)") || !exports.contains("\"engineEvent\", \"(IILjava/lang/String;)V\"") || !kept.contains("engineEvent(...)")
                || !shrink.contains("-keep class io.github.zakuro.android.LowPowerMenu { <init>(io.github.zakuro.android.LowPowerGame); }"))
            throw new AssertionError("openMenu, engineEvent or the menu's keep rule are not wired on both sides");
        String beforeNative=low.substring(low.indexOf("protected void onCreate("),low.indexOf("super.onCreate(state);"));
        if(!beforeNative.contains("SaveArchive.hold(") || !beforeNative.contains("nativeHosted("))
            throw new AssertionError("LowPowerGame must hold the save lock and say who draws the menu before its native side starts");
        int namedByString=0;
        for(String name:new String[]{"LowPowerBridge","LowPowerUi","LowPowerGame","LowPowerScreen","GameSettings"}) {
            String source=Files.readString(app.resolve(name+".java"));
            Matcher named=Pattern.compile("LowPowerMenu|LowPowerOverlay|LowPowerSettings").matcher(source);
            while(named.find()) namedByString++;
            String code=source.replaceAll("\"(?:[^\"\\\\\n]|\\\\.)*\"|(?s:/\\*.*?\\*/)|//[^\n]*","");
            Matcher closed=Pattern.compile("\\b(LowPowerMenu|LowPowerOverlay|LowPowerSettings|Sheet|SettingsPage|SettingsDialog|QuickMenu|Console|TouchButtons|Palette|Glyphs|Motion|Sfx)\\b").matcher(code);
            if(closed.find()) throw new AssertionError(name+".java needs a class the public build does not have: "+closed.group(1));
        }
        if(namedByString!=1 || !ui.contains("\"io.github.zakuro.android.LowPowerMenu\""))
            throw new AssertionError("Only LowPowerUi's one string may name the low-performance interface classes");
    }

    private static Map<String,Integer> numbers(String source, String constant) {
        Map<String,Integer> out=new TreeMap<>();
        Matcher found=Pattern.compile(constant).matcher(source);
        while(found.find()) out.put(found.group(1),Integer.parseInt(found.group(2)));
        return out;
    }
}
