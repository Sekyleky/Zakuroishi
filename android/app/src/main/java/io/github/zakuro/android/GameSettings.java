package io.github.zakuro.android;

import android.content.Context;
import android.content.Intent;
import android.content.SharedPreferences;
import java.io.File;
import java.util.*;
import java.util.function.BooleanSupplier;

final class GameSettings {
    static final String[] GROUPS = {"Display", "Performance", "Controls", "Button mapping", "Motion", "Audio", "System", "Advanced"};
    static final class Setting {
        final String key, label, group, help;
        final Object initial;
        final float min, max;
        final String[] choices;
        Setting(String group, String key, String label, Object initial, float min, float max,
                String choices, String help) {
            this.group = group; this.key = key; this.label = label; this.initial = initial;
            this.min = min; this.max = max; this.choices = choices == null ? null : choices.split("\\|");
            this.help = help;
        }
        Object normalize(Object value) {
            if (initial instanceof Boolean) return value instanceof Boolean ? value : initial;
            if (key.equals("dual_display") && value instanceof Boolean) return (Boolean) value ? SecondScreen.ON : SecondScreen.OFF;
            if (key.equals("short_vsync_queue") && value instanceof Boolean) return (Boolean) value ? "on" : "off";
            if (initial instanceof String) {
                if (value instanceof String && (choices == null ? ((String) value).length() <= 64 : Arrays.asList(choices).contains(value))) return value;
                return initial;
            }
            if (!(value instanceof Number)) return initial;
            double number = ((Number) value).doubleValue();
            if (!Double.isFinite(number)) return initial;
            number = Math.max(min, Math.min(max, number));
            if (initial instanceof Integer) return Integer.valueOf((int) Math.round(number));
            return Float.valueOf((float) number);
        }
    }
    private static Setting flag(String group, String key, String label, boolean value, String help) {
        return new Setting(group, key, label, value, 0, 1, null, help);
    }
    private static Setting choice(String group, String key, String label, String value, String choices, String help) {
        return new Setting(group, key, label, value, 0, 0, choices, help);
    }
    private static Setting text(String group, String key, String label, String help) {
        return new Setting(group, key, label, "", 0, 0, null, help);
    }
    private static Setting number(String group, String key, String label, Object value, float min, float max, String help) {
        return new Setting(group, key, label, value, min, max, null, help);
    }
    static final Setting[] ALL = {
        choice("Display", "dual_display", "Bottom screen on second display", "auto", "auto|on|off", "Auto uses a built-in second screen. On also uses a TV or other display."),
        choice("Display", "layout", "Screen layout", "stacked", "stacked|side_by_side|large_top|hybrid|inset|custom|top_only|bottom_only", "How the two 3DS screens share one display. Inset puts one small in a corner of the other."),
        choice("Display", "inset_corner", "Inset corner", "top_right", "top_right|top_left|bottom_right|bottom_left", "Where the small screen sits."),
        number("Display", "inset_size", "Inset size (%)", 28, 15, 50, "Width of the small screen, in percent of the display."),
        number("Display", "inset_opacity", "Inset opacity (%)", 100, 30, 100, "Lower values let the big screen show through."),
        flag("Display", "swap_screens", "Swap top and bottom screens", false, "Exchange their positions in the selected layout."),
        flag("Display", "external_stretch", "Fill second display", false, "Fill the physical second display independently of the main display. Can change the picture proportions."),
        flag("Display", "late_screens", "Delay second display by one frame", false, "Let the second display use the previous frame to reduce GPU waits. Turn off for the newest picture. Only matters where the second display's picture has to be read back."),
        choice("Display", "orientation", "Display orientation", "landscape", "auto|landscape|portrait", "Automatic follows device rotation. Landscape and Portrait follow the sensor within the selected orientation."),
        choice("Display", "screen_rotation", "Screen rotation", "normal", "normal|clockwise|counterclockwise|upside_down", "Turns both screens inside the display, to hold the handheld sideways for book-style games. Touch turns with them."),
        choice("Display", "filter", "Picture filter", "smooth", "smooth|sharp|pixels", "How the screens look when scaled."),
        choice("Display", "picture_effect", "Picture effect", "none", "none|sharpen|vivid_colours|scanlines|smooth_edges|upscale|custom", "Upscale: redraws edges sharply, costs some speed. Sharpen: crisper detail. Vivid colours: richer colour and contrast. Scanlines: darkened lines like an old screen. Smooth edges: softens jagged edges. Custom shader: your own picture shader from the shaders folder, 2D only."),
        number("Display", "effect_strength", "Effect strength (%)", 50, 0, 100, "How strongly the picture effect applies."),
        text("Display", "custom_shader", "Custom shader file", "For Custom shader: a .glsl file name in Android/data/io.github.zakuro.android/files/shaders. If it does not compile, the normal picture shows and a message says why."),
        number("Display", "field_of_view", "Field of view (%)", 100, 80, 130, "Above 100 shows more of 3D scenes; things can pop in at the edges."),
        number("Display", "top_width", "Top screen shape", 400f, 320, 800, "Original 5:3, 16:9 or 21:9. Wide shapes show more of a game's 3D to the sides and stretch its menus and 2D."),
        flag("Display", "widen_3d", "Show more 3D in wide shapes", true, "With a wide top screen shape, draw 3D scenes wider instead of stretching them. Things a game leaves out at the screen's edge can pop in. Built-in 16:9 mods force 16:9 and this on; turn off only for external widescreen codes."),
        number("Display", "screen_gap", "Screen gap", 0, 0, 40, "Space between the two screens, in console pixels, in Stacked and Side by side."),
        number("Display", "small_screen", "Small screen size (%)", 50, 25, 100, "Size of the small screens in Large top and Hybrid, in percent."),
        flag("Display", "stretch", "Fill the available screen area", false, "Changes the picture's proportions to fill its area."),
        flag("Display", "integer_scale", "Whole-pixel scaling", false, "Use whole scaling steps where the layout allows."),
        choice("Display", "texture_upscale", "Texture upscaling", "off", "off|smooth|crisp|crisp_4x", "Sharpens a game's textures without an HD pack; costs speed and memory. Crisp 4x takes about four times the memory."),
        flag("Display", "redraw_text", "Redraw text", false, "Draws the game's own letters as smooth, sharp outlines. Very small text stays as it is."),
        number("Display", "anisotropy", "Anisotropic filtering", 1, 1, 16, "Keeps floors and roads sharp at a distance; higher costs a little speed."),
        choice("Display", "ambient_occlusion", "Ambient occlusion", "off", "off|low|high", "Experimental. Soft shade where 3D surfaces meet; costs speed. Applies when the game starts next."),
        number("Display", "occlusion_strength", "Occlusion strength (%)", 50, 10, 100, "How dark that shade is."),
        choice("Display", "background", "Background colour", "black", "black|dark_grey|grey|white|custom", "The colour around and between the screens. Custom uses the colour below."),
        text("Display", "background_hex", "Custom background colour (#RRGGBB)", "For Custom: # and six hex digits, like #203040. Anything else shows black."),
        number("Display", "top_x", "Custom: top screen left (%)", 27, 0, 100, "Used by the Custom layout. Where the top screen's left edge is, in percent of the display width."),
        number("Display", "top_y", "Custom: top screen top (%)", 0, 0, 100, "Used by the Custom layout. Where the top screen's top edge is, in percent of the display height."),
        number("Display", "top_size", "Custom: top screen width (%)", 46, 10, 100, "Used by the Custom layout. The top screen's width in percent of the display width; its height follows its shape."),
        number("Display", "bottom_x", "Custom: bottom screen left (%)", 32, 0, 100, "Used by the Custom layout. Where the bottom screen's left edge is, in percent of the display width."),
        number("Display", "bottom_y", "Custom: bottom screen top (%)", 50, 0, 100, "Used by the Custom layout. Where the bottom screen's top edge is, in percent of the display height."),
        number("Display", "bottom_size", "Custom: bottom screen width (%)", 36, 10, 100, "Used by the Custom layout. The bottom screen's width in percent of the display width; it is drawn over the top screen where they overlap."),
        flag("Display", "show_fps", "Show FPS", false, "Updates the in-game status overlay once a second."),
        flag("Display", "show_clock", "Show clock", true, "Show the device's local time during play."),
        flag("Display", "show_battery", "Show battery level", false, "Show battery percentage and charging status in the game HUD."),
        choice("Display", "stereo", "Stereoscopic 3D", "off", "off|anaglyph|side_by_side|half_side_by_side|interlaced", "Requires a game that draws both eyes. Anaglyph uses red/cyan glasses."),
        number("Display", "slider_3d", "3D depth", 0f, 0, 1, "The emulated console's 3D slider; leave at zero for a flat picture."),
        flag("Display", "stereo_swap", "Swap 3D eyes", false, "Exchange left and right eye images."),
        number("Performance", "speed_limit", "Game speed limit (%)", 100, 0, 400, "100% is the game's intended speed. Higher is faster and 0 removes the limit, with more heat and battery use."),
        number("Performance", "fast_forward_speed", "Fast-forward speed (hold button, %)", 150, 0, 400, "Hold your mapped Fast-forward button for this speed. Release it to restore the normal speed setting. 0 is unlimited. Uses more battery and runs hotter."),
        choice("Display", "display_refresh", "Screen refresh rate", "auto", "auto|60|120", "Auto leaves it to Android, or may ask for 120 while Follow the screen is on. 120 asks a 120 Hz screen for that mode and holds each picture of a 60 FPS game for two refreshes. Requires restart."),
        flag("Display", "follow_screen", "Follow the screen", false, "Runs the game in step with the screen, for more even motion. Speed changes by less than 1 %. Uses 120 Hz where the screen has it, unless Screen refresh rate is 60; that costs some battery. Needs Pace to display refresh and the 60 FPS cap. Applies without a restart."),
        number("Performance", "frame_cap", "Frame rate cap", 60, 0, 240, "Limits pictures presented per second. Zero is unlimited. This does not speed up the game's clock."),
        flag("Performance", "run_ahead", "Run-ahead (1 frame)", false, "Experimental. Predicts one frame to reduce input delay at normal speed. Costs CPU and GPU time. Unavailable with Rewind, 120 FPS mods, frame generation, interpolation or texture dumping. Restart to apply."),
        flag("Advanced", "rewind", "Rewind", false, "Adds Rewind to the game menu, using up to 256 MB and turning run-ahead off. Rewinding does not undo an in-game save."),
        number("Advanced", "rewind_seconds", "Rewind length (seconds)", 30, 10, 60, "How far back you can go; longer uses more memory."),
        flag("Advanced", "vsync_pacing", "Pace to display refresh (vsync)", true, "At normal speed and the 60 FPS cap, present on each display refresh for even frame times; fast-forward still presents freely. Turn off to present without waiting, as before. Applies without a restart."),
        flag("Advanced", "performance_hints_tight", "Performance hints: keep cores fast", false, "Keeps the processor faster between frames. No gain on an AYN Thor in one game; may help on devices with a Mali graphics chip (not tested by us). Uses more battery. Android 12 or newer. Requires restart."),
        flag("Advanced", "request_wait_idle", "Service requests wait for the reply even when idle", false, "Off: a request to a system service is answered at once when no other game thread could run, so the core no longer waits on the GPU for every request. On brings back the old wait, to compare. Requires restart."),
        choice("Advanced", "short_vsync_queue", "Vsync: show frames sooner", "auto", "auto|on|off", "With Vsync pacing, keeps fewer pictures waiting, so buttons answer a little sooner. Leave it on Auto: that turns it on with a Turnip driver only. Choose Off if the game stutters. Applies without a restart."),
        flag("Advanced", "timed_presents", "Show pictures on time", false, "Experimental. Starts each frame just in time for the screen, so buttons may answer sooner. Turn it on only to try this with a game that already runs smoothly, and off again if it stutters. Needs Vsync pacing; does nothing with Follow the screen, frame interpolation or frame generation. Applies when the game starts next."),
        flag("Performance", "low_power", "Low-performance mode", false, "For handhelds too slow for the normal mode, and for GPUs without Vulkan 1.3. Runs the game with Pocket Native's engine: an OpenGL ES 3.1 renderer tuned for Mali GPUs and game code written as ARM64. It needs its own game code: Build on device while this is on, or import a title.so built for it. Saves are shared; save states, updates and DLC are not. Change its other settings from the menu during play."),
        flag("Performance", "interpolate", "Frame interpolation", false, "Draws a picture in between for games that run at 30 fps, so motion looks like 60 at normal game speed. Use a Turnip driver: on the stock driver games can slow down. Adds a little input delay. Needs hardware rendering; off while GPU readback is forced or the top screen is on the second display. May show artifacts. Turning this on turns off Frame generation."),
        flag("Performance", "frame_generation", "Frame generation (Lossless Scaling)", false, "Experimental. Shows pictures made between the game's own, so a 30 fps game looks much smoother. Needs a Turnip driver and your own copy of Lossless Scaling, a paid app that is not included: import its Lossless.dll below. Adds input delay, and text and menus can smear. More heat and battery use. Top screen only. Turning this on turns off Frame interpolation."),
        number("Performance", "frame_generation_multiplier", "Pictures per game picture", 4, 2, 4, "4× runs the panel at 120 Hz. If Android holds the screen at 60 Hz, 4× switches itself to 2×, which stays at 60 Hz."),
        flag("Performance", "frame_generation_rest", "Frame generation: rest in 60 FPS scenes", true, "Where the game itself draws 60 pictures a second (titles, intros, some menus), show those and make none in between. Such scenes otherwise run slow at 4×. Requires restart."),
        flag("Performance", "rest_added_pictures", "Pause added pictures when too slow", true, "Frame interpolation and frame generation pause for a while when the game can't keep its full speed with them. Does nothing with both off. Requires restart."),
        flag("Advanced", "frame_generation_prebuild", "Frame generation: prepare while the game loads", true, "Build frame generation before the game's first picture, so the game starts a moment later instead of stalling for about half a second in its intro. Off builds it at the first picture. Requires restart."),
        number("Performance", "frame_generation_flow", "Motion search size", 100, 25, 100, "Smaller costs the GPU less and follows motion less closely."),
        flag("Performance", "warm_before_start", "Prepare shaders before the game starts", true, "Shows a loading bar while shaders from the game's files and earlier runs are prepared. Waits up to 20 seconds, or choose Start now. Requires restart."),
        flag("Advanced", "warm_vertex_programs", "Warm up vertex programs at launch", true, "Remember the CPU vertex programs this game used and compile them in the background when it starts, so attacks and cutscenes seen before don't stutter. Turn off only to compare. Requires restart."),
        flag("Advanced", "warm_pipelines", "Warm up GPU pipelines at launch", true, "Remember the GPU pipelines this game used and create them in the background when it starts. Turn off only to compare. Requires restart."),
        flag("Advanced", "prepare_from_game", "Prepare shaders from the game's files", false, "In low-performance mode, prepares the shaders found in the game's files before it starts, for up to 60 seconds. Requires restart."),
        flag("Advanced", "share_vertex_code", "Share matching vertex programs", false, "Compiles vertex programs that differ only in unused code once. Experimental. Turn off if shapes look broken. Requires restart."),
        flag("Advanced", "exact_ahead", "Build pipelines from the game's materials", false, "Needs Prepare shaders from the game's files. Also builds the exact GPU pipelines for the materials it finds, before you meet them. Experimental. Requires restart."),
        flag("Performance", "custom_driver", "Use selected custom Vulkan driver", false, "Requires an imported ARM64 Android Vulkan driver and packaged native driver support. Restart after changing. Driver compatibility depends on your GPU. A bad driver can crash or hang the app or the device; switch back to the stock driver in Settings if a game no longer starts."),
        flag("System", "resume_state", "Quick Resume", false, "Keeps your spot when you leave a game. Updating the app clears it. Saving inside the game is still the safe way."),
        number("System", "resume_keep", "Games kept", 3, 3, 10, "When there are more, the one played longest ago is dropped. Saves and save states are not touched."),
        choice("Controls", "button_mapping", "Face button layout", "nintendo", "nintendo|xbox", "Choose Nintendo positions or Xbox button labels."),
        choice("Controls", "dpad_mode", "D-pad mode", "dpad", "dpad|circle_pad", "What the D-pad drives: the 3DS D-pad, or the Circle Pad at full tilt (for games that only read the stick)."),
        choice("Controls", "left_stick", "Left stick", "circle_pad", "circle_pad|dpad", "Map the physical left stick to the Circle Pad or D-pad."),
        choice("Controls", "right_stick", "Right stick", "c_stick", "c_stick|cursor|stylus_drag", "C-stick, a touch cursor, or a stylus that drags on the bottom screen."),
        choice("Controls", "dualsense_touchpad", "DualSense touchpad", "off", "off|point_and_press|direct", "Point and press moves the cursor and clicks the bottom screen. Direct touches the screen as soon as your finger touches the pad. Experimental, untested on a real controller."),
        number("Controls", "deadzone", "Stick dead zone", 0.15f, 0, 0.9f, "Ignore small stick movement around the center."),
        number("Controls", "cursor_speed", "Touch cursor speed", 1f, 0.1f, 5, "Speed of the right-stick touch cursor."),
        number("Controls", "slow_motion_speed", "Slow motion speed (%)", 50, 25, 90, "Game speed while Slow motion is on."),
        flag("Advanced", "latch_short_presses", "Never miss a quick tap", true, "A button or touch pressed and released within one frame still reaches the game for that frame. Turn off only to compare. Requires restart."),
        flag("Advanced", "refill_vsync_queue", "Catch up further after a stutter", false, "With vsync pacing, run up to three frames at once after a slow one instead of one, so the next stutter shows less and the sound keeps its reserve. Does nothing on a 120 Hz screen. Not measured yet. Requires restart."),
        flag("Controls", "touch_controls", "On-screen console", true, "For phones and foldables: draws a handheld around the game with both screens, a Circle Pad, D-pad, C-stick and buttons. It fits itself to the device and how you hold it; Screen layout and Display orientation count only while it is hidden."),
        choice("Controls", "console_style", "Console style", "zakuroishi", "zakuroishi|classic|new|simple", "Zakuroishi: jewel buttons in your theme colour. Classic: like the first 3DS, without C-stick, ZL and ZR. New: like the New 3DS, with coloured buttons. Simple: only see-through buttons and bigger screens."),
        flag("Controls", "touch_auto_hide", "Hide it with a gamepad", true, "Hide the on-screen console while a gamepad or joystick is connected or built in."),
        flag("Controls", "show_pause_button", "Show pause button", false, "An on-screen Pause button in the top-right corner. Back or the controller's menu button pauses either way."),
        flag("Motion", "motion_enabled", "Use device motion", true, "Use the handheld's accelerometer and gyroscope when available. Hold still briefly after resuming."),
        number("Motion", "gyro_sensitivity", "Gyroscope sensitivity", 1f, 0, 5, "Scales rotation input; does not change gravity."),
        flag("Motion", "gyro_invert_x", "Invert gyro pitch", false, "Reverse rotation around the X axis."),
        flag("Motion", "gyro_invert_y", "Invert gyro yaw", false, "Reverse rotation around the Y axis."),
        flag("Motion", "gyro_invert_z", "Invert gyro roll", false, "Reverse rotation around the Z axis."),
        flag("Motion", "stick_motion", "Use right stick for motion", false, "Use the right stick for tilt input."),
        number("Motion", "stick_motion_sensitivity", "Stick motion sensitivity", 1f, 0, 5, "Scales motion generated by the right stick."),
        flag("Motion", "stick_motion_gate", "Require motion button", true, "Hold the selected tilt button to use stick motion. Disable to use stick motion continuously."),
        choice("Motion", "tilt_button", "Stick-motion gate button", "l3", "always|l1|l2|r1|r2|l3|r3", "Used when Require motion button is enabled. A controller action bound to Motion gate can also activate it."),
        flag("Motion", "reverse_tilt_x", "Invert stick-motion horizontal tilt", false, "Reverse horizontal tilt from the right stick, independently of device gyroscope axes."),
        flag("Motion", "reverse_tilt_y", "Invert stick-motion vertical tilt", false, "Reverse vertical tilt from the right stick, independently of device gyroscope axes."),
        flag("Audio", "mute", "Mute game audio", false, "Silence audio without changing the saved volume."),
        number("Audio", "volume", "Game volume", 1f, 0, 1, "Volume within the device's media volume."),
        choice("Audio", "microphone", "Microphone", "off", "off|device", "Lets games that listen hear the handheld's microphone while they sample it. Android asks for permission the first time."),
        flag("Advanced", "audio_queue_managed", "Keep sound in step with the picture", true, "Hold about 125 ms of sound, adjust playback a fraction of a percent to stay there, and stretch the sound instead of cutting out when the game falls behind. Off restores the older queue, which drifts up to 250 ms behind. Requires restart."),
        flag("Audio", "low_latency_audio", "Low-latency sound output", false, "Ask Android for its fast audio path, which plays sound sooner after the game makes it. On the AYN Thor a system equalizer blocks that path, so this changes nothing there. Requires restart."),
        number("System", "region", "Console region", -1, -1, 6, "Automatic uses the game's own region."),
        number("System", "language", "Console language", -1, -1, 11, "Device follows this device's language where the game's region has it. Games only provide languages included in their release. Applies at the next start."),
        flag("System", "new_3ds", "Emulate New Nintendo 3DS", false, "Changes the emulated console model and extra controls. Requires a restart."),
        flag("Advanced", "hardware_renderer", "Hardware 3D renderer", true, "Use GPU rendering. Disable for the upstream software 3D renderer. Vulkan still presents the screens; HD textures, resolution scaling and interpolation require hardware rendering."),
        flag("Advanced", "aot", "Use compiled native game code", true, "Recommended. Turn off to use the interpreter for troubleshooting; it can be considerably slower."),
        choice("Advanced", "native_mods", "Compile built-in mods", "auto", "auto|on|off", "Auto skips slower devices. Use Game files → Build mod code after changing mods. Off uses the interpreter for changed code. Requires restart."),
        flag("Advanced", "skip_idle_loops", "Skip idle loops", true, "Upstream optimization for loops waiting for an event."),
        choice("Advanced", "shader_mode", "Vertex shader processing", "auto", "auto|gpu|cpu", "Automatic uses the upstream supported path. GPU runs vertex shaders on the GPU; CPU processes vertices on the CPU. Primarily affects the hardware 3D renderer. Requires restart."),
        flag("Advanced", "safe_gpu_shaders", "Guard GPU vertex shaders on the system driver", true, "The stock Qualcomm driver crashes with GPU vertex shaders, so they fall back to Auto unless a custom driver is used. Turn off only to test. Requires restart."),
        choice("Advanced", "shader_execution", "GPU vertex shader execution", "compiled", "compiled|interpreted", "Choose translated GPU vertex shaders or the GPU shader interpreter. This is separate from CPU shader compilation and compiled native game code. Requires restart."),
        flag("Advanced", "cpu_shader_jit", "Compile CPU vertex shaders", true, "Use the CPU vertex shader compiler instead of its interpreter when the CPU vertex path is active. Does not change GPU shader execution or compiled native game code. Requires restart."),
        choice("Advanced", "shader_compilation", "Specialized shader compilation", "async", "async|wait", "Asynchronous compilation uses the upstream fallback while specialized GPU pipelines compile. Wait blocks until a specialized pipeline is ready and can cause stutter. Requires restart."),
        flag("Advanced", "generic_shaders", "Use generic shaders", false, "Use upstream generic GPU shaders instead of specialized pipelines. A compatibility option for the hardware 3D renderer; may reduce performance. Requires restart."),
        flag("Advanced", "shade_ahead", "Shade draws on other threads", true, "Shade upcoming draws on other CPU cores ahead of the one drawing (CPU vertex path). Turn off only to compare. Requires restart."),
        flag("Advanced", "tile_passes", "Lighter render passes", true, "Clear buffers as a pass starts, draw everything for one buffer in one pass and let the GPU prepare the next pass while one runs. Requires restart."),
        flag("Advanced", "kept_arrays", "Keep vertex arrays on the GPU", true, "Keep models' vertex data that stays the same in GPU memory across draws instead of copying it every time (hardware renderer). Turn off only to compare. Requires restart."),
        flag("Advanced", "depth_blits", "Use supported depth blits", true, "Allow the hardware renderer's depth blit path only when supported by the GPU. Disabling it uses the upstream fallback. Requires restart."),
        flag("Advanced", "float_depth", "Prefer floating-point depth", false, "Prefer the upstream floating-point depth format, with supported-format fallback. A hardware-renderer compatibility option. Requires restart."),
        flag("Advanced", "static_blend", "Use static blend state", false, "Disable the upstream dynamic blend optimization and use static pipeline blend state for driver troubleshooting. May increase pipeline compilation. Requires restart."),
        flag("Advanced", "fast_texture_decode", "Fast texture decoding", true, "Decode compressed textures block by block and skip HD-pack lookups that cannot match. Turn off only to compare. Requires restart."),
        flag("Advanced", "async_pack_lookup", "HD textures: look up pictures in the background", true, "Match new textures against the HD pack on a background thread; an HD picture may appear a frame later. Turn off only to compare. Requires restart."),
        flag("Advanced", "dump_textures", "Dump textures", false, "Saves each new texture the game uses as a PNG, for making texture packs. Uses storage and can slow the game. Requires restart."),
        flag("Advanced", "pooled_uploads", "HD textures: pooled upload memory", true, "Reuse GPU memory for HD texture pictures instead of allocating it per picture. Reduces hitches when a battle starts. Turn off only to compare. Requires restart."),
        flag("Advanced", "upload_size_budget", "HD textures: limit upload size per frame", true, "Upload at most a frame's budget of HD picture data; the original texture shows for a frame or two meanwhile. Turn off only to compare. Requires restart."),
        flag("Advanced", "threaded_picture_copy", "HD textures: copy pictures in the background", true, "Copy HD pictures into upload memory on background threads instead of the emulation thread. Turn off only to compare. Requires restart."),
        flag("Advanced", "skip_unseen_right_eye", "Skip the unseen right eye (experimental)", false, "With 3D off, do not draw the right eye's picture in games that draw one anyway. May drop or flicker pictures; turn off if it does. Requires restart."),
        flag("Advanced", "follow_right_eye_copies", "Skip the unseen right eye: follow copies (experimental)", false, "Needs Skip the unseen right eye. Goes on skipping in games that copy the right eye's picture, as long as only the right eye uses the copy. Requires restart."),
        flag("Advanced", "background_state_save", "Save states in the background", false, "The game goes on while a save state is packed and written, instead of stopping until it is on the storage. Takes about 135 MB more memory for that moment. Requires restart."),
        flag("Advanced", "gpu_readback", "GPU screen readback", false, "Troubleshooting: copy the GPU screens back before presenting instead of sharing GPU images. Can reduce performance."),
        flag("Advanced", "turnip_sysmem", "Turnip: render in system memory", false, "Custom Mesa/Turnip drivers only (TU_DEBUG=sysmem). Testing option for a black block in a screen corner; may cost performance. Requires restart."),
        choice("Advanced", "stock_driver_descriptor_sets", "Stock driver: safer resource binding", "auto", "auto|on|off", "The stock Qualcomm driver can write to memory it already freed when a game draws, which may crash the game or garble its picture. Auto is a precaution against that on this driver only. On and Off are for comparing. Requires restart."),
        flag("Advanced", "gpu_timing", "Measure graphics chip time", false, "For testing: adds the graphics chip's busy time per frame (gpu_ms) to the benchmark line in the log. Not tried on every graphics chip. Requires restart."),
        flag("Advanced", "pre_rotate", "Draw rotated for the screen", false, "Experimental, not measured. Draw the picture already turned the way the screen is built. May spare the graphics chip a step on some phones. Turn off if the picture or touch is the wrong way round. Requires restart."),
        flag("Advanced", "fit_resolution", "Lower the resolution after a slow session", false, "Experimental, not measured. If the last session was slow because of the graphics chip, start this game one resolution step lower. Only works for a game with no resolution of its own set. Needs Measure graphics chip time. Requires restart."),
        flag("Advanced", "half_step_resolution", "Add half a resolution step", false, "A picture quality step, not a speed-up. Draw at half a step above the chosen resolution, for example 1.5× instead of 1×. Needs more from the graphics chip. Text or edges may shift by a pixel. Requires restart."),
        flag("Advanced", "lean_passes", "Leaner render passes", false, "Experimental. Clear and copy only the parts of the picture that need it. Meant for weak graphics chips. Turn off if parts of the picture are old or missing. Requires restart."),
        flag("Advanced", "force_blending", "Force blending", false, "For testing: blend solid drawings again, to compare."),
        flag("Advanced", "image_block_prefetch", "Prepare picture memory early", false, "Experimental. Asks for picture memory before it is needed. May reduce short stutters, not measured yet. Leave it off unless you are testing this. Requires restart."),
        flag("Advanced", "compiler_background", "Build shaders in the background", false, "Experimental. While you play, shaders are built at lower priority on the slower cores. May reduce short stutters, not measured yet; new effects may take longer to appear. Leave it off unless you are testing this. Requires restart."),
        flag("Advanced", "lean_helpers", "Fewer helper threads on small processors", false, "Experimental. Uses fewer helper threads where the processor has few fast cores. On bigger processors the number stays the same and the helpers are only moved off the fastest core. May help or slow a game. Requires restart."),
        flag("Audio", "keep_audio_stream", "Keep the sound output open", true, "Keep one sound output open over the menu, quick states and rewind, so the sound comes back whole and without a stall. It is still opened again when the output device changes. Off opens it anew each time, to compare. Requires restart."),
        choice("Advanced", "room_mode", "Local wireless room", "off", "off|join|host", "Local wireless: join a room on another Zakuroishi or Zakuro, or host one. Both need the same game. Not encrypted. Use it only on a network you trust."),
        text("Advanced", "room_address", "Room address", "Join: the host's address, like 192.168.0.10:24873. Host: a port from 1024 up, or empty for 24873."),
        text("Advanced", "room_nickname", "Nickname", "The name others see. Empty is Player."),
        text("Advanced", "room_name", "Room name", "Host only: the name the room shows. Empty is \"<nickname>'s room\"."),
        text("Advanced", "room_password", "Room password", "Set one before hosting: with none, anyone who can reach this device can join. Host and guests use the same one."),
        flag("Advanced", "helper_threads_give_way", "Background work gives way to the game", true, "Shader and texture preparation in the background runs a little below the game's own threads and may use any processor core. Turn off only to compare. Requires restart."),
        flag("Advanced", "read_ahead", "Read game data ahead", false, "Ask the storage for large game reads and for the recompiled code before they are used. Off until measured. Requires restart."),
    };
    static final Set<String> LIVE = new LinkedHashSet<>(Arrays.asList(
        "volume", "mute", "vsync_pacing", "follow_screen", "short_vsync_queue", "speed_limit", "fast_forward_speed", "slow_motion_speed", "frame_cap", "show_fps",
        "layout", "swap_screens", "inset_corner", "inset_size", "inset_opacity", "external_stretch", "late_screens", "screen_rotation",
        "filter", "integer_scale", "stretch", "screen_gap", "small_screen", "background", "background_hex",
        "top_x", "top_y", "top_size", "bottom_x", "bottom_y", "bottom_size", "picture_effect", "effect_strength", "custom_shader",
        "stereo", "stereo_swap", "show_clock", "show_battery", "resume_state", "resume_keep",
            "button_mapping", "dpad_mode", "left_stick", "dualsense_touchpad", "deadzone", "cursor_speed", "gyro_sensitivity", "gyro_invert_x", "gyro_invert_y", "gyro_invert_z",
            "stick_motion", "stick_motion_sensitivity", "stick_motion_gate", "tilt_button", "reverse_tilt_x", "reverse_tilt_y"));
    static final Set<String> JAVA_LIVE = new LinkedHashSet<>(Arrays.asList("show_clock", "show_battery", "resume_state", "resume_keep"));
    String liveChanges(GameSettings stored) {
        GameSettings same = copy();
        for (String key : LIVE) same.values.put(key, stored.values.get(key));
        same.controllerBindings.clear(); same.controllerBindings.putAll(stored.controllerBindings);
        if (!same.json().equals(stored.json()) || resolution != stored.resolution || textures != stored.textures || !usedDriver().equals(stored.usedDriver())) return null;
        return changedLive(stored);
    }
    static String saveLabel(GameSettings running, GameSettings draft) {
        return running != null && running.liveChanges(draft) != null ? "Save" : "Save & restart";
    }
    String changedLive(GameSettings stored) {
        StringBuilder out = new StringBuilder("{");
        for (Setting setting : ALL) {
            Object value = setting.normalize(stored.values.get(setting.key));
            if (!LIVE.contains(setting.key) || value.equals(setting.normalize(values.get(setting.key)))) continue;
            if (out.length() > 1) out.append(',');
            quote(out, setting.key); out.append(':');
            if (value instanceof String) quote(out, (String) value); else out.append(value);
        }
        if (!controllerBindings.equals(stored.controllerBindings)) {
            if (out.length() > 1) out.append(',');
            out.append("\"controller_bindings\":{"); boolean first = true;
            for (Map.Entry<String,String> binding : stored.controllerBindings.entrySet()) {
                if (!first) out.append(','); first = false;
                quote(out, binding.getKey()); out.append(':'); quote(out, binding.getValue());
            }
            out.append('}');
        }
        return out.append('}').toString();
    }
    static final Set<String> SIMPLE = new LinkedHashSet<>(Arrays.asList("dual_display", "layout", "swap_screens", "show_fps", "show_battery",
        "speed_limit", "interpolate", "button_mapping", "right_stick", "motion_enabled", "volume", "language"));
    static final String[] PRESETS = {"Battery", "Balanced", "Quality"};
    static int[][] presetValues() { return new int[][]{{1, 0, 30, 0, 0}, {DeviceSpecs.automaticResolution(DeviceSpecs.gpu()), 1, 60, 0, 0}, {3, 1, 60, 0, 0}}; }
    void preset(int which) {
        int[] v = presetValues()[which];
        resolution = v[0]; textures = v[1] == 1; values.put("frame_cap", v[2]); values.put("interpolate", v[3] == 1); values.put("frame_generation", v[4] == 1);
    }
    int preset(boolean pack) {
        int[][] all = presetValues();
        for (int i = 0; i < all.length; i++) {
            int[] v = all[i];
            if (resolution == v[0] && (!pack || textures == (v[1] == 1)) && values.get("frame_cap").equals(v[2])
                    && flag("interpolate") == (v[3] == 1) && flag("frame_generation") == (v[4] == 1)) return i;
        }
        return -1;
    }
    static final String[] BINDING_TARGETS = {"fast_forward","a","b","x","y","l","r","zl","zr","start","select","up","down","left","right","none","motion_gate","quick_save","quick_load","swap_screens","screenshot","pause_menu","cycle_layout",
        "circle_up","circle_down","circle_left","circle_right","c_up","c_down","c_left","c_right","turbo","blow","fast_forward_toggle",
        "enlarge_screen","hold_stylus","slow_motion","rewind","record_clip","save_moment"};
    final String id;
    String name;
    static final String SYSTEM_DRIVER = "system";
    String driver = "";
    static final int MAX_RESOLUTION = 5;
    static int resolution(int value) { return value == 0 ? 0 : Math.max(1, Math.min(MAX_RESOLUTION, value)); }
    static String resolutionName(int value) { return value == 0 ? "0.5×" : value + "×"; }
    int resolution;
    boolean textures;
    final Map<String, Object> values = new LinkedHashMap<>();
    final Map<String, String> controllerBindings = new LinkedHashMap<>();
    final Map<String, List<Integer>> touchBindings = new LinkedHashMap<>();
    static final int TOUCH_W = 320, TOUCH_H = 240;
    static boolean validCode(String code) { return code.matches("[0-9]{1,4}") && Integer.parseInt(code) <= 1024; }
    static boolean validSpot(int x, int y) { return x >= 0 && x < TOUCH_W && y >= 0 && y < TOUCH_H; }
    static final List<String> MOD_IDS = Arrays.asList("fps60", "fps120", "wide169", "widefade", "freecam", "nolod");
    final Set<String> gameMods = new LinkedHashSet<>();
    void toggleMod(String mod, boolean on) {
        if (!MOD_IDS.contains(mod)) return;
        if (on) {
            if (mod.startsWith("fps")) gameMods.removeIf(id -> id.startsWith("fps"));
            gameMods.add(mod);
        } else gameMods.remove(mod);
    }
    final Set<String> enhancements = new LinkedHashSet<>();

    static final String DEFAULTS = "0000000000000000";
    static final String MIGRATED = "defaults_migrated";
    private GameSettings base;
    private GameSettings(String id) { this.id = id; }
    private static final String CLOCK = "show_clock";
    private boolean clockStored;
    private Object clockByDefault;
    private final Set<String> shaderOverrides = new HashSet<>();
    private static boolean shaderOverride(String key) { return key.equals("prepare_from_game") || key.equals("exact_ahead"); }
    private boolean hasShaderOverride(String key) { return shaderOverrides.contains(key) || base != null && base.hasShaderOverride(key); }
    boolean prepareFromGame() {
        return hasShaderOverride("prepare_from_game") || flag("prepare_from_game") || flag("low_power")
                ? flag("prepare_from_game") : flag("warm_before_start");
    }
    private boolean prepareMaterials() {
        return hasShaderOverride("exact_ahead") || flag("exact_ahead") ? flag("exact_ahead") : flag("warm_before_start") && prepareFromGame();
    }
    Object inherited(Setting setting) {
        if (setting.key.equals(CLOCK) && (base == null || !base.clockStored)) return !flag("low_power");
        return base == null || setting.key.equals("custom_driver") ? setting.initial : base.values.get(setting.key);
    }
    void followClockDefault() {
        if (clockByDefault == null || !clockByDefault.equals(values.get(CLOCK))) return;
        clockByDefault = !flag("low_power");
        values.put(CLOCK, clockByDefault);
    }
    int inheritedResolution() { return base == null ? DeviceSpecs.automaticResolution(DeviceSpecs.gpu()) : base.resolution; }
    private boolean resolutionChosen;
    boolean automaticResolution() { return resolution == inheritedResolution() && (base == null ? !resolutionChosen : base.automaticResolution()); }
    void chooseResolution(int value) { resolution = value; resolutionChosen = true; }
    void resetResolution() { resolution = inheritedResolution(); resolutionChosen = false; }
    void useDefaults() {
        for (Setting setting : ALL) if (!setting.key.equals("custom_driver")) values.put(setting.key, inherited(setting));
        resolution = inheritedResolution(); controllerBindings.clear(); controllerBindings.putAll(inheritedBindings());
        touchBindings.clear(); touchBindings.putAll(inheritedTouch());
        for (Setting setting : ALL) if (setting.key.equals(CLOCK)) { values.put(CLOCK, inherited(setting)); clockByDefault = base != null && base.clockStored ? null : inherited(setting); }
    }
    String inheritedDriver() { return base == null ? "" : base.usedDriver(); }
    String driverChoice() {
        if (driver.isEmpty() && base != null) return "";
        return flag("custom_driver") && !driver.isEmpty() ? driver : SYSTEM_DRIVER;
    }
    void chooseDriver(String choice) {
        boolean imported = !choice.isEmpty() && !choice.equals(SYSTEM_DRIVER);
        driver = choice; values.put("custom_driver", imported);
    }
    String usedDriver() {
        String choice = driverChoice();
        return choice.isEmpty() ? inheritedDriver() : choice.equals(SYSTEM_DRIVER) ? "" : choice;
    }
    Map<String, String> inheritedBindings() { return base == null ? Collections.emptyMap() : base.controllerBindings; }
    boolean changed(Setting setting) { return base != null && !setting.normalize(values.get(setting.key)).equals(inherited(setting)); }
    boolean changedResolution() { return base != null && resolution != base.resolution; }
    boolean changedBindings() { return base != null && !controllerBindings.equals(base.controllerBindings); }
    Map<String, List<Integer>> inheritedTouch() { return base == null ? Collections.emptyMap() : base.touchBindings; }
    static GameSettings from(Map<String, ?> prefs, String id) {
        if (id == null || !id.matches("[0-9A-Fa-f]{16}")) throw new IllegalArgumentException("Invalid game ID");
        GameSettings settings = new GameSettings(id);
        if (!id.equals(DEFAULTS)) settings.base = from(prefs, DEFAULTS);
        settings.name = prefs.get(id + ".name") instanceof String ? (String) prefs.get(id + ".name") : "";
        Object selectedDriver = prefs.get(id + ".driver");
        if (selectedDriver instanceof String && ((String)selectedDriver).matches("[0-9a-fA-F-]{36}|" + SYSTEM_DRIVER)) settings.driver = (String)selectedDriver;
        Object scale = prefs.get(id + ".resolution");
        settings.resolution = scale instanceof Integer ? resolution((Integer) scale) : settings.inheritedResolution();
        settings.resolutionChosen = settings.base == null && scale instanceof Integer;
        Object texture = prefs.get(id + ".textures"); settings.textures = !(texture instanceof Boolean) || (Boolean) texture;
        for (Setting setting : ALL) {
            Object own = prefs.get(id + ".advanced." + setting.key);
            if (own instanceof Boolean && shaderOverride(setting.key)) settings.shaderOverrides.add(setting.key);
            settings.values.put(setting.key, own == null ? settings.inherited(setting) : setting.normalize(own));
        }
        boolean ownClock = prefs.get(id + ".advanced." + CLOCK) != null;
        settings.clockStored = ownClock || settings.base != null && settings.base.clockStored;
        if (!settings.clockStored) {
            settings.clockByDefault = settings.values.get(CLOCK);
            settings.followClockDefault();
        }
        Object mods = prefs.get(id + ".advanced.game_mods");
        if (!id.equals(DEFAULTS) && mods instanceof String) for (String mod : ((String) mods).split("\\+")) settings.toggleMod(mod, true);
        Object enabled = prefs.get(id + ".advanced.enhancements");
        if (enabled instanceof Set<?>) for (Object value : (Set<?>) enabled)
            if (value instanceof String && !((String) value).isEmpty() && ((String) value).length() <= 120 && settings.enhancements.size() < 32)
                settings.enhancements.add((String) value);
        Object bindings = prefs.get(id + ".advanced.controller_bindings");
        if (!(bindings instanceof Set<?>)) settings.controllerBindings.putAll(settings.inheritedBindings());
        else for (Object item : (Set<?>) bindings) {
            if (!(item instanceof String)) continue;
            String[] parts = ((String)item).split("=", 2);
            if (parts.length == 2 && ButtonChord.valid(parts[0]) && Arrays.asList(BINDING_TARGETS).contains(parts[1]))
                settings.controllerBindings.put(parts[0],parts[1]);
        }
        Object spots = prefs.get(id + ".advanced.touch_bindings");
        if (!(spots instanceof Set<?>)) settings.touchBindings.putAll(settings.inheritedTouch());
        else for (Object item : (Set<?>) spots) {
            if (!(item instanceof String) || !((String) item).matches("[0-9]{1,4}=[0-9]{1,3},[0-9]{1,3}")) continue;
            String[] parts = ((String) item).split("[=,]");
            int x = Integer.parseInt(parts[1]), y = Integer.parseInt(parts[2]);
            if (validCode(parts[0]) && validSpot(x, y)) settings.touchBindings.put(parts[0], Arrays.asList(x, y));
        }
        return settings;
    }
    static List<String> stale(Map<String, ?> prefs) {
        List<String> keys = new ArrayList<>();
        for (Map.Entry<String, ?> entry : prefs.entrySet()) {
            String key = entry.getKey(); Object value = entry.getValue();
            if (key.length() < 18 || !key.substring(0, 16).matches("[0-9A-Fa-f]{16}") || key.startsWith(DEFAULTS)) continue;
            String rest = key.substring(16);
            if (rest.equals(".advanced.controller_bindings") && value instanceof Set<?> && ((Set<?>) value).isEmpty()) keys.add(key);
            else if (rest.equals(".advanced.dual_display") && Boolean.FALSE.equals(value)) keys.add(key);
            else for (Setting setting : ALL)
                if (rest.equals(".advanced." + setting.key) && value != null && setting.normalize(value).equals(setting.key.equals("language") ? Integer.valueOf(1) : setting.initial)) keys.add(key);
        }
        return keys;
    }
    static void migrate(SharedPreferences prefs) {
        Map<String, ?> all = prefs.getAll();
        if (Boolean.TRUE.equals(all.get(MIGRATED))) return;
        SharedPreferences.Editor edit = prefs.edit();
        for (String key : stale(all)) edit.remove(key);
        edit.putBoolean(MIGRATED, true).commit();
    }
    @SuppressWarnings("deprecation")
    static SharedPreferences preferences(Context context) {
        return context.getSharedPreferences("games", Context.MODE_MULTI_PROCESS);
    }
    static GameSettings load(Context context, String id) {
        SharedPreferences prefs = preferences(context); migrate(prefs); keepOldResolution(context); return from(prefs.getAll(), id);
    }
    private static final String RESOLUTION_KEPT = "resolution_kept";
    @SuppressWarnings("deprecation")
    static void keepOldResolution(Context context) {
        SharedPreferences done = context.getSharedPreferences("upgrades", Context.MODE_MULTI_PROCESS);
        keepOldResolution(preferences(context), done, () -> DeviceSpecs.freshInstall(context));
    }
    static void keepOldResolution(SharedPreferences games, SharedPreferences done, BooleanSupplier newInstall) {
        if (done.getAll().containsKey(RESOLUTION_KEPT)) return;
        String key = DEFAULTS + ".resolution";
        if (!newInstall.getAsBoolean() && !games.getAll().containsKey(key)) games.edit().putInt(key, 1).commit();
        done.edit().putBoolean(RESOLUTION_KEPT, true).commit();
    }
    GameSettings copy() {
        GameSettings result = new GameSettings(id); result.base = base; result.clockStored = clockStored; result.clockByDefault = clockByDefault; result.driver = driver; result.name = name; result.resolution = resolution; result.resolutionChosen = resolutionChosen; result.textures = textures;
        result.shaderOverrides.addAll(shaderOverrides);
        result.controllerBindings.putAll(controllerBindings); result.touchBindings.putAll(touchBindings); result.values.putAll(values); result.enhancements.addAll(enhancements); result.gameMods.addAll(gameMods); return result;
    }
    boolean flag(String key) { Object value = values.get(key); return Boolean.TRUE.equals(value) || "on".equals(value); }
    float number(String key) { return ((Number) values.get(key)).floatValue(); }
    void save(Context context) {
        followClockDefault();
        SharedPreferences.Editor edit = preferences(context).edit();
        edit.putString(id + ".name", name.trim()).putBoolean(id + ".textures", textures);
        edit.putString(id + ".driver", driver);
        if (resolution == inheritedResolution() && !(base == null && resolutionChosen)) edit.remove(id + ".resolution"); else edit.putInt(id + ".resolution", resolution);
        for (Setting setting : ALL) {
            String key = id + ".advanced." + setting.key; Object value = setting.normalize(values.get(setting.key));
            if (value.equals(inherited(setting)) && !clockChosenByPlayer(setting, value) && !shaderOverrides.contains(setting.key)) edit.remove(key);
            else if (value instanceof Boolean) edit.putBoolean(key, (Boolean) value);
            else if (value instanceof Integer) edit.putInt(key, (Integer) value);
            else if (value instanceof Float) edit.putFloat(key, (Float) value);
            else edit.putString(key, (String) value);
        }
        Set<String> bindings = new HashSet<>();
        for (Map.Entry<String,String> binding : controllerBindings.entrySet()) bindings.add(binding.getKey() + "=" + binding.getValue());
        if (controllerBindings.equals(inheritedBindings())) edit.remove(id + ".advanced.controller_bindings");
        else edit.putStringSet(id + ".advanced.controller_bindings", bindings);
        if (touchBindings.equals(inheritedTouch())) edit.remove(id + ".advanced.touch_bindings");
        else {
            Set<String> spots = new HashSet<>();
            for (Map.Entry<String, List<Integer>> spot : touchBindings.entrySet()) spots.add(spot.getKey() + "=" + spot.getValue().get(0) + "," + spot.getValue().get(1));
            edit.putStringSet(id + ".advanced.touch_bindings", spots);
        }
        if (!id.equals(DEFAULTS)) edit.putString(id + ".advanced.game_mods", String.join("+", gameMods));
        edit.putStringSet(id + ".advanced.enhancements", new HashSet<>(enhancements));
        if (!edit.commit()) throw new IllegalStateException("Could not save game settings");
    }
    private boolean clockChosenByPlayer(Setting setting, Object value) {
        return setting.key.equals(CLOCK) && (base == null || !base.clockStored) && !value.equals(clockByDefault);
    }
    void saveThen(Context context, Runnable then) { save(context); then.run(); }
    static boolean hasTextures(File version, String id) {
        if (version == null) return false;
        File mods = new File(version, "data/mods/" + id);
        return new File(mods, "textures").isDirectory() || ModArchive.textured(mods);
    }
    boolean nativeMods(boolean weak) {
        Object mode = values.get("native_mods");
        return "on".equals(mode) || "auto".equals(mode) && !weak;
    }
    String modsToBuild(boolean weak) {
        return !flag("low_power") && flag("aot") && nativeMods(weak) ? String.join("+", gameMods) : "";
    }
    static final String MODS_BUILT = "mods.txt";
    static boolean modCodeMissing(String wanted, boolean hasCode, boolean hasModCode, String built) {
        if (wanted.isEmpty() || !hasCode) return false;
        return !hasModCode || built != null && !new HashSet<>(Arrays.asList(built.trim().split("\\+"))).equals(new HashSet<>(Arrays.asList(wanted.split("\\+"))));
    }
    boolean modCodeMissing(File version, boolean weak) {
        if (version == null) return false;
        String built = null;
        try { built = new String(java.nio.file.Files.readAllBytes(new File(version, "code/" + MODS_BUILT).toPath()), java.nio.charset.StandardCharsets.UTF_8); }
        catch (java.io.IOException ignored) { }
        return modCodeMissing(modsToBuild(weak), hasNativeCode(version), new File(version, "code/mods.so").isFile(), built);
    }
    void apply(Context context, Intent intent, File version) {
        intent.putExtra("weak_device", DeviceSpecs.slow(context));
        apply(intent, version);
    }
    boolean loadsCustomDriver() { return !usedDriver().isEmpty() && !flag("low_power"); }
    CustomDriver.Start driverStart(File files) { return CustomDriver.start(files, loadsCustomDriver() ? usedDriver() : "", id); }
    void apply(Intent intent, File version) {
        intent.removeExtra("resume"); intent.removeExtra("resume_if_kept");
        intent.putExtra("game_id", id); intent.putExtra("game_name", name.isEmpty() && version != null ? GameMetadata.name(version, id) : name);
        intent.putExtra("resolution", resolution); intent.putExtra("resolution_chosen", changedResolution()); intent.putExtra("texture_packs", textures && hasTextures(version, id));
        intent.removeExtra("driver_dir"); intent.removeExtra("driver_name"); intent.removeExtra("driver_notice");
        GameSettings started = this;
        if (loadsCustomDriver()) {
            CustomDriver.Start start = driverStart(version.getParentFile().getParentFile());
            if (start.folder != null) { intent.putExtra("driver_dir",start.folder.getPath()); intent.putExtra("driver_name",start.library); }
            else { intent.putExtra("driver_notice",start.notice); started = copy(); started.chooseDriver(SYSTEM_DRIVER); }
        }
        intent.putExtra("advanced", started.json(hasNativeCode(version), intent.getBooleanExtra("weak_device", true)));
    }
    static int[] hexRgb(String hex) {
        if (hex == null || !hex.matches("#[0-9a-fA-F]{6}")) return new int[]{0, 0, 0};
        return new int[]{Integer.parseInt(hex.substring(1, 3), 16), Integer.parseInt(hex.substring(3, 5), 16), Integer.parseInt(hex.substring(5, 7), 16)};
    }
    static String rgbHex(int r, int g, int b) {
        return String.format(Locale.ROOT, "#%02X%02X%02X", Math.max(0, Math.min(255, r)), Math.max(0, Math.min(255, g)), Math.max(0, Math.min(255, b)));
    }
    private static final List<String> LOW_POWER_READS = Arrays.asList("low_power", "orientation", "dual_display", "prepare_from_game", "dualsense_touchpad");
    static final List<String> LOW_POWER_OURS = Arrays.asList("touch_controls", "console_style", "touch_auto_hide", "show_pause_button",
            "show_fps", "show_clock", "show_battery", "speed_limit", "mute");
    static boolean visible(String key, Map<String, Object> values) { return visible(key, values, LowPowerUi.present()); }
    static boolean visible(String key, Map<String, Object> values, boolean ourInterface) {
        if (Boolean.TRUE.equals(values.get("low_power")) && !LOW_POWER_READS.contains(key) && !(ourInterface && LOW_POWER_OURS.contains(key))) return false;
        switch (key) {
            case "force_blending": return false;
            case "prepare_from_game": return Boolean.TRUE.equals(values.get("low_power"));
            case "exact_ahead": return false;
            case "top_x": case "top_y": case "top_size": case "bottom_x": case "bottom_y": case "bottom_size": return "custom".equals(values.get("layout"));
            case "background_hex": return "custom".equals(values.get("background"));
            case "custom_shader": return "custom".equals(values.get("picture_effect"));
            case "effect_strength": return !"none".equals(values.get("picture_effect"));
            case "inset_corner": case "inset_size": case "inset_opacity": return "inset".equals(values.get("layout"));
            case "ambient_occlusion": return !Boolean.FALSE.equals(values.get("hardware_renderer"));
            case "occlusion_strength": return visible("ambient_occlusion", values) && !"off".equals(values.get("ambient_occlusion"));
            case "resume_state": case "resume_keep": return false;
            case "rewind_seconds": return Boolean.TRUE.equals(values.get("rewind"));
            default: return true;
        }
    }
    static boolean stereoDepth(Map<String, Object> values, boolean given) {
        float depth = ((Number) values.get("slider_3d")).floatValue();
        boolean off = "off".equals(values.get("stereo"));
        if (!off && depth == 0f) { values.put("slider_3d", .5f); return true; }
        if (off && given && depth == .5f) { values.put("slider_3d", 0f); return false; }
        return given;
    }
    static boolean hasNativeCode(File version) { return version != null && new File(version, "code/title.so").isFile(); }
    static String driverLibrary(File folder) throws java.io.IOException, org.json.JSONException {
        File metadata = new File(folder,"meta.json");
        if (!metadata.isFile() || metadata.length() > 65536) throw new java.io.IOException("Driver meta.json is missing or too large");
        org.json.JSONObject meta = new org.json.JSONObject(new String(java.nio.file.Files.readAllBytes(metadata.toPath()),java.nio.charset.StandardCharsets.UTF_8));
        String library=meta.getString("libraryName");
        int minimum=meta.has("minApi") ? meta.getInt("minApi") : meta.has("minApiVersion") ? meta.getInt("minApiVersion") : 0;
        int schema=meta.has("schemaVersion") ? meta.getInt("schemaVersion") : 1;
        validateDriverMetadata(library,minimum,schema,android.os.Build.VERSION.SDK_INT);
        if (!new File(folder,library).isFile()) throw new java.io.IOException("Driver libraryName must name a bundled .so file");
        return library;
    }
    static void validateDriverMetadata(String library, int minimum, int schema, int deviceApi) throws java.io.IOException {
        if (library == null || !library.matches("[A-Za-z0-9_.-]+\\.so")) throw new java.io.IOException("Driver libraryName must be a .so basename using letters, digits, dot, underscore or hyphen");
        if (minimum < 0 || minimum > deviceApi) throw new java.io.IOException("Driver requires Android API " + minimum + "; this device uses API " + deviceApi);
        if (schema != 1) throw new java.io.IOException("Unsupported driver metadata schemaVersion " + schema + "; expected 1");
    }
    String json() { return json(true); }
    String json(boolean nativeCode) {
        return json(nativeCode, null);
    }
    String json(boolean nativeCode, Boolean weak) {
        StringBuilder out = new StringBuilder("{");
        for (Setting setting : ALL) {
            if (out.length() > 1) out.append(',');
            quote(out, setting.key); out.append(':'); Object value = setting.normalize(values.get(setting.key));
            if (setting.key.equals("prepare_from_game")) value = prepareFromGame();
            if (setting.key.equals("exact_ahead")) value = prepareMaterials();
            if (!nativeCode && setting.key.equals("aot")) value = false;
            if (setting.key.equals("custom_driver")) value = !usedDriver().isEmpty();
            if (weak != null && setting.key.equals("native_mods")) value = nativeCode && nativeMods(weak);
            if (weak != null && setting.key.equals("dual_display")) value = !SecondScreen.OFF.equals(value);
            if (value instanceof String) quote(out, (String) value); else out.append(value);
        }
        if (weak != null) { out.append(",\"device_language\":"); quote(out, Locale.getDefault().toLanguageTag()); }
        out.append(",\"game_mods\":"); quote(out, String.join("+", gameMods));
        out.append(",\"controller_bindings\":{"); boolean bindingFirst = true;
        for (Map.Entry<String,String> binding : controllerBindings.entrySet()) {
            if (!bindingFirst) out.append(','); bindingFirst = false;
            quote(out,binding.getKey()); out.append(':'); quote(out,binding.getValue());
        }
        out.append("},\"touch_bindings\":").append(touchJson());
        out.append(",\"enhancements\":["); boolean first = true;
        for (String enhancement : enhancements) {
            if (!first) out.append(','); first = false; quote(out, enhancement);
        }
        return out.append("]}").toString();
    }
    String touchJson() {
        StringBuilder out = new StringBuilder("{");
        for (Map.Entry<String, List<Integer>> spot : touchBindings.entrySet()) {
            if (out.length() > 1) out.append(',');
            quote(out, spot.getKey()); out.append(":[").append(spot.getValue().get(0)).append(',').append(spot.getValue().get(1)).append(']');
        }
        return out.append('}').toString();
    }
    private static void quote(StringBuilder out, String text) {
        out.append('"');
        for (int i = 0; i < text.length(); i++) {
            char c = text.charAt(i);
            if (c == '"' || c == '\\') out.append('\\').append(c);
            else if (c < 32 || Character.isSurrogate(c)) out.append(String.format(Locale.ROOT, "\\u%04x", (int) c));
            else out.append(c);
        }
        out.append('"');
    }
}
