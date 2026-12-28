//! The windowless core. Its modules live in the layered workspace crates under
//! `crates/`; this facade keeps the `crate::core::...` paths of the app and CLI.
//! Each crate may use only the crates listed above it.

pub use suisuiview_foundation::{
    artcnn, deband, decoder_backend, effects, formats, generation_info, i18n, monitor_color,
    natural, perf_trace, stall_trace,
};

pub use suisuiview_source::{package, plugin, profile, source};

pub use suisuiview_state::state;

pub use suisuiview_render::{gpu_effect, image_info, worker};

#[cfg(feature = "dev-bench")]
pub use suisuiview_bench::{
    cunny_probe, cunny_stage_stats, effect_bench, perf, quality, upscale_bench, upscale_quality,
};
