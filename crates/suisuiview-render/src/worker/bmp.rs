use super::{
    band_resize::RgbaBandResizer, clamp_target_long_edge, display_dimensions,
    prepared_page_from_rgba, reject_oversized_original, DecodeBackend, DecodeOptions, PageError,
    PreparedPage, BMP_SAMPLED_MIN_RATIO,
};

/// Stream BMP rows through a banded resize with the configured display filter.
/// Working memory is the display-size output plus the rows the filter still
/// needs, not the full decoded image.
pub(super) fn prepare_image_with_sampled_bmp(
    bytes: &[u8],
    target_long_edge: u32,
    options: DecodeOptions,
) -> Result<Option<PreparedPage>, PageError> {
    let Some(header) = parse_bmp_header(bytes)? else {
        return Ok(None);
    };
    let target_long_edge = clamp_target_long_edge(target_long_edge);
    reject_oversized_original(header.width, header.height)?;

    let (display_width, display_height) =
        display_dimensions(header.width, header.height, target_long_edge)?;
    if header.width.max(header.height) < target_long_edge * BMP_SAMPLED_MIN_RATIO {
        return Ok(None);
    }

    let raw = sample_bmp_to_rgba(bytes, &header, display_width, display_height, options)?;
    prepared_page_from_rgba(
        raw,
        header.width,
        header.height,
        display_width,
        display_height,
        target_long_edge,
        DecodeBackend::BmpSampled,
    )
    .map(Some)
}

#[derive(Debug, Clone, Copy)]
struct BmpHeader {
    width: u32,
    height: u32,
    top_down: bool,
    bits_per_pixel: u16,
    pixel_offset: usize,
    row_stride: usize,
}

fn parse_bmp_header(bytes: &[u8]) -> Result<Option<BmpHeader>, String> {
    if bytes.len() < 54 || bytes[0] != b'B' || bytes[1] != b'M' {
        return Ok(None);
    }

    let pixel_offset = le_u32(bytes, 10)? as usize;
    let dib_header_size = le_u32(bytes, 14)?;
    if dib_header_size < 40 {
        return Ok(None);
    }

    let width = le_i32(bytes, 18)?;
    let raw_height = le_i32(bytes, 22)?;
    let planes = le_u16(bytes, 26)?;
    let bits_per_pixel = le_u16(bytes, 28)?;
    let compression = le_u32(bytes, 30)?;
    if width <= 0
        || raw_height == 0
        || raw_height == i32::MIN
        || planes != 1
        || !matches!(bits_per_pixel, 24 | 32)
        || compression != 0
    {
        return Ok(None);
    }

    let width = width as u32;
    let height = raw_height.unsigned_abs();
    let bytes_per_pixel = u32::from(bits_per_pixel / 8);
    let row_stride = bmp_row_stride(width, bits_per_pixel)?;
    let pixel_bytes = row_stride
        .checked_mul(height as usize)
        .ok_or_else(|| "BMP pixel data size overflows memory limits".to_owned())?;
    let required = pixel_offset
        .checked_add(pixel_bytes)
        .ok_or_else(|| "BMP pixel data offset overflows memory limits".to_owned())?;
    if bytes_per_pixel == 0 || required > bytes.len() {
        return Ok(None);
    }

    Ok(Some(BmpHeader {
        width,
        height,
        top_down: raw_height < 0,
        bits_per_pixel,
        pixel_offset,
        row_stride,
    }))
}

fn bmp_row_stride(width: u32, bits_per_pixel: u16) -> Result<usize, String> {
    let bits_per_row = u64::from(width)
        .checked_mul(u64::from(bits_per_pixel))
        .ok_or_else(|| "BMP row stride overflows memory limits".to_owned())?;
    let stride = bits_per_row.div_ceil(32) * 4;
    usize::try_from(stride).map_err(|_| "BMP row stride exceeds platform limits".to_owned())
}

fn sample_bmp_to_rgba(
    bytes: &[u8],
    header: &BmpHeader,
    display_width: u32,
    display_height: u32,
    options: DecodeOptions,
) -> Result<Vec<u8>, PageError> {
    let bytes_per_pixel = usize::from(header.bits_per_pixel / 8);
    let source_width = header.width as usize;
    let source_height = header.height as usize;
    let resize_filter =
        options.scale_filter_for(header.width, header.height, display_width, display_height);
    let mut resizer = RgbaBandResizer::new(
        header.width,
        header.height,
        display_width,
        display_height,
        resize_filter,
    )?;
    let rgba_row_bytes = source_width
        .checked_mul(4)
        .ok_or_else(|| "BMP RGBA row size overflows memory limits".to_owned())?;
    let mut rgba_row = vec![0u8; rgba_row_bytes];

    for source_y in 0..source_height {
        let row_y = if header.top_down {
            source_y
        } else {
            source_height - 1 - source_y
        };
        let row_offset = row_y
            .checked_mul(header.row_stride)
            .ok_or_else(|| "BMP row offset overflows memory limits".to_owned())?;
        let row_start = header
            .pixel_offset
            .checked_add(row_offset)
            .ok_or_else(|| "BMP row offset overflows memory limits".to_owned())?;
        let row_end = row_start
            .checked_add(header.row_stride)
            .ok_or_else(|| "BMP row end overflows memory limits".to_owned())?;
        if row_end > bytes.len() {
            return Err("BMP pixel data ended unexpectedly".to_owned().into());
        }
        let row = &bytes[row_start..row_end];
        match header.bits_per_pixel {
            24 | 32 => {
                for (source_x, rgba) in rgba_row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                    let source_offset = source_x * bytes_per_pixel;
                    rgba.copy_from_slice(&[
                        row[source_offset + 2],
                        row[source_offset + 1],
                        row[source_offset],
                        255,
                    ]);
                }
            }
            _ => {
                return Err("Unsupported BMP bit depth reached sampled path"
                    .to_owned()
                    .into())
            }
        }
        resizer.push_row(&rgba_row)?;
    }

    Ok(resizer.finish()?)
}

fn le_u16(bytes: &[u8], offset: usize) -> Result<u16, String> {
    let value = bytes
        .get(offset..offset + 2)
        .ok_or_else(|| "Unexpected end of image header".to_owned())?;
    Ok(u16::from_le_bytes([value[0], value[1]]))
}

fn le_u32(bytes: &[u8], offset: usize) -> Result<u32, String> {
    let value = bytes
        .get(offset..offset + 4)
        .ok_or_else(|| "Unexpected end of image header".to_owned())?;
    Ok(u32::from_le_bytes([value[0], value[1], value[2], value[3]]))
}

fn le_i32(bytes: &[u8], offset: usize) -> Result<i32, String> {
    let value = bytes
        .get(offset..offset + 4)
        .ok_or_else(|| "Unexpected end of image header".to_owned())?;
    Ok(i32::from_le_bytes([value[0], value[1], value[2], value[3]]))
}
