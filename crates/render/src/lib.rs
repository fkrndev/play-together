//! Client-side presentation: decode output → screen.
//!
//! Windows backend is native D3D11 (pattern: tether-render d3d11 —
//! NV12 Y/UV planes uploaded to SRVs, YUV→RGB pixel shader onto a
//! DXGI swapchain bound to a winit HWND). Cross-platform wgpu/Metal
//! backends land with the Linux/macOS client work.

#[cfg(windows)]
mod d3d11;

#[cfg(windows)]
pub use d3d11::Renderer;

/// Re-exported so callers can hand us a winit window handle without
/// depending on the raw-window-handle version directly.
#[cfg(windows)]
pub use raw_window_handle;
