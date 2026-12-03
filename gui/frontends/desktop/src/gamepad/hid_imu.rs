//! Switch Pro Controller HID IMU report parsing (report `0x30`).
//!
//! Pure byte math, no platform calls: the macOS HID glue only feeds
//! reports in and reads samples out, so every mapping below pins in
//! host unit tests. Wire layout follows the reverse-engineering notes
//! (report ID `0x30` carries three 5 ms-apart samples from byte 13;
//! 12 bytes each: accel x/y/z then gyro x/y/z, int16 little-endian)
//! and the NXNative decoder PLUS the issue recipe (accel 1/4096 g per
//! count, gyro 0.070 deg/s per count, Switch frame `acc=(y, -x, -z)`
//! and `gyro=(-gy, gx, gz)` on the raw values).
//!
//! Axis note: the Switch frame is x toward the player's left, y
//! toward the player, z up ("gravity down" at rest reads -1 on z).
//! The cartridge frame takes planar specific force as x right and y
//! toward the bottom edge, so the macOS glue maps planar to
//! `(-switch_x, switch_y)`: flat reads center, right-edge-down reads
//! -x, far-edge-down reads +y, matching the Android reference quantity
//! and real MBC7 hardware. The "x right" shorthand found in notes
//! describes the frame seen facing the pad; from the player's grip it
//! is mirrored, which inverted both axes until held poses settled it.
/// IMU report ID for the Pro Controller entry.
pub(crate) const PRO_IMU_REPORT_ID: u8 = 0x30;
/// Minimum usable report length (ID + counter + timestamp + 3 samples).
pub(crate) const PRO_IMU_REPORT_MIN_LEN: usize = 49;
/// Stream gap that resets counter tracking (matches NXNative).
pub(crate) const PRO_IMU_STALE_NS: u64 = 300_000_000;

/// One IMU sample in the Switch frame: acceleration in g, rotation in
/// rad/s. Oldest first wherever a list of them travels together.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ProImuSample {
    pub accel: [f32; 3],
    pub gyro: [f32; 3],
}

/// A decoded report: the 1-byte counter plus three samples.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ProImuReport {
    pub counter: u8,
    pub samples: [ProImuSample; 3],
}

fn le_i16(bytes: &[u8], at: usize) -> i16 {
    i16::from_le_bytes([bytes[at], bytes[at + 1]])
}

/// Decode one report `0x30`, or `None` when the buffer is not a usable
/// motion report (wrong ID, short, or an all-zero sensor-off block).
/// Pure: counter dedup and stream gaps stay in [`ProImuStream`].
pub(crate) fn parse_pro_imu_report(report: &[u8]) -> Option<ProImuReport> {
    if report.len() < PRO_IMU_REPORT_MIN_LEN || report[0] != PRO_IMU_REPORT_ID {
        return None;
    }
    let mut raw = [[0i16; 6]; 3];
    let mut live = false;
    for (k, sample) in raw.iter_mut().enumerate() {
        for (i, value) in sample.iter_mut().enumerate() {
            *value = le_i16(report, 13 + 12 * k + 2 * i);
            live |= *value != 0;
        }
    }
    if !live {
        // Sensor-off block (reports stream zeroed until something
        // activates the pad sensors): never publish freefall as data.
        return None;
    }
    const G_PER_COUNT: f32 = 1.0 / 4096.0;
    const RAD_PER_COUNT: f32 = 0.070 * std::f32::consts::PI / 180.0;
    let mut samples = [ProImuSample {
        accel: [0.0; 3],
        gyro: [0.0; 3],
    }; 3];
    for (k, sample) in samples.iter_mut().enumerate() {
        let v = raw[k].map(f32::from);
        sample.accel = [v[1] * G_PER_COUNT, -v[0] * G_PER_COUNT, -v[2] * G_PER_COUNT];
        sample.gyro = [
            -v[4] * RAD_PER_COUNT,
            v[3] * RAD_PER_COUNT,
            v[5] * RAD_PER_COUNT,
        ];
    }
    Some(ProImuReport {
        counter: report[1],
        samples,
    })
}

/// Counter dedup plus stream-gap reset around [`parse_pro_imu_report`].
/// The caller stamps arrival time; repeated counters and over-stale
/// streams yield `None` instead of re-publishing one report.
#[derive(Debug, Default)]
pub(crate) struct ProImuStream {
    seen: bool,
    counter: u8,
    received_ns: u64,
}

impl ProImuStream {
    /// Push one report buffer, returning its samples oldest-first when
    /// the report carries fresh data.
    pub(crate) fn push(&mut self, report: &[u8], now_ns: u64) -> Option<[ProImuSample; 3]> {
        if self.seen && now_ns.saturating_sub(self.received_ns) > PRO_IMU_STALE_NS {
            *self = Self::default();
        }
        let parsed = parse_pro_imu_report(report)?;
        if self.seen && self.counter == parsed.counter {
            return None;
        }
        self.seen = true;
        self.counter = parsed.counter;
        self.received_ns = now_ns;
        Some(parsed.samples)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Report with three distinct samples: accel (1, 2, 3) g on x/y/z
    /// of sample 0, gyro (4, 5, 6) counts there, everything else zero.
    fn sample_report() -> Vec<u8> {
        let mut report = vec![0u8; PRO_IMU_REPORT_MIN_LEN];
        report[0] = PRO_IMU_REPORT_ID;
        report[1] = 7;
        let mut put = |offset: usize, value: i16| {
            report[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
        };
        put(13, 4096);
        put(15, 8192);
        put(17, 12288);
        put(19, 4);
        put(21, 5);
        put(23, 6);
        report
    }

    #[test]
    fn pro_imu_decode_matches_switch_frame_recipe() {
        let report = sample_report();
        let parsed = parse_pro_imu_report(&report).expect("valid report decodes");
        assert_eq!(parsed.counter, 7);
        // Switch frame: acc=(y, -x, -z), gyro=(-gy, gx, gz).
        assert_eq!(parsed.samples[0].accel, [2.0, -1.0, -3.0]);
        let rad = 0.070 * std::f32::consts::PI / 180.0;
        assert_eq!(parsed.samples[0].gyro, [-5.0 * rad, 4.0 * rad, 6.0 * rad]);
        // Untouched samples stay zero, oldest first.
        assert_eq!(parsed.samples[1].accel, [0.0, 0.0, 0.0]);
        assert_eq!(parsed.samples[2].gyro, [0.0, 0.0, 0.0]);
    }

    #[test]
    fn pro_imu_rejects_short_wrong_or_zeroed_reports() {
        assert!(parse_pro_imu_report(&[0x30; 12]).is_none(), "short rejects");
        let mut wrong = sample_report();
        wrong[0] = 0x31;
        assert!(parse_pro_imu_report(&wrong).is_none(), "wrong ID rejects");
        let mut zeroed = vec![0u8; PRO_IMU_REPORT_MIN_LEN];
        zeroed[0] = PRO_IMU_REPORT_ID;
        assert!(
            parse_pro_imu_report(&zeroed).is_none(),
            "sensor-off zero block never decodes"
        );
    }

    #[test]
    fn pro_imu_stream_dedups_counters_and_resets_on_gaps() {
        let mut stream = ProImuStream::default();
        let report = sample_report();
        assert!(stream.push(&report, 0).is_some(), "first report flows");
        assert!(stream.push(&report, 1).is_none(), "repeated counter drops");
        let mut next = report.clone();
        next[1] = 8;
        assert!(stream.push(&next, 2).is_some(), "new counter flows");
        // A long silence resets tracking, so a counter reuse after a
        // reconnect flows instead of dropping as a repeat.
        let gap = PRO_IMU_STALE_NS + 10;
        assert!(
            stream.push(&next, gap).is_some(),
            "post-gap report flows despite the reused counter"
        );
    }
}
