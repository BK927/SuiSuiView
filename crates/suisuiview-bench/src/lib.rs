//! Benchmark and quality probes behind the CLI's `dev-bench` subcommands. The
//! app builds this crate only with its `dev-bench` feature.

pub mod cunny_probe;
pub mod cunny_stage_stats;
pub mod effect_bench;
pub mod perf;
pub mod quality;
pub mod upscale_bench;
pub mod upscale_quality;
