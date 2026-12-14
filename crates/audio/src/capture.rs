//! WASAPI loopback capture — opening the default render endpoint in
//! shared mode with AUDCLNT_STREAMFLAGS_LOOPBACK captures "what's
//! playing" (pattern: tether-audio windows backend).

use std::time::Duration;

use anyhow::{Context, Result, bail};
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::*;
use windows::Win32::Media::KernelStreaming::WAVE_FORMAT_EXTENSIBLE;
use windows::Win32::Media::Multimedia::{KSDATAFORMAT_SUBTYPE_IEEE_FLOAT, WAVE_FORMAT_IEEE_FLOAT};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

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
}

impl LoopbackCapture {
    pub fn new() -> Result<Self> {
        unsafe {
            // S_FALSE (already initialized) is fine.
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                    .context("MMDeviceEnumerator")?;
            let device = enumerator
                .GetDefaultAudioEndpoint(eRender, eConsole)
                .context("default render endpoint")?;
            let client: IAudioClient = device
                .Activate(CLSCTX_ALL, None)
                .context("activate IAudioClient")?;
            let format = client.GetMixFormat().context("mix format")?;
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
                bail!("loopback mix format is not float32 (tag {tag})");
            }

            let event = CreateEventW(None, false, false, None).context("CreateEventW")?;
            client
                .Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                    200_000, // 20 ms buffer, in 100 ns units
                    0,
                    format,
                    None,
                )
                .context("IAudioClient::Initialize")?;
            client.SetEventHandle(event).context("SetEventHandle")?;
            let capture = client
                .GetService::<IAudioCaptureClient>()
                .context("IAudioCaptureClient")?;
            client.Start().context("capture start")?;
            Ok(Self {
                client,
                capture,
                event,
                mix_rate,
                mix_channels,
            })
        }
    }

    /// Wait up to `timeout` for audio, drain every pending packet, and
    /// return it resampled to 48 kHz stereo interleaved f32. Returns an
    /// empty Vec on timeout (silent desktop is still "captured" — WASAPI
    /// delivers silent buffers, so this path is rare).
    pub fn pump(&mut self, timeout: Duration) -> Result<Vec<f32>> {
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
#[allow(dead_code)]
unsafe fn free_format(format: *const WAVEFORMATEX) {
    unsafe { CoTaskMemFree(Some(format as _)) };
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
