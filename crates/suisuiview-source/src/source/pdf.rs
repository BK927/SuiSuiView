//! Read-only `.pdf` book source (`format-pdf`).
//!
//! Late-binds an app-local `pdfium.dll` (next to the executable only; never
//! loads arbitrary system libraries, matching `docs/NATIVE_DEPENDENCIES.md`).
//! Each page is rendered on demand via PDFium and returned as an uncompressed
//! 24-bit BMP so `suisuiview-render`'s fast BMP decoder displays it without
//! intermediate PNG compression overhead.

use super::{
    page_identity::next_source_instance_id, BookSource, PageReadCompression, PageReadHint,
    PageReadSourceKind, SourceError,
};
use blake3::Hasher;
use pdfium_render::prelude::{PdfDocument, PdfPage, PdfRenderConfig, Pdfium};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

const PDF_SIGNATURE: &[u8; 5] = b"%PDF-";
const MAX_PDF_BOOK_BYTES: u64 = 512 * 1024 * 1024;
const PDF_ID_SAMPLE_BYTES: usize = 64 * 1024;
const PDF_BOOK_RENDER_LONG_EDGE: u32 = 2400;
const MAX_PDF_RENDER_PIXELS: u64 = 64 * 1024 * 1024;

/// Whether the file starts with the `%PDF-` signature, regardless of extension.
pub(super) fn has_signature(path: &Path) -> Result<bool, SourceError> {
    let mut signature = [0_u8; 5];
    let mut file = File::open(path)?;
    match file.read_exact(&mut signature) {
        Ok(()) => Ok(&signature == PDF_SIGNATURE),
        Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// SAFETY: `pdfium-render` is compiled with `thread_safe` (global PDFium lock)
/// and we serialize every document access behind `Mutex<SendPdfDocument>`.
struct SendPdfDocument(PdfDocument<'static>);

unsafe impl Send for SendPdfDocument {}

pub struct PdfSource {
    path: PathBuf,
    title: String,
    book_id: String,
    page_names: Vec<String>,
    document: Mutex<SendPdfDocument>,
    instance_id: u64,
}

impl PdfSource {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, SourceError> {
        let path = path.as_ref().to_path_buf();
        let metadata = fs::metadata(&path)?;
        if metadata.len() > MAX_PDF_BOOK_BYTES {
            return Err(SourceError::Unsupported(format!(
                "PDF exceeds {} MiB size limit: {}",
                MAX_PDF_BOOK_BYTES / (1024 * 1024),
                path.display()
            )));
        }
        let bytes = fs::read(&path)?;
        if !bytes.starts_with(PDF_SIGNATURE) {
            return Err(SourceError::Unsupported(format!(
                "File does not start with a PDF header: {}",
                path.display()
            )));
        }

        let pdfium = app_local_pdfium().map_err(SourceError::Unsupported)?;
        let book_id_seed = compute_pdf_bytes_hash(&bytes);
        let document = pdfium
            .load_pdf_from_byte_vec(bytes, None)
            .map_err(|error| SourceError::Unsupported(format!("Failed to open PDF: {error}")))?;
        let page_count = usize::try_from(document.pages().len()).unwrap_or(0);
        if page_count == 0 {
            return Err(SourceError::NoPages(path));
        }

        let width = page_count.to_string().len().max(4);
        let page_names: Vec<String> = (1..=page_count)
            .map(|num| format!("page-{num:0width$}.bmp"))
            .collect();
        let book_id = finalize_pdf_book_id(&book_id_seed, page_count);
        let title = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .filter(|stem| !stem.is_empty())
            .unwrap_or("PDF")
            .to_owned();

        Ok(Self {
            path,
            title,
            book_id,
            page_names,
            document: Mutex::new(SendPdfDocument(document)),
            instance_id: next_source_instance_id(),
        })
    }
}

impl BookSource for PdfSource {
    fn title(&self) -> &str {
        &self.title
    }

    fn source_path(&self) -> &Path {
        &self.path
    }

    fn book_id(&self) -> &str {
        &self.book_id
    }

    fn page_count(&self) -> usize {
        self.page_names.len()
    }

    fn page_name(&self, index: usize) -> Option<&str> {
        self.page_names.get(index).map(String::as_str)
    }

    fn page_read_hint(&self, index: usize) -> Option<PageReadHint> {
        (index < self.page_names.len()).then_some(PageReadHint {
            source_kind: PageReadSourceKind::Pdf,
            compression_method: PageReadCompression::None,
            compressed_size: None,
            uncompressed_size: None,
        })
    }

    fn reads_page_prefix_cheaply(&self) -> bool {
        // Rendering a PDF page rasterizes the entire page; skip background
        // strip-dimension prescans just like solid 7Z/RAR archives.
        false
    }

    fn source_instance_id(&self) -> u64 {
        self.instance_id
    }

    fn read_page(&self, index: usize) -> Result<Vec<u8>, SourceError> {
        let page_count = self.page_names.len();
        if index >= page_count {
            return Err(SourceError::InvalidPage { index, page_count });
        }
        let page_index = i32::try_from(index)
            .map_err(|_| SourceError::InvalidPage { index, page_count })?;
        let guard = self
            .document
            .lock()
            .map_err(|_| SourceError::Unsupported("PDF document lock poisoned".to_owned()))?;
        let page = guard
            .0
            .pages()
            .get(page_index)
            .map_err(|error| SourceError::Unsupported(format!("Failed to load PDF page: {error}")))?;
        let (target_w, target_h) = pdf_render_dimensions(&page, PDF_BOOK_RENDER_LONG_EDGE)
            .map_err(SourceError::Unsupported)?;
        let render_config = PdfRenderConfig::new()
            .set_target_size(target_w, target_h)
            .set_reverse_byte_order(true);
        let rgba = page
            .render_with_config(&render_config)
            .map_err(|error| {
                SourceError::Unsupported(format!("Failed to render PDF page with PDFium: {error}"))
            })?
            .as_image()
            .map_err(|error| {
                SourceError::Unsupported(format!("Failed to convert PDFium bitmap: {error}"))
            })?
            .into_rgba8();
        encode_rgba_over_white_as_bmp(rgba.width(), rgba.height(), rgba.as_raw())
            .map_err(SourceError::Unsupported)
    }
}

fn app_local_pdfium() -> Result<&'static Pdfium, String> {
    static PDFIUM: OnceLock<Result<&'static Pdfium, String>> = OnceLock::new();
    PDFIUM
        .get_or_init(|| {
            let exe_path = std::env::current_exe()
                .map_err(|error| format!("failed to locate current executable: {error}"))?;
            let exe_dir = exe_path
                .parent()
                .ok_or_else(|| "current executable has no containing directory".to_owned())?;
            let library_path = Pdfium::pdfium_platform_library_name_at_path(exe_dir);
            let bindings = Pdfium::bind_to_library(&library_path).map_err(|error| {
                format!(
                    "PDF reading requires pdfium.dll next to the executable ({}): {error}",
                    library_path.display()
                )
            })?;
            Ok(Box::leak(Box::new(Pdfium::new(bindings))))
        })
        .clone()
}

fn pdf_render_dimensions(page: &PdfPage<'_>, target_long_edge: u32) -> Result<(i32, i32), String> {
    let source_width = page.width().value.max(1.0);
    let source_height = page.height().value.max(1.0);
    let scale = target_long_edge as f32 / source_width.max(source_height);
    let width = (source_width * scale)
        .round()
        .clamp(1.0, target_long_edge as f32) as u32;
    let height = (source_height * scale)
        .round()
        .clamp(1.0, target_long_edge as f32) as u32;
    if u64::from(width) * u64::from(height) > MAX_PDF_RENDER_PIXELS {
        return Err("PDF render dimensions exceed pixel budget".to_owned());
    }
    let width = i32::try_from(width).map_err(|_| "PDF render width overflow".to_owned())?;
    let height = i32::try_from(height).map_err(|_| "PDF render height overflow".to_owned())?;
    Ok((width, height))
}

fn compute_pdf_bytes_hash(bytes: &[u8]) -> [u8; 32] {
    let mut hasher = Hasher::new();
    hasher.update(&(bytes.len() as u64).to_le_bytes());
    let head = bytes.len().min(PDF_ID_SAMPLE_BYTES);
    hasher.update(&bytes[..head]);
    if bytes.len() > PDF_ID_SAMPLE_BYTES {
        let tail_start = bytes.len() - PDF_ID_SAMPLE_BYTES;
        hasher.update(&bytes[tail_start..]);
    }
    *hasher.finalize().as_bytes()
}

fn finalize_pdf_book_id(bytes_hash: &[u8; 32], page_count: usize) -> String {
    let mut hasher = Hasher::new();
    hasher.update(b"suisuiview:pdf-book-v1:");
    hasher.update(bytes_hash);
    hasher.update(&(page_count as u64).to_le_bytes());
    format!("pdf:{}", hasher.finalize().to_hex())
}

/// Fast uncompressed 24-bit top-down BMP encoder compositing RGBA over white
/// paper. Decoded directly by `suisuiview-render::worker::bmp`.
fn encode_rgba_over_white_as_bmp(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, String> {
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| "BMP dimensions overflow".to_owned())?;
    if rgba.len() != expected {
        return Err("RGBA buffer length mismatch for BMP encoding".to_owned());
    }
    let row_bytes = (width as usize)
        .checked_mul(3)
        .ok_or_else(|| "BMP row stride overflow".to_owned())?;
    let padded_row = (row_bytes + 3) & !3;
    let pixel_bytes = padded_row
        .checked_mul(height as usize)
        .ok_or_else(|| "BMP pixel byte count overflow".to_owned())?;
    let file_size = 54usize
        .checked_add(pixel_bytes)
        .ok_or_else(|| "BMP file size overflow".to_owned())?;
    let file_size_u32 = u32::try_from(file_size).map_err(|_| "BMP exceeds 4 GiB".to_owned())?;
    let pixel_bytes_u32 =
        u32::try_from(pixel_bytes).map_err(|_| "BMP image size exceeds 4 GiB".to_owned())?;
    let width_i32 = i32::try_from(width).map_err(|_| "BMP width overflow".to_owned())?;
    let neg_height_i32 = i32::try_from(height)
        .ok()
        .and_then(|h| h.checked_neg())
        .ok_or_else(|| "BMP height overflow".to_owned())?;

    let mut out = Vec::with_capacity(file_size);
    // BITMAPFILEHEADER (14 bytes)
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&file_size_u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&54u32.to_le_bytes());
    // BITMAPINFOHEADER (40 bytes), negative height = top-down scanlines
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&width_i32.to_le_bytes());
    out.extend_from_slice(&neg_height_i32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // planes
    out.extend_from_slice(&24u16.to_le_bytes()); // bpp
    out.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    out.extend_from_slice(&pixel_bytes_u32.to_le_bytes());
    out.extend_from_slice(&2835i32.to_le_bytes());
    out.extend_from_slice(&2835i32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());

    let pad = padded_row - row_bytes;
    let w = width as usize;
    for y in 0..(height as usize) {
        let row_start = y * w * 4;
        for x in 0..w {
            let p = row_start + x * 4;
            let r = u16::from(rgba[p]);
            let g = u16::from(rgba[p + 1]);
            let b = u16::from(rgba[p + 2]);
            let a = u16::from(rgba[p + 3]);
            let inv = 255 - a;
            let out_r = ((r * a + 255 * inv + 127) / 255) as u8;
            let out_g = ((g * a + 255 * inv + 127) / 255) as u8;
            let out_b = ((b * a + 255 * inv + 127) / 255) as u8;
            out.push(out_b);
            out.push(out_g);
            out.push(out_r);
        }
        for _ in 0..pad {
            out.push(0);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pdf_signature_and_book_id_work_deterministically() {
        let dir = std::env::temp_dir().join(format!("suisuiview-pdf-test-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let pdf_path = dir.join("sample.pdf");
        let txt_path = dir.join("sample.txt");
        fs::write(&pdf_path, b"%PDF-1.7\n%sample").unwrap();
        fs::write(&txt_path, b"hello world").unwrap();

        assert!(has_signature(&pdf_path).unwrap());
        assert!(!has_signature(&txt_path).unwrap());

        let h1 = compute_pdf_bytes_hash(b"%PDF-1.7\npage1");
        let h2 = compute_pdf_bytes_hash(b"%PDF-1.7\npage2");
        assert_eq!(finalize_pdf_book_id(&h1, 10), finalize_pdf_book_id(&h1, 10));
        assert_ne!(finalize_pdf_book_id(&h1, 10), finalize_pdf_book_id(&h2, 10));
        assert_ne!(finalize_pdf_book_id(&h1, 10), finalize_pdf_book_id(&h1, 11));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn bmp_encoder_composites_alpha_over_white_and_pads_rows() {
        // 3x2 image (row_bytes = 9 -> padded to 12)
        let rgba = vec![
            0, 0, 0, 255, // opaque black -> (0,0,0)
            0, 0, 0, 0, // fully transparent -> white (255,255,255)
            200, 100, 50, 255, // opaque color
            255, 0, 0, 128, // ~50% red over white -> (255, 127, 127)
            0, 255, 0, 255, // opaque green
            0, 0, 255, 255, // opaque blue
        ];
        let bmp = encode_rgba_over_white_as_bmp(3, 2, &rgba).expect("encode bmp");
        assert_eq!(&bmp[0..2], b"BM");
        assert_eq!(bmp.len(), 54 + 12 * 2);
        // Row 0, pixel 0 (BGR): black
        assert_eq!(&bmp[54..57], &[0, 0, 0]);
        // Row 0, pixel 1 (BGR): transparent -> white
        assert_eq!(&bmp[57..60], &[255, 255, 255]);
        // Row 0, pixel 2 (BGR): (50, 100, 200)
        assert_eq!(&bmp[60..63], &[50, 100, 200]);
        // Row 1, pixel 0 (BGR): 50% red over white
        assert_eq!(bmp[66 + 2], 255);
        assert!((bmp[66] as i16 - 127).abs() <= 1);
    }

    #[test]
    fn opening_pdf_without_app_local_pdfium_returns_clear_error() {
        let dir = std::env::temp_dir().join(format!(
            "suisuiview-pdf-missing-dll-{}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&dir);
        let pdf_path = dir.join("book.pdf");
        fs::write(&pdf_path, b"%PDF-1.7\n").unwrap();

        let exe_dir = std::env::current_exe()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let has_dll = Pdfium::pdfium_platform_library_name_at_path(&exe_dir).exists();
        if !has_dll {
            let err = PdfSource::open(&pdf_path)
                .err()
                .expect("should fail without pdfium.dll");
            assert!(
                err.to_string().contains("pdfium.dll"),
                "unexpected error: {err}"
            );
        }
        let _ = fs::remove_dir_all(&dir);
    }
}
