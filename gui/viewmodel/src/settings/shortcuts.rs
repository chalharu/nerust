use nerust_settings_core::{
    bindings::descriptors::{ShortcutDescriptor, shortcut_descriptors},
    editor::CaptureTarget,
    i18n::{I18n, UiText},
    labels::{PadLayout, pad_cap},
    model::{input::ShortcutAction, language::AppLanguage},
};

use super::{
    EditorState,
    dto::{BindingRowView, BindingSectionView, BindingValueView},
    editor::SettingsEditor,
    input::binding_value,
    property::ReadOnlyObservableProperty,
};

/// Pad-column shortcut state: per-action pad buttons keyed by device
/// plus whatever makes rows re-render (capture arm, display language).
/// Keyboard values and machine tables never enter this projection, so
/// unrelated edits stay silent where the global revision used to refire
/// everything.
#[derive(Debug, Clone, PartialEq)]
pub struct PadShortcutsState {
    pub language: AppLanguage,
    pub capture_target: Option<CaptureTarget>,
    pub bindings: Vec<(
        ShortcutAction,
        std::collections::BTreeMap<String, nerust_input_traits::StandardButton>,
    )>,
}

fn project_pad_state(state: &EditorState) -> PadShortcutsState {
    PadShortcutsState {
        language: super::state::display_i18n(state).language(),
        capture_target: state.capture_target.clone(),
        bindings: state
            .draft
            .shared
            .input
            .shortcuts
            .keyboard
            .iter()
            .map(|binding| (binding.action, binding.pads.clone()))
            .collect(),
    }
}

/// Sub-view model for the global shortcuts section. Projected once per
/// editor state, independent of registered systems: shortcuts are global
/// so every system would project identical rows.
#[derive(Clone)]
pub struct ShortcutsViewModel {
    editor: SettingsEditor,
    pub view: ReadOnlyObservableProperty<BindingSectionView>,
    pub pad_state: ReadOnlyObservableProperty<PadShortcutsState>,
}

impl ShortcutsViewModel {
    pub fn new(editor: &SettingsEditor) -> Self {
        let current = editor.current();
        let initial = project_view(&current);
        let initial_pads = project_pad_state(&current);
        drop(current);
        let view = editor
            .projections()
            .register("shortcuts", initial, project_view);
        let pad_state =
            editor
                .projections()
                .register("shortcuts_pads", initial_pads, project_pad_state);
        Self {
            editor: editor.clone(),
            view,
            pad_state,
        }
    }

    /// Per-pad shortcut rows from projected state: the same global
    /// actions, each showing one device's button. Pure over the state, so
    /// any narrow subscription (not just the global revision) can feed it.
    pub fn pad_section_rows(
        state: &PadShortcutsState,
        device: &str,
        layout: PadLayout,
    ) -> Vec<BindingRowView> {
        let i18n = I18n::new(state.language);
        shortcut_descriptors()
            .iter()
            .map(|desc| {
                let target = CaptureTarget::PadShortcut {
                    pad: device.to_string(),
                    action: desc.action,
                };
                let button = state
                    .bindings
                    .iter()
                    .find(|(action, _)| *action == desc.action)
                    .and_then(|(_, pads)| pads.get(device).copied());
                let value = if state.capture_target.as_ref() == Some(&target) {
                    BindingValueView::Capturing(i18n.text(UiText::CapturePromptPad))
                } else {
                    match button {
                        Some(button) => {
                            BindingValueView::Bound(pad_cap(button, layout).to_string())
                        }
                        None => BindingValueView::Unbound(i18n.text(UiText::Unbound)),
                    }
                };
                BindingRowView {
                    target,
                    label: desc.label.to_string(),
                    port: None,
                    value,
                    // Shortcut rows have no fixed-layout default; the pad
                    // column is a binding, not a fallback.
                    pad_default: None,
                }
            })
            .collect()
    }

    /// Per-pad shortcut rows: the same global actions, each showing one
    /// device's button. Captures and commits route through the device's
    /// own `PadShortcut` target, so pads never overwrite each other.
    pub fn pad_rows(&self, device: &str, layout: PadLayout) -> Vec<BindingRowView> {
        let current = self.editor.current();
        let state = PadShortcutsState {
            language: super::state::display_i18n(&current).language(),
            capture_target: current.capture_target.clone(),
            bindings: current
                .draft
                .shared
                .input
                .shortcuts
                .keyboard
                .iter()
                .map(|binding| (binding.action, binding.pads.clone()))
                .collect(),
        };
        Self::pad_section_rows(&state, device, layout)
    }
}

fn project_view(state: &EditorState) -> BindingSectionView {
    let i18n = super::state::display_i18n(state);
    let shortcut_rows: Vec<BindingRowView> = shortcut_descriptors()
        .iter()
        .map(|desc| project_shortcut_row(state, desc, i18n))
        .collect();
    BindingSectionView {
        label: i18n.text(UiText::Shortcuts),
        rows: shortcut_rows,
    }
}

fn project_shortcut_row(
    state: &EditorState,
    desc: &ShortcutDescriptor,
    i18n: I18n,
) -> BindingRowView {
    let target = CaptureTarget::Shortcut(desc.action);
    let value = binding_value(state, &target, i18n);
    BindingRowView {
        target,
        label: desc.label.to_string(),
        port: None,
        value,
        // Shortcuts have no fixed-layout default; their pad column is a
        // binding, not a fallback.
        pad_default: None,
    }
}

#[cfg(test)]
mod tests {
    use nerust_settings_core::editor::CaptureTarget;

    use crate::settings::test_support::test_vm;

    #[test]
    fn shortcut_row_shows_key_only() {
        use nerust_settings_core::model::input::ShortcutAction;

        use super::super::dto::BindingValueView;
        use crate::settings::test_support::test_vm_with_default_shortcuts;

        let vm = test_vm_with_default_shortcuts();
        let rows = vm.shortcuts.view.get().rows;
        let pause = rows
            .iter()
            .find(|row| row.target == CaptureTarget::Shortcut(ShortcutAction::TogglePause))
            .expect("pause row");
        assert!(
            matches!(&pause.value, BindingValueView::Bound(label) if label == "Space"),
            "pause row shows the key column, got {:?}",
            pause.value
        );
        let reset = rows
            .iter()
            .find(|row| row.target == CaptureTarget::Shortcut(ShortcutAction::Reset))
            .expect("reset row");
        assert!(
            matches!(&reset.value, BindingValueView::Unbound(_)),
            "unbound row stays unbound, got {:?}",
            reset.value
        );
    }

    #[test]
    fn pad_rows_scope_buttons_per_pad() {
        use nerust_settings_core::editor::CaptureTarget;
        use nerust_settings_core::model::input::ShortcutAction;

        use super::super::dto::BindingValueView;
        use crate::settings::test_support::test_vm_with_default_shortcuts;

        let vm = test_vm_with_default_shortcuts();
        // Defaults carry no pad buttons (bindings name physical
        // devices), so seed each device column through capture.
        for device in ["pad-a", "pad-b"] {
            vm.capture
                .start_capture(CaptureTarget::PadShortcut {
                    pad: device.to_string(),
                    action: ShortcutAction::TogglePause,
                })
                .unwrap();
            vm.capture
                .apply_captured_pad(nerust_input_traits::StandardButton::Guide);
        }
        // Pad A pauses with Guide; pad B's column is its own binding,
        // not a mirror.
        let rows = vm
            .shortcuts
            .pad_rows("pad-a", nerust_settings_core::labels::PadLayout::Xbox);
        let pause = rows
            .iter()
            .find(|row| {
                row.target
                    == CaptureTarget::PadShortcut {
                        pad: "pad-a".to_string(),
                        action: ShortcutAction::TogglePause,
                    }
            })
            .expect("pad-a pause row");
        assert!(
            matches!(&pause.value, BindingValueView::Bound(label) if label == "Guide"),
            "pad-a shows its own button, got {:?}",
            pause.value
        );
        let other = vm
            .shortcuts
            .pad_rows("pad-b", nerust_settings_core::labels::PadLayout::Xbox);
        let pause = other
            .iter()
            .find(|row| {
                row.target
                    == CaptureTarget::PadShortcut {
                        pad: "pad-b".to_string(),
                        action: ShortcutAction::TogglePause,
                    }
            })
            .expect("pad-b pause row");
        assert!(
            matches!(&pause.value, BindingValueView::Bound(label) if label == "Guide"),
            "pad-b shows its own button, got {:?}",
            pause.value
        );
        // Clearing one device leaves the other untouched.
        vm.capture
            .start_capture(CaptureTarget::PadShortcut {
                pad: "pad-a".to_string(),
                action: ShortcutAction::TogglePause,
            })
            .unwrap();
        vm.capture
            .clear_pad(&CaptureTarget::PadShortcut {
                pad: "pad-a".to_string(),
                action: ShortcutAction::TogglePause,
            })
            .unwrap();
        let rows = vm
            .shortcuts
            .pad_rows("pad-a", nerust_settings_core::labels::PadLayout::Xbox);
        assert!(
            rows.iter()
                .any(|row| matches!(&row.value, BindingValueView::Unbound(_))),
            "cleared column reads unbound"
        );
    }

    #[test]
    fn shortcuts_lists_all_global_actions_once() {
        let vm = test_vm();
        let view = vm.shortcuts.view.get();
        // All 8 global actions stay reachable through the dedicated view.
        assert_eq!(view.rows.len(), 8);
        assert!(
            view.rows
                .iter()
                .all(|row| matches!(row.target, CaptureTarget::Shortcut(_))),
            "shortcuts view must hold only global shortcut targets"
        );
    }
}
