//! JPEG XL through jxl-oxide (`format-jxl`): the first frame as 8-bit RGBA.

use jxl_oxide::{AllocTracker, EnumColourEncoding, JxlImage, RenderingIntent};
use std::io::Cursor;
use suisuiview_foundation::decoder_backend::{
    checked_pixel_count, ensure_backend_rgba_budget, expect_len, rgba_from_luma,
    rgba_from_luma_alpha, rgba_from_rgb, DecodedRgba,
};

/// Bound on jxl-oxide's sample buffers. A page at the 256 MiB RGBA output
/// limit needs about 1 GiB of f32 planes; a file asking for more fails
/// instead of exhausting memory.
const ALLOC_LIMIT_BYTES: usize = 1 << 30;

pub struct DecodedJxl {
    pub rgba: DecodedRgba,
    /// The image's orientation (EXIF numbering, 1-8), already applied to
    /// `rgba` as JPEG XL decoders do by default.
    pub orientation: u32,
}

/// `to_srgb` converts through Little CMS like the embedded-ICC setting does
/// for other formats. HDR (PQ/HLG) and CMYK images are always converted:
/// jxl-oxide tone-maps HDR to SDR (BT.2408) on the way to sRGB.
pub fn decode_jxl(bytes: &[u8], to_srgb: bool) -> Result<DecodedJxl, String> {
    let mut image = JxlImage::builder()
        .alloc_tracker(AllocTracker::with_limit(ALLOC_LIMIT_BYTES))
        .read(Cursor::new(bytes))
        .map_err(|error| format!("JPEG XL: {error}"))?;
    ensure_backend_rgba_budget(image.width(), image.height(), "JPEG XL output")?;
    if to_srgb || image.hdr_type().is_some() || image.pixel_format().has_black() {
        image.request_color_encoding(EnumColourEncoding::srgb(RenderingIntent::Perceptual));
    }
    if image.num_loaded_keyframes() == 0 {
        return Err("JPEG XL data ended before its first frame".to_owned());
    }
    let associated_alpha = image
        .image_header()
        .metadata
        .ec_info
        .iter()
        .find(|channel| channel.is_alpha())
        .and_then(|channel| channel.alpha_associated())
        .unwrap_or(false);

    let render = image
        .render_frame(0)
        .map_err(|error| format!("JPEG XL: {error}"))?;
    let mut stream = render.stream();
    let (width, height) = (stream.width(), stream.height());
    let channels = stream.channels() as usize;
    ensure_backend_rgba_budget(width, height, "JPEG XL output")?;
    let sample_count = checked_pixel_count(width, height)?
        .checked_mul(channels)
        .ok_or_else(|| "JPEG XL output overflows memory limits".to_owned())?;
    let mut samples = vec![0_u8; sample_count];
    let written = stream.write_to_buffer(&mut samples);
    expect_len(written, sample_count, "JPEG XL samples")?;

    let mut rgba = match channels {
        1 => rgba_from_luma(samples, width, height)?,
        2 => rgba_from_luma_alpha(samples, width, height)?,
        3 => rgba_from_rgb(samples, width, height)?,
        4 => DecodedRgba::new(width, height, samples)?,
        other => return Err(format!("JPEG XL output has {other} channels")),
    };
    if associated_alpha && matches!(channels, 2 | 4) {
        unpremultiply(&mut rgba.pixels);
    }
    Ok(DecodedJxl {
        rgba,
        orientation: render.orientation(),
    })
}

/// Pages are straight-alpha RGBA.
fn unpremultiply(rgba: &mut [u8]) {
    for pixel in rgba.as_chunks_mut::<4>().0 {
        let alpha = u32::from(pixel[3]);
        if alpha == 0 || alpha == 255 {
            continue;
        }
        for channel in &mut pixel[..3] {
            *channel = ((u32::from(*channel) * 255 + alpha / 2) / alpha).min(255) as u8;
        }
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) use tests::JXL_240X135;
