//! Bottom layer of the windowless core: modules that use no other core module
//! (localization, format policy, tracing, effect and deband settings, codec
//! backends, the ArtCNN model). Every other core crate builds on this one.

pub mod artcnn;
pub mod deband;
#[cfg(test)]
mod deband_quality;
pub mod decoder_backend;
pub mod effects;
pub mod formats;
pub mod generation_info;
pub mod i18n;
pub mod limits;
pub mod monitor_color;
pub mod natural;
#[cfg(any(feature = "format-pdf", feature = "native-ai"))]
pub mod pdfium;
pub mod perf_trace;
pub mod stall_trace;
