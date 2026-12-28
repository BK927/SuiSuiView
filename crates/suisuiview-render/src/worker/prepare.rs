use super::image_crate::{prepare_image_with_image_crate, prepare_image_with_image_crate_and_icc};
use super::metadata::{apply_exif_orientation_to_page, read_image_metadata, ImageMetadata};
use super::scheduler::PageJob;
use super::selection;
use super::{
    DecodeBackend, DecodeOptions, DecodeStrategy, PageError, PageNotice, PagePixels, PreparedPage,
    MAX_ORIGINAL_TARGET_LONG_EDGE, MAX_TARGET_LONG_EDGE, MIN_TARGET_LONG_EDGE,
};
use image::{ImageFormat, ImageReader, Limits};
use std::io::Cursor;
use std::sync::Arc;
use std::time::{Duration, Instant};
use suisuiview_foundation::decoder_backend::{self, DecoderFormat};
use suisuiview_foundation::formats::unsupported_content_for_bytes;
use suisuiview_foundation::limits::{MAX_DECODED_IMAGE_BYTES, MAX_DECODE_DIMENSION};
#[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
use suisuiview_foundation::{perf_trace, perf_trace::PerfField};

#[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
pub(in crate::worker) fn record_prepare_stage(
    stage: &'static str,
    backend: DecodeBackend,
    duration: Duration,
    target_long_edge: u32,
    source_bytes: usize,
    original_width: u32,
    original_height: u32,
    display_width: u32,
    display_height: u32,
) {
    perf_trace::record_duration_if_at_least(
        "page_prepare_stage",
        duration,
        Duration::from_millis(1),
        &[
            PerfField::Str("stage", stage),
            PerfField::Str("backend", backend.as_str()),
            PerfField::U32("target_long_edge", target_long_edge),
            PerfField::Usize("source_bytes", source_bytes),
            PerfField::U32("original_width", original_width),
            PerfField::U32("original_height", original_height),
            PerfField::U32("display_width", display_width),
            PerfField::U32("display_height", display_height),
        ],
    );
}

pub(in crate::worker) struct PreparedPageWithTiming {
    pub page: PreparedPage,
    pub prepare_duration: Option<Duration>,
}

/// Runs a decode on untrusted bytes and turns a decoder panic into a page
/// failure, so one malformed file cannot stop the page worker, or another
/// thread that decodes pages, for every book.
/// Decoding reads only its inputs, so nothing is left half-updated.
pub(in crate::worker) fn catch_decode_panic<T>(
    decode: impl FnOnce() -> Result<T, PageError>,
) -> Result<T, PageError> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(decode))
        .unwrap_or_else(|_| Err(PageError::DecoderPanicked))
}

pub(in crate::worker) fn prepare_page_with_perf(
    bytes: &[u8],
    job: PageJob,
    book_epoch: usize,
    decode: DecodeOptions,
    decode_ahead: bool,
    measure_prepare_timing: bool,
) -> Result<PreparedPageWithTiming, PageError> {
    #[cfg(not(any(feature = "perf-dev", feature = "perf-diagnostics")))]
    let _ = (book_epoch, decode_ahead);
    #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
    let _ = measure_prepare_timing;
    #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
    let prepare_started = Instant::now();
    #[cfg(not(any(feature = "perf-dev", feature = "perf-diagnostics")))]
    let prepare_started = measure_prepare_timing.then(Instant::now);
    let prepared = prepare_image_with_options(bytes, job.target_long_edge, decode);
    #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
    let prepare_duration = Some(prepare_started.elapsed());
    #[cfg(not(any(feature = "perf-dev", feature = "perf-diagnostics")))]
    let prepare_duration = prepare_started.map(|started| started.elapsed());
    #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
    perf_trace::record_duration_if_at_least(
        "page_prepare",
        prepare_duration.expect("diagnostic prepare timing should be recorded"),
        Duration::from_millis(40),
        &[
            PerfField::Usize("page", job.index),
            PerfField::Usize("book_epoch", book_epoch),
            PerfField::U32("target_long_edge", job.target_long_edge),
            PerfField::Str("decode_strategy", decode.strategy.as_str()),
            PerfField::Bool(
                "fast_sampled_scaled_decode",
                decode.fast_sampled_scaled_decode,
            ),
            PerfField::Str("cpu_upscale_filter", decode.cpu_upscale_filter.token()),
            PerfField::Str("cpu_downscale_filter", decode.cpu_downscale_filter.token()),
            PerfField::Bool("allow_display_upscale", decode.allow_display_upscale),
            PerfField::Bool("apply_exif_orientation", decode.apply_exif_orientation),
            PerfField::Bool("apply_embedded_icc", decode.apply_embedded_icc),
            PerfField::Bool("decode_ahead", decode_ahead),
            PerfField::Bool("success", prepared.is_ok()),
        ],
    );
    prepared.map(|page| PreparedPageWithTiming {
        page,
        prepare_duration,
    })
}

#[cfg(test)]
pub fn prepare_image(bytes: &[u8], target_long_edge: u32) -> Result<PreparedPage, PageError> {
    prepare_image_with_strategy(bytes, target_long_edge, DecodeStrategy::Auto)
}

pub fn prepare_image_with_strategy(
    bytes: &[u8],
    target_long_edge: u32,
    strategy: DecodeStrategy,
) -> Result<PreparedPage, PageError> {
    prepare_image_with_options(
        bytes,
        target_long_edge,
        DecodeOptions {
            strategy,
            ..DecodeOptions::default()
        },
    )
}

/// A decoder panic comes back as `PageError::DecoderPanicked`.
pub fn prepare_image_with_options(
    bytes: &[u8],
    target_long_edge: u32,
    options: DecodeOptions,
) -> Result<PreparedPage, PageError> {
    catch_decode_panic(|| prepare_image_unguarded(bytes, target_long_edge, options))
}

fn prepare_image_unguarded(
    bytes: &[u8],
    target_long_edge: u32,
    options: DecodeOptions,
) -> Result<PreparedPage, PageError> {
    let _stall_scope = suisuiview_foundation::stall_trace::scope(
        suisuiview_foundation::stall_trace::Stage::PreparePage,
    );
    if let Some(content) = unsupported_content_for_bytes(bytes) {
        return Err(PageError::Unsupported(content));
    }

    let detected_format = decoder_backend::detect_format(bytes);
    let metadata = if skips_image_metadata_probe(detected_format) {
        ImageMetadata::default()
    } else {
        read_image_metadata(
            bytes,
            options.apply_embedded_icc,
            options.apply_exif_orientation,
        )
    };
    let icc_profile = metadata.icc_profile.as_ref().ok().cloned().flatten();

    let mut page = if options.apply_embedded_icc && icc_profile.is_some() {
        prepare_image_with_image_crate_and_icc(
            bytes,
            target_long_edge,
            options,
            options.allow_display_upscale,
            icc_profile.as_deref(),
        )?
    } else {
        prepare_image_without_metadata(bytes, target_long_edge, options, detected_format)?
    };

    if let Err(error) = metadata.icc_profile {
        page.notice = Some(PageNotice::IccProfileUnreadable { error });
    }

    if let Some(orientation) = metadata.orientation {
        page = apply_exif_orientation_to_page(page, orientation);
    }

    page.is_animated = super::detect_animated_format(bytes).is_some();
    if options.auto_crop_margins && !page.is_animated {
        page = super::apply_auto_crop_to_page(page);
    }

    Ok(page)
}

fn prepare_image_without_metadata(
    bytes: &[u8],
    target_long_edge: u32,
    options: DecodeOptions,
    detected_format: Option<DecoderFormat>,
) -> Result<PreparedPage, PageError> {
    match options.strategy {
        DecodeStrategy::Auto => selection::prepare_image_with_selected_decoder(
            bytes,
            target_long_edge,
            options,
            detected_format,
        ),
        DecodeStrategy::ImageCrate if requires_specialized_decoder(detected_format) => {
            selection::prepare_image_with_selected_decoder(
                bytes,
                target_long_edge,
                options,
                detected_format,
            )
        }
        DecodeStrategy::ImageCrate => {
            prepare_image_with_image_crate(bytes, target_long_edge, options)
        }
    }
}

fn requires_specialized_decoder(format: Option<DecoderFormat>) -> bool {
    matches!(
        format,
        Some(
            DecoderFormat::Jxl
                | DecoderFormat::Svg
                | DecoderFormat::Psd
                | DecoderFormat::Clip
                | DecoderFormat::AiPdf
        )
    ) || decodes_through_wic(format)
}

/// Formats whose decoder applies its own color and orientation metadata.
fn skips_image_metadata_probe(format: Option<DecoderFormat>) -> bool {
    matches!(
        format,
        Some(
            DecoderFormat::Jxl
                | DecoderFormat::Svg
                | DecoderFormat::Psd
                | DecoderFormat::Clip
                | DecoderFormat::AiPdf
        )
    ) || decodes_through_wic(format)
}

fn decodes_through_wic(format: Option<DecoderFormat>) -> bool {
    suisuiview_foundation::formats::WIC_DECODE
        && (matches!(
            format,
            Some(DecoderFormat::Heif | DecoderFormat::JpegXr | DecoderFormat::CameraRaw)
        ) || (!cfg!(feature = "native-avif") && matches!(format, Some(DecoderFormat::Avif))))
}

pub(in crate::worker) fn reject_oversized_original(
    width: u32,
    height: u32,
) -> Result<(), PageError> {
    reject_oversized_dimensions(width, height)?;

    let decoded_bytes = decoded_byte_size(width, height)?;
    if decoded_bytes > MAX_DECODED_IMAGE_BYTES {
        return Err(PageError::DecodedTooLarge {
            bytes: decoded_bytes,
        });
    }

    Ok(())
}

pub(in crate::worker) fn reject_oversized_dimensions(
    width: u32,
    height: u32,
) -> Result<(), PageError> {
    if width <= MAX_DECODE_DIMENSION && height <= MAX_DECODE_DIMENSION {
        return Ok(());
    }

    Err(PageError::DimensionsExceedLimit { width, height })
}

pub(in crate::worker) fn prepared_page_from_rgba(
    mut raw: Vec<u8>,
    original_width: u32,
    original_height: u32,
    display_width: u32,
    display_height: u32,
    target_long_edge: u32,
    decode_backend: DecodeBackend,
) -> Result<PreparedPage, PageError> {
    raw.shrink_to_fit();
    let rgba = Arc::new(raw);
    prepared_page_from_pixels(
        PagePixels::Rgba(rgba),
        original_width,
        original_height,
        display_width,
        display_height,
        target_long_edge,
        decode_backend,
    )
}

/// Build a `PreparedPage` from single-channel gray bytes retained as `PagePixels::Luma` (1 byte/px).
/// Callers must only reach this for content the decoder reported as grayscale with no separate
/// alpha and no color-management transform in play; VRAM still uploads RGBA via a transient expand.
pub(in crate::worker) fn prepared_page_from_luma(
    mut raw: Vec<u8>,
    original_width: u32,
    original_height: u32,
    display_width: u32,
    display_height: u32,
    target_long_edge: u32,
    decode_backend: DecodeBackend,
) -> Result<PreparedPage, PageError> {
    raw.shrink_to_fit();
    let luma = Arc::new(raw);
    prepared_page_from_pixels(
        PagePixels::Luma(luma),
        original_width,
        original_height,
        display_width,
        display_height,
        target_long_edge,
        decode_backend,
    )
}

fn prepared_page_from_pixels(
    pixels: PagePixels,
    original_width: u32,
    original_height: u32,
    display_width: u32,
    display_height: u32,
    target_long_edge: u32,
    decode_backend: DecodeBackend,
) -> Result<PreparedPage, PageError> {
    // Budget accounting tracks bytes actually retained, so a luma page counts a quarter of an RGBA
    // page of the same dimensions. The oversized-page guard uses the expanded RGBA footprint so the
    // cap still reflects the memory a consumer will transiently allocate on upload.
    let byte_size = pixels.byte_len();
    let expanded_rgba_bytes = prepared_rgba_bytes(display_width, display_height).max(byte_size);
    prepared_page_byte_size(expanded_rgba_bytes)?;

    Ok(PreparedPage {
        pixels,
        original_width: original_width as usize,
        original_height: original_height as usize,
        display_width: display_width as usize,
        display_height: display_height as usize,
        byte_size,
        target_long_edge,
        decode_backend,
        notice: None,
        is_animated: false,
    })
}

pub(in crate::worker) fn image_reader(bytes: &[u8]) -> Result<ImageReader<Cursor<&[u8]>>, String> {
    let mut reader = ImageReader::new(Cursor::new(bytes));
    if decoder_backend::looks_like_tga(bytes) {
        // Stays only when the guess below finds no signature.
        reader.set_format(ImageFormat::Tga);
    }
    let mut reader = reader
        .with_guessed_format()
        .map_err(|error| error.to_string())?;
    reader.limits(decode_limits());
    Ok(reader)
}

pub(in crate::worker) fn decode_limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_DECODE_DIMENSION);
    limits.max_image_height = Some(MAX_DECODE_DIMENSION);
    limits.max_alloc = Some(MAX_DECODED_IMAGE_BYTES as u64);
    limits
}

pub fn clamp_target_long_edge(target_long_edge: u32) -> u32 {
    target_long_edge.clamp(MIN_TARGET_LONG_EDGE, MAX_ORIGINAL_TARGET_LONG_EDGE)
}

pub fn clamp_navigation_target_long_edge(target_long_edge: u32) -> u32 {
    target_long_edge.clamp(MIN_TARGET_LONG_EDGE, MAX_TARGET_LONG_EDGE)
}

pub fn display_dimensions(
    width: u32,
    height: u32,
    target_long_edge: u32,
) -> Result<(u32, u32), String> {
    display_dimensions_with_upscale(width, height, target_long_edge, false)
}

pub fn display_dimensions_with_upscale(
    width: u32,
    height: u32,
    target_long_edge: u32,
    allow_upscale: bool,
) -> Result<(u32, u32), String> {
    if width == 0 || height == 0 {
        return Err("Image has zero-sized dimensions".to_owned());
    }

    let target_long_edge = clamp_target_long_edge(target_long_edge);
    let longest = width.max(height);
    if longest <= target_long_edge && !allow_upscale {
        return Ok((width, height));
    }

    let scale = target_long_edge as f64 / longest as f64;
    let display_width = ((width as f64 * scale).round() as u32).max(1);
    let display_height = ((height as f64 * scale).round() as u32).max(1);
    Ok((display_width, display_height))
}

pub(in crate::worker) fn decoded_byte_size(width: u32, height: u32) -> Result<usize, String> {
    (width as usize)
        .checked_mul(height as usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| "Decoded image dimensions overflow memory limits".to_owned())
}

/// The RGBA bytes of a display-size page, the size the per-page limit checks.
/// Luma pages count as RGBA because they are expanded on upload. Saturates,
/// so an overflow reads as too large.
pub(in crate::worker) fn prepared_rgba_bytes(display_width: u32, display_height: u32) -> usize {
    (display_width as usize)
        .checked_mul(display_height as usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .unwrap_or(usize::MAX)
}

/// Rejects a display size whose prepared page would be over the per-page
/// limit. Decoders that write straight to the display size call this before
/// decoding, so an oversized target is a page error up front.
pub(in crate::worker) fn reject_oversized_prepared(
    display_width: u32,
    display_height: u32,
) -> Result<(), PageError> {
    prepared_page_byte_size(prepared_rgba_bytes(display_width, display_height)).map(|_| ())
}

fn prepared_page_byte_size(upload_bytes: usize) -> Result<usize, PageError> {
    let byte_size = upload_bytes;
    if byte_size > MAX_DECODED_IMAGE_BYTES {
        return Err(PageError::PreparedTooLarge { bytes: byte_size });
    }
    Ok(byte_size)
}

pub(in crate::worker) fn retained_page_byte_size(upload_bytes: usize) -> usize {
    upload_bytes
}

#[cfg(test)]
mod decode_panic_tests {
    use super::{catch_decode_panic, PageError};

    #[test]
    fn a_decoder_panic_becomes_a_page_failure() {
        let failed: Result<u32, PageError> =
            catch_decode_panic(|| panic!("synthetic decoder panic"));
        assert_eq!(failed, Err(PageError::DecoderPanicked));
        assert_eq!(catch_decode_panic(|| Ok::<u32, PageError>(7)), Ok(7));
    }
}
