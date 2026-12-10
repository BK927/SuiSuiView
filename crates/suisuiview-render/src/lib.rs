//! Turning pages into pixels: the page worker (reads, decoding, resizing and
//! scheduling), the WGPU effect pipeline and its WGSL shaders, image info, and
//! the upscaler benchmarks that the Auto upscaler probe uses.

pub mod gpu_effect;
pub mod image_info;
pub mod upscale_bench;
pub mod upscale_quality;
pub mod worker;
