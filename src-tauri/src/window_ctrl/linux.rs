//! GTK owns the hit region. X11 or XWayland supplies root coordinates and button state.
use crate::geometry::HitRect;
use gtk::{
    cairo::{RectangleInt, Region},
    prelude::*,
};
use std::ffi::c_int;
use std::sync::{Arc, Mutex, OnceLock};
use tauri::{Runtime, WebviewWindow};
use x11rb::{
    connection::Connection,
    protocol::xproto::{ConnectionExt, KeyButMask},
    rust_connection::RustConnection,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CairoRectangleInt {
    pub x: c_int,
    pub y: c_int,
    pub width: c_int,
    pub height: c_int,
}

/// Desired GTK/GDK input shape for the transparent HUD window (logical GTK pixels).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputRegion {
    /// Whole window receives pointer events (NULL region).
    Full,
    /// Zero-area input region (completely click-through, no 1x1 corner blocker).
    Empty,
    /// Only this logical rectangle intercepts pointer events; everything outside passes through.
    Rect(CairoRectangleInt),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PointerSnapshot {
    pub x: f64,
    pub y: f64,
    pub left_down: bool,
    pub any_down: bool,
}

/// Converts a logical CSS `HitRect` + padding + optional logical viewport size into
/// an exact GTK/Cairo input region. Pure so it can be unit-tested without an X server.
pub fn compute_input_region(
    rect: Option<HitRect>,
    pad: f64,
    viewport: Option<(i32, i32)>,
) -> InputRegion {
    let Some(r) = rect else {
        return InputRegion::Full;
    };
    if !r.is_valid() {
        return InputRegion::Full;
    }
    if r.width <= 0.0 || r.height <= 0.0 {
        return InputRegion::Empty;
    }
    let pad = if pad.is_finite() && pad >= 0.0 {
        pad
    } else {
        0.0
    };
    let mut x0 = (r.x - pad).floor() as i64;
    let mut y0 = (r.y - pad).floor() as i64;
    let mut x1 = (r.x + r.width + pad).ceil() as i64;
    let mut y1 = (r.y + r.height + pad).ceil() as i64;

    if let Some((vw, vh)) = viewport {
        if vw > 0 && vh > 0 {
            let max_x = i64::from(vw);
            let max_y = i64::from(vh);
            x0 = x0.clamp(0, max_x);
            y0 = y0.clamp(0, max_y);
            x1 = x1.clamp(0, max_x);
            y1 = y1.clamp(0, max_y);
        } else {
            x0 = x0.max(0);
            y0 = y0.max(0);
            x1 = x1.max(0);
            y1 = y1.max(0);
        }
    } else {
        x0 = x0.max(0);
        y0 = y0.max(0);
        x1 = x1.max(0);
        y1 = y1.max(0);
    }

    let width = (x1 - x0).clamp(0, i64::from(c_int::MAX)) as c_int;
    let height = (y1 - y0).clamp(0, i64::from(c_int::MAX)) as c_int;
    if width <= 0 || height <= 0 {
        InputRegion::Empty
    } else {
        InputRegion::Rect(CairoRectangleInt {
            x: x0.clamp(0, i64::from(c_int::MAX)) as c_int,
            y: y0.clamp(0, i64::from(c_int::MAX)) as c_int,
            width,
            height,
        })
    }
}

pub fn logical_window_size<R: Runtime>(window: &WebviewWindow<R>) -> Option<(i32, i32)> {
    let size = window.inner_size().ok()?;
    let scale = window
        .scale_factor()
        .ok()
        .filter(|s| s.is_finite() && *s > 0.0)
        .unwrap_or(1.0);
    let w = (f64::from(size.width) / scale).round() as i32;
    let h = (f64::from(size.height) / scale).round() as i32;
    (w > 0 && h > 0).then_some((w, h))
}

#[derive(Default)]
pub struct LinuxWindowState {
    connection: OnceLock<Option<(RustConnection, u32)>>,
    region: Arc<Mutex<Option<InputRegion>>>,
}

impl LinuxWindowState {
    pub fn new() -> Self {
        Self::default()
    }

    // Called by restore_position from Tauri's setup hook on the GTK thread.
    pub fn configure_widget_window<R: Runtime>(&self, window: &WebviewWindow<R>) {
        let Ok(widget) = window.gtk_window() else {
            return;
        };
        widget.set_skip_pager_hint(true);
        if widget.display().type_().name() == "GdkX11Display" {
            self.connection.get_or_init(|| {
                let (conn, screen) = x11rb::connect(None).ok()?;
                let root = conn.setup().roots.get(screen)?.root;
                Some((conn, root))
            });
        }
    }

    pub fn query_pointer(&self) -> Option<PointerSnapshot> {
        let (conn, root) = self.connection.get()?.as_ref()?;
        let p = conn.query_pointer(*root).ok()?.reply().ok()?;
        p.same_screen.then_some(PointerSnapshot {
            x: f64::from(p.root_x),
            y: f64::from(p.root_y),
            left_down: p.mask.contains(KeyButMask::BUTTON1),
            any_down: p
                .mask
                .intersects(KeyButMask::BUTTON1 | KeyButMask::BUTTON2 | KeyButMask::BUTTON3),
        })
    }

    pub fn any_mouse_button_down_if_open(&self) -> bool {
        self.query_pointer().is_some_and(|p| p.any_down)
    }

    pub fn clear_cache(&self) {
        *self.region.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    pub fn apply_region<R: Runtime>(&self, window: &WebviewWindow<R>, region: InputRegion) {
        {
            let mut cached = self.region.lock().unwrap_or_else(|e| e.into_inner());
            if *cached == Some(region) {
                return;
            }
            *cached = Some(region);
        }
        let cache = self.region.clone();
        let target = window.clone();
        if window
            .run_on_main_thread(move || {
                let Ok(widget) = target.gtk_window() else {
                    *cache.lock().unwrap_or_else(|e| e.into_inner()) = None;
                    return;
                };
                let shape = match region {
                    InputRegion::Full => None,
                    InputRegion::Empty => Some(Region::create()),
                    InputRegion::Rect(r) => Some(Region::create_rectangle(&RectangleInt::new(
                        r.x, r.y, r.width, r.height,
                    ))),
                };
                widget.input_shape_combine_region(shape.as_ref());
            })
            .is_err()
        {
            self.clear_cache();
        }
    }
}

pub fn preserve_voice_focus<R: Runtime>(window: &WebviewWindow<R>, preserve: bool) {
    let target = window.clone();
    let _ = window.run_on_main_thread(move || {
        if let Ok(widget) = target.gtk_window() {
            widget.set_accept_focus(!preserve);
            widget.set_focus_on_map(!preserve);
        }
    });
}

pub fn raise_notice<R: Runtime>(window: &WebviewWindow<R>) {
    let target = window.clone();
    let _ = window.run_on_main_thread(move || {
        if let Ok(widget) = target.gtk_window() {
            widget.set_keep_above(true);
            if let Some(native) = widget.window() {
                native.raise();
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::{HIT_LEAVE_PADDING, HIT_PADDING};

    #[test]
    fn none_or_invalid_rect_keeps_full_window_interactive() {
        assert_eq!(
            compute_input_region(None, HIT_PADDING, Some((316, 380))),
            InputRegion::Full
        );
        let bad = HitRect {
            x: f64::NAN,
            y: 0.0,
            width: 100.0,
            height: 40.0,
        };
        assert_eq!(
            compute_input_region(Some(bad), HIT_PADDING, Some((316, 380))),
            InputRegion::Full
        );
    }

    #[test]
    fn zero_area_rect_becomes_truly_empty_region() {
        let zero = HitRect {
            x: 10.0,
            y: 10.0,
            width: 0.0,
            height: 40.0,
        };
        assert_eq!(
            compute_input_region(Some(zero), HIT_PADDING, Some((316, 380))),
            InputRegion::Empty
        );
    }

    #[test]
    fn notch_handle_clamps_to_viewport_and_leaves_outside_click_through() {
        // Bottom-docked notch handle inside 316x380 window.
        let handle = HitRect {
            x: 108.0,
            y: 340.0,
            width: 100.0,
            height: 40.0,
        };
        assert_eq!(
            compute_input_region(Some(handle), HIT_PADDING, Some((316, 380))),
            InputRegion::Rect(CairoRectangleInt {
                x: 104,
                y: 336,
                width: 108,
                height: 44
            })
        );
        // Expanded hysteresis padding while pointer is inside.
        assert_eq!(
            compute_input_region(Some(handle), HIT_LEAVE_PADDING, Some((316, 380))),
            InputRegion::Rect(CairoRectangleInt {
                x: 100,
                y: 332,
                width: 116,
                height: 48
            })
        );
    }

    #[test]
    fn unpaired_card_keeps_upper_transparent_area_click_through() {
        let card = HitRect {
            x: 4.0,
            y: 234.0,
            width: 308.0,
            height: 142.0,
        };
        assert_eq!(
            compute_input_region(Some(card), HIT_PADDING, Some((316, 380))),
            InputRegion::Rect(CairoRectangleInt {
                x: 0,
                y: 230,
                width: 316,
                height: 150
            })
        );
    }

    #[test]
    fn fractional_coordinates_expand_outward_without_clipping() {
        let rect = HitRect {
            x: 107.4,
            y: 339.2,
            width: 100.3,
            height: 40.1,
        };
        assert_eq!(
            compute_input_region(Some(rect), HIT_PADDING, Some((316, 380))),
            InputRegion::Rect(CairoRectangleInt {
                x: 103,
                y: 335,
                width: 109,
                height: 45
            })
        );
        // Without viewport yet, never clamps away valid width/height.
        assert_eq!(
            compute_input_region(Some(rect), HIT_PADDING, None),
            InputRegion::Rect(CairoRectangleInt {
                x: 103,
                y: 335,
                width: 109,
                height: 49
            })
        );
    }
}
