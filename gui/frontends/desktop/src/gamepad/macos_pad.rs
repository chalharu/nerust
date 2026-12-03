//! macOS GameController input gap-filler. Some Bluetooth pads (notably
//! the Switch Pro) publish no HID input reports to gilrs clients at all:
//! the system routes everything through GameController, so gilrs sees the
//! connect but zero buttons. Polling the GameController profiles fills
//! exactly that gap with the same `GamepadEvent`s the gilrs path emits.
//!
//! Attribution lives one layer up (`SessionAdapter::poll_peripherals`):
//! batches pair with live gilrs pads by enumeration order, and only when
//! both sides see the same count. Anything else skips injection for that
//! frame rather than risk driving the wrong player. Events reuse the live
//! pad's device id, hence its slot and bindings, and exact duplicates
//! collapse in the session pressed-set.
//!
//! Sticks report GameController-frame values (y up-positive); the poller
//! converts to the cartridge frame (y down-positive) shared by every
//! backend.

use std::collections::HashMap;

use nerust_input_traits::{GamepadAxis, GamepadEvent, PadLayout};

use super::{GcButton, gc_layout_for_vendor_name, map_gc_button};
use objc2_game_controller::GCDevice;

/// Button slots in poll order: A/B/X/Y, shoulders, stick clicks, menu
/// row, Home, then the dpad.
const BUTTON_COUNT: usize = 15;
/// Axis slots in poll order: left/right stick x/y, then triggers.
const AXIS_COUNT: usize = 6;
/// GameController values are f32 in [-1, 1] (sticks) or [0, 1]
/// (triggers); smaller changes are sensor noise, never intent.
const AXIS_EPSILON: f32 = 0.001;

/// Per-controller edge state. A newcomer records silently: the first
/// poll never emits, so a connect-while-held never fires a phantom
/// press (its later release is a no-op downstream).
#[derive(Debug, Clone)]
struct PadState {
    buttons: [bool; BUTTON_COUNT],
    axes: [f32; AXIS_COUNT],
}

impl Default for PadState {
    fn default() -> Self {
        Self {
            buttons: [false; BUTTON_COUNT],
            axes: [0.0; AXIS_COUNT],
        }
    }
}

/// GameController input poller, drained once per frame on macOS.
/// Controllers key by object identity, so hotplug never misattributes
/// another pad's held state; newcomers stay silent for one frame.
/// Capability lines re-log whenever the controller set changes: layout
/// plus the connect-time support flags (motion profile presence,
/// haptics locality presence). Sensor-level motion detail is only
/// knowable once the cartridge demands motion and the poller activates
/// the sensors, so the connect line reports the profile, never more;
/// the motion poller logs the detail once when flow starts.
#[derive(Debug, Default)]
pub(crate) struct GcPadPoller {
    prev: HashMap<usize, PadState>,
    last_caps: Vec<(String, PadLayout, bool, bool)>,
}

impl GcPadPoller {
    pub(crate) fn poll(&mut self) -> Vec<Vec<GamepadEvent>> {
        let mut out = Vec::new();
        let mut caps = Vec::new();
        let mut next = HashMap::new();
        super::macos::for_each_controller(|controller| {
            // SAFETY: read-only profile/element getters on a live
            // controller; no callbacks fire, no aliasing writes happen
            // on this thread.
            unsafe {
                let Some(gamepad) = controller.extendedGamepad() else {
                    return;
                };
                let key = controller as *const _ as usize;
                let vendor: String = controller
                    .vendorName()
                    .map(|name| name.to_string())
                    .unwrap_or_default();
                let layout = gc_layout_for_vendor_name(&vendor);
                // Presence only, never activation: querying the profiles
                // leaves the sensors alone (the motion poller activates
                // them once the cartridge demands motion).
                let motion_profile = controller.motion().is_some();
                let haptics = controller
                    .haptics()
                    .map(|haptics| haptics.supportedLocalities().count() > 0)
                    .unwrap_or(false);
                caps.push((vendor, layout, motion_profile, haptics));
                let index = out.len();
                let mut buttons = [false; BUTTON_COUNT];
                let mut axes = [0.0; AXIS_COUNT];
                let pressed =
                    |input: &objc2_game_controller::GCControllerButtonInput| input.value() > 0.5;
                buttons[0] = pressed(&gamepad.buttonA());
                buttons[1] = pressed(&gamepad.buttonB());
                buttons[2] = pressed(&gamepad.buttonX());
                buttons[3] = pressed(&gamepad.buttonY());
                buttons[4] = pressed(&gamepad.leftShoulder());
                buttons[5] = pressed(&gamepad.rightShoulder());
                if let Some(click) = gamepad.leftThumbstickButton() {
                    buttons[6] = pressed(&click);
                }
                if let Some(click) = gamepad.rightThumbstickButton() {
                    buttons[7] = pressed(&click);
                }
                buttons[8] = pressed(&gamepad.buttonMenu());
                if let Some(options) = gamepad.buttonOptions() {
                    buttons[9] = pressed(&options);
                }
                if let Some(home) = gamepad.buttonHome() {
                    buttons[10] = pressed(&home);
                }
                let dpad = gamepad.dpad();
                buttons[11] = pressed(&dpad.up());
                buttons[12] = pressed(&dpad.down());
                buttons[13] = pressed(&dpad.left());
                buttons[14] = pressed(&dpad.right());
                let stick = gamepad.leftThumbstick();
                axes[0] = stick.xAxis().value() as f32;
                axes[1] = -(stick.yAxis().value() as f32);
                let stick = gamepad.rightThumbstick();
                axes[2] = stick.xAxis().value() as f32;
                axes[3] = -(stick.yAxis().value() as f32);
                axes[4] = gamepad.leftTrigger().value() as f32;
                axes[5] = gamepad.rightTrigger().value() as f32;
                const BUTTONS: [GcButton; BUTTON_COUNT] = [
                    GcButton::A,
                    GcButton::B,
                    GcButton::X,
                    GcButton::Y,
                    GcButton::LB,
                    GcButton::RB,
                    GcButton::L3,
                    GcButton::R3,
                    GcButton::Menu,
                    GcButton::Options,
                    GcButton::Home,
                    GcButton::Up,
                    GcButton::Down,
                    GcButton::Left,
                    GcButton::Right,
                ];
                const AXES: [GamepadAxis; AXIS_COUNT] = [
                    GamepadAxis::LeftStickX,
                    GamepadAxis::LeftStickY,
                    GamepadAxis::RightStickX,
                    GamepadAxis::RightStickY,
                    GamepadAxis::LeftTrigger,
                    GamepadAxis::RightTrigger,
                ];
                // Raw label plus positional target: one log run verifies
                // the Nintendo transpose without a second round trip.
                let mut events = Vec::new();
                if let Some(prev) = self.prev.get(&key) {
                    for (slot, raw) in BUTTONS.iter().enumerate() {
                        let mapped = map_gc_button(*raw, layout);
                        if buttons[slot] != prev.buttons[slot] {
                            log::debug!(
                                "gc button {raw:?} -> {mapped:?} pressed={} (controller {index})",
                                buttons[slot],
                            );
                            events.push(GamepadEvent::Button {
                                button: mapped,
                                pressed: buttons[slot],
                            });
                        }
                    }
                    for (slot, axis) in AXES.iter().enumerate() {
                        if (axes[slot] - prev.axes[slot]).abs() > AXIS_EPSILON {
                            events.push(GamepadEvent::Axis {
                                axis: *axis,
                                value: axes[slot],
                            });
                        }
                    }
                }
                next.insert(key, PadState { buttons, axes });
                out.push(events);
            }
        });
        self.prev = next;
        if caps != self.last_caps {
            for (index, (vendor, layout, motion_profile, haptics)) in caps.iter().enumerate() {
                log::info!(
                    "GameController input {index}: vendor={vendor:?} layout={layout:?} motion_profile={} haptics={}",
                    if *motion_profile { "yes" } else { "no" },
                    if *haptics { "yes" } else { "no" },
                );
            }
            self.last_caps = caps;
        }
        out
    }
}
