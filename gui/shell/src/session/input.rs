use nerust_core_traits::peripheral::AccelerationSample;
use nerust_core_traits::touch::{TouchControl, TouchControlRole, TouchOverlayModel};
use nerust_input_traits::{
    AbstractKey, AttachmentId, ControlId, DigitalControlId, DigitalInputEvent, GamepadAxis,
    GamepadEvent, GamepadMotion, InputValue, Key, PadGuid, SourceButtonId, SourceId,
    StandardButton, apply_deadzone,
};
use nerust_settings_core::model::input::ShortcutAction;

use crate::session::{KeyboardShortcut, SessionHandle, field_press::FieldSource};

impl SessionHandle {
    pub fn touch_overlay_model(&self, revision: u64) -> TouchOverlayModel {
        build_touch_overlay(revision, &self.input.current_assignments)
    }
}

/// Pure overlay builder: assignments in, model out.
/// Both session entry points delegate here; the mapping lives in one place.
fn build_touch_overlay(
    revision: u64,
    assignments: &nerust_input_traits::InputAssignments,
) -> TouchOverlayModel {
    let mut controls = Vec::with_capacity(assignments.slots().len());
    let mut seen = std::collections::HashSet::new();
    for (attachment_id, profile) in assignments.slots() {
        let Some(profile) = profile else {
            continue;
        };
        let port_set = profile
            .port_sets()
            .iter()
            .find(|set| set.ports.contains(attachment_id));
        let Some(port_set) = port_set else {
            continue;
        };
        for (&port, group) in port_set.ports.iter().zip(profile.port_groups()) {
            for info in *group {
                let Some(control_id) = info.id.as_digital() else {
                    continue;
                };
                let Some(role) = info.abstract_key.and_then(TouchControlRole::for_abstract) else {
                    continue;
                };
                if !seen.insert((port, control_id)) {
                    continue;
                }
                controls.push(TouchControl {
                    attachment_id: port,
                    control_id,
                    role,
                    label: std::sync::Arc::from(info.label),
                });
            }
        }
    }
    TouchOverlayModel { revision, controls }
}

impl SessionHandle {
    /// Shared entry for every physical gamepad event, push or polled.
    /// Backends construct [`GamepadEvent`]; the session resolves identity
    /// and fans out to the existing button/axis/connect paths, so no
    /// adapter owns a second dispatch table.
    pub fn apply_gamepad_event(
        &mut self,
        device_id: i32,
        event: GamepadEvent,
    ) -> Option<KeyboardShortcut> {
        match event {
            GamepadEvent::Connected { descriptor, name } => {
                self.note_pad_connected(device_id, &descriptor, name.as_deref());
                None
            }
            GamepadEvent::Disconnected => {
                self.note_pad_disconnected(device_id);
                None
            }
            GamepadEvent::Button { button, pressed } => {
                let source = self.pad_source_for(device_id);
                self.handle_source_button(source, SourceButtonId::Pad(button), pressed)
            }
            GamepadEvent::Axis { axis, value } => {
                let source = self.pad_source_for(device_id);
                self.handle_source_axis(source, axis, value)
            }
        }
    }

    /// Shared entry for controller motion samples. Publishes the planar
    /// acceleration to the bound cartridge channel (latest sample wins;
    /// the channel drops non-finite values). Gyro rides along for future
    /// hidraw producers; the current cartridge path reads accel only.
    pub fn apply_motion(&self, motion: GamepadMotion) {
        if let Some(handle) = self.host_peripherals().accelerometer.as_ref() {
            handle.publish(AccelerationSample::new(motion.accel[0], motion.accel[1]));
        }
    }

    /// Whether the bound cartridge currently demands motion: the
    /// peripheral handle exists and the core armed its accelerometer
    /// request (MBC7 `0x22` on load). Polling the platform IMU only
    /// while demanded keeps every other game free of a per-frame
    /// hardware enumeration.
    pub fn motion_requested(&self) -> bool {
        self.host_peripherals()
            .accelerometer
            .as_ref()
            .is_some_and(|handle| handle.demand().requested)
    }

    /// Console-requested rumble intensity for the frontend sink (0 when no
    /// cartridge drives rumble). One read so all backends share the rule.
    pub fn rumble_intensity(&self) -> u8 {
        self.host_peripherals()
            .rumble
            .as_ref()
            .map_or(0, |handle| handle.snapshot().state.intensity)
    }

    /// Shared press/release tail: the OR/neutral machine resolves updates,
    /// then they apply to the live input in one place.
    fn commit_press(
        &mut self,
        field: usize,
        source: FieldSource,
        dpad: Option<(AttachmentId, DigitalControlId, AbstractKey)>,
        pressed: bool,
    ) {
        let updates = if pressed {
            self.input.press_state.press(field, source, dpad)
        } else {
            self.input.press_state.release(field, source, dpad)
        };
        if let Some(gui_input) = self.emu.input_mut() {
            for &(field, assert) in updates.as_slice() {
                let _ = gui_input.set(field, InputValue::Digital(assert));
            }
        }
    }

    /// Called by touch overlay (Android) with a pre-resolved DigitalInputEvent.
    /// Routes through the OR/neutral machine so multi-device holds merge and
    /// opposite dpad directions neutralize instead of sticking.
    pub fn apply_input_event(&mut self, event: DigitalInputEvent) {
        let field = self.emu.field_map().and_then(|fields| {
            fields
                .get(&(event.attachment, ControlId::from(event.control)))
                .copied()
        });
        let Some(field) = field else {
            return;
        };
        let dpad = crate::session::InputDept::dpad_for_assignment(
            &self.input.current_assignments,
            event.attachment,
            event.control,
        );
        self.commit_press(
            field,
            FieldSource::Control(event.attachment, event.control),
            dpad,
            event.is_pressed(),
        );
    }

    pub fn handle_keyboard_key(&mut self, key: Key, pressed: bool) -> Option<KeyboardShortcut> {
        self.handle_source_button(SourceId::KEYBOARD, SourceButtonId::Key(key), pressed)
    }

    /// Map one shortcut action to the frontend command. Shared by keyboard
    /// and pad lookups so the two columns never diverge in meaning.
    fn shortcut_kind(action: ShortcutAction) -> KeyboardShortcut {
        match action {
            ShortcutAction::ToggleFullscreen => KeyboardShortcut::ToggleFullscreen,
            ShortcutAction::OpenDebugger => KeyboardShortcut::OpenDebugger,
            action => KeyboardShortcut::Session(action),
        }
    }

    /// Stable source for one frontend device id: the connect-time
    /// descriptor when the connect event arrived, else a transient id key.
    /// The router builds every pad source here, never from raw ids, so a
    /// reconnected pad (reused id) keeps its order index and slot. No
    /// allocation: both namespaces are `Copy` GUIDs.
    pub fn pad_source_for(&self, device_id: i32) -> SourceId {
        // Unknown ids park: the transient key never enters `order`, so a
        // pre-connect key cannot consume a pad index.
        if device_id < 0 {
            return SourceId::Pad(super::PadTopology::guid_for_transient(device_id));
        }
        let guid = self
            .input
            .pads
            .device_ids
            .get(&device_id)
            .copied()
            .unwrap_or_else(|| super::PadTopology::guid_for_transient(device_id));
        SourceId::Pad(guid)
    }

    /// Source for winit-delivered pad keys: the first *assigned* live
    /// pad, or `None` when no assigned pad exists and the caller must
    /// drop the keys. Winit hides the Android device id behind an opaque
    /// handle, so per-pad distinction for that path needs NDK polling and
    /// stays future work. Assigned-first (not first-seen) so a parked pad
    /// cannot swallow another pad's keys. Dual delivery with the Kotlin
    /// bridge resolves through `shortcut_held`, so one physical press
    /// fires its shortcut once no matter which path arrives first. Never
    /// mints a descriptor-less transient: that would pin winit keys to a
    /// parked pad and let one player drive another. Live-only, so an
    /// offline device row can never swallow live keys.
    pub fn primary_pad_source(&self) -> Option<SourceId> {
        self.input
            .pads
            .order
            .iter()
            .filter(|guid| {
                self.input
                    .pads
                    .device_ids
                    .values()
                    .any(|live| live == *guid)
            })
            .find(|guid| self.input.slot_for_guid(**guid).is_some())
            .map(|guid| SourceId::Pad(*guid))
    }

    /// Connect-time device registration: descriptor to guid. Later input
    /// from any reused device id resolves to the same pad.
    /// A transient placeholder for this id (input before connect) collapses
    /// into the descriptor entry in place; holders keyed by it migrate to
    /// the descriptor source so pre-connect holds keep driving instead of
    /// stranding on a dead key.
    pub fn note_pad_connected(&mut self, device_id: i32, descriptor: &str, name: Option<&str>) {
        if descriptor.is_empty() || device_id < 0 {
            // Fail loud: the Kotlin edge already warns on null descriptors,
            // so reaching here means a hostile or drifting producer.
            log::warn!("ignoring pad connect with empty descriptor or negative id {device_id}");
            return;
        }
        // Keys arrive final from the producer: hyphenated UUID (or legacy name)
        // with a per-unit suffix on collisions, minted where the live set
        // is visible. Equal keys merge here (id reuse/aliasing); distinct
        // keys never alias, so identical units keep independent rows.
        let guid = super::PadTopology::guid_for_descriptor(descriptor);
        self.input.pads.device_ids.insert(device_id, guid);
        self.input.pads.register_guid(guid);
        self.input.pads.upsert_descriptor(guid, descriptor);
        self.input.pads.revision += 1;
        let old = SourceId::Pad(super::PadTopology::guid_for_transient(device_id));
        self.migrate_source_entries(old, SourceId::Pad(guid));
        self.settle_device_slot(descriptor, guid, name);
    }

    /// Settle a connected device: player slot plus the out-of-box
    /// Guide-pauses binding. Slot first: a newcomer pointing at a
    /// live-held slot yields (parks), then a parked row claims the
    /// lowest live-free slot, so swapping pads keeps Player 1 driving.
    /// Then, if no pad drives TogglePause yet, this device takes it on
    /// Guide — a fresh install pauses out of the box, and per-device
    /// rows stay explicit afterwards. One settings write; failures warn.
    /// (macOS: `macos_gesture` asks the OS to hand Home to the app, so
    /// the seeded Guide is reachable where the system respects it.)
    fn settle_device_slot(&mut self, descriptor: &str, guid: PadGuid, name: Option<&str>) {
        let live_slots: Vec<usize> = self
            .input
            .pads
            .device_ids
            .values()
            .filter(|live| **live != guid)
            .filter_map(|live| self.input.pads.descriptors.get(live))
            .filter_map(|device| {
                self.settings
                    .snapshot
                    .shared
                    .input
                    .gamepad
                    .pad_ports
                    .get(device)
                    .and_then(|port| port.slot)
            })
            .collect();
        let mut next = (*self.settings.snapshot).clone();
        let gamepad = &mut next.shared.input.gamepad;
        let is_new = !gamepad.pad_ports.contains_key(descriptor);
        let row = gamepad.pad_ports.entry(descriptor.to_string()).or_default();
        if let Some(slot) = row.slot
            && live_slots.contains(&slot)
        {
            row.slot = None;
        }
        if row.slot.is_none()
            && let Some(free) = [0, 1].into_iter().find(|slot| !live_slots.contains(slot))
        {
            row.slot = Some(free);
        }
        let slot_changed = is_new
            || gamepad.pad_ports.get(descriptor).and_then(|port| port.slot)
                != self
                    .settings
                    .snapshot
                    .shared
                    .input
                    .gamepad
                    .pad_ports
                    .get(descriptor)
                    .and_then(|port| port.slot);
        let pause_seeded = next
            .shared
            .input
            .shortcuts
            .keyboard
            .iter_mut()
            .find(|binding| binding.action == ShortcutAction::TogglePause)
            .filter(|binding| binding.pads.is_empty())
            .map(|binding| {
                binding
                    .pads
                    .insert(descriptor.to_string(), StandardButton::Guide);
            })
            .is_some();
        // Display name for the row (UUID-hex keys are unreadable).
        // Written on every connect so renames follow the pad; empty
        // producers leave the stored name alone.
        let name_changed = match (
            name.map(str::trim).filter(|name| !name.is_empty()),
            gamepad.pad_names.get(descriptor),
        ) {
            (Some(name), stored) if stored.is_none_or(|known| known != name) => {
                gamepad
                    .pad_names
                    .insert(descriptor.to_string(), name.to_string());
                true
            }
            _ => false,
        };
        if !slot_changed && !pause_seeded && !name_changed {
            return;
        }
        if let Err(error) = self.apply_settings(next) {
            log::warn!("pad auto-claim failed, pad stays parked: {error}");
        }
    }

    /// All known descriptors in boot order, for the vault mirror.
    pub fn pad_descriptors(&self) -> Vec<String> {
        self.input
            .pads
            .order
            .iter()
            .filter_map(|guid| self.input.pads.descriptors.get(guid).cloned())
            .collect()
    }

    /// Topology revision for the settings dialog: connect/disconnect bump
    /// it, so the per-frame poll compares one integer and only rebuilds
    /// the pad list when something actually changed. Vendors never enter
    /// the kernel: the frontend resolves display layouts from its own
    /// backend records.
    pub fn pad_topology_revision(&self) -> u64 {
        self.input.pads.revision
    }

    /// Frontend device id behind one live device descriptor, if that pad
    /// is live. The frontend joins this with its own backend records
    /// (e.g. USB vendors) without the kernel storing display state.
    pub fn pad_device_for_descriptor(&self, descriptor: &str) -> Option<i32> {
        let want = super::PadTopology::guid_for_descriptor(descriptor);
        self.input
            .pads
            .device_ids
            .iter()
            .find(|(_, live)| **live == want)
            .map(|(device, _)| *device)
    }

    /// Live-connected pad descriptors for the settings dialog, in boot
    /// order. Disconnects drop from this list; the dialog rebuilds its
    /// blocks from it on hotplug.
    pub fn live_pads(&self) -> Vec<String> {
        let pads = &self.input.pads;
        pads.order
            .iter()
            .filter(|guid| pads.device_ids.values().any(|live| live == *guid))
            .filter_map(|guid| pads.descriptors.get(guid).cloned())
            .collect()
    }

    /// Move every entry keyed by `old` source to `new`: one drain per
    /// table instead of collect-remove-insert triple loops.
    fn migrate_source_entries(&mut self, old: SourceId, new: SourceId) {
        let held: Vec<(SourceId, SourceButtonId)> = self
            .input
            .pressed
            .extract_if(|(source, _)| *source == old)
            .collect();
        self.input
            .pressed
            .extend(held.into_iter().map(|(_, button)| (new, button)));
        let stored: Vec<((SourceId, GamepadAxis), f32)> = self
            .input
            .analogs
            .extract_if(|key, _| key.0 == old)
            .map(|((_, axis), value)| ((new, axis), value))
            .collect();
        self.input.analogs.extend(stored);
        let derived: Vec<((SourceId, GamepadAxis), StandardButton)> = self
            .input
            .axis_dpad
            .extract_if(|(source, _), _| *source == old)
            .map(|((_, axis), button)| ((new, axis), button))
            .collect();
        self.input.axis_dpad.extend(derived);
    }

    /// Disconnect-time cleanup: release the pad's holders event-fully
    pub fn note_pad_disconnected(&mut self, device_id: i32) {
        let guid = self.input.pads.device_ids.remove(&device_id);
        let Some(guid) = guid else {
            return;
        };
        self.input.pads.revision += 1;
        let source = SourceId::Pad(guid);
        let held: Vec<(SourceId, SourceButtonId)> = self
            .input
            .pressed
            .extract_if(|(held_source, _)| *held_source == source)
            .collect();
        for (_, button) in held {
            if let SourceButtonId::Pad(std_button) = button {
                // A disconnect releases like any other release: clear a
                // fired shortcut so the action stays fireable.
                if let Some(action) = self
                    .input
                    .pads
                    .shortcut_map
                    .get(&(guid, std_button))
                    .copied()
                {
                    self.input.shortcut_held.remove(&action);
                }
                // Slot unknown by design (mapping already dropped):
                // releases bypass the gate, so `None` still unstrands.
                self.commit_holder(
                    FieldSource::Pad(source, std_button),
                    std_button,
                    Some(guid),
                    None,
                    false,
                );
            }
        }
        self.input
            .analogs
            .retain(|(held_source, _), _| *held_source != source);
        let derived: Vec<((SourceId, GamepadAxis), StandardButton)> = self
            .input
            .axis_dpad
            .extract_if(|(held_source, _), _| *held_source == source)
            .collect();
        for ((_, axis), button) in derived {
            self.commit_holder(
                FieldSource::Axis(source, axis),
                button,
                Some(guid),
                None,
                false,
            );
        }
    }

    /// Single entry for every physical source. Repeat suppression is one
    /// `(source, button)` set: keyboards and pads share the rule, so no
    /// adapter owns a private pressed set. Unbound pad buttons drive
    /// gameplay; bound ones resolve through the shortcut pad column.
    /// Shortcuts fire once per action across all sources (`shortcut_held`):
    /// dual delivery of one physical press (Kotlin bridge plus winit) or
    /// two inputs sharing an action must not toggle twice.
    pub fn handle_source_button(
        &mut self,
        source: SourceId,
        button: SourceButtonId,
        pressed: bool,
    ) -> Option<KeyboardShortcut> {
        let first_press = if pressed {
            self.input.pressed.insert((source, button))
        } else {
            self.input.pressed.remove(&(source, button));
            false
        };

        // Repeats change nothing (the source already holds the field);
        // releases always re-sync so a stuck field cannot survive.
        let changed = (pressed && first_press) || !pressed;
        match button {
            SourceButtonId::Key(key) => {
                if changed && let Some(&field) = self.input.keys.field_map.get(&key) {
                    // Copy ids out: no allocation on the hot path.
                    let dpad = self.input.keys.source.get(&key).copied().and_then(
                        |(attachment, control)| {
                            crate::session::InputDept::dpad_for_assignment(
                                &self.input.current_assignments,
                                attachment,
                                control,
                            )
                        },
                    );
                    self.commit_press(field, FieldSource::Key(key), dpad, pressed);
                }

                let action = self.input.keys.shortcut_map.get(&key).copied();
                if pressed {
                    if first_press {
                        return action
                            .filter(|action| self.fire_shortcut(*action))
                            .map(Self::shortcut_kind);
                    }
                } else if let Some(action) = action {
                    self.input.shortcut_held.remove(&action);
                }
                None
            }
            SourceButtonId::Pad(std_button) => {
                // One guid lookup per event: commit and the
                // shortcut gate share it instead of scanning twice.
                let guid = match source {
                    SourceId::Pad(guid) => Some(guid),
                    _ => None,
                };
                let slot = guid.and_then(|guid| self.input.slot_for_guid(guid));
                if changed {
                    self.commit_holder(
                        FieldSource::Pad(source, std_button),
                        std_button,
                        guid,
                        slot,
                        pressed,
                    );
                }
                // The slot gates firing only: releases clear through the
                // static map so unassigning mid-hold cannot strand an
                // action unfireable.
                let action = guid.and_then(|guid| {
                    self.input
                        .pads
                        .shortcut_map
                        .get(&(guid, std_button))
                        .copied()
                });
                if pressed {
                    // Parked pads never fire shortcuts: without an assigned
                    // slot there is no player for the action to address, so
                    // an unassigned pad must not drive its shortcut buttons.
                    if first_press && slot.is_some() {
                        return action
                            .filter(|action| self.fire_shortcut(*action))
                            .map(Self::shortcut_kind);
                    }
                } else if let Some(action) = action {
                    self.input.shortcut_held.remove(&action);
                }
                None
            }
        }
    }

    /// One fire per held action: the first source pressing an action
    /// returns it; further presses while held suppress. Releases clear
    /// through the arms above, so one physical press never toggles twice.
    fn fire_shortcut(&mut self, action: ShortcutAction) -> bool {
        self.input.shortcut_held.insert(action)
    }

    /// Full-press level turning a trigger into a digital press when the
    /// pad opts into shoulder doubling. Post-deadzone units. Release uses
    /// a lower band so epsilon jitter at the edge cannot flap press/release.
    const TRIGGER_PRESS: f32 = 0.9;
    const TRIGGER_RELEASE: f32 = 0.8;

    /// Corner band for stick diagonals (post-deadzone units): below it the
    /// dominant axis wins alone, so slight off-axis drift never asserts a
    /// diagonal the player did not push. Past it both axes assert together.
    const DIAGONAL_MIN: f32 = 0.5;

    /// Substitute direction for one post-deadzone trigger value. Sticks
    /// resolve as a pair in `stick_pair_substitutes` and never reach here
    /// (see the early return in `sync_axis_substitute`).
    fn substitute_button(
        axis: GamepadAxis,
        value: f32,
        trigger_alias: bool,
    ) -> Option<StandardButton> {
        match axis {
            GamepadAxis::LeftTrigger => (trigger_alias && value >= Self::TRIGGER_PRESS)
                .then_some(StandardButton::LeftShoulder),
            GamepadAxis::RightTrigger => (trigger_alias && value >= Self::TRIGGER_PRESS)
                .then_some(StandardButton::RightShoulder),
            _ => None,
        }
    }

    /// Analog axis entry: deadzone, store, substitutes, and the trigger
    /// button edge. Returns a fired shortcut, if any, like the button
    /// path: triggers double as shoulders (gameplay) and as bindable
    /// buttons (overrides, shortcuts) at once; the pressed set dedups
    /// dual key+axis delivery into one press.
    pub fn handle_source_axis(
        &mut self,
        source: SourceId,
        axis: GamepadAxis,
        value: f32,
    ) -> Option<KeyboardShortcut> {
        let guid = match source {
            SourceId::Pad(guid) => Some(guid),
            _ => None,
        };
        let row = guid
            .map(|guid| self.input.pad_row(guid))
            .unwrap_or_default();
        let slot = row.slot?;
        // A switched-off stick reads neutral: neither its axis nor its
        // substitutes drive anything. Neutral (not skip) also releases a
        // substitute held before the switch, so nothing strands.
        let parked = match axis {
            GamepadAxis::LeftStickX | GamepadAxis::LeftStickY => !row.sticks[0],
            GamepadAxis::RightStickX | GamepadAxis::RightStickY => !row.sticks[1],
            GamepadAxis::LeftTrigger | GamepadAxis::RightTrigger => false,
        };
        // The leading clamp keeps `apply_deadzone` in `[-1, 1]` by
        // construction, so no second clamp follows it.
        let value = if parked {
            0.0
        } else {
            apply_deadzone(value.clamp(-1.0, 1.0), row.deadzone)
        };
        self.input.analogs.insert((source, axis), value);
        self.sync_axis_substitute(source, axis, value, guid, Some(slot));
        self.sync_trigger_button(source, axis, value)
    }

    /// Trigger-axis edge for the trigger buttons: full presses drive
    /// LeftTrigger/RightTrigger through the button path (overrides,
    /// shortcuts, defaults) exactly like a digital key. Hysteresis rides
    /// the pressed set, so epsilon jitter at the edge cannot flap; the
    /// button path's repeat suppression absorbs dual key+axis delivery.
    fn sync_trigger_button(
        &mut self,
        source: SourceId,
        axis: GamepadAxis,
        value: f32,
    ) -> Option<KeyboardShortcut> {
        let button = match axis {
            GamepadAxis::LeftTrigger => StandardButton::LeftTrigger,
            GamepadAxis::RightTrigger => StandardButton::RightTrigger,
            _ => return None,
        };
        let held = self
            .input
            .pressed
            .contains(&(source, SourceButtonId::Pad(button)));
        let want = if held {
            value >= Self::TRIGGER_RELEASE
        } else {
            value >= Self::TRIGGER_PRESS
        };
        if want == held {
            return None;
        }
        self.handle_source_button(source, SourceButtonId::Pad(button), want)
    }

    /// Stick axis pair for joint dpad resolution: both axes of the
    /// stick this axis belongs to. Single-axis events only carry triggers.
    fn stick_pair_axes(axis: GamepadAxis) -> Option<(GamepadAxis, GamepadAxis)> {
        use GamepadAxis as A;
        match axis {
            A::LeftStickX | A::LeftStickY => Some((A::LeftStickX, A::LeftStickY)),
            A::RightStickX | A::RightStickY => Some((A::RightStickX, A::RightStickY)),
            A::LeftTrigger | A::RightTrigger => None,
        }
    }

    /// Joint substitute for one stick: the dominant axis asserts alone
    /// below the corner band; past it both assert the diagonal. A single
    /// deflection always asserts, so sticks stay usable without deliberate
    /// corners; ties below the band keep the already-held axis.
    fn stick_pair_substitutes(x: f32, y: f32) -> (Option<StandardButton>, Option<StandardButton>) {
        use StandardButton::{DpadDown, DpadLeft, DpadRight, DpadUp};
        let wx = if x < 0.0 {
            Some(DpadLeft)
        } else if x > 0.0 {
            Some(DpadRight)
        } else {
            None
        };
        let wy = if y < 0.0 {
            Some(DpadUp)
        } else if y > 0.0 {
            Some(DpadDown)
        } else {
            None
        };
        match (wx, wy) {
            (Some(_), Some(_)) if x.abs().min(y.abs()) >= Self::DIAGONAL_MIN => (wx, wy),
            (Some(_), Some(_)) => {
                if x.abs() >= y.abs() {
                    (wx, None)
                } else {
                    (None, wy)
                }
            }
            _ => (wx, wy),
        }
    }

    /// Edge-sync one axis holder: release the stale button, press the
    /// fresh one.
    fn sync_substitute_holder(
        &mut self,
        source: SourceId,
        axis: GamepadAxis,
        want: Option<StandardButton>,
        pad_guid: Option<PadGuid>,
        slot: Option<usize>,
    ) {
        let key = (source, axis);
        let stale = self.input.axis_dpad.get(&key).copied();
        if stale != want {
            if let Some(stale) = stale {
                self.input.axis_dpad.remove(&key);
                self.commit_holder(
                    FieldSource::Axis(source, axis),
                    stale,
                    pad_guid,
                    slot,
                    false,
                );
            }
            if let Some(button) = want {
                self.input.axis_dpad.insert(key, button);
                self.commit_holder(
                    FieldSource::Axis(source, axis),
                    button,
                    pad_guid,
                    slot,
                    true,
                );
            }
        }
    }
    /// Edge-sync axis substitutes: sticks resolve as a pair (dominant axis
    /// alone below the corner band, diagonal past it); triggers resolve
    /// alone with release-band hysteresis. Axis holders stay distinct from
    /// button holders, so hat and stick (or shoulder and trigger) merge
    /// instead of aliasing. Routing flags arrive precomputed from the
    /// automatic input policy: no per-event settings lookup.
    fn sync_axis_substitute(
        &mut self,
        source: SourceId,
        axis: GamepadAxis,
        value: f32,
        pad_guid: Option<PadGuid>,
        slot: Option<usize>,
    ) {
        if let Some((ax, ay)) = Self::stick_pair_axes(axis) {
            // The current value is already stored: reuse it, fetch only
            // the peer so the pair converges without a second lookup.
            let peer = if axis == ax { ay } else { ax };
            let peer_value = self
                .input
                .analogs
                .get(&(source, peer))
                .copied()
                .unwrap_or(0.0);
            let (x, y) = if axis == ax {
                (value, peer_value)
            } else {
                (peer_value, value)
            };
            let (mut wx, mut wy) = Self::stick_pair_substitutes(x, y);
            let left = ax == GamepadAxis::LeftStickX;
            if !(if left {
                self.input.stick_substitute[0]
            } else {
                self.input.stick_substitute[1]
            }) {
                wx = None;
                wy = None;
            }
            self.sync_substitute_holder(source, ax, wx, pad_guid, slot);
            self.sync_substitute_holder(source, ay, wy, pad_guid, slot);
            return;
        }
        // A stick the console actually drives stays raw (the analog still
        // stores above); only substitutes park here.
        let trigger_alias = self.input.trigger_alias;
        let mut want = slot.and(Self::substitute_button(axis, value, trigger_alias));
        // Trigger hysteresis: a held shoulder survives down to the release
        // band so epsilon jitter at the press edge cannot flap.
        if want.is_none()
            && trigger_alias
            && matches!(axis, GamepadAxis::LeftTrigger | GamepadAxis::RightTrigger)
            && value >= Self::TRIGGER_RELEASE
            && let Some(held) = self.input.axis_dpad.get(&(source, axis)).copied()
        {
            want = Some(held);
        }
        self.sync_substitute_holder(source, axis, want, pad_guid, slot);
    }

    /// One digital commit through the pad's assigned slot: face buttons
    /// and axis substitutes share the resolve and differ only in the
    /// OR-machine holder, so hat and stick merge instead of aliasing.
    /// Off-port pads park presses here: without an assigned slot there
    /// is no control to drive, overrides or not. Releases always travel
    /// through the OR machine (slot or none): a pad parked or unplugged
    /// mid-hold must still release its fields instead of stranding them.
    /// Per-pad overrides win inside the slot: an explicit `(attachment,
    /// control)` for this pad's button bypasses the standard layout.
    fn commit_holder(
        &mut self,
        holder: FieldSource,
        button: StandardButton,
        pad_guid: Option<PadGuid>,
        slot: Option<usize>,
        pressed: bool,
    ) {
        // Only fresh presses need an assigned slot.
        let Some(slot) = slot else {
            if pressed {
                return;
            }
            // Slot unknown on release: resolve slot-free (overrides
            // first, then the fixed layout scanned across every slot).
            return self.commit_holder_resolved(holder, button, pad_guid, None, false);
        };
        // A switched-off hat parks physical presses (sticks still drive
        // through their axis substitutes, which ride `Axis` holders).
        // Releases always travel below, so a mid-hold switch-off cannot
        // strand the field.
        if pressed
            && matches!(holder, FieldSource::Pad(_, _))
            && matches!(
                button,
                StandardButton::DpadUp
                    | StandardButton::DpadDown
                    | StandardButton::DpadLeft
                    | StandardButton::DpadRight
            )
            && pad_guid.is_some_and(|guid| !self.input.pad_row(guid).hat)
        {
            return;
        }
        self.commit_holder_resolved(holder, button, pad_guid, Some(slot), pressed);
    }

    /// Shared resolve tail: overrides first (same map), then the fixed
    /// layout through the rebind-fused route. `route_slot` is `None`
    /// only for slot-unknown releases, which scan every slot.
    fn commit_holder_resolved(
        &mut self,
        holder: FieldSource,
        button: StandardButton,
        pad_guid: Option<PadGuid>,
        route_slot: Option<usize>,
        pressed: bool,
    ) {
        // Per-pad overrides win inside the slot: an explicit `(attachment,
        // control)` for this pad's button bypasses the standard layout.
        // The guid arrives with the call so the map read is one lookup.
        let resolved = pad_guid.and_then(|guid| {
            self.input
                .pads
                .binding_map
                .get(&guid)
                .and_then(|map| map.get(&button).copied())
        });
        if let Some(override_) = resolved {
            let (attachment, control) = (override_.attachment, override_.control);
            let Some(field) = self.resolve_field(attachment, control) else {
                return;
            };
            self.commit_press(field, holder, override_.dpad, pressed);
            return;
        }
        let Some(abstract_key) = button.abstract_key() else {
            return;
        };
        // Routes fuse at rebind: the edge resolves here instead of
        // walking the topology per edge.
        let Some(((attachment, control), dpad)) = self
            .input
            .abstract_route
            .get(&(abstract_key, route_slot))
            .copied()
            .flatten()
        else {
            return;
        };
        let Some(field) = self.resolve_field(attachment, control) else {
            return;
        };
        self.commit_press(field, holder, dpad, pressed);
    }

    /// Field index for one `(attachment, control)`, or `None` when the
    /// live topology has no such control.
    fn resolve_field(&self, attachment: AttachmentId, control: DigitalControlId) -> Option<usize> {
        self.emu
            .field_map()
            .and_then(|fields| fields.get(&(attachment, ControlId::from(control))).copied())
    }

    /// Pad-button holds in suppression order: the shared collector for
    /// release and re-assert so the two never drift.
    fn pad_holds(
        pressed: &std::collections::HashSet<(SourceId, SourceButtonId)>,
    ) -> Vec<(SourceId, StandardButton)> {
        pressed
            .iter()
            .filter_map(|(source, button)| match button {
                SourceButtonId::Pad(std_button) => Some((*source, *std_button)),
                SourceButtonId::Key(_) => None,
            })
            .collect()
    }

    /// Keyboard-only release for the disabled surface: gameplay never
    /// sticks, pad edge state stays intact.
    pub fn release_keyboard_presses(&mut self) {
        let held: Vec<(SourceId, SourceButtonId)> = self
            .input
            .pressed
            .extract_if(|(source, _)| *source == SourceId::KEYBOARD)
            .collect();
        if held.is_empty() {
            return;
        }
        for (_, button) in held {
            let SourceButtonId::Key(key) = button else {
                continue;
            };
            // A gated hold must not strand its action unfireable: releases
            // clear like any other release, mirroring the key release arm.
            if let Some(action) = self.input.keys.shortcut_map.get(&key).copied() {
                self.input.shortcut_held.remove(&action);
            }
            if let Some(&field) = self.input.keys.field_map.get(&key) {
                let dpad =
                    self.input
                        .keys
                        .source
                        .get(&key)
                        .copied()
                        .and_then(|(attachment, control)| {
                            crate::session::InputDept::dpad_for_assignment(
                                &self.input.current_assignments,
                                attachment,
                                control,
                            )
                        });
                self.commit_press(field, FieldSource::Key(key), dpad, false);
            }
        }
    }

    /// Event-ful release of every held pad button (surface loss): releases
    /// travel through the OR machine so fields held by other sources stay
    /// asserted. Stick-derived holds release too, and stored analogs drop
    /// (only pads ever store them; keyboards have no axis path).
    pub fn release_pad_presses(&mut self) {
        for (source, button) in Self::pad_holds(&self.input.pressed) {
            self.input
                .pressed
                .remove(&(source, SourceButtonId::Pad(button)));
            let guid = match source {
                SourceId::Pad(guid) => Some(guid),
                _ => None,
            };
            let slot = guid.and_then(|guid| self.input.slot_for_guid(guid));
            self.commit_holder(FieldSource::Pad(source, button), button, guid, slot, false);
        }
        // Full release like any other: a shortcut held across the loss
        // must fire again on the next press instead of staying suppressed.
        self.input.shortcut_held.clear();
        let derived: Vec<((SourceId, GamepadAxis), StandardButton)> =
            self.input.axis_dpad.extract_if(|_, _| true).collect();
        for ((source, axis), button) in derived {
            let guid = match source {
                SourceId::Pad(guid) => Some(guid),
                _ => None,
            };
            let slot = guid.and_then(|guid| self.input.slot_for_guid(guid));
            self.commit_holder(FieldSource::Axis(source, axis), button, guid, slot, false);
        }
        self.input.analogs.clear();
    }

    /// Re-assert every held pad button through the live assignments.
    /// Pair with the keyboard re-assert in `rebind_input`: the live
    /// fields were just cleared, so both sources survive a settings
    /// apply without a re-press. Pads re-resolve (ports may have moved);
    /// Off-parked holds simply assert nothing.
    pub(super) fn reassert_pad_presses(&mut self) {
        let held = Self::pad_holds(&self.input.pressed);
        for (source, button) in held {
            let guid = match source {
                SourceId::Pad(guid) => Some(guid),
                _ => None,
            };
            let slot = guid.and_then(|guid| self.input.slot_for_guid(guid));
            self.commit_holder(FieldSource::Pad(source, button), button, guid, slot, true);
        }
    }

    pub fn clear_input(&mut self) {
        self.input.pressed.clear();
        self.input.analogs.clear();
        self.input.axis_dpad.clear();
        self.input.shortcut_held.clear();
        self.input.press_state.clear();
        if let Some(gui_input) = self.emu.input_mut() {
            gui_input.clear();
        }
    }

    /// Suspended-frame clear: gameplay fields go neutral, edge and
    /// suppression state (`pressed`, `shortcut_held`) stays held.
    pub fn clear_fields_while_suspended(&mut self) {
        self.input.analogs.clear();
        self.input.axis_dpad.clear();
        self.input.press_state.clear();
        if let Some(gui_input) = self.emu.input_mut() {
            gui_input.clear();
        }
    }

    pub fn rebuild_key_field_map(&mut self) {
        let system = self
            .active_system_id_box()
            .and_then(|system_id| self.settings.snapshot.shared.input.systems.get(&system_id));
        let bindings = system.and_then(|s| s.implicit_keyboard_profile());
        let pad_bindings = system.map(|s| &s.pad_bindings);
        // Keyboard port routing: the implicit keyboard drives only the
        // ports whose member set contains it (settings-change time, never
        // the hot path). Shortcuts stay global.
        let keyboard_ports = crate::session::input_map::keyboard_port_indices(
            &self.settings.snapshot.app_state.port_devices,
        );
        // The department owns the maps; the session only resolves which
        // profile is active. The stick/trigger policy rebuilds here too:
        // it follows the assignments, so a system switch re-routes
        // without any per-pad setting.
        self.input.rebuild_key_field_map(
            bindings.map(|p| p.bindings.as_slice()),
            self.emu.field_map(),
            &keyboard_ports,
        );
        self.input.rebuild_pad_binding_map(pad_bindings);
        self.input.rebuild_input_policy();
        self.input
            .rebuild_pad_params(&self.settings.snapshot.shared.input.gamepad);
        self.input
            .rebuild_shortcut_maps(&self.settings.snapshot.shared.input.shortcuts.keyboard);
    }
}

#[cfg(test)]
mod tests {
    use std::{collections::HashMap, rc::Rc};

    use nerust_gui_viewmodel::settings::build_topology;
    use nerust_input_traits::{
        AbstractKey, AttachmentId, ControlId, ControlInfo, ControlKind, ControllerProfile,
        DeviceKindId, DigitalControlId, InputAssignments, PortSet, ProfileId, SlotInfo,
        UnifiedFieldMap,
    };
    use nerust_settings_core::model::input::KeyboardBinding;
    use nerust_settings_core::model::input::PersistedControlId;

    use super::*;
    use crate::session::input_map::rebuild_input_map;
    use nerust_settings_core::input::clear_multi_port_conflicts;

    /// Single-port mock: "test.standard" profile with one port.
    #[derive(Debug)]
    struct MockSinglePort;
    impl ControllerProfile for MockSinglePort {
        fn profile_id(&self) -> ProfileId {
            ProfileId::new("test.standard")
        }
        fn label(&self) -> &'static str {
            "Test Standard"
        }
        fn port_sets(&self) -> &[PortSet] {
            static P: &[AttachmentId] = &[AttachmentId::new("test.slot")];
            static S: &[PortSet] = &[PortSet { ports: P }];
            S
        }
        fn port_groups(&self) -> &[&[ControlInfo]] {
            &[]
        }
    }

    /// Multi-port mock: "test.multi" profile with P1/P2 ports in one set.
    #[derive(Debug)]
    struct MockMultiPort;
    impl ControllerProfile for MockMultiPort {
        fn profile_id(&self) -> ProfileId {
            ProfileId::new("test.multi")
        }
        fn label(&self) -> &'static str {
            "Test Multi"
        }
        fn port_sets(&self) -> &[PortSet] {
            static P: &[AttachmentId] =
                &[AttachmentId::new("test.p1"), AttachmentId::new("test.p2")];
            static S: &[PortSet] = &[PortSet { ports: P }];
            S
        }
        fn port_groups(&self) -> &[&[ControlInfo]] {
            &[]
        }
    }

    #[derive(Debug)]
    struct MockTopologyProfile;

    impl ControllerProfile for MockTopologyProfile {
        fn profile_id(&self) -> ProfileId {
            ProfileId::new("test.topology")
        }

        fn label(&self) -> &'static str {
            "Topology Pad"
        }

        fn port_sets(&self) -> &[PortSet] {
            static PORTS: &[AttachmentId] = &[AttachmentId::new("test.topology.slot")];
            static SETS: &[PortSet] = &[PortSet { ports: PORTS }];
            SETS
        }

        fn port_groups(&self) -> &[&[ControlInfo]] {
            static CONTROLS: &[ControlInfo] = &[ControlInfo {
                id: ControlId::digital(DigitalControlId::new("test.topology.a")),
                label: "A",
                kind: ControlKind::Digital,
                abstract_key: Some(AbstractKey::Button1),
            }];
            static GROUPS: &[&[ControlInfo]] = &[CONTROLS];
            GROUPS
        }

        fn device_kind_for_group(&self, _group_index: usize) -> DeviceKindId {
            DeviceKindId::new("test.topology.pad")
        }
    }

    /// Analog console mock: one stick axis, so the input policy parks
    /// substitutes and trigger doubling instead of driving the dpad.
    #[derive(Debug)]
    struct MockAnalogProfile;

    impl ControllerProfile for MockAnalogProfile {
        fn profile_id(&self) -> ProfileId {
            ProfileId::new("test.analog")
        }

        fn label(&self) -> &'static str {
            "Analog Pad"
        }

        fn port_sets(&self) -> &[PortSet] {
            static PORTS: &[AttachmentId] = &[AttachmentId::new("test.topology.slot")];
            static SETS: &[PortSet] = &[PortSet { ports: PORTS }];
            SETS
        }

        fn port_groups(&self) -> &[&[ControlInfo]] {
            static CONTROLS: &[ControlInfo] = &[ControlInfo {
                id: ControlId::digital(DigitalControlId::new("test.topology.stick")),
                label: "Stick",
                kind: ControlKind::Analog,
                abstract_key: Some(AbstractKey::Axis1X),
            }];
            static GROUPS: &[&[ControlInfo]] = &[CONTROLS];
            GROUPS
        }
    }

    #[test]
    fn clear_multi_port_does_nothing_for_single_port() {
        let profile = MockSinglePort;
        let slot = AttachmentId::new("test.slot");
        let mut assignments: Vec<(AttachmentId, Option<Rc<dyn ControllerProfile>>)> =
            vec![(slot, Some(Rc::new(MockSinglePort)))];
        clear_multi_port_conflicts(slot, &profile, &mut assignments);
        assert!(assignments[0].1.is_some());
    }

    #[test]
    fn clear_multi_port_clears_other_ports() {
        let profile = MockMultiPort;
        let p1 = AttachmentId::new("test.p1");
        let p2 = AttachmentId::new("test.p2");
        let mut assignments: Vec<(AttachmentId, Option<Rc<dyn ControllerProfile>>)> = vec![
            (p1, Some(Rc::new(MockMultiPort))),
            (p2, Some(Rc::new(MockMultiPort))),
        ];
        clear_multi_port_conflicts(p1, &profile, &mut assignments);
        assert!(assignments[0].1.is_some(), "P1 should stay assigned");
        assert!(assignments[1].1.is_none(), "P2 should be cleared");
    }

    #[test]
    fn clear_multi_port_does_not_clear_unrelated() {
        let profile = MockMultiPort;
        let p1 = AttachmentId::new("test.p1");
        let p2 = AttachmentId::new("test.p2");
        let other = AttachmentId::new("test.other");
        let mut assignments: Vec<(AttachmentId, Option<Rc<dyn ControllerProfile>>)> = vec![
            (other, Some(Rc::new(MockSinglePort))),
            (p1, Some(Rc::new(MockMultiPort))),
            (p2, Some(Rc::new(MockMultiPort))),
        ];
        clear_multi_port_conflicts(p1, &profile, &mut assignments);
        assert!(assignments[0].1.is_some(), "Unrelated port unchanged");
        assert!(assignments[1].1.is_some(), "P1 stays");
        assert!(assignments[2].1.is_none(), "P2 cleared");
    }

    #[test]
    fn build_topology_returns_empty_model_without_controllers() {
        let topology = build_topology(&[], &[]);

        assert!(topology.ports().is_empty());
        assert!(topology.devices().is_empty());
    }

    #[test]
    fn build_topology_describes_assigned_controller() {
        let slot = AttachmentId::new("test.topology.slot");
        let profile: Rc<dyn ControllerProfile> = Rc::new(MockTopologyProfile);
        let topology = build_topology(
            &[(slot, Some(profile))],
            &[SlotInfo {
                id: slot,
                label: "Topology Port",
            }],
        );

        assert_eq!(topology.ports().len(), 1);
        assert_eq!(topology.ports()[0].label(), "Topology Port");
        assert_eq!(topology.devices().len(), 1);
        assert_eq!(topology.devices()[0].kind().as_str(), "test.topology.pad");
        assert_eq!(topology.devices()[0].controls().len(), 1);
    }

    #[test]
    fn rebuild_input_map_maps_matching_keyboard_binding() {
        let attachment = AttachmentId::new("test.topology.slot");
        let control = ControlId::digital(DigitalControlId::new("test.topology.a"));
        let mut field_map = UnifiedFieldMap::new();
        let _ = field_map.insert((attachment, control), 7);
        let bindings = [KeyboardBinding::new(
            attachment.as_str(),
            PersistedControlId::digital(control.as_str()),
            Key::KeyA,
        )];
        let mut key_map = HashMap::from([(Key::KeyB, 2)]);

        rebuild_input_map(&field_map, &bindings, &mut key_map).expect("no duplicates");

        assert_eq!(key_map, HashMap::from([(Key::KeyA, 7)]));
    }

    #[test]
    fn physical_key_conflicts_are_deterministic_and_analog_ids_do_not_alias() {
        let slot = AttachmentId::new("test.slot");
        let a = DigitalControlId::new("test.a");
        let b = DigitalControlId::new("test.b");
        let bindings = [
            KeyboardBinding::new(
                slot.as_str(),
                PersistedControlId::analog(a.as_str()),
                Key::KeyB,
            ),
            KeyboardBinding::new(
                slot.as_str(),
                PersistedControlId::digital(a.as_str()),
                Key::KeyA,
            ),
            KeyboardBinding::new(
                slot.as_str(),
                PersistedControlId::digital(b.as_str()),
                Key::KeyA,
            ),
        ];
        for reverse in [false, true] {
            let mut entries = vec![
                ((slot, ControlId::digital(a)), 1),
                ((slot, ControlId::digital(b)), 2),
            ];
            if reverse {
                entries.reverse();
            }
            let fields = nerust_input_traits::collect_first_wins(entries);
            let mut result = HashMap::new();
            let error = rebuild_input_map(&fields, &bindings, &mut result).unwrap_err();
            assert_eq!(error.control, "test.b");
            assert_eq!(result, HashMap::from([(Key::KeyA, 1)]));
        }
    }

    #[test]
    fn source_buttons_share_one_suppression_set_and_pads_release_alone() {
        use nerust_input_traits::{SourceButtonId, StandardButton};
        let mut session = crate::session::test_util::test_session();
        let pad = session.pad_source_for(11);
        let south = SourceButtonId::Pad(StandardButton::South);
        session.handle_source_button(pad, south, true);
        session.handle_keyboard_key(Key::KeyA, true);
        assert!(session.input.pressed.contains(&(pad, south)));
        // Pad repeats change nothing; the release below still re-syncs.
        session.handle_source_button(pad, south, true);
        session.release_pad_presses();
        assert!(
            !session
                .input
                .pressed
                .iter()
                .any(|(_, button)| matches!(button, SourceButtonId::Pad(_)))
        );
        assert!(
            session
                .input
                .pressed
                .contains(&(SourceId::KEYBOARD, SourceButtonId::Key(Key::KeyA)))
        );
        session.clear_input();
    }

    #[test]
    fn pad_resolution_uses_live_assignments_first_port_wins() {
        use nerust_input_traits::StandardButton;
        let mut session = crate::session::test_util::test_session();
        session.input.current_assignments = InputAssignments::new(vec![(
            AttachmentId::new("test.topology.slot"),
            Some(Rc::new(MockTopologyProfile)),
        )]);
        let found = session.input.control_with_dpad_for_abstract(
            StandardButton::South.abstract_key().expect("mapped"),
            None,
        );
        assert_eq!(
            found.expect("topology control").0.0,
            AttachmentId::new("test.topology.slot")
        );
        // A pinned slot outside the assignments resolves nothing.
        assert!(
            session
                .input
                .control_with_dpad_for_abstract(
                    StandardButton::South.abstract_key().expect("mapped"),
                    Some(3)
                )
                .is_none()
        );
        assert!(
            session
                .input
                .control_with_dpad_for_abstract(AbstractKey::Guide, None)
                .is_none()
        );
    }

    #[test]
    fn pad_guide_triggers_pause_shortcut() {
        use nerust_input_traits::{SourceButtonId, StandardButton};
        use nerust_settings_core::model::input::{ShortcutAction, ShortcutBinding};
        let mut session = crate::session::test_util::test_session();
        session.note_pad_connected(11, "test-pad-11", None);
        let pad = session.pad_source_for(11);
        // Unbound pad buttons drive gameplay (None), never a shortcut.
        assert!(
            session
                .handle_source_button(pad, SourceButtonId::Pad(StandardButton::South), true)
                .is_none()
        );
        let mut next = session.settings_snapshot().clone();
        next.shared.input.shortcuts.keyboard = vec![ShortcutBinding {
            action: ShortcutAction::TogglePause,
            key: None,
            pads: std::collections::BTreeMap::from([(
                "test-pad-11".to_string(),
                StandardButton::Guide,
            )]),
        }];
        session.apply_settings(next).unwrap();
        let shortcut =
            session.handle_source_button(pad, SourceButtonId::Pad(StandardButton::Guide), true);
        assert!(matches!(
            shortcut,
            Some(KeyboardShortcut::Session(ShortcutAction::TogglePause))
        ));
        session.clear_input();
    }

    #[test]
    fn shortcut_buttons_route_per_pad() {
        use nerust_input_traits::{SourceButtonId, StandardButton};
        use nerust_settings_core::model::input::{ShortcutAction, ShortcutBinding};
        let mut session = crate::session::test_util::test_session();
        session.note_pad_connected(11, "test-pad-11", None);
        session.note_pad_connected(12, "test-pad-12", None);
        let pad0 = session.pad_source_for(11);
        let pad1 = session.pad_source_for(12);
        // Same action, independent buttons: South on pad 0, Guide on pad 1.
        let mut next = session.settings_snapshot().clone();
        next.shared.input.shortcuts.keyboard = vec![ShortcutBinding {
            action: ShortcutAction::TogglePause,
            key: None,
            pads: std::collections::BTreeMap::from([
                ("test-pad-11".to_string(), StandardButton::South),
                ("test-pad-12".to_string(), StandardButton::Guide),
            ]),
        }];
        session.apply_settings(next).unwrap();
        // Pad 0's Guide no longer pauses: the button moved to pad 1.
        assert!(
            session
                .handle_source_button(pad0, SourceButtonId::Pad(StandardButton::Guide), true)
                .is_none()
        );
        session.clear_input();
        assert!(matches!(
            session.handle_source_button(pad0, SourceButtonId::Pad(StandardButton::South), true),
            Some(KeyboardShortcut::Session(ShortcutAction::TogglePause))
        ));
        session.clear_input();
        assert!(matches!(
            session.handle_source_button(pad1, SourceButtonId::Pad(StandardButton::Guide), true),
            Some(KeyboardShortcut::Session(ShortcutAction::TogglePause))
        ));
        session.clear_input();
        // Pad 1's South is unbound: no fire.
        assert!(
            session
                .handle_source_button(pad1, SourceButtonId::Pad(StandardButton::South), true)
                .is_none()
        );
        session.clear_input();
    }

    #[test]
    fn parked_pad_shortcut_buttons_do_not_fire() {
        use nerust_input_traits::{SourceButtonId, StandardButton};
        use nerust_settings_core::model::input::{ShortcutAction, ShortcutBinding};
        let mut session = crate::session::test_util::test_session();
        session.note_pad_connected(11, "test-pad-11", None);
        let pad = session.pad_source_for(11);
        let mut next = session.settings_snapshot().clone();
        next.shared
            .input
            .gamepad
            .pad_ports
            .get_mut("test-pad-11")
            .unwrap()
            .slot = None;
        next.shared.input.shortcuts.keyboard = vec![ShortcutBinding {
            action: ShortcutAction::TogglePause,
            key: None,
            pads: std::collections::BTreeMap::from([(
                "test-pad-11".to_string(),
                StandardButton::Guide,
            )]),
        }];
        session.apply_settings(next).unwrap();
        assert!(
            session
                .handle_source_button(pad, SourceButtonId::Pad(StandardButton::Guide), true)
                .is_none(),
            "unassigned pads never fire shortcuts"
        );
        session.clear_input();
    }

    #[test]
    fn held_trigger_never_refires_without_release() {
        use nerust_input_traits::{GamepadAxis, StandardButton};
        use nerust_settings_core::model::input::{ShortcutAction, ShortcutBinding};
        // One invariant in three phases: a held trigger fires exactly
        // once per squeeze, no matter what clears run underneath it.
        let mut session = crate::session::test_util::test_session();
        session.note_pad_connected(11, "test-pad-11", None);
        let pad = session.pad_source_for(11);
        let mut next = session.settings_snapshot().clone();
        next.shared.input.shortcuts.keyboard = vec![ShortcutBinding {
            action: ShortcutAction::TogglePause,
            key: None,
            pads: std::collections::BTreeMap::from([(
                "test-pad-11".to_string(),
                StandardButton::LeftTrigger,
            )]),
        }];
        session.apply_settings(next).unwrap();
        // Squeeze fires once.
        assert!(
            session
                .handle_source_axis(pad, GamepadAxis::LeftTrigger, 0.95)
                .is_some(),
            "full squeeze fires"
        );
        // Phase 1, suspended frames: level state clears every tick but
        // must not look like releases; the streaming hold stays silent.
        for _ in 0..3 {
            session.clear_fields_while_suspended();
            assert!(
                session
                    .handle_source_axis(pad, GamepadAxis::LeftTrigger, 0.95)
                    .is_none(),
                "held pull stays silent across suspended clears"
            );
        }
        // Phase 2, gated key events: a keyboard event on the disabled
        // surface releases keyboard holds only, so the next falling
        // sample still reads as release-direction, never a fresh press.
        session.handle_keyboard_key(Key::Space, true);
        session.handle_keyboard_key(Key::Space, false);
        session.release_keyboard_presses();
        assert!(
            session
                .handle_source_axis(pad, GamepadAxis::LeftTrigger, 0.966)
                .is_none(),
            "falling sample stays silent after gated key events"
        );
        // Phase 3, genuine release then re-squeeze: fires exactly once.
        assert!(
            session
                .handle_source_axis(pad, GamepadAxis::LeftTrigger, 0.763)
                .is_none(),
            "release fires nothing"
        );
        assert!(
            session
                .handle_source_axis(pad, GamepadAxis::LeftTrigger, 1.0)
                .is_some(),
            "re-squeeze fires again"
        );
        session.clear_input();
    }

    #[test]
    fn one_physical_press_fires_its_shortcut_once_across_sources() {
        use nerust_input_traits::{SourceButtonId, StandardButton};
        use nerust_settings_core::model::input::{ShortcutAction, ShortcutBinding};
        // Dual delivery (Kotlin bridge plus winit) of one physical press,
        // or two inputs sharing an action, must not toggle twice: the
        // action fires once while held, from whichever source arrives
        // first. Either trigger, not both together.
        let mut session = crate::session::test_util::test_session();
        let mut next = session.settings_snapshot().clone();
        next.shared.input.shortcuts.keyboard = vec![ShortcutBinding {
            action: ShortcutAction::TogglePause,
            key: Some(Key::Space),
            pads: std::collections::BTreeMap::from([(
                "test-pad-11".to_string(),
                StandardButton::Guide,
            )]),
        }];
        session.apply_settings(next).unwrap();
        session.note_pad_connected(11, "test-pad-11", None);
        let pad = session.pad_source_for(11);
        assert!(
            session.handle_keyboard_key(Key::Space, true).is_some(),
            "first source fires"
        );
        assert!(
            session
                .handle_source_button(pad, SourceButtonId::Pad(StandardButton::Guide), true)
                .is_none(),
            "second source suppresses while held"
        );
        session.handle_source_button(pad, SourceButtonId::Pad(StandardButton::Guide), false);
        session.handle_keyboard_key(Key::Space, false);
        assert!(
            session
                .handle_source_button(pad, SourceButtonId::Pad(StandardButton::Guide), true)
                .is_some(),
            "release re-arms the action"
        );
        session.clear_input();
    }

    #[test]
    fn focus_loss_release_re_arms_shortcuts() {
        // A shortcut held across focus loss must fire again on the next
        // press: the bulk release clears the held action like any release.
        use nerust_input_traits::{SourceButtonId, StandardButton};
        use nerust_settings_core::model::input::{ShortcutAction, ShortcutBinding};
        let mut session = crate::session::test_util::test_session();
        let mut next = session.settings_snapshot().clone();
        next.shared.input.shortcuts.keyboard = vec![ShortcutBinding {
            action: ShortcutAction::TogglePause,
            key: None,
            pads: std::collections::BTreeMap::from([(
                "test-pad-11".to_string(),
                StandardButton::Guide,
            )]),
        }];
        session.apply_settings(next).unwrap();
        session.note_pad_connected(11, "test-pad-11", None);
        let pad = session.pad_source_for(11);
        assert!(
            session
                .handle_source_button(pad, SourceButtonId::Pad(StandardButton::Guide), true)
                .is_some(),
            "first press fires"
        );
        session.release_pad_presses();
        assert!(
            session
                .handle_source_button(pad, SourceButtonId::Pad(StandardButton::Guide), true)
                .is_some(),
            "post-loss press fires instead of staying suppressed"
        );
        session.clear_input();
    }

    #[test]
    fn keyboard_routing_honors_port_membership() {
        use nerust_settings_core::model::app_state::PORT_PLAYER_2;
        use nerust_settings_core::model::input::{
            IMPLICIT_PROFILE_ID, KeyboardBinding, KeyboardProfile, PersistedControlId,
            SystemInputSettings,
        };
        let mut session = crate::session::test_util::test_session();
        let system = session.active_system_id_box().expect("test system active");
        // Two player bindings plus one unresolvable attachment (fail open).
        let profile = KeyboardProfile {
            bindings: vec![
                KeyboardBinding::new(
                    "test pad player1",
                    PersistedControlId::digital("test.a"),
                    Key::KeyA,
                ),
                KeyboardBinding::new(
                    "test pad player2",
                    PersistedControlId::digital("test.b"),
                    Key::KeyB,
                ),
                KeyboardBinding::new(
                    "unparseable attachment",
                    PersistedControlId::digital("test.c"),
                    Key::KeyC,
                ),
            ],
        };
        let mut system_settings = SystemInputSettings::default();
        system_settings
            .keyboard_profiles
            .insert(IMPLICIT_PROFILE_ID.to_string(), profile);
        let mut next = session.settings_snapshot().clone();
        next.shared.input.systems.insert(system, system_settings);
        // Fresh default: builtin keyboard drives every port.
        session.apply_settings(next.clone()).unwrap();
        let source = &session.input.keys.source;
        assert!(source.contains_key(&Key::KeyA), "p1 reachable by default");
        assert!(source.contains_key(&Key::KeyB), "p2 reachable by default");
        assert!(source.contains_key(&Key::KeyC), "unresolvable stays");
        // Restricted to player 1: the player-2 binding parks.
        next.app_state.port_devices.remove(PORT_PLAYER_2);
        session.apply_settings(next.clone()).unwrap();
        let source = &session.input.keys.source;
        assert!(source.contains_key(&Key::KeyA), "p1 still reachable");
        assert!(!source.contains_key(&Key::KeyB), "p2 parked");
        assert!(source.contains_key(&Key::KeyC), "unresolvable stays");
    }

    #[test]
    fn pad_overrides_rebuild_from_active_system_settings() {
        use nerust_input_traits::StandardButton;
        use nerust_settings_core::model::input::{
            PadBinding, PersistedControlId, SystemInputSettings,
        };
        let mut session = crate::session::test_util::test_session();
        let system = session.active_system_id_box().expect("test system active");
        // No overrides by default: the maps stay empty.
        session.rebuild_key_field_map();
        assert!(
            session
                .input
                .pads
                .binding_map
                .values()
                .all(|map| map.is_empty())
        );
        // One digital override on pad 0; the analog entry never lands.
        let mut system_settings = SystemInputSettings::default();
        system_settings.pad_bindings.insert(
            "test-pad-11".to_string(),
            vec![
                PadBinding::new(
                    "test.topology.slot",
                    PersistedControlId::digital("test.topology.a"),
                    StandardButton::East,
                ),
                PadBinding::new(
                    "test.topology.slot",
                    PersistedControlId::analog("test.topology.x"),
                    StandardButton::West,
                ),
            ],
        );
        let mut next = session.settings_snapshot().clone();
        next.shared.input.systems.insert(system, system_settings);
        session.apply_settings(next).unwrap();
        let map = &session.input.pads.binding_map
            [&crate::session::PadTopology::guid_for_descriptor("test-pad-11")];
        assert_eq!(map.len(), 1, "analog entries never reach the map");
        assert_eq!(
            (
                map[&StandardButton::East].attachment,
                map[&StandardButton::East].control
            ),
            (
                AttachmentId::new("test.topology.slot"),
                DigitalControlId::new("test.topology.a")
            )
        );
        assert!(
            session.input.pads.binding_map.len() == 1
                && session.input.pads.binding_map.contains_key(
                    &crate::session::PadTopology::guid_for_descriptor("test-pad-11")
                ),
            "only the configured device carries overrides"
        );
    }

    #[test]
    fn pad_override_duplicates_keep_first_like_keyboard() {
        use nerust_input_traits::StandardButton;
        use nerust_settings_core::model::input::{
            PadBinding, PersistedControlId, SystemInputSettings,
        };
        let mut session = crate::session::test_util::test_session();
        let system = session.active_system_id_box().expect("test system active");
        let mut system_settings = SystemInputSettings::default();
        system_settings.pad_bindings.insert(
            "test-pad-11".to_string(),
            vec![
                PadBinding::new(
                    "test.topology.slot",
                    PersistedControlId::digital("test.topology.a"),
                    StandardButton::East,
                ),
                PadBinding::new(
                    "test.topology.slot",
                    PersistedControlId::digital("test.topology.b"),
                    StandardButton::East,
                ),
            ],
        );
        let mut next = session.settings_snapshot().clone();
        next.shared.input.systems.insert(system, system_settings);
        session.apply_settings(next).unwrap();
        let map = &session.input.pads.binding_map
            [&crate::session::PadTopology::guid_for_descriptor("test-pad-11")];
        assert_eq!(map.len(), 1);
        assert_eq!(
            map[&StandardButton::East].control,
            DigitalControlId::new("test.topology.a"),
            "first entry wins, the duplicate only logs"
        );
    }

    #[test]
    fn pad_override_swap_drives_remapped_fields() {
        // A/B swap on a pad screen must reach the game: South drives
        // control b and East drives control a after the swap.
        use nerust_input_traits::{ControlId, SourceButtonId, StandardButton};
        use nerust_settings_core::model::input::{
            PadBinding, PersistedControlId, SystemInputSettings,
        };
        let mut session = crate::session::test_util::test_session();
        session.input.current_assignments = InputAssignments::new(vec![(
            AttachmentId::new("test.topology.slot"),
            Some(Rc::new(MockTopologyProfile)),
        )]);
        let mut next = session.settings_snapshot().clone();
        let system = session.active_system_id_box().expect("test system active");
        let mut system_settings = SystemInputSettings::default();
        system_settings.pad_bindings.insert(
            "test-pad-11".to_string(),
            vec![
                PadBinding::new(
                    "test.topology.slot",
                    PersistedControlId::digital("test.topology.b"),
                    StandardButton::South,
                ),
                PadBinding::new(
                    "test.topology.slot",
                    PersistedControlId::digital("test.topology.a"),
                    StandardButton::East,
                ),
            ],
        );
        next.shared.input.systems.insert(system, system_settings);
        session.apply_settings(next).unwrap();
        // Observable runtime: the mock core contributes no field map, so
        // install one for the swapped controls.
        let attachment = AttachmentId::new("test.topology.slot");
        let mut parts = crate::test_helpers::build_test_core_parts();
        let _ = parts.field_map.insert(
            (
                attachment,
                ControlId::digital(DigitalControlId::new("test.topology.a")),
            ),
            1,
        );
        let _ = parts.field_map.insert(
            (
                attachment,
                ControlId::digital(DigitalControlId::new("test.topology.b")),
            ),
            2,
        );
        let (emu_core, gui_input, field_map, host_peripherals) =
            crate::emu_core::EmuCore::from_parts(parts);
        session.emu.runtime = Some(crate::session::ActiveRuntime {
            core: Box::new(emu_core),
            input: gui_input,
            field_map,
            host_peripherals,
        });
        session.note_pad_connected(11, "test-pad-11", None);
        let pad = session.pad_source_for(11);
        session.handle_source_button(pad, SourceButtonId::Pad(StandardButton::South), true);
        assert_eq!(
            session.input.press_state.asserted_fields(),
            vec![2],
            "swapped South drives control b, not a"
        );
        session.handle_source_button(pad, SourceButtonId::Pad(StandardButton::South), false);
        session.handle_source_button(pad, SourceButtonId::Pad(StandardButton::East), true);
        assert_eq!(
            session.input.press_state.asserted_fields(),
            vec![1],
            "swapped East drives control a, not b"
        );
        session.handle_source_button(pad, SourceButtonId::Pad(StandardButton::East), false);
        assert!(
            session.input.press_state.asserted_fields().is_empty(),
            "releases unassert"
        );
        session.clear_input();
    }

    #[test]
    fn gamepad_event_entry_drives_fields() {
        // The shared entry must behave exactly like the direct calls:
        // connect, press, and release through one FakeSource batch.
        use nerust_input_traits::{ControlId, DeviceEvent, FakeSource, GamepadEvent, PollSource};
        use nerust_settings_core::model::input::{
            PadBinding, PersistedControlId, SystemInputSettings,
        };
        let mut session = crate::session::test_util::test_session();
        session.input.current_assignments = InputAssignments::new(vec![(
            AttachmentId::new("test.topology.slot"),
            Some(Rc::new(MockTopologyProfile)),
        )]);
        let mut next = session.settings_snapshot().clone();
        let system = session.active_system_id_box().expect("test system active");
        let mut system_settings = SystemInputSettings::default();
        system_settings.pad_bindings.insert(
            "test-pad-11".to_string(),
            vec![
                PadBinding::new(
                    "test.topology.slot",
                    PersistedControlId::digital("test.topology.b"),
                    StandardButton::South,
                ),
                PadBinding::new(
                    "test.topology.slot",
                    PersistedControlId::digital("test.topology.a"),
                    StandardButton::East,
                ),
            ],
        );
        next.shared.input.systems.insert(system, system_settings);
        session.apply_settings(next).unwrap();
        let attachment = AttachmentId::new("test.topology.slot");
        let mut parts = crate::test_helpers::build_test_core_parts();
        let _ = parts.field_map.insert(
            (
                attachment,
                ControlId::digital(DigitalControlId::new("test.topology.a")),
            ),
            1,
        );
        let _ = parts.field_map.insert(
            (
                attachment,
                ControlId::digital(DigitalControlId::new("test.topology.b")),
            ),
            2,
        );
        let (emu_core, gui_input, field_map, host_peripherals) =
            crate::emu_core::EmuCore::from_parts(parts);
        session.emu.runtime = Some(crate::session::ActiveRuntime {
            core: Box::new(emu_core),
            input: gui_input,
            field_map,
            host_peripherals,
        });
        let mut source = FakeSource::new(vec![
            DeviceEvent {
                device: 11,
                event: GamepadEvent::Connected {
                    descriptor: "test-pad-11".to_string(),
                    name: None,
                },
            },
            DeviceEvent {
                device: 11,
                event: GamepadEvent::Button {
                    button: StandardButton::South,
                    pressed: true,
                },
            },
        ]);
        for DeviceEvent { device, event } in source.poll() {
            session.apply_gamepad_event(device, event);
        }
        assert_eq!(
            session.input.press_state.asserted_fields(),
            vec![2],
            "South drives control b through the entry"
        );
        session.apply_gamepad_event(
            11,
            GamepadEvent::Button {
                button: StandardButton::South,
                pressed: false,
            },
        );
        session.apply_gamepad_event(
            11,
            GamepadEvent::Button {
                button: StandardButton::East,
                pressed: true,
            },
        );
        assert_eq!(
            session.input.press_state.asserted_fields(),
            vec![1],
            "East drives control a through the entry"
        );
        session.apply_gamepad_event(
            11,
            GamepadEvent::Button {
                button: StandardButton::East,
                pressed: false,
            },
        );
        assert!(
            session.input.press_state.asserted_fields().is_empty(),
            "releases unassert"
        );
        session.clear_input();
    }

    #[test]
    fn apply_motion_publishes_latest_sample() {
        use nerust_core_traits::peripheral::{AccelerationSample, accelerometer_channel};
        use nerust_input_traits::GamepadMotion;
        let mut session = crate::session::test_util::test_session();
        let (handle, port) = accelerometer_channel();
        session
            .emu
            .runtime
            .as_mut()
            .expect("test runtime")
            .host_peripherals
            .accelerometer = Some(handle);
        session.apply_motion(GamepadMotion {
            gyro: [0.0; 3],
            accel: [0.5, -0.25, 0.0],
        });
        assert_eq!(
            port.latest(),
            Some(AccelerationSample::new(0.5, -0.25)),
            "planar accel reaches the cartridge channel"
        );
        session.apply_motion(GamepadMotion {
            gyro: [0.0; 3],
            accel: [f32::NAN, 0.0, 0.0],
        });
        assert_eq!(
            port.latest(),
            None,
            "non-finite samples clear the channel instead of poisoning it"
        );
    }

    #[test]
    fn rumble_intensity_zero_without_cartridge() {
        let session = crate::session::test_util::test_session();
        assert_eq!(session.rumble_intensity(), 0);
    }

    #[test]
    fn rumble_intensity_reflects_cartridge_motor() {
        // Channel-to-session read: the cartridge half is pinned by
        // `mbc5_rumble_tracks_frame_pause_resume_and_unload` in gbc_core;
        // this pins the session half (port publish reaches the read).
        use nerust_core_traits::peripheral::{RumbleState, rumble_channel};
        let mut session = crate::session::test_util::test_session();
        let (handle, port) = rumble_channel();
        port.publish(RumbleState::FULL);
        session
            .emu
            .runtime
            .as_mut()
            .expect("test runtime")
            .host_peripherals
            .rumble = Some(handle);
        assert_eq!(session.rumble_intensity(), 255);
        port.publish(RumbleState::OFF);
        assert_eq!(session.rumble_intensity(), 0);
    }

    #[test]
    fn stale_disconnect_keeps_live_pad_on_its_rank() {
        // Android-side twin: pad A disconnects, pad B connects. The
        // settings write lands on pad B's device row and the commit path
        // must read that row too — live-compact indexing would apply
        // stale A's row to B (or nothing at all).
        use nerust_input_traits::{ControlId, SourceButtonId, StandardButton};
        use nerust_settings_core::model::input::{
            PadBinding, PersistedControlId, SystemInputSettings,
        };
        let mut session = crate::session::test_util::test_session();
        session.note_pad_connected(11, "pad-a", None);
        session.note_pad_disconnected(11);
        session.note_pad_connected(12, "pad-b", None);
        let pad = session.pad_source_for(12);
        let mut next = session.settings_snapshot().clone();
        let system = session.active_system_id_box().expect("test system active");
        let mut system_settings = SystemInputSettings::default();
        system_settings.pad_bindings.insert(
            "pad-b".to_string(),
            vec![
                PadBinding::new(
                    "test.topology.slot",
                    PersistedControlId::digital("test.topology.b"),
                    StandardButton::South,
                ),
                PadBinding::new(
                    "test.topology.slot",
                    PersistedControlId::digital("test.topology.a"),
                    StandardButton::East,
                ),
            ],
        );
        next.shared.input.systems.insert(system, system_settings);
        session.apply_settings(next).unwrap();
        let attachment = AttachmentId::new("test.topology.slot");
        let mut parts = crate::test_helpers::build_test_core_parts();
        let _ = parts.field_map.insert(
            (
                attachment,
                ControlId::digital(DigitalControlId::new("test.topology.a")),
            ),
            1,
        );
        let _ = parts.field_map.insert(
            (
                attachment,
                ControlId::digital(DigitalControlId::new("test.topology.b")),
            ),
            2,
        );
        let (emu_core, gui_input, field_map, host_peripherals) =
            crate::emu_core::EmuCore::from_parts(parts);
        session.emu.runtime = Some(crate::session::ActiveRuntime {
            core: Box::new(emu_core),
            input: gui_input,
            field_map,
            host_peripherals,
        });
        session.handle_source_button(pad, SourceButtonId::Pad(StandardButton::South), true);
        assert_eq!(
            session.input.press_state.asserted_fields(),
            vec![2],
            "stale disconnect must not shift the swap: South still drives b"
        );
        session.handle_source_button(pad, SourceButtonId::Pad(StandardButton::South), false);
        session.clear_input();
    }

    #[test]
    fn stray_pre_connect_key_never_shifts_a_swap_onto_the_wrong_pad() {
        // Third-report regression (GBA A/B swap showed in settings but not
        // in game): a stray pre-connect key from another device id must
        // neither drive pad 0 nor shift the real pad's overrides. The UI
        // sorts by the descriptor mirror (pad 0 == the real pad), so the
        // commit path must resolve the same rank.
        use nerust_input_traits::{ControlId, SourceButtonId, StandardButton};
        use nerust_settings_core::model::input::{
            PadBinding, PersistedControlId, SystemInputSettings,
        };
        let mut session = crate::session::test_util::test_session();
        session.input.current_assignments = InputAssignments::new(vec![(
            AttachmentId::new("test.topology.slot"),
            Some(Rc::new(MockTopologyProfile)),
        )]);
        // Stray key from a device that never connects: parks, reserves
        // nothing, and never appears in the descriptor mirror.
        let stray = session.pad_source_for(77);
        session.handle_source_button(stray, SourceButtonId::Pad(StandardButton::South), true);
        assert!(session.input.press_state.asserted_fields().is_empty());
        assert!(session.pad_descriptors().is_empty());
        // The real pad connects after the stray: UI pad 0, setting rank 0.
        session.note_pad_connected(11, "test-pad-11", None);
        let pad = session.pad_source_for(11);
        assert_eq!(session.pad_descriptors(), vec!["test-pad-11".to_string()]);
        // A/B swap stored at UI pad 0 (the vault index).
        let mut next = session.settings_snapshot().clone();
        let system = session.active_system_id_box().expect("test system active");
        let mut system_settings = SystemInputSettings::default();
        system_settings.pad_bindings.insert(
            "test-pad-11".to_string(),
            vec![
                PadBinding::new(
                    "test.topology.slot",
                    PersistedControlId::digital("test.topology.b"),
                    StandardButton::South,
                ),
                PadBinding::new(
                    "test.topology.slot",
                    PersistedControlId::digital("test.topology.a"),
                    StandardButton::East,
                ),
            ],
        );
        next.shared.input.systems.insert(system, system_settings);
        session.apply_settings(next).unwrap();
        let attachment = AttachmentId::new("test.topology.slot");
        let mut parts = crate::test_helpers::build_test_core_parts();
        let _ = parts.field_map.insert(
            (
                attachment,
                ControlId::digital(DigitalControlId::new("test.topology.a")),
            ),
            1,
        );
        let _ = parts.field_map.insert(
            (
                attachment,
                ControlId::digital(DigitalControlId::new("test.topology.b")),
            ),
            2,
        );
        let (emu_core, gui_input, field_map, host_peripherals) =
            crate::emu_core::EmuCore::from_parts(parts);
        session.emu.runtime = Some(crate::session::ActiveRuntime {
            core: Box::new(emu_core),
            input: gui_input,
            field_map,
            host_peripherals,
        });
        session.handle_source_button(pad, SourceButtonId::Pad(StandardButton::South), true);
        assert_eq!(
            session.input.press_state.asserted_fields(),
            vec![2],
            "stray key must not shift the swap: South still drives b"
        );
        session.handle_source_button(pad, SourceButtonId::Pad(StandardButton::South), false);
        session.handle_source_button(pad, SourceButtonId::Pad(StandardButton::East), true);
        assert_eq!(
            session.input.press_state.asserted_fields(),
            vec![1],
            "stray key must not shift the swap: East still drives a"
        );
        session.handle_source_button(pad, SourceButtonId::Pad(StandardButton::East), false);
        session.clear_input();
    }

    #[test]
    fn axis_deadzone_reads_per_pad_rows() {
        use nerust_input_traits::GamepadAxis;
        let mut session = crate::session::test_util::test_session();
        session.note_pad_connected(11, "test-pad-11", None);
        session.note_pad_connected(12, "test-pad-12", None);
        let pad0 = session.pad_source_for(11);
        let pad1 = session.pad_source_for(12);
        let mut next = session.settings_snapshot().clone();
        next.shared
            .input
            .gamepad
            .pad_ports
            .get_mut("test-pad-11")
            .unwrap()
            .deadzone_percent = 0;
        next.shared
            .input
            .gamepad
            .pad_ports
            .get_mut("test-pad-12")
            .unwrap()
            .deadzone_percent = 90;
        session.apply_settings(next).unwrap();
        session.handle_source_axis(pad0, GamepadAxis::LeftStickX, 0.5);
        session.handle_source_axis(pad1, GamepadAxis::LeftStickX, 0.5);
        let stored0 = session.input.analogs[&(pad0, GamepadAxis::LeftStickX)];
        let stored1 = session.input.analogs[&(pad1, GamepadAxis::LeftStickX)];
        assert!((stored0 - 0.5).abs() < 1e-6, "zero deadzone stores raw");
        assert_eq!(stored1, 0.0, "wide deadzone swallows the deflection");
        session.clear_input();
    }

    #[test]
    fn axis_events_store_deadzoned_values_and_substitute_stick_dpad() {
        use nerust_input_traits::{GamepadAxis, StandardButton};
        let mut session = crate::session::test_util::test_session();
        session.input.current_assignments = InputAssignments::new(vec![(
            AttachmentId::new("test.topology.slot"),
            Some(Rc::new(MockTopologyProfile)),
        )]);
        session.note_pad_connected(11, "test-pad-11", None);
        let pad = session.pad_source_for(11);
        session.handle_source_axis(pad, GamepadAxis::LeftStickX, 0.5);
        let stored = session
            .input
            .analogs
            .get(&(pad, GamepadAxis::LeftStickX))
            .copied()
            .expect("axis value stored");
        assert!(
            (stored
                - apply_deadzone(
                    0.5,
                    f32::from(nerust_settings_core::model::input::DEFAULT_DEADZONE_PERCENT) / 100.0
                ))
            .abs()
                < 1e-6
        );
        assert!(
            session.input.axis_dpad.get(&(pad, GamepadAxis::LeftStickX))
                == Some(&StandardButton::DpadRight)
        );
        // Recenter clears the substitute; the trigger stores yet never
        // substitutes (no console exposes it).
        session.handle_source_axis(pad, GamepadAxis::LeftStickX, 0.0);
        assert!(
            !session
                .input
                .axis_dpad
                .iter()
                .any(|((source, axis), _)| *source == pad && *axis == GamepadAxis::LeftStickX)
        );
        session.handle_source_axis(pad, GamepadAxis::LeftTrigger, 0.9);
        assert!(
            session
                .input
                .analogs
                .get(&(pad, GamepadAxis::LeftTrigger))
                .copied()
                .expect("trigger stored")
                > 0.0
        );
        assert!(session.input.axis_dpad.is_empty());
        session.clear_input();
        assert!(session.input.analogs.is_empty());
        assert!(session.input.axis_dpad.is_empty());
    }

    #[test]
    fn trigger_axis_drives_trigger_button_bindings() {
        // L2/R2 are bindable buttons, not analog-only: a full trigger
        // press drives LeftTrigger through the button path (overrides,
        // shortcuts), while the axis keeps its analog store and, on
        // digital consoles, the shoulder doubling.
        use nerust_input_traits::{ControlId, GamepadAxis, StandardButton};
        use nerust_settings_core::model::input::{
            PadBinding, PersistedControlId, ShortcutAction, ShortcutBinding, SystemInputSettings,
        };
        let mut session = crate::session::test_util::test_session();
        session.input.current_assignments = InputAssignments::new(vec![(
            AttachmentId::new("test.topology.slot"),
            Some(Rc::new(MockTopologyProfile)),
        )]);
        let mut next = session.settings_snapshot().clone();
        next.shared
            .input
            .gamepad
            .pad_ports
            .entry("test-pad-11".to_string())
            .or_default()
            .deadzone_percent = 0;
        let system = session.active_system_id_box().expect("test system active");
        let mut system_settings = SystemInputSettings::default();
        system_settings.pad_bindings.insert(
            "test-pad-11".to_string(),
            vec![PadBinding::new(
                "test.topology.slot",
                PersistedControlId::digital("test.topology.a"),
                StandardButton::LeftTrigger,
            )],
        );
        next.shared.input.systems.insert(system, system_settings);
        next.shared.input.shortcuts.keyboard = vec![ShortcutBinding {
            action: ShortcutAction::TogglePause,
            key: None,
            pads: std::collections::BTreeMap::from([(
                "test-pad-11".to_string(),
                StandardButton::RightTrigger,
            )]),
        }];
        session.apply_settings(next).unwrap();
        let attachment = AttachmentId::new("test.topology.slot");
        let mut parts = crate::test_helpers::build_test_core_parts();
        let _ = parts.field_map.insert(
            (
                attachment,
                ControlId::digital(DigitalControlId::new("test.topology.a")),
            ),
            1,
        );
        let (emu_core, gui_input, field_map, host_peripherals) =
            crate::emu_core::EmuCore::from_parts(parts);
        session.emu.runtime = Some(crate::session::ActiveRuntime {
            core: Box::new(emu_core),
            input: gui_input,
            field_map,
            host_peripherals,
        });
        session.note_pad_connected(11, "test-pad-11", None);
        let pad = session.pad_source_for(11);
        // Left trigger past the press band drives the override field.
        let fired = session.handle_source_axis(pad, GamepadAxis::LeftTrigger, 1.0);
        assert_eq!(
            session.input.press_state.asserted_fields(),
            vec![1],
            "trigger axis drives the LeftTrigger override"
        );
        assert!(fired.is_none(), "no shortcut bound to the left trigger");
        // Right trigger fires its shortcut while asserting nothing.
        let fired = session.handle_source_axis(pad, GamepadAxis::RightTrigger, 1.0);
        assert!(
            matches!(
                fired,
                Some(KeyboardShortcut::Session(ShortcutAction::TogglePause))
            ),
            "trigger axis fires the RightTrigger shortcut"
        );
        // Release band drops both.
        session.handle_source_axis(pad, GamepadAxis::LeftTrigger, 0.0);
        session.handle_source_axis(pad, GamepadAxis::RightTrigger, 0.0);
        assert!(
            session.input.press_state.asserted_fields().is_empty(),
            "trigger releases unassert"
        );
        session.clear_input();
    }

    #[test]
    fn shallow_diagonal_asserts_dominant_axis_only() {
        use nerust_input_traits::{GamepadAxis, StandardButton};
        let mut session = crate::session::test_util::test_session();
        session.input.current_assignments = InputAssignments::new(vec![(
            AttachmentId::new("test.topology.slot"),
            Some(Rc::new(MockTopologyProfile)),
        )]);
        let mut next = session.settings_snapshot().clone();
        next.shared
            .input
            .gamepad
            .pad_ports
            .entry("test-pad-11".to_string())
            .or_default()
            .deadzone_percent = 0;
        session.apply_settings(next).unwrap();
        session.note_pad_connected(11, "test-pad-11", None);
        let pad = session.pad_source_for(11);
        let held = |session: &SessionHandle, axis: GamepadAxis| {
            session
                .input
                .axis_dpad
                .iter()
                .filter(|((source, held_axis), _)| *source == pad && *held_axis == axis)
                .map(|(_, button)| *button)
                .collect::<Vec<_>>()
        };
        // Hard right first: only Right asserts.
        session.handle_source_axis(pad, GamepadAxis::LeftStickX, 0.8);
        assert_eq!(
            held(&session, GamepadAxis::LeftStickX),
            [StandardButton::DpadRight]
        );
        // Slight down stays a Right: the corner band (0.5) is not met and
        // X dominates, so no diagonal fires.
        session.handle_source_axis(pad, GamepadAxis::LeftStickY, 0.3);
        assert_eq!(
            held(&session, GamepadAxis::LeftStickX),
            [StandardButton::DpadRight]
        );
        assert!(held(&session, GamepadAxis::LeftStickY).is_empty());
        // Deliberate corner: past the band both assert.
        session.handle_source_axis(pad, GamepadAxis::LeftStickY, 0.6);
        assert_eq!(
            held(&session, GamepadAxis::LeftStickX),
            [StandardButton::DpadRight]
        );
        assert_eq!(
            held(&session, GamepadAxis::LeftStickY),
            [StandardButton::DpadDown]
        );
        // X eases off: Right releases, Down holds alone.
        session.handle_source_axis(pad, GamepadAxis::LeftStickX, 0.2);
        assert!(held(&session, GamepadAxis::LeftStickX).is_empty());
        assert_eq!(
            held(&session, GamepadAxis::LeftStickY),
            [StandardButton::DpadDown]
        );
        session.clear_input();
    }

    #[test]
    fn off_port_pads_park_silently() {
        use nerust_input_traits::GamepadAxis;
        let mut session = crate::session::test_util::test_session();
        session.input.current_assignments = InputAssignments::new(vec![(
            AttachmentId::new("test.topology.slot"),
            Some(Rc::new(MockTopologyProfile)),
        )]);
        let mut next = session.settings_snapshot().clone();
        next.shared.input.gamepad.pad_ports = Default::default();
        session.apply_settings(next).unwrap();
        let pad = session.pad_source_for(11);
        session.handle_source_axis(pad, GamepadAxis::LeftStickX, 0.8);
        assert!(
            !session
                .input
                .analogs
                .contains_key(&(pad, GamepadAxis::LeftStickX)),
            "parked pads store nothing"
        );
        assert!(session.input.axis_dpad.is_empty());
        session.clear_input();
    }

    #[test]
    fn primary_pad_source_follows_first_seen_pad() {
        let mut session = crate::session::test_util::test_session();
        assert!(
            session.primary_pad_source().is_none(),
            "no pads seen yet: the caller must drop the keys"
        );
        session.note_pad_connected(11, "test-pad-11", None);
        let pad = session.pad_source_for(11);
        assert_eq!(session.primary_pad_source(), Some(pad));
        session.clear_input();
    }

    #[test]
    fn parked_pads_do_not_fire_shortcuts() {
        use nerust_input_traits::{SourceButtonId, StandardButton};
        use nerust_settings_core::model::input::ShortcutAction;
        let mut session = crate::session::test_util::test_session();
        let mut next = session.settings_snapshot().clone();
        next.shared.input.gamepad.pad_ports = Default::default();
        next.shared.input.shortcuts.keyboard =
            vec![nerust_settings_core::model::input::ShortcutBinding {
                action: ShortcutAction::TogglePause,
                key: None,
                pads: std::collections::BTreeMap::from([(
                    "test-pad-11".to_string(),
                    StandardButton::Guide,
                )]),
            }];
        session.apply_settings(next).unwrap();
        let pad = session.pad_source_for(11);
        assert!(
            session
                .handle_source_button(pad, SourceButtonId::Pad(StandardButton::Guide), true)
                .is_none(),
            "parked pads never fire shortcuts"
        );
        session.clear_input();
    }

    #[test]
    fn connect_migrates_holders_to_descriptor_source() {
        use nerust_input_traits::{GamepadAxis, SourceButtonId, StandardButton};
        let mut session = crate::session::test_util::test_session();
        session.input.current_assignments = InputAssignments::new(vec![(
            AttachmentId::new("test.topology.slot"),
            Some(Rc::new(MockTopologyProfile)),
        )]);
        // Input before the connect event parks on a transient key: the
        // hold records (so the release below still unstrands) but drives
        // no field and stores no analog until the descriptor arrives.
        let transient = session.pad_source_for(7);
        session.handle_source_button(transient, SourceButtonId::Pad(StandardButton::South), true);
        session.handle_source_axis(transient, GamepadAxis::LeftStickX, 0.8);
        assert!(
            session
                .input
                .pressed
                .contains(&(transient, SourceButtonId::Pad(StandardButton::South)))
        );
        assert!(
            !session
                .input
                .analogs
                .contains_key(&(transient, GamepadAxis::LeftStickX)),
            "pre-connect axes park instead of driving pad 0"
        );
        // The connect collapses in place: holders migrate to the
        // descriptor source instead of stranding on the dead key.
        session.note_pad_connected(7, "pad-desc-A", None);
        let descriptor = session.pad_source_for(7);
        assert_ne!(transient, descriptor);
        assert!(
            session
                .input
                .pressed
                .contains(&(descriptor, SourceButtonId::Pad(StandardButton::South)))
        );
        // The parked pre-connect axis stored nothing, so nothing migrates;
        // post-connect input stores under the descriptor source.
        session.handle_source_axis(descriptor, GamepadAxis::LeftStickX, 0.8);
        assert!(
            session
                .input
                .analogs
                .contains_key(&(descriptor, GamepadAxis::LeftStickX))
        );
        assert!(
            session
                .input
                .axis_dpad
                .get(&(descriptor, GamepadAxis::LeftStickX))
                == Some(&StandardButton::DpadRight)
        );
        assert!(
            !session
                .input
                .pressed
                .iter()
                .any(|(source, _)| *source == transient)
        );
        session.clear_input();
    }

    #[test]
    fn connect_collapses_transient_placeholders() {
        let mut session = crate::session::test_util::test_session();
        // Input before the connect event parks on a transient key.
        let transient = session.pad_source_for(7);
        // The connect collapses it: the same pad on a reused id resolves
        // to one descriptor source, with no placeholder left behind.
        session.note_pad_connected(7, "pad-desc-A", None);
        session.note_pad_connected(9, "pad-desc-A", None);
        assert_eq!(session.pad_source_for(9), session.pad_source_for(7));
        assert_ne!(transient, session.pad_source_for(7));
        assert!(
            !session
                .input
                .pads
                .order
                .contains(&crate::session::PadTopology::guid_for_transient(7))
        );
        session.clear_input();
    }

    #[test]
    fn descriptor_identity_survives_id_reuse_and_reconnects() {
        let mut session = crate::session::test_util::test_session();
        session.note_pad_connected(5, "pad-desc-A", None);
        let first = session.pad_source_for(5);
        session.note_pad_disconnected(5);
        // Same descriptor on a reused id resolves to the same pad.
        session.note_pad_connected(9, "pad-desc-A", None);
        assert_eq!(session.pad_source_for(9), first);
        // A different descriptor is a different pad.
        session.note_pad_connected(9, "pad-desc-B", None);
        assert_ne!(session.pad_source_for(9), first);
        // Unknown ids park on transient keys, never on a real pad.
        let transient = session.pad_source_for(77);
        assert_ne!(transient, first);
        session.clear_input();
    }

    #[test]
    fn descriptor_mirror_tracks_collapse_slots() {
        let mut session = crate::session::test_util::test_session();
        // Pre-connect input reserves nothing: connects name slots in
        // connect order, so the vault display cannot skew.
        let _ = session.pad_source_for(7);
        session.note_pad_connected(9, "pad-desc-B", None);
        session.note_pad_connected(7, "pad-desc-A", None);
        assert_eq!(session.pad_descriptors(), &["pad-desc-B", "pad-desc-A"]);
        assert_eq!(
            session.input.pads.order.len(),
            session.pad_descriptors().len(),
            "no transients leak into the mirror"
        );
        // Reconnect reuses the slot; the mirror never moves it.
        session.note_pad_disconnected(7);
        session.note_pad_connected(11, "pad-desc-A", None);
        assert_eq!(session.pad_descriptors(), &["pad-desc-B", "pad-desc-A"]);
        session.clear_input();
    }

    #[test]
    fn suffixed_keys_keep_independent_rows() {
        // Keys arrive final from the producer (UUID-hex with per-unit
        // suffixes); the session never re-splits them. Two identical
        // units arrive as distinct keys and keep independent slots.
        let mut session = crate::session::test_util::test_session();
        session.note_pad_connected(7, "0300deadbeef", Some("Same Pad"));
        session.note_pad_connected(8, "0300deadbeef#1", Some("Same Pad"));
        assert_ne!(session.pad_source_for(7), session.pad_source_for(8));
        let gamepad = &session.settings_snapshot().shared.input.gamepad;
        assert_eq!(
            gamepad.pad_ports["0300deadbeef"].slot,
            Some(0),
            "first unit claims Player 1"
        );
        assert_eq!(
            gamepad.pad_ports["0300deadbeef#1"].slot,
            Some(1),
            "suffixed sibling takes the next free slot instead of parking"
        );
        assert_eq!(
            gamepad.pad_names.get("0300deadbeef#1").map(String::as_str),
            Some("Same Pad")
        );
        session.clear_input();
    }

    #[test]
    fn suffixed_reconnect_resolves_to_its_own_row() {
        let mut session = crate::session::test_util::test_session();
        session.note_pad_connected(7, "0300deadbeef", Some("Same Pad"));
        let first = session.pad_source_for(7);
        session.note_pad_connected(8, "0300deadbeef#1", Some("Same Pad"));
        // Disconnecting the bare unit frees its key; a reconnect with the
        // bare key resolves to the original row, never the sibling's.
        session.note_pad_disconnected(7);
        session.note_pad_connected(9, "0300deadbeef", Some("Same Pad"));
        assert_eq!(session.pad_source_for(9), first);
        assert_eq!(
            session.pad_descriptors(),
            &["0300deadbeef", "0300deadbeef#1"]
        );
        session.clear_input();
    }

    #[test]
    fn reconnect_updates_stored_display_name() {
        let mut session = crate::session::test_util::test_session();
        session.note_pad_connected(7, "0300deadbeef", Some("Old Name"));
        session.note_pad_disconnected(7);
        session.note_pad_connected(9, "0300deadbeef", Some("New Name"));
        assert_eq!(
            session
                .settings_snapshot()
                .shared
                .input
                .gamepad
                .pad_names
                .get("0300deadbeef")
                .map(String::as_str),
            Some("New Name"),
            "renames follow the pad"
        );
        session.clear_input();
    }

    #[test]
    fn release_while_parked_still_unstrands() {
        use nerust_input_traits::{SourceButtonId, StandardButton};
        let mut session = crate::session::test_util::test_session();
        let pad = session.pad_source_for(11);
        session.handle_source_button(pad, SourceButtonId::Pad(StandardButton::South), true);
        // Park mid-hold: the release must still travel (no slot gate).
        let mut next = session.settings_snapshot().clone();
        next.shared.input.gamepad.pad_ports = Default::default();
        session.apply_settings(next).unwrap();
        session.handle_source_button(pad, SourceButtonId::Pad(StandardButton::South), false);
        session.clear_input();
    }

    #[test]
    fn disconnect_releases_winit_holds() {
        use nerust_input_traits::{SourceButtonId, StandardButton};
        let mut session = crate::session::test_util::test_session();
        session.note_pad_connected(5, "pad-disconnect-test", None);
        let pad = session.pad_source_for(5);
        session.handle_source_button(pad, SourceButtonId::Pad(StandardButton::South), true);
        session.note_pad_disconnected(5);
        assert!(
            !session
                .input
                .pressed
                .iter()
                .any(|(source, _)| *source == pad),
            "disconnect drops the pressed hold"
        );
        session.clear_input();
    }

    #[test]
    fn primary_pad_prefers_assigned_over_first_seen() {
        let mut session = crate::session::test_util::test_session();
        session.note_pad_connected(7, "pad-first-parked", None);
        session.note_pad_connected(8, "pad-second-assigned", None);
        let mut next = session.settings_snapshot().clone();
        next.shared
            .input
            .gamepad
            .pad_ports
            .get_mut("pad-first-parked")
            .unwrap()
            .slot = None;
        next.shared
            .input
            .gamepad
            .pad_ports
            .get_mut("pad-second-assigned")
            .unwrap()
            .slot = Some(0);
        session.apply_settings(next).unwrap();
        let second = session.pad_source_for(8);
        assert_eq!(session.primary_pad_source(), Some(second));
        session.clear_input();
    }

    #[test]
    fn negative_device_ids_never_consume_order() {
        let mut session = crate::session::test_util::test_session();
        let before = session.input.pads.order.len();
        let _ = session.pad_source_for(-1);
        assert_eq!(session.input.pads.order.len(), before);
        session.note_pad_connected(-1, "ghost", None);
        assert_eq!(session.input.pads.order.len(), before);
        session.clear_input();
    }

    #[test]
    fn trigger_hysteresis_holds_through_the_release_band() {
        use nerust_input_traits::{GamepadAxis, StandardButton};
        let mut session = crate::session::test_util::test_session();
        session.note_pad_connected(9, "pad-trigger-test", None);
        let pad = session.pad_source_for(9);
        let mut next = session.settings_snapshot().clone();
        next.shared
            .input
            .gamepad
            .pad_ports
            .get_mut("pad-trigger-test")
            .unwrap()
            .slot = Some(0);
        session.apply_settings(next).unwrap();
        session.handle_source_axis(pad, GamepadAxis::LeftTrigger, 0.95);
        assert!(
            session
                .input
                .axis_dpad
                .get(&(pad, GamepadAxis::LeftTrigger))
                == Some(&StandardButton::LeftShoulder),
            "full press engages the shoulder"
        );
        session.handle_source_axis(pad, GamepadAxis::LeftTrigger, 0.85);
        assert!(
            session
                .input
                .axis_dpad
                .get(&(pad, GamepadAxis::LeftTrigger))
                == Some(&StandardButton::LeftShoulder),
            "release band holds instead of flapping"
        );
        session.handle_source_axis(pad, GamepadAxis::LeftTrigger, 0.5);
        assert!(
            !session
                .input
                .axis_dpad
                .iter()
                .any(|((source, axis), _)| *source == pad && *axis == GamepadAxis::LeftTrigger),
            "below the band releases"
        );
        session.clear_input();
    }

    #[test]
    fn routing_follows_the_console_not_a_toggle() {
        // Digital console: triggers double as shoulders and sticks
        // substitute the dpad, with no opt-in anywhere.
        use nerust_input_traits::{GamepadAxis, StandardButton};
        let mut session = crate::session::test_util::test_session();
        session.input.current_assignments = InputAssignments::new(vec![(
            AttachmentId::new("test.topology.slot"),
            Some(Rc::new(MockTopologyProfile)),
        )]);
        session.note_pad_connected(11, "test-pad-11", None);
        let pad = session.pad_source_for(11);
        session.handle_source_axis(pad, GamepadAxis::LeftTrigger, 1.0);
        assert!(
            session
                .input
                .axis_dpad
                .get(&(pad, GamepadAxis::LeftTrigger))
                == Some(&StandardButton::LeftShoulder)
        );
        session.handle_source_axis(pad, GamepadAxis::LeftTrigger, 0.0);
        assert!(session.input.axis_dpad.is_empty());
        session.handle_source_axis(pad, GamepadAxis::LeftStickX, 0.8);
        assert!(
            session.input.axis_dpad.get(&(pad, GamepadAxis::LeftStickX))
                == Some(&StandardButton::DpadRight)
        );
        session.clear_input();
        // Analog console: the same inputs store raw and assert nothing.
        session.input.current_assignments = InputAssignments::new(vec![(
            AttachmentId::new("test.topology.slot"),
            Some(Rc::new(MockAnalogProfile)),
        )]);
        session.rebuild_key_field_map();
        session.handle_source_axis(pad, GamepadAxis::LeftTrigger, 1.0);
        assert!(
            session
                .input
                .analogs
                .contains_key(&(pad, GamepadAxis::LeftTrigger)),
            "analog consoles still record the pull"
        );
        assert!(
            session.input.axis_dpad.is_empty(),
            "no shoulder doubling where triggers stay analog"
        );
        session.handle_source_axis(pad, GamepadAxis::LeftStickX, 0.8);
        assert!(
            session
                .input
                .axis_dpad
                .iter()
                .all(|((source, axis), _)| { *source != pad || *axis != GamepadAxis::LeftStickX }),
            "no dpad substitution where the console drives the stick"
        );
        session.clear_input();
    }

    #[test]
    fn analog_console_parks_substitutes_but_still_stores_axes() {
        use nerust_input_traits::{GamepadAxis, StandardButton};
        let mut session = crate::session::test_util::test_session();
        session.input.current_assignments = InputAssignments::new(vec![(
            AttachmentId::new("test.topology.slot"),
            Some(Rc::new(MockTopologyProfile)),
        )]);
        session.note_pad_connected(11, "test-pad-11", None);
        let pad = session.pad_source_for(11);
        // Digital console: both sticks substitute.
        session.handle_source_axis(pad, GamepadAxis::LeftStickX, 0.8);
        assert!(
            session.input.axis_dpad.get(&(pad, GamepadAxis::LeftStickX))
                == Some(&StandardButton::DpadRight)
        );
        session.clear_input();
        // Analog console (drives the left stick): the substitute parks
        // while the analog value still stores; the right stick keeps
        // substituting.
        session.input.current_assignments = InputAssignments::new(vec![(
            AttachmentId::new("test.topology.slot"),
            Some(Rc::new(MockAnalogProfile)),
        )]);
        session.rebuild_key_field_map();
        session.handle_source_axis(pad, GamepadAxis::LeftStickX, 0.8);
        assert!(
            session
                .input
                .analogs
                .contains_key(&(pad, GamepadAxis::LeftStickX)),
            "analog consoles still record the deflection"
        );
        assert!(
            !session
                .input
                .axis_dpad
                .iter()
                .any(|((source, axis), _)| *source == pad && *axis == GamepadAxis::LeftStickX),
            "consumed stick asserts no dpad"
        );
        session.handle_source_axis(pad, GamepadAxis::RightStickX, 0.8);
        assert!(
            session
                .input
                .axis_dpad
                .get(&(pad, GamepadAxis::RightStickX))
                == Some(&StandardButton::DpadRight)
        );
        session.clear_input();
    }

    #[test]
    fn switched_off_hat_parks_physical_presses_but_not_stick_substitutes() {
        use nerust_input_traits::{ControlId, GamepadAxis, SourceButtonId, StandardButton};
        use nerust_settings_core::model::input::{
            PadBinding, PersistedControlId, SystemInputSettings,
        };
        let mut session = crate::session::test_util::test_session();
        session.input.current_assignments = InputAssignments::new(vec![(
            AttachmentId::new("test.topology.slot"),
            Some(Rc::new(MockTopologyProfile)),
        )]);
        session.note_pad_connected(11, "test-pad-11", None);
        let pad = session.pad_source_for(11);
        // Override parking the hat on a live field, so the gate (not a
        // missing field) decides.
        let mut next = session.settings_snapshot().clone();
        let system = session.active_system_id_box().expect("test system active");
        let mut system_settings = SystemInputSettings::default();
        system_settings.pad_bindings.insert(
            "test-pad-11".to_string(),
            vec![PadBinding::new(
                "test.topology.slot",
                PersistedControlId::digital("test.topology.a"),
                StandardButton::DpadUp,
            )],
        );
        next.shared.input.systems.insert(system, system_settings);
        session.apply_settings(next).unwrap();
        let attachment = AttachmentId::new("test.topology.slot");
        let mut parts = crate::test_helpers::build_test_core_parts();
        let _ = parts.field_map.insert(
            (
                attachment,
                ControlId::digital(DigitalControlId::new("test.topology.a")),
            ),
            7,
        );
        let (emu_core, gui_input, field_map, host_peripherals) =
            crate::emu_core::EmuCore::from_parts(parts);
        session.emu.runtime = Some(crate::session::ActiveRuntime {
            core: Box::new(emu_core),
            input: gui_input,
            field_map,
            host_peripherals,
        });
        // Hat on: override drives the field.
        session.handle_source_button(pad, SourceButtonId::Pad(StandardButton::DpadUp), true);
        assert_eq!(session.input.press_state.asserted_fields(), vec![7]);
        session.handle_source_button(pad, SourceButtonId::Pad(StandardButton::DpadUp), false);
        // Hat off: the same press parks, the release unstrands cleanly,
        // and the stick substitute still drives through its axis holder.
        let mut next = session.settings_snapshot().clone();
        next.shared
            .input
            .gamepad
            .pad_ports
            .get_mut("test-pad-11")
            .unwrap()
            .dpad_enabled = false;
        session.apply_settings(next).unwrap();
        session.handle_source_button(pad, SourceButtonId::Pad(StandardButton::DpadUp), true);
        assert!(
            session.input.press_state.asserted_fields().is_empty(),
            "switched-off hat asserts nothing"
        );
        session.handle_source_button(pad, SourceButtonId::Pad(StandardButton::DpadUp), false);
        session.handle_source_axis(pad, GamepadAxis::LeftStickX, 0.8);
        assert!(
            session.input.axis_dpad.get(&(pad, GamepadAxis::LeftStickX))
                == Some(&StandardButton::DpadRight),
            "stick substitutes ignore the hat switch"
        );
        session.clear_input();
    }

    #[test]
    fn switched_off_stick_reads_neutral_without_stranding_substitutes() {
        use nerust_input_traits::GamepadAxis;
        let mut session = crate::session::test_util::test_session();
        session.note_pad_connected(11, "test-pad-11", None);
        let pad = session.pad_source_for(11);
        // Sanity: the stick drives while on.
        session.handle_source_axis(pad, GamepadAxis::LeftStickX, 0.8);
        assert!(
            session
                .input
                .analogs
                .get(&(pad, GamepadAxis::LeftStickX))
                .copied()
                .unwrap_or(0.0)
                > 0.0,
            "switched-on stick records deflection"
        );
        // Switch the left stick off: the same tilt reads neutral, and a
        // substitute held from the tilt above releases instead of
        // stranding (neutral flows through the same release path).
        let mut next = session.settings_snapshot().clone();
        next.shared
            .input
            .gamepad
            .pad_ports
            .get_mut("test-pad-11")
            .unwrap()
            .left_stick_enabled = false;
        session.apply_settings(next).unwrap();
        session.handle_source_axis(pad, GamepadAxis::LeftStickX, 0.8);
        assert_eq!(
            session.input.analogs.get(&(pad, GamepadAxis::LeftStickX)),
            Some(&0.0),
            "switched-off stick reads neutral"
        );
        assert!(
            !session
                .input
                .axis_dpad
                .keys()
                .any(|(source, _)| *source == pad),
            "no substitute strands after the switch"
        );
        // The right stick and the hat keep driving independently.
        session.handle_source_axis(pad, GamepadAxis::RightStickX, 0.8);
        assert!(
            session
                .input
                .analogs
                .get(&(pad, GamepadAxis::RightStickX))
                .copied()
                .unwrap_or(0.0)
                > 0.0,
            "the other stick is unaffected"
        );
        session.clear_input();
    }

    #[test]
    fn live_pads_tracks_connects_and_disconnects() {
        let mut session = crate::session::test_util::test_session();
        assert!(session.live_pads().is_empty(), "no pads at boot");
        assert_eq!(
            session.pad_topology_revision(),
            0,
            "revision starts at zero"
        );
        session.note_pad_connected(11, "pad-a", None);
        session.note_pad_connected(12, "pad-b", None);
        assert_eq!(session.pad_topology_revision(), 2, "connects bump revision");
        let live = session.live_pads();
        assert_eq!(live.len(), 2, "both connects list live");
        assert_eq!(live[0], "pad-a", "boot order, not connect scramble");
        assert_eq!(live[1], "pad-b");
        assert_eq!(
            session.pad_device_for_descriptor("pad-b"),
            Some(12),
            "descriptor resolves back to its device"
        );
        session.note_pad_disconnected(11);
        assert_eq!(
            session.pad_topology_revision(),
            3,
            "disconnects bump revision"
        );
        let live = session.live_pads();
        assert_eq!(live.len(), 1, "disconnect drops from the live list");
        assert_eq!(live[0], "pad-b", "the survivor stays listed");
        session.note_pad_connected(13, "pad-a", None);
        let live = session.live_pads();
        assert_eq!(live.len(), 2, "reconnect lists again");
        assert!(
            live.contains(&"pad-a".to_string()),
            "reconnect reuses its device identity"
        );
    }

    #[test]
    fn settings_apply_reasserts_pad_holds_without_repress() {
        use nerust_input_traits::{SourceButtonId, StandardButton};
        let mut session = crate::session::test_util::test_session();
        session.input.current_assignments = InputAssignments::new(vec![(
            AttachmentId::new("test.topology.slot"),
            Some(Rc::new(MockTopologyProfile)),
        )]);
        let pad = session.pad_source_for(11);
        session.handle_source_button(pad, SourceButtonId::Pad(StandardButton::South), true);
        assert!(
            session
                .input
                .pressed
                .contains(&(pad, SourceButtonId::Pad(StandardButton::South)))
        );
        // Unrelated apply clears the live fields; the hold re-asserts
        // through the new assignments instead of going silent.
        let fullscreen = session
            .settings_snapshot()
            .local
            .video
            .window
            .fullscreen_default;
        session.set_fullscreen_default(!fullscreen).unwrap();
        assert!(
            session
                .input
                .pressed
                .contains(&(pad, SourceButtonId::Pad(StandardButton::South))),
            "pad holds survive a settings apply like keyboard holds do"
        );
        session.handle_source_button(pad, SourceButtonId::Pad(StandardButton::South), false);
        assert!(
            !session
                .input
                .pressed
                .iter()
                .any(|(_, button)| matches!(button, SourceButtonId::Pad(_)))
        );
        session.clear_input();
    }

    #[test]
    fn unrelated_fullscreen_apply_preserves_physical_key_state() {
        let mut session = crate::session::test_util::test_session();
        session.handle_keyboard_key(Key::KeyA, true);
        let fullscreen = session
            .settings_snapshot()
            .local
            .video
            .window
            .fullscreen_default;
        session.set_fullscreen_default(!fullscreen).unwrap();
        use nerust_input_traits::{SourceButtonId, SourceId};
        let probe = (SourceId::KEYBOARD, SourceButtonId::Key(Key::KeyA));
        assert!(session.input.pressed.contains(&probe));
        session.handle_keyboard_key(Key::KeyA, false);
        assert!(!session.input.pressed.contains(&probe));
    }

    #[test]
    fn rebuild_input_map_reports_first_duplicate_for_caller_to_log() {
        use crate::session::input_map::DuplicateBinding;
        let attachment = AttachmentId::new("test.topology.slot");
        let control = ControlId::digital(DigitalControlId::new("test.topology.a"));
        let mut field_map = UnifiedFieldMap::new();
        let _ = field_map.insert((attachment, control), 7);
        let bindings = [
            KeyboardBinding::new(
                attachment.as_str(),
                PersistedControlId::digital(control.as_str()),
                Key::KeyA,
            ),
            KeyboardBinding::new(
                attachment.as_str(),
                PersistedControlId::digital(control.as_str()),
                Key::KeyB,
            ),
        ];
        let mut key_map = HashMap::new();

        let duplicate = rebuild_input_map(&field_map, &bindings, &mut key_map)
            .expect_err("second binding duplicates the first");

        // First registration wins; the duplicate is reported, not logged here.
        assert_eq!(key_map, HashMap::from([(Key::KeyA, 7)]));
        assert_eq!(
            duplicate,
            DuplicateBinding {
                attachment: attachment.as_str().to_string(),
                control: control.as_str().to_string(),
            }
        );
    }

    #[test]
    fn touch_overlay_uses_assigned_profile_controls() {
        // Pure builder under test: assignments in, model out. The session
        // entry points delegate here, so no session mutation is needed.
        let slot = AttachmentId::new("test.topology.slot");
        let overlay = super::build_touch_overlay(
            42,
            &InputAssignments::new(vec![(slot, Some(Rc::new(MockTopologyProfile)))]),
        );

        assert_eq!(overlay.revision, 42);
        assert_eq!(overlay.controls.len(), 1);
        assert_eq!(overlay.controls[0].attachment_id, slot);
        assert_eq!(overlay.controls[0].control_id.as_str(), "test.topology.a");
        assert_eq!(overlay.controls[0].role, TouchControlRole::FaceButton1);
        assert_eq!(overlay.controls[0].label.as_ref(), "A");

        // Empty assignments serve the empty overlay without a session.
        let empty = super::build_touch_overlay(7, &InputAssignments::new(vec![]));
        assert_eq!(empty.revision, 7);
        assert!(empty.controls.is_empty());
    }

    #[test]
    fn settings_commit_invalidates_overlay_even_with_same_caller_revision() {
        let mut session = crate::session::test_util::test_session();
        session.input.current_assignments = InputAssignments::new(vec![(
            AttachmentId::new("test.topology.slot"),
            Some(Rc::new(MockTopologyProfile)),
        )]);
        let before = session.touch_overlay_model(42);
        assert_eq!(before.controls.len(), 1);
        let next = session.settings_snapshot().clone();
        session.apply_settings(next).unwrap();
        let expected = session.touch_overlay_model(42);
        assert!(
            expected.controls.is_empty(),
            "apply rebuilds from the new snapshot"
        );
        assert_eq!(expected.revision, 42);
    }

    #[test]
    fn touch_overlay_model_passes_revision_through() {
        let session = crate::session::test_util::test_session();
        assert_eq!(session.touch_overlay_model(42).revision, 42);
    }

    #[test]
    fn multi_port_overlay_uses_group_within_selected_port_set() {
        #[derive(Debug)]
        struct TwoPorts;
        impl ControllerProfile for TwoPorts {
            fn profile_id(&self) -> ProfileId {
                ProfileId::new("two")
            }
            fn label(&self) -> &'static str {
                "two"
            }
            fn port_sets(&self) -> &[PortSet] {
                static PORTS: &[AttachmentId] = &[AttachmentId::new("p1"), AttachmentId::new("p2")];
                static SETS: &[PortSet] = &[PortSet { ports: PORTS }];
                SETS
            }
            fn port_groups(&self) -> &[&[ControlInfo]] {
                static A: &[ControlInfo] = &[ControlInfo {
                    id: ControlId::digital(DigitalControlId::new("a")),
                    label: "A",
                    kind: ControlKind::Digital,
                    abstract_key: Some(AbstractKey::Button1),
                }];
                static B: &[ControlInfo] = &[ControlInfo {
                    id: ControlId::digital(DigitalControlId::new("b")),
                    label: "B",
                    kind: ControlKind::Digital,
                    abstract_key: Some(AbstractKey::Button2),
                }];
                static GROUPS: &[&[ControlInfo]] = &[A, B];
                GROUPS
            }
        }
        let primary_only =
            InputAssignments::new(vec![(AttachmentId::new("p1"), Some(Rc::new(TwoPorts)))]);
        let assignments = InputAssignments::new(vec![
            (AttachmentId::new("p1"), Some(Rc::new(TwoPorts))),
            (AttachmentId::new("p2"), Some(Rc::new(TwoPorts))),
        ]);
        let model = build_touch_overlay(0, &assignments);
        assert_eq!(
            build_touch_overlay(0, &primary_only),
            model,
            "a multi-port profile occupies all ports even when assigned only at its primary slot"
        );
        assert_eq!(model.controls.len(), 2);
        assert_eq!(model.controls[0].control_id.as_str(), "a");
        assert_eq!(model.controls[1].control_id.as_str(), "b");
        assert_eq!(model.controls[1].role, TouchControlRole::FaceButton2);
    }

    #[test]
    fn touch_role_maps_shoulder_buttons() {
        use nerust_core_traits::touch::TouchControlRole;
        assert_eq!(
            TouchControlRole::for_abstract(AbstractKey::Button5),
            Some(TouchControlRole::LeftShoulder)
        );
        assert_eq!(
            TouchControlRole::for_abstract(AbstractKey::Button6),
            Some(TouchControlRole::RightShoulder)
        );
        assert_eq!(
            TouchControlRole::for_abstract(AbstractKey::Button1),
            Some(TouchControlRole::FaceButton1)
        );
        assert_eq!(TouchControlRole::for_abstract(AbstractKey::Guide), None);
    }
}

#[cfg(test)]
mod input_cov_tests {
    use crate::session::input::*;
    use crate::session::test_util::test_session;

    #[test]
    fn touch_role_maps_every_direction() {
        for (key, role) in [
            (AbstractKey::DpadUp, TouchControlRole::DpadUp),
            (AbstractKey::DpadDown, TouchControlRole::DpadDown),
            (AbstractKey::DpadLeft, TouchControlRole::DpadLeft),
            (AbstractKey::DpadRight, TouchControlRole::DpadRight),
            (AbstractKey::Button2, TouchControlRole::FaceButton2),
            (AbstractKey::Start, TouchControlRole::Start),
            (AbstractKey::Select, TouchControlRole::Select),
        ] {
            assert_eq!(TouchControlRole::for_abstract(key), Some(role));
        }
        assert_eq!(TouchControlRole::for_abstract(AbstractKey::Guide), None);
    }

    #[test]
    fn keyboard_press_release_tracks_first_press() {
        let mut session = test_session();
        let first = session.handle_keyboard_key(Key::KeyA, true);
        let _ = first;
        let repeat = session.handle_keyboard_key(Key::KeyA, true);
        assert!(repeat.is_none());
        let released = session.handle_keyboard_key(Key::KeyA, false);
        assert!(released.is_none());
        session.clear_input();
    }

    #[test]
    fn apply_input_event_without_mapping_is_noop() {
        use nerust_input_traits::{AttachmentId, DigitalInputEvent};
        let mut session = test_session();
        session.apply_input_event(DigitalInputEvent::pressed(
            AttachmentId::new("nope.slot"),
            nerust_input_traits::DigitalControlId::new("nope.btn"),
        ));
        session.clear_input();
        session.rebuild_key_field_map();
    }

    #[test]
    fn overlay_builds_on_demand() {
        let session = test_session();
        assert_eq!(session.touch_overlay_model(11).revision, 11);
        assert_eq!(session.touch_overlay_model(12).revision, 12);
    }
}
