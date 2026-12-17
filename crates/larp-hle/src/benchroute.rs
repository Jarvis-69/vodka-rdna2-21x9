//! The benchmark's flights (`modules::gameinput::bench`: F11 runs the route
//! Alt+F11 chose): the game's own script natives take the player along a
//! fixed way, so a run sees the same places whatever the save it starts
//! from, and F12 records a road for the `autoroute` flight.
//!
//! Ported from VIctory-xmem (`crates/victory-loader/src/bench_route.rs` and
//! `crates/victory-core/src/bench.rs`, GPL-3.0, lobomfz/VIctory-xmem, as kept
//! in Guernica4u/GTA6-PC-Port-Archive), which follows ViceHook (MIT): the
//! natives called through their handlers at their offsets in build 1.0.2.1,
//! each checked to be the native expected; the hook in front of
//! PLAYER_PED_ID's handler that steps the flight once a game frame in one
//! game script thread; the guard that catches a fault in the game's code; the
//! car made with the game's asynchronous create native; and the `downtown`
//! flight, its square, speed, height and camera sweep unchanged so that its
//! figures compare with VIctory-xmem's. Ours: the `autoroute` flight along a
//! recorded road (vodka issue #2832's elevated highway, at 19:00), the
//! recording, a flight started and stopped by the benchmark, and the player
//! put back where F11 found them afterwards.
//!
//! The game's scripts call natives through handlers `void(NativeContext*)`,
//! arguments and results in 8-byte cells (an entity or a vector takes two).
//! A handler opens with `cmp dword [rcx+10h], 0` (the argument count) and a
//! `js` to a cold block that writes the native's 64-bit id with `mov r64,
//! imm64`: that id must be the one asked for, or nothing is hooked.
//!
//! The flight runs on the game's script update path: PLAYER_PED_ID's handler
//! is hooked, as nearly every game script calls it every frame. While the
//! benchmark asks for something, once per game frame (GET_FRAME_COUNT
//! changes) and always in the same game script thread (GET_ID_OF_THIS_THREAD;
//! elected as the one that calls on the most frames, as many entity flags
//! belong to the script thread that set them), the driver takes one step.
//! Otherwise the hook only reads a flag. Every native call goes through a
//! guard with an exception handler of its own: a fault in the game's code
//! stops the flight with a log line.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use windows_sys::Win32::System::Diagnostics::Debug::{EXCEPTION_RECORD, FlushInstructionCache};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RESERVE, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READWRITE, PAGE_GUARD, PAGE_NOACCESS, VirtualAlloc,
    VirtualProtect, VirtualQuery,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

/// The build the offsets below are for (its BLAKE3, as `larp_game` names it).
const BUILD_1_0_2_1: &str = "b99f876b74d4a77f";

/// A native: its id and its handler's offset in 1.0.2.1.
#[derive(Clone, Copy)]
struct Native {
    name: &'static str,
    id: u64,
    rva: usize,
}

macro_rules! natives {
    ($($konst:ident = $name:literal, $id:literal, $rva:literal;)*) => {
        $(const $konst: Native = Native { name: $name, id: $id, rva: $rva };)*
        const ALL: &[Native] = &[$($konst),*];
    };
}

// VIctory-xmem's table, the drive's natives left out.
natives! {
    PLAYER_PED_ID = "PLAYER_PED_ID", 0x6471_F11F_F69D_8A77, 0x450_4480;
    GET_FRAME_COUNT = "GET_FRAME_COUNT", 0x030E_FF3E_8820_56A7, 0x3E8_5700;
    GET_ID_OF_THIS_THREAD = "GET_ID_OF_THIS_THREAD", 0x9410_969F_AAAD_A3CB, 0x446_8FF0;
    GET_ENTITY_COORDS = "GET_ENTITY_COORDS", 0x6C66_0BB2_5792_A0F9, 0x3C0_9D00;
    SET_ENTITY_COORDS_NO_OFFSET = "SET_ENTITY_COORDS_NO_OFFSET", 0x53E2_5C7A_DC65_CCAE, 0x3C1_36D0;
    SET_ENTITY_HEADING = "SET_ENTITY_HEADING", 0xBA3B_9AE4_30D4_63F9, 0x3C1_3B80;
    SET_ENTITY_INVINCIBLE = "SET_ENTITY_INVINCIBLE", 0x3BD9_0347_5A3C_78C9, 0x3C1_4370;
    SET_ENTITY_COLLISION = "SET_ENTITY_COLLISION", 0xF6BA_C473_0990_7DF6, 0x3C1_34D0;
    FREEZE_ENTITY_POSITION = "FREEZE_ENTITY_POSITION", 0x294E_68AB_8261_0485, 0x3C0_8A00;
    GET_GROUND_Z = "GET_GROUND_Z_AND_NORMAL_FOR_3D_COORD", 0x9CE6_1954_D5D6_3565, 0x3E8_5910;
    SET_CAM_RELATIVE = "_0x19A22EB794602C16 (camera heading, pitch)", 0x19A2_2EB7_9460_2C16, 0x3CD_0020;
    SET_PED_INTO_VEHICLE = "SET_PED_INTO_VEHICLE", 0x61E3_F9C2_08A4_F29D, 0x4BF_8EA0;
    CREATE_VEHICLE = "VI_CREATE_VEHICLE_ASYNC", 0xE964_9529_58DE_F7B3, 0x4A8_0260;
    SET_CLOCK_TIME = "SET_CLOCK_TIME", 0x04D2_1127_C5AD_3A60, 0x3CD_69A0;
    SET_WEATHER_TYPE = "SET_WEATHER_TYPE", 0x01F6_A4A5_A6E8_B0E5, 0x3E9_20D0;
    REQUEST_COLLISION_AT_COORD = "REQUEST_COLLISION_AT_COORD", 0x9D5F_CC36_F5C8_DF0E, 0x446_9E80;
    SET_MAX_WANTED_LEVEL = "SET_MAX_WANTED_LEVEL", 0x11DC_91E6_D75B_42D3, 0x3E9_0B70;
}

/// PLAYER_PED_ID's handler's first 14 bytes (`push rsi; push rdi; push rbx;
/// sub rsp, 30h; cmp dword [rcx+10h], 0; mov rsi, rcx`), position
/// independent, replaced by the jump to [`player_ped_id`].
const PLAYER_PED_ID_PROLOGUE: [u8; 14] = [0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x30, 0x83, 0x79, 0x10, 0x00, 0x48, 0x89, 0xce];

/// The title's frame counter (`u32`, `.data`), read to pass over repeated
/// PLAYER_PED_ID calls in a frame without calling a native.
const FRAME_NUMBER_RVA: usize = 0xa94_37ac;

/// Making the car (1.0.2.1): the strong handle helpers `(holder, object)`
/// and `(holder)`, the vehicle create task type (its record hash), the model
/// key of the Dinka Blista, and how long a create may take.
const PIN: usize = 0x381_A110;
const UNPIN: usize = 0x205_D410;
const VEHICLE_TASK: u64 = 0xB160_382E_3F59_FF92;
const BLISTA: u64 = 0x2C2A_ED8C_DC20_8C27;
const SPAWN_WAIT: Duration = Duration::from_secs(30);

/// The script thread election (frames), as ViceHook's.
const ELECT_FRAMES: i64 = 60;
const LOST_FRAMES: i64 = 90;
/// How high the player is held over a flight's start while its ground
/// streams in, lowered every [`HOLD_STEP`] while it has not.
const HOLD_Z: f32 = 300.0;
const HOLD_STEP: Duration = Duration::from_secs(5);
/// The longest a flight's start waits for its ground.
const GROUND_WAIT: Duration = Duration::from_secs(60);
/// The longest the player, put back, is held while the ground there loads.
const BACK_WAIT: Duration = Duration::from_secs(20);
/// The time constant of the flight's ground-follow smoothing, in seconds.
const GROUND_SMOOTH: f32 = 0.33;

/// The `downtown` flight (VIctory-xmem's): the square's corner (x, y), the
/// ground height the flight keeps over where the ground has not streamed in
/// yet, the side in metres, the speed in m/s and the height over the ground;
/// its first seconds left out of the figures and the seconds counted.
const DOWNTOWN_CORNER: (f32, f32) = (-2600.0, -1000.0);
const DOWNTOWN_GROUND: f32 = 5.0;
const DOWNTOWN_SIDE: f32 = 2400.0;
const DOWNTOWN_SPEED: f32 = 30.0;
const DOWNTOWN_UP: f32 = 40.0;
pub(crate) const DOWNTOWN_SKIPPED: f32 = 30.0;
pub(crate) const DOWNTOWN_COUNTED: f32 = 330.0;
/// The `autoroute` flight: held still at its start while the place streams
/// in, and the camera's pitch (looking along the road).
const ROAD_HOLD: f32 = 10.0;
const ROAD_PITCH: f32 = -0.05;
/// A recorded road keeps a point every this many metres.
const RECORD_STEP: f32 = 10.0;

/// The steps of [`next_hold_z`]: closer to sea level while the cold
/// collision has not streamed in (`300 -> 150 -> 80 -> 45` m).
fn next_hold_z(hold_z: f32) -> f32 {
    if hold_z > 160.0 {
        150.0
    } else if hold_z > 90.0 {
        80.0
    } else {
        45.0
    }
}

static BASE: AtomicUsize = AtomicUsize::new(0);
static SIZE: AtomicUsize = AtomicUsize::new(0);
static TRAMPOLINE: AtomicUsize = AtomicUsize::new(0);
/// The hook is in.
static HOOKED: AtomicBool = AtomicBool::new(false);
/// Why it is not, when it was tried.
static REFUSED: Mutex<Option<String>> = Mutex::new(None);
/// The benchmark asked for something: the hook steps the driver.
static ACTIVE: AtomicBool = AtomicBool::new(false);
/// The benchmark asked the driver to stop (and put the player back).
static STOP: AtomicBool = AtomicBool::new(false);
static TICKING: AtomicBool = AtomicBool::new(false);
static LAST_FRAME: AtomicI64 = AtomicI64::new(-1);
static LAST_FAST_FRAME: AtomicU32 = AtomicU32::new(u32::MAX);
static STATE: Mutex<Option<Driver>> = Mutex::new(None);
static STATUS: Mutex<Status> = Mutex::new(Status::Idle);
static RECORDED: Mutex<Option<Recorded>> = Mutex::new(None);
/// Where the last fault caught by the guard was.
static FAULT_AT: AtomicUsize = AtomicUsize::new(0);

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// ---------------------------------------------------------------------------
// What the benchmark sees
// ---------------------------------------------------------------------------

/// A flight: its way, how fast, at what hour.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Flight {
    /// The route's name in the results (`downtown`, `autoroute`).
    pub name: &'static str,
    pub way: Way,
    /// Metres a second.
    pub speed: f32,
    /// The game's hour (0 to 23) set at the start; the clock runs on.
    pub hour: i32,
    /// Seconds held still at the start before moving.
    pub hold: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Way {
    /// VIctory-xmem's `downtown` square, 40 m over the ground, the camera
    /// sweeping side to side.
    Square,
    /// Along a recorded road, `height` m over it, there and back: `passes`
    /// ways in all.
    Road { points: Vec<[f32; 3]>, height: f32, passes: u32 },
}

/// Where a flight is: the position (`z` none: over the ground, followed),
/// the heading (degrees), and the camera (heading relative to it, pitch).
#[derive(Clone, Copy, Debug, PartialEq)]
struct Pose {
    x: f32,
    y: f32,
    z: Option<f32>,
    heading: f32,
    look: f32,
    pitch: f32,
}

impl Flight {
    /// VIctory-xmem's flight over the city: noon, clear weather.
    pub(crate) fn downtown() -> Flight {
        Flight { name: "downtown", way: Way::Square, speed: DOWNTOWN_SPEED, hour: 12, hold: 0.0 }
    }

    /// Along a recorded road (at least two points).
    pub(crate) fn road(points: Vec<[f32; 3]>, speed: f32, height: f32, passes: u32, hour: i32) -> Flight {
        Flight { name: "autoroute", way: Way::Road { points, height, passes }, speed, hour, hold: ROAD_HOLD }
    }

    /// Seconds after the flight starts where the frames start to count and
    /// where the run ends.
    pub(crate) fn counted(&self) -> (f32, f32) {
        match &self.way {
            Way::Square => (DOWNTOWN_SKIPPED, DOWNTOWN_SKIPPED + DOWNTOWN_COUNTED),
            Way::Road { points, passes, .. } => {
                (self.hold, self.hold + length(points) * *passes as f32 / self.speed.max(1.0))
            }
        }
    }

    /// The start (x, y), its height where the way knows it, and the heading.
    fn start(&self) -> (f32, f32, Option<f32>, f32) {
        match &self.way {
            Way::Square => (DOWNTOWN_CORNER.0, DOWNTOWN_CORNER.1, None, 0.0),
            Way::Road { points, height, .. } => {
                let (p, q) = (points[0], points[1]);
                (p[0], p[1], Some(p[2] + height), heading((p[0], p[1]), (q[0], q[1])))
            }
        }
    }

    /// Where the player stands while the car is made: beside the square's
    /// corner, or a few metres back along the road.
    fn beside(&self) -> (f32, f32) {
        let (x, y, _, h) = self.start();
        match self.way {
            Way::Square => (x + 3.0, y),
            Way::Road { .. } => {
                let h = h.to_radians();
                (x + 4.0 * h.sin(), y - 4.0 * h.cos())
            }
        }
    }

    /// Where the flight is `t` seconds after it started; `None` once a road's
    /// passes are over.
    fn at(&self, t: f32) -> Option<Pose> {
        let moving = (t - self.hold).max(0.0);
        match &self.way {
            Way::Square => {
                let ((x, y), heading, _) = downtown_at(moving);
                Some(Pose { x, y, z: None, heading, look: downtown_sweep(moving), pitch: -0.15 })
            }
            Way::Road { points, height, passes } => {
                let total = length(points);
                let travelled = moving * self.speed;
                if total <= 0.0 || travelled >= total * *passes as f32 {
                    return None;
                }
                let pass = (travelled / total) as u32;
                let s = travelled - pass as f32 * total;
                let back = pass % 2 == 1;
                let (p, (dx, dy)) = along(points, if back { total - s } else { s });
                let (dx, dy) = if back { (-dx, -dy) } else { (dx, dy) };
                let heading = heading((0.0, 0.0), (dx, dy));
                Some(Pose { x: p[0], y: p[1], z: Some(p[2] + height), heading, look: 0.0, pitch: ROAD_PITCH })
            }
        }
    }
}

/// A road's length, along the ground.
pub(crate) fn length(points: &[[f32; 3]]) -> f32 {
    points.windows(2).map(|w| flat(w[0], w[1])).sum()
}

fn flat(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((b[0] - a[0]).powi(2) + (b[1] - a[1]).powi(2)).sqrt()
}

/// The point `s` metres along a road and the direction of its stretch there.
fn along(points: &[[f32; 3]], s: f32) -> ([f32; 3], (f32, f32)) {
    let mut left = s.max(0.0);
    for w in points.windows(2) {
        let d = flat(w[0], w[1]);
        if d <= 0.0 {
            continue;
        }
        let dir = ((w[1][0] - w[0][0]) / d, (w[1][1] - w[0][1]) / d);
        if left <= d {
            let f = left / d;
            let p = [0, 1, 2].map(|i| w[0][i] + (w[1][i] - w[0][i]) * f);
            return (p, dir);
        }
        left -= d;
    }
    let n = points.len();
    let (a, b) = (points[n.saturating_sub(2)], points[n - 1]);
    let d = flat(a, b).max(f32::EPSILON);
    (b, ((b[0] - a[0]) / d, (b[1] - a[1]) / d))
}

/// The game's heading (degrees, 0 north, counter-clockwise) of travel from
/// `from` to `to`.
fn heading(from: (f32, f32), to: (f32, f32)) -> f32 {
    (-(to.0 - from.0)).atan2(to.1 - from.1).to_degrees()
}

/// Where the `downtown` flight is `seconds` after it started: (x, y), the
/// heading, and the laps done. Corner, then +x, +y, back -x, -y.
fn downtown_at(seconds: f32) -> ((f32, f32), f32, u32) {
    let side = DOWNTOWN_SIDE;
    let corners = [(0.0, 0.0), (side, 0.0), (side, side), (0.0, side), (0.0, 0.0)];
    let travelled = seconds.max(0.0) * DOWNTOWN_SPEED;
    let d = travelled % (4.0 * side);
    let leg = ((d / side) as usize).min(3);
    let f = (d - leg as f32 * side) / side;
    let (a, b) = (corners[leg], corners[leg + 1]);
    let (x0, y0) = DOWNTOWN_CORNER;
    let at = (x0 + a.0 + (b.0 - a.0) * f, y0 + a.1 + (b.1 - a.1) * f);
    (at, heading(a, b), (travelled / (4.0 * side)) as u32)
}

/// The camera's sweep (radians, relative to the heading) `seconds` into the
/// flight: +-60 degrees over a 6 s period.
fn downtown_sweep(seconds: f32) -> f32 {
    (seconds * std::f32::consts::TAU / 6.0).sin() * 60f32.to_radians()
}

/// The flight's height over smoothed ground `ground` (none yet: the
/// reference height).
fn downtown_height(ground: Option<f32>) -> f32 {
    let floor = DOWNTOWN_GROUND + DOWNTOWN_UP;
    ground.map_or(floor, |g| floor.max(g + DOWNTOWN_UP))
}

/// What the benchmark asks of the driver.
pub(crate) enum Ask {
    Fly(Flight),
    /// The player's way, a point every [`RECORD_STEP`] metres, until
    /// [`stop`].
    Record,
}

/// How the driver stands, as the benchmark reads it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Status {
    Idle,
    /// Asked; what it waits for.
    Preparing(&'static str),
    /// The flight has started (held at its start, then moving) since then.
    Flying(Instant),
    /// The flight's way is over (a road's passes): held where it ended.
    Done,
    Recording { points: usize, metres: f32 },
    Failed(String),
}

/// A road recorded with F12: its points and the seconds it took.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Recorded {
    pub points: Vec<[f32; 3]>,
    pub seconds: f32,
}

/// Whether the flights can run: the hook is in; else why not.
pub(crate) fn available() -> Result<(), String> {
    if HOOKED.load(Ordering::Acquire) {
        return Ok(());
    }
    Err(locked(&REFUSED).clone().unwrap_or_else(|| "the flights' hook is not in".to_owned()))
}

/// Starts what `ask` asks; refused while the last one is still undone.
pub(crate) fn ask(ask: Ask) -> Result<(), String> {
    available()?;
    let mut state = locked(&STATE);
    if let Some(driver) = state.as_ref()
        && (driver.changed || !STOP.load(Ordering::Relaxed))
    {
        return Err("the last flight is still being undone, try again in a few seconds".to_owned());
    }
    if matches!(ask, Ask::Record) {
        *locked(&RECORDED) = None;
    }
    STOP.store(false, Ordering::Relaxed);
    *locked(&STATUS) = Status::Preparing("the game's script thread");
    *state = Some(Driver::new(ask));
    ACTIVE.store(true, Ordering::Release);
    Ok(())
}

/// Asks the driver to stop: a flight puts the player back, a recording
/// leaves its road for [`take_recorded`].
pub(crate) fn stop() {
    if ACTIVE.load(Ordering::Acquire) {
        STOP.store(true, Ordering::Relaxed);
    }
}

pub(crate) fn status() -> Status {
    locked(&STATUS).clone()
}

/// The road the last recording left, once it has stopped.
pub(crate) fn take_recorded() -> Option<Recorded> {
    locked(&RECORDED).take()
}

fn set_status(status: Status) {
    *locked(&STATUS) = status;
}

// ---------------------------------------------------------------------------
// Calling the game
// ---------------------------------------------------------------------------

/// Clears [`TICKING`] on every exit, including a Rust unwind out of the hook.
struct Ticking;

impl Drop for Ticking {
    fn drop(&mut self) {
        TICKING.store(false, Ordering::Release);
    }
}

// The guard: `larp_route_guard(f, a, b, out)` calls `f(a, b)`, stores its rax
// in `*out` and returns 0; an exception in `f` that nothing below handles
// reaches `larp_route_except`, which unwinds to the landing with the
// exception code in eax (what `__try`/`__except` does in C).
std::arch::global_asm!(
    ".globl larp_route_guard",
    ".globl larp_route_landing",
    ".def larp_route_guard",
    ".scl 2",
    ".type 32",
    ".endef",
    ".seh_proc larp_route_guard",
    "larp_route_guard:",
    "push rbx",
    ".seh_pushreg rbx",
    "sub rsp, 32",
    ".seh_stackalloc 32",
    ".seh_endprologue",
    ".seh_handler larp_route_except, @except",
    "mov rbx, r9",
    "mov rax, rcx",
    "mov rcx, rdx",
    "mov rdx, r8",
    "call rax",
    "mov qword ptr [rbx], rax",
    "xor eax, eax",
    "larp_route_landing:",
    "add rsp, 32",
    "pop rbx",
    "ret",
    ".seh_endproc",
);

unsafe extern "system" {
    fn larp_route_guard(f: usize, a: usize, b: usize, out: *mut u64) -> u32;
    fn larp_route_landing();
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn RtlUnwindEx(
        target_frame: *const c_void,
        target_ip: *const c_void,
        record: *const EXCEPTION_RECORD,
        return_value: *const c_void,
        context: *const c_void,
        history: *const c_void,
    );
}

/// The guard's exception handler (an x64 language handler).
#[unsafe(no_mangle)]
unsafe extern "system" fn larp_route_except(
    record: *mut EXCEPTION_RECORD,
    frame: *mut c_void,
    context: *mut c_void,
    _dispatcher: *mut c_void,
) -> i32 {
    // EXCEPTION_UNWINDING | EXCEPTION_EXIT_UNWIND | EXCEPTION_TARGET_UNWIND
    // | EXCEPTION_COLLIDED_UNWIND: an unwind passing through, not ours to take.
    const UNWIND: u32 = 0x66;
    // SAFETY: the system passes the exception being dispatched.
    let (flags, code, at) =
        unsafe { ((*record).ExceptionFlags, (*record).ExceptionCode as u32, (*record).ExceptionAddress as usize) };
    if flags & UNWIND != 0 {
        return 1; // ExceptionContinueSearch
    }
    FAULT_AT.store(at, Ordering::Relaxed);
    // SAFETY: unwinds to the guard's own frame (`frame` is its establisher
    // frame) and resumes at its landing with the code as its result, as
    // `__C_specific_handler` does for `__except`. Does not return.
    unsafe {
        RtlUnwindEx(
            frame,
            larp_route_landing as *const c_void,
            record,
            code as usize as *const c_void,
            context,
            std::ptr::null(),
        );
    }
    1
}

/// A fault in a guarded call: the exception code.
#[derive(Clone, Copy, Debug)]
struct Fault(u32);

/// Calls `f(a, b)` under the guard.
///
/// # Safety
/// `f` is a function taking two integer arguments, callable here.
unsafe fn guarded(f: usize, a: usize, b: usize) -> Result<u64, Fault> {
    let mut out = 0u64;
    // SAFETY: forwarded from the caller; `out` lives across the call.
    match unsafe { larp_route_guard(f, a, b, &mut out) } {
        0 => Ok(out),
        code => Err(Fault(code)),
    }
}

/// What a native handler is given.
#[repr(C)]
struct NativeContext {
    args: *mut u64,
    ret: *mut u64,
    argc: i32,
    retc: i32,
}

/// The id the handler at `at` writes in its cold block, if it has the
/// usual shape.
///
/// # Safety
/// `at` and the 0x50 bytes after it are mapped code in the image of `size`
/// bytes at `base`; its cold block is checked separately before it is read.
unsafe fn handler_id(base: usize, size: usize, at: usize) -> Option<u64> {
    let image_end = base.checked_add(size)?;
    if at < base || at.checked_add(0x50)? > image_end {
        return None;
    }
    // SAFETY: as the caller promises, and checked above.
    let code = unsafe { std::slice::from_raw_parts(at as *const u8, 0x50) };
    let o = code.windows(4).position(|w| w == [0x83, 0x79, 0x10, 0x00])?;
    let mut cold = None;
    for k in o + 4..(o + 16).min(code.len() - 6) {
        if code[k] == 0x78 {
            cold = Some(at as isize + k as isize + 2 + code[k + 1] as i8 as isize);
            break;
        }
        if code[k] == 0x0f && code[k + 1] == 0x88 {
            let rel = i32::from_le_bytes([code[k + 2], code[k + 3], code[k + 4], code[k + 5]]);
            cold = Some(at as isize + k as isize + 6 + rel as isize);
            break;
        }
    }
    let cold = cold? as usize;
    if cold < base || cold.checked_add(24)? > image_end {
        return None;
    }
    let mut block = [0u8; 24];
    if !read_bytes(cold as u64, &mut block) {
        return None;
    }
    (0..14).find(|&k| matches!(block[k], 0x48 | 0x49) && (0xb8..=0xbf).contains(&block[k + 1])).map(|k| {
        let mut id = [0u8; 8];
        id.copy_from_slice(&block[k + 2..k + 10]);
        u64::from_le_bytes(id)
    })
}

/// Calls a native: `args` its cells; the first result cells back.
fn call(n: Native, args: &[u64]) -> Step<[u64; 4]> {
    let handler =
        if n.id == PLAYER_PED_ID.id { TRAMPOLINE.load(Ordering::Relaxed) } else { BASE.load(Ordering::Relaxed) + n.rva };
    let mut cells = [0u64; 32];
    cells[..args.len()].copy_from_slice(args);
    let mut ret = [0u64; 16];
    let mut ctx = NativeContext { args: cells.as_mut_ptr(), ret: ret.as_mut_ptr(), argc: args.len() as i32, retc: 4 };
    // SAFETY: a handler checked at install to be this native's; the context
    // and its cells live across the call.
    unsafe { guarded(handler, &mut ctx as *mut NativeContext as usize, 0) }.map_err(|f| RouteError::Fault(n.name, f))?;
    Ok([ret[0], ret[1], ret[2], ret[3]])
}

/// Why a flight stops.
#[derive(Debug)]
enum RouteError {
    Fault(&'static str, Fault),
    Failed(String),
}

impl std::fmt::Display for RouteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RouteError::Fault(name, Fault(code)) => {
                write!(f, "{name} faulted (exception {code:#010x} at {:#x})", FAULT_AT.load(Ordering::Relaxed))
            }
            RouteError::Failed(why) => f.write_str(why),
        }
    }
}

type Step<T> = Result<T, RouteError>;

/// A script entity reference (two cells); all zero is none.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
struct Entity([u64; 2]);

impl Entity {
    fn valid(self) -> bool {
        self.0 != [0, 0]
    }
}

fn f(v: f32) -> u64 {
    u64::from(v.to_bits())
}

fn int(v: i32) -> u64 {
    u64::from(v as u32)
}

fn flag(v: bool) -> u64 {
    u64::from(v)
}

/// A vector: x and y in the first cell, z in the second.
fn vector(x: f32, y: f32, z: f32) -> [u64; 2] {
    [f(x) | f(y) << 32, f(z)]
}

/// The game's one-at-a-time hash of a lower-case name.
const fn joaat(name: &[u8]) -> u32 {
    let mut h = 0u32;
    let mut i = 0;
    while i < name.len() {
        h = h.wrapping_add(name[i].to_ascii_lowercase() as u32);
        h = h.wrapping_add(h << 10);
        h ^= h >> 6;
        i += 1;
    }
    h = h.wrapping_add(h << 3);
    h ^= h >> 11;
    h.wrapping_add(h << 15)
}

fn player() -> Step<Entity> {
    let r = call(PLAYER_PED_ID, &[])?;
    Ok(Entity([r[0], r[1]]))
}

fn coords(e: Entity) -> Step<(f32, f32, f32)> {
    let r = call(GET_ENTITY_COORDS, &[e.0[0], e.0[1], 0])?;
    Ok((f32::from_bits(r[0] as u32), f32::from_bits((r[0] >> 32) as u32), f32::from_bits(r[1] as u32)))
}

/// The ground's height under (x, y), once it has streamed in.
fn ground_z(x: f32, y: f32) -> Step<Option<f32>> {
    let mut z = 0f32;
    let mut normal = [0f32; 4];
    let v = vector(x, y, 1000.0);
    // The native writes through plain pointers (float*, vector*).
    let r = call(GET_GROUND_Z, &[v[0], v[1], &mut z as *mut f32 as u64, normal.as_mut_ptr() as u64])?;
    Ok((r[0] & 0xff != 0).then_some(z))
}

fn set_invincible(e: Entity, on: bool) -> Step<()> {
    call(SET_ENTITY_INVINCIBLE, &[e.0[0], e.0[1], flag(on)]).map(drop)
}

fn freeze(e: Entity, on: bool) -> Step<()> {
    call(FREEZE_ENTITY_POSITION, &[e.0[0], e.0[1], flag(on)]).map(drop)
}

fn collision(e: Entity, on: bool) -> Step<()> {
    call(SET_ENTITY_COLLISION, &[e.0[0], e.0[1], flag(on), flag(on), flag(on)]).map(drop)
}

fn teleport(e: Entity, x: f32, y: f32, z: f32) -> Step<()> {
    let v = vector(x, y, z);
    // The no-offset form is the one the flight moves with.
    call(SET_ENTITY_COORDS_NO_OFFSET, &[e.0[0], e.0[1], v[0], v[1], 0, 0, 0, f(0.0)]).map(drop)
}

fn seat(ped: Entity, vehicle: Entity) -> Step<()> {
    call(SET_PED_INTO_VEHICLE, &[ped.0[0], ped.0[1], vehicle.0[0], vehicle.0[1], int(-1)]).map(drop)
}

/// The flight's hour and clear (`sunny`) weather held, for the same light
/// every run, and no police: a chase would make every run different.
/// `PAUSE_CLOCK` is left alone: it can hang the title.
fn fix_time_and_weather(hour: i32) -> Step<()> {
    call(SET_CLOCK_TIME, &[int(hour), int(0), int(0), flag(false)])?;
    // instant, and held until CLEAR_WEATHER_TYPE_PERSIST
    call(
        SET_WEATHER_TYPE,
        &[u64::from(joaat(b"sunny")), flag(true), flag(true), flag(false), f(0.0), flag(false), flag(false)],
    )?;
    call(SET_MAX_WANTED_LEVEL, &[int(0)])?;
    tracing::info!("bench flights: time {hour}:00, weather sunny (held), no wanted level");
    Ok(())
}

// ---------------------------------------------------------------------------
// Making the car
// ---------------------------------------------------------------------------

/// Whether `len` bytes at `at` are committed, readable memory.
fn readable(at: u64, len: usize) -> bool {
    if at < 0x10000 || at.checked_add(len as u64).is_none() {
        return false;
    }
    let mut page = at & !0xfff;
    while page < at + len as u64 {
        // SAFETY: a plain struct, all zero is valid.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a query about an address; `info` is ours.
        let got = unsafe { VirtualQuery(page as *const _, &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) };
        if got == 0
            || info.State != MEM_COMMIT
            || info.Protect & (PAGE_GUARD | PAGE_NOACCESS) != 0
            || info.Protect & 0xee == 0
        {
            return false;
        }
        page += 0x1000;
    }
    true
}

/// A value of the game's memory, if readable.
fn read<T: Copy>(at: u64) -> Option<T> {
    // SAFETY: committed and readable (checked just before).
    readable(at, size_of::<T>()).then(|| unsafe { (at as *const T).read_unaligned() })
}

fn read_bytes(at: u64, out: &mut [u8]) -> bool {
    if !readable(at, out.len()) {
        return false;
    }
    // SAFETY: committed and readable (checked just before).
    unsafe { std::ptr::copy_nonoverlapping(at as *const u8, out.as_mut_ptr(), out.len()) };
    true
}

/// The slot of the TLS array holding the game's per-thread block (-1 before
/// it is found).
static TLS_SLOT: AtomicI64 = AtomicI64::new(-1);

fn tls_array() -> u64 {
    let array: u64;
    // SAFETY: reads this thread's TLS array pointer from its TEB.
    unsafe { std::arch::asm!("mov {}, gs:[0x58]", out(reg) array, options(nostack, readonly)) };
    array
}

/// The game's TLS block of this thread: the slot whose block holds, at
/// +0x1478, a script context with its vtable in the game image (and one at
/// +0x1470), as ViceHook finds it. The title's own TLS index first (the
/// loader maps the title as a DLL: not index 0).
fn game_block() -> Option<u64> {
    let array = tls_array();
    let slot = TLS_SLOT.load(Ordering::Relaxed);
    if slot >= 0 {
        return read::<u64>(array + slot as u64 * 8).filter(|b| *b != 0);
    }
    let base = BASE.load(Ordering::Relaxed) as u64;
    let size = SIZE.load(Ordering::Relaxed) as u64;
    let title = larp_loader::title_tls_index().map(u64::from);
    for slot in title.into_iter().chain(0..64u64) {
        let Some(block) = read::<u64>(array + slot * 8).filter(|b| *b != 0) else {
            continue;
        };
        let context = read::<u64>(block + 0x1478).filter(|c| *c != 0);
        let vtable = context.and_then(read::<u64>);
        let other = read::<u64>(block + 0x1470).filter(|c| *c != 0);
        if vtable.is_some_and(|v| v >= base && v < base + size) && other.is_some() {
            TLS_SLOT.store(slot as i64, Ordering::Relaxed);
            tracing::info!(slot, "bench flights: the game's TLS block found");
            return Some(block);
        }
    }
    None
}

/// The calling script program: `[block + 0x1478]->vtbl[4]()`.
fn current_program() -> Step<u64> {
    let fail = || RouteError::Failed("no script program on this thread".into());
    let block = game_block().ok_or_else(fail)?;
    let context = read::<u64>(block + 0x1478).filter(|c| *c != 0).ok_or_else(fail)?;
    let get = read::<u64>(context).and_then(|vt| read::<u64>(vt + 4 * 8)).ok_or_else(fail)?;
    // SAFETY: the context's own method, called with it, as the game's task
    // builder does.
    unsafe { guarded(get as usize, context as usize, 0) }.map_err(|f| RouteError::Fault("the script context", f))
}

/// The calling program's token for a task type: its type ranges are 24-byte
/// entries {module, ?, first token, end} at program +0x148 (count at
/// +0x144); a module's 136-byte type records are at [module + 0x30], the
/// type's hash at +0x10 of each.
fn token_for(type_hash: u64) -> Step<u32> {
    let program = current_program()?;
    let none = || RouteError::Failed("no vehicle task type in this script program".into());
    let table = read::<u64>(program + 0x148).ok_or_else(none)?;
    let count = read::<u32>(program + 0x144).ok_or_else(none)?;
    let mut records = vec![0u8; 136 * 4096];
    for i in 0..count.min(64) {
        let entry = table + u64::from(i) * 24;
        let (Some(module), Some(first), Some(end)) = (read::<u64>(entry), read::<u32>(entry + 16), read::<u32>(entry + 20))
        else {
            continue;
        };
        let Some(recs) = read::<u64>(module + 0x30) else {
            continue;
        };
        let mut at = first;
        while at < end {
            let n = (end - at).min(4096);
            let buf = &mut records[..n as usize * 136];
            if !read_bytes(recs + u64::from(at - first) * 136, buf) {
                break;
            }
            if let Some(k) = buf.chunks_exact(136).position(|r| r[0x10..0x18] == type_hash.to_le_bytes()) {
                return Ok(at + k as u32);
            }
            at += n;
        }
    }
    Err(none())
}

/// Where a strong handle points now (the GC moves objects): [block +
/// 0x1470] -> [+0x1610] + slot * [+0x161C], each slot `object | 1 << 56`.
fn resolve_strong(handle: u32) -> Option<u64> {
    let context = read::<u64>(game_block()? + 0x1470)?;
    let slots = read::<u64>(context + 0x1610)?;
    let stride = read::<u32>(context + 0x161c)?;
    let v = read::<u64>(slots + u64::from((handle >> 4) & 0xff_ffff) * u64::from(stride))?;
    Some(v & 0x00ff_ffff_ffff_ffff)
}

/// A car being made: the create task, held strongly.
struct Spawning {
    /// The strong handle, if it is still ours to release.
    holder: Option<Box<[u64; 4]>>,
    since: Instant,
    /// The strong handle was released (or the task never got one).
    released: bool,
}

impl Drop for Spawning {
    fn drop(&mut self) {
        // A task still running stays held: releasing it corrupts the heap,
        // and the helper may still refer to the holder, so both are kept (a
        // small leak) rather than the box freed.
        if !self.released
            && let Some(holder) = self.holder.take()
        {
            std::mem::forget(holder);
        }
    }
}

/// Starts making a Blista at (x, y, z) facing `heading`.
fn spawn_blista(x: f32, y: f32, z: f32, heading: f32) -> Step<Spawning> {
    let token = token_for(VEHICLE_TASK)?;
    // The 96-byte block as the game's own calls fill it: model at +0x00, no
    // setup (-1) at +0x1C, position at +0x20, heading at +0x30, flags
    // 0x10100 at +0x38, -1.0f at +0x54; then the cancel token (0) and the
    // type token.
    let p = vector(x, y, z);
    let mut cells = [0u64; 14];
    cells[0] = BLISTA;
    cells[3] = 0xffff_ffff << 32;
    cells[4] = p[0];
    cells[5] = p[1];
    cells[6] = f(heading);
    cells[7] = 0x10100;
    cells[10] = 0xbf80_0000_0000_0000;
    cells[13] = u64::from(token);
    let task = call(CREATE_VEHICLE, &cells)?[0];
    let mut holder = Box::new([0u64; 4]);
    if !readable(task, 0x40) {
        return Err(RouteError::Failed("the vehicle create native gave no task".into()));
    }
    let base = BASE.load(Ordering::Relaxed);
    // SAFETY: the game's strong-handle helper, with a holder of ours and the
    // task the create native returned.
    if let Err(f) = unsafe { guarded(base + PIN, holder.as_mut_ptr() as usize, task as usize) } {
        // The helper may have written a handle before it faulted: the holder
        // stays, rather than free memory the game might still mean.
        std::mem::forget(holder);
        return Err(RouteError::Fault("holding the create task", f));
    }
    if holder[0] as u32 == 0 {
        return Err(RouteError::Failed("the vehicle create task could not be held".into()));
    }
    Ok(Spawning { holder: Some(holder), since: Instant::now(), released: false })
}

impl Spawning {
    /// The car, once made. Task layout: status byte +0x12 (5 done), +0x20
    /// error (0 when none), +0x28 the entity reference.
    fn poll(&mut self) -> Step<Option<Entity>> {
        let mut q = [0u64; 8];
        let done = self.holder.as_ref().and_then(|holder| resolve_strong(holder[0] as u32)).is_some_and(|at| {
            // SAFETY: plain bytes; the array is ours.
            let bytes = unsafe { std::slice::from_raw_parts_mut(q.as_mut_ptr().cast::<u8>(), 64) };
            read_bytes(at, bytes) && (q[2] >> 16) & 0xff == 5
        });
        if !done {
            if self.since.elapsed() > SPAWN_WAIT {
                return Err(RouteError::Failed(format!("the car was not made in {} s", SPAWN_WAIT.as_secs())));
            }
            return Ok(None);
        }
        let base = BASE.load(Ordering::Relaxed);
        let Some(holder) = self.holder.as_mut() else {
            return Err(RouteError::Failed("the vehicle create task lost its holder".into()));
        };
        // SAFETY: the game's release helper, with our holder; only once the
        // task is done (an early release corrupted the heap).
        unsafe { guarded(base + UNPIN, holder.as_mut_ptr() as usize, 0) }
            .map_err(|f| RouteError::Fault("releasing the create task", f))?;
        self.released = true;
        if q[4] != 0 {
            return Err(RouteError::Failed("the game refused the car".into()));
        }
        let vehicle = Entity([q[5], q[6]]);
        if !vehicle.valid() {
            return Err(RouteError::Failed("the vehicle create gave none".into()));
        }
        Ok(Some(vehicle))
    }
}

// ---------------------------------------------------------------------------
// The driver
// ---------------------------------------------------------------------------

enum Phase {
    Begin,
    /// The player held over the start until the ground loads (`(since,
    /// last_step, hold_z)`).
    Ground(Instant, Instant, f32),
    /// The car being made at the start.
    Spawn(Spawning),
    Fly(Moving),
    /// The player put back where F11 found them, held until the ground
    /// there loads.
    Back(Instant),
    Record(Recording),
    Over,
}

struct Moving {
    flight: Flight,
    mover: Entity,
    start: Instant,
    /// The last frame's time, for the ground-follow smoothing.
    last: Instant,
    /// The smoothed ground height (none until first found).
    ground: Option<f32>,
    laps: u32,
}

#[derive(Default)]
struct Recording {
    points: Vec<[f32; 3]>,
    metres: f32,
    first: Option<Instant>,
    last: Option<Instant>,
}

impl Recording {
    /// Keeps `p` if it is [`RECORD_STEP`] metres from the last point kept.
    fn add(&mut self, p: [f32; 3], now: Instant) {
        match self.points.last() {
            Some(&last) if flat(last, p) < RECORD_STEP => {}
            last => {
                self.metres += last.map_or(0.0, |&l| flat(l, p));
                self.points.push(p);
                self.first.get_or_insert(now);
                self.last = Some(now);
            }
        }
    }

    fn done(self) -> Recorded {
        let seconds = match (self.first, self.last) {
            (Some(a), Some(b)) => b.duration_since(a).as_secs_f32(),
            _ => 0.0,
        };
        Recorded { points: self.points, seconds }
    }
}

struct Driver {
    ask: Ask,
    phase: Phase,
    /// The elected game script thread, and the frame it was last seen.
    chosen: Option<(i64, i64)>,
    election: Option<(i64, Vec<(i64, i64, i64)>)>,
    /// Whether a script thread can make the car (its program has the task
    /// type), by thread id.
    qualified: HashMap<i64, bool>,
    /// The elected thread ended once the world was changed.
    thread_lost: bool,
    /// The world was changed (time, weather, the player moved): the player
    /// is put back at the end.
    changed: bool,
    /// Where F11 found the player.
    home: Option<(f32, f32, f32)>,
    /// The car, once made.
    mover: Option<Entity>,
}

impl Driver {
    fn new(ask: Ask) -> Driver {
        Driver {
            ask,
            phase: Phase::Begin,
            chosen: None,
            election: None,
            qualified: HashMap::new(),
            thread_lost: false,
            changed: false,
            home: None,
            mover: None,
        }
    }

    fn flight(&self) -> Step<Flight> {
        match &self.ask {
            Ask::Fly(flight) => Ok(flight.clone()),
            Ask::Record => Err(RouteError::Failed("no flight asked".into())),
        }
    }

    /// Whether `thread` is the one to step in, at `frame` (ViceHook's
    /// election: the eligible thread calling on the most of 60 frames).
    fn elected(&mut self, frame: i64, thread: i64, eligible: bool) -> bool {
        if let Some((id, seen)) = self.chosen {
            if thread == id {
                self.chosen = Some((id, frame));
                return true;
            }
            if frame - seen < LOST_FRAMES {
                return false;
            }
            if self.changed {
                self.thread_lost = true;
                return false;
            }
            tracing::info!(thread = id, "bench flights: the game script thread stopped; electing another");
            self.chosen = None;
        }
        if !eligible {
            return false;
        }
        let (start, seen) = self.election.get_or_insert_with(|| (frame, Vec::new()));
        match seen.iter_mut().find(|s| s.0 == thread) {
            Some(s) if s.2 != frame => {
                s.1 += 1;
                s.2 = frame;
            }
            Some(_) => {}
            None => seen.push((thread, 1, frame)),
        }
        if frame - *start < ELECT_FRAMES {
            return false;
        }
        let best = seen.iter().max_by(|x, y| x.1.cmp(&y.1).then(y.0.cmp(&x.0))).map(|s| (s.0, s.1));
        let (span, threads) = (frame - *start, seen.len());
        self.election = None;
        let Some((id, frames)) = best else {
            return false;
        };
        self.chosen = Some((id, frame));
        tracing::info!(thread = id, frames, of = span, threads, "bench flights: runs in this game script thread");
        id == thread
    }

    fn step(&mut self) -> Step<()> {
        let stop = STOP.load(Ordering::Relaxed);
        let phase = std::mem::replace(&mut self.phase, Phase::Over);
        self.phase = match phase {
            Phase::Begin => match self.ask {
                Ask::Record => {
                    set_status(Status::Recording { points: 0, metres: 0.0 });
                    tracing::info!("bench flights: recording the player's way");
                    Phase::Record(Recording::default())
                }
                Ask::Fly(_) if stop => Phase::Over,
                Ask::Fly(_) => self.setup()?,
            },
            Phase::Record(r) if stop => {
                tracing::info!(points = r.points.len(), metres = r.metres, "bench flights: recording stopped");
                *locked(&RECORDED) = Some(r.done());
                Phase::Over
            }
            Phase::Record(mut r) => {
                // (No player while the world loads: nothing kept.)
                let me = player()?;
                if me.valid() {
                    let (x, y, z) = coords(me)?;
                    r.add([x, y, z], Instant::now());
                    set_status(Status::Recording { points: r.points.len(), metres: r.metres });
                }
                Phase::Record(r)
            }
            Phase::Ground(..) | Phase::Spawn(_) | Phase::Fly(_) if stop => self.back()?,
            Phase::Ground(since, stepped, hold_z) => self.ground(since, stepped, hold_z)?,
            Phase::Spawn(mut spawning) => match spawning.poll()? {
                None => Phase::Spawn(spawning),
                Some(car) => {
                    seat(player()?, car)?;
                    self.mover = Some(car);
                    let moving = start_moving(car, self.flight()?)?;
                    set_status(Status::Flying(moving.start));
                    Phase::Fly(moving)
                }
            },
            Phase::Fly(mut moving) => {
                if !moving.step()? {
                    set_status(Status::Done);
                }
                Phase::Fly(moving)
            }
            Phase::Back(since) => self.home_loaded(since)?,
            Phase::Over => Phase::Over,
        };
        Ok(())
    }

    fn setup(&mut self) -> Step<Phase> {
        let flight = self.flight()?;
        let me = player()?;
        if !me.valid() {
            return Err(RouteError::Failed("the player is not in the world".into()));
        }
        self.home = coords(me).ok();
        self.changed = true;
        fix_time_and_weather(flight.hour)?;
        set_invincible(me, true)?;
        let (x, y, _, _) = flight.start();
        // Held over the start while the place streams in; the collision is
        // asked for each frame until the ground is found.
        freeze(me, true)?;
        teleport(me, x, y, HOLD_Z)?;
        tracing::info!(
            flight = flight.name,
            "bench flights: waiting for the ground at ({x:.0}, {y:.0}) to load (the player was at {:?})",
            self.home
        );
        set_status(Status::Preparing("the place loads"));
        let now = Instant::now();
        Ok(Phase::Ground(now, now, HOLD_Z))
    }

    fn ground(&mut self, since: Instant, mut stepped: Instant, mut hold_z: f32) -> Step<Phase> {
        let flight = self.flight()?;
        let (x, y, known_z, heading) = flight.start();
        let v = vector(x, y, known_z.unwrap_or((hold_z - 100.0).max(DOWNTOWN_GROUND)));
        call(REQUEST_COLLISION_AT_COORD, &[v[0], v[1]])?;
        match ground_z(x, y)? {
            Some(g) => {
                let z = known_z.unwrap_or(g);
                tracing::info!(
                    "bench flights: ground loaded at ({x:.0}, {y:.0}, z={g:.1}) from {hold_z:.0} m after {:.1} s",
                    since.elapsed().as_secs_f32()
                );
                // The player beside the start, the car on it.
                let me = player()?;
                let (px, py) = flight.beside();
                teleport(me, px, py, z + 1.0)?;
                freeze(me, false)?;
                set_status(Status::Preparing("the car is made"));
                Ok(Phase::Spawn(spawn_blista(x, y, z + 0.5, heading)?))
            }
            None if since.elapsed() > GROUND_WAIT => Err(RouteError::Failed(format!(
                "the ground at the start did not load in {} s",
                GROUND_WAIT.as_secs()
            ))),
            None => {
                if stepped.elapsed() >= HOLD_STEP {
                    let next = next_hold_z(hold_z);
                    tracing::info!(
                        "bench flights: ground not loaded after {:.0} s; held lower, {hold_z:.0} -> {next:.0} m",
                        since.elapsed().as_secs_f32()
                    );
                    if (next - hold_z).abs() > 1.0 {
                        hold_z = next;
                        let me = player()?;
                        freeze(me, true)?;
                        teleport(me, x, y, hold_z)?;
                    }
                    stepped = Instant::now();
                }
                Ok(Phase::Ground(since, stepped, hold_z))
            }
        }
    }

    /// The flight over: the player (in the car, if made) put back where F11
    /// found them, held there until the ground loads.
    fn back(&mut self) -> Step<Phase> {
        if !self.changed {
            return Ok(Phase::Over);
        }
        let target = match self.mover {
            Some(car) => car,
            None => player()?,
        };
        let Some((x, y, z)) = self.home else {
            self.release();
            return Ok(Phase::Over);
        };
        freeze(target, true)?;
        teleport(target, x, y, z + 1.0)?;
        Ok(Phase::Back(Instant::now()))
    }

    fn home_loaded(&mut self, since: Instant) -> Step<Phase> {
        if let Some((x, y, z)) = self.home {
            let v = vector(x, y, z);
            call(REQUEST_COLLISION_AT_COORD, &[v[0], v[1]])?;
            if ground_z(x, y)?.is_none() && since.elapsed() < BACK_WAIT {
                return Ok(Phase::Back(since));
            }
        }
        self.release();
        tracing::info!("bench flights: the player is back");
        Ok(Phase::Over)
    }

    /// The player and the car given back to the game: collision on, not
    /// frozen, not invincible. Errors are left: the game may be in a bad
    /// state already.
    fn release(&mut self) {
        let me = player().ok().filter(|e| e.valid());
        for e in [self.mover, me].into_iter().flatten().filter(|e| e.valid()) {
            let _ = collision(e, true);
            let _ = freeze(e, false);
            let _ = set_invincible(e, false);
        }
        self.changed = false;
    }

    /// After a failure: the player put back at once, best effort.
    fn give_back_now(&mut self) {
        if !self.changed {
            return;
        }
        let target = self.mover.or_else(|| player().ok()).filter(|e| e.valid());
        if let (Some(target), Some((x, y, z))) = (target, self.home) {
            let _ = teleport(target, x, y, z + 1.0);
        }
        self.release();
    }
}

/// The flight's start: the car invincible, without collision and frozen in
/// place, then moved each frame.
fn start_moving(mover: Entity, flight: Flight) -> Step<Moving> {
    set_invincible(mover, true)?;
    call(SET_ENTITY_COLLISION, &[mover.0[0], mover.0[1], flag(false), flag(false), flag(false)])?;
    freeze(mover, true)?;
    let (x, y, _, _) = flight.start();
    tracing::info!(flight = flight.name, "bench flights: start at ({x:.0}, {y:.0}), {:.0} m/s", flight.speed);
    let now = Instant::now();
    Ok(Moving { flight, mover, start: now, last: now, ground: None, laps: 0 })
}

impl Moving {
    /// One frame of the flight, as ViceMenu's `flybench`; `false` once its
    /// way is over (the car stays where it ended).
    fn step(&mut self) -> Step<bool> {
        let now = Instant::now();
        let t = now.duration_since(self.start).as_secs_f32();
        let dt = now.duration_since(self.last).as_secs_f32();
        self.last = now;
        let Some(pose) = self.flight.at(t) else {
            return Ok(false);
        };
        let z = match pose.z {
            Some(z) => z,
            None => {
                // Over the ground, smoothed over time; the last height where
                // it has not streamed in yet.
                if let Some(g) = ground_z(pose.x, pose.y)? {
                    let alpha = 1.0 - (-dt / GROUND_SMOOTH).exp();
                    self.ground = Some(self.ground.map_or(g, |h| h + (g - h) * alpha));
                }
                downtown_height(self.ground)
            }
        };
        let e = self.mover;
        let p = vector(pose.x, pose.y, z);
        call(SET_ENTITY_COORDS_NO_OFFSET, &[e.0[0], e.0[1], p[0], p[1], 0, 0, 0, f(0.0)])?;
        call(SET_ENTITY_HEADING, &[e.0[0], e.0[1], f(pose.heading)])?;
        call(SET_CAM_RELATIVE, &[f(pose.look), f(pose.pitch)])?;
        if let Way::Square = self.flight.way {
            let laps = downtown_at((t - self.flight.hold).max(0.0)).2;
            if laps != self.laps {
                self.laps = laps;
                tracing::info!("bench flights: downtown: lap {laps} at {t:.0} s");
            }
        }
        Ok(true)
    }
}

// ---------------------------------------------------------------------------
// The tick
// ---------------------------------------------------------------------------

fn int_result(n: Native) -> Step<i64> {
    Ok(i64::from(call(n, &[])?[0] as u32 as i32))
}

fn fast_frame_number() -> Option<u32> {
    let base = BASE.load(Ordering::Relaxed);
    if base == 0 || FRAME_NUMBER_RVA + 4 > SIZE.load(Ordering::Relaxed) {
        return None;
    }
    // SAFETY: `base + FRAME_NUMBER_RVA` lies inside the mapped 1.0.2.1 `.data` section.
    Some(unsafe { ((base + FRAME_NUMBER_RVA) as *const u32).read_volatile() })
}

/// Once per game frame, in the elected script thread: one step of the
/// driver.
fn tick() {
    let fast_frame = fast_frame_number().filter(|&ff| ff != 0);
    if fast_frame.is_some_and(|ff| ff == LAST_FAST_FRAME.load(Ordering::Relaxed)) {
        return;
    }
    let mut state = locked(&STATE);
    let Some(driver) = state.as_mut() else {
        ACTIVE.store(false, Ordering::Release);
        return;
    };
    let frame = match int_result(GET_FRAME_COUNT) {
        Ok(f) => f,
        Err(e) => return fail(&mut state, &e),
    };
    if frame == LAST_FRAME.load(Ordering::Relaxed) {
        if let Some(ff) = fast_frame {
            LAST_FAST_FRAME.store(ff, Ordering::Relaxed);
        }
        return;
    }
    let thread = match int_result(GET_ID_OF_THIS_THREAD) {
        Ok(t) if t > 0 => t,
        Ok(_) => return,
        Err(e) => return fail(&mut state, &e),
    };
    let eligible = if driver.chosen.is_some_and(|(id, _)| id == thread) {
        true
    } else if let Some(&ok) = driver.qualified.get(&thread) {
        ok
    } else if driver.chosen.is_some() || driver.qualified.len() >= 256 {
        false
    } else {
        let ok = token_for(VEHICLE_TASK).is_ok();
        driver.qualified.insert(thread, ok);
        ok
    };
    let elected = driver.elected(frame, thread, eligible);
    if driver.thread_lost {
        return fail(&mut state, &RouteError::Failed("the game script thread ended during the flight".into()));
    }
    if !elected {
        return;
    }
    LAST_FRAME.store(frame, Ordering::Relaxed);
    if let Some(ff) = fast_frame {
        LAST_FAST_FRAME.store(ff, Ordering::Relaxed);
    }
    if let Err(e) = driver.step() {
        return fail(&mut state, &e);
    }
    if matches!(driver.phase, Phase::Over) {
        *state = None;
        ACTIVE.store(false, Ordering::Release);
        set_status(Status::Idle);
    }
}

/// Ends what was asked after `e`: the player put back as well as it goes.
fn fail(state: &mut Option<Driver>, e: &RouteError) {
    tracing::warn!("bench flights: stopped: {e}");
    if let Some(driver) = state.as_mut() {
        driver.give_back_now();
    }
    *state = None;
    ACTIVE.store(false, Ordering::Release);
    set_status(Status::Failed(e.to_string()));
}

/// In front of PLAYER_PED_ID's handler.
unsafe extern "system" fn player_ped_id(ctx: *mut NativeContext) {
    // SAFETY: the game passes its native context.
    let query = unsafe { (*ctx).argc } < 0;
    if !query
        && ACTIVE.load(Ordering::Acquire)
        && TICKING.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_ok()
    {
        let _ticking = Ticking;
        if std::panic::catch_unwind(tick).is_err() {
            fail(&mut locked(&STATE), &RouteError::Failed("a step panicked".into()));
        }
    }
    let original = TRAMPOLINE.load(Ordering::Relaxed);
    // SAFETY: the trampoline runs the handler's displaced head, then the
    // rest of it, with the game's context.
    unsafe { std::mem::transmute::<usize, unsafe extern "system" fn(*mut NativeContext)>(original)(ctx) };
}

/// Hooks PLAYER_PED_ID's handler when `LARP_BENCH` is set, for the
/// benchmark's flights. On another build, or with a handler not as
/// expected, the flights are off (the walking route still runs).
///
/// # Safety
/// The image of `size` bytes at `base` stays mapped and no title thread
/// runs yet.
pub unsafe fn install(blake3_hex: &str, base: usize, size: usize) {
    if std::env::var_os("LARP_BENCH").is_none_or(|v| v.is_empty()) {
        return;
    }
    let refuse = |why: String| {
        tracing::warn!("bench flights: off: {why}");
        *locked(&REFUSED) = Some(why);
    };
    if !blake3_hex.to_ascii_lowercase().starts_with(BUILD_1_0_2_1) {
        return refuse("the flights know game build 1.0.2.1 only".into());
    }
    for n in ALL {
        if n.rva + 0x100 > size {
            return refuse(format!("{} is outside the image", n.name));
        }
        // SAFETY: inside the mapped image (checked above); handler_id checks
        // the cold block it follows is inside the image too.
        if unsafe { handler_id(base, size, base + n.rva) } != Some(n.id) {
            return refuse(format!("{} is not where 1.0.2.1 has it", n.name));
        }
    }
    let at = base + PLAYER_PED_ID.rva;
    // SAFETY: inside the mapped image (checked above).
    let head = unsafe { std::slice::from_raw_parts(at as *const u8, PLAYER_PED_ID_PROLOGUE.len()) };
    if head != PLAYER_PED_ID_PROLOGUE {
        return refuse("PLAYER_PED_ID's handler is already changed (another hook?)".into());
    }
    let jump = |to: usize| -> [u8; 14] {
        let mut j = [0xff, 0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        j[6..].copy_from_slice(&(to as u64).to_le_bytes());
        j
    };
    // SAFETY: a fresh page of our own for the trampoline.
    let trampoline =
        unsafe { VirtualAlloc(std::ptr::null(), 64, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) }.cast::<u8>();
    if trampoline.is_null() {
        return refuse("no memory for the hook".into());
    }
    // SAFETY: our page: the displaced head, then a jump back after it.
    unsafe {
        std::ptr::copy_nonoverlapping(head.as_ptr(), trampoline, head.len());
        let back = jump(at + head.len());
        std::ptr::copy_nonoverlapping(back.as_ptr(), trampoline.add(head.len()), back.len());
    }
    BASE.store(base, Ordering::Relaxed);
    SIZE.store(size, Ordering::Relaxed);
    TRAMPOLINE.store(trampoline as usize, Ordering::Relaxed);
    let patch = jump(player_ped_id as unsafe extern "system" fn(*mut NativeContext) as usize);
    let mut old = 0;
    // SAFETY: the handler's head (checked above), made writable for the
    // write and put back; nothing of the image runs yet.
    unsafe {
        if VirtualProtect(at as *const _, patch.len(), PAGE_EXECUTE_READWRITE, &mut old) == 0 {
            return refuse(format!("the handler would not become writable ({})", std::io::Error::last_os_error()));
        }
        std::ptr::copy_nonoverlapping(patch.as_ptr(), at as *mut u8, patch.len());
        VirtualProtect(at as *const _, patch.len(), old, &mut old);
        FlushInstructionCache(GetCurrentProcess(), at as *const _, patch.len());
    }
    HOOKED.store(true, Ordering::Release);
    tracing::info!(natives = ALL.len(), "bench flights: natives checked, PLAYER_PED_ID hooked (downtown, autoroute)");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vectors_take_two_cells() {
        let v = vector(1.0, 2.0, 3.0);
        assert_eq!(v[0] as u32, 1.0f32.to_bits());
        assert_eq!((v[0] >> 32) as u32, 2.0f32.to_bits());
        assert_eq!(v[1], u64::from(3.0f32.to_bits()));
        assert_eq!(int(-1), 0xffff_ffff);
    }

    #[test]
    fn a_handler_reads_the_id_in_its_cold_block() {
        let mut code = [0u8; 0x60];
        code[..4].copy_from_slice(&[0x83, 0x79, 0x10, 0x00]);
        code[4..6].copy_from_slice(&[0x0f, 0x88]);
        // js rel32 from after the six-byte instruction to 0x40.
        code[6..10].copy_from_slice(&(0x40i32 - 10).to_le_bytes());
        code[0x40..0x42].copy_from_slice(&[0x48, 0xb8]);
        let id = 0x1122_3344_5566_7788u64;
        code[0x42..0x4a].copy_from_slice(&id.to_le_bytes());
        let base = code.as_ptr() as usize;
        // SAFETY: the test's own buffer is mapped and long enough.
        assert_eq!(unsafe { handler_id(base, code.len(), base) }, Some(id));
    }

    #[test]
    fn a_short_jump_and_a_second_register_encode_the_same_id() {
        for (jump, opcode) in
            [(vec![0x78, (0x40i8 - 6) as u8], [0x48u8, 0xb8]), (vec![0x0f, 0x88, 0x36, 0x00, 0x00, 0x00], [0x49, 0xba])]
        {
            let mut code = [0u8; 0x60];
            code[..4].copy_from_slice(&[0x83, 0x79, 0x10, 0x00]);
            code[4..4 + jump.len()].copy_from_slice(&jump);
            code[0x40..0x42].copy_from_slice(&opcode);
            let id = 0x8877_6655_4433_2211u64;
            code[0x42..0x4a].copy_from_slice(&id.to_le_bytes());
            let base = code.as_ptr() as usize;
            // SAFETY: the test's own buffer is mapped and long enough.
            assert_eq!(unsafe { handler_id(base, code.len(), base) }, Some(id));
        }
    }

    #[test]
    fn a_cold_block_outside_the_image_is_refused() {
        let mut code = [0u8; 0x60];
        code[..4].copy_from_slice(&[0x83, 0x79, 0x10, 0x00]);
        code[4..6].copy_from_slice(&[0x0f, 0x88]);
        code[6..10].copy_from_slice(&(0x1000i32 - 10).to_le_bytes());
        let base = code.as_ptr() as usize;
        // SAFETY: the test's own buffer is mapped and long enough.
        assert_eq!(unsafe { handler_id(base, code.len(), base) }, None);
        let plain = [0u8; 0x60];
        let base = plain.as_ptr() as usize;
        // SAFETY: as above.
        assert_eq!(unsafe { handler_id(base, plain.len(), base) }, None);
    }

    #[test]
    fn election_needs_sixty_frames_and_replaces_a_lost_thread() {
        let mut driver = Driver::new(Ask::Record);
        for frame in 0..60 {
            assert!(!driver.elected(frame, 7, true));
        }
        assert!(driver.elected(60, 7, true));
        assert!(driver.elected(61, 7, true));
        assert!(!driver.elected(62, 8, true));
        assert!(!driver.elected(151, 8, true));
        for frame in 152..=210 {
            assert!(!driver.elected(frame, 8, true));
        }
        assert!(driver.elected(211, 8, true));
    }

    #[test]
    fn ineligible_threads_are_skipped_and_a_thread_lost_mid_flight_is_said() {
        let mut driver = Driver::new(Ask::Record);
        for frame in 0..=60 {
            assert!(!driver.elected(frame, 1, false));
        }
        assert!(driver.chosen.is_none());
        for frame in 61..121 {
            assert!(!driver.elected(frame, 2, true));
        }
        assert!(driver.elected(121, 2, true));
        driver.changed = true;
        assert!(!driver.elected(212, 3, true));
        assert!(driver.thread_lost);
    }

    #[test]
    fn a_fault_in_a_guarded_call_is_caught() {
        unsafe extern "system" fn fault(_: usize, _: usize) -> u64 {
            let value: u64;
            // SAFETY: a deliberate access violation, for the guard to catch.
            unsafe {
                std::arch::asm!(
                    "mov {value}, qword ptr [{address}]",
                    address = in(reg) 0usize,
                    value = lateout(reg) value,
                    options(nostack, readonly)
                );
            }
            value
        }
        // SAFETY: deliberately faults; the guard catches it.
        let caught = unsafe { guarded(fault as *const () as usize, 0, 0) };
        assert!(matches!(caught, Err(Fault(_))));
        unsafe extern "system" fn sum(a: usize, b: usize) -> u64 {
            (a + b) as u64
        }
        // SAFETY: a plain function of two integers.
        assert_eq!(unsafe { guarded(sum as *const () as usize, 2, 3) }.ok(), Some(5));
    }

    #[test]
    fn hold_z_steps_down_to_a_floor() {
        assert_eq!(next_hold_z(300.0), 150.0);
        assert_eq!(next_hold_z(150.0), 80.0);
        assert_eq!(next_hold_z(80.0), 45.0);
        assert_eq!(next_hold_z(45.0), 45.0);
    }

    #[test]
    fn downtown_goes_round_victory_xmems_square() {
        let flight = Flight::downtown();
        assert_eq!(flight.counted(), (30.0, 360.0));
        let p = flight.at(0.0).unwrap();
        assert_eq!((p.x, p.y, p.z), (-2600.0, -1000.0, None));
        assert!((p.heading + 90.0).abs() < 1e-3, "east first: {}", p.heading);
        // 100 s at 30 m/s: 3000 m, 600 m up the second side.
        let p = flight.at(100.0).unwrap();
        assert!((p.x - -200.0).abs() < 1e-2 && (p.y - -400.0).abs() < 1e-2, "{p:?}");
        assert!(p.heading.abs() < 1e-3, "north: {}", p.heading);
        assert_eq!(downtown_at(320.0).2, 1);
        assert_eq!(downtown_height(None), 45.0);
        assert_eq!(downtown_height(Some(30.0)), 70.0);
    }

    #[test]
    fn a_road_is_flown_there_and_back() {
        let points = vec![[0.0, 0.0, 10.0], [0.0, 100.0, 20.0], [100.0, 100.0, 20.0]];
        assert_eq!(length(&points), 200.0);
        let flight = Flight::road(points, 20.0, 1.0, 4, 19);
        // 10 s held, then 4 ways of 200 m at 20 m/s.
        assert_eq!(flight.counted(), (10.0, 50.0));
        let start = flight.at(5.0).unwrap();
        assert_eq!((start.x, start.y, start.z), (0.0, 0.0, Some(11.0)));
        assert!(start.heading.abs() < 1e-3, "north: {}", start.heading);
        let p = flight.at(12.5).unwrap();
        assert!((p.y - 50.0).abs() < 1e-3 && p.z == Some(16.0), "{p:?}");
        // Back the way it came, 20 m from the far end, heading west.
        let p = flight.at(21.0).unwrap();
        assert!((p.x - 80.0).abs() < 1e-3 && (p.y - 100.0).abs() < 1e-3, "{p:?}");
        assert!((p.heading - 90.0).abs() < 1e-3, "west: {}", p.heading);
        assert!(flight.at(49.9).is_some());
        assert!(flight.at(50.1).is_none());
        let (bx, by) = flight.beside();
        assert!(bx.abs() < 1e-3 && (by + 4.0).abs() < 1e-3, "behind the start: {bx} {by}");
    }

    #[test]
    fn a_recording_keeps_a_point_every_ten_metres() {
        let t = Instant::now();
        let mut r = Recording::default();
        r.add([0.0, 0.0, 5.0], t);
        r.add([0.0, 4.0, 5.0], t + Duration::from_secs(1));
        r.add([0.0, 12.0, 5.0], t + Duration::from_secs(2));
        r.add([0.0, 25.0, 6.0], t + Duration::from_secs(3));
        assert_eq!(r.points.len(), 3);
        assert_eq!(r.metres, 25.0);
        let done = r.done();
        assert_eq!(done.seconds, 3.0);
        assert_eq!(done.points[2], [0.0, 25.0, 6.0]);
    }

    #[test]
    fn joaat_hashes_as_the_game_does() {
        assert_eq!(joaat(b"sunny"), joaat(b"SUNNY"));
        assert_eq!(joaat(b"pause_menu"), 0x01c4_6ad2);
    }
}
