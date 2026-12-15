//! Detection and bounded frame decoding for animated images (GIF, Animated WebP, APNG).
//!
//! Static pages stay on the normal single-frame prepare pipeline; only pages
//! flagged as animated by [`detect_animated_format`] trigger on-demand frame
//! decoding for the currently visible page(s).

use super::{
    display_dimensions,
    metadata::{
        apply_exif_orientation_to_rgba, build_embedded_icc_transform, orientation_swaps_dimensions,
        read_image_metadata,
    },
    prepare::decode_limits,
    reject_oversized_original, resize_rgba, DecodeOptions, PageError, PagePixels,
};
use image::{
    codecs::{gif::GifDecoder, png::PngDecoder, webp::WebPDecoder},
    metadata::Orientation,
    AnimationDecoder, ImageDecoder, RgbaImage,
};
use lcms2::Transform;
use std::io::Cursor;
use std::sync::Arc;
use std::time::Duration;
use suisuiview_state::state::CpuScaleFilter;

/// Memory budget for a single decoded animation's RGBA frames (64 MiB). Frames
/// are decoded small enough that the whole animation fits.
pub const MAX_ANIMATION_MEMORY_BYTES: usize = 64 * 1024 * 1024;
/// Upper bound on frames per animation; longer ones stay a still first frame.
pub const MAX_ANIMATION_FRAMES: usize = 600;
/// Cap decoded animation frame dimensions so 4K multi-frame animations fit the
/// memory budget cleanly.
pub const MAX_ANIMATION_LONG_EDGE: u32 = 2048;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AnimatedFormat {
    Gif,
    Webp,
    Apng,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnimationLoopCount {
    Infinite,
    Finite(u32),
}

#[derive(Clone)]
pub struct AnimatedFrame {
    pub pixels: PagePixels,
    pub width: usize,
    pub height: usize,
    pub delay: Duration,
}

#[derive(Clone)]
pub struct DecodedAnimation {
    pub format: AnimatedFormat,
    pub original_width: usize,
    pub original_height: usize,
    pub frames: Vec<AnimatedFrame>,
    pub loop_count: AnimationLoopCount,
    pub total_bytes: usize,
}

/// Fast check for multi-frame GIF, Animated WebP, and APNG that never decodes
/// pixels. WebP needs only its header and PNG only the chunks before `IDAT`,
/// but a static GIF is walked block by block to its end (skipping image data,
/// no LZW decoding), because a second frame could follow anywhere.
pub fn detect_animated_format(bytes: &[u8]) -> Option<AnimatedFormat> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return is_animated_png_header(bytes).then_some(AnimatedFormat::Apng);
    }
    if bytes.len() >= 21 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return is_animated_webp_header(bytes).then_some(AnimatedFormat::Webp);
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return is_animated_gif_header(bytes).then_some(AnimatedFormat::Gif);
    }
    None
}

/// Decode every frame of an animated GIF, Animated WebP, or APNG using
/// default decode options; see [`decode_animation_frames_with_options`].
pub fn decode_animation_frames(
    bytes: &[u8],
    target_long_edge: u32,
) -> Result<Option<DecodedAnimation>, PageError> {
    decode_animation_frames_with_options(bytes, target_long_edge, DecodeOptions::default())
}

/// Decode every frame of an animated GIF, Animated WebP, or APNG, honoring
/// embedded ICC profile and EXIF orientation settings from `options`.
///
/// Frames are decoded at most at `target_long_edge`, and smaller when needed
/// so all of them fit [`MAX_ANIMATION_MEMORY_BYTES`]: a long animation plays
/// whole at a lower resolution rather than looping only its beginning.
///
/// Returns `Ok(None)` (the page stays a still first frame) if the image is not
/// animated, decodes fewer than 2 frames, or has more than
/// [`MAX_ANIMATION_FRAMES`] frames.
pub fn decode_animation_frames_with_options(
    bytes: &[u8],
    target_long_edge: u32,
    options: DecodeOptions,
) -> Result<Option<DecodedAnimation>, PageError> {
    decode_animation_frames_until(bytes, target_long_edge, options, &|| false)
}

/// [`decode_animation_frames_with_options`] that checks `is_cancelled` before
/// each frame and returns `Ok(None)` as soon as it reports true, so a decode
/// nobody needs any more stops within one frame.
pub fn decode_animation_frames_until(
    bytes: &[u8],
    target_long_edge: u32,
    options: DecodeOptions,
    is_cancelled: &dyn Fn() -> bool,
) -> Result<Option<DecodedAnimation>, PageError> {
    decode_animation_frames_within(
        bytes,
        target_long_edge,
        options,
        MAX_ANIMATION_MEMORY_BYTES,
        is_cancelled,
    )
}

fn decode_animation_frames_within(
    bytes: &[u8],
    target_long_edge: u32,
    options: DecodeOptions,
    memory_budget: usize,
    is_cancelled: &dyn Fn() -> bool,
) -> Result<Option<DecodedAnimation>, PageError> {
    let Some(format) = detect_animated_format(bytes) else {
        return Ok(None);
    };
    let frame_count = match format {
        AnimatedFormat::Gif => count_gif_frames(bytes, MAX_ANIMATION_FRAMES + 1),
        AnimatedFormat::Webp => count_webp_frames(bytes),
        AnimatedFormat::Apng => apng_frame_count(bytes).map_or(0, |count| count as usize),
    };
    if frame_count > MAX_ANIMATION_FRAMES {
        return Ok(None);
    }
    let capped_target = target_long_edge.clamp(256, MAX_ANIMATION_LONG_EDGE);
    let metadata = if format == AnimatedFormat::Gif {
        Default::default()
    } else {
        read_image_metadata(
            bytes,
            options.apply_embedded_icc,
            options.apply_exif_orientation,
        )
    };
    let icc_transform = if options.apply_embedded_icc {
        metadata
            .icc_profile
            .ok()
            .flatten()
            .and_then(|profile| build_embedded_icc_transform(&profile).ok())
    } else {
        None
    };
    let orientation = if options.apply_exif_orientation {
        metadata.orientation
    } else {
        None
    };
    let frame_post = FramePostProcess {
        downscale_filter: options.cpu_downscale_filter,
        icc_transform: icc_transform.as_ref(),
        orientation,
        frame_count,
        memory_budget,
        is_cancelled,
    };
    match format {
        AnimatedFormat::Gif => decode_gif_animation(bytes, capped_target, frame_post),
        AnimatedFormat::Webp => decode_webp_animation(bytes, capped_target, frame_post),
        AnimatedFormat::Apng => decode_apng_animation(bytes, capped_target, frame_post),
    }
}

#[derive(Clone, Copy)]
struct FramePostProcess<'a> {
    downscale_filter: CpuScaleFilter,
    icc_transform: Option<&'a Transform<u8, u8>>,
    orientation: Option<Orientation>,
    /// Frames the container declares (0 when unknown); sizes the frames.
    frame_count: usize,
    memory_budget: usize,
    is_cancelled: &'a dyn Fn() -> bool,
}

/// The largest size at or below `width`×`height`, same aspect, at which
/// `frame_count` RGBA frames fit `memory_budget`; `None` if none does.
fn fit_frames_in_budget(
    width: u32,
    height: u32,
    frame_count: usize,
    memory_budget: usize,
) -> Option<(u32, u32)> {
    let frame_budget = memory_budget / frame_count.max(1);
    let frame_bytes = |w: u32, h: u32| (w as usize) * (h as usize) * 4;
    let full = frame_bytes(width, height);
    if full <= frame_budget {
        return Some((width, height));
    }
    let scale = (frame_budget as f64 / full as f64).sqrt();
    let fitted_w = ((f64::from(width) * scale).floor() as u32).max(1);
    let fitted_h = ((f64::from(height) * scale).floor() as u32).max(1);
    (frame_bytes(fitted_w, fitted_h) <= frame_budget).then_some((fitted_w, fitted_h))
}

/// Normalize frame delay following browser/viewer conventions:
/// - GIF delays `<= 10 ms` (including `0 ms`) map to `100 ms`.
/// - WebP/APNG `0 ms` maps to `100 ms`; nonzero delays clamp to `[16 ms, 60 s]`.
pub fn normalize_frame_delay(numer_ms: u32, denom_ms: u32, format: AnimatedFormat) -> Duration {
    let raw_ms = if denom_ms == 0 {
        u64::from(numer_ms)
    } else {
        ((f64::from(numer_ms) / f64::from(denom_ms)).round()).max(0.0) as u64
    };
    let clamped_ms = match format {
        AnimatedFormat::Gif => {
            if raw_ms <= 10 {
                100
            } else {
                raw_ms.min(60_000)
            }
        }
        AnimatedFormat::Webp | AnimatedFormat::Apng => {
            if raw_ms == 0 {
                100
            } else {
                raw_ms.clamp(16, 60_000)
            }
        }
    };
    Duration::from_millis(clamped_ms)
}

fn decode_gif_animation(
    bytes: &[u8],
    target_long_edge: u32,
    post: FramePostProcess<'_>,
) -> Result<Option<DecodedAnimation>, PageError> {
    let mut decoder = GifDecoder::new(Cursor::new(bytes)).map_err(|e| e.to_string())?;
    decoder
        .set_limits(decode_limits())
        .map_err(|e| e.to_string())?;
    let (orig_w, orig_h) = decoder.dimensions();
    reject_oversized_original(orig_w, orig_h)?;
    let loop_count = gif_loop_count(bytes);
    collect_frames(
        AnimatedFormat::Gif,
        orig_w,
        orig_h,
        target_long_edge,
        loop_count,
        post,
        decoder.into_frames(),
    )
}

fn decode_webp_animation(
    bytes: &[u8],
    target_long_edge: u32,
    post: FramePostProcess<'_>,
) -> Result<Option<DecodedAnimation>, PageError> {
    let mut decoder = WebPDecoder::new(Cursor::new(bytes)).map_err(|e| e.to_string())?;
    decoder
        .set_limits(decode_limits())
        .map_err(|e| e.to_string())?;
    if !decoder.has_animation() {
        return Ok(None);
    }
    let (orig_w, orig_h) = decoder.dimensions();
    reject_oversized_original(orig_w, orig_h)?;
    let loop_count = webp_loop_count(bytes);
    collect_frames(
        AnimatedFormat::Webp,
        orig_w,
        orig_h,
        target_long_edge,
        loop_count,
        post,
        decoder.into_frames(),
    )
}

fn decode_apng_animation(
    bytes: &[u8],
    target_long_edge: u32,
    post: FramePostProcess<'_>,
) -> Result<Option<DecodedAnimation>, PageError> {
    let decoder =
        PngDecoder::with_limits(Cursor::new(bytes), decode_limits()).map_err(|e| e.to_string())?;
    if !decoder.is_apng().map_err(|e| e.to_string())? {
        return Ok(None);
    }
    let (orig_w, orig_h) = decoder.dimensions();
    reject_oversized_original(orig_w, orig_h)?;
    let loop_count = apng_loop_count(bytes);
    let apng = decoder.apng().map_err(|e| e.to_string())?;
    collect_frames(
        AnimatedFormat::Apng,
        orig_w,
        orig_h,
        target_long_edge,
        loop_count,
        post,
        apng.into_frames(),
    )
}

fn collect_frames<'a>(
    format: AnimatedFormat,
    orig_w: u32,
    orig_h: u32,
    target_long_edge: u32,
    loop_count: AnimationLoopCount,
    post: FramePostProcess<'_>,
    iter: image::Frames<'a>,
) -> Result<Option<DecodedAnimation>, PageError> {
    let (display_w, display_h) = display_dimensions(orig_w, orig_h, target_long_edge)?;
    let Some((display_w, display_h)) =
        fit_frames_in_budget(display_w, display_h, post.frame_count, post.memory_budget)
    else {
        return Ok(None);
    };
    let mut frames = Vec::new();
    let mut total_bytes = 0usize;

    for frame_result in iter {
        if (post.is_cancelled)() {
            return Ok(None);
        }
        // Past either cap the container under-declared its frames; a loop of
        // only the first part would be wrong, so the page stays still.
        if frames.len() >= MAX_ANIMATION_FRAMES {
            return Ok(None);
        }
        let frame = frame_result.map_err(|e| e.to_string())?;
        let (numer_ms, denom_ms) = frame.delay().numer_denom_ms();
        let delay = normalize_frame_delay(numer_ms, denom_ms, format);
        let rgba: RgbaImage = frame.into_buffer();
        let scaled = if rgba.width() != display_w || rgba.height() != display_h {
            resize_rgba(&rgba, display_w, display_h, post.downscale_filter)
        } else {
            rgba
        };
        let mut raw = scaled.into_raw();
        if let Some(transform) = post.icc_transform {
            transform.transform_in_place(&mut raw);
        }
        let (frame_w, frame_h, raw) = match post.orientation {
            Some(orientation) => {
                apply_exif_orientation_to_rgba(display_w as usize, display_h as usize, raw, orientation)
            }
            None => (display_w as usize, display_h as usize, raw),
        };
        let frame_bytes = raw.len();
        if total_bytes.saturating_add(frame_bytes) > post.memory_budget {
            return Ok(None);
        }
        total_bytes = total_bytes.saturating_add(frame_bytes);
        frames.push(AnimatedFrame {
            pixels: PagePixels::Rgba(Arc::from(raw)),
            width: frame_w,
            height: frame_h,
            delay,
        });
    }

    if frames.len() < 2 {
        return Ok(None);
    }

    let (original_width, original_height) =
        if post.orientation.is_some_and(orientation_swaps_dimensions) {
            (orig_h as usize, orig_w as usize)
        } else {
            (orig_w as usize, orig_h as usize)
        };

    Ok(Some(DecodedAnimation {
        format,
        original_width,
        original_height,
        frames,
        loop_count,
        total_bytes,
    }))
}

fn is_animated_png_header(bytes: &[u8]) -> bool {
    apng_frame_count(bytes).is_some_and(|num_frames| num_frames > 1)
}

/// `num_frames` from the `acTL` chunk, which APNG requires before `IDAT`.
fn apng_frame_count(bytes: &[u8]) -> Option<u32> {
    let mut pos = 8usize;
    while pos + 12 <= bytes.len() {
        let len = u32::from_be_bytes([
            bytes[pos],
            bytes[pos + 1],
            bytes[pos + 2],
            bytes[pos + 3],
        ]) as usize;
        let chunk_type = &bytes[pos + 4..pos + 8];
        let data_start = pos + 8;
        let Some(next_pos) = data_start.checked_add(len).and_then(|p| p.checked_add(4)) else {
            return None;
        };
        if next_pos > bytes.len() {
            return None;
        }
        if chunk_type == b"acTL" && len >= 8 {
            let num_frames = u32::from_be_bytes([
                bytes[data_start],
                bytes[data_start + 1],
                bytes[data_start + 2],
                bytes[data_start + 3],
            ]);
            return Some(num_frames);
        }
        // Per APNG spec, acTL must appear before the first IDAT chunk.
        if chunk_type == b"IDAT" || chunk_type == b"IEND" {
            return None;
        }
        pos = next_pos;
    }
    None
}

fn is_animated_webp_header(bytes: &[u8]) -> bool {
    // Extended WebP starts with VP8X chunk at byte 12; bit 1 (0x02) of byte 20
    // is the animation flag.
    bytes.len() >= 21 && &bytes[12..16] == b"VP8X" && (bytes[20] & 0x02) != 0
}

fn is_animated_gif_header(bytes: &[u8]) -> bool {
    count_gif_frames(bytes, 2) >= 2
}

/// Count GIF Image Descriptors (frames), stopping at `stop_at`, by walking the
/// logical screen and blocks without LZW decoding.
fn count_gif_frames(bytes: &[u8], stop_at: usize) -> usize {
    if bytes.len() < 13 {
        return 0;
    }
    let packed = bytes[10];
    let mut pos = 13usize;
    if (packed & 0x80) != 0 {
        let gct_entries = 1usize << ((packed & 0x07) + 1);
        let Some(after_gct) = pos.checked_add(gct_entries * 3) else {
            return 0;
        };
        pos = after_gct;
    }
    let mut image_count = 0usize;
    while pos < bytes.len() {
        match bytes[pos] {
            // Trailer
            0x3B => break,
            // Extension Introducer
            0x21 => {
                if pos + 2 >= bytes.len() {
                    break;
                }
                pos += 2; // introducer + label
                pos = skip_gif_sub_blocks(bytes, pos);
            }
            // Image Descriptor
            0x2C => {
                image_count += 1;
                if image_count >= stop_at {
                    return image_count;
                }
                if pos + 10 > bytes.len() {
                    break;
                }
                let img_packed = bytes[pos + 9];
                pos += 10;
                if (img_packed & 0x80) != 0 {
                    let lct_entries = 1usize << ((img_packed & 0x07) + 1);
                    let Some(after_lct) = pos.checked_add(lct_entries * 3) else {
                        break;
                    };
                    pos = after_lct;
                }
                if pos >= bytes.len() {
                    break;
                }
                pos += 1; // LZW minimum code size
                pos = skip_gif_sub_blocks(bytes, pos);
            }
            // Tolerate padding zero bytes before trailer.
            0x00 => pos += 1,
            _ => break,
        }
    }
    image_count
}

fn skip_gif_sub_blocks(bytes: &[u8], mut pos: usize) -> usize {
    while pos < bytes.len() {
        let block_len = bytes[pos] as usize;
        pos += 1;
        if block_len == 0 {
            return pos;
        }
        let Some(next) = pos.checked_add(block_len) else {
            return bytes.len();
        };
        if next > bytes.len() {
            return bytes.len();
        }
        pos = next;
    }
    bytes.len()
}

fn gif_loop_count(bytes: &[u8]) -> AnimationLoopCount {
    let mut options = gif::DecodeOptions::new();
    options.skip_frame_decoding(true);
    let Ok(reader) = options.read_info(Cursor::new(bytes)) else {
        return AnimationLoopCount::Infinite;
    };
    match reader.repeat() {
        gif::Repeat::Infinite => AnimationLoopCount::Infinite,
        // Per GIF89a NETSCAPE2.0 semantics, `Finite(0)` (no extension) plays
        // once, and `Finite(n)` repeats `n` additional times (`n + 1` plays).
        gif::Repeat::Finite(n) => AnimationLoopCount::Finite(u32::from(n).saturating_add(1)),
    }
}

fn apng_loop_count(bytes: &[u8]) -> AnimationLoopCount {
    let decoder = png::Decoder::new(Cursor::new(bytes));
    let Ok(reader) = decoder.read_info() else {
        return AnimationLoopCount::Infinite;
    };
    match reader.info().animation_control() {
        Some(ac) if ac.num_plays > 0 => AnimationLoopCount::Finite(ac.num_plays),
        _ => AnimationLoopCount::Infinite,
    }
}

/// The top-level chunks of a RIFF WebP file as (FourCC, payload), ending at
/// the first chunk that runs past the data.
fn webp_chunks(bytes: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    let mut pos = 12usize;
    std::iter::from_fn(move || {
        let header = bytes.get(pos..pos.checked_add(8)?)?;
        let size = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
        let data_start = pos + 8;
        let data_end = data_start
            .checked_add(size)
            .filter(|&end| end <= bytes.len())?;
        pos = data_end.saturating_add(size & 1);
        Some((&header[..4], &bytes[data_start..data_end]))
    })
}

fn webp_loop_count(bytes: &[u8]) -> AnimationLoopCount {
    let Some((_, anim)) =
        webp_chunks(bytes).find(|(fourcc, data)| *fourcc == b"ANIM" && data.len() >= 6)
    else {
        return AnimationLoopCount::Infinite;
    };
    match u16::from_le_bytes([anim[4], anim[5]]) {
        0 => AnimationLoopCount::Infinite,
        count => AnimationLoopCount::Finite(u32::from(count)),
    }
}

/// Animated WebP frames: one `ANMF` chunk each.
fn count_webp_frames(bytes: &[u8]) -> usize {
    webp_chunks(bytes)
        .filter(|(fourcc, _)| *fourcc == b"ANMF")
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_gif(frame_count: usize, delay_cs: u16, repeat: gif::Repeat) -> Vec<u8> {
        let mut bytes = Vec::new();
        {
            let palette = [255, 0, 0, 0, 0, 255];
            let mut encoder = gif::Encoder::new(&mut bytes, 4, 4, &palette).unwrap();
            encoder.set_repeat(repeat).unwrap();
            for i in 0..frame_count {
                let mut frame = gif::Frame::from_indexed_pixels(
                    4,
                    4,
                    vec![(i % 2) as u8; 16],
                    None,
                );
                frame.delay = delay_cs;
                encoder.write_frame(&frame).unwrap();
            }
        }
        bytes
    }

    fn synthetic_apng(frame_count: u32, num_plays: u32) -> Vec<u8> {
        let mut bytes = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut bytes, 4, 4);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            if frame_count > 1 {
                encoder.set_animated(frame_count, num_plays).unwrap();
                encoder.set_frame_delay(1, 20).unwrap(); // 50 ms
            }
            let mut writer = encoder.write_header().unwrap();
            for i in 0..frame_count {
                let pixel = if i % 2 == 0 {
                    [255, 0, 0, 255]
                } else {
                    [0, 255, 0, 255]
                };
                let data: Vec<u8> = std::iter::repeat_n(pixel, 16).flatten().collect();
                writer.write_image_data(&data).unwrap();
            }
        }
        bytes
    }

    fn synthetic_animated_webp(loop_count: u16) -> Vec<u8> {
        use image::{codecs::webp::WebPEncoder, ColorType, ImageEncoder};

        let encode_vp8l_chunk = |rgba: &[u8]| -> Vec<u8> {
            let mut single = Vec::new();
            WebPEncoder::new_lossless(&mut single)
                .write_image(rgba, 4, 4, ColorType::Rgba8.into())
                .unwrap();
            // Strip RIFF header (12 bytes) to extract the VP8L chunk payload.
            single[12..].to_vec()
        };
        let frame1_rgba: Vec<u8> = std::iter::repeat_n([255u8, 0, 0, 255], 16)
            .flatten()
            .collect();
        let frame2_rgba: Vec<u8> = std::iter::repeat_n([0u8, 0, 255, 255], 16)
            .flatten()
            .collect();
        let f1_chunk = encode_vp8l_chunk(&frame1_rgba);
        let f2_chunk = encode_vp8l_chunk(&frame2_rgba);

        let build_anmf = |subchunk: &[u8], duration_ms: u32| -> Vec<u8> {
            let mut payload = Vec::with_capacity(16 + subchunk.len());
            // x=0, y=0 (3 bytes each)
            payload.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
            // width-1=3, height-1=3 (3 bytes each)
            payload.extend_from_slice(&[3, 0, 0, 3, 0, 0]);
            // duration (3 bytes LE)
            payload.extend_from_slice(&duration_ms.to_le_bytes()[..3]);
            // flags: blend=0, dispose=0
            payload.push(0);
            payload.extend_from_slice(subchunk);

            let mut out = Vec::new();
            out.extend_from_slice(b"ANMF");
            out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            out.extend_from_slice(&payload);
            if payload.len() % 2 == 1 {
                out.push(0);
            }
            out
        };

        let mut body = Vec::new();
        body.extend_from_slice(b"WEBP");
        // VP8X: flags = alpha(0x10) | animation(0x02) = 0x12, canvas 4x4 (minus 1 = 3).
        body.extend_from_slice(b"VP8X");
        body.extend_from_slice(&10u32.to_le_bytes());
        body.extend_from_slice(&[0x12, 0, 0, 0, 3, 0, 0, 3, 0, 0]);
        // ANIM: bgra=0, loop_count
        body.extend_from_slice(b"ANIM");
        body.extend_from_slice(&6u32.to_le_bytes());
        body.extend_from_slice(&[0, 0, 0, 0]);
        body.extend_from_slice(&loop_count.to_le_bytes());
        // Two ANMF frames (40 ms, 80 ms)
        body.extend_from_slice(&build_anmf(&f1_chunk, 40));
        body.extend_from_slice(&build_anmf(&f2_chunk, 80));

        let mut riff = Vec::with_capacity(8 + body.len());
        riff.extend_from_slice(b"RIFF");
        riff.extend_from_slice(&(body.len() as u32).to_le_bytes());
        riff.extend_from_slice(&body);
        riff
    }

    #[test]
    fn static_images_are_not_detected_as_animated() {
        assert_eq!(
            detect_animated_format(&synthetic_gif(1, 10, gif::Repeat::Infinite)),
            None
        );
        assert_eq!(detect_animated_format(&synthetic_apng(1, 0)), None);
        assert_eq!(detect_animated_format(b"not an image"), None);
    }

    #[test]
    fn decodes_animated_gif_with_delays_and_loop_count() {
        let bytes = synthetic_gif(3, 8, gif::Repeat::Finite(2));
        assert_eq!(detect_animated_format(&bytes), Some(AnimatedFormat::Gif));

        let anim = decode_animation_frames(&bytes, 1024)
            .expect("decode gif")
            .expect("should be animated");
        assert_eq!(anim.format, AnimatedFormat::Gif);
        assert_eq!(anim.frames.len(), 3);
        // NETSCAPE2.0 repeat=2 means 2 additional repeats (3 total plays).
        assert_eq!(anim.loop_count, AnimationLoopCount::Finite(3));
        assert_eq!(anim.frames[0].delay, Duration::from_millis(80));
        assert_ne!(
            anim.frames[0].pixels.as_slice(),
            anim.frames[1].pixels.as_slice()
        );

        let single_play = synthetic_gif(2, 8, gif::Repeat::Finite(0));
        let single_anim = decode_animation_frames(&single_play, 1024)
            .expect("decode single-play gif")
            .expect("should be animated");
        assert_eq!(single_anim.loop_count, AnimationLoopCount::Finite(1));
    }

    #[test]
    fn decodes_animated_png_apng_with_delays() {
        let bytes = synthetic_apng(2, 0);
        assert_eq!(detect_animated_format(&bytes), Some(AnimatedFormat::Apng));

        let anim = decode_animation_frames(&bytes, 1024)
            .expect("decode apng")
            .expect("should be animated");
        assert_eq!(anim.format, AnimatedFormat::Apng);
        assert_eq!(anim.frames.len(), 2);
        assert_eq!(anim.loop_count, AnimationLoopCount::Infinite);
        assert_eq!(anim.frames[0].delay, Duration::from_millis(50));
        assert_ne!(
            anim.frames[0].pixels.as_slice(),
            anim.frames[1].pixels.as_slice()
        );
    }

    #[test]
    fn decodes_animated_webp_with_delays_and_loop_count() {
        let bytes = synthetic_animated_webp(3);
        assert_eq!(detect_animated_format(&bytes), Some(AnimatedFormat::Webp));

        let anim = decode_animation_frames(&bytes, 1024)
            .expect("decode webp")
            .expect("should be animated");
        assert_eq!(anim.format, AnimatedFormat::Webp);
        assert_eq!(anim.frames.len(), 2);
        assert_eq!(anim.loop_count, AnimationLoopCount::Finite(3));
        assert_eq!(anim.frames[0].delay, Duration::from_millis(40));
        assert_eq!(anim.frames[1].delay, Duration::from_millis(80));
        assert_ne!(
            anim.frames[0].pixels.as_slice(),
            anim.frames[1].pixels.as_slice()
        );
    }

    fn square_gif(side: u16, frame_count: usize) -> Vec<u8> {
        let mut bytes = Vec::new();
        {
            let palette = [255, 0, 0, 0, 0, 255];
            let mut encoder = gif::Encoder::new(&mut bytes, side, side, &palette).unwrap();
            encoder.set_repeat(gif::Repeat::Infinite).unwrap();
            let pixels = usize::from(side) * usize::from(side);
            for i in 0..frame_count {
                let frame =
                    gif::Frame::from_indexed_pixels(side, side, vec![(i % 2) as u8; pixels], None);
                encoder.write_frame(&frame).unwrap();
            }
        }
        bytes
    }

    #[test]
    fn frame_counts_come_from_the_container() {
        assert_eq!(count_gif_frames(&square_gif(4, 7), usize::MAX), 7);
        assert_eq!(count_gif_frames(&square_gif(4, 7), 3), 3);
        assert_eq!(count_webp_frames(&synthetic_animated_webp(0)), 2);
        assert_eq!(apng_frame_count(&synthetic_apng(5, 0)), Some(5));
    }

    #[test]
    fn long_animation_shrinks_to_fit_the_budget_instead_of_looping_its_start() {
        // At full size only 10 of the 40 frames fit this budget.
        let budget = 10 * 64 * 64 * 4;
        let bytes = square_gif(64, 40);
        let never_cancelled = || false;
        let anim = decode_animation_frames_within(
            &bytes,
            1024,
            DecodeOptions::default(),
            budget,
            &never_cancelled,
        )
        .expect("decode gif")
        .expect("should be animated");
        assert_eq!(anim.frames.len(), 40);
        assert!(
            anim.total_bytes <= budget,
            "{} > {budget}",
            anim.total_bytes
        );
        let (width, height) = (anim.frames[0].width, anim.frames[0].height);
        assert_eq!(width, height);
        assert!((30..64).contains(&width), "frame side {width}");
        assert_eq!((anim.original_width, anim.original_height), (64, 64));

        // Within budget: full size, unchanged.
        let anim = decode_animation_frames(&square_gif(64, 4), 1024)
            .expect("decode gif")
            .expect("should be animated");
        assert_eq!((anim.frames[0].width, anim.frames[0].height), (64, 64));
    }

    #[test]
    fn cancelled_decode_stops_before_the_next_frame() {
        let checks = std::cell::Cell::new(0usize);
        let cancel_after_three_frames = || {
            checks.set(checks.get() + 1);
            checks.get() > 3
        };
        let result = decode_animation_frames_until(
            &square_gif(16, 50),
            1024,
            DecodeOptions::default(),
            &cancel_after_three_frames,
        )
        .expect("decode gif");
        assert!(result.is_none());
        assert_eq!(checks.get(), 4);
    }

    #[test]
    fn animation_over_the_frame_cap_stays_a_still_page() {
        let bytes = square_gif(2, MAX_ANIMATION_FRAMES + 1);
        assert_eq!(detect_animated_format(&bytes), Some(AnimatedFormat::Gif));
        assert!(decode_animation_frames(&bytes, 1024)
            .expect("decode gif")
            .is_none());
        let at_cap = decode_animation_frames(&square_gif(2, MAX_ANIMATION_FRAMES), 1024)
            .expect("decode gif")
            .expect("should be animated");
        assert_eq!(at_cap.frames.len(), MAX_ANIMATION_FRAMES);
    }

    #[test]
    fn fitting_keeps_aspect_and_never_exceeds_the_budget() {
        assert_eq!(
            fit_frames_in_budget(800, 600, 1, usize::MAX),
            Some((800, 600))
        );
        let budget = MAX_ANIMATION_MEMORY_BYTES;
        for (w, h, count) in [
            (800, 800, 120),
            (2048, 1152, 600),
            (2048, 1, 600),
            (1, 2048, 37),
        ] {
            let (fw, fh) = fit_frames_in_budget(w, h, count, budget).expect("fits");
            assert!(fw <= w && fh <= h);
            assert!(
                fw as usize * fh as usize * 4 * count <= budget,
                "{w}x{h}x{count}"
            );
        }
        // The reported case: 800x800 with 120 frames plays every frame.
        assert_eq!(
            fit_frames_in_budget(800, 800, 120, budget),
            Some((373, 373))
        );
        assert_eq!(fit_frames_in_budget(4, 4, 10, 100), Some((1, 1)));
        assert_eq!(fit_frames_in_budget(4, 4, 10, 30), None);
    }

    #[test]
    fn zero_delay_gif_is_normalized_to_100ms() {
        assert_eq!(
            normalize_frame_delay(0, 1, AnimatedFormat::Gif),
            Duration::from_millis(100)
        );
        assert_eq!(
            normalize_frame_delay(10, 1, AnimatedFormat::Gif),
            Duration::from_millis(100)
        );
        assert_eq!(
            normalize_frame_delay(5, 1, AnimatedFormat::Webp),
            Duration::from_millis(16)
        );
    }
}
