use crate::i18n::I18n;
use egui::{Color32, ColorImage, Vec2};
use serde::{Deserialize, Serialize};
mod adjustments;
pub use adjustments::{SavedViewAdjustments, ScanAdjustmentPreset, ToneControls};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct ViewTransform {
    pub rotation_quadrants: u8,
    pub flip_horizontal: bool,
    pub flip_vertical: bool,
}

impl ViewTransform {
    pub fn rotated_cw(self) -> Self {
        Self {
            rotation_quadrants: (self.rotation_quadrants + 1) % 4,
            ..self
        }
    }

    pub fn rotated_ccw(self) -> Self {
        Self {
            rotation_quadrants: (self.rotation_quadrants + 3) % 4,
            ..self
        }
    }

    pub fn with_rotation(self, rotation_quadrants: u8) -> Self {
        Self {
            rotation_quadrants: rotation_quadrants % 4,
            ..self
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum ImageFilter {
    #[default]
    None,
    Smooth,
    SmoothSharpen,
    RcasSharpen,
}

impl ImageFilter {
    pub fn label_i18n(self, i18n: I18n) -> String {
        match self {
            Self::None => i18n.text("label.filter.none"),
            Self::Smooth => i18n.text("label.filter.smooth"),
            Self::SmoothSharpen => i18n.text("label.filter.smooth_sharpen"),
            Self::RcasSharpen => i18n.text("label.filter.rcas"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct ViewEffects {
    pub transform: ViewTransform,
    pub filter: ImageFilter,
    pub gamma: bool,
    pub invert_colors: bool,
    pub tone: ToneControls,
}

pub fn apply_effects_to_image(image: &ColorImage, effects: ViewEffects) -> ColorImage {
    let transformed = transform_image(image, effects.transform);
    apply_filter_and_tones(transformed, effects)
}

/// The CPU adjustment worker already owns its decoded expansion. Reuse that
/// buffer for an identity transform and hold at most two full RGBA images
/// while filtering.
pub fn apply_effects_to_owned_image(mut image: ColorImage, effects: ViewEffects) -> ColorImage {
    if !transform_is_identity(effects.transform) {
        image = transform_image(&image, effects.transform);
    }
    apply_filter_and_tones(image, effects)
}

fn transform_is_identity(transform: ViewTransform) -> bool {
    transform.rotation_quadrants.is_multiple_of(4)
        && !transform.flip_horizontal
        && !transform.flip_vertical
}

fn apply_filter_and_tones(mut image: ColorImage, effects: ViewEffects) -> ColorImage {
    if effects.filter != ImageFilter::None {
        image = filter_image(&image, effects.filter, effects.tone.filter_pct);
    }
    apply_tones(&mut image, effects);
    image
}

fn apply_tones(output: &mut ColorImage, effects: ViewEffects) {
    if effects.gamma || effects.invert_colors || !effects.tone.color_is_neutral() {
        // All controls are channel-local and inputs are eight-bit. Evaluate the
        // exact transfer once, including rounding, instead of per RGB pixel.
        let channels: [u8; 256] = std::array::from_fn(|value| {
            effects
                .tone
                .channel(value as u8, effects.gamma, effects.invert_colors)
        });
        for pixel in &mut output.pixels {
            let [r, g, b, a] = pixel.to_srgba_unmultiplied();
            *pixel = Color32::from_rgba_unmultiplied(
                channels[r as usize],
                channels[g as usize],
                channels[b as usize],
                a,
            );
        }
    }
}

fn transform_image(image: &ColorImage, transform: ViewTransform) -> ColorImage {
    let [width, height] = image.size;
    let rotation = transform.rotation_quadrants % 4;
    let pixels = match (rotation, transform.flip_horizontal, transform.flip_vertical) {
        (0, false, false) => return image.clone(),
        (0, true, false) => return ColorImage::new(image.size, flip_pixels_horizontal(image)),
        (0, false, true) => return ColorImage::new(image.size, flip_pixels_vertical(image)),
        (2, false, false) => return ColorImage::new(image.size, rotate_pixels_180(image)),
        (1, false, false) => rotate_pixels_90(image),
        (3, false, false) => rotate_pixels_270(image),
        (1, true, false) => transpose_pixels(image),
        (3, true, false) => transpose_pixels_anti(image),
        _ => transform_pixels_generic(image, transform),
    };
    ColorImage::new(rotated_size(width, height, rotation), pixels)
}

fn transform_pixels_generic(image: &ColorImage, transform: ViewTransform) -> Vec<Color32> {
    let [width, height] = image.size;
    let rotation = transform.rotation_quadrants % 4;
    let output_size = rotated_size(width, height, rotation);
    let [out_width, out_height] = output_size;
    let mut pixels = Vec::with_capacity(out_width * out_height);
    for dst_y in 0..out_height {
        for dst_x in 0..out_width {
            let rotated_x = if transform.flip_horizontal {
                out_width - 1 - dst_x
            } else {
                dst_x
            };
            let rotated_y = if transform.flip_vertical {
                out_height - 1 - dst_y
            } else {
                dst_y
            };
            let (src_x, src_y) = match rotation {
                0 => (rotated_x, rotated_y),
                1 => (rotated_y, height - 1 - rotated_x),
                2 => (width - 1 - rotated_x, height - 1 - rotated_y),
                3 => (width - 1 - rotated_y, rotated_x),
                _ => unreachable!(),
            };
            pixels.push(image.pixels[src_y * width + src_x]);
        }
    }
    pixels
}

fn rotated_size(width: usize, height: usize, rotation: u8) -> [usize; 2] {
    if rotation % 2 == 1 {
        [height, width]
    } else {
        [width, height]
    }
}

fn flip_pixels_horizontal(image: &ColorImage) -> Vec<Color32> {
    let [width, height] = image.size;
    let mut pixels = Vec::with_capacity(image.pixels.len());
    for y in 0..height {
        let row = &image.pixels[y * width..(y + 1) * width];
        pixels.extend(row.iter().rev().copied());
    }
    pixels
}

fn flip_pixels_vertical(image: &ColorImage) -> Vec<Color32> {
    let [width, height] = image.size;
    let mut pixels = Vec::with_capacity(image.pixels.len());
    for y in (0..height).rev() {
        pixels.extend_from_slice(&image.pixels[y * width..(y + 1) * width]);
    }
    pixels
}

fn rotate_pixels_180(image: &ColorImage) -> Vec<Color32> {
    let [width, height] = image.size;
    let mut pixels = Vec::with_capacity(image.pixels.len());
    for y in (0..height).rev() {
        let row = &image.pixels[y * width..(y + 1) * width];
        pixels.extend(row.iter().rev().copied());
    }
    pixels
}

fn rotate_pixels_90(image: &ColorImage) -> Vec<Color32> {
    let [width, height] = image.size;
    let out_width = height;
    let mut pixels = vec![Color32::TRANSPARENT; image.pixels.len()];
    for src_y in 0..height {
        for src_x in 0..width {
            let dst_x = height - 1 - src_y;
            let dst_y = src_x;
            pixels[dst_y * out_width + dst_x] = image.pixels[src_y * width + src_x];
        }
    }
    pixels
}

fn rotate_pixels_270(image: &ColorImage) -> Vec<Color32> {
    let [width, height] = image.size;
    let out_width = height;
    let mut pixels = vec![Color32::TRANSPARENT; image.pixels.len()];
    for src_y in 0..height {
        for src_x in 0..width {
            let dst_x = src_y;
            let dst_y = width - 1 - src_x;
            pixels[dst_y * out_width + dst_x] = image.pixels[src_y * width + src_x];
        }
    }
    pixels
}

fn transpose_pixels(image: &ColorImage) -> Vec<Color32> {
    let [width, height] = image.size;
    let out_width = height;
    let mut pixels = vec![Color32::TRANSPARENT; image.pixels.len()];
    for src_y in 0..height {
        for src_x in 0..width {
            pixels[src_x * out_width + src_y] = image.pixels[src_y * width + src_x];
        }
    }
    pixels
}

fn transpose_pixels_anti(image: &ColorImage) -> Vec<Color32> {
    let [width, height] = image.size;
    let out_width = height;
    let mut pixels = vec![Color32::TRANSPARENT; image.pixels.len()];
    for src_y in 0..height {
        for src_x in 0..width {
            let dst_x = height - 1 - src_y;
            let dst_y = width - 1 - src_x;
            pixels[dst_y * out_width + dst_x] = image.pixels[src_y * width + src_x];
        }
    }
    pixels
}

fn filter_image(image: &ColorImage, filter: ImageFilter, filter_pct: u16) -> ColorImage {
    let [width, height] = image.size;
    let can_filter = width >= 2 && height >= 2;
    let blend_amount = (filter_pct != 100).then_some(filter_pct as f32 / 100.0);
    let mut pixels = Vec::with_capacity(image.pixels.len());
    for y in 0..height {
        for x in 0..width {
            let source = image.pixels[y * width + x];
            let filtered = if can_filter {
                match filter {
                    ImageFilter::None => source,
                    ImageFilter::Smooth => weighted_average_pixel(image, x, y),
                    ImageFilter::SmoothSharpen => {
                        sharpen_pixel(source, weighted_average_pixel(image, x, y))
                    }
                    ImageFilter::RcasSharpen => rcas_sharpen_pixel(image, x, y),
                }
            } else {
                source
            };
            pixels.push(match blend_amount {
                Some(amount) => blend_filter_pixel(source, filtered, amount),
                None => filtered,
            });
        }
    }
    ColorImage::new(image.size, pixels)
}

fn blend_filter_pixel(source: Color32, filtered: Color32, amount: f32) -> Color32 {
    let a = source.to_srgba_unmultiplied();
    let b = filtered.to_srgba_unmultiplied();
    let c = |i: usize| {
        (a[i] as f32 + (b[i] as f32 - a[i] as f32) * amount)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    Color32::from_rgba_unmultiplied(c(0), c(1), c(2), a[3])
}

fn weighted_average_pixel(image: &ColorImage, x: usize, y: usize) -> Color32 {
    let [width, height] = image.size;
    let mut r = 0u32;
    let mut g = 0u32;
    let mut b = 0u32;
    let mut total = 0u32;
    for yy in y.saturating_sub(1)..=(y + 1).min(height - 1) {
        for xx in x.saturating_sub(1)..=(x + 1).min(width - 1) {
            let weight = if xx == x && yy == y {
                4
            } else if xx == x || yy == y {
                2
            } else {
                1
            };
            let pixel = image.pixels[yy * width + xx];
            let [pr, pg, pb, _] = pixel.to_srgba_unmultiplied();
            r += pr as u32 * weight;
            g += pg as u32 * weight;
            b += pb as u32 * weight;
            total += weight;
        }
    }
    Color32::from_rgba_unmultiplied(
        (r / total) as u8,
        (g / total) as u8,
        (b / total) as u8,
        image.pixels[y * width + x].a(),
    )
}

fn rcas_sharpen_pixel(image: &ColorImage, x: usize, y: usize) -> Color32 {
    let [width, height] = image.size;
    let center = image.pixels[y * width + x];
    let left = image.pixels[y * width + x.saturating_sub(1)];
    let right = image.pixels[y * width + (x + 1).min(width - 1)];
    let up = image.pixels[y.saturating_sub(1) * width + x];
    let down = image.pixels[(y + 1).min(height - 1) * width + x];
    let [center_r, center_g, center_b, center_a] = center.to_srgba_unmultiplied();
    let [left_r, left_g, left_b, _] = left.to_srgba_unmultiplied();
    let [right_r, right_g, right_b, _] = right.to_srgba_unmultiplied();
    let [up_r, up_g, up_b, _] = up.to_srgba_unmultiplied();
    let [down_r, down_g, down_b, _] = down.to_srgba_unmultiplied();

    let center_luma = luma_rgb(center_r, center_g, center_b);
    let left_luma = luma_rgb(left_r, left_g, left_b);
    let right_luma = luma_rgb(right_r, right_g, right_b);
    let up_luma = luma_rgb(up_r, up_g, up_b);
    let down_luma = luma_rgb(down_r, down_g, down_b);

    let min_luma = left_luma
        .min(right_luma)
        .min(up_luma)
        .min(down_luma)
        .min(center_luma);
    let max_luma = left_luma
        .max(right_luma)
        .max(up_luma)
        .max(down_luma)
        .max(center_luma);
    let contrast = ((max_luma - min_luma) / 255.0).clamp(0.0, 1.0);
    let amount = 0.18 + (1.0 - contrast) * 0.22;

    let sharpen = |value: u8, a: u8, b: u8, c: u8, d: u8| {
        let average = (a as f32 + b as f32 + c as f32 + d as f32) * 0.25;
        (value as f32 + (value as f32 - average) * amount)
            .round()
            .clamp(0.0, 255.0) as u8
    };

    Color32::from_rgba_unmultiplied(
        sharpen(center_r, left_r, right_r, up_r, down_r),
        sharpen(center_g, left_g, right_g, up_g, down_g),
        sharpen(center_b, left_b, right_b, up_b, down_b),
        center_a,
    )
}

fn luma_rgb(r: u8, g: u8, b: u8) -> f32 {
    r as f32 * 0.299 + g as f32 * 0.587 + b as f32 * 0.114
}

fn sharpen_pixel(original: Color32, blurred: Color32) -> Color32 {
    fn channel(original: u8, blurred: u8) -> u8 {
        (original as f32 * 1.55 - blurred as f32 * 0.55).clamp(0.0, 255.0) as u8
    }
    let [original_r, original_g, original_b, original_a] = original.to_srgba_unmultiplied();
    let [blurred_r, blurred_g, blurred_b, _] = blurred.to_srgba_unmultiplied();
    Color32::from_rgba_unmultiplied(
        channel(original_r, blurred_r),
        channel(original_g, blurred_g),
        channel(original_b, blurred_b),
        original_a,
    )
}

#[cfg(test)]
fn gamma_channel(value: u8) -> u8 {
    let normalized = value as f32 / 255.0;
    (normalized.powf(1.0 / 1.2) * 255.0)
        .round()
        .clamp(0.0, 255.0) as u8
}

pub fn transformed_page_size(width: f32, height: f32, transform: ViewTransform) -> Vec2 {
    if transform.rotation_quadrants % 2 == 1 {
        Vec2::new(height, width)
    } else {
        Vec2::new(width, height)
    }
}

pub fn compose_images_horizontally(images: &[ColorImage], gap: usize) -> Option<ColorImage> {
    if images.is_empty() {
        return None;
    }
    let width = images.iter().map(|image| image.size[0]).sum::<usize>()
        + gap * images.len().saturating_sub(1);
    let height = images
        .iter()
        .map(|image| image.size[1])
        .max()
        .unwrap_or_default();
    let mut pixels = vec![Color32::TRANSPARENT; width * height];
    let mut cursor_x = 0usize;
    for image in images {
        let top = (height - image.size[1]) / 2;
        for y in 0..image.size[1] {
            for x in 0..image.size[0] {
                pixels[(top + y) * width + cursor_x + x] = image.pixels[y * image.size[0] + x];
            }
        }
        cursor_x += image.size[0] + gap;
    }
    Some(ColorImage::new([width, height], pixels))
}

#[cfg(test)]
mod tests {
    use super::{
        apply_effects_to_image, apply_effects_to_owned_image, gamma_channel, transform_image,
        transformed_page_size, ImageFilter, ToneControls, ViewEffects, ViewTransform,
    };
    use egui::{Color32, ColorImage};

    #[test]
    fn rotation_swaps_layout_size_for_quarter_turns() {
        assert_eq!(
            transformed_page_size(100.0, 200.0, ViewTransform::default()),
            egui::Vec2::new(100.0, 200.0)
        );
        assert_eq!(
            transformed_page_size(
                100.0,
                200.0,
                ViewTransform {
                    rotation_quadrants: 1,
                    ..ViewTransform::default()
                },
            ),
            egui::Vec2::new(200.0, 100.0)
        );
    }

    #[test]
    fn transforms_apply_rotation_flip_and_invert_in_order() {
        let image = ColorImage::new(
            [2, 1],
            vec![Color32::from_rgb(10, 20, 30), Color32::from_rgb(200, 0, 10)],
        );
        let output = apply_effects_to_image(
            &image,
            ViewEffects {
                transform: ViewTransform {
                    rotation_quadrants: 1,
                    flip_vertical: true,
                    ..ViewTransform::default()
                },
                invert_colors: true,
                ..ViewEffects::default()
            },
        );

        assert_eq!(output.size, [1, 2]);
        assert_eq!(output.pixels[0], Color32::from_rgb(55, 255, 245));
        assert_eq!(output.pixels[1], Color32::from_rgb(245, 235, 225));
    }

    #[test]
    fn smooth_uses_unmultiplied_channels_for_transparent_pixels() {
        let pixel = Color32::from_rgba_unmultiplied(255, 0, 0, 128);
        let image = ColorImage::new([2, 2], vec![pixel; 4]);

        let output = apply_effects_to_image(
            &image,
            ViewEffects {
                filter: ImageFilter::Smooth,
                ..ViewEffects::default()
            },
        );

        assert_eq!(output.pixels[0].to_srgba_unmultiplied(), [255, 0, 0, 128]);
    }

    #[test]
    fn gamma_invert_uses_unmultiplied_channels_for_transparent_pixels() {
        let image = ColorImage::new(
            [1, 1],
            vec![Color32::from_rgba_unmultiplied(64, 0, 255, 128)],
        );

        let output = apply_effects_to_image(
            &image,
            ViewEffects {
                gamma: true,
                invert_colors: true,
                ..ViewEffects::default()
            },
        );

        let expected = Color32::from_rgba_unmultiplied(
            255 - gamma_channel(64),
            255 - gamma_channel(0),
            0,
            128,
        );

        assert_eq!(output.pixels[0], expected);
    }

    #[test]
    fn transform_fast_paths_keep_expected_orientation() {
        let pixels = vec![
            Color32::from_rgb(10, 0, 0),
            Color32::from_rgb(20, 0, 0),
            Color32::from_rgb(30, 0, 0),
            Color32::from_rgb(40, 0, 0),
            Color32::from_rgb(50, 0, 0),
            Color32::from_rgb(60, 0, 0),
        ];
        let image = ColorImage::new([2, 3], pixels);

        let rotate_90 = transform_image(
            &image,
            ViewTransform {
                rotation_quadrants: 1,
                ..ViewTransform::default()
            },
        );
        assert_eq!(rotate_90.size, [3, 2]);
        assert_eq!(
            rotate_90.pixels,
            vec![
                Color32::from_rgb(50, 0, 0),
                Color32::from_rgb(30, 0, 0),
                Color32::from_rgb(10, 0, 0),
                Color32::from_rgb(60, 0, 0),
                Color32::from_rgb(40, 0, 0),
                Color32::from_rgb(20, 0, 0),
            ]
        );

        let flip_h = transform_image(
            &image,
            ViewTransform {
                flip_horizontal: true,
                ..ViewTransform::default()
            },
        );
        assert_eq!(flip_h.size, [2, 3]);
        assert_eq!(
            flip_h.pixels,
            vec![
                Color32::from_rgb(20, 0, 0),
                Color32::from_rgb(10, 0, 0),
                Color32::from_rgb(40, 0, 0),
                Color32::from_rgb(30, 0, 0),
                Color32::from_rgb(60, 0, 0),
                Color32::from_rgb(50, 0, 0),
            ]
        );
    }

    #[test]
    fn owned_effects_match_borrowed_for_all_filters_and_transforms() {
        let pixels = (0..35)
            .map(|index| {
                let alpha = [0u8, 24, 64, 128, 191, 255][index % 6];
                Color32::from_rgba_unmultiplied(
                    (index * 37 + 11) as u8,
                    (index * 53 + 7) as u8,
                    (index * 29 + 23) as u8,
                    alpha,
                )
            })
            .collect();
        let image = ColorImage::new([7, 5], pixels);
        for filter in [
            ImageFilter::None,
            ImageFilter::Smooth,
            ImageFilter::SmoothSharpen,
            ImageFilter::RcasSharpen,
        ] {
            for rotation_quadrants in 0..4 {
                for flip_horizontal in [false, true] {
                    for flip_vertical in [false, true] {
                        for filter_pct in [0, 40, 100] {
                            let effects = ViewEffects {
                                transform: ViewTransform {
                                    rotation_quadrants,
                                    flip_horizontal,
                                    flip_vertical,
                                },
                                filter,
                                tone: ToneControls {
                                    gamma_pct: 145,
                                    brightness_pct: 7,
                                    contrast_pct: 118,
                                    black: 9,
                                    white: 244,
                                    filter_pct,
                                },
                                ..ViewEffects::default()
                            };
                            let expected = apply_effects_to_image(&image, effects);
                            let actual = apply_effects_to_owned_image(image.clone(), effects);
                            assert_eq!(actual.size, expected.size, "size mismatch for {effects:?}");
                            assert_eq!(
                                actual.pixels, expected.pixels,
                                "pixel mismatch for {effects:?}"
                            );
                        }
                    }
                }
            }
        }
    }
}
