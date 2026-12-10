//! The windowless core. Its modules live in the layered workspace crates under
//! `crates/`; this facade keeps the `crate::core::...` paths of the app and CLI.

pub use suisuiview_foundation::{
    artcnn, deband, decoder_backend, effects, formats, generation_info, i18n, monitor_color,
    natural, perf_trace, stall_trace,
};

#[cfg(feature = "dev-bench")]
pub mod cunny_probe;
#[cfg(feature = "dev-bench")]
pub mod cunny_stage_stats;
#[cfg(feature = "dev-bench")]
pub mod effect_bench;
pub mod gpu_effect;
pub mod image_info;
pub mod package;
#[cfg(feature = "dev-bench")]
pub mod perf;
pub mod plugin;
pub mod profile;
#[cfg(feature = "dev-bench")]
pub mod quality;
pub mod source;
pub mod state;
pub mod upscale_bench;
pub mod upscale_quality;
pub mod worker;
