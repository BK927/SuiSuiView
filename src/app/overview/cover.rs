//! Decoding the picture of a cover, for the books of a folder and the book
//! lists of plugins.

use super::card::PICTURE_RATIO;
use crate::core::state::CpuScaleFilter;
use crate::core::worker::{
    color_image_within_texture_limit, prepare_image_with_options, DecodeOptions,
    PREVIEW_TARGET_LONG_EDGE,
};
use egui::ColorImage;

/// A picture this much taller than a cover is a strip.
const STRIP: f32 = 1.3;
/// No strip is decoded longer than this for its cover.
const MAX_STRIP_EDGE: f32 = 16_384.0;

/// Decodes a cover with sides of at most `long_edge`. A cover shows only the
/// top of a long strip, so that part is kept in detail: reduced as a whole, a
/// webtoon chapter would be a few pixels wide.
pub(in crate::app) fn decode_cover(
    bytes: &[u8],
    long_edge: usize,
    decode: DecodeOptions,
) -> Result<ColorImage, String> {
    let prepare = |target: u32| {
        prepare_image_with_options(bytes, target, decode).map_err(|error| error.to_string())
    };
    let page = prepare(PREVIEW_TARGET_LONG_EDGE)?;
    let ratio = page.display_height as f32 / page.display_width.max(1) as f32;
    if ratio <= PICTURE_RATIO * STRIP {
        return Ok(color_image_within_texture_limit(
            &page.pixels,
            [page.display_width, page.display_height],
            long_edge,
            CpuScaleFilter::Hamming,
        ));
    }
    let width = long_edge as f32 / PICTURE_RATIO;
    let target = (width * ratio).ceil().min(MAX_STRIP_EDGE) as u32;
    let mut top = prepare(target)?.color_image();
    let [width, height] = top.size;
    let rows = ((width as f32 * PICTURE_RATIO).round() as usize).clamp(1, height.max(1));
    top.pixels.truncate(width * rows);
    Ok(ColorImage::new([width, rows], top.pixels))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(width: u32, height: u32, color: impl Fn(u32, u32) -> [u8; 3]) -> Vec<u8> {
        let image = image::RgbImage::from_fn(width, height, |x, y| image::Rgb(color(x, y)));
        let mut bytes = std::io::Cursor::new(Vec::new());
        image.write_to(&mut bytes, image::ImageFormat::Png).unwrap();
        bytes.into_inner()
    }

    #[test]
    fn the_cover_of_a_strip_is_its_top_in_detail() {
        let strip = png(
            400,
            6000,
            |_, y| if y < 560 { [250, 0, 0] } else { [0, 0, 250] },
        );
        let cover = decode_cover(&strip, 320, DecodeOptions::default()).unwrap();
        let [width, height] = cover.size;
        assert!((220..=226).contains(&width), "{width} wide");
        assert_eq!(height, (width as f32 * PICTURE_RATIO).round() as usize);
        // Only the red top; a resampled edge may touch the last row.
        let shown = &cover.pixels[..width * (height - 8)];
        assert!(shown.iter().all(|pixel| pixel.r() > 200 && pixel.b() < 50));
    }

    #[test]
    fn other_covers_are_whole_and_never_enlarged() {
        let size = |width, height| {
            let bytes = png(width, height, |_, _| [90, 90, 90]);
            decode_cover(&bytes, 320, DecodeOptions::default())
                .unwrap()
                .size
        };
        assert_eq!(size(700, 1000), [224, 320]);
        assert_eq!(size(1000, 500), [320, 160]);
        assert_eq!(size(40, 60), [40, 60]);
        assert_eq!(size(40, 600), [40, 57]);
    }
}
