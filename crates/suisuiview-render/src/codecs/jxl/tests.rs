use super::{decode_jxl, unpremultiply};
use suisuiview_foundation::decoder_backend::{detect_format, DecoderFormat};

/// A 240x135 JPEG XL codestream, the example in jxl-oxide's crate
/// documentation (MIT OR Apache-2.0).
pub(crate) const JXL_240X135: [u8; 42] = [
    0xff, 0x0a, 0x30, 0x54, 0x10, 0x09, 0x08, 0x06, 0x01, 0x00, 0x78, 0x00, 0x4b, 0x38, 0x41, 0x3c,
    0xb6, 0x3a, 0x51, 0xfe, 0x00, 0x47, 0x1e, 0xa0, 0x85, 0xb8, 0x27, 0x1a, 0x48, 0x45, 0x84, 0x1b,
    0x71, 0x4f, 0xa8, 0x3e, 0x8e, 0x30, 0x03, 0x92, 0x84, 0x01,
];

/// The same codestream in the ISO BMFF container.
fn in_container(codestream: &[u8]) -> Vec<u8> {
    let mut bytes = vec![
        0x00, 0x00, 0x00, 0x0C, b'J', b'X', b'L', b' ', 0x0D, 0x0A, 0x87, 0x0A,
    ];
    bytes.extend_from_slice(&[0x00, 0x00, 0x00, 0x14]);
    bytes.extend_from_slice(b"ftypjxl \0\0\0\0jxl ");
    bytes.extend_from_slice(&(8 + codestream.len() as u32).to_be_bytes());
    bytes.extend_from_slice(b"jxlc");
    bytes.extend_from_slice(codestream);
    bytes
}

/// A codestream that holds only a size header and default metadata.
fn header_only(width: u32, height: u32) -> Vec<u8> {
    let mut bits = BitWriter::default();
    bits.push(0x0AFF, 16); // signature, read LSB first
    bits.push(0, 1); // not a multiple of 8
                     // U32(1 + u(9), 1 + u(13), 1 + u(18), 1 + u(30)); always selector 2.
    bits.push(2, 2);
    bits.push(height - 1, 18);
    bits.push(0, 3); // explicit width follows
    bits.push(2, 2);
    bits.push(width - 1, 18);
    bits.push(1, 1); // all_default metadata
    bits.push(1, 1); // default transform data
    bits.bytes
}

#[derive(Default)]
struct BitWriter {
    bytes: Vec<u8>,
    len: usize,
}

impl BitWriter {
    fn push(&mut self, value: u32, count: usize) {
        for bit in 0..count {
            if self.len.is_multiple_of(8) {
                self.bytes.push(0);
            }
            if value >> bit & 1 == 1 {
                *self.bytes.last_mut().unwrap() |= 1 << (self.len % 8);
            }
            self.len += 1;
        }
    }
}

#[test]
fn codestream_decodes_to_opaque_rgba() {
    let decoded = decode_jxl(&JXL_240X135, false).unwrap();
    assert_eq!((decoded.rgba.width, decoded.rgba.height), (240, 135));
    assert_eq!(decoded.orientation, 1);
    assert_eq!(decoded.rgba.pixels.len(), 240 * 135 * 4);
    assert!(decoded
        .rgba
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .all(|pixel| pixel[3] == 255));
    // The first row is a ramp.
    assert!(decoded.rgba.pixels[0] < decoded.rgba.pixels[4 * 10]);
}

#[test]
fn srgb_conversion_keeps_an_srgb_image_unchanged() {
    let plain = decode_jxl(&JXL_240X135, false).unwrap();
    let converted = decode_jxl(&JXL_240X135, true).unwrap();
    assert_eq!(plain.rgba.pixels, converted.rgba.pixels);
}

#[test]
fn container_and_codestream_decode_alike() {
    let wrapped = in_container(&JXL_240X135);
    assert_eq!(detect_format(&wrapped), Some(DecoderFormat::Jxl));
    assert_eq!(detect_format(&JXL_240X135), Some(DecoderFormat::Jxl));
    let bare = decode_jxl(&JXL_240X135, false).unwrap();
    let boxed = decode_jxl(&wrapped, false).unwrap();
    assert_eq!(bare.rgba.pixels, boxed.rgba.pixels);
}

#[test]
fn truncated_and_damaged_codestreams_fail_cleanly() {
    for cut in [2, 5, 12, 24, 41] {
        assert!(decode_jxl(&JXL_240X135[..cut], false).is_err(), "cut {cut}");
    }
    let mut damaged = JXL_240X135;
    for byte in &mut damaged[6..] {
        *byte = byte.rotate_left(3) ^ 0xA5;
    }
    // Damaged data may still parse as some image; it must not panic.
    let _ = decode_jxl(&damaged, false);
}

#[test]
fn oversized_dimensions_fail_before_decoding() {
    let over_limit = suisuiview_foundation::limits::MAX_DECODE_DIMENSION + 1;
    let error = decode_jxl(&header_only(over_limit, 8), false)
        .err()
        .unwrap();
    assert!(error.contains("exceed backend limit"), "{error}");
    let error = decode_jxl(&header_only(10_000, 10_000), false)
        .err()
        .unwrap();
    assert!(error.contains("too large"), "{error}");
}

#[test]
fn header_without_frames_reports_missing_frame() {
    let error = decode_jxl(&header_only(64, 64), false).err().unwrap();
    assert!(error.contains("first frame"), "{error}");
}

#[test]
fn associated_alpha_becomes_straight_alpha() {
    let mut pixels = vec![50, 100, 0, 128, 10, 20, 30, 255, 9, 9, 9, 0];
    unpremultiply(&mut pixels);
    assert_eq!(pixels, [100, 199, 0, 128, 10, 20, 30, 255, 9, 9, 9, 0]);
}
