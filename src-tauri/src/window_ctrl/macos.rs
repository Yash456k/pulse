//! macOS native widget window control (CoreGraphics pointer/button state + AppKit window behavior).
//!
use std::ffi::c_void;
use std::ptr;

use tauri::{Runtime, WebviewWindow};

const K_CG_EVENT_SOURCE_STATE_COMBINED_SESSION: i32 = 0;
const K_CG_MOUSE_BUTTON_LEFT: u32 = 0;
const K_CG_MOUSE_BUTTON_RIGHT: u32 = 1;
const K_CG_MOUSE_BUTTON_CENTER: u32 = 2;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct CGPoint {
    x: f64,
    y: f64,
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGEventCreate(source: *const c_void) -> *const c_void;
    fn CGEventGetLocation(event: *const c_void) -> CGPoint;
    fn CGEventSourceButtonState(state_id: i32, button: u32) -> u8;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFRelease(cf: *const c_void);
}

/// Global pointer location in macOS top-left display points (logical coordinates).
/// Runs directly on the calling thread without hopping to the AppKit main thread.
pub fn cursor_logical() -> Option<(f64, f64)> {
    // SAFETY: `CGEventCreate(NULL)` allocates an event populated with the current pointer
    // location; if non-null we read its location and release it immediately.
    unsafe {
        let ev = CGEventCreate(ptr::null());
        if ev.is_null() {
            return None;
        }
        let pt = CGEventGetLocation(ev);
        CFRelease(ev);
        (pt.x.is_finite() && pt.y.is_finite()).then_some((pt.x, pt.y))
    }
}

/// Physical cursor coordinates in `window`'s backing scale factor so they align with
/// `window.inner_position()` / `window.outer_position()` even across mixed-DPI displays.
pub fn cursor_physical<R: Runtime>(window: &WebviewWindow<R>) -> Option<(f64, f64)> {
    if let Some((lx, ly)) = cursor_logical() {
        let scale = window
            .scale_factor()
            .ok()
            .filter(|s| s.is_finite() && *s > 0.0)
            .unwrap_or(1.0);
        return Some((lx * scale, ly * scale));
    }
    window.cursor_position().ok().map(|p| (p.x, p.y))
}

pub fn left_mouse_button_down() -> bool {
    // SAFETY: Pure C query of HID button state; no pointers.
    unsafe {
        CGEventSourceButtonState(
            K_CG_EVENT_SOURCE_STATE_COMBINED_SESSION,
            K_CG_MOUSE_BUTTON_LEFT,
        ) != 0
    }
}

pub fn any_mouse_button_down() -> bool {
    // SAFETY: Pure C query of HID button state; no pointers.
    unsafe {
        CGEventSourceButtonState(
            K_CG_EVENT_SOURCE_STATE_COMBINED_SESSION,
            K_CG_MOUSE_BUTTON_LEFT,
        ) != 0
            || CGEventSourceButtonState(
                K_CG_EVENT_SOURCE_STATE_COMBINED_SESSION,
                K_CG_MOUSE_BUTTON_RIGHT,
            ) != 0
            || CGEventSourceButtonState(
                K_CG_EVENT_SOURCE_STATE_COMBINED_SESSION,
                K_CG_MOUSE_BUTTON_CENTER,
            ) != 0
    }
}

pub fn configure_widget_window<R: Runtime>(window: &WebviewWindow<R>) {
    let _ = window.set_visible_on_all_workspaces(true);
}

pub fn raise_notice<R: Runtime>(window: &WebviewWindow<R>) {
    if window.is_visible().unwrap_or(false) {
        let _ = window.set_always_on_top(true);
    }
}
