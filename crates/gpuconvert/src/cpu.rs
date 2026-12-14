//! Software BGRA8 → NV12 conversion (BT.601 studio swing). Not the hot
//! path — the GPU Video Processor is — but needed for tests on machines
//! without a display and for CPU ingest.

/// `bgra`: `width*height*4` bytes. Returns `width*height*3/2` NV12
/// (Y plane then interleaved UV). `width`/`height` must be even.
pub fn bgra_to_nv12(bgra: &[u8], width: u32, height: u32) -> Vec<u8> {
    assert_eq!(width % 2, 0);
    assert_eq!(height % 2, 0);
    assert_eq!(bgra.len(), (width * height * 4) as usize);
    let (w, h) = (width as usize, height as usize);
    let mut nv12 = vec![0u8; w * h * 3 / 2];
    let (y_plane, uv_plane) = nv12.split_at_mut(w * h);

    // Y = 16 + (66R + 129G + 25B) >> 8
    let mut yi = Vec::with_capacity(w * h);
    for px in bgra.chunks_exact(4) {
        let (b, g, r) = (px[0] as u32, px[1] as u32, px[2] as u32);
        yi.push((16 + (66 * r + 129 * g + 25 * b + 128) / 256) as u8);
    }
    y_plane.copy_from_slice(&yi);

    // 2x2 box: U = 128 + (-38R - 74G + 112B) >> 8, V = 128 + (112R - 94G - 18B) >> 8
    for y in (0..h).step_by(2) {
        for x in (0..w).step_by(2) {
            let (mut sr, mut sg, mut sb) = (0u32, 0u32, 0u32);
            for dy in 0..2 {
                for dx in 0..2 {
                    let i = ((y + dy) * w + x + dx) * 4;
                    sb += bgra[i] as u32;
                    sg += bgra[i + 1] as u32;
                    sr += bgra[i + 2] as u32;
                }
            }
            let (r, g, b) = (sr / 4, sg / 4, sb / 4);
            let i = (y / 2) * w + x;
            uv_plane[i] =
                (128 + ((112 * b as i32 - 38 * r as i32 - 74 * g as i32 + 128) / 256)) as u8;
            uv_plane[i + 1] =
                (128 + ((112 * r as i32 - 94 * g as i32 - 18 * b as i32 + 128) / 256)) as u8;
        }
    }
    nv12
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn black_is_black() {
        let nv12 = bgra_to_nv12(&[0, 0, 0, 255].repeat(16), 4, 4);
        assert_eq!(&nv12[..16], &[16u8; 16]); // Y = 16
        assert_eq!(&nv12[16..], &[128u8; 8]); // neutral chroma
    }

    #[test]
    fn white_is_white() {
        let nv12 = bgra_to_nv12(&[255, 255, 255, 255].repeat(16), 4, 4);
        assert_eq!(&nv12[..16], &[235u8; 16]);
        assert_eq!(&nv12[16..], &[128u8; 8]);
    }
}
