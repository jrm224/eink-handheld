//! Battery state shared between the firmware (which measures it) and the UI
//! (which draws it in every header), plus LiPo voltage → percent conversion.

use core::sync::atomic::{AtomicBool, AtomicU16, Ordering};

/// Open-circuit LiPo discharge curve (mV, %), typical single-cell values.
const CURVE: [(u16, u8); 12] = [
    (3300, 0),
    (3450, 5),
    (3600, 10),
    (3680, 20),
    (3720, 30),
    (3760, 40),
    (3800, 50),
    (3850, 60),
    (3920, 70),
    (4000, 80),
    (4100, 90),
    (4180, 100),
];

/// Below this the cell should not be discharged further (auto power-off).
pub const CRITICAL_MV: u16 = 3350;

pub fn percent_from_mv(mv: u16) -> u8 {
    if mv <= CURVE[0].0 {
        return 0;
    }
    for w in CURVE.windows(2) {
        let ((v0, p0), (v1, p1)) = (w[0], w[1]);
        if mv <= v1 {
            let t = (mv - v0) as u32 * (p1 - p0) as u32 / (v1 - v0) as u32;
            return p0 + t as u8;
        }
    }
    100
}

/// Shows the highest reading of the last [`WINDOW`] samples (~5 min at one
/// sample per 30 s). A LiPo under load (radio, e-paper refresh) or the ADC
/// right after light sleep only ever reads too *low*, so dips are ignored,
/// while real discharge still shows as old readings age out. Reset it when
/// USB is plugged / unplugged.
pub struct BatteryFilter {
    win: [u16; WINDOW],
    len: usize,
    pos: usize,
}

pub const WINDOW: usize = 10;

impl Default for BatteryFilter {
    fn default() -> Self {
        Self::new()
    }
}

impl BatteryFilter {
    pub const fn new() -> Self {
        Self { win: [0; WINDOW], len: 0, pos: 0 }
    }

    pub fn push(&mut self, mv: u16) -> u16 {
        self.win[self.pos] = mv;
        self.pos = (self.pos + 1) % WINDOW;
        self.len = (self.len + 1).min(WINDOW);
        self.win[..self.len].iter().copied().max().unwrap_or(mv)
    }

    pub fn reset(&mut self) {
        self.len = 0;
        self.pos = 0;
    }
}

static MV: AtomicU16 = AtomicU16::new(0); // 0 = unknown
static CHARGING: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BatteryState {
    pub mv: u16,
    pub percent: u8,
    /// USB host connected (the charger runs whenever USB power is present).
    pub charging: bool,
}

pub fn set(mv: u16, charging: bool) {
    MV.store(mv, Ordering::Relaxed);
    CHARGING.store(charging, Ordering::Relaxed);
}

/// Updates only the USB/charging state (immediately on plug / unplug).
pub fn set_charging(charging: bool) {
    CHARGING.store(charging, Ordering::Relaxed);
}

pub fn get() -> Option<BatteryState> {
    let mv = MV.load(Ordering::Relaxed);
    (mv != 0).then(|| BatteryState { mv, percent: percent_from_mv(mv), charging: CHARGING.load(Ordering::Relaxed) })
}

/// What the header shows; a change means the screen is worth refreshing.
/// While charging the voltage says nothing about the charge level, so only
/// the charging state matters then.
pub fn display_key() -> Option<(u8, bool)> {
    get().map(|s| if s.charging { (0, true) } else { (s.percent / 10, false) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn curve_endpoints_and_monotonic() {
        assert_eq!(percent_from_mv(3000), 0);
        assert_eq!(percent_from_mv(4300), 100);
        assert_eq!(percent_from_mv(3800), 50);
        let mut last = 0;
        for mv in (3300..4200).step_by(10) {
            let p = percent_from_mv(mv);
            assert!(p >= last);
            last = p;
        }
    }

    #[test]
    fn filter_ignores_dips_and_follows_discharge() {
        let mut f = BatteryFilter::new();
        assert_eq!(f.push(3600), 3600); // low first reading (boot / wake)
        assert_eq!(f.push(3900), 3900, "jumps up right away, no ramp");
        assert_eq!(f.push(3200), 3900, "load / post-sleep dip ignored");
        // Real discharge: once the high readings age out, the level follows.
        for _ in 0..WINDOW {
            f.push(3800);
        }
        assert_eq!(f.push(3790), 3800);
        f.reset();
        assert_eq!(f.push(3700), 3700);
    }
}
