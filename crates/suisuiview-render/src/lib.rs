//! Turning pages into pixels: the page worker (reads, decoding, resizing and
//! scheduling), the effect parameters and WGSL shaders of the app's WGPU
//! renderer, and image info.

mod codecs;
pub mod cunny_passes;
pub mod gpu_effect;
pub mod image_info;
pub mod worker;
