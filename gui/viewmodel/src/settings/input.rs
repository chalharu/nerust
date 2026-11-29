use std::{rc::Rc, sync::Arc};

use nerust_core_traits::identity::SystemId;
use nerust_input_traits::{AttachmentId, ControllerProfile, PadLayout, SlotInfo, StandardButton};
use nerust_settings_core::{
    bindings::descriptors::KeyboardBindingDescriptor,
    bindings::{conflicting_keys, descriptors::keyboard_binding_sections},
    editor::{CaptureTarget, current_binding_key, current_pad_binding, current_pad_game_binding},
    i18n::{I18n, UiText},
    input::clear_multi_port_conflicts,
};
use nerust_system_traits::factory::CoreFactory;

use super::topology_adapter::build_topology;

use super::{
    EditorState,
    dto::{
        BindingRowView, BindingSectionView, BindingValueView, ChoiceView, ControllerSlotView,
        InputConflictView, InputTabView,
    },
    editor::{SettingsEditor, ViewModelError},
    property::ReadOnlyObservableProperty,
};

/// Resolve persisted (slot_id, controller_id) pairs into resolved
/// (AttachmentId, Option<Rc<dyn ControllerProfile>>) assignments.
fn resolve_assignments(
    pairs: &[(String, Option<String>)],
    input_factory: &dyn nerust_input_traits::InputSystemFactory,
) -> Vec<(AttachmentId, Option<Rc<dyn ControllerProfile>>)> {
    pairs
        .iter()
        .filter_map(|(slot_id, controller)| {
            let att = input_factory.resolve_slot(slot_id)?;
            let profile = controller
                .as_ref()
                .and_then(|id| input_factory.resolve_controller(id));
            Some((att, profile))
        })
        .collect()
}

fn persisted_pairs(
    draft: &super::EditorState,
    factory: &dyn CoreFactory,
) -> Vec<(String, Option<String>)> {
    let sid = factory.system_id();
    let input_factory = factory.input_system_factory();
    draft
        .draft
        .app_state
        .controller_assignments
        .get(&sid)
        .cloned()
        .unwrap_or_else(|| {
            let defaults = input_factory.default_assignments();
            defaults
                .slots()
                .iter()
                .map(|(slot_id, ctrl)| {
                    (
                        slot_id.to_string(),
                        ctrl.as_ref().map(|p| p.profile_id().to_string()),
                    )
                })
                .collect()
        })
}

/// Per-system input settings view model.
#[derive(Clone)]
pub struct InputSettingsViewModel {
    editor: SettingsEditor,
    factory_id: Box<dyn SystemId>,
    display_name: &'static str,
    pub view: ReadOnlyObservableProperty<InputTabView>,
}

impl InputSettingsViewModel {
    pub fn new(editor: &SettingsEditor, factory: &Arc<dyn CoreFactory>) -> Self {
        let factory_id = factory.system_id();
        let display_name = factory.display_name();
        let current = editor.current();
        let initial = project_view(&current, factory.as_ref());
        drop(current);
        let view = editor
            .projections()
            .register(factory.display_name(), initial, {
                let factory = Arc::clone(factory);
                move |state| project_view(state, factory.as_ref())
            });
        Self {
            editor: editor.clone(),
            factory_id,
            display_name,
            view,
        }
    }

    pub fn system_id(&self) -> &dyn SystemId {
        self.factory_id.as_ref()
    }

    pub fn display_name(&self) -> &'static str {
        self.display_name
    }

    /// Display values for per-pad mapping rows, resolved against the
    /// live draft (override else fixed-layout default) under a single
    /// borrow. Per-pad mapping screens batch one section at a time
    /// instead of reading the shared keyboard view, which never carries
    /// pad columns.
    pub fn pad_row_values(
        &self,
        requests: &[(CaptureTarget, Option<StandardButton>)],
        layout: PadLayout,
    ) -> Vec<BindingValueView> {
        let current = self.editor.current();
        let i18n = super::state::display_i18n(&current);
        requests
            .iter()
            .map(|(target, default)| pad_binding_value(&current, target, *default, i18n, layout))
            .collect()
    }

    /// One machine's pad mapping section for one pad, resolved in a
    /// single pass under one editor borrow: rows scoped to the pad's
    /// own player (unassigned pads map nothing — `None` keeps the
    /// machine off the block). The physical hat stays fixed (its switch
    /// lives with the pad settings), so dpad rows never render here.
    pub fn pad_sections(
        &self,
        pad: usize,
        slot: Option<usize>,
        layout: PadLayout,
    ) -> Option<BindingSectionView> {
        let slot = slot?;
        let view = self.view.get();
        let current = self.editor.current();
        let i18n = super::state::display_i18n(&current);
        let mut rows = Vec::new();
        for binding in view.sections.iter().flat_map(|section| &section.rows) {
            if matches!(
                binding.pad_default,
                Some(
                    StandardButton::DpadUp
                        | StandardButton::DpadDown
                        | StandardButton::DpadLeft
                        | StandardButton::DpadRight
                )
            ) {
                continue;
            }
            let (Some(attachment), Some(control)) =
                (binding.target.attachment(), binding.target.control())
            else {
                continue;
            };
            if binding.port.is_some_and(|port| port != slot) {
                continue;
            }
            let target = CaptureTarget::PadBinding {
                system: view.system_id.clone_box(),
                pad,
                attachment: attachment.to_string(),
                control: control.to_string(),
            };
            let text = match pad_binding_value(&current, &target, binding.pad_default, i18n, layout)
            {
                BindingValueView::Unbound(label)
                | BindingValueView::Bound(label)
                | BindingValueView::Capturing(label) => label,
            };
            rows.push(BindingRowView {
                target,
                label: binding.label.clone(),
                port: Some(slot),
                value: BindingValueView::Bound(text),
                pad_default: None,
            });
        }
        drop(current);
        // The section lives inside its machine's tab, so the subtitle names
        // the player this pad drives instead of repeating the system name
        // the tab title already shows.
        let label = match slot {
            0 => i18n.text(UiText::PlayerOne).to_string(),
            1 => i18n.text(UiText::PlayerTwo).to_string(),
            _ => view.label.clone(),
        };
        (!rows.is_empty()).then(|| BindingSectionView { label, rows })
    }

    pub fn set_controller_slot(
        &self,
        slot: AttachmentId,
        profile_id: Option<&str>,
    ) -> Result<(), ViewModelError> {
        let factory_id = self.factory_id.clone_box();
        let profile_id = profile_id.map(|s| s.to_string());
        self.editor.transact(move |state| {
            let factory = state
                .catalog
                .find_by_id(factory_id.as_ref())
                .cloned()
                .ok_or(ViewModelError::UnknownSystem(factory_id.to_string()))?;
            let input_factory = factory.input_system_factory();

            // Resolve the requested profile
            let profile: Option<Rc<dyn ControllerProfile>> = match &profile_id {
                Some(id) => Some(
                    input_factory
                        .resolve_controller(id)
                        .ok_or_else(|| ViewModelError::UnknownController(id.clone()))?,
                ),
                None => None,
            };

            // Validate the target slot exists
            input_factory
                .resolve_slot(slot.as_str())
                .ok_or(ViewModelError::UnknownSlot(slot.to_string()))?;

            let mut assignments =
                resolve_assignments(&persisted_pairs(state, factory.as_ref()), input_factory);

            // Ensure the target slot is present in assignments
            if !assignments.iter().any(|(s, _)| *s == slot) {
                assignments.push((slot, None));
            }

            // Apply the new slot (with multi-port conflict resolution)
            if let Some(ref p) = profile {
                clear_multi_port_conflicts(slot, p.as_ref(), &mut assignments);
            }
            if let Some(entry) = assignments.iter_mut().find(|(s, _)| *s == slot) {
                entry.1 = profile.clone();
            }

            // Convert back to string pairs and persist
            let pairs: Vec<(String, Option<String>)> = assignments
                .iter()
                .map(|(s, c)| {
                    (
                        s.to_string(),
                        c.as_ref().map(|p| p.profile_id().to_string()),
                    )
                })
                .collect();
            state
                .draft_mut()
                .app_state
                .controller_assignments
                .insert(factory.system_id(), pairs);
            Ok(())
        })
    }
}

fn occupied_slots(
    assignments: &[(AttachmentId, Option<Rc<dyn ControllerProfile>>)],
) -> std::collections::HashSet<AttachmentId> {
    let mut occupied = std::collections::HashSet::new();
    for (s, c_opt) in assignments {
        let Some(profile) = c_opt else { continue };
        for ps in profile.port_sets() {
            if ps.ports.contains(s) {
                occupied.extend(ps.ports.iter().copied());
            }
        }
    }
    occupied
}

pub(super) fn binding_value(
    state: &EditorState,
    target: &CaptureTarget,
    i18n: I18n,
) -> BindingValueView {
    if state.capture_target.as_ref() == Some(target) {
        // Shortcut rows take either column, so the prompt invites both;
        // game rows only ever take keys.
        let prompt = if target.action().is_some() {
            UiText::CapturePromptKeyOrPad
        } else {
            UiText::CapturePrompt
        };
        BindingValueView::Capturing(i18n.text(prompt))
    } else {
        // Shortcut rows show both columns (`Space / Guide` means either
        // triggers, not both together); a lone pad shows its own cap.
        // Game rows never carry pads (`current_pad_binding` is `None`
        // for them by construction). Shortcut bindings are not
        // pad-specific (any connected pad can fire them), so the cap
        // uses the default diamond.
        let pad = current_pad_binding(&state.draft, target);
        match (
            current_binding_key(&state.draft, target).map(|key| key.label()),
            pad,
        ) {
            (Some(key), Some(pad)) => BindingValueView::Bound(format!(
                "{key} / {}",
                nerust_settings_core::labels::pad_cap(pad, PadLayout::default())
            )),
            (Some(key), None) => BindingValueView::Bound(key.to_string()),
            (None, Some(pad)) => BindingValueView::Bound(
                nerust_settings_core::labels::pad_cap(pad, PadLayout::default()).to_string(),
            ),
            (None, None) => BindingValueView::Unbound(i18n.text(UiText::Unbound)),
        }
    }
}

/// Value for one per-pad mapping row: the override button, else the
/// fixed-layout default, else unbound (the console maps no button to
/// this control, so only an override can drive it).
pub fn pad_binding_value(
    state: &EditorState,
    target: &CaptureTarget,
    default: Option<StandardButton>,
    i18n: I18n,
    layout: PadLayout,
) -> BindingValueView {
    if state.capture_target.as_ref() == Some(target) {
        BindingValueView::Capturing(i18n.text(UiText::CapturePromptPad))
    } else {
        match current_pad_game_binding(&state.draft, target).or(default) {
            Some(button) => BindingValueView::Bound(
                nerust_settings_core::labels::pad_cap(button, layout).to_string(),
            ),
            None => BindingValueView::Unbound(i18n.text(UiText::Unbound)),
        }
    }
}

fn project_slot_view(
    slot_desc: &SlotInfo,
    assignments: &[(AttachmentId, Option<Rc<dyn ControllerProfile>>)],
    controllers: &[Rc<dyn ControllerProfile>],
    occupied: &std::collections::HashSet<AttachmentId>,
    i18n: I18n,
) -> ControllerSlotView {
    let profile_id = assignments
        .iter()
        .find(|(s, _)| *s == slot_desc.id)
        .and_then(|(_, c)| c.as_ref().map(|p| p.profile_id().to_string()));

    let mut choices: Vec<ChoiceView<Option<String>>> = vec![ChoiceView {
        value: None,
        label: i18n.text(UiText::NotAssigned),
    }];

    choices.extend(
        controllers
            .iter()
            .filter(|c| {
                c.port_sets()
                    .iter()
                    .any(|ps| ps.ports.first() == Some(&slot_desc.id))
            })
            .map(|c| ChoiceView {
                value: Some(c.profile_id().to_string()),
                label: c.label().to_string(),
            }),
    );

    let occupied_by_other = occupied.contains(&slot_desc.id)
        && !assignments
            .iter()
            .any(|(s, c)| *s == slot_desc.id && c.is_some());

    ControllerSlotView {
        slot_id: slot_desc.id,
        port: nerust_input_traits::port_index_for_slot(slot_desc.id.as_str()),
        label: slot_desc.label.to_string(),
        selected_profile_id: profile_id,
        choices,
        occupied_by_other_slot: occupied_by_other,
    }
}

fn project_binding_row(
    state: &EditorState,
    assignments: &[(AttachmentId, Option<Rc<dyn ControllerProfile>>)],
    descriptor: &KeyboardBindingDescriptor,
    i18n: I18n,
) -> BindingRowView {
    let target = CaptureTarget::Binding {
        system: descriptor.system.clone_box(),
        attachment: descriptor.attachment.as_str().to_string(),
        control: descriptor.control.as_str().to_string(),
    };
    let value = binding_value(state, &target, i18n);
    // Fixed-layout default for per-pad mapping screens: the position
    // button driving this control's abstract, if the console maps one.
    // Single shared traversal over the draft assignments, so swapped
    // controller profiles track here exactly as in gameplay.
    let pad_default = nerust_input_traits::abstract_for_attachment(
        assignments,
        descriptor.attachment,
        descriptor.control,
    )
    .and_then(StandardButton::with_abstract);
    BindingRowView {
        target,
        label: descriptor.control_label.to_string(),
        port: nerust_input_traits::port_index_for_slot(descriptor.attachment.as_str()),
        value,
        pad_default,
    }
}

fn project_binding_sections(
    state: &EditorState,
    system_id: &dyn SystemId,
    topology: &nerust_input_traits::InputTopologyDescriptor,
    assignments: &[(AttachmentId, Option<Rc<dyn ControllerProfile>>)],
) -> Vec<BindingSectionView> {
    let i18n = super::state::display_i18n(state);
    keyboard_binding_sections(topology, system_id)
        .into_iter()
        .map(|section| {
            let rows: Vec<BindingRowView> = section
                .bindings
                .iter()
                .map(|descriptor| project_binding_row(state, assignments, descriptor, i18n))
                .collect();
            BindingSectionView {
                label: section.attachment_label.to_string(),
                rows,
            }
        })
        .collect()
}

fn project_view(state: &EditorState, factory: &dyn CoreFactory) -> InputTabView {
    let system_id = factory.system_id();
    let input_factory = factory.input_system_factory();
    let slots_descs = input_factory.slots();
    let controllers: Vec<Rc<dyn ControllerProfile>> = input_factory.controllers().collect();

    let assignments = resolve_assignments(&persisted_pairs(state, factory), input_factory);

    // Build set of occupied slots (from multi-port controllers)
    let occupied = occupied_slots(&assignments);

    let i18n = super::state::display_i18n(state);
    let slots: Vec<ControllerSlotView> = slots_descs
        .iter()
        .map(|slot_desc| project_slot_view(slot_desc, &assignments, &controllers, &occupied, i18n))
        .collect();

    let topology = state
        .topology_cache
        .borrow()
        .get(system_id.as_ref())
        .cloned()
        .unwrap_or_else(|| Rc::new(build_topology(&assignments, slots_descs)));
    let sections = project_binding_sections(state, system_id.as_ref(), &topology, &assignments);

    // Per-pad overrides live outside the keyboard sections, but the
    // gamepad tab subscribes to this view: carry the pad tables so pad
    // writes change the projected value and mapping rows refresh.
    let pad_bindings = state
        .draft
        .shared
        .input
        .systems
        .get(system_id.as_ref())
        .map(|settings| settings.pad_bindings.clone())
        .unwrap_or_default();

    // Build conflict messages — prefer cached result from validator
    let conflicts: Vec<InputConflictView> = state
        .conflicts_cache
        .borrow()
        .as_ref()
        .and_then(|c| c.get(system_id.as_ref()).cloned())
        .unwrap_or_else(|| conflicting_keys(&state.draft.shared, &topology, system_id.as_ref()))
        .into_iter()
        .map(|(key, labels)| InputConflictView {
            message: format!("{}: {}", key.label(), labels.join(", ")),
        })
        .collect();

    InputTabView {
        system_id: system_id.clone_box(),
        label: factory.display_name().to_string(),
        slots,
        sections,
        conflicts,
        pad_bindings,
    }
}

#[cfg(test)]
mod tests {
    use nerust_input_traits::AttachmentId;
    use nerust_system_traits::factory::CoreFactory;

    use super::resolve_assignments;
    use crate::settings::test_support::{P1_SLOT, P2_SLOT, TestInputFactory, test_vm};

    #[test]
    fn resolve_assignments_preserves_all_profiles() {
        let factory = TestInputFactory::new();
        let pairs = vec![
            (P1_SLOT.to_string(), Some("test.ctrl.p1".to_string())),
            (P2_SLOT.to_string(), Some("test.ctrl.p2".to_string())),
        ];
        let result = resolve_assignments(&pairs, &factory);
        assert_eq!(result.len(), 2);
        assert!(result[0].1.is_some());
        assert!(result[1].1.is_some());
    }

    #[test]
    fn resolve_assignments_ignores_unknown_slot() {
        let factory = TestInputFactory::new();
        let pairs = vec![
            (P1_SLOT.to_string(), Some("test.ctrl.p1".to_string())),
            ("unknown.slot".to_string(), Some("test.ctrl.p2".to_string())),
        ];
        let result = resolve_assignments(&pairs, &factory);
        assert_eq!(result.len(), 1);
    }

    #[test]
    fn resolve_assignments_unknown_profile_becomes_none() {
        let factory = TestInputFactory::new();
        let pairs = vec![(P1_SLOT.to_string(), Some("nonexistent.profile".to_string()))];
        let result = resolve_assignments(&pairs, &factory);
        assert_eq!(result.len(), 1);
        assert!(
            result[0].1.is_none(),
            "unknown profile should resolve to None"
        );
    }

    #[test]
    fn change_one_slot_preserves_other() {
        use crate::settings::test_support::{P1_SLOT, P2_SLOT, TestCoreFactory, TestInputFactory};
        use nerust_settings_core::model::snapshot::SettingsSnapshot;
        use nerust_settings_core::model::{
            app_state::DesktopAppState, local::HostBackendLocalSettings,
            shared::DesktopSharedSettings,
        };
        use std::sync::Arc;

        // Create a snapshot with both P1 and P2 assigned
        let test_factory = TestCoreFactory(TestInputFactory::new());
        let sid = CoreFactory::system_id(&test_factory);
        let mut snapshot = SettingsSnapshot {
            shared: DesktopSharedSettings::default(),
            local: HostBackendLocalSettings::default(),
            app_state: DesktopAppState::default(),
        };
        snapshot.app_state.controller_assignments.insert(
            sid,
            vec![
                (P1_SLOT.to_string(), Some("test.ctrl.p1".to_string())),
                (P2_SLOT.to_string(), Some("test.ctrl.p2".to_string())),
            ],
        );

        let factory: Arc<dyn nerust_system_traits::factory::CoreFactory> = Arc::new(test_factory);
        let vm = super::super::SettingsViewModel::new(
            snapshot,
            vec![factory],
            Arc::new([]),
            std::rc::Rc::new(crate::settings::NoopStoragePathValidator)
                as std::rc::Rc<dyn crate::settings::StoragePathValidator>,
            nerust_settings_core::model::language::AppLanguage::English,
            Vec::new(),
        )
        .unwrap();
        let input_vm = &vm.inputs()[0];

        // Both P1 and P2 have controllers initially
        let view0 = input_vm.view.get();
        assert_eq!(view0.slots.len(), 2);
        assert!(
            view0.slots[0].selected_profile_id.is_some(),
            "P1 should have controller initially"
        );

        // Change P2 to None
        input_vm.set_controller_slot(P2_SLOT, None).unwrap();

        // P1 should still have its controller
        let view1 = input_vm.view.get();
        assert!(
            view1.slots[0].selected_profile_id.is_some(),
            "P1 should still have controller after P2 change"
        );
        assert!(
            view1.slots[1].selected_profile_id.is_none(),
            "P2 should be None"
        );
    }

    #[test]
    fn change_unknown_slot_returns_error() {
        let vm = test_vm();
        let input_vm = &vm.inputs()[0];
        let unknown_slot = AttachmentId::new("nonexistent.slot");
        let result = input_vm.set_controller_slot(unknown_slot, None);
        assert!(result.is_err(), "changing unknown slot should return error");
    }

    #[test]
    fn machine_sections_hold_no_global_shortcuts() {
        use nerust_settings_core::editor::CaptureTarget;

        let vm = test_vm();
        for input_vm in vm.inputs() {
            let view = input_vm.view.get();
            assert!(
                view.sections
                    .iter()
                    .flat_map(|section| &section.rows)
                    .all(|row| !matches!(row.target, CaptureTarget::Shortcut(_))),
                "machine sections must not contain global shortcuts"
            );
        }
    }

    #[test]
    fn set_slot_missing_from_persisted_pairs_adds_it() {
        use crate::settings::test_support::{P1_SLOT, P2_SLOT, TestCoreFactory, TestInputFactory};
        use nerust_settings_core::model::snapshot::SettingsSnapshot;
        use nerust_settings_core::model::{
            app_state::DesktopAppState, local::HostBackendLocalSettings,
            shared::DesktopSharedSettings,
        };
        use nerust_system_traits::factory::CoreFactory;
        use std::sync::Arc;

        // Only P1 is in persisted pairs — P2 is absent entirely.
        let test_factory = TestCoreFactory(TestInputFactory::new());
        let sid = CoreFactory::system_id(&test_factory);
        let mut snapshot = SettingsSnapshot {
            shared: DesktopSharedSettings::default(),
            local: HostBackendLocalSettings::default(),
            app_state: DesktopAppState::default(),
        };
        snapshot.app_state.controller_assignments.insert(
            sid,
            vec![(P1_SLOT.to_string(), Some("test.ctrl.p1".to_string()))],
        );

        let factory: Arc<dyn nerust_system_traits::factory::CoreFactory> = Arc::new(test_factory);
        let vm = super::super::SettingsViewModel::new(
            snapshot,
            vec![factory],
            Arc::new([]),
            std::rc::Rc::new(crate::settings::NoopStoragePathValidator)
                as std::rc::Rc<dyn crate::settings::StoragePathValidator>,
            nerust_settings_core::model::language::AppLanguage::English,
            Vec::new(),
        )
        .unwrap();
        let input_vm = &vm.inputs()[0];

        // P2 is absent from the projection initially
        let view0 = input_vm.view.get();
        assert_eq!(view0.slots.len(), 2, "factory exposes 2 slots");
        assert!(
            view0.slots[1].selected_profile_id.is_none(),
            "P2 absent from persisted pairs"
        );

        // Set P2 to a controller
        input_vm
            .set_controller_slot(P2_SLOT, Some("test.ctrl.p2"))
            .unwrap();

        // Both P1 and P2 should now have controllers
        let view1 = input_vm.view.get();
        assert!(view1.slots[0].selected_profile_id.is_some(), "P1 unchanged");
        assert!(
            view1.slots[1].selected_profile_id.is_some(),
            "P2 added via set_controller_slot"
        );
        assert_eq!(
            view1.slots[1].selected_profile_id.as_deref(),
            Some("test.ctrl.p2"),
            "P2 has the requested profile"
        );
    }
}
