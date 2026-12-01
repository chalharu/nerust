use nerust_settings_core::model::input::DEADZONE_MAX_PERCENT;

use super::{
    dto::{GamepadTabView, PadPortView},
    editor::SettingsEditor,
    property::ReadOnlyObservableProperty,
};

/// Sub-view model for the per-pad gamepads screen: each device row
/// carries its own deadzone plus its player port.
/// Projected once per editor state, global like shortcuts (pads are not
/// per-system, though their button overrides are).
#[derive(Clone)]
pub struct GamepadViewModel {
    editor: SettingsEditor,
    pub view: ReadOnlyObservableProperty<GamepadTabView>,
}

impl GamepadViewModel {
    pub fn new(editor: &SettingsEditor) -> Self {
        let current = editor.current();
        let initial = project_view(&current);
        drop(current);
        let view = editor
            .projections()
            .register("gamepads", initial, project_view);
        Self {
            editor: editor.clone(),
            view,
        }
    }

    /// Stick deadzone for one device in percent, clamped
    /// to the schema range. Sticks vary per unit, so the deadzone rides
    /// the pad, never a global.
    pub fn set_deadzone(
        &self,
        device: &str,
        percent: u8,
    ) -> Result<(), super::editor::ViewModelError> {
        self.update_pad(device, |ports, device| {
            ports
                .entry(device.to_string())
                .or_default()
                .deadzone_percent = percent.min(DEADZONE_MAX_PERCENT);
        })
    }

    /// Port for one device (`None` parks it). Assigning a
    /// port clears the same port on every other pad (exclusive assign:
    /// one player, one pad), mirroring the Android radio semantics.
    pub fn set_pad_port(
        &self,
        device: &str,
        port: Option<usize>,
    ) -> Result<(), super::editor::ViewModelError> {
        self.update_pad(device, |ports, device| {
            if let Some(port) = port {
                for (other_device, other) in ports.iter_mut() {
                    if other_device != device && other.slot == Some(port) {
                        other.slot = None;
                    }
                }
            }
            ports.entry(device.to_string()).or_default().slot = port;
        })
    }

    /// Park every pad holding one port (the radio `None` choice).
    /// Same exclusive-assign rule as [`Self::set_pad_port`], port-wide.
    pub fn clear_port(&self, port: usize) -> Result<(), super::editor::ViewModelError> {
        self.editor.transact(|state| {
            for entry in state
                .draft_mut()
                .shared
                .input
                .gamepad
                .pad_ports
                .values_mut()
            {
                if entry.slot == Some(port) {
                    entry.slot = None;
                }
            }
            Ok(())
        })
    }

    /// Physical dpad enable for one device: `false` parks the hat (sticks
    /// still drive through their substitutes), `true` restores it.
    /// Same guard as the port setter.
    pub fn set_dpad_enabled(
        &self,
        device: &str,
        enabled: bool,
    ) -> Result<(), super::editor::ViewModelError> {
        self.update_pad(device, |ports, device| {
            ports.entry(device.to_string()).or_default().dpad_enabled = enabled;
        })
    }

    /// Stick enables for one device: `false` parks the stick neutral (no
    /// axis, no substitutes), `true` restores it. Same guard as the port
    /// setter.
    pub fn set_left_stick_enabled(
        &self,
        device: &str,
        enabled: bool,
    ) -> Result<(), super::editor::ViewModelError> {
        self.update_pad(device, |ports, device| {
            ports
                .entry(device.to_string())
                .or_default()
                .left_stick_enabled = enabled;
        })
    }

    /// Right-stick twin of [`Self::set_left_stick_enabled`].
    pub fn set_right_stick_enabled(
        &self,
        device: &str,
        enabled: bool,
    ) -> Result<(), super::editor::ViewModelError> {
        self.update_pad(device, |ports, device| {
            ports
                .entry(device.to_string())
                .or_default()
                .right_stick_enabled = enabled;
        })
    }

    /// One write to a device's port state; missing devices materialize
    /// so a newly connected pad is configurable the moment its screen
    /// exists. The closure sees the whole table plus its own device, so
    /// port assignment can clear same-port rivals.
    fn update_pad(
        &self,
        device: &str,
        update: impl FnOnce(
            &mut std::collections::BTreeMap<String, nerust_settings_core::model::input::PadPort>,
            &str,
        ),
    ) -> Result<(), super::editor::ViewModelError> {
        self.editor.transact(|state| {
            let ports = &mut state.draft_mut().shared.input.gamepad.pad_ports;
            ports
                .entry(device.to_string())
                .or_insert_with(nerust_settings_core::model::input::PadPort::default);
            update(ports, device);
            Ok(())
        })
    }
}

fn project_view(state: &super::EditorState) -> GamepadTabView {
    let gamepad = &state.draft.shared.input.gamepad;
    GamepadTabView {
        pads: gamepad
            .pad_ports
            .iter()
            .map(|(device, port)| PadPortView {
                device: device.clone(),
                port: port.slot,
                deadzone: port.deadzone_percent,
                dpad_enabled: port.dpad_enabled,
                left_stick_enabled: port.left_stick_enabled,
                right_stick_enabled: port.right_stick_enabled,
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use crate::settings::test_support::test_vm;

    #[test]
    fn gamepads_project_defaults_and_accept_edits() {
        fn port(vm: &super::super::SettingsViewModel, device: &str) -> Option<usize> {
            vm.gamepads
                .view
                .get()
                .pads
                .iter()
                .find(|row| row.device == device)
                .and_then(|row| row.port)
        }
        fn deadzone(vm: &super::super::SettingsViewModel, device: &str) -> u8 {
            vm.gamepads
                .view
                .get()
                .pads
                .iter()
                .find(|row| row.device == device)
                .map(|row| row.deadzone)
                .unwrap()
        }
        let vm = test_vm();
        assert!(
            vm.gamepads.view.get().pads.is_empty(),
            "no rows until a device is configured"
        );
        vm.gamepads.set_deadzone("pad-a", 25).unwrap();
        assert_eq!(deadzone(&vm, "pad-a"), 25);
        vm.gamepads.set_deadzone("pad-a", 200).unwrap();
        assert_eq!(deadzone(&vm, "pad-a"), 90);
        // Pads tune independently.
        vm.gamepads.set_deadzone("pad-b", 10).unwrap();
        assert_eq!(deadzone(&vm, "pad-b"), 10);
        assert_eq!(deadzone(&vm, "pad-a"), 90);
        vm.gamepads.set_pad_port("pad-a", Some(1)).unwrap();
        assert_eq!(port(&vm, "pad-a"), Some(1));
        // Unknown devices materialize instead of erroring, so a new pad
        // is configurable the moment it appears.
        vm.gamepads.set_pad_port("pad-far", Some(0)).unwrap();
        assert_eq!(port(&vm, "pad-far"), Some(0));
        vm.gamepads.set_deadzone("pad-far", 10).unwrap();
        assert_eq!(deadzone(&vm, "pad-far"), 10);
    }

    #[test]
    fn set_pad_port_clears_same_port_rivals() {
        let vm = test_vm();
        vm.gamepads.set_pad_port("pad-a", Some(0)).unwrap();
        vm.gamepads.set_pad_port("pad-b", Some(1)).unwrap();
        // Taking player 1 with pad B parks pad A: one player, one pad.
        vm.gamepads.set_pad_port("pad-b", Some(0)).unwrap();
        let view = vm.gamepads.view.get();
        let port = |device: &str| {
            view.pads
                .iter()
                .find(|row| row.device == device)
                .and_then(|row| row.port)
        };
        assert_eq!(port("pad-b"), Some(0));
        assert_eq!(port("pad-a"), None);
        // Parking never clears rivals.
        vm.gamepads.set_pad_port("pad-b", None).unwrap();
        let view = vm.gamepads.view.get();
        let port = |device: &str| {
            view.pads
                .iter()
                .find(|row| row.device == device)
                .and_then(|row| row.port)
        };
        assert_eq!(port("pad-b"), None);
        assert_eq!(port("pad-a"), None);
    }
}
