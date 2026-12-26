//! Java calls only enqueue commands and input. The emulator stays on android_main.
use android_activity::{AndroidApp, AndroidAppWaker};
use jni::{
    objects::{JObject, JString},
    sys::{jboolean, jfloat, jint, jstring},
    JNIEnv,
};
use std::{collections::VecDeque, sync::Mutex};

#[derive(Clone, Copy)]
pub enum Command {
    Pause,
    Resume,
    Restart,
    /// Slot 0 is the quick state; 1 to 9 are the numbered slots.
    Save(u8),
    Load(u8),
    Recalibrate,
    Swap,
    Exit,
    /// local wireless from the pause menu: leave the room, or join or host it again.
    LeaveRoom,
    JoinRoom,
    /// the cheat file changed from the in-game settings: read it again, as the desktop's Reload cheats.
    ReloadCheats,
    /// the Cycle layout hotkey: next screen layout for this session, not saved.
    CycleLayout,
    /// the Screenshot button: both screens as one picture, handed to Game to store.
    Screenshot,
    /// write resume.state now, see storage::save_resume.
    SaveResume,
    /// Clips: 0 starts or stops recording, 1 saves the last moments, 2 stops playback, 3 is its next speed,
    /// 4 starts or stops recording a video, 5 stops saving a clip as one.
    Clip(u8),
    /// zero is one immediate step; otherwise the quick menu's chosen seconds.
    Rewind(u32),
}
use crate::input::VirtualInput;
use crate::settings::TouchBindings;
struct State {
    commands: VecDeque<Command>,
    input: VirtualInput,
    waker: Option<AndroidAppWaker>,
    second_window: Option<ndk::native_window::NativeWindow>,
    second_changed: bool,
    second_touch: Option<(f32, f32, u32, u32)>,
    /// where the on-screen console shows the screens; it outlives a session's input, not the session.
    console: Option<[[f32; 3]; 2]>,
    console_changed: bool,
    /// the quick menu's swipe: how wide the left edge zone is and how far to drag, window pixels; 0 wide is off.
    edge_swipe: (f32, f32),
    /// the software keyboard's text and the button pressed, once typed.
    keyboard: Option<(String, usize)>,
    /// the amiibo dump picked in the pause menu, empty to take the one there off.
    amiibo: Option<String>,
    /// touch_bindings edited in the pause menu, for the running game.
    touch_bindings: Option<TouchBindings>,
    /// the clip picked to play.
    clip: Option<String>,
    /// the clip picked to save as a video.
    export: Option<String>,
    /// the quick menu's normal speed, applied by the running emulation loop.
    speed_limit: Option<u32>,
    /// changed live settings as JSON, in the order Java sent them.
    live_settings: Vec<String>,
}
static STATE: Mutex<State> = Mutex::new(State {
    commands: VecDeque::new(),
    input: VirtualInput {
        buttons: 0,
        touch: None,
        screen: None,
        sticks: [None; 2],
        over: None,
        keys: std::collections::BTreeSet::new(),
    },
    waker: None,
    second_window: None,
    second_changed: false,
    second_touch: None,
    console: None,
    console_changed: false,
    edge_swipe: (0.0, 0.0),
    keyboard: None,
    amiibo: None,
    touch_bindings: None,
    clip: None,
    export: None,
    speed_limit: None,
    live_settings: Vec::new(),
});

pub struct Session;
impl Session {
    pub fn start(app: &AndroidApp) -> Self {
        let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
        state.commands.clear();
        state.input = VirtualInput::default();
        state.waker = Some(app.create_waker());
        state.keyboard = None;
        state.touch_bindings = None;
        state.clip = None;
        state.export = None;
        state.speed_limit = None;
        state.live_settings.clear();
        Self
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
        state.waker = None;
        state.second_window = None;
        state.second_changed = false;
        state.second_touch = None;
        state.console = None;
        state.input = VirtualInput::default();
        state.commands.clear();
        state.speed_limit = None;
    }
}
pub fn pending() -> Vec<Command> {
    STATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .commands
        .drain(..)
        .collect()
}
pub fn input() -> VirtualInput {
    STATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .input
        .clone()
}
pub fn clear_input() {
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    state.input = VirtualInput::default();
    state.second_touch = None;
}

/// the places the on-screen console keeps free for the top and bottom screen, see geometry::console.
pub fn console() -> Option<[[f32; 3]; 2]> {
    STATE.lock().unwrap_or_else(|e| e.into_inner()).console
}
/// whether they changed since the last call.
pub fn console_changed() -> bool {
    std::mem::take(&mut STATE.lock().unwrap_or_else(|e| e.into_inner()).console_changed)
}
/// The on-screen console's cut-outs: left, top and width of the top and the bottom screen as shares of the main
/// window. A width of 0 or less, or anything that is no number, hides the console.
#[no_mangle]
pub extern "system" fn Java_io_github_zakuro_android_Game_nativeConsole(
    _: JNIEnv<'_>,
    _: JObject<'_>,
    top_x: jfloat,
    top_y: jfloat,
    top_width: jfloat,
    bottom_x: jfloat,
    bottom_y: jfloat,
    bottom_width: jfloat,
) {
    let places = [[top_x, top_y, top_width], [bottom_x, bottom_y, bottom_width]];
    let places = places
        .iter()
        .all(|place| place.iter().all(|share| (0.0..=1.0).contains(share)) && place[2] > 0.0)
        .then_some(places);
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if state.console != places {
        state.console = places;
        state.console_changed = true;
        if let Some(waker) = &state.waker {
            waker.wake();
        }
    }
}
/// The quick menu's swipe from the left edge, in window pixels. An interface that never calls this has none.
#[no_mangle]
pub extern "system" fn Java_io_github_zakuro_android_Game_nativeEdgeSwipe(_: JNIEnv<'_>, _: JObject<'_>, edge: jfloat, drag: jfloat) {
    STATE.lock().unwrap_or_else(|e| e.into_inner()).edge_swipe = if edge > 0.0 && drag > 0.0 { (edge, drag) } else { (0.0, 0.0) };
}
pub fn edge_swipe() -> (f32, f32) {
    STATE.lock().unwrap_or_else(|e| e.into_inner()).edge_swipe
}
/// A finger on one of the on-screen console's screens, as a share of the main window; NaN once lifted.
#[no_mangle]
pub extern "system" fn Java_io_github_zakuro_android_Game_nativeConsoleTouch(
    _: JNIEnv<'_>,
    _: JObject<'_>,
    x: jfloat,
    y: jfloat,
) {
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    state.input.screen = (x.is_finite() && y.is_finite()).then_some([x, y]);
    if let Some(waker) = &state.waker {
        waker.wake();
    }
}

/// what the pause menu's room dialog shows, kept current by the runtime (room::status).
static ROOM_STATUS: Mutex<String> = Mutex::new(String::new());
pub fn set_room_status(text: String) {
    *ROOM_STATUS.lock().unwrap_or_else(|e| e.into_inner()) = text;
}
#[no_mangle]
pub extern "system" fn Java_io_github_zakuro_android_Game_nativeRoomStatus(env: JNIEnv<'_>, _: JObject<'_>) -> jstring {
    let text = ROOM_STATUS.lock().unwrap_or_else(|e| e.into_inner()).clone();
    env.new_string(text).map_or(std::ptr::null_mut(), |text| text.into_raw())
}
/// the software keyboard's answer, once the dialog closed.
pub fn keyboard_answer() -> Option<(String, usize)> {
    STATE.lock().unwrap_or_else(|e| e.into_inner()).keyboard.take()
}
#[no_mangle]
pub extern "system" fn Java_io_github_zakuro_android_Game_nativeKeyboard(
    mut env: JNIEnv<'_>,
    _: JObject<'_>,
    text: JString<'_>,
    button: jint,
) {
    let text: String = env.get_string(&text).map(Into::into).unwrap_or_default();
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    state.keyboard = Some((text, button.max(0) as usize));
    if let Some(waker) = &state.waker {
        waker.wake();
    }
}

pub fn amiibo_picked() -> Option<String> {
    STATE.lock().unwrap_or_else(|e| e.into_inner()).amiibo.take()
}
#[no_mangle]
pub extern "system" fn Java_io_github_zakuro_android_Game_nativeAmiibo(mut env: JNIEnv<'_>, _: JObject<'_>, path: JString<'_>) {
    let path: String = env.get_string(&path).map(Into::into).unwrap_or_default();
    STATE.lock().unwrap_or_else(|e| e.into_inner()).amiibo = Some(path);
}

pub fn touch_bindings() -> Option<TouchBindings> {
    STATE.lock().unwrap_or_else(|e| e.into_inner()).touch_bindings.take()
}
/// {"96":[x,y],...} as the touch_bindings setting, replacing it at once; anything else is ignored.
#[no_mangle]
pub extern "system" fn Java_io_github_zakuro_android_Game_nativeTouchBindings(mut env: JNIEnv<'_>, _: JObject<'_>, json: JString<'_>) {
    let json: String = env.get_string(&json).map(Into::into).unwrap_or_default();
    if let Some(bindings) = crate::settings::parse_touch_bindings(&json) {
        STATE.lock().unwrap_or_else(|e| e.into_inner()).touch_bindings = Some(bindings);
    }
}
pub fn live_settings() -> Vec<String> {
    std::mem::take(&mut STATE.lock().unwrap_or_else(|e| e.into_inner()).live_settings)
}
/// The GameSettings.LIVE keys that changed, for the running game, see Advanced::apply_live.
#[no_mangle]
pub extern "system" fn Java_io_github_zakuro_android_Game_nativeLiveSettings(mut env: JNIEnv<'_>, _: JObject<'_>, json: JString<'_>) {
    let json: String = env.get_string(&json).map(Into::into).unwrap_or_default();
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    state.live_settings.push(json);
    if let Some(waker) = &state.waker {
        waker.wake();
    }
}
pub fn clip_picked() -> Option<String> {
    STATE.lock().unwrap_or_else(|e| e.into_inner()).clip.take()
}
#[no_mangle]
pub extern "system" fn Java_io_github_zakuro_android_Game_nativeClip(mut env: JNIEnv<'_>, _: JObject<'_>, path: JString<'_>) {
    let path: String = env.get_string(&path).map(Into::into).unwrap_or_default();
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    state.clip = Some(path);
    if let Some(waker) = &state.waker {
        waker.wake();
    }
}
pub fn export_picked() -> Option<String> {
    STATE.lock().unwrap_or_else(|e| e.into_inner()).export.take()
}
#[no_mangle]
pub extern "system" fn Java_io_github_zakuro_android_Game_nativeExport(mut env: JNIEnv<'_>, _: JObject<'_>, path: JString<'_>) {
    let path: String = env.get_string(&path).map(Into::into).unwrap_or_default();
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    state.export = Some(path);
    if let Some(waker) = &state.waker {
        waker.wake();
    }
}

/// Low 4 bits are the command id, the rest is the save-state slot (0 for plain SAVE/LOAD).
fn decode(command: i32) -> Option<Command> {
    let slot = u8::try_from(command >> 4).ok().filter(|slot| *slot <= 9)?;
    Some(match command & 15 {
        0 => Command::Pause,
        1 => Command::Save(slot),
        2 => Command::Load(slot),
        3 => Command::Restart,
        4 => Command::Recalibrate,
        5 => Command::Swap,
        6 => Command::Resume,
        7 => Command::Exit,
        8 => Command::LeaveRoom,
        9 => Command::JoinRoom,
        10 => Command::ReloadCheats,
        11 => Command::CycleLayout,
        12 => Command::Screenshot,
        13 if slot <= 5 => Command::Clip(slot),
        14 => Command::Rewind(0),
        15 if slot == 0 => Command::SaveResume,
        _ => return None,
    })
}
fn push(command: Command) {
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if state.commands.len() >= 32 {
        state.commands.pop_front();
    }
    state.commands.push_back(command);
    if let Some(waker) = &state.waker {
        waker.wake();
    }
}
#[no_mangle]
pub extern "system" fn Java_io_github_zakuro_android_Game_nativeCommand(
    _: JNIEnv<'_>,
    _: JObject<'_>,
    command: jint,
) {
    if let Some(command) = decode(command) {
        push(command);
    }
}
#[no_mangle]
pub extern "system" fn Java_io_github_zakuro_android_Game_nativeRewind(
    _: JNIEnv<'_>,
    _: JObject<'_>,
    seconds: jint,
) {
    push(Command::Rewind(seconds.clamp(1, 60) as u32));
}
#[no_mangle]
pub extern "system" fn Java_io_github_zakuro_android_Game_nativeSpeedLimit(
    _: JNIEnv<'_>,
    _: JObject<'_>,
    percent: jint,
) {
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    state.speed_limit = Some(percent.clamp(0, 400) as u32);
    if let Some(waker) = &state.waker {
        waker.wake();
    }
}
pub fn speed_limit() -> Option<u32> {
    STATE.lock().unwrap_or_else(|e| e.into_inner()).speed_limit.take()
}
#[no_mangle]
pub extern "system" fn Java_io_github_zakuro_android_Game_nativeTouch(
    _: JNIEnv<'_>,
    _: JObject<'_>,
    mask: jint,
    x: jfloat,
    y: jfloat,
) {
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    state.input.buttons = mask as u32 & 0xCFFF;
    state.input.touch =
        (x.is_finite() && y.is_finite() && (0.0..320.0).contains(&x) && (0.0..240.0).contains(&y))
            .then_some((x as u16, y as u16));
    if let Some(waker) = &state.waker {
        waker.wake();
    }
}
#[no_mangle]
pub extern "system" fn Java_io_github_zakuro_android_Game_nativeStick(
    _: JNIEnv<'_>,
    _: JObject<'_>,
    stick: jint,
    x: jfloat,
    y: jfloat,
) {
    if !(0..2).contains(&stick) {
        return;
    }
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    state.input.sticks[stick as usize] =
        (x.is_finite() && y.is_finite()).then_some([x.clamp(-1.0, 1.0), y.clamp(-1.0, 1.0)]);
    if let Some(waker) = &state.waker {
        waker.wake();
    }
}
#[no_mangle]
pub extern "system" fn Java_io_github_zakuro_android_Game_nativeButton(
    _: JNIEnv<'_>,
    _: JObject<'_>,
    code: jint,
    pressed: jboolean,
) {
    if !(0..=1024).contains(&code) {
        return;
    }
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if pressed != 0 {
        state.input.keys.insert(code);
    } else {
        state.input.keys.remove(&code);
    }
    if let Some(waker) = &state.waker {
        waker.wake();
    }
}

/// Replacing a surface retains an ANativeWindow reference until android_main consumes it.
pub fn second_surface() -> Option<Option<ndk::native_window::NativeWindow>> {
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if !state.second_changed {
        return None;
    }
    state.second_changed = false;
    Some(state.second_window.take())
}
pub fn second_touch() -> Option<(f32, f32, u32, u32)> {
    STATE.lock().unwrap_or_else(|e| e.into_inner()).second_touch
}
#[no_mangle]
pub extern "system" fn Java_io_github_zakuro_android_Game_nativeSecondSurface(
    env: JNIEnv<'_>,
    _: JObject<'_>,
    surface: JObject<'_>,
) {
    let window = if surface.is_null() {
        None
    } else {
        unsafe {
            ndk::native_window::NativeWindow::from_surface(
                env.get_native_interface().cast(),
                surface.as_raw().cast(),
            )
        }
    };
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    state.second_window = window;
    state.second_changed = true;
    state.second_touch = None;
    if let Some(waker) = &state.waker {
        waker.wake();
    }
}
#[no_mangle]
pub extern "system" fn Java_io_github_zakuro_android_Game_nativeSecondTouch(
    _: JNIEnv<'_>,
    _: JObject<'_>,
    pressed: jboolean,
    x: jfloat,
    y: jfloat,
    width: jint,
    height: jint,
) {
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    state.second_touch = (pressed != 0
        && x.is_finite()
        && y.is_finite()
        && width > 0
        && height > 0)
        .then_some((x, y, width.max(0) as u32, height.max(0) as u32));
    if let Some(waker) = &state.waker {
        waker.wake();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn command_ids_carry_the_state_slot() {
        assert!(matches!(decode(1), Some(Command::Save(0))));
        assert!(matches!(decode(2), Some(Command::Load(0))));
        assert!(matches!(decode(1 | 3 << 4), Some(Command::Save(3))));
        assert!(matches!(decode(2 | 9 << 4), Some(Command::Load(9))));
        assert!(decode(1 | 10 << 4).is_none() && decode(15 | 1 << 4).is_none() && matches!(decode(15), Some(Command::SaveResume)) && decode(-1).is_none());
        assert!(matches!(decode(13), Some(Command::Clip(0))) && matches!(decode(13 | 3 << 4), Some(Command::Clip(3))));
        assert!(matches!(decode(13 | 4 << 4), Some(Command::Clip(4))) && matches!(decode(13 | 5 << 4), Some(Command::Clip(5))) && decode(13 | 6 << 4).is_none() && matches!(decode(14), Some(Command::Rewind(0))));
        assert!(matches!(decode(11), Some(Command::CycleLayout)));
        assert!(matches!(decode(12), Some(Command::Screenshot)));
        assert!(matches!(decode(8), Some(Command::LeaveRoom)) && matches!(decode(9), Some(Command::JoinRoom)));
        assert!(matches!(decode(7), Some(Command::Exit)));
    }
}
