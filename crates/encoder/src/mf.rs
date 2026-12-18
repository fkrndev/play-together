//! Media Foundation H.264 encoder, driven synchronously.
//!
//! Simplified from pf-encode-win `windows/mf.rs`: instead of an event
//! sink pumping an async MFT, we unlock async MFTs
//! (`MF_TRANSFORM_ASYNC_UNLOCK`) and drive ProcessInput/ProcessOutput
//! on the caller's thread (Chromium's model). A hardware MFT is chosen
//! first (`MFTEnum2` on the adapter when a D3D device is passed); the
//! always-present Microsoft software MFT is the fallback.

use std::mem::ManuallyDrop;
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use windows::Win32::Foundation::E_NOTIMPL;
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};
use windows::Win32::Media::MediaFoundation::{
    CLSID_MSH264EncoderMFT, CODECAPI_AVEncCommonMeanBitRate, CODECAPI_AVEncCommonRateControlMode,
    CODECAPI_AVEncMPVGOPSize, CODECAPI_AVEncVideoForceKeyFrame, CODECAPI_AVLowLatencyMode,
    CODECAPI_AVScenarioInfo, ICodecAPI, IMFActivate, IMFAsyncCallback, IMFAsyncCallback_Impl,
    IMFAsyncResult, IMFAttributes, IMFMediaEventGenerator, IMFMediaType, IMFSample, IMFTransform,
    MF_E_NOTACCEPTING, MF_E_TRANSFORM_NEED_MORE_INPUT, MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE,
    MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_MPEG2_PROFILE,
    MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE, MF_MT_TRANSFER_FUNCTION, MF_MT_VIDEO_NOMINAL_RANGE,
    MF_MT_VIDEO_PRIMARIES, MF_MT_YUV_MATRIX, MF_SA_D3D11_AWARE, MF_TRANSFORM_ASYNC_UNLOCK,
    MF_VERSION, MFCreateAttributes, MFCreateDXGIDeviceManager, MFCreateDXGISurfaceBuffer,
    MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample, MFMediaType_Video,
    MFNominalRange_16_235, MFSTARTUP_LITE, MFSampleExtension_CleanPoint, MFStartup,
    MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER,
    MFT_MESSAGE_COMMAND_DRAIN, MFT_MESSAGE_COMMAND_FLUSH, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_END_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER,
    MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES,
    MFT_REGISTER_TYPE_INFO, MFTEnum2, MFVideoFormat_H264, MFVideoFormat_NV12,
    MFVideoInterlace_Progressive, MFVideoPrimaries_BT709, MFVideoTransFunc_709,
    MFVideoTransferMatrix_BT709, eAVEncCommonRateControlMode_CBR, eAVEncH264VProfile_High,
    eAVScenarioInfo_DisplayRemoting,
};
use windows::Win32::System::Com::{
    COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
};
use windows::Win32::System::Variant::VARIANT;
use windows::core::{GUID, Interface, implement};

use crate::{EncodedAu, Encoder, Input};

/// 100-ns ticks per second — MF sample-time unit.
const HNS_PER_SEC: i64 = 10_000_000;

/// `MF_MT_FRAME_SIZE`/`MF_MT_FRAME_RATE` pack hi<<32|lo.
const fn pack2(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | lo as u64
}

/// Media Foundation H.264 encoder.
pub struct MfEncoder {
    mft: IMFTransform,
    codec_api: ICodecAPI,
    /// Event types an async MFT pushes through its generator — every
    /// hardware vendor MFT is async; a purely synchronous MFT leaves
    /// this `None` and answers ProcessInput/ProcessOutput directly.
    event_rx: Option<mpsc::Receiver<u32>>,
    /// `METransformNeedInput` grants pending consumption.
    input_credits: u32,
    /// `METransformHaveOutput` grants pending `ProcessOutput` calls.
    pending_outputs: u32,
    /// Keeps the sink alive for the MFT's lifetime.
    _events: Option<Arc<EventShared>>,
    /// The activation object a hardware MFT came from — it must be shut
    /// down explicitly or the MFT (and its GPU session) never goes away.
    activate: Option<IMFActivate>,
    /// MFT allocates output samples itself (`PROVIDES`/`CAN_PROVIDE` —
    /// vendor hardware MFTs) vs. caller must supply a buffer+sample
    /// (Microsoft software MFT).
    out_provides: bool,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
}

/// The MFT's event generator plus the channel events are forwarded to.
/// `IMFMediaEventGenerator` forbids mixing `GetEvent` with
/// `BeginGetEvent`, so once armed all events arrive through the sink.
struct EventShared {
    evgen: IMFMediaEventGenerator,
    tx: mpsc::Sender<u32>,
    /// Set on drop so the callback chain stops re-arming itself.
    stopped: AtomicBool,
}

unsafe impl Send for EventShared {}
unsafe impl Sync for EventShared {}

/// Re-arms `BeginGetEvent` after every `Invoke`; a shut-down MFT makes
/// `EndGetEvent` fail, which ends the re-arm chain (pattern: pf-encode-win).
#[implement(IMFAsyncCallback)]
struct EventSink(Arc<EventShared>);

impl IMFAsyncCallback_Impl for EventSink_Impl {
    fn GetParameters(&self, _flags: *mut u32, _queue: *mut u32) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn Invoke(&self, result: windows::core::Ref<IMFAsyncResult>) -> windows::core::Result<()> {
        let shared = &self.0;
        let Some(result) = result.as_ref() else {
            return Ok(());
        };
        let ev = match unsafe { shared.evgen.EndGetEvent(result) } {
            Ok(e) => e,
            Err(_) => return Ok(()), // MFT gone — do not re-arm.
        };
        let _ = shared.tx.send(unsafe { ev.GetType() }.unwrap_or(0));
        if shared.stopped.load(Ordering::SeqCst) {
            return Ok(());
        }
        unsafe {
            let _ = shared
                .evgen
                .BeginGetEvent(&IMFAsyncCallback::from(EventSink(shared.clone())), None);
        }
        Ok(())
    }
}

unsafe impl Send for MfEncoder {}

impl MfEncoder {
    /// Hardware-first: `MFTEnum2` filtered to H264, restricted to the
    /// adapter behind `device` when one is passed. Falls back to the
    /// Microsoft software MFT (`CLSID_CMSH264EncoderMFT`).
    pub fn new(
        width: u32,
        height: u32,
        fps: u32,
        bitrate_bps: u64,
        device: Option<&ID3D11Device>,
    ) -> Result<Self> {
        ensure_mf()?;
        // Hardware MFTs commonly refuse system-memory samples outright
        // (their input contract is a DXGI surface on the manager's
        // device), so the CPU path goes straight to the bundled
        // Microsoft software encoder.
        let (mft, activate) = if device.is_some() {
            activate_h264()?
        } else {
            (activate_software()?, None)
        };
        let attrs: IMFAttributes = unsafe { mft.GetAttributes() }.context("MFT attributes")?;
        unsafe {
            attrs
                .SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)
                .context("MF_TRANSFORM_ASYNC_UNLOCK")?;
            if device.is_some() {
                attrs
                    .SetUINT32(&MF_SA_D3D11_AWARE, 1)
                    .context("MF_SA_D3D11_AWARE")?;
            }
        }

        if let Some(device) = device {
            let mut token = 0u32;
            let mut mgr = None;
            unsafe {
                MFCreateDXGIDeviceManager(&mut token, &mut mgr)
                    .context("MFCreateDXGIDeviceManager")?;
            }
            let mgr = mgr.context("MFCreateDXGIDeviceManager returned none")?;
            unsafe {
                mgr.ResetDevice(device, token)
                    .context("IMFDXGIDeviceManager::ResetDevice")?;
                mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, mgr.as_raw() as usize)
                    .context("MFT_MESSAGE_SET_D3D_MANAGER")?;
            }
        }

        let bitrate = bitrate_bps.min(u64::from(u32::MAX)) as u32;
        unsafe {
            mft.SetOutputType(0, &output_type(width, height, fps, bitrate)?, 0)
                .context("SetOutputType")?;
            mft.SetInputType(0, &input_type(width, height, fps)?, 0)
                .context("SetInputType")?;
        }

        let codec_api: ICodecAPI = mft.cast().context("ICodecAPI")?;
        // Advisory properties — a vendor MFT may decline any of them.
        advisory(&codec_api, &CODECAPI_AVLowLatencyMode, "low latency", 1u32);
        advisory(
            &codec_api,
            &CODECAPI_AVScenarioInfo,
            "scenario",
            eAVScenarioInfo_DisplayRemoting.0 as u32,
        );
        advisory(
            &codec_api,
            &CODECAPI_AVEncCommonRateControlMode,
            "rc mode",
            eAVEncCommonRateControlMode_CBR.0 as u32,
        );
        advisory(
            &codec_api,
            &CODECAPI_AVEncCommonMeanBitRate,
            "bitrate",
            bitrate,
        );
        // ~30 s GOP: a periodic IDR is the resync backstop, but a short
        // cadence shows as a visible pop every GOP. Explicit RequestIdr
        // + NACK repair cover routine loss.
        advisory(
            &codec_api,
            &CODECAPI_AVEncMPVGOPSize,
            "gop",
            fps.max(1).saturating_mul(30),
        );

        unsafe {
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
                .context("BEGIN_STREAMING")?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
                .context("START_OF_STREAM")?;
        }
        // Arm the event pump for async MFTs; a purely synchronous MFT
        // (Microsoft's software encoder) may refuse BeginGetEvent.
        let mut event_rx = None;
        let mut events = None;
        if let Ok(evgen) = mft.cast::<IMFMediaEventGenerator>() {
            let (tx, rx) = mpsc::channel();
            let shared = Arc::new(EventShared {
                evgen,
                tx,
                stopped: AtomicBool::new(false),
            });
            if unsafe {
                shared
                    .evgen
                    .BeginGetEvent(&IMFAsyncCallback::from(EventSink(shared.clone())), None)
            }
            .is_ok()
            {
                event_rx = Some(rx);
                events = Some(shared);
            }
        }
        let out_flags = unsafe { mft.GetOutputStreamInfo(0) }
            .map(|i| i.dwFlags)
            .unwrap_or(0);
        let provides =
            (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32;
        let out_provides = out_flags & provides != 0;
        tracing::debug!(dw_flags = out_flags, out_provides, "output stream contract");
        Ok(Self {
            mft,
            codec_api,
            event_rx,
            input_credits: 0,
            pending_outputs: 0,
            _events: events,
            activate,
            out_provides,
            width,
            height,
            fps,
        })
    }

    /// Book one MFT event: `METransformNeedInput` (601) grants one input
    /// credit, `METransformHaveOutput` (602) one pending output.
    fn apply_event(&mut self, ev: u32) {
        match ev {
            601 => self.input_credits += 1,
            602 => self.pending_outputs += 1,
            _ => {}
        }
    }

    /// Wait up to `budget` for a first event, then drain the queue.
    /// Sync MFTs (no event channel) return immediately.
    fn harvest_events(&mut self, budget: Duration) {
        let mut wait = budget;
        loop {
            let ev = self
                .event_rx
                .as_ref()
                .and_then(|rx| rx.recv_timeout(wait).ok());
            let Some(ev) = ev else {
                return;
            };
            tracing::debug!(event = ev, "mft event");
            self.apply_event(ev);
            wait = Duration::ZERO;
        }
    }

    /// `ProcessInput` one sample. Async MFTs (every hardware vendor)
    /// gate input on `METransformNeedInput` credits — submitting without
    /// one returns `Ok(false)` so the caller can retry next tick; the
    /// frame stays cached latest-wins. Blocking here would deadlock the
    /// pipeline: the MFT only accepts more input once its output is
    /// drained, and output is drained by `next_au_within` on this thread.
    fn push(&mut self, sample: &IMFSample, pts: Duration) -> Result<bool> {
        unsafe {
            sample.SetSampleTime((pts.as_nanos() / 100) as i64)?;
            sample.SetSampleDuration(HNS_PER_SEC / i64::from(self.fps.max(1)))?;
        }
        if self.event_rx.is_some() {
            self.harvest_events(Duration::ZERO);
            if self.input_credits == 0 {
                return Ok(false);
            }
            match unsafe { self.mft.ProcessInput(0, sample, 0) } {
                Ok(()) => {
                    self.input_credits -= 1;
                    Ok(true)
                }
                Err(e) if e.code() == MF_E_NOTACCEPTING => Ok(false),
                Err(e) => Err(e).context("ProcessInput"),
            }
        } else {
            // Sync MFT: NOTACCEPTING clears on a short retry.
            for _ in 0..2000 {
                match unsafe { self.mft.ProcessInput(0, sample, 0) } {
                    Ok(()) => return Ok(true),
                    Err(e) if e.code() == MF_E_NOTACCEPTING => {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    Err(e) => return Err(e).context("ProcessInput"),
                }
            }
            Err(anyhow!("encoder never accepted input"))
        }
    }

    /// `ProcessOutput` once. `Ok(None)` when the MFT wants more input.
    /// MFTs that provide their own output samples get `pSample = None`
    /// per contract; caller-allocated MFTs get a memory-buffered sample.
    fn pump(&mut self) -> Result<Option<EncodedAu>> {
        let out_sample = if self.out_provides {
            None
        } else {
            let s = unsafe { MFCreateSample() }.context("MFCreateSample (out)")?;
            let b = unsafe {
                // An AU is never bigger than a raw frame; x4 covers any MFT.
                MFCreateMemoryBuffer(self.width * self.height * 4)
            }
            .context("MFCreateMemoryBuffer (out)")?;
            unsafe { s.AddBuffer(&b) }.context("AddBuffer (out)")?;
            Some(s)
        };
        let mut out = [MFT_OUTPUT_DATA_BUFFER {
            dwStreamID: 0,
            pSample: ManuallyDrop::new(out_sample),
            dwStatus: 0,
            pEvents: ManuallyDrop::new(None),
        }];
        let mut status = 0u32;
        let r = unsafe { self.mft.ProcessOutput(0, &mut out, &mut status) };
        let sample = unsafe { ManuallyDrop::take(&mut out[0].pSample) };
        let _events = unsafe { ManuallyDrop::take(&mut out[0].pEvents) };
        match r {
            Ok(()) => {
                let sample = sample.ok_or_else(|| anyhow!("ProcessOutput: no sample"))?;
                let buffer = unsafe { sample.ConvertToContiguousBuffer() }
                    .context("ConvertToContiguousBuffer")?;
                let (mut p, mut len) = (ptr::null_mut(), 0u32);
                unsafe {
                    buffer
                        .Lock(&mut p, None, Some(&mut len))
                        .context("buffer Lock")?;
                    let data = std::slice::from_raw_parts(p, len as usize).to_vec();
                    let _ = buffer.Unlock();
                    let keyframe =
                        sample.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0;
                    let hns = sample.GetSampleTime().unwrap_or(0);
                    Ok(Some(EncodedAu {
                        data,
                        keyframe,
                        pts: Duration::from_nanos((hns.max(0) as u64) * 100),
                    }))
                }
            }
            Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => Ok(None),
            Err(e) => {
                let _ = status;
                Err(anyhow!("ProcessOutput: {e}"))
            }
        }
    }
}

impl MfEncoder {
    /// `next_au` with an event-wait budget. Async MFTs contract
    /// `ProcessOutput` to `METransformHaveOutput` events — calling it
    /// unprompted is a violation some vendor MFTs answer with
    /// `E_UNEXPECTED`/`E_FAIL` (pattern: pf-encode-win). Sync MFTs
    /// (Microsoft software) answer `ProcessOutput` directly.
    /// Callers that only want to drain ready output pass a ~0 budget —
    /// queued events survive for the next call.
    pub fn next_au_within(&mut self, budget: Duration) -> Result<Option<EncodedAu>> {
        if self.event_rx.is_some() {
            self.harvest_events(budget);
            if self.pending_outputs == 0 {
                return Ok(None);
            }
            self.pending_outputs -= 1;
            return self.pump();
        }
        let deadline = std::time::Instant::now() + budget;
        loop {
            // Sync MFT: pump, then brief settle before giving up.
            if let Some(au) = self.pump()? {
                return Ok(Some(au));
            }
            std::thread::sleep(Duration::from_millis(2));
            if deadline
                .saturating_duration_since(std::time::Instant::now())
                .is_zero()
            {
                return Ok(None);
            }
        }
    }
}

impl Encoder for MfEncoder {
    fn submit(&mut self, frame: Input, pts: Duration) -> Result<bool> {
        match frame {
            Input::Texture(tex) => {
                let buffer =
                    unsafe { MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, &tex, 0, false) }
                        .context("MFCreateDXGISurfaceBuffer")?;
                // The DXGI buffer opens with length 0 — MFTs that read
                // it as a byte count would see an empty frame (pattern:
                // pf-encode-win).
                if let Ok(len) = buffer
                    .cast::<windows::Win32::Media::MediaFoundation::IMF2DBuffer>()
                    .and_then(|b| unsafe { b.GetContiguousLength() })
                {
                    let _ = unsafe { buffer.SetCurrentLength(len) };
                }
                let sample = unsafe { MFCreateSample() }.context("MFCreateSample")?;
                unsafe {
                    sample.AddBuffer(&buffer)?;
                }
                self.push(&sample, pts)
            }
            Input::Nv12(data) => {
                anyhow::ensure!(
                    data.len() == (self.width * self.height * 3 / 2) as usize,
                    "NV12 size mismatch"
                );
                let buffer = unsafe { MFCreateMemoryBuffer(data.len() as u32) }
                    .context("MFCreateMemoryBuffer")?;
                let (mut p, mut max) = (ptr::null_mut(), 0u32);
                unsafe {
                    buffer.Lock(&mut p, Some(&mut max), None).context("Lock")?;
                    ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
                    buffer.Unlock()?;
                    buffer.SetCurrentLength(data.len() as u32)?;
                }
                let sample = unsafe { MFCreateSample() }.context("MFCreateSample")?;
                unsafe {
                    sample.AddBuffer(&buffer)?;
                }
                self.push(&sample, pts)
            }
        }
    }

    fn next_au(&mut self) -> Result<Option<EncodedAu>> {
        self.next_au_within(Duration::from_millis(50))
    }

    fn force_keyframe(&mut self) {
        advisory(
            &self.codec_api,
            &CODECAPI_AVEncVideoForceKeyFrame,
            "force keyframe",
            1u32,
        );
    }

    fn set_bitrate(&mut self, bps: u64) {
        advisory(
            &self.codec_api,
            &CODECAPI_AVEncCommonMeanBitRate,
            "bitrate",
            bps.min(u64::from(u32::MAX)) as u32,
        );
    }
}

impl Drop for MfEncoder {
    /// The event pump holds the MFT (through `evgen`) from inside the MFT's
    /// own event queue, so merely releasing our reference leaks the encoder
    /// — and its hardware session — for good. Stop the pump and shut the
    /// MFT down so a restarted or resized stream really frees the old one.
    fn drop(&mut self) {
        if let Some(ev) = &self._events {
            ev.stopped.store(true, Ordering::SeqCst);
        }
        unsafe {
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            if let Some(a) = self.activate.take() {
                let _ = a.ShutdownObject();
            }
        }
    }
}

impl MfEncoder {
    /// End-of-stream: ask the MFT to flush, then pump until it is
    /// hungry again.
    pub fn drain(&mut self) -> Result<Vec<EncodedAu>> {
        unsafe {
            self.mft
                .ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0)
                .context("DRAIN")?;
        }
        let mut aus = Vec::new();
        while let Some(au) = self.next_au_within(Duration::from_millis(500))? {
            aus.push(au);
        }
        Ok(aus)
    }
}

fn advisory<T>(api: &ICodecAPI, key: &GUID, name: &str, value: T)
where
    T: Into<VARIANT> + Copy + std::fmt::Debug,
{
    let v = value.into();
    if let Err(e) = unsafe { api.SetValue(key, &v) } {
        tracing::debug!(property = name, ?value, error = %e, "MFT declined codec property");
    }
}

fn ensure_mf() -> Result<()> {
    static ONCE: std::sync::OnceLock<Result<(), String>> = std::sync::OnceLock::new();
    let r = ONCE.get_or_init(|| unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        MFStartup(MF_VERSION, MFSTARTUP_LITE).map_err(|e| e.message())
    });
    match r {
        Ok(()) => Ok(()),
        Err(e) => Err(anyhow!("MFStartup: {e}")),
    }
}

/// Hardware H264 MFTs first; the bundled Microsoft software encoder as
/// the last resort so a session never dies for want of a GPU.
/// The bundled Microsoft software H.264 encoder — always present.
fn activate_software() -> Result<IMFTransform> {
    unsafe {
        CoCreateInstance(
            &CLSID_MSH264EncoderMFT,
            None,
            windows::Win32::System::Com::CLSCTX_ALL,
        )
        .context("CLSID_MSH264EncoderMFT")
    }
}

fn activate_h264() -> Result<(IMFTransform, Option<IMFActivate>)> {
    unsafe {
        let mut attrs: Option<IMFAttributes> = None;
        MFCreateAttributes(&mut attrs, 1).context("MFCreateAttributes")?;
        let attrs = attrs.ok_or_else(|| anyhow!("MFCreateAttributes: none"))?;
        let input = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: MFVideoFormat_NV12,
        };
        let output = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: MFVideoFormat_H264,
        };
        let mut array: *mut Option<IMFActivate> = ptr::null_mut();
        let mut count = 0u32;
        MFTEnum2(
            MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
            Some(&input),
            Some(&output),
            &attrs,
            &mut array,
            &mut count,
        )
        .context("MFTEnum2")?;
        for i in 0..count as usize {
            if let Some(a) = ptr::read(array.add(i))
                && let Ok(mft) = a.ActivateObject::<IMFTransform>()
            {
                if let Ok(len) = a.GetStringLength(
                    &windows::Win32::Media::MediaFoundation::MFT_FRIENDLY_NAME_Attribute,
                ) {
                    let mut buf = vec![0u16; len as usize + 1];
                    if a.GetString(
                        &windows::Win32::Media::MediaFoundation::MFT_FRIENDLY_NAME_Attribute,
                        &mut buf,
                        None,
                    )
                    .is_ok()
                    {
                        tracing::info!(mft = %String::from_utf16_lossy(&buf[..len as usize]), "encoder MFT");
                    }
                }
                // Free the rest of the array before returning.
                for j in (i + 1)..count as usize {
                    let _ = ptr::read(array.add(j));
                }
                CoTaskMemFree(Some(array as *const _));
                return Ok((mft, Some(a)));
            }
        }
        CoTaskMemFree(Some(array as *const _));
        // No hardware MFT — the Microsoft software encoder always exists.
        Ok((activate_software()?, None))
    }
}

fn output_type(w: u32, h: u32, fps: u32, bitrate: u32) -> Result<IMFMediaType> {
    unsafe {
        let t = MFCreateMediaType().context("MFCreateMediaType (out)")?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
        t.SetUINT32(&MF_MT_AVG_BITRATE, bitrate)?;
        t.SetUINT64(&MF_MT_FRAME_SIZE, pack2(w, h))?;
        t.SetUINT64(&MF_MT_FRAME_RATE, pack2(fps.max(1), 1))?;
        t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack2(1, 1))?;
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        t.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)?;
        tag_bt709(&t)?;
        Ok(t)
    }
}

fn input_type(w: u32, h: u32, fps: u32) -> Result<IMFMediaType> {
    unsafe {
        let t = MFCreateMediaType().context("MFCreateMediaType (in)")?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
        t.SetUINT64(&MF_MT_FRAME_SIZE, pack2(w, h))?;
        t.SetUINT64(&MF_MT_FRAME_RATE, pack2(fps.max(1), 1))?;
        t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack2(1, 1))?;
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        tag_bt709(&t)?;
        Ok(t)
    }
}

/// BT.709 limited-range tagging, matching what our VP conversion writes.
fn tag_bt709(t: &IMFMediaType) -> Result<()> {
    unsafe {
        t.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
        t.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
        t.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
        t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
    }
    Ok(())
}
