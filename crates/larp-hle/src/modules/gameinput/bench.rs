//! The benchmark, `LARP_BENCH=<route file>`: F11 in the world runs the route
//! Alt+F11 chose, the same every run, and measures the title's frames over a
//! fixed span (`larp_gpu::bench`). At its end the results show at the top of
//! the output under the build's name (`LARP_BENCH_LABEL`, else the build's
//! tag) and go to the route file's folder (`LARP_BENCH_OUT` for another): a
//! text file a run and a line in `results.csv`. The runs on the same route
//! are compared there: this build's median and spread, and the other
//! builds' medians. F11 again cancels a run.
//!
//! The routes (Alt+F11 goes to the next):
//! - `downtown`: VIctory-xmem's flight over the city at noon (`benchroute`),
//!   its first 30 s left out and 330 s counted, as VIctory-xmem counts them:
//!   its figures compare with theirs, and it starts the same from any save.
//! - `autoroute`: a flight along a road recorded with F12 (F12 at its start,
//!   F12 again at its end: `autoroute.txt` beside the results), at the speed
//!   it was ridden, there and back twice, from 19:00: vodka issue #2832's
//!   elevated highway, where the processor holds the frames back.
//! - `walk`: the route file's timed pad steps (the host's pads and keys are
//!   left out meanwhile), from the save the title loads: Ctrl+F11 freezes
//!   the save the title wrote last as the benchmark save (in
//!   `LARP_BENCH_SAVE`, else `save` beside the results), and Shift+F11
//!   switches it on: the next save the title loads is the benchmark save,
//!   and nothing is saved from then until a save of the user's own is
//!   loaded (`xgamesave`). Its runs are compared on the same save only.
//!
//! A walking route is `LARP_INPUT_SCRIPT`'s steps (`super::script`), in
//! seconds since F11 (frame numbers are refused), plus two of its own:
//! `<seconds>s measure`, where the count of frames starts (at F11 without),
//! and `<seconds>s end`, where the run ends (required). A missing file is
//! written with the default route ([`DEFAULT`]).

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::script::{self, Step, When};
use super::{KeyState, PadState, Rumbler, Source};
use crate::benchroute::{self, Ask, Flight, Recorded, Status};
use crate::modules::xgamesave::{self, Toggled};

/// The key that starts and cancels a run; with Alt it chooses the route,
/// with Ctrl it freezes the benchmark save, with Shift it switches it on or
/// off.
const F11: u8 = 0x7A;
/// The key that starts and ends the recording of the `autoroute` road.
const F12: u8 = 0x7B;

fn ctrl(keys: &[KeyState]) -> bool {
    keys.iter().any(|k| matches!(k.virtual_key, 0x11 | 0xA2 | 0xA3))
}

fn shift(keys: &[KeyState]) -> bool {
    keys.iter().any(|k| matches!(k.virtual_key, 0x10 | 0xA0 | 0xA1))
}

fn alt(keys: &[KeyState]) -> bool {
    keys.iter().any(|k| matches!(k.virtual_key, 0x12 | 0xA4 | 0xA5))
}

/// The walking route written where `LARP_BENCH` names none.
pub(super) const DEFAULT: &str = "\
# Benchmark route (larp-hle gameinput bench), the `walk` route: the same inputs and length every run.
# Alt+F11 chooses the route (downtown, autoroute, walk), F11 runs it (F11 again cancels).
# Ctrl+F11 freezes the last save as the benchmark save. Shift+F11 switches it on: the
# next save loaded is that one, and nothing is saved until you load your own again.
# Once the world shows, leave the controls alone and press F11.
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

/// The `autoroute` road, beside the results.
const ROAD_FILE: &str = "autoroute.txt";
/// The longest a flight may take to start (the ground's and the car's waits
/// are 60 and 30 s).
const PREPARE_LIMIT: Duration = Duration::from_secs(150);
/// The longest a stopped recording takes to hand its road over.
const RECORDING_HANDOVER: Duration = Duration::from_secs(5);

/// The columns of `results.csv`.
const HEADER: &str = "date;label;save;route;frames;seconds;average_fps;shown_fps;low_1_fps;low_01_fps;p99_fps;\
                      slowest_fps;sustained_fps;frames_below_20_fps;per_1000_at_15_fps_or_less;card_busy_percent";

/// A walking route: its steps, when the count starts and the run ends, and
/// its fingerprint.
#[derive(Debug)]
struct Route {
    steps: Vec<Step>,
    measure: Duration,
    end: Duration,
    /// A hash of the route's steps, comments and spacing left out: runs
    /// are compared on the same one only.
    print: String,
}

/// FNV-1a of `text`, as a fingerprint.
fn fingerprint(text: &str) -> String {
    let hash = text.bytes().fold(0x811c_9dc5_u32, |h, b| (h ^ u32::from(b)).wrapping_mul(0x0100_0193));
    format!("{hash:08x}")
}

/// The words of a line, its comment left out.
fn words(line: &str) -> Vec<&str> {
    line.split('#').next().unwrap_or_default().split_whitespace().collect()
}

/// The route in `text`, or the first bad line (from 1; 0 for the whole
/// route) and what is wrong.
fn parse(text: &str) -> Result<Route, (usize, String)> {
    let mut kept = String::with_capacity(text.len());
    let mut meaning = String::new();
    let (mut measure, mut end) = (Duration::ZERO, None);
    for (i, line) in text.lines().enumerate() {
        let words = words(line);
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
    Ok(Route { steps, measure, end, print: fingerprint(&meaning) })
}

/// The `autoroute` flight's road (`autoroute.txt`).
#[derive(Debug, PartialEq)]
struct Road {
    points: Vec<[f32; 3]>,
    speed: f32,
    height: f32,
    passes: u32,
    hour: i32,
    print: String,
}

/// The road in `text`, or the first bad line (from 1; 0 for the whole road)
/// and what is wrong.
fn parse_road(text: &str) -> Result<Road, (usize, String)> {
    let (mut points, mut speed, mut height, mut passes, mut hour) = (Vec::new(), 36.0, 0.5, 4, 19);
    let mut meaning = String::new();
    for (i, line) in text.lines().enumerate() {
        let words = words(line);
        if words.is_empty() {
            continue;
        }
        meaning.push_str(&words.join(" "));
        meaning.push('\n');
        let bad = |what: &str| (i + 1, format!("{what}: `{}`", words.join(" ")));
        let number = |w: &str, range: std::ops::RangeInclusive<f32>| w.parse::<f32>().ok().filter(|v| range.contains(v));
        match words.as_slice() {
            ["point", x, y, z] => {
                let far = -100_000.0..=100_000.0;
                let p = [number(x, far.clone()), number(y, far.clone()), number(z, far)];
                points.push(p.map(|v| v.ok_or_else(|| bad("a point is three numbers"))).into_iter().collect::<Result<Vec<_>, _>>()?);
            }
            ["speed", v] => speed = number(v, 5.0..=100.0).ok_or_else(|| bad("a speed is 5 to 100 m/s"))?,
            ["height", v] => height = number(v, -5.0..=50.0).ok_or_else(|| bad("a height is -5 to 50 m"))?,
            ["passes", v] => {
                passes = v.parse().ok().filter(|p| (1..=20).contains(p)).ok_or_else(|| bad("passes are 1 to 20"))?;
            }
            ["hour", v] => hour = v.parse().ok().filter(|h| (0..24).contains(h)).ok_or_else(|| bad("an hour is 0 to 23"))?,
            _ => return Err(bad("not a road line (point, speed, height, passes, hour)")),
        }
    }
    let points: Vec<[f32; 3]> = points.into_iter().map(|p| [p[0], p[1], p[2]]).collect();
    if points.len() < 2 {
        return Err((0, "fewer than two points".into()));
    }
    if benchroute::length(&points) < 50.0 {
        return Err((0, "shorter than 50 m".into()));
    }
    Ok(Road { points, speed, height, passes, hour, print: fingerprint(&meaning) })
}

/// `autoroute.txt` for a road recorded on `stamp`, at the speed it was
/// ridden.
fn road_text(recorded: &Recorded, stamp: &str) -> String {
    let metres = benchroute::length(&recorded.points);
    let speed = if recorded.seconds >= 1.0 { (metres / recorded.seconds).clamp(10.0, 70.0) } else { 36.0 };
    let mut text = format!(
        "# The `autoroute` flight's road (larp-hle gameinput bench): Alt+F11 chooses it, F11 runs it.\n\
         # Recorded with F12 on {stamp}: {} points, {metres:.0} m in {:.0} s.\n\
         # The flight goes along it `height` m over the recorded way (the rider's height), at\n\
         # `speed` m/s (the speed it was ridden at), there and back until `passes` ways are done,\n\
         # from `hour`:00, in clear weather. A change starts a new series of runs.\n\
         speed {speed:.1}\nheight 0.5\npasses 4\nhour 19\n",
        recorded.points.len(),
        recorded.seconds
    );
    for p in &recorded.points {
        text.push_str(&format!("point {:.1} {:.1} {:.1}\n", p[0], p[1], p[2]));
    }
    text
}

/// The route F11 runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Choice {
    Downtown,
    Autoroute,
    Walk,
}

impl Choice {
    fn next(self) -> Choice {
        match self {
            Choice::Downtown => Choice::Autoroute,
            Choice::Autoroute => Choice::Walk,
            Choice::Walk => Choice::Downtown,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Choice::Downtown => "downtown",
            Choice::Autoroute => "autoroute",
            Choice::Walk => "walk",
        }
    }
}

/// The recording of the `autoroute` road.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Recording {
    Off,
    On,
    /// Stopped then; the road not handed over yet.
    Ending(Instant),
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

/// A flight under way.
struct Flying {
    /// What it is, for the panels and the results.
    about: String,
    /// What it waits for, last said.
    waiting: &'static str,
    /// When it started, once it has.
    since: Option<Instant>,
}

/// A run under way.
struct Run {
    started: Instant,
    /// The route's pad (a still one for a flight).
    player: Box<dyn Source>,
    measuring: bool,
    /// The save the title last loaded when the run began.
    save: Option<String>,
    /// The route's name and fingerprint, as `results.csv` has them.
    route: String,
    /// Where the count starts and the run ends: after F11 for a walk, after
    /// the flight's start for a flight.
    measure: Duration,
    end: Duration,
    flight: Option<Flying>,
}

/// The host's input, and the route on pad slot 0 while a run is under way.
struct Bench {
    host: Box<dyn Source>,
    /// The walking route, or why it is refused.
    walk: Result<Route, String>,
    path: PathBuf,
    out: PathBuf,
    /// The build's name in the results.
    label: String,
    choice: Choice,
    run: Option<Run>,
    recording: Recording,
    /// Whether F11 and F12 were down at the last poll.
    f11: bool,
    f12: bool,
}

/// Seconds as minutes and seconds.
fn span(seconds: f32) -> String {
    let s = seconds.round() as u32;
    match (s / 60, s % 60) {
        (0, s) => format!("{s} s"),
        (m, 0) => format!("{m} min"),
        (m, s) => format!("{m} min {s} s"),
    }
}

/// A flight, in a line.
fn about(flight: &Flight) -> String {
    let (from, end) = flight.counted();
    match &flight.way {
        benchroute::Way::Square => format!(
            "downtown: VIctory-xmem's flight over the city at noon, {} (the first {} not counted)",
            span(end),
            span(from)
        ),
        benchroute::Way::Road { points, passes, .. } => format!(
            "autoroute: {:.0} m of road at {:.0} km/h, {passes} ways from {}:00, {} (the first {} still)",
            benchroute::length(points),
            flight.speed * 3.6,
            flight.hour,
            span(end),
            span(from)
        ),
    }
}

impl Bench {
    /// The panels' and the results' title: the build's name.
    fn title(&self) -> String {
        format!("Benchmark - {}", self.label)
    }

    /// The `autoroute` road, or the panel's lines on why there is none.
    fn road(&self) -> Result<Road, Vec<String>> {
        let path = self.out.join(ROAD_FILE);
        let text = std::fs::read_to_string(&path).map_err(|_| {
            vec![
                "No road for the autoroute flight yet".to_owned(),
                "F12 at the start of the road, ride it, F12 again at its end".to_owned(),
            ]
        })?;
        parse_road(&text).map_err(|(line, e)| {
            let at = if line == 0 { String::new() } else { format!(", line {line}") };
            vec![format!("{} refused{at}", path.display()), e]
        })
    }

    /// The chosen flight and its fingerprint, or the panel's lines on why
    /// it cannot run.
    fn flight(&self) -> Result<(Flight, String), Vec<String>> {
        benchroute::available().map_err(|e| vec![format!("Flights are off: {e}")])?;
        match self.choice {
            Choice::Downtown => {
                // VIctory-xmem's numbers, in case they ever change here.
                let print = fingerprint("downtown -2600 -1000 2400 30 40 noon sunny 30 330");
                Ok((Flight::downtown(), print))
            }
            Choice::Autoroute => {
                let road = self.road()?;
                Ok((Flight::road(road.points, road.speed, road.height, road.passes, road.hour), road.print))
            }
            Choice::Walk => Err(vec!["The walking route is no flight".to_owned()]),
        }
    }

    fn begin(&mut self) {
        let save = xgamesave::last_loaded();
        let started = Instant::now();
        if self.choice == Choice::Walk {
            let route = match &self.walk {
                Ok(route) => route,
                Err(e) => {
                    larp_gpu::bench::say(&[self.title(), "The walking route is refused".to_owned(), e.clone()], Duration::from_secs(10));
                    return;
                }
            };
            let mut run = Run {
                started,
                player: script::play(Box::new(Rest), route.steps.clone(), started),
                measuring: false,
                save,
                route: format!("walk {}", route.print),
                measure: route.measure,
                end: route.end,
                flight: None,
            };
            if route.measure.is_zero() {
                larp_gpu::bench::start();
                run.measuring = true;
            } else {
                larp_gpu::bench::say(
                    &[
                        self.title(),
                        format!("walk: {:.0} s, hands off (F11 cancels)", route.end.as_secs_f64()),
                        save_line(run.save.as_deref(), xgamesave::bench_save().is_some()),
                    ],
                    route.measure.min(Duration::from_secs(5)),
                );
            }
            tracing::info!(
                route = %self.path.display(),
                save = run.save.as_deref().unwrap_or("none seen"),
                "benchmark: walk started ({:.0} s, frames counted from {:.0} s)",
                route.end.as_secs_f64(),
                route.measure.as_secs_f64()
            );
            self.run = Some(run);
            return;
        }
        let (flight, print) = match self.flight() {
            Ok(chosen) => chosen,
            Err(lines) => {
                larp_gpu::bench::say(&[vec![self.title()], lines].concat(), Duration::from_secs(12));
                return;
            }
        };
        let (from, end) = flight.counted();
        let about = about(&flight);
        let route = format!("{} {print}", flight.name);
        if let Err(e) = benchroute::ask(Ask::Fly(flight)) {
            larp_gpu::bench::say(&[self.title(), "The flight did not start".to_owned(), e], Duration::from_secs(10));
            return;
        }
        larp_gpu::bench::say(
            &[
                self.title(),
                about.clone(),
                "Getting ready: the game's script thread".to_owned(),
                "Hands off until it ends (F11 cancels)".to_owned(),
            ],
            Duration::from_secs(60),
        );
        tracing::info!(route = %route, "benchmark: flight asked: {about}");
        self.run = Some(Run {
            started,
            player: script::play(Box::new(Rest), Vec::new(), started),
            measuring: false,
            save,
            route,
            measure: Duration::from_secs_f32(from),
            end: Duration::from_secs_f32(end),
            flight: Some(Flying { about, waiting: "", since: None }),
        });
    }

    fn cancel(&mut self) {
        if self.run.take().is_some_and(|run| run.flight.is_some()) {
            benchroute::stop();
        }
        let _ = larp_gpu::bench::stop();
        larp_gpu::bench::say(&[self.title(), "Run cancelled".to_owned()], Duration::from_secs(4));
        tracing::info!("benchmark: cancelled");
    }

    /// A flight that could not go on: `why` said.
    fn stop_flight(&mut self, why: &str) {
        self.run = None;
        let _ = larp_gpu::bench::stop();
        benchroute::stop();
        larp_gpu::bench::say(&[self.title(), "Run stopped".to_owned(), why.to_owned()], Duration::from_secs(15));
        tracing::warn!("benchmark: flight stopped: {why}");
    }

    /// Alt+F11: the next route.
    fn choose(&mut self) {
        self.choice = self.choice.next();
        let mut lines = vec![format!("Benchmark route: {}", self.choice.name())];
        match self.choice {
            Choice::Downtown => lines.push(about(&Flight::downtown())),
            Choice::Autoroute => match self.road() {
                Ok(road) => {
                    lines.push(about(&Flight::road(road.points, road.speed, road.height, road.passes, road.hour)));
                }
                Err(why) => lines.extend(why),
            },
            Choice::Walk => match &self.walk {
                Ok(route) => lines.push(format!(
                    "walk: the steps of {} ({:.0} s), best from the benchmark save",
                    self.path.file_name().unwrap_or_default().to_string_lossy(),
                    route.end.as_secs_f64()
                )),
                Err(e) => lines.push(e.clone()),
            },
        }
        if self.choice != Choice::Walk
            && let Err(e) = benchroute::available()
        {
            lines.push(format!("Flights are off: {e}"));
        }
        lines.push("Alt+F11: the next route; F11 runs this one".to_owned());
        larp_gpu::bench::say(&lines, Duration::from_secs(10));
        tracing::info!("benchmark: route {}", self.choice.name());
    }

    /// F12: starts or ends the recording of the `autoroute` road.
    fn record(&mut self) {
        match self.recording {
            Recording::Off => match benchroute::ask(Ask::Record) {
                Ok(()) => {
                    self.recording = Recording::On;
                    larp_gpu::bench::say(
                        &[
                            "Recording the autoroute road".to_owned(),
                            "Ride it from its start to its end, the way the flight should go".to_owned(),
                            "F12 again ends the recording".to_owned(),
                        ],
                        Duration::from_secs(10),
                    );
                }
                Err(e) => larp_gpu::bench::say(&["Not recording".to_owned(), e], Duration::from_secs(8)),
            },
            Recording::On => {
                benchroute::stop();
                self.recording = Recording::Ending(Instant::now());
            }
            Recording::Ending(_) => {}
        }
    }

    /// Brings the recording up to now: its failure, or its road once handed
    /// over.
    fn poll_recording(&mut self) {
        let failed = |why: String| {
            larp_gpu::bench::say(&["Recording stopped".to_owned(), why], Duration::from_secs(10));
        };
        match self.recording {
            Recording::Off => {}
            Recording::On => {
                if let Status::Failed(why) = benchroute::status() {
                    self.recording = Recording::Off;
                    failed(why);
                }
            }
            Recording::Ending(since) => {
                if let Some(recorded) = benchroute::take_recorded() {
                    self.recording = Recording::Off;
                    self.save_road(&recorded);
                } else if let Status::Failed(why) = benchroute::status() {
                    self.recording = Recording::Off;
                    failed(why);
                } else if since.elapsed() > RECORDING_HANDOVER {
                    self.recording = Recording::Off;
                    failed("the game's scripts did not run (a menu open?)".to_owned());
                }
            }
        }
    }

    /// Writes a recorded road as `autoroute.txt`, the last one put aside.
    fn save_road(&self, recorded: &Recorded) {
        let metres = benchroute::length(&recorded.points);
        if recorded.points.len() < 2 || metres < 50.0 {
            larp_gpu::bench::say(
                &["Road not saved".to_owned(), format!("{metres:.0} m recorded: ride at least 50 m")],
                Duration::from_secs(10),
            );
            return;
        }
        let stamp = local_time();
        let path = self.out.join(ROAD_FILE);
        let text = road_text(recorded, &stamp);
        let written = std::fs::create_dir_all(&self.out)
            .and_then(|()| {
                if path.exists() {
                    let aside = self.out.join(format!("autoroute-before-{}.txt", stamp.replace([' ', ':'], "-")));
                    std::fs::rename(&path, aside)?;
                }
                Ok(())
            })
            .and_then(|()| std::fs::write(&path, &text));
        let lines = match written {
            Ok(()) => {
                let road = parse_road(&text).ok();
                vec![
                    "Autoroute road saved".to_owned(),
                    format!(
                        "{} points, {metres:.0} m, ridden at {:.0} km/h",
                        recorded.points.len(),
                        road.map_or(0.0, |r| r.speed * 3.6)
                    ),
                    path.display().to_string(),
                    "Alt+F11 until autoroute, then F11 runs it".to_owned(),
                ]
            }
            Err(e) => vec!["Road not saved".to_owned(), e.to_string()],
        };
        for line in &lines {
            tracing::info!("benchmark: {line}");
        }
        larp_gpu::bench::say(&lines, Duration::from_secs(15));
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

    /// Brings the run up to now: a flight's start, the count's start, the
    /// run's end.
    fn tick(&mut self) {
        let title = self.title();
        let Some(run) = self.run.as_mut() else { return };
        let mut over = false;
        let clock = match run.flight.as_mut() {
            None => Some(run.started),
            Some(flight) => match benchroute::status() {
                Status::Flying(since) => {
                    if flight.since.replace(since).is_none() {
                        larp_gpu::bench::say(
                            &[
                                title,
                                flight.about.clone(),
                                format!(
                                    "Flying: frames counted from {} to {}",
                                    span(run.measure.as_secs_f32()),
                                    span(run.end.as_secs_f32())
                                ),
                                "Hands off (F11 cancels)".to_owned(),
                            ],
                            Duration::from_secs(8),
                        );
                        tracing::info!("benchmark: flying");
                    }
                    Some(since)
                }
                Status::Done => {
                    over = true;
                    flight.since
                }
                Status::Preparing(what) => {
                    if run.started.elapsed() > PREPARE_LIMIT {
                        return self.stop_flight(&format!("the flight did not start in {}", span(PREPARE_LIMIT.as_secs_f32())));
                    }
                    if flight.waiting != what {
                        flight.waiting = what;
                        larp_gpu::bench::say(
                            &[title, flight.about.clone(), format!("Getting ready: {what}"), "Hands off until it ends (F11 cancels)".to_owned()],
                            Duration::from_secs(60),
                        );
                    }
                    None
                }
                Status::Failed(why) => return self.stop_flight(&why),
                Status::Idle | Status::Recording { .. } => return self.stop_flight("the flight ended by itself"),
            },
        };
        let Some(clock) = clock else { return };
        let elapsed = clock.elapsed();
        if !run.measuring && elapsed >= run.measure {
            larp_gpu::bench::start();
            run.measuring = true;
        }
        if (over || elapsed >= run.end)
            && let Some(run) = self.run.take()
        {
            self.finish(&run);
        }
    }

    fn finish(&self, run: &Run) {
        if run.flight.is_some() {
            benchroute::stop();
        }
        let Some(s) = larp_gpu::bench::stop() else { return };
        let stamp = local_time();
        let save = clean(run.save.as_deref().unwrap_or("none seen"));
        let mut lines = vec![self.title()];
        lines.extend(summary_lines(&s));
        match &run.flight {
            Some(flight) => lines.push(flight.about.clone()),
            None => lines.push(format!("Save: {save}")),
        }
        let csv = self.out.join("results.csv");
        let file = self.out.join(format!("bench-{}.txt", stamp.replace([' ', ':'], "-")));
        let row = format!(
            "{stamp};{};{save};{};{};{:.1};{:.2};{:.2};{:.2};{:.2};{:.2};{:.2};{:.2};{};{:.1};{}",
            clean(&self.label),
            clean(&run.route),
            s.frames,
            s.seconds,
            s.average,
            s.average * f64::from(s.shown_each),
            s.low_1,
            s.low_01,
            s.p99,
            s.slowest,
            s.sustained,
            s.below_20,
            s.long_per_1000,
            s.card_busy.map_or(String::new(), |b| format!("{b:.0}"))
        );
        let written = std::fs::create_dir_all(&self.out).and_then(|()| append_csv(&csv, &row, &stamp));
        let compared = match &written {
            // A flight starts the same from any save: its runs are compared on the route alone.
            Ok(()) => comparison(
                &past(&csv),
                &clean(&self.label),
                run.flight.is_none().then_some(save.as_str()),
                &clean(&run.route),
            ),
            Err(_) => Vec::new(),
        };
        lines.extend(compared);
        let written = written.and_then(|()| {
            let route = match &run.flight {
                Some(_) => run.route.clone(),
                None => format!("{} ({})", self.path.display(), run.route),
            };
            let mut text = format!(
                "{}\n{stamp}\nbuild: {}\nroute: {route}\n\n",
                self.title(),
                larp_gpu::bench::build().unwrap_or("not named"),
            );
            for line in &lines[1..] {
                text.push_str(line);
                text.push('\n');
            }
            if run.flight.is_some() {
                text.push_str(&format!("Save: {save}\n"));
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
        if run.flight.is_some() {
            lines.push("The flight set the time, the weather and no police: load a save to get yours back".to_owned());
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
            "99th percentile frame: {:.1} FPS (VIctory-xmem's 1 % low); between the long frames: {:.1} FPS",
            s.p99, s.sustained
        ),
        format!(
            "{} frames over {:.1} s: {} below 20 FPS, {:.1} in 1000 at 15.4 FPS or less{}",
            s.frames,
            s.seconds,
            s.below_20,
            s.long_per_1000,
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

/// Lines comparing a run with the runs on the same route, and the same
/// save when `save` is given (`rows`, oldest first, the run's own
/// included): this build's median and spread once it has two runs, then
/// the medians of up to three other builds, the latest first, and this
/// build's difference from each.
fn comparison(rows: &[Past], label: &str, save: Option<&str>, route: &str) -> Vec<String> {
    let same: Vec<&Past> = rows.iter().filter(|r| save.is_none_or(|s| r.save == s) && r.route == route).collect();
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
    format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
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
    fn keys(&mut self) -> Vec<KeyState> {
        let mut keys = self.host.keys();
        self.poll_recording();
        let f11 = keys.iter().any(|k| k.virtual_key == F11);
        if f11 && !self.f11 {
            if self.run.is_some() {
                self.cancel();
            } else if alt(&keys) {
                self.choose();
            } else if ctrl(&keys) {
                self.freeze();
            } else if shift(&keys) {
                self.toggle_save();
            } else if self.recording != Recording::Off {
                larp_gpu::bench::say(
                    &["Recording the autoroute road".to_owned(), "F12 ends it first".to_owned()],
                    Duration::from_secs(5),
                );
            } else {
                self.begin();
            }
        }
        let f12 = keys.iter().any(|k| k.virtual_key == F12);
        if f12 && !self.f12 && self.run.is_none() {
            self.record();
        }
        self.f11 = f11;
        self.f12 = f12;
        keys.retain(|k| k.virtual_key != F11 && k.virtual_key != F12);
        if self.run.is_some() { Vec::new() } else { keys }
    }
    fn rumbler(&self) -> Rumbler {
        self.host.rumbler()
    }
    fn pad_is_playstation(&self, slot: usize) -> bool {
        self.run.is_none() && self.host.pad_is_playstation(slot)
    }
}

/// The host's input with the benchmark on F11 and F12, when `LARP_BENCH`
/// names a walking route (written with [`DEFAULT`] if missing); the host's
/// alone when it is unset. A walking route that cannot be read or has a bad
/// line leaves the flights.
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
    let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let walk = std::fs::read_to_string(&path)
        .map_err(|e| format!("{name} not read: {e}"))
        .and_then(|text| parse(&text).map_err(|(line, e)| format!("{name} refused, line {line}: {e}")));
    if let Err(e) = &walk {
        tracing::warn!(path = %path.display(), "benchmark: no walking route: {e}");
    }
    let out = std::env::var_os("LARP_BENCH_OUT")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .or_else(|| path.parent().map(Path::to_path_buf))
        .unwrap_or_default();
    let save = std::env::var_os("LARP_BENCH_SAVE").filter(|p| !p.is_empty()).map_or_else(|| out.join("save"), PathBuf::from);
    xgamesave::set_bench_dir(save.clone());
    let label = std::env::var("LARP_BENCH_LABEL")
        .ok()
        .map(|l| l.trim().to_owned())
        .filter(|l| !l.is_empty())
        .or_else(|| larp_gpu::bench::build().map(str::to_owned))
        .unwrap_or_else(|| "unnamed build".to_owned());
    let choice = match benchroute::available() {
        Ok(()) => Choice::Downtown,
        Err(e) => {
            tracing::warn!("benchmark: no flights ({e}): F11 walks");
            Choice::Walk
        }
    };
    tracing::info!(
        path = %path.display(),
        out = %out.display(),
        save = %save.display(),
        label = %label,
        route = choice.name(),
        "benchmark: F11 runs the route, Alt+F11 chooses it (downtown, autoroute, walk), F12 records the autoroute \
         road, Ctrl+F11 freezes the benchmark save, Shift+F11 switches it on"
    );
    Box::new(Bench {
        host,
        walk,
        path,
        out,
        label,
        choice,
        run: None,
        recording: Recording::Off,
        f11: false,
        f12: false,
    })
}

#[cfg(test)]
mod tests {
    use super::{DEFAULT, HEADER, Past, Recorded, append_csv, comparison, parse, parse_road, past, road_text, span};
    use std::time::Duration;

    #[test]
    fn the_default_route_reads() {
        let route = parse(DEFAULT).unwrap();
        assert_eq!(route.measure, Duration::from_secs(10));
        assert_eq!(route.end, Duration::from_secs(80));
        assert_eq!(route.steps.len(), 4);
        // The fingerprint of the walking route written since the first benchmark.
        assert_eq!(route.print, parse("10s measure\n40s stick r 0.4 0\n55s stick r 0 0\n55s stick l 0 1\n70s stick l 0 0\n80s end\n").unwrap().print);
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

    #[test]
    fn a_recorded_road_reads_back_at_its_speed() {
        let recorded = Recorded { points: vec![[0.0, 0.0, 20.0], [0.0, 300.0, 22.0], [300.0, 300.0, 25.0]], seconds: 20.0 };
        let text = road_text(&recorded, "2026-12-17 20:00:00");
        let road = parse_road(&text).unwrap();
        assert_eq!(road.points, recorded.points);
        assert_eq!((road.speed, road.height, road.passes, road.hour), (30.0, 0.5, 4, 19));
        // Comments are not the road; a changed number is.
        let commented = text.replace("# Recorded", "# recorded");
        assert_eq!(parse_road(&commented).unwrap().print, road.print);
        assert_ne!(parse_road(&text.replace("hour 19", "hour 20")).unwrap().print, road.print);
    }

    #[test]
    fn a_bad_road_says_its_line() {
        assert_eq!(parse_road("point 0 0 0\n").unwrap_err().0, 0);
        assert_eq!(parse_road("point 0 0 0\npoint 0 10 0\n").unwrap_err().1, "shorter than 50 m");
        assert_eq!(parse_road("speed 3\npoint 0 0 0\npoint 0 100 0\n").unwrap_err().0, 1);
        assert_eq!(parse_road("point 0 0 0\npoint 0 x 0\n").unwrap_err().0, 2);
        assert_eq!(parse_road("point 0 0 0\nfly 3\n").unwrap_err().0, 2);
        assert!(parse_road("# road\npoint 0 0 0 # start\npoint 0 100 0\npasses 2\n").is_ok());
    }

    #[test]
    fn spans_read_in_minutes() {
        assert_eq!(span(30.0), "30 s");
        assert_eq!(span(360.0), "6 min");
        assert_eq!(span(160.4), "2 min 40 s");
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
        assert_eq!(comparison(&rows, "vodka 3", Some("s"), "r"), ["vs larp 34 (3 runs): 31.0 FPS, this build +2.0 FPS"]);
        assert_eq!(
            comparison(&rows, "larp 34", Some("s"), "r"),
            ["This build, 3 runs: median 31.0 FPS (30.0 to 32.0)", "vs vodka 3 (1 run): 33.0 FPS, this build -2.0 FPS"]
        );
        assert!(comparison(&rows, "larp 34", Some("s"), "another route").is_empty());
        // A flight's runs whatever the save.
        assert_eq!(
            comparison(&rows, "vodka 3", None, "r"),
            ["vs larp 34 (4 runs): 31.5 FPS, this build +1.5 FPS"]
        );
    }

    #[test]
    fn results_read_back_and_another_layout_is_put_aside() {
        let unique = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("larp-bench-{}-{unique}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let csv = dir.join("results.csv");
        std::fs::write(&csv, "date;label;save\nold;row;here\n").unwrap();
        append_csv(&csv, "d1;build a;save x;r;100;10.0;30.00;60.00;20.00;15.00;19.00;12.00;30.50;0;0.0;90", "2026-12-17 10:00:00")
            .unwrap();
        append_csv(&csv, "d2;build b;save x;r;100;10.0;31.50;63.00;20.00;15.00;19.00;12.00;31.50;0;0.0;", "2026-12-17 10:01:00")
            .unwrap();
        let text = std::fs::read_to_string(&csv).unwrap();
        let rows = past(&csv);
        let aside = dir.join("results-before-2026-12-17-10-00-00.csv").exists();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(text.starts_with(HEADER), "{text}");
        assert!(aside);
        assert_eq!(rows.len(), 2);
        assert_eq!((rows[1].label.as_str(), rows[1].save.as_str(), rows[1].average), ("build b", "save x", 31.5));
        assert_eq!(HEADER.split(';').count(), 16);
    }
}
