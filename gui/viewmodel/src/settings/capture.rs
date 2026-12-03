use nerust_input_traits::Key;
use nerust_settings_core::{editor::CaptureTarget, i18n::UiText};

use super::{
    dto::CaptureStateView,
    editor::{SettingsEditor, ViewModelError},
    property::ReadOnlyObservableProperty,
};

#[derive(Clone)]
pub struct CaptureViewModel {
    editor: SettingsEditor,
    pub view: ReadOnlyObservableProperty<CaptureStateView>,
}

impl CaptureViewModel {
    pub fn new(editor: &SettingsEditor) -> Self {
        let current = editor.current();
        let initial = project_view(&current);
        drop(current);
        let view = editor
            .projections()
            .register("capture", initial, project_view);
        Self {
            editor: editor.clone(),
            view,
        }
    }

    pub fn start_capture(&self, target: CaptureTarget) -> Result<(), ViewModelError> {
        self.editor.transact(|state| {
            state.capture_target = Some(target);
            Ok(())
        })
    }

    pub fn clear_binding(&self, target: &CaptureTarget) -> Result<(), ViewModelError> {
        // Row-level reset clears the row's own column: the keyboard row
        // clears the key, a pad row clears that pad's button. Columns
        // never strand each other because every column has its own row.
        self.clear_columns(target, true, true)
    }

    /// Clear one shortcut column, keeping its twin: per-device settings
    /// rows address the keyboard and the pad independently.
    pub fn clear_key(&self, target: &CaptureTarget) -> Result<(), ViewModelError> {
        self.clear_columns(target, true, false)
    }

    /// Clear one shortcut pad column, keeping its keyboard twin.
    pub fn clear_pad(&self, target: &CaptureTarget) -> Result<(), ViewModelError> {
        self.clear_columns(target, false, true)
    }

    fn clear_columns(
        &self,
        target: &CaptureTarget,
        key: bool,
        pad: bool,
    ) -> Result<(), ViewModelError> {
        self.editor.transact(|state| {
            // Keyboard rows (bindings and global shortcuts) own the key
            // half; per-pad rows own their pad half.
            if key
                && matches!(
                    target,
                    CaptureTarget::Binding { .. } | CaptureTarget::Shortcut(_)
                )
            {
                nerust_settings_core::editor::apply_capture_target(state.draft_mut(), target, None);
            }
            // Game binding rows never carry pads: skip the pad half so a
            // whole-row clear does not log a bogus "ignoring pad" warn.
            if pad
                && matches!(
                    target,
                    CaptureTarget::PadShortcut { .. } | CaptureTarget::PadBinding { .. }
                )
            {
                nerust_settings_core::editor::apply_capture_pad_target(
                    state.draft_mut(),
                    target,
                    None,
                );
            }
            state.capture_target = None;
            Ok(())
        })
    }

    pub fn apply_captured_key(&self, key: Key) {
        let target = self.editor.current().capture_target.clone();
        let Some(target) = target else { return };
        let _ = self.editor.transact(|state| {
            nerust_settings_core::editor::apply_capture_target(
                state.draft_mut(),
                &target,
                Some(key),
            );
            state.capture_target = None;
            Ok(())
        });
    }

    pub fn apply_captured_pad(&self, button: nerust_input_traits::StandardButton) {
        let target = self.editor.current().capture_target.clone();
        let Some(target) = target else { return };
        let _ = self.editor.transact(|state| {
            nerust_settings_core::editor::apply_capture_pad_target(
                state.draft_mut(),
                &target,
                Some(button),
            );
            state.capture_target = None;
            Ok(())
        });
    }

    pub fn cancel_capture(&self) {
        let _ = self.editor.transact(|state| {
            state.capture_target = None;
            Ok(())
        });
    }
}

/// Prompt copy for one capture target: pad rows name what a press can
/// claim, per-pad shortcut rows do the same for their own pad, game rows
/// with no keyboard connected name the dpad twin, everything else keeps
/// the shared prompt. Pure over presence flags so both the viewmodel and
/// the Android edge share one home; the viewmodel projection keeps the
/// per-target prompt without presence plumbing.
pub fn prompt_for(
    target: &CaptureTarget,
    keyboards_present: bool,
    gamepads_present: bool,
) -> UiText {
    if matches!(
        target,
        CaptureTarget::PadBinding { .. } | CaptureTarget::PadShortcut { .. }
    ) {
        UiText::CapturePromptPad
    } else if matches!(target, CaptureTarget::Binding { .. })
        && !keyboards_present
        && gamepads_present
    {
        UiText::CapturePromptDpadOnly
    } else {
        UiText::CapturePrompt
    }
}

fn project_view(state: &super::EditorState) -> CaptureStateView {
    let i18n = super::state::display_i18n(state);
    let prompt = state.capture_target.as_ref().map(|target| {
        i18n.text(match target {
            CaptureTarget::PadBinding { .. } | CaptureTarget::PadShortcut { .. } => {
                UiText::CapturePromptPad
            }
            CaptureTarget::Shortcut(_) | CaptureTarget::Binding { .. } => UiText::CapturePrompt,
        })
    });
    CaptureStateView {
        target: state.capture_target.clone(),
        prompt: prompt.unwrap_or_default(),
    }
}

#[cfg(test)]
mod tests {
    use nerust_input_traits::Key;
    use nerust_settings_core::model::input::ShortcutAction;

    use super::CaptureTarget;
    use crate::settings::test_support::test_vm;

    #[test]
    fn start_capture_sets_target() {
        let vm = test_vm();
        let target = CaptureTarget::Shortcut(ShortcutAction::TogglePause);
        vm.capture.start_capture(target.clone()).unwrap();
        let view = vm.capture.view.get();
        assert_eq!(view.target, Some(target));
    }

    #[test]
    fn apply_captured_key_clears_target() {
        let vm = test_vm();
        let target = CaptureTarget::Shortcut(ShortcutAction::TogglePause);
        vm.capture.start_capture(target).unwrap();
        vm.capture.apply_captured_key(Key::Space);
        let view = vm.capture.view.get();
        assert!(view.target.is_none());
    }

    #[test]
    fn cancel_capture_clears_target() {
        let vm = test_vm();
        let target = CaptureTarget::Shortcut(ShortcutAction::TogglePause);
        vm.capture.start_capture(target).unwrap();
        vm.capture.cancel_capture();
        let view = vm.capture.view.get();
        assert!(view.target.is_none());
    }

    #[test]
    fn prompt_for_names_pad_and_dpad_cases() {
        use crate::settings::test_support::TestSystemId;

        use super::{UiText, prompt_for};
        let pad = CaptureTarget::PadBinding {
            system: Box::new(TestSystemId),
            pad: "pad-a".to_string(),
            attachment: "a".to_string(),
            control: "b".to_string(),
        };
        assert_eq!(prompt_for(&pad, false, false), UiText::CapturePromptPad);
        assert_eq!(prompt_for(&pad, true, true), UiText::CapturePromptPad);
        let game = CaptureTarget::Binding {
            system: Box::new(TestSystemId),
            attachment: "a".to_string(),
            control: "b".to_string(),
        };
        assert_eq!(
            prompt_for(&game, false, true),
            UiText::CapturePromptDpadOnly
        );
        assert_eq!(prompt_for(&game, true, true), UiText::CapturePrompt);
        assert_eq!(prompt_for(&game, false, false), UiText::CapturePrompt);
        let shortcut = CaptureTarget::Shortcut(ShortcutAction::TogglePause);
        assert_eq!(prompt_for(&shortcut, false, true), UiText::CapturePrompt);
        assert_eq!(prompt_for(&shortcut, true, false), UiText::CapturePrompt);
        assert_eq!(prompt_for(&shortcut, false, false), UiText::CapturePrompt);
        let pad_shortcut = CaptureTarget::PadShortcut {
            pad: "pad-a".to_string(),
            action: ShortcutAction::TogglePause,
        };
        assert_eq!(
            prompt_for(&pad_shortcut, false, false),
            UiText::CapturePromptPad
        );
    }

    #[test]
    fn clear_binding_clears_target() {
        let vm = test_vm();
        let target = CaptureTarget::Shortcut(ShortcutAction::TogglePause);
        vm.capture.start_capture(target.clone()).unwrap();
        vm.capture.clear_binding(&target).unwrap();
        let view = vm.capture.view.get();
        assert!(view.target.is_none());
    }
}
