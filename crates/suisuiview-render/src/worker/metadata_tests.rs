//! The JPEG metadata read (a borrowed zune-jpeg header parse plus a slice search for the Exif
//! segment) must return exactly what the `image`-decoder read released in 1.0.1 returned. That
//! read is kept here as the oracle.

use super::{image_reader, jpeg, jpeg_exif_orientation, read_image_metadata, ImageMetadata};
use image::codecs::jpeg::JpegEncoder;
use image::metadata::Orientation;
use image::{ExtendedColorType, ImageDecoder};
use std::io::{BufReader, Cursor};

/// `read_image_metadata` as released in 1.0.1, when JPEG still built `image`'s decoder.
fn decoder_metadata(bytes: &[u8], need_icc: bool, need_orientation: bool) -> ImageMetadata {
    let mut metadata = ImageMetadata::default();
    if !need_icc && !need_orientation {
        return metadata;
    }

    match image_reader(bytes)
        .and_then(|reader| reader.into_decoder().map_err(|error| error.to_string()))
    {
        Ok(mut decoder) => {
            if need_icc {
                metadata.icc_profile = decoder.icc_profile().map_err(|error| error.to_string());
            }
            if need_orientation {
                metadata.orientation = decoder
                    .orientation()
                    .ok()
                    .filter(|orientation| *orientation != Orientation::NoTransforms);
            }
        }
        Err(error) => {
            if need_icc {
                metadata.icc_profile = Err(error);
            }
        }
    }

    if need_orientation && metadata.orientation.is_none() && jpeg::is_jpeg(bytes) {
        metadata.orientation = exif_orientation_from_container(bytes)
            .filter(|orientation| *orientation != Orientation::NoTransforms);
    }

    metadata
}

fn exif_orientation_from_container(bytes: &[u8]) -> Option<Orientation> {
    let mut reader = BufReader::new(Cursor::new(bytes));
    let exif = exif::Reader::new().read_from_container(&mut reader).ok()?;
    let field = exif.get_field(exif::Tag::Orientation, exif::In::PRIMARY)?;
    let value = field.value.get_uint(0)?;
    Orientation::from_exif(u8::try_from(value).ok()?)
}

type Observed = (Result<Option<Vec<u8>>, String>, Option<Orientation>);

/// Compares both reads for every flag combination a caller can ask for, and the Exif fallback on
/// its own, then returns the decoder read with both flags on.
#[track_caller]
fn assert_same_as_decoder(case: &str, bytes: &[u8]) -> Observed {
    for (need_icc, need_orientation) in [(true, true), (true, false), (false, true)] {
        let expected = observed(decoder_metadata(bytes, need_icc, need_orientation));
        let actual = observed(read_image_metadata(bytes, need_icc, need_orientation));
        assert!(
            actual == expected,
            "{case} (icc {need_icc}, orientation {need_orientation}): decoder read {}, new read {}",
            describe(&expected),
            describe(&actual)
        );
    }
    if jpeg::is_jpeg(bytes) {
        assert_eq!(
            jpeg_exif_orientation(bytes),
            exif_orientation_from_container(bytes),
            "{case}: Exif fallback"
        );
    }
    observed(decoder_metadata(bytes, true, true))
}

fn observed(metadata: ImageMetadata) -> Observed {
    (metadata.icc_profile, metadata.orientation)
}

fn describe((icc, orientation): &Observed) -> String {
    let icc = match icc {
        Ok(Some(profile)) => format!("ICC {} bytes", profile.len()),
        Ok(None) => "no ICC".to_owned(),
        Err(error) => format!("ICC error {error:?}"),
    };
    format!("{icc}, orientation {orientation:?}")
}

const AFTER_SOI: usize = 2;
const APP1: u8 = 0xE1;
const APP2: u8 = 0xE2;
/// 65_535 minus the length field and the `ICC_PROFILE\0`, sequence and count bytes.
const ICC_SEGMENT_DATA_MAX: usize = 65_519;

/// 16x16 progressive JPEG written by Pillow (`progressive=True, optimize=True`): DHT and SOS
/// segments repeat between its scans.
const PROGRESSIVE_JPEG: &str = concat!(
    "ffd8ffe000104a46494600010100000100010000ffdb004300100b0c0e0c0a100e0d0e1211101318281a1816",
    "16183123251d283a333d3c3933383740485c4e404457453738506d51575f626768673e4d71797064785c6567",
    "63ffdb0043011112121815182f1a1a2f63423842636363636363636363636363636363636363636363636363",
    "6363636363636363636363636363636363636363636363636363ffc200110800100010030122000211010311",
    "01ffc4001500010100000000000000000000000000000405ffc4001401010000000000000000000000000000",
    "0000ffda000c030100021003100000019ab4b0ffc400161000030000000000000000000000000000000203ff",
    "da0008010100010502598b31662ccfffc4001511010100000000000000000000000000000300ffda00080103",
    "01013f0107bfffc4001511010100000000000000000000000000000100ffda0008010201013f011bffc40014",
    "100100000000000000000000000000000020ffda0008010100063f021fffc400141001000000000000000000",
    "00000000000020ffda0008010100013f21001fffda000c0301000200030000001063ffc40016110003000000",
    "0000000000000000000000002131ffda0008010301013f109b3fffc400141101000000000000000000000000",
    "00000000ffda0008010201013f107fffc400161000030000000000000000000000000000002131ffda000801",
    "0100013f109224892248ffd9",
);

/// 16x16 four-component Adobe CMYK JPEG written by Pillow.
const CMYK_JPEG: &str = concat!(
    "ffd8ffee000e41646f626500640000000000ffdb004300100b0c0e0c0a100e0d0e1211101318281a18161618",
    "3123251d283a333d3c3933383740485c4e404457453738506d51575f626768673e4d71797064785c656763ff",
    "c000140800100010044311004d11005911004b1100ffc4001f00000105010101010101000000000000000001",
    "02030405060708090a0bffc400b5100002010303020403050504040000017d01020300041105122131410613",
    "516107227114328191a1082342b1c11552d1f02433627282090a161718191a25262728292a3435363738393a",
    "434445464748494a535455565758595a636465666768696a737475767778797a838485868788898a92939495",
    "969798999aa2a3a4a5a6a7a8a9aab2b3b4b5b6b7b8b9bac2c3c4c5c6c7c8c9cad2d3d4d5d6d7d8d9dae1e2e3",
    "e4e5e6e7e8e9eaf1f2f3f4f5f6f7f8f9faffda000e0443004d0059004b00003f00e6f44fe1ae6ffb1ffd9ae6",
    "ecacfa715e815e81a27f0d1fd8ff00ecd7416567d38a2bcff44fe1af40fec7ff00668b2b3e9c515e81a27f0d",
    "1fd8ff00ecd7416567d38a2bffd9",
);

fn from_hex(hex: &str) -> Vec<u8> {
    let (pairs, odd) = hex.as_bytes().as_chunks::<2>();
    assert!(odd.is_empty());
    pairs
        .iter()
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect()
}

fn baseline_jpeg(color: ExtendedColorType) -> Vec<u8> {
    let (width, height) = (24u32, 16u32);
    let channels = if color == ExtendedColorType::L8 { 1 } else { 3 };
    let pixels: Vec<u8> = (0..width * height * channels)
        .map(|index| (index * 7 % 251) as u8)
        .collect();
    let mut jpeg = Vec::new();
    JpegEncoder::new(&mut jpeg)
        .encode(&pixels, width, height, color)
        .unwrap();
    jpeg
}

fn segment(marker: u8, payload: &[u8]) -> Vec<u8> {
    let length = u16::try_from(payload.len() + 2).unwrap();
    let mut bytes = vec![0xFF, marker];
    bytes.extend_from_slice(&length.to_be_bytes());
    bytes.extend_from_slice(payload);
    bytes
}

fn insert_at(jpeg: &[u8], at: usize, segments: &[Vec<u8>]) -> Vec<u8> {
    let mut bytes = jpeg[..at].to_vec();
    for segment in segments {
        bytes.extend_from_slice(segment);
    }
    bytes.extend_from_slice(&jpeg[at..]);
    bytes
}

/// Offset of the first `marker` in a fixture that has no inserted segments yet.
fn marker_offset(jpeg: &[u8], marker: u8, nth: usize) -> usize {
    jpeg.windows(2)
        .enumerate()
        .filter(|(_, pair)| *pair == [0xFF, marker])
        .nth(nth)
        .unwrap()
        .0
}

#[derive(Debug, Clone, Copy)]
enum ByteOrder {
    Little,
    Big,
}

impl ByteOrder {
    fn u16(self, value: u16) -> [u8; 2] {
        match self {
            Self::Little => value.to_le_bytes(),
            Self::Big => value.to_be_bytes(),
        }
    }

    fn u32(self, value: u32) -> [u8; 4] {
        match self {
            Self::Little => value.to_le_bytes(),
            Self::Big => value.to_be_bytes(),
        }
    }
}

/// An IFD entry: tag, TIFF type, count and the 4-byte value field.
type Entry = (u16, u16, u32, [u8; 4]);

/// Orientation as a SHORT (type 3, left-justified in the value field) or a LONG (type 4).
fn orientation_entry(order: ByteOrder, field_type: u16, value: u16) -> Entry {
    let field = if field_type == 3 {
        let [a, b] = order.u16(value);
        [a, b, 0, 0]
    } else {
        order.u32(u32::from(value))
    };
    (0x0112, field_type, 1, field)
}

fn exif_payload(order: ByteOrder, entries: &[Entry]) -> Vec<u8> {
    let mut payload = b"Exif\0\0".to_vec();
    payload.extend_from_slice(match order {
        ByteOrder::Little => b"II",
        ByteOrder::Big => b"MM",
    });
    payload.extend_from_slice(&order.u16(42));
    payload.extend_from_slice(&order.u32(8));
    payload.extend_from_slice(&order.u16(u16::try_from(entries.len()).unwrap()));
    for &(tag, field_type, count, field) in entries {
        payload.extend_from_slice(&order.u16(tag));
        payload.extend_from_slice(&order.u16(field_type));
        payload.extend_from_slice(&order.u32(count));
        payload.extend_from_slice(&field);
    }
    payload.extend_from_slice(&order.u32(0));
    payload
}

fn exif_segment(order: ByteOrder, orientation: u16) -> Vec<u8> {
    segment(
        APP1,
        &exif_payload(order, &[orientation_entry(order, 3, orientation)]),
    )
}

fn icc_segment(sequence: u8, count: u8, data: &[u8]) -> Vec<u8> {
    let mut payload = b"ICC_PROFILE\0".to_vec();
    payload.extend_from_slice(&[sequence, count]);
    payload.extend_from_slice(data);
    segment(APP2, &payload)
}

/// `profile` as numbered APP2 segments of at most `chunk` bytes, in order.
fn icc_segments(profile: &[u8], chunk: usize) -> Vec<Vec<u8>> {
    let chunks: Vec<&[u8]> = profile.chunks(chunk).collect();
    let count = u8::try_from(chunks.len()).unwrap();
    (1..=count)
        .zip(&chunks)
        .map(|(sequence, data)| icc_segment(sequence, count, data))
        .collect()
}

/// Deterministic profile bytes, 0xFF included, which must not read as markers.
fn synthetic_profile(len: usize) -> Vec<u8> {
    (0..len)
        .map(|index| ((index * 31) ^ (index >> 7)) as u8)
        .collect()
}

#[test]
fn jpegs_without_metadata_match_decoder() {
    for (case, jpeg) in [
        ("baseline RGB", baseline_jpeg(ExtendedColorType::Rgb8)),
        ("baseline gray", baseline_jpeg(ExtendedColorType::L8)),
        ("progressive", from_hex(PROGRESSIVE_JPEG)),
        ("CMYK", from_hex(CMYK_JPEG)),
    ] {
        assert_eq!(
            assert_same_as_decoder(case, &jpeg),
            (Ok(None), None),
            "{case}"
        );
    }
}

#[test]
fn exif_orientations_match_decoder() {
    let jpeg = baseline_jpeg(ExtendedColorType::Rgb8);
    for order in [ByteOrder::Little, ByteOrder::Big] {
        for field_type in [3, 4] {
            for value in 0..=9u16 {
                let exif = exif_payload(order, &[orientation_entry(order, field_type, value)]);
                let bytes = insert_at(&jpeg, AFTER_SOI, &[segment(APP1, &exif)]);
                let case = format!("{order:?} type {field_type} orientation {value}");
                let expected = Orientation::from_exif(value as u8)
                    .filter(|orientation| *orientation != Orientation::NoTransforms);
                assert_eq!(assert_same_as_decoder(&case, &bytes).1, expected, "{case}");
            }
        }
    }
}

#[test]
fn exif_segment_choice_matches_decoder() {
    let jpeg = baseline_jpeg(ExtendedColorType::Rgb8);
    let little = |value| exif_segment(ByteOrder::Little, value);

    // `image` reads the last Exif segment before the scan...
    let two = insert_at(&jpeg, AFTER_SOI, &[little(6), little(3)]);
    assert_eq!(
        assert_same_as_decoder("two Exif segments", &two).1,
        Some(Orientation::Rotate180)
    );
    // ...and when that one says 1, kamadak-exif's first segment decides.
    let identity_last = insert_at(&jpeg, AFTER_SOI, &[little(6), little(1)]);
    assert_eq!(
        assert_same_as_decoder("identity in the last Exif segment", &identity_last).1,
        Some(Orientation::Rotate90)
    );

    // Only kamadak-exif looks past the first scan.
    let progressive = from_hex(PROGRESSIVE_JPEG);
    let between_scans = insert_at(
        &progressive,
        marker_offset(&progressive, 0xDA, 1),
        &[little(8)],
    );
    assert_eq!(
        assert_same_as_decoder("Exif between scans", &between_scans).1,
        Some(Orientation::Rotate270)
    );
    let before_eoi = insert_at(&jpeg, jpeg.len() - 2, &[little(5)]);
    assert_eq!(
        assert_same_as_decoder("Exif before EOI", &before_eoi).1,
        Some(Orientation::Rotate90FlipH)
    );

    // `image`'s IFD walk stops at Orientation; kamadak-exif rejects the dangling Make offset.
    let order = ByteOrder::Little;
    let dangling = exif_payload(
        order,
        &[
            orientation_entry(order, 3, 6),
            (0x010F, 2, 40, order.u32(0xFFFF)),
        ],
    );
    let bytes = insert_at(&jpeg, AFTER_SOI, &[segment(APP1, &dangling)]);
    assert_eq!(jpeg_exif_orientation(&bytes), None);
    assert_eq!(
        assert_same_as_decoder("Exif with a dangling offset", &bytes).1,
        Some(Orientation::Rotate90)
    );

    let xmp = segment(APP1, b"http://ns.adobe.com/xap/1.0/\0<x:xmpmeta/>");
    let bytes = insert_at(&jpeg, AFTER_SOI, &[xmp]);
    assert_eq!(assert_same_as_decoder("XMP only", &bytes).1, None);
}

#[test]
fn exif_search_steps_over_markers_like_kamadak_exif() {
    let jpeg = baseline_jpeg(ExtendedColorType::Rgb8);
    let exif = exif_segment(ByteOrder::Little, 6);
    for (case, before_exif) in [
        ("fill bytes", vec![0xFF, 0xFF]),
        ("TEM", vec![0xFF, 0x01]),
        ("RST3", vec![0xFF, 0xD3]),
        ("stuffed zero", vec![0xFF, 0x00]),
        ("stray bytes", vec![0x12, 0x34]),
        ("second SOI", vec![0xFF, 0xD8]),
        ("EOI", vec![0xFF, 0xD9]),
    ] {
        let bytes = insert_at(&jpeg, AFTER_SOI, &[before_exif, exif.clone()]);
        let _ = assert_same_as_decoder(case, &bytes);
    }
}

#[test]
fn icc_profiles_match_decoder() {
    let jpeg = baseline_jpeg(ExtendedColorType::Rgb8);
    let profile = synthetic_profile(200_000);
    let in_order = icc_segments(&profile, ICC_SEGMENT_DATA_MAX);
    assert_eq!(in_order.len(), 4);
    let bytes = insert_at(&jpeg, AFTER_SOI, &in_order);
    assert_eq!(
        assert_same_as_decoder("4-segment profile", &bytes).0,
        Ok(Some(profile.clone()))
    );
    let shuffled = [2, 0, 3, 1].map(|index| in_order[index].clone());
    let bytes = insert_at(&jpeg, AFTER_SOI, &shuffled);
    assert_eq!(
        assert_same_as_decoder("segments out of order", &bytes).0,
        Ok(Some(profile.clone()))
    );

    let small = synthetic_profile(3_000);
    let three = icc_segments(&small, 1_000);
    for (case, segments) in [
        ("missing segment", vec![three[0].clone(), three[2].clone()]),
        (
            "duplicate sequence number",
            vec![three[0].clone(), three[1].clone(), three[1].clone()],
        ),
        (
            "sequence number zero",
            vec![icc_segment(0, 3, b"x"), three[1].clone(), three[2].clone()],
        ),
        (
            "counts disagree",
            vec![
                three[0].clone(),
                three[1].clone(),
                icc_segment(3, 4, &small[2_000..]),
            ],
        ),
        ("count above segments", vec![icc_segment(1, 2, &small)]),
        (
            "header-only APP2",
            vec![segment(APP2, b"ICC_PROFILE\0\x01\x01")],
        ),
    ] {
        let bytes = insert_at(&jpeg, AFTER_SOI, &segments);
        assert_eq!(assert_same_as_decoder(case, &bytes).0, Ok(None), "{case}");
    }

    // A profile segment after the first scan is not read: it would duplicate sequence 1.
    let progressive = from_hex(PROGRESSIVE_JPEG);
    let late = icc_segment(1, 1, b"late profile");
    let bytes = insert_at(&progressive, marker_offset(&progressive, 0xDA, 1), &[late]);
    let bytes = insert_at(
        &bytes,
        AFTER_SOI,
        &icc_segments(&small, ICC_SEGMENT_DATA_MAX),
    );
    assert_eq!(
        assert_same_as_decoder("profile segment between scans", &bytes).0,
        Ok(Some(small.clone()))
    );

    let cmyk = from_hex(CMYK_JPEG);
    let bytes = insert_at(&cmyk, AFTER_SOI, &in_order);
    assert_eq!(
        assert_same_as_decoder("CMYK with profile", &bytes).0,
        Ok(Some(profile.clone()))
    );

    let mut segments = vec![exif_segment(ByteOrder::Big, 8)];
    segments.extend(in_order);
    let bytes = insert_at(&progressive, AFTER_SOI, &segments);
    assert_eq!(
        assert_same_as_decoder("progressive with Exif and profile", &bytes),
        (Ok(Some(profile)), Some(Orientation::Rotate270))
    );
}

#[test]
fn unreadable_jpeg_headers_match_decoder() {
    let jpeg = baseline_jpeg(ExtendedColorType::Rgb8);
    let sof = marker_offset(&jpeg, 0xC0, 0);
    let sos = marker_offset(&jpeg, 0xDA, 0);
    let with_metadata = |bytes: &[u8]| {
        let mut segments = vec![exif_segment(ByteOrder::Little, 6)];
        segments.extend(icc_segments(&synthetic_profile(2_000), 1_000));
        insert_at(bytes, AFTER_SOI, &segments)
    };
    let patched = |at: usize, patch: &[u8]| {
        let mut bytes = jpeg.clone();
        bytes[at..at + patch.len()].copy_from_slice(patch);
        with_metadata(&bytes)
    };
    let mut truncated_app2 = jpeg[..AFTER_SOI].to_vec();
    truncated_app2.extend_from_slice(&icc_segment(1, 1, &[0x5A; 600])[..100]);

    // No "over the dimension limit" case: a JPEG SOF stores 16-bit sizes, so it
    // cannot exceed MAX_DECODE_DIMENSION (100,000) any more.
    for (case, bytes) in [
        ("lossless SOF3", patched(sof + 1, &[0xC3])),
        ("arithmetic SOF9", patched(sof + 1, &[0xC9])),
        ("ends before SOS", with_metadata(&jpeg[..sos])),
        ("APP2 shorter than its length field", truncated_app2),
        (
            "APP2 length below 2",
            insert_at(&jpeg, AFTER_SOI, &[vec![0xFF, APP2, 0x00, 0x01]]),
        ),
        ("SOI only", vec![0xFF, 0xD8, 0xFF]),
        ("SOI then EOI", vec![0xFF, 0xD8, 0xFF, 0xD9]),
    ] {
        let (icc, _) = assert_same_as_decoder(case, &bytes);
        assert!(icc.is_err(), "{case}: {icc:?}");
    }
}

#[test]
fn truncated_and_corrupted_jpegs_match_decoder() {
    let progressive = from_hex(PROGRESSIVE_JPEG);
    let mut segments = vec![exif_segment(ByteOrder::Little, 6)];
    segments.extend(icc_segments(&synthetic_profile(900), 300));
    let jpeg = insert_at(&progressive, AFTER_SOI, &segments);

    for len in 3..jpeg.len() {
        let _ = assert_same_as_decoder(&format!("first {len} bytes"), &jpeg[..len]);
    }
    let mut bytes = jpeg.clone();
    for at in AFTER_SOI..jpeg.len() {
        for value in [0x00, 0xFF, 0xD9, APP1, jpeg[at] ^ 0x40] {
            bytes[at] = value;
            let _ = assert_same_as_decoder(&format!("byte {at} set to {value:#04x}"), &bytes);
        }
        bytes[at] = jpeg[at];
    }
}
