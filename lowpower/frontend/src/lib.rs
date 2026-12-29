mod amiibo;
mod busy;
mod cheats;
mod crash;
mod download_play;
mod filters;
mod font;
mod hint;
pub mod host;
pub mod input;
mod keyboard;
mod layout;
mod menu;
mod mods;
mod pacing;
mod probe;
mod profile;
mod profiler;
mod readahead;
mod settings;
mod sound;
mod tier;
mod touch;
pub mod touchpad;

pub use settings::{app_touchpad, asks_to_prepare_from_game, device_language};

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use zakuro_common::display_lock::{DisplayLock, LockInput, LockStep};
use zakuro_core::folders::Folders;
use zakuro_core::services::hid::{parse_input_script, scripted_input, InputState};
use zakuro_core::{loader, Config, FrameOutcome, System};
use zakuro_gpu::Overlay;

use crate::font::{Canvas, Font};
use crate::input::{Pad, Shortcut, B, FN, START};
use crate::menu::{Action, Menu, Status};
use crate::profile::Profile;
use crate::settings::{Advanced, Cursor, Dpad, GameSettings, Layout, Power, RightStick, RoomMode, Rotation, Settings, Widescreen};

const RESET: i32 = 3;
const NEXT: i32 = 4;

const DOWNLOAD_PLAY_NAME: &str = "Download Play";
static DOWNLOAD_PLAY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
const PANEL: (u32, u32) = (640, 480);
const SMALLER_FRAMES: u64 = 1800;

fn apply_options(system: &mut System, game: &GameSettings, profile: &Profile, base: &str) {
    let mut rules = vec![base.to_owned()];
    let mut full_rate = false;
    for option in &profile.options {
        let on = game.options.get(&option.name).copied().unwrap_or(option.default);
        if !on {
            rules.extend(option.drops_when_off.iter().cloned());
        }
        full_rate |= on && option.bottom_full_rate_when_on;
    }
    zakuro_gpu::set_drops(&rules.join(","));
    system.set_bottom_full_rate(full_rate);
    let advanced = Advanced::of(game, profile);
    system.set_skip_bottom(advanced.skip_bottom);
    system.set_skip_right_eye(advanced.skip_right_eye);
}

fn watch_tailnet(on: bool) {
    use std::sync::atomic::{AtomicBool, Ordering};
    static ON: AtomicBool = AtomicBool::new(false);
    static STARTED: std::sync::Once = std::sync::Once::new();
    ON.store(on, Ordering::Relaxed);
    if on && !cfg!(target_os = "android") {
        STARTED.call_once(|| {
            std::thread::spawn(|| loop {
                if ON.load(Ordering::Relaxed) {
                    let Some(addresses) = tailnet() else { return };
                    zakuro_core::wireless::set_tailnet(addresses);
                }
                std::thread::sleep(Duration::from_secs(15));
            });
        });
    }
}

fn tailnet() -> Option<Vec<std::net::IpAddr>> {
    let mut command = std::process::Command::new("tailscale");
    command.args(["status", "--json"]).stdin(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0800_0000);
    let output = command.output().ok()?;
    let status: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap_or_default();
    let online = status["Peer"].as_object().into_iter().flat_map(|peers| peers.values()).filter(|peer| peer["Online"] == true);
    Some(online.flat_map(|peer| peer["TailscaleIPs"].as_array().cloned().unwrap_or_default()).filter_map(|ip| ip.as_str()?.parse().ok()).collect())
}

fn wireless(settings: &mut Settings, path: &std::path::Path, game: &str, title: u64) -> Option<zakuro_core::wireless::Settings> {
    let on = std::env::var("ZAKURO_WIRELESS").map_or(settings.local_wireless, |value| value != "0") || DOWNLOAD_PLAY.load(std::sync::atomic::Ordering::Relaxed);
    if let Some(wireless) = WIRELESS.get() {
        wireless(on);
    }
    watch_tailnet(on);
    if !on {
        return None;
    }
    let mut wireless = zakuro_core::wireless::Settings::default();
    let mac = settings.wireless_mac.as_deref().and_then(zakuro_core::wireless::parse_mac).unwrap_or_else(|| {
        let mac = zakuro_core::wireless::new_mac();
        settings.wireless_mac = Some(zakuro_core::wireless::mac_string(&mac));
        settings::save(path, settings);
        mac
    });
    (wireless.mac, wireless.port, wireless.name, wireless.game) = (Some(mac), settings.wireless_port, settings.name.clone(), game.to_owned());
    wireless.blocked = settings.blocked.iter().filter_map(|player| zakuro_core::wireless::parse_mac(&player.id)).collect();
    if let Some(port) = std::env::var("ZAKURO_WIRELESS_PORT").ok().and_then(|port| port.parse().ok()) {
        wireless.port = port;
    }
    wireless.parse_peers(&settings.wireless_peers.join(","));
    wireless.parse_peers(&settings.favorites.iter().map(|player| player.address.as_str()).collect::<Vec<_>>().join(","));
    wireless.parse_peers(&std::env::var("ZAKURO_WIRELESS_PEERS").unwrap_or_default());
    wireless.title = title;
    let password = std::env::var("ZAKURO_ROOM_PASSWORD").unwrap_or_else(|_| settings.room_password.clone());
    wireless.room = match (std::env::var("ZAKURO_ROOM").ok(), std::env::var("ZAKURO_ROOM_HOST").ok().and_then(|port| port.parse().ok())) {
        (_, Some(port)) => Some(zakuro_core::wireless::Room::Host { port, password }),
        (Some(address), _) => Some(zakuro_core::wireless::Room::Join { address, password }),
        _ => match settings.room {
            RoomMode::Join if !settings.room_address.trim().is_empty() => Some(zakuro_core::wireless::Room::Join { address: settings.room_address.trim().to_owned(), password }),
            RoomMode::Host => Some(zakuro_core::wireless::Room::Host { port: zakuro_core::room::PORT, password }),
            _ => None,
        },
    };
    Some(wireless)
}

fn game_name(profile: &profile::Profile, title_id: u64) -> String {
    if profile.name.is_empty() { format!("{title_id:016X}") } else { profile.name.clone() }
}

fn title_id_of(path: &str) -> u64 {
    let mut header = [0u8; 0x110];
    let read = std::fs::File::open(path).and_then(|mut file| std::io::Read::read_exact(&mut file, &mut header));
    if read.is_err() || &header[0x100..0x104] != b"NCSD" {
        return 0;
    }
    u64::from_le_bytes(header[0x108..0x110].try_into().unwrap())
}

fn apply_power(power: Power, game_threads_first: bool) {
    zakuro_core::cores::allow(game_threads_first && power != Power::Saver);
    zakuro_gpu::few_compilers_in_play(game_threads_first);
    let Some(program) = std::env::var_os("POCKET_NATIVE_POWER") else { return };
    let mode = match power {
        Power::Saver => "saver",
        Power::Balanced => "balanced",
        Power::Performance => "performance",
    };
    if let Err(error) = std::process::Command::new(&program).arg(mode).spawn() {
        log::warn!("could not run {}, {error}", program.to_string_lossy());
    }
}

const MODS_NOTE: &str = if cfg!(target_os = "android") { "Code mods changed, rebuild the game" } else { "Code mods changed, rebuild on the PC" };
const LEFT_OUT_NOTE: &str = "A code mod was left out, see log.txt";

pub fn run(args: Vec<String>) {
    run_with_touchpad(args, touchpad::Mode::Off, |_| {});
}

pub fn run_with_touchpad(mut args: Vec<String>, touchpad_mode: touchpad::Mode, capture: fn(bool)) {
    use touchpad::{Mode, Session};
    let mut touchpad = Session::new(capture);
    let probing = args.first().is_some_and(|arg| arg == "--probe");
    if probing {
        args.remove(0);
        probe::start_logging();
        crash::watch(None);
    } else {
        let mut logger = env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"));
        let file = std::env::var_os("POCKET_NATIVE_LOG").and_then(|path| {
            let path = std::path::PathBuf::from(path);
            let _ = std::fs::rename(&path, path.with_extension("prev.txt"));
            std::fs::File::create(path).ok()
        });
        let crash_log = file.as_ref().and_then(|file| file.try_clone().ok()).map(std::os::fd::IntoRawFd::into_raw_fd);
        if let Some(file) = file {
            logger.target(env_logger::Target::Pipe(Box::new(file)));
        }
        logger.init();
        crash::watch(crash_log);
        if let Ok(note) = std::env::var("POCKET_NATIVE_NOTE") {
            log::info!("{note}");
        }
    }
    let Some(path) = args.first().cloned() else {
        eprintln!("usage: pocket-native <rom>, or pocket-native --probe <rom> [frames]");
        std::process::exit(2);
    };
    let download_play = std::path::Path::new(&path).is_dir();
    let folders = Folders::from_env().unwrap_or_else(|| Folders::new("."));
    let id = if download_play { zakuro_core::folders::DOWNLOAD_PLAY.to_owned() } else { zakuro_core::folders::id(title_id_of(&path)) };
    let data = std::env::var_os("ZAKURO_DATA").map_or_else(|| folders.saves(&id), PathBuf::from);
    let rebooted: Option<[u8; 16]> = std::fs::read(data.join("wireless-reboot")).ok().and_then(|info| info.try_into().ok());
    let _ = std::fs::remove_file(data.join("wireless-reboot"));
    DOWNLOAD_PLAY.store(download_play || rebooted.is_some(), std::sync::atomic::Ordering::Relaxed);
    let game_path = data.join("settings.toml");
    let mut game: GameSettings = settings::load(&game_path);
    layout::set_flat(game.flat == Some(true));
    game.device_language = std::env::var("ZAKURO_DEVICE_LANGUAGE").unwrap_or_default();
    game.game_region = settings::region_of_lockout(loader::region_lockout(&path).unwrap_or_default());
    let profile = profile::find(&profile::titles_dir(), title_id_of(&path)).unwrap_or_default();
    let advanced = Advanced::of(&game, &profile);
    advanced.export();
    let from_scan = settings::prepare_from_scan();
    let config_dir = settings::config_dir();
    let settings_path = config_dir.join("settings.toml");
    let mut settings: Settings = settings::load(&settings_path);
    settings.upgrade();
    if settings::crashed() == settings::Crashed::LastTime {
        log::warn!("Vulkan crashed last time, OpenGL ES by default from now on");
        if settings.renderer == Some(settings::Renderer::Vulkan) {
            settings.renderer = Some(settings::Renderer::Gles);
            settings::save(&settings_path, &settings);
        }
    }
    let (chosen, marks, crashed) = (settings.clone(), config_dir.clone(), settings::crashed() != settings::Crashed::No);
    zakuro_gpu::choose_vulkan(move |gpu| {
        let defaults = settings::Defaults::of(cfg!(target_os = "android"), gpu, crashed);
        settings::set_defaults(defaults);
        let vulkan = chosen.vulkan(defaults);
        if vulkan.is_some() && std::env::var_os("ZAKURO_VULKAN").is_none() {
            settings::starting_in(&marks);
        }
        vulkan
    });
    if settings.name == "Zakuro" {
        settings.name = "Player".into();
    }
    settings.show_screens_of(&mut game);
    if settings.widescreen == Widescreen::On {
        zakuro_gpu::may_widen();
    }
    let rotate = match settings.rotation {
        Rotation::Auto => None,
        Rotation::Clockwise => Some("90"),
        Rotation::CounterClockwise => Some("270"),
        Rotation::UpsideDown => Some("180"),
        Rotation::Off => Some("0"),
    };
    if let Some(rotate) = rotate {
        std::env::set_var("ZAKURO_PANEL_ROTATE", rotate);
    }
    let mods = mods::Mods::load(&folders, title_id_of(&path));
    let (romfs_mods, exheader) = (mods.romfs(), zakuro_core::mods::exheader(&folders, title_id_of(&path)));
    mods::set(mods);
    let config = Config {
        romfs_mods,
        exheader,
        recompiled: std::env::var("ZAKURO_RECOMPILED").ok().filter(|_| advanced.recompiled).map(Into::into),
        hardware_renderer: true,
        software_draws: !advanced.gpu_drawing,
        data_dir: Some(data.clone()),
        language: game.language(),
        region: game.region(),
        user_name: settings.name.clone(),
        new3ds: advanced.new3ds,
        resolution: std::env::var("ZAKURO_RESOLUTION").ok().and_then(|v| v.parse().ok()).unwrap_or(settings.resolution),
        clock: std::env::var("ZAKURO_CLOCK").ok().and_then(|v| v.parse().ok()),
        play_coins: settings.play_coins.unwrap_or(zakuro_core::services::fs::FIRST_PLAY_COINS),
        wireless: wireless(&mut settings, &settings_path, &if download_play { DOWNLOAD_PLAY_NAME.to_owned() } else { game_name(&profile, title_id_of(&path)) }, title_id_of(&path)),
        identity: settings.wireless_mac.as_deref().and_then(zakuro_core::wireless::parse_mac),
        ..Config::default()
    };
    match settings.play_coins {
        Some(coins) => zakuro_core::services::fs::set_play_coins(&data, coins),
        None => menu::set_play_coins(zakuro_core::services::fs::play_coins(&data)),
    }
    let mut system = if download_play {
        loader::empty(config)
    } else {
        match loader::load(&path, config) {
            Ok(system) => system,
            Err(error) => {
                eprintln!("failed to load {path}: {error}");
                log::error!("failed to load {path}: {error}");
                if error.to_string().contains("another version") {
                    if let Some(before) = BEFORE_EXIT.get() {
                        before(STALE_CODE);
                    }
                }
                exit_without_destructors(1);
            }
        }
    };

    if let Some(info) = rebooted {
        system.services.apt.wireless_reboot = info;
    }

    let pack_dir = folders.textures(&id);
    let mut pack_note = None;
    if let Some(pack) = zakuro_gpu::pack::Pack::open(&pack_dir) {
        if system.gpu.set_texture_pack(Some(std::sync::Arc::new(pack))) {
            log::info!("texture pack from {}", pack_dir.display());
        } else {
            log::warn!("a texture pack in {} needs the GPU drawing", pack_dir.display());
            pack_note = Some("Texture packs need GPU drawing");
        }
    }
    if zakuro_gpu::pack::unread() > 0 {
        pack_note = Some("Texture pack: only PNG loads, not DDS or KTX");
    }

    let title_id = system.title.as_ref().map_or(0, |title| title.program_id());
    let title = if download_play { DOWNLOAD_PLAY_NAME.to_owned() } else { game_name(&profile, title_id) };
    log::info!("Pocket Native {}, {title}, {} options", env!("CARGO_PKG_VERSION"), profile.options.len());
    let base_drops = std::env::var("ZAKURO_DROP_DRAWS").unwrap_or_default();
    apply_options(&mut system, &game, &profile, &base_drops);
    let mut probe = probing.then(|| probe::Probe::new(title_id, args.get(1).and_then(|frames| frames.parse().ok()).unwrap_or(3600)));
    let looks = std::env::var_os("ZAKURO_PROBE_LOOKS").is_some();
    if probe.is_none() {
        apply_power(game.power(&settings), settings.game_threads_first);
    }

    let mut read_ahead = readahead::ReadAhead::start(&path, &data, advanced.read_ahead);
    let pad = match input::shared() {
        Some(pad) => pad,
        None => {
            let pad = Arc::new(Mutex::new(Pad::default()));
            match input::gamepad().filter(|_| std::env::var_os("ZAKURO_INPUT").is_none() && probe.is_none()) {
                Some((device, name)) => input::read_pad(device, name, pad.clone()),
                None => log::warn!("no gamepad found among {}", input::devices()),
            }
            if std::env::var_os("ZAKURO_INPUT").is_none() && probe.is_none() {
                for (device, bottom) in input::touchscreens() {
                    input::read_touch(device, bottom, pad.clone());
                }
            }
            pad
        }
    };
    let (sound, samples) = mpsc::channel();
    sound::play(samples);
    let code = system.title.as_ref().map_or(0..0, |title| title.exheader.text.address..title.exheader.text.address + title.exheader.text.num_pages * 0x1000);
    let (mut cheats, switched) = cheats::Cheats::load(&folders, &data, title_id, code, &mut game.cheats);
    if switched {
        settings::save(&game_path, &game);
    }
    let mut rate = pacing::rate(game.frame_cap(&settings), settings.interpolation);
    let titles = profile::titles_dir();
    let shipped: Vec<(String, String)> = [titles.join("patches.txt"), titles.join(format!("{title_id:016X}")).join("patches.txt")]
        .iter()
        .filter_map(|file| std::fs::read_to_string(file).ok())
        .flat_map(|text| zakuro_core::found::parse(&text))
        .collect();
    if !shipped.is_empty() || cheats.list.iter().any(|cheat| zakuro_core::found::patch_of(cheat).is_some()) {
        if let Some(Ok(code)) = system.title.as_ref().map(|title| title.code()) {
            cheats.found(&shipped, &profile.cheats_on, &code, rate);
        }
    }
    cheats.live = system.code_changes();
    if !cheats.list.is_empty() {
        let on = cheats.list.iter().filter(|cheat| cheat.enabled).count();
        let code = (0..cheats.list.len()).filter(|&index| cheats.writes_code(index)).count();
        let built = (0..cheats.list.len()).filter(|&index| cheats.builds_code(index)).count();
        log::info!("{} cheats in {}, {on} on, {built} patching the game's code in its build, {code} writing into it with no effect", cheats.list.len(), cheats.file_name());
    }
    let mut mods_note = pack_note;
    match cheats.code_mods(&folders, title_id) {
        Ok(mut now) => {
            let built = system.recompiled.as_ref().and_then(|library| library.code_mods()).map_or(0, |(stamp, _)| stamp);
            let code = !now.patches.is_empty() || !now.cheats.is_empty();
            if cheats.live && (code || built != 0) {
                (mods_note, cheats.live) = change_code(&mut system, &mut now, &cheats.code, true);
            } else if code {
                if let Some(Ok(mut code)) = system.title.as_ref().map(|title| title.code()) {
                    mods_note = left_out(now.apply(&mut code, &cheats.code));
                }
            }
            if !cheats.live && system.recompiled.is_some() && now.stamp() != built {
                log::warn!("the code mods and code cheats on, {:016X}, aren't those the code was built with, {built:016X}: build the game again for them", now.stamp());
                mods_note = Some(MODS_NOTE);
            }
        }
        Err(error) => log::warn!("could not read the code mods, {error}"),
    }
    cheats::set(cheats);
    amiibo::load(&folders);

    let font = Font::load();
    let mut menu = Menu::default();
    let mut joined: Option<zakuro_core::services::dlp::Session> = None;
    let mut fetching: Option<(zakuro_core::services::dlp::Session, std::net::SocketAddr, std::sync::mpsc::Receiver<download_play::Fetched>)> = None;
    let mut fetch = menu::Fetch::None;
    let mut hosting = download_play::Host::default();
    let recompiled = PathBuf::from(std::env::var_os("ZAKURO_RECOMPILED").unwrap_or_default());
    let child_of = |id: u64| download_play::Child::of(&folders, &recompiled, id);
    if download_play {
        host::set_hosted(false);
        download_play::sweep(&folders, &recompiled);
        zakuro_core::services::dlp::search(&mut system);
        menu.download_play();
    }
    let mut overlay: Option<Arc<Overlay>> = None;
    let mut menu_shown: Option<Arc<Overlay>> = None;
    let mut controls = touch::Controls::load();
    let mut arranging: Option<layout::Editor> = None;
    let hung = filters::load(&folders);
    if let Some(hung) = &hung {
        log::warn!("the filter {hung} ended the last start, it is off now");
        if settings.screens.filter == *hung {
            settings.screens.filter.clear();
            settings.keep_screens(&mut game);
        }
        if let Some(screens) = settings.default_screens.as_mut().filter(|screens| screens.filter == *hung) {
            screens.filter.clear();
        }
        settings::save(&settings_path, &settings);
        settings::save(&game_path, &game);
    }
    filters::apply(&settings.screens.filter);
    let (mut menu_drawn, mut menu_controls, mut wireless_checked) = (false, None, Instant::now());
    let mut held_picture_at = Instant::now();
    let mut leaving: Option<(i32, Instant)> = None;
    let mut told = host::Told::default();
    let (mut typing, mut typing_drawn, mut purpose): (Option<keyboard::Keyboard>, bool, Typing) = (None, false, Typing::Game);
    let (mut fps, mut last_fps, mut status, mut fps_since) = (0u32, 0u32, None, Instant::now());
    let mut building_since: Option<Instant> = None;
    let mut invited: Option<(String, Instant)> = None;
    let mut note: Option<(&str, Instant)> = hung.map(|_| ("Filter off, the last start crashed", Instant::now() + Duration::from_secs(4)));
    let mut hotkeys = input::Hotkeys::default();
    let mut combos = input::Combos::of(&settings, input::osh_pb());
    let mut vulkan_said = false;
    let mut exit_code = 0;

    let console_frame = Duration::from_secs_f64(1.0 / 60.0);
    let mut frame = console_frame;
    let mut next = Instant::now();
    let fixed_cap: Option<f64> = std::env::var("ZAKURO_FPS_CAP").ok().and_then(|v| v.parse().ok()).filter(|&n: &f64| n > 0.0);
    let (mut presented, mut waiting) = (0u64, false);
    let mut cursor = [160.0f32, 120.0f32];
    let mut cursor_moved: Option<Instant> = None;
    let mut held = HashSet::new();
    let fixed_skip: Option<u32> = std::env::var("ZAKURO_FRAMESKIP").ok().and_then(|value| value.parse().ok());
    let mut most_skipped = fixed_skip.unwrap_or(advanced.frame_skip);
    log::info!(
        "tier {} ({}), scale {}x ({}), cap {} fps ({}), frame skip up to {most_skipped}",
        if settings::strong() { "strong" } else { "small" },
        if std::env::var_os("ZAKURO_STRONG").is_some() { "app verdict" } else { "own detection" },
        system.config.resolution,
        if settings.resolution_follows { "tier default" } else { "saved" },
        rate,
        if game.frame_cap.is_some() { "saved for the game" } else if settings.frame_cap == if settings::strong() { 60 } else { 30 } { "tier default" } else { "saved" },
    );
    let mut shown_only = advanced.shown_only;
    let mut unlock = advanced.unlock_frame_rate;
    let as_played = !probing || std::env::var_os("ZAKURO_PROBE_NO_WATCH").is_some();
    let mut skipped = 0;
    let waits = || zakuro_core::GPU_WAITED.load(std::sync::atomic::Ordering::Relaxed) + zakuro_core::PRESENT_WAITED.load(std::sync::atomic::Ordering::Relaxed);
    let (mut frame_times, mut waited_before, mut waited_at) = ([(0u32, 0u64, 0u64); 2], waits(), Instant::now());
    let mut gpu_load = pacing::GpuLoad::default();
    let mut last_skip = 0u64;
    let (mut smaller_at, mut bigger_at, mut smaller_for, mut counts_from) = (None::<u64>, 0u64, SMALLER_FRAMES, 300u64);
    zakuro_gpu::smaller(false);
    let mut fast: Option<(Instant, pacing::Skipping)> = None;
    let mut host_speed: Option<Option<f64>> = None;
    let to_cap_on = std::env::var_os("ZAKURO_SPEED_TO_CAP");
    let vblanks_only = to_cap_on.as_ref().is_none_or(|on| on != "1");
    if let Some(on) = &to_cap_on {
        log::info!("switch: the game goes as fast as the frame cap with interpolation off ({})", on.to_string_lossy());
    }
    let (mut pinned, mut vblank_rate, mut to_cap_speed, mut console) = (None, 1.0, pacing::ToCap::default(), 0.0f64);
    let (mut ran, mut last_speed) = (0u32, 100u32);
    let mut fast_frame = 1.0 / 60.0;
    if std::env::var_os("ZAKURO_SYNC_SOUND").is_none() {
        system.enable_async_sound();
    }
    let async_gpu = std::env::var_os("ZAKURO_SYNC_GPU").is_none();
    if async_gpu {
        system.enable_async_gpu();
        system.realtime_gpu = std::env::var_os("ZAKURO_GPU_REALTIME").is_some();
        if system.realtime_gpu {
            log::info!("switch: real-time GPU, ZAKURO_GPU_REALTIME");
        }
    } else {
        log::info!("switch: GPU thread off, ZAKURO_SYNC_GPU");
    }
    let script = std::env::var("ZAKURO_INPUT").map(|spec| parse_input_script(&spec)).unwrap_or_default();
    let host_profile = std::env::var("ZAKURO_HOST_PROFILE").ok().and_then(|spec| {
        let (from, frames) = spec.split_once(',')?;
        Some((from.parse::<u64>().ok()?, frames.parse::<u64>().ok()?))
    });
    let shots: HashSet<u64> = match (&probe, std::env::var("ZAKURO_SHOT_AT")) {
        (_, Ok(frames)) => frames.split(',').filter_map(|frame| frame.parse().ok()).collect(),
        (Some(probe), Err(_)) => probe.shot_frames(),
        (None, Err(_)) => HashSet::new(),
    };
    let mut stopped = None;
    let keys_script = std::env::var("ZAKURO_KEYS").map(|spec| input::parse_keys(&spec)).unwrap_or_default();
    let mut tick = 0u64;
    let mut frame_number = 0u64;
    let (mut counted_transfers, mut counted_top, mut counted_bottom, mut counted_shown) = (0u64, 0u64, 0u64, 0u64);
    let mut counted_faults = 0;
    let (mut counted, mut rendered, mut since) = (0u32, 0u32, Instant::now());
    let mut busy = busy::Busy::start();
    let mut logs = 0u32;
    let state_at = |name: &str| std::env::var(name).ok().and_then(|frame| frame.parse::<u64>().ok());
    let (save_at, load_at) = (state_at("ZAKURO_STATE_SAVE_AT"), state_at("ZAKURO_STATE_LOAD_AT"));
    let slow: Option<f64> = std::env::var("ZAKURO_SLOW_FRAMES").ok().and_then(|ms| ms.parse().ok());
    prepare_shaders(&mut system, &font, &settings, &pad, from_scan);
    zakuro_gpu::take_compile_work();
    let mut compiles = CompileReport::new(zakuro_gpu::waited_draws());
    let mut starting = settings::starting(&config_dir).then(zakuro_gpu::shown);
    let hint = if probe.is_none() { hint::Hint::new(frame) } else { None };
    let paced = probe.is_none() || std::env::var_os("ZAKURO_PROBE_PACED").is_some();
    let (mut display_lock, mut lock_state, mut lock_asks) = (DisplayLock::default(), (LockStep::Off, 0u32), 0.0);
    let (mut screen_clock, mut screen_holds, mut held_by_screen) = (pacing::ScreenClock::default(), false, Duration::ZERO);
    let (mut in_play, mut state_loaded) = (true, false);
    loop {
        let began = Instant::now();
        let played_on = std::mem::take(&mut in_play);
        if !played_on {
            zakuro_gpu::set_presents(0);
            zakuro_core::SCREEN_WAITED.store(0, std::sync::atomic::Ordering::Relaxed);
            (screen_clock, held_by_screen) = (pacing::ScreenClock::default(), Duration::ZERO);
        }
        let saving = zakuro_core::services::host_archive::saving(&data);
        system.game_saving = saving;
        let (mut keys, mut axes, fingers, second_touch, pad_used, motion) = {
            let mut pad = pad.lock().unwrap();
            let keys: HashSet<u16> = pad.keys.union(&pad.let_go).copied().collect();
            let fingers: Vec<(i32, f32, f32)> = pad.fingers.iter().chain(&pad.lifted).copied().collect();
            pad.let_go.clear();
            pad.lifted.clear();
            (keys, pad.axes, fingers, pad.second_touch, pad.pad_used, pad.motion)
        };
        let pad_used = pad_used || host::in_front();
        layout::PAD_USED.store(pad_used, std::sync::atomic::Ordering::Relaxed);
        if input::QUIT.load(std::sync::atomic::Ordering::Relaxed) {
            log::info!("asked to quit");
            break;
        }
        if let Some((code, _)) = leaving.filter(|(_, since)| host::may_leave(saving, since.elapsed())) {
            exit_code = code;
            break;
        }
        if input::PAUSED.load(std::sync::atomic::Ordering::Relaxed) {
            touchpad.set(Mode::Off);
            system.present_panel(layout::shown(&settings), None, Vec::new(), settings.smooth, None);
            std::thread::sleep(frame);
            next = Instant::now();
            continue;
        }
        if let Some((_, scripted)) = keys_script.iter().rev().find(|(from, _)| *from <= tick) {
            keys = scripted.clone();
        }
        let mut ordered = if leaving.is_none() { host::next(&mut menu, &mut settings, &mut game, &profile) } else { None };
        if let Some(code) = ordered.as_ref().and_then(left_with) {
            (leaving, ordered) = (Some((code, Instant::now())), None);
        }
        if ordered.is_some() && menu.open && !host::holding() {
            menu.set_slots(saved_slots(&data));
        }
        if menu.open || host::holding() || controls.editing() || arranging.is_some() || typing.is_some() || leaving.is_some() {
            touchpad.set(Mode::Off);
        }
        host::engine_in_front(menu.open && !host::holding() || controls.editing() || arranging.is_some());
        if host::was_let_go() {
            keys.clear();
            hotkeys.idle(&keys);
        }
        if typing.is_some() {
            keys.extend(host::keys());
        }
        if controls.editing() && !host::holding() {
            let fn_pressed = keys.contains(&FN) && !held.contains(&FN);
            if controls.edit(&font, zakuro_gpu::layout_size(), layout::shown(&settings), &fingers, fn_pressed) {
                next = Instant::now();
            } else {
                let edited = controls.edit_overlay(&font);
                system.present_panel(layout::shown(&settings), None, vec![edited], settings.smooth, None);
            }
            hotkeys.idle(&keys);
            held = keys;
            std::thread::sleep(frame);
            continue;
        }
        if let Some(mut editor) = arranging.take_if(|_| !host::holding()) {
            tick += 1;
            input::stick_keys(&mut keys, &held, &axes, &settings);
            let size = zakuro_gpu::layout_size();
            let pressed = keys.difference(&held).copied().collect();
            if matches!(editor.step(&mut settings, size, &keys, &pressed, &fingers), layout::Editing::Done) {
                settings.keep_screens(&mut game);
                settings::save(&game_path, &game);
                next = Instant::now();
            } else {
                let shown = layout::shown(&settings);
                system.present_panel(shown, None, vec![editor.overlay(&font, &settings, size)], settings.smooth, None);
                arranging = Some(editor);
            }
            hotkeys.idle(&keys);
            held = keys;
            std::thread::sleep(frame);
            continue;
        }
        let on_screen = ((settings.touch_controls || host::hosted()) && !pad_used).then(|| controls.hold(&font, zakuro_gpu::layout_size(), layout::shown(&settings), &fingers));
        let screen_touch = match &on_screen {
            Some(held) => {
                keys.extend(&held.keys);
                if let Some((across, down)) = held.stick {
                    axes[0] = (across * input::STICK) as i32;
                    axes[1] = (down * input::STICK) as i32;
                }
                if let Some((across, down)) = held.c_stick {
                    axes[3] = (across * input::STICK) as i32;
                    axes[4] = (down * input::STICK) as i32;
                }
                held.free.first().copied()
            }
            None => fingers.first().map(|&(_, x, y)| (x, y)),
        };
        let controls_overlay = on_screen.as_ref().map(|held| controls.overlay(&font, held));
        tick += 1;
        input::stick_keys(&mut keys, &held, &axes, &settings);
        let tilt = match on_screen.as_ref().and_then(|held| held.tilt) {
            Some((x, y)) => input::reverse_tilt((x, y), &settings),
            None => input::tilt(&keys, &axes, &settings),
        };
        let shortcuts = if menu.binding() || host::holding() {
            hotkeys.idle(&keys);
            Vec::new()
        } else {
            hotkeys.update(&keys, Instant::now(), &combos, &settings, &game.buttons, tilt != (0.0, 0.0))
        };
        let menu_asked = shortcuts.contains(&Shortcut::Menu) && leaving.is_none();
        let ours = menu_asked && host::in_front() && !menu.open && typing.is_none() && host::takes_menu(host::OPEN_MENU.get());
        let tapped = menu_asked && !ours;
        if menu_asked {
            touchpad.set(Mode::Off);
        }
        for shortcut in host::shortcuts() {
            note = rearrange(shortcut, &mut settings).map(|said| (said, Instant::now())).or(note);
            menu_drawn = false;
        }

        zakuro_gpu::set_typing(typing.is_some());
        if let Some(open) = typing.as_mut().filter(|_| !host::holding()) {
            let areas = layout::typing(&settings);
            let finger = match (second_touch, areas[1]) {
                (Some((across, down)), _) if zakuro_gpu::second_window() && !settings.screens.swapped => Some((across * 640.0, down * 480.0)),
                (_, Some(area)) => {
                    let (left, top, scale) = zakuro_gpu::fitted(area);
                    fingers.first().map(|&(_, x, y)| ((x - left) / scale, (y - top) / scale))
                }
                _ => None,
            };
            let outcome = match (open.input(&keys, finger), open.typed(zakuro_gpu::typed())) {
                (keyboard::Outcome::None | keyboard::Outcome::Redraw, typed @ (keyboard::Outcome::Answer(..) | keyboard::Outcome::Paste)) => typed,
                (keyboard::Outcome::None, typed) => typed,
                (pad, _) => pad,
            };
            match outcome {
                keyboard::Outcome::None => {}
                keyboard::Outcome::Redraw => typing_drawn = false,
                keyboard::Outcome::Paste => match CLIPBOARD.get().map(|read| read()) {
                    Some(Some(text)) => {
                        open.insert(&text);
                        typing_drawn = false;
                    }
                    Some(None) => {}
                    None => zakuro_gpu::paste(),
                },
                keyboard::Outcome::Answer(text, button) => {
                    let answered = purpose;
                    match answered {
                        Typing::Name if button == 1 => {
                            system.config.user_name = text.clone();
                            settings.name = text.clone();
                            settings::save(&settings_path, &settings);
                        }
                        Typing::Player if button == 1 => {
                            let address = text.trim().to_owned();
                            if !settings.wireless_peers.contains(&address) {
                                settings.wireless_peers.push(address);
                            }
                            settings::save(&settings_path, &settings);
                        }
                        Typing::RoomAddress if button == 1 => {
                            settings.room_address = text.trim().to_owned();
                            settings::save(&settings_path, &settings);
                        }
                        Typing::RoomPassword if button == 1 => {
                            settings.room_password = text.clone();
                            settings::save(&settings_path, &settings);
                        }
                        Typing::Game => {
                            log::info!("keyboard: answered with button {button}, {} characters", text.chars().count());
                            system.answer_keyboard(&text, button);
                        }
                        _ => {}
                    }
                    (typing, overlay, status, next, purpose, menu_drawn) = (None, None, None, Instant::now(), Typing::Game, false);
                    let touching = !fingers.is_empty();
                    match (answered, button) {
                        (Typing::Cheats, 1) => {
                            let unnamed = cheats::lock().type_in(text);
                            if unnamed {
                                (typing, typing_drawn, purpose) = (Some(cheat_name_keyboard(&keys, touching)), false, Typing::CheatName);
                            } else {
                                menu.adding(&profile, &settings);
                            }
                        }
                        (Typing::Cheats, _) => cheats::lock().adding = None,
                        (Typing::CheatName, 1) => {
                            cheats::lock().name(&text);
                            menu.adding(&profile, &settings);
                        }
                        (Typing::CheatName, _) => (typing, typing_drawn, purpose) = (Some(cheats_keyboard(cheats::lock().draft(), &keys, touching)), false, Typing::Cheats),
                        _ => {}
                    }
                }
            }
            held = keys.clone();
            if let Some(open) = &typing {
                if !typing_drawn {
                    let mut canvas = Canvas::new(&font, PANEL);
                    open.draw(&mut canvas);
                    let mut drawn = canvas.finish();
                    drawn.bottom = true;
                    overlay = Some(Arc::new(drawn));
                    system.present_panel(areas, None, overlays(&overlay, &controls_overlay), settings.smooth, None);
                    typing_drawn = true;
                } else if zakuro_gpu::clipboard() {
                    system.present_panel(areas, None, overlays(&overlay, &controls_overlay), settings.smooth, None);
                }
                std::thread::sleep(frame);
                continue;
            }
        }

        MENU_HOLDS.store(menu.open && !download_play && zakuro_core::services::uds::room(&system).is_empty(), std::sync::atomic::Ordering::Relaxed);
        let by_host = ordered.is_some();
        if menu.open || tapped || by_host {
            let action = if let Some(action) = ordered {
                action
            } else if host::holding() {
                Action::None
            } else if !menu.open {
                if download_play {
                    menu.download_play();
                } else {
                    menu.show();
                    menu.set_slots(saved_slots(&data));
                }
                Action::Redraw
            } else if tapped && !download_play {
                menu.open = false;
                Action::Resume
            } else {
                menu.input(&keys, &mut settings, &mut game, &profile)
            };
            held = keys.clone();
            match action {
                Action::None => {}
                Action::Redraw => menu_drawn = false,
                Action::Invite(mac) => {
                    zakuro_core::services::uds::invite(&mut system, mac);
                    menu_drawn = false;
                }
                Action::Kick(mac) => {
                    zakuro_core::services::uds::kick(&mut system, mac);
                    menu_drawn = false;
                }
                Action::Join(host) => {
                    joined = zakuro_core::services::dlp::sessions(&system).into_iter().find(|session| session.host == host);
                    zakuro_core::services::dlp::join(&mut system, host);
                    menu_drawn = false;
                }
                Action::Download(host) => {
                    let session = zakuro_core::services::dlp::sessions(&system).into_iter().find(|session| session.host == host);
                    let address = zakuro_core::services::uds::found(&system).into_iter().find(|found| found.mac == host).map(|found| found.address);
                    if let (Some(session), Some(address)) = (session, address) {
                        let receiver = download_play::fetch(address, session.child, child_of(session.child), false);
                        (fetching, fetch) = (Some((session, address, receiver)), menu::Fetch::Asking);
                    } else {
                        menu.say("Can't reach the host");
                    }
                    menu_drawn = false;
                }
                Action::Accept => {
                    if let (Some((session, address, receiver)), menu::Fetch::Offer(size)) = (&mut fetching, fetch) {
                        (*receiver, fetch) = (download_play::fetch(*address, session.child, child_of(session.child), true), menu::Fetch::Getting(0, size));
                    }
                    menu_drawn = false;
                }
                Action::Leave => {
                    joined = None;
                    (fetching, fetch) = (None, menu::Fetch::None);
                    download_play::sweep(&folders, &recompiled);
                    zakuro_core::services::dlp::search(&mut system);
                    menu_drawn = false;
                }
                Action::Changed => {
                    filters::apply(&settings.screens.filter);
                    apply_options(&mut system, &game, &profile, &base_drops);
                    let advanced = Advanced::of(&game, &profile);
                    (most_skipped, shown_only, unlock) = (fixed_skip.unwrap_or(advanced.frame_skip), advanced.shown_only, advanced.unlock_frame_rate);
                    if pacing::rate(game.frame_cap(&settings), settings.interpolation) != rate {
                        rate = pacing::rate(game.frame_cap(&settings), settings.interpolation);
                        if let Some(Ok(code)) = system.title.as_ref().map(|title| title.code()) {
                            cheats::lock().found(&shipped, &[], &code, rate);
                        }
                    }
                    apply_power(game.power(&settings), settings.game_threads_first);
                    if let Some(coins) = settings.play_coins {
                        system.config.play_coins = coins;
                        zakuro_core::services::fs::set_play_coins(&data, coins);
                    }
                    combos = input::Combos::of(&settings, input::osh_pb());
                    amiibo::apply(&mut system);
                    menu_drawn = false;
                }
                Action::Resume => {
                    zakuro_core::services::uds::configure(&mut system, wireless(&mut settings, &settings_path, &title, title_id));
                    settings::save(&settings_path, &settings);
                    settings.keep_screens(&mut game);
                    settings::save(&game_path, &game);
                    (overlay, status, next) = (None, None, Instant::now());
                    typing_drawn = false;
                }
                Action::SaveState => {
                    let slot = if by_host { host::slot() } else { menu.slot() };
                    match save_state(&mut system, &state_path(&data, slot)) {
                        Ok(()) if by_host => host::event(host::SAVED, slot as i32, ""),
                        Err(error) if by_host => host::event(host::SAID, 0, &error),
                        Ok(()) => {
                            menu.say("State saved");
                            menu.set_slots(saved_slots(&data));
                        }
                        Err(error) => menu.say(Box::leak(error.into_boxed_str())),
                    }
                    menu_drawn = false;
                }
                Action::LoadState => match load_state(&mut system, &state_path(&data, if by_host { host::slot() } else { menu.slot() })) {
                    Ok(()) => {
                        if by_host {
                            host::event(host::LOADED, host::slot() as i32, "");
                        } else {
                            (menu.open, note) = (false, Some(("State loaded", Instant::now())));
                        }
                        (overlay, status, next, state_loaded) = (None, None, Instant::now(), true);
                        (counted_transfers, counted_top, counted_bottom, counted_shown) = (system.transfers(), system.top_pictures(), system.bottom_pictures(), system.shown());
                    }
                    Err(error) if by_host => host::event(host::SAID, 0, &error),
                    Err(error) => {
                        menu.say(Box::leak(error.into_boxed_str()));
                        menu_drawn = false;
                    }
                },
                Action::Reset => {
                    exit_code = RESET;
                    break;
                }
                Action::EditControls => {
                    settings::save(&settings_path, &settings);
                    (overlay, status) = (None, None);
                    controls.start_editing();
                    continue;
                }
                Action::EditLayout => {
                    settings::save(&settings_path, &settings);
                    (overlay, status) = (None, None);
                    arranging = Some(layout::Editor::new(&settings));
                    continue;
                }
                Action::EditName => {
                    let request = zakuro_core::services::keyboard::Request {
                        hint: "Your name".into(),
                        text: settings.name.clone(),
                        max_length: 10,
                        buttons: vec!["Cancel".into(), "OK".into()],
                        valid: zakuro_core::services::keyboard::Valid::NotEmptyNotBlank,
                        ..Default::default()
                    };
                    (typing, typing_drawn, purpose) = (Some(keyboard::Keyboard::new(request, &keys, !fingers.is_empty())), false, Typing::Name);
                    continue;
                }
                Action::AddPlayer => {
                    let request = zakuro_core::services::keyboard::Request {
                        hint: "Player address".into(),
                        max_length: 64,
                        buttons: vec!["Cancel".into(), "OK".into()],
                        valid: zakuro_core::services::keyboard::Valid::NotEmptyNotBlank,
                        ..Default::default()
                    };
                    (typing, typing_drawn, purpose) = (Some(keyboard::Keyboard::new(request, &keys, !fingers.is_empty())), false, Typing::Player);
                    continue;
                }
                Action::RoomAddress | Action::RoomPassword => {
                    let address = matches!(action, Action::RoomAddress);
                    let request = zakuro_core::services::keyboard::Request {
                        hint: if address { "Room address" } else { "Room password" }.into(),
                        text: if address { settings.room_address.clone() } else { settings.room_password.clone() },
                        max_length: 64,
                        buttons: vec!["Cancel".into(), "OK".into()],
                        valid: if address { zakuro_core::services::keyboard::Valid::NotEmptyNotBlank } else { zakuro_core::services::keyboard::Valid::Anything },
                        ..Default::default()
                    };
                    (typing, typing_drawn, purpose) = (Some(keyboard::Keyboard::new(request, &keys, !fingers.is_empty())), false, if address { Typing::RoomAddress } else { Typing::RoomPassword });
                    continue;
                }
                Action::TypeCheats => {
                    (typing, typing_drawn, purpose) = (Some(cheats_keyboard(cheats::lock().draft(), &keys, !fingers.is_empty())), false, Typing::Cheats);
                    continue;
                }
                Action::Quit => break,
            }
            if download_play {
                use zakuro_core::services::dlp::{self, Download};
                system.run_frame();
                let state = dlp::download(&system);
                if let (Download::Begun(info), Some(session)) = (state, &joined) {
                    let next = zakuro_core::folders::id(session.child);
                    let data = folders.saves(&next);
                    match std::fs::create_dir_all(&data).and_then(|()| std::fs::write(data.join("wireless-reboot"), info)).and_then(|()| std::fs::write(std::path::Path::new(&path).join("next"), next)) {
                        Ok(()) => {
                            log::info!("Download Play starts the child of {}", session.title);
                            exit_code = NEXT;
                            break;
                        }
                        Err(error) => log::warn!("Download Play can't start the child: {error}"),
                    }
                }
                if state == Download::Lost {
                    if let Some(session) = joined.take() {
                        download_play::forget(&child_of(session.child));
                    }
                    dlp::search(&mut system);
                }
                let mut came = false;
                for said in fetching.iter().flat_map(|(_, _, receiver)| receiver.try_iter()) {
                    match said {
                        download_play::Fetched::Size(size) => fetch = menu::Fetch::Offer(size),
                        download_play::Fetched::Progress(done, size) => fetch = menu::Fetch::Getting(done, size),
                        download_play::Fetched::Done => came = true,
                        download_play::Fetched::Failed(why) => {
                            menu.say(why);
                            fetch = menu::Fetch::None;
                        }
                    }
                }
                if came || fetch == menu::Fetch::None {
                    if let Some((session, _, _)) = fetching.take().filter(|_| came) {
                        dlp::join(&mut system, session.host);
                        joined = Some(session);
                    }
                    fetch = menu::Fetch::None;
                }
                let sessions = dlp::sessions(&system).into_iter().map(|session| {
                    let built = child_of(session.child).built();
                    (session, built)
                });
                let shown = joined.as_ref().or(fetching.as_ref().map(|(session, _, _)| session)).map_or("", |session| session.title.as_str());
                menu_drawn &= !menu::set_download(state, sessions.collect(), shown, fetch);
            }
            if menu.open && wireless_checked.elapsed() >= Duration::from_secs(1) {
                wireless_checked = Instant::now();
                zakuro_core::services::uds::listen(&mut system);
                menu_drawn &= !menu::set_wireless(zakuro_core::services::uds::activity(&system), zakuro_core::services::uds::found(&system), zakuro_core::services::uds::room(&system), zakuro_core::services::uds::room_status(&system), &settings);
            }
            if menu.open && !download_play && !zakuro_core::services::uds::room(&system).is_empty() {
                if host::holding() {
                    menu_shown = None;
                } else if !menu_drawn || menu_shown.is_none() {
                    let mut canvas = Canvas::new(&font, PANEL);
                    menu::set_wireless(zakuro_core::services::uds::activity(&system), zakuro_core::services::uds::found(&system), zakuro_core::services::uds::room(&system), zakuro_core::services::uds::room_status(&system), &settings);
                    menu.draw(&mut canvas, &settings, &game, &profile, &title);
                    (menu_shown, menu_drawn) = (Some(Arc::new(canvas.finish())), true);
                }
            } else if menu.open {
                if menu_shown.take().is_some() {
                    menu_drawn = false;
                }
                let drawn_controls = controls_overlay.as_ref().map(|overlay| Arc::as_ptr(overlay) as usize);
                if host::holding() && held_picture_at.elapsed() >= HELD_PICTURE_LASTS {
                    menu_drawn = false;
                }
                if !menu_drawn || drawn_controls != menu_controls {
                    if host::holding() {
                        (overlay, held_picture_at) = (None, Instant::now());
                    } else if !menu_drawn {
                        let mut canvas = Canvas::new(&font, PANEL);
                        menu::set_wireless(zakuro_core::services::uds::activity(&system), zakuro_core::services::uds::found(&system), zakuro_core::services::uds::room(&system), zakuro_core::services::uds::room_status(&system), &settings);
                        menu.draw(&mut canvas, &settings, &game, &profile, &title);
                        overlay = Some(Arc::new(canvas.finish()));
                    }
                    system.present_panel(layout::shown(&settings), None, overlays(&overlay, &controls_overlay), settings.smooth, None);
                    (menu_drawn, menu_controls) = (true, drawn_controls);
                }
                std::thread::sleep(frame);
                continue;
            }
        }

        let shortcuts = if menu.open { Vec::new() } else { shortcuts };
        if shortcuts.contains(&Shortcut::Quit) {
            break;
        }
        for shortcut in shortcuts {
            match shortcut {
                Shortcut::Swap | Shortcut::Layout => note = rearrange(shortcut, &mut settings).map(|said| (said, Instant::now())).or(note),
                Shortcut::OneScreen => settings.screens.layout = if settings.screens.layout == Layout::TopOnly { Layout::BigTop } else { Layout::TopOnly },
                Shortcut::Dpad => {
                    let (dpad, said) = match settings.dpad {
                        Dpad::Dpad => (Dpad::CirclePad, "D-pad: circle pad"),
                        Dpad::CirclePad => (Dpad::Touch, "D-pad: touch cursor"),
                        Dpad::Touch => (Dpad::Dpad, "D-pad: d-pad"),
                    };
                    (settings.dpad, note) = (dpad, Some((said, Instant::now())));
                }
                Shortcut::RightStick => {
                    let (right_stick, said) = match settings.right_stick {
                        RightStick::CStick => (RightStick::Cursor, "Right stick: touch cursor"),
                        _ => (RightStick::CStick, "Right stick: C-stick"),
                    };
                    (settings.right_stick, note) = (right_stick, Some((said, Instant::now())));
                }
                Shortcut::Fps => settings.show_fps = !settings.show_fps,
                Shortcut::FastForward => {
                    fast = match fast {
                        Some(_) => None,
                        None => Some((Instant::now(), pacing::Skipping::default())),
                    };
                    let said = match (fast.is_some(), pacing::fast_speed(settings.fast_forward)) {
                        (false, _) => "Fast forward: off",
                        (true, None) => "Fast forward: unlimited",
                        (true, Some(speed)) if speed >= 4.0 => "Fast forward: 4x",
                        (true, Some(speed)) if speed >= 3.0 => "Fast forward: 3x",
                        (true, Some(_)) => "Fast forward: 2x",
                    };
                    (note, next) = (Some((said, Instant::now())), Instant::now());
                    if let Some(hint) = &hint {
                        hint.aim(match (fast.is_some(), pacing::fast_speed(settings.fast_forward)) {
                            (false, _) => frame,
                            (true, Some(speed)) => frame.div_f64(speed),
                            (true, None) => Duration::from_millis(1),
                        });
                    }
                }
                Shortcut::Menu | Shortcut::Quit => {}
            }
        }
        held = keys.clone();

        if host::speed() != host_speed {
            host_speed = host::speed();
            (fast, next) = (host_speed.map(|_| (Instant::now(), pacing::Skipping::default())), Instant::now());
            if let Some(hint) = &hint {
                hint.aim(match host_speed {
                    None => frame,
                    Some(Some(speed)) => frame.div_f64(speed),
                    Some(None) => Duration::from_millis(1),
                });
            }
        }
        let follows = cheats::lock().follows_rate();
        let wanted = host_speed.is_none() && (unlock || follows || to_cap_on.is_some()) && pacing::to_cap(game.frame_cap(&settings), settings.interpolation);
        if wanted && frame_number.is_multiple_of(60) {
            to_cap_speed.window(frame_number, system.top_pictures(), game.frame_cap(&settings));
        }
        let aim = if follows { game.frame_cap(&settings) as f64 / 60.0 } else { to_cap_speed.speed };
        let to_cap = Some(aim).filter(|&aim| wanted && aim > 1.0);
        if to_cap != pinned {
            if to_cap.is_some() != pinned.is_some() {
                fast = (to_cap.is_some() || host_speed.is_some()).then(|| (Instant::now(), pacing::Skipping::default()));
            }
            pinned = to_cap;
            if vblanks_only {
                vblank_rate = to_cap.unwrap_or(1.0);
                system.set_vblanks(60.0 * vblank_rate);
            }
        }
        let speed = fast.as_ref().map(|_| host_speed.unwrap_or_else(|| to_cap.or(pacing::fast_speed(settings.fast_forward))));
        let pace = match speed {
            Some(Some(speed)) => frame.div_f64(speed),
            Some(None) => Duration::ZERO,
            None => frame,
        };
        let screen_period = zakuro_gpu::panel_hz().filter(|_| lock_state.1 > 0).map(|hz| Duration::from_secs_f64(f64::from(lock_state.1) / hz));
        let behind_the_screen = screen_period.filter(|_| screen_holds).map(|period| screen_clock.is_behind(Instant::now(), period));
        let behind = match probe.as_mut() {
            Some(probe) => probe.behind(),
            None if behind_the_screen.is_some() => behind_the_screen == Some(true),
            None => speed != Some(None) && Instant::now() > next + pace / 2,
        };
        let waited = waits();
        let waited_for_gpu = waited.saturating_sub(waited_before);
        let took = waited_at.elapsed().as_micros() as u64;
        gpu_load.tick(Duration::from_micros(took), Duration::from_micros(waited_for_gpu), held_by_screen, screen_period);
        let gpu_share = gpu_load.share();
        let times = &mut frame_times[usize::from(skipped > 0)];
        *times = (times.0 + 1, times.1 + took, times.2 + waited_for_gpu);
        (waited_before, waited_at) = (waited, Instant::now());
        if frame_number.is_multiple_of(300) {
            let times = std::mem::take(&mut frame_times);
            if times[1].0 > 0 {
                let [drawn, left_out] = times.map(|(frames, micros, waited)| format!("{frames} at {:.1} ms, {:.0}% waiting on the GPU", micros as f64 / 1000.0 / frames.max(1) as f64, waited as f64 * 100.0 / micros.max(1) as f64));
                log::info!("frames drawn {drawn}; skipped {left_out}");
            }
        }
        let skipping_helps = probe.is_some() || !async_gpu || gpu_share >= 0.15;
        let skip = behind && skipping_helps && skipped < most_skipped;
        skipped = if skip { skipped + 1 } else { 0 };
        if zakuro_gpu::compiling() > 0 || zakuro_gpu::preparing().1 > 0 {
            counts_from = counts_from.max(frame_number + 120);
        }
        if skip {
            if smaller_at.is_none() && probe.is_none() && frame_number >= counts_from && last_skip >= counts_from && frame_number < last_skip + 120 && gpu_share >= 0.2 {
                smaller_for = if frame_number < bigger_at + 600 { (smaller_for * 2).min(SMALLER_FRAMES * 8) } else { SMALLER_FRAMES };
                zakuro_gpu::smaller(true);
                (smaller_at, counts_from) = (Some(frame_number), frame_number + 180);
            }
            last_skip = frame_number;
        }
        if smaller_at.is_some_and(|at| frame_number >= at + smaller_for) {
            zakuro_gpu::smaller(false);
            (smaller_at, bigger_at, counts_from) = (None, frame_number, frame_number + 180);
        }
        let shown = fixed_cap.unwrap_or_else(|| pacing::shown(game.frame_cap(&settings), zakuro_gpu::refresh_rate()));
        let interpolating = (settings.interpolation || shown > 60.0) && frame_number > last_skip + 60 && fast.is_none();
        let every = match speed {
            None => pacing::every(shown),
            Some(speed) => pacing::fast_every(speed.map_or(1.0 / fast_frame, |speed| 60.0 * speed), shown),
        };
        let filling = interpolating && shown < 60.0;
        let unshown = shown_only && as_played && frame_number + 1 < presented + every;
        if save_at == Some(frame_number) {
            if let Err(error) = save_state(&mut system, &state_path(&data, 0)) {
                log::warn!("state: {error}");
            }
        }
        if load_at == Some(frame_number) {
            match load_state(&mut system, &state_path(&data, 0)) {
                Ok(()) => {
                    (next, state_loaded) = (Instant::now(), true);
                    (counted_transfers, counted_top, counted_bottom, counted_shown) = (system.transfers(), system.top_pictures(), system.bottom_pictures(), system.shown());
                }
                Err(error) => log::warn!("state: {error}"),
            }
        }
        system.skip_frames(skip, unshown, most_skipped);
        let now = Instant::now();
        if !played_on || std::mem::take(&mut state_loaded) {
            display_lock.restart(now, pacing::LOCK_GRACE);
        }
        in_play = true;
        let conditions = pacing::LockConditions {
            follows_screen: game.follows_screen(&settings),
            plain_speed: fast.is_none(),
            in_room: !zakuro_core::services::uds::room(&system).is_empty(),
            probing: probe.is_some(),
            shown,
        };
        let panel_hz = zakuro_gpu::panel_hz();
        let plan = display_lock.tick(&LockInput {
            now,
            allowed: conditions.allow_lock(),
            panel_hz,
            console_hz: pacing::CONSOLE_HZ,
            engine_tick_hz: pacing::ENGINE_HZ,
            emulated: console_frame,
            skipped: skip,
            can_deepen: false,
        });
        zakuro_gpu::set_presents(plan.presents);
        sound::set_pace(plan.sound_pace);
        lock_asks = match plan.ask_hz {
            _ if !game.follows_screen(&settings) => 0.0,
            Some(hz) => pacing::refresh_to_ask(hz, OFFERED_REFRESH_RATES.get().map_or(&[], Vec::as_slice), settings::strong()),
            None => lock_asks,
        };
        zakuro_gpu::ask_frame_rate(if shown > 60.0 { shown.max(lock_asks) } else { lock_asks });
        if std::mem::replace(&mut lock_state, (plan.step, plan.presents)) != lock_state {
            log::info!("follow the screen: {}, {} presents, {:.2} Hz", plan.step, plan.presents, panel_hz.unwrap_or(0.0));
            if let Some(hint) = hint.as_ref().filter(|_| fast.is_none()) {
                hint.aim(panel_hz.filter(|_| plan.presents > 0).map_or(console_frame, |hz| Duration::from_secs_f64(f64::from(plan.presents) / hz)));
            }
        }
        if std::mem::replace(&mut screen_holds, zakuro_gpu::screen_holds_the_game()) != screen_holds {
            next = if screen_holds { pacing::furthest_behind_the_screen(now, plan.ceiling) } else { now };
            screen_clock = pacing::ScreenClock::default();
        }
        let pace = if screen_holds { plan.ceiling } else { pace };
        system.frame_due = if fast.is_some() { None } else if paced && !screen_holds { Some(next) } else { Some(now) };
        let game_keys = hotkeys.for_game(&keys);
        let ((buttons, circle_x, circle_y), (c_stick_x, c_stick_y)) = if hotkeys.holding() {
            Default::default()
        } else {
            (input::controls(&game_keys, &axes, &settings, &game.buttons), input::c_stick(&game_keys, &axes, &settings, &game.buttons))
        };
        let step = input::cursor_step(settings.touch_speed);
        let (across, down) = input::cursor_move(&keys, &axes, &settings);
        let was = cursor;
        cursor[0] = (cursor[0] + across * step).clamp(0.0, 319.0);
        cursor[1] = (cursor[1] + down * step).clamp(0.0, 239.0);
        let mut touching = input::touching(&game_keys, &settings, &game.buttons);
        let mut touchpad_cursor = false;
        if touchpad_mode != Mode::Off && !menu.open && !ours && !host::holding() && typing.is_none() && leaving.is_none() {
            touchpad.set(touchpad_mode);
            if let Some(sample) = touchpad.sample() {
                touchpad_cursor = sample.show_cursor;
                touching |= sample.apply(!fingers.is_empty() || second_touch.is_some(), &mut cursor).is_some();
            }
        }
        if cursor != was {
            cursor_moved = Some(Instant::now());
        }
        let bottom_alone = zakuro_gpu::second_window() && !settings.screens.swapped;
        if let Some((across, down)) = second_touch.filter(|_| bottom_alone) {
            cursor = [(across * 320.0).clamp(0.0, 319.0), (down * 240.0).clamp(0.0, 239.0)];
            touching = true;
        }
        if let Some((x, y)) = screen_touch.filter(|_| !bottom_alone) {
            if let Some([left, top, width, height]) = layout::shown(&settings)[1] {
                let (across, down) = ((x - left as f32) / width as f32, (y - top as f32) / height as f32);
                if (0.0..1.0).contains(&across) && (0.0..1.0).contains(&down) {
                    cursor = [across * 320.0, down * 240.0];
                    touching = true;
                }
            }
        }
        let input = if menu.open || leaving.is_some() {
            InputState::default()
        } else if probe.is_some() && script.is_empty() {
            InputState { buttons: probe::Probe::buttons(console as u64), ..Default::default() }
        } else if script.is_empty() {
            host::merge(InputState { buttons, circle_x, circle_y, c_stick_x, c_stick_y, touch: touching.then_some((cursor[0] as u16, cursor[1] as u16)), tilt, motion: motion.filter(|_| tilt == (0.0, 0.0)), blow: !hotkeys.holding() && input::blowing(&game_keys, &settings, &game.buttons) })
        } else {
            scripted_input(&script, console as u64)
        };
        let pad = input.buttons.bits();
        console += 1.0 / vblank_rate;
        system.set_input(input);
        let switched = cheats::lock().changed_code();
        if let Some(mut now) = switched {
            let code = cheats::lock().code.clone();
            let (note, done) = change_code(&mut system, &mut now, &code, false);
            mods_note = if done { note } else { Some(MODS_NOTE) };
        }
        cheats::run(&mut system.cheat_space(), pad);
        if let Some((from, frames)) = host_profile {
            if frame_number == from {
                profiler::start();
            } else if frame_number == from + frames {
                profiler::dump(&std::env::temp_dir().join("zakuro-host-profile.txt"));
            }
        }
        if let Some(probe) = probe.as_mut() {
            probe.ran(skip);
            if frame_number.is_multiple_of(10) {
                probe.watch(&mut system);
            }
            if looks {
                probe.look(&mut system);
            }
            if shots.contains(&frame_number) {
                probe.shoot(&mut system, frame_number);
            }
        } else if shots.contains(&frame_number) {
            for (screen, name) in [(zakuro_common::Screen::Top, "top"), (zakuro_common::Screen::Bottom, "bottom")] {
                let (pixels, width, height) = system.read_screen_scaled(screen);
                let mut ppm = format!("P6\n{width} {height}\n255\n").into_bytes();
                ppm.extend(pixels.as_chunks::<4>().0.iter().flat_map(|pixel| &pixel[..3]));
                let _ = std::fs::write(std::env::temp_dir().join(format!("zakuro-{name}-{frame_number}.ppm")), ppm);
            }
        }
        frame_number += 1;

        match system.run_frame() {
            FrameOutcome::Completed => {}
            outcome => {
                log::info!("the title stopped, {outcome:?}");
                stopped = Some(outcome);
                break;
            }
        }
        if let Some(request) = system.keyboard_request().filter(|_| typing.is_none()) {
            if probe.is_some() {
                let confirm = request.buttons.len().saturating_sub(1);
                system.answer_keyboard("Zakuro", confirm);
            } else {
                keys.extend(host::keys());
                (typing, typing_drawn, purpose) = (Some(keyboard::Keyboard::new(request.clone(), &keys, !fingers.is_empty())), false, Typing::Game);
            }
        }
        let audio = system.take_audio();
        let kept = pinned.is_some() && vblanks_only || fast.as_mut().is_none_or(|(since, skipping)| skipping.keep(since.elapsed().as_secs_f64()));
        if !audio.is_empty() && probe.is_none() && kept && !host::muted() {
            let _ = sound.send(audio);
        }
        ran += 1;

        counted += 1;
        if counted == 300 {
            let speed = 300.0 / 60.0 / since.elapsed().as_secs_f64() * 100.0;
            let (transfers, top, bottom, shown) = (system.transfers(), system.top_pictures(), system.bottom_pictures(), system.shown());
            let (read_us, read_bytes) = zakuro_core::services::fs::rom_reads();
            let (held_pictures, (audio_low_ms, audio_high_ms)) = (zakuro_gpu::take_held(), sound::take_fill());
            log::info!(
                "speed {speed:.0}%, rendered {rendered} of 300 frames, {} transfers, {} top pictures, {} bottom, rom {}ms/{}KiB, {} shown, {} lock={} presents={} panel_hz={:.3} repeated={} dropped={} sound_pace={:.5} audio_low_ms={audio_low_ms:.0} audio_high_ms={audio_high_ms:.0} {}",
                transfers - counted_transfers,
                top - counted_top,
                bottom - counted_bottom,
                read_us / 1000,
                read_bytes / 1024,
                shown - counted_shown,
                busy.report(),
                plan.step,
                plan.presents.max(1),
                panel_hz.unwrap_or(0.0),
                held_pictures.repeated,
                held_pictures.dropped,
                plan.sound_pace,
                compiles.take_fields()
            );
            (counted_transfers, counted_top, counted_bottom, counted_shown) = (transfers, top, bottom, shown);
            let faults = zakuro_core::memory::fastmem::FAULTS.load(std::sync::atomic::Ordering::Relaxed);
            if faults != counted_faults {
                let faulted = &zakuro_core::memory::fastmem::FAULTED;
                let pages = &faulted[counted_faults.min(faulted.len())..faults.min(faulted.len())];
                let pages: Vec<String> = pages.iter().map(|page| format!("{:08X}", page.load(std::sync::atomic::Ordering::Relaxed))).collect();
                log::warn!("the game touched {faults} pages with nothing mapped so far, each given a blank page{}", if pages.is_empty() { String::new() } else { format!(": {}", pages.join(" ")) });
                counted_faults = faults;
            }
            (counted, rendered, since) = (0, 0, Instant::now());
            logs += 1;
            if logs.is_multiple_of(3) {
                read_ahead.save();
            }
        }
        if !skip {
            rendered += 1;
        }
        let mut slept = Duration::ZERO;
        let per_frame = if plan.presents > 0 { (shown / 60.0).min(f64::from(plan.presents)) } else { shown / 60.0 };
        let pictures = pacing::TickPictures {
            frame: frame_number,
            presented,
            every,
            per_frame: if interpolating { per_frame } else { 1.0 },
            filling,
            skip,
            waiting,
            screen_holds,
        };
        let showing = pictures.showing();
        if showing == pacing::Showing::SameAgain {
            system.present_again();
        }
        if let pacing::Showing::Pictures(presents) = showing {
            if pictures.due() {
                (presented, waiting) = (frame_number, false);
            }
            for at in presents {
                if at > 0.0 && paced && !screen_holds {
                    let (due, now) = (next + frame.mul_f64(at), Instant::now());
                    if due > now {
                        std::thread::sleep(due - now);
                        slept += due - now;
                    } else if now - due > frame.div_f64(per_frame) {
                        continue;
                    }
                }
                fps += 1;
                let second = fps_since.elapsed() >= Duration::from_secs(1);
                if second {
                    last_speed = (ran as f64 * 100.0 / 60.0 / vblank_rate / fps_since.elapsed().as_secs_f64()).round() as u32;
                    (last_fps, fps, fps_since, ran) = (fps, 0, Instant::now(), 0);
                    let crashed = (settings::crashed() == settings::Crashed::LastTime && settings.renderer != Some(settings::Renderer::Vulkan)).then_some(settings::CRASHED_NOTE);
                    if zakuro_core::services::host_archive::storage_full() {
                        note = Some(("Storage full, game not saved", Instant::now() + Duration::from_secs(4)));
                    } else if let Some(said) = zakuro_gpu::vulkan_note().or(crashed).filter(|_| !vulkan_said) {
                        (note, vulkan_said) = (Some((said, Instant::now() + Duration::from_secs(4))), true);
                    } else if let Some(said) = mods_note.filter(|_| note.is_none_or(|(_, at)| at.elapsed() >= Duration::from_secs(2))) {
                        (note, mods_note) = (Some((said, Instant::now() + Duration::from_secs(4))), None);
                    }
                }
                if second {
                    hosting.update(&system, &folders);
                    for invite in zakuro_core::services::uds::invites(&mut system) {
                        let name = if invite.name.is_empty() { "A player" } else { &invite.name };
                        invited = Some((format!("{name} has invited you to play {}", invite.game), Instant::now() + Duration::from_secs(6)));
                    }
                }
                let said = invited.as_ref().filter(|(_, at)| at.elapsed() < Duration::from_secs(2)).map(|(said, _)| said.as_str());
                let said = said.or(note.filter(|(_, at)| at.elapsed() < Duration::from_secs(2)).map(|(said, _)| said));
                if host::in_front() {
                    told.said(said);
                }
                if second || said != status.as_ref().and_then(|status: &Status| status.note.as_deref()) || saving != status.as_ref().is_some_and(|status| status.saving) {
                    let building = zakuro_gpu::compiling();
                    building_since = if building > 0 { building_since.or(Some(Instant::now())) } else { None };
                    let building = building_since.filter(|since| since.elapsed() >= Duration::from_secs(1)).map(|_| (building, zakuro_gpu::compiling_stand_ins()));
                    if second && host::in_front() {
                        told.status(last_fps, last_speed, building.map_or(0, |(building, _)| building), saving);
                    }
                    let speed = (fast.is_some() || !(97..=103).contains(&last_speed)).then_some(last_speed);
                    let now = if host::in_front() { None } else { Status::now(&settings, last_fps, speed, said, building, saving) };
                    if now != status {
                        overlay = now.as_ref().map(|now| {
                            let mut canvas = Canvas::new(&font, PANEL);
                            now.draw(&mut canvas, PANEL);
                            Arc::new(canvas.finish())
                        });
                        status = now;
                    }
                }
                let areas = layout::shown(&settings);
                host::bottom_at(areas[1].filter(|_| !zakuro_gpu::second_window() || settings.screens.swapped));
                let two_screens = zakuro_gpu::stacked() || zakuro_gpu::second_window();
                let cursor_shown = match settings.cursor {
                    Cursor::Shown => true,
                    Cursor::Hidden => false,
                    Cursor::Auto => touchpad_cursor || !two_screens || cursor_moved.is_some_and(|moved| moved.elapsed() < Duration::from_secs(2)),
                };
                let pointer = areas[1].filter(|_| cursor_shown).map(|[x, y, width, height]| (x + (cursor[0] * width as f32 / 320.0) as i32, y + (cursor[1] * height as f32 / 240.0) as i32));
                let timing = interpolating.then(|| zakuro_gpu::Timing { at: frame_number as f64 + at, step: if per_frame > 1.0 { 1.0 / per_frame } else if filling { 1.0 } else { every as f64 } });
                let shown_over = if menu.open && menu_shown.is_some() { &menu_shown } else { &overlay };
                system.present_panel(areas, pointer, overlays(shown_over, &controls_overlay), settings.smooth, timing);
                filters::lasted();
                if starting.is_some_and(|before| zakuro_gpu::shown() > before) {
                    settings::started_in(&config_dir);
                    starting = None;
                }
            }
        } else if !skip && !unshown {
            waiting = true;
        }

        held_by_screen = Duration::from_micros(zakuro_core::SCREEN_WAITED.swap(0, std::sync::atomic::Ordering::Relaxed));
        slept += held_by_screen.min(began.elapsed().saturating_sub(slept));
        compiles.frame(zakuro_gpu::take_compile_work(), zakuro_gpu::waited_draws(), began.elapsed().saturating_sub(slept), frame);
        if let Some(limit) = slow {
            let took = (began.elapsed() - slept).as_secs_f64() * 1000.0;
            if took > limit {
                log::info!("slow frame {}: {took:.0} ms{}", frame_number - 1, if skip { ", skipped" } else { "" });
            }
        }
        if probe.as_ref().is_some_and(|probe| frame_number >= probe.frames) {
            break;
        }
        next += pace;
        if fast.is_some() {
            fast_frame += ((began.elapsed() - slept).as_secs_f64() - fast_frame) / 30.0;
        }
        if !paced {
            continue;
        }
        let timing = zakuro_gpu::panel_timing(game.follows_screen(&settings));
        frame = timing.map_or(console_frame, |(period, _)| period);
        if let Some((period, slack)) = timing {
            if let Some(slack) = slack.filter(|_| !behind && fast.is_none()) {
                next = pacing::nudged_to_mid_refresh(next, slack, period);
            }
        }
        let now = Instant::now();
        if let Some(hint) = &hint {
            hint.report(now - began - slept);
        }
        if next > now {
            std::thread::sleep(next - now);
        } else if screen_holds {
            next = next.max(pacing::furthest_behind_the_screen(now, pace));
        } else {
            let one_frame_after_a_stall = game.follows_screen(&settings) && !(skipping_helps && most_skipped > 0);
            next = now - pacing::still_behind(now - next, pace, one_frame_after_a_stall);
        }
    }
    touchpad.set(Mode::Off);
    read_ahead.finish();
    if exit_code != NEXT {
        zakuro_core::services::uds::configure(&mut system, None);
    }
    if profiler::running() {
        profiler::dump(&std::env::temp_dir().join("zakuro-host-profile.txt"));
    }
    if starting.is_some() {
        settings::started_in(&config_dir);
    }
    let leave_copies = || {
        if download_play && exit_code != NEXT {
            download_play::sweep(&folders, &recompiled);
        } else if !download_play && exit_code != RESET {
            download_play::ended(&folders, title_id, &data, &recompiled);
        }
    };
    if let Some(probe) = probe {
        let code = probe.report(&mut system, &path, title_id, !profile.name.is_empty(), frame_number, stopped);
        system.stop_gpu();
        leave_copies();
        std::process::exit(if exit_code == NEXT { NEXT } else { code });
    }
    if settings.play_coins.is_some() {
        settings.play_coins = zakuro_core::services::fs::play_coins(&data).or(settings.play_coins);
    }
    filters::ended();
    game.flat = match zakuro_gpu::drew_in_perspective() {
        true => None,
        false if frame_number >= 18000 => Some(true),
        false => game.flat,
    };
    settings::save(&settings_path, &settings);
    settings.keep_screens(&mut game);
    settings::save(&game_path, &game);
    system.stop_gpu();
    zakuro_core::services::host_archive::settle(&data);
    leave_copies();
    if let Some(before) = BEFORE_EXIT.get() {
        before(exit_code);
    }
    exit_without_destructors(exit_code);
}

fn prepare_shaders(system: &mut System, font: &Font, settings: &Settings, pad: &Mutex<Pad>, from_scan: bool) {
    let (total, _) = zakuro_gpu::preparing();
    if total == 0 {
        return;
    }
    let started = Instant::now();
    let mut from: Option<(Duration, usize)> = None;
    let (mut held, mut touched) = {
        let pad = pad.lock().unwrap();
        (pad.keys.clone(), !pad.fingers.is_empty())
    };
    let mut skipped: Option<Instant> = None;
    let mut told = host::Told::default();
    loop {
        if host::asked_to_leave() {
            zakuro_gpu::skip_preparing();
            break;
        }
        let (total, left) = zakuro_gpu::preparing();
        let stand_ins = zakuro_gpu::compiling_stand_ins();
        match skipped {
            None if left == 0 => break,
            Some(at) if !holds_for_stand_ins(stand_ins.0, at.elapsed()) => break,
            _ => {}
        }
        let (keys, touching) = {
            let mut pad = pad.lock().unwrap();
            let keys: HashSet<u16> = pad.keys.union(&pad.let_go).copied().chain(host::keys()).collect();
            let touching = !pad.fingers.is_empty() || !pad.lifted.is_empty();
            pad.let_go.clear();
            pad.lifted.clear();
            (keys, touching)
        };
        let pressed = [B, START].into_iter().find(|key| keys.contains(key) && !held.contains(key));
        let tapped = touching && !touched;
        (held, touched) = (keys, touching);
        let out_of_time = prepare_limit(started.elapsed(), from_scan);
        if skipped.is_none() && (pressed.is_some() || tapped || out_of_time) {
            zakuro_gpu::skip_preparing();
            skipped = Some(Instant::now());
            let by = pressed.map_or(if tapped { "a tap" } else { "the time limit" }.to_owned(), |key| format!("key {key}"));
            log::info!("shaders skipped with {left} of {total} left, after {:.1} s, by {by}", started.elapsed().as_secs_f64());
            continue;
        }
        let elapsed = started.elapsed();
        let done = total - left;
        if from.is_none() && elapsed >= Duration::from_secs(3) {
            from = Some((elapsed, done));
        }
        let screen = (elapsed >= Duration::from_millis(250)).then(|| {
            let (done, total, remaining) = match skipped {
                None => (done, total, from.filter(|&(_, then)| done > then).map(|(at, then)| (elapsed - at).mul_f64(left as f64 / (done - then) as f64))),
                Some(_) => (stand_ins.1.saturating_sub(stand_ins.0), stand_ins.1, None),
            };
            if host::in_front() {
                told.preparing(done, total, remaining);
                return None;
            }
            let mut canvas = Canvas::new(font, PANEL);
            menu::preparing(&mut canvas, PANEL, done, total, remaining, skipped.is_some());
            Some(Arc::new(canvas.finish()))
        }).flatten();
        system.present_panel(layout::shown(settings), None, overlays(&screen, &None), settings.smooth, None);
        std::thread::sleep(Duration::from_millis(20));
    }
    told.prepared();
    match skipped {
        None => log::info!("prepared {} shaders in {:.1} s", zakuro_gpu::preparing().0, started.elapsed().as_secs_f64()),
        Some(at) => log::info!("waited {:.1} s for the stand-ins, {} still building", at.elapsed().as_secs_f64(), zakuro_gpu::compiling_stand_ins().0),
    }
}

const HELD_PICTURE_LASTS: Duration = Duration::from_millis(250);

fn left_with(action: &Action) -> Option<i32> {
    match action {
        Action::Quit => Some(0),
        Action::Reset => Some(RESET),
        _ => None,
    }
}

fn rearrange(shortcut: Shortcut, settings: &mut Settings) -> Option<&'static str> {
    match shortcut {
        Shortcut::Swap => settings.screens.swapped = !settings.screens.swapped,
        Shortcut::Layout => return Some(menu::next_layout(settings)),
        _ => {}
    }
    None
}

const PREPARE_SECONDS: u64 = 60;

fn prepare_limit(elapsed: Duration, first: bool) -> bool {
    first && elapsed >= Duration::from_secs(PREPARE_SECONDS)
}

fn late_for_shaders(core: Duration, budget: Duration, waited: Duration, shaded_on_cpu: bool) -> bool {
    core > budget && (waited >= core - budget || shaded_on_cpu)
}

struct CompileReport {
    work: [u64; 4],
    left_out: usize,
    late_frames: u32,
    seen_draws: [usize; 2],
}

impl CompileReport {
    fn new(seen_draws: [usize; 2]) -> CompileReport {
        CompileReport { work: [0; 4], left_out: 0, late_frames: 0, seen_draws }
    }

    fn frame(&mut self, work: [u64; 4], waited_draws: [usize; 2], core: Duration, budget: Duration) {
        let [_, _, waited_ns, _] = work;
        let [left_out, shaded_on_cpu] = std::array::from_fn(|kind| waited_draws[kind].saturating_sub(self.seen_draws[kind]));
        self.work = std::array::from_fn(|slot| self.work[slot] + work[slot]);
        self.left_out += left_out;
        self.late_frames += u32::from(late_for_shaders(core, budget, Duration::from_nanos(waited_ns), shaded_on_cpu > 0));
        self.seen_draws = waited_draws;
    }

    fn take_fields(&mut self) -> String {
        let done = std::mem::replace(self, CompileReport::new(self.seen_draws));
        let [programs, waited, waited_ns, stand_in_draws] = done.work;
        format!("compiles[programs={programs} waited={waited} waited_ms={:.1} stand_in_draws={stand_in_draws} left_out={} late_frames={}]", waited_ns as f64 / 1e6, done.left_out, done.late_frames)
    }
}

const STAND_INS_WAIT: Duration = Duration::from_secs(60);

fn holds_for_stand_ins(building: usize, since_skip: Duration) -> bool {
    building > 0 && since_skip < STAND_INS_WAIT
}

fn state_path(data: &std::path::Path, slot: usize) -> std::path::PathBuf {
    data.join(format!("state-{}.bin", slot + 1))
}

fn saved_slots(data: &std::path::Path) -> [Option<std::time::SystemTime>; menu::STATE_SLOTS] {
    std::array::from_fn(|slot| std::fs::metadata(state_path(data, slot)).and_then(|meta| meta.modified()).ok())
}

fn save_state(system: &mut System, path: &std::path::Path) -> Result<(), String> {
    use std::io::Write;
    let began = Instant::now();
    let state = system.save_state()?;
    let made = began.elapsed();
    let written = path.with_extension("bin.new");
    let wrote = std::fs::File::create(&written).and_then(|mut file| file.write_all(&state).and_then(|()| file.sync_all())).and_then(|()| std::fs::rename(&written, path));
    if let Err(error) = wrote {
        log::warn!("state: {} could not be written, {error}", path.display());
        let _ = std::fs::remove_file(&written);
        return Err("The state could not be written".into());
    }
    log::info!("state: saved at frame {}, {} KiB, made in {} ms, {} ms in all", system.frames, state.len() / 1024, made.as_millis(), began.elapsed().as_millis());
    Ok(())
}

fn load_state(system: &mut System, path: &std::path::Path) -> Result<(), String> {
    let began = Instant::now();
    let state = std::fs::read(path).map_err(|_| "No saved state".to_owned())?;
    let read = began.elapsed();
    system.load_state(&state)?;
    log::info!("state: loaded frame {}, {} KiB, read in {} ms, {} ms in all", system.frames, state.len() / 1024, read.as_millis(), began.elapsed().as_millis());
    Ok(())
}

fn overlays(overlay: &Option<Arc<Overlay>>, controls: &Option<Arc<Overlay>>) -> Vec<Arc<Overlay>> {
    overlay.iter().chain(controls).cloned().collect()
}

const STALE_CODE: i32 = 4;

pub static MENU_HOLDS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
pub static BEFORE_EXIT: std::sync::OnceLock<fn(i32)> = std::sync::OnceLock::new();

pub fn exit_without_destructors(code: i32) -> ! {
    // SAFETY: Android's RenderThread still runs here; exit() would destroy the mutexes it locks and abort.
    unsafe { libc::_exit(code) }
}

pub fn vulkan_driver(turnip: bool) -> (Option<PathBuf>, PathBuf) {
    let defaults = settings::Defaults::with_vulkan(turnip.then_some(settings::BUILT_IN), settings::crashed() != settings::Crashed::No);
    (settings::load::<Settings>(&settings::config_dir().join("settings.toml")).vulkan(defaults).flatten(), settings::drivers_dir())
}

pub static CLIPBOARD: std::sync::OnceLock<fn() -> Option<String>> = std::sync::OnceLock::new();
pub static OFFERED_REFRESH_RATES: std::sync::OnceLock<Vec<f32>> = std::sync::OnceLock::new();

pub static PICK_DRIVER: std::sync::OnceLock<fn() -> bool> = std::sync::OnceLock::new();

pub static WIRELESS: std::sync::OnceLock<fn(bool)> = std::sync::OnceLock::new();
pub use menu::{driver_picked, Picked};

#[derive(Clone, Copy, PartialEq)]
enum Typing {
    Game,
    Name,
    Player,
    RoomAddress,
    RoomPassword,
    Cheats,
    CheatName,
}

fn left_out(lines: Vec<String>) -> Option<&'static str> {
    for line in &lines {
        log::warn!("{line}. The game runs without it; if that's wrong, report it with this line.");
    }
    (!lines.is_empty()).then_some(LEFT_OUT_NOTE)
}

fn change_code(system: &mut System, now: &mut zakuro_core::mods::CodeMods, text: &std::ops::Range<u32>, starting: bool) -> (Option<&'static str>, bool) {
    let mut lines = Vec::new();
    match system.change_code(starting, |code| lines = now.apply(code, text)) {
        Ok(_) => (left_out(lines), true),
        Err(error) => {
            log::warn!("could not change the game's code, {error}");
            (left_out(lines), false)
        }
    }
}

fn cheats_keyboard(text: String, keys: &HashSet<u16>, touching: bool) -> keyboard::Keyboard {
    let request = zakuro_core::services::keyboard::Request {
        hint: "Cheat codes".into(),
        text,
        max_length: 1 << 16,
        buttons: vec!["Cancel".into(), "OK".into()],
        valid: zakuro_core::services::keyboard::Valid::NotEmptyNotBlank,
        ..Default::default()
    };
    keyboard::Keyboard::lines(request, keys, touching, CLIPBOARD.get().is_some() || zakuro_gpu::clipboard())
}

fn cheat_name_keyboard(keys: &HashSet<u16>, touching: bool) -> keyboard::Keyboard {
    let cheats = cheats::lock();
    let request = zakuro_core::services::keyboard::Request {
        hint: format!("Cheat name (blank: {})", cheats.free_name()),
        max_length: 80,
        buttons: vec!["Back".into(), "OK".into()],
        ..Default::default()
    };
    keyboard::Keyboard::new(request, keys, touching).taking_none_of(cheats.names())
}

#[cfg(test)]
mod tests {
    use super::*;

    extern "C" fn abort_as_a_destroyed_mutex_does() {
        std::process::abort();
    }

    #[test]
    fn the_game_process_ends_without_running_destructors() {
        const CHILD: &str = "POCKET_NATIVE_TEST_EXIT_CHILD";
        if std::env::var_os(CHILD).is_some() {
            assert_eq!(unsafe { libc::atexit(abort_as_a_destroyed_mutex_does) }, 0);
            exit_without_destructors(7);
        }
        let ended = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "tests::the_game_process_ends_without_running_destructors"])
            .env(CHILD, "1")
            .status()
            .unwrap();
        assert_eq!(ended.code(), Some(7), "{ended}");
    }

    #[test]
    fn a_skip_waits_for_the_stand_ins_but_not_for_good() {
        assert!(holds_for_stand_ins(8, Duration::ZERO));
        assert!(holds_for_stand_ins(1, STAND_INS_WAIT - Duration::from_millis(1)));
        assert!(!holds_for_stand_ins(0, Duration::ZERO), "built, the game starts");
        assert!(!holds_for_stand_ins(8, STAND_INS_WAIT), "never hangs");
    }

    #[test]
    fn preparing_from_a_scan_ends_at_the_limit_and_other_preparing_does_not() {
        let limit = Duration::from_secs(PREPARE_SECONDS);
        assert!(!prepare_limit(limit - Duration::from_millis(1), true));
        assert!(prepare_limit(limit, true));
        assert!(!prepare_limit(limit * 100, false));
    }

    #[test]
    fn a_frame_is_late_for_shaders_only_when_they_explain_the_overrun() {
        let ms = Duration::from_millis;
        assert!(!late_for_shaders(ms(30), ms(16), ms(0), false));
        assert!(!late_for_shaders(ms(30), ms(16), ms(13), false));
        assert!(late_for_shaders(ms(30), ms(16), ms(14), false));
        assert!(late_for_shaders(ms(30), ms(16), ms(0), true));
        assert!(!late_for_shaders(ms(16), ms(16), ms(16), true));
    }

    #[test]
    fn the_compile_fields_cover_one_window() {
        let ms = Duration::from_millis;
        let mut report = CompileReport::new([5, 7]);
        report.frame([2, 1, 20_000_000, 3], [6, 7], ms(30), ms(16));
        report.frame([1, 0, 0, 4], [8, 9], ms(17), ms(16));
        report.frame([0; 4], [8, 9], ms(40), ms(16));
        assert_eq!(report.take_fields(), "compiles[programs=3 waited=1 waited_ms=20.0 stand_in_draws=7 left_out=3 late_frames=2]");
        report.frame([0; 4], [8, 9], ms(10), ms(16));
        assert_eq!(report.take_fields(), "compiles[programs=0 waited=0 waited_ms=0.0 stand_in_draws=0 left_out=0 late_frames=0]");
    }
}
