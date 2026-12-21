//! WinMM's szPname truncates labels to 31 UTF-16 units. Resolve endpoint
//! display names only when Settings lists mics, leaving saved IDs alone.
use windows::{
    core::PCWSTR,
    Win32::{
        Devices::FunctionDiscovery::PKEY_Device_FriendlyName,
        Media::Audio::{waveInMessage, IMMDeviceEnumerator, MMDeviceEnumerator, HWAVEIN},
        System::Com::{
            CoCreateInstance, CoInitializeEx, CoUninitialize,
            StructuredStorage::{PropVariantClear, PropVariantToString},
            CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, STGM_READ,
        },
    },
};

use crate::voice_audio::VoiceMic;

// mmddk.h: these messages take the WinMM device index, not an open handle.
const DRV_QUERYFUNCTIONINSTANCEID: u32 = 0x0800 + 17;
const DRV_QUERYFUNCTIONINSTANCEIDSIZE: u32 = 0x0800 + 18;

fn name(devices: &IMMDeviceEnumerator, index: usize) -> Option<String> {
    let device = HWAVEIN(index as *mut _);
    let mut bytes = 0u32;
    // SAFETY: winmm writes the required byte count, then the endpoint ID
    // into the matching UTF-16 buffer. All COM calls stay on this worker.
    unsafe {
        if waveInMessage(
            Some(device),
            DRV_QUERYFUNCTIONINSTANCEIDSIZE,
            Some((&mut bytes as *mut u32) as usize),
            None,
        ) != 0
            || !(4..=65536).contains(&bytes)
            || bytes % 2 != 0
        {
            return None;
        }
        let mut id = vec![0u16; bytes as usize / 2 + 1];
        if waveInMessage(
            Some(device),
            DRV_QUERYFUNCTIONINSTANCEID,
            Some(id.as_mut_ptr() as usize),
            Some(bytes as usize),
        ) != 0
            || id[0] == 0
        {
            return None;
        }
        let endpoint = devices.GetDevice(PCWSTR(id.as_ptr())).ok()?;
        let store = endpoint.OpenPropertyStore(STGM_READ).ok()?;
        let mut value = store.GetValue(&PKEY_Device_FriendlyName).ok()?;
        let mut label = [0u16; 1024];
        let result = PropVariantToString(&value, &mut label);
        let _ = PropVariantClear(&mut value);
        result.ok()?;
        let end = label.iter().position(|&n| n == 0)?;
        String::from_utf16(&label[..end])
            .ok()
            .filter(|s| !s.trim().is_empty())
    }
}

pub fn enrich(mics: &mut [VoiceMic]) {
    // SAFETY: the capture device worker uses COM only for this lookup.
    unsafe {
        if CoInitializeEx(None, COINIT_MULTITHREADED).is_err() {
            return;
        }
        if let Ok(devices) = CoCreateInstance::<_, IMMDeviceEnumerator>(
            &MMDeviceEnumerator,
            None,
            CLSCTX_INPROC_SERVER,
        ) {
            for (index, mic) in mics.iter_mut().skip(1).enumerate() {
                if let Some(full) = name(&devices, index) {
                    mic.name = full;
                }
            }
        }
        CoUninitialize();
    }
}
