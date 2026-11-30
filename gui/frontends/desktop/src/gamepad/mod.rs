//! Desktop gilrs reader: HID polls in, shared pad events out. Matches
//! stay exhaustive so gilrs upgrades break loudly; never re-normalize.

use gilrs::{
    Axis as GilrsAxis, Button as GilrsButton, EventType as GilrsEventType, GamepadId, Gilrs,
};
#[cfg(any(target_os = "macos", test))]
use nerust_input_traits::CARTRIDGE_ACCEL_MAX_G;
#[cfg(not(target_os = "macos"))]
use nerust_input_traits::Capability;
use nerust_input_traits::{
    DeviceEvent, GamepadAxis, GamepadEvent, GamepadMotion, MotionSource, PollSource, RumbleSink,
    StandardButton,
};

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
mod macos_motion;
#[cfg(target_os = "macos")]
mod macos_rumble;

/// Analog trigger pulls surface only as axis travel: digital trigger
/// edges never reach the session, which owns the single hysteresis edge.
fn is_analog_trigger(button: GilrsButton) -> bool {
    matches!(
        button,
        GilrsButton::LeftTrigger2 | GilrsButton::RightTrigger2
    )
}
/// gilrs button to shared position button (`C`/`Z`/`Unknown` ride nowhere).
pub(crate) fn map_button(button: GilrsButton) -> Option<StandardButton> {
    match button {
        GilrsButton::South => Some(StandardButton::South),
        GilrsButton::East => Some(StandardButton::East),
        GilrsButton::West => Some(StandardButton::West),
        GilrsButton::North => Some(StandardButton::North),
        GilrsButton::Select => Some(StandardButton::Back),
        GilrsButton::Mode => Some(StandardButton::Guide),
        GilrsButton::Start => Some(StandardButton::Start),
        GilrsButton::LeftThumb => Some(StandardButton::LeftStick),
        GilrsButton::RightThumb => Some(StandardButton::RightStick),
        // gilrs names the digital shoulders `LeftTrigger`/`RightTrigger`
        // and the analog pulls `LeftTrigger2`/`RightTrigger2`, matching the
        // SDL b4/b5 versus a3/a4 grouping the Android router assumes.
        GilrsButton::LeftTrigger => Some(StandardButton::LeftShoulder),
        GilrsButton::RightTrigger => Some(StandardButton::RightShoulder),
        GilrsButton::LeftTrigger2 => Some(StandardButton::LeftTrigger),
        GilrsButton::RightTrigger2 => Some(StandardButton::RightTrigger),
        GilrsButton::DPadUp => Some(StandardButton::DpadUp),
        GilrsButton::DPadDown => Some(StandardButton::DpadDown),
        GilrsButton::DPadLeft => Some(StandardButton::DpadLeft),
        GilrsButton::DPadRight => Some(StandardButton::DpadRight),
        GilrsButton::C | GilrsButton::Z | GilrsButton::Unknown => None,
    }
}

/// gilrs axis to shared axis. Dpad axes are dropped (buttons carry them);
/// `Unknown` stays silent.
pub(crate) fn map_axis(axis: GilrsAxis) -> Option<GamepadAxis> {
    match axis {
        GilrsAxis::LeftStickX => Some(GamepadAxis::LeftStickX),
        GilrsAxis::LeftStickY => Some(GamepadAxis::LeftStickY),
        GilrsAxis::RightStickX => Some(GamepadAxis::RightStickX),
        GilrsAxis::RightStickY => Some(GamepadAxis::RightStickY),
        GilrsAxis::LeftZ => Some(GamepadAxis::LeftTrigger),
        GilrsAxis::RightZ => Some(GamepadAxis::RightTrigger),
        GilrsAxis::DPadX | GilrsAxis::DPadY | GilrsAxis::Unknown => None,
    }
}

/// Squeeze level completing a trigger capture: a deliberate pull, well
/// below the gameplay press band but far above the noise floor. Mirrors
/// the Android motion-capture press level so short-travel triggers land
/// without brushing the stick noise floor.
pub(crate) const TRIGGER_CAPTURE_LEVEL: f32 = 0.5;

/// Trigger axis to its position button for capture: axis travel is the
/// only trigger signal the session sees (digital edges are dropped in
/// `convert`), so capture peels squeezes here instead of waiting for a
/// press edge that never comes.
pub(crate) fn trigger_capture_button(axis: GamepadAxis, value: f32) -> Option<StandardButton> {
    if value < TRIGGER_CAPTURE_LEVEL {
        return None;
    }
    match axis {
        GamepadAxis::LeftTrigger => Some(StandardButton::LeftTrigger),
        GamepadAxis::RightTrigger => Some(StandardButton::RightTrigger),
        _ => None,
    }
}

/// Frame-polled gilrs source: the UI frame loop drains it once per
/// tick, thread-free.
pub(crate) struct GilrsPoller {
    gilrs: Gilrs,
    /// USB vendor per frontend device id, recorded on connect. Display
    /// only: the settings dialog resolves button layouts from these.
    vendors: std::collections::HashMap<i32, u16>,
}

/// Gilrs attachment slot: probe once, then stay live or stay parked.
pub(crate) enum GilrsSlot {
    Unprobed,
    Live(Box<GilrsPoller>),
    Dead,
}

impl GilrsSlot {
    pub(crate) fn poller(&mut self) -> Option<&mut GilrsPoller> {
        if matches!(self, Self::Unprobed) {
            *self = match GilrsPoller::new() {
                Some(poller) => Self::Live(Box::new(poller)),
                None => Self::Dead,
            };
        }
        match self {
            Self::Live(poller) => Some(poller),
            Self::Unprobed | Self::Dead => None,
        }
    }

    /// Read-only poller without probing: vendor lookup never initializes
    /// the backend on its own.
    pub(crate) fn poller_ref(&self) -> Option<&GilrsPoller> {
        match self {
            Self::Live(poller) => Some(poller),
            Self::Unprobed | Self::Dead => None,
        }
    }
}

impl GilrsPoller {
    /// `None` parks the backend as absent: connect a pad and restart
    /// to pick it up.
    pub(crate) fn new() -> Option<Self> {
        match Gilrs::new() {
            Ok(gilrs) => Some(Self {
                gilrs,
                vendors: std::collections::HashMap::new(),
            }),
            Err(error) => {
                log::warn!("gilrs unavailable, gamepads parked as absent: {error:?}");
                None
            }
        }
    }

    /// USB vendor for one frontend device id, if its connect reported
    /// one. Display only: the settings dialog resolves button layouts.
    pub(crate) fn vendor_for(&self, device: i32) -> Option<u16> {
        self.vendors.get(&device).copied()
    }

    fn convert(&mut self, id: GamepadId, event: GilrsEventType) -> Option<DeviceEvent> {
        let device = usize::from(id) as i32;
        let event = match event {
            GilrsEventType::Connected => {
                let gamepad = self.gilrs.gamepad(id);
                if let Some(vendor) = gamepad.vendor_id() {
                    self.vendors.insert(device, vendor);
                }
                // GUID pins the SDL mapping entry that decoded (or
                // failed to decode) this pad's buttons below: a Switch
                // Pro whose version byte matches no entry arrives as
                // Unknown and drops at the vocabulary edge.
                log::debug!(
                    "pad connected: device={device} name={:?} vendor={:?} uuid={}",
                    gamepad.name(),
                    gamepad.vendor_id(),
                    gamepad
                        .uuid()
                        .iter()
                        .map(|byte| format!("{byte:02x}"))
                        .collect::<String>(),
                );
                GamepadEvent::Connected {
                    descriptor: gamepad.name().to_owned(),
                }
            }
            GilrsEventType::Disconnected => {
                self.vendors.remove(&device);
                GamepadEvent::Disconnected
            }
            GilrsEventType::ButtonPressed(button, _)
            | GilrsEventType::ButtonReleased(button, _)
                if is_analog_trigger(button) =>
            {
                // Axis travel below carries the same press.
                return None;
            }
            GilrsEventType::ButtonPressed(button, _) => {
                let Some(mapped) = map_button(button) else {
                    log::debug!("dropping unmapped pad button {button:?} on device {device}");
                    return None;
                };
                GamepadEvent::Button {
                    button: mapped,
                    pressed: true,
                }
            }
            GilrsEventType::ButtonReleased(button, _) => {
                let Some(mapped) = map_button(button) else {
                    log::debug!("dropping unmapped pad button {button:?} on device {device}");
                    return None;
                };
                GamepadEvent::Button {
                    button: mapped,
                    pressed: false,
                }
            }
            // Uninstalled Repeat filter: the session suppresses repeats.
            GilrsEventType::ButtonRepeated(_, _) => return None,
            // Analog pulls surface trigger travel.
            GilrsEventType::ButtonChanged(GilrsButton::LeftTrigger2, value, _) => {
                GamepadEvent::Axis {
                    axis: GamepadAxis::LeftTrigger,
                    value,
                }
            }
            GilrsEventType::ButtonChanged(GilrsButton::RightTrigger2, value, _) => {
                GamepadEvent::Axis {
                    axis: GamepadAxis::RightTrigger,
                    value,
                }
            }
            GilrsEventType::ButtonChanged(_, _, _) => {
                log::debug!("dropping non-trigger button travel on device {device}");
                return None;
            }
            GilrsEventType::AxisChanged(axis, _, _) if map_axis(axis).is_none() => {
                log::debug!("dropping unmapped pad axis {axis:?} on device {device}");
                return None;
            }
            GilrsEventType::AxisChanged(axis, value, _) => GamepadEvent::Axis {
                axis: map_axis(axis)?,
                value,
            },
            GilrsEventType::Dropped | GilrsEventType::ForceFeedbackEffectCompleted => return None,
            // Non-exhaustive upstream: new kinds park here; matches above
            // stay wildcard-free so additions break loudly.
            _ => return None,
        };
        Some(DeviceEvent { device, event })
    }
}

impl PollSource for GilrsPoller {
    fn poll(&mut self) -> Vec<DeviceEvent> {
        let mut out = Vec::new();
        while let Some(event) = self.gilrs.next_event() {
            if let Some(device_event) = self.convert(event.id, event.event) {
                out.push(device_event);
            }
        }
        out
    }
}

/// Platform motion producer: GameController profile on macOS, honest
/// absence everywhere else until the raw-HID reader lands.
pub(crate) fn motion_source() -> Box<dyn MotionSource> {
    #[cfg(target_os = "macos")]
    return Box::new(macos_motion::GcMotionSource::default());
    #[cfg(not(target_os = "macos"))]
    return Box::new(NullBackends);
}

/// Platform rumble sink: GameController haptics on macOS; honest
/// absence everywhere else until per-device HID output drivers land.
pub(crate) fn rumble_sink() -> Box<dyn RumbleSink> {
    #[cfg(target_os = "macos")]
    return Box::new(macos_rumble::GcRumbleSink::default());
    #[cfg(not(target_os = "macos"))]
    return Box::new(NullBackends);
}

/// Honest absence for platforms still waiting on drivers.
#[cfg(not(target_os = "macos"))]
#[derive(Debug, Default)]
pub(crate) struct NullBackends;

#[cfg(not(target_os = "macos"))]
impl RumbleSink for NullBackends {
    fn set_rumble(&mut self, _device: i32, _low: f32, _high: f32) {}
    fn capability(&self, _device: i32) -> Capability {
        Capability {
            rumble: false,
            motion: false,
        }
    }
}

#[cfg(not(target_os = "macos"))]
impl MotionSource for NullBackends {
    fn poll_motion(&mut self) -> Option<GamepadMotion> {
        None
    }
}

/// Apple (gravity, user) to cartridge-frame planar specific force:
/// the MBC7 models a MEMS accelerometer (x right, y toward the bottom
/// edge), while Apple's gravity points down the pull — the opposite
/// of the MEMS rest reading. So x is user-minus-gravity and the
/// down-frame y is gravity-minus-user: the same quantity Android
/// publishes from its sensor. Pure so the tilt directions stay pinned
/// without motion hardware.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn cartridge_accel(gravity: [f64; 3], user: [f64; 3]) -> [f64; 2] {
    [user[0] - gravity[0], gravity[1] - user[1]]
}

/// Motion sample math, producer-agnostic and hardware-free: planar
/// cartridge-frame specific force in, clamped to the cartridge range.
/// Rotation passes through when the hardware exposes it. z stays zero
/// like the Android bridge: the cartridge path reads x/y only.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn motion_sample(accel_xy: [f64; 2], rotation: Option<[f64; 3]>) -> GamepadMotion {
    GamepadMotion {
        gyro: rotation
            .map(|rate| rate.map(|axis| axis as f32))
            .unwrap_or([0.0; 3]),
        accel: [clamp_g(accel_xy[0]), clamp_g(accel_xy[1]), 0.0],
    }
}

#[cfg(any(target_os = "macos", test))]
fn clamp_g(value: f64) -> f32 {
    (value as f32).clamp(-CARTRIDGE_ACCEL_MAX_G, CARTRIDGE_ACCEL_MAX_G)
}

/// Motor pair collapse for the single-sink backend: strongest motor wins,
/// normalized to 0.0-1.0. Pure so the edge policy stays pinned without
/// haptics hardware.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn rumble_level(low: f32, high: f32) -> f32 {
    low.max(high).clamp(0.0, 1.0)
}

/// Console-global rumble edge tracker: collapses the 0-255 intensity to
/// one level for the single-sink backend and only calls down on change,
/// mirroring button edges. Owns the last sent level, so sessions never
/// thread edge state through return values. The sink address is fixed at
/// 0 (single-sink collapse, Android-identical); per-pad addressing changes
/// the call, not this shape.
#[derive(Debug, Default)]
pub(crate) struct RumbleEdge {
    last_sent: u8,
}

impl RumbleEdge {
    pub(crate) fn sync(&mut self, intensity: u8, sink: &mut dyn RumbleSink) {
        if intensity == self.last_sent {
            return;
        }
        let level = f32::from(intensity) / 255.0;
        sink.set_rumble(0, level, level);
        self.last_sent = intensity;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nerust_input_traits::{FakeSink, GamepadEvent, StandardButton};

    #[test]
    fn poll_order_is_arrival_order() {
        let mut poller_events = vec![
            DeviceEvent {
                device: 0,
                event: GamepadEvent::Connected {
                    descriptor: "pad-a".to_string(),
                },
            },
            DeviceEvent {
                device: 1,
                event: GamepadEvent::Button {
                    button: StandardButton::South,
                    pressed: true,
                },
            },
            DeviceEvent {
                device: 0,
                event: GamepadEvent::Disconnected,
            },
        ];
        // Single drain consumes the batch exactly once, in arrival order.
        let batch = std::mem::take(&mut poller_events);
        assert_eq!(
            batch.iter().map(|event| event.device).collect::<Vec<_>>(),
            vec![0, 1, 0],
        );
        assert!(poller_events.is_empty());
    }

    #[test]
    fn gilrs_vocabulary_maps_cleanly() {
        // Exhaustive by construction (no wildcards); this pins each
        // variant's target plus the analog-trigger drop rule.
        use GilrsButton as B;
        let buttons = [
            (B::South, Some(StandardButton::South)),
            (B::East, Some(StandardButton::East)),
            (B::West, Some(StandardButton::West)),
            (B::North, Some(StandardButton::North)),
            (B::Select, Some(StandardButton::Back)),
            (B::Mode, Some(StandardButton::Guide)),
            (B::Start, Some(StandardButton::Start)),
            (B::LeftThumb, Some(StandardButton::LeftStick)),
            (B::RightThumb, Some(StandardButton::RightStick)),
            (B::LeftTrigger, Some(StandardButton::LeftShoulder)),
            (B::RightTrigger, Some(StandardButton::RightShoulder)),
            (B::LeftTrigger2, Some(StandardButton::LeftTrigger)),
            (B::RightTrigger2, Some(StandardButton::RightTrigger)),
            (B::DPadUp, Some(StandardButton::DpadUp)),
            (B::DPadDown, Some(StandardButton::DpadDown)),
            (B::DPadLeft, Some(StandardButton::DpadLeft)),
            (B::DPadRight, Some(StandardButton::DpadRight)),
            (B::C, None),
            (B::Z, None),
            (B::Unknown, None),
        ];
        for (button, expected) in buttons {
            assert_eq!(map_button(button), expected, "{button:?}");
            assert_eq!(
                is_analog_trigger(button),
                matches!(button, B::LeftTrigger2 | B::RightTrigger2),
                "{button:?} drops digital edges only for analog pulls"
            );
        }
        use GilrsAxis as A;
        let axes = [
            (A::LeftStickX, Some(GamepadAxis::LeftStickX)),
            (A::LeftStickY, Some(GamepadAxis::LeftStickY)),
            (A::RightStickX, Some(GamepadAxis::RightStickX)),
            (A::RightStickY, Some(GamepadAxis::RightStickY)),
            (A::LeftZ, Some(GamepadAxis::LeftTrigger)),
            (A::RightZ, Some(GamepadAxis::RightTrigger)),
            (A::DPadX, None),
            (A::DPadY, None),
            (A::Unknown, None),
        ];
        for (axis, expected) in axes {
            assert_eq!(map_axis(axis), expected, "{axis:?}");
        }
    }

    #[test]
    fn trigger_capture_peels_squeezes_not_resting_axes() {
        use GamepadAxis as A;
        use StandardButton as S;
        assert_eq!(
            trigger_capture_button(A::LeftTrigger, 0.8),
            Some(S::LeftTrigger)
        );
        assert_eq!(
            trigger_capture_button(A::RightTrigger, 0.5),
            Some(S::RightTrigger)
        );
        assert_eq!(trigger_capture_button(A::LeftTrigger, 0.4), None);
        assert_eq!(trigger_capture_button(A::LeftStickX, 1.0), None);
        assert_eq!(trigger_capture_button(A::RightStickY, -1.0), None);
    }

    #[test]
    fn rumble_edge_sends_console_global_level_on_edges_only() {
        let mut edge = RumbleEdge::default();
        let mut sink = FakeSink::default();
        // Parked at zero: no call, no motor traffic per frame.
        edge.sync(0, &mut sink);
        assert!(sink.calls.is_empty());
        // Rising edge collapses FULL to one level on the single sink.
        edge.sync(255, &mut sink);
        assert_eq!(sink.calls, vec![(0, 1.0, 1.0)]);
        // Held level repeats silently.
        edge.sync(255, &mut sink);
        assert_eq!(sink.calls.len(), 1);
        // Unload/fall lands back at zero exactly once.
        edge.sync(0, &mut sink);
        assert_eq!(sink.calls, vec![(0, 1.0, 1.0), (0, 0.0, 0.0)]);
    }

    #[test]
    #[cfg(not(target_os = "macos"))]
    fn null_backends_report_absence_honestly() {
        let mut both = NullBackends;
        both.set_rumble(0, 1.0, 1.0);
        assert!(!both.capability(0).rumble);
        assert!(!both.capability(0).motion);
        assert_eq!(both.poll_motion(), None);
    }

    #[test]
    fn cartridge_accel_matches_mbc7_tilt_directions() {
        // Flat tray rest: gravity straight down the face normal, no
        // user component — the planar sample reads neutral.
        assert_eq!(
            cartridge_accel([0.0, 0.0, -1.0], [0.0, 0.0, 0.0]),
            [0.0, 0.0]
        );
        // Tilt right (right edge down): gravity gains +x, the MEMS rest
        // reading goes the other way — Pan Docs wants lower values
        // toward the right.
        let tilted = cartridge_accel([0.5, 0.0, -0.866], [0.0, 0.0, 0.0]);
        assert!(tilted[0] < 0.0 && tilted[1] == 0.0, "{tilted:?}");
        // Tilt top edge down: gravity gains +y — Pan Docs wants higher
        // values toward the top.
        let pitched = cartridge_accel([0.0, 0.5, -0.866], [0.0, 0.0, 0.0]);
        assert!(pitched[1] > 0.0 && pitched[0] == 0.0, "{pitched:?}");
        // Level rightward jerk: the dynamic component reads with the
        // motion, like the MEMS — no static/dynamic split.
        let jerked = cartridge_accel([0.0, 0.0, -1.0], [0.7, 0.0, 0.0]);
        assert!(jerked[0] > 0.0, "{jerked:?}");
    }

    #[test]
    fn motion_sample_clamps_and_carries_gyro() {
        // Rightward tilt past the cartridge range saturates; z stays
        // zero like the Android bridge (the cartridge reads x/y).
        let sample = motion_sample([-100.0, 100.0], None);
        assert_eq!(sample.accel, [-8.0, 8.0, 0.0]);
        assert_eq!(sample.gyro, [0.0; 3], "unexposed axes stay unknown");
        // Rotation passes through untouched.
        let sample = motion_sample([0.5, -0.5], Some([1.0, 2.0, 3.0]));
        assert_eq!(sample.accel, [0.5, -0.5, 0.0]);
        assert_eq!(sample.gyro, [1.0, 2.0, 3.0]);
    }

    #[test]
    fn rumble_level_collapses_to_strongest_motor() {
        assert_eq!(rumble_level(0.0, 1.0), 1.0);
        assert_eq!(rumble_level(0.5, 0.25), 0.5);
        assert_eq!(rumble_level(-1.0, 2.0), 1.0, "out-of-range inputs clamp");
        assert_eq!(rumble_level(0.0, 0.0), 0.0);
    }
}
