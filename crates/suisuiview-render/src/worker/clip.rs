//! Clip Studio Paint (`.clip`) embedded flattened preview decoder.
//!
//! A `.clip` file is a `CSFCHUNK` container carrying an embedded SQLite 3
//! database in its `CHNKSQLi` chunk. The `CanvasPreview` table stores a
//! flattened PNG preview in `ImageData`. We deserialize that SQLite chunk
//! read-only in memory via the already-bundled `rusqlite` SQLite library (no
//! `%TEMP%` staging files) and decode the PNG with ICC/EXIF support; layers,
//! vector data, and 3D assets are never rendered.

use super::image_crate::prepare_image_with_image_crate_and_icc;
use super::metadata::{apply_exif_orientation_to_page, read_image_metadata};
use super::selection::prepare_decoded_rgba;
use super::{
    prepare_image_with_image_crate, DecodeBackend, DecodeOptions, PageError, PageNotice,
    PreparedPage,
};
use rusqlite::{Connection, MAIN_DB};
use std::borrow::Cow;
use std::io::Cursor;
use suisuiview_foundation::decoder_backend;

const CLIP_SIGNATURE: &[u8; 8] = b"CSFCHUNK";
const CLIP_HEADER_LEN: usize = 24;
const CLIP_SQLITE_TAG: &[u8; 8] = b"CHNKSQLi";
const SQLITE_HEADER: &[u8; 16] = b"SQLite format 3\0";
/// Cap the embedded SQLite chunk size to avoid unbounded memory usage on
/// malformed or hostile files.
const MAX_CLIP_SQLITE_BYTES: usize = 128 * 1024 * 1024;
/// Cap the extracted preview image blob size.
const MAX_CLIP_PREVIEW_BYTES: usize = 64 * 1024 * 1024;

pub(super) fn prepare_clip_preview(
    bytes: &[u8],
    target_long_edge: u32,
    options: DecodeOptions,
) -> Result<PreparedPage, PageError> {
    let preview_bytes = extract_clip_preview_bytes(bytes).map_err(PageError::Detail)?;
    let metadata = if options.apply_embedded_icc || options.apply_exif_orientation {
        read_image_metadata(
            &preview_bytes,
            options.apply_embedded_icc,
            options.apply_exif_orientation,
        )
    } else {
        Default::default()
    };
    let icc_profile = metadata.icc_profile.as_ref().ok().cloned().flatten();

    let mut page = if options.apply_embedded_icc && icc_profile.is_some() {
        prepare_image_with_image_crate_and_icc(
            &preview_bytes,
            target_long_edge,
            options,
            options.allow_display_upscale,
            icc_profile.as_deref(),
        )?
    } else if preview_bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        if let Ok(decoded) = decoder_backend::decode_zune_png(&preview_bytes) {
            prepare_decoded_rgba(
                decoded,
                target_long_edge,
                options,
                DecodeBackend::ClipPreview,
                bytes.len(),
            )?
        } else {
            prepare_image_with_image_crate(&preview_bytes, target_long_edge, options)?
        }
    } else {
        prepare_image_with_image_crate(&preview_bytes, target_long_edge, options)?
    };
    page.decode_backend = DecodeBackend::ClipPreview;
    if let Err(error) = metadata.icc_profile {
        page.notice = Some(PageNotice::IccProfileUnreadable { error });
    }
    if let Some(orientation) = metadata.orientation {
        page = apply_exif_orientation_to_page(page, orientation);
    }
    Ok(page)
}

/// Locate the embedded `CHNKSQLi` SQLite database inside a `CSFCHUNK` `.clip`
/// container and read the flattened `CanvasPreview.ImageData` blob entirely in
/// memory without touching the filesystem.
pub fn extract_clip_preview_bytes(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let sqlite_slice = find_clip_sqlite_chunk(bytes)?;
    if sqlite_slice.len() > MAX_CLIP_SQLITE_BYTES {
        return Err(format!(
            "CLIP embedded database exceeds {} MiB limit",
            MAX_CLIP_SQLITE_BYTES / (1024 * 1024)
        ));
    }
    if !sqlite_slice.starts_with(SQLITE_HEADER) {
        return Err("CLIP CHNKSQLi chunk does not start with a valid SQLite header".to_owned());
    }

    // SQLite's `memdb` VFS used by `sqlite3_deserialize` does not support WAL
    // format version bytes (2, 2). Normalize those two header bytes to rollback
    // mode (1, 1) on an owned copy only when needed.
    let sqlite_bytes: Cow<'_, [u8]> =
        if sqlite_slice.len() >= 20 && (sqlite_slice[18] == 2 || sqlite_slice[19] == 2) {
            let mut copy = sqlite_slice.to_vec();
            copy[18] = 1;
            copy[19] = 1;
            Cow::Owned(copy)
        } else {
            Cow::Borrowed(sqlite_slice)
        };

    let mut conn = Connection::open_in_memory()
        .map_err(|error| format!("failed to open in-memory CLIP database: {error}"))?;
    conn.deserialize_read_exact(
        MAIN_DB,
        Cursor::new(sqlite_bytes.as_ref()),
        sqlite_bytes.len(),
        true,
    )
    .map_err(|error| format!("failed to deserialize CLIP embedded database: {error}"))?;
    let _ = conn.execute_batch("PRAGMA query_only = ON;");

    let mut stmt = conn
        .prepare("SELECT ImageData FROM CanvasPreview WHERE ImageData IS NOT NULL LIMIT 1")
        .map_err(|error| format!("CLIP file does not contain a CanvasPreview table: {error}"))?;
    let preview: Vec<u8> = stmt
        .query_row([], |row| row.get(0))
        .map_err(|error| format!("CLIP file does not contain an embedded canvas preview: {error}"))?;
    if preview.is_empty() {
        return Err("CLIP CanvasPreview image is empty".to_owned());
    }
    if preview.len() > MAX_CLIP_PREVIEW_BYTES {
        return Err(format!(
            "CLIP CanvasPreview exceeds {} MiB limit",
            MAX_CLIP_PREVIEW_BYTES / (1024 * 1024)
        ));
    }
    Ok(preview)
}

fn find_clip_sqlite_chunk(bytes: &[u8]) -> Result<&[u8], String> {
    if bytes.len() < CLIP_HEADER_LEN || &bytes[0..8] != CLIP_SIGNATURE {
        return Err("Not a valid Clip Studio Paint (.clip) CSFCHUNK container".to_owned());
    }
    let mut pos = CLIP_HEADER_LEN;
    while pos + 16 <= bytes.len() {
        let tag = &bytes[pos..pos + 8];
        let payload_len = u64::from_be_bytes([
            bytes[pos + 8],
            bytes[pos + 9],
            bytes[pos + 10],
            bytes[pos + 11],
            bytes[pos + 12],
            bytes[pos + 13],
            bytes[pos + 14],
            bytes[pos + 15],
        ]);
        let data_start = pos + 16;
        let payload_len = usize::try_from(payload_len)
            .map_err(|_| "CLIP chunk length overflows address space".to_owned())?;
        let Some(data_end) = data_start.checked_add(payload_len) else {
            return Err("CLIP chunk length overflows file bounds".to_owned());
        };
        if data_end > bytes.len() {
            return Err("CLIP chunk extends past end of file".to_owned());
        }
        if tag == CLIP_SQLITE_TAG {
            return Ok(&bytes[data_start..data_end]);
        }
        if tag == b"CHNKFoot" {
            break;
        }
        pos = data_end;
    }
    Err("CLIP container does not include a CHNKSQLi database chunk".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worker::{prepare_image_with_options, DecodeOptions};

    fn build_synthetic_clip_with_header(preview_png: Option<&[u8]>, wal_flagged: bool) -> Vec<u8> {
        let mut conn = Connection::open_in_memory().expect("create test sqlite");
        conn.execute_batch(
            "CREATE TABLE CanvasPreview (MainId INTEGER PRIMARY KEY, ImageData BLOB);",
        )
        .unwrap();
        if let Some(png) = preview_png {
            conn.execute("INSERT INTO CanvasPreview (ImageData) VALUES (?1)", [png])
                .unwrap();
        }
        let mut sqlite_bytes = conn
            .serialize(MAIN_DB)
            .expect("serialize test sqlite")
            .to_vec();
        if wal_flagged && sqlite_bytes.len() >= 20 {
            sqlite_bytes[18] = 2;
            sqlite_bytes[19] = 2;
        }

        let mut body = Vec::new();
        // CHNKHead (empty synthetic header chunk)
        body.extend_from_slice(b"CHNKHead");
        body.extend_from_slice(&4u64.to_be_bytes());
        body.extend_from_slice(&[0, 0, 0, 0]);
        // CHNKSQLi
        body.extend_from_slice(CLIP_SQLITE_TAG);
        body.extend_from_slice(&(sqlite_bytes.len() as u64).to_be_bytes());
        body.extend_from_slice(&sqlite_bytes);
        // CHNKFoot
        body.extend_from_slice(b"CHNKFoot");
        body.extend_from_slice(&0u64.to_be_bytes());

        let total_len = (CLIP_HEADER_LEN + body.len()) as u64;
        let mut out = Vec::with_capacity(CLIP_HEADER_LEN + body.len());
        out.extend_from_slice(CLIP_SIGNATURE);
        out.extend_from_slice(&total_len.to_be_bytes());
        out.extend_from_slice(&0u64.to_be_bytes());
        out.extend_from_slice(&body);
        out
    }

    fn build_synthetic_clip(preview_png: Option<&[u8]>) -> Vec<u8> {
        build_synthetic_clip_with_header(preview_png, false)
    }

    #[test]
    fn decodes_synthetic_clip_flattened_preview() {
        use image::{codecs::png::PngEncoder, ColorType, ImageEncoder};

        let mut png = Vec::new();
        let pixels: Vec<u8> = std::iter::repeat_n([40u8, 120, 220, 255], 32 * 24)
            .flatten()
            .collect();
        PngEncoder::new(&mut png)
            .write_image(&pixels, 32, 24, ColorType::Rgba8.into())
            .unwrap();
        let clip_bytes = build_synthetic_clip(Some(&png));

        let page = prepare_image_with_options(&clip_bytes, 1024, DecodeOptions::default())
            .expect("decode clip preview");
        assert_eq!(page.decode_backend, DecodeBackend::ClipPreview);
        assert_eq!((page.original_width, page.original_height), (32, 24));
        assert_eq!((page.display_width, page.display_height), (32, 24));
    }

    #[test]
    fn clip_without_preview_returns_clear_error() {
        let clip_bytes = build_synthetic_clip(None);
        let err = extract_clip_preview_bytes(&clip_bytes).unwrap_err();
        assert!(err.contains("preview"), "unexpected error: {err}");
    }

    #[test]
    fn truncated_clip_container_is_rejected() {
        let mut bad = b"CSFCHUNK".to_vec();
        bad.extend_from_slice(&[0u8; 16]);
        bad.extend_from_slice(b"CHNKSQLi");
        bad.extend_from_slice(&9999u64.to_be_bytes());
        let err = extract_clip_preview_bytes(&bad).unwrap_err();
        assert!(err.contains("end of file"), "unexpected error: {err}");
    }

    #[test]
    fn wal_flagged_clip_sqlite_deserializes_in_memory() {
        let clip_bytes = build_synthetic_clip_with_header(Some(b"\x89PNG\r\n\x1a\nTEST"), true);
        let extracted = extract_clip_preview_bytes(&clip_bytes).expect("extract from WAL header");
        assert_eq!(extracted, b"\x89PNG\r\n\x1a\nTEST");
    }
}
