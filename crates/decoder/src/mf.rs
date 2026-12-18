//! Media Foundation H.264 decoder — the Microsoft software MFT
//! (`CLSID_MSH264DecoderMFT`), synchronous. Hardware decoder MFTs can be
//! slotted behind the same submit/next_frame contract later.

use std::mem::ManuallyDrop;
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use windows::Win32::Foundation::{E_FAIL, E_NOTIMPL};
use windows::Win32::Media::MediaFoundation::{
    CLSID_MSH264DecoderMFT, CLSID_MSH265DecoderMFT, IMF2DBuffer, IMFActivate, IMFAsyncCallback,
    IMFAsyncCallback_Impl, IMFAsyncResult, IMFMediaEventGenerator, IMFMediaType, IMFSample,
    IMFTransform, MF_E_NOTACCEPTING, MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE,
    MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_SIZE, MF_MT_GEOMETRIC_APERTURE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE,
    MF_MT_SUBTYPE, MF_LOW_LATENCY, MF_TRANSFORM_ASYNC_UNLOCK, MF_VERSION, MFCreateAttributes, MFCreateMediaType,
    MFCreateMemoryBuffer, MFCreateSample, MFMediaType_Video, MFSTARTUP_LITE, MFStartup,
    MFT_CATEGORY_VIDEO_DECODER, MFT_ENUM_FLAG, MFT_MESSAGE_COMMAND_DRAIN,
    MFT_MESSAGE_COMMAND_FLUSH, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_END_STREAMING, MFT_OUTPUT_DATA_BUFFER, MFT_REGISTER_TYPE_INFO, MFTEnum2,
    MFVideoArea, MFVideoFormat_H264, MFVideoFormat_HEVC, MFVideoFormat_NV12,
    MFVideoInterlace_Progressive,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
};
use windows::core::{Interface, implement};

use crate::{DecodedFrame, Decoder};

/// Mirrors pt-encoder's sink: async MFTs deliver all events through a
///  callback chain into a plain channel.
struct EventShared {
    evgen: IMFMediaEventGenerator,
    tx: mpsc::Sender<u32>,
    /// Set on drop so the callback chain stops re-arming itself.
    stopped: AtomicBool,
}

unsafe impl Send for EventShared {}
unsafe impl Sync for EventShared {}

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
            Err(_) => return Ok(()),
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

/// Bitstream → NV12 decoder (Microsoft MFTs; codec picked at construction).
pub struct MfDecoder {
    mft: IMFTransform,
    out_buf_size: u32,
    event_rx: Option<mpsc::Receiver<u32>>,
    _events: Option<Arc<EventShared>>,
    /// Activation object of a packaged/hardware MFT (shut down on drop).
    activate: Option<IMFActivate>,
}

unsafe impl Send for MfDecoder {}

/// Wire codec id shared with `Msg::SessionStart::codec`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MfCodec {
    H264,
    Hevc,
}

impl MfDecoder {
    /// `w`/`h` hint the frame size into the media types — the packaged
    /// HEVC decoder rejects dimensionless types; 0 leaves them unset.
    pub fn new(codec: MfCodec, w: u32, h: u32) -> Result<Self> {
        ensure_mf()?;
        let (clsid, subtype) = match codec {
            MfCodec::H264 => (CLSID_MSH264DecoderMFT, MFVideoFormat_H264),
            MfCodec::Hevc => (CLSID_MSH265DecoderMFT, MFVideoFormat_HEVC),
        };
        let (mft, activate): (IMFTransform, Option<IMFActivate>) =
            match unsafe { CoCreateInstance(&clsid, None, CLSCTX_ALL) } {
                Ok(m) => (m, None),
                Err(e) => {
                    // Packaged decoders (the Store "HEVC Video Extensions")
                    // don't register their CLSID system-wide — they're only
                    // reachable through MFTEnum2 activation.
                    let info = MFT_REGISTER_TYPE_INFO {
                        guidMajorType: MFMediaType_Video,
                        guidSubtype: subtype,
                    };
                    let mut acts: *mut Option<IMFActivate> = ptr::null_mut();
                    let mut n = 0u32;
                    unsafe {
                        MFTEnum2(
                            MFT_CATEGORY_VIDEO_DECODER,
                            MFT_ENUM_FLAG(0x3F),
                            Some(&info),
                            None,
                            None,
                            &mut acts,
                            &mut n,
                        )
                    }
                    .with_context(|| format!("decoder MFT for {codec:?}: {e}"))?;
                    let mut found = None;
                    // Take ownership of every activator so the unused ones
                    // are released, then free the array itself.
                    for i in 0..n as usize {
                        let act = unsafe { ptr::read(acts.add(i)) };
                        if found.is_none()
                            && let Some(act) = act
                            && let Ok(m) = unsafe { act.ActivateObject::<IMFTransform>() }
                        {
                            found = Some((m, act));
                        }
                    }
                    if !acts.is_null() {
                        unsafe { CoTaskMemFree(Some(acts as *const _)) };
                    }
                    let (m, act) = found
                        .with_context(|| format!("decoder MFT for {codec:?}: {e}"))?;
                    (m, Some(act))
                }
            };
        if let Ok(attrs) = unsafe { mft.GetAttributes() } {
            let _ = unsafe { attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1) };
            // Emit each frame as soon as it is decoded. By default the
            // decoder holds several back (reorder / pipeline depth), which
            // is steady extra latency on a live stream with no B-frames.
            let _ = unsafe { attrs.SetUINT32(&MF_LOW_LATENCY, 1) };
        }
        unsafe {
            mft.SetInputType(0, &input_type(subtype, w, h)?, 0)
                .context("SetInputType")?;
            // NV12 output: pick it from the decoder's offered types.
            let mut set = false;
            for i in 0..64 {
                match mft.GetOutputAvailableType(0, i) {
                    Ok(t) => {
                        let st = t.GetGUID(&MF_MT_SUBTYPE)?;
                        if st == MFVideoFormat_NV12 {
                            if w > 0 {
                                let _ =
                                    t.SetUINT64(&MF_MT_FRAME_SIZE, ((w as u64) << 32) | h as u64);
                            }
                            mft.SetOutputType(0, &t, 0).context("SetOutputType")?;
                            set = true;
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            if !set {
                return Err(anyhow!("decoder offers no NV12 output"));
            }
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
                .context("BEGIN_STREAMING")?;
        }
        let out_buf_size = output_buf_size(&mft)?;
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
        Ok(Self {
            mft,
            out_buf_size,
            event_rx,
            _events: events,
            activate,
        })
    }

    fn refresh_output_size(&mut self) -> Result<()> {
        self.out_buf_size = output_buf_size(&self.mft)?;
        Ok(())
    }

    fn renegotiate_output(&self) -> Result<()> {
        // STREAM_CHANGE: the bitstream's SPS changed — take the type the
        // decoder offers.
        unsafe {
            let t = self
                .mft
                .GetOutputAvailableType(0, 0)
                .context("GetOutputAvailableType")?;
            self.mft.SetOutputType(0, &t, 0).context("SetOutputType")
        }
    }

    fn read_nv12(&self, sample: &IMFSample) -> Result<(u32, u32, Vec<u8>)> {
        let buffer =
            unsafe { sample.ConvertToContiguousBuffer() }.context("ConvertToContiguousBuffer")?;
        let len = unsafe { buffer.GetCurrentLength() }.unwrap_or(0) as usize;
        let (tw, th) = output_size(&self.mft).unwrap_or((0, 0));
        if let Ok(buf2d) = buffer.cast::<IMF2DBuffer>() {
            unsafe {
                let (mut p, mut pitch) = (ptr::null_mut(), 0i32);
                buf2d.Lock2D(&mut p, &mut pitch).context("Lock2D")?;
                let pitch = pitch.unsigned_abs() as usize;
                let out = if pitch == 0 {
                    Err(anyhow!("decoder buffer has a zero pitch"))
                } else {
                    // The buffer is `pitch * aligned_h * 3 / 2`: the chroma
                    // plane starts after the codec-ALIGNED luma height
                    // (1088 for 1080p), not after the visible height.
                    let rows = len / pitch;
                    let aligned_h = rows * 2 / 3;
                    let w = (tw as usize).min(pitch).max(1);
                    let h = if th > 0 { th as usize } else { aligned_h };
                    let h = h.min(aligned_h);
                    let src = std::slice::from_raw_parts(p, pitch * rows);
                    Ok(copy_nv12(src, pitch, aligned_h, w, h))
                };
                let _ = buf2d.Unlock2D();
                let (w, h, nv12) = out?;
                return Ok((w as u32, h as u32, nv12));
            }
        }
        // Linear buffer: luma then interleaved UV, rows `stride` bytes apart.
        anyhow::ensure!(tw > 0 && th > 0, "decoder reported no output size");
        let (tw, th) = (tw as usize, th as usize);
        let stride = unsafe { self.mft.GetOutputCurrentType(0) }
            .ok()
            .and_then(|t| unsafe { t.GetUINT32(&MF_MT_DEFAULT_STRIDE) }.ok())
            .map(|s| (s as i32).unsigned_abs() as usize)
            .filter(|&s| s >= tw)
            .unwrap_or(tw);
        let aligned_h = (len / stride * 2 / 3).max(th);
        let mut p = ptr::null_mut();
        let mut cur = 0u32;
        unsafe { buffer.Lock(&mut p, None, Some(&mut cur)) }.context("Lock")?;
        let n = (cur as usize).min(len);
        let out = if n < stride * (th + th / 2).min(aligned_h * 3 / 2) {
            Err(anyhow!("decoder buffer too short ({n} bytes)"))
        } else {
            let src = unsafe { std::slice::from_raw_parts(p, n) };
            Ok(copy_nv12(src, stride, aligned_h, tw, th))
        };
        let _ = unsafe { buffer.Unlock() };
        let (w, h, nv12) = out?;
        Ok((w as u32, h as u32, nv12))
    }
}

/// Repack a padded NV12 buffer (`pitch` bytes per row, luma `aligned_h`
/// rows tall) into a tight `w`×`h` frame. Returns `(w, h, bytes)`.
fn copy_nv12(src: &[u8], pitch: usize, aligned_h: usize, w: usize, h: usize) -> (usize, usize, Vec<u8>) {
    let mut nv12 = Vec::with_capacity(w * h * 3 / 2);
    for y in 0..h {
        nv12.extend_from_slice(&src[y * pitch..y * pitch + w]);
    }
    let chroma = aligned_h * pitch;
    for y in 0..h / 2 {
        let o = chroma + y * pitch;
        nv12.extend_from_slice(&src[o..o + w]);
    }
    (w, h, nv12)
}

impl Drop for MfDecoder {
    /// Same cycle as the encoder: the event pump keeps an async MFT alive
    /// from inside its own queue, so stop it and shut the MFT down.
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

impl Decoder for MfDecoder {
    fn submit(&mut self, au: &[u8], pts: Duration) -> Result<()> {
        let buffer =
            unsafe { MFCreateMemoryBuffer(au.len() as u32) }.context("MFCreateMemoryBuffer")?;
        let (mut p, mut _max) = (ptr::null_mut(), 0u32);
        unsafe {
            buffer.Lock(&mut p, Some(&mut _max), None).context("Lock")?;
            ptr::copy_nonoverlapping(au.as_ptr(), p, au.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(au.len() as u32)?;
        }
        let sample = unsafe { MFCreateSample() }.context("MFCreateSample")?;
        unsafe {
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime((pts.as_nanos() / 100) as i64)?;
        }
        for _ in 0..2000 {
            match unsafe { self.mft.ProcessInput(0, &sample, 0) } {
                Ok(()) => return Ok(()),
                Err(e) if e.code() == MF_E_NOTACCEPTING => {
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(e) => return Err(e).context("ProcessInput"),
            }
        }
        Err(anyhow!("decoder never accepted input"))
    }

    /// Flushes queued frames at end-of-stream.
    fn drain(&mut self) -> Result<Vec<DecodedFrame>> {
        unsafe {
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0);
        }
        let mut out = Vec::new();
        while let Some(f) = self.next_frame_within(Duration::from_millis(500))? {
            out.push(f);
        }
        Ok(out)
    }

    fn next_frame(&mut self) -> Result<Option<DecodedFrame>> {
        self.next_frame_within(Duration::from_millis(100))
    }

    fn poll_frame(&mut self) -> Result<Option<DecodedFrame>> {
        self.next_frame_within(Duration::ZERO)
    }
}

impl MfDecoder {
    fn next_frame_within(&mut self, budget: Duration) -> Result<Option<DecodedFrame>> {
        let deadline = std::time::Instant::now() + budget;
        loop {
            match self.pump_frame() {
                Ok(Some(f)) => return Ok(Some(f)),
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => {}
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    self.renegotiate_output()?;
                    self.refresh_output_size()?;
                    continue;
                }
                Err(e) => return Err(anyhow!("ProcessOutput: {e}")),
                Ok(None) => unreachable!(),
            }
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return Ok(None);
            }
            if let Some(rx) = &self.event_rx {
                let _ = rx.recv_timeout(left.min(Duration::from_millis(10)));
            } else {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }

    fn pump_frame(&mut self) -> Result<Option<DecodedFrame>, windows::core::Error> {
        let out_sample = unsafe { MFCreateSample() }?;
        let out_buf = unsafe { MFCreateMemoryBuffer(self.out_buf_size) }?;
        unsafe { out_sample.AddBuffer(&out_buf) }?;
        let mut out = [MFT_OUTPUT_DATA_BUFFER {
            dwStreamID: 0,
            pSample: ManuallyDrop::new(Some(out_sample)),
            dwStatus: 0,
            pEvents: ManuallyDrop::new(None),
        }];
        let mut status = 0u32;
        let r = unsafe { self.mft.ProcessOutput(0, &mut out, &mut status) };
        let sample = unsafe { ManuallyDrop::take(&mut out[0].pSample) };
        let _events = unsafe { ManuallyDrop::take(&mut out[0].pEvents) };
        match r {
            Ok(()) => {
                let Some(sample) = sample else {
                    return Err(E_FAIL.into());
                };
                let (w, h, nv12) = self.read_nv12(&sample).map_err(|e| {
                    windows::core::Error::new(windows::core::HRESULT(-1), e.to_string())
                })?;
                let hns = unsafe { sample.GetSampleTime() }.unwrap_or(0);
                Ok(Some(DecodedFrame {
                    width: w,
                    height: h,
                    nv12,
                    pts: Duration::from_nanos((hns.max(0) as u64) * 100),
                }))
            }
            Err(e) => Err(e),
        }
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

fn input_type(subtype: windows::core::GUID, w: u32, h: u32) -> Result<IMFMediaType> {
    unsafe {
        let t = MFCreateMediaType().context("MFCreateMediaType")?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        t.SetGUID(&MF_MT_SUBTYPE, &subtype)?;
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        if w > 0 {
            t.SetUINT64(&MF_MT_FRAME_SIZE, ((w as u64) << 32) | h as u64)?;
        }
        Ok(t)
    }
}

fn output_buf_size(mft: &IMFTransform) -> Result<u32> {
    let info = unsafe { mft.GetOutputStreamInfo(0) }.context("GetOutputStreamInfo")?;
    // 4 KiB floor for a codec that answers before any input.
    Ok(info.cbSize.max(4096))
}

/// Reads visible width/height from the negotiated output type.
fn output_size(mft: &IMFTransform) -> Result<(u32, u32)> {
    unsafe {
        let t = mft
            .GetOutputCurrentType(0)
            .context("GetOutputCurrentType")?;
        let packed = t.GetUINT64(&MF_MT_FRAME_SIZE)?;
        let (mut w, mut h) = ((packed >> 32) as u32, packed as u32);
        // FRAME_SIZE is codec-aligned (e.g. 1376 for a 1366 display);
        // the geometric aperture carries the visible area from SPS
        // cropping — use it when the MFT provides one.
        let mut area = MFVideoArea::default();
        let buf = std::slice::from_raw_parts_mut(
            &mut area as *mut MFVideoArea as *mut u8,
            std::mem::size_of::<MFVideoArea>(),
        );
        if t.GetBlob(&MF_MT_GEOMETRIC_APERTURE, buf, None).is_ok()
            && area.Area.cx > 0
            && area.Area.cy > 0
        {
            w = area.Area.cx as u32;
            h = area.Area.cy as u32;
        }
        Ok((w, h))
    }
}

// Referenced so rust-analyzer doesn't flag the helper set.
const _: fn() = || {
    let _ = MFVideoFormat_NV12;
    let _ = MFCreateAttributes;
};

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Media::MediaFoundation::{
        MFT_CATEGORY_VIDEO_DECODER, MFT_REGISTER_TYPE_INFO, MFTEnum,
    };

    /// Diagnostic: list every registered video decoder MFT and whether
    /// any accepts HEVC. Run: `cargo test -p pt-decoder enum -- --nocapture`.
    #[test]
    fn enum_video_decoders() {
        ensure_mf().unwrap();
        let all = |input: Option<*const MFT_REGISTER_TYPE_INFO>| unsafe {
            let mut guids = ptr::null_mut();
            let mut n = 0u32;
            MFTEnum(
                MFT_CATEGORY_VIDEO_DECODER,
                0,
                input,
                None,
                None,
                &mut guids,
                &mut n,
            )
            .map(|_| std::slice::from_raw_parts(guids, n as usize).to_vec())
        };
        for g in all(None).unwrap_or_default() {
            println!("decoder clsid: {g:?}");
        }
        let hevc = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: MFVideoFormat_HEVC,
        };
        let list = all(Some(&hevc)).unwrap_or_default();
        println!("hevc decoders (MFTEnum): {}", list.len());
        for g in &list {
            println!("  hevc clsid: {g:?}");
        }
        // MFTEnum2 sees local/packaged MFTs that the legacy API skips.
        unsafe {
            use windows::Win32::Media::MediaFoundation::{
                MFT_ENUM_FLAG, MFT_FRIENDLY_NAME_Attribute, MFT_TRANSFORM_CLSID_Attribute, MFTEnum2,
            };
            let mut acts = ptr::null_mut();
            let mut n = 0u32;
            let r = MFTEnum2(
                MFT_CATEGORY_VIDEO_DECODER,
                MFT_ENUM_FLAG(0x3F),
                Some(&hevc),
                None,
                None,
                &mut acts,
                &mut n,
            );
            println!("hevc decoders (MFTEnum2): r={r:?} n={n}");
            for i in 0..n {
                let act = (*acts.add(i as usize)).as_ref().unwrap();
                let mut buf = windows::core::PWSTR::null();
                let name = act
                    .GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut buf, ptr::null_mut())
                    .map(|_| buf.to_string().unwrap_or_default());
                let clsid = act.GetGUID(&MFT_TRANSFORM_CLSID_Attribute);
                println!("  {name:?} {clsid:?}");
            }
        }
    }
}
