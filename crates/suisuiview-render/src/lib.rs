//! Turning pages into pixels: the page worker (reads, decoding, resizing and
//! scheduling), the WGPU effect pipeline and its WGSL shaders, image info, and
//! the upscaler benchmarks that the Auto upscaler probe uses.

mod codecs;
pub mod cunny_passes;
pub mod gpu_effect;
pub mod image_info;
pub mod upscale_bench;
pub mod upscale_quality;
pub mod worker;
