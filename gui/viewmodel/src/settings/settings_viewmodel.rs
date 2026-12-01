use std::{cell::RefCell, collections::HashMap, rc::Rc, sync::Arc};

use crate::settings::catalog::FactoryCatalog;
use crate::settings::topology_adapter::build_topology;
use nerust_input_traits::{InputAssignments, InputPorts};
use nerust_settings_core::bindings::{BindingIndex, conflicting_keys_indexed};
use nerust_settings_core::labels::PadLayout;
use nerust_settings_core::model::input::ShortcutAction;
use nerust_settings_core::model::snapshot::SettingsSnapshot;
use nerust_system_traits::factory::CoreFactory;

use super::{
    ValidationState,
    audio::AudioSettingsViewModel,
    capture::CaptureViewModel,
    editor::{SettingsEditor, StoragePathValidator},
    gamepad::GamepadViewModel,
    general::GeneralSettingsViewModel,
    input::InputSettingsViewModel,
    notification::NotificationSettingsViewModel,
    property::ReadOnlyObservableProperty,
    rumble_motion::RumbleMotionViewModel,
    shortcuts::ShortcutsViewModel,
    system::SystemSettingsViewModel,
    video::VideoSettingsViewModel,
};

/// Root settings view model, composing all page-level sub-view models.
#[derive(Clone)]
pub struct SettingsViewModel {
    editor: SettingsEditor,
    pub revision: ReadOnlyObservableProperty<u64>,
    pub general: GeneralSettingsViewModel,
    pub video: VideoSettingsViewModel,
    pub audio: AudioSettingsViewModel,
    pub notifications: NotificationSettingsViewModel,
    pub capture: CaptureViewModel,
    pub shortcuts: ShortcutsViewModel,
    pub gamepads: GamepadViewModel,
    /// Per-device button layouts for validation messages, keyed by device
    /// descriptor. Frontends snapshot vendors at dialog open and push
    /// updates on hotplug; validation reads the current map on every run.
    pad_layouts: Rc<RefCell<std::collections::BTreeMap<String, PadLayout>>>,
    pub rumble_motion: RumbleMotionViewModel,
    systems: Vec<SystemSettingsViewModel>,
    inputs: Vec<InputSettingsViewModel>,
}

impl SettingsViewModel {
    pub fn new(
        snapshot: SettingsSnapshot,
        factories: Vec<Arc<dyn nerust_system_traits::factory::CoreFactory>>,
        supported_sample_rates: Arc<[u32]>,
        storage_validator: Rc<dyn StoragePathValidator>,
        system_fallback: nerust_settings_core::model::language::AppLanguage,
        // Per-device button layouts for validation messages, snapshotted
        // by the frontend at dialog open (vendors are live, not draft).
        // Missing entries read as the default diamond.
        pad_layouts: std::collections::BTreeMap<String, PadLayout>,
    ) -> Result<Self, super::catalog::CatalogError> {
        let catalog = FactoryCatalog::new(factories.clone())?;

        // Shared with the validator closure so frontends can push
        // hotplug updates without rebuilding the view model.
        let pad_layouts = Rc::new(RefCell::new(pad_layouts));
        let layouts = pad_layouts.clone();
        let editor = SettingsEditor::new(
            snapshot,
            catalog,
            supported_sample_rates,
            storage_validator,
            move |state| validator(state, &layouts.borrow()),
            system_fallback,
        );

        let revision = editor.revision_prop();

        // Create sub-view models (register projectors with the hub)
        let general = GeneralSettingsViewModel::new(&editor);
        let video = VideoSettingsViewModel::new(&editor);
        let audio = AudioSettingsViewModel::new(&editor);
        let notifications = NotificationSettingsViewModel::new(&editor);
        let capture = CaptureViewModel::new(&editor);
        let shortcuts = ShortcutsViewModel::new(&editor);
        let gamepads = GamepadViewModel::new(&editor);
        let rumble_motion = RumbleMotionViewModel::new(&editor);
        let systems: Vec<SystemSettingsViewModel> = factories
            .iter()
            .map(|f| SystemSettingsViewModel::new(&editor, f))
            .collect();
        let inputs: Vec<InputSettingsViewModel> = factories
            .iter()
            .map(|f| InputSettingsViewModel::new(&editor, f))
            .collect();

        editor.projections().seal();

        Ok(Self {
            revision,
            general,
            video,
            audio,
            notifications,
            capture,
            shortcuts,
            gamepads,
            pad_layouts,
            rumble_motion,
            systems,
            inputs,
            editor,
        })
    }

    /// Replace the per-device button layouts (hotplug refresh).
    /// Validation messages pick the new caps up on the next run.
    pub fn set_pad_layouts(&self, layouts: std::collections::BTreeMap<String, PadLayout>) {
        *self.pad_layouts.borrow_mut() = layouts;
    }

    pub fn snapshot(&self) -> SettingsSnapshot {
        self.editor.snapshot()
    }

    pub fn finish(&self) -> Result<SettingsSnapshot, ValidationState> {
        self.editor.finish()
    }

    /// Restore part of the draft from a defaults snapshot (per-screen
    /// reset). The closure copies the scope's fields; validation,
    /// projections, and revision advance through the normal transact
    /// path, so bound rows re-render without a dialog rebuild.
    pub fn restore_scope(
        &self,
        defaults: &SettingsSnapshot,
        update: impl FnOnce(&mut SettingsSnapshot, &SettingsSnapshot),
    ) -> Result<(), super::editor::ViewModelError> {
        self.editor.transact(|state| {
            let mut draft = state.draft.as_ref().clone();
            update(&mut draft, defaults);
            state.set_draft(draft);
            Ok(())
        })
    }

    pub fn systems(&self) -> &[SystemSettingsViewModel] {
        &self.systems
    }

    pub fn inputs(&self) -> &[InputSettingsViewModel] {
        &self.inputs
    }
}

fn validate_storage_policy(state: &super::EditorState, issues: &mut Vec<super::ValidationIssue>) {
    match nerust_gui_runtime::settings::apply::custom_storage_path(&state.draft.shared) {
        Ok(Some(path)) => {
            if let Err(e) = state.storage_validator.validate(path) {
                issues.push(super::ValidationIssue {
                    scope: super::ValidationScope::Persistence,
                    kind: super::ValidationIssueKind::Storage(e.to_string()),
                });
            }
        }
        Err(error) => {
            issues.push(super::ValidationIssue {
                scope: super::ValidationScope::Persistence,
                kind: super::ValidationIssueKind::Storage(error.to_string()),
            });
        }
        Ok(None) => {}
    }
}

fn validate_audio_settings(state: &super::EditorState, issues: &mut Vec<super::ValidationIssue>) {
    if !(0..=100).contains(&state.draft.local.audio.master_volume_percent) {
        issues.push(super::ValidationIssue {
            scope: super::ValidationScope::Audio,
            kind: super::ValidationIssueKind::VolumeOutOfRange,
        });
    }
    if !(1..=192_000).contains(&state.draft.local.audio.sample_rate) {
        issues.push(super::ValidationIssue {
            scope: super::ValidationScope::Audio,
            kind: super::ValidationIssueKind::SampleRateOutOfRange,
        });
    }
    if !(10..=200).contains(&state.draft.local.audio.latency_ms) {
        issues.push(super::ValidationIssue {
            scope: super::ValidationScope::Audio,
            kind: super::ValidationIssueKind::LatencyOutOfRange,
        });
    }
}

fn validate_notification_settings(
    state: &super::EditorState,
    issues: &mut Vec<super::ValidationIssue>,
) {
    // Durations guard against 0ms (invisible) and absurd holds.
    for (value, kind) in [
        (
            state.draft.local.notifications.info_duration_ms,
            super::ValidationIssueKind::InfoDurationOutOfRange,
        ),
        (
            state.draft.local.notifications.warning_duration_ms,
            super::ValidationIssueKind::WarningDurationOutOfRange,
        ),
    ] {
        if !(1_000..=30_000).contains(&value) {
            issues.push(super::ValidationIssue {
                scope: super::ValidationScope::Notifications,
                kind,
            });
        }
    }
}

fn validate_factory_settings(
    state: &super::EditorState,
    factory: &Arc<dyn CoreFactory>,
    issues: &mut Vec<super::ValidationIssue>,
) {
    let sid = factory.system_id();
    let input_factory = factory.input_system_factory();
    let pairs: Vec<(String, Option<String>)> = state
        .draft
        .app_state
        .controller_assignments
        .get(&sid)
        .cloned()
        .unwrap_or_else(|| {
            input_factory
                .default_assignments()
                .slots()
                .iter()
                .map(|(slot_id, ctrl)| {
                    (
                        slot_id.to_string(),
                        ctrl.as_ref().map(|p| p.profile_id().to_string()),
                    )
                })
                .collect()
        });
    let mut unknown_slots = 0u32;
    let mut unknown_profiles = 0u32;
    let assignments: Vec<_> = pairs
        .iter()
        .filter_map(|(slot_id, ctrl_opt)| {
            let att = match input_factory.resolve_slot(slot_id) {
                Some(a) => a,
                None => {
                    unknown_slots += 1;
                    return None;
                }
            };
            let profile = match ctrl_opt.as_ref() {
                Some(id) => match input_factory.resolve_controller(id) {
                    Some(p) => Some(p),
                    None => {
                        unknown_profiles += 1;
                        None
                    }
                },
                None => None,
            };
            Some((att, profile))
        })
        .collect();
    if unknown_slots > 0 {
        issues.push(super::ValidationIssue {
            scope: super::ValidationScope::Input(sid.clone_box()),
            kind: super::ValidationIssueKind::UnknownSlots {
                system: factory.display_name().to_string(),
                count: unknown_slots,
            },
        });
    }
    if unknown_profiles > 0 {
        issues.push(super::ValidationIssue {
            scope: super::ValidationScope::Input(sid.clone_box()),
            kind: super::ValidationIssueKind::UnknownProfiles {
                system: factory.display_name().to_string(),
                count: unknown_profiles,
            },
        });
    }
    let has_controller = assignments.iter().any(|(_, c)| c.is_some());
    if !has_controller {
        issues.push(super::ValidationIssue {
            scope: super::ValidationScope::Input(sid.clone_box()),
            kind: super::ValidationIssueKind::NoController {
                system: factory.display_name().to_string(),
            },
        });
    }
    // Combinations the UI must never draft (e.g. NES P1 famicom set plus
    // a P2 pad) fail here too, so the rule holds for every frontend and
    // for hand-edited files — not just for screens that disable the
    // conflicting choices.
    if let Err(error) =
        InputAssignments::new(assignments.clone()).placement_plan(input_factory as &dyn InputPorts)
    {
        issues.push(super::ValidationIssue {
            scope: super::ValidationScope::Input(sid.clone_box()),
            kind: super::ValidationIssueKind::Placement {
                system: factory.display_name().to_string(),
                detail: error.to_string(),
            },
        });
    }
    let topology = build_topology(&assignments, input_factory.slots());
    let topology = Rc::new(topology);
    state
        .topology_cache
        .borrow_mut()
        .insert(sid.clone_box(), Rc::clone(&topology));
    // Profile index built once per validation pass, probed per descriptor.
    let index = state
        .draft
        .shared
        .input
        .systems
        .get(factory.system_id().as_ref())
        .and_then(|s| s.implicit_keyboard_profile())
        .map(BindingIndex::for_profile)
        .unwrap_or_default();
    let conflicts = conflicting_keys_indexed(
        &state.draft.shared,
        &topology,
        factory.system_id().as_ref(),
        &index,
    );
    {
        let mut cache = state.conflicts_cache.borrow_mut();
        let cache = cache.get_or_insert_with(HashMap::new);
        cache.insert(factory.system_id(), conflicts.clone());
    }
    for (key, labels) in &conflicts {
        issues.push(super::ValidationIssue {
            scope: super::ValidationScope::Input(sid.clone_box()),
            kind: super::ValidationIssueKind::KeyConflict {
                key: key.label().to_string(),
                labels: labels.clone(),
            },
        });
    }
}

fn validator(
    state: &super::EditorState,
    layouts: &std::collections::BTreeMap<String, PadLayout>,
) -> super::ValidationState {
    let mut issues = Vec::new();
    validate_storage_policy(state, &mut issues);
    validate_audio_settings(state, &mut issues);
    validate_notification_settings(state, &mut issues);
    validate_pad_shortcuts(state, &mut issues, layouts);
    validate_pad_game_bindings(state, &mut issues, layouts);
    validate_port_devices(state, &mut issues);
    for factory in state.catalog.all() {
        validate_factory_settings(state, factory, &mut issues);
    }
    super::ValidationState { issues }
}

/// Per-pad pad-shortcut conflicts: one button driving two or more
/// actions on the same pad. Labels come from the shortcut descriptors,
/// so the message names the rows the user must disambiguate. Same
/// blocking semantics as keyboard key conflicts. Eight actions: a linear
/// scan beats a map here.
fn validate_pad_shortcuts(
    state: &super::EditorState,
    issues: &mut Vec<super::ValidationIssue>,
    layouts: &std::collections::BTreeMap<String, PadLayout>,
) {
    let descriptors = nerust_settings_core::bindings::descriptors::shortcut_descriptors();
    let label = |action: ShortcutAction| {
        descriptors
            .iter()
            .find(|desc| desc.action == action)
            .map(|desc| desc.label)
            .unwrap_or("?")
    };
    for ((pad, button), actions) in nerust_settings_core::model::input::pad_shortcut_conflicts(
        &state.draft.shared.input.shortcuts.keyboard,
    ) {
        let names: Vec<&str> = actions.iter().map(|action| label(*action)).collect();
        issues.push(super::ValidationIssue {
            scope: super::ValidationScope::Controllers,
            kind: super::ValidationIssueKind::PadConflict {
                pad: pad.clone(),
                button,
                layout: layouts
                    .get(pad.as_str())
                    .copied()
                    .unwrap_or(PadLayout::Xbox),
                labels: names.iter().map(ToString::to_string).collect(),
            },
        });
    }
}

/// Per-pad game-button conflicts: one button driving two or more controls
/// on the same pad. The runtime keeps the first and drops the rest, so a
/// silent second control would never fire: block submit like every other
/// conflict, and the pad screen names the rows to disambiguate.
fn validate_pad_game_bindings(
    state: &super::EditorState,
    issues: &mut Vec<super::ValidationIssue>,
    layouts: &std::collections::BTreeMap<String, PadLayout>,
) {
    for (system, settings) in state.draft.shared.input.systems.iter() {
        for (pad, entries) in settings.pad_bindings.iter() {
            let layout = layouts.get(pad).copied().unwrap_or(PadLayout::Xbox);
            for (button, controls) in
                nerust_settings_core::model::input::pad_game_binding_conflicts(entries)
            {
                let names: Vec<String> = controls
                    .iter()
                    .map(|(attachment, control)| format!("{attachment}.{control}"))
                    .collect();
                issues.push(super::ValidationIssue {
                    scope: super::ValidationScope::Controllers,
                    kind: super::ValidationIssueKind::PadConflict {
                        pad: pad.clone(),
                        button,
                        layout,
                        labels: vec![format!("{}: {}", system, names.join(", "))],
                    },
                });
            }
        }
    }
}

/// Global port device sets: exclusive members (gamepads) must not sit in
/// two ports at once. Keyboards share freely, so they never issue here.
fn validate_port_devices(state: &super::EditorState, issues: &mut Vec<super::ValidationIssue>) {
    for (member, ports) in
        nerust_settings_core::input::exclusive_member_conflicts(&state.draft.app_state.port_devices)
    {
        issues.push(super::ValidationIssue {
            scope: super::ValidationScope::Controllers,
            kind: super::ValidationIssueKind::ExclusiveMember {
                member,
                ports: ports.join(", "),
            },
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::editor::SettingsEditor;
    use crate::settings::test_support::{P1_SLOT, TestCoreFactory, TestInputFactory};
    use nerust_system_traits::factory::CoreFactory;

    #[test]
    fn saf_custom_storage_uses_shared_selection_validation() {
        use nerust_settings_core::model::shared::StoragePolicy;
        let mut snapshot = SettingsSnapshot {
            shared: Default::default(),
            local: Default::default(),
            app_state: Default::default(),
        };
        snapshot.shared.persistence.storage_policy = StoragePolicy::CustomDirectory;
        snapshot.shared.persistence.storage_document_tree_uri =
            Some("content://provider/tree/saves".into());
        let make = |snapshot| {
            SettingsViewModel::new(
                snapshot,
                vec![],
                Arc::new([]),
                Rc::new(crate::settings::NoopStoragePathValidator),
                nerust_settings_core::model::language::AppLanguage::English,
                std::collections::BTreeMap::new(),
            )
            .unwrap()
        };
        for policy in [StoragePolicy::Sidecar, StoragePolicy::CustomDirectory] {
            snapshot.shared.persistence.storage_policy = policy;
            for uri in [
                "content://provider/tree/saves",
                "",
                "content:///tree/saves",
                "file:///tmp/saves",
                "content://provider/ bad",
                "content://provider/\0",
            ] {
                snapshot.shared.persistence.storage_document_tree_uri = Some(uri.into());
                let runtime_valid =
                    nerust_gui_runtime::settings::apply::validate_shared_settings(&snapshot.shared)
                        .is_ok();
                assert_eq!(
                    make(snapshot.clone()).finish().is_ok(),
                    runtime_valid,
                    "{policy:?}: {uri:?}"
                );
                assert_eq!(runtime_valid, uri == "content://provider/tree/saves");
            }
        }
        snapshot.shared.persistence.storage_document_tree_uri = None;
        assert!(make(snapshot).finish().is_err());
    }

    #[test]
    fn validator_detects_unknown_profile() {
        use nerust_settings_core::model::snapshot::SettingsSnapshot;
        use nerust_settings_core::model::{
            app_state::DesktopAppState, local::HostBackendLocalSettings,
            shared::DesktopSharedSettings,
        };

        let mut snapshot = SettingsSnapshot {
            shared: DesktopSharedSettings::default(),
            local: HostBackendLocalSettings::default(),
            app_state: DesktopAppState::default(),
        };

        // Insert using the factory's system_id
        let test_factory = TestCoreFactory(TestInputFactory::new());
        let sid = test_factory.system_id();
        snapshot.app_state.controller_assignments.insert(
            sid,
            vec![(P1_SLOT.to_string(), Some("unknown.profile.id".into()))],
        );

        let factory: Arc<dyn nerust_system_traits::factory::CoreFactory> = Arc::new(test_factory);
        let catalog = crate::settings::catalog::FactoryCatalog::new(vec![factory]).unwrap();
        let supported_sample_rates: Arc<[u32]> = Arc::new([]);

        let editor = SettingsEditor::new(
            snapshot,
            catalog,
            supported_sample_rates,
            Rc::new(crate::settings::NoopStoragePathValidator)
                as Rc<dyn crate::settings::StoragePathValidator>,
            |state| validator(state, &std::collections::BTreeMap::new()),
            nerust_settings_core::model::language::AppLanguage::English,
        );

        // finish() should reject because of the unknown profile
        assert!(editor.finish().is_err());

        // Check that the issue mentions unknown profile
        let err = editor.finish().unwrap_err();
        let has_unknown_profile = err.issues.iter().any(|i| {
            matches!(
                i.kind,
                crate::settings::ValidationIssueKind::UnknownProfiles { .. }
            )
        });
        assert!(
            has_unknown_profile,
            "validator should flag unknown profile ID"
        );
    }

    #[test]
    fn validator_flags_shared_pad_shortcuts_per_pad() {
        use nerust_input_traits::StandardButton;
        use nerust_settings_core::model::input::ShortcutAction;

        use crate::settings::test_support::test_vm_with_default_shortcuts;

        let vm = test_vm_with_default_shortcuts();
        vm.editor
            .transact(|state| {
                for action in [ShortcutAction::TogglePause, ShortcutAction::Reset] {
                    state
                        .draft_mut()
                        .shared
                        .input
                        .shortcuts
                        .keyboard
                        .iter_mut()
                        .find(|binding| binding.action == action)
                        .expect("shortcut row")
                        .pads
                        .insert("pad-a".to_string(), StandardButton::Guide);
                }
                Ok(())
            })
            .unwrap();
        let err = vm.finish().expect_err("shared Guide must block submit");
        assert!(
            err.issues.iter().any(|issue| matches!(
                &issue.kind,
                crate::settings::ValidationIssueKind::PadConflict { pad, button, .. }
                if pad == "pad-a" && *button == nerust_input_traits::StandardButton::Guide
            )),
            "per-pad Guide binding must block with a pad conflict, got {:?}",
            err.issues
        );
    }

    #[test]
    fn restore_scope_replaces_only_the_scoped_fields() {
        use crate::settings::test_support::test_vm;

        let vm = test_vm();
        vm.audio.set_volume(33).expect("volume applies");
        let flipped = !vm.video.view.get().vsync;
        vm.video.set_vsync(flipped).expect("vsync applies");
        let defaults = SettingsSnapshot {
            shared: Default::default(),
            local: Default::default(),
            app_state: Default::default(),
        };
        vm.restore_scope(&defaults, |draft, defaults| {
            draft.local.audio = defaults.local.audio.clone();
        })
        .expect("restore applies");
        assert_eq!(vm.audio.view.get().volume_percent, 100);
        assert_eq!(vm.video.view.get().vsync, flipped);
        // Restored fields read back from the draft snapshot too.
        assert_eq!(vm.snapshot().local.audio.master_volume_percent, 100);
    }
}
