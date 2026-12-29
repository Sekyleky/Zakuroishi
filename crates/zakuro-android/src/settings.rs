use serde::{Deserialize, Serialize};
pub use crate::touchpad_state::Mode as DualSenseTouchpad;

pub type TouchBindings = std::collections::BTreeMap<i32, [u16; 2]>;

fn spots(value: serde_json::Value) -> TouchBindings {
    value.as_object().into_iter().flatten().filter_map(|(key, spot)| {
        let code = key.parse::<i32>().ok().filter(|code| (0..=1024).contains(code))?;
        let [x, y] = spot.as_array()?.as_slice() else { return None };
        Some((code, [x.as_f64()?.clamp(0.0, 319.0) as u16, y.as_f64()?.clamp(0.0, 239.0) as u16]))
    }).take(64).collect()
}

fn chord_codes(chord: &str) -> Option<Vec<i32>> {
    if chord.is_empty() || chord.len() > 39 {
        return None;
    }
    let mut codes = Vec::new();
    for part in chord.split('+') {
        if part.is_empty() || part.len() > 4 || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let code = part.parse::<i32>().ok().filter(|code| (0..=1024).contains(code))?;
        if codes.contains(&code) || codes.len() == 8 {
            return None;
        }
        codes.push(code);
    }
    if codes.len() > 1 {
        codes.sort_unstable();
        let canonical = codes.iter().map(i32::to_string).collect::<Vec<_>>().join("+");
        if canonical != chord {
            return None;
        }
    }
    Some(codes)
}

fn valid_chord(chord: &str) -> bool {
    chord_codes(chord).is_some()
}

pub fn parse_touch_bindings(json: &str) -> Option<TouchBindings> {
    if json.len() > 8 * 1024 {
        return None;
    }
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    value.is_object().then(|| spots(value))
}

fn touch_spots<'de, D: serde::Deserializer<'de>>(from: D) -> Result<TouchBindings, D::Error> {
    serde_json::Value::deserialize(from).map(spots)
}

macro_rules! choice {
    ($name:ident, $default:ident, $($(#[$meta:meta])* $variant:ident),+ $(,)?) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum $name { $($(#[$meta])* $variant),+ }
        impl Default for $name { fn default() -> Self { Self::$default } }
    };
}
choice!(DisplayRefresh, Auto, Auto, #[serde(rename = "60")] Hz60, #[serde(rename = "120")] Hz120);
choice!(Layout, Stacked, Stacked, SideBySide, TopOnly, BottomOnly, LargeTop, Hybrid, Custom, Inset);
choice!(InsetCorner, TopRight, TopRight, TopLeft, BottomRight, BottomLeft);
choice!(Filter, Smooth, Smooth, Sharp, Pixels);
choice!(ScreenRotation, Normal, Normal, Clockwise, Counterclockwise, UpsideDown);
choice!(PictureEffect, None, None, Sharpen, VividColours, Scanlines, SmoothEdges, Upscale, Custom);
choice!(TextureUpscale, Off, Off, Smooth, Crisp, #[serde(rename = "crisp_4x")] Crisp4x);
choice!(AmbientOcclusion, Off, Off, Low, High);
choice!(Background, Black, Black, DarkGrey, Grey, White, Custom);
choice!(ButtonMapping, Nintendo, Nintendo, Xbox);
choice!(LeftStick, CirclePad, CirclePad, Dpad);
choice!(DpadMode, Dpad, Dpad, CirclePad);
choice!(RightStick, CStick, CStick, Cursor, StylusDrag);
choice!(ShaderMode, Auto, Auto, Gpu, Cpu);
choice!(ShaderExecution, Compiled, Compiled, Interpreted);
choice!(ShaderCompilation, Async, Async, Wait);
choice!(DescriptorSets, Auto, Auto, On, Off);
choice!(ShortVsyncQueue, Auto, Auto, On, Off);
choice!(TiltButton, L3, Always, L1, L2, R1, R2, L3, R3);
choice!(RoomMode, Off, Off, Join, Host);
choice!(MicrophoneSource, Off, Off, Device);

fn short_vsync_queue<'de, D: serde::Deserializer<'de>>(from: D) -> Result<ShortVsyncQueue, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum SavedQueue {
        Choice(ShortVsyncQueue),
        Legacy(bool),
    }

    Ok(match SavedQueue::deserialize(from)? {
        SavedQueue::Choice(choice) => choice,
        SavedQueue::Legacy(true) => ShortVsyncQueue::On,
        SavedQueue::Legacy(false) => ShortVsyncQueue::Off,
    })
}

impl ShortVsyncQueue {
    pub fn enabled(self, turnip: bool) -> bool {
        match self {
            Self::Auto => turnip,
            Self::On => true,
            Self::Off => false,
        }
    }
}

impl Layout {
    pub fn next(self) -> Self {
        match self {
            Self::Stacked => Self::SideBySide,
            Self::SideBySide => Self::LargeTop,
            Self::LargeTop => Self::Hybrid,
            Self::Hybrid => Self::Inset,
            Self::Inset => Self::Custom,
            Self::Custom => Self::TopOnly,
            Self::TopOnly => Self::BottomOnly,
            Self::BottomOnly => Self::Stacked,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Stacked => "Top over bottom",
            Self::SideBySide => "Side by side",
            Self::LargeTop => "Large top, small bottom",
            Self::Hybrid => "Hybrid",
            Self::Inset => "Inset",
            Self::Custom => "Custom",
            Self::TopOnly => "Top screen only",
            Self::BottomOnly => "Bottom screen only",
        }
    }
}

impl TiltButton {
    pub fn keycode(self) -> Option<i32> {
        match self {
            Self::Always => None,
            Self::L1 => Some(102),
            Self::L2 => Some(104),
            Self::R1 => Some(103),
            Self::R2 => Some(105),
            Self::L3 => Some(106),
            Self::R3 => Some(107),
        }
    }
    pub fn guest_bits(self) -> u32 {
        match self {
            Self::L1 => Binding::L.bits(),
            Self::L2 => Binding::Zl.bits(),
            Self::R1 => Binding::R.bits(),
            Self::R2 => Binding::Zr.bits(),
            _ => 0,
        }
    }
}
choice!(
    StereoMode,
    Off,
    Off,
    Anaglyph,
    SideBySide,
    HalfSideBySide,
    Interlaced
);
choice!(
    Binding, None, None, A, B, X, Y, L, R, Zl, Zr, Start, Select, Up, Down, Left, Right, MotionGate, FastForward,
    QuickSave, QuickLoad, SwapScreens, Screenshot, PauseMenu, CycleLayout, CircleUp, CircleDown, CircleLeft, CircleRight, CUp, CDown,
    CLeft, CRight, Turbo, Blow, FastForwardToggle, EnlargeScreen, HoldStylus, SlowMotion,
    Rewind, RecordClip, SaveMoment
);

impl Binding {
    pub fn bits(self) -> u32 {
        match self {
            Self::A => 1,
            Self::B => 2,
            Self::Select => 4,
            Self::Start => 8,
            Self::Right => 16,
            Self::Left => 32,
            Self::Up => 64,
            Self::Down => 128,
            Self::R => 256,
            Self::L => 512,
            Self::X => 1024,
            Self::Y => 2048,
            Self::Zl => 1 << 14,
            Self::Zr => 1 << 15,
            _ => 0,
        }
    }
    pub fn stick_push(self) -> Option<(usize, f32, f32)> {
        match self {
            Self::CircleUp => Some((0, 0.0, 1.0)),
            Self::CircleDown => Some((0, 0.0, -1.0)),
            Self::CircleLeft => Some((0, -1.0, 0.0)),
            Self::CircleRight => Some((0, 1.0, 0.0)),
            Self::CUp => Some((1, 0.0, 1.0)),
            Self::CDown => Some((1, 0.0, -1.0)),
            Self::CLeft => Some((1, -1.0, 0.0)),
            Self::CRight => Some((1, 1.0, 0.0)),
            _ => Option::None,
        }
    }
    pub fn hotkey(self) -> Option<&'static str> {
        match self {
            Self::QuickSave => Some("quick_save"),
            Self::QuickLoad => Some("quick_load"),
            Self::SwapScreens => Some("swap_screens"),
            Self::Screenshot => Some("screenshot"),
            Self::PauseMenu => Some("pause_menu"),
            Self::CycleLayout => Some("cycle_layout"),
            Self::Rewind => Some("rewind"),
            Self::RecordClip => Some("record_clip"),
            Self::SaveMoment => Some("save_moment"),
            _ => Option::None,
        }
    }
}

pub struct ChordMatch {
    name: String,
    codes: Vec<i32>,
    binding: Binding,
}
impl ChordMatch {
    pub fn dispatches(&self, code: i32) -> bool {
        self.codes.first() == Some(&code)
    }
}

pub const MAX_RESOLUTION: u32 = 5;

pub fn resolution(extra: i32) -> u32 {
    if extra == 0 { 0 } else { extra.clamp(1, MAX_RESOLUTION as i32) as u32 }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Advanced {
    #[serde(skip)]
    pub console: Option<[[f32; 3]; 2]>,
    pub layout: Layout,
    pub filter: Filter,
    pub integer_scale: bool,
    pub top_width: f32,
    pub widen_3d: bool,
    pub field_of_view: i32,
    pub ambient_occlusion: AmbientOcclusion,
    pub occlusion_strength: i32,
    pub screen_gap: i32,
    pub small_screen: i32,
    pub top_x: i32,
    pub top_y: i32,
    pub top_size: i32,
    pub bottom_x: i32,
    pub bottom_y: i32,
    pub bottom_size: i32,
    pub inset_corner: InsetCorner,
    pub inset_size: i32,
    pub inset_opacity: i32,
    pub picture_effect: PictureEffect,
    pub effect_strength: i32,
    pub custom_shader: String,
    pub background: Background,
    pub background_hex: String,
    pub stretch: bool,
    pub swap_screens: bool,
    pub screen_rotation: ScreenRotation,
    pub dual_display: bool,
    pub external_stretch: bool,
    pub custom_driver: bool,
    pub hardware_renderer: bool,
    pub gpu_readback: bool,
    pub late_screens: bool,
    pub performance_hints_tight: bool,
    pub shader_mode: ShaderMode,
    pub shader_execution: ShaderExecution,
    pub cpu_shader_jit: bool,
    pub shader_compilation: ShaderCompilation,
    pub generic_shaders: bool,
    pub depth_blits: bool,
    pub float_depth: bool,
    pub static_blend: bool,
    pub motion_enabled: bool,
    pub gyro_sensitivity: f32,
    pub gyro_invert_x: bool,
    pub gyro_invert_y: bool,
    pub gyro_invert_z: bool,
    pub stick_motion: bool,
    pub stick_motion_gate: bool,
    pub stick_motion_sensitivity: f32,
    pub tilt_button: TiltButton,
    pub reverse_tilt_x: bool,
    pub reverse_tilt_y: bool,
    pub button_mapping: ButtonMapping,
    pub controller_bindings: std::collections::BTreeMap<String, Binding>,
    #[serde(deserialize_with = "touch_spots")]
    pub touch_bindings: TouchBindings,
    pub left_stick: LeftStick,
    pub dpad_mode: DpadMode,
    pub right_stick: RightStick,
    pub dualsense_touchpad: DualSenseTouchpad,
    pub cursor_speed: f32,
    pub deadzone: f32,
    pub volume: f32,
    pub mute: bool,
    pub show_fps: bool,
    pub region: i32,
    pub language: i32,
    pub device_language: String,
    pub new_3ds: bool,
    pub skip_idle_loops: bool,
    #[serde(alias = "recompiled")]
    pub low_power: bool,
    pub aot: bool,
    pub native_mods: bool,
    pub speed_limit: i32,
    pub fast_forward_speed: i32,
    pub frame_cap: i32,
    pub slow_motion_speed: i32,
    pub resume_state: bool,
    pub run_ahead: bool,
    pub rewind: bool,
    pub rewind_seconds: i32,
    pub slider_3d: f32,
    pub stereo: StereoMode,
    pub stereo_swap: bool,
    pub interpolate: bool,
    pub display_refresh: DisplayRefresh,
    pub frame_generation: bool,
    pub frame_generation_multiplier: i32,
    pub frame_generation_flow: i32,
    pub frame_generation_rest: bool,
    pub frame_generation_prebuild: bool,
    pub vsync_pacing: bool,
    pub follow_screen: bool,
    pub safe_gpu_shaders: bool,
    pub turnip_sysmem: bool,
    pub stock_driver_descriptor_sets: DescriptorSets,
    pub pooled_uploads: bool,
    pub upload_size_budget: bool,
    pub threaded_picture_copy: bool,
    pub skip_unseen_right_eye: bool,
    pub follow_right_eye_copies: bool,
    pub fast_texture_decode: bool,
    pub async_pack_lookup: bool,
    pub warm_vertex_programs: bool,
    pub warm_pipelines: bool,
    pub warm_before_start: bool,
    pub prepare_from_game: bool,
    pub share_vertex_code: bool,
    pub exact_ahead: bool,
    pub shade_ahead: bool,
    pub kept_arrays: bool,
    pub tile_passes: bool,
    pub anisotropy: i32,
    pub texture_upscale: TextureUpscale,
    pub redraw_text: bool,
    pub dump_textures: bool,
    pub audio_queue_managed: bool,
    pub low_latency_audio: bool,
    pub latch_short_presses: bool,
    #[serde(deserialize_with = "short_vsync_queue")]
    pub short_vsync_queue: ShortVsyncQueue,
    pub timed_presents: bool,
    pub request_wait_idle: bool,
    pub microphone: MicrophoneSource,
    pub room_mode: RoomMode,
    pub room_address: String,
    pub room_nickname: String,
    pub room_name: String,
    pub room_password: String,
    pub helper_threads_give_way: bool,
    pub enhancements: Vec<String>,
    pub game_mods: String,
    pub refill_vsync_queue: bool,
    pub rest_added_pictures: bool,
    pub keep_audio_stream: bool,
    pub background_state_save: bool,
    pub read_ahead: bool,
    pub gpu_timing: bool,
    pub pre_rotate: bool,
    pub fit_resolution: bool,
    pub half_step_resolution: bool,
    pub lean_passes: bool,
    pub force_blending: bool,
    pub image_block_prefetch: bool,
    pub compiler_background: bool,
    pub lean_helpers: bool,
}
impl Default for Advanced {
    fn default() -> Self {
        Self {
            console: None,
            layout: Layout::Stacked,
            filter: Filter::Smooth,
            integer_scale: false,
            top_width: 400.0,
            widen_3d: true,
            field_of_view: 100,
            ambient_occlusion: AmbientOcclusion::Off,
            occlusion_strength: 50,
            screen_gap: 0,
            small_screen: 50,
            top_x: 27,
            top_y: 0,
            top_size: 46,
            bottom_x: 32,
            bottom_y: 50,
            bottom_size: 36,
            inset_corner: InsetCorner::TopRight,
            inset_size: 28,
            inset_opacity: 100,
            picture_effect: PictureEffect::None,
            effect_strength: 50,
            custom_shader: String::new(),
            background: Background::Black,
            background_hex: String::new(),
            stretch: false,
            swap_screens: false,
            screen_rotation: ScreenRotation::Normal,
            dual_display: false,
            external_stretch: false,
            custom_driver: false,
            hardware_renderer: true,
            gpu_readback: false,
            late_screens: false,
            performance_hints_tight: false,
            shader_mode: ShaderMode::Auto,
            shader_execution: ShaderExecution::Compiled,
            cpu_shader_jit: true,
            shader_compilation: ShaderCompilation::Async,
            generic_shaders: false,
            depth_blits: true,
            float_depth: false,
            static_blend: false,
            motion_enabled: true,
            gyro_sensitivity: 1.0,
            gyro_invert_x: false,
            gyro_invert_y: false,
            gyro_invert_z: false,
            stick_motion: false,
            stick_motion_gate: true,
            stick_motion_sensitivity: 1.0,
            tilt_button: TiltButton::L3,
            reverse_tilt_x: false,
            reverse_tilt_y: false,
            button_mapping: ButtonMapping::Nintendo,
            controller_bindings: std::collections::BTreeMap::new(),
            touch_bindings: TouchBindings::new(),
            left_stick: LeftStick::CirclePad,
            dpad_mode: DpadMode::Dpad,
            right_stick: RightStick::CStick,
            dualsense_touchpad: DualSenseTouchpad::Off,
            cursor_speed: 1.0,
            deadzone: 0.15,
            volume: 1.0,
            mute: false,
            show_fps: false,
            region: -1,
            language: -1,
            device_language: String::new(),
            new_3ds: false,
            skip_idle_loops: true,
            low_power: false,
            aot: true,
            native_mods: false,
            speed_limit: 100,
            fast_forward_speed: 150,
            frame_cap: 60,
            slow_motion_speed: 50,
            resume_state: false,
            run_ahead: false,
            rewind: false,
            rewind_seconds: 30,
            slider_3d: 0.0,
            stereo: StereoMode::Off,
            stereo_swap: false,
            interpolate: false,
            display_refresh: DisplayRefresh::Auto,
            frame_generation: false,
            frame_generation_multiplier: 4,
            frame_generation_flow: 100,
            frame_generation_rest: true,
            frame_generation_prebuild: true,
            vsync_pacing: true,
            follow_screen: false,
            safe_gpu_shaders: true,
            turnip_sysmem: false,
            stock_driver_descriptor_sets: DescriptorSets::Auto,
            pooled_uploads: true,
            upload_size_budget: true,
            threaded_picture_copy: true,
            skip_unseen_right_eye: false,
            follow_right_eye_copies: false,
            fast_texture_decode: true,
            async_pack_lookup: true,
            warm_vertex_programs: true,
            warm_pipelines: true,
            warm_before_start: true,
            prepare_from_game: false,
            share_vertex_code: false,
            exact_ahead: false,
            shade_ahead: true,
            kept_arrays: true,
            tile_passes: true,
            anisotropy: 1,
            texture_upscale: TextureUpscale::Off,
            redraw_text: false,
            dump_textures: false,
            audio_queue_managed: true,
            low_latency_audio: false,
            latch_short_presses: true,
            short_vsync_queue: ShortVsyncQueue::Auto,
            timed_presents: false,
            request_wait_idle: false,
            microphone: MicrophoneSource::Off,
            room_mode: RoomMode::Off,
            room_address: String::new(),
            room_nickname: String::new(),
            room_name: String::new(),
            room_password: String::new(),
            helper_threads_give_way: true,
            enhancements: Vec::new(),
            game_mods: String::new(),
            refill_vsync_queue: false,
            rest_added_pictures: true,
            keep_audio_stream: true,
            background_state_save: false,
            read_ahead: false,
            gpu_timing: false,
            pre_rotate: false,
            fit_resolution: false,
            half_step_resolution: false,
            lean_passes: false,
            force_blending: false,
            image_block_prefetch: false,
            compiler_background: false,
            lean_helpers: false,
        }
    }
}
impl Advanced {
    #[cfg(any(target_os = "android", test))]
    pub fn renderer_options(&self) -> zakuro_gpu::backend::RendererOptions {
        zakuro_gpu::backend::RendererOptions {
            gpu_shaders: match self.shader_mode {
                ShaderMode::Auto => None,
                ShaderMode::Gpu => Some(true),
                ShaderMode::Cpu => Some(false),
            },
            translate_shaders: self.shader_execution == ShaderExecution::Compiled,
            cpu_shader_jit: self.cpu_shader_jit,
            wait_for_shaders: self.shader_compilation == ShaderCompilation::Wait,
            generic_shaders: self.generic_shaders,
            depth_blits: self.depth_blits,
            float_depth: self.float_depth,
            static_blend: self.static_blend,
            pooled_uploads: self.pooled_uploads,
            upload_size_budget: self.upload_size_budget,
            threaded_picture_copy: self.threaded_picture_copy,
            fast_texture_decode: self.fast_texture_decode,
            async_pack_lookup: self.async_pack_lookup,
            warm_vertex_programs: self.warm_vertex_programs,
            warm_pipelines: self.warm_pipelines,
            shade_ahead: self.shade_ahead,
            kept_arrays: self.kept_arrays,
            tile_passes: self.tile_passes,
            anisotropy: self.anisotropy as u8,
            redraw_text: self.redraw_text,
            texture_upscale: match self.texture_upscale {
                TextureUpscale::Off => zakuro_gpu::TextureUpscale::Off,
                TextureUpscale::Smooth => zakuro_gpu::TextureUpscale::Smooth,
                TextureUpscale::Crisp => zakuro_gpu::TextureUpscale::Crisp,
                TextureUpscale::Crisp4x => zakuro_gpu::TextureUpscale::Crisp4x,
            },
            frame_generation: self.frame_generation,
            share_vertex_code: self.share_vertex_code,
            exact_ahead: self.exact_ahead,
            descriptor_sets: match self.stock_driver_descriptor_sets {
                DescriptorSets::Auto => None,
                DescriptorSets::On => Some(true),
                DescriptorSets::Off => Some(false),
            },
        }
    }
    pub fn shader_scan(&self, data: &std::path::Path) -> Option<std::path::PathBuf> {
        let folder = data.join("vertex");
        (self.prepare_from_game && is_finished_scan(&folder.join("scan.txt"))).then_some(folder)
    }
    pub fn occlusion_samples(&self) -> u32 {
        match self.ambient_occlusion {
            AmbientOcclusion::Off => 0,
            AmbientOcclusion::Low => 6,
            AmbientOcclusion::High => 12,
        }
    }
    pub fn wanted_refresh(&self) -> Option<f32> {
        match self.display_refresh {
            DisplayRefresh::Auto => None,
            DisplayRefresh::Hz60 => Some(60.0),
            DisplayRefresh::Hz120 => Some(120.0),
        }
    }
    pub fn follows_screen(&self) -> bool {
        self.follow_screen && self.vsync_pacing && self.frame_cap == 60
    }

    #[cfg(target_os = "android")]
    pub fn times_pictures(&self, display_paced: bool) -> bool {
        self.timed_presents && display_paced && self.vsync_pacing && !self.follow_screen
            && !self.interpolate && !self.frame_generation
    }
    pub fn interpolate_on_main(&self, split: bool) -> bool {
        self.interpolate
            && !self.frame_generation
            && self.hardware_renderer
            && !self.gpu_readback
            && !(self.dual_display && split && self.swap_screens)
    }
    pub fn parse(json: &str) -> Result<Self, String> {
        if json.len() > 32 * 1024 {
            return Err("Advanced settings exceed 32 KiB".into());
        }
        let mut settings: Self =
            serde_json::from_str(json).map_err(|e| format!("Invalid advanced settings: {e}"))?;
        settings.validate();
        Ok(settings)
    }
    #[cfg(any(target_os = "android", test))]
    pub fn perf_switches(&self) -> zakuro_gpu::perf::Switches {
        zakuro_gpu::perf::Switches {
            pre_rotate: self.pre_rotate,
            fit_resolution: self.fit_resolution,
            half_step_resolution: self.half_step_resolution,
            lean_passes: self.lean_passes,
            lean_helpers: self.lean_helpers,
            force_blending: self.force_blending,
            image_block_prefetch: self.image_block_prefetch,
            compiler_background: self.compiler_background,
        }
    }
    pub fn background_rgb(&self) -> [u8; 3] {
        match self.background {
            Background::Black => [0, 0, 0],
            Background::DarkGrey => [0x30; 3],
            Background::Grey => [0x80; 3],
            Background::White => [0xff; 3],
            Background::Custom => {
                let hex = self.background_hex.as_bytes();
                if hex.len() != 7 || hex[0] != b'#' || !hex[1..].iter().all(u8::is_ascii_hexdigit) {
                    return [0, 0, 0];
                }
                let channel = |i: usize| u8::from_str_radix(&self.background_hex[i..i + 2], 16).unwrap_or(0);
                [channel(1), channel(3), channel(5)]
            }
        }
    }
    pub fn validate(&mut self) {
        fn bounded(value: f32, min: f32, max: f32, fallback: f32) -> f32 {
            if value.is_finite() {
                value.clamp(min, max)
            } else {
                fallback
            }
        }
        self.top_width = bounded(self.top_width, 320.0, 800.0, 400.0);
        self.field_of_view = self.field_of_view.clamp(80, 130);
        self.occlusion_strength = self.occlusion_strength.clamp(10, 100);
        self.screen_gap = self.screen_gap.clamp(0, 40);
        self.small_screen = self.small_screen.clamp(25, 100);
        for place in [&mut self.top_x, &mut self.top_y, &mut self.bottom_x, &mut self.bottom_y] {
            *place = (*place).clamp(0, 100);
        }
        self.top_size = self.top_size.clamp(10, 100);
        self.bottom_size = self.bottom_size.clamp(10, 100);
        self.effect_strength = self.effect_strength.clamp(0, 100);
        self.inset_size = self.inset_size.clamp(15, 50);
        self.inset_opacity = self.inset_opacity.clamp(30, 100);
        self.anisotropy = 1 << self.anisotropy.clamp(1, 16).ilog2();
        let name = &self.custom_shader;
        if name.len() > 64 || name.starts_with('.') || !name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '.' | '-' | '_')) {
            self.custom_shader.clear();
        }
        self.gyro_sensitivity = bounded(self.gyro_sensitivity, 0.0, 5.0, 1.0);
        self.stick_motion_sensitivity = bounded(self.stick_motion_sensitivity, 0.0, 5.0, 1.0);
        self.cursor_speed = bounded(self.cursor_speed, 0.1, 5.0, 1.0);
        self.deadzone = bounded(self.deadzone, 0.0, 0.9, 0.15);
        self.volume = bounded(self.volume, 0.0, 1.0, 1.0);
        self.slider_3d = bounded(self.slider_3d, 0.0, 1.0, 0.0);
        self.region = self.region.clamp(-1, 6);
        self.language = self.language.clamp(-1, 11);
        self.speed_limit = self.speed_limit.clamp(0, 400);
        self.fast_forward_speed = self.fast_forward_speed.clamp(0, 400);
        self.frame_cap = self.frame_cap.clamp(0, 240);
        self.slow_motion_speed = self.slow_motion_speed.clamp(25, 90);
        self.rewind_seconds = self.rewind_seconds.clamp(10, 60);
        self.enhancements.truncate(64);
        self.enhancements
            .retain(|s| !s.is_empty() && s.len() <= 128);
        self.controller_bindings
            .retain(|chord, _| !chord.contains('+') && valid_chord(chord));
    }
    pub fn binding(&self, code: i32) -> Option<Binding> {
        if self.touch_bindings.contains_key(&code) {
            return Option::None;
        }
        if let Some(binding) = self.controller_bindings.get(&code.to_string()) {
            return Some(*binding);
        }
        if let Some((_, binding)) = self.controller_bindings.iter().find(|(chord, _)| !chord.contains('+') && chord.parse::<i32>() == Ok(code)) {
            return Some(*binding);
        }
        use Binding::*;
        let binding = match code {
            96 => A,
            97 => B,
            99 => X,
            100 => Y,
            102 => L,
            103 => R,
            104 => Zl,
            105 => Zr,
            106 => MotionGate,
            108 => Start,
            109 => Select,
            19 => Up,
            20 => Down,
            21 => Left,
            22 => Right,
            _ => return Option::None,
        };
        Some(if self.button_mapping == ButtonMapping::Xbox {
            match binding {
                A => B,
                B => A,
                X => Y,
                Y => X,
                other => other,
            }
        } else {
            binding
        })
    }
    pub fn resolve_chords(&self, down: &std::collections::BTreeSet<i32>, active: &mut std::collections::BTreeSet<String>) -> Vec<ChordMatch> {
        if !self.controller_bindings.keys().any(|chord| chord.contains('+')) {
            active.clear();
            return Vec::new();
        }
        active.retain(|chord| chord_codes(chord).is_some_and(|codes| codes.iter().any(|code| down.contains(code))));
        let mut complete: Vec<(String, Vec<i32>, Binding)> = self.controller_bindings.iter().filter_map(|(chord, binding)| {
            let codes = chord_codes(chord)?;
            (codes.len() > 1 && codes.iter().all(|code| down.contains(code))).then(|| (chord.clone(), codes, *binding))
        }).collect();
        complete.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(&b.0)));
        for (chord, codes, _) in complete {
            let overlaps: Vec<String> = active.iter().filter(|current| chord_codes(current).is_some_and(|old| old.iter().any(|code| codes.contains(code)))).cloned().collect();
            let upgrade = !overlaps.is_empty() && overlaps.iter().all(|current| chord_codes(current).is_some_and(|old|
                old.len() < codes.len() && old.iter().all(|code| codes.contains(code))));
            if overlaps.is_empty() || upgrade {
                for old in overlaps { active.remove(&old); }
                active.insert(chord);
            }
        }
        active.iter().filter_map(|chord| {
            let codes = chord_codes(chord)?;
            let binding = *self.controller_bindings.get(chord)?;
            codes.iter().all(|code| down.contains(code)).then(|| ChordMatch { name: chord.clone(), codes, binding })
        }).collect()
    }
    pub fn binding_resolved(&self, code: i32, resolved: &[ChordMatch]) -> Option<Binding> {
        if self.touch_bindings.contains_key(&code) {
            return None;
        }
        for chord in resolved {
            if chord.codes.contains(&code) {
                return chord.dispatches(code).then_some(chord.binding);
            }
        }
        if self.uses_chord(code) { None } else { self.binding(code) }
    }
    pub fn binding_token(&self, code: i32, resolved: &[ChordMatch]) -> Option<String> {
        for chord in resolved {
            if chord.dispatches(code) { return Some(chord.name.clone()); }
        }
        if self.uses_chord(code) || self.touch_bindings.contains_key(&code) { None } else { Some(code.to_string()) }
    }
    pub fn uses_chord(&self, code: i32) -> bool {
        self.controller_bindings.keys().any(|chord| chord.contains('+') && chord_codes(chord).is_some_and(|codes| codes.contains(&code)))
    }
    pub fn possible_hotkey(&self, code: i32) -> bool {
        self.binding(code).is_some_and(|b| b.hotkey().is_some()) || self.controller_bindings.iter().any(|(chord, binding)|
            binding.hotkey().is_some() && chord.contains('+') && chord_codes(chord).is_some_and(|codes| codes.contains(&code)))
    }
    pub fn custom_motion_gate(&self, code: i32, down: &std::collections::BTreeSet<i32>) -> bool {
        self.controller_bindings.iter().any(|(chord, binding)| *binding == Binding::MotionGate && chord_codes(chord).is_some_and(|codes|
            codes.contains(&code) && (codes.len() == 1 || codes.iter().all(|key| down.contains(key)))))
    }
    pub fn emulation_interval(&self, base: std::time::Duration) -> std::time::Duration {
        if self.speed_limit == 0 {
            std::time::Duration::ZERO
        } else {
            base.mul_f64(100.0 / f64::from(self.speed_limit.clamp(1, 400)))
        }
    }
    pub fn presentation_interval(&self) -> std::time::Duration {
        if self.frame_cap == 0 {
            std::time::Duration::ZERO
        } else {
            std::time::Duration::from_secs_f64(1.0 / f64::from(self.frame_cap))
        }
    }
    pub fn axis(&self, value: f32) -> f32 {
        if !value.is_finite() || value.abs() <= self.deadzone {
            0.0
        } else {
            value.signum() * ((value.abs() - self.deadzone) / (1.0 - self.deadzone)).min(1.0)
        }
    }
    pub fn gyro(&self, velocity: [f32; 3]) -> [f32; 3] {
        let invert = [self.gyro_invert_x, self.gyro_invert_y, self.gyro_invert_z];
        std::array::from_fn(|i| {
            velocity[i] * self.gyro_sensitivity * if invert[i] { -1.0 } else { 1.0 }
        })
    }
}

macro_rules! live_settings {
    ($($key:ident),* $(,)?) => {
        impl Advanced {
            pub fn apply_live(&mut self, json: &str) -> bool {
                let Ok(named) = serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(json) else { return false };
                let Ok(new) = Self::parse(json) else { return false };
                $(if named.contains_key(stringify!($key)) {
                    self.$key = new.$key.clone();
                })*
                true
            }
        }
    };
}
fn is_finished_scan(summary: &std::path::Path) -> bool {
    let Ok(text) = std::fs::read_to_string(summary) else { return false };
    let mut lines = text.lines();
    lines.next() == Some("zakuro-scan 1") && (0..3).all(|_| lines.next().is_some_and(|line| line.parse::<u64>().is_ok()))
}
#[cfg(any(test, target_os = "android"))]
pub fn moves_touch(json: &str) -> bool {
    const STILL: [&str; 6] = ["volume", "mute", "speed_limit", "show_fps", "show_clock", "show_battery"];
    serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(json).map_or(true, |named| named.keys().any(|key| !STILL.contains(&key.as_str())))
}
live_settings!(
    volume, mute, vsync_pacing, follow_screen, short_vsync_queue, speed_limit, fast_forward_speed, slow_motion_speed, frame_cap, show_fps,
    layout, swap_screens, inset_corner, inset_size, inset_opacity, external_stretch, late_screens, screen_rotation,
    filter, integer_scale, stretch, screen_gap, small_screen, background, background_hex,
    top_x, top_y, top_size, bottom_x, bottom_y, bottom_size, picture_effect, effect_strength, custom_shader,
    stereo, stereo_swap,
    controller_bindings, button_mapping, dpad_mode, left_stick, dualsense_touchpad, deadzone, cursor_speed, gyro_sensitivity,
    gyro_invert_x, gyro_invert_y, gyro_invert_z, stick_motion, stick_motion_sensitivity, stick_motion_gate,
    tilt_button, reverse_tilt_x, reverse_tilt_y,
);

#[cfg(test)]
mod tests {
    #[test]
    fn dualsense_touchpad_defaults_off_and_updates_during_play() {
        use super::{Advanced, DualSenseTouchpad};
        let mut settings = Advanced::parse("{}").unwrap();
        assert_eq!(settings.dualsense_touchpad, DualSenseTouchpad::Off);
        settings.apply_live(r#"{"dualsense_touchpad":"point_and_press"}"#);
        assert_eq!(settings.dualsense_touchpad, DualSenseTouchpad::PointAndPress);
        settings.apply_live(r#"{"dualsense_touchpad":"direct"}"#);
        assert_eq!(settings.dualsense_touchpad, DualSenseTouchpad::Direct);
        settings.apply_live(r#"{"dualsense_touchpad":"off"}"#);
        assert_eq!(settings.dualsense_touchpad, DualSenseTouchpad::Off);
    }

    #[test]
    fn vsync_queue_auto_uses_the_driver_and_legacy_values_are_explicit() {
        use super::{Advanced, ShortVsyncQueue};
        for (value, queue, enabled) in [
            ("\"auto\"", ShortVsyncQueue::Auto, [false, true]),
            ("\"on\"", ShortVsyncQueue::On, [true, true]),
            ("\"off\"", ShortVsyncQueue::Off, [false, false]),
            ("true", ShortVsyncQueue::On, [true, true]),
            ("false", ShortVsyncQueue::Off, [false, false]),
        ] {
            let json = format!(r#"{{"short_vsync_queue":{value}}}"#);
            let mut settings = Advanced::parse("{}").unwrap();
            assert!(settings.apply_live(&json));
            assert_eq!(settings.short_vsync_queue, queue);
            assert_eq!([false, true].map(|turnip| queue.enabled(turnip)), enabled);
        }
        assert!(Advanced::parse(r#"{"timed_presents":true}"#).unwrap().timed_presents);
    }

    #[test]
    fn only_switches_away_from_the_picture_keep_a_finger_down() {
        use super::moves_touch;
        assert!(!moves_touch(r#"{"mute":true}"#) && !moves_touch(r#"{"show_fps":true,"show_clock":false}"#));
        assert!(moves_touch(r#"{"layout":"inset"}"#) && moves_touch(r#"{"mute":true,"swap_screens":true}"#) && moves_touch("no json"));
    }
    #[test]
    fn language_follows_the_device_unless_chosen() {
        assert_eq!(Advanced::parse("{}").unwrap().language, -1);
        assert_eq!(Advanced::parse(r#"{"language":-9}"#).unwrap().language, -1);
        assert_eq!(Advanced::parse(r#"{"language":99}"#).unwrap().language, 11);
        let sent = Advanced::parse(r#"{"language":1,"device_language":"fr-FR"}"#).unwrap();
        assert_eq!((sent.language, sent.device_language.as_str()), (1, "fr-FR"));
    }
    #[test]
    fn live_settings_copy_only_the_listed_keys_named() {
        let mut running = Advanced::parse(r#"{"volume":0.5,"mute":true,"top_width":500,"run_ahead":false}"#).unwrap();
        assert!(running.apply_live(r#"{"volume":0.25,"frame_cap":999,"top_width":400,"run_ahead":true}"#));
        assert_eq!((running.volume, running.mute, running.frame_cap), (0.25, true, 240));
        assert_eq!((running.top_width, running.run_ahead), (500.0, false));
        assert!(!running.apply_live("[]"));
    }
    use super::*;
    #[test]
    fn preparing_shaders_from_the_game_is_off_by_default() {
        let settings = Advanced::parse("{}").unwrap();
        assert!(!settings.prepare_from_game && !settings.share_vertex_code && !settings.exact_ahead);
        let options = settings.renderer_options();
        assert!(!options.share_vertex_code && !options.exact_ahead);
        let shared = Advanced::parse(r#"{"share_vertex_code":true}"#).unwrap().renderer_options();
        assert!(shared.share_vertex_code && !shared.exact_ahead);
        let exact = Advanced::parse(r#"{"exact_ahead":true}"#).unwrap().renderer_options();
        assert!(exact.exact_ahead && !exact.share_vertex_code);
    }
    #[test]
    fn the_default_set_hands_the_scan_to_the_renderer_and_builds_its_pipelines() {
        let data = std::env::temp_dir().join(format!("zakuro-scan-default-{}", std::process::id()));
        std::fs::create_dir_all(data.join("vertex")).unwrap();
        std::fs::write(data.join("vertex").join("scan.txt"), "zakuro-scan 1\n1000\n9\n0\n").unwrap();
        let sent_by_default = Advanced::parse(r#"{"prepare_from_game":true,"exact_ahead":true}"#).unwrap();
        let options = sent_by_default.renderer_options();
        assert!(sent_by_default.warm_before_start && sent_by_default.cpu_shader_jit);
        assert!(options.warm_vertex_programs && options.warm_pipelines && options.exact_ahead && !options.share_vertex_code);
        assert_eq!(sent_by_default.shader_scan(&data), Some(data.join("vertex")));
        std::fs::remove_dir_all(&data).unwrap();
    }
    #[test]
    fn only_a_finished_scan_is_used_and_only_when_asked() {
        let data = std::env::temp_dir().join(format!("zakuro-scan-setting-{}", std::process::id()));
        let folder = data.join("vertex");
        std::fs::create_dir_all(&folder).unwrap();
        let on = Advanced::parse(r#"{"prepare_from_game":true}"#).unwrap();
        assert_eq!(on.shader_scan(&data), None);
        for unusable in ["", "zakuro-scan 1", "zakuro-scan 1\n1000\n9", "zakuro-scan 2\n1000\n9\n0\n", "zakuro-scan 1\n1000\nnine\n0\n"] {
            std::fs::write(folder.join("scan.txt"), unusable).unwrap();
            assert_eq!(on.shader_scan(&data), None, "{unusable:?}");
        }
        std::fs::write(folder.join("scan.txt"), "zakuro-scan 1\n1000\n9\n0\n").unwrap();
        assert_eq!(on.shader_scan(&data), Some(folder));
        assert_eq!(Advanced::default().shader_scan(&data), None);
        std::fs::remove_dir_all(&data).unwrap();
    }
    #[test]
    fn following_the_screen_is_off_by_default_and_changes_in_play() {
        let mut running = Advanced::parse("{}").unwrap();
        assert!(!running.follow_screen && !running.follows_screen());
        assert!(running.apply_live(r#"{"follow_screen":true}"#));
        assert!(running.follow_screen && running.follows_screen());
        assert!(running.apply_live(r#"{"volume":0.5}"#) && running.follow_screen);
        assert!(running.apply_live(r#"{"follow_screen":false}"#) && !running.follows_screen());
        for off in [r#"{"follow_screen":true,"vsync_pacing":false}"#, r#"{"follow_screen":true,"frame_cap":30}"#, r#"{"follow_screen":true,"frame_cap":120}"#] {
            let settings = Advanced::parse(off).unwrap();
            assert!(settings.follow_screen && !settings.follows_screen(), "{off}");
        }
    }
    #[test]
    fn cycle_layout_visits_all_eight_and_wraps() {
        let mut seen = vec![Layout::Stacked];
        for _ in 0..8 {
            seen.push(seen.last().unwrap().next());
        }
        use Layout::*;
        assert_eq!(seen, [Stacked, SideBySide, LargeTop, Hybrid, Inset, Custom, TopOnly, BottomOnly, Stacked]);
        assert_eq!(Advanced::parse(r#"{"layout":"hybrid"}"#).unwrap().layout, Hybrid);
        assert_eq!(Hybrid.label(), "Hybrid");
        assert_eq!(Advanced::parse(r#"{"layout":"custom"}"#).unwrap().layout, Custom);
        assert_eq!(Custom.label(), "Custom");
    }
    #[test]
    fn inset_defaults_parses_and_clamps() {
        let of = |json: &str| {
            let s = Advanced::parse(json).unwrap();
            (s.layout, s.inset_corner, s.inset_size, s.inset_opacity)
        };
        assert_eq!(of("{}"), (Layout::Stacked, InsetCorner::TopRight, 28, 100));
        assert_eq!(of(r#"{"layout":"inset","inset_corner":"bottom_left","inset_size":1,"inset_opacity":0}"#), (Layout::Inset, InsetCorner::BottomLeft, 15, 30));
        assert_eq!(of(r#"{"inset_size":99,"inset_opacity":200}"#), (Layout::Stacked, InsetCorner::TopRight, 50, 100));
    }
    #[test]
    fn touch_bindings_default_empty_clamp_and_skip_bad_entries() {
        assert!(Advanced::parse("{}").unwrap().touch_bindings.is_empty());
        let json = r#"{"96":[10,20],"97":[-5,999],"x":[1,1],"-1":[1,1],"2000":[1,1],"98":[1],"99":"a","100":[1,"b"],"101":[1,2,3]}"#;
        let expected = TouchBindings::from([(96, [10, 20]), (97, [0, 239])]);
        assert_eq!(Advanced::parse(&format!(r#"{{"touch_bindings":{json}}}"#)).unwrap().touch_bindings, expected);
        assert_eq!(parse_touch_bindings(json), Some(expected));
        for bad in ["", "[1]", "3", "{", &format!("{{{}}}", " ".repeat(9000)), &"[".repeat(5000)] {
            assert_eq!(parse_touch_bindings(bad), None);
        }
        assert_eq!(Advanced::parse(r#"{"touch_bindings":[1]}"#).unwrap().touch_bindings, TouchBindings::new());
        let many = (0..200).map(|code| format!("\"{code}\":[1,1]")).collect::<Vec<_>>().join(",");
        assert_eq!(parse_touch_bindings(&format!("{{{many}}}")).unwrap().len(), 64);
        assert_eq!(Advanced::parse(r#"{"touch_bindings":{"96":[1,1]}}"#).unwrap().binding(96), None);
    }
    #[test]
    fn stored_combinations_are_gone_and_nothing_is_resolved_for_them() {
        let settings = Advanced::parse(r#"{"controller_bindings":{"96+97":"quick_save","98":"turbo"}}"#).unwrap();
        let mut active = std::collections::BTreeSet::from(["96+97".to_string()]);
        assert!(settings.resolve_chords(&[96, 97].into(), &mut active).is_empty());
        assert!(active.is_empty());
    }
    #[test]
    fn slow_motion_speed_defaults_and_clamps() {
        let of = |json: &str| Advanced::parse(json).unwrap().slow_motion_speed;
        assert!(!Advanced::parse("{}").unwrap().resume_state && Advanced::parse(r#"{"resume_state":true}"#).unwrap().resume_state);
        assert_eq!((of("{}"), of(r#"{"slow_motion_speed":1}"#), of(r#"{"slow_motion_speed":100}"#)), (50, 25, 90));
    }
    #[test]
    fn custom_layout_places_default_and_clamp() {
        let places = |s: &Advanced| [s.top_x, s.top_y, s.top_size, s.bottom_x, s.bottom_y, s.bottom_size];
        assert_eq!(places(&Advanced::parse("{}").unwrap()), [27, 0, 46, 32, 50, 36]);
        let settings = Advanced::parse(r#"{"top_x":5,"top_y":10,"top_size":60,"bottom_x":70,"bottom_y":60,"bottom_size":30}"#).unwrap();
        assert_eq!(places(&settings), [5, 10, 60, 70, 60, 30]);
        let settings = Advanced::parse(r#"{"top_x":-5,"top_y":101,"top_size":5,"bottom_x":400,"bottom_y":-1,"bottom_size":101}"#).unwrap();
        assert_eq!(places(&settings), [0, 100, 10, 100, 0, 100]);
    }
    #[test]
    fn resolution_extra_clamps_to_half_through_5() {
        assert_eq!([-1, 0, 1, 3, 4, 5, 6, i32::MAX].map(resolution), [1, 0, 1, 3, 4, 5, 5, 5]);
    }
    #[test]
    fn upstream_renderer_controls_use_supported_options_and_reset_to_defaults() {
        let defaults = Advanced::default().renderer_options();
        assert_eq!(defaults.gpu_shaders, None);
        assert!(defaults.translate_shaders && defaults.cpu_shader_jit && defaults.depth_blits);
        assert!(
            !defaults.wait_for_shaders
                && !defaults.generic_shaders
                && !defaults.float_depth
                && !defaults.static_blend
        );
        let settings = Advanced::parse(r#"{"shader_mode":"cpu","shader_execution":"interpreted","cpu_shader_jit":false,"shader_compilation":"wait","generic_shaders":true,"depth_blits":false,"float_depth":true,"static_blend":true}"#).unwrap();
        let options = settings.renderer_options();
        assert_eq!(options.gpu_shaders, Some(false));
        assert!(!options.translate_shaders && !options.cpu_shader_jit && !options.depth_blits);
        assert!(
            options.wait_for_shaders
                && options.generic_shaders
                && options.float_depth
                && options.static_blend
        );
        assert_eq!(
            Advanced::parse(r#"{"shader_mode":"gpu"}"#)
                .unwrap()
                .renderer_options()
                .gpu_shaders,
            Some(true)
        );
        assert!(Advanced::parse(r#"{"shader_compilation":"fake"}"#).is_err());
        assert_eq!(Advanced::parse("{}").unwrap().renderer_options(), defaults);
    }
    #[test]
    fn old_preferences_keep_runtime_defaults() {
        assert_eq!(Advanced::parse("{}").unwrap(), Advanced::default());
        assert_eq!(
            Advanced::parse(r#"{"show_clock":true,"touch_controls":false}"#).unwrap(),
            Advanced::default()
        );
    }
    #[test]
    fn testing_toggles_default_to_the_measured_choices() {
        let mut running = Advanced::parse(r#"{"controller_bindings":{"96":"b"}}"#).unwrap();
        assert!(running.apply_live(r#"{"controller_bindings":{"97":"x"},"deadzone":0.3}"#));
        assert_eq!((running.binding(96), running.binding(97), running.deadzone), (Some(Binding::A), Some(Binding::X), 0.3));
        assert!(running.apply_live(r#"{"controller_bindings":{}}"#) && running.controller_bindings.is_empty());
        let settings = Advanced::parse("{}").unwrap();
        assert!(!settings.late_screens && !settings.native_mods);
        assert!(!settings.dual_display && Advanced::parse(r#"{"dual_display":true}"#).unwrap().dual_display);
        assert!(Advanced::parse(r#"{"dual_display":"auto"}"#).is_err());
        let enabled = Advanced::parse(r#"{"late_screens":true,"native_mods":true}"#).unwrap();
        assert!(enabled.late_screens && enabled.native_mods);
        assert!(!settings.performance_hints_tight && Advanced::parse(r#"{"performance_hints_tight":true}"#).unwrap().performance_hints_tight);
        assert!(settings.vsync_pacing && settings.safe_gpu_shaders && !settings.turnip_sysmem);
        assert!(!settings.skip_unseen_right_eye && Advanced::parse(r#"{"skip_unseen_right_eye":true}"#).unwrap().skip_unseen_right_eye);
        assert!(!settings.follow_right_eye_copies && Advanced::parse(r#"{"follow_right_eye_copies":true}"#).unwrap().follow_right_eye_copies);
        let off = Advanced::parse(r#"{"vsync_pacing":false,"safe_gpu_shaders":false,"turnip_sysmem":true}"#).unwrap();
        assert!(!off.vsync_pacing && !off.safe_gpu_shaders && off.turnip_sysmem);
        for (json, sets) in [("{}", None), (r#"{"stock_driver_descriptor_sets":"on"}"#, Some(true)), (r#"{"stock_driver_descriptor_sets":"off"}"#, Some(false))] {
            assert_eq!(Advanced::parse(json).unwrap().renderer_options().descriptor_sets, sets);
        }
        assert!(settings.audio_queue_managed && !settings.low_latency_audio);
        assert!(Advanced::parse(r#"{"low_latency_audio":true}"#).unwrap().low_latency_audio);
        assert!(settings.latch_short_presses);
        assert!(!Advanced::parse(r#"{"latch_short_presses":false}"#).unwrap().latch_short_presses);
        assert!(!settings.frame_generation && settings.frame_generation_multiplier == 4 && settings.frame_generation_flow == 100);
        assert!(Advanced::parse(r#"{"frame_generation":true}"#).unwrap().renderer_options().frame_generation);
        assert!(settings.frame_generation_rest && !Advanced::parse(r#"{"frame_generation_rest":false}"#).unwrap().frame_generation_rest);
        assert!(settings.frame_generation_prebuild && !Advanced::parse(r#"{"frame_generation_prebuild":false}"#).unwrap().frame_generation_prebuild);
        assert!(!settings.request_wait_idle);
        assert!(!settings.run_ahead);
        assert!(Advanced::parse(r#"{"run_ahead":true}"#).unwrap().run_ahead);
        assert!(Advanced::parse(r#"{"request_wait_idle":true}"#).unwrap().request_wait_idle);
        assert_eq!(settings.short_vsync_queue, super::ShortVsyncQueue::Auto);
        assert!(!settings.timed_presents);
        assert!(!settings.background_state_save);
        assert!(Advanced::parse(r#"{"background_state_save":true}"#).unwrap().background_state_save);
        assert!(!Advanced::parse(r#"{"audio_queue_managed":false}"#).unwrap().audio_queue_managed);
        let options = settings.renderer_options();
        assert!(options.pooled_uploads && options.upload_size_budget && options.threaded_picture_copy && options.fast_texture_decode && options.async_pack_lookup);
        assert!(!Advanced::parse(r#"{"async_pack_lookup":false}"#).unwrap().renderer_options().async_pack_lookup);
        assert!(options.warm_vertex_programs && options.warm_pipelines);
        let cold = Advanced::parse(r#"{"warm_vertex_programs":false,"warm_pipelines":false}"#).unwrap().renderer_options();
        assert!(!cold.warm_vertex_programs && !cold.warm_pipelines);
        assert!(settings.warm_before_start);
        assert!(!Advanced::parse(r#"{"warm_before_start":false}"#).unwrap().warm_before_start);
        assert!(options.shade_ahead);
        assert!(!Advanced::parse(r#"{"shade_ahead":false}"#).unwrap().renderer_options().shade_ahead);
        assert!(options.kept_arrays && options.tile_passes);
        assert!(!Advanced::parse(r#"{"tile_passes":false}"#).unwrap().renderer_options().tile_passes);
        assert!(!Advanced::parse(r#"{"kept_arrays":false}"#).unwrap().renderer_options().kept_arrays);
        assert!(!settings.dump_textures && Advanced::parse(r#"{"dump_textures":true}"#).unwrap().dump_textures);
        let off = Advanced::parse(r#"{"pooled_uploads":false,"upload_size_budget":false,"threaded_picture_copy":false,"fast_texture_decode":false}"#).unwrap().renderer_options();
        assert!(!off.pooled_uploads && !off.upload_size_budget && !off.threaded_picture_copy && !off.fast_texture_decode);
        assert!(settings.helper_threads_give_way && !Advanced::parse(r#"{"helper_threads_give_way":false}"#).unwrap().helper_threads_give_way);
    }
    #[test]
    fn speed_limit_defaults_clamps_and_scales_emulation_only() {
        assert_eq!(Advanced::parse("{}").unwrap().fast_forward_speed,150);
        assert_eq!(Advanced::parse(r#"{"fast_forward_speed":999}"#).unwrap().fast_forward_speed,400);
        assert_eq!(Advanced::parse(r#"{"fast_forward_speed":-1}"#).unwrap().fast_forward_speed,0);
        let base = std::time::Duration::from_millis(20);
        assert_eq!(Advanced::parse("{}").unwrap().speed_limit, 100);
        assert_eq!(Advanced::default().emulation_interval(base), base);
        for (json, limit, interval) in [
            (r#"{"speed_limit":0}"#, 0, std::time::Duration::ZERO),
            (r#"{"speed_limit":100}"#, 100, base),
              (r#"{"speed_limit":150}"#, 150, base.mul_f64(2.0 / 3.0)),
            (r#"{"speed_limit":400}"#, 400, base / 4),
            (r#"{"speed_limit":-1}"#, 0, std::time::Duration::ZERO),
            (r#"{"speed_limit":999}"#, 400, base / 4),
        ] {
            let settings = Advanced::parse(json).unwrap();
            assert_eq!(settings.speed_limit, limit);
            assert_eq!(settings.emulation_interval(base), interval);
            assert_eq!(settings.presentation_interval(), Advanced::default().presentation_interval());
            assert_eq!(Advanced::parse(&serde_json::to_string(&settings).unwrap()).unwrap(), settings);
        }
    }
    #[test]
    fn typed_settings_clamp_and_round_trip() {
        let settings = Advanced::parse(r#"{"top_width":900,"deadzone":2,"volume":-1,"frame_cap":999,"region":-9,"layout":"large_top","aot":false,"enhancements":["60 FPS"]}"#).unwrap();
        assert_eq!(
            (
                settings.top_width,
                settings.deadzone,
                settings.volume,
                settings.frame_cap,
                settings.region
            ),
            (800.0, 0.9, 0.0, 240, -1)
        );
        assert!(!settings.aot);
        assert_eq!(
            settings,
            Advanced::parse(&serde_json::to_string(&settings).unwrap()).unwrap()
        );
        assert!(Advanced::parse(r#"{"layout":"fake"}"#).is_err());
        assert!(Advanced::parse(r#"{"volume":"loud"}"#).is_err());
    }
    #[test]
    fn the_overload_switches_are_off_unless_chosen() {
        let off = Advanced::default();
        assert!(!off.refill_vsync_queue && off.rest_added_pictures);
        let on = Advanced::parse(r#"{"refill_vsync_queue":true,"rest_added_pictures":false}"#).unwrap();
        assert!(on.refill_vsync_queue && !on.rest_added_pictures);
    }
    #[test]
    fn field_of_view_defaults_and_clamps() {
        for (json, percent) in [("{}", 100), (r#"{"field_of_view":115}"#, 115), (r#"{"field_of_view":10}"#, 80), (r#"{"field_of_view":999}"#, 130)] {
            assert_eq!(Advanced::parse(json).unwrap().field_of_view, percent, "{json}");
        }
    }
    #[test]
    fn ambient_occlusion_defaults_parses_and_clamps() {
        let of = |json: &str| {
            let settings = Advanced::parse(json).unwrap();
            (settings.occlusion_samples(), settings.occlusion_strength)
        };
        assert_eq!(of("{}"), (0, 50));
        assert_eq!(of(r#"{"ambient_occlusion":"low","occlusion_strength":80}"#), (6, 80));
        assert_eq!(of(r#"{"ambient_occlusion":"high","occlusion_strength":400}"#), (12, 100));
        assert_eq!(of(r#"{"ambient_occlusion":"off","occlusion_strength":0}"#), (0, 10));
        assert!(Advanced::parse(r#"{"ambient_occlusion":"on"}"#).is_err());
    }
    #[test]
    fn screen_gap_and_small_screen_default_and_clamp() {
        let settings = Advanced::parse("{}").unwrap();
        assert_eq!((settings.screen_gap, settings.small_screen), (0, 50));
        let settings = Advanced::parse(r#"{"screen_gap":12,"small_screen":75}"#).unwrap();
        assert_eq!((settings.screen_gap, settings.small_screen), (12, 75));
        let settings = Advanced::parse(r#"{"screen_gap":99,"small_screen":5}"#).unwrap();
        assert_eq!((settings.screen_gap, settings.small_screen), (40, 25));
        let settings = Advanced::parse(r#"{"screen_gap":-3,"small_screen":400}"#).unwrap();
        assert_eq!((settings.screen_gap, settings.small_screen), (0, 100));
    }
    #[test]
    fn screen_rotation_defaults_and_parses() {
        assert_eq!(Advanced::default().screen_rotation, ScreenRotation::Normal);
        assert_eq!(Advanced::parse("{}").unwrap().screen_rotation, ScreenRotation::Normal);
        for (name, rotation) in [
            ("normal", ScreenRotation::Normal),
            ("clockwise", ScreenRotation::Clockwise),
            ("counterclockwise", ScreenRotation::Counterclockwise),
            ("upside_down", ScreenRotation::UpsideDown),
        ] {
            assert_eq!(Advanced::parse(&format!(r#"{{"screen_rotation":"{name}"}}"#)).unwrap().screen_rotation, rotation);
        }
        assert!(Advanced::parse(r#"{"screen_rotation":"sideways"}"#).is_err());
    }
    #[test]
    fn picture_effect_defaults_parses_and_clamps() {
        let settings = Advanced::parse("{}").unwrap();
        assert_eq!((settings.picture_effect, settings.effect_strength), (PictureEffect::None, 50));
        let settings = Advanced::parse(r#"{"picture_effect":"vivid_colours","effect_strength":80}"#).unwrap();
        assert_eq!((settings.picture_effect, settings.effect_strength), (PictureEffect::VividColours, 80));
        for (name, effect) in [("sharpen", PictureEffect::Sharpen), ("scanlines", PictureEffect::Scanlines), ("smooth_edges", PictureEffect::SmoothEdges), ("upscale", PictureEffect::Upscale)] {
            assert_eq!(Advanced::parse(&format!(r#"{{"picture_effect":"{name}"}}"#)).unwrap().picture_effect, effect);
        }
        assert_eq!(Advanced::parse(r#"{"effect_strength":150}"#).unwrap().effect_strength, 100);
        assert_eq!(Advanced::parse(r#"{"effect_strength":-5}"#).unwrap().effect_strength, 0);
        assert!(Advanced::parse(r#"{"picture_effect":"blur"}"#).is_err());
    }
    #[test]
    fn anisotropy_defaults_to_none_and_clamps_to_a_power_of_two() {
        assert_eq!(Advanced::parse("{}").unwrap().anisotropy, 1);
        for (given, taken) in [(-4, 1), (0, 1), (1, 1), (2, 2), (3, 2), (4, 4), (8, 8), (15, 8), (16, 16), (999, 16)] {
            let settings = Advanced::parse(&format!(r#"{{"anisotropy":{given}}}"#)).unwrap();
            assert_eq!((settings.anisotropy, settings.renderer_options().anisotropy), (taken, taken as u8), "{given}");
        }
    }
    #[test]
    fn texture_upscale_defaults_to_off_and_parses() {
        use zakuro_gpu::TextureUpscale as Upscale;
        assert_eq!(Advanced::parse("{}").unwrap().renderer_options().texture_upscale, Upscale::Off);
        for (name, upscale) in [("off", Upscale::Off), ("smooth", Upscale::Smooth), ("crisp", Upscale::Crisp), ("crisp_4x", Upscale::Crisp4x)] {
            assert_eq!(Advanced::parse(&format!(r#"{{"texture_upscale":"{name}"}}"#)).unwrap().renderer_options().texture_upscale, upscale);
        }
        assert!(Advanced::parse(r#"{"texture_upscale":"crisp4x"}"#).is_err());
        assert!(!Advanced::parse("{}").unwrap().renderer_options().redraw_text);
        assert!(Advanced::parse(r#"{"redraw_text":true}"#).unwrap().renderer_options().redraw_text);
    }
    #[test]
    fn background_parses_and_custom_hex_is_strict() {
        let settings = Advanced::parse("{}").unwrap();
        assert_eq!((settings.background, settings.background_rgb()), (Background::Black, [0, 0, 0]));
        for (name, rgb) in [("dark_grey", [0x30; 3]), ("grey", [0x80; 3]), ("white", [0xff; 3])] {
            let json = format!(r#"{{"background":"{name}"}}"#);
            assert_eq!(Advanced::parse(&json).unwrap().background_rgb(), rgb, "{name}");
        }
        let custom = |hex: &str| Advanced::parse(&format!(r##"{{"background":"custom","background_hex":"{hex}"}}"##)).unwrap().background_rgb();
        assert_eq!(custom("#1a2B3c"), [0x1a, 0x2b, 0x3c]);
        for bad in ["", "1a2b3c", "#1a2b3", "#1a2b3c4", "#1a2b3g", " #1a2b3c", "#1a2b3é"] {
            assert_eq!(custom(bad), [0, 0, 0], "{bad}");
        }
        assert!(Advanced::parse(r#"{"background":"pink"}"#).is_err());
    }
    #[test]
    fn dpad_mode_defaults_to_dpad_and_parses() {
        assert_eq!(Advanced::parse("{}").unwrap().dpad_mode, DpadMode::Dpad);
        assert_eq!(Advanced::parse(r#"{"dpad_mode":"circle_pad"}"#).unwrap().dpad_mode, DpadMode::CirclePad);
        assert!(Advanced::parse(r#"{"dpad_mode":"touch"}"#).is_err());
    }
    #[test]
    fn custom_shader_parses_and_refuses_paths() {
        let settings = Advanced::parse("{}").unwrap();
        assert_eq!(settings.custom_shader, "");
        let settings = Advanced::parse(r#"{"picture_effect":"custom","custom_shader":"sepia 2.glsl"}"#).unwrap();
        assert_eq!((settings.picture_effect, settings.custom_shader.as_str()), (PictureEffect::Custom, "sepia 2.glsl"));
        let long = "a".repeat(65);
        for name in ["../x.glsl", "a/b.glsl", "a\\\\b.glsl", ".hidden", "c:x", long.as_str()] {
            let json = format!(r#"{{"custom_shader":"{name}"}}"#);
            assert_eq!(Advanced::parse(&json).unwrap().custom_shader, "", "{name}");
        }
    }
    #[test]
    fn room_settings_default_off_and_parse() {
        let settings = Advanced::parse("{}").unwrap();
        assert_eq!(settings.room_mode, RoomMode::Off);
        assert!(settings.room_address.is_empty() && settings.room_nickname.is_empty() && settings.room_password.is_empty());
        let join = Advanced::parse(r#"{"room_mode":"join","room_address":"192.168.0.10:24873","room_nickname":"Thor","room_password":"pw"}"#).unwrap();
        assert_eq!((join.room_mode, join.room_address.as_str(), join.room_nickname.as_str(), join.room_password.as_str()), (RoomMode::Join, "192.168.0.10:24873", "Thor", "pw"));
        let host = Advanced::parse(r#"{"room_mode":"host","room_name":"Thor room"}"#).unwrap();
        assert_eq!((host.room_mode, host.room_name.as_str()), (RoomMode::Host, "Thor room"));
        assert!(settings.room_name.is_empty());
        assert!(Advanced::parse(r#"{"room_mode":"fake"}"#).is_err());
    }
    #[test]
    fn microphone_defaults_off_and_parses() {
        assert_eq!(Advanced::default().microphone, MicrophoneSource::Off);
        assert_eq!(Advanced::parse("{}").unwrap().microphone, MicrophoneSource::Off);
        assert_eq!(Advanced::parse(r#"{"microphone":"off"}"#).unwrap().microphone, MicrophoneSource::Off);
        assert_eq!(Advanced::parse(r#"{"microphone":"device"}"#).unwrap().microphone, MicrophoneSource::Device);
        assert!(Advanced::parse(r#"{"microphone":"loud"}"#).is_err());
    }
    #[test]
    fn deadzone_and_gyro_controls_apply() {
        let settings =
            Advanced::parse(r#"{"deadzone":0.25,"gyro_sensitivity":2,"gyro_invert_y":true}"#)
                .unwrap();
        assert_eq!(settings.axis(0.25), 0.0);
        assert!((settings.axis(0.625) - 0.5).abs() < 1e-6);
        assert_eq!(settings.gyro([1.0, 2.0, 3.0]), [2.0, -4.0, 6.0]);
    }
    #[test]
    fn bindings_are_typed_and_presentation_cap_can_be_disabled() {
        let settings = Advanced::parse(
            r#"{"controller_bindings":{"-1":"a","96":"motion_gate","2048":"b"},"frame_cap":0}"#,
        )
        .unwrap();
        assert_eq!(settings.controller_bindings.len(), 1);
        assert_eq!(settings.binding(96), Some(Binding::MotionGate));
        assert_eq!(settings.presentation_interval(), std::time::Duration::ZERO);
        assert!(Advanced::parse(r#"{"controller_bindings":{"96":"fake"}}"#).is_err());
        let hotkeys = Advanced::parse(r#"{"controller_bindings":{"1":"quick_save","2":"quick_load","3":"swap_screens","4":"screenshot","5":"pause_menu","6":"cycle_layout","7":"rewind","8":"record_clip","9":"save_moment"}}"#).unwrap();
        for (code, name) in [(1, "quick_save"), (2, "quick_load"), (3, "swap_screens"), (4, "screenshot"), (5, "pause_menu"), (6, "cycle_layout"), (7, "rewind"), (8, "record_clip"), (9, "save_moment")] {
            let binding = hotkeys.binding(code).unwrap();
            assert_eq!((binding.hotkey(), binding.bits()), (Some(name), 0));
            assert_eq!(serde_json::to_string(&binding).unwrap(), format!("\"{name}\""));
        }
        assert_eq!(Binding::FastForward.hotkey(), None);
        let toggle = Advanced::parse(r#"{"controller_bindings":{"3":"fast_forward_toggle"}}"#).unwrap();
        assert_eq!(toggle.binding(3), Some(Binding::FastForwardToggle));
        assert_eq!((Binding::FastForwardToggle.bits(), Binding::FastForwardToggle.hotkey()), (0, None));
        let held = Advanced::parse(r#"{"controller_bindings":{"1":"turbo","2":"blow"}}"#).unwrap();
        assert_eq!((held.binding(1), held.binding(2)), (Some(Binding::Turbo), Some(Binding::Blow)));
        assert_eq!((Binding::Turbo.bits(), Binding::Blow.hotkey()), (0, None));
        assert_eq!(Advanced::default().binding(96), Some(Binding::A));
        let chords = Advanced::parse(r#"{"controller_bindings":{"96+97":"quick_save","97+96":"a","96+96":"b","96+":"x","2048+1":"y"}}"#).unwrap();
        assert!(chords.controller_bindings.is_empty());
        assert_eq!((chords.binding(96), chords.binding(97)), (Some(Binding::A), Some(Binding::B)));
        assert_eq!(
            Advanced::default().presentation_interval(),
            std::time::Duration::from_secs_f64(1.0 / 60.0)
        );
    }
    #[test]
    fn the_screen_refresh_is_auto_unless_chosen() {
        assert_eq!(Advanced::default().wanted_refresh(), None);
        for (json, hz) in [("auto", None), ("60", Some(60.0)), ("120", Some(120.0))] {
            let parsed = Advanced::parse(&format!(r#"{{"display_refresh":"{json}"}}"#)).unwrap();
            assert_eq!(parsed.wanted_refresh(), hz, "{json}");
        }
    }

    #[test]
    fn interpolation_requires_hardware_images_on_the_main_display() {
        let mut settings = Advanced {
            interpolate: true,
            dual_display: true,
            ..Advanced::default()
        };
        assert!(settings.interpolate_on_main(true));
        settings.swap_screens = true;
        assert!(!settings.interpolate_on_main(true));
        assert!(settings.interpolate_on_main(false));
        settings.gpu_readback = true;
        assert!(!settings.interpolate_on_main(false));
        settings.gpu_readback = false;
        settings.hardware_renderer = false;
        assert!(!settings.interpolate_on_main(false));
    }
    #[test]
    fn rewind_is_off_and_its_length_clamps() {
        let settings = Advanced::parse("{}").unwrap();
        assert_eq!((settings.rewind, settings.rewind_seconds), (false, 30));
        for (asked, kept) in [(5, 10), (10, 10), (45, 45), (61, 60)] {
            let settings = Advanced::parse(&format!(r#"{{"rewind":true,"rewind_seconds":{asked}}}"#)).unwrap();
            assert_eq!((settings.rewind, settings.rewind_seconds), (true, kept));
        }
    }
    #[test]
    fn the_sound_output_is_kept_open_by_default() {
        assert!(Advanced::parse("{}").unwrap().keep_audio_stream);
        assert!(!Advanced::parse(r#"{"keep_audio_stream":false}"#).unwrap().keep_audio_stream);
    }
    #[test]
    fn each_perf_switch_is_off_until_asked_for() {
        assert_eq!(Advanced::parse("{}").unwrap().perf_switches(), zakuro_gpu::perf::Switches::default());
        let keys = ["pre_rotate", "fit_resolution", "half_step_resolution", "lean_passes", "lean_helpers", "force_blending", "image_block_prefetch", "compiler_background"];
        let named: Vec<String> = keys.iter().map(|key| format!("{:?}", Advanced::parse(&format!(r#"{{"{key}":true}}"#)).unwrap().perf_switches())).collect();
        for (key, switches) in keys.iter().zip(&named) {
            assert!(switches.contains(&format!("{key}: true")) && switches.matches("true").count() == 1, "{key}: {switches}");
        }
    }
    #[test]
    fn settings_saved_with_removed_switches_still_load() {
        let removed = ["sampled_surfaces", "structured_gpu_vertices", "cull_first", "third_frame_in_flight", 
            "performance_hints_helpers", "raised_thread_priority", "pooled_textures", "ready_fallbacks"];
        let saved: String = removed.iter().map(|key| format!(r#""{key}":true,"#)).collect();
        let loaded = Advanced::parse(&format!(r#"{{{saved}"lean_passes":true,"warm_before_start":true,"rest_added_pictures":false,"volume":0.5}}"#)).unwrap();
        let expected = Advanced { lean_passes: true, warm_before_start: true, rest_added_pictures: false, volume: 0.5, ..Advanced::default() };
        assert_eq!(loaded, expected);
    }
    #[test]
    fn read_ahead_is_off_until_asked_for() {
        assert!(!Advanced::parse("{}").unwrap().read_ahead);
        assert!(!Advanced::parse("{}").unwrap().gpu_timing && Advanced::parse(r#"{"gpu_timing":true}"#).unwrap().gpu_timing);
        assert!(Advanced::parse(r#"{"read_ahead":true}"#).unwrap().read_ahead);
    }
}
