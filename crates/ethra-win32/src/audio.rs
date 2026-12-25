use ethra_core::audio::{AudioSessionInfo, OverlayHudEvent};
use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use windows::core::{Interface, PCSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, S_OK};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{
    eMultimedia, eRender, AudioSessionStateActive, AudioSessionStateExpired, IAudioSessionControl2,
    IAudioSessionManager2, IMMDeviceEnumerator, ISimpleAudioVolume, MMDeviceEnumerator,
    DEVICE_STATE_ACTIVE,
};
use windows::Win32::Media::Audio::{IAudioCaptureClient, IAudioClient};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED,
};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowA, IsWindowVisible, ShowWindow, SW_HIDE};

const VISUALIZER_FFT_SIZE: usize = 512;

/// Calculate eight logarithmic frequency-band levels from normalized mono samples.
/// The input is windowed and transformed with an in-place radix-2 FFT.
pub fn visualizer_fft_bands(samples: &[f32]) -> [f32; 8] {
    if samples.len() < VISUALIZER_FFT_SIZE {
        return [0.0; 8];
    }
    let mut real = [0.0f32; VISUALIZER_FFT_SIZE];
    let mut imag = [0.0f32; VISUALIZER_FFT_SIZE];
    for i in 0..VISUALIZER_FFT_SIZE {
        let hann = 0.5
            * (1.0
                - (2.0 * std::f32::consts::PI * i as f32 / (VISUALIZER_FFT_SIZE - 1) as f32).cos());
        real[i] = samples[i].clamp(-1.0, 1.0) * hann;
    }
    let mut j = 0usize;
    for i in 1..VISUALIZER_FFT_SIZE {
        let mut bit = VISUALIZER_FFT_SIZE >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            real.swap(i, j);
            imag.swap(i, j);
        }
    }
    let mut size = 2;
    while size <= VISUALIZER_FFT_SIZE {
        let angle = -2.0 * std::f32::consts::PI / size as f32;
        let (step_real, step_imag) = (angle.cos(), angle.sin());
        for start in (0..VISUALIZER_FFT_SIZE).step_by(size) {
            let (mut twiddle_real, mut twiddle_imag) = (1.0f32, 0.0f32);
            for offset in 0..size / 2 {
                let even = start + offset;
                let odd = even + size / 2;
                let odd_real = real[odd] * twiddle_real - imag[odd] * twiddle_imag;
                let odd_imag = real[odd] * twiddle_imag + imag[odd] * twiddle_real;
                real[odd] = real[even] - odd_real;
                imag[odd] = imag[even] - odd_imag;
                real[even] += odd_real;
                imag[even] += odd_imag;
                (twiddle_real, twiddle_imag) = (
                    twiddle_real * step_real - twiddle_imag * step_imag,
                    twiddle_real * step_imag + twiddle_imag * step_real,
                );
            }
        }
        size <<= 1;
    }
    let ranges = [
        (1, 2),
        (2, 4),
        (4, 8),
        (8, 16),
        (16, 32),
        (32, 64),
        (64, 128),
        (128, 256),
    ];
    let mut output = [0.0; 8];
    for (band, (start, end)) in ranges.into_iter().enumerate() {
        let mean = (start..end)
            .map(|bin| (real[bin] * real[bin] + imag[bin] * imag[bin]).sqrt())
            .sum::<f32>()
            / (end - start) as f32;
        output[band] = (mean * 0.12).sqrt().clamp(0.0, 1.0);
    }
    output
}

/// WASAPI loopback capture. Construct, poll, and drop on the same MTA worker thread.
pub struct LoopbackAudioCapture {
    audio_client: IAudioClient,
    capture_client: IAudioCaptureClient,
    channels: usize,
    bytes_per_sample: usize,
    is_float: bool,
    samples: [f32; VISUALIZER_FFT_SIZE],
    sample_index: usize,
}

impl LoopbackAudioCapture {
    pub fn new() -> Result<Self, String> {
        use windows::Win32::Media::Audio::{
            eConsole, eRender, IAudioCaptureClient, IAudioClient, IMMDevice, IMMDeviceEnumerator,
            MMDeviceEnumerator, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK,
            WAVEFORMATEXTENSIBLE,
        };
        use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};
        unsafe {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                    .map_err(|e| e.to_string())?;
            let device: IMMDevice = enumerator
                .GetDefaultAudioEndpoint(eRender, eConsole)
                .map_err(|e| e.to_string())?;
            let audio_client: IAudioClient = device
                .Activate(CLSCTX_ALL, None)
                .map_err(|e| e.to_string())?;
            let format = audio_client.GetMixFormat().map_err(|e| e.to_string())?;
            let channels = (*format).nChannels as usize;
            let bytes_per_sample = ((*format).wBitsPerSample / 8) as usize;
            let is_float = if (*format).wFormatTag == 0xfffe {
                (*(format as *const WAVEFORMATEXTENSIBLE)).SubFormat.data1 == 3
            } else {
                (*format).wFormatTag == 3
            };
            let init = audio_client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_LOOPBACK,
                1_000_000,
                0,
                format,
                Some(std::ptr::null()),
            );
            windows::Win32::System::Com::CoTaskMemFree(Some(format as *const _));
            init.map_err(|e| e.to_string())?;
            if channels == 0 || !matches!(bytes_per_sample, 2 | 3 | 4) {
                return Err("unsupported loopback audio format".into());
            }
            let capture_client: IAudioCaptureClient =
                audio_client.GetService().map_err(|e| e.to_string())?;
            audio_client.Start().map_err(|e| e.to_string())?;
            Ok(Self {
                audio_client,
                capture_client,
                channels,
                bytes_per_sample,
                is_float,
                samples: [0.0; VISUALIZER_FFT_SIZE],
                sample_index: 0,
            })
        }
    }

    pub fn sample_bands(&mut self) -> Result<[f32; 8], String> {
        unsafe {
            use windows::Win32::Media::Audio::AUDCLNT_BUFFERFLAGS_SILENT;
            loop {
                let frames = self
                    .capture_client
                    .GetNextPacketSize()
                    .map_err(|e| e.to_string())?;
                if frames == 0 {
                    break;
                }
                let (mut data, mut count, mut flags) = (std::ptr::null_mut(), 0u32, 0u32);
                self.capture_client
                    .GetBuffer(&mut data, &mut count, &mut flags, None, None)
                    .map_err(|e| e.to_string())?;
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                    for _ in 0..count {
                        self.samples[self.sample_index] = 0.0;
                        self.sample_index = (self.sample_index + 1) % VISUALIZER_FFT_SIZE;
                    }
                } else {
                    for frame in 0..count as usize {
                        let offset = frame * self.channels * self.bytes_per_sample;
                        let mut sum = 0.0f32;
                        for channel in 0..self.channels {
                            let ptr = data.add(offset + channel * self.bytes_per_sample);
                            let value = match (self.bytes_per_sample, self.is_float) {
                                (4, true) => *(ptr as *const f32),
                                (2, _) => *(ptr as *const i16) as f32 / 32768.0,
                                (3, _) => {
                                    let raw = *ptr as i32
                                        | ((*ptr.add(1) as i32) << 8)
                                        | ((*ptr.add(2) as i32) << 16);
                                    ((raw << 8) >> 8) as f32 / 8_388_608.0
                                }
                                (4, false) => *(ptr as *const i32) as f32 / 2_147_483_648.0,
                                _ => 0.0,
                            };
                            sum += value;
                        }
                        self.samples[self.sample_index] =
                            (sum / self.channels as f32).clamp(-1.0, 1.0);
                        self.sample_index = (self.sample_index + 1) % VISUALIZER_FFT_SIZE;
                    }
                }
                self.capture_client
                    .ReleaseBuffer(count)
                    .map_err(|e| e.to_string())?;
            }
            let mut ordered = [0.0; VISUALIZER_FFT_SIZE];
            for (index, sample) in ordered.iter_mut().enumerate() {
                *sample = self.samples[(self.sample_index + index) % VISUALIZER_FFT_SIZE];
            }
            Ok(visualizer_fft_bands(&ordered))
        }
    }
}

impl Drop for LoopbackAudioCapture {
    fn drop(&mut self) {
        unsafe {
            let _ = self.audio_client.Stop();
        }
    }
}

/// Hide the native Windows volume/brightness OSD flyout (`NativeHWNDHost`).
pub fn hide_native_osd() {
    unsafe {
        let class1 = PCSTR(c"NativeHWNDHost".as_ptr().cast::<u8>());
        if let Ok(hwnd) = FindWindowA(class1, PCSTR::null()) {
            if IsWindowVisible(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
        }
    }
}

unsafe fn get_endpoint_volume() -> Option<IAudioEndpointVolume> {
    let enumerator: IMMDeviceEnumerator =
        CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
    let device = enumerator
        .GetDefaultAudioEndpoint(eRender, eMultimedia)
        .ok()?;
    device
        .Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None)
        .ok()
}

fn master_volume(write: Option<f32>) -> Option<(f32, bool)> {
    unsafe {
        let com = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let res = get_endpoint_volume().and_then(|ep| {
            if let Some(vol) = write {
                ep.SetMasterVolumeLevelScalar(vol, std::ptr::null()).ok()?;
                if vol > 0.0 {
                    ep.SetMute(false, std::ptr::null()).ok()?;
                }
            }
            Some((ep.GetMasterVolumeLevelScalar().ok()?, ep.GetMute().ok()?.as_bool()))
        });
        if com {
            CoUninitialize();
        }
        res
    }
}

pub fn try_get_master_volume() -> Option<(f32, bool)> {
    master_volume(None)
}

pub fn try_set_master_volume(volume: f32) -> Option<(f32, bool)> {
    master_volume(Some(volume.clamp(0.0, 1.0)))
}

/// Read current master volume `(0.0..=1.0, is_muted)`.
pub fn get_master_volume() -> (f32, bool) {
    try_get_master_volume().unwrap_or((0.5, false))
}

/// Set master volume (`0.0..=1.0`) and unmute if `volume > 0.0`.
pub fn set_master_volume(volume: f32) {
    let _ = try_set_master_volume(volume);
}

unsafe fn process_image_path(pid: u32) -> Option<String> {
    let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
    let mut buf = [0u16; 1024];
    let mut size = buf.len() as u32;
    let ok = QueryFullProcessImageNameW(
        handle,
        PROCESS_NAME_WIN32,
        PWSTR(buf.as_mut_ptr()),
        &mut size,
    )
    .is_ok();
    let _ = CloseHandle(handle);
    if ok {
        Some(String::from_utf16_lossy(&buf[..size as usize]))
    } else {
        None
    }
}

/// Calls `f` for every live audio session on every active render endpoint.
/// Initializes COM on the calling thread and balances it before returning.
unsafe fn for_each_active_render_session<F: FnMut(&IAudioSessionControl2)>(
    mut f: F,
) -> Result<(), String> {
    use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};

    let com_initialized = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
    let result = (|| -> Result<(), String> {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(|e| e.to_string())?;
        let devices = enumerator
            .EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)
            .map_err(|e| e.to_string())?;
        let device_count = devices.GetCount().map_err(|e| e.to_string())?;
        for index in 0..device_count {
            let Ok(device) = devices.Item(index) else {
                continue;
            };
            let Ok(manager) = device.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) else {
                continue;
            };
            let Ok(sessions) = manager.GetSessionEnumerator() else {
                continue;
            };
            let Ok(count) = sessions.GetCount() else {
                continue;
            };
            for index in 0..count {
                let Ok(session) = sessions.GetSession(index) else {
                    continue;
                };
                let Ok(session) = session.cast::<IAudioSessionControl2>() else {
                    continue;
                };
                f(&session);
            }
        }
        Ok(())
    })();
    if com_initialized {
        CoUninitialize();
    }
    result
}

/// Enumerate per-app WASAPI sessions on all active render endpoints.
pub fn get_audio_sessions() -> Vec<AudioSessionInfo> {
    get_audio_sessions_with_name_resolver(|path| {
        Path::new(path)
            .file_stem()
            .and_then(|stem| stem.to_str())
            .map(ToString::to_string)
    })
    .unwrap_or_default()
}

/// Enumerate sessions across every active render endpoint, preserving the
/// Windows mixer ordering and allowing the host to supply its friendly-name policy.
pub fn get_audio_sessions_with_name_resolver(
    mut name_resolver: impl FnMut(&str) -> Option<String>,
) -> Result<Vec<AudioSessionInfo>, String> {
    let own_pid = std::process::id();
    let mut seen: HashSet<u32> = HashSet::new();
    let mut found: Vec<(AudioSessionInfo, bool)> = Vec::new();

    unsafe {
        for_each_active_render_session(|control| {
            if control.IsSystemSoundsSession() == S_OK {
                return;
            }
            let Ok(pid) = control.GetProcessId() else {
                return;
            };
            if pid == 0 || pid == own_pid || !seen.insert(pid) {
                return;
            }
            let state = control.GetState().unwrap_or_default();
            if state == AudioSessionStateExpired {
                seen.remove(&pid);
                return;
            }
            let Ok(volume_ctl) = control.cast::<ISimpleAudioVolume>() else {
                return;
            };
            let process_path = process_image_path(pid);
            let name = match process_path.as_deref() {
                Some(path) => name_resolver(path).unwrap_or_else(|| format!("Process {pid}")),
                None => format!("Process {pid}"),
            };
            found.push((
                AudioSessionInfo {
                    pid,
                    name,
                    process_path,
                    volume: volume_ctl.GetMasterVolume().unwrap_or(1.0),
                    is_muted: volume_ctl
                        .GetMute()
                        .map(|muted| muted.as_bool())
                        .unwrap_or(false),
                },
                state == AudioSessionStateActive,
            ));
        })?;
    }

    found.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| a.0.name.to_lowercase().cmp(&b.0.name.to_lowercase()))
    });
    Ok(found.into_iter().map(|(info, _)| info).collect())
}

/// Set per-app session volume (`0.0..=1.0`).
pub fn set_app_volume(pid: u32, volume: f32) {
    let _ = set_app_volume_on_active_render_endpoints(pid, volume);
}

/// Set per-app volume on every active render endpoint and preserve enumeration errors.
pub fn set_app_volume_on_active_render_endpoints(pid: u32, volume: f32) -> Result<(), String> {
    let volume = volume.clamp(0.0, 1.0);
    unsafe {
        for_each_active_render_session(|control| {
            if control.GetProcessId().ok() != Some(pid) {
                return;
            }
            if let Ok(volume_ctl) = control.cast::<ISimpleAudioVolume>() {
                let _ = volume_ctl.SetMasterVolume(volume, std::ptr::null());
                if volume > 0.0 {
                    let _ = volume_ctl.SetMute(false, std::ptr::null());
                }
            }
        })
    }
}

/// Set per-app session mute state.
pub fn set_app_mute(pid: u32, muted: bool) {
    let _ = set_app_mute_on_active_render_endpoints(pid, muted);
}

/// Set per-app mute state on every active render endpoint and preserve enumeration errors.
pub fn set_app_mute_on_active_render_endpoints(pid: u32, muted: bool) -> Result<(), String> {
    unsafe {
        for_each_active_render_session(|control| {
            if control.GetProcessId().ok() != Some(pid) {
                return;
            }
            if let Ok(volume_ctl) = control.cast::<ISimpleAudioVolume>() {
                let _ = volume_ctl.SetMute(muted, std::ptr::null());
            }
        })
    }
}

/// Poll master volume in a background thread and emit `OverlayHudEvent::VolumeChanged` on external changes.
pub fn start_volume_poll_worker(on_event: Arc<dyn Fn(OverlayHudEvent) + Send + Sync>) {
    std::thread::Builder::new()
        .name("ethra-volume-poll".to_string())
        .spawn(move || {
            let (mut last_vol, mut last_muted) = get_master_volume();
            loop {
                std::thread::sleep(Duration::from_millis(80));
                let (vol, muted) = get_master_volume();
                if (vol - last_vol).abs() > 0.005 || muted != last_muted {
                    last_vol = vol;
                    last_muted = muted;
                    on_event(OverlayHudEvent::VolumeChanged {
                        volume: vol,
                        is_muted: muted,
                    });
                }
            }
        })
        .ok();
}

#[cfg(test)]
mod visualizer_tests {
    use super::visualizer_fft_bands;

    #[test]
    fn fft_returns_eight_finite_normalized_bands() {
        let samples: Vec<f32> = (0..512).map(|i| (i as f32 * 0.17).sin() * 0.6).collect();
        let bands = visualizer_fft_bands(&samples);
        assert_eq!(bands.len(), 8);
        assert!(bands
            .iter()
            .all(|value| value.is_finite() && (0.0..=1.0).contains(value)));
        assert!(bands.iter().any(|value| *value > 0.0));
    }

    #[test]
    fn fft_silence_and_short_input_return_zero_levels() {
        assert_eq!(visualizer_fft_bands(&[0.0; 512]), [0.0; 8]);
        assert_eq!(visualizer_fft_bands(&[1.0; 12]), [0.0; 8]);
    }

    #[test]
    fn fft_places_a_tone_in_its_frequency_band() {
        let samples: Vec<f32> = (0..512)
            .map(|i| (2.0 * std::f32::consts::PI * 20.0 * i as f32 / 512.0).sin())
            .collect();
        let bands = visualizer_fft_bands(&samples);
        let peak = bands
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1))
            .map(|(index, _)| index)
            .unwrap();
        assert_eq!(peak, 4);
    }
}
