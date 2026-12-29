use android_activity::input::{MotionAction, MotionEvent, Source};
use android_activity::InputStatus;

use super::touchpad_state::{Range, CAPTURE};

pub fn motion(event: &MotionEvent<'_>) -> Option<InputStatus> {
    if event.source() != Source::Touchpad {
        return None;
    }
    let mut pad = CAPTURE.lock().unwrap();
    let Some(range) = pad.range(event.device_id()) else {
        return Some(InputStatus::Unhandled);
    };
    pad.log_native_queue();
    let action = event.action();
    if action == MotionAction::Cancel {
        pad.cancel();
        return Some(InputStatus::Handled);
    }
    let action_id = || event.pointers().nth(event.pointer_index()).map(|p| p.pointer_id());
    let first = if action == MotionAction::Down { action_id() } else { None };
    let lifted = if matches!(action, MotionAction::Up | MotionAction::PointerUp) { action_id() } else { None };
    let points = event.pointers().map(|p| (p.pointer_id(), [p.x(), p.y()]));
    pad.contacts(range, first, lifted, event.button_state().primary(), points);
    Some(InputStatus::Handled)
}

pub fn set_device(id: i32, min_x: f32, max_x: f32, min_y: f32, max_y: f32) {
    let range = Range::new(min_x, max_x, min_y, max_y);
    CAPTURE.lock().unwrap().set_device(range.filter(|_| id >= 0).map(|range| (id, range)));
}
