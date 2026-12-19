//! What to play through: the output Windows uses, or one chosen in Settings by its name.

use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait};
use rodio::{OutputStreamBuilder, StreamError};
use windows::Win32::{
    Devices::FunctionDiscovery::PKEY_Device_FriendlyName,
    Media::Audio::{DEVICE_STATE_ACTIVE, IMMDeviceEnumerator, MMDeviceEnumerator, eRender},
    System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, STGM_READ},
};

use crate::settings::Shared;

/// How often to look whether the sound belongs somewhere else now.
pub const OUTPUT_CHECK: Duration = Duration::from_secs(2);

pub fn names() -> Vec<String> {
    cpal::default_host().output_devices().map(|all| all.filter_map(|d| d.name().ok()).collect()).unwrap_or_default()
}

/// The wanted output, or Windows' own while that isn't connected.
fn device(wanted: &str) -> Option<cpal::Device> {
    let host = cpal::default_host();
    let chosen = if wanted.is_empty() { None } else { host.output_devices().ok().and_then(|mut all| all.find(|d| d.name().is_ok_and(|n| n == wanted))) };
    chosen.or_else(|| host.default_output_device())
}

/// The name of what `wanted` plays through now, such as the earbuds that were just connected.
pub fn output(wanted: &str) -> Option<String> {
    device(wanted)?.name().ok()
}

pub async fn current(shared: &Shared) -> Option<String> {
    let wanted = shared.lock().speaker.clone();
    tokio::task::spawn_blocking(move || output(&wanted)).await.ok().flatten()
}

pub fn open(wanted: &str) -> Result<OutputStreamBuilder, StreamError> {
    OutputStreamBuilder::from_device(device(wanted).ok_or(StreamError::NoDevice)?)
}

/// Windows' ID of a connected output, which Soloist wants and cpal doesn't tell.
pub fn endpoint(name: &str) -> Option<String> {
    if name.is_empty() {
        return None;
    }
    // SAFETY: plain COM calls; the ID is copied before it is freed.
    unsafe {
        // Fails when this thread already has COM, which is just as well.
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let all: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
        let all = all.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE).ok()?;
        (0..all.GetCount().ok()?).find_map(|i| {
            let device = all.Item(i).ok()?;
            let found = device.OpenPropertyStore(STGM_READ).ok()?.GetValue(&PKEY_Device_FriendlyName).ok()?;
            if found.to_string() != name {
                return None;
            }
            let id = device.GetId().ok()?;
            let text = id.to_string().ok();
            CoTaskMemFree(Some(id.0.cast()));
            text
        })
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn every_speaker_is_found_by_its_name() {
        // A build machine may have none.
        for name in super::names() {
            assert_eq!(super::output(&name).as_ref(), Some(&name));
            assert!(super::endpoint(&name).is_some_and(|id| id.starts_with("{0.0.0.")), "{name}");
        }
        assert_eq!(super::output("not connected"), super::output(""));
        assert_eq!(super::endpoint("not connected"), None);
    }
}
