use nerust_settings_core::{
    bindings::descriptors::{ShortcutDescriptor, shortcut_descriptors},
    editor::CaptureTarget,
    i18n::{I18n, UiText},
};

use super::{
    EditorState,
    dto::{BindingRowView, BindingSectionView},
    editor::SettingsEditor,
    input::binding_value,
    property::ReadOnlyObservableProperty,
};

/// Sub-view model for the global shortcuts section. Projected once per
/// editor state, independent of registered systems: shortcuts are global
/// so every system would project identical rows.
#[derive(Clone)]
pub struct ShortcutsViewModel {
    editor: SettingsEditor,
    pub view: ReadOnlyObservableProperty<BindingSectionView>,
}

impl ShortcutsViewModel {
    pub fn new(editor: &SettingsEditor) -> Self {
        let current = editor.current();
        let initial = project_view(&current);
        drop(current);
        let view = editor
            .projections()
            .register("shortcuts", initial, project_view);
        Self {
            editor: editor.clone(),
            view,
        }
    }

    /// Per-pad shortcut rows: the same global actions, each showing one
    /// pad's button. Captures and commits route through the pad's own
    /// `PadShortcut` target, so pads never overwrite each other.
    pub fn pad_rows(
        &self,
        pad: usize,
        layout: nerust_input_traits::PadLayout,
    ) -> Vec<BindingRowView> {
        let current = self.editor.current();
        let i18n = super::state::display_i18n(&current);
        shortcut_descriptors()
            .iter()
            .map(|desc| {
                let target = CaptureTarget::PadShortcut {
                    pad,
                    action: desc.action,
                };
                let value = if current.capture_target.as_ref() == Some(&target) {
                    super::dto::BindingValueView::Capturing(i18n.text(UiText::CapturePromptPad))
                } else {
                    match nerust_settings_core::editor::current_pad_binding(&current.draft, &target)
                    {
                        Some(button) => super::dto::BindingValueView::Bound(
                            nerust_settings_core::labels::pad_cap(button, layout).to_string(),
                        ),
                        None => super::dto::BindingValueView::Unbound(i18n.text(UiText::Unbound)),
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
        // Pad 0 pauses with Guide out of the box; pad 1's column is its
        // own binding, not a mirror.
        let rows = vm
            .shortcuts
            .pad_rows(0, nerust_input_traits::PadLayout::Xbox);
        let pause = rows
            .iter()
            .find(|row| {
                row.target
                    == CaptureTarget::PadShortcut {
                        pad: 0,
                        action: ShortcutAction::TogglePause,
                    }
            })
            .expect("pad 0 pause row");
        assert!(
            matches!(&pause.value, BindingValueView::Bound(label) if label == "Guide"),
            "pad 0 shows its own button, got {:?}",
            pause.value
        );
        let other = vm
            .shortcuts
            .pad_rows(1, nerust_input_traits::PadLayout::Xbox);
        let pause = other
            .iter()
            .find(|row| {
                row.target
                    == CaptureTarget::PadShortcut {
                        pad: 1,
                        action: ShortcutAction::TogglePause,
                    }
            })
            .expect("pad 1 pause row");
        assert!(
            matches!(&pause.value, BindingValueView::Bound(label) if label == "Guide"),
            "pad 1 defaults match pad 0, got {:?}",
            pause.value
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
