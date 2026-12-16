//! Safety limits that reject damaged or hostile input. These are not cache
//! budgets (those live in the app's `cache/budgets.rs`), and normal content is
//! not supposed to reach them.

/// Longest width or height any decoder accepts. This also rejects legitimate
/// very tall single-image strips (for example 800×30,000 webtoon pages) and is
/// meant to be replaced by tiled decoding; the value is unchanged for now.
pub const MAX_DECODE_DIMENSION: u32 = 20_000;

/// Largest decoded RGBA buffer for one image.
pub const MAX_DECODED_IMAGE_BYTES: usize = 256 * 1024 * 1024;

/// Per-page byte cap for every source, including plugin attachments.
pub const MAX_SOURCE_PAGE_BYTES: u64 = 256 * 1024 * 1024;

/// Largest embedded preview image, such as a Clip Studio canvas preview or a
/// camera RAW JPEG preview, copied out of a container file.
pub const MAX_EMBEDDED_PREVIEW_BYTES: usize = 64 * 1024 * 1024;
