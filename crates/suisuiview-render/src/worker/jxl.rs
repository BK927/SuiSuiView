use super::metadata::apply_exif_orientation_to_page;
use super::selection::prepare_decoded_rgba;
use super::{DecodeBackend, DecodeOptions, PageError, PageNotice, PreparedPage};
use crate::codecs::jxl as decoder_backend;
use image::metadata::Orientation;

/// JPEG XL pages: jxl-oxide decodes full size, the shared RGBA path resizes.
/// Orientation comes from the codestream header (JPEG XL ignores Exif
/// orientation) and follows the EXIF orientation setting.
pub(super) fn prepare_jxl(
    bytes: &[u8],
    target_long_edge: u32,
    options: DecodeOptions,
) -> Result<PreparedPage, PageError> {
    let (decoded, icc_error) = match decoder_backend::decode_jxl(bytes, options.apply_embedded_icc)
    {
        Ok(decoded) => (decoded, None),
        // Like other formats, a failed conversion shows the page unconverted.
        Err(error) if options.apply_embedded_icc => match decoder_backend::decode_jxl(bytes, false)
        {
            Ok(decoded) => (decoded, Some(error)),
            Err(_) => return Err(error.into()),
        },
        Err(error) => return Err(error.into()),
    };
    let orientation = decoded.orientation;
    let mut page = prepare_decoded_rgba(
        decoded.rgba,
        target_long_edge,
        options,
        DecodeBackend::JxlOxide,
        bytes.len(),
    )?;
    if let Some(error) = icc_error {
        page.notice = Some(PageNotice::IccProfileNotApplied { error });
    }
    if !options.apply_exif_orientation {
        if let Some(undo) = inverse_orientation(orientation) {
            page = apply_exif_orientation_to_page(page, undo);
        }
    }
    Ok(page)
}

/// The transform that undoes orientation `value` (EXIF numbering).
fn inverse_orientation(value: u32) -> Option<Orientation> {
    let orientation = Orientation::from_exif(u8::try_from(value).ok()?)?;
    Some(match orientation {
        Orientation::NoTransforms => return None,
        Orientation::Rotate90 => Orientation::Rotate270,
        Orientation::Rotate270 => Orientation::Rotate90,
        // Flips, 180 degrees and the two diagonal mirrors are their own inverse.
        other => other,
    })
}

#[cfg(test)]
mod fixture_tests;

#[cfg(test)]
mod tests {
    use super::inverse_orientation;
    use crate::codecs::jxl::JXL_240X135;
    use crate::worker::{
        prepare_image, prepare_image_with_options, DecodeBackend, DecodeOptions, DecodeStrategy,
    };
    use image::metadata::Orientation;

    #[test]
    fn jpeg_xl_pages_prepare_through_jxl_oxide() {
        let page = prepare_image(&JXL_240X135, 1024).unwrap();
        assert_eq!(page.decode_backend, DecodeBackend::JxlOxide);
        assert_eq!((page.original_width, page.original_height), (240, 135));
        assert_eq!((page.display_width, page.display_height), (240, 135));
        assert!(page.notice.is_none());
    }

    #[test]
    fn jpeg_xl_skips_the_image_crate_metadata_probe_in_every_mode() {
        let page = prepare_image_with_options(
            &JXL_240X135,
            1024,
            DecodeOptions {
                strategy: DecodeStrategy::ImageCrate,
                apply_embedded_icc: true,
                apply_exif_orientation: false,
                allow_display_upscale: true,
                ..DecodeOptions::default()
            },
        )
        .unwrap();
        assert_eq!(page.decode_backend, DecodeBackend::JxlOxide);
        assert!(page.notice.is_none());
        assert_eq!((page.display_width, page.display_height), (1024, 576));
    }

    #[test]
    fn inverse_orientation_undoes_every_jpeg_xl_orientation() {
        assert_eq!(inverse_orientation(1), None);
        assert_eq!(inverse_orientation(0), None);
        assert_eq!(inverse_orientation(9), None);
        assert_eq!(inverse_orientation(6), Some(Orientation::Rotate270));
        assert_eq!(inverse_orientation(8), Some(Orientation::Rotate90));
        for value in [2, 3, 4, 5, 7] {
            assert_eq!(
                inverse_orientation(value),
                Orientation::from_exif(value as u8)
            );
        }
    }
}
