use super::{
    bmp, clamp_target_long_edge, clip, display_dimensions_with_upscale, gif, jpeg, png,
    prepare_image_with_image_crate, prepared_page_from_luma, prepared_page_from_rgba, raw_preview,
    reject_oversized_original, resize_luma, resize_rgba, DecodeBackend, DecodeOptions,
    FallbackFailure, PageError, PageNotice, PreparedPage,
};
use image::{GrayImage, RgbaImage};
#[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
use std::time::Instant;
use suisuiview_foundation::decoder_backend::{self, DecodedPixels, DecodedRgba, DecoderFormat};
use suisuiview_foundation::formats::SystemCodec;
use suisuiview_state::state::DecoderPreference;

/// `detected_format` is `decoder_backend::detect_format(bytes)`, which the
/// caller has already run.
pub(super) fn prepare_image_with_selected_decoder(
    bytes: &[u8],
    target_long_edge: u32,
    options: DecodeOptions,
    detected_format: Option<DecoderFormat>,
) -> Result<PreparedPage, PageError> {
    let Some(format) = detected_format else {
        return prepare_image_with_image_crate(bytes, target_long_edge, options);
    };

    match format {
        DecoderFormat::Jpeg => prepare_jpeg_with_preference(bytes, target_long_edge, options),
        DecoderFormat::Png => prepare_png_with_preference(bytes, target_long_edge, options),
        DecoderFormat::Webp => prepare_webp_with_preference(bytes, target_long_edge, options),
        DecoderFormat::Gif => prepare_gif_with_preference(bytes, target_long_edge, options),
        DecoderFormat::Bmp => prepare_bmp_with_preference(bytes, target_long_edge, options),
        DecoderFormat::Ico => prepare_ico_with_preference(bytes, target_long_edge, options),
        DecoderFormat::Avif => prepare_avif_with_preference(bytes, target_long_edge, options),
        DecoderFormat::Jxl => prepare_jxl(bytes, target_long_edge, options),
        DecoderFormat::Svg => prepare_svg(bytes, target_long_edge, options),
        DecoderFormat::Psd => prepare_psd_with_preference(bytes, target_long_edge, options),
        DecoderFormat::Clip => clip::prepare_clip_preview(bytes, target_long_edge, options),
        DecoderFormat::AiPdf => prepare_ai_with_preference(bytes, target_long_edge, options),
        DecoderFormat::Heif => {
            prepare_system_codec(bytes, target_long_edge, options, SystemCodec::Heif)
        }
        DecoderFormat::JpegXr => {
            prepare_system_codec(bytes, target_long_edge, options, SystemCodec::JpegXr)
        }
        DecoderFormat::CameraRaw => prepare_camera_raw(bytes, target_long_edge, options),
    }
}

fn prepare_jpeg_with_preference(
    bytes: &[u8],
    target_long_edge: u32,
    options: DecodeOptions,
) -> Result<PreparedPage, PageError> {
    match options.decoder_preferences.jpeg {
        DecoderPreference::Default => {
            if options
                .fast_prepare_overrides
                .jpeg
                .enabled(options.fast_sampled_scaled_decode)
            {
                if let Ok(Some(page)) =
                    jpeg::prepare_image_with_scaled_jpeg(bytes, target_long_edge, options)
                {
                    return Ok(page);
                }
            }
            prepare_direct_or_image_fallback(
                bytes,
                target_long_edge,
                options,
                DecodeBackend::ZuneJpeg,
                decoder_backend::decode_zune_jpeg,
            )
        }
        DecoderPreference::ImageCrate => {
            prepare_image_with_image_crate(bytes, target_long_edge, options)
        }
        DecoderPreference::ZuneJpeg => prepare_direct_or_image_fallback(
            bytes,
            target_long_edge,
            options,
            DecodeBackend::ZuneJpeg,
            decoder_backend::decode_zune_jpeg,
        ),
        _ => prepare_image_with_image_crate(bytes, target_long_edge, options),
    }
}

fn prepare_png_with_preference(
    bytes: &[u8],
    target_long_edge: u32,
    options: DecodeOptions,
) -> Result<PreparedPage, PageError> {
    match options.decoder_preferences.png {
        DecoderPreference::Default => {
            if options
                .fast_prepare_overrides
                .png
                .enabled(options.fast_sampled_scaled_decode)
            {
                match png::prepare_image_with_png_rows(bytes, target_long_edge, options) {
                    Ok(
                        png::PngRowResult::ExactOriginal(page) | png::PngRowResult::Sampled(page),
                    ) => {
                        return Ok(page);
                    }
                    Ok(png::PngRowResult::Unsupported) => {}
                    Err(png::PngRowError::ExactOriginal(error)) => return Err(error),
                    Err(png::PngRowError::FallbackAllowed(_error)) => {}
                }
            } else {
                match png::prepare_exact_original_with_png_rows(bytes, target_long_edge) {
                    Ok(Some(page)) => return Ok(page),
                    Ok(None) => {}
                    Err(png::PngRowError::ExactOriginal(error)) => return Err(error),
                    Err(png::PngRowError::FallbackAllowed(_error)) => {}
                }
            }
            prepare_direct_or_image_fallback(
                bytes,
                target_long_edge,
                options,
                DecodeBackend::PngCrate,
                decoder_backend::decode_png_crate,
            )
        }
        DecoderPreference::ImageCrate => {
            prepare_image_with_image_crate(bytes, target_long_edge, options)
        }
        DecoderPreference::PngCrate => {
            match png::prepare_exact_original_with_png_rows(bytes, target_long_edge) {
                Ok(Some(page)) => return Ok(page),
                Ok(None) => {}
                Err(png::PngRowError::ExactOriginal(error)) => return Err(error),
                Err(png::PngRowError::FallbackAllowed(_error)) => {}
            }
            prepare_direct_or_image_fallback(
                bytes,
                target_long_edge,
                options,
                DecodeBackend::PngCrate,
                decoder_backend::decode_png_crate,
            )
        }
        DecoderPreference::ZunePng => prepare_direct_or_image_fallback(
            bytes,
            target_long_edge,
            options,
            DecodeBackend::ZunePng,
            decoder_backend::decode_zune_png,
        ),
        _ => prepare_image_with_image_crate(bytes, target_long_edge, options),
    }
}

fn prepare_webp_with_preference(
    bytes: &[u8],
    target_long_edge: u32,
    options: DecodeOptions,
) -> Result<PreparedPage, PageError> {
    match options.decoder_preferences.webp {
        DecoderPreference::Default => {
            if decoder_backend::is_webp_animated(bytes) {
                return prepare_direct_or_image_fallback(
                    bytes,
                    target_long_edge,
                    options,
                    DecodeBackend::ImageWebp,
                    decoder_backend::decode_image_webp,
                );
            }
            prepare_default_webp_still(bytes, target_long_edge, options)
        }
        DecoderPreference::ImageCrate => {
            prepare_image_with_image_crate(bytes, target_long_edge, options)
        }
        DecoderPreference::ImageWebp => prepare_direct_or_image_fallback(
            bytes,
            target_long_edge,
            options,
            DecodeBackend::ImageWebp,
            decoder_backend::decode_image_webp,
        ),
        DecoderPreference::LibWebp => prepare_libwebp_or_fallback(bytes, target_long_edge, options),
        _ => prepare_image_with_image_crate(bytes, target_long_edge, options),
    }
}

fn prepare_gif_with_preference(
    bytes: &[u8],
    target_long_edge: u32,
    options: DecodeOptions,
) -> Result<PreparedPage, PageError> {
    match options.decoder_preferences.gif {
        DecoderPreference::Default => {
            if options
                .fast_prepare_overrides
                .gif
                .enabled(options.fast_sampled_scaled_decode)
            {
                match gif::prepare_image_with_sampled_gif(bytes, target_long_edge, options) {
                    Ok(Some(page)) => return Ok(page),
                    // The display-size buffers could not be reserved; a full
                    // decode would need more memory.
                    Err(error @ PageError::PreparedTooLarge { .. }) => return Err(error),
                    Ok(None) | Err(_) => {}
                }
            }
            prepare_direct_or_image_fallback(
                bytes,
                target_long_edge,
                options,
                DecodeBackend::GifCrate,
                decoder_backend::decode_gif_first_frame,
            )
        }
        DecoderPreference::ImageCrate => {
            prepare_image_with_image_crate(bytes, target_long_edge, options)
        }
        DecoderPreference::GifCrate => prepare_direct_or_image_fallback(
            bytes,
            target_long_edge,
            options,
            DecodeBackend::GifCrate,
            decoder_backend::decode_gif_first_frame,
        ),
        _ => prepare_image_with_image_crate(bytes, target_long_edge, options),
    }
}

fn prepare_bmp_with_preference(
    bytes: &[u8],
    target_long_edge: u32,
    options: DecodeOptions,
) -> Result<PreparedPage, PageError> {
    match options.decoder_preferences.bmp {
        DecoderPreference::Default => {
            if options
                .fast_prepare_overrides
                .bmp
                .enabled(options.fast_sampled_scaled_decode)
            {
                match bmp::prepare_image_with_sampled_bmp(bytes, target_long_edge, options) {
                    Ok(Some(page)) => return Ok(page),
                    // The display-size buffers could not be reserved; a full
                    // decode would need more memory.
                    Err(error @ PageError::PreparedTooLarge { .. }) => return Err(error),
                    Ok(None) | Err(_) => {}
                }
            }
            prepare_direct_or_image_fallback(
                bytes,
                target_long_edge,
                options,
                DecodeBackend::BmpFastPath,
                decoder_backend::decode_bmp,
            )
        }
        DecoderPreference::ImageCrate => {
            prepare_image_with_image_crate(bytes, target_long_edge, options)
        }
        DecoderPreference::BmpFastPath => prepare_direct_or_image_fallback(
            bytes,
            target_long_edge,
            options,
            DecodeBackend::BmpFastPath,
            decoder_backend::decode_bmp,
        ),
        _ => prepare_image_with_image_crate(bytes, target_long_edge, options),
    }
}

fn prepare_ico_with_preference(
    bytes: &[u8],
    target_long_edge: u32,
    options: DecodeOptions,
) -> Result<PreparedPage, PageError> {
    match options.decoder_preferences.ico {
        DecoderPreference::Default | DecoderPreference::ImageCrate => {
            prepare_image_with_image_crate(bytes, target_long_edge, options)
        }
        DecoderPreference::IcoFastPath => prepare_direct_or_image_fallback(
            bytes,
            target_long_edge,
            options,
            DecodeBackend::IcoFastPath,
            decoder_backend::decode_ico,
        ),
        _ => prepare_image_with_image_crate(bytes, target_long_edge, options),
    }
}

fn prepare_avif_with_preference(
    bytes: &[u8],
    target_long_edge: u32,
    options: DecodeOptions,
) -> Result<PreparedPage, PageError> {
    match options.decoder_preferences.avif {
        DecoderPreference::Default | DecoderPreference::LibAvifDav1d => {
            prepare_libavif_or_fallback(bytes, target_long_edge, options)
        }
        DecoderPreference::ImageCrate => {
            prepare_image_with_image_crate(bytes, target_long_edge, options)
        }
        _ => prepare_image_with_image_crate(bytes, target_long_edge, options),
    }
}

fn prepare_psd_with_preference(
    bytes: &[u8],
    target_long_edge: u32,
    options: DecodeOptions,
) -> Result<PreparedPage, PageError> {
    prepare_required_direct(
        bytes,
        target_long_edge,
        options,
        DecodeBackend::ZunePsd,
        decoder_backend::decode_zune_psd,
    )
}

fn prepare_ai_with_preference(
    bytes: &[u8],
    target_long_edge: u32,
    options: DecodeOptions,
) -> Result<PreparedPage, PageError> {
    prepare_pdfium_ai_or_error(bytes, target_long_edge, options)
}

#[cfg(feature = "native-webp")]
fn prepare_default_webp_still(
    bytes: &[u8],
    target_long_edge: u32,
    options: DecodeOptions,
) -> Result<PreparedPage, PageError> {
    if options
        .fast_prepare_overrides
        .webp
        .enabled(options.fast_sampled_scaled_decode)
    {
        if let Ok(Some(page)) =
            super::webp::prepare_image_with_scaled_libwebp(bytes, target_long_edge, options)
        {
            return Ok(page);
        }
    }
    prepare_direct_or_image_fallback(
        bytes,
        target_long_edge,
        options,
        DecodeBackend::LibWebp,
        decoder_backend::decode_libwebp,
    )
}

#[cfg(not(feature = "native-webp"))]
fn prepare_default_webp_still(
    bytes: &[u8],
    target_long_edge: u32,
    options: DecodeOptions,
) -> Result<PreparedPage, PageError> {
    prepare_image_with_image_crate(bytes, target_long_edge, options)
}

#[cfg(feature = "native-webp")]
fn prepare_libwebp_or_fallback(
    bytes: &[u8],
    target_long_edge: u32,
    options: DecodeOptions,
) -> Result<PreparedPage, PageError> {
    if options
        .fast_prepare_overrides
        .webp
        .enabled(options.fast_sampled_scaled_decode)
    {
        if let Ok(Some(page)) =
            super::webp::prepare_image_with_scaled_libwebp(bytes, target_long_edge, options)
        {
            return Ok(page);
        }
    }
    prepare_direct_or_image_fallback(
        bytes,
        target_long_edge,
        options,
        DecodeBackend::LibWebp,
        decoder_backend::decode_libwebp,
    )
}

#[cfg(not(feature = "native-webp"))]
fn prepare_libwebp_or_fallback(
    bytes: &[u8],
    target_long_edge: u32,
    options: DecodeOptions,
) -> Result<PreparedPage, PageError> {
    prepare_unavailable_or_image_fallback(
        bytes,
        target_long_edge,
        options,
        DecodeBackend::LibWebp,
        "libwebp backend is not enabled in this build",
    )
}

#[cfg(feature = "native-avif")]
fn prepare_libavif_or_fallback(
    bytes: &[u8],
    target_long_edge: u32,
    options: DecodeOptions,
) -> Result<PreparedPage, PageError> {
    prepare_direct_or_image_fallback(
        bytes,
        target_long_edge,
        options,
        DecodeBackend::LibAvifDav1d,
        decoder_backend::decode_libavif,
    )
}

#[cfg(all(windows, feature = "format-wic", not(feature = "native-avif")))]
fn prepare_libavif_or_fallback(
    bytes: &[u8],
    target_long_edge: u32,
    options: DecodeOptions,
) -> Result<PreparedPage, PageError> {
    prepare_system_codec(bytes, target_long_edge, options, SystemCodec::Avif)
}

#[cfg(all(not(feature = "native-avif"), not(all(windows, feature = "format-wic"))))]
fn prepare_libavif_or_fallback(
    bytes: &[u8],
    target_long_edge: u32,
    options: DecodeOptions,
) -> Result<PreparedPage, PageError> {
    prepare_unavailable_or_image_fallback(
        bytes,
        target_long_edge,
        options,
        DecodeBackend::LibAvifDav1d,
        "libavif + dav1d backend is not enabled in this build",
    )
}

fn prepare_direct_or_image_fallback<T: Into<DecodedPixels>>(
    bytes: &[u8],
    target_long_edge: u32,
    options: DecodeOptions,
    backend: DecodeBackend,
    decode: fn(&[u8]) -> Result<T, String>,
) -> Result<PreparedPage, PageError> {
    #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
    let decode_started = Instant::now();
    match decode(bytes) {
        Ok(decoded) => {
            let decoded: DecodedPixels = decoded.into();
            #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
            {
                let (width, height) = decoded.dimensions();
                super::record_prepare_stage(
                    "direct_decode",
                    backend,
                    decode_started.elapsed(),
                    target_long_edge,
                    bytes.len(),
                    width,
                    height,
                    width,
                    height,
                );
            }
            match decoded {
                DecodedPixels::Rgba(decoded) => {
                    prepare_decoded_rgba(decoded, target_long_edge, options, backend, bytes.len())
                }
                DecodedPixels::Luma {
                    width,
                    height,
                    pixels,
                } => {
                    prepare_decoded_luma(pixels, width, height, target_long_edge, options, backend)
                }
            }
        }
        Err(error) => {
            prepare_unavailable_or_image_fallback(bytes, target_long_edge, options, backend, &error)
        }
    }
}

fn prepare_required_direct(
    bytes: &[u8],
    target_long_edge: u32,
    options: DecodeOptions,
    backend: DecodeBackend,
    decode: fn(&[u8]) -> Result<DecodedRgba, String>,
) -> Result<PreparedPage, PageError> {
    let decoded = decode(bytes)?;
    prepare_decoded_rgba(decoded, target_long_edge, options, backend, bytes.len())
}

#[cfg(feature = "format-jxl")]
fn prepare_jxl(
    bytes: &[u8],
    target_long_edge: u32,
    options: DecodeOptions,
) -> Result<PreparedPage, PageError> {
    super::jxl::prepare_jxl(bytes, target_long_edge, options)
}

#[cfg(not(feature = "format-jxl"))]
fn prepare_jxl(
    _bytes: &[u8],
    _target_long_edge: u32,
    _options: DecodeOptions,
) -> Result<PreparedPage, PageError> {
    Err(PageError::Detail(
        "JPEG XL support is not enabled in this build".to_owned(),
    ))
}

#[cfg(feature = "format-svg")]
fn prepare_svg(
    bytes: &[u8],
    target_long_edge: u32,
    options: DecodeOptions,
) -> Result<PreparedPage, PageError> {
    super::svg::prepare_svg(bytes, target_long_edge, options)
}

#[cfg(not(feature = "format-svg"))]
fn prepare_svg(
    _bytes: &[u8],
    _target_long_edge: u32,
    _options: DecodeOptions,
) -> Result<PreparedPage, PageError> {
    Err(PageError::Detail(
        "SVG support is not enabled in this build".to_owned(),
    ))
}

#[cfg(all(windows, feature = "format-wic"))]
fn prepare_camera_raw(
    bytes: &[u8],
    target_long_edge: u32,
    options: DecodeOptions,
) -> Result<PreparedPage, PageError> {
    match prepare_system_codec(bytes, target_long_edge, options, SystemCodec::CameraRaw) {
        Ok(page) => Ok(page),
        Err(wic_error) => raw_preview::prepare_camera_raw_preview(bytes, target_long_edge, options)
            .or(Err(wic_error)),
    }
}

#[cfg(not(all(windows, feature = "format-wic")))]
fn prepare_camera_raw(
    bytes: &[u8],
    target_long_edge: u32,
    options: DecodeOptions,
) -> Result<PreparedPage, PageError> {
    raw_preview::prepare_camera_raw_preview(bytes, target_long_edge, options)
        .or_else(|_| prepare_image_with_image_crate(bytes, target_long_edge, options))
}

#[cfg(all(windows, feature = "format-wic"))]
fn prepare_system_codec(
    bytes: &[u8],
    target_long_edge: u32,
    options: DecodeOptions,
    codec: SystemCodec,
) -> Result<PreparedPage, PageError> {
    super::wic::prepare_wic(bytes, target_long_edge, options, codec)
}

/// Without WIC, HEIF stays unsupported and JPEG XR or RAW bytes go to the
/// image crate as before.
#[cfg(not(all(windows, feature = "format-wic")))]
fn prepare_system_codec(
    bytes: &[u8],
    target_long_edge: u32,
    options: DecodeOptions,
    codec: SystemCodec,
) -> Result<PreparedPage, PageError> {
    match codec {
        SystemCodec::Heif | SystemCodec::Hevc => Err(PageError::Unsupported(
            suisuiview_foundation::formats::UnsupportedContent::Heif,
        )),
        SystemCodec::Avif => Err(PageError::MissingSystemCodec(SystemCodec::Avif)),
        SystemCodec::JpegXr | SystemCodec::CameraRaw => {
            prepare_image_with_image_crate(bytes, target_long_edge, options)
        }
    }
}

#[cfg(feature = "native-ai")]
fn prepare_pdfium_ai_or_error(
    bytes: &[u8],
    target_long_edge: u32,
    options: DecodeOptions,
) -> Result<PreparedPage, PageError> {
    let decoded = decoder_backend::decode_pdfium_ai(bytes, target_long_edge)?;
    prepare_decoded_rgba(
        decoded,
        target_long_edge,
        options,
        DecodeBackend::PdfiumAi,
        bytes.len(),
    )
}

#[cfg(not(feature = "native-ai"))]
fn prepare_pdfium_ai_or_error(
    _bytes: &[u8],
    _target_long_edge: u32,
    _options: DecodeOptions,
) -> Result<PreparedPage, PageError> {
    Err(PageError::Detail(
        "PDF-compatible AI preview requires a native-ai build with bundled PDFium".to_owned(),
    ))
}

pub(super) fn prepare_unavailable_or_image_fallback(
    bytes: &[u8],
    target_long_edge: u32,
    options: DecodeOptions,
    backend: DecodeBackend,
    reason: &str,
) -> Result<PreparedPage, PageError> {
    match prepare_image_with_image_crate(bytes, target_long_edge, options) {
        Ok(mut page) => {
            page.notice = Some(PageNotice::DecoderFallback {
                backend,
                reason: reason.to_owned(),
            });
            Ok(page)
        }
        Err(fallback_error) => Err(PageError::FallbackFailed(Box::new(FallbackFailure {
            backend,
            reason: reason.to_owned(),
            fallback: fallback_error,
        }))),
    }
}

/// Keeps a gray page at one byte per pixel. Pages with an ICC transform to
/// apply go through the image crate and never come here.
fn prepare_decoded_luma(
    pixels: Vec<u8>,
    width: u32,
    height: u32,
    target_long_edge: u32,
    options: DecodeOptions,
    decode_backend: DecodeBackend,
) -> Result<PreparedPage, PageError> {
    reject_oversized_original(width, height)?;
    let luma = GrayImage::from_raw(width, height, pixels)
        .ok_or_else(|| "Decoded luma buffer did not match dimensions".to_owned())?;
    let target_long_edge = clamp_target_long_edge(target_long_edge);
    let (display_width, display_height) = display_dimensions_with_upscale(
        width,
        height,
        target_long_edge,
        options.allow_display_upscale,
    )?;
    let display = if display_width == width && display_height == height {
        luma
    } else {
        let resize_filter = options.scale_filter_for(width, height, display_width, display_height);
        resize_luma(&luma, display_width, display_height, resize_filter)
    };
    prepared_page_from_luma(
        display.into_raw(),
        width,
        height,
        display_width,
        display_height,
        target_long_edge,
        decode_backend,
    )
}

pub(super) fn prepare_decoded_rgba(
    decoded: DecodedRgba,
    target_long_edge: u32,
    options: DecodeOptions,
    decode_backend: DecodeBackend,
    _source_bytes: usize,
) -> Result<PreparedPage, PageError> {
    reject_oversized_original(decoded.width, decoded.height)?;
    let rgba = RgbaImage::from_raw(decoded.width, decoded.height, decoded.pixels)
        .ok_or_else(|| "Decoded RGBA buffer did not match dimensions".to_owned())?;
    let target_long_edge = clamp_target_long_edge(target_long_edge);
    let (display_width, display_height) = display_dimensions_with_upscale(
        decoded.width,
        decoded.height,
        target_long_edge,
        options.allow_display_upscale,
    )?;
    let display = if display_width == decoded.width && display_height == decoded.height {
        rgba
    } else {
        #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
        let resize_started = Instant::now();
        let resize_filter =
            options.scale_filter_for(decoded.width, decoded.height, display_width, display_height);
        let display = resize_rgba(&rgba, display_width, display_height, resize_filter);
        #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
        super::record_prepare_stage(
            "direct_resize",
            decode_backend,
            resize_started.elapsed(),
            target_long_edge,
            _source_bytes,
            decoded.width,
            decoded.height,
            display_width,
            display_height,
        );
        display
    };
    prepared_page_from_rgba(
        display.into_raw(),
        decoded.width,
        decoded.height,
        display_width,
        display_height,
        target_long_edge,
        decode_backend,
    )
}
