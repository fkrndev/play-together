//! Hardware video decoder. Windows backend: Media Foundation H.264
//! decoder MFT, synchronous ProcessInput/ProcessOutput (mirrors
//! `pt-encoder`'s driver, minus the async event pump — the Microsoft
//! software decoder answers inline).

use std::time::Duration;

use anyhow::Result;

#[cfg(windows)]
mod mf;
#[cfg(windows)]
pub use mf::MfDecoder;

/// One decoded frame.
pub struct DecodedFrame {
    pub width: u32,
    pub height: u32,
    /// NV12 (Y plane then interleaved UV).
    pub nv12: Vec<u8>,
    pub pts: Duration,
}

/// Backend-agnostic decoder contract.
pub trait Decoder: Send {
    /// One access unit of Annex-B bitstream.
    fn submit(&mut self, au: &[u8], pts: Duration) -> Result<()>;
    /// The next decoded frame, `None` when the decoder wants more input.
    fn next_frame(&mut self) -> Result<Option<DecodedFrame>>;
    /// Non-blocking poll — returns immediately once the decoder has no
    /// pending output. Use inside hot receive loops; `next_frame` may
    /// wait out a budget.
    fn poll_frame(&mut self) -> Result<Option<DecodedFrame>>;
    /// Flush queued frames at end-of-stream.
    fn drain(&mut self) -> Result<Vec<DecodedFrame>>;
}

#[cfg(windows)]
mod windows_impl {
    use super::*;

    /// H.264 decoder (Microsoft software MFT — always present; hardware
    /// MFTs get slotted in behind the same interface later). `w`/`h`
    /// may be 0 when the stream dims aren't known yet.
    pub fn h264(w: u32, h: u32) -> Result<MfDecoder> {
        MfDecoder::new(crate::mf::MfCodec::H264, w, h)
    }

    /// HEVC decoder (Microsoft MFT; on Windows 10 it ships via the
    /// "HEVC Video Extensions" codec pack, reachable only through
    /// MFTEnum2 activation).
    pub fn h265(w: u32, h: u32) -> Result<MfDecoder> {
        MfDecoder::new(crate::mf::MfCodec::Hevc, w, h)
    }

    /// Decoder for the codec id carried in `Msg::SessionStart::codec`
    /// (0 = H.264, 1 = HEVC; unknown ids fall back to H.264).
    pub fn for_codec(codec: u8, w: u32, h: u32) -> Result<MfDecoder> {
        match codec {
            1 => h265(w, h),
            _ => h264(w, h),
        }
    }
}

#[cfg(windows)]
pub use windows_impl::{for_codec, h264, h265};

#[cfg(test)]
mod tests {
    use super::*;
    use pt_encoder::Encoder as _;
    use std::time::Duration;

    /// Encode a synthetic gradient, decode it, verify the round-trip
    /// shape (codec is lossy — compare dimensions and luma centroid).
    #[cfg(windows)]
    #[test]
    fn h264_encode_decode_roundtrip() {
        let _ = tracing_subscriber::fmt()
            .with_env_filter("info,pt_encoder=debug")
            .try_init();
        let (w, h) = (320u32, 240u32);
        let mut enc = pt_encoder::h264(w, h, 30, 2_000_000, None).expect("encoder");
        let mut dec = h264(0, 0).expect("decoder");
        let mut src_y = 0f64;
        let mut frames = 0usize;

        for i in 0..30u64 {
            let mut bgra = vec![0u8; (w * h * 4) as usize];
            for (n, px) in bgra.chunks_exact_mut(4).enumerate() {
                px[0] = ((n + i as usize) % 256) as u8;
                px[1] = (n / w as usize % 256) as u8;
                px[2] = 0x80;
                px[3] = 0xFF;
            }
            let mut nv12 = vec![0u8; (w * h * 3 / 2) as usize];
            for y in 0..h {
                for x in 0..w {
                    let s = ((y * w + x) * 4) as usize;
                    let (b, g, r) = (bgra[s] as u32, bgra[s + 1] as u32, bgra[s + 2] as u32);
                    nv12[(y * w + x) as usize] =
                        (16 + (66 * r + 129 * g + 25 * b + 128) / 256) as u8;
                }
            }
            if i == 5 {
                src_y = nv12[..(w * h) as usize]
                    .iter()
                    .map(|&v| v as f64)
                    .sum::<f64>()
                    / (w * h) as f64;
            }
            let pts = Duration::from_millis(i * 33);
            enc.submit(pt_encoder::Input::Nv12(nv12), pts)
                .expect("submit");
            while let Some(au) = enc.next_au().expect("au") {
                dec.submit(&au.data, au.pts).expect("dec submit");
                while let Some(f) = dec.next_frame().expect("frame") {
                    frames += 1;
                    assert_eq!((f.width, f.height), (w, h));
                    if i == 5 {
                        let got_y = f.nv12[..(w * h) as usize]
                            .iter()
                            .map(|&v| v as f64)
                            .sum::<f64>()
                            / (w * h) as f64;
                        assert!(
                            (got_y - src_y).abs() < 30.0,
                            "decoded luma {got_y} vs source {src_y}"
                        );
                    }
                }
            }
        }
        while let Some(au) = enc
            .next_au_within(Duration::from_millis(300))
            .expect("drain")
        {
            dec.submit(&au.data, au.pts).expect("dec submit");
        }
        frames += dec.drain().expect("dec drain").len();
        assert!(frames > 0, "decoder produced nothing");
        println!("decoded {frames} frames");
    }

    /// Encode a two-colour NV12 frame, decode it, and check that the
    /// chroma plane — not just luma — survived. Heights that are not a
    /// multiple of 16 (1080p, 768p) make the decoder pad its buffer, and
    /// a wrong chroma offset only shows up as garbled colour.
    #[cfg(windows)]
    fn chroma_survives(w: u32, h: u32) {
        let mut enc = pt_encoder::h264(w, h, 30, 6_000_000, None).expect("encoder");
        let mut dec = h264(0, 0).expect("decoder");
        let (wu, hu) = (w as usize, h as usize);
        // Left half: red (Y=81 U=90 V=240); right half: blue (Y=41 U=240 V=110).
        let mut nv12 = vec![0u8; wu * hu * 3 / 2];
        for y in 0..hu {
            for x in 0..wu {
                nv12[y * wu + x] = if x < wu / 2 { 81 } else { 41 };
            }
        }
        for y in 0..hu / 2 {
            for x in 0..wu / 2 {
                let i = wu * hu + y * wu + x * 2;
                let (u, v) = if x < wu / 4 { (90, 240) } else { (240, 110) };
                nv12[i] = u;
                nv12[i + 1] = v;
            }
        }
        let mut last = None;
        for i in 0..20u64 {
            enc.submit(
                pt_encoder::Input::Nv12(nv12.clone()),
                Duration::from_millis(i * 33),
            )
            .expect("submit");
            while let Some(au) = enc.next_au_within(Duration::from_millis(20)).expect("au") {
                dec.submit(&au.data, au.pts).expect("dec submit");
                while let Some(f) = dec.poll_frame().expect("frame") {
                    last = Some(f);
                }
            }
        }
        while let Some(au) = enc.next_au_within(Duration::from_millis(300)).expect("tail") {
            dec.submit(&au.data, au.pts).expect("dec submit");
        }
        for f in dec.drain().expect("drain") {
            last = Some(f);
        }
        let f = last.expect("no decoded frame");
        assert_eq!((f.width, f.height), (w, h), "visible size");
        let near = |a: u8, b: u8| (a as i32 - b as i32).abs() <= 14;
        // Sample chroma in the top rows, the middle, and the very last rows.
        for cy in [1usize, hu / 4, hu / 2 - 2] {
            for (cx, (eu, ev)) in [(wu / 8, (90u8, 240u8)), (wu * 3 / 8, (240, 110))] {
                let i = wu * hu + cy * wu + cx * 2;
                assert!(
                    near(f.nv12[i], eu) && near(f.nv12[i + 1], ev),
                    "{w}x{h}: chroma at ({cx},{cy}) = ({}, {}), want ({eu}, {ev})",
                    f.nv12[i],
                    f.nv12[i + 1]
                );
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn chroma_survives_1080p() {
        chroma_survives(1920, 1080);
    }

    #[cfg(windows)]
    #[test]
    fn chroma_survives_768p() {
        chroma_survives(1366, 768);
    }

    /// Output must follow input closely. A decoder left in its default
    /// mode buffers several frames before emitting anything, which shows
    /// up as steady extra latency in the client.
    #[cfg(windows)]
    #[test]
    fn decoder_does_not_buffer_frames() {
        let (w, h) = (640u32, 360u32);
        let mut enc = pt_encoder::h264(w, h, 30, 3_000_000, None).expect("encoder");
        let mut dec = h264(0, 0).expect("decoder");
        let (mut aus_in, mut frames_out) = (0usize, 0usize);
        let mut worst_lag = 0usize;
        for i in 0..40u64 {
            let mut nv12 = vec![128u8; (w * h * 3 / 2) as usize];
            for (n, y) in nv12[..(w * h) as usize].iter_mut().enumerate() {
                *y = ((n as u64 + i * 7) % 220) as u8 + 16;
            }
            enc.submit(pt_encoder::Input::Nv12(nv12), Duration::from_millis(i * 33))
                .expect("submit");
            while let Some(au) = enc.next_au_within(Duration::from_millis(30)).expect("au") {
                dec.submit(&au.data, au.pts).expect("dec submit");
                aus_in += 1;
                while let Some(_f) = dec.poll_frame().expect("frame") {
                    frames_out += 1;
                }
                if aus_in > 10 {
                    worst_lag = worst_lag.max(aus_in - frames_out);
                }
            }
        }
        println!("aus_in={aus_in} frames_out={frames_out} worst_lag={worst_lag}");
        assert!(worst_lag <= 2, "decoder holds {worst_lag} frames back");
    }

    /// AMF-encoded bitstream must decode on the Microsoft MFT decoder —
    /// this is the production pair on AMD hosts.
    #[cfg(windows)]
    #[test]
    fn amf_bitstream_decodes() {
        let _ = tracing_subscriber::fmt()
            .with_env_filter("debug")
            .try_init();
        let (w, h) = (320u32, 240u32);
        let mut enc = pt_encoder::AmfEncoder::new(w, h, 30, 2_000_000, None).expect("amf encoder");
        let mut dec = h264(0, 0).expect("decoder");
        let mut aus = 0usize;
        let mut frames = 0usize;
        for i in 0..60u64 {
            let mut nv12 = vec![0x80u8; (w * h * 3 / 2) as usize];
            for y in 0..h as usize {
                for x in 0..w as usize {
                    nv12[y * w as usize + x] = ((x + y + i as usize) % 255) as u8;
                }
            }
            let _ = enc
                .submit(pt_encoder::Input::Nv12(nv12), Duration::from_millis(i * 33))
                .expect("submit");
            while let Some(au) = enc.next_au_within(Duration::from_millis(30)).expect("au") {
                aus += 1;
                dec.submit(&au.data, au.pts).expect("dec submit");
                while let Some(_f) = dec.poll_frame().expect("frame") {
                    frames += 1;
                }
            }
        }
        while let Some(au) = enc
            .next_au_within(Duration::from_millis(200))
            .expect("tail au")
        {
            aus += 1;
            dec.submit(&au.data, au.pts).expect("dec submit");
            while dec.poll_frame().expect("frame").is_some() {
                frames += 1;
            }
        }
        println!("amf aus={aus} decoded={frames}");
        assert!(aus > 10, "encoder produced {aus} AUs");
        assert!(frames > 10, "decoder produced {frames} frames");
    }

    /// AMF HEVC → Microsoft HEVC MFT decoder round-trip. Needs the
    /// "HEVC Video Extensions" codec pack installed.
    #[cfg(windows)]
    #[test]
    fn amf_hevc_bitstream_decodes() {
        let (w, h) = (320u32, 240u32);
        let mut enc =
            pt_encoder::AmfEncoder::new_hevc(w, h, 30, 2_000_000, None).expect("amf hevc encoder");
        let mut dec = h265(w, h).expect("hevc decoder");
        let mut aus = 0usize;
        let mut frames = 0usize;
        for i in 0..60u64 {
            let mut nv12 = vec![0x80u8; (w * h * 3 / 2) as usize];
            for y in 0..h as usize {
                for x in 0..w as usize {
                    nv12[y * w as usize + x] = ((x + y + i as usize) % 255) as u8;
                }
            }
            let _ = enc
                .submit(pt_encoder::Input::Nv12(nv12), Duration::from_millis(i * 33))
                .expect("submit");
            while let Some(au) = enc.next_au_within(Duration::from_millis(30)).expect("au") {
                aus += 1;
                dec.submit(&au.data, au.pts).expect("dec submit");
                while let Some(_f) = dec.poll_frame().expect("frame") {
                    frames += 1;
                }
            }
        }
        while let Some(au) = enc
            .next_au_within(Duration::from_millis(200))
            .expect("tail au")
        {
            aus += 1;
            dec.submit(&au.data, au.pts).expect("dec submit");
            while dec.poll_frame().expect("frame").is_some() {
                frames += 1;
            }
        }
        println!("hevc aus={aus} decoded={frames}");
        assert!(aus > 10, "encoder produced {aus} AUs");
        assert!(frames > 10, "decoder produced {frames} frames");
    }
}
