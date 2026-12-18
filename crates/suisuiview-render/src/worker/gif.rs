use super::{
    band_resize::RgbaBandResizer, clamp_target_long_edge, display_dimensions,
    prepared_page_from_rgba, reject_oversized_original, DecodeBackend, DecodeOptions, PageError,
    PreparedPage, GIF_SAMPLED_MIN_RATIO,
};
use gif::{ColorOutput as GifColorOutput, DecodeOptions as GifDecodeOptions};
use std::io::Cursor;

/// Stream GIF rows through a banded resize with the configured display filter.
/// The resize keeps the display-size output and the rows the filter still
/// needs, not a second full-size image.
pub(super) fn prepare_image_with_sampled_gif(
    bytes: &[u8],
    target_long_edge: u32,
    options: DecodeOptions,
) -> Result<Option<PreparedPage>, PageError> {
    if !is_gif(bytes) {
        return Ok(None);
    }

    let target_long_edge = clamp_target_long_edge(target_long_edge);
    let mut gif_options = GifDecodeOptions::new();
    gif_options.set_color_output(GifColorOutput::Indexed);
    let mut reader = gif_options
        .read_info(Cursor::new(bytes))
        .map_err(|error| error.to_string())?;
    let width = u32::from(reader.width());
    let height = u32::from(reader.height());
    reject_oversized_original(width, height)?;

    let (display_width, display_height) = display_dimensions(width, height, target_long_edge)?;
    if width.max(height) < target_long_edge * GIF_SAMPLED_MIN_RATIO {
        return Ok(None);
    }

    let global_palette = reader.global_palette().map(|palette| palette.to_vec());
    let Some(frame) = reader
        .read_next_frame()
        .map_err(|error| error.to_string())?
    else {
        return Ok(None);
    };
    if frame.left != 0
        || frame.top != 0
        || u32::from(frame.width) != width
        || u32::from(frame.height) != height
    {
        return Ok(None);
    }

    let palette = frame
        .palette
        .as_deref()
        .or(global_palette.as_deref())
        .ok_or_else(|| "GIF frame did not include a palette".to_owned())?;
    let rgba_palette = rgba_palette_lut(palette, frame.transparent);
    let raw = sample_indexed_gif_to_rgba(
        frame.buffer.as_ref(),
        &rgba_palette,
        width,
        height,
        display_width,
        display_height,
        options,
    )?;

    prepared_page_from_rgba(
        raw,
        width,
        height,
        display_width,
        display_height,
        target_long_edge,
        DecodeBackend::GifSampled,
    )
    .map(Some)
}

fn is_gif(bytes: &[u8]) -> bool {
    bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")
}

fn sample_indexed_gif_to_rgba(
    indices: &[u8],
    rgba_palette: &[[u8; 4]],
    width: u32,
    height: u32,
    display_width: u32,
    display_height: u32,
    options: DecodeOptions,
) -> Result<Vec<u8>, PageError> {
    let source_width = width as usize;
    let source_height = height as usize;
    let source_pixels = source_width
        .checked_mul(source_height)
        .ok_or_else(|| "GIF dimensions overflow memory limits".to_owned())?;
    if indices.len() != source_pixels {
        return Err("GIF frame buffer did not match dimensions"
            .to_owned()
            .into());
    }

    let resize_filter = options.scale_filter_for(width, height, display_width, display_height);
    let mut resizer =
        RgbaBandResizer::new(width, height, display_width, display_height, resize_filter)?;
    let rgba_row_bytes = source_width
        .checked_mul(4)
        .ok_or_else(|| "GIF RGBA row size overflows memory limits".to_owned())?;
    let mut rgba_row = vec![0u8; rgba_row_bytes];

    for source_y in 0..source_height {
        let source_row_start = source_y
            .checked_mul(source_width)
            .ok_or_else(|| "GIF source row offset overflows memory limits".to_owned())?;
        let source_row_end = source_row_start
            .checked_add(source_width)
            .ok_or_else(|| "GIF source row end overflows memory limits".to_owned())?;
        let source_row = &indices[source_row_start..source_row_end];
        for (&palette_index, rgba) in source_row.iter().zip(rgba_row.as_chunks_mut::<4>().0) {
            let Some(color) = rgba_palette.get(usize::from(palette_index)) else {
                return Err("GIF frame referenced a missing palette entry"
                    .to_owned()
                    .into());
            };
            rgba.copy_from_slice(color);
        }
        resizer.push_row(&rgba_row)?;
    }

    Ok(resizer.finish()?)
}

fn rgba_palette_lut(palette: &[u8], transparent: Option<u8>) -> Vec<[u8; 4]> {
    let transparent = transparent.map(usize::from);
    palette
        .as_chunks::<3>()
        .0
        .iter()
        .enumerate()
        .map(|(index, rgb)| {
            [
                rgb[0],
                rgb[1],
                rgb[2],
                if transparent == Some(index) { 0 } else { 255 },
            ]
        })
        .collect()
}
