mod bridge;
mod chrome_port;
mod dialog_coordinator;
mod error_dialog;
mod foreground_controller;
mod input_router;
mod lifecycle;
mod media_loader;
mod menu;
mod osd;
mod peripheral_sync;
mod picker;
mod render_sync;
mod saf;
mod settings;
mod settings_apply;
mod settings_bridge;
mod settings_views;
mod storage;
mod touch_layout;
mod touch_tracker;

use std::{ffi::c_void, path::PathBuf, rc::Rc, sync::Arc, time::Instant};

use jni::{jni_sig, jni_str};
use nerust_core_traits::audio::AudioBackendRegistry;
use nerust_gui_runtime::{
    settings::{
        BackendPresentationCapabilities, HostBackendCapabilities, HostWindowCapabilities,
        SettingsPaths, SettingsSnapshot,
    },
    shell::NativeShellState,
};
use nerust_gui_shell::{
    registry::SystemRegistry,
    session::{
        KeyboardShortcut, SessionError, SessionHandle,
        access::{
            PauseControl, ResetControl, SessionControl, SettingsResult, SlotIo, SlotNav,
            dispatch_session_action,
        },
        commands::{SessionCommand, SessionCommandOutcome},
        notification::FailureOrigin,
        osd::TickMetrics,
        persistence::PersistenceBackends,
    },
};
use nerust_render_traits::renderer::PipelineFactory;
use nerust_settings_core::model::shared::StoragePolicy;
use winit::{
    application::ApplicationHandler,
    event::{ElementState, WindowEvent},
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop},
    keyboard::{KeyCode, NativeKeyCode, PhysicalKey},
    platform::android::{EventLoopBuilderExtAndroid, activity::AndroidApp},
    window::WindowId,
};

/// Re-exported for the post-loop exit decision in lib.rs: the bridge
/// module itself stays private to this module.
pub(crate) use self::bridge::take_user_exit_request;
use self::{
    bridge::RomPickerResult,
    dialog_coordinator::{DialogCoordinator, ScreenSource},
    input_router::InputRouter,
    lifecycle::Lifecycle,
    peripheral_sync::PeripheralSync,
    render_sync::RenderSync,
    storage::AndroidStorage,
};
use crate::{
    bridge_events::{FrontendEvent, MenuAction},
    error_dialog_controller::{DismissTransition, ShowTransition},
};
use nerust_input_traits::{GamepadEvent, GamepadMotion};

pub(super) fn register_main_activity_natives(
    env: &mut jni::Env<'_>,
) -> Result<(), jni::errors::Error> {
    let class = env.find_class(jni_str!("io/github/chalharu/nerust/MainActivity"))?;
    let methods = unsafe {
        [
            jni::NativeMethod::from_raw_parts(
                jni_str!("onFilePickerResult"),
                jni_str!("(Ljava/lang/String;)V"),
                picker::Java_io_github_chalharu_nerust_MainActivity_onFilePickerResult
                    as *mut c_void,
            ),
            jni::NativeMethod::from_raw_parts(
                jni_str!("onMenuAction"),
                jni_str!("(Ljava/lang/String;)V"),
                menu::Java_io_github_chalharu_nerust_MainActivity_onMenuAction as *mut c_void,
            ),
            jni::NativeMethod::from_raw_parts(
                jni_str!("onErrorDialogDismissed"),
                jni_str!("(J)V"),
                menu::Java_io_github_chalharu_nerust_MainActivity_onErrorDialogDismissed
                    as *mut c_void,
            ),
            jni::NativeMethod::from_raw_parts(
                jni_str!("onDirectoryPickerResult"),
                jni_str!("(Ljava/lang/String;)V"),
                picker::Java_io_github_chalharu_nerust_MainActivity_onDirectoryPickerResult
                    as *mut c_void,
            ),
            jni::NativeMethod::from_raw_parts(
                jni_str!("onActivityDestroyed"),
                jni_str!("(Z)V"),
                bridge::Java_io_github_chalharu_nerust_MainActivity_onActivityDestroyed
                    as *mut c_void,
            ),
            jni::NativeMethod::from_raw_parts(
                jni_str!("pushSystemLocale"),
                jni_str!("(Ljava/lang/String;)V"),
                settings_bridge::Java_io_github_chalharu_nerust_MainActivity_pushSystemLocale
                    as *mut c_void,
            ),
            jni::NativeMethod::from_raw_parts(
                jni_str!("nativeIsEmulationPaused"),
                jni_str!("()Z"),
                menu::Java_io_github_chalharu_nerust_MainActivity_nativeIsEmulationPaused
                    as *mut c_void,
            ),
            jni::NativeMethod::from_raw_parts(
                jni_str!("nativeSlotList"),
                jni_str!("()Ljava/lang/String;"),
                menu::Java_io_github_chalharu_nerust_MainActivity_nativeSlotList as *mut c_void,
            ),
            jni::NativeMethod::from_raw_parts(
                jni_str!("onSystemInsetsChanged"),
                jni_str!("([I)V"),
                bridge::Java_io_github_chalharu_nerust_MainActivity_onSystemInsetsChanged
                    as *mut c_void,
            ),
        ]
    };
    unsafe { env.register_native_methods(class, &methods)? };

    // The standalone slot screen reads the same vault and feeds the same
    // menu lane from its own activity class.
    let slot_class = env.find_class(jni_str!("io/github/chalharu/nerust/SlotActivity"))?;
    let slot_methods = unsafe {
        [jni::NativeMethod::from_raw_parts(
            jni_str!("sendSlotAction"),
            jni_str!("(Ljava/lang/String;)V"),
            menu::Java_io_github_chalharu_nerust_SlotActivity_sendSlotAction as *mut c_void,
        )]
    };
    unsafe { env.register_native_methods(slot_class, &slot_methods)? };

    // The standalone settings screen talks to the same vault from its own
    // activity class, so the same callbacks are bound there too.
    let settings_class = env.find_class(jni_str!("io/github/chalharu/nerust/SettingsActivity"))?;
    let settings_methods = unsafe {
        [
            jni::NativeMethod::from_raw_parts(
                jni_str!("onSettingsDialogResult"),
                jni_str!("(Ljava/lang/String;)V"),
                settings_bridge::Java_io_github_chalharu_nerust_SettingsActivity_onSettingsDialogResult
                    as *mut c_void,
            ),
            jni::NativeMethod::from_raw_parts(
                jni_str!("nativeSettingsCommand"),
                jni_str!("(Ljava/lang/String;)Ljava/lang/String;"),
                settings_bridge::Java_io_github_chalharu_nerust_SettingsActivity_nativeSettingsCommand
                    as *mut c_void,
            ),
            jni::NativeMethod::from_raw_parts(
                jni_str!("nativeHardwareKey"),
                jni_str!("(ILjava/lang/String;Z)Ljava/lang/String;"),
                settings_bridge::Java_io_github_chalharu_nerust_SettingsActivity_nativeHardwareKey
                    as *mut c_void,
            ),
            jni::NativeMethod::from_raw_parts(
                jni_str!("nativeMotionCapture"),
                jni_str!("(Ljava/lang/String;FF)Ljava/lang/String;"),
                settings_bridge::Java_io_github_chalharu_nerust_SettingsActivity_nativeMotionCapture
                    as *mut c_void,
            ),
        ]
    };
    unsafe { env.register_native_methods(settings_class, &settings_methods) }
}

pub(super) fn run(
    app: AndroidApp,
    system_registry: Arc<SystemRegistry>,
    audio_registry: Arc<AudioBackendRegistry>,
    gpu_factory: Rc<dyn PipelineFactory>,
) -> Result<(), String> {
    // Best-effort re-registration from the native thread; the system classloader
    // may fail it. Primary registration happens in JNI_OnLoad.
    let vm = unsafe { jni::JavaVM::from_raw(app.vm_as_ptr() as _) };
    if let Err(error) = vm.attach_current_thread(register_main_activity_natives) {
        log::warn!("native re-registration skipped (expected on native thread): {error:?}");
    }

    let frontend_app = app.clone();
    let init_fail_app = app.clone();
    let storage_root = app
        .internal_data_path()
        .ok_or_else(|| "Android internal data path is unavailable".to_string())?;
    log::info!(
        "android::run: opening Android storage under {}",
        storage_root.join("nerust").display()
    );
    let storage = AndroidStorage::open(storage_root.join("nerust"))?;
    let mut builder = EventLoop::<()>::with_user_event();
    builder.with_android_app(app);
    let event_loop = builder
        .build()
        .map_err(|error| format!("failed to build Android event loop: {error}"))?;
    bridge::bind_event_loop(event_loop.create_proxy());
    bridge::clear_queues();
    event_loop.set_control_flow(ControlFlow::Wait);

    let mut state = match AndroidFrontend::try_new(
        frontend_app,
        storage,
        storage_root.join("nerust"),
        system_registry,
        audio_registry,
        gpu_factory,
    ) {
        Ok(state) => state,
        Err(error) => {
            // No event loop exists yet, so no error-dialog queue to drain.
            // Toast the cause, then finish the activity instead of aborting.
            log::error!("android::run: frontend init failed: {error}");
            let message = format!("Startup failed: {error}");
            show_toast(&init_fail_app, &message);
            bridge::post_to_activity(
                &init_fail_app,
                "finish Android activity after init failure",
                |env, activity| {
                    bridge::call_bridge_method(
                        env,
                        &activity,
                        &bridge::methods::FINISH_ACTIVITY,
                        &[],
                    )?;
                    Ok(())
                },
                None,
            );
            return Err(error);
        }
    };
    log::info!("android::run: entering Android event loop");
    event_loop
        .run_app(&mut state)
        .map_err(|error| format!("Android event loop failed: {error}"))
}

fn show_toast(app: &AndroidApp, message: &str) {
    // Toasts need the Java main thread; the event-loop thread has no Looper.
    // A silent failure would hide save/load failures from the user.
    let message = message.to_string();
    bridge::post_to_activity(
        app,
        "show Android toast",
        move |env, activity| {
            let toast_class = env.find_class(jni_str!("android/widget/Toast"))?;
            let text = env.new_string(&message)?;
            let toast = env.call_static_method(
                &toast_class,
                jni_str!("makeText"),
                jni_sig!(
                    "(Landroid/content/Context;Ljava/lang/CharSequence;I)Landroid/widget/Toast;"
                ),
                &[
                    jni::objects::JValue::Object(&activity),
                    jni::objects::JValue::Object(text.as_ref()),
                    jni::objects::JValue::Int(0),
                ],
            )?;
            let toast_obj = toast.l()?;
            env.call_method(&toast_obj, jni_str!("show"), jni_sig!("()V"), &[])?;
            Ok(())
        },
        None,
    );
}

/// Injected screen truth: the settings bridge pending id.
/// The coordinator queries this instead of holding a cached bool.
struct FrontendScreen;

impl ScreenSource for FrontendScreen {
    fn is_settings_open(&self) -> bool {
        settings::is_dialog_open()
    }
}

/// Session-owned core: handle, storage, shell, and GPU factory.
struct SessionCore {
    session: SessionHandle,
    storage: AndroidStorage,
    shell: NativeShellState,
    gpu_factory: Rc<dyn PipelineFactory>,
}

/// Live chrome: input routing, peripherals, and the OSD layer.
struct Chrome {
    input: InputRouter,
    peripherals: PeripheralSync,
    osd: osd::AndroidOsd,
}

/// Foreground flow: lifecycle, dialogs, and window/renderer sync.
struct Flow {
    lifecycle: Lifecycle,
    dialogs: DialogCoordinator<FrontendScreen>,
    render_sync: RenderSync,
}

struct AndroidFrontend {
    app: AndroidApp,
    core: SessionCore,
    chrome: Chrome,
    flow: Flow,
    is_resumed: bool,
    pending_storage_settings: Option<SettingsSnapshot>,
    pending_legacy_digest: Option<[u8; 32]>,
    event_scratch: Vec<FrontendEvent>,
}

impl AndroidFrontend {
    /// Fallible constructor: returns the error so `run()` can toast + finish the activity.
    fn try_new(
        app: AndroidApp,
        storage: AndroidStorage,
        settings_root: PathBuf,
        system_registry: Arc<SystemRegistry>,
        audio_registry: Arc<AudioBackendRegistry>,
        gpu_factory: Rc<dyn PipelineFactory>,
    ) -> Result<Self, String> {
        log::info!("AndroidFrontend::try_new: building frontend state");
        let capabilities = HostBackendCapabilities {
            window: HostWindowCapabilities {
                remembers_window_size: false,
                supports_fullscreen_default: false,
                supports_scaling: false,
            },
            presentation: Some(BackendPresentationCapabilities {
                supports_vsync: true,
            }),
        };
        let settings_paths =
            SettingsPaths::new(settings_root.join("config"), settings_root.join("data"));
        let mut session = SessionHandle::new_with_settings_paths(
            capabilities,
            system_registry.clone(),
            audio_registry.clone(),
            settings_paths,
        )
        .map_err(|error| format!("failed to create Android session: {error:?}"))?;
        session.configure_persistence_backends(PersistenceBackends {
            slot: Box::new(saf::AndroidStorageBackend::new(app.clone())),
            autosave: Box::new(saf::AndroidStorageBackend::new(app.clone())),
            mapper: Box::new(saf::AndroidStorageBackend::new(app.clone())),
        });
        if !storage.storage_policy_migration_completed() {
            let mut next = session.settings_snapshot().clone();
            if next.shared.persistence.storage_policy == StoragePolicy::Sidecar {
                next.shared.persistence.storage_policy = StoragePolicy::AppSharedData;
                if let Err(error) = session.apply_settings(next) {
                    log::error!(
                        "failed to migrate Android persistence to app shared data: {error}"
                    );
                } else if let Err(error) = storage.complete_storage_policy_migration() {
                    log::warn!("{error}");
                }
            } else if let Err(error) = storage.complete_storage_policy_migration() {
                log::warn!("{error}");
            }
        }
        let restore_pending = storage.has_restore_pending();
        // Stateless settings screen: the view model is rebuilt per JNI call
        // against the vault draft, so only factories and probed rates are shared.
        settings::install_vm_deps(
            system_registry.all().to_vec(),
            session
                .audio_registry()
                .supported_rates()
                .iter()
                .copied()
                .collect(),
        );
        let frontend = Self {
            app,
            core: SessionCore {
                session,
                storage,
                shell: NativeShellState::new(),
                gpu_factory,
            },
            chrome: Chrome {
                input: InputRouter::new(),
                peripherals: PeripheralSync::new(),
                osd: osd::AndroidOsd::new(),
            },
            flow: Flow {
                lifecycle: Lifecycle::new(restore_pending),
                dialogs: DialogCoordinator::new(FrontendScreen),
                render_sync: RenderSync::new(),
            },
            is_resumed: false,
            pending_storage_settings: None,
            pending_legacy_digest: None,
            event_scratch: Vec::new(),
        };
        if frontend.flow.lifecycle.restore_pending() {
            log::info!(
                "AndroidFrontend::try_new: restore_pending flag found; will attempt lifecycle state restore at foreground resume"
            );
        }
        frontend.refresh_dialog_caches();
        log::info!("AndroidFrontend::try_new: ready");
        Ok(frontend)
    }

    /// Refresh orientation from the live snapshot; the screen itself is
    /// stateless and rebuilt from the snapshot on every open.
    fn refresh_dialog_caches(&self) {
        settings::apply_screen_orientation(
            &self.app,
            self.core
                .session
                .settings_snapshot()
                .local
                .screen_orientation,
        );
    }

    fn handle_picker_result(&mut self, event_loop: &ActiveEventLoop, result: RomPickerResult) {
        match result {
            RomPickerResult::Selected(uri) => {
                log::info!("handle_picker_result: picker returned URI; fetching off-thread");
                // Document/SAF I/O blocks: fetch on a worker thread and
                // dispatch the completed buffer when it publishes RomBytes.
                picker::spawn_document_fetch(self.app.clone(), uri, false);
            }
            RomPickerResult::RomBytes {
                uri,
                file_name,
                bytes,
                digest,
                restore_hidden_state,
            } => {
                log::info!(
                    "handle_picker_result: worker delivered {} bytes for {uri}",
                    bytes.len()
                );
                if let Err(error) = self.open_rom_from_bytes(
                    event_loop,
                    &uri,
                    &file_name,
                    bytes,
                    digest,
                    restore_hidden_state,
                ) {
                    log::error!("{error}");
                    self.core.session.report_external_error(
                        nerust_gui_shell::session::notification::FailureOrigin::Selection,
                        error,
                    );
                }
            }
            RomPickerResult::LibraryBytes { id, bytes, digest } => {
                log::info!(
                    "handle_picker_result: worker delivered {} bytes for library id={id}",
                    bytes.len()
                );
                if let Err(error) = self.open_library_from_bytes(event_loop, &id, bytes, digest) {
                    log::error!("{error}");
                    self.discard_restore_state();
                }
            }
            RomPickerResult::RestoreDocumentFailed(error) => {
                log::warn!("handle_picker_result: lifecycle document fetch failed: {error}");
                self.core.session.report_external_error(
                    nerust_gui_shell::session::notification::FailureOrigin::Restore,
                    "Previous ROM is unavailable; open it again".to_string(),
                );
                log::info!(
                    "handle_picker_result: preserving hidden state until the ROM URI is reconnected"
                );
            }
            RomPickerResult::RestoreLibraryFailed(error) => {
                log::warn!("handle_picker_result: lifecycle library fetch failed: {error}");
                self.discard_restore_state();
            }
            RomPickerResult::Failed(error) => {
                log::error!("{error}");
                self.core.session.report_external_error(
                    nerust_gui_shell::session::notification::FailureOrigin::Selection,
                    error,
                );
            }
            RomPickerResult::TreeSelected(uri) => {
                let Some(mut next) = self.pending_storage_settings.take() else {
                    log::warn!("ignoring unexpected Android directory picker result");
                    return;
                };
                next.shared.persistence.storage_document_tree_uri = Some(uri);
                self.execute_settings_apply(next);
            }
            RomPickerResult::Cancelled => {
                self.pending_storage_settings = None;
                log::info!("handle_picker_result: picker dismissed");
            }
        }
    }

    fn save_lifecycle_state(&mut self) {
        // Auto-pause only with a pausable session; the predicate
        // pins the contract (host-tested in `lifecycle_decision`).
        let tick = self.core.session.tick_metrics();
        if self.flow.lifecycle.should_auto_pause(tick.can_pause()) {
            self.pause();
            self.flow.lifecycle.set_auto_paused(true);
            log::info!("save_lifecycle_state: auto-paused session");
        }
        log::info!(
            "save_lifecycle_state: paused={} lifecycle_auto_paused={} restore_pending={}",
            tick.paused,
            self.flow.lifecycle.auto_paused(),
            self.flow.lifecycle.restore_pending()
        );
        self.core.session.clear_input();
        self.chrome
            .input
            .reset_touch_tracking(&mut self.core.session, &self.app);
        // Pure decision; the frontend executes marker and session I/O.
        // A fetch killed by the suspend reset keeps the marker for resume refetch.
        let saved_hidden = self.core.session.save_hidden_lifecycle_state();
        let fetch_outstanding = picker::has_pending_result();
        match self
            .flow
            .lifecycle
            .save_decision(saved_hidden, fetch_outstanding)
        {
            crate::lifecycle_decision::SuspendFileAction::Touch => {
                self.core.storage.touch_restore_pending();
                log::info!("save_lifecycle_state: hidden lifecycle state saved");
            }
            crate::lifecycle_decision::SuspendFileAction::Clear => {
                self.core.session.clear_hidden_lifecycle_state();
                self.core.storage.clear_restore_pending();
                log::info!("save_lifecycle_state: no hidden lifecycle state was produced");
            }
        }
        self.core.session.flush_before_exit();
        log::info!("save_lifecycle_state: flushed session state");
    }

    fn release_window_resources(&mut self) {
        self.release_surface_resources();
        self.flow.render_sync.release_window_resources();
    }

    fn release_surface_resources(&mut self) {
        self.flow.render_sync.release_renderer();
        self.chrome
            .input
            .rebuild_overlay(&self.core.session, &self.app, None);
        self.chrome
            .input
            .reset_touch_tracking(&mut self.core.session, &self.app);
        // Surface loss releases pads event-fully (other sources holding
        // the same field stay asserted); keyboards keep their holds.
        self.core.session.release_pad_presses();
        self.core.shell.needs_redraw = true;
    }

    fn handle_surface_close(&mut self) {
        log::warn!("handle_surface_close: surface closed");
        picker::reset_transient();
        self.save_lifecycle_state();
        self.release_window_resources();
        if self.is_resumed {
            self.flow.lifecycle.begin_foreground_resume();
        }
    }

    /// Shared unload path for Exit and Unload: drop the hidden snapshot,
    /// the restore marker, and the loaded ROM.
    fn unload_for_exit(&mut self) {
        picker::reset_transient();
        self.discard_restore_state();
        if self.core.session.tick_metrics().loaded {
            self.core.session.clear_hidden_lifecycle_state();
            self.core.storage.clear_restore_pending();
            if let Err(error) = self.core.session.unload() {
                log::warn!("failed to unload session: {error}");
            }
        }
    }

    fn request_open_rom(&mut self) {
        match picker::request_open_document(&self.app) {
            Ok(true) => {}
            Ok(false) => {
                log::warn!("Android ROM picker request ignored while it is already open");
            }
            Err(error) => {
                log::error!("{error}");
                // JNI picker failures surface in the error dialog queue,
                // not just logcat: mobile has no stderr to inspect.
                self.core
                    .session
                    .report_external_error(FailureOrigin::Host, error);
            }
        }
    }

    fn request_settings_dialog(&mut self) {
        let snapshot = self.core.session.settings_snapshot().clone();
        match settings::request_show_settings_dialog(&self.app, &snapshot) {
            Ok(true) => {}
            Ok(false) => {
                log::debug!("Android settings dialog already open");
            }
            Err(error) => {
                log::error!("{error}");
            }
        }
        // Every screen gate queries the bridge pending id.
    }

    fn handle_menu_action(&mut self, event: FrontendEvent, tick: TickMetrics) {
        log::debug!("AndroidFrontend::handle_menu_action: {:?}", event);
        // Exhaustive over the event: a new variant fails to compile here.
        // Handlers must not re-lock; `tick` comes from the single per-pass lock.
        match event {
            FrontendEvent::Menu(action) => match action {
                MenuAction::ControllerInput {
                    device_id,
                    button,
                    pressed,
                } => {
                    if let Some(shortcut) = self.chrome.input.apply_physical_controller_input(
                        &mut self.core.session,
                        device_id,
                        button,
                        pressed,
                    ) {
                        self.dispatch_shortcut(shortcut);
                    }
                }
                MenuAction::AnalogInput {
                    device_id,
                    axis,
                    value,
                } => {
                    if let Some(shortcut) = self.chrome.input.apply_physical_controller_axis(
                        &mut self.core.session,
                        device_id,
                        axis,
                        value,
                    ) {
                        self.dispatch_shortcut(shortcut);
                    }
                }
                MenuAction::DeviceAdded {
                    device_id,
                    descriptor,
                } => {
                    // Same single entry as buttons and axes: identity
                    // resolves in the session, not at this edge.
                    self.core.session.apply_gamepad_event(
                        device_id,
                        GamepadEvent::Connected {
                            descriptor,
                            name: None,
                        },
                    );
                    // Mirror the session order into the vault and re-sort
                    // the display list: a scan that raced ahead of this
                    // event stays sorted by the last mirror until now.
                    let order = self.core.session.pad_descriptors().to_vec();
                    bridge::with_settings(|state| {
                        state.pad_order = order;
                        settings_views::sort_gamepads_by_order(
                            &mut state.gamepads,
                            &state.pad_order,
                        );
                    });
                }
                MenuAction::DeviceRemoved { device_id } => {
                    self.core
                        .session
                        .apply_gamepad_event(device_id, GamepadEvent::Disconnected);
                }
                MenuAction::CartridgeMotion { x, y } => {
                    // Same lane as keys and axes: the UI thread never
                    // touches the session, and ordering is preserved.
                    self.core.session.apply_motion(GamepadMotion {
                        gyro: [0.0; 3],
                        accel: [x, y, 0.0],
                    });
                }
                MenuAction::CreateSlot => {
                    let _ = self.exec(SessionCommand::CreateSlot);
                }
                MenuAction::DeleteSlot(slot_id) => {
                    let _ = self.exec(SessionCommand::DeleteSlot(slot_id));
                    // Event-driven refresh: the vault mirror is current now,
                    // so push it. No Kotlin polling.
                    let fresh = menu::query_slot_list_json();
                    bridge::post_to_activity(
                        &self.app,
                        "push refreshed slot list",
                        move |env, activity| {
                            let fresh = env.new_string(fresh)?;
                            bridge::call_bridge_method(
                                env,
                                &activity,
                                &bridge::methods::ON_SLOT_LIST_CHANGED,
                                &[jni::objects::JValue::Object(fresh.as_ref())],
                            )?;
                            Ok(())
                        },
                        None,
                    );
                }
                MenuAction::TouchGate { respond } => {
                    self.chrome
                        .input
                        .set_touch_respond(&mut self.core.session, &self.app, respond);
                }
                MenuAction::Exit => {
                    self.unload_for_exit();
                    self.core.session.flush_before_exit();
                    // User-initiated: the following destroy must end the process,
                    // including under instrumentation teardown.
                    bridge::request_user_exit();
                    // Fire-and-forget: the activity teardown never
                    // blocks the event thread on a JNI round-trip.
                    bridge::post_to_activity(
                        &self.app,
                        "finish Android activity on exit",
                        |env, activity| {
                            bridge::call_bridge_method(
                                env,
                                &activity,
                                &bridge::methods::FINISH_ACTIVITY,
                                &[],
                            )?;
                            Ok(())
                        },
                        None,
                    );
                }
                MenuAction::Unload => {
                    self.unload_for_exit();
                    self.core.session.clear_display();
                    // Unload drops the ROM but keeps the window: refresh the
                    // overlay so the loaded-gated rebuild pushes empty zones
                    // instead of leaving the previous ROM's behind.
                    self.chrome.input.rebuild_overlay(
                        &self.core.session,
                        &self.app,
                        self.flow.render_sync.window_size(),
                    );
                    self.flow.render_sync.request_redraw(&mut self.core.shell);
                }
                MenuAction::LoadState => {
                    let _ = self.exec(SessionCommand::LoadActiveSlot);
                }
                MenuAction::OpenRom => self.request_open_rom(),
                MenuAction::OpenSettings => self.request_settings_dialog(),
                MenuAction::OrientationChanged => {
                    // Rotation: rebuild the touch overlay even without a Resized event.
                    // Idempotent with the Resized path.
                    self.chrome.input.rebuild_overlay(
                        &self.core.session,
                        &self.app,
                        self.flow.render_sync.window_size(),
                    );
                    self.flow.render_sync.request_redraw(&mut self.core.shell);
                }
                MenuAction::Reset => self.reset(),
                MenuAction::SaveState => {
                    let _ = self.exec(SessionCommand::SaveActiveSlotOrNew);
                }
                MenuAction::SelectSlot(slot_id) => {
                    let _ = self.exec(SessionCommand::SelectActiveSlot(slot_id));
                }
                MenuAction::TogglePause => self.toggle_pause(),
            },
            FrontendEvent::MenuBatch(batch) => {
                for action in batch {
                    let MenuAction::AnalogInput {
                        device_id,
                        axis,
                        value,
                    } = action
                    else {
                        continue;
                    };
                    if let Some(shortcut) = self.chrome.input.apply_physical_controller_axis(
                        &mut self.core.session,
                        device_id,
                        axis,
                        value,
                    ) {
                        self.dispatch_shortcut(shortcut);
                    }
                }
            }
            FrontendEvent::ErrorDialogDismissed(id) => self.handle_error_dialog_dismissed(id, tick),
        }
    }

    /// Show the oldest queued error unless suspended, showing, or settings owns the screen.
    /// Takes the pass tick (one metrics lock per pass).
    fn maybe_show_error_dialog(&mut self, tick: TickMetrics) {
        let request = self.chrome.osd.with_modal(|queue| {
            self.flow
                .dialogs
                .poll_error_dialog(queue, self.is_resumed, tick)
        });
        let Some(transition) = request else {
            return;
        };
        // Shell opened before the fire-and-forget request; a failed
        // bridge synthesizes dismiss, so the cap is a backstop.
        let ShowTransition::Present { auto_pause } = transition;
        if auto_pause {
            self.pause();
        }
        if let (Some(id), Some(detail)) = (
            self.flow.dialogs.current_id(),
            self.flow.dialogs.current_detail(),
        ) {
            error_dialog::request_show_error_dialog(&self.app, id, detail);
        }
    }

    /// Dismiss hook: resumes only our own auto-pause, then shows the next queued error.
    /// `tick` is the pass tick; this handler must not take a second metrics lock.
    fn handle_error_dialog_dismissed(
        &mut self,
        id: crate::error_dialog_controller::DialogRequestId,
        tick: TickMetrics,
    ) {
        // Bridge truth here: a settings dialog may have opened over the
        // error since the last event.
        let transition = self.chrome.osd.with_modal(|queue| {
            self.flow
                .dialogs
                .on_dismissed(id, queue, self.is_resumed, tick)
        });
        match transition {
            DismissTransition::Idle => {}
            DismissTransition::Reshow => {
                self.maybe_show_error_dialog(tick);
            }
            DismissTransition::ResumeAndReshow => {
                self.resume();
                let current_tick = self.core.session.tick_metrics();
                self.maybe_show_error_dialog(current_tick);
            }
        }
    }

    fn maybe_refresh_title(&mut self, now: Instant) {
        if self.core.shell.should_refresh_title(now)
            && let Some(window) = self.flow.render_sync.cloned_window()
        {
            let tick = self.core.session.tick_metrics();
            window.set_title(&self.core.session.window_title_cached(&tick));
        }
    }

    fn exec(&mut self, cmd: SessionCommand) -> Option<SessionCommandOutcome> {
        match self.core.session.run_command(cmd) {
            Ok(o) => {
                if o.needs_redraw {
                    self.flow.render_sync.request_redraw(&mut self.core.shell);
                }
                // Single choke point for every pause mutation (drawer toggle,
                // shortcuts, auto-pause, error dialogs): republish so the
                // drawer query below never reads stale truth. The slot list
                // rides along: cloned summaries, no I/O on this path.
                bridge::with_settings(|state| {
                    state.emulation_paused = self.core.session.tick_metrics().paused;
                    state.slots = self.core.session.slots().to_vec();
                    state.active_slot = self.core.session.active_slot_id();
                });
                Some(o)
            }
            Err(error) => {
                // Mobile has no stderr: a silent None looks like success.
                // The warn keeps the transport cause in logcat.
                log::warn!("Android exec {cmd:?} failed: {error}");
                None
            }
        }
    }
}

impl PauseControl for AndroidFrontend {
    fn pause(&mut self) {
        self.exec(SessionCommand::Pause);
    }

    fn resume(&mut self) {
        self.exec(SessionCommand::Resume);
        self.chrome.peripherals.mark_dirty();
    }

    fn toggle_pause(&mut self) {
        self.exec(SessionCommand::TogglePause);
    }
}

/// Shared shortcut tail for pad buttons and hardware keys: the session
/// resolves the press to a shortcut (or gameplay); this side executes the
/// session half. Chrome-only actions (fullscreen, debugger) have no
/// Android target and stay ignored, like the desktop router's non-session
/// arms.
impl AndroidFrontend {
    fn dispatch_shortcut(&mut self, shortcut: KeyboardShortcut) {
        match shortcut {
            KeyboardShortcut::Session(action) => {
                dispatch_session_action(self, action);
            }
            KeyboardShortcut::ToggleFullscreen | KeyboardShortcut::OpenDebugger => {}
        }
    }
}

impl SlotIo for AndroidFrontend {
    fn save_active_slot(&mut self) -> bool {
        self.exec(SessionCommand::SaveActiveSlotOrNew)
            .unwrap_or_default()
            .executed
    }

    fn load_active_slot(&mut self) -> bool {
        self.exec(SessionCommand::LoadActiveSlot)
            .unwrap_or_default()
            .executed
    }

    fn load_slot(&mut self, slot_id: u64) -> bool {
        self.exec(SessionCommand::LoadSlot(slot_id))
            .unwrap_or_default()
            .executed
    }

    fn save_slot(&mut self, slot_id: u64) {
        self.exec(SessionCommand::SaveSlot(slot_id));
    }

    fn delete_slot(&mut self, slot_id: u64) {
        self.exec(SessionCommand::DeleteSlot(slot_id));
    }
}

impl SlotNav for AndroidFrontend {
    fn select_next_slot(&mut self) {
        self.exec(SessionCommand::SelectNextSlot);
    }

    fn select_previous_slot(&mut self) {
        self.exec(SessionCommand::SelectPreviousSlot);
    }

    fn select_slot(&mut self, slot_id: u64) {
        self.exec(SessionCommand::SelectActiveSlot(slot_id));
    }

    fn create_slot(&mut self) {
        self.exec(SessionCommand::CreateSlot);
    }
}

impl ResetControl for AndroidFrontend {
    fn reset(&mut self) {
        self.exec(SessionCommand::Reset);
    }
}

impl SessionControl for AndroidFrontend {
    fn unload(&mut self) {
        picker::reset_transient();
        self.discard_restore_state();
        if let Err(error) = self.core.session.unload() {
            log::warn!("ROM unload failed: {error}");
        }
    }

    fn apply_settings(
        &mut self,
        settings: SettingsSnapshot,
    ) -> Result<SettingsResult, SessionError> {
        let plan = self.core.session.apply_settings(settings)?;
        Ok(SettingsResult {
            renderer_needs_rebuild: plan.renderer_rebuild_required,
            fullscreen_default_changed: plan.fullscreen_default_changed,
            scaling_changed: plan.scaling_changed,
        })
    }

    fn set_fullscreen_default(
        &mut self,
        _fullscreen: bool,
    ) -> Result<SettingsResult, SessionError> {
        Ok(SettingsResult::default())
    }
}

impl ApplicationHandler for AndroidFrontend {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        log::info!("ApplicationHandler::resumed");
        self.is_resumed = true;
        self.flow.lifecycle.begin_foreground_resume();
        self.try_resume_foreground(event_loop);
    }

    fn suspended(&mut self, _event_loop: &ActiveEventLoop) {
        log::info!("ApplicationHandler::suspended");
        self.is_resumed = false;
        self.flow.lifecycle.cancel_foreground_resume();
        self.chrome
            .peripherals
            .stop(&self.app, &mut self.core.session);
        self.save_lifecycle_state();
        bridge::reset_transient();
        picker::reset_transient();
        settings::reset_transient();
        // Transient UI dies with the activity: release the gate, requeue the head.
        // The suspend releases the settings gate for reopening, but the
        // remembered request id still accepts the standalone screen's late
        // result (the opaque settings activity stops us by design).
        self.chrome
            .osd
            .with_modal(|queue| self.flow.dialogs.on_suspended(queue));
        self.release_window_resources();
    }

    fn window_event(
        &mut self,
        _event_loop: &ActiveEventLoop,
        window_id: WindowId,
        event: WindowEvent,
    ) {
        if !self.flow.render_sync.window_id_matches(window_id) {
            return;
        }

        match event {
            WindowEvent::CloseRequested | WindowEvent::Destroyed => {
                log::warn!("window_event: {event:?}");
                self.handle_surface_close();
            }
            WindowEvent::Focused(false) => {
                log::info!("window_event: focus lost");
                self.core.session.clear_input();
            }
            WindowEvent::Resized(size) => {
                log::info!("window_event: resized to {}x{}", size.width, size.height);
                // Size ownership lives in render(): the next pass resizes itself.
                self.chrome.input.rebuild_overlay(
                    &self.core.session,
                    &self.app,
                    self.flow.render_sync.window_size(),
                );
                self.flow.render_sync.request_redraw(&mut self.core.shell);
            }
            WindowEvent::Touch(touch) => {
                self.chrome
                    .input
                    .handle_touch(&mut self.core.session, &self.app, touch);
            }
            WindowEvent::KeyboardInput { event, .. } => {
                // NativeActivity bypass: gamepad buttons reach the native
                // input queue (and winit) without crossing the Kotlin
                // dispatch, which explicitly drops them there. Map the raw
                // Android keycodes winit preserves as Unidentified here so
                // single-pad play works even when that bridge stays silent.
                // Dual delivery is safe: the session pressed set dedups.
                // Hardware keyboards ride the same queue: mapped keys drive
                // gameplay fields and shortcuts, unmapped ones fall through
                // to the platform untouched (the session no-ops on them).
                if !event.repeat {
                    let pressed = event.state == ElementState::Pressed;
                    if let Some(button) = winit_pad_button(&event.physical_key)
                        && let Some(source) = self.core.session.primary_pad_source()
                    {
                        if let Some(shortcut) = self.core.session.handle_source_button(
                            source,
                            nerust_input_traits::SourceButtonId::Pad(button),
                            pressed,
                        ) {
                            self.dispatch_shortcut(shortcut);
                        }
                    } else if let Some(key) = settings_views::winit_key_to_key(&event.physical_key)
                    {
                        // Breadcrumb for field verification (logcat): which
                        // hardware key the native queue delivered, since the
                        // Kotlin dispatch never sees this path.
                        log::debug!("gameplay key: {} pressed={pressed}", key.label());
                        if let Some(shortcut) = self.core.session.handle_keyboard_key(key, pressed)
                        {
                            self.dispatch_shortcut(shortcut);
                        }
                    }
                }
            }
            WindowEvent::RedrawRequested => {
                // Mutating prologue releases first; the bundle then borrows
                // shared, so settings work never waits on rasterize.
                RenderSync::prepare_frame(&mut self.core.session);
                let input = RenderSync::build_frame_input(&self.core.session);
                self.flow.render_sync.render(
                    &mut self.chrome.osd,
                    &mut self.core.shell,
                    Instant::now(),
                    &input,
                );
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if bridge::take_exit_request() {
            // Staged shutdown log: a linger triangulates to the missing completion line.
            log::info!("shutdown: exit requested, flushing before exit");
            self.core.session.flush_before_exit();
            log::info!("shutdown: flush done, releasing window resources");
            self.release_window_resources();
            log::info!("shutdown: resources released, exiting event loop");
            event_loop.exit();
            return;
        }
        let now = Instant::now();
        // Each mutating handler receives fresh metrics, never a pre-drain tick.
        self.try_resume_foreground(event_loop);
        if let Some(result) = picker::take_result() {
            self.handle_picker_result(event_loop, result);
        }
        if self.is_resumed
            && let Some(result) = settings::take_result()
        {
            let tick = self.core.session.tick_metrics();
            self.handle_settings_result(result, tick);
        }
        bridge::take_events_into(&mut self.event_scratch);
        // Two-lane queue, no sort: priority acks (dialog dismissals)
        // drain first in arrival order, then the menu lane.
        let mut pending = std::mem::take(&mut self.event_scratch);
        for event in pending.drain(..) {
            let tick = self.core.session.tick_metrics();
            self.handle_menu_action(event, tick);
        }
        self.event_scratch = pending;
        // Re-read after mutation: the drain above may have loaded or
        // unloaded a ROM, so gates below never reuse the stale tick.
        let tick = self.core.session.tick_metrics();
        let is_resumed = self.is_resumed;
        self.chrome
            .peripherals
            .sync(&self.app, &mut self.core.session, is_resumed);
        self.maybe_refresh_title(now);
        // One snapshot borrow per pass: poll and the dialog gate share it.
        // The `Arc` outlives the session borrow, so no field clone is needed.
        let snapshot = self.core.session.settings_arc();
        // Raw choice would leave SystemDefault unresolved
        // (English on Android): resolve through the vault like settings.
        let language = settings::display_language(snapshot.shared.general.language);
        if self.chrome.osd.poll(
            &mut self.core.session,
            &snapshot.local.notifications,
            language,
            now,
            tick,
        ) {
            self.flow.render_sync.request_redraw(&mut self.core.shell);
        }
        self.maybe_show_error_dialog(tick);

        if self.flow.render_sync.has_window()
            && self.core.shell.wants_redraw(tick.frame_counter)
            && let Some(window) = self.flow.render_sync.cloned_window()
        {
            window.request_redraw();
        }
        let deadline = crate::wake_deadline::next_deadline(
            self.flow.lifecycle.retry_deadline(),
            self.chrome.osd.wakeup(now),
        );
        event_loop.set_control_flow(deadline.map_or(ControlFlow::Wait, ControlFlow::WaitUntil));
    }
}

/// Winit-delivered pad keys share the frontend keycode table plus winit's
/// arrow translation for the D-pad.
fn winit_pad_button(key: &PhysicalKey) -> Option<nerust_input_traits::StandardButton> {
    use nerust_input_traits::StandardButton as Pad;
    match key {
        PhysicalKey::Unidentified(NativeKeyCode::Android(code)) => {
            settings_views::android_keycode_to_button(*code)
        }
        PhysicalKey::Code(KeyCode::ArrowUp) => Some(Pad::DpadUp),
        PhysicalKey::Code(KeyCode::ArrowDown) => Some(Pad::DpadDown),
        PhysicalKey::Code(KeyCode::ArrowLeft) => Some(Pad::DpadLeft),
        PhysicalKey::Code(KeyCode::ArrowRight) => Some(Pad::DpadRight),
        _ => None,
    }
}
