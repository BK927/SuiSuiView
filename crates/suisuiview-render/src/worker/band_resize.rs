use fast_image_resize::{
    images::{Image as FastImage, ImageRef as FastImageRef},
    PixelType as FastPixelType, ResizeOptions as FastResizeOptions, Resizer as FastResizer,
};
use suisuiview_state::state::CpuScaleFilter;

use super::resize::fast_resize_alg;

/// Source rows collected before one horizontal resize pass. The horizontal
/// pass writes directly into the `display_width x source_height` intermediate,
/// so banding adds only this many source rows to working memory.
const BAND_ROWS: u32 = 64;

/// Resize RGBA rows through a banded horizontal pass followed by one vertical
/// pass. This keeps working memory bounded by `display_width x source_height`
/// instead of holding the full-resolution source image.
pub(super) struct RgbaBandResizer {
    source_width: u32,
    source_height: u32,
    display_width: u32,
    display_height: u32,
    filter: CpuScaleFilter,
    source_row_bytes: usize,
    display_row_bytes: usize,
    band_rows: u32,
    rows_pushed: u32,
    band: Vec<u8>,
    intermediate: Vec<u8>,
    alpha_premultiplied: bool,
    resizer: FastResizer,
}

impl RgbaBandResizer {
    pub(super) fn new(
        source_width: u32,
        source_height: u32,
        display_width: u32,
        display_height: u32,
        filter: CpuScaleFilter,
    ) -> Result<Self, String> {
        if source_width == 0 || source_height == 0 || display_width == 0 || display_height == 0 {
            return Err("RGBA banded resize dimensions must be non-empty".to_owned());
        }
        let source_row_bytes = checked_rgba_row_bytes(source_width, "RGBA source row")?;
        let display_row_bytes = checked_rgba_row_bytes(display_width, "RGBA display row")?;
        let band_capacity_rows = BAND_ROWS.min(source_height) as usize;
        let band_bytes = source_row_bytes
            .checked_mul(band_capacity_rows)
            .ok_or_else(|| "RGBA banded resize source band overflows memory limits".to_owned())?;
        let intermediate_bytes = display_row_bytes
            .checked_mul(source_height as usize)
            .ok_or_else(|| "RGBA banded resize intermediate overflows memory limits".to_owned())?;

        Ok(Self {
            source_width,
            source_height,
            display_width,
            display_height,
            filter,
            source_row_bytes,
            display_row_bytes,
            band_rows: 0,
            rows_pushed: 0,
            band: vec![0u8; band_bytes],
            intermediate: vec![0u8; intermediate_bytes],
            alpha_premultiplied: false,
            resizer: FastResizer::new(),
        })
    }

    pub(super) fn push_row(&mut self, row: &[u8]) -> Result<(), String> {
        if self.rows_pushed >= self.source_height {
            return Err("RGBA banded resize received too many source rows".to_owned());
        }
        if row.len() < self.source_row_bytes {
            return Err("RGBA banded resize row ended unexpectedly".to_owned());
        }
        let row = &row[..self.source_row_bytes];

        // fast_image_resize's Nearest path ignores `use_alpha`, so
        // resize_rgba also leaves straight-alpha Nearest output untouched.
        // Convolution filters premultiply once transparency is seen. Earlier
        // rows (buffered in the current band or already resized) were not
        // premultiplied, but every pixel in them had alpha 255, where
        // premultiplication is the identity, so treating them as premultiplied
        // remains exact.
        if self.filter != CpuScaleFilter::Nearest
            && !self.alpha_premultiplied
            && row.as_chunks::<4>().0.iter().any(|pixel| pixel[3] != 255)
        {
            self.alpha_premultiplied = true;
        }

        let row_start = self.band_rows as usize * self.source_row_bytes;
        let row_end = row_start + self.source_row_bytes;
        self.band[row_start..row_end].copy_from_slice(row);
        if self.alpha_premultiplied {
            premultiply_rgba_in_place(&mut self.band[row_start..row_end]);
        }

        self.band_rows += 1;
        self.rows_pushed += 1;
        if self.band_rows == BAND_ROWS || self.rows_pushed == self.source_height {
            self.flush_band()?;
        }
        Ok(())
    }

    pub(super) fn finish(mut self) -> Result<Vec<u8>, String> {
        if self.rows_pushed != self.source_height || self.band_rows != 0 {
            return Err(format!(
                "RGBA banded resize expected {} source rows but received {}",
                self.source_height, self.rows_pushed
            ));
        }
        self.band = Vec::new();

        let source = FastImageRef::new(
            self.display_width,
            self.source_height,
            &self.intermediate,
            FastPixelType::U8x4,
        )
        .map_err(|error| error.to_string())?;
        let mut destination =
            FastImage::new(self.display_width, self.display_height, FastPixelType::U8x4);
        let options = FastResizeOptions::new()
            .resize_alg(fast_resize_alg(self.filter))
            .use_alpha(false);
        self.resizer
            .resize(&source, &mut destination, Some(&options))
            .map_err(|error| error.to_string())?;

        let mut pixels = destination.into_vec();
        if self.alpha_premultiplied {
            unpremultiply_rgba_in_place(&mut pixels);
        }
        Ok(pixels)
    }

    fn flush_band(&mut self) -> Result<(), String> {
        if self.band_rows == 0 {
            return Ok(());
        }
        let band_rows = self.band_rows as usize;
        let source_bytes = self
            .source_row_bytes
            .checked_mul(band_rows)
            .ok_or_else(|| "RGBA banded resize source band overflows memory limits".to_owned())?;
        let output_row_start = (self.rows_pushed - self.band_rows) as usize;
        let output_start = output_row_start
            .checked_mul(self.display_row_bytes)
            .ok_or_else(|| "RGBA banded resize output offset overflows memory limits".to_owned())?;
        let output_bytes = self
            .display_row_bytes
            .checked_mul(band_rows)
            .ok_or_else(|| "RGBA banded resize output band overflows memory limits".to_owned())?;
        let output_end = output_start.checked_add(output_bytes).ok_or_else(|| {
            "RGBA banded resize output band end overflows memory limits".to_owned()
        })?;

        let source = FastImageRef::new(
            self.source_width,
            self.band_rows,
            &self.band[..source_bytes],
            FastPixelType::U8x4,
        )
        .map_err(|error| error.to_string())?;
        let mut destination = FastImage::from_slice_u8(
            self.display_width,
            self.band_rows,
            &mut self.intermediate[output_start..output_end],
            FastPixelType::U8x4,
        )
        .map_err(|error| error.to_string())?;
        let options = FastResizeOptions::new()
            .resize_alg(fast_resize_alg(self.filter))
            .use_alpha(false);
        self.resizer
            .resize(&source, &mut destination, Some(&options))
            .map_err(|error| error.to_string())?;
        drop(destination);
        self.band_rows = 0;
        Ok(())
    }
}

/// Resize grayscale rows through the same banded RGBA path as the color
/// decoder, retaining one channel in the intermediate buffer and in the final
/// `PagePixels::Luma` output.
pub(super) struct LumaBandResizer {
    source_width: u32,
    source_height: u32,
    display_width: u32,
    display_height: u32,
    filter: CpuScaleFilter,
    source_row_bytes: usize,
    display_row_bytes: usize,
    band_rows: u32,
    rows_pushed: u32,
    rgba_source_band: Vec<u8>,
    rgba_display_band: Vec<u8>,
    intermediate: Vec<u8>,
    resizer: FastResizer,
}

impl LumaBandResizer {
    pub(super) fn new(
        source_width: u32,
        source_height: u32,
        display_width: u32,
        display_height: u32,
        filter: CpuScaleFilter,
    ) -> Result<Self, String> {
        if source_width == 0 || source_height == 0 || display_width == 0 || display_height == 0 {
            return Err("Luma banded resize dimensions must be non-empty".to_owned());
        }
        let source_row_bytes = source_width as usize;
        let display_row_bytes = display_width as usize;
        let band_capacity_rows = BAND_ROWS.min(source_height) as usize;
        let rgba_source_band_bytes = checked_rgba_row_bytes(source_width, "Luma source row")?
            .checked_mul(band_capacity_rows)
            .ok_or_else(|| "Luma banded resize source band overflows memory limits".to_owned())?;
        let rgba_display_band_bytes = checked_rgba_row_bytes(display_width, "Luma display row")?
            .checked_mul(band_capacity_rows)
            .ok_or_else(|| "Luma banded resize display band overflows memory limits".to_owned())?;
        let intermediate_bytes = display_row_bytes
            .checked_mul(source_height as usize)
            .ok_or_else(|| "Luma banded resize intermediate overflows memory limits".to_owned())?;

        Ok(Self {
            source_width,
            source_height,
            display_width,
            display_height,
            filter,
            source_row_bytes,
            display_row_bytes,
            band_rows: 0,
            rows_pushed: 0,
            rgba_source_band: vec![0u8; rgba_source_band_bytes],
            rgba_display_band: vec![0u8; rgba_display_band_bytes],
            intermediate: vec![0u8; intermediate_bytes],
            resizer: FastResizer::new(),
        })
    }

    pub(super) fn push_row(&mut self, row: &[u8]) -> Result<(), String> {
        if self.rows_pushed >= self.source_height {
            return Err("Luma banded resize received too many source rows".to_owned());
        }
        if row.len() < self.source_row_bytes {
            return Err("Luma banded resize row ended unexpectedly".to_owned());
        }
        let source_row_start = self.band_rows as usize * self.source_row_bytes * 4;
        let source_row_end = source_row_start + self.source_row_bytes * 4;
        for (&gray, pixel) in row[..self.source_row_bytes].iter().zip(
            self.rgba_source_band[source_row_start..source_row_end]
                .as_chunks_mut::<4>()
                .0,
        ) {
            *pixel = [gray, gray, gray, 255];
        }

        self.band_rows += 1;
        self.rows_pushed += 1;
        if self.band_rows == BAND_ROWS || self.rows_pushed == self.source_height {
            self.flush_band()?;
        }
        Ok(())
    }

    pub(super) fn finish(mut self) -> Result<Vec<u8>, String> {
        if self.rows_pushed != self.source_height || self.band_rows != 0 {
            return Err(format!(
                "Luma banded resize expected {} source rows but received {}",
                self.source_height, self.rows_pushed
            ));
        }
        self.rgba_source_band = Vec::new();
        self.rgba_display_band = Vec::new();

        let luma = std::mem::take(&mut self.intermediate);
        let rgba_bytes = luma.len().checked_mul(4).ok_or_else(|| {
            "Luma banded resize RGBA expansion overflows memory limits".to_owned()
        })?;
        let mut rgba = vec![0u8; rgba_bytes];
        for (&gray, pixel) in luma.iter().zip(rgba.as_chunks_mut::<4>().0) {
            *pixel = [gray, gray, gray, 255];
        }
        drop(luma);

        let source = FastImageRef::new(
            self.display_width,
            self.source_height,
            &rgba,
            FastPixelType::U8x4,
        )
        .map_err(|error| error.to_string())?;
        let mut destination =
            FastImage::new(self.display_width, self.display_height, FastPixelType::U8x4);
        let options = FastResizeOptions::new()
            .resize_alg(fast_resize_alg(self.filter))
            .use_alpha(false);
        self.resizer
            .resize(&source, &mut destination, Some(&options))
            .map_err(|error| error.to_string())?;
        drop(rgba);

        let resized = destination.into_vec();
        Ok(resized
            .as_chunks::<4>()
            .0
            .iter()
            .map(|pixel| pixel[0])
            .collect())
    }

    fn flush_band(&mut self) -> Result<(), String> {
        if self.band_rows == 0 {
            return Ok(());
        }
        let band_rows = self.band_rows as usize;
        let source_bytes = self
            .source_row_bytes
            .checked_mul(band_rows)
            .and_then(|bytes| bytes.checked_mul(4))
            .ok_or_else(|| "Luma banded resize source band overflows memory limits".to_owned())?;
        let display_bytes = self
            .display_row_bytes
            .checked_mul(band_rows)
            .and_then(|bytes| bytes.checked_mul(4))
            .ok_or_else(|| "Luma banded resize display band overflows memory limits".to_owned())?;
        let output_row_start = (self.rows_pushed - self.band_rows) as usize;
        let output_start = output_row_start
            .checked_mul(self.display_row_bytes)
            .ok_or_else(|| "Luma banded resize output offset overflows memory limits".to_owned())?;
        let output_bytes = self
            .display_row_bytes
            .checked_mul(band_rows)
            .ok_or_else(|| "Luma banded resize output band overflows memory limits".to_owned())?;
        let output_end = output_start.checked_add(output_bytes).ok_or_else(|| {
            "Luma banded resize output band end overflows memory limits".to_owned()
        })?;

        let source = FastImageRef::new(
            self.source_width,
            self.band_rows,
            &self.rgba_source_band[..source_bytes],
            FastPixelType::U8x4,
        )
        .map_err(|error| error.to_string())?;
        let mut destination = FastImage::from_slice_u8(
            self.display_width,
            self.band_rows,
            &mut self.rgba_display_band[..display_bytes],
            FastPixelType::U8x4,
        )
        .map_err(|error| error.to_string())?;
        let options = FastResizeOptions::new()
            .resize_alg(fast_resize_alg(self.filter))
            .use_alpha(false);
        self.resizer
            .resize(&source, &mut destination, Some(&options))
            .map_err(|error| error.to_string())?;
        drop(destination);

        for (pixel, gray) in self.rgba_display_band[..display_bytes]
            .as_chunks::<4>()
            .0
            .iter()
            .zip(self.intermediate[output_start..output_end].iter_mut())
        {
            *gray = pixel[0];
        }
        self.band_rows = 0;
        Ok(())
    }
}

fn checked_rgba_row_bytes(width: u32, label: &str) -> Result<usize, String> {
    (width as usize)
        .checked_mul(4)
        .ok_or_else(|| format!("{label} size overflows memory limits"))
}

fn premultiply_rgba_in_place(pixels: &mut [u8]) {
    for pixel in pixels.as_chunks_mut::<4>().0 {
        let alpha = pixel[3];
        pixel[0] = mul_div_255(pixel[0], alpha);
        pixel[1] = mul_div_255(pixel[1], alpha);
        pixel[2] = mul_div_255(pixel[2], alpha);
    }
}

fn unpremultiply_rgba_in_place(pixels: &mut [u8]) {
    for pixel in pixels.as_chunks_mut::<4>().0 {
        let recip_alpha = recip_alpha(pixel[3]);
        pixel[0] = div_and_clip(pixel[0], recip_alpha);
        pixel[1] = div_and_clip(pixel[1], recip_alpha);
        pixel[2] = div_and_clip(pixel[2], recip_alpha);
    }
}

fn mul_div_255(value: u8, alpha: u8) -> u8 {
    let tmp = u32::from(value) * u32::from(alpha) + 128;
    (((tmp >> 8) + tmp) >> 8) as u8
}

fn recip_alpha(alpha: u8) -> u32 {
    if alpha == 0 {
        0
    } else {
        ((255u32 * 512 / u32::from(alpha)) + 1) >> 1
    }
}

fn div_and_clip(value: u8, recip_alpha: u32) -> u8 {
    ((u32::from(value) * recip_alpha + 128) >> 8).min(255) as u8
}

#[cfg(test)]
mod tests {
    use super::{
        premultiply_rgba_in_place, unpremultiply_rgba_in_place, LumaBandResizer, RgbaBandResizer,
    };
    use fast_image_resize::{images::Image as FastImage, MulDiv, PixelType as FastPixelType};
    use image::{GrayImage, Luma, Rgba, RgbaImage};
    use suisuiview_state::state::CpuScaleFilter;

    use super::super::resize::{resize_luma, resize_rgba};

    fn opaque_rgba_image(width: u32, height: u32) -> RgbaImage {
        RgbaImage::from_fn(width, height, |x, y| {
            Rgba([
                ((x * 5 + y * 3) % 256) as u8,
                ((x * 11 + y * 7 + 19) % 256) as u8,
                ((x * 17 + y * 13 + 37) % 256) as u8,
                255,
            ])
        })
    }

    fn gray_image(width: u32, height: u32) -> GrayImage {
        GrayImage::from_fn(width, height, |x, y| {
            Luma([((x * 7 + y * 11 + (x * y) % 17) % 256) as u8])
        })
    }

    fn screentone_image(width: u32, height: u32) -> RgbaImage {
        // Period-4 2x2 dot with a 3:1 light:dark area ratio. A box prefilter
        // aliases this at 6.6x, while the real convolution filter should not.
        RgbaImage::from_fn(width, height, |x, y| {
            let value = if x % 4 < 2 && y % 4 < 2 { 0 } else { 255 };
            Rgba([value, value, value, 255])
        })
    }

    fn alpha_stripe_image(width: u32, height: u32) -> RgbaImage {
        RgbaImage::from_fn(width, height, |x, y| {
            let alpha = if x % 2 == 0 { 255 } else { 128 };
            Rgba([(x % 256) as u8, (y % 256) as u8, 64, alpha])
        })
    }

    fn push_rgba_rows(mut resizer: RgbaBandResizer, image: &RgbaImage) -> Vec<u8> {
        let row_bytes = image.width() as usize * 4;
        for row in image.as_raw().chunks_exact(row_bytes) {
            resizer.push_row(row).expect("push RGBA band row");
        }
        resizer.finish().expect("finish RGBA banded resize")
    }

    fn max_channel_diff(actual: &[u8], expected: &[u8]) -> u8 {
        assert_eq!(actual.len(), expected.len());
        actual
            .iter()
            .zip(expected)
            .map(|(&actual, &expected)| actual.abs_diff(expected))
            .max()
            .unwrap_or(0)
    }

    #[test]
    fn alpha_rounding_matches_fast_image_resize() {
        let mut source = vec![0u8; 256 * 256 * 4];
        for alpha in 0..=255u8 {
            for value in 0..=255u8 {
                let index = (usize::from(alpha) * 256 + usize::from(value)) * 4;
                source[index..index + 4].copy_from_slice(&[
                    value,
                    value.wrapping_mul(3),
                    value.wrapping_mul(7),
                    alpha,
                ]);
            }
        }

        let mut expected_multiplied =
            FastImage::from_vec_u8(256, 256, source.clone(), FastPixelType::U8x4).unwrap();
        MulDiv::new()
            .multiply_alpha_inplace(&mut expected_multiplied)
            .unwrap();
        let expected_multiplied = expected_multiplied.into_vec();
        let mut actual = source;
        premultiply_rgba_in_place(&mut actual);
        assert_eq!(actual, expected_multiplied);

        let mut expected_divided =
            FastImage::from_vec_u8(256, 256, expected_multiplied, FastPixelType::U8x4).unwrap();
        MulDiv::new()
            .divide_alpha_inplace(&mut expected_divided)
            .unwrap();
        let expected_divided = expected_divided.into_vec();
        unpremultiply_rgba_in_place(&mut actual);
        assert_eq!(actual, expected_divided);
    }

    #[test]
    fn banded_rgba_resize_matches_full_resize_for_scaled_examples() {
        let (source_width, source_height) = (960, 1360);
        let image = opaque_rgba_image(source_width, source_height);
        let filter = CpuScaleFilter::Hamming;
        // 2x, ~4.7x, 5x, and ~6.6x reductions.
        for (display_width, display_height) in [(480, 680), (203, 288), (192, 272), (145, 206)] {
            let resizer = RgbaBandResizer::new(
                source_width,
                source_height,
                display_width,
                display_height,
                filter,
            )
            .unwrap();
            let actual = push_rgba_rows(resizer, &image);
            let expected = resize_rgba(&image, display_width, display_height, filter).into_raw();
            let diff = max_channel_diff(&actual, &expected);
            eprintln!(
                "banded RGBA {source_width}x{source_height}->{display_width}x{display_height}: max diff {diff}"
            );
            assert!(
                diff <= 1,
                "banded RGBA {source_width}x{source_height}->{display_width}x{display_height} max diff {diff}"
            );
        }
    }

    #[test]
    fn banded_rgba_resize_matches_full_resize_for_screentone_at_6_6x() {
        let (source_width, source_height) = (960, 1360);
        let (display_width, display_height) = (145, 206);
        let image = screentone_image(source_width, source_height);
        let filter = CpuScaleFilter::Hamming;
        let resizer = RgbaBandResizer::new(
            source_width,
            source_height,
            display_width,
            display_height,
            filter,
        )
        .unwrap();
        let actual = push_rgba_rows(resizer, &image);
        let expected = resize_rgba(&image, display_width, display_height, filter).into_raw();
        let diff = max_channel_diff(&actual, &expected);
        eprintln!(
            "banded screentone {source_width}x{source_height}->{display_width}x{display_height}: max diff {diff}"
        );
        assert!(
            diff <= 1,
            "banded screentone {source_width}x{source_height}->{display_width}x{display_height} max diff {diff}"
        );
    }

    #[test]
    fn banded_rgba_resize_matches_full_resize_for_transparent_alpha_stripes() {
        let (source_width, source_height) = (960, 1360);
        let image = alpha_stripe_image(source_width, source_height);
        let filter = CpuScaleFilter::Hamming;
        for (display_width, display_height) in [(480, 680), (203, 288), (145, 206)] {
            let resizer = RgbaBandResizer::new(
                source_width,
                source_height,
                display_width,
                display_height,
                filter,
            )
            .unwrap();
            let actual = push_rgba_rows(resizer, &image);
            let expected = resize_rgba(&image, display_width, display_height, filter).into_raw();
            let diff = max_channel_diff(&actual, &expected);
            eprintln!(
                "banded transparent {source_width}x{source_height}->{display_width}x{display_height}: max diff {diff}"
            );
            assert!(
                diff <= 2,
                "banded transparent {source_width}x{source_height}->{display_width}x{display_height} max diff {diff}"
            );
        }
    }

    #[test]
    fn banded_luma_resize_matches_full_luma_resize_for_scaled_examples() {
        let (source_width, source_height) = (960, 1360);
        let image = gray_image(source_width, source_height);
        let filter = CpuScaleFilter::Hamming;
        for (display_width, display_height) in [(480, 680), (203, 288), (145, 206)] {
            let mut resizer = LumaBandResizer::new(
                source_width,
                source_height,
                display_width,
                display_height,
                filter,
            )
            .unwrap();
            for row in image.as_raw().chunks_exact(source_width as usize) {
                resizer.push_row(row).expect("push luma band row");
            }
            let actual = resizer.finish().expect("finish luma banded resize");
            let expected = resize_luma(&image, display_width, display_height, filter).into_raw();
            let diff = max_channel_diff(&actual, &expected);
            eprintln!(
                "banded luma {source_width}x{source_height}->{display_width}x{display_height}: max diff {diff}"
            );
            assert!(
                diff <= 1,
                "banded luma {source_width}x{source_height}->{display_width}x{display_height} max diff {diff}"
            );
        }
    }

    #[test]
    fn banded_rgba_resize_matches_full_resize_when_transparency_starts_late() {
        let (source_width, source_height) = (320, 200);
        let image = RgbaImage::from_fn(source_width, source_height, |x, y| {
            let alpha = if y < 80 || x % 2 == 0 { 255 } else { 128 };
            Rgba([(x % 256) as u8, (y % 256) as u8, 64, alpha])
        });
        let filter = CpuScaleFilter::Hamming;
        let (display_width, display_height) = (160, 100);
        let resizer = RgbaBandResizer::new(
            source_width,
            source_height,
            display_width,
            display_height,
            filter,
        )
        .unwrap();
        let actual = push_rgba_rows(resizer, &image);
        let expected = resize_rgba(&image, display_width, display_height, filter).into_raw();
        let diff = max_channel_diff(&actual, &expected);
        eprintln!("banded transparent RGBA: max diff {diff}");
        assert!(diff <= 2, "banded transparent RGBA max diff {diff}");
    }
}
