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
    let page = prepare(PREVIEW_TARGET_LONG_EDGE.max(long_edge as u32))?;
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

/// `image` as a few soft patches of colour, for the ground behind it. The
/// graphics card blends between them, so a few pixels are enough.
pub(in crate::app) fn soften(image: &ColorImage) -> ColorImage {
    const SIDE: usize = 18;
    let [width, height] = image.size;
    if width == 0 || height == 0 {
        return ColorImage::filled([1, 1], egui::Color32::TRANSPARENT);
    }
    // Each patch is the average of an area twice its size.
    let span = |at: usize, sides: usize| {
        let center = (at as f32 + 0.5) / SIDE as f32 * sides as f32;
        let reach = sides as f32 / SIDE as f32 * 1.5;
        let start = (center - reach).max(0.0) as usize;
        let end = ((center + reach).ceil() as usize).clamp(start + 1, sides.max(start + 1));
        start.min(sides - 1)..end
    };
    let mut pixels = Vec::with_capacity(SIDE * SIDE);
    for y in 0..SIDE {
        for x in 0..SIDE {
            let (mut sum, mut count) = ([0_u32; 3], 0_u32);
            for row in span(y, height) {
                for column in span(x, width) {
                    let pixel = image.pixels[row * width + column];
                    for (sum, part) in sum.iter_mut().zip([pixel.r(), pixel.g(), pixel.b()]) {
                        *sum += u32::from(part);
                    }
                    count += 1;
                }
            }
            let [red, green, blue] = sum.map(|sum| (sum / count.max(1)) as u8);
            pixels.push(egui::Color32::from_rgb(red, green, blue));
        }
    }
    ColorImage::new([SIDE, SIDE], pixels)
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
    fn a_softened_picture_keeps_its_colours_where_they_were() {
        let red_left = |x: usize| if x < 40 { [200, 0, 0] } else { [0, 0, 200] };
        let pixels = (0..80 * 120)
            .map(|at| red_left(at % 80))
            .map(|[red, green, blue]| egui::Color32::from_rgb(red, green, blue))
            .collect();
        let soft = soften(&ColorImage::new([80, 120], pixels));
        let [width, _] = soft.size;
        assert_eq!(soft.pixels[0], egui::Color32::from_rgb(200, 0, 0));
        assert_eq!(soft.pixels[width - 1], egui::Color32::from_rgb(0, 0, 200));
        for size in [[1, 1], [3, 500], [0, 4]] {
            let pixels = vec![egui::Color32::WHITE; size[0] * size[1]];
            soften(&ColorImage::new(size, pixels));
        }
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
