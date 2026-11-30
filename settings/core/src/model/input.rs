use std::collections::{BTreeMap, HashMap};

use nerust_core_traits::identity::SystemId;
use nerust_input_traits::Key;
use nerust_input_traits::{AttachmentId, DigitalControlId, StandardButton};

pub const IMPLICIT_PROFILE_ID: &str = "default";

/// Default stick deadzone in percent.
pub const DEFAULT_DEADZONE_PERCENT: u8 = 10;

/// Hard ceiling for per-pad deadzones in percent: the schema range for
/// file-loaded and direct sets. The desktop slider spans it; Android
/// offers `DEADZONE_STEPS`, so files may carry values off that list.
pub const DEADZONE_MAX_PERCENT: u8 = 90;

/// Deadzone choices offered by the settings UI (common range; the schema
/// ceiling above stays wider for worn sticks and file-loaded values).
pub const DEADZONE_STEPS: [u8; 7] = [0, 5, 10, 15, 20, 25, 30];

#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct InputSettings {
    pub systems: HashMap<Box<dyn SystemId>, SystemInputSettings>,
    pub shortcuts: ShortcutSettings,
    pub gamepad: GamepadSettings,
}

/// Pad-level preferences shared by every system.
///
/// Open tables, not fixed ports: one entry per affinity-order pad,
/// grown on demand as new pads appear. Ranks are device-stable, not
/// boot-stable: `device_order` remembers every known device, so a
/// reconnect (even after a restart) reuses its rank — and its slot,
/// deadzone, and overrides — while a new device appends a fresh row.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct GamepadSettings {
    pub pad_ports: Vec<PadPort>,
    /// Known device descriptors in rank order (append-only): rank `i`
    /// names `device_order[i]`'s pad. Learned on connect, persisted
    /// with the settings, so ranks survive restarts. Descriptors round
    /// through the session topology, never the wire: two identical pads
    /// sharing one name still share one rank (descriptor-identity
    /// trade-off, same as before).
    #[serde(default)]
    pub device_order: Vec<String>,
}

/// One affinity-order pad: its player slot, per-device switches,
/// and stick deadzone. Stick/trigger routing is automatic (see the
/// session input policy): digital-only consoles get stick substitutes
/// and trigger doubling, analog consoles take the raw axes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct PadPort {
    pub slot: Option<usize>,
    #[serde(default = "default_pad_deadzone")]
    pub deadzone_percent: u8,
    /// Physical dpad enable per pad. True by default (and for old saves
    /// missing the field): the pad screen parks it when off.
    #[serde(default = "default_dpad_enabled")]
    pub dpad_enabled: bool,
    /// Stick enables per pad. True by default (and for old saves missing
    /// the fields): a switched-off stick reads neutral, so neither its
    /// axis nor its dpad substitutes drive anything.
    #[serde(default = "default_stick_enabled")]
    pub left_stick_enabled: bool,
    #[serde(default = "default_stick_enabled")]
    pub right_stick_enabled: bool,
}

fn default_pad_deadzone() -> u8 {
    DEFAULT_DEADZONE_PERCENT
}

fn default_dpad_enabled() -> bool {
    true
}

fn default_stick_enabled() -> bool {
    true
}

impl Default for PadPort {
    fn default() -> Self {
        Self {
            slot: None,
            deadzone_percent: DEFAULT_DEADZONE_PERCENT,
            dpad_enabled: true,
            left_stick_enabled: true,
            right_stick_enabled: true,
        }
    }
}

impl Default for GamepadSettings {
    fn default() -> Self {
        Self {
            // Rank 0 keeps Player 1, so the first pad ever connected
            // drives immediately. Every other row parks: connect-time
            // auto-claim assigns the lowest live-free slot, so swapping
            // one pad for another keeps Player 1 without opening the
            // dialog (a presumptuous Player-2 default would pin the new
            // pad away from a free Player 1 instead).
            pad_ports: vec![
                PadPort {
                    slot: Some(0),
                    ..PadPort::default()
                },
                PadPort::default(),
                PadPort::default(),
                PadPort::default(),
            ],
            device_order: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct SystemInputSettings {
    pub keyboard_profiles: BTreeMap<String, KeyboardProfile>,
    /// Per-pad game-button overrides, indexed by affinity-order pad.
    /// Sparse: entries name only remapped `(attachment, control)` pairs;
    /// everything else falls back to the fixed standard layout, so an
    /// empty table behaves exactly like the old build. Absolute
    /// attachments (like keyboard bindings): an explicit entry wins over
    /// the pad's player-slot routing. Grows with `pad_ports`.
    pub pad_bindings: Vec<Vec<PadBinding>>,
}

impl SystemInputSettings {
    pub fn implicit_keyboard_profile(&self) -> Option<&KeyboardProfile> {
        self.keyboard_profiles.get(IMPLICIT_PROFILE_ID)
    }

    pub fn implicit_keyboard_profile_mut(&mut self) -> &mut KeyboardProfile {
        self.keyboard_profiles
            .entry(IMPLICIT_PROFILE_ID.to_string())
            .or_default()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct KeyboardProfile {
    pub bindings: Vec<KeyboardBinding>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct KeyboardBinding {
    pub attachment: PersistedAttachmentId,
    pub control: PersistedControlId,
    pub key: Key,
}

impl KeyboardBinding {
    pub fn new(attachment: impl Into<String>, control: PersistedControlId, key: Key) -> Self {
        Self {
            attachment: PersistedAttachmentId::new(attachment),
            control,
            key,
        }
    }
}

/// One per-pad game-button override: `(attachment, control)` driven by
/// `button` instead of the fixed standard layout. Digital controls only;
/// analog sticks keep the standard path (session ignores non-digital
/// entries). Sparse by design: reset clears the pad's vec.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PadBinding {
    pub attachment: PersistedAttachmentId,
    pub control: PersistedControlId,
    pub button: StandardButton,
}

impl PadBinding {
    pub fn new(
        attachment: impl Into<String>,
        control: PersistedControlId,
        button: StandardButton,
    ) -> Self {
        Self {
            attachment: PersistedAttachmentId::new(attachment.into()),
            control,
            button,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct ShortcutSettings {
    pub keyboard: Vec<ShortcutBinding>,
}

/// Canonical default shortcut bindings (single source: the seeder and
/// the defaults use this). Pad buttons are per-pad: pad 0 and pad 1
/// pause with Guide out of the box, matching their default assignment.
pub fn default_shortcut_bindings() -> Vec<ShortcutBinding> {
    vec![
        ShortcutBinding {
            action: ShortcutAction::TogglePause,
            key: Some(Key::Space),
            pads: vec![Some(StandardButton::Guide), Some(StandardButton::Guide)],
        },
        ShortcutBinding {
            action: ShortcutAction::SaveActiveSlot,
            key: Some(Key::F5),
            pads: Vec::new(),
        },
        ShortcutBinding {
            action: ShortcutAction::SelectNextSlot,
            key: Some(Key::F6),
            pads: Vec::new(),
        },
        ShortcutBinding {
            action: ShortcutAction::SelectPreviousSlot,
            key: Some(Key::F7),
            pads: Vec::new(),
        },
        ShortcutBinding {
            action: ShortcutAction::LoadActiveSlot,
            key: Some(Key::F8),
            pads: Vec::new(),
        },
        ShortcutBinding {
            action: ShortcutAction::ToggleFullscreen,
            key: Some(Key::F11),
            pads: Vec::new(),
        },
        ShortcutBinding {
            action: ShortcutAction::Reset,
            key: None,
            pads: Vec::new(),
        },
        ShortcutBinding {
            action: ShortcutAction::OpenDebugger,
            key: Some(Key::F4),
            pads: Vec::new(),
        },
    ]
}

/// Display label for an action's current binding (`F4`, `Space`),
/// or `None` when the action is unbound. Menu builders use this so
/// rebinding (or unbinding) in Settings updates the advertised
/// shortcut instead of showing a stale hardcoded default.
pub fn shortcut_key_label(
    bindings: &[ShortcutBinding],
    action: ShortcutAction,
) -> Option<&'static str> {
    bindings
        .iter()
        .find(|binding| binding.action == action)
        .and_then(|binding| binding.key.as_ref())
        .map(|key| key.label())
}

/// Pad shortcut conflicts: one button driving two or more actions on
/// the same pad. Pads are independent (the same button on another pad
/// is fine), so conflicts key on `(pad, button)`. First binding still
/// wins at runtime; this only feeds validation.
pub fn pad_shortcut_conflicts(
    bindings: &[ShortcutBinding],
) -> std::collections::BTreeMap<(usize, StandardButton), Vec<ShortcutAction>> {
    let mut by_button =
        std::collections::BTreeMap::<(usize, StandardButton), Vec<ShortcutAction>>::new();
    for binding in bindings {
        for (pad, button) in binding
            .pads
            .iter()
            .enumerate()
            .filter_map(|(pad, button)| button.map(|button| (pad, button)))
        {
            by_button
                .entry((pad, button))
                .or_default()
                .push(binding.action);
        }
    }
    by_button.retain(|_, targets| targets.len() > 1);
    by_button
}

/// Per-pad mapping conflicts: one button driving two or more controls on
/// the same pad. The second control never fires (first entry wins in the
/// session map), so the settings screen must surface it instead of
/// silently dropping the press. Two buttons driving one control is fine
/// (the field OR-merges), so only the button side is reported.
pub fn pad_game_binding_conflicts(
    bindings: &[PadBinding],
) -> std::collections::BTreeMap<StandardButton, Vec<(&str, &str)>> {
    let mut by_button = std::collections::BTreeMap::<StandardButton, Vec<(&str, &str)>>::new();
    for binding in bindings {
        if matches!(binding.control, PersistedControlId::Digital(_)) {
            by_button
                .entry(binding.button)
                .or_default()
                .push((binding.attachment.as_str(), binding.control.as_str()));
        }
    }
    by_button.retain(|_, targets| targets.len() > 1);
    by_button
}

/// Migrate persisted shortcuts forward: append defaults for actions
/// the file predates (e.g. `OpenDebugger` on files seeded before it
/// existed). User bindings are never touched; when the default key is
/// already taken by another action the migrated entry stays unbound
/// (visible and rebindable in Settings) instead of stealing the key.
pub fn ensure_default_shortcuts(settings: &mut ShortcutSettings) {
    for default in default_shortcut_bindings() {
        if settings
            .keyboard
            .iter()
            .any(|binding| binding.action == default.action)
        {
            continue;
        }
        let key = match default.key {
            Some(key)
                if settings
                    .keyboard
                    .iter()
                    .any(|binding| binding.key == Some(key)) =>
            {
                None
            }
            key => key,
        };
        settings.keyboard.push(ShortcutBinding {
            action: default.action,
            key,
            pads: default.pads,
        });
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ShortcutBinding {
    pub action: ShortcutAction,
    pub key: Option<Key>,
    /// Per-pad shortcut buttons, session-indexed like `pad_ports`: entry
    /// `i` is pad `i`'s button for this action. Missing entries read as
    /// unbound; only the pads listed here fire the action.
    #[serde(default)]
    pub pads: Vec<Option<StandardButton>>,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum ShortcutAction {
    TogglePause,
    SaveActiveSlot,
    SelectNextSlot,
    SelectPreviousSlot,
    LoadActiveSlot,
    ToggleFullscreen,
    Reset,
    /// Open the debugger window (default F4). Schema-driven like
    /// every other shortcut: users rebind or unbind it in Settings.
    OpenDebugger,
}

#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub struct PersistedAttachmentId(String);

impl PersistedAttachmentId {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

impl PartialEq<AttachmentId> for PersistedAttachmentId {
    fn eq(&self, other: &AttachmentId) -> bool {
        self.0 == other.as_str()
    }
}

#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum PersistedControlId {
    Digital(String),
    Analog(String),
}

impl PersistedControlId {
    pub fn digital(value: impl Into<String>) -> Self {
        Self::Digital(value.into())
    }

    pub fn analog(value: impl Into<String>) -> Self {
        Self::Analog(value.into())
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::Digital(value) | Self::Analog(value) => value.as_str(),
        }
    }
}

impl PartialEq<DigitalControlId> for PersistedControlId {
    fn eq(&self, other: &DigitalControlId) -> bool {
        matches!(self, Self::Digital(v) if v == other.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pad_shortcut_conflicts_groups_shared_buttons_per_pad() {
        use super::pad_shortcut_conflicts;
        let defaults = default_shortcut_bindings();
        assert!(pad_shortcut_conflicts(&defaults).is_empty());
        // Same button for two actions on the same pad conflicts; the
        // same button on another pad is independent.
        let mut doubled = defaults;
        doubled
            .iter_mut()
            .find(|binding| binding.action == ShortcutAction::Reset)
            .expect("reset row")
            .pads = vec![Some(StandardButton::Guide), Some(StandardButton::Start)];
        let conflicts = pad_shortcut_conflicts(&doubled);
        assert_eq!(conflicts.len(), 1);
        let actions = &conflicts[&(0, StandardButton::Guide)];
        assert!(actions.contains(&ShortcutAction::TogglePause));
        assert!(actions.contains(&ShortcutAction::Reset));
    }

    #[test]
    fn gamepad_defaults_park_extra_pads_without_alias() {
        use super::DEFAULT_DEADZONE_PERCENT;
        let gamepad = super::GamepadSettings::default();
        assert!(
            gamepad
                .pad_ports
                .iter()
                .all(|port| port.deadzone_percent == DEFAULT_DEADZONE_PERCENT),
            "every pad starts at the default deadzone"
        );
        assert_eq!(gamepad.pad_ports[0].slot, Some(0));
        assert_eq!(gamepad.pad_ports[1].slot, None);
        // Affinity list starts empty and old files parse without it.
        assert!(gamepad.device_order.is_empty(), "no known devices yet");
        let migrated_settings: super::GamepadSettings =
            serde_json::from_str(r#"{"pad_ports": []}"#).expect("old settings parse");
        assert!(migrated_settings.device_order.is_empty());
        assert_eq!(gamepad.pad_ports[2].slot, None);
        // Old saves lack the device flags: they migrate on.
        let migrated: super::PadPort =
            serde_json::from_str(r#"{"slot": 0}"#).expect("old save parses");
        assert!(migrated.dpad_enabled, "missing hat flag defaults on");
        assert!(
            migrated.left_stick_enabled && migrated.right_stick_enabled,
            "missing stick flags default on"
        );
    }

    #[test]
    fn ensure_adds_missing_actions_without_touching_users() {
        let mut settings = ShortcutSettings {
            keyboard: Vec::new(),
        };
        ensure_default_shortcuts(&mut settings);
        assert_eq!(settings.keyboard, default_shortcut_bindings());
        // Second run is a no-op: nothing duplicates.
        ensure_default_shortcuts(&mut settings);
        assert_eq!(settings.keyboard, default_shortcut_bindings());
    }

    #[test]
    fn ensure_leaves_taken_keys_unbound() {
        // A legacy file that rebound F4 to pause: the migrated
        // debugger entry must not steal it back.
        let mut settings = ShortcutSettings {
            keyboard: vec![ShortcutBinding {
                action: ShortcutAction::TogglePause,
                key: Some(Key::F4),
                pads: Vec::new(),
            }],
        };
        ensure_default_shortcuts(&mut settings);
        let debugger = settings
            .keyboard
            .iter()
            .find(|binding| binding.action == ShortcutAction::OpenDebugger)
            .expect("migrated entry");
        assert_eq!(debugger.key, None);
        let pause = settings
            .keyboard
            .iter()
            .find(|binding| binding.action == ShortcutAction::TogglePause)
            .expect("user binding");
        assert_eq!(pause.key, Some(Key::F4));
    }

    #[test]
    fn shortcut_key_label_follows_rebinding() {
        // Defaults advertise F4/F5.
        let defaults = default_shortcut_bindings();
        assert_eq!(
            shortcut_key_label(&defaults, ShortcutAction::OpenDebugger),
            Some("F4")
        );
        // A rebound action advertises the new key, never the default.
        let rebound = vec![ShortcutBinding {
            action: ShortcutAction::OpenDebugger,
            key: Some(Key::F2),
            pads: Vec::new(),
        }];
        assert_eq!(
            shortcut_key_label(&rebound, ShortcutAction::OpenDebugger),
            Some("F2")
        );
        // Unbound actions (and unknown lookups) advertise nothing.
        let unbound = vec![ShortcutBinding {
            action: ShortcutAction::OpenDebugger,
            key: None,
            pads: Vec::new(),
        }];
        assert_eq!(
            shortcut_key_label(&unbound, ShortcutAction::OpenDebugger),
            None
        );
        assert_eq!(shortcut_key_label(&unbound, ShortcutAction::Reset), None);
    }
}
