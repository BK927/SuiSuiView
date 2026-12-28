use crate::limits::{MAX_DECODED_IMAGE_BYTES, MAX_DECODE_DIMENSION};
use gif::{ColorOutput as GifColorOutput, DecodeOptions as GifDecodeOptions};
use image_webp::WebPDecoder;
use png::{
    BitDepth as PngBitDepth, ColorType as PngColorType, Decoder as PngDecoder,
    Transformations as PngTransformations,
};
use std::io::Cursor;
use zune_core::bytestream::ZCursor;
use zune_core::colorspace::ColorSpace;
use zune_core::options::DecoderOptions;
use zune_core::result::DecodingResult;
use zune_jpeg::JpegDecoder as ZuneJpegDecoder;
use zune_png::PngDecoder as ZunePngDecoder;

#[cfg(feature = "native-ai")]
mod pdfium_ai;
mod psd;

#[cfg(feature = "native-ai")]
pub use pdfium_ai::decode_pdfium_ai;
pub use psd::decode_zune_psd;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecoderFormat {
    Jpeg,
    Png,
    Webp,
    Gif,
    Bmp,
    Ico,
    Avif,
    Jxl,
    Svg,
    Psd,
    Clip,
    AiPdf,
    /// Decoded by a Windows codec (`format-wic`).
    Heif,
    JpegXr,
    CameraRaw,
}

pub struct DecodedRgba {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

impl DecodedRgba {
    /// Checks the dimensions against the backend limits and the buffer
    /// length against them.
    pub fn new(width: u32, height: u32, pixels: Vec<u8>) -> Result<Self, String> {
        ensure_backend_rgba_budget(width, height, "decoded RGBA output")?;
        checked_rgba_len(width, height)
            .and_then(|expected| expect_len(pixels.len(), expected, "RGBA"))?;
        Ok(Self {
            width,
            height,
            pixels,
        })
    }
}

/// The output of decoders that keep gray images at one byte per pixel.
pub enum DecodedPixels {
    Rgba(DecodedRgba),
    Luma {
        width: u32,
        height: u32,
        pixels: Vec<u8>,
    },
}

impl DecodedPixels {
    fn luma(width: u32, height: u32, pixels: Vec<u8>) -> Result<Self, String> {
        expect_len(pixels.len(), checked_pixel_count(width, height)?, "luma")?;
        Ok(Self::Luma {
            width,
            height,
            pixels,
        })
    }

    pub fn dimensions(&self) -> (u32, u32) {
        match self {
            Self::Rgba(decoded) => (decoded.width, decoded.height),
            Self::Luma { width, height, .. } => (*width, *height),
        }
    }

    pub fn into_rgba(self) -> Result<DecodedRgba, String> {
        match self {
            Self::Rgba(decoded) => Ok(decoded),
            Self::Luma {
                width,
                height,
                pixels,
            } => rgba_from_luma(pixels, width, height),
        }
    }
}

impl From<DecodedRgba> for DecodedPixels {
    fn from(decoded: DecodedRgba) -> Self {
        Self::Rgba(decoded)
    }
}

pub fn detect_format(bytes: &[u8]) -> Option<DecoderFormat> {
    if bytes.len() >= 3 && bytes[0] == 0xff && bytes[1] == 0xd8 && bytes[2] == 0xff {
        return Some(DecoderFormat::Jpeg);
    }
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some(DecoderFormat::Png);
    }
    if is_jxl_signature(bytes) {
        return Some(DecoderFormat::Jxl);
    }
    if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        return Some(DecoderFormat::Webp);
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some(DecoderFormat::Gif);
    }
    if bytes.len() >= 2 && &bytes[..2] == b"BM" {
        return Some(DecoderFormat::Bmp);
    }
    if bytes.len() >= 4 && &bytes[..4] == b"\0\0\x01\0" {
        return Some(DecoderFormat::Ico);
    }
    if is_avif_signature(bytes) {
        return Some(DecoderFormat::Avif);
    }
    if crate::formats::is_heif_container(bytes) {
        return Some(DecoderFormat::Heif);
    }
    if is_jpeg_xr_signature(bytes) {
        return Some(DecoderFormat::JpegXr);
    }
    if is_camera_raw_signature(bytes) {
        return Some(DecoderFormat::CameraRaw);
    }
    if bytes.starts_with(b"8BPS") {
        return Some(DecoderFormat::Psd);
    }
    if bytes.starts_with(b"CSFCHUNK") {
        return Some(DecoderFormat::Clip);
    }
    if is_pdf_signature(bytes) {
        return Some(DecoderFormat::AiPdf);
    }
    if is_svg_signature(bytes) {
        return Some(DecoderFormat::Svg);
    }
    None
}

/// Whether the bytes start with a plausible TGA header. TGA has no signature,
/// so this only counts where no signature of another format matches.
pub fn looks_like_tga(bytes: &[u8]) -> bool {
    let Some(header) = bytes.first_chunk::<18>() else {
        return false;
    };
    let (color_map, image_type, depth, descriptor) = (header[1], header[2], header[16], header[17]);
    let color_map_fits = match image_type {
        1 | 9 => color_map == 1,
        2 | 3 | 10 | 11 => color_map <= 1,
        _ => false,
    };
    color_map_fits
        && matches!(depth, 8 | 15 | 16 | 24 | 32)
        && header[12..14] != [0, 0]
        && header[14..16] != [0, 0]
        && descriptor & 0xC0 == 0
}

pub fn decode_zune_jpeg(bytes: &[u8]) -> Result<DecodedPixels, String> {
    let options = DecoderOptions::new_fast()
        .set_max_width(MAX_DECODE_DIMENSION as usize)
        .set_max_height(MAX_DECODE_DIMENSION as usize)
        .jpeg_set_out_colorspace(ColorSpace::RGBA);
    let mut decoder = ZuneJpegDecoder::new_with_options(ZCursor::new(bytes), options);
    decoder.decode_headers().map_err(|error| error.to_string())?;
    let (width, height) = dimensions_to_u32(decoder.dimensions())?;
    ensure_backend_rgba_budget(width, height, "JPEG output")?;
    if decoder.input_colorspace() == Some(ColorSpace::Luma) {
        decoder.set_options(options.jpeg_set_out_colorspace(ColorSpace::Luma));
        let pixels = decoder.decode().map_err(|error| error.to_string())?;
        return DecodedPixels::luma(width, height, pixels);
    }
    let pixels = decoder.decode().map_err(|error| error.to_string())?;
    let colorspace = decoder
        .output_colorspace()
        .ok_or_else(|| "zune-jpeg did not report output colorspace".to_owned())?;
    rgba_from_colorspace(pixels, colorspace, width, height).map(DecodedPixels::Rgba)
}

pub fn decode_png_crate(bytes: &[u8]) -> Result<DecodedPixels, String> {
    let limits = png::Limits {
        bytes: MAX_DECODED_IMAGE_BYTES,
    };
    let mut decoder = PngDecoder::new_with_limits(Cursor::new(bytes), limits);
    decoder.set_transformations(PngTransformations::normalize_to_color8());
    let mut reader = decoder.read_info().map_err(|error| error.to_string())?;
    ensure_backend_rgba_budget(reader.info().width, reader.info().height, "PNG output")?;
    let output_size = reader
        .output_buffer_size()
        .ok_or_else(|| "PNG output size exceeds platform limits".to_owned())?;
    ensure_backend_buffer_budget(output_size, "PNG output")?;
    let mut pixels = vec![0u8; output_size];
    let info = reader
        .next_frame(&mut pixels)
        .map_err(|error| error.to_string())?;
    pixels.truncate(info.buffer_size());
    decoded_png_pixels(
        pixels,
        info.color_type,
        info.bit_depth,
        info.width,
        info.height,
    )
}

pub fn decode_zune_png(bytes: &[u8]) -> Result<DecodedRgba, String> {
    let options = DecoderOptions::new_fast()
        .set_max_width(MAX_DECODE_DIMENSION as usize)
        .set_max_height(MAX_DECODE_DIMENSION as usize)
        .png_set_strip_to_8bit(true)
        .png_set_add_alpha_channel(true);
    let mut decoder = ZunePngDecoder::new_with_options(ZCursor::new(bytes), options);
    decoder.decode_headers().map_err(|error| error.to_string())?;
    let (width, height) = dimensions_to_u32(decoder.dimensions())?;
    ensure_backend_rgba_budget(width, height, "PNG output")?;
    let decoded = decoder.decode().map_err(|error| error.to_string())?;
    let DecodingResult::U8(pixels) = decoded else {
        return Err("zune-png returned a non-u8 decode result".to_owned());
    };
    let colorspace = decoder
        .colorspace()
        .ok_or_else(|| "zune-png did not report output colorspace".to_owned())?;
    rgba_from_colorspace(pixels, colorspace, width, height)
}

pub fn decode_image_webp(bytes: &[u8]) -> Result<DecodedRgba, String> {
    let mut decoder = WebPDecoder::new(Cursor::new(bytes)).map_err(|error| error.to_string())?;
    let (width, height) = decoder.dimensions();
    ensure_backend_rgba_budget(width, height, "WebP output")?;
    let has_alpha = decoder.has_alpha();
    let output_size = decoder
        .output_buffer_size()
        .ok_or_else(|| "WebP output size exceeds platform limits".to_owned())?;
    ensure_backend_buffer_budget(output_size, "WebP output")?;
    let mut pixels = vec![0u8; output_size];
    if decoder.is_animated() {
        decoder
            .read_frame(&mut pixels)
            .map_err(|error| error.to_string())?;
    } else {
        decoder
            .read_image(&mut pixels)
            .map_err(|error| error.to_string())?;
    }
    if has_alpha {
        DecodedRgba::new(width, height, pixels)
    } else {
        rgba_from_rgb(pixels, width, height)
    }
}

#[cfg(feature = "native-webp")]
pub fn decode_libwebp(bytes: &[u8]) -> Result<DecodedRgba, String> {
    let features = webp::BitstreamFeatures::new(bytes)
        .ok_or_else(|| "libwebp failed to read WebP bitstream features".to_owned())?;
    if features.has_animation() {
        return Err("libwebp still-image path rejected animated WebP".to_owned());
    }
    ensure_backend_rgba_budget(features.width(), features.height(), "WebP output")?;
    let decoder = webp::Decoder::new(bytes);
    let image = decoder
        .decode()
        .ok_or_else(|| "libwebp failed to decode image".to_owned())?;
    let width = image.width();
    let height = image.height();
    let pixels = image.to_vec();
    if image.is_alpha() {
        DecodedRgba::new(width, height, pixels)
    } else {
        rgba_from_rgb(pixels, width, height)
    }
}

#[cfg(feature = "native-webp")]
pub fn is_webp_animated(bytes: &[u8]) -> bool {
    webp::BitstreamFeatures::new(bytes).is_some_and(|features| features.has_animation())
}

#[cfg(not(feature = "native-webp"))]
pub fn is_webp_animated(bytes: &[u8]) -> bool {
    WebPDecoder::new(Cursor::new(bytes)).is_ok_and(|decoder| decoder.is_animated())
}

pub fn decode_gif_first_frame(bytes: &[u8]) -> Result<DecodedRgba, String> {
    let mut options = GifDecodeOptions::new();
    options.set_color_output(GifColorOutput::RGBA);
    let mut reader = options
        .read_info(Cursor::new(bytes))
        .map_err(|error| error.to_string())?;
    let width = u32::from(reader.width());
    let height = u32::from(reader.height());
    ensure_backend_rgba_budget(width, height, "GIF output")?;
    let frame = reader
        .read_next_frame()
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "GIF did not contain a frame".to_owned())?;
    let frame_width = u32::from(frame.width);
    let frame_height = u32::from(frame.height);
    expect_len(
        frame.buffer.len(),
        checked_pixel_count(frame_width, frame_height)? * 4,
        "GIF RGBA frame rectangle",
    )?;
    if frame.left == 0
        && frame.top == 0
        && frame_width == width
        && frame_height == height
        && frame
            .buffer
            .as_chunks::<4>()
            .0
            .iter()
            .all(|pixel| pixel[3] == 255)
    {
        return DecodedRgba::new(width, height, frame.buffer.to_vec());
    }

    let rgba_len = checked_rgba_len(width, height)?;
    let mut rgba = vec![0u8; rgba_len];
    overlay_gif_frame(&mut rgba, width, height, frame)?;
    DecodedRgba::new(width, height, rgba)
}

pub fn decode_bmp(bytes: &[u8]) -> Result<DecodedRgba, String> {
    let header = parse_bmp_file_header(bytes)?;
    let mut decoded = decode_bmp_pixels(bytes, &header)?;
    if header.bits_per_pixel == 32 {
        // The fourth byte of an uncompressed BMP file is unused; only icons
        // keep alpha there.
        set_opaque_alpha(&mut decoded.pixels);
    }
    Ok(decoded)
}

pub fn decode_ico(bytes: &[u8]) -> Result<DecodedRgba, String> {
    let entries = parse_ico_directory(bytes)?;
    let entry = entries
        .into_iter()
        .max_by_key(|entry| {
            (
                u64::from(entry.width) * u64::from(entry.height),
                entry.bit_count,
            )
        })
        .ok_or_else(|| "ICO did not contain an image entry".to_owned())?;
    let payload_end = entry
        .offset
        .checked_add(entry.size)
        .ok_or_else(|| "ICO payload offset overflows memory limits".to_owned())?;
    let payload = bytes
        .get(entry.offset..payload_end)
        .ok_or_else(|| "ICO payload points outside the file".to_owned())?;

    if payload.starts_with(b"\x89PNG\r\n\x1a\n") {
        decode_png_crate(payload).and_then(DecodedPixels::into_rgba)
    } else {
        let header = parse_dib_header(payload, 0, 0, Some(entry.width), Some(entry.height))?;
        decode_bmp_pixels(payload, &header)
    }
}

#[cfg(feature = "native-avif")]
pub fn decode_libavif(bytes: &[u8]) -> Result<DecodedRgba, String> {
    let pixels = libavif::decode_rgb(bytes).map_err(|error| error.to_string())?;
    let width = pixels.width();
    let height = pixels.height();
    DecodedRgba::new(width, height, pixels.to_vec())
}

fn decoded_png_pixels(
    pixels: Vec<u8>,
    color_type: PngColorType,
    bit_depth: PngBitDepth,
    width: u32,
    height: u32,
) -> Result<DecodedPixels, String> {
    if bit_depth != PngBitDepth::Eight {
        return Err("PNG direct candidate expected normalized 8-bit output".to_owned());
    }
    match color_type {
        PngColorType::Grayscale => return DecodedPixels::luma(width, height, pixels),
        PngColorType::GrayscaleAlpha => rgba_from_luma_alpha(pixels, width, height),
        PngColorType::Rgb => rgba_from_rgb(pixels, width, height),
        PngColorType::Rgba => DecodedRgba::new(width, height, pixels),
        PngColorType::Indexed => Err("Indexed PNG was not expanded to RGB".to_owned()),
    }
    .map(DecodedPixels::Rgba)
}

fn rgba_from_colorspace(
    pixels: Vec<u8>,
    colorspace: ColorSpace,
    width: u32,
    height: u32,
) -> Result<DecodedRgba, String> {
    match colorspace {
        ColorSpace::RGB => rgba_from_rgb(pixels, width, height),
        ColorSpace::RGBA => DecodedRgba::new(width, height, pixels),
        ColorSpace::Luma => rgba_from_luma(pixels, width, height),
        ColorSpace::LumaA => rgba_from_luma_alpha(pixels, width, height),
        ColorSpace::BGR => rgba_from_bgr(pixels, width, height),
        ColorSpace::BGRA => rgba_from_bgra(pixels, width, height),
        other => Err(format!("unsupported zune output colorspace: {other:?}")),
    }
}

pub fn rgba_from_rgb(pixels: Vec<u8>, width: u32, height: u32) -> Result<DecodedRgba, String> {
    let pixel_count = checked_pixel_count(width, height)?;
    expect_len(pixels.len(), pixel_count * 3, "RGB")?;
    let mut rgba = Vec::with_capacity(checked_rgba_len(width, height)?);
    for rgb in pixels.as_chunks::<3>().0 {
        rgba.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
    }
    DecodedRgba::new(width, height, rgba)
}

fn rgba_from_bgr(pixels: Vec<u8>, width: u32, height: u32) -> Result<DecodedRgba, String> {
    let pixel_count = checked_pixel_count(width, height)?;
    expect_len(pixels.len(), pixel_count * 3, "BGR")?;
    let mut rgba = Vec::with_capacity(checked_rgba_len(width, height)?);
    for bgr in pixels.as_chunks::<3>().0 {
        rgba.extend_from_slice(&[bgr[2], bgr[1], bgr[0], 255]);
    }
    DecodedRgba::new(width, height, rgba)
}

fn rgba_from_bgra(pixels: Vec<u8>, width: u32, height: u32) -> Result<DecodedRgba, String> {
    let rgba_len = checked_rgba_len(width, height)?;
    expect_len(pixels.len(), rgba_len, "BGRA")?;
    let mut rgba = Vec::with_capacity(rgba_len);
    for bgra in pixels.as_chunks::<4>().0 {
        rgba.extend_from_slice(&[bgra[2], bgra[1], bgra[0], bgra[3]]);
    }
    DecodedRgba::new(width, height, rgba)
}

pub fn rgba_from_luma(pixels: Vec<u8>, width: u32, height: u32) -> Result<DecodedRgba, String> {
    let pixel_count = checked_pixel_count(width, height)?;
    expect_len(pixels.len(), pixel_count, "luma")?;
    let mut rgba = Vec::with_capacity(checked_rgba_len(width, height)?);
    for gray in pixels {
        rgba.extend_from_slice(&[gray, gray, gray, 255]);
    }
    DecodedRgba::new(width, height, rgba)
}

pub fn rgba_from_luma_alpha(
    pixels: Vec<u8>,
    width: u32,
    height: u32,
) -> Result<DecodedRgba, String> {
    let pixel_count = checked_pixel_count(width, height)?;
    expect_len(pixels.len(), pixel_count * 2, "luma-alpha")?;
    let mut rgba = Vec::with_capacity(checked_rgba_len(width, height)?);
    for pair in pixels.as_chunks::<2>().0 {
        rgba.extend_from_slice(&[pair[0], pair[0], pair[0], pair[1]]);
    }
    DecodedRgba::new(width, height, rgba)
}

#[derive(Debug, Clone, Copy)]
struct BmpHeader {
    width: u32,
    height: u32,
    top_down: bool,
    bits_per_pixel: u16,
    pixel_offset: usize,
    row_stride: usize,
    mask_offset: Option<usize>,
    mask_stride: usize,
}

fn parse_bmp_file_header(bytes: &[u8]) -> Result<BmpHeader, String> {
    if bytes.len() < 54 || bytes[0] != b'B' || bytes[1] != b'M' {
        return Err("not a BMP file".to_owned());
    }

    let pixel_offset = le_u32(bytes, 10)? as usize;
    parse_dib_header(bytes, 14, pixel_offset, None, None)
}

fn parse_dib_header(
    bytes: &[u8],
    dib_offset: usize,
    pixel_offset: usize,
    expected_width: Option<u32>,
    expected_height: Option<u32>,
) -> Result<BmpHeader, String> {
    if bytes.len() < dib_offset.saturating_add(40) {
        return Err("DIB header is too short".to_owned());
    }

    let dib_header_size = le_u32(bytes, dib_offset)? as usize;
    if dib_header_size < 40 || dib_offset.saturating_add(dib_header_size) > bytes.len() {
        return Err("unsupported DIB header size".to_owned());
    }

    let width = le_i32(bytes, dib_offset + 4)?;
    let raw_height = le_i32(bytes, dib_offset + 8)?;
    let planes = le_u16(bytes, dib_offset + 12)?;
    let bits_per_pixel = le_u16(bytes, dib_offset + 14)?;
    let compression = le_u32(bytes, dib_offset + 16)?;
    if width <= 0
        || raw_height == 0
        || raw_height == i32::MIN
        || planes != 1
        || !matches!(bits_per_pixel, 24 | 32)
        || compression != 0
    {
        return Err("unsupported BMP variant".to_owned());
    }

    let width = width as u32;
    let mut height = raw_height.unsigned_abs();
    if let Some(expected_height) = expected_height {
        if height == expected_height.saturating_mul(2) {
            height = expected_height;
        } else if height != expected_height {
            return Err("ICO DIB height did not match directory entry".to_owned());
        }
    }
    if let Some(expected_width) = expected_width {
        if width != expected_width {
            return Err("ICO DIB width did not match directory entry".to_owned());
        }
    }

    let row_stride = bmp_row_stride(width, bits_per_pixel)?;
    let pixel_offset = if pixel_offset == 0 {
        dib_offset + dib_header_size
    } else {
        pixel_offset
    };
    let pixel_bytes = row_stride
        .checked_mul(height as usize)
        .ok_or_else(|| "BMP pixel data size overflows memory limits".to_owned())?;
    let pixel_end = pixel_offset
        .checked_add(pixel_bytes)
        .ok_or_else(|| "BMP pixel data offset overflows memory limits".to_owned())?;
    if pixel_end > bytes.len() {
        return Err("BMP pixel data ended unexpectedly".to_owned());
    }

    let mask_stride = bmp_mask_stride(width)?;
    let mask_offset = if expected_height.is_some() {
        let mask_bytes = mask_stride
            .checked_mul(height as usize)
            .ok_or_else(|| "BMP mask size overflows memory limits".to_owned())?;
        let mask_end = pixel_end
            .checked_add(mask_bytes)
            .ok_or_else(|| "BMP mask offset overflows memory limits".to_owned())?;
        (mask_end <= bytes.len()).then_some(pixel_end)
    } else {
        None
    };

    Ok(BmpHeader {
        width,
        height,
        top_down: raw_height < 0,
        bits_per_pixel,
        pixel_offset,
        row_stride,
        mask_offset,
        mask_stride,
    })
}

fn decode_bmp_pixels(bytes: &[u8], header: &BmpHeader) -> Result<DecodedRgba, String> {
    ensure_backend_rgba_budget(header.width, header.height, "BMP output")?;
    let rgba_len = checked_rgba_len(header.width, header.height)?;
    let bytes_per_pixel = usize::from(header.bits_per_pixel / 8);
    let mut rgba = vec![0u8; rgba_len];
    let mut saw_source_alpha = false;
    let source_width = header.width as usize;
    let source_height = header.height as usize;

    for out_y in 0..source_height {
        let source_y = if header.top_down {
            out_y
        } else {
            source_height - 1 - out_y
        };
        let row_start = header
            .pixel_offset
            .checked_add(source_y.saturating_mul(header.row_stride))
            .ok_or_else(|| "BMP row offset overflows memory limits".to_owned())?;

        for x in 0..source_width {
            let source_offset = row_start
                .checked_add(x.saturating_mul(bytes_per_pixel))
                .ok_or_else(|| "BMP pixel offset overflows memory limits".to_owned())?;
            if source_offset + bytes_per_pixel > bytes.len() {
                return Err("BMP pixel data ended unexpectedly".to_owned());
            }

            let target_offset = (out_y * source_width + x) * 4;
            rgba[target_offset] = bytes[source_offset + 2];
            rgba[target_offset + 1] = bytes[source_offset + 1];
            rgba[target_offset + 2] = bytes[source_offset];
            rgba[target_offset + 3] = if bytes_per_pixel == 4 {
                bytes[source_offset + 3]
            } else {
                255
            };
            if header.bits_per_pixel == 32 && bytes[source_offset + 3] != 0 {
                saw_source_alpha = true;
            }
        }
    }

    if header.bits_per_pixel == 32 && !saw_source_alpha && header.mask_offset.is_none() {
        set_opaque_alpha(&mut rgba);
    }
    if header.mask_offset.is_some() && !(header.bits_per_pixel == 32 && saw_source_alpha) {
        apply_alpha_mask(bytes, header, &mut rgba)?;
    }

    DecodedRgba::new(header.width, header.height, rgba)
}

fn set_opaque_alpha(rgba: &mut [u8]) {
    for pixel in rgba.as_chunks_mut::<4>().0 {
        pixel[3] = 255;
    }
}

fn apply_alpha_mask(bytes: &[u8], header: &BmpHeader, rgba: &mut [u8]) -> Result<(), String> {
    let Some(mask_offset) = header.mask_offset else {
        return Ok(());
    };
    let source_width = header.width as usize;
    let source_height = header.height as usize;

    for out_y in 0..source_height {
        let source_y = if header.top_down {
            out_y
        } else {
            source_height - 1 - out_y
        };
        let mask_row = mask_offset
            .checked_add(source_y.saturating_mul(header.mask_stride))
            .ok_or_else(|| "BMP mask row offset overflows memory limits".to_owned())?;
        for x in 0..source_width {
            let mask_byte = mask_row + x / 8;
            if mask_byte >= bytes.len() {
                return Err("BMP mask ended unexpectedly".to_owned());
            }
            let target_offset = (out_y * source_width + x) * 4 + 3;
            let transparent = bytes[mask_byte] & (0x80 >> (x % 8)) != 0;
            rgba[target_offset] = if transparent { 0 } else { 255 };
        }
    }

    Ok(())
}

fn overlay_gif_frame(
    canvas: &mut [u8],
    canvas_width: u32,
    canvas_height: u32,
    frame: &gif::Frame<'_>,
) -> Result<(), String> {
    let frame_width = u32::from(frame.width);
    let frame_height = u32::from(frame.height);
    let left = u32::from(frame.left);
    let top = u32::from(frame.top);
    if left.saturating_add(frame_width) > canvas_width
        || top.saturating_add(frame_height) > canvas_height
    {
        return Err("GIF frame rectangle extends outside logical canvas".to_owned());
    }
    expect_len(
        frame.buffer.len(),
        checked_pixel_count(frame_width, frame_height)? * 4,
        "GIF RGBA frame rectangle",
    )?;

    let canvas_width = canvas_width as usize;
    let frame_width = frame_width as usize;
    for y in 0..frame_height as usize {
        for x in 0..frame_width {
            let source = (y * frame_width + x) * 4;
            if frame.buffer[source + 3] == 0 {
                continue;
            }
            let target = ((top as usize + y) * canvas_width + left as usize + x) * 4;
            canvas[target..target + 4].copy_from_slice(&frame.buffer[source..source + 4]);
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy)]
struct IcoEntry {
    width: u32,
    height: u32,
    bit_count: u16,
    size: usize,
    offset: usize,
}

fn parse_ico_directory(bytes: &[u8]) -> Result<Vec<IcoEntry>, String> {
    if bytes.len() < 6 || &bytes[0..4] != b"\0\0\x01\0" {
        return Err("not an ICO file".to_owned());
    }

    let count = usize::from(le_u16(bytes, 4)?);
    let table_bytes = count
        .checked_mul(16)
        .and_then(|value| value.checked_add(6))
        .ok_or_else(|| "ICO directory size overflows memory limits".to_owned())?;
    if count == 0 || table_bytes > bytes.len() {
        return Err("ICO directory is truncated".to_owned());
    }

    let mut entries = Vec::with_capacity(count);
    for index in 0..count {
        let offset = 6 + index * 16;
        let width = ico_dimension(bytes[offset]);
        let height = ico_dimension(bytes[offset + 1]);
        let bit_count = le_u16(bytes, offset + 6)?;
        let size = le_u32(bytes, offset + 8)? as usize;
        let image_offset = le_u32(bytes, offset + 12)? as usize;
        if width == 0 || height == 0 || size == 0 {
            continue;
        }
        entries.push(IcoEntry {
            width,
            height,
            bit_count,
            size,
            offset: image_offset,
        });
    }

    Ok(entries)
}

fn ico_dimension(value: u8) -> u32 {
    if value == 0 {
        256
    } else {
        u32::from(value)
    }
}

fn dimensions_to_u32(dimensions: Option<(usize, usize)>) -> Result<(u32, u32), String> {
    let (width, height) =
        dimensions.ok_or_else(|| "decoder did not report dimensions".to_owned())?;
    let width = u32::try_from(width).map_err(|_| "width exceeds u32".to_owned())?;
    let height = u32::try_from(height).map_err(|_| "height exceeds u32".to_owned())?;
    Ok((width, height))
}

pub fn checked_pixel_count(width: u32, height: u32) -> Result<usize, String> {
    let width = usize::try_from(width).map_err(|_| "width exceeds platform limits".to_owned())?;
    let height =
        usize::try_from(height).map_err(|_| "height exceeds platform limits".to_owned())?;
    if width > MAX_DECODE_DIMENSION as usize || height > MAX_DECODE_DIMENSION as usize {
        return Err(format!(
            "image dimensions exceed backend limit: {width}x{height}"
        ));
    }
    width
        .checked_mul(height)
        .ok_or_else(|| "image dimensions overflow memory limits".to_owned())
}

fn checked_rgba_len(width: u32, height: u32) -> Result<usize, String> {
    checked_pixel_count(width, height)?
        .checked_mul(4)
        .ok_or_else(|| "RGBA buffer length overflows memory limits".to_owned())
}

pub fn ensure_backend_rgba_budget(width: u32, height: u32, label: &str) -> Result<(), String> {
    let bytes = checked_rgba_len(width, height)?;
    ensure_backend_buffer_budget(bytes, label)
}

fn ensure_backend_buffer_budget(bytes: usize, label: &str) -> Result<(), String> {
    if bytes > MAX_DECODED_IMAGE_BYTES {
        return Err(format!(
            "{label} is too large: {:.1} MB",
            bytes as f32 / (1024.0 * 1024.0)
        ));
    }
    Ok(())
}

pub fn expect_len(actual: usize, expected: usize, label: &str) -> Result<(), String> {
    if actual == expected {
        Ok(())
    } else {
        Err(format!(
            "{label} buffer length mismatch: expected {expected}, got {actual}"
        ))
    }
}

fn bmp_row_stride(width: u32, bits_per_pixel: u16) -> Result<usize, String> {
    let bits_per_row = u64::from(width)
        .checked_mul(u64::from(bits_per_pixel))
        .ok_or_else(|| "BMP row stride overflows memory limits".to_owned())?;
    let stride = bits_per_row.div_ceil(32) * 4;
    usize::try_from(stride).map_err(|_| "BMP row stride exceeds platform limits".to_owned())
}

fn bmp_mask_stride(width: u32) -> Result<usize, String> {
    let stride = u64::from(width).div_ceil(32) * 4;
    usize::try_from(stride).map_err(|_| "BMP mask stride exceeds platform limits".to_owned())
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

fn is_avif_signature(bytes: &[u8]) -> bool {
    if bytes.len() < 12 || &bytes[4..8] != b"ftyp" {
        return false;
    }
    let brands = &bytes[8..bytes.len().min(32)];
    brands
        .chunks(4)
        .any(|brand| matches!(brand, b"avif" | b"avis"))
}

/// A bare codestream or the ISO BMFF container.
fn is_jxl_signature(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0xFF, 0x0A])
        || bytes.starts_with(&[
            0x00, 0x00, 0x00, 0x0C, b'J', b'X', b'L', b' ', 0x0D, 0x0A, 0x87, 0x0A,
        ])
}

fn is_pdf_signature(bytes: &[u8]) -> bool {
    bytes.starts_with(b"%PDF-")
}

/// JPEG XR (HD Photo): little-endian TIFF-like header with 0xBC.
fn is_jpeg_xr_signature(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0x49, 0x49, 0xBC])
}

/// Camera RAW files by their own signatures, or TIFF-structured RAW (DNG,
/// NEF, ARW, PEF, SR2, ...) by an IFD0 that names a DNG version, or a camera
/// make together with sub-IFDs that hold the sensor data. Such files would
/// otherwise reach the TIFF decoder, which shows the small IFD0 preview.
fn is_camera_raw_signature(bytes: &[u8]) -> bool {
    if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" && &bytes[8..12] == b"crx " {
        return true; // CR3
    }
    if bytes.starts_with(b"FUJIFILMCCD-RAW")
        || bytes.starts_with(b"IIRO")
        || bytes.starts_with(b"IIRS")
        || bytes.starts_with(b"MMOR")
        || bytes.starts_with(b"IIU\0")
        || bytes.get(6..14) == Some(b"HEAPCCDR".as_slice())
    {
        return true; // RAF, ORF, RW2/RAW, CRW
    }
    let little = bytes.starts_with(b"II*\0");
    if !little && !bytes.starts_with(b"MM\0*") {
        return false;
    }
    if little && bytes.get(8..10) == Some(b"CR".as_slice()) {
        return true; // CR2
    }
    let u16_at = |offset: usize| {
        let pair: [u8; 2] = bytes.get(offset..offset + 2)?.try_into().ok()?;
        Some(if little {
            u16::from_le_bytes(pair)
        } else {
            u16::from_be_bytes(pair)
        })
    };
    let Some(ifd) = bytes.get(4..8).and_then(|quad| {
        let quad: [u8; 4] = quad.try_into().ok()?;
        usize::try_from(if little {
            u32::from_le_bytes(quad)
        } else {
            u32::from_be_bytes(quad)
        })
        .ok()
    }) else {
        return false;
    };
    let Some(count) = u16_at(ifd) else {
        return false;
    };
    let (mut make, mut sub_ifds) = (false, false);
    for entry in 0..usize::from(count.min(512)) {
        match u16_at(ifd + 2 + entry * 12) {
            Some(0xC612) => return true, // DNGVersion
            Some(0x010F) => make = true,
            Some(0x014A) => sub_ifds = true,
            Some(_) => {}
            None => break,
        }
    }
    make && sub_ifds
}

/// Prolog, comments and a DOCTYPE can come before the root `<svg>` element;
/// SVGZ is probed through a bounded inflate of its start.
const SVG_PROBE_BYTES: usize = 1024 * 1024;
/// The first SVGZ inflate step; later steps double up to `SVG_PROBE_BYTES`.
const SVGZ_FIRST_PROBE_BYTES: usize = 4 * 1024;

fn is_svg_signature(bytes: &[u8]) -> bool {
    if bytes.starts_with(&[0x1F, 0x8B]) {
        return svgz_signature_len(bytes).is_some();
    }
    is_svg_text(bytes)
}

/// Inflates the start of a gzip stream in doubling steps and returns how many
/// bytes were inflated when the text so far is recognized as SVG. A prefix
/// that passes the check passes whatever follows it, so stopping early
/// changes no answer; anything else is still read up to `SVG_PROBE_BYTES`.
fn svgz_signature_len(bytes: &[u8]) -> Option<usize> {
    use std::io::Read;
    let mut inflated = flate2::read::GzDecoder::new(bytes).take(SVG_PROBE_BYTES as u64);
    let mut prefix = Vec::new();
    let mut step_end = SVGZ_FIRST_PROBE_BYTES;
    loop {
        let wanted = step_end - prefix.len();
        prefix.reserve_exact(wanted);
        // A short or damaged stream still leaves what it inflated.
        let filled = matches!(
            (&mut inflated).take(wanted as u64).read_to_end(&mut prefix),
            Ok(read) if read == wanted
        );
        if is_svg_text(&prefix) {
            return Some(prefix.len());
        }
        if !filled || step_end == SVG_PROBE_BYTES {
            return None;
        }
        step_end = (step_end * 2).min(SVG_PROBE_BYTES);
    }
}

fn is_svg_text(bytes: &[u8]) -> bool {
    let probe = &bytes[..bytes.len().min(SVG_PROBE_BYTES)];
    // The probe may end inside a multi-byte character.
    let text = match std::str::from_utf8(probe) {
        Ok(text) => text,
        Err(error) => std::str::from_utf8(&probe[..error.valid_up_to()]).unwrap_or_default(),
    };
    is_svg_prolog_and_root(text)
}

fn is_svg_prolog_and_root(text: &str) -> bool {
    let mut rest = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    loop {
        rest = rest.trim_start_matches(char::is_whitespace);
        if let Some(after) = rest.strip_prefix("<?") {
            let Some(end) = after.find("?>") else {
                return false;
            };
            rest = &after[end + 2..];
        } else if let Some(after) = rest.strip_prefix("<!--") {
            let Some(end) = after.find("-->") else {
                return false;
            };
            rest = &after[end + 3..];
        } else if let Some(after) = rest.strip_prefix("<!DOCTYPE") {
            if !after.chars().next().is_some_and(char::is_whitespace) {
                return false;
            }
            let Some(end) = doctype_end(after) else {
                return false;
            };
            rest = &after[end..];
        } else {
            break;
        }
    }
    is_svg_root(rest)
}

fn doctype_end(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut index = 0;
    let mut subset_depth = 0usize;
    let mut quote = None;
    while index < bytes.len() {
        let byte = bytes[index];
        if let Some(active_quote) = quote {
            if byte == active_quote {
                quote = None;
            }
            index += 1;
            continue;
        }
        if matches!(byte, b'"' | b'\'') {
            quote = Some(byte);
            index += 1;
            continue;
        }
        if bytes[index..].starts_with(b"<!--") {
            let end = text[index + 4..].find("-->")?;
            index += 4 + end + 3;
            continue;
        }
        if bytes[index..].starts_with(b"<?") {
            let end = text[index + 2..].find("?>")?;
            index += 2 + end + 2;
            continue;
        }
        match byte {
            b'[' => subset_depth += 1,
            b']' if subset_depth > 0 => subset_depth -= 1,
            b'>' if subset_depth == 0 => return Some(index + 1),
            _ => {}
        }
        index += 1;
    }
    None
}

fn is_svg_root(text: &str) -> bool {
    let Some(rest) = text.strip_prefix('<') else {
        return false;
    };
    let Some(name_end) = rest.find(|ch: char| ch.is_whitespace() || matches!(ch, '>' | '/')) else {
        return false;
    };
    let name = &rest[..name_end];
    if name == "svg" {
        return true;
    }
    let Some((prefix, local)) = name.split_once(':') else {
        return false;
    };
    local == "svg" && is_xml_name(prefix)
}

fn is_xml_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    is_xml_name_start(first) && chars.all(is_xml_name_char)
}

fn is_xml_name_start(ch: char) -> bool {
    ch == '_' || ch.is_alphabetic()
}

fn is_xml_name_char(ch: char) -> bool {
    is_xml_name_start(ch) || ch.is_alphanumeric() || matches!(ch, '-' | '.' | '\u{B7}')
}

#[cfg(test)]
mod decode_tests;
#[cfg(test)]
mod detect_tests;
