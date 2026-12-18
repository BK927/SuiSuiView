use fast_image_resize::{
    images::{Image as FastImage, ImageRef as FastImageRef},
    PixelType as FastPixelType, ResizeOptions as FastResizeOptions, Resizer as FastResizer,
};
use std::f64::consts::PI;
use suisuiview_foundation::limits::MAX_DECODED_IMAGE_BYTES;
use suisuiview_state::state::CpuScaleFilter;

use super::prepare::prepared_rgba_bytes;
use super::resize::{fast_resize_alg, lanczos2_filter, sinc_filter};
use super::PageError;

/// Source rows collected before one horizontal resize pass.
const BAND_ROWS: u32 = 64;

/// Why a banded resize stopped.
#[derive(Debug)]
pub(super) enum BandResizeError {
    /// The display-size page would be over `MAX_DECODED_IMAGE_BYTES`.
    PreparedTooLarge { bytes: usize },
    /// A buffer could not be reserved. A full-image decode of the same file
    /// would need more memory, so callers must not fall back to one.
    OutOfMemory { bytes: usize },
    /// The rows, their sizes or the resize itself went wrong.
    Invalid(String),
}

impl From<String> for BandResizeError {
    fn from(detail: String) -> Self {
        Self::Invalid(detail)
    }
}

impl From<BandResizeError> for PageError {
    fn from(error: BandResizeError) -> Self {
        match error {
            BandResizeError::PreparedTooLarge { bytes }
            | BandResizeError::OutOfMemory { bytes } => PageError::PreparedTooLarge { bytes },
            BandResizeError::Invalid(detail) => PageError::Detail(detail),
        }
    }
}

/// Resize RGBA rows to the display size as they arrive: source rows are
/// resized horizontally 64 at a time, and each output row is written by the
/// vertical pass as soon as its source rows are in. Working memory is the
/// display-size output plus a window of `display_width x (filter taps + 64)`
/// rows, whatever the source height.
pub(super) struct RgbaBandResizer {
    source_width: u32,
    source_height: u32,
    display_width: u32,
    filter: CpuScaleFilter,
    source_row_bytes: usize,
    band_rows: u32,
    rows_pushed: u32,
    band: Vec<u8>,
    vertical: VerticalPass,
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
    ) -> Result<Self, BandResizeError> {
        if source_width == 0 || source_height == 0 || display_width == 0 || display_height == 0 {
            return Err("RGBA banded resize dimensions must be non-empty"
                .to_owned()
                .into());
        }
        reject_oversized_display(display_width, display_height)?;
        let source_row_bytes = checked_rgba_row_bytes(source_width, "RGBA source row")?;
        let display_row_bytes = checked_rgba_row_bytes(display_width, "RGBA display row")?;
        let band_capacity_rows = BAND_ROWS.min(source_height) as usize;
        let band_bytes = source_row_bytes
            .checked_mul(band_capacity_rows)
            .ok_or_else(|| "RGBA banded resize source band overflows memory limits".to_owned())?;
        let vertical = VerticalPass::new(source_height, display_height, display_row_bytes, filter)?;

        Ok(Self {
            source_width,
            source_height,
            display_width,
            filter,
            source_row_bytes,
            band_rows: 0,
            rows_pushed: 0,
            band: try_zeroed(band_bytes)?,
            vertical,
            alpha_premultiplied: false,
            resizer: FastResizer::new(),
        })
    }

    pub(super) fn push_row(&mut self, row: &[u8]) -> Result<(), BandResizeError> {
        if self.rows_pushed >= self.source_height {
            return Err("RGBA banded resize received too many source rows"
                .to_owned()
                .into());
        }
        if row.len() < self.source_row_bytes {
            return Err("RGBA banded resize row ended unexpectedly"
                .to_owned()
                .into());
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

    pub(super) fn finish(self) -> Result<Vec<u8>, BandResizeError> {
        if self.rows_pushed != self.source_height || self.band_rows != 0 {
            return Err(format!(
                "RGBA banded resize expected {} source rows but received {}",
                self.source_height, self.rows_pushed
            )
            .into());
        }
        drop(self.band);
        let mut pixels = self.vertical.finish()?;
        // Output rows written before the first transparent source row came
        // from opaque rows; unpremultiplying alpha 255 is the identity.
        if self.alpha_premultiplied {
            unpremultiply_rgba_in_place(&mut pixels);
        }
        Ok(pixels)
    }

    /// Resize the buffered source rows horizontally straight into the
    /// vertical pass's window, then let it write every output row that is
    /// now complete.
    fn flush_band(&mut self) -> Result<(), BandResizeError> {
        if self.band_rows == 0 {
            return Ok(());
        }
        let band_rows = self.band_rows as usize;
        let source_bytes = self
            .source_row_bytes
            .checked_mul(band_rows)
            .ok_or_else(|| "RGBA banded resize source band overflows memory limits".to_owned())?;

        let source = FastImageRef::new(
            self.source_width,
            self.band_rows,
            &self.band[..source_bytes],
            FastPixelType::U8x4,
        )
        .map_err(|error| error.to_string())?;
        let window_rows = self.vertical.reserve_rows(band_rows)?;
        let mut destination = FastImage::from_slice_u8(
            self.display_width,
            self.band_rows,
            window_rows,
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
        self.vertical.commit_rows(band_rows)
    }

    #[cfg(test)]
    fn reserved_bytes(&self) -> usize {
        self.band.capacity() + self.vertical.reserved_bytes()
    }
}

/// Resize grayscale rows through the same banded path as the RGBA resizer.
/// The horizontal pass runs on gray-triplet RGBA (fast_image_resize is built
/// for RGBA only) and keeps one channel; the vertical pass and the output
/// stay one byte per pixel. Every channel is resized independently, so the
/// result equals channel 0 of the RGBA path.
pub(super) struct LumaBandResizer {
    source_width: u32,
    source_height: u32,
    display_width: u32,
    filter: CpuScaleFilter,
    source_row_bytes: usize,
    display_row_bytes: usize,
    band_rows: u32,
    rows_pushed: u32,
    rgba_source_band: Vec<u8>,
    rgba_display_band: Vec<u8>,
    vertical: VerticalPass,
    resizer: FastResizer,
}

impl LumaBandResizer {
    pub(super) fn new(
        source_width: u32,
        source_height: u32,
        display_width: u32,
        display_height: u32,
        filter: CpuScaleFilter,
    ) -> Result<Self, BandResizeError> {
        if source_width == 0 || source_height == 0 || display_width == 0 || display_height == 0 {
            return Err("Luma banded resize dimensions must be non-empty"
                .to_owned()
                .into());
        }
        reject_oversized_display(display_width, display_height)?;
        let source_row_bytes = source_width as usize;
        let display_row_bytes = display_width as usize;
        let band_capacity_rows = BAND_ROWS.min(source_height) as usize;
        let rgba_source_band_bytes = checked_rgba_row_bytes(source_width, "Luma source row")?
            .checked_mul(band_capacity_rows)
            .ok_or_else(|| "Luma banded resize source band overflows memory limits".to_owned())?;
        let rgba_display_band_bytes = checked_rgba_row_bytes(display_width, "Luma display row")?
            .checked_mul(band_capacity_rows)
            .ok_or_else(|| "Luma banded resize display band overflows memory limits".to_owned())?;
        let vertical = VerticalPass::new(source_height, display_height, display_row_bytes, filter)?;

        Ok(Self {
            source_width,
            source_height,
            display_width,
            filter,
            source_row_bytes,
            display_row_bytes,
            band_rows: 0,
            rows_pushed: 0,
            rgba_source_band: try_zeroed(rgba_source_band_bytes)?,
            rgba_display_band: try_zeroed(rgba_display_band_bytes)?,
            vertical,
            resizer: FastResizer::new(),
        })
    }

    pub(super) fn push_row(&mut self, row: &[u8]) -> Result<(), BandResizeError> {
        if self.rows_pushed >= self.source_height {
            return Err("Luma banded resize received too many source rows"
                .to_owned()
                .into());
        }
        if row.len() < self.source_row_bytes {
            return Err("Luma banded resize row ended unexpectedly"
                .to_owned()
                .into());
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

    pub(super) fn finish(self) -> Result<Vec<u8>, BandResizeError> {
        if self.rows_pushed != self.source_height || self.band_rows != 0 {
            return Err(format!(
                "Luma banded resize expected {} source rows but received {}",
                self.source_height, self.rows_pushed
            )
            .into());
        }
        drop(self.rgba_source_band);
        drop(self.rgba_display_band);
        self.vertical.finish()
    }

    fn flush_band(&mut self) -> Result<(), BandResizeError> {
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

        let window_rows = self.vertical.reserve_rows(band_rows)?;
        for (pixel, gray) in self.rgba_display_band[..display_bytes]
            .as_chunks::<4>()
            .0
            .iter()
            .zip(window_rows.iter_mut())
        {
            *gray = pixel[0];
        }
        self.band_rows = 0;
        self.vertical.commit_rows(band_rows)
    }

    #[cfg(test)]
    fn reserved_bytes(&self) -> usize {
        self.rgba_source_band.capacity()
            + self.rgba_display_band.capacity()
            + self.vertical.reserved_bytes()
    }
}

/// The vertical pass of a banded resize. It keeps a sliding window of the
/// horizontally resized rows that unwritten output rows still read, and
/// writes each output row as soon as its last source row is in.
///
/// The weights are the ones fast_image_resize computes for a single
/// full-height vertical pass, applied with its integer arithmetic, so pages
/// are bit-identical to the former path that resized a whole
/// `display_width x source_height` intermediate in one call. Calling
/// fast_image_resize once per band of output rows would not be: it quantizes
/// the weights with a precision taken from the largest weight in the call,
/// and the rows at the image edges (the largest weights) are in only some
/// bands, so some pixels would round differently.
struct VerticalPass {
    display_height: u32,
    row_bytes: usize,
    taps: VerticalTaps,
    window: Vec<u8>,
    window_capacity_rows: usize,
    /// Buffer slot, in rows, of the first kept row.
    window_head: usize,
    window_rows: usize,
    /// Source row index of the first kept row.
    window_first_row: usize,
    output: Vec<u8>,
    rows_written: u32,
}

impl VerticalPass {
    fn new(
        source_height: u32,
        display_height: u32,
        row_bytes: usize,
        filter: CpuScaleFilter,
    ) -> Result<Self, BandResizeError> {
        let taps = VerticalTaps::new(source_height, display_height, filter)?;
        // After each band every output row whose inputs are in is written,
        // so fewer than `max_span` rows stay behind before the next band of
        // at most `BAND_ROWS` rows arrives.
        let window_capacity_rows = taps
            .max_span()
            .saturating_add(BAND_ROWS as usize)
            .min(source_height as usize);
        let window_bytes = row_bytes
            .checked_mul(window_capacity_rows)
            .ok_or_else(|| "Banded resize window overflows memory limits".to_owned())?;
        let output_bytes = row_bytes
            .checked_mul(display_height as usize)
            .ok_or_else(|| "Banded resize output overflows memory limits".to_owned())?;
        let window = try_zeroed(window_bytes)?;
        let output = try_with_capacity(output_bytes)?;

        Ok(Self {
            display_height,
            row_bytes,
            taps,
            window,
            window_capacity_rows,
            window_head: 0,
            window_rows: 0,
            window_first_row: 0,
            output,
            rows_written: 0,
        })
    }

    /// The window space for the next `rows` horizontally resized rows.
    /// [`Self::commit_rows`] takes them once they are written.
    fn reserve_rows(&mut self, rows: usize) -> Result<&mut [u8], BandResizeError> {
        if self.window_rows + rows > self.window_capacity_rows {
            return Err("Banded resize window is full".to_owned().into());
        }
        if self.window_head + self.window_rows + rows > self.window_capacity_rows {
            let kept_start = self.window_head * self.row_bytes;
            let kept_end = kept_start + self.window_rows * self.row_bytes;
            self.window.copy_within(kept_start..kept_end, 0);
            self.window_head = 0;
        }
        let start = (self.window_head + self.window_rows) * self.row_bytes;
        Ok(&mut self.window[start..start + rows * self.row_bytes])
    }

    /// Take `rows` rows written into the space from [`Self::reserve_rows`],
    /// write every output row whose source rows are now all in, and drop the
    /// rows no later output row reads.
    fn commit_rows(&mut self, rows: usize) -> Result<(), BandResizeError> {
        self.window_rows += rows;
        let available_end = self.window_first_row + self.window_rows;
        while self.rows_written < self.display_height {
            let inputs = self.taps.inputs(self.rows_written);
            if matches!(inputs, RowInputs::Rows { end, .. } if end as usize > available_end) {
                break;
            }
            self.write_row(inputs)?;
        }

        let keep_from = if self.rows_written < self.display_height {
            self.taps.first_needed(self.rows_written)
        } else {
            None
        };
        let keep_from = keep_from
            .map_or(available_end, |row| (row as usize).min(available_end))
            .max(self.window_first_row);
        let dropped = keep_from - self.window_first_row;
        self.window_head += dropped;
        self.window_rows -= dropped;
        self.window_first_row = keep_from;
        if self.window_rows == 0 {
            self.window_head = 0;
        }
        Ok(())
    }

    fn write_row(&mut self, inputs: RowInputs) -> Result<(), BandResizeError> {
        let row_bytes = self.row_bytes;
        let output_start = self.output.len();
        // The capacity was reserved up front, so this never reallocates.
        self.output.resize(output_start + row_bytes, 0);
        let output = &mut self.output[output_start..];
        if let RowInputs::Rows { start, end } = inputs {
            let first_slot = (start as usize)
                .checked_sub(self.window_first_row)
                .map(|offset| self.window_head + offset)
                .ok_or_else(|| "Banded resize dropped a row it still needed".to_owned())?;
            let window_start = first_slot * row_bytes;
            let window_end = window_start + (end - start) as usize * row_bytes;
            let rows = self
                .window
                .get(window_start..window_end)
                .ok_or_else(|| "Banded resize read past its window".to_owned())?;
            match &mut self.taps {
                VerticalTaps::Copy | VerticalTaps::Nearest { .. } => {
                    output.copy_from_slice(&rows[..row_bytes]);
                }
                VerticalTaps::Convolution(taps) => {
                    convolve_row(
                        rows,
                        row_bytes,
                        taps.row_coefficients(self.rows_written),
                        taps.precision,
                        output,
                    );
                }
            }
        }
        self.taps.advance(self.rows_written);
        self.rows_written += 1;
        Ok(())
    }

    fn finish(self) -> Result<Vec<u8>, BandResizeError> {
        if self.rows_written != self.display_height {
            return Err(format!(
                "Banded resize wrote {} of {} output rows",
                self.rows_written, self.display_height
            )
            .into());
        }
        Ok(self.output)
    }

    #[cfg(test)]
    fn reserved_bytes(&self) -> usize {
        self.window.capacity() + self.output.capacity() + self.taps.reserved_bytes()
    }
}

#[derive(Clone, Copy)]
enum RowInputs {
    /// Source rows `start..end`.
    Rows { start: u32, end: u32 },
    /// The output row stays zero, as fast_image_resize leaves it.
    Zero,
}

/// Which source rows each output row reads, and how.
enum VerticalTaps {
    /// Same height: fast_image_resize copies the rows.
    Copy,
    /// `ResizeAlg::Nearest`, walking the source rows with fast_image_resize's
    /// accumulated step.
    Nearest {
        source_height: u32,
        step: f64,
        steps: u32,
        next_y: f64,
    },
    Convolution(ConvolutionTaps),
}

impl VerticalTaps {
    fn new(
        source_height: u32,
        display_height: u32,
        filter: CpuScaleFilter,
    ) -> Result<Self, BandResizeError> {
        if source_height == display_height {
            return Ok(Self::Copy);
        }
        let Some((function, support)) = convolution_filter(filter) else {
            // fast_image_resize `resample_nearest` with no crop.
            let step = f64::from(source_height) / f64::from(display_height);
            let start = step * 0.5;
            let steps = ((f64::from(source_height) - start) / step).max(0.0).ceil() as usize;
            return Ok(Self::Nearest {
                source_height,
                step,
                steps: steps.min(display_height as usize) as u32,
                next_y: start,
            });
        };
        ConvolutionTaps::new(source_height, display_height, function, support)
            .map(Self::Convolution)
    }

    /// The most source rows one output row needs at once.
    fn max_span(&self) -> usize {
        match self {
            Self::Copy | Self::Nearest { .. } => 1,
            Self::Convolution(taps) => taps.max_span,
        }
    }

    /// The source rows of output row `y`, the next row to write.
    fn inputs(&self, y: u32) -> RowInputs {
        match self {
            Self::Copy => RowInputs::Rows {
                start: y,
                end: y + 1,
            },
            Self::Nearest {
                source_height,
                steps,
                next_y,
                ..
            } => {
                let row = *next_y as usize;
                if y >= *steps || row >= *source_height as usize {
                    RowInputs::Zero
                } else {
                    RowInputs::Rows {
                        start: row as u32,
                        end: row as u32 + 1,
                    }
                }
            }
            Self::Convolution(taps) => {
                let row = &taps.rows[y as usize];
                RowInputs::Rows {
                    start: row.start,
                    end: row.start + row.len,
                }
            }
        }
    }

    /// The first source row that output row `y` (the next row to write) or
    /// any later row reads, or `None` if they read nothing.
    fn first_needed(&self, y: u32) -> Option<u32> {
        match self {
            Self::Copy | Self::Nearest { .. } => match self.inputs(y) {
                RowInputs::Rows { start, .. } => Some(start),
                RowInputs::Zero => None,
            },
            // The unclipped start of the filter window grows with `y`, so it
            // bounds every later row too.
            Self::Convolution(taps) => Some(taps.rows[y as usize].window_start),
        }
    }

    fn advance(&mut self, y: u32) {
        match self {
            Self::Copy => {}
            Self::Nearest { next_y, step, .. } => *next_y += *step,
            Self::Convolution(taps) => taps.next_coefficient += taps.rows[y as usize].len as usize,
        }
    }

    #[cfg(test)]
    fn reserved_bytes(&self) -> usize {
        match self {
            Self::Copy | Self::Nearest { .. } => 0,
            Self::Convolution(taps) => {
                taps.rows.capacity() * size_of::<RowTaps>()
                    + taps.coefficients.capacity() * size_of::<i16>()
            }
        }
    }
}

struct RowTaps {
    /// First source row of the unclipped filter window.
    window_start: u32,
    /// First source row with a weight.
    start: u32,
    len: u32,
}

/// Vertical weights of every output row, as fast_image_resize 6.0
/// `precompute_coefficients` (no crop, `adaptive_kernel_size`) and
/// `Normalizer16` compute them for one full-height pass. Adapted from
/// fast_image_resize (MIT OR Apache-2.0, see THIRD_PARTY_NOTICES.txt).
/// Exact equality with that pass is covered by the tests below, so a
/// fast_image_resize update that changes its weights fails them.
struct ConvolutionTaps {
    precision: u32,
    rows: Vec<RowTaps>,
    coefficients: Vec<i16>,
    next_coefficient: usize,
    max_span: usize,
}

impl ConvolutionTaps {
    fn new(
        source_height: u32,
        display_height: u32,
        filter: fn(f64) -> f64,
        support: f64,
    ) -> Result<Self, BandResizeError> {
        let in_size = f64::from(source_height);
        let scale = in_size / f64::from(display_height);
        let filter_scale = scale.max(1.0);
        let filter_radius = support * filter_scale;
        let window_size = filter_radius.ceil() as usize * 2 + 1;
        let recip_filter_scale = 1.0 / filter_scale;

        let weight_count = window_size
            .checked_mul(display_height as usize)
            .ok_or_else(|| "Banded resize weights overflow memory limits".to_owned())?;
        let mut weights: Vec<f64> = try_with_capacity(weight_count)?;
        let mut rows: Vec<RowTaps> = try_with_capacity(display_height as usize)?;
        let mut max_span = 0usize;
        for out_y in 0..display_height {
            let in_center = (f64::from(out_y) + 0.5) * scale;
            let window_start = (in_center - filter_radius).floor().max(0.0) as u32;
            let window_end = (in_center + filter_radius).ceil().min(in_size) as u32;
            let center = in_center - 0.5;
            let row_weights = weights.len();
            let mut start = window_start;
            let mut end = window_end;
            let mut sum = 0.0;
            for x in window_start..window_end {
                let weight = filter((f64::from(x) - center) * recip_filter_scale);
                if x == start && weight == 0.0 {
                    start += 1;
                } else {
                    weights.push(weight);
                    sum += weight;
                }
            }
            for &weight in weights[row_weights..].iter().rev() {
                if end <= start || weight != 0.0 {
                    break;
                }
                end -= 1;
            }
            if sum != 0.0 {
                for weight in &mut weights[row_weights..] {
                    *weight /= sum;
                }
            }
            // fast_image_resize keeps `window_size` weights per row, so a row
            // whose rounded window came out wider loses its last weights.
            let len = ((end - start) as usize).min(window_size);
            weights.truncate(row_weights + len);
            rows.push(RowTaps {
                window_start,
                start,
                len: len as u32,
            });
            max_span = max_span.max((window_end - window_start) as usize);
        }

        let max_weight = weights.iter().copied().fold(0.0, f64::max);
        let precision = normalizer_precision(max_weight);
        let quantum = f64::from(1i32 << precision);
        let mut coefficients: Vec<i16> = try_with_capacity(weights.len())?;
        coefficients.extend(
            weights
                .iter()
                .map(|&weight| (weight * quantum).round() as i16),
        );

        Ok(Self {
            precision,
            rows,
            coefficients,
            next_coefficient: 0,
            max_span,
        })
    }

    /// The weights of output row `y`. Rows are written in order and
    /// `VerticalTaps::advance` moves past each row's weights.
    fn row_coefficients(&self, y: u32) -> &[i16] {
        let len = self.rows[y as usize].len as usize;
        &self.coefficients[self.next_coefficient..self.next_coefficient + len]
    }
}

/// fast_image_resize's `Normalizer16` precision: the most fractional bits
/// that keep the largest weight within an i16.
fn normalizer_precision(max_weight: f64) -> u32 {
    const PRECISION_BITS: u32 = 32 - 8 - 2;
    const MAX_COEFFS_PRECISION: u32 = 16 - 1;
    let mut precision = 0;
    for candidate in 0..PRECISION_BITS {
        precision = candidate;
        let next_value = (max_weight * f64::from(1i32 << (precision + 1))).round() as i32;
        if next_value >= 1 << MAX_COEFFS_PRECISION {
            break;
        }
    }
    precision
}

/// One output row of the vertical pass with fast_image_resize's integer
/// arithmetic (i16 weights, i32 sums that start at half a rounding step, an
/// arithmetic shift and a clamp to u8), so it matches its SIMD and scalar
/// kernels bit for bit. `rows` holds the source rows `row_bytes` apart, one
/// per weight.
fn convolve_row(
    rows: &[u8],
    row_bytes: usize,
    coefficients: &[i16],
    precision: u32,
    output: &mut [u8],
) {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: the CPU supports AVX2.
        unsafe { convolve_row_avx2(rows, row_bytes, coefficients, precision, output) };
        return;
    }
    convolve_row_chunked::<16>(rows, row_bytes, coefficients, precision, output);
}

/// The same loop compiled for AVX2, where it vectorizes twice as wide, as
/// fast_image_resize's own kernel does.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
fn convolve_row_avx2(
    rows: &[u8],
    row_bytes: usize,
    coefficients: &[i16],
    precision: u32,
    output: &mut [u8],
) {
    convolve_row_chunked::<32>(rows, row_bytes, coefficients, precision, output);
}

/// Sums `CHUNK` columns at a time in registers; the compiler vectorizes the
/// inner loops.
#[inline(always)]
fn convolve_row_chunked<const CHUNK: usize>(
    rows: &[u8],
    row_bytes: usize,
    coefficients: &[i16],
    precision: u32,
    output: &mut [u8],
) {
    let initial = 1i32 << precision.saturating_sub(1);
    let (chunks, tail) = output[..row_bytes].as_chunks_mut::<CHUNK>();
    let tail_start = chunks.len() * CHUNK;
    for (index, chunk) in chunks.iter_mut().enumerate() {
        let x = index * CHUNK;
        let mut sums = [initial; CHUNK];
        for (tap, &coefficient) in coefficients.iter().enumerate() {
            let start = tap * row_bytes + x;
            let coefficient = i32::from(coefficient);
            for (sum, &value) in sums.iter_mut().zip(&rows[start..start + CHUNK]) {
                *sum += i32::from(value) * coefficient;
            }
        }
        for (pixel, sum) in chunk.iter_mut().zip(sums) {
            *pixel = (sum >> precision).clamp(0, 255) as u8;
        }
    }
    for (offset, pixel) in tail.iter_mut().enumerate() {
        let x = tail_start + offset;
        let mut sum = initial;
        for (tap, &coefficient) in coefficients.iter().enumerate() {
            sum += i32::from(rows[tap * row_bytes + x]) * i32::from(coefficient);
        }
        *pixel = (sum >> precision).clamp(0, 255) as u8;
    }
}

type FilterFn = fn(f64) -> f64;

/// The convolution filter and support radius fast_image_resize uses for
/// `resize::fast_resize_alg(filter)`, or `None` for Nearest.
fn convolution_filter(filter: CpuScaleFilter) -> Option<(FilterFn, f64)> {
    match filter {
        CpuScaleFilter::Nearest => None,
        CpuScaleFilter::Box => Some((box_filter as FilterFn, 0.5)),
        CpuScaleFilter::Bilinear => Some((bilinear_filter as FilterFn, 1.0)),
        CpuScaleFilter::Hamming => Some((hamming_filter as FilterFn, 1.0)),
        CpuScaleFilter::CatmullRom => Some((catmull_rom_filter as FilterFn, 2.0)),
        CpuScaleFilter::Mitchell => Some((mitchell_filter as FilterFn, 2.0)),
        CpuScaleFilter::Gaussian => Some((gaussian_filter as FilterFn, 3.0)),
        CpuScaleFilter::Lanczos2 => Some((lanczos2_filter as FilterFn, 2.0)),
        CpuScaleFilter::Lanczos3 => Some((lanczos3_filter as FilterFn, 3.0)),
    }
}

// fast_image_resize 6.0's filter functions, kept as written there so the
// weights match bit for bit.

fn box_filter(x: f64) -> f64 {
    if x > -0.5 && x <= 0.5 {
        1.0
    } else {
        0.0
    }
}

fn bilinear_filter(x: f64) -> f64 {
    let x = x.abs();
    if x < 1.0 {
        1.0 - x
    } else {
        0.0
    }
}

fn hamming_filter(x: f64) -> f64 {
    let x = x.abs();
    if x == 0.0 {
        1.0
    } else if x >= 1.0 {
        0.0
    } else {
        let x = x * PI;
        (0.54 + 0.46 * x.cos()) * x.sin() / x
    }
}

fn catmull_rom_filter(x: f64) -> f64 {
    const A: f64 = -0.5;
    let x = x.abs();
    if x < 1.0 {
        ((A + 2.) * x - (A + 3.)) * x * x + 1.
    } else if x < 2.0 {
        (((x - 5.) * x + 8.) * x - 4.) * A
    } else {
        0.0
    }
}

fn mitchell_filter(x: f64) -> f64 {
    let x = x.abs();
    if x < 1.0 {
        (7. * x / 6. - 2.) * x * x + 16. / 18.
    } else if x < 2.0 {
        ((2. - 7. * x / 18.) * x - 10. / 3.) * x + 16. / 9.
    } else {
        0.0
    }
}

fn gaussian_filter(x: f64) -> f64 {
    const R: f64 = 0.5;
    if (-3.0..3.0).contains(&x) {
        ((2.0 * PI).sqrt() * R).recip() * (-x.powi(2) / (2.0 * R.powi(2))).exp()
    } else {
        0.0
    }
}

fn lanczos3_filter(x: f64) -> f64 {
    if (-3.0..3.0).contains(&x) {
        sinc_filter(x) * sinc_filter(x / 3.)
    } else {
        0.0
    }
}

/// A zeroed buffer, or `OutOfMemory` instead of an abort when it cannot be
/// reserved.
fn try_zeroed(bytes: usize) -> Result<Vec<u8>, BandResizeError> {
    let mut buffer = try_with_capacity(bytes)?;
    buffer.resize(bytes, 0);
    Ok(buffer)
}

fn try_with_capacity<T>(len: usize) -> Result<Vec<T>, BandResizeError> {
    let mut buffer = Vec::new();
    buffer
        .try_reserve_exact(len)
        .map_err(|_| BandResizeError::OutOfMemory {
            bytes: len.saturating_mul(size_of::<T>()),
        })?;
    Ok(buffer)
}

/// Checked before anything is reserved, so an oversized target is a page
/// error up front.
fn reject_oversized_display(
    display_width: u32,
    display_height: u32,
) -> Result<(), BandResizeError> {
    let bytes = prepared_rgba_bytes(display_width, display_height);
    if bytes > MAX_DECODED_IMAGE_BYTES {
        return Err(BandResizeError::PreparedTooLarge { bytes });
    }
    Ok(())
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
        convolve_row, convolve_row_chunked, premultiply_rgba_in_place, try_with_capacity,
        try_zeroed, unpremultiply_rgba_in_place, BandResizeError, LumaBandResizer, RgbaBandResizer,
        BAND_ROWS,
    };
    use crate::worker::{DecodeOptions, PageError, PagePixels, PreparedPage};
    use fast_image_resize::{
        images::Image as FastImage, MulDiv, PixelType as FastPixelType,
        ResizeOptions as FastResizeOptions, Resizer as FastResizer,
    };
    use image::{DynamicImage, GrayImage, Luma, Rgba, RgbaImage};
    use suisuiview_state::state::CpuScaleFilter;

    use super::super::png::{prepare_image_with_png_rows, PngRowResult};
    use super::super::resize::{fast_resize_alg, resize_luma, resize_rgba};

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

    /// The former banded path: every source row resized horizontally into a
    /// `display_width x source_height` intermediate, then one vertical
    /// fast_image_resize pass. The horizontal pass works row by row, so
    /// running it on the whole image gives the rows the 64-row bands gave.
    /// The former path premultiplied from the first transparent row on;
    /// earlier rows were opaque, where premultiplying changes nothing.
    fn previous_banded_rgba(
        image: &RgbaImage,
        display_width: u32,
        display_height: u32,
        filter: CpuScaleFilter,
    ) -> Vec<u8> {
        let mut source = image.as_raw().clone();
        let premultiplied = filter != CpuScaleFilter::Nearest
            && source
                .as_chunks::<4>()
                .0
                .iter()
                .any(|pixel| pixel[3] != 255);
        if premultiplied {
            premultiply_rgba_in_place(&mut source);
        }
        let options = FastResizeOptions::new()
            .resize_alg(fast_resize_alg(filter))
            .use_alpha(false);
        let mut resizer = FastResizer::new();
        let source =
            FastImage::from_vec_u8(image.width(), image.height(), source, FastPixelType::U8x4)
                .unwrap();
        let mut intermediate = FastImage::new(display_width, image.height(), FastPixelType::U8x4);
        resizer
            .resize(&source, &mut intermediate, Some(&options))
            .unwrap();
        let mut destination = FastImage::new(display_width, display_height, FastPixelType::U8x4);
        resizer
            .resize(&intermediate, &mut destination, Some(&options))
            .unwrap();
        let mut pixels = destination.into_vec();
        if premultiplied {
            unpremultiply_rgba_in_place(&mut pixels);
        }
        pixels
    }

    fn previous_banded_luma(
        image: &GrayImage,
        display_width: u32,
        display_height: u32,
        filter: CpuScaleFilter,
    ) -> Vec<u8> {
        let rgba = RgbaImage::from_fn(image.width(), image.height(), |x, y| {
            let gray = image.get_pixel(x, y)[0];
            Rgba([gray, gray, gray, 255])
        });
        previous_banded_rgba(&rgba, display_width, display_height, filter)
            .as_chunks::<4>()
            .0
            .iter()
            .map(|pixel| pixel[0])
            .collect()
    }

    fn banded_luma(
        image: &GrayImage,
        display_width: u32,
        display_height: u32,
        filter: CpuScaleFilter,
    ) -> Vec<u8> {
        let mut resizer = LumaBandResizer::new(
            image.width(),
            image.height(),
            display_width,
            display_height,
            filter,
        )
        .unwrap();
        for row in image.as_raw().chunks_exact(image.width() as usize) {
            resizer.push_row(row).expect("push luma band row");
        }
        resizer.finish().expect("finish luma banded resize")
    }

    fn assert_rgba_matches_previous_path(image: &RgbaImage, targets: &[(u32, u32)], label: &str) {
        for filter in CpuScaleFilter::ALL {
            for &(display_width, display_height) in targets {
                let resizer = RgbaBandResizer::new(
                    image.width(),
                    image.height(),
                    display_width,
                    display_height,
                    filter,
                )
                .unwrap();
                let actual = push_rgba_rows(resizer, image);
                let expected = previous_banded_rgba(image, display_width, display_height, filter);
                assert!(
                    actual == expected,
                    "{label} {filter:?} {}x{}->{display_width}x{display_height}: max diff {}",
                    image.width(),
                    image.height(),
                    max_channel_diff(&actual, &expected)
                );
            }
        }
    }

    #[test]
    fn windowed_rgba_resize_is_bit_identical_to_the_full_height_pass() {
        let image = opaque_rgba_image(97, 523);
        // ~2.4x, ~7.5x and ~19x reductions, an unchanged width, an unchanged
        // height (rows are copied) and an enlargement.
        let targets = [
            (41, 221),
            (13, 70),
            (5, 27),
            (97, 300),
            (60, 523),
            (130, 700),
        ];
        assert_rgba_matches_previous_path(&image, &targets, "opaque");
    }

    #[test]
    fn windowed_rgba_resize_is_bit_identical_with_alpha() {
        let image = RgbaImage::from_fn(97, 523, |x, y| {
            let alpha = if y < 300 || x % 3 == 0 {
                255
            } else {
                (y % 256) as u8
            };
            Rgba([(x * 5 % 256) as u8, (y % 256) as u8, 64, alpha])
        });
        assert_rgba_matches_previous_path(&image, &[(41, 221), (13, 70)], "late alpha");
        let image = alpha_stripe_image(97, 523);
        assert_rgba_matches_previous_path(&image, &[(41, 221), (5, 27)], "alpha stripes");
    }

    #[test]
    fn windowed_rgba_resize_is_bit_identical_across_band_boundaries() {
        // Heights around the 64-row band, including one shorter than a band.
        for height in [1, 2, 63, 64, 65, 127, 128, 129, 200] {
            let image = opaque_rgba_image(37, height);
            let targets = [(9, (height / 3).max(1)), (17, (height / 7).max(1))];
            assert_rgba_matches_previous_path(&image, &targets, "band boundary");
        }
    }

    #[test]
    fn windowed_rgba_resize_is_bit_identical_at_large_reduction_ratios() {
        // ~33x and ~120x: every output row reads far more rows than one band.
        let image = screentone_image(40, 6000);
        assert_rgba_matches_previous_path(&image, &[(2, 180), (1, 50)], "large ratio");
    }

    #[test]
    fn windowed_luma_resize_is_bit_identical_to_the_full_height_pass() {
        let image = gray_image(101, 389);
        for filter in CpuScaleFilter::ALL {
            for (display_width, display_height) in [(43, 165), (7, 27), (101, 200), (50, 389)] {
                let actual = banded_luma(&image, display_width, display_height, filter);
                let expected = previous_banded_luma(&image, display_width, display_height, filter);
                assert!(
                    actual == expected,
                    "luma {filter:?} 101x389->{display_width}x{display_height}: max diff {}",
                    max_channel_diff(&actual, &expected)
                );
            }
        }
    }

    #[test]
    fn vertical_kernels_agree_with_a_scalar_sum() {
        // `convolve_row` takes the AVX2 build on CPUs that have it, so check
        // both chunk widths and the tails against a plain per-byte sum.
        let coefficients = [-1200i16, 9000, 21000, 9000, -1200, 700];
        let precision = 15;
        for row_bytes in [1, 15, 16, 33, 64, 100] {
            let rows: Vec<u8> = (0..row_bytes * coefficients.len())
                .map(|index| (index * 37 % 256) as u8)
                .collect();
            let expected: Vec<u8> = (0..row_bytes)
                .map(|x| {
                    let sum = coefficients
                        .iter()
                        .enumerate()
                        .fold(1i32 << (precision - 1), |sum, (tap, &k)| {
                            sum + i32::from(rows[tap * row_bytes + x]) * i32::from(k)
                        });
                    (sum >> precision).clamp(0, 255) as u8
                })
                .collect();
            let mut actual = vec![0u8; row_bytes];
            convolve_row(&rows, row_bytes, &coefficients, precision, &mut actual);
            assert_eq!(actual, expected, "dispatch, {row_bytes} bytes");
            convolve_row_chunked::<16>(&rows, row_bytes, &coefficients, precision, &mut actual);
            assert_eq!(actual, expected, "16-byte chunks, {row_bytes} bytes");
            convolve_row_chunked::<32>(&rows, row_bytes, &coefficients, precision, &mut actual);
            assert_eq!(actual, expected, "32-byte chunks, {row_bytes} bytes");
        }
    }

    #[test]
    fn crafted_huge_header_reserves_the_output_not_the_source_height() {
        // A ~100-byte PNG header can claim 100,000 x 100,000. The former path
        // reserved a 4096 x 100,000 intermediate (1.6 GB RGBA) before the
        // first row; now the window holds only the filter's rows.
        let (source, display) = (100_000, 4096);
        for filter in [
            CpuScaleFilter::Nearest,
            CpuScaleFilter::Hamming,
            CpuScaleFilter::Lanczos3,
        ] {
            let rgba = RgbaBandResizer::new(source, source, display, display, filter).unwrap();
            let output = display as usize * display as usize * 4;
            let band = BAND_ROWS as usize * source as usize * 4;
            let working = rgba.reserved_bytes() - output - band;
            assert!(
                working < 8 * 1024 * 1024,
                "RGBA {filter:?} reserved {working} working bytes"
            );

            let luma = LumaBandResizer::new(source, source, display, display, filter).unwrap();
            let output = display as usize * display as usize;
            let bands = BAND_ROWS as usize * (source as usize + display as usize) * 4;
            let working = luma.reserved_bytes() - output - bands;
            assert!(
                working < 4 * 1024 * 1024,
                "Luma {filter:?} reserved {working} working bytes"
            );
        }
    }

    #[test]
    fn oversized_display_is_a_page_error_before_any_buffer() {
        let expected = 16_384 * 16_384 * 4;
        for result in [
            RgbaBandResizer::new(100_000, 100_000, 16_384, 16_384, CpuScaleFilter::Hamming)
                .map(|_| ()),
            LumaBandResizer::new(100_000, 100_000, 16_384, 16_384, CpuScaleFilter::Hamming)
                .map(|_| ()),
        ] {
            match result {
                Err(BandResizeError::PreparedTooLarge { bytes }) => assert_eq!(bytes, expected),
                other => panic!("oversized display was not rejected: {other:?}"),
            }
        }
    }

    #[test]
    fn failed_reservation_is_an_error_not_an_abort() {
        assert!(matches!(
            try_zeroed(usize::MAX),
            Err(BandResizeError::OutOfMemory { bytes: usize::MAX })
        ));
        assert!(matches!(
            try_with_capacity::<f64>(usize::MAX / 2),
            Err(BandResizeError::OutOfMemory { .. })
        ));
        assert_eq!(
            PageError::from(BandResizeError::OutOfMemory { bytes: 7 }),
            PageError::PreparedTooLarge { bytes: 7 }
        );
    }

    #[test]
    fn tall_png_pages_decode_through_the_window_like_the_previous_path() {
        let options = DecodeOptions::default();
        let target = 1024;

        let rgba = RgbaImage::from_fn(96, 6000, |x, y| {
            let alpha = if y < 4000 {
                255
            } else {
                ((x * 7 + y) % 256) as u8
            };
            Rgba([
                (x * 3 % 256) as u8,
                (y % 251) as u8,
                ((x + y) % 256) as u8,
                alpha,
            ])
        });
        let page = sampled_png_page(
            &encode_png(DynamicImage::ImageRgba8(rgba.clone())),
            target,
            options,
        );
        let filter = options.scale_filter_for(96, 6000, 16, 1024);
        assert_eq!((page.display_width, page.display_height), (16, 1024));
        assert_eq!(
            page.pixels.as_slice(),
            previous_banded_rgba(&rgba, 16, 1024, filter).as_slice()
        );

        let gray = gray_image(128, 7000);
        let page = sampled_png_page(
            &encode_png(DynamicImage::ImageLuma8(gray.clone())),
            target,
            options,
        );
        let filter = options.scale_filter_for(128, 7000, 19, 1024);
        assert_eq!((page.display_width, page.display_height), (19, 1024));
        assert!(matches!(page.pixels, PagePixels::Luma(_)));
        assert_eq!(
            page.pixels.as_slice(),
            previous_banded_luma(&gray, 19, 1024, filter).as_slice()
        );
    }

    fn sampled_png_page(bytes: &[u8], target: u32, options: DecodeOptions) -> PreparedPage {
        match prepare_image_with_png_rows(bytes, target, options) {
            Ok(PngRowResult::Sampled(page)) => page,
            Ok(_) => panic!("tall PNG did not take the sampled row path"),
            Err(error) => panic!("tall PNG failed: {error:?}"),
        }
    }

    fn encode_png(image: DynamicImage) -> Vec<u8> {
        let mut cursor = std::io::Cursor::new(Vec::new());
        image
            .write_to(&mut cursor, image::ImageFormat::Png)
            .expect("encode PNG fixture");
        cursor.into_inner()
    }
}
