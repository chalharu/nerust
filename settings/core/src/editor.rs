use crate::model::{
    input::{
        KeyboardBinding, PadBinding, PersistedAttachmentId, PersistedControlId, ShortcutAction,
        ShortcutBinding,
    },
    snapshot::SettingsSnapshot,
};
use nerust_core_traits::identity::SystemId;
use nerust_input_traits::{Key, StandardButton};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureTarget {
    Binding {
        system: Box<dyn SystemId>,
        attachment: String,
        control: String,
    },
    /// One per-pad game-button override, named by device descriptor.
    PadBinding {
        system: Box<dyn SystemId>,
        pad: String,
        attachment: String,
        control: String,
    },
    /// One per-pad shortcut button, named by device descriptor. The
    /// keyboard column stays global (`Shortcut`); each pad owns its own
    /// button for the same action.
    PadShortcut {
        pad: String,
        action: ShortcutAction,
    },
    Shortcut(ShortcutAction),
}

impl CaptureTarget {
    /// Owning system for binding rows; shortcuts are global (`None`).
    pub fn system_id(&self) -> Option<&dyn SystemId> {
        match self {
            Self::Binding { system, .. } | Self::PadBinding { system, .. } => Some(system.as_ref()),
            Self::Shortcut(_) | Self::PadShortcut { .. } => None,
        }
    }

    /// Owning device descriptor for per-pad rows; `None` elsewhere.
    pub fn pad(&self) -> Option<&str> {
        match self {
            Self::PadBinding { pad, .. } | Self::PadShortcut { pad, .. } => Some(pad),
            _ => None,
        }
    }

    /// Emulated attachment for binding rows; shortcuts have none.
    pub fn attachment(&self) -> Option<&str> {
        match self {
            Self::Binding { attachment, .. } | Self::PadBinding { attachment, .. } => {
                Some(attachment)
            }
            Self::Shortcut(_) | Self::PadShortcut { .. } => None,
        }
    }

    /// Emulated control for binding rows; shortcuts have none.
    pub fn control(&self) -> Option<&str> {
        match self {
            Self::Binding { control, .. } | Self::PadBinding { control, .. } => Some(control),
            Self::Shortcut(_) | Self::PadShortcut { .. } => None,
        }
    }

    /// Shortcut action for shortcut rows; bindings have none.
    pub fn action(&self) -> Option<ShortcutAction> {
        match self {
            Self::Shortcut(action) | Self::PadShortcut { action, .. } => Some(*action),
            _ => None,
        }
    }
}

fn binding_key_for(
    snapshot: &SettingsSnapshot,
    system: &dyn nerust_core_traits::identity::SystemId,
    attachment: &str,
    control: &str,
) -> Option<Key> {
    snapshot
        .shared
        .input
        .systems
        .get(system)
        .and_then(|systems| systems.implicit_keyboard_profile())
        .and_then(|profile| {
            profile.bindings.iter().find(|binding| {
                binding.attachment.as_str() == attachment
                    && matches!(&binding.control, PersistedControlId::Digital(id) if id == control)
            })
        })
        .map(|binding| binding.key)
}

fn pad_game_button_for(
    snapshot: &SettingsSnapshot,
    system: &dyn nerust_core_traits::identity::SystemId,
    pad: &str,
    attachment: &str,
    control: &str,
) -> Option<StandardButton> {
    snapshot
        .shared
        .input
        .systems
        .get(system)
        .and_then(|systems| systems.pad_bindings.get(pad))
        .and_then(|bindings| {
            bindings.iter().find(|binding| {
                binding.attachment.as_str() == attachment
                    && matches!(&binding.control, PersistedControlId::Digital(id) if id == control)
            })
        })
        .map(|binding| binding.button)
}

fn shortcut_row_for<'a>(
    snapshot: &'a SettingsSnapshot,
    action: &ShortcutAction,
) -> Option<&'a ShortcutBinding> {
    snapshot
        .shared
        .input
        .shortcuts
        .keyboard
        .iter()
        .find(|binding| &binding.action == action)
}

pub fn current_binding_key(snapshot: &SettingsSnapshot, target: &CaptureTarget) -> Option<Key> {
    match target {
        CaptureTarget::Binding {
            system,
            attachment,
            control,
        } => binding_key_for(snapshot, system.as_ref(), attachment, control),
        CaptureTarget::Shortcut(action) => {
            shortcut_row_for(snapshot, action).and_then(|row| row.key)
        }
        CaptureTarget::PadBinding { .. } | CaptureTarget::PadShortcut { .. } => None,
    }
}

pub fn current_pad_binding(
    snapshot: &SettingsSnapshot,
    target: &CaptureTarget,
) -> Option<StandardButton> {
    match target {
        CaptureTarget::PadShortcut { pad, action } => {
            shortcut_row_for(snapshot, action).and_then(|row| row.pads.get(pad).copied())
        }
        _ => None,
    }
}

pub fn current_pad_game_binding(
    snapshot: &SettingsSnapshot,
    target: &CaptureTarget,
) -> Option<StandardButton> {
    match target {
        CaptureTarget::PadBinding {
            system,
            pad,
            attachment,
            control,
        } => pad_game_button_for(snapshot, system.as_ref(), pad, attachment, control),
        _ => None,
    }
}

pub fn apply_capture_target(
    snapshot: &mut SettingsSnapshot,
    target: &CaptureTarget,
    key: Option<Key>,
) {
    match target {
        CaptureTarget::Binding {
            system,
            attachment,
            control,
        } => {
            let profile = snapshot
                .shared
                .input
                .systems
                .entry(system.clone_box())
                .or_default()
                .implicit_keyboard_profile_mut();
            profile.bindings.retain(|binding| {
                !(binding.attachment.as_str() == attachment
                    && matches!(&binding.control, PersistedControlId::Digital(id) if id == control))
            });
            if let Some(key) = key {
                profile.bindings.push(KeyboardBinding {
                    attachment: PersistedAttachmentId::new(attachment.clone()),
                    control: PersistedControlId::digital(control.clone()),
                    key,
                });
            }
        }
        CaptureTarget::Shortcut(action) => {
            if let Some(binding) = snapshot
                .shared
                .input
                .shortcuts
                .keyboard
                .iter_mut()
                .find(|b| b.action == *action)
            {
                binding.key = key;
            }
        }
        // Keyboard capture never lands on a pad-mapping or per-pad
        // shortcut row.
        CaptureTarget::PadBinding { .. } | CaptureTarget::PadShortcut { .. } => {}
    }
}

/// Apply one captured pad button; game binding rows report `false`.
pub fn apply_capture_pad_target(
    snapshot: &mut SettingsSnapshot,
    target: &CaptureTarget,
    button: Option<StandardButton>,
) -> bool {
    match target {
        CaptureTarget::PadShortcut { pad, action } => {
            if let Some(binding) = snapshot
                .shared
                .input
                .shortcuts
                .keyboard
                .iter_mut()
                .find(|b| b.action == *action)
            {
                match button {
                    Some(button) => {
                        binding.pads.insert(pad.clone(), button);
                    }
                    None => {
                        binding.pads.remove(pad.as_str());
                    }
                }
            }
            true
        }
        CaptureTarget::PadBinding {
            system,
            pad,
            attachment,
            control,
        } => {
            // Missing systems and devices materialize.
            let settings = snapshot
                .shared
                .input
                .systems
                .entry(system.clone_box())
                .or_default();
            let bindings = settings.pad_bindings.entry(pad.clone()).or_default();
            bindings.retain(|binding| {
                !(binding.attachment.as_str() == attachment
                    && matches!(&binding.control, PersistedControlId::Digital(id) if id == control))
            });
            if let Some(button) = button {
                bindings.push(PadBinding {
                    attachment: PersistedAttachmentId::new(attachment.clone()),
                    control: PersistedControlId::digital(control.clone()),
                    button,
                });
            }
            true
        }
        CaptureTarget::Shortcut(_) => {
            log::warn!("ignoring pad capture on a keyboard shortcut row");
            false
        }
        CaptureTarget::Binding { .. } => {
            log::warn!("ignoring pad capture on a game binding row");
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::model::{
        app_state::DesktopAppState,
        input::{
            InputSettings, KeyboardBinding, PersistedControlId, ShortcutAction, ShortcutBinding,
            ShortcutSettings, SystemInputSettings,
        },
        local::HostBackendLocalSettings,
        shared::DesktopSharedSettings,
        snapshot::SettingsSnapshot,
    };
    use nerust_core_traits::declare_system_id;
    use nerust_input_traits::Key;

    use super::*;

    declare_system_id!(pub TestSysId, "test");

    fn snapshot_with_binding(attachment: &str, control: &str, key: Key) -> SettingsSnapshot {
        let mut snapshot = SettingsSnapshot {
            shared: DesktopSharedSettings::default(),
            local: HostBackendLocalSettings::default(),
            app_state: DesktopAppState::default(),
        };
        let mut sys = SystemInputSettings::default();
        let profile = sys.implicit_keyboard_profile_mut();
        profile.bindings.push(KeyboardBinding::new(
            attachment.to_string(),
            PersistedControlId::digital(control.to_string()),
            key,
        ));
        snapshot
            .shared
            .input
            .systems
            .insert(Box::new(TestSysId), sys);
        snapshot
    }

    #[test]
    fn current_binding_key_finds_existing() {
        let snapshot = snapshot_with_binding("test.att", "test.ctrl", Key::KeyZ);
        let target = CaptureTarget::Binding {
            system: Box::new(TestSysId),
            attachment: "test.att".into(),
            control: "test.ctrl".into(),
        };
        assert_eq!(current_binding_key(&snapshot, &target), Some(Key::KeyZ));
    }

    #[test]
    fn digital_capture_never_reads_or_removes_an_analog_id_with_the_same_text() {
        let mut snapshot = snapshot_with_binding("test.att", "test.ctrl", Key::KeyZ);
        let target = CaptureTarget::Binding {
            system: Box::new(TestSysId),
            attachment: "test.att".into(),
            control: "test.ctrl".into(),
        };
        let profile = snapshot
            .shared
            .input
            .systems
            .values_mut()
            .next()
            .unwrap()
            .implicit_keyboard_profile_mut();
        profile.bindings.insert(
            0,
            KeyboardBinding::new(
                "test.att",
                PersistedControlId::analog("test.ctrl"),
                Key::KeyX,
            ),
        );
        assert_eq!(current_binding_key(&snapshot, &target), Some(Key::KeyZ));
        apply_capture_target(&mut snapshot, &target, Some(Key::KeyA));
        assert_eq!(current_binding_key(&snapshot, &target), Some(Key::KeyA));
        apply_capture_target(&mut snapshot, &target, None);
        assert_eq!(current_binding_key(&snapshot, &target), None);
        let profile = snapshot
            .shared
            .input
            .systems
            .values()
            .next()
            .unwrap()
            .implicit_keyboard_profile()
            .unwrap();
        assert_eq!(profile.bindings.len(), 1);
        assert_eq!(
            profile.bindings[0].control,
            PersistedControlId::analog("test.ctrl")
        );
        assert_eq!(profile.bindings[0].key, Key::KeyX);
    }

    #[test]
    fn pad_capture_lands_on_shortcuts_never_on_bindings() {
        use crate::model::input::default_shortcut_bindings;
        use nerust_input_traits::StandardButton;
        let mut snapshot = snapshot_with_binding("test.att", "test.ctrl", Key::KeyZ);
        snapshot.shared.input.shortcuts.keyboard = default_shortcut_bindings();
        let shortcut = CaptureTarget::PadShortcut {
            pad: "pad-a".to_string(),
            action: ShortcutAction::TogglePause,
        };
        assert!(apply_capture_pad_target(
            &mut snapshot,
            &shortcut,
            Some(StandardButton::Start)
        ));
        assert_eq!(
            current_pad_binding(&snapshot, &shortcut),
            Some(StandardButton::Start),
            "the device column takes the press"
        );
        let other = CaptureTarget::PadShortcut {
            pad: "pad-b".to_string(),
            action: ShortcutAction::TogglePause,
        };
        assert_eq!(
            current_pad_binding(&snapshot, &other),
            None,
            "other devices stay unbound"
        );
        assert!(apply_capture_pad_target(&mut snapshot, &shortcut, None));
        assert_eq!(current_pad_binding(&snapshot, &shortcut), None);
        let binding = CaptureTarget::Binding {
            system: Box::new(TestSysId),
            attachment: "test.att".into(),
            control: "test.ctrl".into(),
        };
        assert!(!apply_capture_pad_target(
            &mut snapshot,
            &binding,
            Some(StandardButton::Start)
        ));
        assert_eq!(current_pad_binding(&snapshot, &binding), None);
        assert_eq!(current_binding_key(&snapshot, &binding), Some(Key::KeyZ));
    }

    #[test]
    fn current_binding_key_returns_none_for_missing() {
        let snapshot = snapshot_with_binding("test.att", "test.ctrl", Key::KeyZ);
        let target = CaptureTarget::Binding {
            system: Box::new(TestSysId),
            attachment: "test.att".into(),
            control: "other.ctrl".into(),
        };
        assert_eq!(current_binding_key(&snapshot, &target), None);
    }

    #[test]
    fn apply_capture_target_adds_binding() {
        let mut snapshot = snapshot_with_binding("test.att", "existing.ctrl", Key::KeyX);
        let target = CaptureTarget::Binding {
            system: Box::new(TestSysId),
            attachment: "test.att".into(),
            control: "new.ctrl".into(),
        };
        apply_capture_target(&mut snapshot, &target, Some(Key::KeyA));
        let result = current_binding_key(&snapshot, &target);
        assert_eq!(result, Some(Key::KeyA));
    }

    #[test]
    fn apply_capture_target_clears_binding() {
        let mut snapshot = snapshot_with_binding("test.att", "test.ctrl", Key::KeyZ);
        let target = CaptureTarget::Binding {
            system: Box::new(TestSysId),
            attachment: "test.att".into(),
            control: "test.ctrl".into(),
        };
        apply_capture_target(&mut snapshot, &target, None);
        let result = current_binding_key(&snapshot, &target);
        assert_eq!(result, None);
    }

    #[test]
    fn apply_capture_target_shortcut() {
        let mut snapshot = SettingsSnapshot {
            shared: DesktopSharedSettings {
                input: InputSettings {
                    shortcuts: ShortcutSettings {
                        keyboard: vec![ShortcutBinding {
                            action: ShortcutAction::TogglePause,
                            key: None,
                            pads: Default::default(),
                        }],
                    },
                    ..Default::default()
                },
                ..Default::default()
            },
            local: HostBackendLocalSettings::default(),
            app_state: DesktopAppState::default(),
        };
        let target = CaptureTarget::Shortcut(ShortcutAction::TogglePause);
        apply_capture_target(&mut snapshot, &target, Some(Key::Space));
        let result = current_binding_key(&snapshot, &target);
        assert_eq!(result, Some(Key::Space));
    }

    #[test]
    fn current_binding_label_returns_key_name() {
        let snapshot = snapshot_with_binding("test.att", "test.ctrl", Key::KeyZ);
        let target = CaptureTarget::Binding {
            system: Box::new(TestSysId),
            attachment: "test.att".into(),
            control: "test.ctrl".into(),
        };
        let label = current_binding_key(&snapshot, &target).map(|key| key.label());
        assert_eq!(label, Some("Z"));
    }

    fn pad_target(pad: &str) -> CaptureTarget {
        CaptureTarget::PadBinding {
            system: Box::new(TestSysId),
            pad: pad.to_string(),
            attachment: "test.att".into(),
            control: "test.ctrl".into(),
        }
    }

    #[test]
    fn pad_game_binding_round_trips_per_pad() {
        use nerust_input_traits::StandardButton;
        let mut snapshot = snapshot_with_binding("test.att", "test.ctrl", Key::KeyZ);
        let first = pad_target("pad-a");
        let second = pad_target("pad-b");
        assert_eq!(current_pad_game_binding(&snapshot, &first), None);
        assert!(apply_capture_pad_target(
            &mut snapshot,
            &first,
            Some(StandardButton::East)
        ));
        assert_eq!(
            current_pad_game_binding(&snapshot, &first),
            Some(StandardButton::East)
        );
        // Pads stay independent; the keyboard binding is untouched.
        assert_eq!(current_pad_game_binding(&snapshot, &second), None);
        assert_eq!(
            current_binding_key(
                &snapshot,
                &CaptureTarget::Binding {
                    system: Box::new(TestSysId),
                    attachment: "test.att".into(),
                    control: "test.ctrl".into(),
                }
            ),
            Some(Key::KeyZ)
        );
        // Re-capture replaces; clear removes the override.
        assert!(apply_capture_pad_target(
            &mut snapshot,
            &first,
            Some(StandardButton::West)
        ));
        assert_eq!(
            current_pad_game_binding(&snapshot, &first),
            Some(StandardButton::West)
        );
        assert!(apply_capture_pad_target(&mut snapshot, &first, None));
        assert_eq!(current_pad_game_binding(&snapshot, &first), None);
    }

    #[test]
    fn pad_game_binding_grows_tables_for_new_pads() {
        use nerust_input_traits::StandardButton;
        let mut snapshot = snapshot_with_binding("test.att", "test.ctrl", Key::KeyZ);
        assert!(apply_capture_pad_target(
            &mut snapshot,
            &pad_target("pad-far"),
            Some(StandardButton::South)
        ));
        assert_eq!(
            current_pad_game_binding(&snapshot, &pad_target("pad-far")),
            Some(StandardButton::South)
        );
    }

    #[test]
    fn pad_game_binding_ignores_keyboard_capture() {
        let mut snapshot = snapshot_with_binding("test.att", "test.ctrl", Key::KeyZ);
        let target = pad_target("pad-a");
        apply_capture_target(&mut snapshot, &target, Some(Key::KeyA));
        assert_eq!(current_pad_game_binding(&snapshot, &target), None);
        assert_eq!(current_binding_key(&snapshot, &target), None);
    }
}
