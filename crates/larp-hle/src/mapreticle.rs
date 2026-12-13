//! The world map's idle reticle with the experimental virtual HUD on a stage
//! wider than 16:9 (3440x1440, screen edges: 5160x2160).
//!
//! Ported from larpcity/larp #2756 (`mapmouse.rs`, "hud: place the idle map
//! reticle in the virtual HUD's canvas"), without the map mouse this fork
//! leaves out (`mousehook`).
//!
//! The map keeps its cursor in stage units: `set_cursor_norm` (+0x23246d0)
//! stores norm * stage at handler +0x140/+0x144, so the centre is x 2580.
//! The UI's data binding copies that x into the map UI when it changes
//! (float case +0xa2deb0, called at +0x592e7e, reading its source at
//! +0xa2dee9), and the UI places the reticle at it in the authored 3840x2160
//! canvas, which it centres in the stage: 2580 + (5160 - 3840) / 2 = 3240,
//! 660 stage units (440 pixels) right of the centre. A reticle on a hovered
//! blip takes the blip's place and is right. At 16:9 the stage is the canvas
//! and nothing changes.
//!
//! A hook at the binding's call hands it, for the map cursor only, the
//! cursor in the canvas. The handler's own cursor stays, so the hover, the
//! map's picks and the map renderer see no change. Every hooked function's
//! bytes are checked first; another build gets a warning and no hook.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use larp_loader::callhook::{self, Regs};

/// `set_cursor_norm`, and the change-watched float setter it calls at
/// `MAP_SET_CURSOR_X_SITE` to store the cursor's x.
const MAP_SET_CURSOR_NORM: usize = 0x0232_46d0;
const MAP_SET_CURSOR_X_SITE: usize = 0x0232_470f;
const MAP_SET_CURSOR_FLOAT: usize = 0x0232_47b0;
const MAP_SET_CURSOR_NORM_TO_X: [u8; 0x44] = [
    0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x50, 0xc5, 0xfb, 0x10, 0x02, 0x4c, 0x8d, 0x44, 0x24, 0x30,
    0x48, 0x89, 0xcf, 0x48, 0x8d, 0x5c, 0x24, 0x38, 0x48, 0x89, 0xda, 0xc5, 0xfb, 0x11, 0x81, 0xa8,
    0x00, 0x00, 0x00, 0xc4, 0xc1, 0x7b, 0x11, 0x00, 0x48, 0x8b, 0x49, 0x30, 0xe8, 0x6f, 0x00, 0x00,
    0x00, 0xc5, 0xfa, 0x10, 0x0b, 0x48, 0x8d, 0xb7, 0x40, 0x01, 0x00, 0x00, 0x48, 0x89, 0xf1, 0xe8,
    0x9c, 0x00, 0x00, 0x00,
];
/// The UI binding's float case, called here for every float bound into the
/// UI; it reads the source (`rcx`) when the type (`r8b`) is 7.
const UI_BIND_FLOAT_SITE: usize = 0x0059_2e7e;
const UI_BIND_FLOAT: usize = 0x00a2_deb0;
const UI_BIND_FLOAT_TO_READ: [u8; 0x3d] = [
    0x56, 0x57, 0x48, 0x83, 0xec, 0x48, 0xc5, 0xf8, 0x29, 0x74, 0x24, 0x30, 0xc4, 0xc1, 0x7a, 0x10,
    0x31, 0x48, 0x8b, 0xbc, 0x24, 0x80, 0x00, 0x00, 0x00, 0x4c, 0x89, 0xce, 0x41, 0x80, 0xf8, 0x07,
    0x0f, 0x85, 0x8c, 0x00, 0x00, 0x00, 0x48, 0x85, 0xc9, 0x0f, 0x84, 0xaa, 0x00, 0x00, 0x00, 0x83,
    0x7f, 0x10, 0x02, 0x0f, 0x84, 0xa9, 0x00, 0x00, 0x00, 0xc5, 0xfa, 0x10, 0x01,
];
const UI_BIND_TYPE_FLOAT: u64 = 7;
/// The map input handler's vtable, and its destructor.
const MAP_INPUT_HANDLER_VTABLE: usize = 0x061b_ae50;
const MAP_DTOR_ENTRY: usize = 0x0232_2dc0;
const MAP_DTOR_PROLOGUE: [u8; 6] = [0x56, 0x57, 0x48, 0x83, 0xec, 0x28];

/// Where `set_cursor_norm` keeps the cursor's x in the map handler.
const MAP_CURSOR_X: u64 = 0x140;
/// The map handler's cursor x, from its last `set_cursor_norm`; 0 once the
/// handler is destroyed.
static MAP_CURSOR_AT: AtomicU64 = AtomicU64::new(0);
/// The map handler's vtable in the mapped image, once the hook is in.
static MAP_HANDLER_VTABLE: AtomicU64 = AtomicU64::new(0);
/// The cursor in the canvas, handed to the UI's binding instead (x, y).
static MAP_CURSOR_CANVAS: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
static LOGGED_CANVAS_CURSOR: AtomicBool = AtomicBool::new(false);

fn ptr_ok(at: u64) -> bool {
    at >= 0x1_0000 && (at >> 47) == 0 && (at & 3) == 0
}

fn image_size(base: usize) -> usize {
    // SAFETY: a mapped image keeps its headers.
    unsafe {
        let nt = base + ((base + 0x3c) as *const u32).read_unaligned() as usize;
        ((nt + 0x50) as *const u32).read_unaligned() as usize
    }
}

fn bytes_match(base: usize, rva: usize, expected: &[u8]) -> bool {
    if rva.saturating_add(expected.len()) > image_size(base) {
        return false;
    }
    // SAFETY: inside the mapped image, whose headers gave its size.
    unsafe { std::slice::from_raw_parts((base + rva) as *const u8, expected.len()) == expected }
}

/// A stage point in the UI's authored 3840x2160 canvas, which is centred in a
/// wider stage.
fn map_stage_to_canvas(point: [f32; 2], stage: (u32, u32)) -> [f32; 2] {
    let (sw, sh) = (stage.0 as f32, stage.1 as f32);
    let scale = sw.min(sh * 16.0 / 9.0) / 3840.0;
    let ox = ((sw - sh * 16.0 / 9.0) * 0.5).max(0.0);
    let oy = ((sh - sw * 9.0 / 16.0) * 0.5).max(0.0);
    [(point[0] - ox) / scale, (point[1] - oy) / scale]
}

/// The axis (x 0, y 1) if `source` is the cursor of a live map handler: the
/// address `set_cursor_norm` last stored to (`at`), still inside an object
/// with the map handler's vtable (`vtable_of` reads it). A remembered address
/// alone could by then hold another UI float.
fn cursor_axis(source: u64, at: u64, map_vtable: u64, vtable_of: impl FnOnce(u64) -> u64) -> Option<usize> {
    if at < MAP_CURSOR_X || (source != at && source != at + 4) || vtable_of(at - MAP_CURSOR_X) != map_vtable {
        return None;
    }
    Some(usize::from(source != at))
}

/// Drops the remembered cursor if it is `handler`'s.
fn forget_cursor_of(handler: u64) {
    let _ = MAP_CURSOR_AT.compare_exchange(handler + MAP_CURSOR_X, 0, Ordering::Relaxed, Ordering::Relaxed);
}

unsafe extern "C" fn map_set_cursor_x_before(regs: *mut Regs) {
    // `rcx` is where `set_cursor_norm` stores the cursor's x.
    let at = unsafe { (*regs).rcx };
    if ptr_ok(at) {
        MAP_CURSOR_AT.store(at, Ordering::Relaxed);
    }
}

unsafe extern "C" fn map_dtor_entered(regs: *mut Regs) {
    // SAFETY: `callhook`'s saved volatile registers.
    let handler = unsafe { (*regs).rcx };
    if handler != 0 {
        forget_cursor_of(handler);
    }
}

unsafe extern "C" fn ui_bind_float_before(regs: *mut Regs) {
    // The thunk restores the registers from `regs`, so the binding reads
    // the source this leaves in `rcx`; the handler's cursor stays as it is
    // for the hover, the map's picks and the map renderer.
    let regs = unsafe { &mut *regs };
    if regs.r8 & 0xff != UI_BIND_TYPE_FLOAT {
        return;
    }
    let at = MAP_CURSOR_AT.load(Ordering::Relaxed);
    let source = regs.rcx;
    let map_vtable = MAP_HANDLER_VTABLE.load(Ordering::Relaxed);
    // SAFETY: called only for a source at the remembered cursor, which the
    // binding is about to read; the handler starts 0x140 before it.
    let vtable_of = |handler: u64| unsafe { (handler as *const u64).read_unaligned() };
    let Some(axis) = cursor_axis(source, at, map_vtable, vtable_of) else { return };
    let Some(stage) = larp_gpu::hud_layout::active_virtual_size() else { return };
    if stage.0 < 16 || stage.1 < 16 {
        return;
    }
    // SAFETY: the binding's own source, checked above to be the map cursor.
    let value = unsafe { (source as *const f32).read() };
    let canvas = map_stage_to_canvas([value; 2], stage)[axis];
    if !canvas.is_finite() || (canvas - value).abs() < 0.01 {
        return;
    }
    if !LOGGED_CANVAS_CURSOR.swap(true, Ordering::Relaxed) {
        tracing::info!(axis, value, canvas, ?stage, "virtual HUD: map reticle placed in the UI's canvas");
    }
    MAP_CURSOR_CANVAS[axis].store(canvas.to_bits(), Ordering::Relaxed);
    regs.rcx = MAP_CURSOR_CANVAS[axis].as_ptr() as u64;
}

/// Places the idle map reticle in the virtual HUD's canvas (virtual HUD on a
/// native output only).
///
/// # Safety
/// `base` is the mapped title image, before any title thread runs.
pub unsafe fn install(base: usize) {
    if !larp_gpu::hud_layout::virtual_hud() || larp_core::NATIVE_OUTPUT.get().is_none() {
        return;
    }
    if !bytes_match(base, MAP_SET_CURSOR_NORM, &MAP_SET_CURSOR_NORM_TO_X)
        || !bytes_match(base, UI_BIND_FLOAT, &UI_BIND_FLOAT_TO_READ)
        || !bytes_match(base, MAP_DTOR_ENTRY, &MAP_DTOR_PROLOGUE)
    {
        tracing::warn!("virtual HUD: not build 1.0.2.1's map cursor: map reticle hook not placed");
        return;
    }
    MAP_HANDLER_VTABLE.store((base + MAP_INPUT_HANDLER_VTABLE) as u64, Ordering::Relaxed);
    // SAFETY: the caller's promise; `hook_entry` and `redirect_call` check
    // the bytes they replace. The destructor hook goes first: a remembered
    // cursor is always forgotten with its handler.
    let placed = unsafe {
        callhook::hook_entry(base + MAP_DTOR_ENTRY, &MAP_DTOR_PROLOGUE, map_dtor_entered)
            .and_then(|()| callhook::redirect_call(base + MAP_SET_CURSOR_X_SITE, base + MAP_SET_CURSOR_FLOAT, map_set_cursor_x_before))
            .and_then(|()| callhook::redirect_call(base + UI_BIND_FLOAT_SITE, base + UI_BIND_FLOAT, ui_bind_float_before))
    };
    match placed {
        Ok(()) => tracing::info!("virtual HUD: map reticle hook installed"),
        Err(e) => tracing::warn!(error = %e, "virtual HUD: map reticle hook not placed"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn virtual_hud_map_reticle_uses_canvas_coordinates() {
        // 3440x1440, screen edges: the stage's centre is the canvas's (2580 -> 1920).
        assert_eq!(map_stage_to_canvas([2580.0, 1080.0], (5160, 2160)), [1920.0, 1080.0]);
        assert_eq!(map_stage_to_canvas([0.0, 0.0], (5160, 2160)), [-660.0, 0.0]);
        assert_eq!(map_stage_to_canvas([3840.0, 1080.0], (7680, 2160)), [1920.0, 1080.0]);
        // A 16:9 stage is the canvas.
        assert_eq!(map_stage_to_canvas([1920.0, 1080.0], (3840, 2160)), [1920.0, 1080.0]);
    }

    #[test]
    fn the_ring_shows_where_the_cursor_is() {
        // The UI centres the canvas in the stage: canvas + (stage - 3840) / 2.
        for stage in [(5160u32, 2160u32), (7680, 2160), (3840, 2160)] {
            for x in [0.0f32, 1000.0, stage.0 as f32 * 0.5, stage.0 as f32] {
                let canvas = map_stage_to_canvas([x, 1080.0], stage)[0];
                let drawn = canvas + (stage.0 as f32 - 3840.0) * 0.5;
                assert!((drawn - x).abs() < 0.01, "{stage:?}: cursor {x}, ring {drawn}");
            }
        }
    }

    #[test]
    fn only_a_live_map_handlers_cursor_is_moved() {
        let (at, map) = (0x2_0000_0140, 0x1_4000_1000);
        let live = |handler| if handler == at - MAP_CURSOR_X { map } else { 0 };
        assert_eq!(cursor_axis(at, at, map, live), Some(0));
        assert_eq!(cursor_axis(at + 4, at, map, live), Some(1));
        assert_eq!(cursor_axis(at + 8, at, map, live), None);
        // The memory holds something else now.
        assert_eq!(cursor_axis(at, at, map, |_| 0x1_4000_2000), None);
        // Forgotten: nothing matches, and nothing is read.
        assert_eq!(cursor_axis(4, 0, map, |_| panic!("read")), None);
        MAP_CURSOR_AT.store(at, Ordering::Relaxed);
        forget_cursor_of(at);
        assert_eq!(MAP_CURSOR_AT.load(Ordering::Relaxed), at, "another handler");
        forget_cursor_of(at - MAP_CURSOR_X);
        assert_eq!(MAP_CURSOR_AT.load(Ordering::Relaxed), 0);
    }
}
