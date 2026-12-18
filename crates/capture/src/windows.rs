//! DXGI Desktop Duplication backend (pattern: tether-capture windows.rs,
//! desktop-streaming capture.rs — simplified to a single owned target
//! texture; the pool/mailbox lands with the real encode loop).

use std::time::Duration;

use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
    D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext,
    ID3D11Multithread, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT, IDXGIAdapter1,
    IDXGIFactory1, IDXGIOutput1, IDXGIOutputDuplication, IDXGIResource,
};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::core::Interface;

use crate::{CpuFrame, Frame, FrameBody};

/// GPU frame: an owned texture on the capturer's D3D11 device. The
/// encoder must run on the same device (`Duplicator::device`).
pub struct GpuFrame {
    pub texture: ID3D11Texture2D,
    pub width: u32,
    pub height: u32,
}

/// Duplicates one display output into an owned D3D11 texture.
pub struct Duplicator {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    duplication: IDXGIOutputDuplication,
    /// Owned copy target handed out as `GpuFrame`.
    target: ID3D11Texture2D,
    /// CPU-readable copy for `readback` (tests/debug).
    staging: ID3D11Texture2D,
    adapter: IDXGIAdapter1,
    output_idx: u32,
    pub width: u32,
    pub height: u32,
    pub format: DXGI_FORMAT,
    /// Number of times the duplication was rebuilt (ACCESS_LOST etc).
    pub resets: u32,
    /// Consecutive failed rebuilds (secure desktop up: UAC, lock screen).
    rebuild_failures: u32,
    freq: i64,
}

// D3D11 objects are used behind ID3D11Multithread protection.
unsafe impl Send for Duplicator {}

impl Duplicator {
    /// Duplicates the adapter's `output_idx`-th output (0 = primary on
    /// the primary adapter).
    pub fn new(output_idx: u32) -> crate::Result<Self> {
        let (device, context, adapter) = create_device_and_adapter()?;
        Self::init(device, context, adapter, output_idx)
    }

    /// Duplicates an output on `EnumAdapters1(adapter_idx)` — for
    /// outputs on non-default adapters like IddCx virtual displays.
    pub fn new_at(adapter_idx: u32, output_idx: u32) -> crate::Result<Self> {
        let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }.map_err(os)?;
        let adapter = unsafe { factory.EnumAdapters1(adapter_idx) }.map_err(|_| {
            crate::CaptureError::Unsupported(format!("no DXGI adapter {adapter_idx}"))
        })?;
        let (device, context) = device_on_adapter(&adapter)?;
        Self::init(device, context, adapter, output_idx)
    }

    fn init(
        device: ID3D11Device,
        context: ID3D11DeviceContext,
        adapter: IDXGIAdapter1,
        output_idx: u32,
    ) -> crate::Result<Self> {
        let (duplication, width, height, format) = duplicate(&adapter, &device, output_idx)?;
        let target = make_texture(&device, width, height, format, D3D11_USAGE_DEFAULT, 0, 0)?;
        let staging = make_texture(
            &device,
            width,
            height,
            format,
            D3D11_USAGE_STAGING,
            0,
            D3D11_CPU_ACCESS_READ.0 as u32,
        )?;
        let mut freq = 0;
        unsafe {
            let _ = QueryPerformanceFrequency(&mut freq);
        }
        tracing::info!(output_idx, width, height, ?format, "DXGI duplication ready");
        Ok(Self {
            device,
            context,
            duplication,
            target,
            staging,
            adapter,
            output_idx,
            width,
            height,
            format,
            resets: 0,
            rebuild_failures: 0,
            freq,
        })
    }

    /// The D3D11 device — share it with the encoder to avoid copies.
    pub fn device(&self) -> &ID3D11Device {
        &self.device
    }

    /// The immediate context — VideoProcessor/converters on this
    /// device need it.
    pub fn context(&self) -> &ID3D11DeviceContext {
        &self.context
    }

    /// Acquires the next desktop frame. `Err(Retry)` covers both the
    /// no-update timeout and a rebuilt duplicator.
    pub fn next_frame(&mut self, timeout: Duration) -> crate::Result<Frame> {
        let mut info = Default::default();
        let mut resource: Option<IDXGIResource> = None;
        let r = unsafe {
            self.duplication
                .AcquireNextFrame(timeout.as_millis() as u32, &mut info, &mut resource)
        };
        match r {
            Ok(()) => {
                let acquired: ID3D11Texture2D = resource
                    .expect("AcquireNextFrame yields a resource")
                    .cast()
                    .map_err(os)?;
                unsafe {
                    self.context.CopyResource(&self.target, &acquired);
                    let _ = self.duplication.ReleaseFrame();
                }
                let mut now = 0;
                unsafe {
                    let _ = QueryPerformanceCounter(&mut now);
                }
                Ok(Frame {
                    body: FrameBody::Gpu(GpuFrame {
                        texture: self.target.clone(),
                        width: self.width,
                        height: self.height,
                    }),
                    pts: Duration::from_nanos(
                        (now as u128 * 1_000_000_000 / self.freq.max(1) as u128) as u64,
                    ),
                })
            }
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => Err(crate::CaptureError::Retry),
            Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => {
                // Desktop switch / mode change / secure desktop: rebuild.
                let (dup, w, h, f) = match duplicate(&self.adapter, &self.device, self.output_idx)
                {
                    Ok(d) => d,
                    Err(err) => {
                        // A UAC prompt or the lock screen runs on a secure
                        // desktop that cannot be duplicated: wait it out
                        // instead of failing (which would tear down the
                        // whole encode pipeline). Give up after ~60 s.
                        self.rebuild_failures += 1;
                        if self.rebuild_failures > 600 {
                            return Err(err);
                        }
                        if self.rebuild_failures == 1 {
                            tracing::info!("desktop not duplicable right now ({err}); waiting");
                        }
                        std::thread::sleep(Duration::from_millis(100));
                        return Err(crate::CaptureError::Retry);
                    }
                };
                self.rebuild_failures = 0;
                if (w, h, f) != (self.width, self.height, self.format) {
                    self.target = make_texture(&self.device, w, h, f, D3D11_USAGE_DEFAULT, 0, 0)?;
                    self.staging = make_texture(
                        &self.device,
                        w,
                        h,
                        f,
                        D3D11_USAGE_STAGING,
                        0,
                        D3D11_CPU_ACCESS_READ.0 as u32,
                    )?;
                    (self.width, self.height, self.format) = (w, h, f);
                }
                self.duplication = dup;
                self.resets += 1;
                tracing::info!(
                    resets = self.resets,
                    "duplication rebuilt after ACCESS_LOST"
                );
                Err(crate::CaptureError::Retry)
            }
            Err(e) => Err(os(e)),
        }
    }

    /// Test helper: overwrite the target texture with `bgra` pixels
    /// (`width*height*4` bytes) so the copy+map path is verifiable on
    /// headless machines whose desktop is black.
    pub fn debug_fill_target(&self, bgra: &[u8]) {
        assert_eq!(bgra.len(), (self.width * self.height * 4) as usize);
        unsafe {
            self.context.UpdateSubresource(
                &self.target,
                0,
                None,
                bgra.as_ptr() as *const _,
                self.width * 4,
                0,
            );
        }
    }

    /// CPU readback of the most recently acquired frame (tests/debug;
    /// the hot path keeps frames on the GPU).
    pub fn readback(&self) -> crate::Result<CpuFrame> {
        unsafe {
            self.context.CopyResource(&self.staging, &self.target);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(&self.staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .map_err(os)?;
            let (w, h) = (self.width as usize, self.height as usize);
            let pitch = mapped.RowPitch as usize;
            let mut pixels = vec![0u8; w * h * 4];
            let src = std::slice::from_raw_parts(mapped.pData as *const u8, pitch * h);
            for (y, row) in pixels.chunks_exact_mut(w * 4).enumerate() {
                row.copy_from_slice(&src[y * pitch..y * pitch + w * 4]);
            }
            self.context.Unmap(&self.staging, 0);
            Ok(CpuFrame {
                width: self.width,
                height: self.height,
                pixels,
            })
        }
    }
}

/// D3D11 device bound to a specific adapter — needed when the target
/// output lives on a non-default adapter (virtual display drivers
/// surface as their own display adapter).
fn device_on_adapter(
    adapter: &IDXGIAdapter1,
) -> crate::Result<(ID3D11Device, ID3D11DeviceContext)> {
    let mut device = None;
    let mut context = None;
    unsafe {
        D3D11CreateDevice(
            adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )
    }
    .map_err(os)?;
    Ok((device.unwrap(), context.unwrap()))
}

/// D3D11 device + its DXGI adapter: hardware default first, then the
/// first factory adapter (pattern: tether — factory enumeration can go
/// stale after driver probes).
fn create_device_and_adapter() -> crate::Result<(ID3D11Device, ID3D11DeviceContext, IDXGIAdapter1)>
{
    let mut device = None;
    let mut context = None;
    if unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )
    }
    .is_ok()
        && let (Some(d), Some(c)) = (device, context)
    {
        if let Ok(mt) = d.cast::<ID3D11Multithread>() {
            let _ = unsafe { mt.SetMultithreadProtected(true) };
        }
        let dxgi: windows::Win32::Graphics::Dxgi::IDXGIDevice = d.cast().map_err(os)?;
        let adapter: IDXGIAdapter1 = unsafe { dxgi.GetParent() }.map_err(os)?;
        return Ok((d, c, adapter));
    }

    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }.map_err(os)?;
    let adapter = unsafe { factory.EnumAdapters1(0) }
        .map_err(|_| crate::CaptureError::Unsupported("no DXGI adapter".into()))?;
    let (device, context) = device_on_adapter(&adapter)?;
    Ok((device, context, adapter))
}

/// One attached display output, for `--list-displays` / `--display`.
#[derive(Debug)]
pub struct DisplayInfo {
    pub adapter_idx: u32,
    pub adapter_desc: String,
    pub output_idx: u32,
    pub name: String,
    pub width: u32,
    pub height: u32,
    /// Top-left corner on the virtual desktop (can be negative).
    pub left: i32,
    pub top: i32,
    /// False for outputs the desktop doesn't extend onto — a virtual
    /// display driver creates the connector but Windows may leave it
    /// detached until the user "extends" the desktop.
    pub attached: bool,
}

/// Every display output across all DXGI adapters.
pub fn list_outputs() -> Vec<DisplayInfo> {
    let mut out = Vec::new();
    let Ok(factory) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }) else {
        return out;
    };
    for a in 0..32 {
        let Ok(adapter) = (unsafe { factory.EnumAdapters1(a) }) else {
            break;
        };
        let adapter_desc = unsafe { adapter.GetDesc1() }
            .map(|d| {
                String::from_utf16_lossy(&d.Description)
                    .trim_end_matches('\0')
                    .to_string()
            })
            .unwrap_or_default();
        for o in 0..16 {
            let Ok(output) = (unsafe { adapter.EnumOutputs(o) }) else {
                break;
            };
            let Ok(desc) = (unsafe { output.GetDesc() }) else {
                continue;
            };
            out.push(DisplayInfo {
                adapter_idx: a,
                adapter_desc: adapter_desc.clone(),
                output_idx: o,
                name: String::from_utf16_lossy(&desc.DeviceName)
                    .trim_end_matches('\0')
                    .to_string(),
                left: desc.DesktopCoordinates.left,
                top: desc.DesktopCoordinates.top,
                width: (desc.DesktopCoordinates.right - desc.DesktopCoordinates.left) as u32,
                height: (desc.DesktopCoordinates.bottom - desc.DesktopCoordinates.top) as u32,
                attached: desc.AttachedToDesktop.as_bool(),
            });
        }
    }
    out
}

fn duplicate(
    adapter: &IDXGIAdapter1,
    device: &ID3D11Device,
    output_idx: u32,
) -> crate::Result<(IDXGIOutputDuplication, u32, u32, DXGI_FORMAT)> {
    let output = unsafe { adapter.EnumOutputs(output_idx) }
        .map_err(|_| crate::CaptureError::Unsupported(format!("no output {output_idx}")))?;
    let output1: IDXGIOutput1 = output.cast().map_err(os)?;
    let dup = unsafe { output1.DuplicateOutput(device) }.map_err(os)?;
    let desc = unsafe { dup.GetDesc() };
    Ok((
        dup,
        desc.ModeDesc.Width,
        desc.ModeDesc.Height,
        desc.ModeDesc.Format,
    ))
}

fn make_texture(
    device: &ID3D11Device,
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
    usage: windows::Win32::Graphics::Direct3D11::D3D11_USAGE,
    bind: u32,
    cpu_access: u32,
) -> crate::Result<ID3D11Texture2D> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: usage,
        BindFlags: bind,
        CPUAccessFlags: cpu_access,
        MiscFlags: 0,
    };
    let mut tex = None;
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut tex)) }.map_err(os)?;
    Ok(tex.unwrap())
}

fn os(e: windows::core::Error) -> crate::CaptureError {
    crate::CaptureError::Os(anyhow::anyhow!(e))
}
