//! macOS motion via the GameController framework (`GCMotion`): getters
//! only, polled once per frame, converted to the cartridge sample.
//!
//! Hardware-gated, never synthesized: a motion-capable pad
//! (DualSense / DualShock 4 / Switch Pro; Xbox pads carry no gyro)
//! over a link that carries motion (some Bluetooth pairings drop it;
//! a cable always does). Without one the poll returns `None` and the
//! cartridge keeps its last latch. The tilt game captures neutral at
//! boot, so hold the pad flat like the handheld while the ROM starts,
//! then tilt.

use nerust_input_traits::{GamepadMotion, MotionSource};
use objc2_game_controller::GCMotion;

use super::macos::controller_count;
use super::{cartridge_accel, motion_sample};

/// GameController motion profile drained once per frame. Diagnostic
/// flags only: every poll re-reads the controller list, so hotplug
/// needs no bookkeeping.
#[derive(Debug, Default)]
pub(crate) struct GcMotionSource {
    warned_absent: bool,
    logged_first_sample: bool,
}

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
                cartridge_accel([gravity.x, gravity.y, gravity.z], [user.x, user.y, user.z]),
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
        let sample = Self::sample();
        match sample {
            Some(motion) => {
                if !self.logged_first_sample {
                    self.logged_first_sample = true;
                    log::info!(
                        "gamepad motion live: accel={:?} gyro={:?}; hold the pad flat while the ROM boots (neutral is captured there), then tilt",
                        motion.accel,
                        motion.gyro,
                    );
                } else if log::log_enabled!(log::Level::Debug) {
                    log::debug!(
                        "gamepad motion: accel={:?} gyro={:?}",
                        motion.accel,
                        motion.gyro,
                    );
                }
                Some(motion)
            }
            None => {
                if !self.warned_absent {
                    self.warned_absent = true;
                    log::warn!(
                        "motion cartridge bound but no GameController motion available (controllers={}); motion needs a motion-capable pad: Xbox pads carry no gyro, and some Bluetooth pairings drop motion (a cable always carries it)",
                        controller_count(),
                    );
                }
                None
            }
        }
    }
}
