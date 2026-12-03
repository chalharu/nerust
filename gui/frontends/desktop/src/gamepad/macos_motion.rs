//! macOS motion via the GameController framework (`GCMotion`): getters
//! only, polled once per frame, converted to the cartridge sample.

use nerust_input_traits::{GamepadMotion, MotionSource};
use objc2_game_controller::GCMotion;

use super::{cartridge_accel, motion_sample};

/// GameController motion profile drained once per frame. Every poll
/// re-reads the controller list, so hotplug needs no bookkeeping.
#[derive(Debug, Default)]
pub(crate) struct GcMotionSource {
    /// Last reported no-data outcome. Compared, not latched: the first
    /// demanded frames can race controller discovery (empty list), so a
    /// `None` report must not silence the settled state that follows.
    warned_state: Option<String>,
    /// One-shot notice when motion starts flowing: sensor detail
    /// (accel vs gyro) is only knowable once the cartridge demands
    /// motion and the sensors run, so it logs here, never at connect.
    announced: bool,
    /// One-shot notice when this poller invokes sensor activation: the
    /// `active=yes` flag alone only proves the readback, so the call
    /// itself logs once to prove it ran.
    announced_activation: bool,
}

impl GcMotionSource {
    /// Convert one motion profile, reporting whether this poll invoked
    /// sensor activation alongside the sample. The flag travels with the
    /// return so the one-shot call log fires exactly once, no statics.
    fn sample_motion(motion: &GCMotion) -> (Option<(GamepadMotion, bool)>, bool) {
        // SAFETY: property getters on a live controller object, plus the
        // documented activation setter; no callbacks fire, no aliasing
        // writes happen on this thread.
        unsafe {
            let mut activated = false;
            if motion.sensorsRequireManualActivation() && !motion.sensorsActive() {
                motion.setSensorsActive(true);
                activated = true;
            }
            if !motion.hasGravityAndUserAcceleration() {
                return (None, activated);
            }
            let gravity = motion.gravity();
            let user = motion.userAcceleration();
            let rotation = motion.hasRotationRate().then(|| {
                let rate = motion.rotationRate();
                [rate.x, rate.y, rate.z]
            });
            // Accel is implied by reaching here; gyro rides along only
            // when the hardware exposes a rate sensor.
            (
                Some((
                    motion_sample(
                        cartridge_accel(
                            [gravity.x, gravity.y, gravity.z],
                            [user.x, user.y, user.z],
                        ),
                        rotation,
                    ),
                    rotation.is_some(),
                )),
                activated,
            )
        }
    }

    fn sample() -> (Option<(GamepadMotion, bool)>, bool) {
        // Fall-through preserved: a profiled controller with no data
        // yields to the next controller, exactly like the sample-only
        // days. The activation flag ORs across every visited profile,
        // so the one-shot call log fires even when no pad yields data.
        let mut activated = false;
        let sample = super::macos::first_controller(|controller| {
            // SAFETY: read-only profile getter on a live controller.
            unsafe { controller.motion() }.and_then(|motion| {
                let (sample, did_activate) = Self::sample_motion(&motion);
                activated |= did_activate;
                sample
            })
        });
        (sample, activated)
    }

    /// One-shot sensor state for the no-data warning: distinguishes
    /// "activation ineffective" (active=no) from "hardware vends
    /// nothing" (active=yes yet no accel), so a single log line tells
    /// which side to fix. Attitude rides along: if the platform fuses
    /// orientation despite missing raw accel, tilt can derive from it.
    /// Read-only; activation stays in the sample path, never in a
    /// diagnostic.
    fn describe() -> Option<String> {
        super::macos::first_controller(|controller| {
            unsafe { controller.motion() }.map(|motion| unsafe {
                format!(
                    "manual={} active={} accel={} gyro={} attitude={}",
                    motion.sensorsRequireManualActivation(),
                    motion.sensorsActive(),
                    motion.hasGravityAndUserAcceleration(),
                    motion.hasRotationRate(),
                    motion.hasAttitude(),
                )
            })
        })
    }

    fn yesno(value: bool) -> &'static str {
        if value { "yes" } else { "no" }
    }
}

impl MotionSource for GcMotionSource {
    fn poll_motion(&mut self) -> Option<GamepadMotion> {
        let (sample_opt, activated) = Self::sample();
        let (sample, gyro) = match sample_opt {
            Some((motion, gyro)) => (Some(motion), gyro),
            None => (None, false),
        };
        if activated && !self.announced_activation {
            self.announced_activation = true;
            log::info!("requested GameController motion sensor activation");
        }
        if sample.is_some() && !self.announced {
            self.announced = true;
            log::info!(
                "motion sensors active: accel=yes gyro={}",
                Self::yesno(gyro)
            );
        }
        if sample.is_none() {
            // Report on change, not once: early demanded frames can race
            // controller discovery, and a latched empty-list report would
            // silence the settled failure that actually matters.
            let state = Self::describe();
            if self.warned_state.as_ref() != state.as_ref() {
                self.warned_state = state.clone();
                match state {
                    Some(detail) => {
                        log::warn!("no GameController motion available ({detail})")
                    }
                    None => log::warn!(
                        "no GameController motion available (no motion profile in controller list)"
                    ),
                }
            }
        }
        sample
    }
}
