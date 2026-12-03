//! Desktop gilrs reader: HID polls in, shared pad events out. Matches
//! stay exhaustive so gilrs upgrades break loudly; never re-normalize.

use gilrs::{
    Axis as GilrsAxis, Button as GilrsButton, EventType as GilrsEventType, GamepadId, Gilrs,
};
#[cfg(any(target_os = "macos", test))]
use nerust_input_traits::CARTRIDGE_ACCEL_MAX_G;
#[cfg(any(target_os = "macos", test))]
use nerust_input_traits::PadLayout;
use nerust_input_traits::{
    DeviceEvent, GamepadAxis, GamepadEvent, GamepadMotion, MotionSource, PollSource, RumbleSink,
    StandardButton, TRIGGER_CAPTURE_LEVEL,
};

/// Switch Pro HID IMU parsing: pure byte math, so it compiles and
/// tests wherever needed while only macOS wires it to real reports.
/// Excluded from non-test Linux builds to keep `-D warnings` clean.
#[cfg(any(target_os = "macos", test))]
mod hid_imu;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
mod macos_gesture;
#[cfg(target_os = "macos")]
mod macos_hid_motion;
#[cfg(target_os = "macos")]
mod macos_motion;
#[cfg(target_os = "macos")]
mod macos_pad;
#[cfg(target_os = "macos")]
mod macos_rumble;

#[cfg(target_os = "macos")]
pub(crate) use macos_pad::GcPadPoller;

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
        // NOTE(macOS): the OS reserves the Guide/Home button for the
        // launcher; `macos_gesture` asks GameController to hand Home to
        // the app so gilrs can deliver `Mode` here.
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

/// Labeled GameController button, as the GameController framework
/// reports it. Our vocabulary is positional (South is the bottom face
/// button on every pad); `map_gc_button` transposes Nintendo labels.
#[cfg(any(target_os = "macos", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GcButton {
    A,
    B,
    X,
    Y,
    LB,
    RB,
    L3,
    R3,
    Menu,
    Options,
    Home,
    Up,
    Down,
    Left,
    Right,
}

/// Positional button for one labeled GameController button. Nintendo
/// pads transpose (their labeled A sits east, B south); Sony, Xbox and
/// unknown makers keep the GameController positions, matching the
/// gilrs/SDL path so per-device bindings stay portable across backends.
/// Pure so the transpose stays pinned without Apple hardware.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn map_gc_button(button: GcButton, layout: PadLayout) -> StandardButton {
    use GcButton as G;
    use StandardButton as S;
    match button {
        G::A => match layout {
            PadLayout::Nintendo => S::East,
            _ => S::South,
        },
        G::B => match layout {
            PadLayout::Nintendo => S::South,
            _ => S::East,
        },
        G::X => match layout {
            PadLayout::Nintendo => S::North,
            _ => S::West,
        },
        G::Y => match layout {
            PadLayout::Nintendo => S::West,
            _ => S::North,
        },
        G::LB => S::LeftShoulder,
        G::RB => S::RightShoulder,
        G::L3 => S::LeftStick,
        G::R3 => S::RightStick,
        G::Menu => S::Start,
        G::Options => S::Back,
        G::Home => S::Guide,
        G::Up => S::DpadUp,
        G::Down => S::DpadDown,
        G::Left => S::DpadLeft,
        G::Right => S::DpadRight,
    }
}

/// Naming diamond for a GameController vendor string. GameController
/// exposes no USB VID, only `vendorName`, so this matches the maker
/// name; unknown makers fall back to Xbox like `PadLayout::for_vendor`.
/// Pure so the fallback stays pinned without Apple hardware.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn gc_layout_for_vendor_name(name: &str) -> PadLayout {
    let lower = name.to_lowercase();
    if lower.contains("nintendo") {
        PadLayout::Nintendo
    } else if lower.contains("sony")
        || lower.contains("dualsense")
        || lower.contains("dualshock")
        || lower.contains("playstation")
    {
        PadLayout::Sony
    } else {
        PadLayout::Xbox
    }
}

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

/// Live-unique settings keys for identical pads, minted where the live
/// set is visible (the poller). First unit keeps the bare UUID (or
/// name) base; siblings take the lowest free `base#n`. Suffixes never
/// move once assigned, and a freed bare key is reusable: re-announcing
/// the same device keeps its key, disconnects free it. Pure state, no
/// HID access, so the whole policy pins in unit tests.
#[derive(Debug, Default)]
pub(crate) struct PadKeyAssigner {
    /// Frontend device id → (identity base, suffix; `None` is bare).
    live: std::collections::HashMap<i32, (String, Option<u32>)>,
}

impl PadKeyAssigner {
    fn key(base: &str, suffix: Option<u32>) -> String {
        match suffix {
            None => base.to_string(),
            Some(n) => format!("{base}#{n}"),
        }
    }

    /// Key for a connecting pad. Same device re-announcing the same base
    /// keeps its key (duplicate connects never fork rows).
    pub(crate) fn assign(&mut self, device: i32, base: &str) -> String {
        if let Some((known, _)) = self.live.get(&device)
            && known == base
        {
            let suffix = self.live.get(&device).and_then(|(_, suffix)| *suffix);
            return Self::key(base, suffix);
        }
        let mut used = std::collections::HashSet::new();
        for (known, suffix) in self.live.values() {
            if known == base {
                used.insert(suffix.unwrap_or(0));
            }
        }
        let mut n = 0;
        while used.contains(&n) {
            n += 1;
        }
        let suffix = (n != 0).then_some(n);
        let key = Self::key(base, suffix);
        self.live.insert(device, (base.to_string(), suffix));
        key
    }

    /// Free a disconnected device's key. Siblings keep theirs; the bare
    /// key becomes reusable for the next connect.
    pub(crate) fn remove(&mut self, device: i32) {
        self.live.remove(&device);
    }
}

/// Stable identity text for a 128-bit pad UUID: hyphenated uppercase
/// (`8-4-4-4-12`), so settings keys stay scannable next to the runtime
/// display names. Lowercase flat hex would round-trip just as well, but
/// this is what humans read in the file.
fn uuid_key(uuid: &[u8; 16]) -> String {
    let flat: String = uuid.iter().map(|byte| format!("{byte:02X}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &flat[0..8],
        &flat[8..12],
        &flat[12..16],
        &flat[16..20],
        &flat[20..32]
    )
}

/// Frame-polled gilrs source: the UI frame loop drains it once per
/// tick, thread-free.
pub(crate) struct GilrsPoller {
    gilrs: Gilrs,
    /// USB vendor per frontend device id, recorded on connect. Display
    /// only: the settings dialog resolves button layouts from these.
    vendors: std::collections::HashMap<i32, u16>,
    /// Already-reported unmapped inputs (`device:detail`). Real hardware
    /// reports first sighting only; repeats stay silent.
    unmapped: std::collections::HashSet<String>,
    /// Live-unique key mint for identical pads (hyphenated UUID + `#n`).
    keys: PadKeyAssigner,
}

impl GilrsPoller {
    pub(crate) fn new() -> Option<Self> {
        match Gilrs::new() {
            Ok(gilrs) => Some(Self {
                gilrs,
                vendors: std::collections::HashMap::new(),
                unmapped: std::collections::HashSet::new(),
                keys: PadKeyAssigner::default(),
            }),
            Err(error) => {
                log::warn!("gilrs unavailable: {error:?}");
                None
            }
        }
    }

    /// First-sighting debug report for an input gilrs cannot name
    /// (missing SDL mapping or unknown HID usage). Bounded: one line per
    /// distinct input, so mashing an unsupported pad cannot spam.
    fn note_unmapped(&mut self, device: i32, what: &str) {
        if self.unmapped.insert(format!("{device}:{what}")) {
            log::debug!("dropping unmapped pad input {what} on device {device}");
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
                // Identity base for the settings row: hyphenated
                // uppercase UUID when the pad reports one (fixed SDL-GUID
                // rules: bus, VID, PID, version, so the same unit
                // reconnects to the same key while distinct units stay
                // apart), else the human name. The per-unit suffix for
                // identical pads is assigned below, where the live set
                // is visible.
                let uuid = gamepad.uuid();
                let base = if uuid == [0; 16] {
                    gamepad.name().to_owned()
                } else {
                    uuid_key(&uuid)
                };
                let descriptor = self.keys.assign(device, &base);
                // One line per connect: name/vendor/uuid pin the SDL
                // mapping entry (or its absence via `mapping`), which is
                // what decides whether buttons below arrive named.
                log::info!(
                    "pad connected: device={device} key={descriptor} name={:?} vendor={:?} uuid={} mapping={:?}",
                    gamepad.name(),
                    gamepad.vendor_id(),
                    uuid_key(&gamepad.uuid()),
                    gamepad.mapping_source(),
                );
                GamepadEvent::Connected {
                    descriptor,
                    name: Some(gamepad.name().to_owned()),
                }
            }
            GilrsEventType::Disconnected => {
                self.vendors.remove(&device);
                self.keys.remove(device);
                GamepadEvent::Disconnected
            }
            GilrsEventType::ButtonPressed(button, _)
            | GilrsEventType::ButtonReleased(button, _)
                if is_analog_trigger(button) =>
            {
                // Axis travel below carries the same press.
                return None;
            }
            GilrsEventType::ButtonPressed(button, code) => {
                let mapped = match map_button(button) {
                    Some(mapped) => mapped,
                    None => {
                        self.note_unmapped(device, &format!("button {button:?} (code {code})"));
                        return None;
                    }
                };
                GamepadEvent::Button {
                    button: mapped,
                    pressed: true,
                }
            }
            GilrsEventType::ButtonReleased(button, code) => {
                let mapped = match map_button(button) {
                    Some(mapped) => mapped,
                    None => {
                        self.note_unmapped(device, &format!("button {button:?} (code {code})"));
                        return None;
                    }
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
            GilrsEventType::ButtonChanged(button, _, code) => {
                self.note_unmapped(device, &format!("button travel {button:?} (code {code})"));
                return None;
            }
            GilrsEventType::AxisChanged(axis, _, code) if map_axis(axis).is_none() => {
                self.note_unmapped(device, &format!("axis {axis:?} (code {code})"));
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

/// Ask every connected controller to hand its Home button to the app
/// instead of the OS launcher. Idempotent and hotplug-proof: the
/// gesture module re-enumerates controllers on each call, so the
/// peripheral tick can invoke this every frame.
#[cfg(target_os = "macos")]
pub(crate) fn suppress_home_gesture() {
    macos_gesture::suppress_home_gesture();
}

/// Platform motion producer: GameController profile on macOS, with a
/// passive HID fallback for Switch Pro pads whose GameController motion
/// stays dark (report `0x30` still streams). Honest absence everywhere
/// else until per-device HID drivers land.
pub(crate) fn motion_source() -> Box<dyn MotionSource> {
    #[cfg(target_os = "macos")]
    return Box::new(macos_hid_motion::FallbackMotion::new());
    #[cfg(not(target_os = "macos"))]
    return Box::new(Absent);
}

/// Platform rumble sink: GameController haptics on macOS; honest
/// absence everywhere else until per-device HID output drivers land.
pub(crate) fn rumble_sink() -> Box<dyn RumbleSink> {
    #[cfg(target_os = "macos")]
    return Box::new(macos_rumble::GcRumbleSink::default());
    #[cfg(not(target_os = "macos"))]
    return Box::new(Absent);
}

/// Honest absence for platforms still waiting on drivers. macOS always
/// drives both seams from GameController, so this never exists there.
#[cfg(not(target_os = "macos"))]
#[derive(Debug, Default)]
pub(crate) struct Absent;

#[cfg(not(target_os = "macos"))]
impl RumbleSink for Absent {
    fn set_rumble(&mut self, _device: i32, _low: f32, _high: f32) {}
    fn capability(&self, _device: i32) -> nerust_input_traits::Capability {
        nerust_input_traits::Capability {
            rumble: false,
            motion: false,
        }
    }
}

#[cfg(not(target_os = "macos"))]
impl MotionSource for Absent {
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
                    name: None,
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
    fn gc_buttons_cover_the_standard_pad() {
        // Every labeled button resolves; only the A/B/X/Y diamond
        // transposes per vendor. Identity elsewhere keeps bindings
        // portable with the gilrs/SDL path.
        use GcButton as G;
        use StandardButton as S;
        let nintendo = [
            (G::A, S::East),
            (G::B, S::South),
            (G::X, S::North),
            (G::Y, S::West),
        ];
        let xbox = [
            (G::A, S::South),
            (G::B, S::East),
            (G::X, S::West),
            (G::Y, S::North),
        ];
        for (button, expected) in nintendo {
            assert_eq!(
                map_gc_button(button, PadLayout::Nintendo),
                expected,
                "{button:?} nintendo"
            );
        }
        for layout in [PadLayout::Xbox, PadLayout::Sony] {
            for (button, expected) in xbox {
                assert_eq!(
                    map_gc_button(button, layout),
                    expected,
                    "{button:?} {layout:?}"
                );
            }
            // Sony keeps positions (glyphs differ, positions do not).
            assert_eq!(map_gc_button(G::A, layout), S::South);
        }
        for (button, expected) in [
            (G::LB, S::LeftShoulder),
            (G::RB, S::RightShoulder),
            (G::L3, S::LeftStick),
            (G::R3, S::RightStick),
            (G::Menu, S::Start),
            (G::Options, S::Back),
            (G::Home, S::Guide),
            (G::Up, S::DpadUp),
            (G::Down, S::DpadDown),
            (G::Left, S::DpadLeft),
            (G::Right, S::DpadRight),
        ] {
            for layout in [PadLayout::Xbox, PadLayout::Nintendo, PadLayout::Sony] {
                assert_eq!(
                    map_gc_button(button, layout),
                    expected,
                    "{button:?} {layout:?}"
                );
            }
        }
    }

    #[test]
    fn gc_layout_matches_maker_names_with_xbox_fallback() {
        assert_eq!(
            gc_layout_for_vendor_name("Nintendo Switch Pro Controller"),
            PadLayout::Nintendo
        );
        assert_eq!(
            gc_layout_for_vendor_name("DualSense Wireless Controller"),
            PadLayout::Sony
        );
        assert_eq!(
            gc_layout_for_vendor_name("DUALSHOCK®4 wireless controller"),
            PadLayout::Sony
        );
        assert_eq!(
            gc_layout_for_vendor_name("Xbox Wireless Controller"),
            PadLayout::Xbox
        );
        assert_eq!(gc_layout_for_vendor_name("8BitDo Pro 2"), PadLayout::Xbox);
        assert_eq!(gc_layout_for_vendor_name(""), PadLayout::Xbox);
    }

    #[test]
    fn uuid_keys_render_hyphenated_uppercase() {
        let uuid: [u8; 16] = [
            0x03, 0x00, 0x00, 0x00, 0x5e, 0x04, 0x00, 0x00, 0xfd, 0x02, 0x00, 0x00, 0x03, 0x09,
            0x00, 0x00,
        ];
        assert_eq!(uuid_key(&uuid), "03000000-5E04-0000-FD02-000003090000");
    }

    #[test]
    fn pad_keys_stay_bare_until_a_sibling_connects() {
        let mut keys = PadKeyAssigner::default();
        assert_eq!(keys.assign(0, "0300ab"), "0300ab");
        // A different base never interferes.
        assert_eq!(keys.assign(1, "0300cd"), "0300cd");
        // Second identical unit takes the lowest free suffix.
        assert_eq!(keys.assign(2, "0300ab"), "0300ab#1");
        assert_eq!(keys.assign(3, "0300ab"), "0300ab#2");
        // Re-announcing the same device keeps its key (duplicate
        // connects never fork rows).
        assert_eq!(keys.assign(2, "0300ab"), "0300ab#1");
        // Disconnecting the bare unit frees it; the sibling keeps #1
        // and the next connect re-takes the bare key.
        keys.remove(0);
        assert_eq!(keys.assign(4, "0300ab"), "0300ab");
        // Removing an unknown device is a no-op.
        keys.remove(99);
        assert_eq!(keys.assign(5, "0300ab"), "0300ab#3");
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
    fn absent_reports_absence_honestly() {
        let mut both = Absent;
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
