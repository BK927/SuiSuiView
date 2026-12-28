use super::metadata::apply_embedded_icc_to_rgba;
use super::{
    clamp_target_long_edge, display_dimensions_with_upscale, image_reader, prepared_page_from_luma,
    prepared_page_from_rgba, reject_oversized_original, resize_luma, resize_rgba, DecodeBackend,
    DecodeOptions, PageError, PageNotice, PreparedPage,
};
use image::DynamicImage;

pub(super) fn prepare_image_with_image_crate(
    bytes: &[u8],
    target_long_edge: u32,
    options: DecodeOptions,
) -> Result<PreparedPage, PageError> {
    prepare_image_with_image_crate_and_icc(
        bytes,
        target_long_edge,
        options,
        options.allow_display_upscale,
        None,
    )
}

pub(super) fn prepare_image_with_image_crate_and_icc(
    bytes: &[u8],
    target_long_edge: u32,
    options: DecodeOptions,
    allow_display_upscale: bool,
    icc_profile: Option<&[u8]>,
) -> Result<PreparedPage, PageError> {
    let target_long_edge = clamp_target_long_edge(target_long_edge);
    let reader = image_reader(bytes)?;
    if reader.format().is_none() {
        return Err(PageError::UnknownFormat);
    }
    let (width, height) = reader
        .into_dimensions()
        .map_err(|error| error.to_string())?;
    reject_oversized_original(width, height)?;

    let image = image_reader(bytes)?
        .decode()
        .map_err(|error| error.to_string())?;
    let (display_width, display_height) =
        display_dimensions_with_upscale(width, height, target_long_edge, allow_display_upscale)?;
    let resize_filter = options.scale_filter_for(width, height, display_width, display_height);

    // Retain grayscale (Luma8) images as 1 byte/px, but only when no ICC transform applies: the
    // lcms path below operates on RGBA and would otherwise be skipped, changing the pixels for
    // color-managed gray images. Resizing goes through `resize_luma`, which mirrors the RGBA fast
    // resizer so the on-screen result is unchanged.
    if icc_profile.is_none() {
        if let DynamicImage::ImageLuma8(luma) = &image {
            let display = if display_width == width && display_height == height {
                luma.clone()
            } else {
                resize_luma(luma, display_width, display_height, resize_filter)
            };
            return prepared_page_from_luma(
                display.into_raw(),
                width,
                height,
                display_width,
                display_height,
                target_long_edge,
                DecodeBackend::ImageCrate,
            );
        }
    }

    let display_rgba = if display_width == width && display_height == height {
        image.into_rgba8()
    } else {
        let rgba = image.into_rgba8();
        resize_rgba(&rgba, display_width, display_height, resize_filter)
    };
    let mut raw = display_rgba.into_raw();
    let mut notice = None;
    if let Some(profile) = icc_profile {
        if let Err(error) = apply_embedded_icc_to_rgba(&mut raw, profile) {
            notice = Some(PageNotice::IccProfileNotApplied { error });
        }
    }

    let mut page = prepared_page_from_rgba(
        raw,
        width,
        height,
        display_width,
        display_height,
        target_long_edge,
        DecodeBackend::ImageCrate,
    )?;
    page.notice = notice;
    Ok(page)
}

#[cfg(test)]
mod tests {
    use crate::worker::{prepare_image, DecodeBackend, PageError};
    use image::{
        codecs::tga::TgaEncoder, DynamicImage, ImageFormat, Rgb, RgbImage, Rgba, RgbaImage,
    };
    use std::io::Cursor;

    #[test]
    fn a_shrunk_transparent_edge_keeps_its_colour() {
        // White on fully transparent black. Averaging the colours without
        // their alpha would leave a gray rim around the white.
        let image = RgbaImage::from_fn(2301, 1500, |x, _| {
            if x < 1150 {
                Rgba([255, 255, 255, 255])
            } else {
                Rgba([0, 0, 0, 0])
            }
        });
        let mut tiff = Cursor::new(Vec::new());
        DynamicImage::ImageRgba8(image)
            .write_to(&mut tiff, ImageFormat::Tiff)
            .unwrap();

        let page = prepare_image(tiff.get_ref(), 1024).unwrap();

        assert_eq!(page.decode_backend, DecodeBackend::ImageCrate);
        assert_eq!(page.display_width, 1024);
        let edge: Vec<_> = page
            .pixels
            .as_slice()
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|pixel| (17..240).contains(&pixel[3]))
            .collect();
        assert!(!edge.is_empty(), "the edge should be partly transparent");
        for pixel in edge {
            assert!(pixel[..3].iter().all(|&value| value >= 245), "{pixel:?}");
        }
    }

    #[test]
    fn tga_pages_open_although_the_format_has_no_signature() {
        let image = RgbImage::from_fn(40, 30, |x, _| {
            if x < 20 {
                Rgb([200, 100, 50])
            } else {
                Rgb([10, 20, 30])
            }
        });
        let mut rle = Vec::new();
        image.write_with_encoder(TgaEncoder::new(&mut rle)).unwrap();
        let mut raw = Vec::new();
        image
            .write_with_encoder(TgaEncoder::new(&mut raw).disable_rle())
            .unwrap();
        assert_ne!(rle, raw);

        for tga in [rle, raw] {
            let page = prepare_image(&tga, 1024).unwrap();
            assert_eq!((page.original_width, page.original_height), (40, 30));
            assert_eq!(page.pixels.as_slice()[..4], [200, 100, 50, 255]);
        }
    }

    #[test]
    fn a_jpeg_without_its_signature_is_not_taken_for_a_tga() {
        let mut jpeg = Cursor::new(Vec::new());
        RgbImage::new(16, 16)
            .write_to(&mut jpeg, ImageFormat::Jpeg)
            .unwrap();
        let mut jpeg = jpeg.into_inner();
        jpeg[..3].fill(0);
        assert!(matches!(
            prepare_image(&jpeg, 1024),
            Err(PageError::UnknownFormat)
        ));
    }
}
