//! macOS motion via the GameController framework (`GCMotion`): getters
//! only, polled once per frame, converted to the cartridge sample.

use nerust_input_traits::{GamepadMotion, MotionSource};
use objc2_game_controller::GCMotion;

use super::motion_sample;

/// GameController motion profile drained once per frame. Stateless: every
/// poll re-reads the controller list, so hotplug needs no bookkeeping.
#[derive(Debug, Default)]
pub(crate) struct GcMotionSource;

impl GcMotionSource {
    fn sample_motion(motion: &GCMotion) -> Option<GamepadMotion> {
        // SAFETY: property getters on a live controller object; no
        // callbacks fire, no aliasing writes happen on this thread.
        unsafe {
            if motion.sensorsRequireManualActivation() && !motion.sensorsActive() {
                motion.setSensorsActive(true);
            }
            if !motion.hasGravityAndUserAcceleration() {
                return None;
            }
            let gravity = motion.gravity();
            let user = motion.userAcceleration();
            let rotation = motion.hasRotationRate().then(|| {
                let rate = motion.rotationRate();
                [rate.x, rate.y, rate.z]
            });
            Some(motion_sample(
                [gravity.x, gravity.y, gravity.z],
                [user.x, user.y, user.z],
                rotation,
            ))
        }
    }

    fn sample() -> Option<GamepadMotion> {
        super::macos::first_controller(|controller| {
            // SAFETY: read-only profile getter on a live controller.
            unsafe { controller.motion() }.and_then(|motion| Self::sample_motion(&motion))
        })
    }
}

impl MotionSource for GcMotionSource {
    fn poll_motion(&mut self) -> Option<GamepadMotion> {
        Self::sample()
    }
}
