//! Deterministic moving test pattern: lets encode/transport/pipeline
//! code run on any OS without a display.

use crate::CpuFrame;

/// A BGRA8 moving-gradient pattern generator.
pub struct PatternSource {
    pub width: u32,
    pub height: u32,
    seq: u32,
}

impl PatternSource {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            seq: 0,
        }
    }

    /// Next frame: horizontal gradient scrolling with `seq`, plus a
    /// moving 8px white bar so temporal codecs have motion to chew on.
    pub fn next_frame(&mut self) -> CpuFrame {
        self.seq = self.seq.wrapping_add(1);
        let (w, h, seq) = (self.width, self.height, self.seq);
        let mut pixels = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                pixels[i] = ((x + seq) % 256) as u8; // B
                pixels[i + 1] = ((y + seq) % 256) as u8; // G
                pixels[i + 2] = ((x / 2 + y / 2 + seq) % 256) as u8; // R
                pixels[i + 3] = 0xFF;
            }
        }
        // Moving bar.
        let bx = (seq as usize * 4) % w.max(1) as usize;
        for y in 0..h {
            for dx in 0..8usize.min(w as usize) {
                let i = ((y * w + ((bx + dx) % w.max(1) as usize) as u32) * 4) as usize;
                pixels[i..i + 3].fill(0xFF);
            }
        }
        CpuFrame {
            width: w,
            height: h,
            pixels,
        }
    }
}
