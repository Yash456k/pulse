//! Modifier chords aren't supported by RegisterHotKey. Sample their state
//! with the existing hit-test timer. Ordinary shortcuts use RegisterHotKey.
use super::*;
use std::sync::Mutex;
#[cfg(any(windows, test))]
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Debug)]
enum Binding {
    Off,
    Modifiers(u16, u16),
    Regular(Shortcut),
}

fn parse(name: &str) -> Result<Binding, String> {
    use Binding::*;
    // Virtual key codes (VK_CONTROL, VK_LMENU, VK_SHIFT and right-hand variants).
    match name {
        "Off" => Ok(Off),
        "Ctrl+Alt" => Ok(Modifiers(0x11, 0xa4)), // Right Alt may synthesize Ctrl (AltGr).
        "Ctrl+Shift" => Ok(Modifiers(0x11, 0x10)),
        "Alt+Shift" => Ok(Modifiers(0xa4, 0x10)),
        "ControlRight" => Ok(Modifiers(0xa3, 0)),
        "AltRight" => Ok(Modifiers(0xa5, 0)),
        "ShiftRight" => Ok(Modifiers(0xa1, 0)),
        _ => {
            let code = name.rsplit('+').next().unwrap_or("");
            let function = code
                .strip_prefix('F')
                .and_then(|n| n.parse::<u8>().ok())
                .is_some_and(|n| (1..=24).contains(&n));
            if code == "F12"
                || code.ends_with("Lock")
                || (!function && !name.starts_with("Ctrl+") && !name.starts_with("Alt+"))
            {
                return Err("Use Ctrl or Alt with a key, or a function key other than F12.".into());
            }
            let key = name
                .parse::<Shortcut>()
                .map_err(|_| "Unsupported shortcut. Try another key.")?;
            if key == toggle_shortcut() || key == quick_command_shortcut() {
                return Err("Pulse already uses this shortcut. Choose another.".into());
            }
            Ok(Regular(key))
        }
    }
}

#[derive(Default, Debug)]
enum Chord {
    #[cfg(any(windows, test))]
    Idle,
    #[cfg(any(windows, test))]
    Pending(Instant),
    #[cfg(any(windows, test))]
    Held,
    #[default]
    Blocked,
}

#[cfg(any(windows, test))]
#[derive(Debug, PartialEq)]
enum Event {
    Press,
    Release,
    Tap,
}

#[cfg(any(windows, test))]
impl Chord {
    fn sample(&mut self, now: Instant, all: bool, any: bool, extra: bool) -> Option<Event> {
        use Chord::*;
        let rest = if any { Blocked } else { Idle };
        match self {
            Held if !all => {
                *self = rest;
                return Some(Event::Release);
            }
            Held => {}
            Blocked | Idle | Pending(_) if extra => *self = rest,
            Blocked if !any => *self = Idle,
            Idle if all => *self = Pending(now),
            Pending(_) if !all => {
                *self = rest;
                return Some(Event::Tap);
            }
            Pending(t) if now.duration_since(*t) >= Duration::from_millis(90) => {
                *self = Held;
                return Some(Event::Press);
            }
            _ => {}
        }
        None
    }
}

#[derive(Clone, Serialize)]
pub(crate) struct Status {
    shortcut: String,
    ready: bool,
    platform: &'static str,
}

#[derive(Default)]
struct Inner {
    current: Option<(Status, Binding)>,
    capturing: bool,
    chord: Chord,
}
#[derive(Default)]
pub(crate) struct VoiceKey {
    state: Mutex<Inner>,
    changing: Mutex<()>,
    pub held: std::sync::atomic::AtomicBool,
}

impl VoiceKey {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn status(&self) -> Status {
        self.lock()
            .current
            .as_ref()
            .map(|(s, _)| s.clone())
            .unwrap_or(Status {
                shortcut: "Off".into(),
                platform: std::env::consts::OS,
                ready: false,
            })
    }
    pub fn route(&self, shortcut: &Shortcut) -> Option<bool> {
        let state = self.lock();
        if state.capturing {
            return None;
        }
        Some(matches!(&state.current, Some((_,Binding::Regular(k))) if k == shortcut))
    }
}

fn register<R: Runtime>(app: &AppHandle<R>, binding: Binding) -> Result<(), String> {
    if !cfg!(windows) && matches!(binding, Binding::Modifiers(..)) {
        return Err("Add a key to Ctrl or Alt, or choose a function key.".into());
    }
    if let Binding::Regular(key) = binding {
        app.global_shortcut()
            .register(key)
            .map_err(|_| "Shortcut unavailable. Choose another.")?;
    }
    Ok(())
}

pub fn init<R: Runtime>(app: &AppHandle<R>) {
    let shortcut = app.state::<AppState>().config.snapshot().voice_shortcut;
    let binding = parse(&shortcut).unwrap_or(Binding::Off);
    let ready = (binding != Binding::Off || shortcut == "Off") && register(app, binding).is_ok();
    app.state::<VoiceKey>().lock().current = Some((
        Status {
            shortcut,
            ready,
            platform: std::env::consts::OS,
        },
        binding,
    ));
}

#[tauri::command]
pub fn voice_get_shortcut(key: State<'_, VoiceKey>) -> Status {
    key.status()
}

#[tauri::command]
pub fn voice_shortcut_ready(key: State<'_, VoiceKey>) -> bool {
    key.status().ready
}

#[tauri::command]
pub fn voice_capture_shortcut(key: State<'_, VoiceKey>, active: bool) {
    let mut state = key.lock();
    state.capturing = active;
    state.chord = Chord::Blocked;
}

#[tauri::command]
pub async fn voice_set_shortcut(app: AppHandle, shortcut: String) -> Result<Status, String> {
    let key = app.state::<VoiceKey>();
    let _guard = key
        .changing
        .try_lock()
        .map_err(|_| "Shortcut change in progress.")?;
    let binding = parse(&shortcut)?;
    let old = key.lock().current.clone();
    if let Some((status, previous)) = &old {
        if status.ready && binding == *previous {
            return Ok(status.clone());
        }
    }
    register(&app, binding)?;
    if let Err(e) = app
        .state::<AppState>()
        .config
        .update(|c| c.voice_shortcut = shortcut.clone())
    {
        if let Binding::Regular(k) = binding {
            let _ = app.global_shortcut().unregister(k);
        }
        return Err(e);
    }
    let status = Status {
        shortcut,
        ready: true,
        platform: std::env::consts::OS,
    };
    {
        let mut state = key.lock();
        state.current = Some((status.clone(), binding));
        state.chord = Chord::Blocked;
        key.held.store(false, std::sync::atomic::Ordering::Release);
    }
    if let Some((prev, Binding::Regular(k))) = old {
        if prev.ready {
            let _ = app.global_shortcut().unregister(k);
        }
    }
    Ok(status)
}

#[cfg(windows)]
pub fn poll<R: Runtime>(app: &AppHandle<R>) {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
    fn down(vk: u16) -> bool {
        // SAFETY: reads the current down bit of a virtual key, no event stream.
        unsafe { GetAsyncKeyState(vk as i32) < 0 }
    }
    let key = app.state::<VoiceKey>();
    let event = {
        let mut s = key.lock();
        if s.capturing {
            return;
        }
        let Some((_, Binding::Modifiers(a, b))) = s.current else {
            return;
        };
        let (first, second) = (down(a), b != 0 && down(b));
        let all = first && (b == 0 || second);
        let any = first || second;
        // Only check for a competing shortcut while arming a chord.
        let extra = (all || matches!(s.chord, Chord::Pending(_)))
            && !matches!(s.chord, Chord::Held | Chord::Blocked)
            && (0x08..=0xfe).any(|vk| {
                let modifier = match vk {
                    0xa0 | 0xa1 => 0x10,
                    0xa2 | 0xa3 => 0x11,
                    0xa4 | 0xa5 => 0x12,
                    _ => vk,
                };
                !(0x10..=0x12).contains(&vk)
                    && vk != a
                    && vk != b
                    && modifier != a
                    && modifier != b
                    && down(vk)
            });
        s.chord.sample(Instant::now(), all, any, extra)
    };
    if matches!(event, Some(Event::Press | Event::Tap)) {
        handle_voice(app, true);
    }
    if matches!(event, Some(Event::Release | Event::Tap)) {
        handle_voice(app, false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn modifier_and_registered_shortcuts() {
        for name in [
            "Ctrl+Alt",
            "Ctrl+Shift",
            "Alt+Shift",
            "ControlRight",
            "ShiftRight",
            "AltRight",
            "Off",
            "F8",
            "Ctrl+KeyD",
            "Ctrl+Alt+Space",
        ] {
            assert!(parse(name).is_ok(), "{name}");
        }
        for name in [
            "KeyD",
            "Shift+KeyD",
            "Alt+Space",
            "Alt+Shift+Space",
            "F12",
            "Ctrl+F12",
        ] {
            assert!(parse(name).is_err(), "{name}");
        }
    }
    #[test]
    fn quick_tap_repeat_hold_and_rearm() {
        let mut chord = Chord::default();
        let start = Instant::now();
        let mut sample =
            |ms, all, any, extra| chord.sample(start + Duration::from_millis(ms), all, any, extra);
        assert_eq!(sample(0, true, true, false), None);
        assert_eq!(sample(10, false, false, false), None);
        assert_eq!(sample(15, true, true, false), None);
        assert_eq!(sample(40, false, true, false), Some(Event::Tap));
        assert_eq!(sample(45, true, true, false), None);
        assert_eq!(sample(60, false, false, false), None);
        assert_eq!(sample(70, true, true, false), None);
        assert_eq!(sample(180, true, true, false), Some(Event::Press));
        assert_eq!(sample(220, true, true, false), None);
        assert_eq!(sample(240, false, true, false), Some(Event::Release));
        assert_eq!(sample(245, false, false, false), None);
        assert_eq!(sample(300, true, true, false), None);
        assert_eq!(sample(350, true, true, true), None);
        assert_eq!(sample(500, true, true, false), None);
        assert_eq!(sample(550, false, false, false), None);
    }
}
