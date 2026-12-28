use super::{
    clamp_target_long_edge, decoded_byte_size, display_dimensions_with_upscale,
    prepared_page_from_rgba, reject_oversized_dimensions, reject_oversized_original, DecodeBackend,
    DecodeOptions, PageError, PreparedPage,
};
use libwebp_sys::{
    VP8StatusCode, WebPBitstreamFeatures, WebPDecode, WebPDecoderConfig, WebPGetFeatures,
    WebPRGBABuffer, WEBP_CSP_MODE,
};
#[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
use std::time::Instant;

/// Decodes straight into the display-size RGBA buffer, shrinking on the way
/// when the page is larger. `Ok(None)` leaves the page to the full decode.
pub(super) fn prepare_image_with_scaled_libwebp(
    bytes: &[u8],
    target_long_edge: u32,
    options: DecodeOptions,
) -> Result<Option<PreparedPage>, PageError> {
    let features = read_features(bytes)?;
    if features.has_animation != 0 {
        return Ok(None);
    }

    let original_width = u32::try_from(features.width)
        .map_err(|_| "libwebp reported negative image width".to_owned())?;
    let original_height = u32::try_from(features.height)
        .map_err(|_| "libwebp reported negative image height".to_owned())?;
    reject_oversized_dimensions(original_width, original_height)?;

    let target_long_edge = clamp_target_long_edge(target_long_edge);
    let (display_width, display_height) = display_dimensions_with_upscale(
        original_width,
        original_height,
        target_long_edge,
        options.allow_display_upscale,
    )?;
    let scaled = display_width != original_width || display_height != original_height;
    if scaled {
        let scale_filter = options.scale_filter_for(
            original_width,
            original_height,
            display_width,
            display_height,
        );
        if !matches!(
            scale_filter,
            suisuiview_state::state::CpuScaleFilter::Hamming
                | suisuiview_state::state::CpuScaleFilter::CatmullRom
        ) {
            return Ok(None);
        }
    } else {
        reject_oversized_original(original_width, original_height)?;
    }
    let backend = if scaled {
        DecodeBackend::LibWebpScaled
    } else {
        DecodeBackend::LibWebp
    };

    #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
    let decode_started = Instant::now();
    let raw = decode_rgba(bytes, display_width, display_height, scaled)?;
    #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
    super::record_prepare_stage(
        if scaled {
            "libwebp_scaled_decode"
        } else {
            "direct_decode"
        },
        backend,
        decode_started.elapsed(),
        target_long_edge,
        bytes.len(),
        original_width,
        original_height,
        display_width,
        display_height,
    );
    prepared_page_from_rgba(
        raw,
        original_width,
        original_height,
        display_width,
        display_height,
        target_long_edge,
        backend,
    )
    .map(Some)
}

fn read_features(bytes: &[u8]) -> Result<WebPBitstreamFeatures, String> {
    // SAFETY: libwebp's feature struct is a plain C data record, and the
    // upstream wrapper crate initializes it the same way before WebPGetFeatures.
    let mut features = unsafe { std::mem::zeroed::<WebPBitstreamFeatures>() };
    // SAFETY: bytes.as_ptr() is valid for bytes.len() bytes, and libwebp writes
    // only to the initialized feature struct passed by mutable pointer.
    let status = unsafe { WebPGetFeatures(bytes.as_ptr(), bytes.len(), &mut features) };
    if status == VP8StatusCode::VP8_STATUS_OK {
        Ok(features)
    } else {
        Err(format!("libwebp failed to read WebP features: {status:?}"))
    }
}

/// `width` and `height` are the image's own unless `scaled`: libwebp would
/// run its rescaler even for an unchanged size.
fn decode_rgba(bytes: &[u8], width: u32, height: u32, scaled: bool) -> Result<Vec<u8>, String> {
    let output_size = decoded_byte_size(width, height)?;
    let mut rgba = vec![0u8; output_size];
    let mut config = WebPDecoderConfig::new()
        .map_err(|_| "libwebp failed to initialize decoder config".to_owned())?;

    config.output.colorspace = WEBP_CSP_MODE::MODE_RGBA;
    config.output.is_external_memory = 1;
    config.output.u.RGBA = WebPRGBABuffer {
        rgba: rgba.as_mut_ptr(),
        stride: i32::try_from(width.saturating_mul(4))
            .map_err(|_| "WebP output stride exceeds platform limits".to_owned())?,
        size: output_size,
    };
    config.options.use_scaling = i32::from(scaled);
    config.options.scaled_width =
        i32::try_from(width).map_err(|_| "WebP scaled width exceeds platform limits".to_owned())?;
    config.options.scaled_height = i32::try_from(height)
        .map_err(|_| "WebP scaled height exceeds platform limits".to_owned())?;

    // SAFETY: config points libwebp at the owned RGBA buffer above, whose size
    // and stride match the requested output dimensions; libwebp checks them
    // against the image before it writes.
    let status = unsafe { WebPDecode(bytes.as_ptr(), bytes.len(), &mut config) };
    if status == VP8StatusCode::VP8_STATUS_OK {
        Ok(rgba)
    } else {
        Err(format!("libwebp decode failed: {status:?}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worker::{prepare_image_with_options, DecodeOptions};
    use image::{DynamicImage, ImageFormat, Rgb, RgbImage};
    use std::io::Cursor;
    use suisuiview_state::state::{DecoderPreference, DecoderPreferences};

    #[test]
    fn scaled_libwebp_prepares_display_sized_page() {
        let bytes = encoded_webp(2304, 1536);
        let page = prepare_image_with_options(
            &bytes,
            1024,
            DecodeOptions {
                decoder_preferences: DecoderPreferences {
                    webp: DecoderPreference::LibWebp,
                    ..DecoderPreferences::default()
                },
                ..DecodeOptions::default()
            },
        )
        .unwrap();

        assert_eq!(page.decode_backend, DecodeBackend::LibWebpScaled);
        assert_eq!(page.original_width, 2304);
        assert_eq!(page.original_height, 1536);
        assert_eq!(page.display_width, 1024);
        assert_eq!(page.display_height, 683);
    }

    #[test]
    fn scaled_libwebp_defers_non_default_downscale_filter_to_full_path() {
        let bytes = encoded_webp(2304, 1536);
        let page = prepare_image_with_options(
            &bytes,
            1024,
            DecodeOptions {
                decoder_preferences: DecoderPreferences {
                    webp: DecoderPreference::LibWebp,
                    ..DecoderPreferences::default()
                },
                cpu_downscale_filter: suisuiview_state::state::CpuScaleFilter::Lanczos3,
                ..DecodeOptions::default()
            },
        )
        .unwrap();

        assert_eq!(page.decode_backend, DecodeBackend::LibWebp);
        assert_eq!(page.display_width, 1024);
        assert_eq!(page.display_height, 683);
    }

    #[test]
    fn scaled_libwebp_defers_when_fast_sampled_scaled_decode_is_disabled() {
        let bytes = encoded_webp(2304, 1536);
        let page = prepare_image_with_options(
            &bytes,
            1024,
            DecodeOptions {
                decoder_preferences: DecoderPreferences {
                    webp: DecoderPreference::LibWebp,
                    ..DecoderPreferences::default()
                },
                fast_sampled_scaled_decode: false,
                ..DecodeOptions::default()
            },
        )
        .unwrap();

        assert_eq!(page.decode_backend, DecodeBackend::LibWebp);
        assert_eq!(page.display_width, 1024);
        assert_eq!(page.display_height, 683);
    }

    #[test]
    fn unscaled_libwebp_pages_equal_the_full_decode() {
        for alpha in [255, 90] {
            let bytes = encoded_lossy_webp(301, 203, alpha);

            let page = prepare_image_with_scaled_libwebp(&bytes, 1024, DecodeOptions::default())
                .unwrap()
                .expect("a page below the target is decoded directly");

            let full = suisuiview_foundation::decoder_backend::decode_libwebp(&bytes).unwrap();
            assert_eq!(page.decode_backend, DecodeBackend::LibWebp);
            assert_eq!(page.image_size(), [301, 203]);
            assert_eq!(page.pixels.as_slice(), full.pixels);
            assert_eq!(full.pixels[3], alpha);
        }
    }

    fn encoded_lossy_webp(width: u32, height: u32, alpha: u8) -> Vec<u8> {
        let image = image::RgbaImage::from_fn(width, height, |x, y| {
            image::Rgba([(x * 3) as u8, (y * 5) as u8, (x + y) as u8, alpha])
        });
        let mut output = std::ptr::null_mut();
        // SAFETY: the buffer holds `height` rows of `width * 4` bytes; libwebp
        // allocates the output, which is copied before it is freed.
        unsafe {
            let size = libwebp_sys::WebPEncodeRGBA(
                image.as_ptr(),
                width as i32,
                height as i32,
                width as i32 * 4,
                80.0,
                &mut output,
            );
            assert_ne!(size, 0);
            let bytes = std::slice::from_raw_parts(output, size).to_vec();
            libwebp_sys::WebPFree(output.cast());
            bytes
        }
    }

    fn encoded_webp(width: u32, height: u32) -> Vec<u8> {
        let image = RgbImage::from_fn(width, height, |x, y| {
            Rgb([
                ((x * 3 + y) % 255) as u8,
                ((x + y * 5) % 255) as u8,
                ((x * 7 + y * 11) % 255) as u8,
            ])
        });
        let mut bytes = Vec::new();
        DynamicImage::ImageRgb8(image)
            .write_to(&mut Cursor::new(&mut bytes), ImageFormat::WebP)
            .unwrap();
        bytes
    }
}
