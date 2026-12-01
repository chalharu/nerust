//! macOS Home-button system gesture opt-out: without this, pressing
//! Guide opens the OS launcher and gilrs never delivers the press for
//! capture or gameplay.
//!
//! Apple's sanctioned mechanism (`preferredSystemGestureState =
//! Disabled`): the gesture recognizer stops running and input goes to
//! the app instead. Two honest limits, both from Apple's docs: the state
//! is "preferred, not guaranteed" (the system may still consume it on
//! some controllers/OS versions), and it only affects GameController
//! delivery — our button path is gilrs/IOKit, so real hardware must
//! confirm the press actually arrives. Idempotent and hotplug-proof:
//! re-applied over every controller on every peripheral tick.
//!
//! The same tick doubles as a delivery probe: Home pressed state is read
//! back per controller and transitions are debug-logged, so one log run
//! tells whether GameController hands Home to the app at all.

use std::sync::{Mutex, atomic::AtomicBool, atomic::Ordering};

use objc2_game_controller::GCSystemGestureState;

/// One-shot notice; the per-tick application itself stays silent.
static LOGGED: AtomicBool = AtomicBool::new(false);

/// Last probe snapshot: controller count, Home-element count, and per
/// controller Home pressed state in enumeration order.
struct Probe {
    summary: (usize, usize),
    pressed: Vec<bool>,
}

static PROBE: Mutex<Probe> = Mutex::new(Probe {
    summary: (usize::MAX, usize::MAX),
    pressed: Vec::new(),
});

/// Ask every connected controller to hand its Home button to the app
/// instead of the OS launcher. Safe to call per frame.
pub(crate) fn suppress_home_gesture() {
    let mut pressed_now = Vec::new();
    let mut total = 0usize;
    let mut with_home = 0usize;
    super::macos::for_each_controller(|controller| {
        let index = total;
        total += 1;
        // SAFETY: read-only profile/element getters plus a plain
        // documented preference setter on a live controller; no
        // callbacks fire, no aliasing writes happen on this thread.
        unsafe {
            if let Some(gamepad) = controller.extendedGamepad()
                && let Some(home) = gamepad.buttonHome()
            {
                home.setPreferredSystemGestureState(GCSystemGestureState::Disabled);
                with_home += 1;
                let pressed = home.value() > 0.5;
                pressed_now.push(pressed);
                let probe = PROBE.lock().unwrap_or_else(|error| error.into_inner());
                let was = probe.pressed.get(index).copied();
                if was != Some(pressed) {
                    log::debug!("GameController home pressed={pressed} (controller {index})");
                }
            }
        }
    });
    if let Ok(mut probe) = PROBE.lock() {
        if probe.summary != (total, with_home) {
            probe.summary = (total, with_home);
            log::info!(
                "GameController: {total} controller(s), {with_home} expose Home; gesture opt-out requested"
            );
        }
        probe.pressed = pressed_now;
    }
    if !LOGGED.swap(true, Ordering::Relaxed) {
        log::info!(
            "requested GameController Home gesture opt-out: Guide reaches the app where the OS respects it; if the launcher still opens, rebind pause to Start"
        );
    }
}
