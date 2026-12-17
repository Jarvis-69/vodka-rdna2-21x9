//! The benchmark's measurement (`larp-hle` gameinput `bench`, started with
//! F11): every time between the title's presents from [`start`] to
//! [`stop`], and the card's busy share at each report line, summed up in
//! frames per second ([`Summary`]), with the figures VIctory-xmem and vodka
//! issue #2832 give (the 99th percentile frame, long frames in a thousand,
//! the rate between them). The panel at the top of the output
//! says when it starts and what it found ([`say`]), and hides itself after
//! a while.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Whether a measurement runs: the one thing a present reads otherwise.
static ON: AtomicBool = AtomicBool::new(false);

struct Record {
    /// Microseconds between presents.
    times: Vec<u32>,
    /// The card's busy share, in percent, at each report line.
    busy: Vec<f32>,
}

static RECORD: Mutex<Option<Record>> = Mutex::new(None);

/// When the panel [`say`] showed goes away, in milliseconds after [`EPOCH`]
/// (0: none shows).
static PANEL_UNTIL: AtomicU64 = AtomicU64::new(0);
static EPOCH: std::sync::LazyLock<Instant> = std::sync::LazyLock::new(Instant::now);

fn lock() -> std::sync::MutexGuard<'static, Option<Record>> {
    RECORD.lock().unwrap_or_else(|e| e.into_inner())
}

/// The build, as the F9 panel names it (`LARP_VERSION`: the tag the
/// sources were at, or `LARP_RELEASE_VERSION`), when it was named.
pub fn build() -> Option<&'static str> {
    option_env!("LARP_VERSION")
}

/// Starts a measurement (a running one starts over).
pub fn start() {
    *lock() = Some(Record { times: Vec::with_capacity(1 << 14), busy: Vec::new() });
    ON.store(true, Ordering::Release);
}

/// Ends the measurement: what it found, `None` if none ran.
pub fn stop() -> Option<Summary> {
    ON.store(false, Ordering::Release);
    let record = lock().take()?;
    Some(Summary::of(&record.times, &record.busy, 1 + crate::dlssfg::generated_each()))
}

/// The time between two of the title's presents (`host`'s frame count).
pub(crate) fn note(us: u64) {
    if ON.load(Ordering::Relaxed)
        && let Some(record) = lock().as_mut()
    {
        record.times.push(us.min(u64::from(u32::MAX)) as u32);
    }
    let until = PANEL_UNTIL.load(Ordering::Relaxed);
    if until != 0 && EPOCH.elapsed().as_millis() as u64 >= until && PANEL_UNTIL.swap(0, Ordering::Relaxed) != 0 {
        crate::overlay::hide_top();
    }
}

/// The card's busy share at a report line (`host`), when known.
pub(crate) fn second(busy_percent: f64) {
    if ON.load(Ordering::Relaxed)
        && busy_percent.is_finite()
        && let Some(record) = lock().as_mut()
    {
        record.busy.push(busy_percent as f32);
    }
}

/// Shows `lines` at the top of the output for `shown`, the first as the
/// panel's title.
pub fn say(lines: &[String], shown: Duration) {
    use crate::overlay::{Band, Panel, Row, Span, Tone};
    let columns = lines.iter().map(|l| l.chars().count()).max().unwrap_or(0).clamp(20, 96) as u16;
    let rows = lines
        .iter()
        .enumerate()
        .map(|(i, line)| Row {
            band: if i == 0 { Band::Title } else { Band::Plain },
            spans: vec![Span { column: 0, text: line.clone(), tone: if i == 0 { Tone::Heading } else { Tone::Text } }],
        })
        .collect();
    let until = (EPOCH.elapsed() + shown).as_millis() as u64;
    crate::overlay::show_at_top(Panel { columns, rows });
    PANEL_UNTIL.store(until.max(1), Ordering::Relaxed);
}

/// A frame this long or longer (65 ms: 15.4 frames a second) is a long one,
/// as vodka issue #2832 counts them.
pub const LONG_FRAME_US: u32 = 65_000;

/// What a measurement found, in frames per second.
#[derive(Debug, Clone, PartialEq)]
pub struct Summary {
    /// The title's frames measured.
    pub frames: usize,
    /// Their times together, in seconds.
    pub seconds: f64,
    /// The title's frames a second over the whole measurement.
    pub average: f64,
    /// The rate of the slowest 1 % of frames (their average time).
    pub low_1: f64,
    /// The rate of the slowest 0.1 % of frames.
    pub low_01: f64,
    /// The rate of the frame 99 % of frames are quicker than (VIctory-xmem's
    /// "1 % low").
    pub p99: f64,
    /// The slowest frame's rate.
    pub slowest: f64,
    /// The rate with the long frames ([`LONG_FRAME_US`]) left out: how the
    /// title runs between its stalls.
    pub sustained: f64,
    /// Frames slower than 20 a second.
    pub below_20: usize,
    /// Long frames ([`LONG_FRAME_US`]) in a thousand.
    pub long_per_1000: f64,
    /// Frames shown for each of the title's (1 + those frame generation
    /// adds).
    pub shown_each: u32,
    /// The card's average busy share in percent, if it was measured.
    pub card_busy: Option<f64>,
    /// The title's frames in each whole second of the measurement (a frame
    /// counts in the second it ends in; the last part second is left out).
    pub by_second: Vec<u32>,
}

impl Summary {
    fn of(times: &[u32], busy: &[f32], shown_each: u32) -> Summary {
        let total: u64 = times.iter().map(|&t| u64::from(t)).sum();
        let seconds = total as f64 / 1e6;
        let rate = |us: f64| if us > 0.0 { 1e6 / us } else { 0.0 };
        let mut slowest_first = times.to_vec();
        slowest_first.sort_unstable_by(|a, b| b.cmp(a));
        let low = |share: f64| {
            if slowest_first.is_empty() {
                return 0.0;
            }
            let n = ((slowest_first.len() as f64 * share).ceil() as usize).clamp(1, slowest_first.len());
            let sum: u64 = slowest_first[..n].iter().map(|&t| u64::from(t)).sum();
            rate(sum as f64 / n as f64)
        };
        let mut by_second: Vec<u32> = Vec::new();
        let mut at = 0u64;
        for &t in times {
            at += u64::from(t);
            let i = (at.saturating_sub(1) / 1_000_000) as usize;
            if by_second.len() <= i {
                by_second.resize(i + 1, 0);
            }
            by_second[i] += 1;
        }
        by_second.truncate((total / 1_000_000) as usize);
        // The frame 99 % are quicker than: the 99th of a hundred, slowest
        // first from the other end.
        let p99 = match slowest_first.len() {
            0 => 0.0,
            n => rate(f64::from(slowest_first[n - 1 - ((n as f64 * 0.99) as usize).min(n - 1)])),
        };
        let (short, short_us) = times
            .iter()
            .filter(|&&t| t < LONG_FRAME_US)
            .fold((0usize, 0u64), |(n, sum), &t| (n + 1, sum + u64::from(t)));
        let long = times.len() - short;
        Summary {
            frames: times.len(),
            seconds,
            average: if seconds > 0.0 { times.len() as f64 / seconds } else { 0.0 },
            low_1: low(0.01),
            low_01: low(0.001),
            p99,
            slowest: slowest_first.first().map_or(0.0, |&t| rate(f64::from(t))),
            sustained: if short_us > 0 { short as f64 * 1e6 / short_us as f64 } else { 0.0 },
            below_20: times.iter().filter(|&&t| t > 50_000).count(),
            long_per_1000: if times.is_empty() { 0.0 } else { long as f64 * 1000.0 / times.len() as f64 },
            shown_each: shown_each.max(1),
            card_busy: (!busy.is_empty()).then(|| busy.iter().map(|&b| f64::from(b)).sum::<f64>() / busy.len() as f64),
            by_second,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Summary;

    #[test]
    fn a_steady_run_has_its_rate_everywhere() {
        let s = Summary::of(&[20_000; 300], &[], 1);
        assert_eq!(s.frames, 300);
        assert!((s.seconds - 6.0).abs() < 1e-9);
        assert!((s.average - 50.0).abs() < 1e-9);
        assert!((s.low_1 - 50.0).abs() < 1e-9 && (s.low_01 - 50.0).abs() < 1e-9);
        assert!((s.p99 - 50.0).abs() < 1e-9 && (s.sustained - 50.0).abs() < 1e-9);
        assert_eq!((s.below_20, s.long_per_1000), (0, 0.0));
        assert_eq!(s.card_busy, None);
        assert_eq!(s.by_second, vec![50; 6]);
    }

    #[test]
    fn the_lows_are_the_slowest_frames_average() {
        // 990 frames at 20 ms and 10 at 100 ms: the slowest 1 % are those 10.
        let mut times = vec![20_000u32; 990];
        times.extend([100_000; 10]);
        let s = Summary::of(&times, &[90.0, 100.0], 2);
        assert!((s.low_1 - 10.0).abs() < 1e-9);
        assert!((s.low_01 - 10.0).abs() < 1e-9);
        assert!((s.slowest - 10.0).abs() < 1e-9);
        assert_eq!(s.below_20, 10);
        // The 991st quickest of 1000 is the first slow one; without the ten
        // long ones, 990 frames of 20 ms.
        assert!((s.p99 - 10.0).abs() < 1e-9);
        assert!((s.sustained - 50.0).abs() < 1e-9);
        assert!((s.long_per_1000 - 10.0).abs() < 1e-9);
        assert!((s.average - 1000.0 / 20.8).abs() < 1e-9);
        assert_eq!(s.shown_each, 2);
        assert_eq!(s.card_busy, Some(95.0));
    }

    #[test]
    fn a_long_stall_leaves_seconds_without_frames() {
        // Half a second of frames, a stall of 2.5 s, then a second of frames.
        let mut times = vec![10_000u32; 50];
        times.push(2_500_000);
        times.extend([10_000; 100]);
        let s = Summary::of(&times, &[], 1);
        assert_eq!(s.by_second, vec![50, 0, 1, 100]);
    }

    #[test]
    fn nothing_measured_says_zero() {
        let s = Summary::of(&[], &[], 0);
        assert_eq!((s.frames, s.average, s.low_1, s.slowest, s.shown_each), (0, 0.0, 0.0, 0.0, 1));
        assert_eq!((s.p99, s.sustained, s.long_per_1000), (0.0, 0.0, 0.0));
        assert!(s.by_second.is_empty());
    }
}
