//! Prepare-time display-only auto-crop node.
//!
//! Trims uniform white, yellowed-paper, or black scan margins from a prepared
//! page while leaving original files untouched. Runs inside
//! [`super::prepare_image_with_options`] when `DecodeOptions::auto_crop_margins`
//! is enabled, so the result is keyed and cached alongside the prepared page
//! and automatically feeds WGPU/Glow rendering, spreads, and vertical strip
//! layout without display-time shader special cases.

use super::{PagePixels, PreparedPage};
use std::sync::Arc;

const MIN_CROP_SOURCE_SIDE: usize = 32;
/// Maximum allowed luma difference from an edge's border color to count as margin.
const BORDER_LUMA_TOLERANCE: u8 = 18;
/// Maximum RGB channel spread (`max - min`) for a pixel to count as neutral paper/border.
/// Prevents cropping saturated full-bleed backgrounds (sky, colored title cards).
const BORDER_MAX_CHROMA: u8 = 36;
/// Neutral light/yellowed scan paper floor.
const LIGHT_MARGIN_MIN_LUMA: u8 = 195;
/// Dark scanner border ceiling.
const DARK_MARGIN_MAX_LUMA: u8 = 32;
/// Minimum alpha required for an RGBA pixel to qualify as an opaque paper or
/// scanner margin; transparent/semi-transparent pixels are treated as artwork.
const OPAQUE_MARGIN_MIN_ALPHA: u8 = 250;
/// Minimum fraction of sampled edge pixels that must match the border color.
const EDGE_UNIFORM_MIN_PERCENT: usize = 88;
/// At most 40% of either axis may be trimmed from a single side.
const MAX_SINGLE_EDGE_TRIM_PERCENT: usize = 40;
/// Remaining content box must keep at least 45% of original width and height.
const MIN_REMAINING_AXIS_PERCENT: usize = 45;
/// Skip negligible trims below 1% on both axes to avoid unnecessary pixel copies.
const MIN_SAVINGS_PERCENT: usize = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CropRect {
    pub left: usize,
    pub top: usize,
    pub width: usize,
    pub height: usize,
}

/// Detect display-only margin bounds on a prepared pixel buffer.
/// Returns `None` when no meaningful uniform paper/scanner margin is present.
pub fn detect_auto_crop_rect(
    pixels: &PagePixels,
    width: usize,
    height: usize,
) -> Option<CropRect> {
    if width < MIN_CROP_SOURCE_SIDE || height < MIN_CROP_SOURCE_SIDE {
        return None;
    }
    let stride_x = if width > 1024 { 2 } else { 1 };
    let stride_y = if height > 1024 { 2 } else { 1 };

    let top_ref = uniform_row_border_luma(pixels, width, height, 0, stride_x);
    let bottom_ref = uniform_row_border_luma(pixels, width, height, height - 1, stride_x);
    let left_ref = uniform_col_border_luma(pixels, width, height, 0, stride_y);
    let right_ref = uniform_col_border_luma(pixels, width, height, width - 1, stride_y);

    if top_ref.is_none() && bottom_ref.is_none() && left_ref.is_none() && right_ref.is_none() {
        return None;
    }

    let max_trim_x = (width * MAX_SINGLE_EDGE_TRIM_PERCENT) / 100;
    let max_trim_y = (height * MAX_SINGLE_EDGE_TRIM_PERCENT) / 100;

    let raw_top = top_ref
        .map(|ref_luma| scan_top_margin(pixels, width, height, ref_luma, max_trim_y, stride_x))
        .unwrap_or(0);
    let raw_bottom = bottom_ref
        .map(|ref_luma| scan_bottom_margin(pixels, width, height, ref_luma, max_trim_y, stride_x))
        .unwrap_or(height);
    let raw_left = left_ref
        .map(|ref_luma| scan_left_margin(pixels, width, height, ref_luma, max_trim_x, stride_y))
        .unwrap_or(0);
    let raw_right = right_ref
        .map(|ref_luma| scan_right_margin(pixels, width, height, ref_luma, max_trim_x, stride_y))
        .unwrap_or(width);

    if raw_left >= raw_right || raw_top >= raw_bottom {
        return None;
    }

    // Keep a small breathing margin around detected ink so panel frames and
    // near-edge speech bubbles are never clipped.
    let pad_x = (width / 300).max(2);
    let pad_y = (height / 300).max(2);
    let left = raw_left.saturating_sub(pad_x);
    let top = raw_top.saturating_sub(pad_y);
    let right = raw_right.saturating_add(pad_x).min(width);
    let bottom = raw_bottom.saturating_add(pad_y).min(height);

    let crop_w = right.saturating_sub(left);
    let crop_h = bottom.saturating_sub(top);
    if crop_w * 100 < width * MIN_REMAINING_AXIS_PERCENT
        || crop_h * 100 < height * MIN_REMAINING_AXIS_PERCENT
    {
        return None;
    }

    let trimmed_x = width.saturating_sub(crop_w);
    let trimmed_y = height.saturating_sub(crop_h);
    let meaningful_x = trimmed_x >= 4 && trimmed_x * 100 >= width * MIN_SAVINGS_PERCENT;
    let meaningful_y = trimmed_y >= 4 && trimmed_y * 100 >= height * MIN_SAVINGS_PERCENT;
    if !meaningful_x && !meaningful_y {
        return None;
    }

    Some(CropRect {
        left,
        top,
        width: crop_w,
        height: crop_h,
    })
}

/// Apply display-only auto-crop to `page` when uniform scan margins are found.
/// Returns `page` unchanged when no safe crop applies.
pub fn apply_auto_crop_to_page(mut page: PreparedPage) -> PreparedPage {
    let Some(rect) = detect_auto_crop_rect(&page.pixels, page.display_width, page.display_height)
    else {
        return page;
    };
    let Some(cropped_pixels) =
        crop_page_pixels(&page.pixels, page.display_width, page.display_height, rect)
    else {
        return page;
    };
    let old_w = page.display_width.max(1);
    let old_h = page.display_height.max(1);
    page.original_width = ((page.original_width as u64 * rect.width as u64 + (old_w as u64 / 2))
        / old_w as u64)
        .max(1) as usize;
    page.original_height = ((page.original_height as u64 * rect.height as u64 + (old_h as u64 / 2))
        / old_h as u64)
        .max(1) as usize;
    page.display_width = rect.width;
    page.display_height = rect.height;
    page.byte_size = cropped_pixels.byte_len();
    page.pixels = cropped_pixels;
    page
}

fn crop_page_pixels(
    pixels: &PagePixels,
    width: usize,
    height: usize,
    rect: CropRect,
) -> Option<PagePixels> {
    if rect.left + rect.width > width || rect.top + rect.height > height {
        return None;
    }
    let bpp = pixels.bytes_per_pixel();
    let src = pixels.as_slice();
    let src_stride = width.checked_mul(bpp)?;
    let dst_stride = rect.width.checked_mul(bpp)?;
    let mut dst = Vec::with_capacity(dst_stride.checked_mul(rect.height)?);
    for y in rect.top..(rect.top + rect.height) {
        let row_start = y * src_stride + rect.left * bpp;
        let row_end = row_start + dst_stride;
        dst.extend_from_slice(src.get(row_start..row_end)?);
    }
    let arc = Arc::new(dst);
    Some(match pixels {
        PagePixels::Rgba(_) => PagePixels::Rgba(arc),
        PagePixels::Luma(_) => PagePixels::Luma(arc),
    })
}

#[inline]
fn pixel_margin_sample(
    pixels: &PagePixels,
    width: usize,
    x: usize,
    y: usize,
) -> Option<(u8, u8)> {
    match pixels {
        PagePixels::Luma(data) => Some((data[y * width + x], 0)),
        PagePixels::Rgba(data) => {
            let offset = (y * width + x) * 4;
            if data[offset + 3] < OPAQUE_MARGIN_MIN_ALPHA {
                return None;
            }
            let r = data[offset];
            let g = data[offset + 1];
            let b = data[offset + 2];
            let max_c = r.max(g).max(b);
            let min_c = r.min(g).min(b);
            let luma = ((u16::from(r) * 77 + u16::from(g) * 150 + u16::from(b) * 29) >> 8) as u8;
            Some((luma, max_c - min_c))
        }
    }
}

#[inline]
fn is_margin_pixel(luma: u8, chroma: u8, ref_luma: u8) -> bool {
    chroma <= BORDER_MAX_CHROMA && luma.abs_diff(ref_luma) <= BORDER_LUMA_TOLERANCE
}

fn uniform_row_border_luma(
    pixels: &PagePixels,
    width: usize,
    height: usize,
    edge_y: usize,
    stride_x: usize,
) -> Option<u8> {
    let second_y = if edge_y == 0 {
        1.min(height - 1)
    } else {
        edge_y.saturating_sub(1)
    };
    let mut samples = Vec::with_capacity((width / stride_x + 1) * 2);
    let mut neutral_count = 0usize;
    let mut total_count = 0usize;
    for y in [edge_y, second_y] {
        let mut x = 0;
        while x < width {
            total_count += 1;
            if let Some((luma, chroma)) = pixel_margin_sample(pixels, width, x, y) {
                if chroma <= BORDER_MAX_CHROMA {
                    neutral_count += 1;
                    samples.push(luma);
                }
            }
            x += stride_x;
        }
    }
    resolve_border_luma(&mut samples, neutral_count, total_count)
}

fn uniform_col_border_luma(
    pixels: &PagePixels,
    width: usize,
    height: usize,
    edge_x: usize,
    stride_y: usize,
) -> Option<u8> {
    let second_x = if edge_x == 0 {
        1.min(width - 1)
    } else {
        edge_x.saturating_sub(1)
    };
    let mut samples = Vec::with_capacity((height / stride_y + 1) * 2);
    let mut neutral_count = 0usize;
    let mut total_count = 0usize;
    for x in [edge_x, second_x] {
        let mut y = 0;
        while y < height {
            total_count += 1;
            if let Some((luma, chroma)) = pixel_margin_sample(pixels, width, x, y) {
                if chroma <= BORDER_MAX_CHROMA {
                    neutral_count += 1;
                    samples.push(luma);
                }
            }
            y += stride_y;
        }
    }
    resolve_border_luma(&mut samples, neutral_count, total_count)
}

fn resolve_border_luma(
    samples: &mut [u8],
    neutral_count: usize,
    total_count: usize,
) -> Option<u8> {
    if total_count == 0 || neutral_count * 100 < total_count * EDGE_UNIFORM_MIN_PERCENT {
        return None;
    }
    samples.sort_unstable();
    let median = samples[samples.len() / 2];
    if !(median >= LIGHT_MARGIN_MIN_LUMA || median <= DARK_MARGIN_MAX_LUMA) {
        return None;
    }
    let matching = samples
        .iter()
        .filter(|&&luma| luma.abs_diff(median) <= BORDER_LUMA_TOLERANCE)
        .count();
    if matching * 100 < total_count * EDGE_UNIFORM_MIN_PERCENT {
        return None;
    }
    Some(median)
}

fn row_is_margin(
    pixels: &PagePixels,
    width: usize,
    y: usize,
    ref_luma: u8,
    stride_x: usize,
) -> bool {
    let sampled = width.div_ceil(stride_x);
    let max_non_margin = (sampled * 8 / 1000).max(2);
    let mut non_margin = 0usize;
    let mut x = 0;
    while x < width {
        let is_margin = pixel_margin_sample(pixels, width, x, y)
            .is_some_and(|(luma, chroma)| is_margin_pixel(luma, chroma, ref_luma));
        if !is_margin {
            non_margin += 1;
            if non_margin > max_non_margin {
                return false;
            }
        }
        x += stride_x;
    }
    true
}

fn col_is_margin(
    pixels: &PagePixels,
    width: usize,
    height: usize,
    x: usize,
    ref_luma: u8,
    stride_y: usize,
) -> bool {
    let sampled = height.div_ceil(stride_y);
    let max_non_margin = (sampled * 8 / 1000).max(2);
    let mut non_margin = 0usize;
    let mut y = 0;
    while y < height {
        let is_margin = pixel_margin_sample(pixels, width, x, y)
            .is_some_and(|(luma, chroma)| is_margin_pixel(luma, chroma, ref_luma));
        if !is_margin {
            non_margin += 1;
            if non_margin > max_non_margin {
                return false;
            }
        }
        y += stride_y;
    }
    true
}

fn scan_top_margin(
    pixels: &PagePixels,
    width: usize,
    height: usize,
    ref_luma: u8,
    max_trim: usize,
    stride_x: usize,
) -> usize {
    let limit = max_trim.min(height);
    let mut y = 0;
    while y < limit && row_is_margin(pixels, width, y, ref_luma, stride_x) {
        y += 1;
    }
    y
}

fn scan_bottom_margin(
    pixels: &PagePixels,
    width: usize,
    height: usize,
    ref_luma: u8,
    max_trim: usize,
    stride_x: usize,
) -> usize {
    let min_y = height.saturating_sub(max_trim);
    let mut y = height;
    while y > min_y && row_is_margin(pixels, width, y - 1, ref_luma, stride_x) {
        y -= 1;
    }
    y
}

fn scan_left_margin(
    pixels: &PagePixels,
    width: usize,
    height: usize,
    ref_luma: u8,
    max_trim: usize,
    stride_y: usize,
) -> usize {
    let limit = max_trim.min(width);
    let mut x = 0;
    while x < limit && col_is_margin(pixels, width, height, x, ref_luma, stride_y) {
        x += 1;
    }
    x
}

fn scan_right_margin(
    pixels: &PagePixels,
    width: usize,
    height: usize,
    ref_luma: u8,
    max_trim: usize,
    stride_y: usize,
) -> usize {
    let min_x = width.saturating_sub(max_trim);
    let mut x = width;
    while x > min_x && col_is_margin(pixels, width, height, x - 1, ref_luma, stride_y) {
        x -= 1;
    }
    x
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worker::{prepare_image_with_options, DecodeOptions};

    fn make_rgba_page(
        width: usize,
        height: usize,
        bg: [u8; 4],
        content: (usize, usize, usize, usize),
        fg: [u8; 4],
    ) -> PagePixels {
        let mut raw = vec![0u8; width * height * 4];
        for y in 0..height {
            for x in 0..width {
                let inside =
                    x >= content.0 && x < content.2 && y >= content.1 && y < content.3;
                let color = if inside { fg } else { bg };
                let offset = (y * width + x) * 4;
                raw[offset..offset + 4].copy_from_slice(&color);
            }
        }
        PagePixels::Rgba(Arc::new(raw))
    }

    #[test]
    fn crops_white_and_yellowed_scan_margins_with_padding() {
        for bg in [[255, 255, 255, 255], [232, 224, 205, 255]] {
            let pixels = make_rgba_page(400, 600, bg, (60, 80, 340, 520), [20, 20, 20, 255]);
            let rect = detect_auto_crop_rect(&pixels, 400, 600).expect("should detect margins");
            assert!(rect.left <= 60 && rect.left >= 55);
            assert!(rect.top <= 80 && rect.top >= 75);
            assert!(rect.left + rect.width >= 340 && rect.left + rect.width <= 345);
            assert!(rect.top + rect.height >= 520 && rect.top + rect.height <= 525);
        }
    }

    #[test]
    fn crops_black_scanner_borders_and_ignores_isolated_dust() {
        let mut raw = vec![10u8; 400 * 600]; // Luma dark border
        for y in 70..530 {
            for x in 50..350 {
                raw[y * 400 + x] = 220;
            }
        }
        // Single bright dust speck in the top margin must not prevent cropping.
        raw[10 * 400 + 200] = 250;
        let pixels = PagePixels::Luma(Arc::new(raw));
        let rect = detect_auto_crop_rect(&pixels, 400, 600).expect("should crop black border");
        assert!(rect.left >= 45 && rect.left <= 50);
        assert!(rect.top >= 65 && rect.top <= 70);
    }

    #[test]
    fn ignores_saturated_full_bleed_backgrounds_and_tiny_sparse_title_pages() {
        // Saturated cyan sky background around art: never crop.
        let sky = make_rgba_page(
            400,
            600,
            [110, 205, 250, 255],
            (60, 80, 340, 520),
            [20, 20, 20, 255],
        );
        assert_eq!(detect_auto_crop_rect(&sky, 400, 600), None);

        // Sparse chapter title occupying only 20% of page width/height: never over-crop.
        let sparse = make_rgba_page(
            400,
            600,
            [255, 255, 255, 255],
            (170, 260, 230, 320),
            [20, 20, 20, 255],
        );
        assert_eq!(detect_auto_crop_rect(&sparse, 400, 600), None);
    }

    #[test]
    fn prepare_image_applies_auto_crop_only_when_enabled() {
        use image::{codecs::png::PngEncoder, ColorType, ImageEncoder};

        let pixels = make_rgba_page(
            300,
            400,
            [252, 250, 245, 255],
            (45, 50, 255, 350),
            [15, 15, 15, 255],
        );
        let mut png = Vec::new();
        PngEncoder::new(&mut png)
            .write_image(pixels.as_slice(), 300, 400, ColorType::Rgba8.into())
            .unwrap();

        let off_opts = DecodeOptions::default();
        let on_opts = DecodeOptions {
            auto_crop_margins: true,
            ..DecodeOptions::default()
        };
        assert_ne!(off_opts.cache_token(), on_opts.cache_token());

        let uncropped = prepare_image_with_options(&png, 1024, off_opts).unwrap();
        assert_eq!((uncropped.display_width, uncropped.display_height), (300, 400));

        let cropped = prepare_image_with_options(&png, 1024, on_opts).unwrap();
        assert!(cropped.display_width < 230);
        assert!(cropped.display_height < 320);
        assert!(cropped.original_width < 230);
        assert!(cropped.original_height < 320);
    }

    #[test]
    fn ignores_transparent_borders_and_stops_before_translucent_artwork() {
        // Transparent (0, 0, 0, 0) border around opaque black lineart must never
        // be mistaken for a black scanner margin.
        let dark_transparent = make_rgba_page(
            400,
            600,
            [0, 0, 0, 0],
            (60, 80, 340, 520),
            [8, 8, 8, 255],
        );
        assert_eq!(detect_auto_crop_rect(&dark_transparent, 400, 600), None);

        // Transparent white border must also be left untouched.
        let white_transparent = make_rgba_page(
            400,
            600,
            [255, 255, 255, 0],
            (60, 80, 340, 520),
            [40, 40, 40, 255],
        );
        assert_eq!(detect_auto_crop_rect(&white_transparent, 400, 600), None);

        // Opaque white scan margin around a semi-transparent pale glow must
        // stop before cropping into the translucent region.
        let translucent_fg = make_rgba_page(
            400,
            600,
            [252, 252, 252, 255],
            (60, 80, 340, 520),
            [250, 250, 250, 128],
        );
        let rect = detect_auto_crop_rect(&translucent_fg, 400, 600)
            .expect("opaque border around translucent artwork should still crop");
        assert!(rect.left <= 60 && rect.left >= 55);
        assert!(rect.top <= 80 && rect.top >= 75);
        assert!(rect.left + rect.width >= 340 && rect.left + rect.width <= 345);
        assert!(rect.top + rect.height >= 520 && rect.top + rect.height <= 525);
    }
}
