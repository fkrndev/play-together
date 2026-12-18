//! WASAPI loopback capture — opening the default render endpoint in
//! shared mode with AUDCLNT_STREAMFLAGS_LOOPBACK captures "what's
//! playing" (pattern: tether-audio windows backend).

use std::sync::mpsc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::core::PWSTR;
use windows::Win32::Media::Audio::*;
use windows::Win32::Media::KernelStreaming::WAVE_FORMAT_EXTENSIBLE;
use windows::Win32::Media::Multimedia::{KSDATAFORMAT_SUBTYPE_IEEE_FLOAT, WAVE_FORMAT_IEEE_FLOAT};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
};
use windows::Win32::System::Threading::{
    CreateEventW, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW, WaitForSingleObject,
};
use windows::core::{Interface, implement};

use crate::codec::SAMPLE_RATE;

/// Captures the default output's mix. Each call to [`Self::next_frame`]
/// returns interleaved f32 resampled to 48 kHz stereo, or `None` on
/// timeout (nothing playing).
pub struct LoopbackCapture {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    event: HANDLE,
    mix_rate: u32,
    mix_channels: u16,
    /// Id of the default output we opened (full-mix capture only). If the
    /// user switches default device — headphones in, a dock — the old
    /// endpoint goes silent, so `pump` fails and the caller reopens.
    endpoint: Option<String>,
    last_endpoint_check: std::time::Instant,
}

impl LoopbackCapture {
    pub fn new() -> Result<Self> {
        Self::open(None)
    }

    /// Capture the output mix minus one process tree (needs Windows 11 /
    /// build 20348+). Falls back to the full mix if the API is missing
    /// or the target is already gone — a dead exclusion must never
    /// silence the whole stream.
    pub fn new_excluding(pid: u32) -> Result<Self> {
        Self::open(Some(pid))
    }

    fn open(exclude_pid: Option<u32>) -> Result<Self> {
        unsafe {
            // S_FALSE (already initialized) is fine.
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let (client, process_loopback) = match exclude_pid {
                Some(pid) => match activate_process_loopback(pid) {
                    Ok(c) => (c, true),
                    Err(e) => {
                        tracing::warn!(
                            "process loopback for pid {pid} failed ({e:#}); \
                             capturing the full mix instead"
                        );
                        (default_render_client()?, false)
                    }
                },
                None => (default_render_client()?, false),
            };
            // GetMixFormat is E_NOTIMPL on the virtual process-loopback
            // device — it is documented as fixed 48 kHz float32 stereo.
            // Real endpoints report their own mix format.
            let owned_fmt;
            let format = if process_loopback {
                owned_fmt = WAVEFORMATEX {
                    wFormatTag: WAVE_FORMAT_IEEE_FLOAT as u16,
                    nChannels: 2,
                    nSamplesPerSec: 48_000,
                    nAvgBytesPerSec: 48_000 * 2 * 4,
                    nBlockAlign: 2 * 4,
                    wBitsPerSample: 32,
                    cbSize: 0,
                };
                &owned_fmt as *const WAVEFORMATEX
            } else {
                client.GetMixFormat().context("mix format")?
            };
            let fmt = &*format;
            let mix_rate = fmt.nSamplesPerSec;
            let mix_channels = fmt.nChannels;
            let tag = fmt.wFormatTag as u32;
            let is_float = tag == WAVE_FORMAT_IEEE_FLOAT
                || (tag == WAVE_FORMAT_EXTENSIBLE && {
                    let ex = format as *const WAVEFORMATEXTENSIBLE;
                    std::ptr::read_unaligned(std::ptr::addr_of!((*ex).SubFormat))
                        == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT
                });
            if !is_float {
                if !process_loopback {
                    free_format(format); // GetMixFormat's CoTaskMem allocation
                }
                bail!("loopback mix format is not float32 (tag {tag})");
            }

            let event = CreateEventW(None, false, false, None).context("CreateEventW")?;
            // Process loopback needs AUTOCONVERTPCM: the virtual device
            // has no negotiable mix format, so the engine converts to
            // whatever we ask for. Harmless on the real endpoint path.
            let flags = AUDCLNT_STREAMFLAGS_LOOPBACK
                | AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                | if process_loopback {
                    AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                        | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY
                } else {
                    0
                };
            let init = client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                flags,
                200_000, // 20 ms buffer, in 100 ns units
                0,
                format,
                None,
            );
            // The mix format was only needed for Initialize; free it on
            // every path (the process-loopback one is our own stack copy).
            if !process_loopback {
                free_format(format);
            }
            init.context("IAudioClient::Initialize")?;
            client.SetEventHandle(event).context("SetEventHandle")?;
            let capture = client
                .GetService::<IAudioCaptureClient>()
                .context("IAudioCaptureClient")?;
            client.Start().context("capture start")?;
            let endpoint = if process_loopback { None } else { default_render_id() };
            Ok(Self {
                client,
                capture,
                event,
                mix_rate,
                mix_channels,
                endpoint,
                last_endpoint_check: std::time::Instant::now(),
            })
        }
    }

    /// Wait up to `timeout` for audio, drain every pending packet, and
    /// return it resampled to 48 kHz stereo interleaved f32. Returns an
    /// empty Vec on timeout (silent desktop is still "captured" — WASAPI
    /// delivers silent buffers, so this path is rare).
    pub fn pump(&mut self, timeout: Duration) -> Result<Vec<f32>> {
        if let Some(open) = &self.endpoint
            && self.last_endpoint_check.elapsed() >= Duration::from_secs(1)
        {
            self.last_endpoint_check = std::time::Instant::now();
            // `None` = a transient lookup failure; only a different id counts.
            if let Some(now) = unsafe { default_render_id() }
                && &now != open
            {
                bail!("default output device changed");
            }
        }
        unsafe {
            let wait = WaitForSingleObject(self.event, timeout.as_millis() as u32);
            if wait != WAIT_OBJECT_0 {
                return Ok(Vec::new());
            }
            let ch = self.mix_channels as usize;
            let mut raw: Vec<f32> = Vec::new();
            loop {
                let mut data: *mut u8 = std::ptr::null_mut();
                let mut frames: u32 = 0;
                let mut flags: u32 = 0;
                self.capture
                    .GetBuffer(&mut data, &mut frames, &mut flags, None, None)
                    .context("GetBuffer")?;
                if frames == 0 {
                    self.capture.ReleaseBuffer(0).ok();
                    break;
                }
                let count = frames as usize * ch;
                if flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0 {
                    raw.extend(std::iter::repeat_n(0.0, count));
                } else {
                    raw.extend_from_slice(std::slice::from_raw_parts(data as *const f32, count));
                }
                self.capture
                    .ReleaseBuffer(frames)
                    .context("ReleaseBuffer")?;
                if self.capture.GetNextPacketSize().unwrap_or(0) == 0 {
                    break;
                }
            }
            Ok(resample_stereo_48k(&raw, self.mix_rate, self.mix_channels))
        }
    }
}

impl Drop for LoopbackCapture {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
            let _ = CloseHandle(self.event);
        }
    }
}

/// Free the WAVEFORMATEX obtained from `GetMixFormat`.
unsafe fn free_format(format: *const WAVEFORMATEX) {
    unsafe { CoTaskMemFree(Some(format as _)) };
}

/// Endpoint id of the current default render device.
unsafe fn default_render_id() -> Option<String> {
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
        let device = enumerator
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .ok()?;
        let id = device.GetId().ok()?;
        let s = id.to_string().ok();
        CoTaskMemFree(Some(id.0 as *const _));
        s
    }
}

/// IAudioClient on the default render endpoint (full system mix).
unsafe fn default_render_client() -> Result<IAudioClient> {
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                .context("MMDeviceEnumerator")?;
        let device = enumerator
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .context("default render endpoint")?;
        device
            .Activate(CLSCTX_ALL, None)
            .context("activate IAudioClient")
    }
}

/// Completion handler for the async activation — just ferries the
/// operation back over a channel so the caller can block on it.
#[implement(IActivateAudioInterfaceCompletionHandler)]
struct ActivateCompletion(mpsc::Sender<()>);

impl IActivateAudioInterfaceCompletionHandler_Impl for ActivateCompletion_Impl {
    fn ActivateCompleted(
        &self,
        _operation: windows::core::Ref<'_, IActivateAudioInterfaceAsyncOperation>,
    ) -> windows::core::Result<()> {
        let _ = self.0.send(());
        Ok(())
    }
}

/// Activate an IAudioClient on the virtual process-loopback device in
/// exclude mode: the returned client captures every render stream
/// except `pid`'s (and its children's). The PROPVARIANT carrying the
/// activation params is a VT_BLOB laid out by hand — the windows-crate
/// PROPVARIANT is opaque, and the buffer must outlive the async call.
unsafe fn activate_process_loopback(pid: u32) -> Result<IAudioClient> {
    unsafe {
        let params = AUDIOCLIENT_ACTIVATION_PARAMS {
            ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
            Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
                ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                    TargetProcessId: pid,
                    ProcessLoopbackMode:
                        PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
                },
            },
        };
        // PROPVARIANT { vt = VT_BLOB, blob = { cbSize, pBlobData } } —
        // 24 bytes on x64: u16 vt + 6 reserved, u32 cbSize at +8,
        // pointer at +16.
        // `[u64; 3]` rather than `[u8; 24]`: PROPVARIANT is 8-byte aligned.
        // Little-endian words: vt = 65 (VT_BLOB) in the first, cbSize in the
        // low half of the second, the blob pointer in the third.
        let prop_buf: [u64; 3] = [
            65,
            std::mem::size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u64,
            &params as *const AUDIOCLIENT_ACTIVATION_PARAMS as usize as u64,
        ];
        let propvar = prop_buf.as_ptr() as *const PROPVARIANT;

        let (tx, rx) = mpsc::channel();
        let handler: IActivateAudioInterfaceCompletionHandler =
            ActivateCompletion(tx).into();
        let operation = ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(propvar),
            &handler,
        )
        .context("ActivateAudioInterfaceAsync")?;
        rx.recv_timeout(Duration::from_secs(10))
            .context("activation timed out")?;

        let mut hr = windows::core::HRESULT::default();
        let mut obj: Option<windows::core::IUnknown> = None;
        operation
            .GetActivateResult(&mut hr, &mut obj)
            .context("GetActivateResult")?;
        hr.ok().context("process loopback activation failed")?;
        obj.context("activation returned no object")?
            .cast::<IAudioClient>()
            .context("object is not IAudioClient")
    }
}

/// A process currently holding an audio session on the default output.
#[derive(Debug, Clone, serde::Serialize)]
pub struct AudioApp {
    pub pid: u32,
    pub name: String,
}

/// Processes that can emit sound right now — one row per PID, skipping
/// system sessions (pid 0, e.g. audiodg). Feeds the host's
/// "mute this app" picker.
pub fn audio_apps() -> Result<Vec<AudioApp>> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                .context("MMDeviceEnumerator")?;
        let device = enumerator
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .context("default render endpoint")?;
        let manager: IAudioSessionManager2 = device
            .Activate(CLSCTX_ALL, None)
            .context("IAudioSessionManager2")?;
        let sessions = manager.GetSessionEnumerator().context("sessions")?;
        let count = sessions.GetCount().context("session count")?;
        let mut seen = std::collections::BTreeMap::new();
        for i in 0..count {
            let Ok(control) = sessions.GetSession(i) else { continue };
            let Ok(control2) = control.cast::<IAudioSessionControl2>() else {
                continue;
            };
            let Ok(pid) = control2.GetProcessId() else { continue };
            if pid == 0 || seen.contains_key(&pid) {
                continue;
            }
            if let Some(name) = process_name(pid) {
                seen.insert(pid, AudioApp { pid, name });
            }
        }
        Ok(seen.into_values().collect())
    }
}

/// Base name of a process's image ("Discord.exe"), or None if the
/// process is gone / not queryable.
fn process_name(pid: u32) -> Option<String> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            h,
            windows::Win32::System::Threading::PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        );
        let _ = CloseHandle(h);
        ok.ok()?;
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        Some(path.rsplit('\\').next()?.to_string())
    }
}

/// Resample interleaved `src_rate`/`src_channels` audio to 48 kHz
/// stereo by linear interpolation + simple channel mixdown.
pub fn resample_stereo_48k(src: &[f32], src_rate: u32, src_channels: u16) -> Vec<f32> {
    let ch = src_channels.max(1) as usize;
    let frames = src.len() / ch;
    if frames == 0 {
        return Vec::new();
    }
    // Mixdown to stereo first.
    let mut stereo = Vec::with_capacity(frames * 2);
    for f in 0..frames {
        let (l, r) = match ch {
            1 => (src[f], src[f]),
            2 => (src[f * 2], src[f * 2 + 1]),
            _ => {
                // Average odd/even channels into L/R.
                let mut l = 0.0;
                let mut r = 0.0;
                let mut ln = 0;
                let mut rn = 0;
                for c in 0..ch {
                    if c % 2 == 0 {
                        l += src[f * ch + c];
                        ln += 1;
                    } else {
                        r += src[f * ch + c];
                        rn += 1;
                    }
                }
                (l / ln.max(1) as f32, r / rn.max(1) as f32)
            }
        };
        stereo.push(l);
        stereo.push(r);
    }
    if src_rate == SAMPLE_RATE {
        return stereo;
    }
    // Linear resample.
    let ratio = src_rate as f64 / SAMPLE_RATE as f64;
    let out_frames = (frames as f64 / ratio).round() as usize;
    let mut out = Vec::with_capacity(out_frames * 2);
    for i in 0..out_frames {
        let pos = i as f64 * ratio;
        let f0 = pos.floor() as usize;
        let f1 = (f0 + 1).min(frames - 1);
        let t = (pos - f0 as f64) as f32;
        for c in 0..2 {
            let a = stereo[f0 * 2 + c];
            let b = stereo[f1 * 2 + c];
            out.push(a + (b - a) * t);
        }
    }
    out
}
