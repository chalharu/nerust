use super::{Editor, choice};
#[cfg(test)]
use nerust_gui_viewmodel::settings::dto::choice_position;
use nerust_gui_viewmodel::settings::{
    GamepadViewModel, InputSettingsViewModel, ShortcutsViewModel, SystemSettingsViewModel,
    ViewModelError,
    dto::{
        BindingSectionView, BindingValueView, ChoiceView, GamepadTabView, GeneralView, PadPortView,
    },
};
use nerust_input_traits::PadLayout;
use nerust_settings_core::{
    editor::CaptureTarget,
    i18n::{I18n, UiText},
    model::input::{DEADZONE_MAX_PERCENT, DEFAULT_DEADZONE_PERCENT},
};
use panechord::{Binding, Choice, Command, Keyed, Store};
use std::{cell::RefCell, rc::Rc};

pub(super) type Capture = Rc<dyn Fn(CaptureTarget) -> Command>;
pub(super) type Reset = Rc<dyn Fn(super::ResetScope) -> Command>;

#[derive(Clone)]
pub(super) struct ResetRow {
    pub label: Binding<String>,
    pub reset: Command,
}

pub(super) trait ResetRowCommands {
    fn command_reset(&self, _: Binding<String>) -> Command;
}

impl ResetRowCommands for Store<ResetRow> {
    fn command_reset(&self, _: Binding<String>) -> Command {
        self.snapshot().reset.clone()
    }
}

#[derive(Clone)]
pub(super) struct ChoiceRow {
    pub label: Binding<String>,
    pub choices: Binding<Vec<Choice>>,
    pub selected: Binding<String>,
    pub enabled: Binding<bool>,
}

#[derive(Clone)]
pub(super) struct BindingRow {
    pub label: Binding<String>,
    pub value: Binding<String>,
    pub change_label: Binding<String>,
    pub clear_label: Binding<String>,
    pub capture: Command,
    pub clear: Command,
}

pub(super) trait BindingRowCommands {
    fn command_capture(&self, argument: Binding<String>) -> Command;
    fn command_clear(&self, argument: Binding<String>) -> Command;
}

impl BindingRowCommands for Store<BindingRow> {
    fn command_capture(&self, _: Binding<String>) -> Command {
        self.snapshot().capture.clone()
    }
    fn command_clear(&self, _: Binding<String>) -> Command {
        self.snapshot().clear.clone()
    }
}

#[derive(Clone)]
pub(super) struct BindingPage {
    pub label: Binding<String>,
    /// Subtitle visibility: blank section labels (shortcuts pages under
    /// their own tab) collapse instead of leaving an empty header row.
    pub show_label: Binding<bool>,
    pub rows: Binding<Vec<Keyed<BindingRow>>>,
}

#[derive(Clone)]
pub(super) struct CheckRow {
    pub label: Binding<String>,
    pub checked: Binding<bool>,
}

/// One per-machine controllers page plus the trailing Shortcuts page.
/// Shortcuts ride along as the last tab with their own reset; machine
/// pages own slots, the keyboard note, and no reset.
#[derive(Clone)]
pub(super) struct ControllerPage {
    pub label: String,
    pub slots: Vec<Keyed<ChoiceRow>>,
    pub keyboard_note: Binding<String>,
    /// The shortcuts page carries no note; its empty label collapses.
    /// (Empty Repeats need no flag: they render nothing, like the
    /// machine pages' empty resets list.)
    pub show_note: Binding<bool>,
    pub key_sections: Binding<Vec<Keyed<BindingPage>>>,
    pub resets: Vec<Keyed<ResetRow>>,
}

/// One per-system settings page for the Advanced tab: the machine's
/// own settings fields.
#[derive(Clone)]
pub(super) struct SystemPage {
    pub label: String,
    pub fields: Vec<Keyed<ChoiceRow>>,
}

/// One General L2 tab (App | Video | Audio | Rumble & Motion). All four
/// share one template with visibility flags; the row bindings below are
/// built once in the presentation and cloned into each tab entry.
#[derive(Clone)]
pub(super) struct GeneralTab {
    pub label: String,
    pub show_app: bool,
    pub show_video: bool,
    pub show_audio: bool,
    pub show_rumble: bool,
    pub language: Option<Keyed<ChoiceRow>>,
    pub storage: Option<Keyed<ChoiceRow>>,
    pub directory: Binding<String>,
    pub directory_visible: Binding<bool>,
    pub fullscreen: Option<Keyed<CheckRow>>,
    pub vsync: Option<Keyed<CheckRow>>,
    pub scaling: Option<Keyed<ChoiceRow>>,
    pub muted: Option<Keyed<CheckRow>>,
    pub volume: Binding<f64>,
    pub volume_label: Binding<String>,
    pub latency: Binding<f64>,
    pub latency_label: Binding<String>,
    pub sample_rate: Option<Keyed<ChoiceRow>>,
    pub rumble_motion: Option<Keyed<CheckRow>>,
    pub rumble_enabled: Option<Keyed<CheckRow>>,
    pub rumble_strength: Binding<f64>,
    pub rumble_strength_label: Binding<String>,
    pub rumble_target: Option<Keyed<ChoiceRow>>,
    pub resets: Vec<Keyed<ResetRow>>,
}

/// One per-system pad mapping page inside a pad block: the system
/// tab title plus that machine's mapping sections.
#[derive(Clone)]
pub(super) struct GamepadSystemPage {
    pub label: String,
    pub sections: Binding<Vec<Keyed<BindingPage>>>,
}

#[derive(Clone)]
pub(super) struct GamepadBlock {
    pub label: Binding<String>,
    /// Outer tab title, snapshotted from the heading derivation at block
    /// build. Tab titles are framework-static strings; blocks rebuild on
    /// hotplug and language change, so the snapshot never goes stale.
    pub tab_label: String,
    pub assignment: Option<Keyed<ChoiceRow>>,
    /// Deadzone slider value (percent) plus its localized caption.
    pub deadzone: Binding<f64>,
    pub deadzone_label: Binding<String>,
    /// Per-device enable rows: left stick, right stick, D-pad.
    pub stick_left: Option<Keyed<ChoiceRow>>,
    pub stick_right: Option<Keyed<ChoiceRow>>,
    pub dpad: Option<Keyed<ChoiceRow>>,
    /// Per-system mapping tabs (NES/GBC/GBA...).
    pub system_selection: Binding<String>,
    pub system_pages: Binding<Vec<Keyed<GamepadSystemPage>>>,
}

#[cfg(test)]
fn choice_row<T: Clone + Eq>(label: String, choices: &[ChoiceView<T>], selected: &T) -> ChoiceRow {
    ChoiceRow {
        label: Binding::constant(label),
        choices: Binding::constant(
            choices
                .iter()
                .enumerate()
                .map(|(index, choice)| Choice {
                    id: index.to_string(),
                    label: choice.label.clone(),
                })
                .collect(),
        ),
        selected: Binding::constant(
            choice_position(choices, selected)
                .map(|index| index.to_string())
                .unwrap_or_default(),
        ),
        enabled: Binding::constant(true),
    }
}

fn binding_page(
    section: Binding<Option<BindingSectionView>>,
    editor: &Rc<Editor>,
    capture: &Capture,
    clear: &Capture,
) -> BindingPage {
    let cache = Rc::new(RefCell::new(std::collections::BTreeMap::<
        String,
        Keyed<BindingRow>,
    >::new()));
    let source = section.clone();
    let capture = capture.clone();
    let clear = clear.clone();
    let executor = editor.executor.clone();
    // Shared by every row: one language-following binding each, cloned
    // into rows so Change/Clear localize with the dialog language.
    let change_label = editor.tr(UiText::Change);
    let clear_label = editor.tr(UiText::Clear);
    BindingPage {
        label: section
            .clone()
            .map(|section| section.map(|section| section.label).unwrap_or_default()),
        show_label: section
            .clone()
            .map(|section| section.is_some_and(|section| !section.label.is_empty())),
        rows: section.map(move |section| {
            let mut cache = cache.borrow_mut();
            let rows = section.map(|section| section.rows).unwrap_or_default();
            let mut keys = std::collections::BTreeSet::new();
            // Row order is projection-stable, so label/value resolve by
            // index instead of re-scanning the section per row.
            let result = rows
                .iter()
                .enumerate()
                .map(|(index, row)| {
                    let key = target_key(&row.target);
                    keys.insert(key.clone());
                    cache
                        .entry(key.clone())
                        .or_insert_with(|| {
                            Keyed::new(
                                key,
                                Store::new(
                                    BindingRow {
                                        label: source.clone().map(move |section| {
                                            section
                                                .and_then(|section| {
                                                    section
                                                        .rows
                                                        .get(index)
                                                        .map(|row| row.label.clone())
                                                })
                                                .unwrap_or_default()
                                        }),
                                        value: source.clone().map(move |section| {
                                            section
                                                .and_then(|section| {
                                                    section.rows.get(index).map(|row| match &row
                                                        .value
                                                    {
                                                        BindingValueView::Unbound(value)
                                                        | BindingValueView::Bound(value)
                                                        | BindingValueView::Capturing(value) => {
                                                            value.clone()
                                                        }
                                                    })
                                                })
                                                .unwrap_or_default()
                                        }),
                                        capture: capture(row.target.clone()),
                                        clear: clear(row.target.clone()),
                                        change_label: change_label.clone(),
                                        clear_label: clear_label.clone(),
                                    },
                                    executor.clone(),
                                ),
                            )
                        })
                        .clone()
                })
                .collect();
            cache.retain(|key, _| keys.contains(key));
            result
        }),
    }
}

fn target_key(target: &CaptureTarget) -> String {
    // Debug-tuple identity: unambiguous without length prefixes or hex,
    // since Debug quoting escapes every separator. Keys never leave the
    // process; readability beats compactness.
    format!(
        "{:?}|{:?}|{:?}|{:?}|{:?}",
        target.pad(),
        target.action(),
        target.system_id().map(|system| system.to_string()),
        target.attachment(),
        target.control(),
    )
}

fn section_key(section: &BindingSectionView, index: usize) -> String {
    let Some(target) = section.rows.first().map(|row| &row.target) else {
        return format!("empty_{index}");
    };
    if target.action().is_some() {
        return "shortcuts".into();
    }
    if target.pad().is_some() {
        return format!("padbindings_{index}");
    }
    // Section identity folds system + attachment (not control): rows of
    // one attachment share the page.
    format!(
        "{:?}|{:?}",
        target.system_id().map(|system| system.to_string()),
        target.attachment(),
    )
}

fn binding_sections(
    source: Binding<Vec<BindingSectionView>>,
    editor: &Rc<Editor>,
    capture: &Capture,
    clear: &Capture,
) -> Binding<Vec<Keyed<BindingPage>>> {
    let cache = Rc::new(RefCell::new(std::collections::BTreeMap::<
        String,
        Keyed<BindingPage>,
    >::new()));
    let read = source.clone();
    let editor = editor.clone();
    let capture = capture.clone();
    let clear = clear.clone();
    source.map(move |sections| {
        let mut cache = cache.borrow_mut();
        let mut keys = std::collections::BTreeSet::new();
        let pages = sections
            .iter()
            .enumerate()
            .map(|(index, section)| {
                let key = section_key(section, index);
                keys.insert(key.clone());
                cache
                    .entry(key.clone())
                    .or_insert_with(|| {
                        let lookup = key.clone();
                        let section = read.clone().map(move |sections| {
                            sections
                                .into_iter()
                                .enumerate()
                                .find(|(index, section)| section_key(section, *index) == lookup)
                                .map(|(_, section)| section)
                        });
                        Keyed::new(
                            key,
                            Store::new(
                                binding_page(section, &editor, &capture, &clear),
                                editor.executor.clone(),
                            ),
                        )
                    })
                    .clone()
            })
            .collect();
        cache.retain(|key, _| keys.contains(key));
        pages
    })
}

/// Machine controller pages plus the trailing Shortcuts page: slots
/// and keyboard tables together so each machine's inputs live in
/// exactly one place, with the keyboard-driven global actions as the
/// last tab. Narrow subscriptions (one input view per page) keep
/// unrelated edits — volume sliders, notifications — from re-cloning
/// every key table.
pub(super) fn controllers_pages(
    editor: &Rc<Editor>,
    capture: &Capture,
    clear: &Capture,
    reset: &Reset,
) -> Vec<Keyed<ControllerPage>> {
    let vm = &editor.vm;
    let executor = editor.executor.clone();
    let note = editor.binding(vm.general.view.clone(), keyboard_note_text, None);
    let mut pages: Vec<Keyed<ControllerPage>> = vm
        .inputs()
        .iter()
        .map(|input| {
            let value = input.view.get();
            let system_id = value.system_id.to_string();
            let slots = slot_rows_for_system(editor, input);
            let key_sections = keyboard_sections(editor, input, capture, clear);
            Keyed::new(
                system_id,
                Store::new(
                    ControllerPage {
                        label: value.label.clone(),
                        slots,
                        keyboard_note: note.clone(),
                        show_note: note.clone().map(|text| !text.is_empty()),
                        key_sections,
                        resets: Vec::new(),
                    },
                    executor.clone(),
                ),
            )
        })
        .collect();
    let shortcuts_reset = Keyed::new(
        "shortcuts-reset".to_string(),
        Store::new(
            ResetRow {
                label: editor.tr(UiText::ResetScreen),
                reset: reset(super::ResetScope::Shortcuts),
            },
            executor.clone(),
        ),
    );
    pages.push(Keyed::new(
        "shortcuts".to_string(),
        Store::new(
            ControllerPage {
                label: editor.tr(UiText::Shortcuts).get(),
                slots: Vec::new(),
                keyboard_note: Binding::constant(String::new()),
                show_note: Binding::constant(false),
                key_sections: shortcuts_page(editor, capture, clear),
                resets: vec![shortcuts_reset],
            },
            executor,
        ),
    ));
    pages
}

/// One per-system settings page for the Advanced tab: the machine's
/// own settings fields. Narrow subscriptions (one system view per
/// page) keep unrelated edits from re-cloning every field row.
pub(super) fn systems_pages(editor: &Rc<Editor>) -> Vec<Keyed<SystemPage>> {
    let vm = &editor.vm;
    let executor = editor.executor.clone();
    vm.systems()
        .iter()
        .map(|system| {
            let value = system.view.get();
            let system_id = system.system_id().to_string();
            let fields = system_field_rows(editor, system);
            Keyed::new(
                system_id,
                Store::new(
                    SystemPage {
                        label: value.label.clone(),
                        fields,
                    },
                    executor.clone(),
                ),
            )
        })
        .collect()
}

/// Static keyboard note: the built-in keyboard always drives every
/// port, so there is nothing to toggle. One general-view subscription
/// per page; the strings already exist for Android.
fn keyboard_note_text(general: &GeneralView) -> String {
    use nerust_settings_core::i18n::I18n;
    I18n::new(crate::display_language(general.language)).text(UiText::BuiltInKeyboard)
}

/// Choice rows for one machine's own settings fields.
fn system_field_rows(
    editor: &Rc<Editor>,
    system: &SystemSettingsViewModel,
) -> Vec<Keyed<ChoiceRow>> {
    let executor = editor.executor.clone();
    system
        .view
        .get()
        .fields
        .iter()
        .enumerate()
        .map(|(index, field)| {
            let field_id = field.id.clone();
            let label_id = field_id.clone();
            let read_id = field_id.clone();
            let selected_id = field_id.clone();
            let choice_vm = system.clone();
            let selection = choice(
                editor.binding(
                    system.view.clone(),
                    move |value| {
                        value
                            .fields
                            .iter()
                            .find(|field| field.id == read_id)
                            .map(|field| field.choices.clone())
                            .unwrap_or_default()
                    },
                    None,
                ),
                editor.binding(
                    system.view.clone(),
                    move |value| {
                        value
                            .fields
                            .iter()
                            .find(|field| field.id == selected_id)
                            .map(|field| field.selected.clone())
                            .unwrap_or_else(|| {
                                nerust_system_traits::factory::descriptor::SystemSettingsChoiceId(
                                    String::new().into(),
                                )
                            })
                    },
                    Some(Rc::new(move |value| {
                        choice_vm.set_choice(&field_id, &value)
                    })),
                ),
            );
            Keyed::new(
                index.to_string(),
                Store::new(
                    ChoiceRow {
                        label: editor.binding(
                            system.view.clone(),
                            move |value| {
                                value
                                    .fields
                                    .iter()
                                    .find(|field| field.id == label_id)
                                    .map(|field| field.label.clone())
                                    .unwrap_or_default()
                            },
                            None,
                        ),
                        choices: selection.items,
                        selected: selection.selected,
                        enabled: Binding::constant(true),
                    },
                    executor.clone(),
                ),
            )
        })
        .collect()
}

/// Controller-type slot rows for one machine: every slot the factory
/// exposes. Ports are global routing detail; the built-in keyboard
/// drives all of them, so no port filter applies here.
fn slot_rows_for_system(
    editor: &Rc<Editor>,
    input: &InputSettingsViewModel,
) -> Vec<Keyed<ChoiceRow>> {
    let executor = editor.executor.clone();
    let value = input.view.get();
    value
        .slots
        .iter()
        .enumerate()
        .map(|(slot_index, slot)| {
            let slot_id = slot.slot_id;
            let choice_vm = input.clone();
            let input_label = input.clone();
            let input_enabled = input.clone();
            let selection = choice(
                editor.binding(
                    input.view.clone(),
                    move |value| {
                        value
                            .slots
                            .iter()
                            .find(|slot| slot.slot_id == slot_id)
                            .map(|slot| slot.choices.clone())
                            .unwrap_or_default()
                    },
                    None,
                ),
                editor.binding(
                    input.view.clone(),
                    move |value| {
                        value
                            .slots
                            .iter()
                            .find(|slot| slot.slot_id == slot_id)
                            .and_then(|slot| slot.selected_profile_id.clone())
                    },
                    Some(Rc::new(move |value: Option<String>| {
                        choice_vm.set_controller_slot(slot_id, value.as_deref())
                    })),
                ),
            );
            Keyed::new(
                format!("slot-{slot_index}"),
                Store::new(
                    ChoiceRow {
                        label: editor.binding(
                            input_label.view.clone(),
                            move |value| {
                                value
                                    .slots
                                    .iter()
                                    .find(|slot| slot.slot_id == slot_id)
                                    .map(|slot| slot.label.clone())
                                    .unwrap_or_default()
                            },
                            None,
                        ),
                        choices: selection.items,
                        selected: selection.selected,
                        enabled: editor.binding(
                            input_enabled.view.clone(),
                            move |value| {
                                value
                                    .slots
                                    .iter()
                                    .find(|slot| slot.slot_id == slot_id)
                                    .is_some_and(|slot| !slot.occupied_by_other_slot)
                            },
                            None,
                        ),
                    },
                    executor.clone(),
                ),
            )
        })
        .collect()
}

/// Pad blocks for the Gamepads page: one block per enumerated pad.
/// Assignment is one radio per pad here (the Controllers pages own no
/// port state); deadzone, per-device switches, and per-system mappings edit
/// in place. The outer list rebuilds when the session pad list changes
/// (hotplug while open); per-pad inner bindings follow the view model
/// live, and each pad's inner tab selection is Editor-owned so switching
/// console tabs keeps working across rebuilds.
pub(super) fn gamepads_blocks(
    editor: &Rc<Editor>,
    capture: &Capture,
    clear: &Capture,
) -> Binding<Vec<Keyed<GamepadBlock>>> {
    let editor = editor.clone();
    let capture = capture.clone();
    let clear = clear.clone();
    // Blocks rebuild on hotplug and language change: tab titles are
    // framework-static strings, so the language leg keeps the frozen
    // snapshots (machine and shortcuts tab titles) fresh.
    let root = editor.pads.bind(Clone::clone, None).zip(&editor.language());
    root.map(move |(entries, _)| {
        entries
            .into_iter()
            .map(|entry| {
                let editor = editor.clone();
                let capture = capture.clone();
                let clear = clear.clone();
                // Device descriptor, never a position: disconnects compact
                // the list, but settings rows, mapping targets, and
                // selection stores all key on the device.
                let device = entry.device.clone();
                let name_binding = editor.pads.bind(
                    move |pads| {
                        pads.iter()
                            .find(|entry| entry.device == device)
                            .map(|entry| entry.name.clone())
                            .unwrap_or_default()
                    },
                    None,
                );
                let label = name_binding.clone();
                let tab_label = label.get();
                let assignment = pad_assignment_radio(&editor, &entry.device);
                let (deadzone, deadzone_label) = pad_deadzone_slider(&editor, &entry.device);
                let stick_left = pad_device_row(
                    &editor,
                    &entry.device,
                    "stick-left",
                    UiText::LeftStick,
                    |row| row.left_stick_enabled,
                    GamepadViewModel::set_left_stick_enabled,
                );
                let stick_right = pad_device_row(
                    &editor,
                    &entry.device,
                    "stick-right",
                    UiText::RightStick,
                    |row| row.right_stick_enabled,
                    GamepadViewModel::set_right_stick_enabled,
                );
                let dpad = pad_device_row(
                    &editor,
                    &entry.device,
                    "dpad",
                    UiText::DpadSource,
                    |row| row.dpad_enabled,
                    GamepadViewModel::set_dpad_enabled,
                );
                let layout = entry.layout;
                let system_pages =
                    pad_mapping_pages(&editor, &entry.device, &capture, &clear, layout);
                let system_selection = editor
                    .pad_system_selection(&entry.device)
                    .bind(Clone::clone, Some(|page: &mut String, value| *page = value));
                Keyed::new(
                    format!("pad-{}", entry.device),
                    Store::new(
                        GamepadBlock {
                            label,
                            tab_label,
                            assignment: Some(assignment),
                            deadzone,
                            deadzone_label,
                            stick_left: Some(stick_left),
                            stick_right: Some(stick_right),
                            dpad: Some(dpad),
                            system_selection,
                            system_pages,
                        },
                        editor.executor.clone(),
                    ),
                )
            })
            .collect()
    })
}

/// Player assignment radio for one device: Not assigned plus
/// Player 1/2, with rival clearing. The setter lives on the source
/// binding: convert-only writes would leave a silently read-only row.
fn pad_assignment_radio(editor: &Rc<Editor>, device: &str) -> Keyed<ChoiceRow> {
    let vm = &editor.vm;
    let items: Binding<Vec<ChoiceView<Option<usize>>>> = editor.binding(
        vm.general.view.clone(),
        |general| {
            let i18n = I18n::new(crate::display_language(general.language));
            vec![
                ChoiceView {
                    value: None,
                    label: i18n.text(UiText::NotAssigned),
                },
                ChoiceView {
                    value: Some(0),
                    label: i18n.text(UiText::PlayerOne),
                },
                ChoiceView {
                    value: Some(1),
                    label: i18n.text(UiText::PlayerTwo),
                },
            ]
        },
        None,
    );
    let gamepads_write = vm.gamepads.clone();
    let device = device.to_string();
    let setter_device = device.clone();
    let key_device = device.clone();
    let selected: Binding<Option<usize>> = editor.binding(
        vm.gamepads.view.clone(),
        move |gamepads| {
            gamepads
                .pads
                .iter()
                .find(|row| row.device == device)
                .and_then(|row| row.port)
        },
        Some(
            Rc::new(move |port: Option<usize>| gamepads_write.set_pad_port(&setter_device, port))
                as Rc<dyn Fn(Option<usize>) -> Result<(), ViewModelError>>,
        ),
    );
    let selected_string: Binding<String> = selected.convert(
        move |value| {
            value
                .map(|port| port.to_string())
                .unwrap_or_else(|| "none".to_string())
        },
        move |id: String| -> Result<Option<usize>, String> {
            if id == "none" {
                Ok(None)
            } else if let Ok(port) = id.parse::<usize>() {
                Ok(Some(port))
            } else {
                // Ids come from our own items list; unreachable.
                Ok(None)
            }
        },
    );
    let selection = super::ChoiceBinding {
        items: items.map(|views| {
            views
                .into_iter()
                .map(|view| Choice {
                    id: view
                        .value
                        .map(|port| port.to_string())
                        .unwrap_or_else(|| "none".to_string()),
                    label: view.label,
                })
                .collect()
        }),
        selected: selected_string,
    };
    Keyed::new(
        format!("pad-{key_device}-assignment"),
        Store::new(
            ChoiceRow {
                label: editor.tr(UiText::Player),
                choices: selection.items,
                selected: selection.selected,
                enabled: Binding::constant(true),
            },
            editor.executor.clone(),
        ),
    )
}

/// Deadzone slider for one enumerated pad: 1% steps across 0..=90.
fn pad_deadzone_slider(editor: &Rc<Editor>, device: &str) -> (Binding<f64>, Binding<String>) {
    let vm = &editor.vm;
    let zones = vm.gamepads.clone();
    let device = device.to_string();
    let setter_device = device.clone();
    let percent: Binding<u8> = editor.binding(
        vm.gamepads.view.clone(),
        move |value: &GamepadTabView| {
            value
                .pads
                .iter()
                .find(|row| row.device == device)
                .map(|row| row.deadzone)
                .unwrap_or(DEFAULT_DEADZONE_PERCENT)
        },
        Some(
            Rc::new(move |percent: u8| zones.set_deadzone(&setter_device, percent))
                as Rc<dyn Fn(u8) -> Result<(), ViewModelError>>,
        ),
    );
    let value = percent.convert(f64::from, |value| {
        super::checked_integer(value, 0.0, DEADZONE_MAX_PERCENT as f64).map(|value| value as u8)
    });
    let label = editor.language().zip(&value).map(|(lang, value)| {
        format!(
            "{}: {value:.0}%",
            I18n::new(crate::display_language(lang)).text(UiText::Deadzone)
        )
    });
    (value, label)
}

/// Per-device enable toggle as an On/Off choice row (the dialog has
/// no switch widget). One row each for left stick, right stick, D-pad.
fn pad_device_row(
    editor: &Rc<Editor>,
    device: &str,
    key: &str,
    label: UiText,
    read: impl Fn(&PadPortView) -> bool + 'static,
    write: impl Fn(&GamepadViewModel, &str, bool) -> Result<(), ViewModelError> + 'static,
) -> Keyed<ChoiceRow> {
    let vm = &editor.vm;
    let items: Binding<Vec<ChoiceView<bool>>> = editor.binding(
        vm.general.view.clone(),
        |general| {
            let i18n = I18n::new(crate::display_language(general.language));
            vec![
                ChoiceView {
                    value: false,
                    label: i18n.text(UiText::Off),
                },
                ChoiceView {
                    value: true,
                    label: i18n.text(UiText::On),
                },
            ]
        },
        None,
    );
    let pads = vm.gamepads.clone();
    let device = device.to_string();
    let writer_device = device.clone();
    let key_device = device.clone();
    let selected = editor.binding(
        vm.gamepads.view.clone(),
        move |value: &GamepadTabView| {
            value
                .pads
                .iter()
                .find(|row| row.device == device)
                .map(&read)
                .unwrap_or(true)
        },
        Some(
            Rc::new(move |enabled: bool| write(&pads, &writer_device, enabled))
                as Rc<dyn Fn(bool) -> Result<(), ViewModelError>>,
        ),
    );
    let selection = choice(items, selected);
    Keyed::new(
        format!("pad-{key_device}-{key}"),
        Store::new(
            ChoiceRow {
                label: editor.tr(label),
                choices: selection.items,
                selected: selection.selected,
                enabled: Binding::constant(true),
            },
            editor.executor.clone(),
        ),
    )
}

/// Per-system pad mapping pages for one device. Assigned pads get one
/// live page per machine; unassigned pads get one hint tab naming the
/// missing assignment step. `layout` names the pad's caps.
fn pad_mapping_pages(
    editor: &Rc<Editor>,
    device: &str,
    capture: &Capture,
    clear: &Capture,
    layout: PadLayout,
) -> Binding<Vec<Keyed<GamepadSystemPage>>> {
    let vm = &editor.vm;
    let inputs: Vec<_> = vm.inputs().to_vec();
    // Shared refresh root: legs project real values (never unit), so
    // `distinct` lets genuine pad/port edits through while unrelated
    // edits stay silent. Pad writes change pad tables (not keyboard
    // sections), hence the pad_bindings leg.
    let mut any = editor
        .binding(vm.gamepads.view.clone(), |view| view.pads.clone(), None)
        .map(|_| ());
    for input in &inputs {
        let one = editor
            .binding(input.view.clone(), |view| view.pad_fingerprint, None)
            .map(|_| ());
        any = any.zip(&one).map(|_| ());
    }
    let vm = vm.clone();
    let device = device.to_string();
    let machine_pages: Vec<Keyed<GamepadSystemPage>> = inputs
        .into_iter()
        .enumerate()
        .map(|(index, input)| {
            let label = input.display_name().to_string();
            let vm = vm.clone();
            let device = device.clone();
            let key_device = device.clone();
            let section = any.clone().map(move |_| {
                let slot = vm
                    .gamepads
                    .view
                    .get()
                    .pads
                    .iter()
                    .find(|row| row.device == device)
                    .and_then(|row| row.port);
                input
                    .pad_sections(&device, slot, layout)
                    .into_iter()
                    .collect::<Vec<_>>()
            });
            let sections = binding_sections(section, editor, capture, clear);
            Keyed::new(
                format!("pad-{key_device}-system-{index}"),
                Store::new(
                    GamepadSystemPage { label, sections },
                    editor.executor.clone(),
                ),
            )
        })
        .collect();
    // Trailing Shortcuts sub-tab, mirroring the Controllers page: the
    // same global actions, each showing and capturing this pad's own
    // button. Bindings are per-pad, so every pad tab offers its own
    // column of the same rows. The section subscribes to the pad
    // shortcuts projection (pad columns, capture arm, language), never
    // the global revision: unrelated edits stay silent.
    let shortcuts_label = I18n::new(crate::display_language(
        editor.vm.general.view.get().language,
    ))
    .text(UiText::Shortcuts);
    let shortcuts_vm = editor.vm.shortcuts.clone();
    let device = device.to_string();
    let shortcut_key_device = device.clone();
    let hint_device = device.clone();
    let slot_device = device.clone();
    let shortcuts_section = editor.binding(
        shortcuts_vm.pad_state.clone(),
        move |state| {
            vec![BindingSectionView {
                label: String::new(),
                rows: ShortcutsViewModel::pad_section_rows(state, &device, layout),
            }]
        },
        None,
    );
    let shortcuts_page = Keyed::new(
        format!("pad-{shortcut_key_device}-shortcuts"),
        Store::new(
            GamepadSystemPage {
                label: shortcuts_label,
                sections: binding_sections(shortcuts_section, editor, capture, clear),
            },
            editor.executor.clone(),
        ),
    );
    // Unassigned pads show one hint tab instead of a blank tab per
    // machine: the hint names the missing step, and the assignment radio
    // above the tabs performs it. The shortcuts tab stays either way.
    let hint_section: Binding<Option<BindingSectionView>> = editor.language().map(|lang| {
        Some(BindingSectionView {
            label: I18n::new(crate::display_language(lang)).text(UiText::DescPadUnassigned),
            rows: Vec::new(),
        })
    });
    let hint_page = Keyed::new(
        format!("pad-{hint_device}-unassigned"),
        Store::new(
            GamepadSystemPage {
                label: editor.tr(UiText::NotAssigned).get(),
                sections: binding_sections(
                    hint_section.map(|section| section.into_iter().collect::<Vec<_>>()),
                    editor,
                    capture,
                    clear,
                ),
            },
            editor.executor.clone(),
        ),
    );
    let slot_root = editor.binding(
        editor.vm.gamepads.view.clone(),
        move |view| {
            view.pads
                .iter()
                .find(|row| row.device == slot_device)
                .and_then(|row| row.port)
        },
        None,
    );
    slot_root.map(move |slot| {
        let mut pages = match slot {
            None => vec![hint_page.clone()],
            Some(_) => machine_pages.clone(),
        };
        pages.push(shortcuts_page.clone());
        pages
    })
}

/// Keyboard-only binding sections for one machine tab: the view's own
/// sections, never the per-pad appendages (those live on Gamepads).
/// One input-view subscription: unrelated edits stay silent, while row
/// values still refresh because capture and language changes
/// re-project the view itself.
fn keyboard_sections(
    editor: &Rc<Editor>,
    input: &InputSettingsViewModel,
    capture: &Capture,
    clear: &Capture,
) -> Binding<Vec<Keyed<BindingPage>>> {
    let sections = editor.binding(input.view.clone(), |view| view.sections.clone(), None);
    binding_sections(sections, editor, capture, clear)
}

/// Single global shortcuts section, fed by its own view: captures and
/// language switches re-project the view itself, so no global tick is
/// needed. The page store is built once — per-notify `Store::new` churn
/// is gone — while the inner section binding keeps rows live.
/// A one-item Repeat (not ContentControl) keeps the established
/// item-template path.
/// The section always renders under a Shortcuts tab (controllers or one
/// pad's sub-tabs), so its subtitle is blanked: repeating the tab title
/// would double-annotate every row block.
pub(super) fn shortcuts_page(
    editor: &Rc<Editor>,
    capture: &Capture,
    clear: &Capture,
) -> Binding<Vec<Keyed<BindingPage>>> {
    let vm = &editor.vm;
    let executor = editor.executor.clone();
    let section = editor.binding(
        vm.shortcuts.view.clone(),
        |view| {
            let mut view = view.clone();
            view.label = String::new();
            Some(view)
        },
        None,
    );
    let page = Keyed::new(
        "global".to_string(),
        Store::new(
            binding_page(section, editor, capture, clear),
            executor.clone(),
        ),
    );
    Binding::constant(vec![page])
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn choices_follow_vm_order_and_unknown_selection_stays_empty() {
        let choices = vec![
            ChoiceView {
                value: 7,
                label: "Seven".into(),
            },
            ChoiceView {
                value: 2,
                label: "Two".into(),
            },
        ];
        let row = choice_row("Field".into(), &choices, &2);
        assert_eq!(row.selected.get(), "1");
        assert_eq!(row.choices.get()[0].label, "Seven");
        assert!(
            choice_row("Field".into(), &choices, &9)
                .selected
                .get()
                .is_empty()
        );
    }

    struct TestExecutor;
    impl panechord::Executor for TestExecutor {
        fn spawn(&self, _: std::pin::Pin<Box<dyn std::future::Future<Output = ()>>>) {
            panic!("layout must not dispatch async work");
        }
    }

    /// Headless editor on the real adapter: the temp dir owner must stay
    /// alive so the isolated settings root outlives the dialog.
    fn headless_editor() -> (
        Rc<Editor>,
        crate::SessionAdapter,
        crate::session::test_fixture::TempDir,
    ) {
        use crate::session::test_fixture::loaded_adapter;
        use nerust_gui_application::SettingsPort;
        let (adapter, dir) = loaded_adapter();
        let editor = Editor::new(adapter.settings().clone(), &adapter, Rc::new(TestExecutor))
            .expect("editor builds on real factories");
        (editor, adapter, dir)
    }

    /// Enabled no-op command factory for layout-only tests: rows still
    /// build their bindings, and invoking the command runs its body.
    fn noop_capture(executor: &Rc<dyn panechord::Executor>) -> Capture {
        let flag = Store::new(String::new(), executor.clone());
        Rc::new(move |_: CaptureTarget| {
            flag.command(
                |_: &String| true,
                |_: &Store<String>, ()| {},
                Binding::constant(()),
            )
        })
    }

    /// Enabled no-op reset factory for layout-only tests.
    fn noop_reset(executor: &Rc<dyn panechord::Executor>) -> Reset {
        let flag = Store::new(String::new(), executor.clone());
        Rc::new(move |_: crate::settings::ResetScope| {
            flag.command(
                |_: &String| true,
                |_: &Store<String>, ()| {},
                Binding::constant(()),
            )
        })
    }

    const TEST_PAD_NAMES: [&str; 2] = ["Alpha Pad", "Beta Pad"];

    /// Simulate enumeration: the headless adapter exposes no pads, so
    /// tests push the session list the live dialog snapshots at open.
    /// Keys double as display names here (no pad_names rows in the test
    /// vault); layouts ride the same poll. Revision 1: the headless
    /// adapter sits at topology zero.
    fn sync_test_pads(editor: &Rc<Editor>) {
        let committed = editor.vm.snapshot();
        editor.sync_pads(
            1,
            TEST_PAD_NAMES.iter().map(|name| name.to_string()).collect(),
            test_layouts(&TEST_PAD_NAMES),
            &committed,
        );
    }
    fn test_layouts(names: &[&str]) -> std::collections::BTreeMap<String, PadLayout> {
        names
            .iter()
            .map(|name| (name.to_string(), nerust_input_traits::PadLayout::Xbox))
            .collect()
    }
    fn port_of(editor: &Rc<Editor>, device: &str) -> Option<usize> {
        editor
            .vm
            .gamepads
            .view
            .get()
            .pads
            .iter()
            .find(|row| row.device == device)
            .and_then(|row| row.port)
    }
    fn deadzone_of(editor: &Rc<Editor>, device: &str) -> u8 {
        editor
            .vm
            .gamepads
            .view
            .get()
            .pads
            .iter()
            .find(|row| row.device == device)
            .map(|row| row.deadzone)
            .unwrap()
    }

    fn test_blocks(
        editor: &Rc<Editor>,
        capture: &Capture,
        clear: &Capture,
    ) -> Vec<Keyed<GamepadBlock>> {
        sync_test_pads(editor);
        gamepads_blocks(editor, capture, clear).get()
    }

    /// Gamepads blocks render one block per enumerated pad (assignment
    /// radio, deadzone, per-device switches, per-system mappings), and writing
    /// a row routes through the gamepad view model. Pre-backend
    /// enumeration is empty.
    #[test]
    fn gamepads_blocks_list_per_pad_settings() {
        let (editor, _adapter, _dir) = headless_editor();
        let executor: Rc<dyn panechord::Executor> = Rc::new(TestExecutor);
        let capture = noop_capture(&executor);
        let clear = noop_capture(&executor);
        // No backend pads enumerated: no blocks, like the live dialog.
        assert!(
            gamepads_blocks(&editor, &capture, &clear).get().is_empty(),
            "no enumerated pads means no blocks"
        );
        let blocks = test_blocks(&editor, &capture, &clear);
        assert_eq!(blocks.len(), 2, "one block per enumerated pad");
        let snapshot = blocks[0].model.snapshot();
        let assignment = snapshot
            .assignment
            .as_ref()
            .expect("assignment radio builds")
            .model
            .snapshot();
        assert_eq!(assignment.choices.get().len(), 3, "none plus two players");
        assert_eq!(
            assignment.selected.get(),
            "none",
            "fresh pads park until claimed"
        );
        // Headings name the connected pad; the tab title shares the
        // heading derivation, so renames track it.
        assert_eq!(snapshot.label.get(), "Alpha Pad");
        assert_eq!(snapshot.tab_label, "Alpha Pad");
        // Deadzone is a 1%-step slider across the schema range, never
        // blank: the default renders its value with a localized caption.
        assert_eq!(snapshot.deadzone.get(), 10.0, "default deadzone");
        assert!(
            snapshot.deadzone_label.get().contains("10"),
            "slider caption shows the percent"
        );
        // Per-device switches render one labeled row each, all on by
        // default; keys stay stable for the surface backend.
        for (field, key, want) in [
            (
                &snapshot.stick_left,
                "pad-Alpha Pad-stick-left",
                "Left stick",
            ),
            (
                &snapshot.stick_right,
                "pad-Alpha Pad-stick-right",
                "Right stick",
            ),
            (&snapshot.dpad, "pad-Alpha Pad-dpad", "D-pad"),
        ] {
            let row = field.as_ref().expect("device row builds").model.snapshot();
            assert!(!row.label.get().is_empty());
            assert_eq!(row.label.get(), want);
            assert_eq!(field.as_ref().expect("device row builds").key, key);
            assert_eq!(row.selected.get(), "1", "devices default on");
        }
        // Reassigning to player 2 parks rivals: the radio re-reads there.
        editor
            .vm
            .gamepads
            .set_pad_port("Alpha Pad", Some(1))
            .expect("port applies");
        let selected: Vec<String> = gamepads_blocks(&editor, &capture, &clear)
            .get()
            .iter()
            .map(|block| {
                block
                    .model
                    .snapshot()
                    .assignment
                    .as_ref()
                    .expect("assignment radio builds")
                    .model
                    .snapshot()
                    .selected
                    .get()
            })
            .collect();
        assert_eq!(selected, vec!["1".to_string(), "none".to_string()]);
        editor
            .vm
            .gamepads
            .set_pad_port("Alpha Pad", Some(0))
            .expect("port restores");
        // Deadzone slider writes route through the view model, grow the
        // table, and render off-list values instead of blanking: the old
        // choice row showed empty for anything outside its steps.
        assert!(snapshot.deadzone.set(12.0));
        assert_eq!(deadzone_of(&editor, "Alpha Pad"), 12);
        assert!(
            snapshot.deadzone_label.get().contains("12"),
            "off-step value renders, not blank"
        );
        assert!(!snapshot.deadzone.set(12.5), "fractional percent rejected");
        assert_eq!(deadzone_of(&editor, "Alpha Pad"), 12);
    }

    /// Pad system tabs: one tab per machine in input order, each carrying
    /// that system's live mapping sections, plus a trailing Shortcuts
    /// tab with the shared global actions.
    #[test]
    fn gamepad_system_tabs_list_per_machine_sections() {
        let (editor, _adapter, _dir) = headless_editor();
        let executor: Rc<dyn panechord::Executor> = Rc::new(TestExecutor);
        let capture = noop_capture(&executor);
        let clear = noop_capture(&executor);
        editor
            .vm
            .gamepads
            .set_pad_port("Alpha Pad", Some(0))
            .expect("pad assigns");
        let blocks = test_blocks(&editor, &capture, &clear);
        let snapshot = blocks[0].model.snapshot();
        let mut expected: Vec<String> = editor
            .vm
            .inputs()
            .iter()
            .map(|input| input.display_name().to_string())
            .collect();
        expected.push(editor.tr(UiText::Shortcuts).get());
        assert!(!expected.is_empty(), "test factories provide machines");
        let pages = snapshot.system_pages.get();
        assert_eq!(
            pages
                .iter()
                .map(|page| page.model.snapshot().label.clone())
                .collect::<Vec<_>>(),
            expected,
            "machine tabs in input order plus trailing shortcuts"
        );
        assert!(
            pages
                .iter()
                .all(|page| page.key.starts_with("pad-Alpha Pad-system-")
                    || page.key == "pad-Alpha Pad-shortcuts"),
            "system tab keys stay stable across rebuilds"
        );
        assert!(
            snapshot.system_selection.get().is_empty(),
            "per-pad system selection starts unset like the page tabs"
        );
        for page in &pages {
            let _ = page.model.snapshot().sections.get();
        }
    }

    /// Capturing a pad button refreshes the mapping rows in place: the
    /// override lands in pad bindings, the input views change, and the
    /// cached pages re-fire with the new label instead of going stale.
    /// The old unit legs (`|_| ()`) suppressed every post-build
    /// notification via `distinct`, so rows froze at dialog-open values.
    /// Note: plain `.get()` reads always pull live values, so this test
    /// counts push notifications instead of re-reading row text.
    #[test]
    fn gamepad_capture_refreshes_mapping_row() {
        use nerust_input_traits::StandardButton;
        let (editor, _adapter, _dir) = headless_editor();
        let executor: Rc<dyn panechord::Executor> = Rc::new(TestExecutor);
        let capture = noop_capture(&executor);
        let clear = noop_capture(&executor);
        editor
            .vm
            .gamepads
            .set_pad_port("Alpha Pad", Some(0))
            .expect("pad assigns");
        let blocks = test_blocks(&editor, &capture, &clear);
        let snapshot = blocks[0].model.snapshot();
        let layout = PadLayout::default();
        let slot = port_of(&editor, "Alpha Pad");
        let target = editor
            .vm
            .inputs()
            .iter()
            .filter_map(|input| input.pad_sections("Alpha Pad", slot, layout))
            .flat_map(|section| section.rows)
            .find(|row| matches!(row.target, CaptureTarget::PadBinding { .. }))
            .map(|row| row.target)
            .expect("a pad mapping row exists");
        // Push notifications on one live system page: one synchronous
        // fire for subscribing, one more per genuine rebuild.
        let page = snapshot
            .system_pages
            .get()
            .into_iter()
            .find(|page| !page.model.snapshot().sections.get().is_empty())
            .expect("a non-empty system page")
            .model
            .snapshot();
        let fires = Rc::new(std::cell::Cell::new(0usize));
        let _subscription = page.sections.subscribe({
            let fires = fires.clone();
            Rc::new(move |_| fires.set(fires.get() + 1))
        });
        let subscribed = fires.get();
        assert!(subscribed >= 1, "subscribing replays the current pages");
        editor
            .vm
            .capture
            .start_capture(target)
            .expect("capture starts");
        assert_eq!(
            fires.get(),
            subscribed,
            "arming capture alone rebuilds nothing"
        );
        editor.vm.capture.apply_captured_pad(button());
        assert_eq!(
            fires.get(),
            subscribed + 1,
            "committing the press rebuilds pages"
        );
        // The rebuilt rows show the new button, and the override is
        // recorded in a machine table.
        let layout = PadLayout::default();
        let expected = nerust_settings_core::labels::pad_cap(button(), layout).to_string();
        let shown = page
            .sections
            .get()
            .iter()
            .flat_map(|page| page.model.snapshot().rows.get())
            .map(|row| row.model.snapshot().value.get())
            .collect::<Vec<_>>();
        assert!(
            shown.contains(&expected),
            "rebuilt rows show the new button"
        );
        let recorded = editor
            .vm
            .inputs()
            .iter()
            .any(|input| input.view.get().pad_fingerprint != 0);
        assert!(recorded, "override recorded in a machine table");

        fn button() -> StandardButton {
            StandardButton::South
        }
    }

    /// Assignment radio roundtrip through the actual ChoiceRow store:
    /// writing the choice id ("1" for player 2) must land in settings
    /// and park same-port rivals, exactly as the UI drives it.
    #[test]
    fn gamepad_assignment_radio_write_reaches_settings() {
        let (editor, _adapter, _dir) = headless_editor();
        let executor: Rc<dyn panechord::Executor> = Rc::new(TestExecutor);
        let capture = noop_capture(&executor);
        let clear = noop_capture(&executor);
        let blocks = test_blocks(&editor, &capture, &clear);
        let radio = blocks[0]
            .model
            .snapshot()
            .assignment
            .as_ref()
            .expect("assignment radio builds")
            .model
            .snapshot();
        assert!(radio.selected.set("1".to_string()));
        assert_eq!(port_of(&editor, "Alpha Pad"), Some(1));
        assert_eq!(port_of(&editor, "Beta Pad"), None);
        let selected: Vec<String> = gamepads_blocks(&editor, &capture, &clear)
            .get()
            .iter()
            .map(|block| {
                block
                    .model
                    .snapshot()
                    .assignment
                    .as_ref()
                    .expect("assignment radio builds")
                    .model
                    .snapshot()
                    .selected
                    .get()
            })
            .collect();
        assert_eq!(selected, vec!["1".to_string(), "none".to_string()]);
    }

    /// Inner console tabs switch: the per-pad system selection binding
    /// writes through (it used to hang off a dropped store, so tab
    /// switches silently died), and a hotplug rebuild keeps the choice.
    #[test]
    fn gamepad_system_selection_switches_console_tabs() {
        let (editor, _adapter, _dir) = headless_editor();
        let executor: Rc<dyn panechord::Executor> = Rc::new(TestExecutor);
        let capture = noop_capture(&executor);
        let clear = noop_capture(&executor);
        let blocks = test_blocks(&editor, &capture, &clear);
        let snapshot = blocks[0].model.snapshot();
        let pages = snapshot.system_pages.get();
        assert!(!pages.is_empty(), "test machines provide console tabs");
        // Switch to a named tab from the unset default: with the old
        // dropped store this write silently died and tabs never switched.
        let target = pages.last().expect("last console tab").key.clone();
        assert!(
            snapshot.system_selection.set(target.clone()),
            "inner tab selection accepts the switch"
        );
        assert_eq!(snapshot.system_selection.get(), target);
        // A hotplug rebuild replaces the blocks but not the Editor-owned
        // selection store, so the open console tab stays put.
        let committed = editor.vm.snapshot();
        editor.sync_pads(
            2,
            ["Alpha Pad", "Beta Pad", "Gamma Pad"]
                .into_iter()
                .map(str::to_string)
                .collect(),
            test_layouts(&["Alpha Pad", "Beta Pad", "Gamma Pad"]),
            &committed,
        );
        let rebuilt = gamepads_blocks(&editor, &capture, &clear).get();
        assert_eq!(rebuilt.len(), 3, "hotplug grows the blocks");
        assert_eq!(
            rebuilt[0].model.snapshot().system_selection.get(),
            target,
            "console tab survives the rebuild"
        );
    }

    /// Hotplug while open adds a named block and drops it on disconnect;
    /// an unnamed rank falls back to the rank label instead of showing
    /// a stale name.
    #[test]
    fn gamepad_hotplug_adds_named_block_while_open() {
        let (editor, _adapter, _dir) = headless_editor();
        let executor: Rc<dyn panechord::Executor> = Rc::new(TestExecutor);
        let capture = noop_capture(&executor);
        let clear = noop_capture(&executor);
        assert!(
            gamepads_blocks(&editor, &capture, &clear).get().is_empty(),
            "dialog opens with no pads"
        );
        assert!(
            editor.sync_pads(
                1,
                vec!["Hot Pad".to_string()],
                test_layouts(&["Hot Pad"]),
                &editor.vm.snapshot(),
            ),
            "connect reports a change"
        );
        let blocks = gamepads_blocks(&editor, &capture, &clear).get();
        assert_eq!(blocks.len(), 1, "connected pad gains a block");
        assert_eq!(blocks[0].model.snapshot().label.get(), "Hot Pad");
        assert_eq!(blocks[0].model.snapshot().tab_label, "Hot Pad");
        assert!(
            !editor.sync_pads(
                1,
                vec!["Hot Pad".to_string()],
                test_layouts(&["Hot Pad"]),
                &editor.vm.snapshot(),
            ),
            "identical resync is a no-op"
        );
        // Disconnect drops the block instead of stranding a stale entry.
        assert!(editor.sync_pads(
            2,
            vec![],
            std::collections::BTreeMap::new(),
            &editor.vm.snapshot()
        ));
        assert!(
            gamepads_blocks(&editor, &capture, &clear).get().is_empty(),
            "disconnect removes the block"
        );
        assert!(editor.sync_pads(
            3,
            vec![String::new()],
            test_layouts(&[""]),
            &editor.vm.snapshot()
        ));
        let blocks = gamepads_blocks(&editor, &capture, &clear).get();
        assert!(
            blocks[0].model.snapshot().label.get().is_empty(),
            "empty descriptors stay empty (connects reject them)"
        );
    }

    /// Connect-while-open adopts the committed row: a first pad arriving
    /// after the dialog opened shows its vault name (never the UUID-hex
    /// key) and its claimed Player 1 (never unassigned), and the draft
    /// keeps the row so saving preserves the claim instead of wiping it.
    #[test]
    fn hotplug_adopts_committed_claim_and_name() {
        let (editor, _adapter, _dir) = headless_editor();
        let executor: Rc<dyn panechord::Executor> = Rc::new(TestExecutor);
        let capture = noop_capture(&executor);
        let clear = noop_capture(&executor);
        // Dialog opened with no pads; the session connect claims Player 1
        // and writes the display name to the committed snapshot.
        let mut committed = editor.vm.snapshot();
        committed
            .shared
            .input
            .gamepad
            .pad_ports
            .insert("0300uuidhex".to_string(), Default::default());
        committed
            .shared
            .input
            .gamepad
            .pad_ports
            .get_mut("0300uuidhex")
            .expect("inserted row")
            .slot = Some(0);
        committed
            .shared
            .input
            .gamepad
            .pad_names
            .insert("0300uuidhex".to_string(), "Real Pad".to_string());
        assert!(
            editor.sync_pads(
                1,
                vec!["0300uuidhex".to_string()],
                test_layouts(&["0300uuidhex"]),
                &committed,
            ),
            "connect reports a change"
        );
        let blocks = gamepads_blocks(&editor, &capture, &clear).get();
        assert_eq!(blocks.len(), 1, "connected pad gains a block");
        assert_eq!(blocks[0].model.snapshot().label.get(), "Real Pad");
        assert_eq!(blocks[0].model.snapshot().tab_label, "Real Pad");
        let assignment = blocks[0]
            .model
            .snapshot()
            .assignment
            .clone()
            .expect("assignment row renders");
        assert_eq!(
            assignment.model.snapshot().selected.get(),
            "0",
            "fresh claim reads Player 1, not unassigned"
        );
        // The draft keeps the adopted row, so a later save preserves the
        // session claim instead of wiping it.
        assert_eq!(
            editor.vm.snapshot().shared.input.gamepad.pad_ports["0300uuidhex"].slot,
            Some(0)
        );
        assert_eq!(
            editor.vm.snapshot().shared.input.gamepad.pad_names["0300uuidhex"],
            "Real Pad"
        );
    }

    /// UUID-hex keys resolve through the vault display names; keys
    /// without a stored name fall back to the key itself.
    #[test]
    fn pad_entries_resolve_vault_names_with_key_fallback() {
        use super::super::pad_entries;
        let live = vec!["0300uuidhex".to_string(), "bare-pad".to_string()];
        let names =
            std::collections::BTreeMap::from([("0300uuidhex".to_string(), "My Pad".to_string())]);
        let entries = pad_entries(live, &test_layouts(&["0300uuidhex", "bare-pad"]), &names);
        assert_eq!(entries[0].device, "0300uuidhex");
        assert_eq!(entries[0].name, "My Pad");
        assert_eq!(entries[1].device, "bare-pad");
        assert_eq!(entries[1].name, "bare-pad");
    }

    /// Disconnecting the selected pad falls the outer tab selection back
    /// to the first live pad instead of stranding it on a removed block.
    #[test]
    fn gamepad_disconnect_resets_dangling_tab_selection() {
        let (editor, _adapter, _dir) = headless_editor();
        let committed = editor.vm.snapshot();
        editor.sync_pads(
            1,
            vec!["Alpha Pad".to_string(), "Beta Pad".to_string()],
            test_layouts(&["Alpha Pad", "Beta Pad"]),
            &committed,
        );
        let _ = editor
            .gamepads_page
            .update(|page: &mut String| *page = "pad-Beta Pad".to_string());
        let committed = editor.vm.snapshot();
        assert!(editor.sync_pads(
            2,
            vec!["Alpha Pad".to_string()],
            test_layouts(&["Alpha Pad"]),
            &committed,
        ));
        assert_eq!(
            editor.gamepads_page.with(|page| page.clone()),
            "pad-Alpha Pad",
            "selection falls back to the first live pad"
        );
    }
    /// Mapping rows name the connected pad's caps: a Sony pad shows its
    /// printed symbols, not the fallback diamond.
    #[test]
    fn gamepad_mapping_rows_follow_connected_vendor() {
        use nerust_input_traits::{PadLayout, SONY_VENDOR_ID};
        let (editor, _adapter, _dir) = headless_editor();
        let executor: Rc<dyn panechord::Executor> = Rc::new(TestExecutor);
        let capture = noop_capture(&executor);
        let clear = noop_capture(&executor);
        editor
            .vm
            .gamepads
            .set_pad_port("Sony Pad", Some(0))
            .expect("pad assigns");
        let committed = editor.vm.snapshot();
        editor.sync_pads(
            1,
            vec!["Sony Pad".to_string()],
            std::collections::BTreeMap::from([(
                "Sony Pad".to_string(),
                PadLayout::for_vendor(Some(SONY_VENDOR_ID)),
            )]),
            &committed,
        );
        let blocks = gamepads_blocks(&editor, &capture, &clear).get();
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].model.snapshot().label.get(), "Sony Pad");
        let values: Vec<String> = blocks[0]
            .model
            .snapshot()
            .system_pages
            .get()
            .iter()
            .flat_map(|page| page.model.snapshot().sections.get())
            .flat_map(|page| page.model.snapshot().rows.get())
            .map(|row| row.model.snapshot().value.get())
            .collect();
        assert!(
            values.iter().any(|value| value == "×"),
            "Sony South cap renders its symbol: {values:?}"
        );
        // The tab title already names the machine, so machine subtitles
        // name the driven player; the trailing shortcuts page blanks its
        // subtitle instead of repeating its own tab title, and the blank
        // header collapses instead of leaving an empty row.
        let subtitles: Vec<(String, bool)> = blocks[0]
            .model
            .snapshot()
            .system_pages
            .get()
            .iter()
            .flat_map(|page| page.model.snapshot().sections.get())
            .map(|page| {
                let snapshot = page.model.snapshot();
                (snapshot.label.get(), snapshot.show_label.get())
            })
            .collect();
        assert!(
            !subtitles.is_empty()
                && subtitles
                    .iter()
                    .all(|(label, show)| (*label == "Player 1" && *show)
                        || (label.is_empty() && !show)),
            "player subtitles show, blank shortcuts subtitle collapses: {subtitles:?}"
        );
        assert!(
            subtitles.iter().any(|(label, _)| label.is_empty()),
            "shortcuts page blanks its repeated title: {subtitles:?}"
        );
    }

    /// Unassigned pads show one hint tab instead of a blank tab per
    /// machine: the hint names the missing assignment step, and the
    /// shortcuts tab stays available either way.
    #[test]
    fn unassigned_pad_shows_hint_instead_of_blank_tabs() {
        let (editor, _adapter, _dir) = headless_editor();
        let executor: Rc<dyn panechord::Executor> = Rc::new(TestExecutor);
        let capture = noop_capture(&executor);
        let clear = noop_capture(&executor);
        let committed = editor.vm.snapshot();
        editor.sync_pads(
            1,
            vec!["Alpha Pad".to_string()],
            test_layouts(&["Alpha Pad"]),
            &committed,
        );
        editor
            .vm
            .gamepads
            .set_pad_port("Alpha Pad", None)
            .expect("pad unassigns");
        let pages = gamepads_blocks(&editor, &capture, &clear)
            .get()
            .into_iter()
            .next()
            .expect("one block")
            .model
            .snapshot()
            .system_pages
            .get();
        assert_eq!(pages.len(), 2, "hint tab plus shortcuts tab");
        let hint = pages[0].model.snapshot();
        assert!(
            !hint.label.is_empty(),
            "hint tab carries a title, never a blank strip"
        );
        let sections = hint.sections.get();
        assert_eq!(sections.len(), 1, "one hint section, not N blank tabs");
        let section = sections[0].model.snapshot();
        assert!(
            section.label.get().contains("player"),
            "hint section names the missing assignment: {:?}",
            section.label.get()
        );
        assert!(section.rows.get().is_empty(), "hint carries no dead rows");
        assert!(
            !pages[1].model.snapshot().sections.get().is_empty(),
            "shortcuts tab stays available while unassigned"
        );
    }

    /// Shortcut rows accept controller buttons on their own pad: arming
    /// a per-pad shortcut target arms the pad poll, and the pressed
    /// button lands on that pad's column while the keyboard column and
    /// other pads stay untouched.
    #[test]
    fn shortcut_capture_accepts_pad_button() {
        use nerust_input_traits::StandardButton;
        use nerust_settings_core::{editor::current_pad_binding, model::input::ShortcutAction};
        let (editor, _adapter, _dir) = headless_editor();
        let executor: Rc<dyn panechord::Executor> = Rc::new(TestExecutor);
        let capture = noop_capture(&executor);
        let clear = noop_capture(&executor);
        // Two pads live so the other pad's independence is observable.
        let committed = editor.vm.snapshot();
        editor.sync_pads(
            1,
            vec!["Alpha Pad".to_string(), "Beta Pad".to_string()],
            test_layouts(&["Alpha Pad", "Beta Pad"]),
            &committed,
        );
        let target = CaptureTarget::PadShortcut {
            pad: "Alpha Pad".to_string(),
            action: ShortcutAction::TogglePause,
        };
        assert!(!editor.pad_capture_armed(), "no target armed initially");
        editor
            .vm
            .capture
            .start_capture(target.clone())
            .expect("shortcut capture starts");
        assert!(
            editor.pad_capture_armed(),
            "per-pad shortcut targets arm the pad poll"
        );
        editor.vm.capture.cancel_capture();
        assert!(!editor.pad_capture_armed(), "cancel disarms the pad poll");
        editor
            .vm
            .capture
            .start_capture(target.clone())
            .expect("shortcut capture restarts");
        editor.apply_captured_pad(StandardButton::South);
        let snapshot = editor.vm.snapshot();
        assert_eq!(
            current_pad_binding(&snapshot, &target),
            Some(StandardButton::South),
            "pad press lands on that pad's shortcut column"
        );
        assert!(
            editor.vm.capture.view.get().target.is_none(),
            "capture completes in one press"
        );
        assert!(
            !editor.pad_capture_armed(),
            "completion disarms the pad poll"
        );
        // The pad's own Shortcuts sub-tab shows the captured button on
        // the same row; the other pad's sub-tab does not mirror it.
        let blocks = gamepads_blocks(&editor, &capture, &clear).get();
        let want = nerust_settings_core::labels::pad_cap(
            StandardButton::South,
            nerust_input_traits::PadLayout::Xbox,
        );
        let shown: Vec<String> = blocks[0]
            .model
            .snapshot()
            .system_pages
            .get()
            .iter()
            .find(|page| page.key == "pad-Alpha Pad-shortcuts")
            .expect("pad 0 shortcuts sub-tab exists")
            .model
            .snapshot()
            .sections
            .get()
            .iter()
            .flat_map(|page| page.model.snapshot().rows.get())
            .filter(|row| row.model.snapshot().value.get() == want)
            .map(|row| row.key.clone())
            .collect();
        assert_eq!(shown.len(), 1, "exactly the captured row shows {want}");
        // A second pad captures independently: pad 1 takes Guide while
        // pad 0 keeps South.
        let other = CaptureTarget::PadShortcut {
            pad: "Beta Pad".to_string(),
            action: ShortcutAction::TogglePause,
        };
        editor
            .vm
            .capture
            .start_capture(other.clone())
            .expect("second pad capture starts");
        editor.apply_captured_pad(StandardButton::Guide);
        let snapshot = editor.vm.snapshot();
        assert_eq!(
            current_pad_binding(&snapshot, &target),
            Some(StandardButton::South),
            "pad 0 keeps its own button"
        );
        assert_eq!(
            current_pad_binding(&snapshot, &other),
            Some(StandardButton::Guide),
            "pad 1 captures independently"
        );
        // The committed button re-renders live: subscribing after arming
        // fires once on the commit with the new cap, so the dialog never
        // needs a reopen to show it. (Arming itself also re-renders, to
        // surface the capture prompt.)
        let third = CaptureTarget::PadShortcut {
            pad: "Alpha Pad".to_string(),
            action: ShortcutAction::TogglePause,
        };
        editor
            .vm
            .capture
            .start_capture(third)
            .expect("third capture starts");
        let blocks = test_blocks(&editor, &capture, &clear);
        let page = blocks[0]
            .model
            .snapshot()
            .system_pages
            .get()
            .into_iter()
            .find(|page| page.key == "pad-Alpha Pad-shortcuts")
            .expect("pad 0 shortcuts sub-tab exists")
            .model
            .snapshot();
        let fires = Rc::new(std::cell::Cell::new(0usize));
        let _subscription = page.sections.subscribe({
            let fires = fires.clone();
            Rc::new(move |_| fires.set(fires.get() + 1))
        });
        let subscribed = fires.get();
        editor.apply_captured_pad(StandardButton::North);
        assert_eq!(
            fires.get(),
            subscribed + 1,
            "committing the press rebuilds the sub-tab"
        );
        let shown = page
            .sections
            .get()
            .iter()
            .flat_map(|page| page.model.snapshot().rows.get())
            .map(|row| row.model.snapshot().value.get())
            .collect::<Vec<_>>();
        assert!(
            shown.iter().any(|value| value == "Y"),
            "rebuilt rows show the new button: {shown:?}"
        );
    }

    /// Controllers pages are per-system (controller-type slots,
    /// keyboard mapping tables, static always-on keyboard note) plus a
    /// trailing Shortcuts page for the keyboard-driven global actions.
    /// Machine settings fields live on the Advanced tab's system pages,
    /// never here. No port state lives here (gamepad assignment lives on
    /// the Gamepads page); only the shortcuts page carries a reset.
    #[test]
    fn controllers_pages_list_per_system_slots_and_keys() {
        let (editor, _adapter, _dir) = headless_editor();
        let executor: Rc<dyn panechord::Executor> = Rc::new(TestExecutor);
        let capture = noop_capture(&executor);
        let clear = noop_capture(&executor);
        let pages = controllers_pages(&editor, &capture, &clear, &noop_reset(&executor));
        assert_eq!(
            pages.len(),
            editor.vm.inputs().len() + 1,
            "one page per machine plus shortcuts"
        );
        let (machines, trailing) = pages.split_at(pages.len() - 1);
        for page in machines {
            let snapshot = page.model.snapshot();
            assert!(!snapshot.label.is_empty());
            assert!(
                !snapshot.slots.is_empty(),
                "controllers pages keep their machine slots"
            );
            for slot in &snapshot.slots {
                let row = slot.model.snapshot();
                assert!(!row.label.get().is_empty());
                assert!(!row.choices.get().is_empty());
                assert!(!row.selected.get().is_empty());
            }
            assert!(
                !snapshot.key_sections.get().is_empty(),
                "controllers pages carry their key tables"
            );
            for section in snapshot.key_sections.get().iter() {
                assert!(
                    !section.key.starts_with("padbindings_"),
                    "controllers pages never carry pad appendages: {}",
                    section.key
                );
            }
            assert!(
                !snapshot.keyboard_note.get().is_empty(),
                "always-on keyboard note renders"
            );
            assert!(snapshot.show_note.get(), "machine note stays visible");
            assert!(snapshot.resets.is_empty(), "machine pages own no reset");
        }
        let shortcuts = trailing
            .first()
            .expect("trailing shortcuts page")
            .model
            .snapshot();
        assert_eq!(
            shortcuts.label,
            editor.tr(UiText::Shortcuts).get(),
            "shortcuts ride along as the last tab"
        );
        assert!(shortcuts.slots.is_empty(), "shortcuts own no slots");
        assert!(
            !shortcuts.show_note.get(),
            "empty shortcuts note collapses instead of leaving a blank row"
        );
        assert_eq!(shortcuts.resets.len(), 1, "shortcuts carry reset");
        // Slot writes route through the input view model.
        let slot = pages
            .iter()
            .flat_map(|page| page.model.snapshot().slots)
            .map(|slot| slot.model.snapshot())
            .find(|row| row.choices.get().len() > 1)
            .expect("a controllers slot has an alternative");
        let ids: Vec<String> = slot
            .choices
            .get()
            .into_iter()
            .map(|choice| choice.id)
            .collect();
        let original = slot.selected.get();
        let other = ids
            .iter()
            .find(|id| **id != original)
            .expect("slot has an alternative")
            .clone();
        assert!(slot.selected.set(other.clone()));
        assert_eq!(slot.selected.get(), other);
        assert!(slot.selected.set(original.clone()));
        assert_eq!(slot.selected.get(), original);
    }

    /// System pages are per-machine: the machine's own settings
    /// fields (video filters, mapper variants) rendered as plain rows.
    /// Key tables live on the Controllers pages, never here.
    #[test]
    fn systems_pages_carry_machine_fields() {
        let (editor, _adapter, _dir) = headless_editor();
        let pages = systems_pages(&editor);
        assert_eq!(
            pages.len(),
            editor.vm.systems().len(),
            "one system page per machine"
        );
        let mut field_total = 0;
        for page in &pages {
            let snapshot = page.model.snapshot();
            assert!(!snapshot.label.is_empty());
            assert!(
                !snapshot.fields.is_empty(),
                "system pages carry machine fields"
            );
            for field in &snapshot.fields {
                let row = field.model.snapshot();
                assert!(!row.label.get().is_empty());
                assert!(!row.choices.get().is_empty());
                assert!(!row.selected.get().is_empty());
                assert!(row.enabled.get());
                field_total += 1;
            }
        }
        let expected_fields: usize = editor
            .vm
            .systems()
            .iter()
            .map(|system| system.view.get().fields.len())
            .sum();
        assert_eq!(field_total, expected_fields, "fields land without loss");
        // Flipping a system field on the view model moves the built selection.
        let (field_label, position) = {
            let registry = editor.vm.systems();
            let (system, field, other) = registry
                .iter()
                .flat_map(|system| {
                    let view = system.view.get();
                    view.fields
                        .into_iter()
                        .filter_map(|field| {
                            let id = field.id.clone();
                            field
                                .choices
                                .iter()
                                .find(|choice| choice.value != field.selected)
                                .map(|choice| (system, id, choice.value.clone()))
                        })
                        .collect::<Vec<_>>()
                })
                .next()
                .expect("a system choice has an alternative");
            system.set_choice(&field, &other).expect("choice applies");
            let expected = system
                .view
                .get()
                .fields
                .into_iter()
                .find(|candidate| candidate.id == field)
                .expect("field projects");
            (
                expected.label.clone(),
                choice_position(&expected.choices, &other)
                    .map(|index| index.to_string())
                    .unwrap_or_default(),
            )
        };
        let selected = systems_pages(&editor)
            .iter()
            .flat_map(|page| page.model.snapshot().fields)
            .map(|row| row.model.snapshot())
            .find(|row| row.label.get() == field_label)
            .expect("flipped field builds a row")
            .selected
            .get();
        assert_eq!(selected, position);
    }

    /// Controllers pages carry slots and keyboard-only key tables;
    /// machine settings fields live on the Advanced tab's system
    /// pages. The shortcuts page is one global section. Key tables
    /// never carry the per-pad appendages (those live on the Gamepads
    /// page).
    #[test]
    fn controllers_pages_carry_slots_and_key_tables() {
        let (editor, _adapter, _dir) = headless_editor();
        let executor: Rc<dyn panechord::Executor> = Rc::new(TestExecutor);
        let capture = noop_capture(&executor);
        let clear = noop_capture(&executor);
        let controllers = controllers_pages(&editor, &capture, &clear, &noop_reset(&executor));
        assert_eq!(
            controllers.len(),
            editor.vm.inputs().len() + 1,
            "machine pages plus trailing shortcuts"
        );
        // Every machine slot lands on its own controllers page.
        let mut slot_total = 0;
        for page in &controllers {
            let snapshot = page.model.snapshot();
            assert!(!snapshot.label.is_empty());
            for slot in &snapshot.slots {
                let row = slot.model.snapshot();
                assert!(!row.label.get().is_empty());
                assert!(!row.choices.get().is_empty());
                assert!(!row.selected.get().is_empty());
                slot_total += 1;
            }
        }
        let expected_slots: usize = editor
            .vm
            .inputs()
            .iter()
            .map(|input| input.view.get().slots.len())
            .sum();
        assert_eq!(slot_total, expected_slots, "slots land without loss");
        // Controllers pages keep keyboard-only sections (no pad appendages).
        for page in &controllers {
            let snapshot = page.model.snapshot();
            assert!(!snapshot.key_sections.get().is_empty());
            for section in snapshot.key_sections.get().iter() {
                assert!(
                    !section.key.starts_with("padbindings_"),
                    "controllers pages never carry pad appendages: {}",
                    section.key
                );
            }
        }
        // Shortcuts stay a single global section with rows.
        let section = shortcuts_page(&editor, &capture, &clear);
        assert!(
            !section
                .get()
                .into_iter()
                .next()
                .expect("shortcuts section builds")
                .model
                .snapshot()
                .rows
                .get()
                .is_empty()
        );
        // Slot writes route through the input view model.
        let slot = controllers
            .iter()
            .flat_map(|page| page.model.snapshot().slots)
            .map(|slot| slot.model.snapshot())
            .find(|row| row.choices.get().len() > 1)
            .expect("a player slot has an alternative");
        let ids: Vec<String> = slot
            .choices
            .get()
            .into_iter()
            .map(|choice| choice.id)
            .collect();
        let original = slot.selected.get();
        let other = ids
            .iter()
            .find(|id| **id != original)
            .expect("slot has an alternative")
            .clone();
        assert!(slot.selected.set(other.clone()));
        assert_eq!(slot.selected.get(), other);
        assert!(slot.selected.set(original.clone()));
        assert_eq!(slot.selected.get(), original);
    }

    /// Binding rows localize their chrome live: switching the draft
    /// language re-renders Change/Clear without rebuilding the page.
    #[test]
    fn binding_rows_localize_chrome_with_draft_language() {
        use nerust_settings_core::i18n::I18n;
        use nerust_settings_core::model::language::AppLanguage;
        let (editor, _adapter, _dir) = headless_editor();
        let executor: Rc<dyn panechord::Executor> = Rc::new(TestExecutor);
        let capture = noop_capture(&executor);
        let clear = noop_capture(&executor);
        let page = shortcuts_page(&editor, &capture, &clear);
        let rows = page
            .get()
            .into_iter()
            .next()
            .expect("shortcuts section builds")
            .model
            .snapshot()
            .rows
            .get();
        let row = rows
            .first()
            .expect("shortcuts expose rows")
            .model
            .snapshot();
        assert_eq!(row.change_label.get(), "Change");
        assert_eq!(row.clear_label.get(), "Clear");
        assert!(!row.label.get().is_empty());
        assert!(!row.value.get().is_empty());
        editor
            .vm
            .general
            .set_language(AppLanguage::Japanese)
            .expect("language applies");
        let ja = I18n::new(AppLanguage::Japanese);
        assert_eq!(row.change_label.get(), ja.text(UiText::Change));
        assert_eq!(row.clear_label.get(), ja.text(UiText::Clear));
        // Row chrome delegates to the built capture/clear commands.
        let _ = row.capture.invoke();
        let _ = row.clear.invoke();
    }

    /// Binding row values re-project live: cleared shortcuts read back
    /// the unbound label and the capturing row reads back the prompt.
    #[test]
    fn binding_row_values_cover_unbound_and_capturing() {
        use nerust_settings_core::i18n::{I18n, UiText};
        use nerust_settings_core::model::input::ShortcutAction;
        let (editor, _adapter, _dir) = headless_editor();
        let executor: Rc<dyn panechord::Executor> = Rc::new(TestExecutor);
        let capture = noop_capture(&executor);
        let clear = noop_capture(&executor);
        let page = shortcuts_page(&editor, &capture, &clear);
        let rows = page
            .get()
            .into_iter()
            .next()
            .expect("shortcuts section builds")
            .model
            .snapshot()
            .rows
            .get();
        assert!(!rows.is_empty());
        for action in [
            ShortcutAction::TogglePause,
            ShortcutAction::SaveActiveSlot,
            ShortcutAction::SelectNextSlot,
            ShortcutAction::SelectPreviousSlot,
            ShortcutAction::LoadActiveSlot,
            ShortcutAction::ToggleFullscreen,
            ShortcutAction::Reset,
            ShortcutAction::OpenDebugger,
        ] {
            editor
                .vm
                .capture
                .clear_binding(&CaptureTarget::Shortcut(action))
                .expect("clear applies");
        }
        let unbound = I18n::new(crate::display_language(
            editor.vm.general.view.get().language,
        ))
        .text(UiText::Unbound);
        let values: Vec<String> = rows
            .iter()
            .map(|row| row.model.snapshot().value.get())
            .collect();
        assert!(values.iter().all(|value| *value == unbound));
        let target = CaptureTarget::Shortcut(ShortcutAction::TogglePause);
        editor
            .vm
            .capture
            .start_capture(target)
            .expect("capture starts");
        let values: Vec<String> = rows
            .iter()
            .map(|row| row.model.snapshot().value.get())
            .collect();
        assert!(values.contains(&editor.vm.capture.view.get().prompt));
        editor.vm.capture.cancel_capture();
    }

    /// Section builders key stably, tolerate missing sections, and prune
    /// pages the source drops — all without touching backend views.
    #[test]
    fn section_builders_key_stably_and_prune_removed_sections() {
        use nerust_gui_viewmodel::settings::dto::BindingRowView;
        use nerust_settings_core::model::input::ShortcutAction;
        let (editor, _adapter, _dir) = headless_editor();
        let executor: Rc<dyn panechord::Executor> = Rc::new(TestExecutor);
        let capture = noop_capture(&executor);
        let clear = noop_capture(&executor);
        let section = editor.vm.shortcuts.view.get();
        assert_eq!(section_key(&section, 0), "shortcuts");
        assert_eq!(
            section_key(
                &BindingSectionView {
                    label: String::new(),
                    rows: Vec::new(),
                },
                3
            ),
            "empty_3"
        );
        let toggles = target_key(&CaptureTarget::Shortcut(ShortcutAction::TogglePause));
        let reset = target_key(&CaptureTarget::Shortcut(ShortcutAction::Reset));
        assert!(!toggles.is_empty());
        assert_ne!(toggles, reset);
        // Binding targets fold system, attachment, and control into the key.
        if let Some(target) = editor
            .vm
            .inputs()
            .iter()
            .flat_map(|input| input.view.get().sections)
            .flat_map(|section| section.rows)
            .map(|row| row.target)
            .find(|target| matches!(target, CaptureTarget::Binding { .. }))
        {
            let key = target_key(&target);
            assert!(!key.is_empty());
            assert_ne!(key, toggles);
            let section = BindingSectionView {
                label: "Pads".into(),
                rows: vec![BindingRowView {
                    target,
                    label: "Button".into(),
                    port: None,
                    value: BindingValueView::Bound("Space".into()),
                    pad_default: None,
                }],
            };
            assert!(!section_key(&section, 0).is_empty());
            assert_ne!(section_key(&section, 0), "shortcuts");
        }
        let page = binding_page(
            Binding::constant(Some(section.clone())),
            &editor,
            &capture,
            &clear,
        );
        assert_eq!(page.label.get(), section.label);
        assert_eq!(page.rows.get().len(), section.rows.len());
        let missing = binding_page(Binding::constant(None), &editor, &capture, &clear);
        assert!(missing.label.get().is_empty());
        assert!(missing.rows.get().is_empty());
        // Cached pages survive re-reads and drop sections the source removes.
        let source = Store::new(vec![section.clone()], executor.clone());
        let pages = binding_sections(
            source.bind(|sections| sections.clone(), None),
            &editor,
            &capture,
            &clear,
        );
        assert_eq!(pages.get().len(), 1);
        assert_eq!(pages.get().len(), 1);
        // Reading the cached page replays the section lookup by key.
        let inner = pages
            .get()
            .into_iter()
            .next()
            .expect("section page builds")
            .model
            .snapshot();
        assert_eq!(inner.label.get(), section.label);
        assert_eq!(inner.rows.get().len(), section.rows.len());
        let _ = source.update(|sections| sections.clear());
        assert!(pages.get().is_empty());
    }

    /// Section keys must distinguish same-length attachments: the key used
    /// to fold attachment length only, so player1/player2 (both 22 chars
    /// on NES) collided and the backend rejected the whole TabItems update
    /// ("duplicate Tab page key"), blanking the tab.
    #[test]
    fn section_keys_distinguish_same_length_attachments() {
        use nerust_gui_viewmodel::settings::dto::BindingRowView;
        use nerust_settings_core::editor::CaptureTarget;
        let (editor, _adapter, _dir) = headless_editor();
        let executor: Rc<dyn panechord::Executor> = Rc::new(TestExecutor);
        let section = editor
            .vm
            .inputs()
            .iter()
            .flat_map(|input| input.view.get().sections)
            .find(|section| !section.rows.is_empty())
            .expect("a keyboard section exists");
        let variant = |attachment: &str| {
            let mut section = section.clone();
            for row in &mut section.rows {
                let BindingRowView { target, .. } = row;
                let (system, control) = match target {
                    CaptureTarget::Binding {
                        system, control, ..
                    } => ((*system).clone(), (*control).clone()),
                    other => panic!("keyboard row has unexpected target: {other:?}"),
                };
                *target = CaptureTarget::Binding {
                    system,
                    attachment: attachment.into(),
                    control,
                };
            }
            section.label = attachment.to_string();
            section
        };
        // Same length, different values: keys must differ.
        let first = variant("aa");
        let second = variant("bb");
        assert_ne!(section_key(&first, 0), section_key(&second, 1));
        let source = Store::new(vec![first, second], executor.clone());
        let pages = binding_sections(
            source.bind(|sections| sections.clone(), None),
            &editor,
            &noop_capture(&executor),
            &noop_capture(&executor),
        );
        let keys: Vec<String> = pages.get().into_iter().map(|page| page.key).collect();
        assert_eq!(keys.len(), 2);
        assert_ne!(keys[0], keys[1]);
    }

    /// Page and section keys across every dynamic TabItems stay unique
    /// under the default fixture: a single duplicate blanks the whole
    /// tab with "duplicate Tab page key".
    #[test]
    fn tab_item_keys_are_unique_across_pages_and_sections() {
        let (editor, _adapter, _dir) = headless_editor();
        let executor: Rc<dyn panechord::Executor> = Rc::new(TestExecutor);
        let capture = noop_capture(&executor);
        let clear = noop_capture(&executor);
        let mut seen_pages = std::collections::BTreeSet::new();
        for page in &controllers_pages(&editor, &capture, &clear, &noop_reset(&executor)) {
            assert!(
                seen_pages.insert(page.key.clone()),
                "duplicate controllers page key {}",
                page.key
            );
            let sections = page.model.snapshot().key_sections.get();
            let mut seen_sections = std::collections::BTreeSet::new();
            for section in &sections {
                assert!(
                    seen_sections.insert(section.key.clone()),
                    "duplicate section key {} in page {}",
                    section.key,
                    page.key
                );
            }
        }
        for block in &test_blocks(&editor, &capture, &clear) {
            assert!(
                seen_pages.insert(block.key.clone()),
                "duplicate gamepad block key {}",
                block.key
            );
            let mut seen_system_pages = std::collections::BTreeSet::new();
            for system_page in block.model.snapshot().system_pages.get() {
                assert!(
                    seen_system_pages.insert(system_page.key.clone()),
                    "duplicate system page key {} in block {}",
                    system_page.key,
                    block.key
                );
                let mut seen_sections = std::collections::BTreeSet::new();
                for section in system_page.model.snapshot().sections.get() {
                    assert!(
                        seen_sections.insert(section.key.clone()),
                        "duplicate section key {} in page {} of block {}",
                        section.key,
                        system_page.key,
                        block.key
                    );
                }
            }
        }
    }

    /// Row chrome delegates to the dialog commands: capture starts a
    /// session and surfaces its prompt; clear ends it and clears status.
    #[test]
    fn binding_row_commands_drive_capture_and_clear() {
        use super::super::Apply;
        use nerust_gui_runtime::settings::SettingsSnapshot;
        use nerust_settings_core::model::input::ShortcutAction;
        let (editor, _adapter, _dir) = headless_editor();
        let executor: Rc<dyn panechord::Executor> = Rc::new(TestExecutor);
        let apply: Apply = Rc::new(|_: SettingsSnapshot| Ok(()));
        let quit: Rc<dyn Fn()> = Rc::new(|| {});
        let slot = Rc::new(RefCell::new(None));
        let commands = editor.commands(&apply, quit, &slot);
        let target = CaptureTarget::Shortcut(ShortcutAction::TogglePause);
        let row = BindingRow {
            label: Binding::constant("Toggle pause".into()),
            value: Binding::constant("Space".into()),
            change_label: Binding::constant("Change".into()),
            clear_label: Binding::constant("Clear".into()),
            capture: (commands.capture)(target.clone()),
            clear: (commands.clear)(target.clone()),
        };
        let store = Store::new(row, executor);
        let argument = Binding::constant("row".into());
        let _ = store.command_capture(argument.clone()).invoke();
        assert!(editor.vm.capture.view.get().target.is_some());
        assert!(!editor.status.with(|status| status.clone()).is_empty());
        let _ = store.command_clear(argument).invoke();
        assert!(editor.vm.capture.view.get().target.is_none());
        assert!(editor.status.with(|status| status.clone()).is_empty());
    }
}
