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

use std::sync::atomic::{AtomicBool, Ordering};

use objc2_game_controller::GCSystemGestureState;

/// One-shot notice; the per-tick application itself stays silent.
static LOGGED: AtomicBool = AtomicBool::new(false);

/// Ask every connected controller to hand its Home button to the app
/// instead of the OS launcher. Safe to call per frame.
pub(crate) fn suppress_home_gesture() {
    super::macos::for_each_controller(|controller| {
        // SAFETY: read-only profile getter plus a plain documented
        // preference setter on a live controller; no callbacks fire.
        unsafe {
            if let Some(gamepad) = controller.extendedGamepad()
                && let Some(home) = gamepad.buttonHome()
            {
                home.setPreferredSystemGestureState(GCSystemGestureState::Disabled);
            }
        }
    });
    if !LOGGED.swap(true, Ordering::Relaxed) {
        log::info!(
            "requested GameController Home gesture opt-out: Guide reaches the app where the OS respects it; if the launcher still opens, rebind pause to Start"
        );
    }
}
