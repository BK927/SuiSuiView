//! Clip Studio Paint (`.clip`) embedded flattened preview decoder.
//!
//! A `.clip` file is a `CSFCHUNK` container carrying an embedded SQLite 3
//! database in its `CHNKSQLi` chunk. The `CanvasPreview` table stores a
//! flattened PNG preview in `ImageData`. We extract that preview read-only via
//! the already-bundled `rusqlite` SQLite library and decode the PNG through
//! the existing PNG path; layers, vector data, and 3D assets are never rendered.

use super::selection::prepare_decoded_rgba;
use super::{
    prepare_image_with_image_crate, DecodeBackend, DecodeOptions, PageError, PreparedPage,
};
use rusqlite::{Connection, OpenFlags};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use suisuiview_foundation::decoder_backend;

const CLIP_SIGNATURE: &[u8; 8] = b"CSFCHUNK";
const CLIP_HEADER_LEN: usize = 24;
const CLIP_SQLITE_TAG: &[u8; 8] = b"CHNKSQLi";
const SQLITE_HEADER: &[u8; 16] = b"SQLite format 3\0";
/// Cap the embedded SQLite chunk size to avoid unbounded temporary writes on
/// malformed or hostile files.
const MAX_CLIP_SQLITE_BYTES: usize = 128 * 1024 * 1024;
/// Cap the extracted preview image blob size.
const MAX_CLIP_PREVIEW_BYTES: usize = 64 * 1024 * 1024;

static NEXT_CLIP_TEMP_ID: AtomicU64 = AtomicU64::new(1);

struct TempSqliteGuard(PathBuf);

impl Drop for TempSqliteGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

pub(super) fn prepare_clip_preview(
    bytes: &[u8],
    target_long_edge: u32,
    options: DecodeOptions,
) -> Result<PreparedPage, PageError> {
    let preview_bytes = extract_clip_preview_bytes(bytes).map_err(PageError::Detail)?;
    if preview_bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        if let Ok(decoded) = decoder_backend::decode_zune_png(&preview_bytes) {
            return prepare_decoded_rgba(
                decoded,
                target_long_edge,
                options,
                DecodeBackend::ClipPreview,
                bytes.len(),
            );
        }
    }
    let mut page = prepare_image_with_image_crate(&preview_bytes, target_long_edge, options)?;
    page.decode_backend = DecodeBackend::ClipPreview;
    Ok(page)
}

/// Locate the embedded `CHNKSQLi` SQLite database inside a `CSFCHUNK` `.clip`
/// container and read the flattened `CanvasPreview.ImageData` blob.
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

    let seq = NEXT_CLIP_TEMP_ID.fetch_add(1, Ordering::Relaxed);
    let temp_path = std::env::temp_dir().join(format!(
        "suisuiview-clip-preview-{}-{seq}.sqlite",
        std::process::id()
    ));
    let guard = TempSqliteGuard(temp_path);
    fs::write(&guard.0, sqlite_slice)
        .map_err(|error| format!("failed to stage CLIP preview database: {error}"))?;

    let conn = Connection::open_with_flags(
        &guard.0,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|error| format!("failed to open CLIP embedded database: {error}"))?;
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

    fn build_synthetic_clip(preview_png: Option<&[u8]>) -> Vec<u8> {
        let seq = NEXT_CLIP_TEMP_ID.fetch_add(1, Ordering::Relaxed);
        let db_path = std::env::temp_dir().join(format!(
            "suisuiview-clip-test-src-{}-{seq}.sqlite",
            std::process::id()
        ));
        {
            let conn = Connection::open(&db_path).expect("create test sqlite");
            conn.execute_batch(
                "CREATE TABLE CanvasPreview (MainId INTEGER PRIMARY KEY, ImageData BLOB);",
            )
            .unwrap();
            if let Some(png) = preview_png {
                conn.execute("INSERT INTO CanvasPreview (ImageData) VALUES (?1)", [png])
                    .unwrap();
            }
        }
        let sqlite_bytes = fs::read(&db_path).expect("read test sqlite");
        let _ = fs::remove_file(&db_path);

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
}
