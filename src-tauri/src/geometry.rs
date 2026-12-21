//! Pure window geometry: click-through hit testing, drag/settle state tracking,
//! and edge snapping. No Tauri here, so all of it is unit tested on any host.

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// The interactive region, in logical CSS pixels inside the webview.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
pub struct HitRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

pub const HIT_PADDING: f64 = 4.0;
/// Extra hysteresis margin once the pointer is already captured, avoiding
/// boundary flapping and premature click-through drops during notch -> peek.
pub const HIT_LEAVE_PADDING: f64 = 8.0;
pub const SNAP_MARGIN: f64 = 5.0;
/// Grace window after a reposition/drag while waiting for the webview to report
/// its updated `HitRect`. Cleared immediately on the next `set_hit_rect`.
pub const REPOSITION_SETTLE: Duration = Duration::from_millis(250);

impl HitRect {
    pub fn is_valid(&self) -> bool {
        [self.x, self.y, self.width, self.height].iter().all(|v| v.is_finite())
            && self.width >= 0.0
            && self.height >= 0.0
    }

    pub fn contains(&self, px: f64, py: f64, pad: f64) -> bool {
        px >= self.x - pad && px <= self.x + self.width + pad && py >= self.y - pad && py <= self.y + self.height + pad
    }
}

/// Physical screen cursor -> logical point relative to the window's top-left corner.
pub fn logical_cursor_in_window(cursor_phys: (f64, f64), window_origin_phys: (i32, i32), scale: f64) -> (f64, f64) {
    let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    (
        (cursor_phys.0 - f64::from(window_origin_phys.0)) / scale,
        (cursor_phys.1 - f64::from(window_origin_phys.1)) / scale,
    )
}

/// Should the window take mouse input at this cursor position? With no rect reported
/// yet the whole window stays interactive (never strand the user with a dead HUD).
pub fn should_capture(rect: Option<&HitRect>, logical: (f64, f64), pad: f64) -> bool {
    match rect {
        Some(r) if r.is_valid() => r.contains(logical.0, logical.1, pad),
        _ => true,
    }
}

/// Hit-test with enter/leave hysteresis: tight `HIT_PADDING` when approaching
/// from empty space, slightly wider `HIT_LEAVE_PADDING` while already inside.
pub fn should_capture_hysteresis(rect: Option<&HitRect>, logical: (f64, f64), was_inside: bool) -> bool {
    let pad = if was_inside { HIT_LEAVE_PADDING } else { HIT_PADDING };
    should_capture(rect, logical, pad)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BoundsDiff {
    pub needs_move: bool,
    pub needs_resize: bool,
}

impl BoundsDiff {
    pub fn any(self) -> bool {
        self.needs_move || self.needs_resize
    }
}

/// Computes whether a native move and/or resize call is actually needed.
pub fn bounds_diff(
    current_pos: Option<(i32, i32)>,
    current_size: Option<(u32, u32)>,
    target_pos: (i32, i32),
    target_size: (u32, u32),
) -> BoundsDiff {
    BoundsDiff {
        needs_move: current_pos != Some(target_pos),
        needs_resize: current_size != Some(target_size),
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HitTestStep {
    /// `Some(true)` -> enable click-through, `Some(false)` -> capture input, `None` -> hold steady.
    pub ignore: Option<bool>,
    /// `Some(inside)` only when hover state flips.
    pub emit_hover: Option<bool>,
    /// True only on a fresh outside click while the HUD may still be expanded.
    pub emit_collapse: bool,
}

/// Pure state machine for the native hit-test loop: tracks hover hysteresis,
/// post-reposition settle grace, and outside-click collapse deduplication.
#[derive(Debug)]
pub struct HitTestTracker {
    last_inside: Option<bool>,
    was_mouse_down: bool,
    may_be_expanded: bool,
    settle_until: Option<Instant>,
}

impl Default for HitTestTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl HitTestTracker {
    pub fn new() -> Self {
        Self {
            last_inside: None,
            was_mouse_down: false,
            may_be_expanded: false,
            settle_until: None,
        }
    }

    pub fn note_repositioned(&mut self, now: Instant, collapse_expected: bool) {
        self.settle_until = Some(now + REPOSITION_SETTLE);
        if collapse_expected {
            self.may_be_expanded = false;
        }
    }

    pub fn note_hit_rect(&mut self, expanded: bool) {
        self.settle_until = None;
        self.may_be_expanded = expanded;
    }

    pub fn note_expanded(&mut self) {
        self.may_be_expanded = true;
    }

    pub fn note_collapsed(&mut self) {
        self.may_be_expanded = false;
    }

    pub fn note_paused(&mut self, mouse_down: bool) {
        self.was_mouse_down = mouse_down;
    }

    pub fn note_hidden(&mut self, mouse_down: bool) {
        self.last_inside = None;
        self.was_mouse_down = mouse_down;
    }

    pub fn step(
        &mut self,
        now: Instant,
        rect: Option<HitRect>,
        logical: (f64, f64),
        mouse_down: bool,
    ) -> HitTestStep {
        if self.settle_until.is_some_and(|until| now < until) {
            self.was_mouse_down = mouse_down;
            return HitTestStep::default();
        }
        self.settle_until = None;

        let capture = should_capture_hysteresis(rect.as_ref(), logical, self.last_inside == Some(true));
        let emit_hover = if self.last_inside != Some(capture) {
            self.last_inside = Some(capture);
            Some(capture)
        } else {
            None
        };
        let clicked_outside = mouse_down && !self.was_mouse_down && !capture;
        self.was_mouse_down = mouse_down;
        let emit_collapse = clicked_outside && self.may_be_expanded;
        if emit_collapse {
            self.may_be_expanded = false;
        }
        HitTestStep { ignore: Some(!capture), emit_hover, emit_collapse }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PhysRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl PhysRect {
    pub fn contains_point(&self, x: i32, y: i32) -> bool {
        let (x0, y0) = (i64::from(self.x), i64::from(self.y));
        let (x, y) = (i64::from(x), i64::from(y));
        x >= x0 && y >= y0 && x < x0 + i64::from(self.width) && y < y0 + i64::from(self.height)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Edge {
    Top,
    Left,
    Right,
    #[default]
    #[serde(other)]
    Bottom,
}

impl Edge {
    pub fn vertical(self) -> bool {
        matches!(self, Self::Left | Self::Right)
    }
}

pub fn nearest_edge(area: PhysRect, (x, y): (i32, i32)) -> Edge {
    let dx = i64::from(x) - i64::from(area.x);
    let dy = i64::from(y) - i64::from(area.y);
    [
        (dy, Edge::Top),
        (i64::from(area.height) - dy, Edge::Bottom),
        (dx, Edge::Left),
        (i64::from(area.width) - dx, Edge::Right),
    ]
    .into_iter()
    .min_by_key(|(distance, _)| *distance)
    .unwrap()
    .1
}

#[derive(Debug, PartialEq)]
pub struct Placement {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// A drop selects the monitor and edge. Center on the usable work area in
/// physical pixels so scaling and negative monitor origins cannot shift it.
pub fn snap_position(edge: Edge, area: PhysRect, scale: f64) -> Placement {
    let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let px = |value: f64| (value * scale).round() as i64;
    let size = |length: u32, desired: f64| {
        let length = i64::from(length).max(1);
        let margin = px(SNAP_MARGIN).min((length - 1) / 2);
        let size = px(desired).min(length - 2 * margin).max(1);
        // Keep equal whole-pixel margins even when fractional DPI makes
        // the transparent host window an odd number of pixels wide or tall.
        size + (length - size) % 2
    };
    let width = size(area.width, 316.0);
    let height = size(area.height, 380.0);
    let dx = i64::from(area.width) - width;
    let dy = i64::from(area.height) - height;
    let (x, y) = match edge {
        Edge::Top => (dx / 2, 0),
        Edge::Bottom => (dx / 2, dy),
        Edge::Left => (0, dy / 2),
        Edge::Right => (dx, dy / 2),
    };
    Placement {
        x: (i64::from(area.x) + x) as i32,
        y: (i64::from(area.y) + y) as i32,
        width: width as u32,
        height: height as u32,
    }
}

// Match the in-webview transition during a drop. Both paths have zero
// velocity at either end. Interpolate from elapsed time, never frame count.
pub const DOCK_DURATION: Duration = Duration::from_millis(165);

pub fn dock_point(from: (i32, i32), to: (i32, i32), elapsed: Duration) -> (i32, i32) {
    let t = (elapsed.as_secs_f64() / DOCK_DURATION.as_secs_f64()).min(1.0);
    let mix = t * t * (3.0 - 2.0 * t);
    let lerp = |a: i32, b: i32| (f64::from(a) * (1.0 - mix) + f64::from(b) * mix).round() as i32;
    (lerp(from.0, to.0), lerp(from.1, to.1))
}

/// Keep the cursor attached to the original grab point until it reaches an
/// edge. A wider exit zone prevents flicker near an edge or a corner.
pub struct DragMotion {
    origin: Option<Edge>,
    edge: Edge,
    grab: (f64, f64),
    position: (i32, i32),
    snap: Option<((i32, i32), (i32, i32), Duration)>,
}

pub struct DragStep {
    pub edge: Edge,
    pub position: (i32, i32),
    pub done: bool,
}

impl DragMotion {
    pub fn new(edge: Edge, position: (i32, i32), grab: (f64, f64)) -> Self {
        Self { origin: Some(edge), edge, grab, position, snap: None }
    }

    pub fn step(&mut self, area: PhysRect, scale: f64, cursor: (i32, i32),
        held: bool, elapsed: Duration, reduced: bool) -> DragStep {
        let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
        let x = f64::from(cursor.0) - f64::from(area.x);
        let y = f64::from(cursor.1) - f64::from(area.y);
        let distance = |edge| match edge {
            Edge::Left => x, Edge::Right => f64::from(area.width) - x,
            Edge::Top => y, Edge::Bottom => f64::from(area.height) - y,
        } / scale;
        let nearest = nearest_edge(area, cursor);
        if self.origin.is_some_and(|e| e != nearest || distance(e) > 48.0) {
            self.origin = None;
        }
        let edge = if self.snap.is_some() && distance(self.edge) <= 68.0
            && distance(self.edge) <= distance(nearest) + 10.0 { self.edge } else { nearest };
        let latch = !held || (self.origin.is_none() && distance(edge) <=
            if self.snap.is_some() && edge == self.edge { 68.0 } else { 44.0 });
        if latch {
            let dock = snap_position(edge, area, scale);
            let dest = (dock.x, dock.y);
            if self.snap.map(|(_, to, _)| to) != Some(dest) {
                self.snap = Some((self.position, dest, elapsed));
                self.edge = edge;
            }
            let (from, _, start) = self.snap.unwrap();
            let age = elapsed.saturating_sub(start);
            self.position = if reduced { dest } else { dock_point(from, dest, age) };
            return DragStep { edge, position: self.position, done: !held && self.position == dest };
        }
        self.snap = None;
        let size = snap_position(self.edge, area, scale);
        let (w,h) = (f64::from(size.width), f64::from(size.height));
        let inset = 20.0 * scale;
        let (cx,cy) = match self.edge {
            Edge::Left => (inset, h / 2.0),
            Edge::Right => (w - inset, h / 2.0),
            Edge::Top => (w / 2.0, inset),
            Edge::Bottom => (w / 2.0, h - inset),
        };
        self.position = ((f64::from(cursor.0) - cx - self.grab.0 * scale).round() as i32,
                         (f64::from(cursor.1) - cy - self.grab.1 * scale).round() as i32);
        DragStep { edge: self.edge, position: self.position, done: false }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const R: HitRect = HitRect { x: 100.0, y: 400.0, width: 240.0, height: 48.0 };

    #[test]
    fn hit_rect_padding() {
        assert!(R.contains(100.0, 400.0, 0.0));
        assert!(R.contains(97.0, 449.0, 4.0));
        assert!(!R.contains(95.0, 420.0, 4.0));
        assert!(!R.contains(200.0, 453.0, 4.0));
        assert!(R.contains(344.0, 452.0, 4.0));
    }

    #[test]
    fn cursor_mapping_with_dpi_scale() {
        // Window at physical (1000, 500), 150 % scaling, cursor at physical (1300, 1160).
        let p = logical_cursor_in_window((1300.0, 1160.0), (1000, 500), 1.5);
        assert_eq!(p, (200.0, 440.0));
        assert!(should_capture(Some(&R), p, HIT_PADDING));
        let outside = logical_cursor_in_window((1010.0, 510.0), (1000, 500), 1.5);
        assert!(!should_capture(Some(&R), outside, HIT_PADDING));
        // Negative origins (monitor left of primary).
        let p = logical_cursor_in_window((-1500.0, 0.0), (-1920, -200), 1.0);
        assert_eq!(p, (420.0, 200.0));
        // Bad scale falls back to 1.
        assert_eq!(logical_cursor_in_window((10.0, 10.0), (0, 0), 0.0), (10.0, 10.0));
    }

    #[test]
    fn no_rect_or_bad_rect_captures_everything() {
        assert!(should_capture(None, (5000.0, 5000.0), HIT_PADDING));
        let bad = HitRect { x: f64::NAN, y: 0.0, width: 1.0, height: 1.0 };
        assert!(should_capture(Some(&bad), (5000.0, 5000.0), HIT_PADDING));
    }

    #[test]
    fn drag_tracks_pointer_and_docks_while_held_on_all_sides() {
        let area = PhysRect { x: -1800, y: 40, width: 1800, height: 1000 };
        for (edge, cursor) in [(Edge::Left, (-1790, 340)), (Edge::Right, (-20, 630)),
                               (Edge::Top, (-600, 65)), (Edge::Bottom, (-900, 1020))] {
            let mut drag = DragMotion::new(Edge::Top, (-1058, 40), (3.0, -2.0));
            let free = drag.step(area, 1.0, (-900, 500), true, Duration::ZERO, false);
            assert_eq!(free.position, (-1061, 482));
            let dock = snap_position(edge, area, 1.0);
            let begin = drag.step(area, 1.0, cursor, true, Duration::ZERO, false);
            assert_eq!(begin.edge, edge);
            let snapped = drag.step(area, 1.0, cursor, true, DOCK_DURATION, false);
            assert_eq!(snapped.position, (dock.x, dock.y));
            assert!(!snapped.done);
            assert!(drag.step(area, 1.0, cursor, false, DOCK_DURATION, false).done);
            let free = drag.step(area, 1.0, (-900,500), true, DOCK_DURATION, false);
            assert_ne!(free.position, snapped.position);
        }
    }

    #[test]
    fn drag_detaches_immediately_and_allows_correcting_an_edge_before_release() {
        let area = PhysRect { x: 0, y: 0, width: 1920, height: 1080 };
        let mut drag = DragMotion::new(Edge::Top, (802, 0), (0.,0.));
        assert_eq!(drag.step(area, 1., (970,24), true, Duration::ZERO, true).position, (812,4));
        drag.step(area, 1., (600,500), true, Duration::ZERO, true);
        let left = drag.step(area, 1., (40,500), true, Duration::ZERO, true);
        assert_eq!(left.position, (0,350));
        assert_eq!(drag.step(area, 1., (60,500), true, Duration::ZERO, true).position,left.position);
        assert_eq!(drag.step(area, 1., (600,1060), true, Duration::ZERO, true).edge, Edge::Bottom);
        let release = drag.step(area, 1., (1450,300), false, Duration::ZERO, true);
        assert!(release.done);
        assert_eq!(release.edge, Edge::Top);
    }

    #[test]
    fn docking_starts_and_stops_gently_without_overshoot() {
        let start = (-1700, 900);
        let end = (300, -100);
        assert_eq!(dock_point(start, end, Duration::ZERO), start);
        assert_eq!(dock_point(start, end, DOCK_DURATION / 2), (-700, 400));
        assert_eq!(dock_point(start, end, DOCK_DURATION * 2), end);
        let mut last = start;
        for ms in 1..=DOCK_DURATION.as_millis() as u64 {
            let at = dock_point(start, end, Duration::from_millis(ms));
            assert!(at.0 >= last.0 && at.1 <= last.1);
            assert!(at.0 <= end.0 && at.1 >= end.1);
            if ms <= 2 || ms > DOCK_DURATION.as_millis() as u64 - 2 {
                assert!(at.0 - last.0 < 2);
            }
            last = at;
        }
        assert_eq!(last, end);
    }

    const WORK: PhysRect = PhysRect { x: 0, y: 40, width: 1920, height: 1000 };

    #[test]
    fn drops_near_either_corner_center_on_the_selected_edge() {
        for (cursors, edge, expected) in [
            ([(33, 42), (1890, 42)], Edge::Top, (802, 40)),
            ([(33, 1038), (1890, 1038)], Edge::Bottom, (802, 660)),
            ([(1, 60), (1, 1020)], Edge::Left, (0, 350)),
            ([(1919, 60), (1919, 1020)], Edge::Right, (1604, 350)),
        ] {
            for cursor in cursors {
                let selected = nearest_edge(WORK, cursor);
                assert_eq!(selected, edge);
                let p = snap_position(selected, WORK, 1.0);
                assert_eq!((p.x, p.y), expected);
            }
        }
    }

    #[test]
    fn center_is_exact_at_fractional_scales() {
        let area = PhysRect { x: -2049, y: -371, width: 2049, height: 1101 };
        for edge in [Edge::Top, Edge::Bottom, Edge::Left, Edge::Right] {
            for scale in [1.0, 1.25, 1.5, 1.75, 2.0] {
                let p = snap_position(edge, area, scale);
                let error_twice = if edge.vertical() {
                    2 * (p.y - area.y) + p.height as i32 - area.height as i32
                } else {
                    2 * (p.x - area.x) + p.width as i32 - area.width as i32
                };
                assert_eq!(error_twice, 0);
            }
        }
    }

    #[test]
    fn scaled_negative_monitor_and_tiny_area() {
        let area = PhysRect { x: -1920, ..WORK };
        let p = snap_position(Edge::Right, area, 1.5);
        assert_eq!((p.x, p.y), (-474, 255));
        assert_eq!(nearest_edge(area, (-1900, 300)), Edge::Left);
        let tiny = PhysRect { x: 10, y: 20, width: 300, height: 200 };
        let p = snap_position(Edge::Bottom, tiny, 1.0);
        assert_eq!((p.x, p.y, p.width, p.height), (15, 30, 290, 190));
    }

    #[test]
    fn hysteresis_keeps_tight_enter_and_prevents_boundary_flapping() {
        let notch = HitRect { x: 108.0, y: 340.0, width: 100.0, height: 40.0 };
        // Approaching from outside: 6px away is still click-through (empty space).
        assert!(!should_capture_hysteresis(Some(&notch), (158.0, 334.0), false));
        // Entering within 4px captures.
        assert!(should_capture_hysteresis(Some(&notch), (158.0, 336.0), false));
        // Once inside, slight outward drift (6px away) stays captured without flapping.
        assert!(should_capture_hysteresis(Some(&notch), (158.0, 334.0), true));
        // Moving past 8px restores click-through.
        assert!(!should_capture_hysteresis(Some(&notch), (158.0, 331.0), true));
    }

    #[test]
    fn bounds_diff_skips_redundant_moves_and_resizes() {
        assert_eq!(bounds_diff(Some((10, 20)), Some((316, 380)), (10, 20), (316, 380)), BoundsDiff { needs_move: false, needs_resize: false });
        assert_eq!(bounds_diff(Some((10, 20)), Some((316, 380)), (50, 20), (316, 380)), BoundsDiff { needs_move: true, needs_resize: false });
        assert_eq!(bounds_diff(Some((10, 20)), Some((316, 380)), (10, 20), (474, 570)), BoundsDiff { needs_move: false, needs_resize: true });
        assert_eq!(bounds_diff(None, None, (10, 20), (316, 380)), BoundsDiff { needs_move: true, needs_resize: true });
    }

    #[test]
    fn hit_test_tracker_suppresses_stale_rect_during_settle_and_resumes_on_fresh_rect() {
        let mut tracker = HitTestTracker::new();
        let t0 = Instant::now();
        let bottom_notch = HitRect { x: 116.0, y: 370.0, width: 84.0, height: 10.0 };
        let top_notch = HitRect { x: 116.0, y: 0.0, width: 84.0, height: 10.0 };
        tracker.note_hit_rect(false);
        tracker.note_repositioned(t0, true);

        // Immediately after snapping to Top, stale bottom_notch would miss cursor at y=5,
        // so settle grace holds steady instead of flipping click-through or hover.
        let s = tracker.step(t0 + Duration::from_millis(20), Some(bottom_notch), (158.0, 5.0), false);
        assert_eq!(s, HitTestStep::default());

        // As soon as frontend reports the new Top notch rect, settle ends immediately.
        tracker.note_hit_rect(false);
        let s = tracker.step(t0 + Duration::from_millis(25), Some(top_notch), (158.0, 5.0), false);
        assert_eq!(s, HitTestStep { ignore: Some(false), emit_hover: Some(true), emit_collapse: false });

        // If frontend skips set_hit_rect (dropped on same edge/offset), settle auto-expires.
        tracker.note_repositioned(t0 + Duration::from_millis(50), true);
        let s = tracker.step(t0 + Duration::from_millis(310), Some(top_notch), (158.0, 200.0), false);
        assert_eq!(s, HitTestStep { ignore: Some(true), emit_hover: Some(false), emit_collapse: false });
    }

    #[test]
    fn hit_test_tracker_deduplicates_outside_click_collapse_and_preserves_tray_click() {
        let mut tracker = HitTestTracker::new();
        let t0 = Instant::now();
        let card = HitRect { x: 4.0, y: 130.0, width: 308.0, height: 246.0 };
        let notch = HitRect { x: 108.0, y: 340.0, width: 100.0, height: 40.0 };
        tracker.note_hit_rect(true);

        // Open card: first outside click emits collapse once.
        let s = tracker.step(t0, Some(card), (10.0, 10.0), true);
        assert!(s.emit_collapse);
        tracker.step(t0 + Duration::from_millis(20), Some(notch), (10.0, 10.0), false);
        tracker.note_hit_rect(false);

        // Subsequent desktop / tray clicks while collapsed do NOT spam collapse.
        let s = tracker.step(t0 + Duration::from_millis(40), Some(notch), (10.0, 10.0), true);
        assert!(!s.emit_collapse);
        tracker.step(t0 + Duration::from_millis(60), Some(notch), (10.0, 10.0), false);

        // Hover stays compact. Opening the card re-arms outside-click collapse.
        let s = tracker.step(t0 + Duration::from_millis(80), Some(notch), (158.0, 375.0), false);
        assert_eq!(s.emit_hover, Some(true));
        tracker.note_hit_rect(true);
        // Auto-collapse from card to pill clears armed collapse.
        tracker.step(t0 + Duration::from_millis(100), Some(card), (10.0, 10.0), false);
        tracker.note_hit_rect(false);
        let s = tracker.step(t0 + Duration::from_millis(120), Some(notch), (10.0, 10.0), true);
        assert!(!s.emit_collapse, "tray click after auto-collapse must not emit stale collapse");

        // Shortcut / tray toggle re-arms collapse.
        tracker.note_expanded();
        tracker.step(t0 + Duration::from_millis(140), Some(notch), (10.0, 10.0), false);
        let s = tracker.step(t0 + Duration::from_millis(160), Some(card), (10.0, 10.0), true);
        assert!(s.emit_collapse);
    }

    #[test]
    fn paused_menu_or_drag_absorbs_button_transition() {
        let mut tracker = HitTestTracker::new();
        let t0 = Instant::now();
        let notch = HitRect { x: 108.0, y: 340.0, width: 100.0, height: 40.0 };
        tracker.note_hit_rect(false);
        // Mouse goes down while menu is open.
        tracker.note_paused(true);
        // Menu closes while button is still down: no rising-edge collapse.
        let s = tracker.step(t0, Some(notch), (10.0, 10.0), true);
        assert!(!s.emit_collapse);
    }
}
