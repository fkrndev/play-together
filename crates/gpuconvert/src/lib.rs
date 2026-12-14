//! Pixel-format conversion on the GPU: BGRA capture texture → NV12
//! surface for the encoder (D3D11 Video Processor blit; pattern:
//! tether-codec `d3d11/video_processor.rs`). `cpu` carries a software
//! BGRA→NV12 fallback used by tests and the CPU ingest path.

pub mod cpu;
#[cfg(windows)]
pub mod vp;

#[cfg(windows)]
pub use vp::BgraToNv12;
