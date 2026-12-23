//! Detection and streaming frame decoding for animated images (GIF, Animated WebP, APNG).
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
use std::collections::VecDeque;
use std::io::Cursor;
use std::sync::Arc;
use std::time::Duration;
use suisuiview_state::state::CpuScaleFilter;

/// A container that declares more frames than this is treated as hostile input
/// and planned as [`AnimationPlan::NotAnimated`].
const MAX_DECLARED_ANIMATION_FRAMES: usize = 100_000;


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

/// Outcome of planning playback for a page's encoded bytes.
pub enum AnimationPlan {
    /// The bytes are not a multi-frame animation, or declare more than 100,000
    /// frames (treated as hostile input).
    NotAnimated,
    /// Planning was cancelled before playback could be prepared.
    Cancelled,
    /// Every frame fits the caller's allowance and is already decoded.
    AllFrames(DecodedAnimation),
    /// Frames are decoded one at a time to keep memory independent of length.
    Stream(AnimationStream),
}

/// A streaming frame decoder that owns its encoded bytes and decoder state.
///
/// `next_frame` decodes one frame at a time and returns `None` after the last
/// frame of a pass; `restart` rebuilds the decoder from the first frame.
pub struct AnimationStream {
    bytes: Arc<[u8]>,
    format: AnimatedFormat,
    loop_count: AnimationLoopCount,
    declared_frame_count: usize,
    original_width: usize,
    original_height: usize,
    display_width: u32,
    display_height: u32,
    frame_width: usize,
    frame_height: usize,
    downscale_filter: CpuScaleFilter,
    icc_transform: Option<Transform<u8, u8>>,
    orientation: Option<Orientation>,
    frames: image::Frames<'static>,
    /// Frames decoded since the pass began.
    decoded_in_pass: usize,
    /// The first frames of the current pass, decoded while planning;
    /// `next_frame` returns them before decoding further.
    prefetched: VecDeque<AnimatedFrame>,
}

impl AnimationStream {
    /// Decode the next frame of the current pass, or `None` after its last frame.
    pub fn next_frame(&mut self) -> Result<Option<AnimatedFrame>, PageError> {
        if let Some(frame) = self.prefetched.pop_front() {
            return Ok(Some(frame));
        }
        self.decode_next_frame()
    }

    fn decode_next_frame(&mut self) -> Result<Option<AnimatedFrame>, PageError> {
        let frame = match self.frames.next() {
            None => return Ok(None),
            Some(Ok(frame)) => frame,
            // A file without its end marker, or cut off part way, still has
            // the frames before that point: play those, like browsers do.
            Some(Err(_)) if self.decoded_in_pass >= 2 => return Ok(None),
            Some(Err(error)) => return Err(error.to_string().into()),
        };
        self.decoded_in_pass += 1;
        let (numer_ms, denom_ms) = frame.delay().numer_denom_ms();
        let delay = normalize_frame_delay(numer_ms, denom_ms, self.format);
        let rgba: RgbaImage = frame.into_buffer();
        let scaled = if rgba.width() != self.display_width || rgba.height() != self.display_height {
            resize_rgba(
                &rgba,
                self.display_width,
                self.display_height,
                self.downscale_filter,
            )
        } else {
            rgba
        };
        let mut raw = scaled.into_raw();
        if let Some(transform) = &self.icc_transform {
            transform.transform_in_place(&mut raw);
        }
        let (frame_width, frame_height, raw) = match self.orientation {
            Some(orientation) => apply_exif_orientation_to_rgba(
                self.display_width as usize,
                self.display_height as usize,
                raw,
                orientation,
            ),
            None => (
                self.display_width as usize,
                self.display_height as usize,
                raw,
            ),
        };
        Ok(Some(AnimatedFrame {
            pixels: PagePixels::Rgba(Arc::from(raw)),
            width: frame_width,
            height: frame_height,
            delay,
        }))
    }

    /// Rebuild the decoder from the first frame of the owned bytes.
    pub fn restart(&mut self) -> Result<(), PageError> {
        self.prefetched.clear();
        let opened = open_animation(&self.bytes, self.format)?
            .ok_or_else(|| PageError::Detail("Animation decoder could not restart".to_owned()))?;
        self.frames = opened.frames;
        self.decoded_in_pass = 0;
        Ok(())
    }

    pub fn format(&self) -> AnimatedFormat {
        self.format
    }

    pub fn loop_count(&self) -> AnimationLoopCount {
        self.loop_count
    }

    pub fn original_dimensions(&self) -> (usize, usize) {
        (self.original_width, self.original_height)
    }

    pub fn frame_dimensions(&self) -> (usize, usize) {
        (self.frame_width, self.frame_height)
    }

    pub fn declared_frame_count(&self) -> usize {
        self.declared_frame_count
    }
}

/// Plan playback for an animated GIF, Animated WebP, or APNG.
///
/// The frame size is `display_dimensions(original, target_long_edge.max(256))`:
/// full display resolution, never upscaled, with no fixed long-edge cap or
/// shrinking to fit a budget. If every declared frame fits `all_frames_allowance`,
/// all frames are decoded; otherwise (or if the container under-declared its
/// frame count) an [`AnimationStream`] is returned. A container declaring more
/// than 100,000 frames is treated as hostile input and returns
/// [`AnimationPlan::NotAnimated`].
pub fn plan_animation(
    bytes: Arc<[u8]>,
    target_long_edge: u32,
    options: DecodeOptions,
    all_frames_allowance: usize,
    is_cancelled: &dyn Fn() -> bool,
) -> Result<AnimationPlan, PageError> {
    let Some(format) = detect_animated_format(&bytes) else {
        return Ok(AnimationPlan::NotAnimated);
    };
    let declared_frame_count = declared_animation_frame_count(&bytes, format);
    if declared_frame_count > MAX_DECLARED_ANIMATION_FRAMES {
        return Ok(AnimationPlan::NotAnimated);
    }
    let metadata = if format == AnimatedFormat::Gif {
        Default::default()
    } else {
        read_image_metadata(
            &bytes,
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
    let loop_count = match format {
        AnimatedFormat::Gif => gif_loop_count(&bytes),
        AnimatedFormat::Webp => webp_loop_count(&bytes),
        AnimatedFormat::Apng => apng_loop_count(&bytes),
    };
    let Some(opened) = open_animation(&bytes, format)? else {
        return Ok(AnimationPlan::NotAnimated);
    };
    let (display_width, display_height) = display_dimensions(
        opened.original_width,
        opened.original_height,
        target_long_edge.max(256),
    )?;
    let swaps_dimensions = orientation.is_some_and(orientation_swaps_dimensions);
    let (frame_width, frame_height) = if swaps_dimensions {
        (display_height as usize, display_width as usize)
    } else {
        (display_width as usize, display_height as usize)
    };
    let (original_width, original_height) = if swaps_dimensions {
        (
            opened.original_height as usize,
            opened.original_width as usize,
        )
    } else {
        (
            opened.original_width as usize,
            opened.original_height as usize,
        )
    };
    let mut stream = AnimationStream {
        bytes,
        format,
        loop_count,
        declared_frame_count,
        original_width,
        original_height,
        display_width,
        display_height,
        frame_width,
        frame_height,
        downscale_filter: options.cpu_downscale_filter,
        icc_transform,
        orientation,
        frames: opened.frames,
        decoded_in_pass: 0,
        prefetched: VecDeque::new(),
    };
    let frame_bytes = frame_width.saturating_mul(frame_height).saturating_mul(4);
    let declared_bytes = declared_frame_count.saturating_mul(frame_bytes);

    if declared_bytes <= all_frames_allowance {
        let mut frames = Vec::with_capacity(declared_frame_count);
        let mut total_bytes = 0usize;
        let mut decoded_frames = 0usize;
        loop {
            if is_cancelled() {
                return Ok(AnimationPlan::Cancelled);
            }
            let Some(frame) = stream.next_frame()? else {
                break;
            };
            decoded_frames += 1;
            total_bytes = total_bytes.saturating_add(frame.pixels.byte_len());
            if total_bytes > all_frames_allowance {
                let had_two_frames = decoded_frames >= 2;
                drop(frame);
                drop(frames);
                if !had_two_frames {
                    if is_cancelled() {
                        return Ok(AnimationPlan::Cancelled);
                    }
                    if stream.next_frame()?.is_none() {
                        return Ok(AnimationPlan::NotAnimated);
                    }
                }
                stream.restart()?;
                return Ok(AnimationPlan::Stream(stream));
            }
            frames.push(frame);
        }
        if frames.len() < 2 {
            return Ok(AnimationPlan::NotAnimated);
        }
        return Ok(AnimationPlan::AllFrames(DecodedAnimation {
            format,
            original_width,
            original_height,
            frames,
            loop_count,
            total_bytes,
        }));
    }

    if is_cancelled() {
        return Ok(AnimationPlan::Cancelled);
    }
    let Some(first) = stream.next_frame()? else {
        return Ok(AnimationPlan::NotAnimated);
    };
    if is_cancelled() {
        return Ok(AnimationPlan::Cancelled);
    }
    let Some(second) = stream.next_frame()? else {
        return Ok(AnimationPlan::NotAnimated);
    };
    // Playback starts with the two frames that proved this is an animation
    // instead of decoding them again after a restart.
    stream.prefetched.extend([first, second]);
    Ok(AnimationPlan::Stream(stream))
}


struct OpenedAnimation {
    frames: image::Frames<'static>,
    original_width: u32,
    original_height: u32,
}

fn open_animation(
    bytes: &Arc<[u8]>,
    format: AnimatedFormat,
) -> Result<Option<OpenedAnimation>, PageError> {
    match format {
        AnimatedFormat::Gif => {
            let mut decoder =
                GifDecoder::new(Cursor::new(Arc::clone(bytes))).map_err(|e| e.to_string())?;
            decoder
                .set_limits(decode_limits())
                .map_err(|e| e.to_string())?;
            let (original_width, original_height) = decoder.dimensions();
            reject_oversized_original(original_width, original_height)?;
            Ok(Some(OpenedAnimation {
                frames: decoder.into_frames(),
                original_width,
                original_height,
            }))
        }
        AnimatedFormat::Webp => {
            let mut decoder =
                WebPDecoder::new(Cursor::new(Arc::clone(bytes))).map_err(|e| e.to_string())?;
            decoder
                .set_limits(decode_limits())
                .map_err(|e| e.to_string())?;
            if !decoder.has_animation() {
                return Ok(None);
            }
            let (original_width, original_height) = decoder.dimensions();
            reject_oversized_original(original_width, original_height)?;
            Ok(Some(OpenedAnimation {
                frames: decoder.into_frames(),
                original_width,
                original_height,
            }))
        }
        AnimatedFormat::Apng => {
            let decoder = PngDecoder::with_limits(Cursor::new(Arc::clone(bytes)), decode_limits())
                .map_err(|e| e.to_string())?;
            if !decoder.is_apng().map_err(|e| e.to_string())? {
                return Ok(None);
            }
            let (original_width, original_height) = decoder.dimensions();
            reject_oversized_original(original_width, original_height)?;
            let apng = decoder.apng().map_err(|e| e.to_string())?;
            Ok(Some(OpenedAnimation {
                frames: apng.into_frames(),
                original_width,
                original_height,
            }))
        }
    }
}

fn declared_animation_frame_count(bytes: &[u8], format: AnimatedFormat) -> usize {
    match format {
        AnimatedFormat::Gif => count_gif_frames(bytes, MAX_DECLARED_ANIMATION_FRAMES + 1),
        AnimatedFormat::Webp => count_webp_frames(bytes),
        AnimatedFormat::Apng => {
            apng_frame_count(bytes).map_or(0, |count| usize::try_from(count).unwrap_or(usize::MAX))
        }
    }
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
        let next_pos = data_start.checked_add(len).and_then(|p| p.checked_add(4))?;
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
            encoder.set_animated(frame_count, num_plays).unwrap();
            encoder.set_frame_delay(1, 20).unwrap(); // 50 ms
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

    fn plan_for_test(
        bytes: &[u8],
        target_long_edge: u32,
        options: DecodeOptions,
        all_frames_allowance: usize,
    ) -> AnimationPlan {
        plan_animation(
            Arc::from(bytes),
            target_long_edge,
            options,
            all_frames_allowance,
            &|| false,
        )
        .expect("plan animation")
    }

    fn drain_frames(stream: &mut AnimationStream) -> Vec<AnimatedFrame> {
        let mut frames = Vec::new();
        while let Some(frame) = stream.next_frame().expect("decode streamed frame") {
            frames.push(frame);
        }
        frames
    }

    fn assert_frames_equal(actual: &[AnimatedFrame], expected: &[AnimatedFrame]) {
        assert_eq!(actual.len(), expected.len());
        for (index, (actual, expected)) in actual.iter().zip(expected).enumerate() {
            assert_eq!(actual.width, expected.width, "frame {index} width");
            assert_eq!(actual.height, expected.height, "frame {index} height");
            assert_eq!(actual.delay, expected.delay, "frame {index} delay");
            assert_eq!(
                actual.pixels.as_slice(),
                expected.pixels.as_slice(),
                "frame {index} pixels"
            );
        }
    }

    fn metadata_options(apply_embedded_icc: bool, apply_exif_orientation: bool) -> DecodeOptions {
        DecodeOptions {
            apply_embedded_icc,
            apply_exif_orientation,
            ..DecodeOptions::default()
        }
    }

    fn distinct_color(index: usize) -> [u8; 4] {
        [
            (index % 256) as u8,
            (index / 256) as u8,
            255 - (index % 256) as u8,
            255,
        ]
    }

    fn distinct_color_gif(frame_count: usize, base_delay_cs: u16) -> Vec<u8> {
        let side = 2u16;
        let mut bytes = Vec::new();
        {
            let mut encoder = gif::Encoder::new(&mut bytes, side, side, &[]).unwrap();
            encoder.set_repeat(gif::Repeat::Finite(4)).unwrap();
            for index in 0..frame_count {
                let [red, green, blue, _] = distinct_color(index);
                let frame = gif::Frame {
                    width: side,
                    height: side,
                    delay: base_delay_cs + (index % 4) as u16,
                    palette: Some(vec![red, green, blue, 0, 0, 0]),
                    buffer: std::borrow::Cow::Owned(vec![0; usize::from(side) * usize::from(side)]),
                    ..Default::default()
                };
                encoder.write_frame(&frame).unwrap();
            }
        }
        bytes
    }

    fn hostile_declared_gif(frame_count: usize) -> Vec<u8> {
        let mut bytes = b"GIF89a".to_vec();
        bytes.extend_from_slice(&[1, 0, 1, 0, 0x80, 0, 0]);
        bytes.extend_from_slice(&[0, 0, 0, 255, 255, 255]);
        for _ in 0..frame_count {
            bytes.extend_from_slice(&[0x2C, 0, 0, 0, 0, 1, 0, 1, 0, 0x00, 0x02, 0x01, 0x00, 0x00]);
        }
        bytes.push(0x3B);
        bytes
    }

    fn synthetic_apng_with_metadata(
        width: u32,
        height: u32,
        icc_profile: Option<Vec<u8>>,
        exif_metadata: Option<Vec<u8>>,
    ) -> Vec<u8> {
        let mut info = png::Info::with_size(width, height);
        info.color_type = png::ColorType::Rgba;
        info.bit_depth = png::BitDepth::Eight;
        info.icc_profile = icc_profile.map(std::borrow::Cow::Owned);
        info.exif_metadata = exif_metadata.map(std::borrow::Cow::Owned);
        info.animation_control = Some(png::AnimationControl {
            num_frames: 2,
            num_plays: 0,
        });
        info.frame_control = Some(png::FrameControl {
            width,
            height,
            ..Default::default()
        });
        let mut bytes = Vec::new();
        {
            let mut encoder = png::Encoder::with_info(&mut bytes, info).unwrap();
            encoder.set_frame_delay(1, 20).unwrap(); // 50 ms
            let mut writer = encoder.write_header().unwrap();
            for frame_index in 0..2u32 {
                let mut frame = Vec::with_capacity(width as usize * height as usize * 4);
                for y in 0..height {
                    for x in 0..width {
                        let pixel = if frame_index == 0 {
                            [200, 80, 40, 255]
                        } else {
                            [
                                (20 + x * 35) as u8,
                                (30 + y * 40) as u8,
                                (50 + (x + y) * 15) as u8,
                                255,
                            ]
                        };
                        frame.extend_from_slice(&pixel);
                    }
                }
                writer.write_image_data(&frame).unwrap();
            }
        }
        bytes
    }

    fn wide_gamut_icc_profile() -> Vec<u8> {
        let white = lcms2::CIExyY {
            x: 0.3127,
            y: 0.3290,
            Y: 1.0,
        };
        let primaries = lcms2::CIExyYTRIPLE {
            Red: lcms2::CIExyY {
                x: 0.708,
                y: 0.292,
                Y: 1.0,
            },
            Green: lcms2::CIExyY {
                x: 0.170,
                y: 0.797,
                Y: 1.0,
            },
            Blue: lcms2::CIExyY {
                x: 0.131,
                y: 0.046,
                Y: 1.0,
            },
        };
        let transfer = lcms2::ToneCurve::new(1.8);
        lcms2::Profile::new_rgb(&white, &primaries, &[&transfer, &transfer, &transfer])
            .expect("wide-gamut RGB profile")
            .icc()
            .expect("serialize ICC profile")
    }

    fn rotate90_exif() -> Vec<u8> {
        let mut exif = Vec::new();
        exif.extend_from_slice(b"II");
        exif.extend_from_slice(&42u16.to_le_bytes());
        exif.extend_from_slice(&8u32.to_le_bytes());
        exif.extend_from_slice(&1u16.to_le_bytes());
        exif.extend_from_slice(&0x0112u16.to_le_bytes());
        exif.extend_from_slice(&3u16.to_le_bytes());
        exif.extend_from_slice(&1u32.to_le_bytes());
        exif.extend_from_slice(&6u16.to_le_bytes());
        exif.extend_from_slice(&[0, 0]);
        exif.extend_from_slice(&0u32.to_le_bytes());
        exif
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

        let AnimationPlan::AllFrames(anim) =
            plan_for_test(&bytes, 1024, DecodeOptions::default(), usize::MAX)
        else {
            panic!("expected all frames");
        };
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
        let AnimationPlan::AllFrames(single_anim) =
            plan_for_test(&single_play, 1024, DecodeOptions::default(), usize::MAX)
        else {
            panic!("expected all frames");
        };
        assert_eq!(single_anim.loop_count, AnimationLoopCount::Finite(1));
    }

    #[test]
    fn decodes_animated_png_apng_with_delays() {
        let bytes = synthetic_apng(2, 0);
        assert_eq!(detect_animated_format(&bytes), Some(AnimatedFormat::Apng));

        let AnimationPlan::AllFrames(anim) =
            plan_for_test(&bytes, 1024, DecodeOptions::default(), usize::MAX)
        else {
            panic!("expected all frames");
        };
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

        let AnimationPlan::AllFrames(anim) =
            plan_for_test(&bytes, 1024, DecodeOptions::default(), usize::MAX)
        else {
            panic!("expected all frames");
        };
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

    fn solid_gif(width: u16, height: u16, frame_count: usize) -> Vec<u8> {
        let mut bytes = Vec::new();
        {
            let palette = [255, 0, 0, 0, 0, 255];
            let mut encoder = gif::Encoder::new(&mut bytes, width, height, &palette).unwrap();
            encoder.set_repeat(gif::Repeat::Infinite).unwrap();
            let pixels = usize::from(width) * usize::from(height);
            for i in 0..frame_count {
                let frame = gif::Frame::from_indexed_pixels(
                    width,
                    height,
                    vec![(i % 2) as u8; pixels],
                    None,
                );
                encoder.write_frame(&frame).unwrap();
            }
        }
        bytes
    }

    fn square_gif(side: u16, frame_count: usize) -> Vec<u8> {
        solid_gif(side, side, frame_count)
    }

    #[test]
    fn frame_counts_come_from_the_container() {
        assert_eq!(count_gif_frames(&square_gif(4, 7), usize::MAX), 7);
        assert_eq!(count_gif_frames(&square_gif(4, 7), 3), 3);
        assert_eq!(count_webp_frames(&synthetic_animated_webp(0)), 2);
        assert_eq!(apng_frame_count(&synthetic_apng(5, 0)), Some(5));
    }

    #[test]
    fn small_gif_within_allowance_decodes_all_frames_at_display_size() {
        let bytes = synthetic_gif(3, 8, gif::Repeat::Finite(2));
        let allowance = 3 * 4 * 4 * 4;
        let AnimationPlan::AllFrames(anim) =
            plan_for_test(&bytes, 1024, DecodeOptions::default(), allowance)
        else {
            panic!("expected all frames");
        };
        assert_eq!(anim.format, AnimatedFormat::Gif);
        assert_eq!(anim.frames.len(), 3);
        assert_eq!(anim.loop_count, AnimationLoopCount::Finite(3));
        assert_eq!((anim.original_width, anim.original_height), (4, 4));
        assert_eq!(anim.total_bytes, allowance);
        for frame in &anim.frames {
            assert_eq!((frame.width, frame.height), (4, 4));
            assert_eq!(frame.delay, Duration::from_millis(80));
        }

        // Frames stay at their full display size even when the allowance is exact.
        let bytes = square_gif(64, 4);
        let allowance = 4 * 64 * 64 * 4;
        let AnimationPlan::AllFrames(anim) =
            plan_for_test(&bytes, 1024, DecodeOptions::default(), allowance)
        else {
            panic!("expected all frames");
        };
        for frame in &anim.frames {
            assert_eq!((frame.width, frame.height), (64, 64));
        }

        // No 2048px long-edge cap: a wider image decodes at its full display size.
        let bytes = solid_gif(3000, 1, 2);
        let allowance = 2 * 3000 * 4;
        let AnimationPlan::AllFrames(anim) =
            plan_for_test(&bytes, 3000, DecodeOptions::default(), allowance)
        else {
            panic!("expected all frames");
        };
        assert_eq!((anim.original_width, anim.original_height), (3000, 1));
        for frame in &anim.frames {
            assert_eq!((frame.width, frame.height), (3000, 1));
        }
    }

    #[test]
    fn long_gif_streams_every_frame_and_restarts_identically() {
        let bytes = distinct_color_gif(700, 2);
        let allowance = 699 * 2 * 2 * 4;
        let AnimationPlan::Stream(mut stream) =
            plan_for_test(&bytes, 1024, DecodeOptions::default(), allowance)
        else {
            panic!("expected stream");
        };
        assert_eq!(stream.format(), AnimatedFormat::Gif);
        assert_eq!(stream.loop_count(), AnimationLoopCount::Finite(5));
        assert_eq!(stream.original_dimensions(), (2, 2));
        assert_eq!(stream.frame_dimensions(), (2, 2));
        assert_eq!(stream.declared_frame_count(), 700);

        let mut first_pass = Vec::new();
        while let Some(frame) = stream.next_frame().expect("decode streamed gif frame") {
            let index = first_pass.len();
            assert_eq!((frame.width, frame.height), (2, 2), "frame {index}");
            let expected_delay = Duration::from_millis(u64::from(2 + (index % 4) as u16) * 10);
            assert_eq!(frame.delay, expected_delay, "frame {index} delay");
            let mut expected_pixels = Vec::with_capacity(16);
            for _ in 0..4 {
                expected_pixels.extend_from_slice(&distinct_color(index));
            }
            assert_eq!(
                frame.pixels.as_slice(),
                expected_pixels.as_slice(),
                "frame {index} pixels"
            );
            first_pass.push(frame);
        }
        assert_eq!(first_pass.len(), 700);
        assert!(stream.next_frame().expect("finished gif stream").is_none());

        let first_pixels = first_pass[0].pixels.as_slice().to_vec();
        stream.restart().expect("restart gif stream");
        let first = stream
            .next_frame()
            .expect("decode restarted gif frame")
            .expect("first frame after restart");
        assert_eq!(first.pixels.as_slice(), first_pixels.as_slice());
        assert_eq!(first.width, first_pass[0].width);
        assert_eq!(first.height, first_pass[0].height);
        assert_eq!(first.delay, first_pass[0].delay);
    }

    #[test]
    fn webp_and_apng_streams_match_all_frames() {
        let cases = [
            (
                AnimatedFormat::Webp,
                synthetic_animated_webp(3),
                2usize,
                AnimationLoopCount::Finite(3),
            ),
            (
                AnimatedFormat::Apng,
                synthetic_apng(3, 0),
                3usize,
                AnimationLoopCount::Infinite,
            ),
        ];
        for (format, bytes, frame_count, loop_count) in cases {
            let AnimationPlan::AllFrames(all) =
                plan_for_test(&bytes, 1024, DecodeOptions::default(), usize::MAX)
            else {
                panic!("expected all frames for {format:?}");
            };
            assert_eq!(all.format, format);
            assert_eq!(all.loop_count, loop_count);
            assert_eq!(all.frames.len(), frame_count);

            let AnimationPlan::Stream(mut stream) =
                plan_for_test(&bytes, 1024, DecodeOptions::default(), 0)
            else {
                panic!("expected stream for {format:?}");
            };
            assert_eq!(stream.format(), format);
            assert_eq!(stream.loop_count(), loop_count);
            assert_eq!(stream.original_dimensions(), (4, 4));
            assert_eq!(stream.frame_dimensions(), (4, 4));
            assert_eq!(stream.declared_frame_count(), frame_count);
            let streamed = drain_frames(&mut stream);
            assert_frames_equal(&streamed, &all.frames);
        }
    }

    #[test]
    fn streams_start_with_the_planning_frames_and_restart_drops_them() {
        for bytes in [
            synthetic_gif(3, 10, gif::Repeat::Infinite),
            synthetic_animated_webp(3),
            synthetic_apng(3, 0),
        ] {
            let AnimationPlan::AllFrames(all) =
                plan_for_test(&bytes, 1024, DecodeOptions::default(), usize::MAX)
            else {
                panic!("expected all frames");
            };

            // Over the allowance: the two frames decoded while planning are
            // played first, and the sequence is unchanged.
            let AnimationPlan::Stream(mut stream) =
                plan_for_test(&bytes, 1024, DecodeOptions::default(), 0)
            else {
                panic!("expected stream");
            };
            assert_eq!(stream.prefetched.len(), 2);
            assert_frames_equal(&drain_frames(&mut stream), &all.frames);
            stream.restart().unwrap();
            assert_frames_equal(&drain_frames(&mut stream), &all.frames);

            // A restart while planning frames are still queued drops them, so
            // the next pass does not replay a stale frame.
            let AnimationPlan::Stream(mut stream) =
                plan_for_test(&bytes, 1024, DecodeOptions::default(), 0)
            else {
                panic!("expected stream");
            };
            stream.next_frame().unwrap().expect("first frame");
            assert_eq!(stream.prefetched.len(), 1);
            stream.restart().unwrap();
            assert!(stream.prefetched.is_empty());
            assert_frames_equal(&drain_frames(&mut stream), &all.frames);
        }
    }

    #[test]
    fn a_gif_without_its_end_marker_plays_the_frames_it_has() {
        let whole = synthetic_gif(4, 5, gif::Repeat::Infinite);
        assert_eq!(whole.last(), Some(&0x3B));
        let unterminated = whole[..whole.len() - 1].to_vec();
        let mut padded = unterminated.clone();
        padded.extend([0, 0]);
        // Cut inside the last frame.
        let cut = whole[..whole.len() - 6].to_vec();
        for (bytes, frames) in [(unterminated, 4), (padded, 4), (cut, 3)] {
            let bytes: Arc<[u8]> = Arc::from(bytes);
            let AnimationPlan::AllFrames(animation) = plan_animation(
                Arc::clone(&bytes),
                1024,
                DecodeOptions::default(),
                usize::MAX,
                &|| false,
            )
            .unwrap() else {
                panic!("expected every frame");
            };
            assert_eq!(animation.frames.len(), frames);

            let AnimationPlan::Stream(mut stream) =
                plan_animation(bytes, 1024, DecodeOptions::default(), 0, &|| false).unwrap()
            else {
                panic!("expected a stream");
            };
            for _pass in 0..2 {
                let mut shown = 0;
                while stream.next_frame().unwrap().is_some() {
                    shown += 1;
                }
                assert_eq!(shown, frames);
                stream.restart().unwrap();
            }
        }
    }

    #[test]
    fn static_gif_and_single_frame_apng_are_not_animated() {
        let single_frame_apng = synthetic_apng(1, 0);
        assert_eq!(apng_frame_count(&single_frame_apng), Some(1));
        for bytes in [
            synthetic_gif(1, 10, gif::Repeat::Infinite),
            single_frame_apng,
        ] {
            let plan = plan_for_test(&bytes, 1024, DecodeOptions::default(), usize::MAX);
            assert!(matches!(plan, AnimationPlan::NotAnimated));
        }
    }

    #[test]
    fn more_than_100000_declared_frames_is_treated_as_hostile() {
        let bytes = hostile_declared_gif(MAX_DECLARED_ANIMATION_FRAMES + 1);
        assert_eq!(detect_animated_format(&bytes), Some(AnimatedFormat::Gif));
        let plan = plan_for_test(&bytes, 1024, DecodeOptions::default(), usize::MAX);
        assert!(matches!(plan, AnimationPlan::NotAnimated));
    }

    #[test]
    fn streamed_frames_match_all_frames_with_icc_and_exif_orientation() {
        let bytes = synthetic_apng_with_metadata(
            6,
            4,
            Some(wide_gamut_icc_profile()),
            Some(rotate90_exif()),
        );
        let options = metadata_options(true, true);
        let AnimationPlan::AllFrames(all) = plan_for_test(&bytes, 1024, options, usize::MAX) else {
            panic!("expected all frames");
        };
        assert_eq!(all.format, AnimatedFormat::Apng);
        assert_eq!(all.frames.len(), 2);
        assert_eq!((all.original_width, all.original_height), (4, 6));
        for frame in &all.frames {
            assert_eq!((frame.width, frame.height), (4, 6));
        }

        let AnimationPlan::Stream(mut stream) = plan_for_test(&bytes, 1024, options, 0) else {
            panic!("expected stream");
        };
        assert_eq!(stream.original_dimensions(), (4, 6));
        assert_eq!(stream.frame_dimensions(), (4, 6));
        let streamed = drain_frames(&mut stream);
        assert_frames_equal(&streamed, &all.frames);

        let AnimationPlan::AllFrames(without_icc) =
            plan_for_test(&bytes, 1024, metadata_options(false, true), usize::MAX)
        else {
            panic!("expected all frames without ICC");
        };
        for (index, (converted, unconverted)) in
            all.frames.iter().zip(&without_icc.frames).enumerate()
        {
            assert_ne!(
                converted.pixels.as_slice(),
                unconverted.pixels.as_slice(),
                "frame {index} should change under ICC"
            );
        }
        let converted = all.frames[0].pixels.as_slice();
        let original = without_icc.frames[0].pixels.as_slice();
        assert_eq!(&original[..4], &[200, 80, 40, 255]);
        assert!(
            converted[0] > original[0],
            "red should increase under the wide-gamut profile: {converted:?} vs {original:?}"
        );
        assert!(
            converted[1] < original[1],
            "green should decrease under the wide-gamut profile: {converted:?} vs {original:?}"
        );
        assert_eq!(converted[3], original[3]);

        let AnimationPlan::AllFrames(without_exif) =
            plan_for_test(&bytes, 1024, metadata_options(true, false), usize::MAX)
        else {
            panic!("expected all frames without EXIF");
        };
        assert_eq!(
            (without_exif.original_width, without_exif.original_height),
            (6, 4)
        );
        assert_eq!(
            (without_exif.frames[0].width, without_exif.frames[0].height),
            (6, 4)
        );
        assert_ne!(
            without_exif.frames[1].pixels.as_slice(),
            all.frames[1].pixels.as_slice(),
            "orientation should reorder the patterned frame"
        );

        let AnimationPlan::Stream(mut plain_stream) =
            plan_for_test(&bytes, 1024, metadata_options(true, false), 0)
        else {
            panic!("expected stream without EXIF");
        };
        assert_eq!(plain_stream.original_dimensions(), (6, 4));
        assert_eq!(plain_stream.frame_dimensions(), (6, 4));
        let plain_frames = drain_frames(&mut plain_stream);
        assert_eq!((plain_frames[0].width, plain_frames[0].height), (6, 4));
    }

    #[test]
    fn cancellation_before_the_first_frame_returns_cancelled() {
        let bytes = synthetic_gif(3, 8, gif::Repeat::Infinite);
        let checks = std::cell::Cell::new(0usize);
        let cancel_immediately = || {
            checks.set(checks.get() + 1);
            true
        };
        let plan = plan_animation(
            Arc::from(bytes.as_slice()),
            1024,
            DecodeOptions::default(),
            usize::MAX,
            &cancel_immediately,
        )
        .expect("plan cancelled animation");
        assert!(matches!(plan, AnimationPlan::Cancelled));
        assert_eq!(checks.get(), 1);

        let stream_checks = std::cell::Cell::new(0usize);
        let cancel_stream_immediately = || {
            stream_checks.set(stream_checks.get() + 1);
            true
        };
        let plan = plan_animation(
            Arc::from(bytes.as_slice()),
            1024,
            DecodeOptions::default(),
            0,
            &cancel_stream_immediately,
        )
        .expect("plan cancelled stream");
        assert!(matches!(plan, AnimationPlan::Cancelled));
        assert_eq!(stream_checks.get(), 1);

        let plan = plan_animation(
            Arc::from(bytes.as_slice()),
            1024,
            DecodeOptions::default(),
            usize::MAX,
            &|| true,
        )
        .expect("plan immediately cancelled animation");
        assert!(matches!(plan, AnimationPlan::Cancelled));
    }

    #[test]
    fn cancelled_decode_stops_before_the_next_frame() {
        let checks = std::cell::Cell::new(0usize);
        let cancel_after_three_frames = || {
            checks.set(checks.get() + 1);
            checks.get() > 3
        };
        let plan = plan_animation(
            Arc::from(square_gif(16, 50).as_slice()),
            1024,
            DecodeOptions::default(),
            usize::MAX,
            &cancel_after_three_frames,
        )
        .expect("decode gif");
        assert!(matches!(plan, AnimationPlan::Cancelled));
        assert_eq!(checks.get(), 4);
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
