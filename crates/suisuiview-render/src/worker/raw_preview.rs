//! Pure first-party camera RAW embedded JPEG preview extractor.
//!
//! When Windows WIC does not have a RAW codec installed (or fails on a camera
//! model), most camera RAW files still carry a camera-rendered JPEG preview
//! inside the container (TIFF/EXIF IFD or SubIFD in DNG/CR2/NEF/ARW/PEF/RW2,
//! header offset in Fuji RAF, `PRVW`/`THMB` box in Canon CR3). We extract
//! the largest valid embedded JPEG in memory with strict bounds checks and
//! decode it through the existing JPEG pipeline.
//!
//! Maker notes are not parsed. Olympus ORF keeps its preview there, so an ORF
//! yields only a JPEG it happens to carry in an ordinary IFD, if any.

use super::image_crate::prepare_image_with_image_crate_and_icc;
use super::metadata::{apply_exif_orientation_to_page, read_image_metadata};
use super::selection::prepare_decoded_rgba;
use super::{
    jpeg, prepare_image_with_image_crate, DecodeBackend, DecodeOptions, PageError, PageNotice,
    PreparedPage,
};
use image::metadata::Orientation;
use std::collections::{HashSet, VecDeque};
use suisuiview_foundation::decoder_backend::{self, DecodedPixels, DecodedRgba};
use suisuiview_foundation::limits::MAX_EMBEDDED_PREVIEW_BYTES;

const JPEG_SOI: &[u8; 3] = &[0xFF, 0xD8, 0xFF];
const MIN_RAW_PREVIEW_BYTES: usize = 128;
const MAX_TIFF_IFDS: usize = 32;
const MAX_IFD_ENTRIES: usize = 512;
const MAX_SUB_IFDS_PER_TAG: usize = 16;
const MAX_CR3_DEPTH: usize = 6;
const MAX_CR3_BOXES: usize = 512;

/// Canon CR3 `uuid` inside `moov` holding the metadata boxes and the `THMB`
/// thumbnail (160x120).
const CANON_CR3_PREVIEW_UUID: [u8; 16] = [
    0x85, 0xc0, 0xb6, 0x87, 0x82, 0x0f, 0x11, 0xe0, 0x81, 0x11, 0xf4, 0xce, 0x46, 0x2b, 0x6a, 0x48,
];
/// Canon CR3 top-level `uuid` holding the `PRVW` preview (about 1620x1080).
const CANON_CR3_PRVW_UUID: [u8; 16] = [
    0xea, 0xf4, 0x2b, 0x5e, 0x1c, 0x98, 0x4b, 0x88, 0xb9, 0xfb, 0xb7, 0xdc, 0x40, 0x6e, 0x4d, 0x16,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ExtractedRawPreview<'a> {
    pub(crate) jpeg: &'a [u8],
    /// Parent RAW container EXIF orientation (1..=8), used if the embedded JPEG
    /// itself does not carry an EXIF orientation tag.
    pub(crate) parent_orientation: Option<u8>,
}

pub(super) fn prepare_camera_raw_preview(
    bytes: &[u8],
    target_long_edge: u32,
    options: DecodeOptions,
) -> Result<PreparedPage, PageError> {
    let extracted = extract_camera_raw_preview(bytes).ok_or_else(|| {
        PageError::Detail("camera RAW file contains no readable embedded JPEG preview".to_owned())
    })?;
    let preview = extracted.jpeg;
    let metadata = if options.apply_embedded_icc || options.apply_exif_orientation {
        read_image_metadata(
            preview,
            options.apply_embedded_icc,
            options.apply_exif_orientation,
        )
    } else {
        Default::default()
    };
    let icc_profile = metadata.icc_profile.as_ref().ok().cloned().flatten();

    let mut page = if options.apply_embedded_icc && icc_profile.is_some() {
        prepare_image_with_image_crate_and_icc(
            preview,
            target_long_edge,
            options,
            options.allow_display_upscale,
            icc_profile.as_deref(),
        )?
    } else if options
        .fast_prepare_overrides
        .jpeg
        .enabled(options.fast_sampled_scaled_decode)
    {
        if let Ok(Some(page)) =
            jpeg::prepare_image_with_scaled_jpeg(preview, target_long_edge, options)
        {
            page
        } else if let Ok(decoded) = decode_preview_jpeg(preview) {
            prepare_decoded_rgba(
                decoded,
                target_long_edge,
                options,
                DecodeBackend::CameraRawPreview,
                bytes.len(),
            )?
        } else {
            prepare_image_with_image_crate(preview, target_long_edge, options)?
        }
    } else if let Ok(decoded) = decode_preview_jpeg(preview) {
        prepare_decoded_rgba(
            decoded,
            target_long_edge,
            options,
            DecodeBackend::CameraRawPreview,
            bytes.len(),
        )?
    } else {
        prepare_image_with_image_crate(preview, target_long_edge, options)?
    };

    page.decode_backend = DecodeBackend::CameraRawPreview;
    if let Err(error) = metadata.icc_profile {
        page.notice = Some(PageNotice::IccProfileUnreadable { error });
    }
    if options.apply_exif_orientation {
        let orientation = metadata
            .orientation
            .filter(|&o| o != Orientation::NoTransforms)
            .or_else(|| extracted.parent_orientation.and_then(Orientation::from_exif));
        if let Some(orientation) = orientation {
            page = apply_exif_orientation_to_page(page, orientation);
        }
    }
    Ok(page)
}

fn decode_preview_jpeg(preview: &[u8]) -> Result<DecodedRgba, String> {
    decoder_backend::decode_zune_jpeg(preview).and_then(DecodedPixels::into_rgba)
}

/// Extract the largest embedded JPEG preview from a camera RAW container.
pub(crate) fn extract_camera_raw_preview(bytes: &[u8]) -> Option<ExtractedRawPreview<'_>> {
    if bytes.starts_with(b"FUJIFILMCCD-RAW") {
        return extract_fuji_raf_preview(bytes);
    }
    if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" && &bytes[8..12] == b"crx " {
        return extract_canon_cr3_preview(bytes);
    }
    extract_tiff_raw_preview(bytes)
}

fn valid_jpeg_slice(bytes: &[u8], offset: usize, len: usize) -> Option<&[u8]> {
    if !(MIN_RAW_PREVIEW_BYTES..=MAX_EMBEDDED_PREVIEW_BYTES).contains(&len) {
        return None;
    }
    let end = offset.checked_add(len)?;
    let slice = bytes.get(offset..end)?;
    is_viewable_jpeg(slice).then_some(slice)
}

/// Whether this JPEG is one a picture viewer can show: baseline, extended or
/// progressive. Canon's CR2 (and some DNG files) store the sensor data itself
/// as a lossless JPEG, which starts with the same bytes and is larger than
/// any preview, so choosing by size alone would pick it.
fn is_viewable_jpeg(jpeg: &[u8]) -> bool {
    if !jpeg.starts_with(JPEG_SOI) {
        return false;
    }
    let mut pos = 2usize;
    while let Some(&[0xFF, marker]) = jpeg.get(pos..pos + 2) {
        match marker {
            // Fill byte before a marker.
            0xFF => pos += 1,
            // Markers without a length.
            0x01 | 0xD0..=0xD7 => pos += 2,
            0xC0..=0xC2 => return true,
            // The other frame types (lossless, hierarchical, arithmetic), or
            // picture data and the end of the image before any frame.
            0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF | 0xD8..=0xDA => return false,
            _ => {
                let Some(length) = jpeg.get(pos + 2..pos + 4) else {
                    return false;
                };
                let length = usize::from(u16::from_be_bytes([length[0], length[1]]));
                if length < 2 {
                    return false;
                }
                pos += 2 + length;
            }
        }
    }
    false
}

fn consider_candidate<'a>(best: &mut Option<&'a [u8]>, candidate: &'a [u8]) {
    if best.is_none_or(|current| candidate.len() > current.len()) {
        *best = Some(candidate);
    }
}

fn extract_fuji_raf_preview(bytes: &[u8]) -> Option<ExtractedRawPreview<'_>> {
    let offset = usize::try_from(u32::from_be_bytes(bytes.get(84..88)?.try_into().ok()?)).ok()?;
    let len = usize::try_from(u32::from_be_bytes(bytes.get(88..92)?.try_into().ok()?)).ok()?;
    let jpeg = valid_jpeg_slice(bytes, offset, len)?;
    Some(ExtractedRawPreview {
        jpeg,
        parent_orientation: None,
    })
}

fn extract_canon_cr3_preview(bytes: &[u8]) -> Option<ExtractedRawPreview<'_>> {
    let mut found = Cr3Scan::default();
    scan_cr3_boxes(bytes, 0, bytes.len(), 0, &mut found);
    found.best.map(|jpeg| ExtractedRawPreview {
        jpeg,
        parent_orientation: found.orientation,
    })
}

#[derive(Default)]
struct Cr3Scan<'a> {
    visited_boxes: usize,
    best: Option<&'a [u8]>,
    orientation: Option<u8>,
}

/// The orientation in the first directory of a TIFF block, as in `CMT1`.
fn tiff_orientation(bytes: &[u8]) -> Option<u8> {
    let (reader, ifd) = TiffReader::new(bytes)?;
    let entries = usize::from(reader.u16_at(ifd)?).min(MAX_IFD_ENTRIES);
    (0..entries).find_map(|index| {
        let entry = ifd.checked_add(2 + index * 12)?;
        if reader.u16_at(entry)? != 0x0112 {
            return None;
        }
        let count = reader.u32_at(entry + 4)?;
        let value = reader.scalar_u32(reader.u16_at(entry + 2)?, count, entry + 8)?;
        u8::try_from(value).ok().filter(|value| (1..=8).contains(value))
    })
}

fn scan_cr3_boxes<'a>(
    bytes: &'a [u8],
    mut pos: usize,
    end: usize,
    depth: usize,
    found: &mut Cr3Scan<'a>,
) {
    if depth >= MAX_CR3_DEPTH {
        return;
    }
    while pos + 8 <= end && found.visited_boxes < MAX_CR3_BOXES {
        found.visited_boxes += 1;
        let Some(size_bytes) = bytes.get(pos..pos + 4).and_then(|s| s.try_into().ok()) else {
            break;
        };
        let raw_size = u32::from_be_bytes(size_bytes) as u64;
        let box_type = &bytes[pos + 4..pos + 8];
        let (header_len, box_size) = if raw_size == 1 {
            let Some(ext_bytes) = bytes.get(pos + 8..pos + 16).and_then(|s| s.try_into().ok())
            else {
                break;
            };
            (16usize, u64::from_be_bytes(ext_bytes))
        } else if raw_size == 0 {
            (8usize, (end - pos) as u64)
        } else {
            (8usize, raw_size)
        };
        let Ok(box_size) = usize::try_from(box_size) else {
            break;
        };
        if box_size < header_len {
            break;
        }
        let Some(box_end) = pos.checked_add(box_size) else {
            break;
        };
        if box_end > end {
            break;
        }
        let payload_start = pos + header_len;
        if box_type == b"moov" {
            scan_cr3_boxes(bytes, payload_start, box_end, depth + 1, found);
        } else if box_type == b"uuid" {
            let uuid = bytes.get(payload_start..payload_start + 16);
            let after_uuid = payload_start + 16;
            let children_start = if uuid == Some(CANON_CR3_PREVIEW_UUID.as_slice()) {
                Some(after_uuid)
            } else if uuid == Some(CANON_CR3_PRVW_UUID.as_slice()) {
                // Two int32u ("0 1") come between the UUID and the PRVW box.
                if bytes.get(after_uuid + 4..after_uuid + 8) == Some(b"PRVW".as_slice()) {
                    Some(after_uuid)
                } else {
                    Some(after_uuid + 8)
                }
            } else {
                None
            };
            if let Some(start) = children_start {
                scan_cr3_boxes(bytes, start, box_end, depth + 1, found);
            }
        } else if box_type == b"CMT1" {
            // The photo's own directory; the previews carry no orientation.
            if let Some(payload) = bytes.get(payload_start..box_end) {
                found.orientation = found.orientation.or_else(|| tiff_orientation(payload));
            }
        } else if box_type == b"PRVW" || box_type == b"THMB" {
            if let Some(payload) = bytes.get(payload_start..box_end) {
                if let Some(jpeg) = find_jpeg_in_cr3_preview_box(payload) {
                    consider_candidate(&mut found.best, jpeg);
                }
            }
        }
        pos = box_end;
    }
}

fn find_jpeg_in_cr3_preview_box(payload: &[u8]) -> Option<&[u8]> {
    // PRVW / THMB boxes place a small fixed header (typically 16 bytes) ahead
    // of the embedded JPEG stream. Scan only the header prefix for SOI.
    let search_limit = payload.len().min(32);
    let soi_offset = payload[..search_limit]
        .windows(3)
        .position(|w| w == JPEG_SOI)?;
    let slice = &payload[soi_offset..];
    if (MIN_RAW_PREVIEW_BYTES..=MAX_EMBEDDED_PREVIEW_BYTES).contains(&slice.len()) {
        Some(slice)
    } else {
        None
    }
}

#[derive(Clone, Copy)]
struct TiffReader<'a> {
    bytes: &'a [u8],
    little: bool,
}

impl<'a> TiffReader<'a> {
    fn new(bytes: &'a [u8]) -> Option<(Self, usize)> {
        if bytes.len() < 8 {
            return None;
        }
        let little = if bytes.starts_with(b"II*\0")
            || bytes.starts_with(b"IIU\0")
            || bytes.starts_with(b"IIRO")
            || bytes.starts_with(b"IIRS")
        {
            true
        } else if bytes.starts_with(b"MM\0*") || bytes.starts_with(b"MMOR") {
            false
        } else {
            return None;
        };
        let reader = Self { bytes, little };
        let first_ifd = reader.u32_at(4)? as usize;
        Some((reader, first_ifd))
    }

    fn u16_at(self, offset: usize) -> Option<u16> {
        let pair: [u8; 2] = self.bytes.get(offset..offset + 2)?.try_into().ok()?;
        Some(if self.little {
            u16::from_le_bytes(pair)
        } else {
            u16::from_be_bytes(pair)
        })
    }

    fn u32_at(self, offset: usize) -> Option<u32> {
        let quad: [u8; 4] = self.bytes.get(offset..offset + 4)?.try_into().ok()?;
        Some(if self.little {
            u32::from_le_bytes(quad)
        } else {
            u32::from_be_bytes(quad)
        })
    }

    fn scalar_u32(self, field_type: u16, count: u32, value_offset_pos: usize) -> Option<u32> {
        if count != 1 {
            return None;
        }
        match field_type {
            // BYTE / UNDEFINED
            1 | 7 => self.bytes.get(value_offset_pos).map(|&b| u32::from(b)),
            // SHORT
            3 => self.u16_at(value_offset_pos).map(u32::from),
            // LONG / IFD
            4 | 13 => self.u32_at(value_offset_pos),
            _ => None,
        }
    }

    fn u32_list(
        self,
        field_type: u16,
        count: u32,
        value_offset_pos: usize,
        limit: usize,
    ) -> Vec<u32> {
        let count = (count as usize).min(limit);
        if count == 0 {
            return Vec::new();
        }
        if count == 1 {
            return self
                .scalar_u32(field_type, 1, value_offset_pos)
                .into_iter()
                .collect();
        }
        let Some(table_offset) = self.u32_at(value_offset_pos).map(|v| v as usize) else {
            return Vec::new();
        };
        let mut out = Vec::with_capacity(count);
        for index in 0..count {
            let value = match field_type {
                3 => self.u16_at(table_offset.saturating_add(index * 2)).map(u32::from),
                4 | 13 => self.u32_at(table_offset.saturating_add(index * 4)),
                _ => None,
            };
            match value {
                Some(v) => out.push(v),
                None => break,
            }
        }
        out
    }
}

fn extract_tiff_raw_preview(bytes: &[u8]) -> Option<ExtractedRawPreview<'_>> {
    let (reader, first_ifd) = TiffReader::new(bytes)?;
    let mut queue = VecDeque::new();
    let mut visited = HashSet::new();
    queue.push_back((first_ifd, true));

    let mut best: Option<&[u8]> = None;
    let mut parent_orientation: Option<u8> = None;

    while let Some((ifd_offset, is_ifd0)) = queue.pop_front() {
        if ifd_offset == 0 || visited.len() >= MAX_TIFF_IFDS || !visited.insert(ifd_offset) {
            continue;
        }
        let Some(entry_count) = reader.u16_at(ifd_offset) else {
            continue;
        };
        let entry_count = usize::from(entry_count.min(MAX_IFD_ENTRIES as u16));

        let mut jpeg_offset: Option<usize> = None;
        let mut jpeg_len: Option<usize> = None;
        let mut strip_offset: Option<usize> = None;
        let mut strip_len: Option<usize> = None;

        for entry in 0..entry_count {
            let entry_pos = match ifd_offset
                .checked_add(2)
                .and_then(|base| base.checked_add(entry * 12))
            {
                Some(pos) => pos,
                None => break,
            };
            let (Some(tag), Some(field_type), Some(count)) = (
                reader.u16_at(entry_pos),
                reader.u16_at(entry_pos + 2),
                reader.u32_at(entry_pos + 4),
            ) else {
                break;
            };
            let value_pos = entry_pos + 8;
            match tag {
                // Orientation (IFD0)
                0x0112 if is_ifd0 && parent_orientation.is_none() => {
                    if let Some(value) = reader.scalar_u32(field_type, count, value_pos) {
                        if let Ok(v) = u8::try_from(value) {
                            if (1..=8).contains(&v) {
                                parent_orientation = Some(v);
                            }
                        }
                    }
                }
                // StripOffsets (single-strip JPEG preview)
                0x0111 => {
                    if let Some(v) = reader.scalar_u32(field_type, count, value_pos) {
                        strip_offset = Some(v as usize);
                    }
                }
                // StripByteCounts (single-strip JPEG preview)
                0x0117 => {
                    if let Some(v) = reader.scalar_u32(field_type, count, value_pos) {
                        strip_len = Some(v as usize);
                    }
                }
                // SubIFDs
                0x014A => {
                    for sub in reader.u32_list(field_type, count, value_pos, MAX_SUB_IFDS_PER_TAG) {
                        queue.push_back((sub as usize, false));
                    }
                }
                // JPEGInterchangeFormat
                0x0201 => {
                    if let Some(v) = reader.scalar_u32(field_type, count, value_pos) {
                        jpeg_offset = Some(v as usize);
                    }
                }
                // JPEGInterchangeFormatLength
                0x0202 => {
                    if let Some(v) = reader.scalar_u32(field_type, count, value_pos) {
                        jpeg_len = Some(v as usize);
                    }
                }
                // ExifIFD
                0x8769 => {
                    if let Some(v) = reader.scalar_u32(field_type, count, value_pos) {
                        queue.push_back((v as usize, false));
                    }
                }
                // Panasonic RW2 JpgFromRaw (tag 0x002E, UNDEFINED/BYTE blob)
                0x002E if matches!(field_type, 1 | 7) && count > 4 => {
                    if let Some(offset) = reader.u32_at(value_pos) {
                        if let Some(slice) = valid_jpeg_slice(bytes, offset as usize, count as usize)
                        {
                            consider_candidate(&mut best, slice);
                        }
                    }
                }
                _ => {}
            }
        }

        if let (Some(offset), Some(len)) = (jpeg_offset, jpeg_len) {
            if let Some(slice) = valid_jpeg_slice(bytes, offset, len) {
                consider_candidate(&mut best, slice);
            }
        }
        if let (Some(offset), Some(len)) = (strip_offset, strip_len) {
            if let Some(slice) = valid_jpeg_slice(bytes, offset, len) {
                consider_candidate(&mut best, slice);
            }
        }

        let next_ifd_pos = ifd_offset.saturating_add(2 + entry_count * 12);
        if let Some(next_ifd) = reader.u32_at(next_ifd_pos) {
            if next_ifd != 0 {
                queue.push_back((next_ifd as usize, false));
            }
        }
    }

    best.map(|jpeg| ExtractedRawPreview {
        jpeg,
        parent_orientation,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageBuffer, ImageFormat, Rgb};
    use std::io::Cursor;

    fn sample_jpeg(width: u32, height: u32, color: [u8; 3]) -> Vec<u8> {
        let img = ImageBuffer::from_fn(width, height, |_, _| Rgb(color));
        let mut out = Vec::new();
        img.write_to(&mut Cursor::new(&mut out), ImageFormat::Jpeg)
            .expect("encode sample JPEG");
        out
    }

    fn push_le_entry(buf: &mut Vec<u8>, tag: u16, field_type: u16, count: u32, value: u32) {
        buf.extend_from_slice(&tag.to_le_bytes());
        buf.extend_from_slice(&field_type.to_le_bytes());
        buf.extend_from_slice(&count.to_le_bytes());
        buf.extend_from_slice(&value.to_le_bytes());
    }

    fn build_synthetic_dng(thumb_jpeg: Option<&[u8]>, full_jpeg: Option<&[u8]>) -> Vec<u8> {
        // Header (8 bytes) + IFD0 (padded to 128) + SubIFD (padded to 192) + JPEG payloads.
        let mut buf = Vec::new();
        buf.extend_from_slice(b"II*\0");
        buf.extend_from_slice(&8u32.to_le_bytes());

        let has_sub = full_jpeg.is_some();
        let sub_ifd_offset = 128u32;
        let thumb_offset = 192u32;
        let thumb_len = thumb_jpeg.map_or(0, |s| s.len() as u32);
        let full_offset = thumb_offset + thumb_len;
        let full_len = full_jpeg.map_or(0, |s| s.len() as u32);

        let mut entries: Vec<(u16, u16, u32, u32)> = vec![(0x0112, 3, 1, 6)];
        if has_sub {
            entries.push((0x014A, 4, 1, sub_ifd_offset));
        }
        if thumb_jpeg.is_some() {
            entries.push((0x0201, 4, 1, thumb_offset));
            entries.push((0x0202, 4, 1, thumb_len));
        }
        entries.push((0xC612, 1, 4, 0x00000401));

        buf.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        for (tag, ft, cnt, val) in entries {
            push_le_entry(&mut buf, tag, ft, cnt, val);
        }
        buf.extend_from_slice(&0u32.to_le_bytes()); // next IFD
        buf.resize(sub_ifd_offset as usize, 0);

        if full_jpeg.is_some() {
            buf.extend_from_slice(&2u16.to_le_bytes());
            push_le_entry(&mut buf, 0x0201, 4, 1, full_offset);
            push_le_entry(&mut buf, 0x0202, 4, 1, full_len);
            buf.extend_from_slice(&0u32.to_le_bytes());
        }
        buf.resize(thumb_offset as usize, 0);
        if let Some(thumb) = thumb_jpeg {
            buf.extend_from_slice(thumb);
        }
        if let Some(full) = full_jpeg {
            buf.extend_from_slice(full);
        }
        buf
    }

    #[test]
    fn dng_extraction_prefers_larger_subifd_preview_and_keeps_parent_orientation() {
        let small = sample_jpeg(16, 12, [10, 20, 30]);
        let large = sample_jpeg(120, 80, [200, 120, 40]);
        assert!(large.len() > small.len());
        let dng = build_synthetic_dng(Some(&small), Some(&large));
        assert_eq!(
            decoder_backend::detect_format(&dng),
            Some(decoder_backend::DecoderFormat::CameraRaw)
        );
        let extracted = extract_camera_raw_preview(&dng).expect("extract preview");
        assert_eq!(extracted.jpeg, large.as_slice());
        assert_eq!(extracted.parent_orientation, Some(6));

        let page = prepare_camera_raw_preview(
            &dng,
            0,
            DecodeOptions {
                apply_exif_orientation: true,
                ..DecodeOptions::default()
            },
        )
        .expect("decode embedded preview");
        assert_eq!(page.decode_backend, DecodeBackend::CameraRawPreview);
        // Orientation 6 rotates 120x80 into 80x120.
        assert_eq!((page.original_width, page.original_height), (80, 120));

        let unrotated = prepare_camera_raw_preview(&dng, 0, DecodeOptions::default())
            .expect("decode embedded preview without orientation");
        assert_eq!((unrotated.original_width, unrotated.original_height), (120, 80));
    }

    /// The same file with its frame marker changed to "lossless" (SOF3), as in
    /// the sensor data of a CR2.
    fn as_lossless_jpeg(jpeg: &[u8]) -> Vec<u8> {
        let mut out = jpeg.to_vec();
        let sof = out
            .windows(2)
            .position(|pair| pair == [0xFF, 0xC0])
            .expect("baseline frame marker");
        out[sof + 1] = 0xC3;
        out
    }

    #[test]
    fn larger_lossless_sensor_data_is_not_mistaken_for_the_preview() {
        let preview = sample_jpeg(16, 12, [10, 20, 30]);
        let sensor = as_lossless_jpeg(&sample_jpeg(120, 80, [200, 120, 40]));
        assert!(sensor.len() > preview.len());
        let raw = build_synthetic_dng(Some(&preview), Some(&sensor));
        let extracted = extract_camera_raw_preview(&raw).expect("extract preview");
        assert_eq!(extracted.jpeg, preview.as_slice());

        let only_sensor = build_synthetic_dng(None, Some(&sensor));
        assert!(extract_camera_raw_preview(&only_sensor).is_none());
    }

    #[test]
    fn dng_without_embedded_jpeg_returns_none() {
        let dng = build_synthetic_dng(None, None);
        assert!(extract_camera_raw_preview(&dng).is_none());
    }

    #[test]
    fn fuji_raf_extracts_embedded_jpeg() {
        let jpeg = sample_jpeg(64, 48, [40, 180, 90]);
        let mut raf = vec![0u8; 128];
        raf[..15].copy_from_slice(b"FUJIFILMCCD-RAW");
        raf[84..88].copy_from_slice(&128u32.to_be_bytes());
        raf[88..92].copy_from_slice(&(jpeg.len() as u32).to_be_bytes());
        raf.extend_from_slice(&jpeg);

        let extracted = extract_camera_raw_preview(&raf).expect("extract RAF preview");
        assert_eq!(extracted.jpeg, jpeg.as_slice());
    }

    fn iso_box(box_type: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(8 + payload.len());
        out.extend_from_slice(&((8 + payload.len()) as u32).to_be_bytes());
        out.extend_from_slice(box_type);
        out.extend_from_slice(payload);
        out
    }

    /// `THMB` (version 0) / `PRVW` box: a 16-byte header of sizes and
    /// dimensions, then the JPEG.
    fn cr3_jpeg_box(box_type: &[u8; 4], jpeg: &[u8], width: u16, height: u16) -> Vec<u8> {
        let mut payload = Vec::new();
        if box_type == b"THMB" {
            payload.extend_from_slice(&[0, 0, 0, 0]); // version, flags
            payload.extend_from_slice(&width.to_be_bytes());
            payload.extend_from_slice(&height.to_be_bytes());
            payload.extend_from_slice(&(jpeg.len() as u32).to_be_bytes());
            payload.extend_from_slice(&[0, 1, 0, 0]);
        } else {
            payload.extend_from_slice(&[0, 0, 0, 0, 0, 1]);
            payload.extend_from_slice(&width.to_be_bytes());
            payload.extend_from_slice(&height.to_be_bytes());
            payload.extend_from_slice(&[0, 1]);
            payload.extend_from_slice(&(jpeg.len() as u32).to_be_bytes());
        }
        payload.extend_from_slice(jpeg);
        iso_box(box_type, &payload)
    }

    fn uuid_box(uuid: &[u8; 16], body: &[u8]) -> Vec<u8> {
        let mut payload = uuid.to_vec();
        payload.extend_from_slice(body);
        iso_box(b"uuid", &payload)
    }

    #[test]
    fn canon_cr3_prefers_top_level_prvw_over_moov_thumbnail() {
        // Real CR3 layout: THMB in the Canon uuid inside moov, PRVW in a
        // top-level uuid after two int32u ("0 1").
        let thumbnail = sample_jpeg(16, 12, [40, 40, 40]);
        let preview = sample_jpeg(160, 108, [220, 60, 110]);
        assert!(preview.len() > thumbnail.len());

        let mut canon_meta = iso_box(b"CNCV", b"CanonCR3_001/00.09.00/00.00.00");
        // One directory entry: Orientation, SHORT, 8 (turned to the left).
        let mut directory = b"II*\0\x08\0\0\0\x01\0".to_vec();
        directory.extend_from_slice(&[0x12, 0x01, 3, 0, 1, 0, 0, 0, 8, 0, 0, 0, 0, 0, 0, 0]);
        canon_meta.extend_from_slice(&iso_box(b"CMT1", &directory));
        canon_meta.extend_from_slice(&cr3_jpeg_box(b"THMB", &thumbnail, 16, 12));
        let mut moov = uuid_box(&CANON_CR3_PREVIEW_UUID, &canon_meta);
        moov.extend_from_slice(&iso_box(b"mvhd", &[0; 100]));

        let mut prvw_body = vec![0, 0, 0, 0, 0, 0, 0, 1];
        prvw_body.extend_from_slice(&cr3_jpeg_box(b"PRVW", &preview, 160, 108));

        let mut cr3 = iso_box(b"ftyp", b"crx \0\0\0\x01crx isom");
        cr3.extend_from_slice(&iso_box(b"moov", &moov));
        cr3.extend_from_slice(&uuid_box(
            &[
                0xbe, 0x7a, 0xcf, 0xcb, 0x97, 0xa9, 0x42, 0xe8, 0x9c, 0x71, 0x99, 0x94, 0x91, 0xe3,
                0xaf, 0xac,
            ],
            b"<?xpacket begin?>",
        ));
        cr3.extend_from_slice(&uuid_box(&CANON_CR3_PRVW_UUID, &prvw_body));
        cr3.extend_from_slice(&iso_box(b"mdat", &[0; 64]));

        assert_eq!(
            decoder_backend::detect_format(&cr3),
            Some(decoder_backend::DecoderFormat::CameraRaw)
        );
        let extracted = extract_camera_raw_preview(&cr3).expect("extract CR3 preview");
        assert_eq!(extracted.jpeg, preview.as_slice());
        assert_eq!(extracted.parent_orientation, Some(8));

        // A file without the PRVW box still yields the thumbnail.
        let thumb_only_len = cr3.len()
            - iso_box(b"mdat", &[0; 64]).len()
            - uuid_box(&CANON_CR3_PRVW_UUID, &prvw_body).len();
        let extracted =
            extract_camera_raw_preview(&cr3[..thumb_only_len]).expect("extract CR3 thumbnail");
        assert_eq!(extracted.jpeg, thumbnail.as_slice());
    }
}
