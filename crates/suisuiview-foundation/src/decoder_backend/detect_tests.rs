use super::{detect_format, looks_like_tga, DecoderFormat};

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

#[test]
fn only_a_consistent_header_counts_as_tga() {
    // 5x3, 24 bits, uncompressed colours.
    let mut tga = [0_u8; 18];
    tga[2] = 2;
    tga[12] = 5;
    tga[14] = 3;
    tga[16] = 24;
    assert!(looks_like_tga(&tga));
    assert_eq!(detect_format(&tga), None);

    assert!(!looks_like_tga(&tga[..17]));
    for (offset, value) in [
        (1, 2),     // no such colour map type
        (2, 1),     // an indexed image without its colour map
        (2, 4),     // no such image type
        (12, 0),    // no width
        (14, 0),    // no height
        (16, 12),   // no such depth
        (17, 0x40), // reserved bits
    ] {
        let mut broken = tga;
        broken[offset] = value;
        assert!(!looks_like_tga(&broken), "byte {offset} = {value}");
    }
}

#[test]
fn svg_root_after_a_long_comment_is_detected() {
    let mut svg = b"<!-- ".to_vec();
    svg.resize(svg.len() + 6 * 1024, b'x');
    svg.extend_from_slice(b" -->\n<svg xmlns=\"http://www.w3.org/2000/svg\"/>");
    assert_eq!(detect_format(&svg), Some(DecoderFormat::Svg));
}

#[test]
fn svg_root_after_a_doctype_with_an_internal_subset_is_detected() {
    let svg = br#"<?xml version="1.0"?>
<!DOCTYPE svg [
  <!ENTITY greater ">">
  <!ELEMENT svg ANY>
  <!-- ]> inside a comment -->
]>
<svg xmlns="http://www.w3.org/2000/svg"/>"#;
    assert_eq!(detect_format(svg), Some(DecoderFormat::Svg));
}

#[test]
fn svg_root_after_an_xml_declaration_and_processing_instruction_is_detected() {
    let svg = b"\xEF\xBB\xBF \r\n<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<?xml-stylesheet type=\"text/css\" href=\"style.css\"?>\n<svg/>";
    assert_eq!(detect_format(svg), Some(DecoderFormat::Svg));
}

#[test]
fn svg_root_with_a_prefix_is_detected() {
    assert_eq!(
        detect_format(b"<svg:svg xmlns:svg=\"http://www.w3.org/2000/svg\"/>"),
        Some(DecoderFormat::Svg)
    );
}

#[test]
fn svgz_root_after_a_long_prolog_is_detected() {
    use std::io::Write;

    let mut svg = b"<!-- ".to_vec();
    svg.resize(svg.len() + 6 * 1024, b'x');
    svg.extend_from_slice(b" -->\n<svg/>");
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(&svg).unwrap();
    let gzip = encoder.finish().unwrap();
    assert_eq!(detect_format(&gzip), Some(DecoderFormat::Svg));
}

fn gzip(bytes: &[u8]) -> Vec<u8> {
    use std::io::Write;

    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(bytes).unwrap();
    encoder.finish().unwrap()
}

#[test]
fn svgz_probe_stops_once_the_root_is_seen() {
    let mut svg = b"<svg xmlns=\"http://www.w3.org/2000/svg\">".to_vec();
    while svg.len() < 3 * 1024 * 1024 {
        svg.extend_from_slice(b"<rect width=\"1\" height=\"1\"/>\n");
    }
    svg.extend_from_slice(b"</svg>");
    let compressed = gzip(&svg);
    assert_eq!(super::svgz_signature_len(&compressed), Some(4 * 1024));
    assert_eq!(detect_format(&compressed), Some(DecoderFormat::Svg));
}

#[test]
fn svgz_root_split_across_a_probe_step_is_detected() {
    // `<svg` ends exactly at the first 4 KiB step, so only the next step
    // shows where the element name ends.
    let mut svg = b"<!--".to_vec();
    svg.resize(4 * 1024 - 7, b'x');
    svg.extend_from_slice(b"--><svg");
    assert_eq!(svg.len(), 4 * 1024);
    svg.extend_from_slice(b" xmlns=\"http://www.w3.org/2000/svg\"/>");
    let compressed = gzip(&svg);
    assert_eq!(super::svgz_signature_len(&compressed), Some(svg.len()));
    assert_eq!(detect_format(&compressed), Some(DecoderFormat::Svg));
}

#[test]
fn gzip_that_is_not_svg_is_not_detected() {
    let mut text = Vec::new();
    while text.len() < 2 * 1024 * 1024 {
        text.extend_from_slice(b"plain log line, not markup\n");
    }
    let compressed = gzip(&text);
    assert_eq!(super::svgz_signature_len(&compressed), None);
    assert_eq!(detect_format(&compressed), None);
    assert_eq!(detect_format(&gzip(b"<html><svg/></html>")), None);
}

#[test]
fn svg_like_text_is_not_detected_as_svg() {
    let html = b"<!DOCTYPE html>\n<html><body><svg><circle/></svg></body></html>";
    assert_eq!(detect_format(html), None);
    assert_eq!(detect_format(b"<!-- <svg> --><html/>"), None);
    assert_eq!(
        detect_format(b"This text mentions <svg> on its first line.\n"),
        None
    );
}

#[test]
fn a_prolog_that_reaches_the_probe_bound_is_not_svg() {
    let mut svg = b"<!--".to_vec();
    svg.resize(1024 * 1024, b'x');
    svg.extend_from_slice(b"--><svg/>");
    assert_eq!(detect_format(&svg), None);
}
