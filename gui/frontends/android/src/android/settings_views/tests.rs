//! Settings wire tests: payload shape, capture round-trips, review allowlists.
use super::{
    capture::*, commands::*, keycode::BUTTON_TABLE, open_payload, projection::*, vm::*, wire::*,
};
use crate::bridge_events::CONTROLLER_KEY_TABLE;
use std::sync::Arc;

use crate::bridge_contract::SETTINGS_SCHEMA_VERSION;
use nerust_gui_runtime::settings::SettingsSnapshot;
use nerust_settings_core::{
    i18n::{I18n, language_from_locale_tag},
    model::language::AppLanguage,
};
use nerust_system_traits::factory::CoreFactory;
use std::collections::BTreeMap;

use nerust_gba_factory::GbaFactory;
use nerust_gba_settings::GbaSettings;
use nerust_gbc_factory::GbcFactory;
use nerust_gbc_settings::GbcSettings;
use nerust_gui_shell::registry::SystemRegistry;
use nerust_nes_factory::NesFactory;
use nerust_nes_settings::{NesSettings, NesVideoFilter};
use nerust_settings_core::model::{
    app_state::DesktopAppState, local::HostBackendLocalSettings, shared::DesktopSharedSettings,
};
use nerust_settings_traits::SystemSettings;

/// Display language with no vault-pushed system locale: the host
/// fallback. Most tests only vary the saved choice.
fn sys_display(choice: AppLanguage) -> I18n {
    resolve_display(choice, None)
}

fn default_snapshot() -> SettingsSnapshot {
    let mut shared = DesktopSharedSettings::default();
    shared.systems.insert(
        NesFactory.system_id(),
        Box::new(NesSettings::default()) as Box<dyn SystemSettings>,
    );
    shared.systems.insert(
        GbcFactory.system_id(),
        Box::new(GbcSettings::default()) as Box<dyn SystemSettings>,
    );
    shared.systems.insert(
        GbaFactory.system_id(),
        Box::new(GbaSettings::default()) as Box<dyn SystemSettings>,
    );
    SettingsSnapshot {
        shared,
        local: HostBackendLocalSettings::default(),
        app_state: DesktopAppState::default(),
    }
}

fn registry() -> SystemRegistry {
    SystemRegistry::new(vec![
        Arc::new(NesFactory),
        Arc::new(GbcFactory),
        Arc::new(GbaFactory),
    ])
}

fn test_deps() -> VmDeps {
    let registry = registry();
    VmDeps {
        factories: registry.all().to_vec(),
        rates: Arc::from([44_100u32, 48_000].as_slice()),
    }
}

fn with_test_deps<T>(operation: impl FnOnce() -> T) -> T {
    // Never reset: tests share the process-wide slot and run in parallel.
    // Installs are equivalent, so first-wins is benign.
    install_vm_deps(test_deps().factories, test_deps().rates);
    operation()
}

fn test_keyboards() -> Vec<KeyboardInfo> {
    vec![
        KeyboardInfo {
            member: "kbd:builtin".to_string(),
            name: "Built-in Keyboard".to_string(),
            builtin: true,
        },
        KeyboardInfo {
            member: "kbd:usb-1".to_string(),
            name: "USB Keyboard".to_string(),
            builtin: false,
        },
    ]
}

fn test_payload() -> (SettingsSnapshot, ViewPayload) {
    test_payload_with_keyboards(&test_keyboards())
}

fn test_payload_with_keyboards(keyboards: &[KeyboardInfo]) -> (SettingsSnapshot, ViewPayload) {
    with_test_deps(|| {
        let snapshot = default_snapshot();
        let payload: ViewPayload =
            open_payload(&snapshot, keyboards, true, &[], &[], None).expect("open payload builds");
        assert_eq!(payload.schema_version, SETTINGS_SCHEMA_VERSION);
        (snapshot, payload)
    })
}

fn row<'a>(payload: &'a ViewPayload, key: &str) -> &'a RowWire {
    payload
        .sections
        .iter()
        .flat_map(|section| &section.rows)
        .find(|row| row.key == key)
        .unwrap_or_else(|| panic!("row {key} exists"))
}

/// Keys of interactive rows without supporting text, for the policy test.
fn payload_bare_keys(payload: &ViewPayload) -> Vec<String> {
    payload
        .sections
        .iter()
        .flat_map(|section| &section.rows)
        .filter(|row| {
            matches!(
                row.kind,
                RowKind::Choice
                    | RowKind::Toggle
                    | RowKind::Number
                    | RowKind::Group
                    | RowKind::Button
            ) && row.description.is_empty()
        })
        .map(|row| row.key.clone())
        .collect()
}

fn apply(
    snapshot: &mut SettingsSnapshot,
    capture: &mut CaptureSlot,
    keyboards: &mut Vec<KeyboardInfo>,
    key: &str,
    op: WireOp,
    index: usize,
    number: i64,
) -> ViewPayload {
    with_test_deps(|| {
        let mut touch_capable = true;

        let command_json = serde_json::to_string(&WireCommand {
            key: key.to_string(),
            index,
            number,
            op,
            payload: serde_json::Value::Null,
        })
        .unwrap();
        apply_command_to(
            snapshot,
            &command_json,
            CommandVault {
                capture,
                keyboards,
                touch_capable: &mut touch_capable,
                gamepads: &mut Vec::new(),
                system_locale: &mut None,
                pad_order: &mut Vec::new(),
            },
        )
        .unwrap_or_else(|error| panic!("command failed: {error}"))
    })
}

fn set(snapshot: &mut SettingsSnapshot, key: &str, index: usize, number: i64) -> ViewPayload {
    // Keyboard-only shorthand: no pads connected.
    set_with_pads(snapshot, &[], key, index, number)
}

/// `set` threading connected pads through: radio and per-device rows only
/// exist while their pad stays connected.
fn set_with_pads(
    snapshot: &mut SettingsSnapshot,
    pads: &[GamepadInfo],
    key: &str,
    index: usize,
    number: i64,
) -> ViewPayload {
    run_with_pads(snapshot, pads, &mut None, key, WireOp::Set, index, number)
}

#[test]
fn overlay_always_roundtrip_through_finish() {
    use nerust_settings_core::model::local::TouchOverlayVisibility;
    // Auto -> Always must survive the validation gate: the choice write,
    // the save, and the runtime push all read the same snapshot field.
    let (mut snapshot, _) = test_payload();
    let next = set(&mut snapshot, "controls.overlay_visibility", 0, 0);
    assert_eq!(row(&next, "controls.overlay_visibility").selected, 0);
    match finish_snapshot(&snapshot, None) {
        Ok(done) => assert_eq!(
            done.local.touch_overlay.visibility,
            TouchOverlayVisibility::Always
        ),
        Err(issues) => panic!("finish failed: {issues:?}"),
    }
}

#[test]
fn open_payload_covers_core_items() {
    let (_snapshot, payload) = test_payload();
    // Every core row the screen exposes must exist.
    for key in [
        "audio.muted",
        "audio.volume",
        "audio.latency",
        "audio.sample_rate",
        "video.vsync",
        "video.orientation",
        "general.storage_policy",
        "controls.overlay_visibility",
        "controls.overlay_opacity",
        "controls.overlay_scale",
        "controls.overlay_vertical_offset",
        "controls.overlay_haptics",
        "controls.rumble_motion",
        "controls.rumble",
        "controls.rumble_strength",
        "controls.rumble_target",
        "notifications.info_enabled",
        "notifications.warning_enabled",
        "notifications.error_enabled",
        "notifications.position",
        "notifications.area_mode",
        "status.enabled",
        "status.position",
        "status.area_mode",
    ] {
        row(&payload, key);
    }
    assert!(
        payload
            .sections
            .iter()
            .flat_map(|section| &section.rows)
            .any(|row| row.key.starts_with("system.") && row.key.ends_with("video.filter")),
        "system filter rows exist"
    );
}

#[test]
fn system_locale_resolves_system_default_for_display() {
    // Android never sets LANG, so the vault-pushed tag decides: the
    // same SystemDefault draft projects Japanese with `ja`, English
    // otherwise, and English before the first push.
    for system in [
        Some(AppLanguage::Japanese),
        Some(AppLanguage::English),
        None,
    ] {
        let snapshot = default_snapshot();
        let label = with_test_deps(|| {
            let json = open_payload(&snapshot, &test_keyboards(), true, &[], &[], system)
                .expect("open payload builds");
            let payload: ViewPayload = json;
            payload
                .sections
                .iter()
                .find(|section| section.id == "play")
                .expect("play section exists")
                .label
                .clone()
        });
        let want = if system == Some(AppLanguage::Japanese) {
            "プレイ"
        } else {
            "Play"
        };
        assert_eq!(label, want, "locale {system:?} resolves the display");
    }
    assert_eq!(
        resolve_display(AppLanguage::SystemDefault, Some(AppLanguage::Japanese)).language(),
        AppLanguage::Japanese
    );
    assert_eq!(
        resolve_display(AppLanguage::SystemDefault, Some(AppLanguage::English)).language(),
        AppLanguage::English
    );
    assert_eq!(
        resolve_display(AppLanguage::English, Some(AppLanguage::Japanese)).language(),
        AppLanguage::English
    );
    assert_eq!(
        sys_display(AppLanguage::English).language(),
        AppLanguage::English
    );
}

#[test]
fn language_row_selects_the_draft_choice_not_the_display_copy() {
    // SystemDefault under a `ja` system projects Japanese labels, but
    // the language row must highlight SystemDefault: the VM works on
    // the concretized copy, which would otherwise pin Japanese.
    let snapshot = default_snapshot();
    assert_eq!(
        snapshot.shared.general.language,
        AppLanguage::SystemDefault,
        "default draft leaves the choice to the system"
    );
    let payload: ViewPayload = with_test_deps(|| {
        open_payload(
            &snapshot,
            &test_keyboards(),
            true,
            &[],
            &[],
            Some(AppLanguage::Japanese),
        )
        .expect("open payload builds")
    });
    let row = row(&payload, "general.language");
    let selected = row.choices[row.selected].value.clone();
    assert_eq!(
        selected,
        serde_json::json!("system_default"),
        "row highlights the draft choice, labels stay resolved: {selected}"
    );
    assert_eq!(row.label, "UI 言語", "labels still resolve to Japanese");
}

#[test]
fn explicit_japanese_under_ja_system_persists_as_japanese() {
    // SystemDefault under a `ja` system resolves to Japanese, so an
    // explicit Japanese choice reads back identical to "untouched".
    // The old pin-back compared values and discarded it as no-change.
    let mut snapshot = default_snapshot();
    let mut keyboards = test_keyboards();
    let mut locale = Some(AppLanguage::Japanese);
    let payload: ViewPayload = with_test_deps(|| {
        open_payload(&snapshot, &keyboards, true, &[], &[], locale).expect("open payload builds")
    });
    let language = row(&payload, "general.language");
    let japanese = language
        .choices
        .iter()
        .position(|choice| choice.value == serde_json::json!("japanese"))
        .expect("japanese choice exists");
    let next: ViewPayload = with_test_deps(|| {
        let mut touch_capable = true;

        apply_command_to(
            &mut snapshot,
            &serde_json::to_string(&WireCommand {
                key: "general.language".to_string(),
                index: japanese,
                number: 0,
                op: WireOp::Set,
                payload: serde_json::Value::Null,
            })
            .unwrap(),
            CommandVault {
                capture: &mut None,
                keyboards: &mut keyboards,
                touch_capable: &mut touch_capable,
                gamepads: &mut Vec::new(),
                system_locale: &mut locale,
                pad_order: &mut Vec::new(),
            },
        )
        .expect("language set applies")
    });
    assert_eq!(
        snapshot.shared.general.language,
        AppLanguage::Japanese,
        "explicit choice survives even when it equals the resolved locale"
    );
    let selected_row = row(&next, "general.language");
    let selected = selected_row.choices[selected_row.selected].value.clone();
    assert_eq!(
        selected,
        serde_json::json!("japanese"),
        "row highlights the explicit choice: {selected}"
    );
}

#[test]
fn display_resolution_never_concretes_the_draft() {
    // Projecting and editing under a `ja` system keeps SystemDefault in
    // the draft (saving must not rewrite the user's choice); an
    // explicit change still persists as-is.
    let (mut snapshot, _) = test_payload();
    let mut keyboards = test_keyboards();
    let mut locale = Some(AppLanguage::Japanese);
    let out = with_test_deps(|| {
        let mut touch_capable = true;

        apply_command_to(
            &mut snapshot,
            &serde_json::to_string(&WireCommand {
                key: "audio.volume".to_string(),
                index: 0,
                number: 42,
                op: WireOp::Set,
                payload: serde_json::Value::Null,
            })
            .unwrap(),
            CommandVault {
                capture: &mut None,
                keyboards: &mut keyboards,
                touch_capable: &mut touch_capable,
                gamepads: &mut Vec::new(),
                system_locale: &mut locale,
                pad_order: &mut Vec::new(),
            },
        )
        .expect("volume set applies")
    });
    let payload: ViewPayload = out;
    assert_eq!(
        payload
            .sections
            .iter()
            .find(|section| section.id == "play")
            .expect("play exists")
            .label,
        "プレイ",
        "projection speaks Japanese"
    );
    assert_eq!(
        snapshot.shared.general.language,
        AppLanguage::SystemDefault,
        "draft keeps the choice"
    );
    // Explicit English under a `ja` system persists as English.
    let english = with_test_deps(|| {
        let json = open_payload(
            &snapshot,
            &test_keyboards(),
            true,
            &[],
            &[],
            Some(AppLanguage::Japanese),
        )
        .expect("open payload builds");
        let probe: ViewPayload = json;
        probe
            .sections
            .iter()
            .flat_map(|section| &section.rows)
            .find(|row| row.key == "general.language")
            .expect("language row exists")
            .choices
            .iter()
            .position(|choice| choice.value == serde_json::json!("english"))
            .expect("english choice exists")
    });
    let out = with_test_deps(|| {
        let mut touch_capable = true;

        apply_command_to(
            &mut snapshot,
            &serde_json::to_string(&WireCommand {
                key: "general.language".to_string(),
                index: english,
                number: 0,
                op: WireOp::Set,
                payload: serde_json::Value::Null,
            })
            .unwrap(),
            CommandVault {
                capture: &mut None,
                keyboards: &mut keyboards,
                touch_capable: &mut touch_capable,
                gamepads: &mut Vec::new(),
                system_locale: &mut locale,
                pad_order: &mut Vec::new(),
            },
        )
        .expect("language set applies")
    });
    let _payload: ViewPayload = out;
    assert_eq!(snapshot.shared.general.language, AppLanguage::English);
}

#[test]
fn locale_op_upserts_without_mutating_draft() {
    let (mut snapshot, _) = test_payload();
    let before = snapshot.clone();
    let mut locale: Option<AppLanguage> = None;
    let command_json = serde_json::to_string(&WireCommand {
        key: "device_truth".to_string(),
        index: 0,
        number: 0,
        op: WireOp::DeviceTruth,
        payload: serde_json::json!({
            "keyboards": serde_json::to_value(test_keyboards()).unwrap(),
            "capable": true,
            "gamepads": [],
            "lang": "ja",
        }),
    })
    .unwrap();
    let out = with_test_deps(|| {
        let mut touch_capable = true;

        let mut keyboards = test_keyboards();
        apply_command_to(
            &mut snapshot,
            &command_json,
            CommandVault {
                capture: &mut None,
                keyboards: &mut keyboards,
                touch_capable: &mut touch_capable,
                gamepads: &mut Vec::new(),
                system_locale: &mut locale,
                pad_order: &mut Vec::new(),
            },
        )
        .expect("locale op applies")
    });
    assert_eq!(snapshot, before, "enumeration never touches the draft");
    assert_eq!(locale, Some(AppLanguage::Japanese));
    let payload: ViewPayload = out;
    assert_eq!(
        payload
            .sections
            .iter()
            .find(|section| section.id == "play")
            .expect("play exists")
            .label,
        "プレイ",
        "fresh locale re-projects immediately"
    );
    // Empty and missing tags fail loud instead of clearing silently.
    for bad in [
        serde_json::json!({
            "keyboards": [],
            "capable": true,
            "gamepads": [],
            "lang": "",
        }),
        serde_json::json!({ "keyboards": [], "capable": true }),
    ] {
        let bad_json = serde_json::to_string(&WireCommand {
            key: "device_truth".to_string(),
            index: 0,
            number: 0,
            op: WireOp::DeviceTruth,
            payload: bad,
        })
        .unwrap();
        with_test_deps(|| {
            let mut touch_capable = true;

            let mut keyboards = test_keyboards();
            assert!(
                apply_command_to(
                    &mut snapshot,
                    &bad_json,
                    CommandVault {
                        capture: &mut None,
                        keyboards: &mut keyboards,
                        touch_capable: &mut touch_capable,
                        gamepads: &mut Vec::new(),
                        system_locale: &mut locale,
                        pad_order: &mut Vec::new()
                    },
                )
                .is_err(),
                "bad locale never persists"
            );
        });
    }
}

#[test]
fn locale_tag_mapping_round_trips() {
    // Ingestion and the save push share one mapping: `ja*` selects
    // Japanese, everything else falls back to English (the app only
    // ships the two).
    for (tag, want) in [
        ("ja", AppLanguage::Japanese),
        ("ja-JP", AppLanguage::Japanese),
        ("en", AppLanguage::English),
        ("en-US", AppLanguage::English),
        ("fr", AppLanguage::English),
    ] {
        let mapped = language_from_locale_tag(tag);
        assert_eq!(mapped, want, "tag {tag} maps");
        assert_eq!(
            resolve_display(AppLanguage::SystemDefault, Some(mapped)).language(),
            want,
            "tag {tag} resolves for display"
        );
    }
    assert_eq!(app_language_tag(AppLanguage::Japanese), "ja");
    assert_eq!(app_language_tag(AppLanguage::English), "en");
    assert_eq!(app_language_tag(AppLanguage::SystemDefault), "");
}

#[test]
fn zero_based_top_level_hides_machine_names() {
    let (_snapshot, payload) = test_payload();
    // Top-level taxonomy is purpose-based: no machine names on top.
    let visible: Vec<&str> = payload
        .sections
        .iter()
        .filter(|section| section.visible)
        .map(|section| section.id.as_str())
        .collect();
    assert_eq!(
        visible,
        vec![
            "play",
            "controllers",
            "saves",
            "notifications",
            "app",
            "advanced"
        ],
        "visible categories are purpose-based"
    );
    for id in ["system.nes", "system.gbc", "system.gba"] {
        let machine = payload
            .sections
            .iter()
            .find(|section| section.id == id)
            .unwrap_or_else(|| panic!("{id} exists"));
        assert!(!machine.visible, "{id} hides under Advanced");
        assert!(
            machine.rows.iter().any(|row| row.kind == RowKind::Choice),
            "{id} keeps its fields"
        );
        assert!(
            machine.rows.iter().any(|row| row.kind == RowKind::Group
                && row.target == format!("input.{}", id.trim_start_matches("system."))),
            "{id} links to its controller screen"
        );
    }
}

#[test]
fn machine_sections_link_to_hidden_controller_screens() {
    let (_snapshot, payload) = test_payload();
    // Controller screens hold slots only; bindings moved to keys.*.
    let input = payload
        .sections
        .iter()
        .find(|section| section.id == "input.nes")
        .expect("controller screen exists");
    assert!(!input.visible, "controller screens hide from categories");
    assert!(
        input
            .rows
            .iter()
            .any(|row| row.key.starts_with("system.nes.slot.")),
        "slots live on the controller screen"
    );
    assert!(
        input.rows.iter().all(|row| row.kind != RowKind::Capture),
        "bindings moved out of the controller screen"
    );
    let keys = payload
        .sections
        .iter()
        .find(|section| section.id == "keys.nes")
        .expect("key mapping screen exists");
    assert!(!keys.visible, "key mapping screens hide from categories");
    assert!(
        keys.rows.iter().any(|row| row.kind == RowKind::Capture),
        "keyboard bindings are capturable rows"
    );
    assert!(
        payload
            .sections
            .iter()
            .all(|section| section.id != "shortcuts"),
        "no top-level shortcuts section on Android"
    );
    // Global shortcuts live one drill-down under Controllers, next to the
    // overlay detail screen: port-independent and always active.
    for (id, probe_key) in [
        ("controls.overlay_detail", "controls.overlay_opacity"),
        ("controls.shortcuts", "controls.shortcut.toggle_pause.kbd"),
    ] {
        let hidden = payload
            .sections
            .iter()
            .find(|section| section.id == id)
            .unwrap_or_else(|| panic!("{id} screen exists"));
        assert!(!hidden.visible, "{id} hides from categories");
        assert!(
            hidden.rows.iter().any(|row| row.key == probe_key),
            "{id} holds its rows"
        );
        assert!(
            payload
                .sections
                .iter()
                .flat_map(|section| &section.rows)
                .any(|row| row.kind == RowKind::Group && row.target == id),
            "controllers links to {id}"
        );
    }
    let shortcuts = payload
        .sections
        .iter()
        .find(|section| section.id == "controls.shortcuts")
        .expect("shortcuts screen exists");
    assert_eq!(
        shortcuts.rows.len(),
        8,
        "keyboard block: header plus six phone shortcuts plus the screen reset"
    );
    assert!(
        shortcuts
            .rows
            .iter()
            .filter(|row| row.kind == RowKind::Capture)
            .count()
            == 6,
        "shortcuts rows are capturable"
    );
}

#[test]
fn desktop_only_shortcuts_stay_out_of_android() {
    let (_snapshot, payload) = test_payload();
    let shortcuts = payload
        .sections
        .iter()
        .find(|section| section.id == "controls.shortcuts")
        .expect("shortcuts screen exists");
    for banned in ["ToggleFullscreen", "OpenDebugger"] {
        assert!(
            !shortcuts.rows.iter().any(|row| row.target.contains(banned)),
            "{banned} is desktop-only"
        );
    }
}

#[test]
fn capture_rows_hide_without_input_device() {
    // Hide-when-closed, one policy everywhere: with no input device no
    // capture row renders at all; the shared empty state names the gap.
    // Keyboard rows reappear with a keyboard present; disconnected pad
    // screens hide their mapping rows (nothing to press) while settings
    // persist for the reconnect.
    let (_snapshot, payload) = test_payload_with_keyboards(&[]);
    assert!(
        payload
            .sections
            .iter()
            .flat_map(|section| &section.rows)
            .all(|row| row.kind != RowKind::Capture),
        "no capture rows without an input device"
    );
    let (_snapshot, payload) = test_payload();
    // Keyboard rows render live with a keyboard present. Assigned-but-
    // disconnected pad screens carry no mapping rows.
    let mut pad_captures = 0;
    for row in payload
        .sections
        .iter()
        .flat_map(|section| &section.rows)
        .filter(|row| row.kind == RowKind::Capture)
    {
        assert!(row.enabled, "{} renders live", row.key);
        assert!(row.reason.is_empty(), "{} carries no reason", row.key);
        if row.key.starts_with("pad.") {
            pad_captures += 1;
        }
    }
    assert_eq!(
        pad_captures, 0,
        "stale pads hide mapping rows instead of disabling them"
    );
}

#[test]
fn gamepad_alone_reopens_capture() {
    // Controller sources route to capture, so a connected pad suffices
    // even with no keyboard: pad buttons fall through when unmapped,
    // mapped keys (dpad) capture into the shared vocabulary.
    let gamepads = vec![GamepadInfo {
        member: "pad:desc-1".to_string(),
        name: "Pad".to_string(),
        vendor_id: None,
    }];
    let (_snapshot, payload) = with_test_deps(|| {
        let snapshot = default_snapshot();
        let order = order_of(&gamepads);
        let json = open_payload(&snapshot, &[], true, &gamepads, &order, None)
            .expect("open payload builds");
        let payload: ViewPayload = json;
        (snapshot, payload)
    });
    let captures: Vec<_> = payload
        .sections
        .iter()
        .flat_map(|section| &section.rows)
        .filter(|row| row.kind == RowKind::Capture)
        .collect();
    assert!(!captures.is_empty(), "capture rows exist to enable");
    // Per-device blocks: the pad block opens; with no keyboard
    // connected there is no keyboard block at all (connected-only).
    let pad_rows: Vec<_> = captures
        .iter()
        .filter(|row| row.key.contains(".pad"))
        .collect();
    assert!(!pad_rows.is_empty(), "pad block lists its rows");
    assert!(
        pad_rows.iter().all(|row| row.enabled),
        "a connected pad re-enables its rows"
    );
    assert!(
        captures.iter().all(|row| !row.key.ends_with(".kbd")),
        "no keyboard rows without a keyboard"
    );
}

#[test]
fn start_capture_rejected_without_input_device() {
    // With no input device no capture row exists to start from: a forged
    // key for a hidden row fails at row lookup, and no prompt strands.
    let (mut snapshot, _) = test_payload_with_keyboards(&[]);
    let mut capture: CaptureSlot = None;
    let command_json = serde_json::to_string(&WireCommand {
        key: "keys.gba.binding.test.att.test.ctrl".to_string(),
        index: 0,
        number: 0,
        op: WireOp::StartCapture,
        payload: serde_json::Value::Null,
    })
    .unwrap();
    let error = with_test_deps(|| {
        let mut touch_capable = true;

        apply_command_to(
            &mut snapshot,
            &command_json,
            CommandVault {
                capture: &mut capture,
                keyboards: &mut Vec::new(),
                touch_capable: &mut touch_capable,
                gamepads: &mut Vec::new(),
                system_locale: &mut None,
                pad_order: &mut Vec::new(),
            },
        )
        .expect_err("start with no input device must fail")
    });
    assert!(!error.is_empty(), "fail loud: {error}");
    assert!(capture.is_none(), "no prompt strands");
}

#[test]
fn player_screens_wire_devices_types_and_summaries() {
    let (_snapshot, payload) = test_payload();
    // Default draft: built-in keyboard drives every player port.
    for (player_id, devices_id, types_id) in [
        ("player.1", "devices.p1", "types.1"),
        ("player.2", "devices.p2", "types.2"),
    ] {
        let player = payload
            .sections
            .iter()
            .find(|section| section.id == *player_id)
            .unwrap_or_else(|| panic!("{player_id} exists"));
        assert!(!player.visible, "{player_id} hides from categories");
        let devices_row = player
            .rows
            .iter()
            .find(|row| row.target == *devices_id)
            .expect("devices row exists");
        // The value line carries the port summary, so no supporting
        // text is needed (bare-row policy: self-evident stays bare).
        assert!(
            !devices_row.text.is_empty(),
            "devices row value carries the port summary"
        );
        let types_row = player
            .rows
            .iter()
            .find(|row| row.target == *types_id)
            .expect("controller type row exists");
        assert_eq!(types_row.text, "", "type row is a bare chevron");
        // Player rows on the controllers screen are bare chevrons:
        // the player screen owns the summary, never the hub.
        let parent_row = payload
            .sections
            .iter()
            .flat_map(|section| &section.rows)
            .find(|row| row.target == *player_id)
            .expect("controllers links to the player screen");
        assert_eq!(parent_row.text, "", "hub row carries no summary");
    }
    // Player rows stay bare regardless of assignment.
    let p1 = row(&payload, "controllers.player.1");
    assert_eq!(p1.text, "", "hub p1 is a bare chevron");
    assert_eq!(
        row(&payload, "controllers.player.2").text,
        "",
        "hub p2 is a bare chevron"
    );
    // Types screens fan out per machine with a player-1 row everywhere
    // and a player-2 row on NES only.
    assert_eq!(
        payload
            .sections
            .iter()
            .find(|section| section.id == "types.1")
            .expect("types.1 exists")
            .rows
            .len(),
        3,
        "every machine has a player-1 slot"
    );
    assert_eq!(
        payload
            .sections
            .iter()
            .find(|section| section.id == "types.2")
            .expect("types.2 exists")
            .rows
            .len(),
        1,
        "only NES has a player-2 slot"
    );
}

#[test]
fn devices_screen_lists_keyboards_with_membership_switches() {
    let (_snapshot, payload) = test_payload_with_keyboards(&[]);
    let devices = payload
        .sections
        .iter()
        .find(|section| section.id == "devices.p1")
        .expect("devices screen exists");
    assert!(
        devices.rows.iter().any(|row| row.key == "devices.p1.none"),
        "empty enumeration explains itself instead of rendering blank"
    );
    let (_snapshot, payload) = test_payload();
    let devices = payload
        .sections
        .iter()
        .find(|section| section.id == "devices.p1")
        .expect("devices screen exists");
    let builtin = devices
        .rows
        .iter()
        .find(|row| row.key == "devices.p1.kbd:builtin")
        .expect("built-in keyboard row exists");
    assert_eq!(builtin.kind, RowKind::Toggle);
    assert_eq!(
        builtin.selected, 1,
        "built-in keyboard drives p1 by default"
    );
    assert_eq!(builtin.detail_target, "device.kbd:builtin");
    let usb = devices
        .rows
        .iter()
        .find(|row| row.key == "devices.p1.kbd:usb-1")
        .expect("external keyboard row exists");
    assert_eq!(usb.selected, 0, "connected keyboards start unassigned");
    // Every enumerated keyboard gets a detail screen with status plus
    // per-system key mapping links.
    for member in ["kbd:builtin", "kbd:usb-1"] {
        let detail = payload
            .sections
            .iter()
            .find(|section| section.id == format!("device.{member}"))
            .unwrap_or_else(|| panic!("device screen for {member} exists"));
        assert!(!detail.visible, "device screens hide from categories");
        for system in ["nes", "gbc", "gba"] {
            assert!(
                detail
                    .rows
                    .iter()
                    .any(|row| row.kind == RowKind::Group
                        && row.target == format!("keys.{system}")),
                "{member} links to the {system} key table"
            );
        }
    }
}

#[test]
fn device_toggle_flips_port_membership() {
    let (mut snapshot, _) = test_payload();
    let mut keyboards = test_keyboards();
    // USB keyboard joins player 2: switch on. The built-in keyboard
    // drives every port by default, so the summary keeps it first and
    // counts the joiner.
    let on = apply(
        &mut snapshot,
        &mut None,
        &mut keyboards,
        "devices.p2.kbd:usb-1",
        WireOp::Set,
        1,
        0,
    );
    assert_eq!(
        row(&on, "devices.p2.kbd:usb-1").selected,
        1,
        "switch reflects membership"
    );
    assert!(
        snapshot
            .app_state
            .port_devices
            .get("p2")
            .is_some_and(|set| set.iter().any(|member| member == "kbd:usb-1")),
        "membership persists in the draft"
    );
    assert_eq!(
        row(&on, "player.2.devices").text,
        "Built-in Keyboard +1",
        "devices summary keeps the default first and counts the joiner"
    );
    // And leaves again: switch off prunes the member id.
    let off = apply(
        &mut snapshot,
        &mut None,
        &mut keyboards,
        "devices.p2.kbd:usb-1",
        WireOp::Set,
        0,
        0,
    );
    assert_eq!(
        row(&off, "controllers.player.2").text,
        "",
        "hub stays bare on an empty port"
    );
}

#[test]
fn phantom_builtin_never_surfaces_without_hardware() {
    // Phones and tablets enumerate no built-in keyboard, yet the
    // shared default drafts p1=[kbd:builtin]. Summaries and counts
    // must read empty, and the first fresh enumeration prunes it.
    let (mut snapshot, _) = test_payload_with_keyboards(&[]);
    assert_eq!(
        row(&test_payload_with_keyboards(&[]).1, "controllers.player.1").text,
        "",
        "hub stays bare with no hardware"
    );
    let mut keyboards = Vec::new();
    let command_json = serde_json::to_string(&WireCommand {
        key: "device_truth".to_string(),
        index: 0,
        number: 0,
        op: WireOp::DeviceTruth,
        payload: serde_json::json!({
            "keyboards": [{ "member": "kbd:usb-1", "name": "USB Keyboard", "builtin": false }],
            "capable": true,
            "gamepads": [],
        }),
    })
    .unwrap();
    with_test_deps(|| {
        let mut touch_capable = true;

        apply_command_to(
            &mut snapshot,
            &command_json,
            CommandVault {
                capture: &mut None,
                keyboards: &mut keyboards,
                touch_capable: &mut touch_capable,
                gamepads: &mut Vec::new(),
                system_locale: &mut None,
                pad_order: &mut Vec::new(),
            },
        )
        .expect("keyboards op applies")
    });
    assert!(
        snapshot
            .app_state
            .port_devices
            .get("p1")
            .is_none_or(|set| !set.iter().any(|member| member == "kbd:builtin")),
        "builtin membership pruned without hardware"
    );
    // …while an unplugged USB descriptor keeps its assignment so a
    // reconnect restores it without re-setup.
    snapshot
        .app_state
        .port_devices
        .entry("p1".to_string())
        .or_default()
        .push("kbd:usb-1".to_string());
    let off = with_test_deps(|| {
        let mut touch_capable = true;

        apply_command_to(
            &mut snapshot,
            &serde_json::to_string(&WireCommand {
                key: "device_truth".to_string(),
                index: 0,
                number: 0,
                op: WireOp::DeviceTruth,
                payload: serde_json::json!({ "keyboards": [], "capable": true, "gamepads": [] }),
            })
            .unwrap(),
            CommandVault {
                capture: &mut None,
                keyboards: &mut Vec::new(),
                touch_capable: &mut touch_capable,
                gamepads: &mut Vec::new(),
                system_locale: &mut None,
                pad_order: &mut Vec::new(),
            },
        )
        .expect("empty enumeration applies")
    });
    let payload: ViewPayload = off;
    assert!(
        snapshot
            .app_state
            .port_devices
            .get("p1")
            .is_some_and(|set| set.iter().any(|member| member == "kbd:usb-1")),
        "USB assignment survives unplug"
    );
    assert_eq!(
        row(&payload, "player.1.devices").text,
        "Not assigned",
        "unplugged USB reads empty like the device list, assignment kept"
    );
}

#[test]
fn keyboards_op_upserts_enumeration_without_mutating_draft() {
    let (mut snapshot, _) = test_payload_with_keyboards(&[]);
    let before = snapshot.clone();
    let mut keyboards = Vec::new();
    let command_json = serde_json::to_string(&WireCommand {
        key: "device_truth".to_string(),
        index: 0,
        number: 0,
        op: WireOp::DeviceTruth,
        payload: serde_json::json!({
            "keyboards": serde_json::to_value(test_keyboards()).unwrap(),
            "capable": true,
            "gamepads": [],
        }),
    })
    .unwrap();
    let out = with_test_deps(|| {
        let mut touch_capable = true;

        apply_command_to(
            &mut snapshot,
            &command_json,
            CommandVault {
                capture: &mut None,
                keyboards: &mut keyboards,
                touch_capable: &mut touch_capable,
                gamepads: &mut Vec::new(),
                system_locale: &mut None,
                pad_order: &mut Vec::new(),
            },
        )
        .expect("keyboards op applies")
    });
    assert_eq!(snapshot, before, "enumeration never touches the draft");
    assert_eq!(keyboards.len(), 2, "vault holds the enumerated keyboards");
    let payload: ViewPayload = out;
    assert!(
        payload
            .sections
            .iter()
            .flat_map(|section| &section.rows)
            .any(|row| row.key == "devices.p1.kbd:usb-1"),
        "refreshed payload lists the enumerated keyboard"
    );
}

fn test_gamepads() -> Vec<GamepadInfo> {
    vec![GamepadInfo {
        member: "pad:wireless-1".to_string(),
        name: "Wireless Controller".to_string(),
        vendor_id: None,
    }]
}

#[test]
fn gamepads_op_upserts_without_mutating_draft() {
    let (mut snapshot, _) = test_payload();
    let before = snapshot.clone();
    let mut gamepads = Vec::new();
    let command_json = serde_json::to_string(&WireCommand {
        key: "device_truth".to_string(),
        index: 0,
        number: 0,
        op: WireOp::DeviceTruth,
        payload: serde_json::json!({
            "keyboards": serde_json::to_value(test_keyboards()).unwrap(),
            "capable": true,
            "gamepads": serde_json::to_value(test_gamepads()).unwrap(),
        }),
    })
    .unwrap();
    let out = with_test_deps(|| {
        let mut touch_capable = true;

        apply_command_to(
            &mut snapshot,
            &command_json,
            CommandVault {
                capture: &mut None,
                keyboards: &mut test_keyboards(),
                touch_capable: &mut touch_capable,
                gamepads: &mut gamepads,
                system_locale: &mut None,
                pad_order: &mut Vec::new(),
            },
        )
        .expect("gamepads op applies")
    });
    assert_eq!(snapshot, before, "enumeration never touches the draft");
    assert_eq!(gamepads.len(), 1, "vault holds the counted gamepads");
    let payload: ViewPayload = out;
    assert!(
        payload
            .sections
            .iter()
            .flat_map(|section| &section.rows)
            .all(|row| row.key != "controls.auto_hide_status"),
        "device truth carries no status readout; screens own the pads"
    );
    for (gamepads_payload, why) in [
        (
            serde_json::json!([{ "member": "pad:x", "name": "" }]),
            "nameless gamepads never persist",
        ),
        (
            serde_json::json!([{ "member": "", "name": "Pad" }]),
            "memberless gamepads never persist",
        ),
    ] {
        let bad = serde_json::to_string(&WireCommand {
            key: "device_truth".to_string(),
            index: 0,
            number: 0,
            op: WireOp::DeviceTruth,
            payload: serde_json::json!({
                "keyboards": [],
                "capable": true,
                "gamepads": gamepads_payload,
            }),
        })
        .unwrap();
        with_test_deps(|| {
            let mut touch_capable = true;

            assert!(
                apply_command_to(
                    &mut snapshot,
                    &bad,
                    CommandVault {
                        capture: &mut None,
                        keyboards: &mut test_keyboards(),
                        touch_capable: &mut touch_capable,
                        gamepads: &mut gamepads,
                        system_locale: &mut None,
                        pad_order: &mut Vec::new()
                    },
                )
                .is_err(),
                "{why}"
            );
        });
    }
}

#[test]
fn overlay_detail_carries_settings_not_status_readouts() {
    // The gamepad status readout lived here as a duplicate of every
    // devices screen: one surfacing (the screens that own the pads),
    // not two. The detail screen keeps settings rows only.
    let (_, payload) = test_payload();
    let section = payload
        .sections
        .iter()
        .find(|section| section.id == "controls.overlay_detail")
        .expect("overlay detail screen exists");
    assert!(
        section
            .rows
            .iter()
            .all(|row| row.key != "controls.auto_hide_status"),
        "no status readout next to the overlay settings"
    );
    assert!(
        !section.rows.is_empty(),
        "settings rows remain after the readout leaves"
    );
}

fn touch_payload(capable: bool) -> ViewPayload {
    let (mut snapshot, _) = test_payload();
    let command_json = serde_json::to_string(&WireCommand {
        key: "device_truth".to_string(),
        index: 0,
        number: 0,
        op: WireOp::DeviceTruth,
        payload: serde_json::json!({
            "keyboards": serde_json::to_value(test_keyboards()).unwrap(),
            "capable": capable,
            "gamepads": [],
        }),
    })
    .unwrap();
    let mut touch = true;
    let out = with_test_deps(|| {
        apply_command_to(
            &mut snapshot,
            &command_json,
            CommandVault {
                capture: &mut None,
                keyboards: &mut test_keyboards(),
                touch_capable: &mut touch,
                gamepads: &mut Vec::new(),
                system_locale: &mut None,
                pad_order: &mut Vec::new(),
            },
        )
        .expect("touch op applies")
    });
    assert_eq!(touch, capable, "vault records touch capability");
    out
}

#[test]
fn touch_vault_defaults_capable_without_push() {
    // No push arrives: the vault default (capable) stands in, so rows
    // behave as before.
    let (snapshot, _) = test_payload();
    with_test_deps(|| {
        open_payload(&snapshot, &test_keyboards(), true, &[], &[], None)
            .expect("open payload builds")
    });
}

#[test]
fn touchless_terminal_disables_overlay_choices() {
    let payload = touch_payload(false);
    let visibility = row(&payload, "controls.overlay_visibility");
    assert_eq!(
        visibility.choices.len(),
        3,
        "Always/Auto/Hidden stay listed"
    );
    for choice in visibility.choices.iter().take(2) {
        assert!(!choice.enabled, "Always/Auto are not enableable");
        assert!(
            !choice.reason.is_empty(),
            "disabled choice explains the missing touch screen"
        );
    }
    assert!(
        visibility.choices[2].enabled,
        "Hidden stays selectable as the only honest value"
    );
}

#[test]
fn touch_capable_terminal_keeps_overlay_choices() {
    {
        let payload = touch_payload(true);
        let visibility = row(&payload, "controls.overlay_visibility");
        assert!(
            visibility.choices.iter().all(|choice| choice.enabled),
            "unknown/touch terminals keep every overlay choice"
        );
    }
}

#[test]
fn reset_section_restores_screen_defaults() {
    let (mut snapshot, _) = test_payload();
    let mut keyboards = test_keyboards();
    // Dirty the volume, then reset the play screen.
    set(&mut snapshot, "audio.volume", 0, 77);
    assert_eq!(snapshot.local.audio.master_volume_percent, 77);
    let reset = serde_json::to_string(&WireCommand {
        key: "reset.play".to_string(),
        index: 0,
        number: 0,
        op: WireOp::ResetSection,
        payload: serde_json::Value::Null,
    })
    .unwrap();
    let out = with_test_deps(|| {
        let mut touch_capable = true;

        apply_command_to(
            &mut snapshot,
            &reset,
            CommandVault {
                capture: &mut None,
                keyboards: &mut keyboards,
                touch_capable: &mut touch_capable,
                gamepads: &mut Vec::new(),
                system_locale: &mut None,
                pad_order: &mut Vec::new(),
            },
        )
        .expect("reset applies")
    });
    let payload: ViewPayload = out;
    assert_eq!(
        row(&payload, "audio.volume").number,
        i64::from(
            HostBackendLocalSettings::default()
                .audio
                .master_volume_percent
        ),
        "volume returns to default"
    );
}
#[test]
fn every_emitted_reset_key_executes() {
    // Device-screen resets used index ids (`reset.devices.1`) while the
    // reset arm matched port ids (`p1`): every such scope errored. Press
    // each emitted reset key so a namespace drift fails loud here.
    let (mut snapshot, payload) = test_payload();
    let mut keyboards = test_keyboards();
    let keys: Vec<String> = payload
        .sections
        .iter()
        .flat_map(|section| &section.rows)
        .filter(|row| row.kind == RowKind::Button)
        .map(|row| row.key.clone())
        .collect();
    assert!(!keys.is_empty(), "reset rows exist to press");
    for key in keys {
        let reset = serde_json::to_string(&WireCommand {
            key: key.clone(),
            index: 0,
            number: 0,
            op: WireOp::ResetSection,
            payload: serde_json::Value::Null,
        })
        .unwrap();
        with_test_deps(|| {
            let mut touch_capable = true;

            apply_command_to(
                &mut snapshot,
                &reset,
                CommandVault {
                    capture: &mut None,
                    keyboards: &mut keyboards,
                    touch_capable: &mut touch_capable,
                    gamepads: &mut Vec::new(),
                    system_locale: &mut None,
                    pad_order: &mut Vec::new(),
                },
            )
        })
        .unwrap_or_else(|_| panic!("reset executes: {key}"));
    }
}

#[test]
fn same_profile_drives_both_slots() {
    let (mut snapshot, payload) = test_payload();
    // The standard pad is one instance per slot: P1 taking it must not
    // lock P2 out. (Profile-id suppression used to forbid exactly this
    // sharing; multi-port coverage is the only real conflict.)
    let p1_key = "system.nes.slot.nes.attachment.player1";
    let p2_key = "system.nes.slot.nes.attachment.player2";
    let pad = row(&payload, p1_key)
        .choices
        .iter()
        .find(|choice| {
            choice
                .value
                .as_str()
                .is_some_and(|value| value.contains("standard"))
        })
        .map(|choice| choice.value.clone())
        .expect("standard pad listed for player1");
    let index = row(&payload, p1_key)
        .choices
        .iter()
        .position(|choice| choice.value == pad)
        .expect("pad index resolves");
    let next = set(&mut snapshot, p1_key, index, 0);
    let p2 = row(&next, p2_key);
    let shared = p2
        .choices
        .iter()
        .find(|choice| choice.value == pad)
        .expect("same pad listed for player2");
    assert!(shared.enabled, "P2 keeps its own standard pad");
    assert!(
        next.issues.is_empty(),
        "shared single-port profiles stay saveable: {:?}",
        next.issues
    );
}

#[test]
fn covered_slot_disables_concrete_controllers() {
    let (mut snapshot, payload) = test_payload();
    let p1_key = "system.nes.slot.nes.attachment.player1";
    let p2_key = "system.nes.slot.nes.attachment.player2";
    // The famicom set physically covers both slots; P2 then offers
    // nothing but "not assigned" until P1 releases it.
    let famicom = row(&payload, p1_key)
        .choices
        .iter()
        .find(|choice| {
            choice
                .value
                .as_str()
                .is_some_and(|value| value.contains("famicom"))
        })
        .map(|choice| choice.value.clone())
        .expect("famicom set listed for player1");
    let index = row(&payload, p1_key)
        .choices
        .iter()
        .position(|choice| choice.value == famicom)
        .expect("famicom index resolves");
    let next = set(&mut snapshot, p1_key, index, 0);
    let covered = row(&next, p2_key);
    for choice in &covered.choices {
        if choice.value.is_null() {
            assert!(choice.enabled, "not-assigned stays pickable");
        } else {
            assert!(!choice.enabled, "covered slot refuses controllers");
            assert!(
                !choice.reason.is_empty(),
                "disabled choice names the covering slot"
            );
        }
    }
    // Drafting the impossible combo anyway (tampered client, old
    // file) fails the finish probe loudly instead of saving silence.
    let pad = covered
        .choices
        .iter()
        .position(|choice| {
            choice
                .value
                .as_str()
                .is_some_and(|value| value.contains("standard"))
        })
        .expect("standard pad listed for player2");
    let conflicted = set(&mut snapshot, p2_key, pad, 0);
    assert!(
        conflicted
            .issues
            .iter()
            .any(|issue| issue.contains("conflict")),
        "finish probe reports the slot conflict: {:?}",
        conflicted.issues
    );
}

#[test]
fn pad_capture_lands_on_own_shortcut_pad_column() {
    use nerust_input_traits::StandardButton;
    let (mut snapshot, _) = test_payload();
    // Production seeds shortcut rows at load; the payload fixture skips
    // that, so capture would find no entry to update.
    nerust_settings_core::model::input::ensure_default_shortcuts(
        &mut snapshot.shared.input.shortcuts,
    );
    let pads = two_pads();
    let order = order_of(&pads);
    let mut capture: CaptureSlot = None;
    // Pad 0's Reset row: Reset ships with no pad binding, so the landing
    // is observable (unlike TogglePause, pre-seeded with Guide).
    let target_key = "controls.shortcut.reset.pad.a".to_string();
    let started = run_with_pads(
        &mut snapshot,
        &pads,
        &mut capture,
        &target_key,
        WireOp::StartCapture,
        0,
        0,
    );
    assert!(started.capture.is_some(), "shortcut capture pending");
    // BUTTON_MODE (110) captures Guide into pad 0's column only.
    let (_, consumed) = with_test_deps(|| {
        apply_hardware_key(
            110,
            Some("a"),
            true,
            &mut snapshot,
            &mut capture,
            Projection {
                keyboards: &test_keyboards(),
                touch_capable: true,
                gamepads: &pads,
                pad_order: &order,
                i18n: sys_display(AppLanguage::SystemDefault),
            },
        )
        .expect("pad capture applies")
    });
    assert!(consumed, "pad press is consumed");
    assert!(capture.is_none(), "capture closes after one pad");
    let reset = snapshot
        .shared
        .input
        .shortcuts
        .keyboard
        .iter()
        .find(|binding| binding.action == nerust_settings_core::model::input::ShortcutAction::Reset)
        .expect("reset row exists");
    assert_eq!(
        reset.pads,
        BTreeMap::from([("a".to_string(), StandardButton::Guide)]),
        "Guide landed in pad a's shortcut column"
    );
    // Pad 1's press on the same row leaves the capture pending instead
    // of cross-capturing.
    let started = run_with_pads(
        &mut snapshot,
        &pads,
        &mut capture,
        &target_key,
        WireOp::StartCapture,
        0,
        0,
    );
    assert!(started.capture.is_some(), "capture pending again");
    let (_, consumed) = with_test_deps(|| {
        apply_hardware_key(
            110,
            Some("b"),
            true,
            &mut snapshot,
            &mut capture,
            Projection {
                keyboards: &test_keyboards(),
                touch_capable: true,
                gamepads: &pads,
                pad_order: &order,
                i18n: sys_display(AppLanguage::SystemDefault),
            },
        )
        .expect("other pad probes")
    });
    assert!(!consumed, "other pad's press is not consumed");
    assert!(capture.is_some(), "capture stays pending");
}

#[test]
fn pad_press_on_game_row_leaves_capture_pending() {
    let (mut snapshot, _) = test_payload();
    let mut capture: CaptureSlot = None;
    // A game (binding) capture row on the NES controller screen: pads
    // never land here, so the press must not eat the capture.
    let target_key = with_test_deps(|| {
        let vm = build_vm(
            &snapshot,
            &test_deps(),
            sys_display(AppLanguage::SystemDefault),
        )
        .expect("vm builds");
        let keyboards = test_keyboards();
        let truth = Projection {
            keyboards: &keyboards,
            touch_capable: true,
            gamepads: &[],
            pad_order: &[],
            i18n: sys_display(AppLanguage::SystemDefault),
        };
        let sections = build_sections(&vm, &snapshot, truth);
        sections
            .iter()
            .flat_map(|section| &section.rows)
            .find(|row| {
                row.kind == RowKind::Capture
                    && serde_json::from_str::<serde_json::Value>(&row.target)
                        .ok()
                        .is_some_and(|target| {
                            target.get("action").is_none() && target.get("pad").is_none()
                        })
            })
            .map(|row| row.key.clone())
            .expect("game capture row exists")
    });
    let started = apply(
        &mut snapshot,
        &mut capture,
        &mut test_keyboards(),
        &target_key,
        WireOp::StartCapture,
        0,
        0,
    );
    assert!(started.capture.is_some(), "game capture pending");
    let (_, consumed) = with_test_deps(|| {
        apply_hardware_key(
            110,
            None,
            true,
            &mut snapshot,
            &mut capture,
            Projection {
                keyboards: &test_keyboards(),
                touch_capable: true,
                gamepads: &[],
                pad_order: &[],
                i18n: sys_display(AppLanguage::SystemDefault),
            },
        )
        .expect("pad press probes a game row")
    });
    assert!(!consumed, "pad press on a game row is not consumed");
    assert!(
        capture.is_some(),
        "capture stays pending for a keyboard key"
    );
}

/// First shortcut-screen capture row: the shared scaffold for
/// shortcut-column capture tests below.
fn first_shortcut_capture_key(snapshot: &SettingsSnapshot) -> String {
    with_test_deps(|| {
        let vm = build_vm(
            snapshot,
            &test_deps(),
            sys_display(AppLanguage::SystemDefault),
        )
        .expect("vm builds");
        let keyboards = test_keyboards();
        let truth = Projection {
            keyboards: &keyboards,
            touch_capable: true,
            gamepads: &[],
            pad_order: &[],
            i18n: sys_display(AppLanguage::SystemDefault),
        };
        let sections = build_sections(&vm, snapshot, truth);
        sections
            .iter()
            .find(|section| section.id == "controls.shortcuts")
            .expect("shortcuts screen exists")
            .rows
            .iter()
            .find(|row| row.kind == RowKind::Capture)
            .map(|row| row.key.clone())
            .expect("shortcut capture row exists")
    })
}

fn shortcut_truth<'a>(keyboards: &'a [KeyboardInfo]) -> Projection<'a> {
    Projection {
        keyboards,
        touch_capable: true,
        gamepads: &[],
        pad_order: &[],
        i18n: sys_display(AppLanguage::SystemDefault),
    }
}

#[test]
fn capture_button_lands_on_own_shortcut_pad_column() {
    use nerust_input_traits::StandardButton;
    let (mut snapshot, _) = test_payload();
    // Production seeds shortcut rows at load; the payload fixture skips
    // that, so capture would find no entry to update.
    nerust_settings_core::model::input::ensure_default_shortcuts(
        &mut snapshot.shared.input.shortcuts,
    );
    let pads = two_pads();
    let order = order_of(&pads);
    let mut capture: CaptureSlot = None;
    let target_key = "controls.shortcut.reset.pad.a".to_string();
    let started = run_with_pads(
        &mut snapshot,
        &pads,
        &mut capture,
        &target_key,
        WireOp::StartCapture,
        0,
        0,
    );
    assert!(started.capture.is_some(), "shortcut capture pending");
    // KEYCODE_BUTTON_C (98): Switch capture, Xbox share, PS create.
    let (_, consumed) = with_test_deps(|| {
        apply_hardware_key(
            98,
            Some("a"),
            true,
            &mut snapshot,
            &mut capture,
            Projection {
                keyboards: &test_keyboards(),
                touch_capable: true,
                gamepads: &pads,
                pad_order: &order,
                i18n: sys_display(AppLanguage::SystemDefault),
            },
        )
        .expect("capture button applies")
    });
    assert!(consumed, "capture button press is consumed");
    assert!(capture.is_none(), "capture closes after one press");
    let reset = snapshot
        .shared
        .input
        .shortcuts
        .keyboard
        .iter()
        .find(|binding| binding.action == nerust_settings_core::model::input::ShortcutAction::Reset)
        .expect("reset row exists");
    assert_eq!(
        reset.pads,
        BTreeMap::from([("a".to_string(), StandardButton::Capture)]),
        "Capture landed in pad a's shortcut column"
    );
}

#[test]
fn analog_trigger_motion_lands_on_own_shortcut_pad_column() {
    use nerust_input_traits::StandardButton;
    let (mut snapshot, _) = test_payload();
    nerust_settings_core::model::input::ensure_default_shortcuts(
        &mut snapshot.shared.input.shortcuts,
    );
    let pads = two_pads();
    let order = order_of(&pads);
    let mut capture: CaptureSlot = None;
    let target_key = "controls.shortcut.reset.pad.a".to_string();
    let started = run_with_pads(
        &mut snapshot,
        &pads,
        &mut capture,
        &target_key,
        WireOp::StartCapture,
        0,
        0,
    );
    assert!(started.capture.is_some(), "shortcut capture pending");
    // No key event: the analog-only ZL rides `AXIS_LTRIGGER` alone.
    let (_, consumed) = with_test_deps(|| {
        apply_motion_capture(
            0.8,
            0.0,
            Some("a"),
            &mut snapshot,
            &mut capture,
            Projection {
                keyboards: &test_keyboards(),
                touch_capable: true,
                gamepads: &pads,
                pad_order: &order,
                i18n: sys_display(AppLanguage::SystemDefault),
            },
        )
        .expect("motion capture applies")
    });
    assert!(consumed, "trigger motion is consumed");
    assert!(capture.is_none(), "capture closes after one squeeze");
    let reset = snapshot
        .shared
        .input
        .shortcuts
        .keyboard
        .iter()
        .find(|binding| binding.action == nerust_settings_core::model::input::ShortcutAction::Reset)
        .expect("reset row exists");
    assert_eq!(
        reset.pads,
        BTreeMap::from([("a".to_string(), StandardButton::LeftTrigger)]),
        "LeftTrigger landed in pad a's shortcut column"
    );
}

#[test]
fn analog_trigger_motion_ignores_noise_and_game_rows() {
    use nerust_input_traits::StandardButton;
    let (mut snapshot, _) = test_payload();
    nerust_settings_core::model::input::ensure_default_shortcuts(
        &mut snapshot.shared.input.shortcuts,
    );
    let mut capture: CaptureSlot = None;
    let target_key = first_shortcut_capture_key(&snapshot);
    let started = apply(
        &mut snapshot,
        &mut capture,
        &mut test_keyboards(),
        &target_key,
        WireOp::StartCapture,
        0,
        0,
    );
    assert!(started.capture.is_some(), "shortcut capture pending");
    // Resting noise never captures: below the press level the capture
    // stays pending and reports unconsumed.
    let keyboards = test_keyboards();
    let (_, consumed) = with_test_deps(|| {
        apply_motion_capture(
            0.2,
            0.1,
            None,
            &mut snapshot,
            &mut capture,
            shortcut_truth(&keyboards),
        )
        .expect("noise probes")
    });
    assert!(!consumed, "resting noise is not consumed");
    assert!(capture.is_some(), "capture stays pending on noise");
    // Game rows stay key-only like the key path: a full trigger squeeze
    // on a binding row leaves the capture pending.
    let game_key = with_test_deps(|| {
        let vm = build_vm(
            &snapshot,
            &test_deps(),
            sys_display(AppLanguage::SystemDefault),
        )
        .expect("vm builds");
        let keyboards = test_keyboards();
        let truth = shortcut_truth(&keyboards);
        build_sections(&vm, &snapshot, truth)
            .iter()
            .flat_map(|section| &section.rows)
            .find(|row| {
                row.kind == RowKind::Capture
                    && serde_json::from_str::<serde_json::Value>(&row.target)
                        .ok()
                        .is_some_and(|target| {
                            target.get("action").is_none() && target.get("pad").is_none()
                        })
            })
            .map(|row| row.key.clone())
            .expect("game capture row exists")
    });
    let started = apply(
        &mut snapshot,
        &mut capture,
        &mut test_keyboards(),
        &game_key,
        WireOp::StartCapture,
        0,
        0,
    );
    assert!(started.capture.is_some(), "game capture pending");
    let keyboards = test_keyboards();
    let (_, consumed) = with_test_deps(|| {
        apply_motion_capture(
            0.9,
            0.0,
            None,
            &mut snapshot,
            &mut capture,
            shortcut_truth(&keyboards),
        )
        .expect("game-row motion probes")
    });
    assert!(!consumed, "trigger motion on a game row is not consumed");
    assert!(
        snapshot
            .shared
            .input
            .shortcuts
            .keyboard
            .iter()
            .all(|binding| {
                binding
                    .pads
                    .values()
                    .all(|button| *button != StandardButton::LeftTrigger)
            }),
        "no trigger leaked into shortcuts from a game row"
    );
}

#[test]
fn per_pad_motion_capture_respects_device_gate() {
    use nerust_input_traits::StandardButton;
    let (mut snapshot, _) = test_payload();
    assign_pad_a(&mut snapshot);
    let pads = two_pads();
    let payload = pad_payload(&snapshot, &pads);
    let key = payload
        .sections
        .iter()
        .find(|section| section.id == "pad.a")
        .expect("pad.a screen exists")
        .rows
        .iter()
        .find(|row| row.kind == RowKind::Capture)
        .map(|row| row.key.clone())
        .expect("pad.a lists mapping rows");
    let mut capture: CaptureSlot = None;
    set_with_pads_capture(&mut snapshot, &pads, &mut capture, &key);
    // Another pad's squeeze never lands here: the device gate holds
    // for motion exactly like keys.
    let (_, consumed) = with_test_deps(|| {
        apply_motion_capture(
            0.0,
            0.9,
            Some("b"),
            &mut snapshot,
            &mut capture,
            Projection {
                keyboards: &test_keyboards(),
                touch_capable: true,
                gamepads: &pads,
                pad_order: &order_of(&pads),
                i18n: sys_display(AppLanguage::SystemDefault),
            },
        )
        .expect("foreign motion probes")
    });
    assert!(!consumed, "another pad's trigger never lands here");
    assert!(capture.is_some(), "capture stays pending");
    // The pad's own ZR lands its override on rank 0.
    let (_, consumed) = with_test_deps(|| {
        apply_motion_capture(
            0.0,
            0.9,
            Some("a"),
            &mut snapshot,
            &mut capture,
            Projection {
                keyboards: &test_keyboards(),
                touch_capable: true,
                gamepads: &pads,
                pad_order: &order_of(&pads),
                i18n: sys_display(AppLanguage::SystemDefault),
            },
        )
        .expect("own motion applies")
    });
    assert!(consumed, "own pad's trigger is consumed");
    assert!(
        snapshot
            .shared
            .input
            .systems
            .values()
            .flat_map(|settings| settings.pad_bindings.values())
            .flat_map(|entries| entries.iter())
            .any(|binding| binding.button == StandardButton::RightTrigger),
        "RightTrigger override lands on pad a's row"
    );
}

#[test]
fn capture_round_trips_through_hardware_keys() {
    let (mut snapshot, _) = test_payload();
    let mut capture: CaptureSlot = None;
    // Find any binding capture row on the NES controller screen.
    let target_key = with_test_deps(|| {
        let vm = build_vm(
            &snapshot,
            &test_deps(),
            sys_display(AppLanguage::SystemDefault),
        )
        .expect("vm builds");
        let keyboards = test_keyboards();
        let truth = Projection {
            keyboards: &keyboards,
            touch_capable: true,
            gamepads: &[],
            pad_order: &[],
            i18n: sys_display(AppLanguage::SystemDefault),
        };
        let sections = build_sections(&vm, &snapshot, truth);
        sections
            .iter()
            .flat_map(|section| &section.rows)
            .find(|row| row.kind == RowKind::Capture)
            .map(|row| (row.key.clone(), row.target.clone()))
            .expect("capture row exists")
    });
    let (key, _) = target_key;
    let started = apply(
        &mut snapshot,
        &mut capture,
        &mut test_keyboards(),
        &key,
        WireOp::StartCapture,
        0,
        0,
    );
    let pending = started.capture.expect("capture pending");
    assert!(!pending.prompt.is_empty());
    // Unmapped keycodes and releases must not consume: the platform
    // keeps handling them (volume, Back, ...) while capture stays open.
    let (_, consumed_release) = with_test_deps(|| {
        apply_hardware_key(
            29,
            None,
            false,
            &mut snapshot,
            &mut capture,
            Projection {
                keyboards: &test_keyboards(),
                touch_capable: true,
                gamepads: &[],
                pad_order: &[],
                i18n: sys_display(AppLanguage::SystemDefault),
            },
        )
        .expect("hardware key release probes")
    });
    assert!(!consumed_release, "release is not consumed");
    assert!(capture.is_some(), "capture stays pending on release");
    let (_, consumed_unknown) = with_test_deps(|| {
        apply_hardware_key(
            999,
            None,
            true,
            &mut snapshot,
            &mut capture,
            Projection {
                keyboards: &test_keyboards(),
                touch_capable: true,
                gamepads: &[],
                pad_order: &[],
                i18n: sys_display(AppLanguage::SystemDefault),
            },
        )
        .expect("unknown keycode probes")
    });
    assert!(!consumed_unknown, "unmapped keycode is not consumed");
    assert!(capture.is_some(), "capture stays pending on unknown key");
    let (_, consumed) = with_test_deps(|| {
        apply_hardware_key(
            29,
            None,
            true,
            &mut snapshot,
            &mut capture,
            Projection {
                keyboards: &test_keyboards(),
                touch_capable: true,
                gamepads: &[],
                pad_order: &[],
                i18n: sys_display(AppLanguage::SystemDefault),
            },
        )
        .expect("hardware key applies")
    });
    assert!(consumed, "mapped press is consumed");
    assert!(capture.is_none(), "capture consumes after one key");
}

#[test]
fn clear_binding_unbinds_without_keyboard() {
    let (mut snapshot, _) = test_payload();
    let mut capture: CaptureSlot = None;
    let key = with_test_deps(|| {
        let vm = build_vm(
            &snapshot,
            &test_deps(),
            sys_display(AppLanguage::SystemDefault),
        )
        .expect("vm builds");
        let keyboards = test_keyboards();
        let truth = Projection {
            keyboards: &keyboards,
            touch_capable: true,
            gamepads: &[],
            pad_order: &[],
            i18n: sys_display(AppLanguage::SystemDefault),
        };
        let sections = build_sections(&vm, &snapshot, truth);
        sections
            .iter()
            .flat_map(|section| &section.rows)
            .find(|row| row.kind == RowKind::Capture)
            .map(|row| row.key.clone())
            .expect("capture row exists")
    });
    let cleared = apply(
        &mut snapshot,
        &mut capture,
        &mut test_keyboards(),
        &key,
        WireOp::ClearBinding,
        0,
        0,
    );
    let _ = cleared;
    assert!(capture.is_none());
}

#[test]
fn number_rows_advertise_vm_accepted_bounds() {
    let (mut snapshot, _) = test_payload();
    let bounds: Vec<(String, i64, i64)> = with_test_deps(|| {
        let vm = build_vm(
            &snapshot,
            &test_deps(),
            sys_display(AppLanguage::SystemDefault),
        )
        .expect("vm builds");
        let keyboards = test_keyboards();
        let truth = Projection {
            keyboards: &keyboards,
            touch_capable: true,
            gamepads: &[],
            pad_order: &[],
            i18n: sys_display(AppLanguage::SystemDefault),
        };
        let sections = build_sections(&vm, &snapshot, truth);
        sections
            .iter()
            .flat_map(|section| &section.rows)
            .filter(|row| row.kind == RowKind::Number)
            .map(|row| (row.key.clone(), row.min, row.max))
            .collect()
    });
    assert!(!bounds.is_empty());
    for (key, min, max) in bounds {
        assert!(min < max, "{key}: bounds order");
        set(&mut snapshot, &key, 0, min);
        set(&mut snapshot, &key, 0, max);
    }
}

#[test]
fn empty_slots_surface_live_issues() {
    let (mut snapshot, payload) = test_payload();
    for slot in [
        "system.nes.slot.nes.attachment.player1",
        "system.nes.slot.nes.attachment.player2",
    ] {
        let none = row(&payload, slot)
            .choices
            .iter()
            .position(|choice| choice.value.is_null())
            .expect("unassigned choice exists");
        set(&mut snapshot, slot, none, 0);
    }
    let probed = with_test_deps(|| {
        let vm = build_vm(
            &snapshot,
            &test_deps(),
            sys_display(AppLanguage::SystemDefault),
        )
        .expect("vm builds");
        draft_issues(&vm, sys_display(AppLanguage::SystemDefault), &[])
    });
    assert!(
        probed.iter().any(|issue| issue.contains("controller")),
        "all-None slots explain themselves: {probed:?}"
    );
    // Japanese resolves the same kind through the localized template.
    let japanese = with_test_deps(|| {
        let vm = build_vm(&snapshot, &test_deps(), sys_display(AppLanguage::Japanese))
            .expect("vm builds");
        draft_issues(&vm, sys_display(AppLanguage::Japanese), &[])
    });
    assert!(
        japanese
            .iter()
            .any(|issue| issue.contains("コントローラー")),
        "no-controller explains itself in Japanese: {japanese:?}"
    );
}

#[test]
fn same_edge_hides_status_area_mode() {
    let (mut snapshot, payload) = test_payload();
    // Defaults (BottomLeft vs TopLeft) show the row.
    assert!(row(&payload, "status.area_mode").visible);
    // Move status to the bottom edge: the row hides.
    let status = row(&payload, "status.position");
    let bottom_right = status
        .choices
        .iter()
        .position(|choice| {
            let label = choice.label.to_lowercase();
            label.contains("bottom") && label.contains("right")
        })
        .expect("bottom-right choice exists");
    let next = set(&mut snapshot, "status.position", bottom_right, 0);
    assert!(
        !row(&next, "status.area_mode").visible,
        "same-edge rule hides the row"
    );
}

#[test]
fn bare_rows_are_reviewed_allowlist() {
    // Descriptions only where they add information: self-evident
    // labels stay bare (no AI-slop restatements). This allowlist pins
    // the policy; a new bare row fails here until it is reviewed.
    // - reset.*: the label states the action, the confirm dialog states
    //   the consequences. Scoped per-pad resets carry a one-line scope
    //   instead and leave this list.
    // - sliders with inline values (volume, opacity, scale, offset,
    //   rumble strength): the value line already says it.
    // - color/position/target choice rows: the choices list the options.
    // - haptics/status toggles: label plus on/off is the whole story.
    // - app.about, machine drill-down rows (advanced.*), controller-type
    //   rows (player.*.type): standard navigation pattern, the label
    //   plus chevron says where it goes.
    // - per-machine settings (system.*) and the controller links
    //   (system.*.controllers): label plus choice value, or label plus
    //   chevron in machine context, is self-contained.
    // - player.*.devices: the value line carries the port summary.
    // - mute/vsync toggles and per-device key-mapping links: self-evident
    //   labels with no restatement (on/off, or the machine context).
    // - pad screens (`pad.N.*`): only exist while their pad stays
    //   connected, so the empty-payload allowlist carries none. Device
    //   gear rows (`devices.pN.padN`) are likewise connection-gated.
    let mut bare: Vec<String> = payload_bare_keys(&test_payload().1);
    bare.sort();
    let mut expected: Vec<String> = vec![
        "advanced.gba",
        "advanced.gbc",
        "advanced.nes",
        "app.about",
        "audio.muted",
        "audio.volume",
        "controllers.player.1",
        "controllers.player.2",
        "general.language",
        "controls.rumble_strength",
        "controls.rumble_target",
        "controls.overlay_haptics",
        "controls.overlay_opacity",
        "controls.overlay_scale",
        "controls.overlay_vertical_offset",
        "notifications.error_color",
        "notifications.info_color",
        "notifications.info_duration",
        "notifications.warning_color",
        "notifications.position",
        "notifications.warning_duration",
        "player.1.devices",
        "player.1.type",
        "player.2.devices",
        "player.2.type",
        "status.enabled",
        "status.position",
        "system.gba.controllers",
        "system.gba.peripheral.solar_light",
        "system.gbc.controllers",
        "system.gbc.system.hardware_model",
        "system.gbc.system.rtc_sync",
        "system.nes.controllers",
        "system.nes.core.mmc3_irq_variant",
        "system.nes.video.filter",
        "video.vsync",
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    for prefix in [
        "reset.all",
        "reset.audio.detail",
        "reset.controls.overlay_detail",
        "reset.controls.shortcuts",
        "reset.devices.p1",
        "reset.devices.p2",
        "reset.input.gba",
        "reset.input.gbc",
        "reset.input.nes",
        "reset.keys.gba",
        "reset.keys.gbc",
        "reset.keys.nes",
        "reset.notifications",
        "reset.play",
        "reset.saves",
        "reset.system.gba",
        "reset.system.gbc",
        "reset.system.nes",
    ] {
        expected.push(prefix.to_string());
    }
    // Per-device key-mapping links (`device.<member>.keys.<system>`): the
    // machine context is self-contained, so no description. Members and
    // systems are dynamic, hence generated, not listed above.
    for member in ["kbd:builtin", "kbd:usb-1"] {
        for system in ["gba", "gbc", "nes"] {
            expected.push(format!("device.{member}.keys.{system}"));
        }
    }
    expected.sort_unstable();
    assert_eq!(bare, expected, "bare rows changed: review the new policy");
}

#[test]
fn revert_to_original_leaves_draft_untouched() {
    // Dirty is draft-vs-pristine: a flip-flop must read clean so the
    // screen never asks to save nothing.
    let (mut snapshot, _) = test_payload();
    let pristine = snapshot.clone();
    set(&mut snapshot, "audio.volume", 0, 77);
    assert_ne!(snapshot, pristine, "edits still dirty the draft");
    set(
        &mut snapshot,
        "audio.volume",
        0,
        i64::from(
            HostBackendLocalSettings::default()
                .audio
                .master_volume_percent,
        ),
    );
    assert_eq!(snapshot, pristine, "revert reads clean");
}

#[test]
fn clearing_an_empty_binding_leaves_draft_untouched() {
    // Unassigned shortcut + Clear: the second clear hits an empty binding,
    // so the VM round-trips nothing and the draft must not move (no
    // phantom dirty).
    let (mut snapshot, payload) = test_payload();
    let key = payload
        .sections
        .iter()
        .flat_map(|section| &section.rows)
        .find(|row| row.kind == RowKind::Capture)
        .map(|row| row.key.clone())
        .expect("capture row exists");
    let mut capture: CaptureSlot = None;
    let mut keyboards = test_keyboards();
    apply(
        &mut snapshot,
        &mut capture,
        &mut keyboards,
        &key,
        WireOp::ClearBinding,
        0,
        0,
    );
    let cleared_once = snapshot.clone();
    apply(
        &mut snapshot,
        &mut capture,
        &mut keyboards,
        &key,
        WireOp::ClearBinding,
        0,
        0,
    );
    assert_eq!(snapshot, cleared_once, "empty clear reads clean");
}

#[test]
fn toggle_and_number_commands_round_trip() {
    let (mut snapshot, _) = test_payload();
    let muted = set(&mut snapshot, "audio.muted", 1, 0);
    assert!(snapshot.local.audio.muted);
    assert_eq!(row(&muted, "audio.muted").selected, 1);

    let volume = set(&mut snapshot, "audio.volume", 0, 42);
    assert_eq!(snapshot.local.audio.master_volume_percent, 42);
    assert_eq!(row(&volume, "audio.volume").number, 42);
}

#[test]
fn pad_screen_sets_deadzone_triggers_and_resets() {
    use nerust_settings_core::model::input::DEFAULT_DEADZONE_PERCENT;
    let (mut snapshot, _) = test_payload();
    let pads = vec![
        GamepadInfo {
            member: "pad:a".to_string(),
            name: "Pad A".to_string(),
            vendor_id: Some(0x057E),
        },
        GamepadInfo {
            member: "pad:b".to_string(),
            name: "Pad B".to_string(),
            vendor_id: Some(0x057E),
        },
        GamepadInfo {
            member: "pad:c".to_string(),
            name: "Pad C".to_string(),
            vendor_id: Some(0x057E),
        },
    ];
    // Per-pad deadzone starts at the default (the row reads the
    // default until a write materializes it).
    let next = set_with_pads(&mut snapshot, &pads, "pad.a.deadzone", 0, 25);
    assert_eq!(
        snapshot.shared.input.gamepad.pad_ports["a"].deadzone_percent,
        25
    );
    assert_eq!(row(&next, "pad.a.deadzone").number, 25);
    // Pad b tunes independently.
    snapshot
        .shared
        .input
        .gamepad
        .pad_ports
        .entry("b".to_string())
        .or_default()
        .deadzone_percent = 15;
    // Stick/hat switches are manual per device (routing stays
    // automatic): all three default on.
    assert!(snapshot.shared.input.gamepad.pad_ports["a"].dpad_enabled);
    let dpad = set_with_pads(&mut snapshot, &pads, "pad.a.dpad", 0, 0);
    assert!(!snapshot.shared.input.gamepad.pad_ports["a"].dpad_enabled);
    assert_eq!(row(&dpad, "pad.a.dpad").selected, 0);
    assert!(snapshot.shared.input.gamepad.pad_ports["a"].left_stick_enabled);
    let left = set_with_pads(&mut snapshot, &pads, "pad.a.stick_left", 0, 0);
    assert!(!snapshot.shared.input.gamepad.pad_ports["a"].left_stick_enabled);
    assert_eq!(row(&left, "pad.a.stick_left").selected, 0);
    assert!(snapshot.shared.input.gamepad.pad_ports["a"].right_stick_enabled);
    let right = set_with_pads(&mut snapshot, &pads, "pad.a.stick_right", 0, 0);
    assert!(!snapshot.shared.input.gamepad.pad_ports["a"].right_stick_enabled);
    assert_eq!(row(&right, "pad.a.stick_right").selected, 0);
    // Screen reset restores this pad's deadzone and hat switch, keeps
    // the player slot (the devices radio owns assignment, not this
    // screen). Assign through the radio first: defaults park everything.
    set_with_pads(&mut snapshot, &pads, "devices.p1.gamepad", 1, 0);
    assert_eq!(snapshot.shared.input.gamepad.pad_ports["a"].slot, Some(0));
    let mut capture: CaptureSlot = None;
    let reset = with_test_deps(|| {
        let mut touch_capable = true;

        let mut gamepads = pads.clone();
        let order = order_of(&gamepads);
        apply_command_to(
            &mut snapshot,
            &serde_json::to_string(&WireCommand {
                key: "reset.pad.a".to_string(),
                index: 0,
                number: 0,
                op: WireOp::ResetSection,
                payload: serde_json::Value::Null,
            })
            .unwrap(),
            CommandVault {
                capture: &mut capture,
                keyboards: &mut test_keyboards(),
                touch_capable: &mut touch_capable,
                gamepads: &mut gamepads,
                system_locale: &mut None,
                pad_order: &mut order.clone(),
            },
        )
        .expect("reset applies")
    });
    assert_eq!(
        snapshot.shared.input.gamepad.pad_ports["a"].deadzone_percent,
        DEFAULT_DEADZONE_PERCENT
    );
    assert!(
        snapshot.shared.input.gamepad.pad_ports["a"].dpad_enabled,
        "pad reset restores the hat switch"
    );
    assert!(
        snapshot.shared.input.gamepad.pad_ports["a"].left_stick_enabled
            && snapshot.shared.input.gamepad.pad_ports["a"].right_stick_enabled,
        "pad reset restores the stick switches"
    );
    assert_eq!(
        snapshot.shared.input.gamepad.pad_ports["a"].slot,
        Some(0),
        "pad reset never moves the player assignment"
    );
    assert_eq!(
        row(&reset, "pad.a.deadzone").number,
        i64::from(DEFAULT_DEADZONE_PERCENT)
    );
}

/// Vault order mirror for test pads: bare members in scan order, the
/// way the session mirror reports first-seen descriptors in production.
fn order_of(pads: &[GamepadInfo]) -> Vec<String> {
    pads.iter()
        .map(|info| {
            info.member
                .strip_prefix("pad:")
                .unwrap_or(&info.member)
                .to_string()
        })
        .collect()
}

/// Assign pad "a" to player 1: mapping rows only render for assigned
/// live pads (defaults park everything until a connect-time claim or
/// an explicit assign), so tests needing rows seed it up front.
fn assign_pad_a(snapshot: &mut SettingsSnapshot) {
    snapshot
        .shared
        .input
        .gamepad
        .pad_ports
        .entry("a".to_string())
        .or_default()
        .slot = Some(0);
}

fn two_pads() -> Vec<GamepadInfo> {
    // Nintendo test pads: the shared helpers pin Nintendo caps, and
    // per-layout coverage lives in the dedicated layout tests.
    vec![
        GamepadInfo {
            member: "pad:a".to_string(),
            name: "Pad A".to_string(),
            vendor_id: Some(0x057E),
        },
        GamepadInfo {
            member: "pad:b".to_string(),
            name: "Pad B".to_string(),
            vendor_id: Some(0x057E),
        },
    ]
}

/// Ingest a device-truth scan with a session order mirror, returning the
/// stored vault order (sorted into session order at ingest).
fn ingest_truth(pads: &[GamepadInfo], pad_order: &mut Vec<String>) -> Vec<GamepadInfo> {
    let (mut snapshot, _) = test_payload();
    let mut gamepads = Vec::new();
    let command_json = serde_json::to_string(&WireCommand {
        key: "device_truth".to_string(),
        index: 0,
        number: 0,
        op: WireOp::DeviceTruth,
        payload: serde_json::json!({
            "keyboards": serde_json::to_value(test_keyboards()).unwrap(),
            "capable": true,
            "gamepads": serde_json::to_value(pads).unwrap(),
        }),
    })
    .unwrap();
    with_test_deps(|| {
        let mut touch_capable = true;

        apply_command_to(
            &mut snapshot,
            &command_json,
            CommandVault {
                capture: &mut None,
                keyboards: &mut test_keyboards(),
                touch_capable: &mut touch_capable,
                gamepads: &mut gamepads,
                system_locale: &mut None,
                pad_order,
            },
        )
        .expect("device truth applies")
    });
    gamepads
}

#[test]
fn device_truth_sorts_vault_into_session_order() {
    // Scan arrives B-first (reconnect compacted it); the session saw
    // A first, so Pad 1 must stay Pad A with Pad A's slot and settings.
    let pads = vec![
        GamepadInfo {
            member: "pad:b".to_string(),
            name: "Pad B".to_string(),
            vendor_id: None,
        },
        GamepadInfo {
            member: "pad:a".to_string(),
            name: "Pad A".to_string(),
            vendor_id: None,
        },
    ];
    let mut order = vec!["a".to_string(), "b".to_string()];
    let gamepads = ingest_truth(&pads, &mut order);
    assert_eq!(gamepads[0].member, "pad:a");
    assert_eq!(gamepads[1].member, "pad:b");
    // Unknown scans (raced ahead of the connect event) trail in scan
    // order instead of skewing the known pads.
    let pads = vec![
        GamepadInfo {
            member: "pad:c".to_string(),
            name: "Pad C".to_string(),
            vendor_id: None,
        },
        GamepadInfo {
            member: "pad:a".to_string(),
            name: "Pad A".to_string(),
            vendor_id: None,
        },
    ];
    let gamepads = ingest_truth(&pads, &mut order);
    assert_eq!(gamepads[0].member, "pad:a");
    assert_eq!(gamepads[1].member, "pad:c");
}

#[test]
fn device_truth_appends_unseen_pads_to_order() {
    // Hotplug with the settings screen open: the scan names a pad the
    // session mirror never saw (game loop paused), so ingest must join
    // the order itself instead of waiting for the connect event.
    // Otherwise the new pad never renders until a reopen.
    let pads = vec![
        GamepadInfo {
            member: "pad:a".to_string(),
            name: "Pad A".to_string(),
            vendor_id: None,
        },
        GamepadInfo {
            member: "pad:c".to_string(),
            name: "Pad C".to_string(),
            vendor_id: None,
        },
    ];
    let (mut snapshot, _) = test_payload();
    let mut gamepads = Vec::new();
    let mut order = vec!["a".to_string(), "b".to_string()];
    let command_json = serde_json::to_string(&WireCommand {
        key: "device_truth".to_string(),
        index: 0,
        number: 0,
        op: WireOp::DeviceTruth,
        payload: serde_json::json!({
            "keyboards": serde_json::to_value(test_keyboards()).unwrap(),
            "capable": true,
            "gamepads": serde_json::to_value(&pads).unwrap(),
        }),
    })
    .unwrap();
    let payload = with_test_deps(|| {
        let mut touch_capable = true;
        apply_command_to(
            &mut snapshot,
            &command_json,
            CommandVault {
                capture: &mut None,
                keyboards: &mut test_keyboards(),
                touch_capable: &mut touch_capable,
                gamepads: &mut gamepads,
                system_locale: &mut None,
                pad_order: &mut order,
            },
        )
        .expect("device truth applies")
    });
    assert_eq!(
        order,
        vec!["a".to_string(), "b".to_string(), "c".to_string()]
    );
    let labels: Vec<_> = payload
        .sections
        .iter()
        .flat_map(|section| &section.rows)
        .map(|row| row.label.clone())
        .collect();
    assert!(
        labels.iter().any(|label| label == "Pad C"),
        "hotplugged pad renders without a reopen: {labels:?}"
    );
}

#[test]
fn over_table_pads_have_no_screens_or_links() {
    // Open tables: a fifth pad gets its screen like any other; nothing
    // parks past a cap anymore.
    let pads: Vec<GamepadInfo> = (0..5)
        .map(|n| GamepadInfo {
            member: format!("pad:p{n}"),
            name: format!("Pad {n}"),
            vendor_id: None,
        })
        .collect();
    let payload = pad_payload(&test_payload().0, &pads);
    let ids: Vec<&str> = payload.sections.iter().map(|s| s.id.as_str()).collect();
    assert!(ids.contains(&"pad.p3"), "fourth pad keeps its screen");
    assert!(ids.contains(&"pad.p4"), "fifth pad gets its screen too");
}

#[test]
fn gamepad_radio_assigns_one_pad_per_player() {
    let (mut snapshot, _) = test_payload();
    let pads = two_pads();
    // Pad A drives player 1; pad B player 2 (assigned up front —
    // defaults park everything until a connect-time claim or this radio).
    snapshot
        .shared
        .input
        .gamepad
        .pad_ports
        .entry("b".to_string())
        .or_default()
        .slot = Some(1);
    snapshot
        .shared
        .input
        .gamepad
        .pad_ports
        .entry("a".to_string())
        .or_default()
        .slot = Some(0);
    let first = set_with_pads(&mut snapshot, &pads, "audio.volume", 0, 42);
    assert_eq!(
        row(&first, "devices.p1.gamepad").selected,
        1,
        "Pad A drives P1"
    );
    assert_eq!(
        row(&first, "devices.p2.gamepad").selected,
        2,
        "Pad B drives P2"
    );
    // Move Pad A to player 2: it leaves player 1 and parks Pad B.
    let moved = set_with_pads(&mut snapshot, &pads, "devices.p2.gamepad", 1, 0);
    assert_eq!(snapshot.shared.input.gamepad.pad_ports["a"].slot, Some(1));
    assert_eq!(
        snapshot.shared.input.gamepad.pad_ports["b"].slot, None,
        "mates park when a pad takes the port"
    );
    assert_eq!(row(&moved, "devices.p2.gamepad").selected, 1);
    assert_eq!(row(&moved, "devices.p1.gamepad").selected, 0);
    // The none choice shares the single unassigned vocabulary.
    assert_eq!(
        row(&moved, "devices.p1.gamepad").choices[0].label,
        "Not assigned",
        "radio none reads as an assignment state"
    );
    // Unassigned clears the port without touching the other one.
    let cleared = set_with_pads(&mut snapshot, &pads, "devices.p2.gamepad", 0, 0);
    assert_eq!(snapshot.shared.input.gamepad.pad_ports["a"].slot, None);
    assert_eq!(row(&cleared, "devices.p2.gamepad").selected, 0);
    // Player summaries follow the radio, not stale slots; the built-in
    // keyboard stays a p2 member by default, so the pad parks alone.
    assert_eq!(row(&cleared, "player.2.devices").text, "Built-in Keyboard");
}

#[test]
fn gamepad_radio_rejects_unknown_pads() {
    let (mut snapshot, _) = test_payload();
    let pads = two_pads();
    let bad = serde_json::to_string(&WireCommand {
        key: "devices.p1.gamepad".to_string(),
        index: 7,
        number: 0,
        op: WireOp::Set,
        payload: serde_json::Value::Null,
    })
    .unwrap();
    with_test_deps(|| {
        let mut touch_capable = true;

        let mut keyboards = test_keyboards();
        let mut gamepads = pads;
        let order = order_of(&gamepads);
        assert!(
            apply_command_to(
                &mut snapshot,
                &bad,
                CommandVault {
                    capture: &mut None,
                    keyboards: &mut keyboards,
                    touch_capable: &mut touch_capable,
                    gamepads: &mut gamepads,
                    system_locale: &mut None,
                    pad_order: &mut order.clone()
                },
            )
            .is_err(),
            "out-of-range pad choice fails loud"
        );
    });
}

#[test]
fn shortcut_clear_is_per_column() {
    use nerust_settings_core::model::input::ensure_default_shortcuts;
    let (mut snapshot, _) = test_payload();
    ensure_default_shortcuts(&mut snapshot.shared.input.shortcuts);
    snapshot
        .shared
        .input
        .shortcuts
        .keyboard
        .iter_mut()
        .find(|binding| {
            binding.action == nerust_settings_core::model::input::ShortcutAction::TogglePause
        })
        .expect("pause seeded")
        .pads = BTreeMap::from([
        ("a".to_string(), nerust_input_traits::StandardButton::Guide),
        ("b".to_string(), nerust_input_traits::StandardButton::Guide),
    ]);
    let pads = two_pads();
    let pause = snapshot
        .shared
        .input
        .shortcuts
        .keyboard
        .iter()
        .find(|binding| {
            binding.action == nerust_settings_core::model::input::ShortcutAction::TogglePause
        })
        .expect("pause seeded");
    assert!(pause.key.is_some());
    // Keyboard Clear keeps the pad columns.
    let clear_key = |snapshot: &mut SettingsSnapshot| {
        with_test_deps(|| {
            let mut touch_capable = true;

            let command_json = serde_json::to_string(&WireCommand {
                key: "controls.shortcut.toggle_pause.kbd".to_string(),
                index: 0,
                number: 0,
                op: WireOp::ClearBinding,
                payload: serde_json::Value::Null,
            })
            .unwrap();
            let mut keyboards = test_keyboards();
            let mut gamepads = pads.clone();
            let order = order_of(&gamepads);
            apply_command_to(
                snapshot,
                &command_json,
                CommandVault {
                    capture: &mut None,
                    keyboards: &mut keyboards,
                    touch_capable: &mut touch_capable,
                    gamepads: &mut gamepads,
                    system_locale: &mut None,
                    pad_order: &mut order.clone(),
                },
            )
            .unwrap_or_else(|error| panic!("command failed: {error}"))
        })
    };
    clear_key(&mut snapshot);
    let pause = snapshot
        .shared
        .input
        .shortcuts
        .keyboard
        .iter()
        .find(|binding| {
            binding.action == nerust_settings_core::model::input::ShortcutAction::TogglePause
        })
        .expect("pause persists");
    assert!(pause.key.is_none(), "keyboard column clears");
    assert_eq!(
        pause.pads,
        BTreeMap::from([
            ("a".to_string(), nerust_input_traits::StandardButton::Guide),
            ("b".to_string(), nerust_input_traits::StandardButton::Guide),
        ]),
        "pad columns survive"
    );
    // Pad Clear keeps the keyboard twin and the other pad.
    let clear_pad = |snapshot: &mut SettingsSnapshot| {
        with_test_deps(|| {
            let mut touch_capable = true;

            let command_json = serde_json::to_string(&WireCommand {
                key: "controls.shortcut.toggle_pause.pad.a".to_string(),
                index: 0,
                number: 0,
                op: WireOp::ClearBinding,
                payload: serde_json::Value::Null,
            })
            .unwrap();
            let mut keyboards = test_keyboards();
            let mut gamepads = two_pads();
            let order = order_of(&gamepads);
            apply_command_to(
                snapshot,
                &command_json,
                CommandVault {
                    capture: &mut None,
                    keyboards: &mut keyboards,
                    touch_capable: &mut touch_capable,
                    gamepads: &mut gamepads,
                    system_locale: &mut None,
                    pad_order: &mut order.clone(),
                },
            )
            .unwrap_or_else(|error| panic!("command failed: {error}"))
        })
    };
    // Re-seed the key first so the pad clear has a twin to keep.
    snapshot
        .shared
        .input
        .shortcuts
        .keyboard
        .iter_mut()
        .find(|binding| {
            binding.action == nerust_settings_core::model::input::ShortcutAction::TogglePause
        })
        .expect("pause persists")
        .key = Some(nerust_input_traits::Key::Space);
    clear_pad(&mut snapshot);
    let pause = snapshot
        .shared
        .input
        .shortcuts
        .keyboard
        .iter()
        .find(|binding| {
            binding.action == nerust_settings_core::model::input::ShortcutAction::TogglePause
        })
        .expect("pause persists");
    assert_eq!(
        pause.pads,
        BTreeMap::from([("b".to_string(), nerust_input_traits::StandardButton::Guide)]),
        "pad a column clears, pad b keeps its button"
    );
    assert!(pause.key.is_some(), "keyboard twin survives");
}

#[test]
fn shortcuts_group_per_device_with_split_columns() {
    use nerust_settings_core::model::input::ensure_default_shortcuts;
    let (mut snapshot, _) = test_payload();
    ensure_default_shortcuts(&mut snapshot.shared.input.shortcuts);
    let pads = two_pads();
    let payload = with_test_deps(|| {
        let json = open_payload(
            &snapshot,
            &test_keyboards(),
            true,
            &pads,
            &order_of(&pads),
            None,
        )
        .expect("open payload builds");
        let payload: ViewPayload = json;
        payload
    });
    let shortcuts = payload
        .sections
        .iter()
        .find(|section| section.id == "controls.shortcuts")
        .expect("shortcuts screen exists");
    // Keyboard rows show the key column; each connected pad gets its own
    // pad-column rows showing that pad's buttons.
    let kbd = shortcuts
        .rows
        .iter()
        .find(|row| row.key == "controls.shortcut.toggle_pause.kbd")
        .expect("keyboard pause row exists");
    assert_eq!(kbd.text, "Space");
    snapshot
        .shared
        .input
        .shortcuts
        .keyboard
        .iter_mut()
        .find(|binding| {
            binding.action == nerust_settings_core::model::input::ShortcutAction::TogglePause
        })
        .expect("pause row exists")
        .pads = BTreeMap::from([
        ("a".to_string(), nerust_input_traits::StandardButton::Guide),
        ("b".to_string(), nerust_input_traits::StandardButton::Guide),
    ]);
    let payload = with_test_deps(|| {
        let json = open_payload(
            &snapshot,
            &test_keyboards(),
            true,
            &pads,
            &order_of(&pads),
            None,
        )
        .expect("open payload builds");
        let payload: ViewPayload = json;
        payload
    });
    let shortcuts = payload
        .sections
        .iter()
        .find(|section| section.id == "controls.shortcuts")
        .expect("shortcuts screen exists");
    let pad1 = shortcuts
        .rows
        .iter()
        .find(|row| row.key == "controls.shortcut.toggle_pause.pad.a")
        .expect("pad a pause row exists");
    assert_eq!(pad1.text, "Guide");
    let pad2 = shortcuts
        .rows
        .iter()
        .find(|row| row.key == "controls.shortcut.toggle_pause.pad.b")
        .expect("pad b pause row exists");
    assert_eq!(pad2.text, "Guide");
    assert_eq!(
        shortcuts
            .rows
            .iter()
            .filter(|row| row.kind == RowKind::Capture)
            .count(),
        18,
        "per-pad blocks: six keyboard rows plus six rows per pad"
    );
}

#[test]
fn shortcuts_hide_keyboard_block_without_keyboard() {
    // No keyboards, no pads: the screen explains instead of prompting.
    let (_snapshot, payload) = test_payload_with_keyboards(&[]);
    let shortcuts = payload
        .sections
        .iter()
        .find(|section| section.id == "controls.shortcuts")
        .expect("shortcuts screen exists");
    assert!(
        shortcuts
            .rows
            .iter()
            .all(|row| row.kind != RowKind::Capture),
        "no capture rows without a device"
    );
    assert!(
        shortcuts
            .rows
            .iter()
            .any(|row| row.key == "controls.shortcuts.none"),
        "empty state names the missing keyboard"
    );
    // Pads alone: pad blocks only, no keyboard header.
    let pads = two_pads();
    let wired = with_test_deps(|| {
        let json = open_payload(
            &default_snapshot(),
            &[],
            true,
            &pads,
            &order_of(&pads),
            None,
        )
        .expect("open payload builds");
        let payload: ViewPayload = json;
        payload
    });
    let shortcuts = wired
        .sections
        .iter()
        .find(|section| section.id == "controls.shortcuts")
        .expect("shortcuts screen exists");
    assert!(
        shortcuts
            .rows
            .iter()
            .any(|row| row.kind == RowKind::Capture),
        "pad blocks list their rows"
    );
    assert!(
        !shortcuts.rows.iter().any(|row| row.key.ends_with(".kbd")),
        "no keyboard block without a keyboard"
    );
}

/// First capture row of the first pad screen, with its opaque target.
fn first_pad_mapping_row(payload: &ViewPayload) -> (String, String) {
    let section = payload
        .sections
        .iter()
        .find(|section| section.id == "pad.a")
        .expect("pad.a screen exists while connected");
    section
        .rows
        .iter()
        .find(|row| row.kind == RowKind::Capture)
        .map(|row| (row.key.clone(), row.target.clone()))
        .expect("pad mapping rows exist")
}

#[test]
fn stale_disconnect_keeps_live_pad_on_its_device() {
    // Issue 1 regression: pad A disconnects, pad B (a different device)
    // connects. The live list compacts to [B], but the screen, the
    // radio value, and the override write must all use pad B's device —
    // the key the session commit path reads. Live-position indexing
    // wrote pad A's row, so the remap showed in settings but never fired.
    // Pad B drives player 1 here (as after a connect-time claim), so
    // the screen carries mapping rows to remap.
    let (mut snapshot, _) = test_payload();
    snapshot
        .shared
        .input
        .gamepad
        .pad_ports
        .entry("live-b".to_string())
        .or_default()
        .slot = Some(0);
    let live = vec![GamepadInfo {
        member: "pad:live-b".to_string(),
        name: "Pad B".to_string(),
        vendor_id: None,
    }];
    let order = vec!["stale-a".to_string(), "live-b".to_string()];
    let payload = pad_payload_ordered(&snapshot, &live, &order);
    let ids: Vec<&str> = payload.sections.iter().map(|s| s.id.as_str()).collect();
    assert!(
        ids.contains(&"pad.live-b"),
        "live pad keeps its device screen"
    );
    let screen = payload
        .sections
        .iter()
        .find(|section| section.id == "pad.live-b")
        .expect("pad.live-b screen exists");
    assert!(
        screen.rows.iter().any(|row| row.key == "pad.live-b.slot"),
        "device screen carries its slot row"
    );
    // A remap started on the device screen lands in pad B's row, the
    // table the session reads for pad B.
    let (key, _) = screen
        .rows
        .iter()
        .find(|row| row.kind == RowKind::Capture)
        .map(|row| (row.key.clone(), row.target.clone()))
        .expect("rank screen has mapping rows");
    let mut capture: CaptureSlot = None;
    let mut gamepads = live.clone();
    let started = with_test_deps(|| {
        let mut touch_capable = true;

        apply_command_to(
            &mut snapshot,
            &serde_json::to_string(&WireCommand {
                key: key.clone(),
                index: 0,
                number: 0,
                op: WireOp::StartCapture,
                payload: serde_json::Value::Null,
            })
            .unwrap(),
            CommandVault {
                capture: &mut capture,
                keyboards: &mut test_keyboards(),
                touch_capable: &mut touch_capable,
                gamepads: &mut gamepads,
                system_locale: &mut None,
                pad_order: &mut order.clone(),
            },
        )
        .expect("capture starts")
    });
    assert!(started.capture.is_some(), "device capture pending");
    let (_, consumed) = with_test_deps(|| {
        apply_hardware_key(
            96,
            Some("live-b"),
            true,
            &mut snapshot,
            &mut capture,
            Projection {
                keyboards: &test_keyboards(),
                touch_capable: true,
                gamepads: &live,
                pad_order: &order,
                i18n: sys_display(AppLanguage::SystemDefault),
            },
        )
        .expect("pad capture applies")
    });
    assert!(consumed, "live pad's own press is consumed");
    let systems = &snapshot.shared.input.systems;
    let bound: Vec<String> = systems
        .values()
        .flat_map(|settings| settings.pad_bindings.iter())
        .filter(|(_, entries)| !entries.is_empty())
        .map(|(device, _)| device.clone())
        .collect();
    assert_eq!(
        bound,
        vec!["live-b".to_string()],
        "override lands on pad B, not live position 0"
    );
}

#[test]
fn pad_mapping_screens_hide_dpad_rows() {
    // The hat stays fixed (its switch rides the pad screen), so
    // per-pad mapping never offers dpad rows: face buttons keep
    // capture rows, Up/Down/Left/Right do not.
    let (mut snapshot, _) = test_payload();
    assign_pad_a(&mut snapshot);
    let pads = two_pads();
    let payload = pad_payload(&snapshot, &pads);
    let section = payload
        .sections
        .iter()
        .find(|section| section.id == "pad.a")
        .expect("pad.a screen exists while connected");
    let labels: Vec<&str> = section
        .rows
        .iter()
        .filter(|row| row.kind == RowKind::Capture)
        .map(|row| row.label.as_str())
        .collect();
    assert!(!labels.is_empty(), "face buttons keep mapping rows");
    for dpad in ["Up", "Down", "Left", "Right"] {
        assert!(
            !labels.contains(&dpad),
            "no dpad remap row for {dpad} on pad screens"
        );
    }
}

fn pad_payload(snapshot: &SettingsSnapshot, pads: &[GamepadInfo]) -> ViewPayload {
    pad_payload_ordered(snapshot, pads, &order_of(pads))
}

fn pad_payload_ordered(
    snapshot: &SettingsSnapshot,
    pads: &[GamepadInfo],
    order: &[String],
) -> ViewPayload {
    with_test_deps(|| {
        open_payload(snapshot, &test_keyboards(), true, pads, order, None)
            .expect("open payload builds")
    })
}

#[test]
fn pad_mapping_capture_lands_override_from_own_pad() {
    use nerust_input_traits::StandardButton;
    let (mut snapshot, _) = test_payload();
    assign_pad_a(&mut snapshot);
    let pads = two_pads();
    let payload = pad_payload(&snapshot, &pads);
    let (key, _) = first_pad_mapping_row(&payload);
    // Slot, deadzone, and hat rows share the screen with mapping.
    for probe in ["pad.a.slot", "pad.a.deadzone", "pad.a.dpad"] {
        assert!(
            payload
                .sections
                .iter()
                .flat_map(|section| &section.rows)
                .any(|row| row.key == probe),
            "{probe} rides the pad screen"
        );
    }
    let mut capture: CaptureSlot = None;
    let started = set_with_pads_capture(&mut snapshot, &pads, &mut capture, &key);
    assert!(started.capture.is_some(), "pad mapping capture pending");
    // BUTTON_A (96) from pad 0 lands South in that pad's overrides.
    let (out, consumed) = with_test_deps(|| {
        apply_hardware_key(
            96,
            Some("a"),
            true,
            &mut snapshot,
            &mut capture,
            Projection {
                keyboards: &test_keyboards(),
                touch_capable: true,
                gamepads: &pads,
                pad_order: &order_of(&pads),
                i18n: sys_display(AppLanguage::SystemDefault),
            },
        )
        .expect("pad capture applies")
    });
    assert!(consumed, "own-pad press is consumed");
    assert!(capture.is_none(), "capture closes after one button");
    let overrides: Vec<_> = snapshot
        .shared
        .input
        .systems
        .values()
        .flat_map(|settings| settings.pad_bindings.values())
        .flat_map(|entries| entries.iter())
        .collect();
    assert_eq!(overrides.len(), 1, "one override stored on the pad");
    assert_eq!(
        overrides[0].button,
        StandardButton::South,
        "keycode 96 lands South"
    );
    // The row now shows the override, not the standard default.
    let refreshed = pad_payload(&snapshot, &pads);
    let row = refreshed
        .sections
        .iter()
        .flat_map(|section| &section.rows)
        .find(|row| row.key == key)
        .expect("mapping row persists");
    assert_eq!(row.text, "B", "face buttons show the Nintendo cap");
    let _ = out;
}

/// StartCapture on a pad mapping row, threading pads and capture through.
/// One command through the vault with pads connected: radio and per-device
/// rows only exist while their pad stays connected. `capture` threads
/// through for capture ops; `&mut None` callers pass a fresh slot.
fn run_with_pads(
    snapshot: &mut SettingsSnapshot,
    pads: &[GamepadInfo],
    capture: &mut CaptureSlot,
    key: &str,
    op: WireOp,
    index: usize,
    number: i64,
) -> ViewPayload {
    with_test_deps(|| {
        let mut touch_capable = true;

        let command_json = serde_json::to_string(&WireCommand {
            key: key.to_string(),
            index,
            number,
            op,
            payload: serde_json::Value::Null,
        })
        .unwrap();
        let mut keyboards = test_keyboards();
        let mut gamepads = pads.to_vec();
        let order = order_of(pads);
        apply_command_to(
            snapshot,
            &command_json,
            CommandVault {
                capture,
                keyboards: &mut keyboards,
                touch_capable: &mut touch_capable,
                gamepads: &mut gamepads,
                system_locale: &mut None,
                pad_order: &mut order.clone(),
            },
        )
        .unwrap_or_else(|error| panic!("command failed: {error}"))
    })
}

fn set_with_pads_capture(
    snapshot: &mut SettingsSnapshot,
    pads: &[GamepadInfo],
    capture: &mut CaptureSlot,
    key: &str,
) -> ViewPayload {
    run_with_pads(snapshot, pads, capture, key, WireOp::StartCapture, 0, 0)
}

/// Screen-reset press: reset rows take `ResetSection`, never `Set`.
fn reset_screen(snapshot: &mut SettingsSnapshot, pads: &[GamepadInfo], key: &str) {
    let command_json = serde_json::to_string(&WireCommand {
        key: key.to_string(),
        index: 0,
        number: 0,
        op: WireOp::ResetSection,
        payload: serde_json::Value::Null,
    })
    .unwrap();
    with_test_deps(|| {
        let mut touch_capable = true;

        let mut keyboards = test_keyboards();
        let mut gamepads = pads.to_vec();
        let order = order_of(&gamepads);
        apply_command_to(
            snapshot,
            &command_json,
            CommandVault {
                capture: &mut None,
                keyboards: &mut keyboards,
                touch_capable: &mut touch_capable,
                gamepads: &mut gamepads,
                system_locale: &mut None,
                pad_order: &mut order.clone(),
            },
        )
        .unwrap_or_else(|error| panic!("reset failed: {error}"))
    });
}

/// Screen-reset press that must fail: dead scopes fail loud instead of
/// silently succeeding, so the error text is the assertion.
fn reset_screen_err(snapshot: &mut SettingsSnapshot, pads: &[GamepadInfo], key: &str) -> String {
    let command_json = serde_json::to_string(&WireCommand {
        key: key.to_string(),
        index: 0,
        number: 0,
        op: WireOp::ResetSection,
        payload: serde_json::Value::Null,
    })
    .unwrap();
    with_test_deps(|| {
        let mut touch_capable = true;

        let mut keyboards = test_keyboards();
        let mut gamepads = pads.to_vec();
        let order = order_of(&gamepads);
        apply_command_to(
            snapshot,
            &command_json,
            CommandVault {
                capture: &mut None,
                keyboards: &mut keyboards,
                touch_capable: &mut touch_capable,
                gamepads: &mut gamepads,
                system_locale: &mut None,
                pad_order: &mut order.clone(),
            },
        )
        .err()
        .unwrap_or_else(|| panic!("{key} unexpectedly succeeded"))
    })
}

#[test]
fn pad_mapping_capture_ignores_other_pads_and_keys() {
    let (mut snapshot, _) = test_payload();
    assign_pad_a(&mut snapshot);
    let pads = two_pads();
    let payload = pad_payload(&snapshot, &pads);
    let (key, _) = first_pad_mapping_row(&payload);
    let mut capture: CaptureSlot = None;
    set_with_pads_capture(&mut snapshot, &pads, &mut capture, &key);
    assert!(capture.is_some(), "pad mapping capture pending");
    // Pad b's button must not land on pad a's row.
    let (_, consumed_other) = with_test_deps(|| {
        apply_hardware_key(
            97,
            Some("b"),
            true,
            &mut snapshot,
            &mut capture,
            Projection {
                keyboards: &test_keyboards(),
                touch_capable: true,
                gamepads: &pads,
                pad_order: &order_of(&pads),
                i18n: sys_display(AppLanguage::SystemDefault),
            },
        )
        .expect("probe applies")
    });
    assert!(!consumed_other, "other-pad press is not consumed");
    assert!(capture.is_some(), "capture stays pending");
    // Keyboard keys never land on pad rows either.
    let (_, consumed_key) = with_test_deps(|| {
        apply_hardware_key(
            29,
            None,
            true,
            &mut snapshot,
            &mut capture,
            Projection {
                keyboards: &test_keyboards(),
                touch_capable: true,
                gamepads: &pads,
                pad_order: &order_of(&pads),
                i18n: sys_display(AppLanguage::SystemDefault),
            },
        )
        .expect("probe applies")
    });
    assert!(!consumed_key, "keyboard key is not consumed");
    assert!(capture.is_some(), "capture stays pending");
    // The row still shows the standard default, and nothing stored.
    assert!(
        snapshot
            .shared
            .input
            .systems
            .values()
            .all(|settings| settings
                .pad_bindings
                .values()
                .all(|entries| entries.is_empty())),
        "ignored presses store nothing"
    );
}

#[test]
fn pad_mapping_clear_resets_override_to_default() {
    let (mut snapshot, _) = test_payload();
    assign_pad_a(&mut snapshot);
    let pads = two_pads();
    let payload = pad_payload(&snapshot, &pads);
    let (key, _) = first_pad_mapping_row(&payload);
    // Seed an override first.
    let mut capture: CaptureSlot = None;
    set_with_pads_capture(&mut snapshot, &pads, &mut capture, &key);
    with_test_deps(|| {
        apply_hardware_key(
            96,
            Some("a"),
            true,
            &mut snapshot,
            &mut capture,
            Projection {
                keyboards: &test_keyboards(),
                touch_capable: true,
                gamepads: &pads,
                pad_order: &order_of(&pads),
                i18n: sys_display(AppLanguage::SystemDefault),
            },
        )
        .expect("pad capture applies")
    });
    assert!(
        snapshot.shared.input.systems.values().any(|settings| {
            settings
                .pad_bindings
                .values()
                .any(|entries| !entries.is_empty())
        }),
        "override seeded"
    );
    // Clear removes the override; the row falls back to the default.
    let cleared = set_with_pads_clear(&mut snapshot, &pads, &key);
    assert!(
        snapshot
            .shared
            .input
            .systems
            .values()
            .all(|settings| settings
                .pad_bindings
                .values()
                .all(|entries| entries.is_empty())),
        "clear drops the override"
    );
    let row = cleared
        .sections
        .iter()
        .flat_map(|section| &section.rows)
        .find(|row| row.key == key)
        .expect("mapping row persists");
    assert!(!row.text.is_empty(), "row falls back to a label");
}

/// ClearBinding on a pad mapping row.
fn set_with_pads_clear(
    snapshot: &mut SettingsSnapshot,
    pads: &[GamepadInfo],
    key: &str,
) -> ViewPayload {
    run_with_pads(snapshot, pads, &mut None, key, WireOp::ClearBinding, 0, 0)
}

#[test]
fn pad_mapping_conflict_surfaces_once_through_issues() {
    // One button driving two controls surfaces through the payload
    // issues (save-blocking validation), never as duplicate rows:
    // the capture payload already carries the conflict.
    let (mut snapshot, _) = test_payload();
    assign_pad_a(&mut snapshot);
    let pads = two_pads();
    let payload = pad_payload(&snapshot, &pads);
    // Two mapping rows on the same pad screen: override both to South.
    let keys: Vec<String> = payload
        .sections
        .iter()
        .find(|section| section.id == "pad.a")
        .expect("pad.a screen exists")
        .rows
        .iter()
        .filter(|row| row.kind == RowKind::Capture)
        .take(2)
        .map(|row| row.key.clone())
        .collect();
    assert_eq!(keys.len(), 2, "pad screen lists mapping rows");
    let mut second_out = None;
    for (n, key) in keys.iter().enumerate() {
        let mut capture: CaptureSlot = None;
        set_with_pads_capture(&mut snapshot, &pads, &mut capture, key);
        let (out, _) = with_test_deps(|| {
            apply_hardware_key(
                96,
                Some("a"),
                true,
                &mut snapshot,
                &mut capture,
                Projection {
                    keyboards: &test_keyboards(),
                    touch_capable: true,
                    gamepads: &pads,
                    pad_order: &order_of(&pads),
                    i18n: sys_display(AppLanguage::SystemDefault),
                },
            )
            .expect("pad capture applies")
        });
        if n == 1 {
            second_out = out;
        }
    }
    let out = second_out.expect("second capture projects");
    assert!(
        out.issues.iter().any(|issue| issue.contains('B')),
        "issue names the double-mapped button: {:?}",
        out.issues
    );
    let conflicted = pad_payload(&snapshot, &pads);
    let section = conflicted
        .sections
        .iter()
        .find(|section| section.id == "pad.a")
        .expect("pad.a screen exists");
    assert!(
        section
            .rows
            .iter()
            .all(|row| !row.key.contains(".conflict.")),
        "no duplicate conflict rows next to the capture rows"
    );
}

#[test]
fn double_mapping_surfaces_issue_in_the_capture_payload() {
    // Conflicts block submit, so the waiter must see them at capture
    // time, not only at save: the capture payload already carries issues.
    let (mut snapshot, _) = test_payload();
    assign_pad_a(&mut snapshot);
    let pads = two_pads();
    let payload = pad_payload(&snapshot, &pads);
    let keys: Vec<String> = payload
        .sections
        .iter()
        .find(|section| section.id == "pad.a")
        .expect("pad.a screen exists")
        .rows
        .iter()
        .filter(|row| row.kind == RowKind::Capture)
        .take(2)
        .map(|row| row.key.clone())
        .collect();
    assert_eq!(keys.len(), 2, "pad screen lists mapping rows");
    let mut second_out = None;
    for (n, key) in keys.iter().enumerate() {
        let mut capture: CaptureSlot = None;
        set_with_pads_capture(&mut snapshot, &pads, &mut capture, key);
        let (out, _) = with_test_deps(|| {
            apply_hardware_key(
                96,
                Some("a"),
                true,
                &mut snapshot,
                &mut capture,
                Projection {
                    keyboards: &test_keyboards(),
                    touch_capable: true,
                    gamepads: &pads,
                    pad_order: &order_of(&pads),
                    i18n: sys_display(AppLanguage::SystemDefault),
                },
            )
            .expect("pad capture applies")
        });
        if n == 1 {
            second_out = out;
        }
    }
    let out = second_out.expect("second capture projects");
    assert!(
        !out.issues.is_empty(),
        "conflict surfaces immediately, not only at save"
    );
    assert!(
        out.issues.iter().any(|issue| issue.contains('B')),
        "issue names the double-mapped button: {:?}",
        out.issues
    );
}

#[test]
fn pad_conflict_names_resolve_through_the_vault() {
    // UUID-hex keys never leak into messages: the vault display name
    // resolves at format time, unknown devices fall back to the key.
    let (mut snapshot, _) = test_payload();
    assign_pad_a(&mut snapshot);
    snapshot
        .shared
        .input
        .gamepad
        .pad_names
        .insert("a".to_string(), "Pad A Display".to_string());
    let pads = two_pads();
    let payload = pad_payload(&snapshot, &pads);
    let keys: Vec<String> = payload
        .sections
        .iter()
        .find(|section| section.id == "pad.a")
        .expect("pad.a screen exists")
        .rows
        .iter()
        .filter(|row| row.kind == RowKind::Capture)
        .take(2)
        .map(|row| row.key.clone())
        .collect();
    let mut second_out = None;
    for (n, key) in keys.iter().enumerate() {
        let mut capture: CaptureSlot = None;
        set_with_pads_capture(&mut snapshot, &pads, &mut capture, key);
        let (out, _) = with_test_deps(|| {
            apply_hardware_key(
                96,
                Some("a"),
                true,
                &mut snapshot,
                &mut capture,
                Projection {
                    keyboards: &test_keyboards(),
                    touch_capable: true,
                    gamepads: &pads,
                    pad_order: &order_of(&pads),
                    i18n: sys_display(AppLanguage::SystemDefault),
                },
            )
            .expect("pad capture applies")
        });
        if n == 1 {
            second_out = out;
        }
    }
    let out = second_out.expect("second capture projects");
    assert!(
        out.issues
            .iter()
            .any(|issue| issue.starts_with("Pad A Display:")),
        "issue names the vault display name, not the key: {:?}",
        out.issues
    );
}

#[test]
fn pad_capture_prompt_stays_minimal() {
    let (mut snapshot, _) = test_payload();
    assign_pad_a(&mut snapshot);
    let pads = two_pads();
    let payload = pad_payload(&snapshot, &pads);
    let (key, _) = first_pad_mapping_row(&payload);
    let mut capture: CaptureSlot = None;
    set_with_pads_capture(&mut snapshot, &pads, &mut capture, &key);
    let (_, prompt) = capture.expect("capture pending");
    assert!(
        !prompt.contains("LT")
            && !prompt.contains("trigger")
            && !prompt.contains("トリガー")
            && !prompt.contains("半押し"),
        "pad prompt stays minimal: {prompt}"
    );
}

#[test]
fn game_row_capture_without_keyboard_names_dpad_only() {
    // Pad-only terminal: game rows take keyboard keys, but only the
    // dpad twin lands. The prompt must say so instead of inviting a
    // press that stays pending.
    let (mut snapshot, _) = test_payload();
    let pads = two_pads();
    let payload = with_test_deps(|| {
        open_payload(&snapshot, &[], true, &pads, &order_of(&pads), None)
            .expect("open payload builds")
    });
    let key = payload
        .sections
        .iter()
        .find(|section| section.id.starts_with("keys."))
        .and_then(|section| {
            section
                .rows
                .iter()
                .find(|row| row.kind == RowKind::Capture)
                .map(|row| row.key.clone())
        })
        .expect("keys screen lists mapping rows");
    let mut capture: CaptureSlot = None;
    let command_json = serde_json::to_string(&WireCommand {
        key: key.clone(),
        index: 0,
        number: 0,
        op: WireOp::StartCapture,
        payload: serde_json::Value::Null,
    })
    .unwrap();
    let mut gamepads = pads;
    let order = order_of(&gamepads);
    with_test_deps(|| {
        let mut touch_capable = true;

        apply_command_to(
            &mut snapshot,
            &command_json,
            CommandVault {
                capture: &mut capture,
                keyboards: &mut Vec::new(),
                touch_capable: &mut touch_capable,
                gamepads: &mut gamepads,
                system_locale: &mut None,
                pad_order: &mut order.clone(),
            },
        )
        .expect("pad-only game capture starts")
    });
    let (_, prompt) = capture.expect("capture pending");
    assert!(
        prompt.contains("D-pad") || prompt.contains("dpad") || prompt.contains("十字キー"),
        "pad-only game rows name the dpad: {prompt}"
    );
}

#[test]
fn keys_reset_keeps_pad_overrides() {
    // Each reset covers exactly the rows on its own screen: the keys
    // screen lists keyboard bindings only, so its reset clears those
    // overrides and leaves the pad screens' overrides alone.
    let (mut snapshot, _) = test_payload();
    assign_pad_a(&mut snapshot);
    let pads = two_pads();
    // Keyboard override on the first keys screen.
    let keyed = pad_payload(&snapshot, &pads);
    let (system, key) = keyed
        .sections
        .iter()
        .find(|section| section.id.starts_with("keys."))
        .and_then(|section| {
            section
                .rows
                .iter()
                .find(|row| row.kind == RowKind::Capture)
                .map(|row| {
                    (
                        section.id.trim_start_matches("keys.").to_string(),
                        row.key.clone(),
                    )
                })
        })
        .expect("keys screen lists mapping rows");
    let mut capture: CaptureSlot = None;
    run_with_pads(
        &mut snapshot,
        &[],
        &mut capture,
        &key,
        WireOp::StartCapture,
        0,
        0,
    );
    let keyboards = test_keyboards();
    with_test_deps(|| {
        apply_hardware_key(
            29,
            None,
            true,
            &mut snapshot,
            &mut capture,
            Projection {
                keyboards: &keyboards,
                touch_capable: true,
                gamepads: &[],
                pad_order: &[],
                i18n: sys_display(AppLanguage::SystemDefault),
            },
        )
        .expect("key capture applies")
    });
    assert!(
        snapshot
            .shared
            .input
            .systems
            .values()
            .any(|settings| settings
                .keyboard_profiles
                .values()
                .any(|profile| !profile.bindings.is_empty())),
        "keyboard override stored"
    );
    // Pad override on the first pad screen.
    let padded = pad_payload(&snapshot, &pads);
    let (pad_key, _) = first_pad_mapping_row(&padded);
    let mut pad_capture: CaptureSlot = None;
    set_with_pads_capture(&mut snapshot, &pads, &mut pad_capture, &pad_key);
    with_test_deps(|| {
        apply_hardware_key(
            96,
            Some("a"),
            true,
            &mut snapshot,
            &mut pad_capture,
            Projection {
                keyboards: &keyboards,
                touch_capable: true,
                gamepads: &pads,
                pad_order: &order_of(&pads),
                i18n: sys_display(AppLanguage::SystemDefault),
            },
        )
        .expect("pad capture applies")
    });
    let pads_before: Vec<_> = snapshot
        .shared
        .input
        .systems
        .values()
        .map(|settings| settings.pad_bindings.clone())
        .collect();
    assert!(
        pads_before
            .iter()
            .any(|bindings| bindings.values().any(|entries| !entries.is_empty())),
        "pad override stored to protect"
    );
    reset_screen(&mut snapshot, &pads, &format!("reset.keys.{system}"));
    assert!(
        snapshot
            .shared
            .input
            .systems
            .values()
            .all(|settings| settings
                .keyboard_profiles
                .values()
                .all(|profile| profile.bindings.is_empty())),
        "keys reset clears keyboard overrides"
    );
    let pads_after: Vec<_> = snapshot
        .shared
        .input
        .systems
        .values()
        .map(|settings| settings.pad_bindings.clone())
        .collect();
    assert_eq!(
        pads_before, pads_after,
        "keys reset never wipes pad overrides"
    );
}

#[test]
fn assigned_slot_row_reads_its_assignment() {
    // The slot row answers "whose pad" as a plain readout: the Devices
    // gear is the single path into pad screens, so the graph stays a
    // tree (Back returns). Parked pads keep the same shape with empty
    // state.
    let (mut snapshot, _) = test_payload();
    let pads = two_pads();
    // Explicitly assign: defaults park everything now.
    assign_pad_a(&mut snapshot);
    let payload = pad_payload(&snapshot, &pads);
    let slot = payload
        .sections
        .iter()
        .find(|section| section.id == "pad.a")
        .and_then(|section| section.rows.iter().find(|row| row.key == "pad.a.slot"))
        .expect("pad.a slot row exists");
    assert_eq!(slot.kind, RowKind::Info, "assigned slot stays put");
    assert_eq!(slot.label, "Player 1", "slot names its player");
    assert_eq!(slot.text, "Pad A", "slot confirms whose screen this is");
    // Parking the pad keeps the row as a readout with empty state.
    set_with_pads(&mut snapshot, &pads, "devices.p1.gamepad", 0, 0);
    let parked = pad_payload(&snapshot, &pads);
    let slot = parked
        .sections
        .iter()
        .find(|section| section.id == "pad.a")
        .and_then(|section| section.rows.iter().find(|row| row.key == "pad.a.slot"))
        .expect("parked slot row exists");
    assert_eq!(slot.kind, RowKind::Info, "parked slot stays put");
    assert_eq!(slot.text, "Not assigned", "parked slot reads empty");
}

#[test]
fn slot_rows_carry_their_system_name() {
    // Every machine names its slots "Player 1" (NES adds "Player 2"), so a
    // bare slot label repeats as the choice detail title across NES/GBC/GBA.
    // The detail shows the row label as its title with only the screen kind
    // beneath, so the label itself must name the machine.
    let (_, payload) = test_payload();
    let mut titles = Vec::new();
    for system in ["nes", "gbc", "gba"] {
        let section = payload
            .sections
            .iter()
            .find(|section| section.id == format!("input.{system}"))
            .unwrap_or_else(|| panic!("input.{system} screen exists"));
        let labels: Vec<_> = section
            .rows
            .iter()
            .filter(|row| row.kind == RowKind::Choice && row.key.contains(".slot."))
            .map(|row| row.label.clone())
            .collect();
        assert!(!labels.is_empty(), "input.{system} lists its slots");
        for label in &labels {
            assert_ne!(*label, "Player 1", "slot rows never stand bare");
            assert_ne!(*label, "Player 2", "slot rows never stand bare");
            titles.push(label.clone());
        }
    }
    let unique: std::collections::HashSet<_> = titles.iter().collect();
    assert_eq!(
        unique.len(),
        titles.len(),
        "slot titles differ per machine: {titles:?}"
    );
}

#[test]
fn controllers_hub_carries_no_reset_and_detail_covers_overlay() {
    // Pure navigation hub like player/about: every overlay row lives on
    // controls.overlay_detail, so the hub needs no reset and one detail
    // reset covers the whole overlay feature.
    let (mut snapshot, payload) = test_payload();
    let controllers = payload
        .sections
        .iter()
        .find(|section| section.id == "controllers")
        .expect("controllers hub exists");
    assert!(
        controllers
            .rows
            .iter()
            .all(|row| row.kind != RowKind::Button),
        "hub holds navigation only, no reset"
    );
    for key in [
        "controls.overlay_visibility",
        "controls.overlay_haptics",
        "controls.overlay_opacity",
        "controls.overlay_scale",
        "controls.overlay_vertical_offset",
    ] {
        row(&payload, key);
    }
    set(&mut snapshot, "controls.overlay_visibility", 0, 0);
    set(&mut snapshot, "controls.overlay_haptics", 0, 0);
    set(&mut snapshot, "controls.overlay_opacity", 0, 10);
    reset_screen(&mut snapshot, &[], "reset.controls.overlay_detail");
    assert_eq!(
        snapshot.local.touch_overlay,
        nerust_settings_core::model::local::TouchOverlaySettings::default(),
        "one reset covers the whole overlay feature"
    );
}

#[test]
fn unknown_command_keys_fail_loud() {
    // The generic unknown fallthrough guards the fail-loud contract: a
    // tampered client never no-ops silently. Any never-issued key covers
    // it; no removed screen is pinned here.
    let (mut snapshot, _) = test_payload();
    let command_json = serde_json::to_string(&WireCommand {
        key: "controls.never_issued".to_string(),
        index: 0,
        number: 0,
        op: WireOp::Set,
        payload: serde_json::Value::Null,
    })
    .unwrap();
    with_test_deps(|| {
        let mut touch_capable = true;

        let error = apply_command_to(
            &mut snapshot,
            &command_json,
            CommandVault {
                capture: &mut None,
                keyboards: &mut test_keyboards(),
                touch_capable: &mut touch_capable,
                gamepads: &mut Vec::new(),
                system_locale: &mut None,
                pad_order: &mut Vec::new(),
            },
        )
        .expect_err("unknown key fails loud instead of no-op");
        assert!(error.contains("unknown"), "fails as unknown: {error}");
    });
}

#[test]
fn stateless_hub_reset_is_a_noop() {
    // Navigation-only screens (player/type pickers) carry no editable
    // state: resetting them succeeds while changing nothing, exactly like
    // the old per-row replay that skipped their rows. The controllers hub
    // has no reset row at all, so its scope fails loud instead of
    // silently succeeding.
    let (mut snapshot, _) = test_payload();
    let pristine = snapshot.clone();
    reset_screen(&mut snapshot, &[], "reset.about");
    assert_eq!(
        snapshot.local.touch_overlay, pristine.local.touch_overlay,
        "hub reset touches no overlay state"
    );
    assert_eq!(
        snapshot.app_state.port_devices, pristine.app_state.port_devices,
        "hub reset touches no device state"
    );
    let err = reset_screen_err(&mut snapshot, &[], "reset.controllers");
    assert!(
        err.contains("unknown reset scope"),
        "dead hub scope fails loud: {err}"
    );
}

#[test]
fn devices_screen_gears_into_pad_screens() {
    let (snapshot, _) = test_payload();
    let pads = two_pads();
    let payload = with_test_deps(|| {
        let json = open_payload(
            &snapshot,
            &test_keyboards(),
            true,
            &pads,
            &order_of(&pads),
            None,
        )
        .expect("open payload builds");
        let payload: ViewPayload = json;
        payload
    });
    // Radio still assigns; gears open the pad's own screen.
    let devices = payload
        .sections
        .iter()
        .find(|section| section.id == "devices.p1")
        .expect("devices screen exists");
    assert!(
        devices
            .rows
            .iter()
            .any(|row| row.key == "devices.p1.gamepad"),
        "radio assigns the pad"
    );
    let gear = devices
        .rows
        .iter()
        .find(|row| row.key == "devices.p1.pad.a")
        .expect("gear into pad a exists");
    assert_eq!(gear.target, "pad.a");
    assert!(
        payload.sections.iter().any(|section| section.id == "pad.a"),
        "pad screen exists while connected"
    );
}

#[test]
fn choice_command_updates_language_and_system_field() {
    let (mut snapshot, payload) = test_payload();
    let language_row = row(&payload, "general.language");
    let japanese = language_row
        .choices
        .iter()
        .position(|choice| choice.value == serde_json::json!("japanese"))
        .expect("japanese choice exists");
    let next = set(&mut snapshot, "general.language", japanese, 0);
    assert_eq!(snapshot.shared.general.language, AppLanguage::Japanese);

    let filter_row = row(&next, "system.nes.video.filter");
    let rgb = filter_row
        .choices
        .iter()
        .position(|choice| choice.value == serde_json::json!("ntsc_rgb"))
        .expect("ntsc_rgb choice exists");
    let _filter = set(&mut snapshot, "system.nes.video.filter", rgb, 0);
    let nes = snapshot
        .shared
        .systems
        .get(NesFactory.system_id().as_ref())
        .map(|settings| settings.downcast_ref::<NesSettings>().unwrap().video.filter)
        .unwrap();
    assert_eq!(nes, NesVideoFilter::NtscRgb);
}

#[test]
fn unknown_keys_and_indices_fail_without_mutation() {
    let (mut snapshot, _) = test_payload();
    let before = snapshot.clone();
    with_test_deps(|| {
        let mut touch_capable = true;

        let bad_key = serde_json::to_string(&WireCommand {
            key: "nope.missing".to_string(),
            index: 0,
            number: 0,
            op: WireOp::Set,
            payload: serde_json::Value::Null,
        })
        .unwrap();
        assert!(
            apply_command_to(
                &mut snapshot,
                &bad_key,
                CommandVault {
                    capture: &mut None,
                    keyboards: &mut test_keyboards(),
                    touch_capable: &mut touch_capable,
                    gamepads: &mut Vec::new(),
                    system_locale: &mut None,
                    pad_order: &mut Vec::new()
                },
            )
            .is_err()
        );

        let bad_index = serde_json::to_string(&WireCommand {
            key: "audio.sample_rate".to_string(),
            index: 99,
            number: 0,
            op: WireOp::Set,
            payload: serde_json::Value::Null,
        })
        .unwrap();
        assert!(
            apply_command_to(
                &mut snapshot,
                &bad_index,
                CommandVault {
                    capture: &mut None,
                    keyboards: &mut test_keyboards(),
                    touch_capable: &mut touch_capable,
                    gamepads: &mut Vec::new(),
                    system_locale: &mut None,
                    pad_order: &mut Vec::new()
                },
            )
            .is_err()
        );

        // Unknown wire ops fail at the parse boundary (the op enum is
        // exhaustive, so dispatch itself cannot see them).
        let bad_op =
            r#"{"key":"audio.volume","index":0,"number":42,"op":"frobnicate","payload":null}"#;
        assert!(
            apply_command_to(
                &mut snapshot,
                bad_op,
                CommandVault {
                    capture: &mut None,
                    keyboards: &mut test_keyboards(),
                    touch_capable: &mut touch_capable,
                    gamepads: &mut Vec::new(),
                    system_locale: &mut None,
                    pad_order: &mut Vec::new()
                },
            )
            .is_err()
        );

        let bad_port = serde_json::to_string(&WireCommand {
            key: "devices.evil.kbd:builtin".to_string(),
            index: 1,
            number: 0,
            op: WireOp::Set,
            payload: serde_json::Value::Null,
        })
        .unwrap();
        assert!(
            apply_command_to(
                &mut snapshot,
                &bad_port,
                CommandVault {
                    capture: &mut None,
                    keyboards: &mut test_keyboards(),
                    touch_capable: &mut touch_capable,
                    gamepads: &mut Vec::new(),
                    system_locale: &mut None,
                    pad_order: &mut Vec::new()
                },
            )
            .is_err(),
            "unknown ports never persist"
        );

        let bad_scope = serde_json::to_string(&WireCommand {
            key: "reset.evil".to_string(),
            index: 0,
            number: 0,
            op: WireOp::ResetSection,
            payload: serde_json::Value::Null,
        })
        .unwrap();
        assert!(
            apply_command_to(
                &mut snapshot,
                &bad_scope,
                CommandVault {
                    capture: &mut None,
                    keyboards: &mut test_keyboards(),
                    touch_capable: &mut touch_capable,
                    gamepads: &mut Vec::new(),
                    system_locale: &mut None,
                    pad_order: &mut Vec::new()
                },
            )
            .is_err(),
            "unknown reset scopes never no-op silently"
        );
    });
    assert_eq!(snapshot, before);
}

#[test]
fn finish_rejects_conflicting_bindings() {
    // `finish` gates on the shared validator: an invalid draft fails.
    // Install the process-wide deps explicitly: `finish_snapshot` reads
    // them instead of taking per-call copies, so this test must not
    // rely on another test's installation.
    with_test_deps(|| {
        let mut snapshot = default_snapshot();
        snapshot.local.audio.master_volume_percent = 100;
        assert!(finish_snapshot(&snapshot, None).is_ok());
        snapshot.local.audio.latency_ms = 5;
        assert!(finish_snapshot(&snapshot, None).is_err());
    });
}

#[test]
fn pad_screens_scope_mapping_rows_to_the_assigned_player() {
    // Pad A drives player 1, pad B player 2 (both assigned up front:
    // defaults park everything).
    let (mut snapshot, _) = test_payload();
    for (device, port) in [("a", 0), ("b", 1)] {
        snapshot
            .shared
            .input
            .gamepad
            .pad_ports
            .entry(device.to_string())
            .or_default()
            .slot = Some(port);
    }
    let payload = pad_payload(&snapshot, &two_pads());
    let pad1 = payload
        .sections
        .iter()
        .find(|section| section.id == "pad.a")
        .expect("pad.a screen exists");
    assert!(
        pad1.rows
            .iter()
            .any(|row| row.key.contains("player1") && row.kind == RowKind::Capture),
        "own player rows stay"
    );
    assert!(
        !pad1.rows.iter().any(|row| row.key.contains("player2")),
        "player-2 attachments never ride player-1's pad"
    );
    let pad2 = payload
        .sections
        .iter()
        .find(|section| section.id == "pad.b")
        .expect("pad.b screen exists");
    assert!(
        pad2.rows
            .iter()
            .any(|row| row.key.contains("player2") && row.kind == RowKind::Capture),
        "player-2 rows stay on player-2's pad"
    );
    assert!(
        !pad2.rows.iter().any(|row| row.key.contains("player1")),
        "player-1 defaults must not pose as this pad's mapping"
    );
}

#[test]
fn pad_screen_drops_single_attachment_headers() {
    // Rows scope to this pad's own slot, so each machine carries exactly
    // one attachment: the machine header stays, the per-machine player
    // sub-header names nothing new and goes.
    let (mut snapshot, _) = test_payload();
    assign_pad_a(&mut snapshot);
    let payload = pad_payload(&snapshot, &two_pads());
    let pad1 = payload
        .sections
        .iter()
        .find(|section| section.id == "pad.a")
        .expect("pad.a screen exists");
    let headers: Vec<&str> = pad1
        .rows
        .iter()
        .filter(|row| row.kind == RowKind::Header)
        .map(|row| row.label.as_str())
        .collect();
    assert_eq!(
        headers,
        ["NES", "Game Boy Color", "Game Boy Advance"],
        "machine headers stay, attachment sub-headers go: {headers:?}"
    );
}

#[test]
fn unassigned_pad_slot_row_names_category() {
    // Assigned rows read `Player 1` / pad name; unassigned rows name the
    // category (`Gamepad`) since the state already reads `Not assigned`.
    let (mut snapshot, _) = test_payload();
    snapshot
        .shared
        .input
        .gamepad
        .pad_ports
        .entry("a".to_string())
        .or_default()
        .slot = None;
    let payload = pad_payload(&snapshot, &two_pads());
    let row = row(&payload, "pad.a.slot");
    assert_eq!(row.label, "Gamepad", "unassigned slot names the category");
    assert_eq!(row.text, "Not assigned", "unassigned slot reads empty");
}

#[test]
fn disconnected_pad_restores_silently_without_a_second_row() {
    // No `.stale` row next to the radio: the radio already reads None
    // while the reservation persists, and reconnect restores it.
    let (mut snapshot, _) = test_payload();
    snapshot
        .shared
        .input
        .gamepad
        .pad_ports
        .entry("a".to_string())
        .or_default()
        .slot = Some(0);
    let payload = pad_payload(&snapshot, &[]);
    assert!(
        payload
            .sections
            .iter()
            .flat_map(|section| &section.rows)
            .all(|row| !row.key.contains(".gamepad.stale")),
        "no stale row repeats the radio"
    );
    assert_eq!(
        snapshot.shared.input.gamepad.pad_ports["a"].slot,
        Some(0),
        "the reservation itself persists for the reconnect"
    );
}

#[test]
fn shortcuts_empty_state_names_inputs_not_keyboards() {
    // No keyboards and no pads: the empty state names inputs in general,
    // since the screen serves both columns.
    let (_snapshot, payload) = test_payload_with_keyboards(&[]);
    let row = row(&payload, "controls.shortcuts.none");
    assert_eq!(row.label, "No input devices");
    assert_eq!(row.description, "Connect a keyboard or gamepad.");
}

#[test]
fn unassigned_pad_points_at_devices_instead_of_mapping_rows() {
    let (mut snapshot, _) = test_payload();
    snapshot
        .shared
        .input
        .gamepad
        .pad_ports
        .entry("a".to_string())
        .or_default()
        .slot = None;
    let payload = pad_payload(&snapshot, &two_pads());
    let pad1 = payload
        .sections
        .iter()
        .find(|section| section.id == "pad.a")
        .expect("pad.a screen exists");
    assert!(
        pad1.rows.iter().any(|row| row.key == "pad.a.unassigned"),
        "unassigned pad explains where to assign"
    );
    assert!(
        !pad1.rows.iter().any(|row| row.kind == RowKind::Capture),
        "parked pads collect no latent overrides"
    );
}

#[test]
fn devices_gears_stay_within_their_player() {
    // Pads A and B drive players 1 and 2 (assigned up front):
    // gears stay on their own player's screen.
    let (mut snapshot, _) = test_payload();
    for (device, port) in [("a", 0), ("b", 1)] {
        snapshot
            .shared
            .input
            .gamepad
            .pad_ports
            .entry(device.to_string())
            .or_default()
            .slot = Some(port);
    }
    let payload = pad_payload(&snapshot, &two_pads());
    let devices_p1 = payload
        .sections
        .iter()
        .find(|section| section.id == "devices.p1")
        .expect("devices.p1 exists");
    assert!(
        devices_p1
            .rows
            .iter()
            .any(|row| row.key == "devices.p1.pad.a"),
        "own pad keeps its gear"
    );
    assert!(
        !devices_p1
            .rows
            .iter()
            .any(|row| row.key == "devices.p1.pad.b"),
        "player-2's pad has no gear on player-1's screen"
    );
    let devices_p2 = payload
        .sections
        .iter()
        .find(|section| section.id == "devices.p2")
        .expect("devices.p2 exists");
    assert!(
        devices_p2
            .rows
            .iter()
            .any(|row| row.key == "devices.p2.pad.b"),
        "own pad keeps its gear"
    );
    assert!(
        !devices_p2
            .rows
            .iter()
            .any(|row| row.key == "devices.p2.pad.a"),
        "player-1's pad has no gear on player-2's screen"
    );
}

#[test]
fn unassigned_pad_gears_live_under_player_one() {
    // An unassigned pad gears in once, under player 1: the same pad never
    // gears in from two players at once.
    let (mut snapshot, _) = test_payload();
    snapshot
        .shared
        .input
        .gamepad
        .pad_ports
        .entry("b".to_string())
        .or_default()
        .slot = None;
    let payload = pad_payload(&snapshot, &two_pads());
    let devices_p1 = payload
        .sections
        .iter()
        .find(|section| section.id == "devices.p1")
        .expect("devices.p1 exists");
    assert!(
        devices_p1.rows.iter().any(|row| row.target == "pad.b"),
        "unassigned pad gears in from player 1"
    );
    let devices_p2 = payload
        .sections
        .iter()
        .find(|section| section.id == "devices.p2")
        .expect("devices.p2 exists");
    assert!(
        !devices_p2.rows.iter().any(|row| row.target == "pad.b"),
        "unassigned pad never gears in from player 2"
    );
}

#[test]
fn pad_rows_show_cap_prints_not_positions() {
    let (mut snapshot, _) = test_payload();
    assign_pad_a(&mut snapshot);
    let payload = pad_payload(&snapshot, &two_pads());
    for (key, want) in [
        ("pad.a.nes.nes.attachment.player1.nes.control.a", "B"),
        ("pad.a.nes.nes.attachment.player1.nes.control.b", "A"),
        (
            "pad.a.nes.nes.attachment.player1.nes.control.select",
            "Back",
        ),
    ] {
        assert_eq!(row(&payload, key).text, *want, "{key} shows its cap");
    }
}

#[test]
fn pad_rows_show_vendor_caps_per_pad() {
    // Same control, three vendors: Sony symbols, Nintendo letters,
    // unknown-vendor Xbox letters. Display order follows pad_order.
    // Nin and the unknown pad drive player 2 by explicit assignment
    // (defaults park everything); Sony drives player 1.
    let (mut snapshot, _) = test_payload();
    for (device, port) in [("sony", 0), ("nin", 1), ("other", 1)] {
        snapshot
            .shared
            .input
            .gamepad
            .pad_ports
            .entry(device.to_string())
            .or_default()
            .slot = Some(port);
    }
    let pads = vec![
        GamepadInfo {
            member: "pad:sony".to_string(),
            name: "Sony Pad".to_string(),
            vendor_id: Some(0x054C),
        },
        GamepadInfo {
            member: "pad:nin".to_string(),
            name: "Nintendo Pad".to_string(),
            vendor_id: Some(0x057E),
        },
        GamepadInfo {
            member: "pad:other".to_string(),
            name: "Unknown Pad".to_string(),
            vendor_id: None,
        },
    ];
    let payload = pad_payload(&snapshot, &pads);
    for (key, want) in [
        ("pad.sony.nes.nes.attachment.player1.nes.control.a", "×"),
        ("pad.nin.nes.nes.attachment.player2.nes.control.a", "B"),
        ("pad.other.nes.nes.attachment.player2.nes.control.a", "A"),
    ] {
        assert_eq!(row(&payload, key).text, *want, "{key} shows its vendor cap");
    }
}

#[test]
fn keycode_and_bridge_tables_agree_as_button_sets() {
    use nerust_input_traits::StandardButton;
    let mut bridge_buttons: Vec<StandardButton> = CONTROLLER_KEY_TABLE
        .iter()
        .map(|(_, button)| *button)
        .collect();
    bridge_buttons.sort();
    bridge_buttons.dedup();
    let mut keycode_buttons: Vec<StandardButton> =
        BUTTON_TABLE.iter().map(|(_, button)| *button).collect();
    keycode_buttons.sort();
    keycode_buttons.dedup();
    assert_eq!(bridge_buttons, keycode_buttons);
    // Both tables must cover the whole pad vocabulary (all 18
    // `StandardButton` variants): equality alone stays green if both
    // drop the same button together.
    assert_eq!(bridge_buttons.len(), 18);
}
