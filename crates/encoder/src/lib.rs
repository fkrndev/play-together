//! Hardware video encoder. Windows backend: Media Foundation H.264 MFT
//! driven synchronously (pattern: pf-encode-win `windows/mf.rs`
//! simplified — `MF_TRANSFORM_ASYNC_UNLOCK` + caller-thread
//! ProcessInput/ProcessOutput, Chromium-style).

use std::time::Duration;

use anyhow::Result;

#[cfg(windows)]
mod amf;
#[cfg(windows)]
mod mf;
#[cfg(windows)]
pub use amf::AmfEncoder;
#[cfg(windows)]
pub use mf::MfEncoder;

/// One access unit of bitstream (Annex-B for H.264).
pub struct EncodedAu {
    pub data: Vec<u8>,
    pub keyframe: bool,
    pub pts: Duration,
}

/// Frames an encoder accepts.
pub enum Input {
    /// NV12 texture on the device passed at construction (Windows).
    #[cfg(windows)]
    Texture(windows::Win32::Graphics::Direct3D11::ID3D11Texture2D),
    /// CPU-side NV12 pixels.
    Nv12(Vec<u8>),
}

/// Backend-agnostic encoder contract: submit a frame, then drain
/// access units until `next_au` yields `None`.
pub trait Encoder: Send {
    /// `Ok(false)` — the MFT had no input credit; keep the frame cached
    /// and retry next tick (latest-wins).
    fn submit(&mut self, frame: Input, pts: Duration) -> Result<bool>;
    fn next_au(&mut self) -> Result<Option<EncodedAu>>;
    /// Like `next_au` but may wait up to `budget` for an in-flight AU.
    /// A zero budget polls.
    fn next_au_within(&mut self, _budget: Duration) -> Result<Option<EncodedAu>> {
        self.next_au()
    }
    /// Emit the next AU as a keyframe (new client joining / loss burst).
    fn force_keyframe(&mut self);
    /// Live-retune the target bitrate for ABR. Advisory: a backend may
    /// clamp or ignore it — callers can't assume it took effect.
    fn set_bitrate(&mut self, _bps: u64) {}
}

#[cfg(windows)]
mod windows_impl {
    use super::*;

    /// Hardware-first H.264 encoder on `device` (or the OS default when
    /// `None`). Prefers the vendor runtime (AMF on AMD) — the vendor MFT
    /// serializes to one in-flight frame; falls back to the Microsoft
    /// software MFT last.
    pub fn h264(
        width: u32,
        height: u32,
        fps: u32,
        bitrate_bps: u64,
        device: Option<&windows::Win32::Graphics::Direct3D11::ID3D11Device>,
    ) -> Result<Box<dyn Encoder>> {
        if let Some(d) = device {
            match amf::AmfEncoder::new(width, height, fps, bitrate_bps, Some(d)) {
                Ok(e) => return Ok(Box::new(e)),
                Err(e) => {
                    tracing::warn!("AMF encoder unavailable ({e:#}); falling back to MFT");
                }
            }
        }
        Ok(Box::new(MfEncoder::new(
            width,
            height,
            fps,
            bitrate_bps,
            device,
        )?))
    }

    /// HEVC encoder — AMF only. ~40% smaller bitstream than H.264 at
    /// equal quality. Fails when AMF is unavailable (no MFT fallback —
    /// the vendor MFT path is not worth it for a secondary codec).
    pub fn h265(
        width: u32,
        height: u32,
        fps: u32,
        bitrate_bps: u64,
        device: Option<&windows::Win32::Graphics::Direct3D11::ID3D11Device>,
    ) -> Result<Box<dyn Encoder>> {
        Ok(Box::new(amf::AmfEncoder::new_hevc(
            width,
            height,
            fps,
            bitrate_bps,
            device,
        )?))
    }
}

#[cfg(windows)]
pub use windows_impl::{h264, h265};

#[cfg(test)]
mod tests {
    use super::*;

    /// Encodes 30 frames of a CPU-generated NV12 gradient through the
    /// real MFT (hardware if present, else the Microsoft software MFT).
    #[cfg(windows)]
    #[test]
    fn h264_encodes_synthetic_nv12() {
        let _ = tracing_subscriber::fmt()
            .with_env_filter("debug")
            .try_init();
        let (w, h) = (320u32, 240u32);
        let mut enc = h264(w, h, 30, 2_000_000, None).expect("encoder");
        let mut aus = Vec::new();
        for i in 0..30u64 {
            let mut bgra = vec![0u8; (w * h * 4) as usize];
            for (n, px) in bgra.chunks_exact_mut(4).enumerate() {
                px[0] = ((n + i as usize) % 256) as u8;
                px[1] = (n / w as usize % 256) as u8;
                px[2] = 0x80;
                px[3] = 0xFF;
            }
            let nv12 = pt_gpuconvert::cpu::bgra_to_nv12(&bgra, w, h);
            enc.submit(Input::Nv12(nv12), Duration::from_millis(i * 33))
                .expect("submit");
            while let Some(au) = enc.next_au().expect("au") {
                aus.push(au);
            }
        }
        while let Some(au) = enc
            .next_au_within(Duration::from_millis(300))
            .expect("drain")
        {
            aus.push(au);
        }
        assert!(!aus.is_empty(), "no access units out of the encoder");
        assert!(aus.iter().any(|a| a.keyframe), "no keyframe");
        assert!(
            aus.iter().all(|a| a.data.starts_with(&[0, 0, 0, 1])),
            "expected Annex-B"
        );
    }
}
