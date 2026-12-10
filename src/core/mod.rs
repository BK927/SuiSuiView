//! The windowless core. Its modules live in the layered workspace crates under
//! `crates/`; this facade keeps the `crate::core::...` paths of the app and CLI.

pub use suisuiview_foundation::{
    artcnn, deband, decoder_backend, effects, formats, generation_info, i18n, monitor_color,
    natural, perf_trace, stall_trace,
};
pub use suisuiview_render::{gpu_effect, image_info, upscale_bench, upscale_quality, worker};
pub use suisuiview_source::{package, plugin, profile, source};
pub use suisuiview_state::state;

#[cfg(feature = "dev-bench")]
pub mod cunny_probe;
#[cfg(feature = "dev-bench")]
pub mod cunny_stage_stats;
#[cfg(feature = "dev-bench")]
pub mod effect_bench;
#[cfg(feature = "dev-bench")]
pub mod perf;
#[cfg(feature = "dev-bench")]
pub mod quality;
