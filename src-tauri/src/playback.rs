//! Silence other Windows applications while recording. A small, windowless
//! process owns the mute changes so a parent crash also closes the pipe and
//! restores playback. Neither microphone nor master output volume is changed.
use std::collections::HashMap;
use std::io::{Read, Write};
use std::os::windows::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use windows::core::Interface;
use windows::Win32::Foundation::S_OK;
use windows::Win32::Media::Audio::{
    eRender, AudioSessionStateActive, IAudioSessionControl2, IAudioSessionManager2,
    IMMDeviceEnumerator, ISimpleAudioVolume, MMDeviceEnumerator, DEVICE_STATE_ACTIVE,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    COINIT_MULTITHREADED,
};

const ARG: &str = "--pulse-playback-guard";
const START: &[u8; 8] = b"pulse-m1";

pub(crate) struct Guard(Child);

impl Guard {
    pub fn start() -> Option<Self> {
        let mut child = Command::new(std::env::current_exe().ok()?)
            .arg(ARG)
            .creation_flags(0x08000000) // CREATE_NO_WINDOW
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let pipe = child.stdin.as_mut()?;
        pipe.write_all(START).ok()?;
        pipe.write_all(&std::process::id().to_le_bytes()).ok()?;
        Some(Self(child))
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        drop(self.0.stdin.take());
        // Usually just a few milliseconds. Never kill a slow restorer.
        let until = Instant::now() + Duration::from_millis(80);
        while Instant::now() < until && matches!(self.0.try_wait(), Ok(None)) {
            std::thread::sleep(Duration::from_millis(3));
        }
    }
}

trait Volume {
    fn muted(&self) -> Option<bool>;
    fn set(&self, mute: bool) -> bool;
}

impl Volume for ISimpleAudioVolume {
    fn muted(&self) -> Option<bool> {
        unsafe { self.GetMute() }.ok().map(|b| b.as_bool())
    }
    fn set(&self, mute: bool) -> bool {
        unsafe { self.SetMute(mute, std::ptr::null()) }.is_ok()
    }
}

// None means it was already muted or the user overrode us. Never undo either.
struct Muted<V: Volume>(HashMap<String, Option<V>>);

impl<V: Volume> Muted<V> {
    fn observe(&mut self, id: String, volume: V) {
        use std::collections::hash_map::Entry;
        match self.0.entry(id) {
            Entry::Occupied(mut entry) => {
                if entry.get().is_some() && volume.muted() == Some(false) {
                    entry.insert(None);
                }
            }
            Entry::Vacant(entry) => match volume.muted() {
                Some(true) => {
                    entry.insert(None);
                }
                Some(false) if volume.set(true) => {
                    entry.insert(Some(volume));
                }
                _ => {}
            },
        }
    }
}

impl<V: Volume> Drop for Muted<V> {
    fn drop(&mut self) {
        for volume in self.0.values().flatten() {
            if volume.muted() != Some(false) {
                for _ in 0..3 {
                    if volume.set(false) {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        }
    }
}

fn scan(devices: &IMMDeviceEnumerator, parent: u32, muted: &mut Muted<ISimpleAudioVolume>) {
    // All interfaces are obtained, used and released on this one COM thread.
    // Re-enumerate to catch audio started mid-dictation or moved to headphones.
    unsafe {
        let Ok(outputs) = devices.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) else {
            return;
        };
        for index in 0..outputs.GetCount().unwrap_or(0) {
            let Ok(device) = outputs.Item(index) else {
                continue;
            };
            let Ok(manager) = device.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) else {
                continue;
            };
            let Ok(sessions) = manager.GetSessionEnumerator() else {
                continue;
            };
            for i in 0..sessions.GetCount().unwrap_or(0) {
                let Ok(control) = sessions.GetSession(i) else {
                    continue;
                };
                if control.GetState().ok() != Some(AudioSessionStateActive) {
                    continue;
                }
                let Ok(session) = control.cast::<IAudioSessionControl2>() else {
                    continue;
                };
                let Ok(pid) = session.GetProcessId() else {
                    continue;
                };
                if pid == 0 || pid == parent || session.IsSystemSoundsSession() == S_OK {
                    continue;
                }
                let Ok(volume) = session.cast::<ISimpleAudioVolume>() else {
                    continue;
                };
                let Ok(raw) = session.GetSessionInstanceIdentifier() else {
                    continue;
                };
                let id = raw.to_string();
                CoTaskMemFree(Some(raw.0.cast()));
                if let Ok(id) = id {
                    muted.observe(id, volume);
                }
            }
        }
    }
}

pub fn helper_requested() -> bool {
    if std::env::args_os().nth(1).as_deref() != Some(std::ffi::OsStr::new(ARG)) {
        return false;
    }
    let mut hello = [0; 12];
    if std::io::stdin().read_exact(&mut hello).is_err() || &hello[..8] != START {
        return true;
    }
    let parent = u32::from_le_bytes(hello[8..].try_into().unwrap());
    let (tx, rx) = mpsc::channel();
    if std::thread::Builder::new()
        .spawn(move || {
            let _ = std::io::stdin().read(&mut [0]);
            let _ = tx.send(());
        })
        .is_err()
    {
        return true;
    }
    let deadline = Instant::now() + Duration::from_secs(crate::voice_audio::MAX_SECONDS as u64 + 5);
    unsafe {
        if CoInitializeEx(None, COINIT_MULTITHREADED).is_err() {
            return true;
        }
        if let Ok(devices) =
            CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL)
        {
            let mut muted = Muted(HashMap::new());
            while Instant::now() < deadline
                && matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty))
            {
                scan(&devices, parent, &mut muted);
                if !matches!(
                    rx.recv_timeout(Duration::from_millis(300)),
                    Err(mpsc::RecvTimeoutError::Timeout)
                ) {
                    break;
                }
            }
        }
        CoUninitialize();
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, rc::Rc};

    #[derive(Clone, Default)]
    struct Fake(Rc<Cell<bool>>);
    impl Volume for Fake {
        fn muted(&self) -> Option<bool> {
            Some(self.0.get())
        }
        fn set(&self, value: bool) -> bool {
            self.0.set(value);
            true
        }
    }

    #[test]
    fn restores_own_changes_only_and_respects_user_overrides() {
        let (music, off, late, manual) = (
            Fake::default(),
            Fake::default(),
            Fake::default(),
            Fake::default(),
        );
        off.set(true);
        {
            let mut guard = Muted(HashMap::new());
            guard.observe("music".into(), music.clone());
            guard.observe("off".into(), off.clone());
            guard.observe("manual".into(), manual.clone());
            assert!(music.0.get() && manual.0.get());
            manual.set(false);
            guard.observe("manual".into(), manual.clone());
            guard.observe("late".into(), late.clone());
            assert!(late.0.get() && !manual.0.get());
            manual.set(true);
        }
        assert!(!music.0.get() && !late.0.get());
        assert!(off.0.get() && manual.0.get());
    }

    #[test]
    #[ignore = "Windows audio service required, private silent test session only"]
    fn private_volume_round_trip() {
        use windows::Win32::Media::Audio::eMultimedia;
        // A fresh private session, never the default volume or another app.
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap();
            {
                let devices: IMMDeviceEnumerator =
                    CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).unwrap();
                let device = devices
                    .GetDefaultAudioEndpoint(eRender, eMultimedia)
                    .unwrap();
                let manager: IAudioSessionManager2 = device.Activate(CLSCTX_ALL, None).unwrap();
                let id = windows::core::GUID::from_u128(uuid::Uuid::new_v4().as_u128());
                let volume = manager.GetSimpleAudioVolume(Some(&id), 0).unwrap();
                assert_eq!(volume.muted(), Some(false));
                {
                    let mut guard = Muted(HashMap::new());
                    guard.observe("fixture".into(), volume.clone());
                    assert_eq!(volume.muted(), Some(true));
                }
                assert_eq!(volume.muted(), Some(false));
            }
            CoUninitialize();
        }
    }
}
