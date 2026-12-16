//! The benchmark, `LARP_BENCH=<route file>`: F11 in the world plays the
//! route, timed pad steps that are the same every run (the host's pads and
//! keys are left out meanwhile), and measures the title's frames over a
//! fixed span (`larp_gpu::bench`). At its end the results show at the top
//! of the output and go to the route's folder (`LARP_BENCH_OUT` for
//! another): a text file a run and a line in `results.csv`, with the save
//! the title last loaded, so runs from another save stand out. F11 again
//! cancels a run.
//!
//! A route is `LARP_INPUT_SCRIPT`'s steps (`super::script`), in seconds
//! since F11 (frame numbers are refused), plus two of its own:
//! `<seconds>s measure`, where the count of frames starts (at F11
//! without), and `<seconds>s end`, where the run ends (required). A
//! missing file is written with the default route ([`DEFAULT`]).

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::script::{self, Step, When};
use super::{KeyState, PadState, Rumbler, Source};

/// The key that starts and cancels a run.
const F11: u8 = 0x7A;

/// The route written where `LARP_BENCH` names none.
pub(super) const DEFAULT: &str = "\
# Benchmark route (larp-hle gameinput bench): the same inputs and length every run.
# Load the same save, leave the controls alone and press F11 (F11 again cancels).
# <seconds>s <step>, seconds since F11; steps as LARP_INPUT_SCRIPT's:
#   press <button> [<ms>] | down <button> | up <button>
#   stick <l|r> <x> <y> (-1 to 1, held until the next; 0 0 lets go)
#   trigger <l|r> <0 to 1>
# plus `measure` (frames counted from there) and `end` (the run's end).
5s measure
# 5-35 s: standing still
35s stick r 0.4 0
# 35-50 s: the camera turns right
50s stick r 0 0
50s stick l 0 1
# 50-65 s: walking forward
65s stick l 0 0
# 65-75 s: standing still
75s end
";

/// A route: its steps, and when the count starts and the run ends.
#[derive(Debug)]
struct Route {
    steps: Vec<Step>,
    measure: Duration,
    end: Duration,
}

/// The route in `text`, or the first bad line (from 1; 0 for the whole
/// route) and what is wrong.
fn parse(text: &str) -> Result<Route, (usize, String)> {
    let mut kept = String::with_capacity(text.len());
    let (mut measure, mut end) = (Duration::ZERO, None);
    for (i, line) in text.lines().enumerate() {
        let words: Vec<&str> = line.split('#').next().unwrap_or_default().split_whitespace().collect();
        if let [at, what @ ("measure" | "end")] = words.as_slice() {
            let at = match script::when(at).map_err(|e| (i + 1, e))? {
                When::Seconds(at) => at,
                When::Frame(_) => return Err((i + 1, "a route counts seconds, not frames".into())),
            };
            if *what == "measure" {
                measure = at;
            } else {
                end = Some(at);
            }
            kept.push('\n');
        } else {
            kept.push_str(line);
            kept.push('\n');
        }
    }
    let steps = script::parse(&kept)?;
    if steps.iter().any(|s| matches!(s.when, When::Frame(_))) {
        return Err((0, "a step counts frames: a route counts seconds".into()));
    }
    let end = end.ok_or_else(|| (0, "no `<seconds>s end` line".to_owned()))?;
    if measure >= end {
        return Err((0, "the count starts after the end".into()));
    }
    Ok(Route { steps, measure, end })
}

/// No pad and no keys: what the route plays over.
struct Rest;

impl Source for Rest {
    fn pad(&mut self, _slot: usize) -> Option<PadState> {
        None
    }
    fn keys(&mut self) -> Vec<KeyState> {
        Vec::new()
    }
    fn rumbler(&self) -> Rumbler {
        Box::new(|_, _, _| {})
    }
}

/// A run under way.
struct Run {
    started: Instant,
    /// The route's pad.
    player: Box<dyn Source>,
    measuring: bool,
    /// The save the title last loaded when the run began.
    save: Option<String>,
}

/// The host's input, and the route on pad slot 0 while a run is under way.
struct Bench {
    host: Box<dyn Source>,
    route: Route,
    path: PathBuf,
    out: PathBuf,
    run: Option<Run>,
    /// Whether F11 was down at the last poll.
    f11: bool,
}

impl Bench {
    fn begin(&mut self) {
        let save = crate::modules::xgamesave::last_loaded();
        let started = Instant::now();
        let mut run = Run {
            started,
            player: script::play(Box::new(Rest), self.route.steps.clone(), started),
            measuring: false,
            save,
        };
        if self.route.measure.is_zero() {
            larp_gpu::bench::start();
            run.measuring = true;
        } else {
            larp_gpu::bench::say(
                &[
                    "Benchmark".to_owned(),
                    format!("{:.0} s, hands off (F11 cancels)", self.route.end.as_secs_f64()),
                ],
                self.route.measure.min(Duration::from_secs(3)),
            );
        }
        tracing::info!(
            route = %self.path.display(),
            save = run.save.as_deref().unwrap_or("none seen"),
            "benchmark: started ({:.0} s, frames counted from {:.0} s)",
            self.route.end.as_secs_f64(),
            self.route.measure.as_secs_f64()
        );
        self.run = Some(run);
    }

    fn cancel(&mut self) {
        self.run = None;
        let _ = larp_gpu::bench::stop();
        larp_gpu::bench::say(&["Benchmark cancelled".to_owned()], Duration::from_secs(4));
        tracing::info!("benchmark: cancelled");
    }

    /// Brings the run up to now: the count's start, the run's end.
    fn tick(&mut self) {
        let Some(run) = self.run.as_mut() else { return };
        let elapsed = run.started.elapsed();
        if !run.measuring && elapsed >= self.route.measure {
            larp_gpu::bench::start();
            run.measuring = true;
        }
        if elapsed >= self.route.end
            && let Some(run) = self.run.take()
        {
            self.finish(&run);
        }
    }

    fn finish(&self, run: &Run) {
        let Some(s) = larp_gpu::bench::stop() else { return };
        let stamp = local_time();
        let label = std::env::var("LARP_BENCH_LABEL").ok().filter(|l| !l.trim().is_empty());
        let mut lines = vec![
            format!(
                "Benchmark: {:.1} FPS average{}",
                s.average,
                if s.shown_each > 1 {
                    format!(" ({:.1} shown, frame generation x{})", s.average * f64::from(s.shown_each), s.shown_each)
                } else {
                    String::new()
                }
            ),
            format!(
                "Slowest 1 %: {:.1} FPS, 0.1 %: {:.1} FPS, slowest frame: {:.1} FPS",
                s.low_1, s.low_01, s.slowest
            ),
            format!(
                "{} frames over {:.1} s, {} below 20 FPS{}",
                s.frames,
                s.seconds,
                s.below_20,
                s.card_busy.map_or(String::new(), |b| format!("; card busy {b:.0} %"))
            ),
        ];
        let file = self.out.join(format!("bench-{}.txt", stamp.replace([' ', ':'], "_").replace('_', "-")));
        let written = std::fs::create_dir_all(&self.out).and_then(|()| {
            let mut text = format!(
                "{stamp}\n{}\nroute: {}\nsave: {}\n\n",
                label.as_deref().unwrap_or("(no LARP_BENCH_LABEL)"),
                self.path.display(),
                run.save.as_deref().unwrap_or("none seen")
            );
            for line in &lines {
                text.push_str(line);
                text.push('\n');
            }
            std::fs::write(&file, text)?;
            append_csv(&self.out.join("results.csv"), &stamp, label.as_deref(), run.save.as_deref(), &s)
        });
        for line in &lines {
            tracing::info!("benchmark: {line}");
        }
        match written {
            Ok(()) => lines.push(format!("Saved in {}", file.display())),
            Err(e) => {
                tracing::warn!(path = %file.display(), %e, "benchmark: results not saved");
                lines.push(format!("Not saved: {e}"));
            }
        }
        larp_gpu::bench::say(&lines, Duration::from_secs(20));
    }
}

/// One line of `results.csv` (semicolons; a header when the file is new).
fn append_csv(
    path: &Path,
    stamp: &str,
    label: Option<&str>,
    save: Option<&str>,
    s: &larp_gpu::bench::Summary,
) -> std::io::Result<()> {
    let new = !path.exists();
    let mut file = std::fs::OpenOptions::new().create(true).append(true).open(path)?;
    if new {
        writeln!(
            file,
            "date;label;save;frames;seconds;average_fps;shown_fps;low_1_fps;low_01_fps;slowest_fps;frames_below_20_fps;card_busy_percent"
        )?;
    }
    let clean = |t: Option<&str>| t.unwrap_or_default().replace([';', '\n', '\r'], " ");
    writeln!(
        file,
        "{stamp};{};{};{};{:.1};{:.2};{:.2};{:.2};{:.2};{:.2};{};{}",
        clean(label),
        clean(save),
        s.frames,
        s.seconds,
        s.average,
        s.average * f64::from(s.shown_each),
        s.low_1,
        s.low_01,
        s.slowest,
        s.below_20,
        s.card_busy.map_or(String::new(), |b| format!("{b:.0}"))
    )
}

/// The local time, `2026-12-16 23:05:12`.
fn local_time() -> String {
    let mut t = windows_sys::Win32::Foundation::SYSTEMTIME {
        wYear: 0,
        wMonth: 0,
        wDayOfWeek: 0,
        wDay: 0,
        wHour: 0,
        wMinute: 0,
        wSecond: 0,
        wMilliseconds: 0,
    };
    // SAFETY: a plain query into our struct.
    unsafe { windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut t) };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
    )
}

impl Source for Bench {
    fn pad(&mut self, slot: usize) -> Option<PadState> {
        // Read either way, so the host's source keeps up with its events.
        let host = self.host.pad(slot);
        if self.run.is_none() {
            return host;
        }
        if slot != 0 {
            return None;
        }
        self.tick();
        match self.run.as_mut() {
            Some(run) => run.player.pad(0),
            None => host,
        }
    }
    fn pad_is_playstation(&self, slot: usize) -> bool {
        self.run.is_none() && self.host.pad_is_playstation(slot)
    }
    fn keys(&mut self) -> Vec<KeyState> {
        let mut keys = self.host.keys();
        let held = keys.iter().any(|k| k.virtual_key == F11);
        if held && !self.f11 {
            if self.run.is_some() {
                self.cancel();
            } else {
                self.begin();
            }
        }
        self.f11 = held;
        keys.retain(|k| k.virtual_key != F11);
        if self.run.is_some() { Vec::new() } else { keys }
    }
    fn rumbler(&self) -> Rumbler {
        self.host.rumbler()
    }
}

/// The host's input with the benchmark on F11, when `LARP_BENCH` names a
/// route (written with [`DEFAULT`] if missing); the host's alone when it is
/// unset, or the route cannot be read or has a bad line.
pub(super) fn wrap(host: Box<dyn Source>) -> Box<dyn Source> {
    let Some(path) = std::env::var_os("LARP_BENCH").filter(|p| !p.is_empty()).map(PathBuf::from) else {
        return host;
    };
    if !path.exists() {
        let made = path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::write(&path, DEFAULT));
        match made {
            Ok(()) => tracing::info!(path = %path.display(), "benchmark: the default route written"),
            Err(e) => tracing::warn!(path = %path.display(), %e, "benchmark: the default route not written"),
        }
    }
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) => {
            tracing::warn!(path = %path.display(), %e, "benchmark: route not read, F11 does nothing");
            return host;
        }
    };
    let route = match parse(&text) {
        Ok(route) => route,
        Err((line, e)) => {
            tracing::warn!(path = %path.display(), line, "benchmark: route refused, F11 does nothing: {e}");
            return host;
        }
    };
    let out = std::env::var_os("LARP_BENCH_OUT")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .or_else(|| path.parent().map(Path::to_path_buf))
        .unwrap_or_default();
    tracing::info!(
        path = %path.display(),
        out = %out.display(),
        steps = route.steps.len(),
        "benchmark: F11 plays the route ({:.0} s, frames counted from {:.0} s)",
        route.end.as_secs_f64(),
        route.measure.as_secs_f64()
    );
    Box::new(Bench { host, route, path, out, run: None, f11: false })
}

#[cfg(test)]
mod tests {
    use super::{DEFAULT, parse};
    use std::time::Duration;

    #[test]
    fn the_default_route_reads() {
        let route = parse(DEFAULT).unwrap();
        assert_eq!(route.measure, Duration::from_secs(5));
        assert_eq!(route.end, Duration::from_secs(75));
        assert_eq!(route.steps.len(), 4);
    }

    #[test]
    fn a_route_needs_an_end_after_its_count_and_seconds() {
        assert!(parse("1s press A\n").is_err());
        assert!(parse("10s measure\n5s end\n").is_err());
        assert_eq!(parse("f30 press A\n5s end\n").unwrap_err().0, 0);
        assert_eq!(parse("1s press A\nf9 end\n").unwrap_err().0, 2);
        let route = parse("2s press A 100 # a comment\n3s end\n").unwrap();
        assert_eq!((route.measure, route.end, route.steps.len()), (Duration::ZERO, Duration::from_secs(3), 1));
    }
}
