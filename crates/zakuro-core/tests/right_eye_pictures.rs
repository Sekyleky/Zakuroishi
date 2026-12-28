use std::sync::Arc;
use zakuro_common::Screen;
use zakuro_core::services::hid::{InputState, PadState};
use zakuro_core::{loader, Config, FrameOutcome, System};
use zakuro_gpu::SharedDevice;

fn number(name: &str, default: u64) -> u64 {
    std::env::var(name).ok().and_then(|value| value.parse().ok()).unwrap_or(default)
}

fn temporary_saves(name: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!("zakuro-right-eye-{}-{name}", std::process::id()))
}

fn load(game: &std::path::Path, skip: bool, name: &str, device: Option<&Arc<SharedDevice>>) -> System {
    let saves = match std::env::var_os("ZAKURO_PICTURE_SAVES") {
        Some(kept) => std::path::Path::new(&kept).join(name),
        None => {
            let _ = std::fs::remove_dir_all(temporary_saves(name));
            temporary_saves(name)
        }
    };
    let config = Config {
        data_dir: Some(saves),
        clock: Some(1_700_000_000_000),
        hardware_renderer: device.is_some(),
        device: device.cloned(),
        ..Config::default()
    };
    let mut system = loader::load(game, config).expect("the game loads");
    system.gpu.skip_unseen_right_eye = skip;
    system.gpu.right_eye_shown = false;
    system.gpu.follow_right_eye_copies(number("ZAKURO_PICTURE_FOLLOW", 1) != 0);
    system
}

fn input(frame: u64) -> InputState {
    const BUTTONS: [PadState; 4] = [PadState::A, PadState::START, PadState::A, PadState::CIRCLE_RIGHT];
    let press = frame / 40;
    if frame % 40 >= 6 {
        return InputState::default();
    }
    InputState {
        buttons: BUTTONS[press as usize % BUTTONS.len()],
        touch: (press % 3 == 2).then_some((160, 120)),
        ..InputState::default()
    }
}

fn advance(system: &mut System, frame: u64) -> bool {
    system.set_input(input(frame));
    let outcome = system.run_frame();
    system.take_audio();
    if let Some(request) = system.keyboard_request() {
        let confirm = request.buttons.len() - 1;
        system.answer_keyboard("Zakuro", confirm);
    }
    outcome == FrameOutcome::Completed
}

fn save(folder: &std::path::Path, name: &str, screens: &[Vec<u8>; 2]) {
    for (screen, pixels) in [Screen::Top, Screen::Bottom].into_iter().zip(screens) {
        let mut picture = format!("P6\n{} {}\n255\n", screen.width(), screen.height()).into_bytes();
        picture.extend(pixels.as_chunks::<4>().0.iter().flat_map(|[red, green, blue, _]| [*red, *green, *blue]));
        std::fs::write(folder.join(format!("{name}-{screen:?}.ppm")), picture).expect("the picture is saved");
    }
}

fn difference(expected: &[Vec<u8>; 2], shown: &[Vec<u8>; 2]) -> String {
    let screens = expected.iter().zip(shown).map(|(expected, shown)| {
        let apart = expected.iter().zip(shown).map(|(a, b)| a.abs_diff(*b));
        format!("{} channels by at most {}", apart.clone().filter(|&by| by > 0).count(), apart.max().unwrap_or(0))
    });
    screens.collect::<Vec<_>>().join(", bottom ")
}

#[test]
#[ignore = "needs games: ZAKURO_PICTURE_GAMES is a list of paths"]
fn both_screens_look_the_same_with_the_right_eye_left_out() {
    let _ = env_logger::builder().is_test(false).try_init();
    let games = std::env::var_os("ZAKURO_PICTURE_GAMES").expect("ZAKURO_PICTURE_GAMES names the games");
    let frames = number("ZAKURO_PICTURE_FRAMES", 1800);
    let skip = number("ZAKURO_PICTURE_SKIP", 1) != 0;
    let on_the_gpu = std::env::var("ZAKURO_RASTERIZER").is_ok_and(|kind| kind == "hardware");
    let device = on_the_gpu.then(|| Arc::new(SharedDevice::new().expect("a GPU device")));
    let mut different_games = 0;
    for game in std::env::split_paths(&games) {
        let (mut drawn, mut left_out) = (load(&game, false, "drawn", device.as_ref()), load(&game, skip, "left-out", device.as_ref()));
        let (mut different, mut distinct, mut last, mut played) = (Vec::new(), 0, Vec::new(), 0);
        let (mut skipped, mut skipping) = (0, Vec::new());
        for frame in 0..frames {
            if !advance(&mut drawn, frame) | !advance(&mut left_out, frame) {
                break;
            }
            played = frame + 1;
            if left_out.gpu.right_eye_skipped > skipped {
                skipped = left_out.gpu.right_eye_skipped;
                skipping.push(frame);
            }
            let expected = [Screen::Top, Screen::Bottom].map(|screen| drawn.read_screen(screen));
            let shown = [Screen::Top, Screen::Bottom].map(|screen| left_out.read_screen(screen));
            if expected != shown || drawn.cpu.cycles != left_out.cpu.cycles {
                println!("frame {frame}: top {}, cycles apart {}", difference(&expected, &shown), drawn.cpu.cycles != left_out.cpu.cycles);
                if let Some(folder) = std::env::var_os("ZAKURO_PICTURE_DUMP").filter(|_| different.is_empty()) {
                    save(folder.as_ref(), &format!("{:016X}-{frame}-drawn", drawn.kernel.program_id), &expected);
                    save(folder.as_ref(), &format!("{:016X}-{frame}-left-out", drawn.kernel.program_id), &shown);
                }
                different.push(frame);
            }
            distinct += u64::from(last != expected[0]);
            last.clone_from(&expected[0]);
        }
        println!(
            "title {:016X}: {played} frames, {distinct} distinct top pictures, {} draws, {} left out in {} frames from {:?} to {:?}, {} frames differ, the first {:?}",
            drawn.kernel.program_id,
            drawn.gpu.draw_calls,
            skipped,
            skipping.len(),
            skipping.first(),
            skipping.last(),
            different.len(),
            different.first()
        );
        different_games += usize::from(!different.is_empty());
    }
    for name in ["drawn", "left-out"] {
        let _ = std::fs::remove_dir_all(temporary_saves(name));
    }
    assert_eq!(different_games, 0, "games whose pictures differ");
}
