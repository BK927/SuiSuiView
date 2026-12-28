//! Read-only RAR/CBR books, read by `suisuiview-archive-worker`.
//!
//! The decoder (libarchive) runs in a separate process per open book
//! (`client.rs`), so a damaged or hostile archive can crash or hang only that
//! process: the page being read fails and the next read starts a new worker.
//! Page order, page names and the content-based book id follow the ZIP and
//! 7Z sources. Reads go through one page stream per book (`stream.rs`) that
//! keeps the worker's place in the archive and a bounded window of pages.

use super::{
    is_supported_image_name, normalize_zip_name, page_identity::next_source_instance_id,
    page_too_large, ArchiveProblem, BookSource, PageReadCompression, PageReadHint,
    PageReadSourceKind, SharedSource, SourceError, HIDDEN_ENTRY_RULES, MAX_SOURCE_PAGE_BYTES,
};
use crate::plugin::transport::Launcher;
use blake3::Hasher;
use std::borrow::Cow;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use suisuiview_foundation::natural::{cmp_natural, cmp_natural_path};

mod client;
mod stream;
mod wire;

pub use client::{default_worker_path, WORKER_EXE};
use client::{ClientError, Listing, WorkerClient, WorkerLauncher};
use stream::{PageStream, Restart};
use wire::{ErrorCode, Unsupported};

/// `Rar!` starts both RAR 1.5-4.x and RAR 5 archives.
const SIGNATURE: &[u8] = b"Rar!";

/// Whether the file starts with a RAR signature, whatever its extension.
pub(super) fn has_signature(path: &Path) -> Result<bool, SourceError> {
    let mut signature = [0_u8; 6];
    let mut file = File::open(path)?;
    match file.read_exact(&mut signature) {
        Ok(()) => Ok(signature == SIGNATURE),
        Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => Ok(false),
        Err(error) => Err(error.into()),
    }
}

pub struct RarSource {
    path: PathBuf,
    title: String,
    book_id: String,
    pages: Arc<Vec<RarPage>>,
    stream: PageStream,
    options: OpenOptions,
    instance_id: u64,
}

#[derive(Debug, Clone)]
pub(super) struct RarPage {
    name: String,
    display: Option<String>,
    /// Index of the entry in the archive listing.
    entry: usize,
    size: u64,
    packed: Option<u64>,
    crc32: Option<u32>,
    blake2: Option<[u8; 32]>,
    encrypted: bool,
    stored: bool,
    unsupported: Option<Unsupported>,
}

impl RarPage {
    fn readable(&self, limit: u64) -> bool {
        !self.encrypted && self.unsupported.is_none() && self.size <= limit
    }
}

#[derive(Clone)]
struct OpenOptions {
    launcher: Arc<dyn Launcher>,
    page_limit: u64,
    timeout: Duration,
    /// Treat every file entry as a page (test archives hold no images).
    every_file: bool,
}

impl RarSource {
    /// Opens the book with the worker beside this executable.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, SourceError> {
        Self::open_with_worker(path, default_worker_path())
    }

    pub fn open_with_worker(
        path: impl AsRef<Path>,
        worker: impl Into<PathBuf>,
    ) -> Result<Self, SourceError> {
        Self::open_with(path.as_ref(), Self::real_options(worker.into(), false))
    }

    /// Test support: like `open_with_worker`, with every file entry as a
    /// page, so archives without images can exercise the reader.
    #[doc(hidden)]
    pub fn open_every_file_with_worker(
        path: impl AsRef<Path>,
        worker: impl Into<PathBuf>,
    ) -> Result<Self, SourceError> {
        Self::open_with(path.as_ref(), Self::real_options(worker.into(), true))
    }

    fn real_options(worker: PathBuf, every_file: bool) -> OpenOptions {
        OpenOptions {
            launcher: Arc::new(WorkerLauncher { program: worker }),
            page_limit: MAX_SOURCE_PAGE_BYTES,
            timeout: client::SILENCE_TIMEOUT,
            every_file,
        }
    }

    fn open_with(path: &Path, options: OpenOptions) -> Result<Self, SourceError> {
        let path = path.to_path_buf();
        let mut client = WorkerClient::start(options.launcher.as_ref(), options.timeout)
            .map_err(|error| SourceError::Unsupported(stream::client_message(&error)))?;
        let listing = client.open(&path).map_err(open_error)?;

        let mut pages = Vec::new();
        for hidden in HIDDEN_ENTRY_RULES {
            for entry in &listing.entries {
                if entry.dir || entry.link {
                    continue;
                }
                let Some(name) = normalize_zip_name(&entry.name, hidden) else {
                    continue;
                };
                if !options.every_file && !is_supported_image_name(&name) {
                    continue;
                }
                pages.push(RarPage {
                    name,
                    display: entry.display.as_deref().map(|display| {
                        display
                            .replace('\\', "/")
                            .trim_start_matches('/')
                            .to_owned()
                    }),
                    entry: entry.index as usize,
                    size: entry.size,
                    packed: entry.packed_size,
                    crc32: entry.crc32,
                    blake2: entry.blake2,
                    encrypted: entry.encrypted,
                    stored: entry.stored,
                    unsupported: entry.unsupported,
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
        let book_id = rar_book_id(&pages);
        pages.sort_by(|a, b| cmp_natural_path(&a.name, &b.name));

        let title = path
            .file_stem()
            .and_then(|name| name.to_str())
            .unwrap_or("Archive")
            .to_owned();
        let pages = Arc::new(pages);
        let restart = Restart {
            path: path.clone(),
            launcher: options.launcher.clone(),
            timeout: options.timeout,
            fingerprint: listing_fingerprint(&listing),
        };
        let stream = PageStream::new(
            restart,
            client,
            pages.clone(),
            listing.entries.len(),
            listing.info.solid,
            options.page_limit,
        );
        Ok(Self {
            path,
            title,
            book_id,
            pages,
            stream,
            options,
            instance_id: next_source_instance_id(),
        })
    }

    fn page(&self, index: usize) -> Result<&RarPage, SourceError> {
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

impl BookSource for RarSource {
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

    fn page_display_name(&self, index: usize) -> Option<Cow<'_, str>> {
        let page = self.pages.get(index)?;
        Some(Cow::Borrowed(page.display.as_deref().unwrap_or(&page.name)))
    }

    fn page_byte_size(&self, index: usize) -> Option<u64> {
        self.pages.get(index).map(|page| page.size)
    }

    fn page_read_hint(&self, index: usize) -> Option<PageReadHint> {
        let page = self.pages.get(index)?;
        Some(PageReadHint {
            source_kind: PageReadSourceKind::Rar,
            compression_method: if page.stored {
                PageReadCompression::Stored
            } else {
                PageReadCompression::Other
            },
            compressed_size: page.packed,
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
                "Page {} is encrypted; password-protected RAR archives are not supported",
                index + 1
            )));
        }
        if let Some(reason) = page.unsupported {
            return Err(SourceError::Unsupported(format!(
                "Page {} {}",
                index + 1,
                unsupported_text(reason)
            )));
        }
        if page.size > self.options.page_limit {
            return Err(page_too_large(index, page.size, self.options.page_limit));
        }
        let bytes = self.stream.read(index)?;
        if bytes.len() as u64 != page.size {
            return Err(SourceError::Unsupported(
                "RAR page length does not match its header".to_owned(),
            ));
        }
        Ok(bytes)
    }

    fn supports_concurrent_page_reads(&self) -> bool {
        false
    }

    fn reopen_for_independent_reads(&self) -> Result<Option<SharedSource>, SourceError> {
        RarSource::open_with(&self.path, self.options.clone())
            .map(|source| Some(Arc::new(source) as SharedSource))
    }

    fn source_instance_id(&self) -> u64 {
        self.instance_id
    }
}

fn unsupported_text(reason: Unsupported) -> &'static str {
    match reason {
        Unsupported::Dictionary => {
            "needs a RAR dictionary larger than 64 MB, which the built-in RAR reader does not support"
        }
        Unsupported::UnknownSize => "has no recorded size, which the built-in RAR reader needs",
        Unsupported::Split => {
            "continues in another volume; multi-volume RAR archives are not supported"
        }
        Unsupported::Method => "uses a RAR compression method the built-in reader does not support",
    }
}

/// Same scheme as the ZIP and 7Z ids (normalized page names, checksums and
/// sizes, page count, no path), in its own namespace. RAR5 entries may carry
/// a BLAKE2 hash instead of a CRC-32.
fn rar_book_id(pages: &[RarPage]) -> String {
    let mut hasher = Hasher::new();
    hasher.update(b"suisuiview:rar-v1\0");
    hasher.update(&(pages.len() as u64).to_le_bytes());
    for page in pages {
        hasher.update(page.name.as_bytes());
        hasher.update(&[0]);
        match (page.crc32, page.blake2) {
            (Some(crc), _) => {
                hasher.update(&[1]);
                hasher.update(&crc.to_le_bytes());
            }
            (None, Some(hash)) => {
                hasher.update(&[2]);
                hasher.update(&hash);
            }
            (None, None) => {
                hasher.update(&[0]);
            }
        }
        hasher.update(&page.size.to_le_bytes());
        hasher.update(&[0]);
    }
    format!("rar:{}", hasher.finalize().to_hex())
}

/// Everything a listing says, so a restarted worker can prove it reads the
/// archive the book was opened from.
fn listing_fingerprint(listing: &Listing) -> [u8; 32] {
    let mut hasher = Hasher::new();
    hasher.update(&[listing.info.version, u8::from(listing.info.solid)]);
    for entry in &listing.entries {
        hasher.update(entry.name.as_bytes());
        hasher.update(&[0]);
        hasher.update(&entry.size.to_le_bytes());
        hasher.update(&entry.packed_size.unwrap_or(u64::MAX).to_le_bytes());
        hasher.update(&entry.crc32.map_or(u64::MAX, u64::from).to_le_bytes());
        hasher.update(&entry.blake2.unwrap_or_default());
        hasher.update(&[
            u8::from(entry.dir),
            u8::from(entry.link),
            u8::from(entry.encrypted),
        ]);
    }
    *hasher.finalize().as_bytes()
}

/// Why the archive could not be opened, without paths.
fn open_error(error: ClientError) -> SourceError {
    let ClientError::Failed { code, message } = error else {
        return SourceError::Unsupported(stream::client_message(&error));
    };
    let (problem, detail) = match code {
        ErrorCode::PasswordProtected => (
            ArchiveProblem::Encrypted,
            "This RAR archive is password-protected; encrypted archives are not supported"
                .to_owned(),
        ),
        ErrorCode::MultiVolume => (
            ArchiveProblem::MultiVolume,
            "This RAR archive is split into volumes; multi-volume RAR archives are not supported"
                .to_owned(),
        ),
        // The worker refuses only solid RAR 4 archives with this code.
        ErrorCode::Unsupported => (
            ArchiveProblem::SolidRar4,
            "This RAR archive uses RAR 4 solid compression, which the built-in RAR reader does not support"
                .to_owned(),
        ),
        ErrorCode::Damaged => (
            ArchiveProblem::Damaged,
            format!("RAR archive is damaged: {message}"),
        ),
        ErrorCode::NotRar => return SourceError::Unsupported("Not a RAR archive".to_owned()),
        ErrorCode::Io => {
            return SourceError::Unsupported(format!(
                "RAR archive could not be opened: {message}"
            ))
        }
        _ => return SourceError::Unsupported(format!("RAR archive could not be read: {message}")),
    };
    SourceError::Archive { problem, detail }
}

#[cfg(test)]
mod tests;
