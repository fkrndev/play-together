//! Screen capture. Windows backend is DXGI Desktop Duplication producing
//! D3D11 textures on a device shared with the encoder (pattern:
//! tether-capture + desktop-streaming). `synthetic` yields a
//! deterministic CPU test pattern so pipeline code is exercisable on
//! headless machines and CI.

use std::time::Duration;

use thiserror::Error;

pub mod synthetic;
#[cfg(windows)]
pub mod windows;

pub use synthetic::PatternSource;
#[cfg(windows)]
pub use windows::{DisplayInfo, Duplicator, GpuFrame, list_outputs};

#[derive(Debug, Error)]
pub enum CaptureError {
    /// Transient: no frame within the timeout, or the desktop switched
    /// and the duplicator was rebuilt — just call again.
    #[error("retry")]
    Retry,
    #[error("unsupported: {0}")]
    Unsupported(String),
    #[error("os error: {0}")]
    Os(#[source] anyhow::Error),
}

pub type Result<T> = std::result::Result<T, CaptureError>;

/// A captured frame, newest-first semantics: callers drop stale frames.
pub struct Frame {
    pub body: FrameBody,
    /// Frame timestamp (monotonic, best-effort).
    pub pts: Duration,
}

pub enum FrameBody {
    /// Owned D3D11 texture on the capturer's device (Windows GPU path).
    #[cfg(windows)]
    Gpu(GpuFrame),
    /// CPU-side BGRA8 pixels, tightly packed.
    Cpu(CpuFrame),
}

impl Frame {
    pub fn dimensions(&self) -> (u32, u32) {
        match &self.body {
            #[cfg(windows)]
            FrameBody::Gpu(f) => (f.width, f.height),
            FrameBody::Cpu(f) => (f.width, f.height),
        }
    }
}

/// CPU frame: BGRA8, `width * height * 4` bytes, row-major.
pub struct CpuFrame {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synthetic_frames_have_expected_shape_and_move() {
        let mut src = PatternSource::new(320, 240);
        let a = src.next_frame();
        let b = src.next_frame();
        assert_eq!((a.width, a.height), (320, 240));
        assert_eq!(a.pixels.len(), 320 * 240 * 4);
        assert_ne!(a.pixels, b.pixels, "the pattern must change per frame");
    }

    /// Windows allows one output duplication per display — tests must
    /// not create them concurrently.
    #[cfg(windows)]
    static DXGI_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Real desktop duplication — needs an interactive display session.
    /// Run explicitly: `cargo test -p pt-capture real_dxgi -- --ignored`.
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn real_dxgi_captures_a_frame() {
        let _lock = DXGI_LOCK.lock().unwrap();
        let mut dup = Duplicator::new(0).expect("duplicator");
        let mut frame = None;
        for _ in 0..50 {
            match dup.next_frame(Duration::from_millis(100)) {
                Ok(f) => {
                    frame = Some(f);
                    break;
                }
                Err(CaptureError::Retry) => continue,
                Err(e) => panic!("{e}"),
            }
        }
        let frame = frame.expect("no frame in 5 s");
        let (w, h) = frame.dimensions();
        assert!(w > 0 && h > 0);
        let cpu = dup.readback().expect("readback");
        assert_eq!((cpu.width, cpu.height), (w, h));
        let nonzero = cpu.pixels.iter().filter(|&&b| b != 0).count();
        // A headless/RDP session may legitimately present a black desktop;
        // log the fill so a human can judge.
        println!("{w}x{h} {:?}: {nonzero} nonzero bytes", dup.format);
    }

    /// The readback path itself: upload known pixels to the target
    /// texture, read back, expect them verbatim.
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn readback_roundtrips_known_pixels() {
        let _lock = DXGI_LOCK.lock().unwrap();
        let dup = Duplicator::new(0).expect("duplicator");
        let (w, h) = (dup.width as usize, dup.height as usize);
        let red = vec![0xFF0000FFu32; w * h]; // BGRA red
        dup.debug_fill_target(bytemuck_bytes(&red));
        let cpu = dup.readback().expect("readback");
        assert_eq!(cpu.pixels, {
            let mut v = Vec::with_capacity(w * h * 4);
            for px in &red {
                v.extend_from_slice(&px.to_le_bytes());
            }
            v
        });
    }

    #[cfg(windows)]
    fn bytemuck_bytes(v: &[u32]) -> &[u8] {
        unsafe { std::slice::from_raw_parts(v.as_ptr() as *const u8, v.len() * 4) }
    }
}
