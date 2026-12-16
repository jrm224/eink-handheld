//! Spaced repetition: FSRS-5 memory model plus a small daily scheduler.
//!
//! FSRS (Free Spaced Repetition Scheduler, J. Ye et al.) models each card
//! with Difficulty D in [1, 10] and Stability S (days until recall
//! probability drops to 90%). Recall probability after `t` days:
//! `R(t, S) = (1 + F * t / S) ^ DECAY` with `F = 19/81`, `DECAY = -0.5`.
//! Formulas follow the FSRS-5 reference implementation (fsrs-rs); the
//! weights are FSRS-5 defaults and can later be re-fitted from the review log.
//!
//! Grades are binary on the device: Again (still learning) / Good (known),
//! plus Easy for "Skip = I already know this" on the card front.

use alloc::collections::VecDeque;
use alloc::vec::Vec;
use libm::{expf, powf, roundf};

const DECAY: f32 = -0.5;
const FACTOR: f32 = 19.0 / 81.0;

/// FSRS-5 default parameters.
pub const DEFAULT_W: [f32; 19] = [
    0.40255, 1.18385, 3.173, 15.69105, 7.1949, 0.5345, 1.4604, 0.0046, 1.54575, 0.1192, 1.01925,
    1.9395, 0.11, 0.29605, 2.2698, 0.2315, 2.9898, 0.51655, 0.6621,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Grade {
    Again = 1,
    Good = 3,
    Easy = 4,
}

impl Grade {
    fn g(self) -> f32 {
        self as u8 as f32
    }
}

pub struct Fsrs {
    w: [f32; 19],
    /// Target probability of recall at review time.
    pub retention: f32,
    pub max_interval_days: u16,
}

impl Default for Fsrs {
    fn default() -> Self {
        Self { w: DEFAULT_W, retention: 0.9, max_interval_days: 365 }
    }
}

impl Fsrs {
    pub fn retrievability(&self, elapsed_days: f32, stability: f32) -> f32 {
        powf(1.0 + FACTOR * elapsed_days / stability.max(0.01), DECAY)
    }

    /// Interval (days, unrounded) after which R falls to `retention`.
    pub fn interval(&self, stability: f32) -> f32 {
        stability / FACTOR * (powf(self.retention, 1.0 / DECAY) - 1.0)
    }

    pub fn init_stability(&self, g: Grade) -> f32 {
        self.w[g as usize - 1].max(0.1)
    }

    pub fn init_difficulty(&self, g: Grade) -> f32 {
        self.init_difficulty_raw(g.g()).clamp(1.0, 10.0)
    }

    fn init_difficulty_raw(&self, g: f32) -> f32 {
        self.w[4] - expf(self.w[5] * (g - 1.0)) + 1.0
    }

    pub fn next_difficulty(&self, d: f32, g: Grade) -> f32 {
        let delta = -self.w[6] * (g.g() - 3.0);
        let damped = d + delta * (10.0 - d) / 9.0; // linear damping (FSRS-5)
        let target = self.init_difficulty_raw(4.0);
        (self.w[7] * target + (1.0 - self.w[7]) * damped).clamp(1.0, 10.0)
    }

    pub fn stability_after_success(&self, s: f32, d: f32, r: f32, g: Grade) -> f32 {
        let easy_bonus = if g == Grade::Easy { self.w[16] } else { 1.0 };
        s * (expf(self.w[8]) * (11.0 - d) * powf(s, -self.w[9]) * (expf(self.w[10] * (1.0 - r)) - 1.0)
            * easy_bonus
            + 1.0)
    }

    pub fn stability_after_failure(&self, s: f32, d: f32, r: f32) -> f32 {
        let new_s = self.w[11]
            * powf(d, -self.w[12])
            * (powf(s + 1.0, self.w[13]) - 1.0)
            * expf(self.w[14] * (1.0 - r));
        let floor = s / expf(self.w[17] * self.w[18]);
        new_s.min(floor).max(0.1)
    }

    /// Same-day review (FSRS-5 short-term stability).
    pub fn stability_short_term(&self, s: f32, g: Grade) -> f32 {
        (s * expf(self.w[17] * (g.g() - 3.0 + self.w[18]))).max(0.1)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum Phase {
    #[default]
    New = 0,
    /// Failed (or never passed) and being repeated within sessions.
    Learning = 1,
    Review = 2,
}

/// Per-card memory state. Serialises to 12 bytes.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct CardState {
    pub phase: Phase,
    pub reps: u8,
    pub lapses: u8,
    pub difficulty: f32,
    pub stability: f32,
    /// Study day the card is next due.
    pub due: u16,
    /// Study day of the last review.
    pub last: u16,
}

pub const CARD_STATE_BYTES: usize = 12;

impl CardState {
    pub fn to_bytes(&self) -> [u8; CARD_STATE_BYTES] {
        let mut b = [0u8; CARD_STATE_BYTES];
        b[0] = self.phase as u8;
        b[1] = self.reps;
        b[2] = self.lapses;
        b[3] = roundf(self.difficulty * 25.0).clamp(0.0, 255.0) as u8;
        b[4..8].copy_from_slice(&self.stability.to_le_bytes());
        b[8..10].copy_from_slice(&self.due.to_le_bytes());
        b[10..12].copy_from_slice(&self.last.to_le_bytes());
        b
    }

    pub fn from_bytes(b: &[u8; CARD_STATE_BYTES]) -> Self {
        let phase = match b[0] {
            1 => Phase::Learning,
            2 => Phase::Review,
            _ => Phase::New,
        };
        let stability = f32::from_le_bytes([b[4], b[5], b[6], b[7]]);
        Self {
            phase,
            reps: b[1],
            lapses: b[2],
            difficulty: b[3] as f32 / 25.0,
            stability: if stability.is_finite() { stability } else { 0.0 },
            due: u16::from_le_bytes([b[8], b[9]]),
            last: u16::from_le_bytes([b[10], b[11]]),
        }
    }
}

/// Per-day counters (new cards are limited per study day).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct DayStats {
    pub day: u16,
    pub new_seen: u16,
    pub reviews: u16,
}

pub struct Settings {
    pub new_per_day: u16,
    pub review_cap: u16,
    /// A failed card comes back after this many other cards.
    pub relearn_gap: usize,
    /// One new card is mixed in after this many reviews.
    pub new_every: usize,
}

impl Default for Settings {
    fn default() -> Self {
        Self { new_per_day: u16::MAX, review_cap: 100, relearn_gap: 4, new_every: 4 }
    }
}

/// Builds today's queue (deck indices): due cards first, most-forgotten
/// first, with new cards (deck order = frequency order) mixed in.
pub fn build_queue(
    fsrs: &Fsrs,
    settings: &Settings,
    cards: &[CardState],
    today: u16,
    stats: &DayStats,
) -> VecDeque<u16> {
    let mut due: Vec<(f32, u16)> = cards
        .iter()
        .enumerate()
        .filter_map(|(i, c)| match c.phase {
            Phase::Learning => Some((-1.0, i as u16)),
            Phase::Review if c.due <= today => {
                let t = today.saturating_sub(c.last) as f32;
                Some((fsrs.retrievability(t, c.stability), i as u16))
            }
            _ => None,
        })
        .collect();
    due.sort_by(|a, b| a.0.total_cmp(&b.0));
    due.truncate(settings.review_cap as usize);

    let new_left = settings.new_per_day.saturating_sub(if stats.day == today { stats.new_seen } else { 0 });
    let new_cards = cards.iter().filter(|c| c.phase == Phase::New).count().min(new_left as usize);
    let mut new = cards
        .iter()
        .enumerate()
        .filter(|(_, c)| c.phase == Phase::New)
        .map(|(i, _)| i as u16)
        .take(new_cards);

    // Size by the real number of cards: `new_per_day` may be "unlimited".
    let mut q = VecDeque::with_capacity(due.len() + new_cards);
    for (n, (_, i)) in due.into_iter().enumerate() {
        if n > 0 && n % settings.new_every == 0 {
            if let Some(i) = new.next() {
                q.push_back(i);
            }
        }
        q.push_back(i);
    }
    q.extend(new);
    q
}

/// Deterministic +/-5% interval fuzz so cards learned together spread out.
fn fuzz(idx: u16, today: u16) -> f32 {
    let mut x = (idx as u32).wrapping_mul(0x9E37_79B1) ^ (today as u32).wrapping_mul(0x85EB_CA77);
    x ^= x >> 15;
    x = x.wrapping_mul(0x2C1B_3C6D);
    x ^= x >> 12;
    0.95 + (x % 1001) as f32 / 10_000.0
}

fn schedule(fsrs: &Fsrs, c: &mut CardState, idx: u16, today: u16) {
    let mut ivl = fsrs.interval(c.stability);
    if ivl >= 3.0 {
        ivl *= fuzz(idx, today);
    }
    let days = (roundf(ivl) as i32).clamp(1, fsrs.max_interval_days as i32) as u16;
    c.due = today.saturating_add(days);
    c.phase = Phase::Review;
}

/// Outcome of grading a card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Scheduled for a future day.
    Scheduled { due: u16 },
    /// Show again later in this session.
    Relearn,
}

/// Applies a grade to card `idx` reviewed on `today`.
pub fn answer(fsrs: &Fsrs, c: &mut CardState, idx: u16, grade: Grade, today: u16) -> Outcome {
    match c.phase {
        Phase::New => {
            c.stability = fsrs.init_stability(grade);
            c.difficulty = fsrs.init_difficulty(grade);
        }
        Phase::Learning => {
            c.stability = if c.last == today {
                fsrs.stability_short_term(c.stability, grade)
            } else {
                let r = fsrs.retrievability(today.saturating_sub(c.last) as f32, c.stability);
                match grade {
                    Grade::Again => fsrs.stability_after_failure(c.stability, c.difficulty, r),
                    _ => fsrs.stability_after_success(c.stability, c.difficulty, r, grade),
                }
            };
            c.difficulty = fsrs.next_difficulty(c.difficulty, grade);
        }
        Phase::Review => {
            let r = fsrs.retrievability(today.saturating_sub(c.last) as f32, c.stability);
            c.stability = match grade {
                Grade::Again => {
                    c.lapses = c.lapses.saturating_add(1);
                    fsrs.stability_after_failure(c.stability, c.difficulty, r)
                }
                _ => fsrs.stability_after_success(c.stability, c.difficulty, r, grade),
            };
            c.difficulty = fsrs.next_difficulty(c.difficulty, grade);
        }
    }
    c.reps = c.reps.saturating_add(1);
    c.last = today;
    if grade == Grade::Again {
        c.phase = Phase::Learning;
        Outcome::Relearn
    } else {
        schedule(fsrs, c, idx, today);
        Outcome::Scheduled { due: c.due }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn card_state_bytes_are_stable() {
        // Review, 5 reps, 1 lapse, difficulty 5.0 (×25), stability 3.5, due day 300, last day 290.
        let b = [2, 5, 1, 125, 0, 0, 0x60, 0x40, 0x2C, 0x01, 0x22, 0x01];
        let c = CardState::from_bytes(&b);
        assert_eq!((c.phase, c.reps, c.lapses, c.due, c.last), (Phase::Review, 5, 1, 300, 290));
        assert!(approx(c.difficulty, 5.0) && approx(c.stability, 3.5));
        assert_eq!(c.to_bytes(), b);
    }

    fn approx(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-3
    }

    #[test]
    fn retrievability_is_90_percent_at_stability() {
        let f = Fsrs::default();
        assert!(approx(f.retrievability(10.0, 10.0), 0.9));
        assert!(approx(f.interval(10.0), 10.0));
        assert!(f.retrievability(20.0, 10.0) < 0.9);
    }

    #[test]
    fn first_grades_use_initial_stability() {
        let f = Fsrs::default();
        let mut c = CardState::default();
        assert_eq!(answer(&f, &mut c, 0, Grade::Good, 100), Outcome::Scheduled { due: 103 });
        assert!(approx(c.stability, 3.173));

        let mut e = CardState::default();
        answer(&f, &mut e, 0, Grade::Easy, 100);
        assert!(e.due >= 100 + 14 && e.due <= 100 + 17, "easy due {}", e.due);
        assert!(e.difficulty < c.difficulty);

        let mut a = CardState::default();
        assert_eq!(answer(&f, &mut a, 0, Grade::Again, 100), Outcome::Relearn);
        assert_eq!(a.phase, Phase::Learning);
    }

    #[test]
    fn perfect_learner_gets_growing_intervals() {
        let f = Fsrs::default();
        let mut c = CardState::default();
        let mut day = 0u16;
        let mut last_ivl = 0;
        for _ in 0..6 {
            let Outcome::Scheduled { due } = answer(&f, &mut c, 7, Grade::Good, day) else { panic!() };
            let ivl = due - day;
            assert!(ivl > last_ivl, "interval {ivl} should exceed {last_ivl}");
            last_ivl = ivl;
            day = due;
        }
        assert!(last_ivl > 60, "after 6 successes interval is {last_ivl}");
    }

    #[test]
    fn lapse_shrinks_stability_and_relearn_graduates() {
        let f = Fsrs::default();
        let mut c = CardState::default();
        answer(&f, &mut c, 1, Grade::Good, 0);
        let due = c.due;
        answer(&f, &mut c, 1, Grade::Good, due);
        let before = c.stability;
        let day = c.due;
        assert_eq!(answer(&f, &mut c, 1, Grade::Again, day), Outcome::Relearn);
        assert!(c.stability < before);
        assert_eq!(c.lapses, 1);
        let d_after_lapse = c.difficulty;
        let Outcome::Scheduled { due } = answer(&f, &mut c, 1, Grade::Good, day) else { panic!() };
        assert!(due > day);
        assert!(d_after_lapse > 1.0);
    }

    #[test]
    fn state_roundtrips_through_bytes() {
        let c = CardState { phase: Phase::Review, reps: 5, lapses: 2, difficulty: 6.48, stability: 42.5, due: 300, last: 250 };
        let back = CardState::from_bytes(&c.to_bytes());
        assert_eq!(back.phase, c.phase);
        assert_eq!((back.reps, back.lapses, back.due, back.last), (5, 2, 300, 250));
        assert!((back.difficulty - 6.48).abs() < 0.03);
        assert_eq!(back.stability, 42.5);
    }

    #[test]
    fn queue_orders_due_then_mixes_new_and_respects_daily_limit() {
        let f = Fsrs::default();
        let s = Settings { new_per_day: 10, ..Settings::default() };
        let mut cards = alloc::vec![CardState::default(); 30];
        // Cards 0..8 are due reviews with different overdueness.
        for (i, c) in cards.iter_mut().enumerate().take(8) {
            *c = CardState { phase: Phase::Review, stability: 5.0, difficulty: 5.0, last: 10 - i as u16, due: 12, ..Default::default() };
        }
        cards[9].due = 99; // still New: due field irrelevant
        let stats = DayStats { day: 15, new_seen: 7, reviews: 0 };
        let q: Vec<u16> = build_queue(&f, &s, &cards, 15, &stats).into_iter().collect();
        // Most overdue (smallest `last`) first.
        assert_eq!(q[0], 7);
        // 3 new cards left today (10 - 7), mixed in after every 4 reviews.
        let new: Vec<u16> = q.iter().copied().filter(|&i| i >= 8).collect();
        assert_eq!(new, alloc::vec![8, 9, 10]);
        assert_eq!(q.len(), 11);
        assert_eq!(q[4], 8);
    }

    #[test]
    fn new_day_resets_new_card_budget() {
        let f = Fsrs::default();
        let s = Settings { new_per_day: 10, ..Settings::default() };
        let cards = alloc::vec![CardState::default(); 30];
        let stats = DayStats { day: 14, new_seen: 10, reviews: 50 };
        assert_eq!(build_queue(&f, &s, &cards, 15, &stats).len(), 10);
        let stats = DayStats { day: 15, new_seen: 10, reviews: 50 };
        assert_eq!(build_queue(&f, &s, &cards, 15, &stats).len(), 0);
    }
}
