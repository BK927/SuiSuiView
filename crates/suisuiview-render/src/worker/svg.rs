use super::selection::prepare_decoded_rgba;
use super::{clamp_target_long_edge, DecodeBackend, DecodeOptions, PageError, PreparedPage};
use crate::codecs::svg as decoder_backend;

/// SVG pages render straight at the display target; the RGBA path only
/// resizes when the renderer's pixel cap kept the canvas smaller. Their own
/// size is the document's: with the canvas for it, 100 % changed at each render.
pub(super) fn prepare_svg(
    bytes: &[u8],
    target_long_edge: u32,
    options: DecodeOptions,
) -> Result<PreparedPage, PageError> {
    let target_long_edge = clamp_target_long_edge(target_long_edge);
    let (decoded, [width, height]) = decoder_backend::decode_svg(bytes, target_long_edge)?;
    let mut page = prepare_decoded_rgba(
        decoded,
        target_long_edge,
        options,
        DecodeBackend::Resvg,
        bytes.len(),
    )?;
    page.original_width = width;
    page.original_height = height;
    Ok(page)
}

#[cfg(test)]
mod tests {
    use crate::worker::{
        prepare_image, prepare_image_with_options, DecodeBackend, DecodeOptions, DecodeStrategy,
    };

    const DRAWING: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" width="300" height="100"><rect width="300" height="100" fill="#123456"/></svg>"##;

    #[test]
    fn svg_pages_render_at_the_requested_target() {
        for (target, height) in [(1500, 500), (3000, 1000)] {
            let page = prepare_image(DRAWING, target).unwrap();
            assert_eq!(page.decode_backend, DecodeBackend::Resvg);
            assert_eq!(page.image_size(), [target as usize, height]);
            // Whatever it is rendered at, its own size stays.
            assert_eq!((page.original_width, page.original_height), (300, 100));
            assert_eq!(&page.pixels.as_slice()[..4], &[0x12, 0x34, 0x56, 255]);
        }

        // An icon still fills the window, in its own proportions.
        let icon = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1 0.5"><rect width="1" height="1"/></svg>"##;
        let page = prepare_image(icon, 1500).unwrap();
        assert_eq!((page.original_width, page.original_height), (256, 128));
    }

    #[test]
    fn svg_skips_the_image_crate_in_every_mode() {
        let page = prepare_image_with_options(
            DRAWING,
            1024,
            DecodeOptions {
                strategy: DecodeStrategy::ImageCrate,
                apply_embedded_icc: true,
                apply_exif_orientation: true,
                ..DecodeOptions::default()
            },
        )
        .unwrap();
        assert_eq!(page.decode_backend, DecodeBackend::Resvg);
        assert!(page.notice.is_none());
    }
}
