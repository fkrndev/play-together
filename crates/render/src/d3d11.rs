//! D3D11 NV12 renderer: Y/UV planes → SRVs → YUV→RGB shader → swapchain.

use anyhow::{Context, Result, anyhow};
use windows::Win32::Foundation::{HMODULE, HWND};
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::{IUnknown, Interface, PCSTR};

const SHADER: &str = include_str!("yuv.hlsl");

/// Renders NV12 frames to a swapchain on `hwnd`.
pub struct Renderer {
    device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    swapchain: IDXGISwapChain1,
    rtv: Option<ID3D11RenderTargetView>,
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    raster: ID3D11RasterizerState,
    sampler: ID3D11SamplerState,
    cbuf: ID3D11Buffer,
    y_tex: Option<(ID3D11Texture2D, ID3D11ShaderResourceView)>,
    uv_tex: Option<(ID3D11Texture2D, ID3D11ShaderResourceView)>,
    video_size: (u32, u32),
    window_size: (u32, u32),
}

impl Renderer {
    /// `hwnd` is the raw window handle; `w`/`h` the initial client size.
    pub fn new(hwnd: HWND, w: u32, h: u32) -> Result<Self> {
        unsafe {
            let mut device = None;
            let mut ctx = None;
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut ctx),
            )
            .context("D3D11CreateDevice")?;
            let device = device.unwrap();
            let ctx = ctx.unwrap();

            let dxgi_dev: IDXGIDevice = device.cast().context("IDXGIDevice")?;
            let adapter = dxgi_dev.GetAdapter().context("GetAdapter")?;
            let factory: IDXGIFactory2 = adapter.GetParent().context("IDXGIFactory2")?;

            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: w.max(1),
                Height: h.max(1),
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                ..Default::default()
            };
            let device_unk: IUnknown = device.cast().context("IUnknown")?;
            let swapchain = factory
                .CreateSwapChainForHwnd(&device_unk, hwnd, &desc, None, None)
                .context("CreateSwapChainForHwnd")?;
            // No Alt+Enter fullscreen surprises.
            let _ = factory.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER);

            let vs = compile_vs(&device)?;
            let ps = compile_ps(&device)?;

            let mut sampler = None;
            device
                .CreateSamplerState(
                    &D3D11_SAMPLER_DESC {
                        Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                        AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                        AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                        AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                        ..Default::default()
                    },
                    Some(&mut sampler),
                )
                .context("CreateSamplerState")?;
            let sampler = sampler.unwrap();

            // Fullscreen quad winding is CCW; D3D11's default rasterizer
            // culls that as a back face — disable culling.
            let mut raster = None;
            device
                .CreateRasterizerState(
                    &D3D11_RASTERIZER_DESC {
                        FillMode: D3D11_FILL_SOLID,
                        CullMode: D3D11_CULL_NONE,
                        DepthClipEnable: true.into(),
                        ..Default::default()
                    },
                    Some(&mut raster),
                )
                .context("CreateRasterizerState")?;
            let raster = raster.unwrap();

            let mut cbuf = None;
            device
                .CreateBuffer(
                    &D3D11_BUFFER_DESC {
                        ByteWidth: 16,
                        Usage: D3D11_USAGE_DYNAMIC,
                        BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                        CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                        ..Default::default()
                    },
                    None,
                    Some(&mut cbuf),
                )
                .context("CreateBuffer(cbuf)")?;
            let cbuf = cbuf.unwrap();

            let mut r = Self {
                device,
                ctx,
                swapchain,
                rtv: None,
                vs,
                ps,
                raster,
                sampler,
                cbuf,
                y_tex: None,
                uv_tex: None,
                video_size: (0, 0),
                window_size: (w.max(1), h.max(1)),
            };
            r.rebuild_rtv()?;
            Ok(r)
        }
    }

    /// Call on window resize so the swapchain matches the client area.
    pub fn resize(&mut self, w: u32, h: u32) -> Result<()> {
        self.window_size = (w.max(1), h.max(1));
        self.rtv = None;
        unsafe {
            self.swapchain
                .ResizeBuffers(
                    0,
                    w.max(1),
                    h.max(1),
                    DXGI_FORMAT_UNKNOWN,
                    DXGI_SWAP_CHAIN_FLAG(0),
                )
                .context("ResizeBuffers")?;
        }
        self.rebuild_rtv()
    }

    /// Upload one NV12 frame and present it.
    pub fn present_nv12(&mut self, w: u32, h: u32, nv12: &[u8]) -> Result<()> {
        if nv12.len() < (w * h * 3 / 2) as usize {
            return Err(anyhow!("nv12 buffer too small"));
        }
        if self.video_size != (w, h) {
            self.create_planes(w, h)?;
        }
        unsafe {
            let (y_tex, y_srv) = self.y_tex.clone().unwrap();
            let (uv_tex, uv_srv) = self.uv_tex.clone().unwrap();
            let luma = (w * h) as usize;
            self.ctx
                .UpdateSubresource(&y_tex, 0, None, nv12.as_ptr() as *const _, w, 0);
            self.ctx.UpdateSubresource(
                &uv_tex,
                0,
                None,
                nv12[luma..].as_ptr() as *const _,
                w, // UV row = w/2 pairs × 2 bytes = w bytes
                0,
            );

            // Letterbox scale: fit video aspect inside window aspect.
            let (ww, wh) = self.window_size;
            let va = w as f32 / h as f32;
            let wa = ww as f32 / wh as f32;
            let (sx, sy) = if wa > va {
                (va / wa, 1.0)
            } else {
                (1.0, wa / va)
            };
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.ctx
                .Map(&self.cbuf, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))
                .context("Map(cbuf)")?;
            std::ptr::copy_nonoverlapping(
                [sx, sy, 0.0, 0.0f32].as_ptr(),
                mapped.pData as *mut f32,
                4,
            );
            self.ctx.Unmap(&self.cbuf, 0);

            self.ctx
                .OMSetRenderTargets(Some(std::slice::from_ref(&self.rtv)), None);
            self.ctx.RSSetViewports(Some(&[D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: ww as f32,
                Height: wh as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            }]));
            self.ctx
                .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            self.ctx.RSSetState(&self.raster);
            self.ctx.VSSetShader(&self.vs, None);
            self.ctx
                .VSSetConstantBuffers(0, Some(&[Some(self.cbuf.clone())]));
            self.ctx.PSSetShader(&self.ps, None);
            self.ctx
                .PSSetShaderResources(0, Some(&[Some(y_srv), Some(uv_srv)]));
            self.ctx
                .PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
            self.ctx.Draw(6, 0);
            self.swapchain
                .Present(1, DXGI_PRESENT(0))
                .ok()
                .context("Present")?;
        }
        Ok(())
    }

    fn rebuild_rtv(&mut self) -> Result<()> {
        unsafe {
            let back: ID3D11Texture2D =
                self.swapchain.GetBuffer(0).context("swapchain GetBuffer")?;
            let mut rtv = None;
            self.device
                .CreateRenderTargetView(&back, None, Some(&mut rtv))
                .context("CreateRenderTargetView")?;
            self.rtv = rtv;
        }
        Ok(())
    }

    fn create_planes(&mut self, w: u32, h: u32) -> Result<()> {
        let mk = |w: u32,
                  h: u32,
                  fmt: DXGI_FORMAT|
         -> Result<(ID3D11Texture2D, ID3D11ShaderResourceView)> {
            let mut tex = None;
            unsafe {
                self.device
                    .CreateTexture2D(
                        &D3D11_TEXTURE2D_DESC {
                            Width: w,
                            Height: h,
                            MipLevels: 1,
                            ArraySize: 1,
                            Format: fmt,
                            SampleDesc: DXGI_SAMPLE_DESC {
                                Count: 1,
                                Quality: 0,
                            },
                            Usage: D3D11_USAGE_DEFAULT,
                            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                            ..Default::default()
                        },
                        None,
                        Some(&mut tex),
                    )
                    .context("CreateTexture2D")?;
            }
            let tex = tex.unwrap();
            let mut srv = None;
            unsafe {
                self.device
                    .CreateShaderResourceView(&tex, None, Some(&mut srv))
                    .context("CreateShaderResourceView")?;
            }
            Ok((tex, srv.unwrap()))
        };
        self.y_tex = Some(mk(w, h, DXGI_FORMAT_R8_UNORM)?);
        self.uv_tex = Some(mk(w / 2, h / 2, DXGI_FORMAT_R8G8_UNORM)?);
        self.video_size = (w, h);
        Ok(())
    }
}

fn compile_blob(entry: PCSTR, target: PCSTR) -> Result<Vec<u8>> {
    let mut blob = None;
    let mut errs = None;
    unsafe {
        D3DCompile(
            SHADER.as_ptr() as _,
            SHADER.len(),
            PCSTR::null(),
            None,
            None,
            entry,
            target,
            0,
            0,
            &mut blob,
            Some(&mut errs),
        )
    }
    .map_err(|e| {
        let msg = errs
            .map(|b| unsafe {
                String::from_utf8_lossy(std::slice::from_raw_parts(
                    b.GetBufferPointer() as *const u8,
                    b.GetBufferSize(),
                ))
                .into_owned()
            })
            .unwrap_or_default();
        anyhow!("D3DCompile: {e} {msg}")
    })?;
    let blob = blob.ok_or_else(|| anyhow!("no shader blob"))?;
    Ok(unsafe {
        std::slice::from_raw_parts(blob.GetBufferPointer() as *const u8, blob.GetBufferSize())
    }
    .to_vec())
}

fn compile_vs(device: &ID3D11Device) -> Result<ID3D11VertexShader> {
    let bc = compile_blob(windows::core::s!("vs"), windows::core::s!("vs_5_0"))?;
    let mut vs = None;
    unsafe {
        device
            .CreateVertexShader(&bc, None, Some(&mut vs))
            .context("CreateVertexShader")?;
    }
    Ok(vs.unwrap())
}

fn compile_ps(device: &ID3D11Device) -> Result<ID3D11PixelShader> {
    let bc = compile_blob(windows::core::s!("ps"), windows::core::s!("ps_5_0"))?;
    let mut ps = None;
    unsafe {
        device
            .CreatePixelShader(&bc, None, Some(&mut ps))
            .context("CreatePixelShader")?;
    }
    Ok(ps.unwrap())
}

#[cfg(test)]
mod tests {
    /// Offscreen proof of the shader path: upload a known NV12 frame,
    /// draw to a render-target texture, read back via staging, and check
    /// the center pixel is the expected saturated red-ish color (the
    /// BT.709 limited-range red: Y=63, U=102, V=240).
    #[test]
    fn nv12_upload_to_pixels() {
        use super::*;
        let (w, h) = (64u32, 64u32);
        let mut nv12 = vec![0u8; (w * h * 3 / 2) as usize];
        for v in nv12[..(w * h) as usize].iter_mut() {
            *v = 63; // luma
        }
        let luma = (w * h) as usize;
        for i in 0..(w * h / 4) as usize {
            nv12[luma + i * 2] = 102; // U
            nv12[luma + i * 2 + 1] = 240; // V
        }

        // Build a minimal D3D11 device — same path as Renderer::new.
        let (device, ctx) = unsafe {
            let mut device = None;
            let mut ctx = None;
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut ctx),
            )
            .expect("device");
            (device.unwrap(), ctx.unwrap())
        };

        // Render target.
        let mut rt = None;
        unsafe {
            device
                .CreateTexture2D(
                    &D3D11_TEXTURE2D_DESC {
                        Width: w,
                        Height: h,
                        MipLevels: 1,
                        ArraySize: 1,
                        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        SampleDesc: DXGI_SAMPLE_DESC {
                            Count: 1,
                            Quality: 0,
                        },
                        Usage: D3D11_USAGE_DEFAULT,
                        BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
                        ..Default::default()
                    },
                    None,
                    Some(&mut rt),
                )
                .expect("rt tex");
        }
        let rt = rt.unwrap();
        let mut rtv = None;
        unsafe {
            device
                .CreateRenderTargetView(&rt, None, Some(&mut rtv))
                .expect("rtv");
        }
        let rtv = rtv.unwrap();

        let vs = compile_vs(&device).unwrap();
        let ps = compile_ps(&device).unwrap();
        let mut samp = None;
        unsafe {
            device
                .CreateSamplerState(
                    &D3D11_SAMPLER_DESC {
                        Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                        AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                        AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                        AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                        ..Default::default()
                    },
                    Some(&mut samp),
                )
                .expect("sampler");
        }
        let samp = samp.unwrap();
        let mut cbuf = None;
        unsafe {
            device
                .CreateBuffer(
                    &D3D11_BUFFER_DESC {
                        ByteWidth: 16,
                        Usage: D3D11_USAGE_DYNAMIC,
                        BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                        CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                        ..Default::default()
                    },
                    None,
                    Some(&mut cbuf),
                )
                .expect("cbuf");
        }
        let cbuf = cbuf.unwrap();

        // NV12 planes.
        let mut y_tex = None;
        let mut uv_tex = None;
        unsafe {
            device
                .CreateTexture2D(
                    &D3D11_TEXTURE2D_DESC {
                        Width: w,
                        Height: h,
                        MipLevels: 1,
                        ArraySize: 1,
                        Format: DXGI_FORMAT_R8_UNORM,
                        SampleDesc: DXGI_SAMPLE_DESC {
                            Count: 1,
                            Quality: 0,
                        },
                        Usage: D3D11_USAGE_DEFAULT,
                        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                        ..Default::default()
                    },
                    None,
                    Some(&mut y_tex),
                )
                .expect("y tex");
            device
                .CreateTexture2D(
                    &D3D11_TEXTURE2D_DESC {
                        Width: w / 2,
                        Height: h / 2,
                        MipLevels: 1,
                        ArraySize: 1,
                        Format: DXGI_FORMAT_R8G8_UNORM,
                        SampleDesc: DXGI_SAMPLE_DESC {
                            Count: 1,
                            Quality: 0,
                        },
                        Usage: D3D11_USAGE_DEFAULT,
                        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                        ..Default::default()
                    },
                    None,
                    Some(&mut uv_tex),
                )
                .expect("uv tex");
        }
        let (y_tex, uv_tex) = (y_tex.unwrap(), uv_tex.unwrap());
        let (mut y_srv, mut uv_srv) = (None, None);
        unsafe {
            device
                .CreateShaderResourceView(&y_tex, None, Some(&mut y_srv))
                .expect("y srv");
            device
                .CreateShaderResourceView(&uv_tex, None, Some(&mut uv_srv))
                .expect("uv srv");
        }
        let (y_srv, uv_srv) = (y_srv.unwrap(), uv_srv.unwrap());

        unsafe {
            ctx.UpdateSubresource(&y_tex, 0, None, nv12.as_ptr() as *const _, w, 0);
            ctx.UpdateSubresource(&uv_tex, 0, None, nv12[luma..].as_ptr() as *const _, w, 0);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            ctx.Map(&cbuf, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))
                .expect("map");
            std::ptr::copy_nonoverlapping(
                [1.0f32, 1.0, 0.0, 0.0].as_ptr(),
                mapped.pData as *mut f32,
                4,
            );
            ctx.Unmap(&cbuf, 0);

            ctx.OMSetRenderTargets(Some(&[Some(rtv.clone())]), None);
            ctx.RSSetViewports(Some(&[D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: w as f32,
                Height: h as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            }]));
            ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            // Fullscreen quad winding is CCW; D3D11's default rasterizer
            // culls that as a back face — disable culling outright.
            let mut rs = None;
            device
                .CreateRasterizerState(
                    &D3D11_RASTERIZER_DESC {
                        FillMode: D3D11_FILL_SOLID,
                        CullMode: D3D11_CULL_NONE,
                        DepthClipEnable: true.into(),
                        ..Default::default()
                    },
                    Some(&mut rs),
                )
                .expect("rasterizer");
            ctx.RSSetState(rs.as_ref());
            ctx.VSSetShader(&vs, None);
            ctx.VSSetConstantBuffers(0, Some(&[Some(cbuf.clone())]));
            ctx.PSSetShader(&ps, None);
            ctx.PSSetShaderResources(0, Some(&[Some(y_srv), Some(uv_srv)]));
            ctx.PSSetSamplers(0, Some(&[Some(samp)]));
            ctx.Draw(6, 0);
        }

        // Read back via staging texture.
        let mut staging = None;
        unsafe {
            device
                .CreateTexture2D(
                    &D3D11_TEXTURE2D_DESC {
                        Width: w,
                        Height: h,
                        MipLevels: 1,
                        ArraySize: 1,
                        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        SampleDesc: DXGI_SAMPLE_DESC {
                            Count: 1,
                            Quality: 0,
                        },
                        Usage: D3D11_USAGE_STAGING,
                        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                        ..Default::default()
                    },
                    None,
                    Some(&mut staging),
                )
                .expect("staging");
        }
        let staging = staging.unwrap();
        unsafe {
            ctx.CopyResource(&staging, &rt);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            ctx.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .expect("map staging");
            assert!(!mapped.pData.is_null(), "staging map returned null pData");
            let pitch = mapped.RowPitch as usize;
            let len = pitch * h as usize;
            let px = std::slice::from_raw_parts(mapped.pData as *const u8, len).to_vec();
            ctx.Unmap(&staging, 0);
            let row = ((h / 2) as usize) * pitch + ((w / 2) as usize) * 4;
            let [b, g, r, _a] = [px[row], px[row + 1], px[row + 2], px[row + 3]];
            println!("center pixel B={b} G={g} R={r}");
            assert!(r > 200, "red channel {r}");
            assert!(g < 40 && b < 40, "g={g} b={b}");
        }
    }

    /// Resizing the window after frames were presented must keep working:
    /// the swapchain can only resize once nothing (including the pipeline's
    /// bound render target) still references its back buffer.
    #[test]
    fn resize_after_present_succeeds() {
        use super::*;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_OVERLAPPEDWINDOW,
        };
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                windows::core::w!("STATIC"),
                windows::core::w!("pt-render-test"),
                WS_OVERLAPPEDWINDOW,
                0,
                0,
                320,
                240,
                None,
                None,
                None,
                None,
            )
        }
        .expect("test window");
        let mut r = Renderer::new(hwnd, 320, 240).expect("renderer");
        let (w, h) = (64u32, 64u32);
        let nv12 = vec![128u8; (w * h * 3 / 2) as usize];
        r.present_nv12(w, h, &nv12).expect("first present");
        r.resize(500, 300).expect("resize after present");
        r.present_nv12(w, h, &nv12).expect("present after resize");
        r.resize(1, 1).expect("minimise-sized resize");
        r.resize(640, 360).expect("restore");
        r.present_nv12(w, h, &nv12).expect("present after restore");
        drop(r);
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }
}
