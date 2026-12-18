//! AMD AMF hardware H.264 encoder (`amfrt64.dll`, COM-style API via
//! `amffi`). DX11 surfaces are imported zero-copy through
//! `CreateSurfaceFromDX11Native`; CPU NV12 goes through host-memory
//! surfaces. Unlike the async MFT path, AMF keeps several inputs in
//! flight, so throughput is not bound by single-frame latency.

use std::collections::VecDeque;
use std::time::Duration;

use amffi::components::video_encoder_hevc::{
    AMF_VIDEO_ENCODER_HEVC_INPUT_COLOR_PROFILE, AMF_VIDEO_ENCODER_HEVC_OUTPUT_COLOR_PRIMARIES,
    AMF_VIDEO_ENCODER_HEVC_OUTPUT_COLOR_PROFILE, AMF_VIDEO_ENCODER_HEVC_OUTPUT_FULL_RANGE_COLOR,
    AMF_VIDEO_ENCODER_HEVC_OUTPUT_TRANSFER_CHARACTERISTIC,
    AMF_VIDEO_ENCODER_HEVC, AMF_VIDEO_ENCODER_HEVC_FORCE_PICTURE_TYPE,
    AMF_VIDEO_ENCODER_HEVC_FRAMERATE, AMF_VIDEO_ENCODER_HEVC_FRAMESIZE,
    AMF_VIDEO_ENCODER_HEVC_GOP_SIZE, AMF_VIDEO_ENCODER_HEVC_HEADER_INSERTION_MODE,
    AMF_VIDEO_ENCODER_HEVC_NUM_GOPS_PER_IDR,
    AMF_VIDEO_ENCODER_HEVC_OUTPUT_DATA_TYPE, AMF_VIDEO_ENCODER_HEVC_PEAK_BITRATE,
    AMF_VIDEO_ENCODER_HEVC_PROFILE, AMF_VIDEO_ENCODER_HEVC_QUALITY_PRESET,
    AMF_VIDEO_ENCODER_HEVC_RATE_CONTROL_METHOD, AMF_VIDEO_ENCODER_HEVC_TARGET_BITRATE,
    AMF_VIDEO_ENCODER_HEVC_TIER, AMF_VIDEO_ENCODER_HEVC_USAGE, AMFVideoEncoderHevcDataType,
    AMFVideoEncoderHevcPictureType, AMFVideoEncoderHevcProfile, AMFVideoEncoderHevcQualityPreset,
    AMFVideoEncoderHevcRateControlMethod, AMFVideoEncoderHevcTier, AMFVideoEncoderHevcUsage,
    AMFVideoHeaderInsertionMode,
};
use amffi::components::video_encoder_vce::{
    AMF_VIDEO_ENCODER_FULL_RANGE_COLOR, AMF_VIDEO_ENCODER_INPUT_COLOR_PROFILE,
    AMF_VIDEO_ENCODER_OUTPUT_COLOR_PRIMARIES, AMF_VIDEO_ENCODER_OUTPUT_COLOR_PROFILE,
    AMF_VIDEO_ENCODER_OUTPUT_TRANSFER_CHARACTERISTIC,
    AMF_VIDEO_ENCODER_EXTRADATA, AMF_VIDEO_ENCODER_FORCE_PICTURE_TYPE, AMF_VIDEO_ENCODER_FRAMERATE,
    AMF_VIDEO_ENCODER_FRAMESIZE, AMF_VIDEO_ENCODER_IDR_PERIOD,
    AMF_VIDEO_ENCODER_MAX_CONSECUTIVE_BPICTURES, AMF_VIDEO_ENCODER_OUTPUT_DATA_TYPE,
    AMF_VIDEO_ENCODER_PEAK_BITRATE, AMF_VIDEO_ENCODER_PROFILE, AMF_VIDEO_ENCODER_PROFILE_LEVEL,
    AMF_VIDEO_ENCODER_QUALITY_PRESET, AMF_VIDEO_ENCODER_RATE_CONTROL_METHOD,
    AMF_VIDEO_ENCODER_TARGET_BITRATE, AMF_VIDEO_ENCODER_USAGE, AMF_VIDEO_ENCODER_VCE_AVC,
    AMFVideoEncoderOutputDataType, AMFVideoEncoderPictureType, AMFVideoEncoderProfile,
    AMFVideoEncoderQualityPreset, AMFVideoEncoderRateControlMethod, AMFVideoEncoderUsage,
};
use amffi::core::buffer::AMFBuffer;
use amffi::core::context::{AMFContext, AMFContext1};
use amffi::core::data::{AMFDXVersion, AMFMemoryType};
use amffi::core::interface::Interface as _;
use amffi::core::platform::{AMFRate, AMFSize};
use amffi::core::result::AMFError;
use amffi::core::surface::{AMFSurface, AMFSurfaceFormat};
use amffi::core::variant::AMFVariants;
use amffi::core::version::AMF_VERSION;
use anyhow::{Result, anyhow};
use windows::Win32::Graphics::Direct3D11::ID3D11Device;
use windows::core::Interface as _;

use super::{EncodedAu, Encoder, Input};

/// Which AMF component to drive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AmfCodec {
    Avc,
    Hevc,
}

/// AMF-backed encoder feeding a DX11 device (H.264 or HEVC).
pub struct AmfEncoder {
    context: AMFContext1,
    enc: amffi::components::component::AMFComponent,
    codec: AmfCodec,
    /// SPS+PPS Annex-B header prepended to every IDR AU so a client
    /// joining mid-stream can decode immediately. Empty for HEVC —
    /// its headers ride in-band via `HevcHeaderInsertionMode`.
    sps_pps: Vec<u8>,
    width: u32,
    height: u32,
    want_idr: bool,
    pending: VecDeque<EncodedAu>,
}

impl AmfEncoder {
    /// H.264 (AVC) encoder.
    pub fn new(
        width: u32,
        height: u32,
        fps: u32,
        bitrate_bps: u64,
        device: Option<&ID3D11Device>,
    ) -> Result<Self> {
        Self::build(width, height, fps, bitrate_bps, device, AmfCodec::Avc)
    }

    /// HEVC (H.265) encoder — ~40% smaller bitstream at equal quality.
    pub fn new_hevc(
        width: u32,
        height: u32,
        fps: u32,
        bitrate_bps: u64,
        device: Option<&ID3D11Device>,
    ) -> Result<Self> {
        Self::build(width, height, fps, bitrate_bps, device, AmfCodec::Hevc)
    }

    fn build(
        width: u32,
        height: u32,
        fps: u32,
        bitrate_bps: u64,
        device: Option<&ID3D11Device>,
        codec: AmfCodec,
    ) -> Result<Self> {
        let library = amffi::amf_init().map_err(|e| anyhow!("amfrt64 load: {e}"))?;
        let factory = library
            .init_factory(AMF_VERSION)
            .map_err(|e| anyhow!("AMF factory: {e:?}"))?;
        let context = factory
            .create_context()
            .map_err(|e| anyhow!("AMF context: {e:?}"))?;
        let context = context
            .cast::<AMFContext1>()
            .map_err(|e| anyhow!("AMFContext1: {e:?}"))?;
        // `None` lets AMF pick a device — needed for host-surface input.
        let dev = device
            .map(|d| d.as_raw() as *mut _)
            .unwrap_or(std::ptr::null_mut());
        unsafe {
            context
                .init_dx11_raw(dev, AMFDXVersion::DX11_0)
                .map_err(|e| anyhow!("AMF InitDX11: {e:?}"))?;
        }

        let component = match codec {
            AmfCodec::Avc => AMF_VIDEO_ENCODER_VCE_AVC,
            AmfCodec::Hevc => AMF_VIDEO_ENCODER_HEVC,
        };
        let enc = factory
            .create_component(&context, component)
            .map_err(|e| anyhow!("AMF {codec:?} component: {e:?}"))?;
        let set = |name: &widestring::WideCStr, value: i64, what: &str| {
            enc.set_property(name, value)
                .map_err(|e| anyhow!("{what}: {e:?}"))
        };
        let bps = bitrate_bps.min(i64::MAX as u64) as i64;
        // ~30 s IDR interval: a periodic IDR remains the resync
        // backstop, but a short cadence shows as a visible pop every
        // GOP. Explicit RequestIdr + NACK repair cover routine loss.
        let gop = i64::from(fps.saturating_mul(30).max(1));
        let idr_period = gop;
        match codec {
            AmfCodec::Avc => {
                set(
                    AMF_VIDEO_ENCODER_USAGE,
                    AMFVideoEncoderUsage::UltraLowLatency as i64,
                    "usage",
                )?;
                set(
                    AMF_VIDEO_ENCODER_PROFILE,
                    AMFVideoEncoderProfile::High as i64,
                    "profile",
                )?;
                set(AMF_VIDEO_ENCODER_PROFILE_LEVEL, 42, "profile level")?;
                set(
                    AMF_VIDEO_ENCODER_QUALITY_PRESET,
                    AMFVideoEncoderQualityPreset::Speed as i64,
                    "quality preset",
                )?;
                set(
                    AMF_VIDEO_ENCODER_RATE_CONTROL_METHOD,
                    AMFVideoEncoderRateControlMethod::LatencyConstrainedVbr as i64,
                    "rc method",
                )?;
                set(AMF_VIDEO_ENCODER_TARGET_BITRATE, bps, "bitrate")?;
                set(AMF_VIDEO_ENCODER_PEAK_BITRATE, bps * 3 / 2, "peak bitrate")?;
                set(AMF_VIDEO_ENCODER_MAX_CONSECUTIVE_BPICTURES, 0, "b-pictures")?;
                set(AMF_VIDEO_ENCODER_IDR_PERIOD, idr_period, "idr period")?;
                enc.set_property(
                    AMF_VIDEO_ENCODER_FRAMESIZE,
                    AMFSize::new(width as i32, height as i32),
                )
                .map_err(|e| anyhow!("frame size: {e:?}"))?;
                enc.set_property(AMF_VIDEO_ENCODER_FRAMERATE, AMFRate::new(fps, 1))
                    .map_err(|e| anyhow!("frame rate: {e:?}"))?;
            }
            AmfCodec::Hevc => {
                set(
                    AMF_VIDEO_ENCODER_HEVC_USAGE,
                    AMFVideoEncoderHevcUsage::UltraLowLatency as i64,
                    "usage",
                )?;
                set(
                    AMF_VIDEO_ENCODER_HEVC_PROFILE,
                    AMFVideoEncoderHevcProfile::Main as i64,
                    "profile",
                )?;
                set(
                    AMF_VIDEO_ENCODER_HEVC_TIER,
                    AMFVideoEncoderHevcTier::Main as i64,
                    "tier",
                )?;
                set(
                    AMF_VIDEO_ENCODER_HEVC_QUALITY_PRESET,
                    AMFVideoEncoderHevcQualityPreset::Speed as i64,
                    "quality preset",
                )?;
                set(
                    AMF_VIDEO_ENCODER_HEVC_RATE_CONTROL_METHOD,
                    AMFVideoEncoderHevcRateControlMethod::LatencyConstrainedVbr as i64,
                    "rc method",
                )?;
                set(AMF_VIDEO_ENCODER_HEVC_TARGET_BITRATE, bps, "bitrate")?;
                set(
                    AMF_VIDEO_ENCODER_HEVC_PEAK_BITRATE,
                    bps * 3 / 2,
                    "peak bitrate",
                )?;
                set(AMF_VIDEO_ENCODER_HEVC_GOP_SIZE, gop / 15, "gop size")?;
                // IDR every 15 GOPs → same ~30 s cadence as AVC.
                set(
                    AMF_VIDEO_ENCODER_HEVC_NUM_GOPS_PER_IDR,
                    15,
                    "gops per idr",
                )?;
                // VPS/SPS/PPS in-band on every IDR — the HEVC extradata
                // is an hvcC record, NOT Annex-B, so unlike AVC it must
                // not be prepended by hand.
                set(
                    AMF_VIDEO_ENCODER_HEVC_HEADER_INSERTION_MODE,
                    AMFVideoHeaderInsertionMode::IdrAligned as i64,
                    "header insertion",
                )?;
                enc.set_property(
                    AMF_VIDEO_ENCODER_HEVC_FRAMESIZE,
                    AMFSize::new(width as i32, height as i32),
                )
                .map_err(|e| anyhow!("frame size: {e:?}"))?;
                enc.set_property(AMF_VIDEO_ENCODER_HEVC_FRAMERATE, AMFRate::new(fps, 1))
                    .map_err(|e| anyhow!("frame rate: {e:?}"))?;
            }
        }

        // Tag the stream BT.709 limited range — what the Video Processor
        // writes and every client assumes. Advisory: older runtimes may
        // not know some of these properties.
        let tag = |name: &widestring::WideCStr, value: i64| {
            if let Err(e) = enc.set_property(name, value) {
                tracing::debug!(?name, "AMF declined colour tag: {e:?}");
            }
        };
        match codec {
            AmfCodec::Avc => {
                let _ = enc.set_property(AMF_VIDEO_ENCODER_FULL_RANGE_COLOR, false);
                tag(AMF_VIDEO_ENCODER_INPUT_COLOR_PROFILE, 1); // BT.709
                tag(AMF_VIDEO_ENCODER_OUTPUT_COLOR_PROFILE, 1);
                tag(AMF_VIDEO_ENCODER_OUTPUT_COLOR_PRIMARIES, 1);
                tag(AMF_VIDEO_ENCODER_OUTPUT_TRANSFER_CHARACTERISTIC, 1);
            }
            AmfCodec::Hevc => {
                let _ = enc.set_property(AMF_VIDEO_ENCODER_HEVC_OUTPUT_FULL_RANGE_COLOR, false);
                tag(AMF_VIDEO_ENCODER_HEVC_INPUT_COLOR_PROFILE, 1);
                tag(AMF_VIDEO_ENCODER_HEVC_OUTPUT_COLOR_PROFILE, 1);
                tag(AMF_VIDEO_ENCODER_HEVC_OUTPUT_COLOR_PRIMARIES, 1);
                tag(AMF_VIDEO_ENCODER_HEVC_OUTPUT_TRANSFER_CHARACTERISTIC, 1);
            }
        }

        enc.init(AMFSurfaceFormat::Nv12, width as i32, height as i32)
            .map_err(|e| anyhow!("AMF encoder init: {e:?}"))?;

        let sps_pps = if codec == AmfCodec::Avc {
            match enc.get_property(AMF_VIDEO_ENCODER_EXTRADATA) {
                Ok(AMFVariants::Interface(i)) => i
                    .cast::<AMFBuffer>()
                    .map(|b| unsafe {
                        std::slice::from_raw_parts(
                            b.get_native() as *const u8,
                            b.get_size() as usize,
                        )
                        .to_vec()
                    })
                    .unwrap_or_default(),
                _ => Vec::new(),
            }
        } else {
            Vec::new()
        };
        tracing::info!(?codec, sps_pps = sps_pps.len(), "AMF encoder ready");
        Ok(Self {
            context,
            enc,
            codec,
            sps_pps,
            width,
            height,
            want_idr: false,
            pending: VecDeque::new(),
        })
    }

    /// Wrap our DX11 texture as an AMF surface (zero-copy import).
    fn surface_from_texture(
        &self,
        tex: &windows::Win32::Graphics::Direct3D11::ID3D11Texture2D,
    ) -> Result<AMFSurface> {
        use windows::core::Interface as _;
        // Borrow our (windows-0.61) texture as amffi's 0.62 type — same
        // transparent COM pointer layout.
        let raw = tex.as_raw();
        let tex62: &windows62::Win32::Graphics::Direct3D11::ID3D11Texture2D =
            unsafe { windows62::core::Interface::from_raw_borrowed(&raw) }
                .ok_or_else(|| anyhow!("null texture"))?;
        let base: &AMFContext = &self.context;
        base.create_surface_from_dx11_native(tex62)
            .map_err(|e| anyhow!("CreateSurfaceFromDX11Native: {e:?}"))
    }

    /// Host-memory NV12 surface — a fresh allocation per frame, since
    /// AMF holds the surface until the frame leaves the pipeline.
    fn surface_from_nv12(&self, nv12: &[u8]) -> Result<AMFSurface> {
        anyhow::ensure!(
            nv12.len() == (self.width as usize * self.height as usize * 3) / 2,
            "NV12 size mismatch"
        );
        let surface = self
            .context
            .alloc_surface(
                AMFMemoryType::Host,
                AMFSurfaceFormat::Nv12,
                self.width as i32,
                self.height as i32,
            )
            .map_err(|e| anyhow!("AMF alloc host surface: {e:?}"))?;
        // Plane 0 = Y, plane 1 = interleaved UV; honor the pitches.
        let planes = [
            (self.width as usize, self.height as usize, nv12),
            (
                self.width as usize / 2,
                self.height as usize / 2,
                &nv12[(self.width * self.height) as usize..],
            ),
        ];
        for (p, (row_bytes, rows, src)) in planes.into_iter().enumerate() {
            let plane = surface.get_plane_at(p as isize);
            let dst = plane.get_native() as *mut u8;
            let pitch = plane.get_h_pitch() as usize;
            for y in 0..rows {
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        src.as_ptr().add(y * row_bytes),
                        dst.add(y * pitch),
                        row_bytes,
                    );
                }
            }
        }
        Ok(surface)
    }

    /// Drain whatever the component has finished into `pending`.
    fn pump(&mut self) -> Result<()> {
        loop {
            match self.enc.query_output() {
                Ok(data) => {
                    let keyframe = match self.codec {
                        AmfCodec::Avc => matches!(
                            data.get_property(AMF_VIDEO_ENCODER_OUTPUT_DATA_TYPE),
                            Ok(AMFVariants::I64(t))
                                if t == AMFVideoEncoderOutputDataType::Idr as i64
                        ),
                        AmfCodec::Hevc => matches!(
                            data.get_property(AMF_VIDEO_ENCODER_HEVC_OUTPUT_DATA_TYPE),
                            Ok(AMFVariants::I64(t))
                                if t == AMFVideoEncoderHevcDataType::Idr as i64
                        ),
                    };
                    let pts = Duration::from_nanos(data.get_pts().max(0) as u64);
                    let buf = data
                        .cast::<AMFBuffer>()
                        .map_err(|e| anyhow!("output buffer cast: {e:?}"))?;
                    let bytes = unsafe {
                        std::slice::from_raw_parts(
                            buf.get_native() as *const u8,
                            buf.get_size() as usize,
                        )
                    };
                    // AMF only writes SPS/PPS into the first IDR —
                    // always prepend so every keyframe is self-decodable.
                    let data = if keyframe && !self.sps_pps.is_empty() {
                        let mut v = Vec::with_capacity(self.sps_pps.len() + bytes.len());
                        v.extend_from_slice(&self.sps_pps);
                        v.extend_from_slice(bytes);
                        v
                    } else {
                        bytes.to_vec()
                    };
                    self.pending.push_back(EncodedAu {
                        data,
                        keyframe,
                        pts,
                    });
                }
                Err(AMFError::Repeat) | Err(AMFError::Eof) => return Ok(()),
                Err(e) => return Err(anyhow!("AMF query output: {e:?}")),
            }
        }
    }
}

impl Encoder for AmfEncoder {
    fn submit(&mut self, frame: Input, pts: Duration) -> Result<bool> {
        let surface = match &frame {
            Input::Texture(tex) => self.surface_from_texture(tex)?,
            Input::Nv12(nv12) => self.surface_from_nv12(nv12)?,
        };
        surface.set_pts(pts.as_nanos() as i64);
        if self.want_idr {
            let r = match self.codec {
                AmfCodec::Avc => self.enc.set_property(
                    AMF_VIDEO_ENCODER_FORCE_PICTURE_TYPE,
                    AMFVideoEncoderPictureType::Idr as i64,
                ),
                AmfCodec::Hevc => self.enc.set_property(
                    AMF_VIDEO_ENCODER_HEVC_FORCE_PICTURE_TYPE,
                    AMFVideoEncoderHevcPictureType::Idr as i64,
                ),
            };
            r.map_err(|e| anyhow!("force IDR: {e:?}"))?;
        }
        match self.enc.submit_input(&surface) {
            Ok(()) => {
                // Only now is the request consumed: an `InputFull` retry
                // must still carry the forced IDR.
                self.want_idr = false;
                self.pump()?;
                Ok(true)
            }
            Err(AMFError::InputFull) => {
                self.pump()?;
                Ok(false)
            }
            Err(e) => Err(anyhow!("AMF submit: {e:?}")),
        }
    }

    fn next_au(&mut self) -> Result<Option<EncodedAu>> {
        self.pump()?;
        Ok(self.pending.pop_front())
    }

    fn next_au_within(&mut self, budget: Duration) -> Result<Option<EncodedAu>> {
        let deadline = std::time::Instant::now() + budget;
        loop {
            self.pump()?;
            if let au @ Some(_) = self.pending.pop_front() {
                return Ok(au);
            }
            if std::time::Instant::now() >= deadline {
                return Ok(None);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn force_keyframe(&mut self) {
        self.want_idr = true;
    }

    fn set_bitrate(&mut self, bps: u64) {
        let name = match self.codec {
            AmfCodec::Avc => AMF_VIDEO_ENCODER_TARGET_BITRATE,
            AmfCodec::Hevc => AMF_VIDEO_ENCODER_HEVC_TARGET_BITRATE,
        };
        let _ = self.enc.set_property(name, bps.min(i64::MAX as u64) as i64);
    }
}

// AMF objects are COM-style refcounted pointers; the AMF runtime is
// internally synchronized, so moving the encoder to the producer thread
// is safe as long as each instance is used from one thread at a time.
unsafe impl Send for AmfEncoder {}

#[allow(dead_code)]
fn _assert_ctx(_: &AMFContext) {}
