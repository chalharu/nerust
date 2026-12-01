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
/// Device-keyed tables, not fixed ports: one row per physical pad,
/// named by its device descriptor. A pad keeps its slot, deadzone, and
/// overrides across restarts and reconnects; a new device starts from
/// defaults (a connect-time claim assigns the free player slot).
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct GamepadSettings {
    /// Player slot, per-device switches, and stick deadzone per device
    /// descriptor. Missing devices park; rows materialize on connect.
    #[serde(default, deserialize_with = "de_string_map")]
    pub pad_ports: BTreeMap<String, PadPort>,
}

/// Lenient device-keyed table decoding: maps load entry by entry, while
/// rank-indexed arrays from older files decode to an empty table (their
/// rows name no device, so nothing is attributable). The rest of the
/// settings file is untouched, and whole-file fallback still covers
/// anything worse.
fn de_string_map<'de, D, T>(deserializer: D) -> Result<BTreeMap<String, T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de>,
{
    struct Table<T>(std::marker::PhantomData<T>);

    impl<'de, T> serde::de::Visitor<'de> for Table<T>
    where
        T: serde::Deserialize<'de>,
    {
        type Value = BTreeMap<String, T>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
            formatter.write_str("a device-keyed table or a legacy rank array")
        }

        fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
        where
            A: serde::de::SeqAccess<'de>,
        {
            while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
            Ok(BTreeMap::new())
        }

        fn visit_map<M>(self, mut map: M) -> Result<Self::Value, M::Error>
        where
            M: serde::de::MapAccess<'de>,
        {
            let mut out = BTreeMap::new();
            while let Some((key, value)) = map.next_entry::<String, T>()? {
                out.insert(key, value);
            }
            Ok(out)
        }
    }

    deserializer.deserialize_any(Table(std::marker::PhantomData))
}

/// One device's pad row: its player slot, per-device switches,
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

#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct SystemInputSettings {
    pub keyboard_profiles: BTreeMap<String, KeyboardProfile>,
    /// Per-pad game-button overrides, keyed by device descriptor.
    /// Sparse: entries name only remapped `(attachment, control)` pairs;
    /// everything else falls back to the fixed standard layout, so an
    /// empty table behaves exactly like the old build. Absolute
    /// attachments (like keyboard bindings): an explicit entry wins over
    /// the pad's player-slot routing.
    #[serde(default, deserialize_with = "de_string_map")]
    pub pad_bindings: BTreeMap<String, Vec<PadBinding>>,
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
/// the defaults use this). Pad columns start unbound: bindings name
/// physical devices, and no device exists at seed time.
pub fn default_shortcut_bindings() -> Vec<ShortcutBinding> {
    vec![
        ShortcutBinding {
            action: ShortcutAction::TogglePause,
            key: Some(Key::Space),
            pads: BTreeMap::new(),
        },
        ShortcutBinding {
            action: ShortcutAction::SaveActiveSlot,
            key: Some(Key::F5),
            pads: BTreeMap::new(),
        },
        ShortcutBinding {
            action: ShortcutAction::SelectNextSlot,
            key: Some(Key::F6),
            pads: BTreeMap::new(),
        },
        ShortcutBinding {
            action: ShortcutAction::SelectPreviousSlot,
            key: Some(Key::F7),
            pads: BTreeMap::new(),
        },
        ShortcutBinding {
            action: ShortcutAction::LoadActiveSlot,
            key: Some(Key::F8),
            pads: BTreeMap::new(),
        },
        ShortcutBinding {
            action: ShortcutAction::ToggleFullscreen,
            key: Some(Key::F11),
            pads: BTreeMap::new(),
        },
        ShortcutBinding {
            action: ShortcutAction::Reset,
            key: None,
            pads: BTreeMap::new(),
        },
        ShortcutBinding {
            action: ShortcutAction::OpenDebugger,
            key: Some(Key::F4),
            pads: BTreeMap::new(),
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
/// is fine), so conflicts key on `(device, button)`. First binding still
/// wins at runtime; this only feeds validation.
pub fn pad_shortcut_conflicts(
    bindings: &[ShortcutBinding],
) -> std::collections::BTreeMap<(String, StandardButton), Vec<ShortcutAction>> {
    let mut by_button =
        std::collections::BTreeMap::<(String, StandardButton), Vec<ShortcutAction>>::new();
    for binding in bindings {
        for (device, button) in binding.pads.iter() {
            by_button
                .entry((device.clone(), *button))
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
    /// Per-pad shortcut buttons, keyed by device descriptor: the entry
    /// is that pad's button for this action. Missing devices read as
    /// unbound; only the pads listed here fire the action.
    #[serde(default, deserialize_with = "de_string_map")]
    pub pads: BTreeMap<String, StandardButton>,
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
        for (action, button) in [
            (ShortcutAction::TogglePause, StandardButton::Guide),
            (ShortcutAction::Reset, StandardButton::Guide),
        ] {
            doubled
                .iter_mut()
                .find(|binding| binding.action == action)
                .expect("row exists")
                .pads
                .insert("pad-a".to_string(), button);
        }
        let conflicts = pad_shortcut_conflicts(&doubled);
        assert_eq!(conflicts.len(), 1);
        let actions = &conflicts[&("pad-a".to_string(), StandardButton::Guide)];
        assert!(actions.contains(&ShortcutAction::TogglePause));
        assert!(actions.contains(&ShortcutAction::Reset));
    }

    #[test]
    fn gamepad_defaults_start_empty_and_old_arrays_decode_empty() {
        let gamepad = super::GamepadSettings::default();
        assert!(
            gamepad.pad_ports.is_empty(),
            "no rows until a pad connects; the claim assigns Player 1"
        );
        // Rank-indexed arrays from older files name no device: they
        // decode to an empty table instead of failing the whole file.
        let migrated: super::GamepadSettings =
            serde_json::from_str(r#"{"pad_ports": [{"slot": 0}]}"#).expect("old array parses");
        assert!(migrated.pad_ports.is_empty());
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
                pads: BTreeMap::new(),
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
            pads: BTreeMap::new(),
        }];
        assert_eq!(
            shortcut_key_label(&rebound, ShortcutAction::OpenDebugger),
            Some("F2")
        );
        // Unbound actions (and unknown lookups) advertise nothing.
        let unbound = vec![ShortcutBinding {
            action: ShortcutAction::OpenDebugger,
            key: None,
            pads: BTreeMap::new(),
        }];
        assert_eq!(
            shortcut_key_label(&unbound, ShortcutAction::OpenDebugger),
            None
        );
        assert_eq!(shortcut_key_label(&unbound, ShortcutAction::Reset), None);
    }
}
