//! Read-only 7Z/CB7 books (`format-7z`).
//!
//! Page order, page names and the content-based book id follow the ZIP
//! source. 7z archives are usually solid: a page can only be reached by
//! decoding its block from the start, so reads go through one streaming
//! decoder per book (`stream.rs`) that keeps its place between pages and
//! keeps a bounded window of page bytes around the page being read.

use super::{
    is_supported_image_name, normalize_zip_name, page_identity::next_source_instance_id,
    ArchiveProblem, BookSource, PageReadCompression, PageReadHint, PageReadSourceKind,
    SharedSource, SourceError, HIDDEN_ENTRY_RULES, MAX_SOURCE_PAGE_BYTES,
};
use blake3::Hasher;
use sevenz_rust2::{Archive, EncoderMethod, Password};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use suisuiview_foundation::natural::{cmp_natural, cmp_natural_path};

mod stream;

use stream::PageStream;

/// Bound on the decoder dictionaries/models and header buffers the archive
/// may ask for. 7-Zip's largest presets use 64 MiB LZMA dictionaries and
/// about 192 MiB PPMd models.
const MEMORY_LIMIT_KB: usize = 512 * 1024;

const SIGNATURE: [u8; 6] = [b'7', b'z', 0xBC, 0xAF, 0x27, 0x1C];

/// Whether the file starts with the 7z signature, whatever its extension.
pub(super) fn has_signature(path: &Path) -> Result<bool, SourceError> {
    let mut signature = [0_u8; 6];
    let mut file = File::open(path)?;
    match file.read_exact(&mut signature) {
        Ok(()) => Ok(signature == SIGNATURE),
        Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => Ok(false),
        Err(error) => Err(error.into()),
    }
}

pub struct SevenZSource {
    path: PathBuf,
    title: String,
    book_id: String,
    pages: Arc<Vec<SevenZPage>>,
    stream: PageStream,
    page_limit: u64,
    instance_id: u64,
}

#[derive(Debug, Clone)]
pub(super) struct SevenZPage {
    name: String,
    file_index: usize,
    block: Option<usize>,
    size: u64,
    crc: Option<u32>,
    encrypted: bool,
}

impl SevenZSource {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, SourceError> {
        Self::open_with_page_limit(path, MAX_SOURCE_PAGE_BYTES)
    }

    fn open_with_page_limit(path: impl AsRef<Path>, page_limit: u64) -> Result<Self, SourceError> {
        let path = path.as_ref().to_path_buf();
        let mut file = File::open(&path)?;
        let archive =
            Archive::read_with_memory_limit(&mut file, &Password::empty(), MEMORY_LIMIT_KB)
                .map_err(archive_error)?;

        let mut pages = Vec::new();
        for hidden in HIDDEN_ENTRY_RULES {
            for (file_index, entry) in archive.files.iter().enumerate() {
                if entry.is_directory() || entry.is_anti_item() {
                    continue;
                }
                let Some(name) = normalize_zip_name(entry.name(), hidden) else {
                    continue;
                };
                if !is_supported_image_name(&name) {
                    continue;
                }
                pages.push(SevenZPage {
                    name,
                    file_index,
                    block: archive
                        .stream_map
                        .file_block_index
                        .get(file_index)
                        .copied()
                        .flatten(),
                    size: entry.size(),
                    crc: entry.has_crc.then_some(entry.crc as u32),
                    encrypted: archive.is_file_encrypted(file_index),
                });
            }
            if !pages.is_empty() {
                break;
            }
        }
        if pages.is_empty() {
            return Err(SourceError::NoPages(path));
        }
        // Saved books are keyed by a hash over the pages in this order.
        pages.sort_by(|a, b| cmp_natural(&a.name, &b.name));
        let book_id = sevenz_book_id(&pages);
        pages.sort_by(|a, b| cmp_natural_path(&a.name, &b.name));

        let title = path
            .file_stem()
            .and_then(|name| name.to_str())
            .unwrap_or("Archive")
            .to_owned();
        let pages = Arc::new(pages);
        let stream = PageStream::new(file, archive, pages.clone(), page_limit);
        Ok(Self {
            path,
            title,
            book_id,
            pages,
            stream,
            page_limit,
            instance_id: next_source_instance_id(),
        })
    }

    fn page(&self, index: usize) -> Result<&SevenZPage, SourceError> {
        self.pages.get(index).ok_or(SourceError::InvalidPage {
            index,
            page_count: self.pages.len(),
        })
    }

    #[cfg(test)]
    fn stream(&self) -> &PageStream {
        &self.stream
    }
}

impl BookSource for SevenZSource {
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
        self.pages.len()
    }

    fn page_name(&self, index: usize) -> Option<&str> {
        self.pages.get(index).map(|page| page.name.as_str())
    }

    fn page_byte_size(&self, index: usize) -> Option<u64> {
        self.pages.get(index).map(|page| page.size)
    }

    fn page_read_hint(&self, index: usize) -> Option<PageReadHint> {
        let page = self.pages.get(index)?;
        Some(PageReadHint {
            source_kind: PageReadSourceKind::SevenZ,
            compression_method: self.stream.compression(page),
            compressed_size: None,
            uncompressed_size: Some(page.size),
        })
    }

    fn read_page(&self, index: usize) -> Result<Vec<u8>, SourceError> {
        let _stall_scope = suisuiview_foundation::stall_trace::scope(
            suisuiview_foundation::stall_trace::Stage::ReadPage,
        );
        let page = self.page(index)?;
        if page.encrypted {
            return Err(SourceError::Unsupported(format!(
                "Page {} is encrypted; password-protected 7Z archives are not supported",
                index + 1
            )));
        }
        if page.size > self.page_limit {
            return Err(super::page_too_large(index, page.size, self.page_limit));
        }
        let bytes = self.stream.read(index)?;
        if bytes.len() as u64 != page.size {
            return Err(SourceError::Unsupported(
                "7Z page length does not match its header".to_owned(),
            ));
        }
        Ok(bytes)
    }

    fn supports_concurrent_page_reads(&self) -> bool {
        false
    }

    fn reopen_for_independent_reads(&self) -> Result<Option<SharedSource>, SourceError> {
        SevenZSource::open(&self.path).map(|source| Some(Arc::new(source) as SharedSource))
    }

    fn source_instance_id(&self) -> u64 {
        self.instance_id
    }
}

/// Same scheme as the ZIP id (normalized page names, CRC32 and sizes, page
/// count, no path), in its own namespace.
fn sevenz_book_id(pages: &[SevenZPage]) -> String {
    let mut hasher = Hasher::new();
    hasher.update(b"suisuiview:7z-v1\0");
    hasher.update(&(pages.len() as u64).to_le_bytes());
    for page in pages {
        hasher.update(page.name.as_bytes());
        hasher.update(&[0]);
        match page.crc {
            Some(crc) => {
                hasher.update(&[1]);
                hasher.update(&crc.to_le_bytes());
            }
            None => {
                hasher.update(&[0]);
            }
        }
        hasher.update(&page.size.to_le_bytes());
        hasher.update(&[0]);
    }
    format!("7z:{}", hasher.finalize().to_hex())
}

fn compression_for_coder(method_id: &[u8]) -> PageReadCompression {
    match method_id {
        id if id == EncoderMethod::ID_COPY => PageReadCompression::Stored,
        id if id == EncoderMethod::ID_LZMA => PageReadCompression::Lzma,
        id if id == EncoderMethod::ID_LZMA2 => PageReadCompression::Lzma2,
        id if id == EncoderMethod::ID_PPMD => PageReadCompression::Ppmd,
        id if id == EncoderMethod::ID_BZIP2 => PageReadCompression::Bzip2,
        id if id == EncoderMethod::ID_ZSTD => PageReadCompression::Zstd,
        id if id == EncoderMethod::ID_DEFLATE => PageReadCompression::Deflated,
        id if id == EncoderMethod::ID_AES256_SHA256 => PageReadCompression::Aes,
        _ => PageReadCompression::Other,
    }
}

const ENCRYPTED_ARCHIVE: &str =
    "This 7Z archive is password-protected; encrypted archives are not supported";

/// Maps decoder errors to messages without paths or entry names.
fn archive_error(error: sevenz_rust2::Error) -> SourceError {
    use sevenz_rust2::Error;
    let encrypted = || SourceError::Archive {
        problem: ArchiveProblem::Encrypted,
        detail: ENCRYPTED_ARCHIVE.to_owned(),
    };
    match error {
        Error::PasswordRequired | Error::MaybeBadPassword(_) => encrypted(),
        Error::UnsupportedCompressionMethod(method) if method.contains("AES") => encrypted(),
        Error::UnsupportedCompressionMethod(method) => SourceError::Unsupported(format!(
            "7Z data uses an unsupported compression method: {method}"
        )),
        // A file that was cut short.
        Error::Io(error, _) if error.kind() == std::io::ErrorKind::UnexpectedEof => {
            SourceError::Archive {
                problem: ArchiveProblem::Damaged,
                detail: SourceError::Io(error).to_string(),
            }
        }
        Error::Io(error, _) | Error::FileOpen(error, _) => SourceError::Io(error),
        Error::BadSignature(_) => SourceError::Unsupported("Not a 7Z archive".to_owned()),
        Error::ChecksumVerificationFailed | Error::NextHeaderCrcMismatch => SourceError::Archive {
            problem: ArchiveProblem::Damaged,
            detail: "7Z archive is damaged: checksum mismatch".to_owned(),
        },
        Error::MaxMemLimited { .. } => SourceError::Unsupported(
            "7Z archive needs more decoder memory than SuiSuiView allows".to_owned(),
        ),
        other => SourceError::Unsupported(format!("7Z archive could not be read: {other}")),
    }
}

#[cfg(test)]
mod tests;
