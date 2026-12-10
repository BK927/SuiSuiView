use super::{detect_format, DecoderFormat};

/// A minimal TIFF header whose IFD0 holds `tags` (no values needed).
fn tiff_with_tags(little: bool, tags: &[u16]) -> Vec<u8> {
    let u16b = |value: u16| {
        if little {
            value.to_le_bytes()
        } else {
            value.to_be_bytes()
        }
    };
    let mut bytes = if little {
        b"II*\x00\x08\x00\x00\x00".to_vec()
    } else {
        b"MM\x00*\x00\x00\x00\x08".to_vec()
    };
    bytes.extend_from_slice(&u16b(tags.len() as u16));
    for &tag in tags {
        bytes.extend_from_slice(&u16b(tag));
        bytes.extend_from_slice(&[0; 10]);
    }
    bytes.extend_from_slice(&[0; 4]);
    bytes
}

#[test]
fn camera_raw_is_told_apart_from_plain_tiff() {
    // DNG names its version in IFD0.
    assert_eq!(
        detect_format(&tiff_with_tags(true, &[0x0100, 0xC612])),
        Some(DecoderFormat::CameraRaw)
    );
    // NEF/ARW/PEF: a camera make plus sub-IFDs with the sensor data.
    assert_eq!(
        detect_format(&tiff_with_tags(false, &[0x010F, 0x014A])),
        Some(DecoderFormat::CameraRaw)
    );
    // An ordinary TIFF, even from a camera maker's software, stays TIFF.
    assert_eq!(
        detect_format(&tiff_with_tags(true, &[0x0100, 0x010F])),
        None
    );
    assert_eq!(detect_format(&tiff_with_tags(true, &[0x014A])), None);
    // A truncated IFD is not RAW.
    assert_eq!(detect_format(b"II*\x00\xff\xff\x00\x00"), None);

    let mut cr2 = tiff_with_tags(true, &[0x0100]);
    cr2[8..10].copy_from_slice(b"CR");
    assert_eq!(detect_format(&cr2), Some(DecoderFormat::CameraRaw));
    for prefix in [
        b"FUJIFILMCCD-RAW 0201".as_slice(),
        b"IIRO\x08\x00\x00\x00",
        b"IIU\x00\x08\x00\x00\x00",
        b"II\x1a\x00\x00\x00HEAPCCDR",
        b"\x00\x00\x00\x18ftypcrx \x00\x00\x00\x01",
    ] {
        assert_eq!(
            detect_format(prefix),
            Some(DecoderFormat::CameraRaw),
            "{prefix:?}"
        );
    }
}

#[test]
fn heif_and_jpeg_xr_are_recognized_and_avif_stays_avif() {
    let mut heic = b"\x00\x00\x00\x18ftypheic\x00\x00\x00\x00mif1heic".to_vec();
    heic.extend_from_slice(&[0; 8]);
    assert_eq!(detect_format(&heic), Some(DecoderFormat::Heif));
    let mut avif = b"\x00\x00\x00\x20ftypavif\x00\x00\x00\x00mif1".to_vec();
    avif.extend_from_slice(&[0; 12]);
    assert_eq!(detect_format(&avif), Some(DecoderFormat::Avif));
    assert_eq!(
        detect_format(b"II\xbc\x01\x20\x00\x00\x00"),
        Some(DecoderFormat::JpegXr)
    );
}
