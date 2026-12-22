//! Window control: click-through outside the HUD's hit rect, pill dragging, and
//! edge snapping. Geometry and state transitions live in `geometry.rs` (pure, unit tested).

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::json;
use tauri::{AppHandle, Emitter, Manager, Runtime, WebviewWindow};
#[cfg(target_os = "macos")]
use tauri::{LogicalPosition, LogicalSize};
#[cfg(all(not(windows), not(target_os = "macos")))]
use tauri::{PhysicalPosition, PhysicalSize};
use tokio::sync::Notify;

use crate::config::{ConfigStore, PublicHudConfig, WindowPos};
use crate::events::{EVT_HUD_ACTION, EVT_HUD_HOVER};
use crate::geometry::{self, Edge, HitRect, HitTestTracker, PhysRect};

pub const MAIN_LABEL: &str = "main";
const HIT_TEST_EVERY: Duration = Duration::from_millis(16);

const DRAG_MAX: Duration = Duration::from_secs(30);
#[cfg(not(windows))]
const FALLBACK_DRAG_INITIAL_WAIT: Duration = Duration::from_millis(450);
#[cfg(not(windows))]
const FALLBACK_DRAG_IDLE_SETTLE: Duration = Duration::from_millis(220);

pub struct WindowCtrl {
    hit_rect: Mutex<Option<HitRect>>,
    pub dragging: AtomicBool,
    pub menu_open: AtomicBool,
    placing: AtomicBool,
    /// What we last told the OS (`None` until the first hit test or after show/hide).
    #[cfg(not(target_os = "linux"))]
    ignoring: Mutex<Option<bool>>,
    #[cfg(target_os = "linux")]
    linux: linux::LinuxWindowState,
    last_moved: Mutex<Option<Instant>>,
    tracker: Mutex<HitTestTracker>,
    wake_hit_test: Notify,
}

impl Default for WindowCtrl {
    fn default() -> Self {
        Self::new()
    }
}

pub struct MenuGuard<'a> {
    ctrl: &'a WindowCtrl,
}

impl Drop for MenuGuard<'_> {
    fn drop(&mut self) {
        self.ctrl.menu_open.store(false, Ordering::Release);
        self.ctrl.wake_hit_test.notify_one();
    }
}

struct AtomicFlagGuard<'a> {
    flag: &'a AtomicBool,
    wake: Option<&'a Notify>,
}

impl Drop for AtomicFlagGuard<'_> {
    fn drop(&mut self) {
        self.flag.store(false, Ordering::Release);
        if let Some(wake) = self.wake {
            wake.notify_one();
        }
    }
}

impl WindowCtrl {
    pub fn new() -> Self {
        Self {
            hit_rect: Mutex::new(None),
            dragging: AtomicBool::new(false),
            menu_open: AtomicBool::new(false),
            placing: AtomicBool::new(false),
            #[cfg(not(target_os = "linux"))]
            ignoring: Mutex::new(None),
            #[cfg(target_os = "linux")]
            linux: linux::LinuxWindowState::new(),
            last_moved: Mutex::new(None),
            tracker: Mutex::new(HitTestTracker::new()),
            wake_hit_test: Notify::new(),
        }
    }

    pub fn set_hit_rect(&self, rect: Option<HitRect>, expanded: bool) {
        let valid = rect.filter(HitRect::is_valid);
        *self.hit_rect.lock().unwrap_or_else(|e| e.into_inner()) = valid;
        self.tracker.lock().unwrap_or_else(|e| e.into_inner()).note_hit_rect(expanded);
        self.wake_hit_test.notify_one();
    }

    fn hit_rect(&self) -> Option<HitRect> {
        *self.hit_rect.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Called from the `Moved` window event.
    pub fn note_moved(&self) {
        *self.last_moved.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
    }

    #[cfg(not(windows))]
    fn last_moved(&self) -> Option<Instant> {
        *self.last_moved.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn note_expanded(&self) {
        self.tracker.lock().unwrap_or_else(|e| e.into_inner()).note_expanded();
    }

    pub fn note_collapsed(&self) {
        self.tracker.lock().unwrap_or_else(|e| e.into_inner()).note_collapsed();
    }

    pub fn note_repositioned(&self, collapse_expected: bool) {
        self.tracker
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .note_repositioned(Instant::now(), collapse_expected);
    }

    pub fn clear_ignore_cache(&self) {
        #[cfg(not(target_os = "linux"))]
        {
            *self.ignoring.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
        #[cfg(target_os = "linux")]
        {
            self.linux.clear_cache();
        }
        self.wake_hit_test.notify_one();
    }

    pub fn is_placing(&self) -> bool {
        self.placing.load(Ordering::Acquire)
    }

    pub fn suppress_blur_collapse(&self) -> bool {
        self.dragging.load(Ordering::Acquire) || self.menu_open.load(Ordering::Acquire)
    }

    pub fn begin_menu<R: Runtime>(&self, window: &WebviewWindow<R>) -> MenuGuard<'_> {
        self.menu_open.store(true, Ordering::Release);
        self.apply_ignore(window, false);
        MenuGuard { ctrl: self }
    }

    /// Updates OS click-through only when the wanted value flips.
    /// Never holds `ignoring` across Tauri/Win32 calls and never caches a failed call.
    #[cfg(not(target_os = "linux"))]
    pub fn apply_ignore<R: Runtime>(&self, window: &WebviewWindow<R>, ignore: bool) {
        if *self.ignoring.lock().unwrap_or_else(|e| e.into_inner()) == Some(ignore) {
            return;
        }
        if set_ignore_cursor_events_native(window, ignore).is_ok() {
            *self.ignoring.lock().unwrap_or_else(|e| e.into_inner()) = Some(ignore);
        }
    }

    /// On Linux, click-through is enforced at the compositor/X11-shape level using the
    /// exact GTK input region rather than toggling the whole 316x380 window.
    #[cfg(target_os = "linux")]
    pub fn apply_ignore<R: Runtime>(&self, window: &WebviewWindow<R>, ignore: bool) {
        let region = if ignore {
            linux::InputRegion::Empty
        } else {
            linux::InputRegion::Full
        };
        self.linux.apply_region(window, region);
    }

    #[cfg(target_os = "linux")]
    fn apply_linux_hit_region<R: Runtime>(
        &self,
        window: &WebviewWindow<R>,
        rect: Option<HitRect>,
        pad: f64,
    ) {
        let viewport = linux::logical_window_size(window);
        let region = linux::compute_input_region(rect, pad, viewport);
        self.linux.apply_region(window, region);
    }
}

#[cfg(windows)]
fn set_ignore_cursor_events_native<R: Runtime>(window: &WebviewWindow<R>, ignore: bool) -> Result<(), ()> {
    use windows_sys::Win32::Foundation::{GetLastError, SetLastError};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetWindowLongPtrW, SetWindowLongPtrW, SetWindowPos, GWL_EXSTYLE, SWP_FRAMECHANGED, SWP_NOACTIVATE,
        SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_NOZORDER, WS_EX_LAYERED, WS_EX_TRANSPARENT,
    };
    let hwnd = window.hwnd().map_err(|_| ())?.0;
    // Toggle WS_EX_TRANSPARENT | WS_EX_LAYERED directly without tao's ShowWindow(SW_SHOW),
    // which otherwise tries to activate the window on every hover enter/leave.
    // SAFETY: hwnd belongs to this live top-level window.
    unsafe {
        SetLastError(0);
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        if ex == 0 && GetLastError() != 0 {
            return Err(());
        }
        let mask = (WS_EX_TRANSPARENT | WS_EX_LAYERED) as isize;
        let next = if ignore { ex | mask } else { ex & !mask };
        if next != ex {
            SetLastError(0);
            if SetWindowLongPtrW(hwnd, GWL_EXSTYLE, next) == 0 && GetLastError() != 0 {
                return Err(());
            }
            let ok = SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_FRAMECHANGED,
            );
            if ok == 0 {
                return Err(());
            }
        }
    }
    Ok(())
}

#[cfg(all(not(windows), not(target_os = "linux")))]
fn set_ignore_cursor_events_native<R: Runtime>(window: &WebviewWindow<R>, ignore: bool) -> Result<(), ()> {
    window.set_ignore_cursor_events(ignore).map_err(|_| ())
}

#[cfg(windows)]
fn cursor_physical<R: Runtime>(_window: &WebviewWindow<R>) -> Option<(f64, f64)> {
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos;
    let mut pt = POINT { x: 0, y: 0 };
    // SAFETY: GetCursorPos only writes into the POINT we own for the duration of the call.
    let ok = unsafe { GetCursorPos(&mut pt) };
    if ok != 0 {
        Some((f64::from(pt.x), f64::from(pt.y)))
    } else {
        None
    }
}

#[cfg(target_os = "macos")]
fn cursor_physical<R: Runtime>(window: &WebviewWindow<R>) -> Option<(f64, f64)> {
    macos::cursor_physical(window)
}

#[cfg(all(not(windows), not(target_os = "linux"), not(target_os = "macos")))]
fn cursor_physical<R: Runtime>(window: &WebviewWindow<R>) -> Option<(f64, f64)> {
    window.cursor_position().ok().map(|p| (p.x, p.y))
}

#[cfg(windows)]
fn left_mouse_button_down() -> bool {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
    // SAFETY: GetAsyncKeyState takes a virtual-key code and has no pointer arguments.
    unsafe { (GetAsyncKeyState(VK_LBUTTON as i32) as u16 & 0x8000) != 0 }
}

#[cfg(windows)]
fn any_mouse_button_down() -> bool {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, VK_LBUTTON, VK_MBUTTON, VK_RBUTTON,
    };
    // SAFETY: GetAsyncKeyState takes a virtual-key code and has no pointer arguments.
    unsafe {
        (GetAsyncKeyState(VK_LBUTTON as i32) as u16 & 0x8000) != 0
            || (GetAsyncKeyState(VK_RBUTTON as i32) as u16 & 0x8000) != 0
            || (GetAsyncKeyState(VK_MBUTTON as i32) as u16 & 0x8000) != 0
    }
}

#[cfg(target_os = "macos")]
fn any_mouse_button_down() -> bool {
    macos::any_mouse_button_down()
}

#[cfg(all(not(windows), not(target_os = "linux"), not(target_os = "macos")))]
fn any_mouse_button_down() -> bool {
    false
}

/// Background hit-test loop: every 16 ms (or immediately when `set_hit_rect` updates,
/// paused while dragging or while a native menu is open) decide whether the cursor is
/// over the HUD's interactive rect, toggle click-through with hysteresis, emit hover
/// flips, and detect clicks outside the HUD when expanded.
pub async fn run_hit_test_loop<R: Runtime>(app: AppHandle<R>, ctrl: Arc<WindowCtrl>) {
    let mut tick = tokio::time::interval(HIT_TEST_EVERY);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    #[cfg(windows)]
    let mut last_fg_poll = Instant::now() - Duration::from_secs(1);
    loop {
        tokio::select! {
            _ = tick.tick() => {}
            _ = ctrl.wake_hit_test.notified() => {}
        }
        #[cfg(windows)]
        {
            crate::voice_key::poll(&app);
            if last_fg_poll.elapsed() >= Duration::from_millis(250) {
                last_fg_poll = Instant::now();
                if let Some(audio) = app.try_state::<crate::voice_audio::VoiceAudio>() {
                    audio.note_external_foreground();
                }
            }
        }

        #[cfg(target_os = "linux")]
        {
            run_hit_test_tick_linux(&app, &ctrl);
            continue;
        }

        #[cfg(not(target_os = "linux"))]
        {
            if ctrl.dragging.load(Ordering::Acquire) || ctrl.menu_open.load(Ordering::Acquire) {
                ctrl.tracker
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .note_paused(any_mouse_button_down());
                continue;
            }
            let Some(window) = app.get_webview_window(MAIN_LABEL) else {
                continue;
            };
            if !window.is_visible().unwrap_or(false) {
                *ctrl.ignoring.lock().unwrap_or_else(|e| e.into_inner()) = None;
                ctrl.tracker
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .note_hidden(any_mouse_button_down());
                continue;
            }
            let rect = ctrl.hit_rect();
            if rect.is_none() {
                ctrl.apply_ignore(&window, false);
                ctrl.tracker
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .note_paused(any_mouse_button_down());
                continue;
            }
            let origin = window.inner_position().or_else(|_| window.outer_position());
            let (Some(cursor), Ok(origin), Ok(scale)) =
                (cursor_physical(&window), origin, window.scale_factor())
            else {
                ctrl.tracker
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .note_paused(any_mouse_button_down());
                continue;
            };
            let logical = geometry::logical_cursor_in_window(cursor, (origin.x, origin.y), scale);
            let mouse_down = any_mouse_button_down();
            let step = ctrl
                .tracker
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .step(Instant::now(), rect, logical, mouse_down);
            if let Some(ignore) = step.ignore {
                ctrl.apply_ignore(&window, ignore);
            }
            if let Some(inside) = step.emit_hover {
                let _ = app.emit(EVT_HUD_HOVER, json!({ "inside": inside }));
            }
            if step.emit_collapse {
                let _ = app.emit(EVT_HUD_ACTION, json!({ "action": "collapse" }));
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn run_hit_test_tick_linux<R: Runtime>(app: &AppHandle<R>, ctrl: &WindowCtrl) {
    if ctrl.dragging.load(Ordering::Acquire) || ctrl.menu_open.load(Ordering::Acquire) {
        if let Some(window) = app.get_webview_window(MAIN_LABEL) {
            ctrl.linux.apply_region(&window, linux::InputRegion::Full);
        }
        ctrl.tracker
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .note_paused(ctrl.linux.any_mouse_button_down_if_open());
        return;
    }
    let Some(window) = app.get_webview_window(MAIN_LABEL) else {
        return;
    };
    if !window.is_visible().unwrap_or(false) {
        ctrl.linux.clear_cache();
        ctrl.tracker
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .note_hidden(ctrl.linux.any_mouse_button_down_if_open());
        return;
    }
    let rect = ctrl.hit_rect();
    if rect.is_none() {
        ctrl.linux.apply_region(&window, linux::InputRegion::Full);
        ctrl.tracker
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .note_paused(ctrl.linux.any_mouse_button_down_if_open());
        return;
    }

    // On X11/XWayland, `query_pointer` returns exact global root coords + live button mask.
    // On native Wayland, `query_pointer` returns `None`: we still enforce the exact GTK
    // input region so clicks outside the card/pill pass straight through to underlying apps,
    // while DOM pointerenter/leave and `Focused(false)` drive hover and outside collapse.
    let pointer = ctrl.linux.query_pointer();
    let origin = window.inner_position().or_else(|_| window.outer_position());
    let scale = window.scale_factor();

    let (Some(pointer), Ok(origin), Ok(scale)) = (pointer, origin, scale) else {
        ctrl.apply_linux_hit_region(&window, rect, geometry::HIT_PADDING);
        ctrl.tracker
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .note_paused(false);
        return;
    };

    let logical =
        geometry::logical_cursor_in_window((pointer.x, pointer.y), (origin.x, origin.y), scale);
    let step = ctrl
        .tracker
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .step(Instant::now(), rect, logical, pointer.any_down);

    // Match Windows hysteresis: HIT_LEAVE_PADDING while cursor is inside, HIT_PADDING outside.
    // Outside this rect, GTK/GDK input shape lets every click pass directly to apps underneath.
    let pad = match step.ignore {
        Some(false) => geometry::HIT_LEAVE_PADDING,
        Some(true) | None => geometry::HIT_PADDING,
    };
    ctrl.apply_linux_hit_region(&window, rect, pad);

    if let Some(inside) = step.emit_hover {
        let _ = app.emit(EVT_HUD_HOVER, json!({ "inside": inside }));
    }
    if step.emit_collapse {
        let _ = app.emit(EVT_HUD_ACTION, json!({ "action": "collapse" }));
    }
}

// A voice drag or resting pill must not take keyboard focus away from the editor
// that receives the finished transcript. Normal card controls can still focus.
// Returns true when WS_EX_NOACTIVATE was just cleared (entering the card).
#[cfg(windows)]
pub fn preserve_voice_focus<R: Runtime>(window: &WebviewWindow<R>, preserve: bool) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetWindowLongPtrW, SetWindowLongPtrW, GWL_EXSTYLE, WS_EX_NOACTIVATE,
    };
    let Ok(handle) = window.hwnd() else { return false };
    // SAFETY: only the activation bit of our own top-level window changes.
    unsafe {
        let ex = GetWindowLongPtrW(handle.0, GWL_EXSTYLE);
        let mask = WS_EX_NOACTIVATE as isize;
        let next = if preserve { ex | mask } else { ex & !mask };
        if ex != next {
            SetWindowLongPtrW(handle.0, GWL_EXSTYLE, next);
            return !preserve;
        }
    }
    false
}

#[cfg(target_os = "linux")]
pub use linux::preserve_voice_focus;

/// Another topmost window may have covered the pill since its last event.
/// Reassert z-order for a visible alert without showing a hidden HUD or taking focus.
#[cfg(windows)]
pub fn raise_notice<R: Runtime>(window: &WebviewWindow<R>) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SetWindowPos, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE,
    };
    let Ok(handle) = window.hwnd() else { return };
    // SAFETY: this changes only the z-order of our own live window.
    unsafe {
        SetWindowPos(handle.0, HWND_TOPMOST, 0, 0, 0, 0,
            SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOOWNERZORDER);
    }
}

#[cfg(target_os = "linux")]
pub use linux::raise_notice;
#[cfg(target_os = "macos")]
pub use macos::raise_notice;

pub async fn start_pill_drag<R: Runtime>(
    window: &WebviewWindow<R>,
    ctrl: &WindowCtrl,
    config: &ConfigStore,
    reduced_motion: bool,
    grab: (f64, f64),
    on_dock: impl Fn(&PublicHudConfig),
) -> Result<(), String> {
    if ctrl.dragging.swap(true, Ordering::AcqRel) {
        return Err("A drag is already in progress.".into());
    }
    let _guard = AtomicFlagGuard { flag: &ctrl.dragging, wake: Some(&ctrl.wake_hit_test) };
    ctrl.apply_ignore(window, false);

    #[cfg(windows)]
    let (monitor, edge) = {
        let original = config.public();
        follow_pointer(window, original.edge, grab, reduced_motion, |_| {
            let (x, y) = cursor_physical(window)?;
            Some(((x.round() as i32, y.round() as i32), left_mouse_button_down()))
        }, |edge| {
            let mut preview = config.public();
            preview.edge = edge;
            on_dock(&preview);
        }).await?
    };

    #[cfg(target_os = "linux")]
    let (monitor, edge) = {
        let original = config.public();
        if ctrl.linux.query_pointer().is_some() {
            follow_pointer(
                window,
                original.edge,
                grab,
                reduced_motion,
                |_| {
                    let p = ctrl.linux.query_pointer()?;
                    Some(((p.x.round() as i32, p.y.round() as i32), p.left_down))
                },
                |edge| {
                    let mut preview = config.public();
                    preview.edge = edge;
                    on_dock(&preview);
                },
            )
            .await?
        } else {
            // Pure Wayland: global cursor polling and client-side move are protocol-restricted.
            // Delegate interactive move to the compositor and preserve edge unless real coords exist.
            start_fallback_drag(window, ctrl, original.edge, false).await?
        }
    };

    #[cfg(target_os = "macos")]
    let (monitor, edge) = {
        let original = config.public();
        if macos::cursor_logical().is_some() {
            follow_pointer_macos(window, original.edge, grab, reduced_motion, |edge| {
                let mut preview = config.public();
                preview.edge = edge;
                on_dock(&preview);
            })
            .await?
        } else {
            start_fallback_drag(window, ctrl, original.edge, true).await?
        }
    };

    #[cfg(all(not(windows), not(target_os = "linux"), not(target_os = "macos")))]
    let (monitor, edge) = {
        let _ = (reduced_motion, grab);
        start_fallback_drag(window, ctrl, config.public().edge, true).await?
    };

    // Write only the final position, even if the pointer visits several edges.
    let (public, _) = place(window, ctrl, config, &monitor, edge, true)?;
    on_dock(&public);
    Ok(())
}

#[cfg(windows)]
pub(crate) async fn follow_pointer<R: Runtime>(
    window: &WebviewWindow<R>,
    initial: Edge,
    grab: (f64, f64),
    reduced_motion: bool,
    mut input: impl FnMut(Duration) -> Option<((i32, i32), bool)>,
    mut orient: impl FnMut(Edge),
) -> Result<(tauri::Monitor, Edge), String> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SetWindowPos, SWP_NOACTIVATE, SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_NOZORDER,
    };
    let hwnd = window.hwnd().map_err(|e| e.to_string())?.0 as isize;
    let monitors = window.available_monitors().map_err(|e| e.to_string())?;
    let mut monitor = window.current_monitor().ok().flatten()
        .or_else(|| monitors.first().cloned()).ok_or("No monitor found.")?;
    let start = window.outer_position().map_err(|e| e.to_string())?;
    let mut previous = (start.x, start.y);
    let mut motion = geometry::DragMotion::new(initial, previous, grab);
    let mut edge = initial;
    let mut cursor = None;
    let mut held = true;
    let started = Instant::now();
    loop {
        let elapsed = started.elapsed();
        if held {
            if let Some((point, down)) = input(elapsed) {
                cursor = Some(point);
                held = down && elapsed < DRAG_MAX;
                if let Some(m) = monitors.iter().find(|m| {
                    let p = m.position();
                    let size = m.size();
                    PhysRect { x: p.x, y: p.y, width: size.width, height: size.height }
                        .contains_point(point.0, point.1)
                }) { monitor = m.clone(); }
            } else {
                held = false;
            }
        }
        let Some(point) = cursor else { return Ok((monitor, initial)) };
        let step = motion.step(to_phys_rect(&monitor), monitor.scale_factor(), point, held, elapsed, reduced_motion);
        if step.edge != edge {
            edge = step.edge;
            orient(edge);
        }
        if previous != step.position {
            // SAFETY: move our own live HWND without activating it or changing
            // its stacking order. The normal placement pass reconciles DPI.
            let ok = unsafe {
                SetWindowPos(hwnd as _, std::ptr::null_mut(), step.position.0, step.position.1,
                    0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_NOACTIVATE)
            };
            if ok == 0 { break; }
            previous = step.position;
        }
        if step.done { break; }
        tokio::time::sleep(Duration::from_millis(7)).await;
    }
    Ok((monitor, edge))
}

#[cfg(target_os = "linux")]
pub(crate) async fn follow_pointer<R: Runtime>(
    window: &WebviewWindow<R>,
    initial: Edge,
    grab: (f64, f64),
    reduced_motion: bool,
    mut input: impl FnMut(Duration) -> Option<((i32, i32), bool)>,
    mut orient: impl FnMut(Edge),
) -> Result<(tauri::Monitor, Edge), String> {
    let monitors = window.available_monitors().map_err(|e| e.to_string())?;
    let mut monitor = window
        .current_monitor()
        .ok()
        .flatten()
        .or_else(|| monitors.first().cloned())
        .ok_or("No monitor found.")?;
    let start = window.outer_position().map_err(|e| e.to_string())?;
    let mut previous = (start.x, start.y);
    let mut motion = geometry::DragMotion::new(initial, previous, grab);
    let mut edge = initial;
    let mut cursor = None;
    let mut held = true;
    let started = Instant::now();
    loop {
        let elapsed = started.elapsed();
        if held {
            if let Some((point, down)) = input(elapsed) {
                cursor = Some(point);
                held = down && elapsed < DRAG_MAX;
                if let Some(m) = monitors.iter().find(|m| {
                    let p = m.position();
                    let size = m.size();
                    PhysRect { x: p.x, y: p.y, width: size.width, height: size.height }
                        .contains_point(point.0, point.1)
                }) {
                    monitor = m.clone();
                }
            } else {
                held = false;
            }
        }
        let Some(point) = cursor else {
            return Ok((monitor, initial));
        };
        let step = motion.step(
            to_phys_rect(&monitor),
            monitor.scale_factor(),
            point,
            held,
            elapsed,
            reduced_motion,
        );
        if step.edge != edge {
            edge = step.edge;
            orient(edge);
        }
        if previous != step.position {
            if window
                .set_position(PhysicalPosition::new(step.position.0, step.position.1))
                .is_err()
            {
                break;
            }
            previous = step.position;
        }
        if step.done {
            break;
        }
        tokio::time::sleep(Duration::from_millis(8)).await;
    }
    Ok((monitor, edge))
}

#[cfg(target_os = "macos")]
async fn follow_pointer_macos<R: Runtime>(
    window: &WebviewWindow<R>,
    initial: Edge,
    grab: (f64, f64),
    reduced_motion: bool,
    mut orient: impl FnMut(Edge),
) -> Result<(tauri::Monitor, Edge), String> {
    let monitors = window.available_monitors().map_err(|e| e.to_string())?;
    let mut monitor = window
        .current_monitor()
        .ok()
        .flatten()
        .or_else(|| monitors.first().cloned())
        .ok_or("No monitor found.")?;
    let start = window.outer_position().map_err(|e| e.to_string())?;
    let mut previous = (start.x, start.y);
    let mut motion = geometry::DragMotion::new(initial, previous, grab);
    let mut edge = initial;
    let mut cursor = None;
    let mut held = true;
    let started = Instant::now();
    loop {
        let elapsed = started.elapsed();
        if held {
            if let Some((lx, ly)) = macos::cursor_logical() {
                if let Some(m) = monitors.iter().find(|m| {
                    let s = safe_scale(m.scale_factor());
                    let p = m.position();
                    let size = m.size();
                    PhysRect { x: p.x, y: p.y, width: size.width, height: size.height }
                        .contains_point((lx * s).round() as i32, (ly * s).round() as i32)
                }) {
                    monitor = m.clone();
                }
                let s = safe_scale(monitor.scale_factor());
                cursor = Some(((lx * s).round() as i32, (ly * s).round() as i32));
                held = macos::left_mouse_button_down() && elapsed < DRAG_MAX;
            } else {
                held = false;
            }
        }
        let Some(point) = cursor else {
            return Ok((monitor, initial));
        };
        let scale = safe_scale(monitor.scale_factor());
        let step = motion.step(
            to_phys_rect(&monitor),
            scale,
            point,
            held,
            elapsed,
            reduced_motion,
        );
        if step.edge != edge {
            edge = step.edge;
            orient(edge);
        }
        if previous != step.position {
            // Pass logical coordinates so dragging across mixed-DPI macOS displays
            // never applies the source screen's backing scale factor to the target screen.
            let target = LogicalPosition::new(
                f64::from(step.position.0) / scale,
                f64::from(step.position.1) / scale,
            );
            if window.set_position(target).is_err() {
                break;
            }
            previous = step.position;
        }
        if step.done {
            break;
        }
        tokio::time::sleep(Duration::from_millis(8)).await;
    }
    Ok((monitor, edge))
}

#[cfg(not(windows))]
async fn start_fallback_drag<R: Runtime>(
    window: &WebviewWindow<R>,
    ctrl: &WindowCtrl,
    initial_edge: Edge,
    trust_cursor_pos: bool,
) -> Result<(tauri::Monitor, Edge), String> {
    let started = Instant::now();
    let before_pos = window.outer_position().ok().map(|p| (p.x, p.y));
    let _ = window.start_dragging();
    loop {
        let elapsed = started.elapsed();
        if elapsed >= DRAG_MAX {
            break;
        }
        match ctrl.last_moved() {
            Some(moved) if moved >= started => {
                if moved.elapsed() >= FALLBACK_DRAG_IDLE_SETTLE {
                    break;
                }
            }
            _ => {
                if elapsed >= FALLBACK_DRAG_INITIAL_WAIT {
                    break;
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(16)).await;
    }

    if trust_cursor_pos {
        if let Some((x, y)) = fallback_cursor_physical(window) {
            if let Some(monitor) = window
                .monitor_from_point(x, y)
                .ok()
                .flatten()
                .or_else(|| window.current_monitor().ok().flatten())
                .or_else(|| window.primary_monitor().ok().flatten())
            {
                let edge =
                    geometry::nearest_edge(to_phys_rect(&monitor), (x.round() as i32, y.round() as i32));
                return Ok((monitor, edge));
            }
        }
    }

    let monitor = window
        .current_monitor()
        .ok()
        .flatten()
        .or_else(|| window.primary_monitor().ok().flatten())
        .ok_or("No monitor found.")?;
    let after_pos = window.outer_position().ok().map(|p| (p.x, p.y));
    let edge = match (before_pos, after_pos, window.inner_size().ok()) {
        (before, Some(after), Some(size)) if before != Some(after) && (after.0 != 0 || after.1 != 0) => {
            let cx = after.0 + (size.width as i32) / 2;
            let cy = after.1 + (size.height as i32) / 2;
            geometry::nearest_edge(to_phys_rect(&monitor), (cx, cy))
        }
        _ => initial_edge,
    };
    Ok((monitor, edge))
}

#[cfg(not(windows))]
fn fallback_cursor_physical<R: Runtime>(window: &WebviewWindow<R>) -> Option<(f64, f64)> {
    #[cfg(target_os = "macos")]
    {
        return cursor_physical(window);
    }
    #[cfg(not(target_os = "macos"))]
    {
        window.cursor_position().ok().map(|p| (p.x, p.y))
    }
}

#[cfg(target_os = "macos")]
fn safe_scale(scale: f64) -> f64 {
    if scale.is_finite() && scale > 0.0 { scale } else { 1.0 }
}

fn to_phys_rect(m: &tauri::Monitor) -> PhysRect {
    let wa = m.work_area();
    PhysRect { x: wa.position.x, y: wa.position.y, width: wa.size.width, height: wa.size.height }
}

#[cfg(windows)]
fn apply_window_bounds<R: Runtime>(
    window: &WebviewWindow<R>,
    ctrl: &WindowCtrl,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    _monitor_scale: f64,
) -> Result<bool, String> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SetWindowPos, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_NOZORDER,
    };

    let current_pos = window.outer_position().ok().map(|p| (p.x, p.y));
    let current_size = window.inner_size().ok().map(|s| (s.width, s.height));
    let diff = geometry::bounds_diff(current_pos, current_size, (x, y), (width, height));
    if !diff.any() {
        return Ok(false);
    }

    ctrl.placing.store(true, Ordering::Release);
    let _guard = AtomicFlagGuard { flag: &ctrl.placing, wake: None };

    let hwnd = window.hwnd().map_err(|e| format!("Cannot access HUD window handle: {e}"))?.0;
    let apply_once = |diff: geometry::BoundsDiff| -> Result<(), String> {
        let (dx, dy) = match (window.outer_size().ok(), window.inner_size().ok()) {
            (Some(outer), Some(inner)) => (outer.width.saturating_sub(inner.width), outer.height.saturating_sub(inner.height)),
            _ => (0, 0),
        };
        let mut flags = SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER;
        if !diff.needs_move {
            flags |= SWP_NOMOVE;
        }
        if !diff.needs_resize {
            flags |= SWP_NOSIZE;
        }
        // SAFETY: hwnd belongs to this live top-level window; synchronous SetWindowPos
        // applies move + size atomically in one compositor update without stealing focus.
        let ok = unsafe {
            SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                x,
                y,
                width.saturating_add(dx) as i32,
                height.saturating_add(dy) as i32,
                flags,
            )
        };
        if ok == 0 {
            Err("Cannot position the HUD window.".into())
        } else {
            Ok(())
        }
    };

    apply_once(diff)?;

    // Moving across monitors with different DPI triggers WM_DPICHANGED inside tao, which
    // may overwrite the rect with Windows' suggested scale. Re-verify once on the target DPI.
    let after_pos = window.outer_position().ok().map(|p| (p.x, p.y));
    let after_size = window.inner_size().ok().map(|s| (s.width, s.height));
    let remaining = geometry::bounds_diff(after_pos, after_size, (x, y), (width, height));
    if remaining.any() {
        apply_once(remaining)?;
    }

    Ok(true)
}

#[cfg(target_os = "linux")]
fn apply_window_bounds<R: Runtime>(
    window: &WebviewWindow<R>,
    ctrl: &WindowCtrl,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    _monitor_scale: f64,
) -> Result<bool, String> {
    let current_pos = window.outer_position().ok().map(|p| (p.x, p.y));
    let current_size = window.inner_size().ok().map(|s| (s.width, s.height));
    let diff = geometry::bounds_diff(current_pos, current_size, (x, y), (width, height));
    if !diff.any() {
        return Ok(false);
    }
    ctrl.placing.store(true, Ordering::Release);
    let _guard = AtomicFlagGuard { flag: &ctrl.placing, wake: None };
    if diff.needs_resize {
        // GTK3 may ignore `gtk_window_resize` while `resizable == false`; temporarily unlock.
        let was_resizable = window.is_resizable().unwrap_or(false);
        if !was_resizable {
            let _ = window.set_resizable(true);
        }
        let res = window
            .set_size(PhysicalSize::new(width, height))
            .map_err(|e| format!("Cannot size the HUD: {e}"));
        if !was_resizable {
            let _ = window.set_resizable(false);
        }
        res?;
    }
    if diff.needs_move {
        window
            .set_position(PhysicalPosition::new(x, y))
            .map_err(|e| format!("Cannot move the HUD: {e}"))?;
    }
    ctrl.clear_ignore_cache();
    Ok(true)
}

#[cfg(target_os = "macos")]
fn apply_window_bounds<R: Runtime>(
    window: &WebviewWindow<R>,
    ctrl: &WindowCtrl,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    monitor_scale: f64,
) -> Result<bool, String> {
    let current_pos = window.outer_position().ok().map(|p| (p.x, p.y));
    let current_size = window.inner_size().ok().map(|s| (s.width, s.height));
    let diff = geometry::bounds_diff(current_pos, current_size, (x, y), (width, height));
    if !diff.any() {
        return Ok(false);
    }
    ctrl.placing.store(true, Ordering::Release);
    let _guard = AtomicFlagGuard { flag: &ctrl.placing, wake: None };
    let scale = safe_scale(monitor_scale);
    if diff.needs_resize {
        window
            .set_size(LogicalSize::new(f64::from(width) / scale, f64::from(height) / scale))
            .map_err(|e| format!("Cannot size the HUD: {e}"))?;
    }
    if diff.needs_move {
        window
            .set_position(LogicalPosition::new(f64::from(x) / scale, f64::from(y) / scale))
            .map_err(|e| format!("Cannot move the HUD: {e}"))?;
    }
    Ok(true)
}

#[cfg(all(not(windows), not(target_os = "linux"), not(target_os = "macos")))]
fn apply_window_bounds<R: Runtime>(
    window: &WebviewWindow<R>,
    ctrl: &WindowCtrl,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    _monitor_scale: f64,
) -> Result<bool, String> {
    let current_pos = window.outer_position().ok().map(|p| (p.x, p.y));
    let current_size = window.inner_size().ok().map(|s| (s.width, s.height));
    let diff = geometry::bounds_diff(current_pos, current_size, (x, y), (width, height));
    if !diff.any() {
        return Ok(false);
    }
    ctrl.placing.store(true, Ordering::Release);
    let _guard = AtomicFlagGuard { flag: &ctrl.placing, wake: None };
    if diff.needs_move {
        window.set_position(PhysicalPosition::new(x, y)).map_err(|e| format!("Cannot move the HUD: {e}"))?;
    }
    if diff.needs_resize {
        window.set_size(PhysicalSize::new(width, height)).map_err(|e| format!("Cannot size the HUD: {e}"))?;
    }
    Ok(true)
}

fn place<R: Runtime>(
    window: &WebviewWindow<R>,
    ctrl: &WindowCtrl,
    config: &ConfigStore,
    monitor: &tauri::Monitor,
    edge: Edge,
    collapse_expected: bool,
) -> Result<(PublicHudConfig, bool), String> {
    let scale = monitor.scale_factor();
    let p = geometry::snap_position(edge, to_phys_rect(monitor), scale);
    let moved_or_resized = apply_window_bounds(window, ctrl, p.x, p.y, p.width, p.height, scale)?;
    let (public, change) = config.update(|c| {
        c.edge = edge;
        c.window_pos = Some(WindowPos { x: p.x, y: p.y });
    })?;
    // A drag already sent its geometry before the glide. Do not start a
    // second settle interval waiting for a hit rectangle that already arrived.
    if !collapse_expected && (moved_or_resized || change.any) {
        ctrl.note_repositioned(false);
    }
    Ok((public, change.any))
}

pub fn snap_window_edge<R: Runtime>(
    app: &AppHandle<R>,
    ctrl: &WindowCtrl,
    config: &ConfigStore,
    edge: Edge,
) -> Result<PublicHudConfig, String> {
    let window = app.get_webview_window(MAIN_LABEL).ok_or("The HUD window is gone.")?;
    let monitor = window
        .current_monitor()
        .ok()
        .flatten()
        .or_else(|| window.primary_monitor().ok().flatten())
        .ok_or("No monitor found.")?;
    let (public, _) = place(&window, ctrl, config, &monitor, edge, false)?;
    Ok(public)
}

pub fn resnap_after_dpi_change<R: Runtime>(
    window: &WebviewWindow<R>,
    ctrl: &WindowCtrl,
    config: &ConfigStore,
) -> Option<PublicHudConfig> {
    if ctrl.dragging.load(Ordering::Acquire) || ctrl.is_placing() {
        return None;
    }
    let monitor = window.current_monitor().ok().flatten().or_else(|| window.primary_monitor().ok().flatten())?;
    let cfg = config.snapshot();
    match place(window, ctrl, config, &monitor, cfg.edge, false) {
        Ok((public, changed)) => changed.then_some(public),
        Err(e) => {
            eprintln!("pulse: DPI re-snap failed: {e}");
            None
        }
    }
}

pub fn restore_position<R: Runtime>(app: &AppHandle<R>, ctrl: &WindowCtrl, config: &ConfigStore) {
    let Some(window) = app.get_webview_window(MAIN_LABEL) else { return };
    #[cfg(target_os = "linux")]
    ctrl.linux.configure_widget_window(&window);
    #[cfg(target_os = "macos")]
    macos::configure_widget_window(&window);

    let cfg = config.snapshot();
    let saved = cfg.window_pos.and_then(|pos| {
        window
            .available_monitors()
            .ok()?
            .into_iter()
            .find(|monitor| {
                let origin = monitor.position();
                let size = monitor.size();
                PhysRect { x: origin.x, y: origin.y, width: size.width, height: size.height }
                    .contains_point(pos.x, pos.y)
            })
    });
    let result = if let Some(monitor) = saved {
        place(&window, ctrl, config, &monitor, cfg.edge, false).map(|(p, _)| p)
    } else {
        snap_window_edge(app, ctrl, config, cfg.edge)
    };
    if let Err(e) = result {
        eprintln!("pulse: initial placement failed: {e}");
    }
}
