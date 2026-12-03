//! macOS HID motion fallback: passive Switch Pro IMU reader.
//!
//! GameController exposes this pad's gyro but no gravity/acceleration,
//! so tilt has no source there. The pad still streams live IMU samples
//! in HID report `0x30`, readable passively: the manager opens
//! non-exclusive (`kIOHIDOptionsTypeNone`), so GameController keeps its
//! buttons, haptics, and working axes untouched. Only VID `0x057E` /
//! PID `0x2009` (Switch Pro, including Switch-mode clones sharing the
//! report layout) matches; synthetic GameController echoes are skipped,
//! so one physical pad never double-counts.
//!
//! Everything runs on the main thread: the manager delivers matching,
//! removal, and report callbacks on the main run loop, and the frame
//! poll reads the latest cached sample there too, so a thread-local
//! hub holds all state with no locks and no raw context pointers. No
//! HID writes, no sensor activation of our own — the GameController
//! poller still runs first every demanded frame and its
//! `setSensorsActive` is what fills the IMU fields (zeroed until then,
//! and zeroed blocks never publish). Freshness is time-bound, so a
//! silent pad stops driving instead of freezing tilt.

use std::{
    cell::RefCell,
    ffi::c_void,
    ptr::NonNull,
    time::{Duration, Instant},
};

use nerust_input_traits::{GamepadMotion, MotionSource};
use objc2_core_foundation::{
    CFDictionary, CFIndex, CFNumber, CFRetained, CFRunLoop, CFString, kCFRunLoopCommonModes,
};
use objc2_game_controller::kIOHIDGCSyntheticDeviceKey;
use objc2_io_kit::{
    IOHIDDevice, IOHIDManager, IOHIDReportType, IOReturn, kIOHIDOptionsTypeNone,
    kIOHIDProductIDKey, kIOHIDVendorIDKey, kIOReturnSuccess,
};

use super::{
    hid_imu::{PRO_IMU_REPORT_ID, ProImuSample, ProImuStream},
    macos_motion::GcMotionSource,
    motion_sample,
};

/// Switch Pro USB/Bluetooth IDs (also spoofed by Switch-mode
/// third-party pads, which share the report layout).

/// Switch Pro USB/Bluetooth IDs (also spoofed by Switch-mode
/// third-party pads, which share the report layout).
const PRO_VENDOR_ID: u16 = 0x057E;
const PRO_PRODUCT_ID: u16 = 0x2009;

/// Report buffer per device: the manager copies inbound reports here
/// before invoking the callback, so the area must outlive the
/// registration. 512 bytes covers the full 0x30 report with margin.
const REPORT_BUFFER_LEN: usize = 512;
/// Latest-sample freshness: reports stream continuously while the pad
/// is up, so anything older is a silent pad, never held tilt.
const SAMPLE_FRESH: Duration = Duration::from_secs(1);

/// One matched pad: its retained device, its report area, its stream
/// tracker, and its latest converted sample.
struct HidDevice {
    id: NonNull<IOHIDDevice>,
    device: CFRetained<IOHIDDevice>,
    buffer: Box<[u8; REPORT_BUFFER_LEN]>,
    stream: ProImuStream,
    latest: Option<(ProImuSample, Instant)>,
    logged_first: bool,
    reports_seen: u64,
}

struct HidHub {
    manager: Option<CFRetained<IOHIDManager>>,
    devices: Vec<HidDevice>,
    epoch: Instant,
    started: bool,
}

thread_local! {
    static HID_HUB: RefCell<HidHub> = RefCell::new(HidHub {
        manager: None,
        devices: Vec::new(),
        epoch: Instant::now(),
        started: false,
    });
}

/// Main-thread hub access: callbacks and the frame poll never nest
/// (the run loop and the event loop serialize them), so a busy hub
/// just skips one beat instead of blocking.
fn with_hub<R>(f: impl FnOnce(&mut HidHub) -> R) -> Option<R> {
    HID_HUB
        .try_with(|hub| hub.try_borrow_mut().ok().map(|mut guard| f(&mut *guard)))
        .ok()
        .flatten()
}

fn cf_string(key: &std::ffi::CStr) -> Option<CFRetained<CFString>> {
    key.to_str().ok().map(CFString::from_str)
}

/// GameController synthetic echoes share the pad's IDs; they carry no
/// reports of their own and would double-count one physical pad.
fn is_synthetic(device: &IOHIDDevice) -> bool {
    let Some(key) = cf_string(kIOHIDGCSyntheticDeviceKey) else {
        return false;
    };
    device.property(&key).is_some_and(|value| {
        // SAFETY: comparing an extern static for pointer identity only.
        unsafe {
            objc2_core_foundation::kCFBooleanTrue.is_some_and(|tru| {
                std::ptr::eq(
                    CFRetained::as_ptr(&value).as_ptr() as *const c_void,
                    tru as *const _ as *const c_void,
                )
            })
        }
    })
}

fn device_ids(device: &IOHIDDevice) -> (u16, u16) {
    let number = |key: &std::ffi::CStr| {
        cf_string(key)
            .and_then(|key| device.property(&key))
            // SAFETY: VendorID/ProductID are documented CFNumbers; the
            // reference is read and dropped inside the closure.
            .map(|value| unsafe { &*(CFRetained::as_ptr(&value).as_ptr() as *const CFNumber) })
            .and_then(CFNumber::as_i32)
            .unwrap_or(0) as u16
    };
    (number(kIOHIDVendorIDKey), number(kIOHIDProductIDKey))
}

/// Device-matching callback: retain Switch Pro pads, skip everything
/// else, and arm each kept device with its own report area.
unsafe extern "C-unwind" fn matching_callback(
    _context: *mut c_void,
    _result: IOReturn,
    _sender: *mut c_void,
    device: NonNull<IOHIDDevice>,
) {
    with_hub(|hub| {
        if hub.devices.iter().any(|d| d.id == device) {
            return;
        }
        // SAFETY: the manager retains matched devices for the callback.
        let device_ref = unsafe { device.as_ref() };
        if is_synthetic(device_ref) {
            return;
        }
        if device_ids(device_ref) != (PRO_VENDOR_ID, PRO_PRODUCT_ID) {
            return;
        }
        // SAFETY: our own retain outlives the callback; the buffer below
        // outlives the registration that points at it.
        let retained = unsafe { CFRetained::retain(device) };
        let mut buffer = Box::new([0u8; REPORT_BUFFER_LEN]);
        let area = NonNull::new(buffer.as_mut_ptr()).expect("boxed report area is never null");
        unsafe {
            retained.register_input_report_callback(
                area,
                REPORT_BUFFER_LEN as CFIndex,
                Some(report_callback),
                std::ptr::null_mut(),
            );
        }
        hub.devices.push(HidDevice {
            id: device,
            device: retained,
            buffer,
            stream: ProImuStream::default(),
            latest: None,
            logged_first: false,
            reports_seen: 0,
        });
        log::info!("hid motion: pro controller reports via 0x30 (vid=057e pid=2009)");
    });
}

/// Device-removal callback: unregister the report area while its
/// buffer still exists, then drop the entry.
unsafe extern "C-unwind" fn removal_callback(
    _context: *mut c_void,
    _result: IOReturn,
    _sender: *mut c_void,
    device: NonNull<IOHIDDevice>,
) {
    with_hub(|hub| {
        let Some(index) = hub.devices.iter().position(|d| d.id == device) else {
            return;
        };
        let entry = hub.devices.remove(index);
        // SAFETY: unregisters the callback before the report area drops.
        unsafe {
            entry.device.register_input_report_callback(
                NonNull::new(entry.buffer.as_ptr() as *mut u8).expect("buffer is never null"),
                REPORT_BUFFER_LEN as CFIndex,
                None,
                std::ptr::null_mut(),
            );
        }
        log::info!("hid motion: pro controller reports ended");
    });
}

/// Input-report callback: parse report `0x30` and cache the newest
/// sample. Zeroed sensor-off blocks never publish (they would read
/// as freefall); the parser drops them before they reach the cache.
unsafe extern "C-unwind" fn report_callback(
    _context: *mut c_void,
    result: IOReturn,
    sender: *mut c_void,
    _report_type: IOHIDReportType,
    report_id: u32,
    report: NonNull<u8>,
    report_length: CFIndex,
) {
    if result != kIOReturnSuccess || report_id != u32::from(PRO_IMU_REPORT_ID) {
        return;
    }
    with_hub(|hub| {
        let now_ns = hub.epoch.elapsed().as_nanos() as u64;
        let Some(entry) = hub
            .devices
            .iter_mut()
            .find(|d| d.id.as_ptr() as *mut c_void == sender)
        else {
            return;
        };
        // SAFETY: `report` points at this device's registered area and
        // the manager copied at most the registered length into it.
        let bytes = unsafe {
            std::slice::from_raw_parts(
                report.as_ptr(),
                (report_length as usize).min(entry.buffer.len()),
            )
        };
        if let Some(samples) = entry.stream.push(bytes, now_ns) {
            let latest = samples[2];
            entry.latest = Some((latest, Instant::now()));
            entry.reports_seen += 1;
            if !entry.logged_first {
                entry.logged_first = true;
                log::debug!(
                    "hid motion: first report 0x30 accel={:?} gyro={:?}",
                    latest.accel,
                    latest.gyro
                );
            }
            // Orientation calibration aid (roughly 1 Hz at full report
            // rate): pairs each Switch-frame sample with the cartridge
            // planar value the game receives, so held poses pin the axis
            // mapping without guessing observer perspectives.
            if entry.reports_seen % 64 == 1 {
                let planar = cartridge_planar(&latest);
                log::debug!(
                    "hid motion: pose acc={:?} gyro={:?} cart=[{:.3}, {:.3}]",
                    latest.accel,
                    latest.gyro,
                    planar[0],
                    planar[1]
                );
            }
        }
    });
}

/// Passive HID motion source: Switch Pro IMU via report `0x30` for
/// pads whose GameController motion stays dark. Setup is lazy on the
/// first demanded poll (main thread, where the run loop lives) and
/// infallible from the outside: any failure just yields `None`.
pub(crate) struct HidImuSource;

impl HidImuSource {
    pub(crate) fn new() -> Self {
        Self
    }

    fn ensure_started() {
        if with_hub(|hub| hub.started).unwrap_or(true) {
            return;
        }
        with_hub(|hub| {
            hub.started = true;
            let manager = IOHIDManager::new(None, kIOHIDOptionsTypeNone);
            let (Some(vendor_key), Some(product_key)) =
                (cf_string(kIOHIDVendorIDKey), cf_string(kIOHIDProductIDKey))
            else {
                log::warn!(
                    "hid motion: cannot build device match; switch pro tilt stays unavailable"
                );
                return;
            };
            let vendor = CFNumber::new_i32(PRO_VENDOR_ID as i32);
            let product = CFNumber::new_i32(PRO_PRODUCT_ID as i32);
            let matching =
                CFDictionary::from_slices(&[&*vendor_key, &*product_key], &[&*vendor, &*product]);
            // SAFETY: callbacks are plain functions with no captured
            // state (shared state lives in the thread-local hub); the
            // manager outlives the process once stored.
            unsafe {
                manager.set_device_matching(Some(matching.as_opaque()));
                manager.register_device_matching_callback(
                    Some(matching_callback),
                    std::ptr::null_mut(),
                );
                manager
                    .register_device_removal_callback(Some(removal_callback), std::ptr::null_mut());
                let (Some(runloop), Some(mode)) = (CFRunLoop::main(), kCFRunLoopCommonModes) else {
                    log::warn!("hid motion: no main run loop; switch pro tilt stays unavailable");
                    return;
                };
                manager.schedule_with_run_loop(&runloop, mode);
                if manager.open(kIOHIDOptionsTypeNone) != kIOReturnSuccess {
                    log::warn!(
                        "hid motion: cannot open HID manager; switch pro tilt stays unavailable"
                    );
                    manager.unschedule_from_run_loop(&runloop, mode);
                    return;
                }
            }
            hub.manager = Some(manager);
        });
    }
}

/// Switch frame to cartridge planar: the report's x grows toward
/// the player's left and y toward the player (verified against held
/// poses: right-edge-down reads -x, far-edge-down reads +y), so the
/// cartridge takes (-x, +y) for x right, y toward the bottom edge.
/// Flat reads center. Single source of truth for the poll path and
/// the pose-calibration log below.
fn cartridge_planar(sample: &ProImuSample) -> [f32; 2] {
    [-sample.accel[0], sample.accel[1]]
}

impl MotionSource for HidImuSource {
    fn poll_motion(&mut self) -> Option<GamepadMotion> {
        Self::ensure_started();
        with_hub(|hub| {
            let now = Instant::now();
            for device in &hub.devices {
                if let Some((sample, at)) = &device.latest
                    && now.duration_since(*at) < SAMPLE_FRESH
                {
                    // Rotation passes through; the cartridge reads accel.
                    let planar = cartridge_planar(sample);
                    return Some(motion_sample(
                        [f64::from(planar[0]), f64::from(planar[1])],
                        Some(sample.gyro.map(f64::from)),
                    ));
                }
            }
            None
        })
        .flatten()
    }
}

/// GameController first, HID report second: pads whose GC motion works
/// keep their existing path untouched, and only the dark ones fall
/// through to report `0x30`. The GameController attempt still runs on
/// every demanded frame, which is what keeps the pad-side IMU fields
/// filled for the HID reports to carry.
pub(crate) struct FallbackMotion {
    primary: GcMotionSource,
    hid: HidImuSource,
    hid_announced: bool,
}

impl FallbackMotion {
    pub(crate) fn new() -> Self {
        Self {
            primary: GcMotionSource::default(),
            hid: HidImuSource::new(),
            hid_announced: false,
        }
    }
}

impl MotionSource for FallbackMotion {
    fn poll_motion(&mut self) -> Option<GamepadMotion> {
        if let Some(motion) = self.primary.poll_motion() {
            return Some(motion);
        }
        let motion = self.hid.poll_motion()?;
        if !self.hid_announced {
            self.hid_announced = true;
            log::info!("hid motion flowing: switch pro imu via report 0x30");
        }
        Some(motion)
    }
}
