//! BGRA → NV12 on the GPU via the D3D11 Video Processor (adapted from
//! tether-codec `d3d11/video_processor.rs`, taking COM handles directly).

use std::mem::ManuallyDrop;

use anyhow::{Context, Result, bail};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_PROCESSOR_COLOR_SPACE,
    D3D11_VIDEO_PROCESSOR_CONTENT_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_STREAM, D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
    D3D11_VPIV_DIMENSION_TEXTURE2D, D3D11_VPOV_DIMENSION_TEXTURE2DARRAY, ID3D11Device,
    ID3D11DeviceContext, ID3D11Texture2D, ID3D11VideoContext, ID3D11VideoDevice,
    ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_RATIONAL;
use windows::core::Interface;

/// BGRA → NV12 blit on a D3D11 device (optionally scaling). The NV12
/// output must be a `USAGE_DEFAULT` texture on the same device —
/// exactly what the MFT encoder ingests.
pub struct BgraToNv12 {
    video_device: ID3D11VideoDevice,
    video_context: ID3D11VideoContext,
    context: ID3D11DeviceContext,
    processor: ID3D11VideoProcessor,
    enumerator: ID3D11VideoProcessorEnumerator,
    in_w: u32,
    in_h: u32,
    out_w: u32,
    out_h: u32,
}

unsafe impl Send for BgraToNv12 {}

impl BgraToNv12 {
    pub fn new(
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        in_w: u32,
        in_h: u32,
        out_w: u32,
        out_h: u32,
    ) -> Result<Self> {
        let video_device: ID3D11VideoDevice = device.cast().context("ID3D11VideoDevice")?;
        let video_context: ID3D11VideoContext = context.cast().context("ID3D11VideoContext")?;
        let content_desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: DXGI_RATIONAL {
                Numerator: 60,
                Denominator: 1,
            },
            InputWidth: in_w,
            InputHeight: in_h,
            OutputFrameRate: DXGI_RATIONAL {
                Numerator: 60,
                Denominator: 1,
            },
            OutputWidth: out_w,
            OutputHeight: out_h,
            Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
        };
        let enumerator = unsafe { video_device.CreateVideoProcessorEnumerator(&content_desc) }
            .context("CreateVideoProcessorEnumerator")?;
        let processor = unsafe { video_device.CreateVideoProcessor(&enumerator, 0) }
            .context("CreateVideoProcessor")?;
        unsafe {
            // Pin the colour spaces instead of trusting driver defaults
            // (one driver writes full-range BT.709, another limited
            // BT.601): RGB full range in, BT.709 studio-swing YCbCr out.
            // The encoder tags, the CPU path and the renderer all assume
            // exactly this. Bits: [0] usage, [1] RGB range (0 = 0-255),
            // [2] matrix (1 = BT.709), [3] xvYCC, [4..6] nominal range
            // (1 = 16-235).
            let rgb_full = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 0 };
            let yuv_709_limited = D3D11_VIDEO_PROCESSOR_COLOR_SPACE {
                _bitfield: (1 << 2) | (1 << 4),
            };
            video_context.VideoProcessorSetStreamColorSpace(&processor, 0, &rgb_full);
            video_context.VideoProcessorSetOutputColorSpace(&processor, &yuv_709_limited);
            video_context.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
            video_context.VideoProcessorSetStreamFrameFormat(
                &processor,
                0,
                D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            );
        }
        Ok(Self {
            video_device,
            video_context,
            context: context.clone(),
            processor,
            enumerator,
            in_w,
            in_h,
            out_w,
            out_h,
        })
    }

    /// Blits `src` (BGRA) into `dst` (NV12 texture or texture-array
    /// slice `dst_slice`).
    pub fn convert(
        &self,
        src: &ID3D11Texture2D,
        dst: &ID3D11Texture2D,
        dst_slice: u32,
    ) -> Result<()> {
        let iv_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            FourCC: 0,
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                Texture2D: Default::default(),
            },
        };
        let mut iv = None;
        unsafe {
            self.video_device.CreateVideoProcessorInputView(
                src,
                &self.enumerator,
                &iv_desc,
                Some(&mut iv),
            )
        }
        .context("CreateVideoProcessorInputView")?;
        let iv = iv.context("input view is None")?;

        let mut ov_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2DARRAY,
            Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                Texture2DArray: Default::default(),
            },
        };
        ov_desc.Anonymous.Texture2DArray.MipSlice = 0;
        ov_desc.Anonymous.Texture2DArray.FirstArraySlice = dst_slice;
        ov_desc.Anonymous.Texture2DArray.ArraySize = 1;
        let mut ov = None;
        unsafe {
            self.video_device.CreateVideoProcessorOutputView(
                dst,
                &self.enumerator,
                &ov_desc,
                Some(&mut ov),
            )
        }
        .context("CreateVideoProcessorOutputView")?;
        let ov = ov.context("output view is None")?;

        let stream = D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: true.into(),
            OutputIndex: 0,
            InputFrameOrField: 0,
            PastFrames: 0,
            FutureFrames: 0,
            ppPastSurfaces: std::ptr::null_mut(),
            pInputSurface: ManuallyDrop::new(Some(iv)),
            ppFutureSurfaces: std::ptr::null_mut(),
            ppPastSurfacesRight: std::ptr::null_mut(),
            pInputSurfaceRight: ManuallyDrop::new(None),
            ppFutureSurfacesRight: std::ptr::null_mut(),
        };
        let src_rect = RECT {
            left: 0,
            top: 0,
            right: self.in_w as i32,
            bottom: self.in_h as i32,
        };
        let dst_rect = RECT {
            left: 0,
            top: 0,
            right: self.out_w as i32,
            bottom: self.out_h as i32,
        };
        unsafe {
            self.video_context.VideoProcessorSetStreamSourceRect(
                &self.processor,
                0,
                true,
                Some(&src_rect),
            );
            self.video_context.VideoProcessorSetOutputTargetRect(
                &self.processor,
                true,
                Some(&dst_rect),
            );
            self.video_context
                .VideoProcessorBlt(&self.processor, &ov, 0, &[stream])
                .context("VideoProcessorBlt")?;
            // Submit before the encoder samples the surface (tether:
            // QSV/MFX reads out-of-band and would see a stale frame).
            self.context.Flush();
        }
        Ok(())
    }

    /// Single-slice convenience: `dst` is a plain NV12 texture.
    pub fn convert_to(&self, src: &ID3D11Texture2D, dst: &ID3D11Texture2D) -> Result<()> {
        self.convert(src, dst, 0)
    }

    /// Allocates an NV12 texture of `output_size` — `USAGE_DEFAULT`
    /// with `RENDER_TARGET|SHADER_RESOURCE` binds so both the
    /// VideoProcessor can write it and a vendor encoder MFT can sample
    /// it (pattern: pf-encode-win input ring).
    pub fn create_output(&self, device: &ID3D11Device) -> Result<ID3D11Texture2D> {
        Self::nv12_texture(device, self.out_w, self.out_h)
    }

    /// Same as `create_output` but without a live converter — for the
    /// caller-side submit ring the MFT actually consumes.
    pub fn nv12_texture(device: &ID3D11Device, w: u32, h: u32) -> Result<ID3D11Texture2D> {
        use windows::Win32::Graphics::Direct3D11::{
            D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_TEXTURE2D_DESC,
            D3D11_USAGE_DEFAULT,
        };
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC};
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_NV12,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut tex = None;
        unsafe { device.CreateTexture2D(&desc, None, Some(&mut tex)) }
            .context("CreateTexture2D NV12")?;
        tex.context("NV12 output texture is None")
    }

    pub fn output_size(&self) -> (u32, u32) {
        (self.out_w, self.out_h)
    }

    /// Sanity helper for callers: the output texture must exist and be
    /// NV12-sized; callers allocate it.
    pub fn check_output(&self, tex: &ID3D11Texture2D) -> Result<()> {
        let mut d = Default::default();
        unsafe { tex.GetDesc(&mut d) };
        if d.Width != self.out_w || d.Height != self.out_h {
            bail!(
                "output texture {}x{} != {}x{}",
                d.Width,
                d.Height,
                self.out_w,
                self.out_h
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BIND_RENDER_TARGET, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
        D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE,
        D3D11_SDK_VERSION, D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
        D3D11_USAGE_STAGING, D3D11CreateDevice,
    };
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC,
    };

    /// Converts one flat colour through the real Video Processor and
    /// returns the (Y, U, V) it wrote.
    fn convert_flat(b: u8, g: u8, r: u8) -> (u8, u8, u8) {
        let (w, h) = (64u32, 64u32);
        let mut device = None;
        let mut ctx = None;
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut ctx),
            )
            .expect("d3d11 device");
        }
        let (device, ctx) = (device.unwrap(), ctx.unwrap());
        let px: Vec<u8> = (0..w * h).flat_map(|_| [b, g, r, 255]).collect();
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
            ..Default::default()
        };
        let init = D3D11_SUBRESOURCE_DATA {
            pSysMem: px.as_ptr() as *const _,
            SysMemPitch: w * 4,
            SysMemSlicePitch: 0,
        };
        let mut src = None;
        unsafe { device.CreateTexture2D(&desc, Some(&init), Some(&mut src)) }.unwrap();
        let src = src.unwrap();

        let conv = BgraToNv12::new(&device, &ctx, w, h, w, h).expect("converter");
        let dst = conv.create_output(&device).expect("nv12 target");
        conv.convert_to(&src, &dst).expect("convert");

        let mut sdesc = desc;
        sdesc.Format = DXGI_FORMAT_NV12;
        sdesc.Usage = D3D11_USAGE_STAGING;
        sdesc.BindFlags = 0;
        sdesc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        let mut staging = None;
        unsafe { device.CreateTexture2D(&sdesc, None, Some(&mut staging)) }.unwrap();
        let staging = staging.unwrap();
        unsafe {
            ctx.CopyResource(&staging, &dst);
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            ctx.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut m)).unwrap();
            let pitch = m.RowPitch as usize;
            let base = m.pData as *const u8;
            let y = *base.add(32 * pitch + 32);
            // The UV plane follows the luma plane, `h` rows later.
            let uv = base.add(h as usize * pitch + 16 * pitch + 32 / 2 * 2);
            let out = (y, *uv, *uv.add(1));
            ctx.Unmap(&staging, 0);
            out
        }
    }

    /// Pins down which colour matrix/range the Video Processor really
    /// writes. The renderer (BT.601 limited) and the encoder's colour tags
    /// must agree with it, or colours shift.
    #[test]
    fn video_processor_colour_space() {
        let red = convert_flat(0, 0, 255);
        let white = convert_flat(255, 255, 255);
        let black = convert_flat(0, 0, 0);
        println!("red={red:?} white={white:?} black={black:?}");
        // Limited range: black = 16, white = 235 (full range would be 0/255).
        assert!((black.0 as i32 - 16).abs() <= 2, "black Y {}", black.0);
        assert!((white.0 as i32 - 235).abs() <= 2, "white Y {}", white.0);
        // BT.709 limited red is Y=63, U=102, V=240 (BT.601 would be Y=81).
        assert!((red.0 as i32 - 63).abs() <= 3, "red Y {} (709 expects 63, 601 expects 81)", red.0);
        assert!((red.1 as i32 - 102).abs() <= 4, "red U {}", red.1);
        assert!((red.2 as i32 - 240).abs() <= 4, "red V {}", red.2);
    }
}
