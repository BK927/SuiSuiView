//! Decoders that need their own heavy libraries, kept out of
//! suisuiview-foundation so the lower crates do not wait on them. Format
//! detection stays in `decoder_backend`.

#[cfg(feature = "format-jxl")]
pub(crate) mod jxl;
#[cfg(feature = "format-svg")]
pub(crate) mod svg;
#[cfg(all(windows, feature = "format-wic"))]
pub(crate) mod wic;
