use std::sync::{Arc, atomic::Ordering::AcqRel};

use nerust_core_traits::{audio::AudioBackend, identity::SystemId};
use nerust_gui_runtime::debugger::{PendingWrite, StatusMessage};
use nerust_gui_runtime::settings::{HostBackendCapabilities, SettingsApplyPlan, SettingsSnapshot};
use nerust_input_traits::{InputAssignments, InputSystemFactory};
use nerust_settings_core::factory::settings_view;
use nerust_settings_core::model::language::AppLanguage;
use nerust_system_traits::factory::{
    CoreFactory, CoreParts, FactoryError,
    descriptor::{SystemSettingsChoiceId, SystemSettingsFieldId, SystemSettingsPageModel},
    load::{DynSystemLoadOptions, MediaObject, ResolvedLoadRequest},
    settings::FactorySettingsView,
};

use super::test_util::*;
use crate::test_helpers::*;
use crate::{
    load::SystemActivationError,
    registry::SystemRegistry,
    session::{
        KeyboardShortcut, SessionError, SessionHandle,
        commands::{SessionCommand, SessionCommandOutcome},
        error::SlotOpFailure,
    },
};

/// Factory that fails on first `create_core_and_adapter_with_assignments`
/// call, then delegates to the inner factory for the fallback path.
struct FailingOnceFactory<T: CoreFactory> {
    inner: Arc<T>,
    has_failed: std::sync::atomic::AtomicBool,
}

impl<T: CoreFactory> FailingOnceFactory<T> {
    fn new(inner: Arc<T>) -> Self {
        Self {
            inner,
            has_failed: std::sync::atomic::AtomicBool::new(false),
        }
    }
}

impl<T: CoreFactory> CoreFactory for FailingOnceFactory<T> {
    fn system_id(&self) -> Box<dyn SystemId> {
        self.inner.system_id()
    }
    fn display_name(&self) -> &'static str {
        self.inner.display_name()
    }
    fn create_core_and_adapter_with_assignments(
        &self,
        view: &FactorySettingsView,
        speaker: Box<dyn AudioBackend>,
        assignments: &InputAssignments,
    ) -> Result<CoreParts, FactoryError> {
        if !self.has_failed.swap(true, AcqRel) {
            return Err(FactoryError::Create("simulated failure".into()));
        }
        self.inner
            .create_core_and_adapter_with_assignments(view, speaker, assignments)
    }
    fn create_core_and_adapter(
        &self,
        view: &FactorySettingsView,
        speaker: Box<dyn AudioBackend>,
    ) -> Result<CoreParts, FactoryError> {
        self.inner.create_core_and_adapter(view, speaker)
    }
    fn probe_media(&self, _media: &MediaObject) -> bool {
        unreachable!()
    }
    fn settings_page(&self, _: &FactorySettingsView) -> SystemSettingsPageModel {
        unreachable!()
    }
    fn apply_settings_choice(
        &self,
        _: &mut FactorySettingsView,
        _: &SystemSettingsFieldId,
        _: &SystemSettingsChoiceId,
    ) -> Result<(), FactoryError> {
        unreachable!()
    }
    fn resolve_load_request(
        &self,
        _: &FactorySettingsView,
        _: Box<dyn DynSystemLoadOptions>,
    ) -> Result<ResolvedLoadRequest, FactoryError> {
        unreachable!()
    }
    fn default_load_options(&self) -> Box<dyn DynSystemLoadOptions> {
        unreachable!()
    }
    fn input_system_factory(&self) -> &dyn InputSystemFactory {
        self.inner.input_system_factory()
    }

    fn load_options_schema(
        &self,
    ) -> Box<dyn nerust_system_traits::factory::load::DynSystemLoadOptionsSchema> {
        // CLI parsing not exercised in this test path
        unreachable!()
    }
}

#[test]
fn shortcut_key_returns_shortcut_action_without_controller_event() {
    let mut session = test_session();
    assert_eq!(
        session.handle_keyboard_key(nerust_input_traits::Key::Space, true),
        Some(KeyboardShortcut::Session(
            nerust_settings_core::model::input::ShortcutAction::TogglePause
        )),
    );
    assert_eq!(
        session.handle_keyboard_key(nerust_input_traits::Key::Space, true),
        None
    );
}

#[test]
fn system_load_options_flow_into_session_load() {
    let mut session = test_session();
    let resolved = session
        .active_factory_cloned()
        .expect("no active system")
        .resolve_load_request(
            &test_view(&session),
            session
                .active_factory_cloned()
                .expect("no active system")
                .default_load_options(),
        )
        .unwrap();
    assert!(
        session
            .load_resolved(MediaObject::new(None, test_rom()), resolved)
            .is_ok()
    );
}

#[test]
fn session_commands_drive_pause_resume_toggle_and_reset() {
    let mut session = test_session();
    let resolved = session
        .active_factory_cloned()
        .unwrap()
        .resolve_load_request(&test_view(&session), NoopSystemLoadOptions.into())
        .unwrap();
    session
        .load_resolved(MediaObject::new(None, test_rom()), resolved)
        .unwrap();

    assert!(session.tick_metrics().can_pause());
    assert!(!session.tick_metrics().can_resume());
    assert_eq!(
        session.run_command(SessionCommand::Pause).unwrap(),
        SessionCommandOutcome {
            executed: true,
            needs_redraw: false,
            slot_failure: None,
        }
    );
    assert_eq!(
        session.run_command(SessionCommand::Pause).unwrap(),
        SessionCommandOutcome::default()
    );
    assert!(
        session
            .run_command(SessionCommand::TogglePause)
            .unwrap()
            .executed
    );
    assert!(session.tick_metrics().can_pause());
    assert!(session.run_command(SessionCommand::Reset).unwrap().executed);
}

#[test]
fn session_commands_report_missing_core_and_empty_slots() {
    let registry = Arc::new(SystemRegistry::new(vec![Arc::new(MockFactory)]));
    let audio_registry = Arc::new(nerust_core_traits::audio::AudioBackendRegistry::new());
    let mut session = SessionHandle::new_ephemeral(test_capabilities(), registry, audio_registry);

    assert!(matches!(
        session.run_command(SessionCommand::Reset),
        Err(SessionError::NoCore)
    ));
    assert_eq!(
        session.run_command(SessionCommand::LoadActiveSlot).unwrap(),
        SessionCommandOutcome {
            executed: false,
            needs_redraw: false,
            slot_failure: Some(SlotOpFailure::Empty),
        }
    );
    assert_eq!(
        session.run_command(SessionCommand::SelectNextSlot).unwrap(),
        SessionCommandOutcome::default()
    );
    assert!(!session.save_hidden_lifecycle_state());
    assert!(!session.load_hidden_lifecycle_state());
}

#[test]
fn session_rebuild_reuses_previously_resolved_load_request() {
    let mut session = test_session();
    let options = session
        .active_factory_cloned()
        .expect("no active system")
        .default_load_options();
    let resolved = session
        .active_factory_cloned()
        .expect("no active system")
        .resolve_load_request(&test_view(&session), options)
        .unwrap();
    session
        .load_resolved(MediaObject::new(None, test_rom()), resolved)
        .unwrap();
    assert!(session.tick_metrics().loaded);

    let mut next = session.settings_snapshot().clone();
    next.shared.systems.insert(
        Box::new(DummySystemId),
        Box::new(nerust_nes_settings::NesSettings::default()),
    );
    let plan = session.apply_settings(next).unwrap();

    assert!(plan.visual_changed);
    assert!(session.tick_metrics().loaded);
}

/// `MockFactory` delegate answering the presentation query, direction-aware by entry presence.
/// Pins the session's `(before, after)` order.
struct LiveSwapFactory;
impl CoreFactory for LiveSwapFactory {
    fn system_id(&self) -> Box<dyn SystemId> {
        MockFactory.system_id()
    }
    fn display_name(&self) -> &'static str {
        MockFactory.display_name()
    }
    fn probe_media(&self, media: &MediaObject) -> bool {
        MockFactory.probe_media(media)
    }
    fn settings_page(&self, view: &FactorySettingsView) -> SystemSettingsPageModel {
        MockFactory.settings_page(view)
    }
    fn apply_settings_choice(
        &self,
        view: &mut FactorySettingsView,
        field: &SystemSettingsFieldId,
        choice: &SystemSettingsChoiceId,
    ) -> Result<(), FactoryError> {
        MockFactory.apply_settings_choice(view, field, choice)
    }
    fn resolve_load_request(
        &self,
        view: &FactorySettingsView,
        options: Box<dyn DynSystemLoadOptions>,
    ) -> Result<ResolvedLoadRequest, FactoryError> {
        MockFactory.resolve_load_request(view, options)
    }
    fn default_load_options(&self) -> Box<dyn DynSystemLoadOptions> {
        MockFactory.default_load_options()
    }
    fn load_options_schema(
        &self,
    ) -> Box<dyn nerust_system_traits::factory::load::DynSystemLoadOptionsSchema> {
        MockFactory.load_options_schema()
    }
    fn create_core_and_adapter_with_assignments(
        &self,
        view: &FactorySettingsView,
        speaker: Box<dyn AudioBackend>,
        assignments: &InputAssignments,
    ) -> Result<CoreParts, FactoryError> {
        MockFactory.create_core_and_adapter_with_assignments(view, speaker, assignments)
    }
    fn input_system_factory(&self) -> &dyn InputSystemFactory {
        MockFactory.input_system_factory()
    }
    fn presentation_swap_assets(
        &self,
        before: &FactorySettingsView,
        after: &FactorySettingsView,
    ) -> Option<(nerust_render_traits::VideoRenderProfile, Box<[u32]>)> {
        use nerust_render_traits::{
            VideoFrameFormat, VideoRenderProfile, logical::LogicalSize, physical::PhysicalSize,
        };
        let widened = after.system_config.is_some() && before.system_config.is_none();
        let restored = before.system_config.is_some() && after.system_config.is_none();
        let width = if widened {
            602
        } else if restored {
            256
        } else {
            return None;
        };
        Some((
            VideoRenderProfile {
                source_logical_size: LogicalSize {
                    width: 256,
                    height: 240,
                },
                logical_size: LogicalSize { width, height: 240 },
                physical_size: PhysicalSize {
                    width: width as f32,
                    height: 480.0,
                },
                frame_format: VideoFrameFormat::Palette,
                ntsc_packed_rgba8: None,
            },
            (0..256).map(|i| 0xFF00_0000 | i).collect(),
        ))
    }
}

/// Loaded session behind `LiveSwapFactory` for the presentation-swap
/// tests below.
fn live_swap_session() -> SessionHandle {
    let factory: Arc<dyn CoreFactory> = Arc::new(LiveSwapFactory);
    let audio_registry = Arc::new(nerust_core_traits::audio::AudioBackendRegistry::new());
    let registry = Arc::new(SystemRegistry::new(vec![factory.clone()]));
    let mut session = SessionHandle::new_ephemeral(test_capabilities(), registry, audio_registry);
    session
        .set_active_system(factory.system_id().as_ref())
        .unwrap();
    let resolved = session
        .active_factory_cloned()
        .expect("no active system")
        .resolve_load_request(
            &test_view(&session),
            session
                .active_factory_cloned()
                .expect("no active system")
                .default_load_options(),
        )
        .unwrap();
    session
        .load_resolved(MediaObject::new(None, test_rom()), resolved)
        .unwrap();
    assert!(session.tick_metrics().loaded);
    session
}

/// Loaded session with an unwritable settings file, built through the
/// public constructor: every settings save fails, so rollback paths run.
fn live_swap_session_with_failing_settings() -> (SessionHandle, std::path::PathBuf) {
    use nerust_gui_runtime::settings::SettingsPaths;
    let factory: Arc<dyn CoreFactory> = Arc::new(LiveSwapFactory);
    let audio_registry = Arc::new(nerust_core_traits::audio::AudioBackendRegistry::new());
    let registry = Arc::new(SystemRegistry::new(vec![factory.clone()]));
    let dir = crate::test_helpers::unique_temp_dir("failing-swap-settings");
    let blocker = dir.join("blocker");
    std::fs::write(&blocker, b"not a dir").expect("blocker file should write");
    let paths = SettingsPaths {
        settings_file: blocker.join("settings.toml"),
        central_storage_root: dir.join("storage"),
    };
    let mut session = SessionHandle::new_with_settings_paths(
        test_capabilities(),
        registry,
        audio_registry,
        paths,
    )
    .expect("construction falls back to ephemeral settings");
    session
        .set_active_system(factory.system_id().as_ref())
        .unwrap();
    let resolved = session
        .active_factory_cloned()
        .expect("no active system")
        .resolve_load_request(
            &test_view(&session),
            session
                .active_factory_cloned()
                .expect("no active system")
                .default_load_options(),
        )
        .unwrap();
    session
        .load_resolved(MediaObject::new(None, test_rom()), resolved)
        .unwrap();
    assert!(session.tick_metrics().loaded);
    (session, dir)
}

/// Visual delta used by the presentation-swap tests: the active
/// system gains settings it didn't have (absent → present).
fn with_visual_delta(session: &SessionHandle) -> SettingsSnapshot {
    let mut next = session.settings_snapshot().clone();
    let mut nes = nerust_nes_settings::NesSettings::default();
    nes.video.filter = nerust_nes_settings::NesVideoFilter::NtscRgb;
    next.shared
        .systems
        .insert(Box::new(DummySystemId) as Box<dyn SystemId>, Box::new(nes));
    next
}

#[test]
fn apply_settings_swaps_presentation_without_rebuild_on_visual_delta() {
    use crate::test_helpers::mock_core_creations;

    let mut session = live_swap_session();
    let next = with_visual_delta(&session);

    let creations = mock_core_creations();
    let plan = session.apply_settings(next).unwrap();
    assert!(plan.visual_changed, "visual delta still flags the plan");
    assert_eq!(
        mock_core_creations(),
        creations,
        "presentation swap must not reconstruct the core"
    );
    assert!(session.tick_metrics().loaded, "swap keeps the loaded ROM");
    assert_eq!(
        session
            .render_profile()
            .expect("profile")
            .logical_size
            .width,
        602,
        "swapped profile reaches the session"
    );
}

#[test]
fn apply_settings_rolls_back_presentation_swap_on_save_failure() {
    let (mut session, dir) = live_swap_session_with_failing_settings();
    let next = with_visual_delta(&session);

    // Save fails after the swap: the error surfaces and the previous
    // assets swap back behind a fresh reply (narrow profile again).
    let err = session.apply_settings(next).unwrap_err();
    assert!(
        matches!(err, SessionError::Settings(_)),
        "expected Settings error, got {err:?}"
    );
    assert_eq!(
        session
            .render_profile()
            .expect("profile")
            .logical_size
            .width,
        256,
        "rollback swaps the previous assets back"
    );
    assert!(
        !session
            .settings_snapshot()
            .shared
            .systems
            .contains_key(&DummySystemId as &dyn SystemId),
        "snapshot keeps the previous (absent) settings"
    );
    assert!(
        session.tick_metrics().loaded,
        "rollback keeps the loaded ROM"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn apply_settings_skips_rebuild_when_assignments_unchanged() {
    let mut session = test_session();
    let snapshot = session.settings_snapshot().clone();
    let plan = session.apply_settings(snapshot).unwrap();
    assert!(!plan.visual_changed);
}

#[test]
fn apply_settings_swaps_audio_without_rebuild_when_latency_changes() {
    use crate::test_helpers::mock_core_creations;

    let mut session = test_session();
    let options = session
        .active_factory_cloned()
        .expect("no active system")
        .default_load_options();
    let resolved = session
        .active_factory_cloned()
        .expect("no active system")
        .resolve_load_request(&test_view(&session), options)
        .unwrap();
    session
        .load_resolved(MediaObject::new(None, test_rom()), resolved)
        .unwrap();
    assert!(session.tick_metrics().loaded);

    let mut next = session.settings_snapshot().clone();
    next.local.audio.latency_ms = 90;

    let creations = mock_core_creations();
    let plan = session.apply_settings(next).unwrap();
    assert!(
        plan.audio_backend_changed,
        "latency change should swap the backend"
    );
    assert_eq!(
        mock_core_creations(),
        creations,
        "live swap must not reconstruct the core"
    );
    assert!(session.tick_metrics().loaded, "swap keeps the loaded ROM");
    assert_eq!(session.settings_snapshot().local.audio.latency_ms, 90);
}

#[test]
fn apply_settings_rolls_back_on_save_failure() {
    use crate::session::test_util::test_session_with_failing_settings;

    let (mut session, dir) = test_session_with_failing_settings();
    let original = session.settings_snapshot().clone();
    let original_assignments = session.input.current_assignments.clone();
    let mut modified = original.clone();
    modified.local.audio.latency_ms = 90;

    // Save fails → rollback should restore core state
    let err = session.apply_settings(modified).unwrap_err();
    assert!(
        matches!(err, SessionError::Settings(_)),
        "expected Settings error, got {err:?}"
    );

    // Snapshot should be rolled back to original
    assert_eq!(
        session.settings_snapshot().local.audio.latency_ms,
        original.local.audio.latency_ms,
        "snapshot should be rolled back on save failure"
    );

    // Assignments should be rolled back
    assert_eq!(
        session.input.current_assignments, original_assignments,
        "assignments should be rolled back on save failure"
    );

    // Core should still be present (swap-back rollback succeeded without
    // reconstructing anything)
    assert!(
        session.emu.require_live().is_ok(),
        "core should be restored after rollback"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn apply_settings_rebuilds_when_assignments_change() {
    use crate::test_helpers::{TEST_SLOT_P1, mock_core_creations};
    let mut session = test_session();
    let prev_assignments = session.input.current_assignments.clone();

    let sid = session.active_factory_cloned().unwrap().system_id();
    let mut next = session.settings_snapshot().clone();
    next.app_state.controller_assignments.insert(
        sid,
        vec![(
            TEST_SLOT_P1.to_string(),
            Some("test.profile.p1".to_string()),
        )],
    );

    let creations = mock_core_creations();
    let _ = session.apply_settings(next).unwrap();
    assert_eq!(
        mock_core_creations(),
        creations + 1,
        "reassignment still reconstructs the core"
    );

    let new_assignments = session.input.current_assignments.clone();
    assert_ne!(
        new_assignments, prev_assignments,
        "assignments should be updated after apply"
    );
    assert!(
        new_assignments
            .slots()
            .iter()
            .any(|(slot, _)| slot.as_str() == TEST_SLOT_P1.as_str()),
        "new assignments should include the test slot"
    );
}

#[test]
fn rebuild_replaces_peripherals_and_input_mapping_together() {
    use nerust_core_traits::peripheral::accelerometer_channel;
    use nerust_input_traits::{AttachmentId, ControlId, DigitalControlId};

    let mut session = test_session();
    let (handle, port) = accelerometer_channel();
    port.set_requested(true);
    let old_field = (
        AttachmentId::new("old.slot"),
        ControlId::digital(DigitalControlId::new("old.control")),
    );
    let old = session.emu.runtime.as_mut().unwrap();
    old.host_peripherals.accelerometer = Some(handle.clone());
    let _ = old.field_map.insert(old_field, 99);
    assert!(session.host_peripherals().accelerometer.is_some());

    let next = with_visual_delta(&session);
    session.apply_settings(next).unwrap();
    assert!(session.host_peripherals().accelerometer.is_none());
    assert!(!session.emu.field_map().unwrap().contains_key(&old_field));
    // The retained old channel is independent of the newly installed runtime.
    assert!(handle.demand().requested);
}

#[test]
fn fresh_pad_claims_live_free_player_one_on_connect() {
    use crate::session::test_util::test_session;

    // The reported swap: pad A drives Player 1, disconnects, then pad B
    // connects with no row and takes Player 1 without opening the dialog.
    let mut session = test_session();
    session.note_pad_connected(11, "pad-a", None);
    assert_eq!(slot_of(&session, "pad-a"), Some(0));
    session.note_pad_disconnected(11);
    session.note_pad_connected(12, "pad-b", None);
    assert_eq!(
        slot_of(&session, "pad-b"),
        Some(0),
        "fresh pad inherits free P1"
    );
    // The offline holder keeps its row (it resumes P1 only when free).
    assert_eq!(slot_of(&session, "pad-a"), Some(0));
    // Swap back: the old pad rejoins onto the taken slot, yields, and
    // claims the free Player 2 instead of double-driving Player 1.
    session.note_pad_connected(11, "pad-a", None);
    assert_eq!(
        slot_of(&session, "pad-a"),
        Some(1),
        "rejoining pad yields to live P1"
    );
    assert_eq!(slot_of(&session, "pad-b"), Some(0));
}

#[test]
fn second_live_pad_claims_player_two_and_third_parks() {
    use crate::session::test_util::test_session;

    let mut session = test_session();
    session.note_pad_connected(11, "pad-a", None);
    session.note_pad_connected(12, "pad-b", None);
    assert_eq!(
        slot_of(&session, "pad-b"),
        Some(1),
        "P1 held, second pad takes P2"
    );
    session.note_pad_connected(13, "pad-c", None);
    assert_eq!(
        slot_of(&session, "pad-c"),
        None,
        "both players held, third pad parks"
    );
}

#[test]
fn explicitly_slotted_newcomer_never_shifts_on_connect() {
    use crate::session::test_util::test_session;

    let mut session = test_session();
    // Park pad A's row explicitly and pre-slot pad B's future row to
    // Player 2: the parked row re-claims free P1 on connect, while the
    // slotted row never shifts.
    let mut next = (*session.settings_snapshot()).clone();
    next.shared
        .input
        .gamepad
        .pad_ports
        .insert("pad-a".to_string(), Default::default());
    next.shared.input.gamepad.pad_ports.insert(
        "pad-b".to_string(),
        nerust_settings_core::model::input::PadPort {
            slot: Some(1),
            ..Default::default()
        },
    );
    session.apply_settings(next).expect("pre-slot applies");
    session.note_pad_connected(11, "pad-a", None);
    assert_eq!(slot_of(&session, "pad-a"), Some(0));
    session.note_pad_connected(12, "pad-b", None);
    assert_eq!(slot_of(&session, "pad-b"), Some(1));
}

fn slot_of(session: &crate::session::SessionHandle, device: &str) -> Option<usize> {
    session
        .settings_snapshot()
        .shared
        .input
        .gamepad
        .pad_ports
        .get(device)
        .and_then(|port| port.slot)
}

#[test]
fn device_rows_survive_disconnect_cycles_regardless_of_order() {
    use crate::session::test_util::test_session;

    // Rows key on the physical device, not the connect order: B connects
    // first and claims P1, A follows into P2. A full disconnect cycle in
    // the opposite order must restore the same rows, not reshuffle them.
    let mut session = test_session();
    session.note_pad_connected(12, "pad-b", None);
    session.note_pad_connected(11, "pad-a", None);
    assert_eq!(session.live_pads(), vec!["pad-b", "pad-a"]);
    assert_eq!(slot_of(&session, "pad-b"), Some(0));
    assert_eq!(slot_of(&session, "pad-a"), Some(1));
    session.note_pad_disconnected(12);
    session.note_pad_disconnected(11);
    session.note_pad_connected(11, "pad-a", None);
    session.note_pad_connected(12, "pad-b", None);
    assert_eq!(slot_of(&session, "pad-b"), Some(0));
    assert_eq!(slot_of(&session, "pad-a"), Some(1));
}

#[test]
fn primary_pad_source_skips_offline_device_rows() {
    use crate::session::test_util::test_session;

    // Pad A holds a stale Player-1 row but is offline (swapped out);
    // pad B drives Player 1 live. Opaque winit keys must resolve to
    // the live pad, never the offline device entry.
    let mut session = test_session();
    session.note_pad_connected(11, "pad-a", None);
    session.note_pad_disconnected(11);
    session.note_pad_connected(12, "pad-b", None);
    assert_eq!(
        session.primary_pad_source(),
        Some(session.pad_source_for(12)),
        "winit keys follow the live P1 pad"
    );
}

#[test]
fn motion_requested_tracks_cartridge_demand_not_handle_presence() {
    use nerust_core_traits::peripheral::accelerometer_channel;

    let mut session = test_session();
    assert!(!session.motion_requested(), "no peripheral handle, no poll");
    let (handle, port) = accelerometer_channel();
    session
        .emu
        .runtime
        .as_mut()
        .unwrap()
        .host_peripherals
        .accelerometer = Some(handle);
    assert!(!session.motion_requested(), "handle alone polls nothing");
    port.set_requested(true);
    assert!(
        session.motion_requested(),
        "MBC7-style demand arms the poll"
    );
    port.set_requested(false);
    assert!(!session.motion_requested(), "unload disarms the poll");
}

#[test]
fn failed_rebuild_restores_input_peripherals_and_running_state() {
    use nerust_core_traits::peripheral::{AccelerationSample, accelerometer_channel};
    use nerust_input_traits::{AttachmentId, ControlId, DigitalControlId};

    let (mut session, dir) = test_session_with_failing_settings();
    let resolved = session
        .active_factory_cloned()
        .unwrap()
        .resolve_load_request(&test_view(&session), NoopSystemLoadOptions.into())
        .unwrap();
    session
        .load_resolved(MediaObject::new(None, test_rom()), resolved)
        .unwrap();
    let before = session.settings_arc();
    let (handle, port) = accelerometer_channel();
    let old_field = (
        AttachmentId::new("old.slot"),
        ControlId::digital(DigitalControlId::new("old.control")),
    );
    let old = session.emu.runtime.as_mut().unwrap();
    let input = old.input.as_ref() as *const dyn nerust_input_traits::GuiInputPort as *const ();
    old.host_peripherals.accelerometer = Some(handle);
    let _ = old.field_map.insert(old_field, 99);

    let next = with_visual_delta(&session);
    assert!(matches!(
        session.apply_settings(next),
        Err(SessionError::Settings(_))
    ));
    let restored = session.emu.runtime.as_ref().unwrap();
    assert_eq!(
        restored.input.as_ref() as *const dyn nerust_input_traits::GuiInputPort as *const (),
        input
    );
    assert_eq!(session.emu.field_map().unwrap().get(&old_field), Some(&99));
    let sample = AccelerationSample::new(1.0, 2.0);
    session
        .host_peripherals()
        .accelerometer
        .as_ref()
        .unwrap()
        .publish(sample);
    assert_eq!(port.latest(), Some(sample));
    assert!(Arc::ptr_eq(&before, &session.settings_arc()));
    assert!(session.tick_metrics().loaded && !session.tick_metrics().paused);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn set_fullscreen_default_updates_snapshot_and_plan() {
    let mut session = test_session();
    session.handle_keyboard_key(nerust_input_traits::Key::KeyZ, true);
    let plan = session
        .set_fullscreen_default(true)
        .expect("set_fullscreen_default should succeed");
    assert_eq!(
        plan,
        SettingsApplyPlan {
            window_settings_changed: true,
            fullscreen_default_changed: true,
            ..SettingsApplyPlan::default()
        }
    );
    assert!(
        session
            .settings_snapshot()
            .local
            .video
            .window
            .fullscreen_default
    );
    let second = session
        .set_fullscreen_default(true)
        .expect("second set_fullscreen_default should succeed");
    assert_eq!(second, SettingsApplyPlan::default());
}

#[test]
fn session_creation_falls_back_to_defaults_when_custom_settings_fail() {
    let failing = Arc::new(FailingOnceFactory::new(Arc::new(MockFactory)));
    let system_id = failing.system_id();
    let expected_assignments = failing.input_system_factory().default_assignments();
    let registry = Arc::new(SystemRegistry::new(vec![failing]));
    let audio_registry = Arc::new(nerust_core_traits::audio::AudioBackendRegistry::new());
    let capabilities = nerust_gui_runtime::settings::HostBackendCapabilities {
        window: nerust_gui_runtime::settings::HostWindowCapabilities {
            remembers_window_size: false,
            supports_fullscreen_default: true,
            supports_scaling: true,
        },
        presentation: None,
    };
    let mut session = SessionHandle::new(capabilities, registry, audio_registry)
        .expect("session creation should succeed even with failing factory");
    let mut snapshot = session.settings_snapshot().clone();
    snapshot.app_state.controller_assignments.insert(
        system_id.clone(),
        vec![
            ("nes.attachment.player1".to_string(), None),
            ("nes.attachment.player2".to_string(), None),
        ],
    );
    session.apply_settings(snapshot).unwrap();
    session
        .set_active_system(system_id.as_ref())
        .expect("fallback core creation should succeed");
    assert_eq!(session.input.current_assignments, expected_assignments);
}

#[test]
fn session_factory_uses_primary_initially() {
    let factory = Arc::new(MockFactory);
    let id = factory.system_id();
    let registry = Arc::new(SystemRegistry::new(vec![factory]));
    let audio_registry = Arc::new(nerust_core_traits::audio::AudioBackendRegistry::new());
    let mut session = SessionHandle::new_ephemeral(test_capabilities(), registry, audio_registry);
    assert!(session.active_factory_cloned().is_none());
    session
        .set_active_system(id.as_ref())
        .expect("test setup should succeed for known system");
    assert_eq!(
        session
            .active_factory_cloned()
            .expect("no active system")
            .system_id(),
        id
    );
}

#[test]
fn set_active_system_rejects_unknown_id() {
    let factory = Arc::new(MockFactory);
    let registry = Arc::new(SystemRegistry::new(vec![factory]));
    let audio_registry = Arc::new(nerust_core_traits::audio::AudioBackendRegistry::new());
    let mut session = SessionHandle::new_ephemeral(test_capabilities(), registry, audio_registry);

    let err = session.set_active_system(&DummyOtherSystemId).unwrap_err();
    assert!(matches!(err, SystemActivationError::NotRegistered(_)));
    assert!(session.active_system_id().is_none());
    assert!(session.active_factory_cloned().is_none());
}

#[test]
fn switching_system_discards_previous_loaded_runtime_state() {
    let first: Arc<dyn CoreFactory> = Arc::new(MockFactory);
    let second: Arc<dyn CoreFactory> = Arc::new(AlternateMockFactory);
    let second_id = second.system_id();
    let registry = Arc::new(SystemRegistry::new(vec![first.clone(), second]));
    let audio_registry = Arc::new(nerust_core_traits::audio::AudioBackendRegistry::new());
    let mut session = SessionHandle::new_ephemeral(test_capabilities(), registry, audio_registry);

    session
        .set_active_system(first.system_id().as_ref())
        .unwrap();
    let resolved = session
        .active_factory_cloned()
        .unwrap()
        .resolve_load_request(&test_view(&session), NoopSystemLoadOptions.into())
        .unwrap();
    session
        .load_resolved(MediaObject::new(None, test_rom()), resolved)
        .unwrap();
    assert!(session.tick_metrics().loaded);

    session.set_active_system(second_id.as_ref()).unwrap();

    assert_eq!(session.active_system_id(), Some(second_id.as_ref()));
    assert!(!session.tick_metrics().loaded);
    assert!(!session.has_loaded_media());
    assert!(session.slots().is_empty());
}

/// A factory whose load always fails after a good detect, so the registry
/// reaches resolve and the session must keep its live state.
struct FailResolveFactory;

impl CoreFactory for FailResolveFactory {
    fn system_id(&self) -> Box<dyn SystemId> {
        Box::new(DummyOtherSystemId)
    }
    fn display_name(&self) -> &'static str {
        "Failing (test)"
    }
    fn create_core_and_adapter_with_assignments(
        &self,
        view: &FactorySettingsView,
        speaker: Box<dyn AudioBackend>,
        assignments: &InputAssignments,
    ) -> Result<CoreParts, FactoryError> {
        MockFactory.create_core_and_adapter_with_assignments(view, speaker, assignments)
    }
    fn probe_media(&self, _media: &MediaObject) -> bool {
        true
    }
    fn settings_page(&self, view: &FactorySettingsView) -> SystemSettingsPageModel {
        MockFactory.settings_page(view)
    }
    fn apply_settings_choice(
        &self,
        view: &mut FactorySettingsView,
        field: &SystemSettingsFieldId,
        choice: &SystemSettingsChoiceId,
    ) -> Result<(), FactoryError> {
        MockFactory.apply_settings_choice(view, field, choice)
    }
    fn resolve_load_request(
        &self,
        _view: &FactorySettingsView,
        _options: Box<dyn DynSystemLoadOptions>,
    ) -> Result<ResolvedLoadRequest, FactoryError> {
        Err(FactoryError::Resolve("simulated resolve failure".into()))
    }
    fn default_load_options(&self) -> Box<dyn DynSystemLoadOptions> {
        MockFactory.default_load_options()
    }
    fn input_system_factory(&self) -> &dyn InputSystemFactory {
        MockFactory.input_system_factory()
    }
    fn load_options_schema(
        &self,
    ) -> Box<dyn nerust_system_traits::factory::load::DynSystemLoadOptionsSchema> {
        MockFactory.load_options_schema()
    }
}

/// A resolve failure after detect keeps the live system, core state, media,
/// save targets, and slots.
#[test]
fn failed_resolve_after_detect_keeps_previous_runtime() {
    let first: Arc<dyn CoreFactory> = Arc::new(MockFactory);
    let registry = Arc::new(SystemRegistry::new(vec![first.clone()]));
    let audio_registry = Arc::new(nerust_core_traits::audio::AudioBackendRegistry::new());
    let mut session = SessionHandle::new_ephemeral(test_capabilities(), registry, audio_registry);
    session
        .set_active_system(first.system_id().as_ref())
        .unwrap();
    let rom_dir = unique_temp_dir("nerust-rollback-keep");
    std::fs::write(rom_dir.join("game.nes"), test_rom()).unwrap();
    let resolved = session
        .active_factory_cloned()
        .unwrap()
        .resolve_load_request(&test_view(&session), NoopSystemLoadOptions.into())
        .unwrap();
    session
        .load_resolved(
            MediaObject::new(Some(rom_dir.join("game.nes")), test_rom()),
            resolved,
        )
        .unwrap();
    session.run_command(SessionCommand::SaveSlot(7)).unwrap();
    assert!(session.tick_metrics().loaded);
    assert_eq!(session.slots().len(), 1);
    let first_id = first.system_id();

    // A different system detects but never resolves: nothing may change.
    let failing: Arc<dyn CoreFactory> = Arc::new(FailResolveFactory);
    let loader_registry = Arc::new(SystemRegistry::new(vec![failing]));
    let mut loader = loader_registry
        .create_loader(std::collections::HashMap::new())
        .unwrap();
    let bad_path = rom_dir.join("unloadable.nes");
    std::fs::write(&bad_path, test_rom()).unwrap();
    let error = loader.load_rom(&bad_path, &mut session).unwrap_err();
    assert!(matches!(error, crate::load::RomLoaderError::Resolve(_)));
    assert_eq!(session.active_system_id(), Some(first_id.as_ref()));
    assert!(session.tick_metrics().loaded);
    assert!(session.has_loaded_media());
    assert_eq!(session.slots().len(), 1);
    let _ = std::fs::remove_dir_all(rom_dir);
}

/// A load failure after a cross-system switch restores the previous runtime
/// instead of stranding the new empty core.
#[test]
fn failed_load_after_switch_restores_previous_runtime() {
    let first: Arc<dyn CoreFactory> = Arc::new(MockFactory);
    let second: Arc<dyn CoreFactory> = Arc::new(AlternateMockFactory);
    let second_id = second.system_id();
    let registry = Arc::new(SystemRegistry::new(vec![first.clone(), second]));
    let audio_registry = Arc::new(nerust_core_traits::audio::AudioBackendRegistry::new());
    let mut session = SessionHandle::new_ephemeral(test_capabilities(), registry, audio_registry);
    session
        .set_active_system(first.system_id().as_ref())
        .unwrap();
    let rom_dir = unique_temp_dir("nerust-rollback-restore");
    std::fs::write(rom_dir.join("game.nes"), test_rom()).unwrap();
    let resolved = session
        .active_factory_cloned()
        .unwrap()
        .resolve_load_request(&test_view(&session), NoopSystemLoadOptions.into())
        .unwrap();
    session
        .load_resolved(
            MediaObject::new(Some(rom_dir.join("game.nes")), test_rom()),
            resolved,
        )
        .unwrap();
    session.run_command(SessionCommand::SaveSlot(7)).unwrap();
    assert!(session.tick_metrics().loaded);
    let first_id = first.system_id();

    session.set_active_system(second_id.as_ref()).unwrap();
    assert!(!session.tick_metrics().loaded);
    // The outgoing running core is frozen across the switch: no battery RAM update
    // slips past the pre-switch flush.
    assert!(
        session
            .pre_switch
            .as_ref()
            .is_some_and(|stashed| stashed.was_running)
    );

    // An unloadable ROM fails the staged load: the old system comes back.
    let retry = session
        .active_factory_cloned()
        .unwrap()
        .resolve_load_request(&test_view(&session), NoopSystemLoadOptions.into())
        .unwrap();
    let error = session
        .load_resolved(MediaObject::new(None, vec![]), retry)
        .unwrap_err();
    assert!(
        matches!(error, SessionError::Operation(_)),
        "empty ROM fails the staged load: {error:?}"
    );
    assert_eq!(session.active_system_id(), Some(first_id.as_ref()));
    assert!(session.tick_metrics().loaded);
    assert!(!session.tick_metrics().paused);
    assert!(session.has_loaded_media());
    assert_eq!(session.slots().len(), 1);
    let _ = std::fs::remove_dir_all(rom_dir);
}

/// A successful switch consumes the rollback: a later load failure keeps the new
/// system instead of resurrecting the old one.
#[test]
fn successful_switch_consumes_rollback() {
    let first: Arc<dyn CoreFactory> = Arc::new(MockFactory);
    let second: Arc<dyn CoreFactory> = Arc::new(AlternateMockFactory);
    let second_id = second.system_id();
    let registry = Arc::new(SystemRegistry::new(vec![first.clone(), second]));
    let audio_registry = Arc::new(nerust_core_traits::audio::AudioBackendRegistry::new());
    let mut session = SessionHandle::new_ephemeral(test_capabilities(), registry, audio_registry);
    session
        .set_active_system(first.system_id().as_ref())
        .unwrap();
    let rom_dir = unique_temp_dir("nerust-rollback-consume");
    std::fs::write(rom_dir.join("game.nes"), test_rom()).unwrap();
    let resolved = session
        .active_factory_cloned()
        .unwrap()
        .resolve_load_request(&test_view(&session), NoopSystemLoadOptions.into())
        .unwrap();
    session
        .load_resolved(
            MediaObject::new(Some(rom_dir.join("game.nes")), test_rom()),
            resolved,
        )
        .unwrap();

    session.set_active_system(second_id.as_ref()).unwrap();
    let resolved = session
        .active_factory_cloned()
        .unwrap()
        .resolve_load_request(&test_view(&session), NoopSystemLoadOptions.into())
        .unwrap();
    session
        .load_resolved(
            MediaObject::new(Some(rom_dir.join("game.nes")), test_rom()),
            resolved,
        )
        .unwrap();
    assert_eq!(session.active_system_id(), Some(second_id.as_ref()));
    assert!(session.tick_metrics().loaded);

    // No snapshot left: this failure keeps the new system live.
    let retry = session
        .active_factory_cloned()
        .unwrap()
        .resolve_load_request(&test_view(&session), NoopSystemLoadOptions.into())
        .unwrap();
    let error = session
        .load_resolved(MediaObject::new(None, vec![]), retry)
        .unwrap_err();
    assert!(
        matches!(error, SessionError::Operation(_)),
        "empty ROM fails the staged load: {error:?}"
    );
    assert_eq!(session.active_system_id(), Some(second_id.as_ref()));
    assert!(session.tick_metrics().loaded);
    assert!(session.has_loaded_media());
    let _ = std::fs::remove_dir_all(rom_dir);
}

/// A create failure during activation keeps the live runtime.
#[test]
fn failed_activation_keeps_live_runtime() {
    let first: Arc<dyn CoreFactory> = Arc::new(MockFactory);
    let registry = Arc::new(SystemRegistry::new(vec![first.clone()]));
    let audio_registry = Arc::new(nerust_core_traits::audio::AudioBackendRegistry::new());
    let mut session = SessionHandle::new_ephemeral(test_capabilities(), registry, audio_registry);
    session
        .set_active_system(first.system_id().as_ref())
        .unwrap();
    let rom_dir = unique_temp_dir("nerust-rollback-activate");
    std::fs::write(rom_dir.join("game.nes"), test_rom()).unwrap();
    let resolved = session
        .active_factory_cloned()
        .unwrap()
        .resolve_load_request(&test_view(&session), NoopSystemLoadOptions.into())
        .unwrap();
    session
        .load_resolved(
            MediaObject::new(Some(rom_dir.join("game.nes")), test_rom()),
            resolved,
        )
        .unwrap();
    assert!(session.tick_metrics().loaded);
    let first_id = first.system_id();

    struct AlwaysFail;
    impl CoreFactory for AlwaysFail {
        fn system_id(&self) -> Box<dyn SystemId> {
            Box::new(DummyOtherSystemId)
        }
        fn display_name(&self) -> &'static str {
            "Always failing (test)"
        }
        fn create_core_and_adapter_with_assignments(
            &self,
            _view: &FactorySettingsView,
            _speaker: Box<dyn AudioBackend>,
            _assignments: &InputAssignments,
        ) -> Result<CoreParts, FactoryError> {
            Err(FactoryError::Create("simulated failure".into()))
        }
        fn probe_media(&self, _media: &MediaObject) -> bool {
            true
        }
        fn settings_page(&self, view: &FactorySettingsView) -> SystemSettingsPageModel {
            MockFactory.settings_page(view)
        }
        fn apply_settings_choice(
            &self,
            view: &mut FactorySettingsView,
            field: &SystemSettingsFieldId,
            choice: &SystemSettingsChoiceId,
        ) -> Result<(), FactoryError> {
            MockFactory.apply_settings_choice(view, field, choice)
        }
        fn resolve_load_request(
            &self,
            _view: &FactorySettingsView,
            _options: Box<dyn DynSystemLoadOptions>,
        ) -> Result<ResolvedLoadRequest, FactoryError> {
            unreachable!("activation fails before resolve")
        }
        fn default_load_options(&self) -> Box<dyn DynSystemLoadOptions> {
            MockFactory.default_load_options()
        }
        fn input_system_factory(&self) -> &dyn InputSystemFactory {
            MockFactory.input_system_factory()
        }
        fn load_options_schema(
            &self,
        ) -> Box<dyn nerust_system_traits::factory::load::DynSystemLoadOptionsSchema> {
            MockFactory.load_options_schema()
        }
    }
    let always_fail: Arc<dyn CoreFactory> = Arc::new(AlwaysFail);
    let registry = Arc::new(SystemRegistry::new(vec![first.clone(), always_fail]));
    session.registry = registry;
    let error = session.set_active_system(&DummyOtherSystemId).unwrap_err();
    assert!(matches!(
        error,
        crate::load::SystemActivationError::ActivationFailed { .. }
    ));
    assert_eq!(session.active_system_id(), Some(first_id.as_ref()));
    assert!(session.tick_metrics().loaded);
    assert!(session.has_loaded_media());
    let _ = std::fs::remove_dir_all(rom_dir);
}

fn test_capabilities() -> HostBackendCapabilities {
    HostBackendCapabilities {
        window: nerust_gui_runtime::settings::HostWindowCapabilities {
            remembers_window_size: false,
            supports_fullscreen_default: false,
            supports_scaling: false,
        },
        presentation: None,
    }
}

#[test]
fn registry_all_produces_settings_page_for_registered_system() {
    use crate::settings::defaults::seed::{
        default_app_state, default_local_settings, default_shared_settings,
    };
    let factory = Arc::new(MockFactory);
    let registry = SystemRegistry::new(vec![factory]);
    let snapshot = SettingsSnapshot {
        shared: default_shared_settings(&[]),
        local: default_local_settings(),
        app_state: default_app_state(),
    };
    let pages: Vec<_> = registry
        .all()
        .iter()
        .map(|f| {
            let view = settings_view(&snapshot, f.system_id().as_ref());
            f.settings_page(&view)
        })
        .collect();
    assert_eq!(
        pages.len(),
        1,
        "should produce one page per registered system"
    );
}

#[test]
fn debug_snapshot_without_core_is_unavailable() {
    let registry = Arc::new(SystemRegistry::new(vec![Arc::new(MockFactory)]));
    let audio_registry = Arc::new(nerust_core_traits::audio::AudioBackendRegistry::new());
    let session = SessionHandle::new_ephemeral(test_capabilities(), registry, audio_registry);
    // No core: paused reads as true (nothing runs), spaces are empty,
    // and the snapshot carries degenerates only.
    assert!(session.debug_snapshot_ready());
    assert!(session.debug_spaces().is_empty());
    let snapshot = session.debug_snapshot(None, 0, None, crate::debug::ImageNeed::Skip, None);
    assert!(!snapshot.available);
    assert!(snapshot.dump_rows.is_empty());
    assert!(snapshot.disasm_lines.is_empty());
    assert!(
        session
            .debug_read_byte(nerust_core_traits::debugger::SpaceId(0), 0)
            .is_none()
    );
}

#[test]
fn debug_write_transaction_without_core() {
    use nerust_core_traits::debugger::SpaceId;
    let registry = Arc::new(SystemRegistry::new(vec![Arc::new(MockFactory)]));
    let audio_registry = Arc::new(nerust_core_traits::audio::AudioBackendRegistry::new());
    let session = SessionHandle::new_ephemeral(test_capabilities(), registry, audio_registry);
    // Prepare reads nothing without a core, but still arms.
    assert_eq!(session.debug_prepare_write(SpaceId(0), 0x10), None);
    assert_eq!(session.debug_pending_text(), None);
    session.debug_stage_write(0x42);
    assert_eq!(
        session.debug_pending_text(),
        Some(PendingWrite {
            addr: 0x10,
            old: None,
            value: 0x42,
        })
    );
    // Commit without a core reports loudly and consumes.
    assert_eq!(
        session.debug_commit_write(),
        StatusMessage::NoCore,
        "rendered: {}",
        StatusMessage::NoCore.render(AppLanguage::English)
    );
    assert_eq!(session.debug_pending_text(), None);
    assert_eq!(session.debug_commit_write(), StatusMessage::NothingToWrite);
}

#[test]
fn debug_traffic_kill_flows_through_session() {
    use crate::debug::TrafficKind;
    use nerust_core_traits::debugger::SpaceId;
    let registry = Arc::new(SystemRegistry::new(vec![Arc::new(MockFactory)]));
    let audio_registry = Arc::new(nerust_core_traits::audio::AudioBackendRegistry::new());
    let session = SessionHandle::new_ephemeral(test_capabilities(), registry, audio_registry);
    session.debug_prepare_write(SpaceId(0), 0x10);
    session.debug_stage_write(0x42);
    // Non-state-changing traffic keeps the staged value.
    session.debug_note_traffic(TrafficKind::Transactional);
    assert!(session.debug_pending_text().is_some());
    // State-changing traffic kills it.
    session.debug_note_traffic(TrafficKind::StateChanging);
    assert_eq!(session.debug_pending_text(), None);
    // Explicit cancel clears too.
    session.debug_prepare_write(SpaceId(0), 0x10);
    session.debug_clear_write();
    assert_eq!(session.debug_pending_text(), None);
}

#[test]
fn debug_drain_select_then_stage_yields_pending() {
    use crate::debug::{DebugAction, DebugDrainInput};
    use nerust_core_traits::debugger::SpaceId;
    let registry = Arc::new(SystemRegistry::new(vec![Arc::new(MockFactory)]));
    let audio_registry = Arc::new(nerust_core_traits::audio::AudioBackendRegistry::new());
    let session = SessionHandle::new_ephemeral(test_capabilities(), registry, audio_registry);
    let input = DebugDrainInput {
        space: Some(SpaceId(0)),
        mem_addr: 0,
        dis_addr: None,
        watch: None,
        freeze: None,
        reg_target: None,
        prev_dump_rows: &[],
        need_images: false,
    };
    // SelectRow prepares fresh state before EditStage builds on it
    // within the same batch, so Write works right after a cancel.
    let output = session.debug_drain(
        &[DebugAction::SelectRow(0x10), DebugAction::EditStage(0x42)],
        &input,
    );
    assert_eq!(output.reselected, Some((0x10, None)));
    assert_eq!(
        output.display.pending,
        Some(PendingWrite {
            addr: 0x10,
            old: None,
            value: 0x42,
        })
    );
    // No execution outcome: status falls back to the pause state.
    assert_eq!(output.display.status, StatusMessage::Paused);
    assert!(output.display.images.is_empty());
}

#[test]
fn debug_drain_kills_stale_values_before_prepare() {
    use crate::debug::{DebugAction, DebugDrainInput};
    use nerust_core_traits::debugger::SpaceId;
    let registry = Arc::new(SystemRegistry::new(vec![Arc::new(MockFactory)]));
    let audio_registry = Arc::new(nerust_core_traits::audio::AudioBackendRegistry::new());
    let session = SessionHandle::new_ephemeral(test_capabilities(), registry, audio_registry);
    let input = DebugDrainInput {
        space: Some(SpaceId(0)),
        mem_addr: 0,
        dis_addr: None,
        watch: None,
        freeze: None,
        reg_target: None,
        prev_dump_rows: &[],
        need_images: false,
    };
    let staged = session.debug_drain(
        &[DebugAction::SelectRow(0x10), DebugAction::EditStage(0x42)],
        &input,
    );
    assert!(staged.display.pending.is_some());
    // A state-changing batch kills the staged value from the
    // previous batch (kill runs before prepare inside the drain).
    let killed = session.debug_drain(&[DebugAction::Refresh], &input);
    assert_eq!(killed.display.pending, None);
    assert_eq!(killed.reselected, None);
}

#[test]
fn debug_drain_cancel_and_commit_consume() {
    use crate::debug::{DebugAction, DebugDrainInput};
    use nerust_core_traits::debugger::SpaceId;
    let registry = Arc::new(SystemRegistry::new(vec![Arc::new(MockFactory)]));
    let audio_registry = Arc::new(nerust_core_traits::audio::AudioBackendRegistry::new());
    let session = SessionHandle::new_ephemeral(test_capabilities(), registry, audio_registry);
    let input = DebugDrainInput {
        space: Some(SpaceId(0)),
        mem_addr: 0,
        dis_addr: None,
        watch: None,
        freeze: None,
        reg_target: None,
        prev_dump_rows: &[],
        need_images: false,
    };
    session.debug_drain(
        &[DebugAction::SelectRow(0x10), DebugAction::EditStage(0x42)],
        &input,
    );
    let cancelled = session.debug_drain(&[DebugAction::EditCancel], &input);
    assert_eq!(cancelled.display.pending, None);
    session.debug_drain(
        &[DebugAction::SelectRow(0x10), DebugAction::EditStage(0x42)],
        &input,
    );
    // Commit without a core reports loudly and consumes.
    let committed = session.debug_drain(&[DebugAction::WriteConfirm], &input);
    assert_eq!(committed.display.status, StatusMessage::NoCore);
    assert_eq!(committed.display.pending, None);
}

#[test]
fn debug_drain_propagates_execution_outcomes() {
    use crate::debug::{DebugAction, DebugDrainInput};
    let registry = Arc::new(SystemRegistry::new(vec![Arc::new(MockFactory)]));
    let audio_registry = Arc::new(nerust_core_traits::audio::AudioBackendRegistry::new());
    let session = SessionHandle::new_ephemeral(test_capabilities(), registry, audio_registry);
    let input = DebugDrainInput {
        space: None,
        mem_addr: 0,
        dis_addr: None,
        watch: None,
        freeze: None,
        reg_target: None,
        prev_dump_rows: &[],
        need_images: false,
    };
    // Failures stay loud instead of degrading into idle text.
    let stepped = session.debug_drain(&[DebugAction::StepFrame], &input);
    assert_eq!(stepped.display.status, StatusMessage::NoCore);
}

#[test]
fn debug_control_without_core_reports_loudly() {
    let registry = Arc::new(SystemRegistry::new(vec![Arc::new(MockFactory)]));
    let audio_registry = Arc::new(nerust_core_traits::audio::AudioBackendRegistry::new());
    let session = SessionHandle::new_ephemeral(test_capabilities(), registry, audio_registry);
    assert_eq!(session.debug_pause(), StatusMessage::NoCore);
    assert_eq!(session.debug_resume(), StatusMessage::NoCore);
    assert_eq!(
        session.debug_step(nerust_core_traits::debugger::StepUnit::Frame),
        StatusMessage::NoCore
    );
}

#[test]
fn debug_write_byte_without_core_is_silent() {
    use nerust_core_traits::debugger::SpaceId;
    let registry = Arc::new(SystemRegistry::new(vec![Arc::new(MockFactory)]));
    let audio_registry = Arc::new(nerust_core_traits::audio::AudioBackendRegistry::new());
    let session = SessionHandle::new_ephemeral(test_capabilities(), registry, audio_registry);
    assert!(!session.debug_write_byte(SpaceId(0), 0, 0xFF));
}

fn loaded_debug_session() -> SessionHandle {
    let mut session = test_session();
    let resolved = session
        .active_factory_cloned()
        .expect("no active system")
        .resolve_load_request(&test_view(&session), NoopSystemLoadOptions.into())
        .expect("load resolves");
    session
        .load_resolved(MediaObject::new(None, test_rom()), resolved)
        .expect("test ROM loads");
    // Real debugger opens pause first; the helper mirrors that instead
    // of relying on the load stamping a paused mirror.
    session
        .run_command(SessionCommand::Pause)
        .expect("debug sessions start paused");
    assert!(session.debug_snapshot_ready());
    session
}

fn drain_input() -> crate::debug::DebugDrainInput<'static> {
    use crate::debug::DebugDrainInput;
    use nerust_core_traits::debugger::SpaceId;
    DebugDrainInput {
        space: Some(SpaceId(0)),
        mem_addr: 0,
        dis_addr: None,
        watch: None,
        freeze: None,
        reg_target: None,
        prev_dump_rows: &[],
        need_images: false,
    }
}

#[test]
fn debug_snapshot_covers_loaded_mock_core() {
    use nerust_core_traits::debugger::SpaceId;
    let session = loaded_debug_session();
    let snapshot = session.debug_snapshot(
        Some(SpaceId(0)),
        0,
        None,
        crate::debug::ImageNeed::Fetch,
        Some(0x10),
    );
    assert!(snapshot.available);
    assert_eq!(snapshot.reg_names, vec!["a", "b"]);
    assert_eq!(snapshot.regs.len(), 2);
    // Scroll window over the 256-byte mock space: 16 full rows,
    // then the range end stops the fetch.
    assert_eq!(snapshot.dump_rows.len(), 16);
    assert_eq!(snapshot.pc, Some(0x10));
    assert_eq!(snapshot.disasm_lines.len(), 32);
    assert!(snapshot.disasm_lines[0].is_pc);
    assert_eq!(snapshot.images.len(), 1);
    // Watch folds into the page read: fresh mock memory is zero.
    assert_eq!(snapshot.watch, Some(0));
    assert!(snapshot.panels.is_empty());
}

#[test]
fn debug_live_images_follow_running_without_snapshot() {
    use crate::debug::DebugAction;
    let session = loaded_debug_session();
    let input = drain_input();
    // Paused baseline carries dump rows.
    let paused = session.debug_drain(&[DebugAction::Refresh], &input);
    assert!(!paused.display.dump_rows.is_empty());
    assert!(
        crate::session::test_util::poll_live_images(&session, crate::debug::ImageNeed::Skip)
            .is_none()
    );
    let paused_live =
        crate::session::test_util::poll_live_images(&session, crate::debug::ImageNeed::Fetch);
    let paused_gen = paused_live
        .as_ref()
        .expect("paused fetch serves")
        .generation;
    assert_eq!(
        paused_live.map(|batch| batch.images.len()),
        Some(1),
        "paused baseline converts the decode"
    );
    // Resume: the full snapshot goes degenerate because the inspect
    // is paused-gated (running reads cannot pin a frame)...
    session.debug_drain(&[DebugAction::Resume], &input);
    let running = session.debug_drain(&[], &input);
    assert_eq!(running.display.status, StatusMessage::Running);
    assert!(
        running.display.dump_rows.is_empty(),
        "inspect refuses while running"
    );
    // The live images path still flows here, so the PPU follow needs no snapshot sections.
    // Identical content reports the served generation with the held images.
    let live =
        crate::session::test_util::poll_live_images(&session, crate::debug::ImageNeed::Fetch);
    let batch = live.expect("running fetch serves");
    let (running_gen, running_images) = (batch.generation, batch.images);
    assert_eq!(
        running_gen, paused_gen,
        "static tiles keep one generation while running"
    );
    assert_eq!(
        running_images.len(),
        1,
        "identical refetch carries the held images"
    );
    session.debug_drain(&[DebugAction::Pause], &input);
}

#[test]
fn debug_drain_happy_path_reports_success() {
    use crate::debug::DebugAction;
    let session = loaded_debug_session();
    let input = drain_input();
    let paused = session.debug_drain(&[DebugAction::Pause], &input);
    assert_eq!(
        paused.display.status,
        session.debug_pause(),
        "pause round-trips status"
    );
    let stepped = session.debug_drain(&[DebugAction::StepFrame], &input);
    // Frame steps report the barrier frame counter, so only the variant is pinned here.
    assert!(matches!(stepped.display.status, StatusMessage::Stepped(_)));
    // Memory write round-trips through the thread: stage, commit,
    // then read back the staged byte.
    let staged = session.debug_drain(
        &[DebugAction::SelectRow(0x20), DebugAction::EditStage(0xAB)],
        &input,
    );
    assert!(staged.display.pending.is_some());
    let committed = session.debug_drain(&[DebugAction::WriteConfirm], &input);
    assert_eq!(
        committed.display.status,
        StatusMessage::WroteMemory {
            addr: 0x20,
            value: 0xAB
        }
    );
    assert_eq!(
        session.debug_read_byte(nerust_core_traits::debugger::SpaceId(0), 0x20),
        Some(0xAB)
    );
    // Staging off the map commits loudly instead of writing.
    session.debug_prepare_write(nerust_core_traits::debugger::SpaceId(9), 0x10);
    session.debug_stage_write(0xAB);
    assert_eq!(
        session.debug_commit_write(),
        StatusMessage::WriteRefused("UnknownSpace(SpaceId(9))".to_string())
    );
    // Resume, toggle, instruction steps, and freeze re-apply ride
    // the same drain.
    let resumed = session.debug_drain(&[DebugAction::Resume], &input);
    assert_eq!(resumed.display.status, StatusMessage::Resume);
    // An empty batch on the running core reports running.
    let running = session.debug_drain(&[], &input);
    assert_eq!(running.display.status, StatusMessage::Running);
    let toggled = session.debug_drain(&[DebugAction::TogglePause], &input);
    assert_eq!(toggled.display.status, StatusMessage::Paused);
    let instr = session.debug_drain(&[DebugAction::StepInstr], &input);
    assert!(matches!(instr.display.status, StatusMessage::Stepped(_)));
    // Toggling while paused resumes back; pause again for the
    // deterministic reads below.
    let toggled_back = session.debug_drain(&[DebugAction::TogglePause], &input);
    assert_eq!(toggled_back.display.status, StatusMessage::Resume);
    session.debug_drain(&[DebugAction::Pause], &input);
    let mut frozen = drain_input();
    frozen.freeze = Some((0x30, 0xBB));
    session.debug_drain(&[DebugAction::Refresh], &frozen);
    assert_eq!(
        session.debug_read_byte(nerust_core_traits::debugger::SpaceId(0), 0x30),
        Some(0xBB)
    );
    // Register write round-trips the same way (wording is rendered
    // frontend-side; one spot-check pins the end-to-end text).
    let mut targeted = drain_input();
    targeted.reg_target = Some("a");
    let wrote = session.debug_drain(&[DebugAction::RegisterWrite(7)], &targeted);
    assert_eq!(
        wrote.display.status,
        StatusMessage::RegisterWrote {
            name: "a",
            value: 7
        }
    );
    assert_eq!(
        wrote.display.status.render(AppLanguage::English),
        "wrote 0x0007 to register a"
    );
    // Unknown names refuse loudly.
    assert_eq!(
        session.debug_write_register("bogus", 0),
        StatusMessage::RegisterRefused("Unsupported".to_string())
    );
    let after = session.debug_snapshot(
        Some(nerust_core_traits::debugger::SpaceId(0)),
        0,
        None,
        crate::debug::ImageNeed::Skip,
        None,
    );
    assert_eq!(after.regs[0], ("a", 7));
}

#[test]
fn debug_drain_register_write_reports_loudly_without_core() {
    use crate::debug::{DebugAction, DebugDrainInput};
    use nerust_core_traits::debugger::SpaceId;
    let registry = Arc::new(SystemRegistry::new(vec![Arc::new(MockFactory)]));
    let audio_registry = Arc::new(nerust_core_traits::audio::AudioBackendRegistry::new());
    let session = SessionHandle::new_ephemeral(test_capabilities(), registry, audio_registry);
    let input = DebugDrainInput {
        space: Some(SpaceId(0)),
        mem_addr: 0,
        dis_addr: None,
        watch: None,
        freeze: None,
        reg_target: Some("r0"),
        prev_dump_rows: &[],
        need_images: false,
    };
    // Register writes ride the drain like memory commits: without a
    // core the refusal is loud, never silent.
    let output = session.debug_drain(&[DebugAction::RegisterWrite(0x42)], &input);
    assert_eq!(output.display.status, StatusMessage::NoCore);
    assert_eq!(
        output.display.status.render(AppLanguage::Japanese),
        "コアなし"
    );
    // No target, no write: the batch stays a pure re-read.
    let untargeted = DebugDrainInput {
        reg_target: None,
        ..input
    };
    let idle = session.debug_drain(&[DebugAction::RegisterWrite(0x42)], &untargeted);
    assert_eq!(idle.display.status, StatusMessage::Paused);
}

#[test]
fn drain_flight_poll_reaches_done_with_snapshot_sections() {
    use crate::debug::{DebugAction, DrainPoll};
    use std::time::{Duration, Instant};
    let session = loaded_debug_session();
    let input = drain_input();
    let mut flight = session.debug_drain_begin(&[DebugAction::Refresh], &input);
    // The UI-thread contract: one poll never blocks on the emu
    // thread, no matter how slow it is.
    let started = Instant::now();
    let first = flight.poll();
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "first poll must not park on the thread"
    );
    let output = match first {
        DrainPoll::Done(output) => output,
        DrainPoll::Pending => {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                match flight.poll() {
                    DrainPoll::Done(output) => break output,
                    DrainPoll::Pending => {
                        assert!(Instant::now() < deadline, "flight always terminates");
                        std::thread::sleep(Duration::from_millis(1));
                    }
                }
            }
        }
    };
    assert!(!output.display.dump_rows.is_empty());
    assert_eq!(output.display.status, StatusMessage::Paused);
}

#[test]
fn drain_flight_no_core_completes_on_first_poll() {
    use crate::debug::{DebugAction, DebugDrainInput, DrainPoll};
    let registry = Arc::new(SystemRegistry::new(vec![Arc::new(MockFactory)]));
    let audio_registry = Arc::new(nerust_core_traits::audio::AudioBackendRegistry::new());
    let session = SessionHandle::new_ephemeral(test_capabilities(), registry, audio_registry);
    let input = DebugDrainInput {
        space: None,
        mem_addr: 0,
        dis_addr: None,
        watch: None,
        freeze: None,
        reg_target: None,
        prev_dump_rows: &[],
        need_images: false,
    };
    // No thread crossings exist without a core: every phase resolves locally.
    let mut flight = session.debug_drain_begin(&[DebugAction::Pause, DebugAction::Refresh], &input);
    let DrainPoll::Done(output) = flight.poll() else {
        panic!("coreless flight must complete on the first poll");
    };
    assert_eq!(output.display.status, StatusMessage::NoCore);
    assert!(output.display.dump_rows.is_empty());
}

#[test]
fn live_images_flight_completes_and_resolves_locally() {
    use crate::debug::LiveImagesPoll;
    use std::time::{Duration, Instant};
    // Loaded core: spinning the flight serves the decode.
    let session = loaded_debug_session();
    let mut flight = session.debug_live_images_begin(true);
    let deadline = Instant::now() + Duration::from_secs(10);
    let live = loop {
        match flight.poll() {
            LiveImagesPoll::Done(live) => break live,
            LiveImagesPoll::Pending => {
                assert!(Instant::now() < deadline, "flight always terminates");
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    };
    assert!(live.is_some_and(|batch| batch.images.len() == 1));
    // Not requested: the first poll resolves without crossings.
    let mut idle = session.debug_live_images_begin(false);
    assert!(matches!(idle.poll(), LiveImagesPoll::Done(None)));
    // No core: the first poll resolves too (tick polling never
    // parks, so coreless viewers stay synchronous).
    let registry = Arc::new(SystemRegistry::new(vec![Arc::new(MockFactory)]));
    let audio_registry = Arc::new(nerust_core_traits::audio::AudioBackendRegistry::new());
    let coreless = SessionHandle::new_ephemeral(test_capabilities(), registry, audio_registry);
    let mut flight = coreless.debug_live_images_begin(true);
    assert!(matches!(flight.poll(), LiveImagesPoll::Done(None)));
}

#[test]
fn live_images_flight_refetches_while_running() {
    use crate::debug::LiveImagesPoll;
    use std::time::{Duration, Instant};
    // Regression: consecutive begins on a running core must refetch, not serve the first decode.
    // The mock tiles never change, so the refetch collapses to the served generation.
    let session = loaded_debug_session();
    session.debug_resume();
    assert!(!session.debug_snapshot_ready());
    fn fetch(session: &SessionHandle) -> (u64, usize) {
        let mut flight = session.debug_live_images_begin(true);
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match flight.poll() {
                LiveImagesPoll::Done(live) => {
                    break live.map(|batch| (batch.generation, batch.images.len()));
                }
                LiveImagesPoll::Pending => {
                    assert!(Instant::now() < deadline, "flight always terminates");
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
        }
        .expect("running fetch serves")
    }
    let (first_gen, first_len) = fetch(&session);
    assert_eq!(first_len, 1, "first fetch converts the decode");
    let (second_gen, second_len) = fetch(&session);
    assert_eq!(
        second_gen, first_gen,
        "static tiles keep one generation while running"
    );
    assert_eq!(
        second_len, 1,
        "identical refetch carries the held images instead of empty"
    );
    session.debug_pause();
}

/// Empty queue: the pump skips drain/channel work, reports clean,
/// and leaves no rows or modal batches behind.
#[test]
fn pump_osd_empty_queue_reports_clean() {
    use std::time::Instant;

    use crate::session::osd::{OsdManager, PushInput, TransientPolicy};

    let mut session = test_session();
    let mut manager = OsdManager::new();
    let snapshot = session.settings_snapshot().clone();
    let tick = session.tick_metrics();
    let input = || PushInput {
        policy: TransientPolicy::from(&snapshot.local.notifications),
        language: AppLanguage::English,
        now: Instant::now(),
        tick,
    };
    // test_session activates a system but loads no ROM: unpresented.
    assert!(!session.tick_metrics().loaded);
    let report = session.pump_osd(&mut manager, input());
    assert!(!report.changed);
    assert!(!report.modal_queued);
    assert!(manager.rows().is_empty());
    assert_eq!(manager.modal_pending(), 0);
    // Repeat: still clean, no accumulation.
    let report = session.pump_osd(&mut manager, input());
    assert!(!report.changed);
    assert!(!report.modal_queued);
}

/// No-ROM command failure (Error) still reaches the modal through
/// the pump: the desktop T7 behavior.
#[test]
fn pump_osd_routes_no_core_error_to_modal() {
    use std::time::Instant;

    use crate::session::osd::{OsdManager, PushInput, TransientPolicy};

    let registry = Arc::new(SystemRegistry::new(vec![Arc::new(MockFactory)]));
    let audio_registry = Arc::new(nerust_core_traits::audio::AudioBackendRegistry::new());
    let mut session = SessionHandle::new_ephemeral(test_capabilities(), registry, audio_registry);
    let mut manager = OsdManager::new();
    let snapshot = session.settings_snapshot().clone();
    let tick = session.tick_metrics();
    // No core at all: Pause fails and pushes CommandFailed (Error).
    let outcome = session.run_command(SessionCommand::Pause);
    assert!(outcome.is_err());
    let report = session.pump_osd(
        &mut manager,
        PushInput {
            policy: TransientPolicy::from(&snapshot.local.notifications),
            language: AppLanguage::English,
            now: Instant::now(),
            tick,
        },
    );
    assert!(report.modal_queued);
    let batch = manager.take_modal_batch().expect("error modal batch");
    assert!(batch.contains("Pause"));
    manager.modal_closed();
}

#[test]
fn delete_slot_without_core_reports_not_executed() {
    // No core ran anything: the outcome must not claim a deletion.
    let registry = Arc::new(SystemRegistry::new(vec![Arc::new(MockFactory)]));
    let audio_registry = Arc::new(nerust_core_traits::audio::AudioBackendRegistry::new());
    let mut session = SessionHandle::new_ephemeral(test_capabilities(), registry, audio_registry);
    let outcome = session
        .run_command(SessionCommand::DeleteSlot(1))
        .expect("delete reports an outcome");
    assert!(!outcome.executed);
    assert_eq!(outcome.slot_failure, Some(SlotOpFailure::Empty));
}

#[test]
fn report_external_error_truncates_and_labels_source() {
    use crate::session::notification::{FailureOrigin, MAX_EXTERNAL_DETAIL};

    let mut session = test_session();
    let long = "x".repeat(MAX_EXTERNAL_DETAIL + 100);
    session.report_external_error(FailureOrigin::Host, long);
    let notes = session.drain_notifications();
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].message.origin, Some(FailureOrigin::Host));
    assert_eq!(notes[0].message.detail.len(), MAX_EXTERNAL_DETAIL);
    assert_eq!(
        notes[0].level,
        crate::session::notification::NotificationLevel::Error
    );
}

/// Info without a composited frame is dropped by the pump: no generation
/// bump, no rows, no modal. Warnings still reach the modal.
#[test]
fn pump_osd_drops_info_without_frame() {
    use std::time::Instant;

    use crate::session::{
        notification::Message,
        osd::{OsdManager, PushInput, TransientPolicy},
    };

    let registry = Arc::new(SystemRegistry::new(vec![Arc::new(MockFactory)]));
    let audio_registry = Arc::new(nerust_core_traits::audio::AudioBackendRegistry::new());
    let mut session = SessionHandle::new_ephemeral(test_capabilities(), registry, audio_registry);
    assert!(!session.tick_metrics().loaded);
    let mut manager = OsdManager::new();
    let snapshot = session.settings_snapshot().clone();
    let tick = session.tick_metrics();
    let input = || PushInput {
        policy: TransientPolicy::from(&snapshot.local.notifications),
        language: AppLanguage::English,
        now: Instant::now(),
        tick,
    };
    session.notifications.push(Message::paused());
    let report = session.pump_osd(&mut manager, input());
    assert!(!report.changed);
    assert!(!report.modal_queued);
    assert!(manager.rows().is_empty());
    assert_eq!(manager.modal_pending(), 0);
    session
        .notifications
        .push(Message::persistence_unavailable());
    let report = session.pump_osd(&mut manager, input());
    assert!(report.modal_queued);
    assert_eq!(manager.modal_pending(), 1);
}

/// Cached frame data (title, history rows, touch overlay) rebuilds only on key change.
#[test]
fn cached_frame_data_rebuilds_only_on_key_change() {
    use crate::session::notification::Message;

    let mut session = test_session();
    let tick = session.tick_metrics();
    // Title cache: same tick serves the stored string.
    let first = session.window_title_cached(&tick).to_string();
    assert_eq!(session.window_title_cached(&tick), first);
    assert_eq!(first, session.window_title(&tick));
    // History cache: same seq and language reuses the stored rows.
    session.notifications.push(Message::paused());
    let rows = session.notification_history_lines_cached(AppLanguage::English);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].text, "Paused");
    let again = session.notification_history_lines_cached(AppLanguage::English);
    assert_eq!(again.len(), 1);
    // Narrow settings adapters read the snapshot without the manager.
    let chrome = session.chrome();
    assert_eq!(
        chrome,
        crate::session::osd::OsdChrome::from(&session.settings_snapshot().local.notifications)
    );
    let policy = session.transient_policy();
    assert_eq!(
        policy.error_modal,
        session.settings_snapshot().local.notifications.error_modal
    );
    // Overlay builds on demand: the revision rides straight through.
    let model = session.touch_overlay_model(7);
    assert_eq!(model.revision, 7);
    assert_eq!(session.touch_overlay_model(8).revision, 8);
}

/// The tao/gtk `String` take path redelivers structured batches under new settings.
/// A requeued taken batch re-renders in the new language; a disabled level suppresses it.
#[test]
fn taken_string_batch_requeued_applies_new_language_and_level_filter() {
    use crate::session::notification::Message;
    use crate::session::osd::{OsdManager, PushInput, TransientPolicy};
    use std::time::Instant;

    let mut session = test_session();
    let mut manager = OsdManager::new();
    let snapshot = session.settings_snapshot().clone();
    let tick = session.tick_metrics();
    assert!(
        !tick.loaded,
        "test session loads no ROM: unpresented channel"
    );
    let now = Instant::now();
    // Warning over the unpresented channel routes to modal as a structured batch.
    session
        .notifications
        .push(Message::persistence_unavailable());
    let report = session.pump_osd(
        &mut manager,
        PushInput {
            policy: TransientPolicy::from(&snapshot.local.notifications),
            language: AppLanguage::English,
            now,
            tick,
        },
    );
    assert!(report.modal_queued);
    let first = manager
        .take_modal_batch()
        .expect("structured batch as String");
    assert!(first.contains("Saves unavailable"), "{first}");
    // Interrupt before ack: the structured batch goes back, not text.
    assert!(manager.modal_queue().requeue_showing());
    // New settings: Japanese, warnings still on. Redelivery translates.
    session.pump_osd(
        &mut manager,
        PushInput {
            policy: TransientPolicy::from(&snapshot.local.notifications),
            language: AppLanguage::Japanese,
            now,
            tick,
        },
    );
    let second = manager.take_modal_batch().expect("redelivery");
    assert!(second.contains("保存機能が利用できません"), "{second}");
    // New settings: Japanese, warnings off. Redelivery is suppressed.
    manager.modal_queue().requeue_showing();
    let off = TransientPolicy {
        warning_enabled: false,
        ..TransientPolicy::from(&snapshot.local.notifications)
    };
    session.pump_osd(
        &mut manager,
        PushInput {
            policy: off,
            language: AppLanguage::Japanese,
            now,
            tick,
        },
    );
    assert_eq!(manager.take_modal_batch(), None);
}
