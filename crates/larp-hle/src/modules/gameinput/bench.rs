//! The benchmark, `LARP_BENCH=<route file>`: F11 in the world plays the
//! route, timed pad steps that are the same every run (the host's pads and
//! keys are left out meanwhile), and measures the title's frames over a
//! fixed span (`larp_gpu::bench`). At its end the results show at the top
//! of the output under the build's name (`LARP_BENCH_LABEL`, else the
//! build's tag) and go to the route's folder (`LARP_BENCH_OUT` for
//! another): a text file a run and a line in `results.csv`, with the save
//! the run started from and the route's fingerprint. The runs on the same
//! save and route are compared there: this build's median and spread, and
//! the other builds' medians. F11 again cancels a run.
//!
//! The same start every run: Ctrl+F11 freezes the save the title wrote
//! last as the benchmark save (in `LARP_BENCH_SAVE`, else `save` beside
//! the results), and Shift+F11 switches it on: the next save the title
//! loads is the benchmark save, and nothing is saved from then until a
//! save of the user's own is loaded (`xgamesave`).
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
use crate::modules::xgamesave::{self, Toggled};

/// The key that starts and cancels a run; with Ctrl it freezes the
/// benchmark save, with Shift it switches it on or off.
const F11: u8 = 0x7A;

fn ctrl(keys: &[KeyState]) -> bool {
    keys.iter().any(|k| matches!(k.virtual_key, 0x11 | 0xA2 | 0xA3))
}

fn shift(keys: &[KeyState]) -> bool {
    keys.iter().any(|k| matches!(k.virtual_key, 0x10 | 0xA0 | 0xA1))
}

/// The route written where `LARP_BENCH` names none.
pub(super) const DEFAULT: &str = "\
# Benchmark route (larp-hle gameinput bench): the same inputs and length every run.
# Ctrl+F11 freezes the last save as the benchmark save. Shift+F11 switches it on: the
# next save loaded is that one, and nothing is saved until you load your own again.
# Once the world shows, leave the controls alone and press F11 (F11 again cancels).
# <seconds>s <step>, seconds since F11; steps as LARP_INPUT_SCRIPT's:
#   press <button> [<ms>] | down <button> | up <button>
#   stick <l|r> <x> <y> (-1 to 1, held until the next; 0 0 lets go)
#   trigger <l|r> <0 to 1>
# plus `measure` (frames counted from there) and `end` (the run's end).
# Runs are compared on the same route only: a changed step starts a new series.
10s measure
# 10-40 s: standing still
40s stick r 0.4 0
# 40-55 s: the camera turns right
55s stick r 0 0
55s stick l 0 1
# 55-70 s: walking forward
70s stick l 0 0
# 70-80 s: standing still
80s end
";

/// The columns of `results.csv`.
const HEADER: &str = "date;label;save;route;frames;seconds;average_fps;shown_fps;low_1_fps;low_01_fps;slowest_fps;\
                      frames_below_20_fps;card_busy_percent";

/// A route: its steps, when the count starts and the run ends, and its
/// fingerprint.
#[derive(Debug)]
struct Route {
    steps: Vec<Step>,
    measure: Duration,
    end: Duration,
    /// A hash of the route's steps, comments and spacing left out: runs
    /// are compared on the same one only.
    print: String,
}

/// The route in `text`, or the first bad line (from 1; 0 for the whole
/// route) and what is wrong.
fn parse(text: &str) -> Result<Route, (usize, String)> {
    let mut kept = String::with_capacity(text.len());
    let mut meaning = String::new();
    let (mut measure, mut end) = (Duration::ZERO, None);
    for (i, line) in text.lines().enumerate() {
        let words: Vec<&str> = line.split('#').next().unwrap_or_default().split_whitespace().collect();
        if !words.is_empty() {
            meaning.push_str(&words.join(" "));
            meaning.push('\n');
        }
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
    let hash = meaning.bytes().fold(0x811c_9dc5_u32, |h, b| (h ^ u32::from(b)).wrapping_mul(0x0100_0193));
    Ok(Route { steps, measure, end, print: format!("{hash:08x}") })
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
    /// The build's name in the results.
    label: String,
    run: Option<Run>,
    /// Whether F11 was down at the last poll.
    f11: bool,
}

impl Bench {
    /// The panels' and the results' title: the build's name.
    fn title(&self) -> String {
        format!("Benchmark - {}", self.label)
    }

    fn begin(&mut self) {
        let save = xgamesave::last_loaded();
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
                    self.title(),
                    format!("{:.0} s, hands off (F11 cancels)", self.route.end.as_secs_f64()),
                    save_line(run.save.as_deref(), xgamesave::bench_save().is_some()),
                ],
                self.route.measure.min(Duration::from_secs(5)),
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
        larp_gpu::bench::say(&[self.title(), "Run cancelled".to_owned()], Duration::from_secs(4));
        tracing::info!("benchmark: cancelled");
    }

    /// Ctrl+F11.
    fn freeze(&self) {
        match xgamesave::freeze(&local_time()) {
            Ok(what) => larp_gpu::bench::say(
                &[
                    "Benchmark save frozen".to_owned(),
                    what,
                    "Shift+F11 switches it on: the next save loaded is this one".to_owned(),
                ],
                Duration::from_secs(10),
            ),
            Err(e) => {
                tracing::warn!("benchmark: no save frozen: {e}");
                larp_gpu::bench::say(&["Benchmark save not frozen".to_owned(), e], Duration::from_secs(8));
            }
        }
    }

    /// Shift+F11.
    fn toggle_save(&self) {
        let lines = match xgamesave::toggle_bench_save() {
            Ok(Toggled::On(what)) => vec![
                "Benchmark save on".to_owned(),
                what,
                "Load a save, best the one it was frozen from: this one loads in its place".to_owned(),
                "Nothing is saved from then until you load your own save".to_owned(),
            ],
            Ok(Toggled::Off { loaded }) => vec![
                "Benchmark save off".to_owned(),
                if loaded { "Load your own save to save again" } else { "Loads are your own saves again" }.to_owned(),
            ],
            Err(e) => vec!["Benchmark save not switched on".to_owned(), e],
        };
        larp_gpu::bench::say(&lines, Duration::from_secs(10));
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
        let save = clean(run.save.as_deref().unwrap_or("none seen"));
        let mut lines = vec![self.title()];
        lines.extend(summary_lines(&s));
        lines.push(format!("Save: {save}"));
        let csv = self.out.join("results.csv");
        let file = self.out.join(format!("bench-{}.txt", stamp.replace([' ', ':'], "-")));
        let row = format!(
            "{stamp};{};{save};{};{};{:.1};{:.2};{:.2};{:.2};{:.2};{:.2};{};{}",
            clean(&self.label),
            self.route.print,
            s.frames,
            s.seconds,
            s.average,
            s.average * f64::from(s.shown_each),
            s.low_1,
            s.low_01,
            s.slowest,
            s.below_20,
            s.card_busy.map_or(String::new(), |b| format!("{b:.0}"))
        );
        let written = std::fs::create_dir_all(&self.out).and_then(|()| append_csv(&csv, &row, &stamp));
        let compared = match &written {
            Ok(()) => comparison(&past(&csv), &clean(&self.label), &save, &self.route.print),
            Err(_) => Vec::new(),
        };
        lines.extend(compared);
        let written = written.and_then(|()| {
            let mut text = format!(
                "{}\n{stamp}\nbuild: {}\nroute: {} ({})\n\n",
                self.title(),
                larp_gpu::bench::build().unwrap_or("not named"),
                self.path.display(),
                self.route.print
            );
            for line in &lines[1..] {
                text.push_str(line);
                text.push('\n');
            }
            let seconds: Vec<String> = s.by_second.iter().map(u32::to_string).collect();
            text.push_str(&format!("FPS by second: {}\n", seconds.join(" ")));
            std::fs::write(&file, text)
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
        larp_gpu::bench::say(&lines, Duration::from_secs(30));
    }
}

/// The start panel's line about the save the run starts from.
fn save_line(save: Option<&str>, frozen: bool) -> String {
    match save {
        Some(save) if save.starts_with(xgamesave::BENCH_SAVE) => format!("Save: {save}"),
        Some(save) if frozen => format!("Save: {save}, not the benchmark save (Shift+F11, then load)"),
        Some(save) => format!("Save: {save} (Ctrl+F11 freezes the last save: the same start every run)"),
        None => "Save: none seen".to_owned(),
    }
}

/// A measurement's lines.
fn summary_lines(s: &larp_gpu::bench::Summary) -> Vec<String> {
    vec![
        format!(
            "{:.1} FPS average{}",
            s.average,
            if s.shown_each > 1 {
                format!(" ({:.1} shown, frame generation x{})", s.average * f64::from(s.shown_each), s.shown_each)
            } else {
                String::new()
            }
        ),
        format!("Slowest 1 %: {:.1} FPS, 0.1 %: {:.1} FPS, slowest frame: {:.1} FPS", s.low_1, s.low_01, s.slowest),
        format!(
            "{} frames over {:.1} s, {} below 20 FPS{}",
            s.frames,
            s.seconds,
            s.below_20,
            s.card_busy.map_or(String::new(), |b| format!("; card busy {b:.0} %"))
        ),
    ]
}

/// `text` for a field of `results.csv`.
fn clean(text: &str) -> String {
    text.replace([';', '\n', '\r'], " ")
}

/// Appends `row` to `results.csv` (begun with [`HEADER`] when new). A file
/// with other columns (an earlier build's) is put aside first, named with
/// `stamp`.
fn append_csv(path: &Path, row: &str, stamp: &str) -> std::io::Result<()> {
    if let Ok(text) = std::fs::read_to_string(path)
        && text.lines().next() != Some(HEADER)
    {
        let aside = path.with_file_name(format!("results-before-{}.csv", stamp.replace([' ', ':'], "-")));
        std::fs::rename(path, aside)?;
    }
    let new = !path.exists();
    let mut file = std::fs::OpenOptions::new().create(true).append(true).open(path)?;
    if new {
        writeln!(file, "{HEADER}")?;
    }
    writeln!(file, "{row}")
}

/// A run in `results.csv`.
#[derive(Debug)]
struct Past {
    label: String,
    save: String,
    route: String,
    average: f64,
}

/// The runs in `results.csv`, oldest first.
fn past(path: &Path) -> Vec<Past> {
    let Ok(text) = std::fs::read_to_string(path) else { return Vec::new() };
    let mut lines = text.lines();
    let columns: Vec<&str> = lines.next().unwrap_or_default().split(';').collect();
    let at = |name: &str| columns.iter().position(|c| *c == name);
    let (Some(label), Some(save), Some(route), Some(average)) = (at("label"), at("save"), at("route"), at("average_fps"))
    else {
        return Vec::new();
    };
    lines
        .filter_map(|line| {
            let fields: Vec<&str> = line.split(';').collect();
            Some(Past {
                label: (*fields.get(label)?).to_owned(),
                save: (*fields.get(save)?).to_owned(),
                route: (*fields.get(route)?).to_owned(),
                average: fields.get(average)?.parse().ok()?,
            })
        })
        .collect()
}

fn median(values: &[f64]) -> Option<f64> {
    let mut v = values.to_vec();
    v.sort_by(f64::total_cmp);
    let n = v.len();
    match n {
        0 => None,
        _ if n % 2 == 1 => Some(v[n / 2]),
        _ => Some((v[n / 2 - 1] + v[n / 2]) / 2.0),
    }
}

/// Lines comparing a run with the runs on the same save and route (`rows`,
/// oldest first, the run's own included): this build's median and spread
/// once it has two runs, then the medians of up to three other builds, the
/// latest first, and this build's difference from each.
fn comparison(rows: &[Past], label: &str, save: &str, route: &str) -> Vec<String> {
    let same: Vec<&Past> = rows.iter().filter(|r| r.save == save && r.route == route).collect();
    let of = |l: &str| same.iter().filter(|r| r.label == l).map(|r| r.average).collect::<Vec<f64>>();
    let mine = of(label);
    let Some(m) = median(&mine) else { return Vec::new() };
    let mut lines = Vec::new();
    if mine.len() > 1 {
        let (lo, hi) = mine.iter().fold((f64::MAX, f64::MIN), |(lo, hi), &a| (lo.min(a), hi.max(a)));
        lines.push(format!("This build, {} runs: median {m:.1} FPS ({lo:.1} to {hi:.1})", mine.len()));
    }
    let mut others: Vec<&str> = Vec::new();
    for r in same.iter().rev() {
        if r.label != label && !others.contains(&r.label.as_str()) {
            others.push(&r.label);
        }
    }
    for other in others.into_iter().take(3) {
        let theirs = of(other);
        let t = median(&theirs).unwrap_or_default();
        let runs = if theirs.len() == 1 { "1 run".to_owned() } else { format!("{} runs", theirs.len()) };
        lines.push(format!("vs {other} ({runs}): {t:.1} FPS, this build {:+.1} FPS", m - t));
    }
    lines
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
            } else if ctrl(&keys) {
                self.freeze();
            } else if shift(&keys) {
                self.toggle_save();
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
    let save = std::env::var_os("LARP_BENCH_SAVE")
        .filter(|p| !p.is_empty())
        .map_or_else(|| out.join("save"), PathBuf::from);
    xgamesave::set_bench_dir(save.clone());
    let label = std::env::var("LARP_BENCH_LABEL")
        .ok()
        .map(|l| l.trim().to_owned())
        .filter(|l| !l.is_empty())
        .or_else(|| larp_gpu::bench::build().map(str::to_owned))
        .unwrap_or_else(|| "unnamed build".to_owned());
    tracing::info!(
        path = %path.display(),
        out = %out.display(),
        save = %save.display(),
        label = %label,
        steps = route.steps.len(),
        "benchmark: F11 plays the route ({:.0} s, frames counted from {:.0} s), Ctrl+F11 freezes the benchmark save, \
         Shift+F11 switches it on",
        route.end.as_secs_f64(),
        route.measure.as_secs_f64()
    );
    Box::new(Bench { host, route, path, out, label, run: None, f11: false })
}

#[cfg(test)]
mod tests {
    use super::{DEFAULT, HEADER, Past, append_csv, comparison, parse, past};
    use std::time::Duration;

    #[test]
    fn the_default_route_reads() {
        let route = parse(DEFAULT).unwrap();
        assert_eq!(route.measure, Duration::from_secs(10));
        assert_eq!(route.end, Duration::from_secs(80));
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

    #[test]
    fn the_fingerprint_is_the_steps_alone() {
        let a = parse("# one\n1s press A\n\n2s   end\n").unwrap().print;
        assert_eq!(a, parse("1s press A # pressed\n2s end\n").unwrap().print);
        assert_ne!(a, parse("1s press B\n2s end\n").unwrap().print);
        assert_ne!(a, parse("1s press A\n3s end\n").unwrap().print);
    }

    fn run(label: &str, save: &str, average: f64) -> Past {
        Past { label: label.into(), save: save.into(), route: "r".into(), average }
    }

    #[test]
    fn runs_are_compared_on_the_same_save_and_route() {
        let rows = [
            run("larp 34", "s", 30.0),
            run("larp 34", "s", 31.0),
            run("larp 34", "s", 32.0),
            run("larp 34", "other save", 50.0),
            run("vodka 3", "s", 33.0),
        ];
        assert_eq!(
            comparison(&rows, "vodka 3", "s", "r"),
            ["vs larp 34 (3 runs): 31.0 FPS, this build +2.0 FPS"]
        );
        assert_eq!(
            comparison(&rows, "larp 34", "s", "r"),
            ["This build, 3 runs: median 31.0 FPS (30.0 to 32.0)", "vs vodka 3 (1 run): 33.0 FPS, this build -2.0 FPS"]
        );
        assert!(comparison(&rows, "larp 34", "s", "another route").is_empty());
    }

    #[test]
    fn results_read_back_and_another_layout_is_put_aside() {
        let unique = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("larp-bench-{}-{unique}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let csv = dir.join("results.csv");
        std::fs::write(&csv, "date;label;save\nold;row;here\n").unwrap();
        append_csv(&csv, "d1;build a;save x;r;100;10.0;30.00;60.00;20.00;15.00;12.00;0;90", "2026-12-17 10:00:00").unwrap();
        append_csv(&csv, "d2;build b;save x;r;100;10.0;31.50;63.00;20.00;15.00;12.00;0;", "2026-12-17 10:01:00").unwrap();
        let text = std::fs::read_to_string(&csv).unwrap();
        let rows = past(&csv);
        let aside = dir.join("results-before-2026-12-17-10-00-00.csv").exists();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(text.starts_with(HEADER), "{text}");
        assert!(aside);
        assert_eq!(rows.len(), 2);
        assert_eq!((rows[1].label.as_str(), rows[1].save.as_str(), rows[1].average), ("build b", "save x", 31.5));
    }
}
