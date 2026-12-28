use blake3::Hasher;
use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use suisuiview_foundation::formats::{
    descriptor_for_extension, is_built_in_archive_extension, is_image_page_name,
    is_rar_book_extension, plugin_may_claim_extension, unsupported_message_for_extension,
    FormatPolicy,
};
use suisuiview_foundation::natural::{cmp_natural, cmp_natural_path};
use zip::ZipArchive;

mod page_identity;
mod page_window;
#[cfg(feature = "format-pdf")]
mod pdf;
pub mod plugin;
mod rar;
#[cfg(feature = "format-7z")]
mod sevenz;
mod zip_name;
use page_identity::next_source_instance_id;
pub use page_identity::{PageId, PageIdInterner};
#[cfg(feature = "format-pdf")]
pub use pdf::PdfSource;
pub use rar::{default_worker_path, RarSource, WORKER_EXE};
#[cfg(feature = "format-7z")]
pub use sevenz::SevenZSource;
pub use zip_name::readable_entry_name;

pub type SharedSource = Arc<dyn BookSource>;
pub use suisuiview_foundation::limits::MAX_SOURCE_PAGE_BYTES;
const FOLDER_ID_SAMPLE_BYTES: usize = 4 * 1024;
/// Maximum pages whose file bytes are sampled when computing a folder's content
/// fingerprint. Every page still contributes its relative path and exact byte
/// size, while content samples span the sorted book uniformly from first to last.
const FOLDER_ID_SAMPLE_PAGES: usize = 8;

pub trait BookSource: Send + Sync {
    fn title(&self) -> &str;
    fn source_path(&self) -> &Path;
    fn book_id(&self) -> &str;
    fn page_count(&self) -> usize;
    /// Identity of the page for bookmarks, positions and lookups.
    fn page_name(&self, index: usize) -> Option<&str>;
    /// What users see for the page.
    fn page_display_name(&self, index: usize) -> Option<Cow<'_, str>> {
        self.page_name(index).map(Cow::Borrowed)
    }
    fn page_file_path(&self, _index: usize) -> Option<PathBuf> {
        None
    }
    fn page_byte_size(&self, _index: usize) -> Option<u64> {
        None
    }
    fn page_read_hint(&self, index: usize) -> Option<PageReadHint> {
        self.page_byte_size(index).map(PageReadHint::file)
    }
    fn read_page_prefix(&self, index: usize, max_bytes: usize) -> Result<Vec<u8>, SourceError> {
        let mut bytes = self.read_page(index)?;
        bytes.truncate(max_bytes);
        Ok(bytes)
    }
    /// Whether `read_page_prefix` costs about `max_bytes` rather than the
    /// whole page. False where it decodes the page in full (this default,
    /// 7Z and RAR, whose solid blocks also make every earlier page decode
    /// first), so background work that wants a little of every page skips
    /// those books.
    fn reads_page_prefix_cheaply(&self) -> bool {
        false
    }
    fn page_display_path(&self, index: usize) -> Option<String> {
        if let Some(path) = self.page_file_path(index) {
            return Some(path.display().to_string());
        }
        self.page_display_name(index)
            .map(|name| format!("{}::{name}", self.source_path().display()))
    }
    fn read_page(&self, index: usize) -> Result<Vec<u8>, SourceError>;
    /// Whether foreground reads may safely overlap speculative reads on clones
    /// of this source. Sources backed by one serialized reader should opt out.
    fn supports_concurrent_page_reads(&self) -> bool {
        true
    }
    /// Open an independent reader for long-running background work when clones
    /// of this source would otherwise contend with foreground page reads.
    fn reopen_for_independent_reads(&self) -> Result<Option<SharedSource>, SourceError> {
        Ok(None)
    }
    /// Stable identity of the page at `index` in this snapshot.
    fn page_id(&self, index: usize) -> Option<PageId> {
        (index < self.page_count()).then_some(PageId(index as u32))
    }
    /// Current position of `id` in this snapshot (None if the page vanished).
    fn page_index_for_id(&self, id: PageId) -> Option<usize> {
        let index = id.0 as usize;
        (index < self.page_count()).then_some(index)
    }
    /// Monotonic per-snapshot instance id; changes whenever a rebuilt snapshot is
    /// swapped in. 0 = source kind that never refreshes and predates instancing.
    fn source_instance_id(&self) -> u64 {
        0
    }
    /// Stable namespace for prepared/source-byte caches during one logical open.
    /// A refreshed snapshot keeps this id so unchanged pages stay warm, while a
    /// separately opened source gets a fresh id even when its content fingerprint
    /// happens to collide with another source.
    fn source_cache_id(&self) -> u64 {
        self.source_instance_id()
    }
    /// Folder sources rebuild a fresh snapshot of the same book (shared interner,
    /// frozen book_id, new instance id). None = source kind cannot refresh.
    fn refresh_snapshot(&self) -> Option<Result<SharedSource, SourceError>> {
        None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageReadHint {
    pub source_kind: PageReadSourceKind,
    pub compression_method: PageReadCompression,
    pub compressed_size: Option<u64>,
    pub uncompressed_size: Option<u64>,
}

impl PageReadHint {
    pub fn unknown() -> Self {
        Self {
            source_kind: PageReadSourceKind::Unknown,
            compression_method: PageReadCompression::Unknown,
            compressed_size: None,
            uncompressed_size: None,
        }
    }

    pub fn file(byte_size: u64) -> Self {
        Self {
            source_kind: PageReadSourceKind::File,
            compression_method: PageReadCompression::None,
            compressed_size: Some(byte_size),
            uncompressed_size: Some(byte_size),
        }
    }

    fn zip(
        compression_method: zip::CompressionMethod,
        compressed_size: u64,
        uncompressed_size: u64,
    ) -> Self {
        Self {
            source_kind: PageReadSourceKind::ZipCbz,
            compression_method: PageReadCompression::from_zip(compression_method),
            compressed_size: Some(compressed_size),
            uncompressed_size: Some(uncompressed_size),
        }
    }

    pub fn compression_state(self) -> &'static str {
        match self.compression_method {
            PageReadCompression::None => "uncompressed",
            PageReadCompression::Stored => "stored",
            PageReadCompression::Unknown => "unknown",
            _ => "compressed",
        }
    }

    pub fn compression_ratio_milli(self) -> usize {
        let Some(compressed_size) = self.compressed_size else {
            return 0;
        };
        let Some(uncompressed_size) = self.uncompressed_size else {
            return 0;
        };
        if uncompressed_size == 0 {
            return 0;
        }
        let ratio =
            u128::from(compressed_size).saturating_mul(1000) / u128::from(uncompressed_size);
        usize::try_from(ratio).unwrap_or(usize::MAX)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageReadSourceKind {
    File,
    ZipCbz,
    SevenZ,
    Rar,
    Pdf,
    Plugin,
    Unknown,
}

impl PageReadSourceKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::ZipCbz => "zip_cbz",
            Self::SevenZ => "7z_cb7",
            Self::Rar => "rar_cbr",
            Self::Pdf => "pdf",
            Self::Plugin => "plugin",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageReadCompression {
    None,
    Stored,
    Deflated,
    Deflate64,
    Bzip2,
    Aes,
    Zstd,
    Lzma,
    Lzma2,
    Ppmd,
    Xz,
    Other,
    Unknown,
}

impl PageReadCompression {
    fn from_zip(method: zip::CompressionMethod) -> Self {
        if method == zip::CompressionMethod::STORE {
            Self::Stored
        } else if method == zip::CompressionMethod::DEFLATE {
            Self::Deflated
        } else if method == zip::CompressionMethod::DEFLATE64 {
            Self::Deflate64
        } else if method == zip::CompressionMethod::BZIP2 {
            Self::Bzip2
        } else if method == zip::CompressionMethod::AES {
            Self::Aes
        } else if method == zip::CompressionMethod::ZSTD {
            Self::Zstd
        } else if method == zip::CompressionMethod::LZMA {
            Self::Lzma
        } else if method == zip::CompressionMethod::XZ {
            Self::Xz
        } else {
            Self::Other
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Stored => "stored",
            Self::Deflated => "deflated",
            Self::Deflate64 => "deflate64",
            Self::Bzip2 => "bzip2",
            Self::Aes => "aes",
            Self::Zstd => "zstd",
            Self::Lzma => "lzma",
            Self::Lzma2 => "lzma2",
            Self::Ppmd => "ppmd",
            Self::Xz => "xz",
            Self::Other => "other",
            Self::Unknown => "unknown",
        }
    }
}

/// Why a 7Z or RAR archive does not open, for callers that word it themselves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveProblem {
    Encrypted,
    Damaged,
    MultiVolume,
    SolidRar4,
}

#[derive(Debug)]
pub enum SourceError {
    Io(io::Error),
    Zip(zip::result::ZipError),
    /// `detail` is the full English message.
    Archive {
        problem: ArchiveProblem,
        detail: String,
    },
    Unsupported(String),
    NoPages(PathBuf),
    InvalidPage {
        index: usize,
        page_count: usize,
    },
    Plugin(crate::plugin::host::PluginError),
}

impl fmt::Display for SourceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "I/O error: {error}"),
            Self::Zip(error) => write!(f, "ZIP error: {error}"),
            Self::Archive { detail, .. } => write!(f, "{detail}"),
            Self::Plugin(error) => write!(f, "{error}"),
            Self::Unsupported(message) => write!(f, "{message}"),
            Self::NoPages(path) => {
                write!(f, "No supported image pages found in {}", path.display())
            }
            Self::InvalidPage { index, page_count } => {
                write!(f, "Invalid page {index}; source has {page_count} pages")
            }
        }
    }
}

impl std::error::Error for SourceError {}

impl From<io::Error> for SourceError {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}

impl From<zip::result::ZipError> for SourceError {
    fn from(value: zip::result::ZipError) -> Self {
        Self::Zip(value)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceKind {
    Folder,
    /// A built-in archive book: ZIP/CBZ, 7Z/CB7 in `format-7z` builds and
    /// RAR/CBR in `format-rar` builds. They share every app-side behavior
    /// (bookmarks, siblings, deletion).
    ZipCbz,
    SingleImage,
    /// A real file whose extension an enabled plugin claims.
    PluginFile,
    /// A `suisui-plugin:` virtual path (remote plugin source).
    PluginRemote,
    UnsupportedRar,
    Unsupported,
}

pub fn classify_path(path: &Path) -> SourceKind {
    let _stall_scope = suisuiview_foundation::stall_trace::scope(
        suisuiview_foundation::stall_trace::Stage::ClassifyPath,
    );
    if crate::plugin::locator::is_virtual_book_path(path) {
        return SourceKind::PluginRemote;
    }
    if path.is_dir() {
        return SourceKind::Folder;
    }

    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default();

    if is_built_in_archive_extension(extension) {
        return SourceKind::ZipCbz;
    }

    let descriptor = descriptor_for_extension(extension);
    if descriptor.is_some_and(|descriptor| descriptor.is_image_page()) {
        return SourceKind::SingleImage;
    }
    // Plugins provide book sources only; decoding images is built-in or
    // through Windows codecs, so image formats and formats SuiSuiView opens
    // itself never reach a plugin (owner decision, 2026-12-16).
    if plugin_may_claim_extension(extension)
        && crate::plugin::runtime::current()
            .is_some_and(|runtime| runtime.file_source_for_path(path).is_some())
    {
        return SourceKind::PluginFile;
    }
    match descriptor {
        // RAR/CBR in a build without the RAR reader.
        Some(descriptor) if descriptor.policy == FormatPolicy::RestrictedReadOnly => {
            SourceKind::UnsupportedRar
        }
        Some(_) | None => SourceKind::Unsupported,
    }
}

pub fn open_source_from_path(path: &Path) -> Result<(SharedSource, Option<usize>), SourceError> {
    open_source_with_intent(path, plugin::OpenIntent::Read)
}

/// Like `open_source_from_path`, for a quick look at a page or two (a
/// bookmark thumbnail) rather than reading. Only plugin books differ: the
/// plugin is told, so it does not take the book for the one being read.
pub fn open_source_from_path_for_preview(
    path: &Path,
) -> Result<(SharedSource, Option<usize>), SourceError> {
    open_source_with_intent(path, plugin::OpenIntent::Preview)
}

fn open_source_with_intent(
    path: &Path,
    intent: plugin::OpenIntent,
) -> Result<(SharedSource, Option<usize>), SourceError> {
    let _stall_scope = suisuiview_foundation::stall_trace::scope(
        suisuiview_foundation::stall_trace::Stage::OpenSource,
    );
    match classify_path(path) {
        SourceKind::Folder => {
            FolderSource::open(path).map(|source| (Arc::new(source) as SharedSource, None))
        }
        SourceKind::ZipCbz => open_archive(path).map(|source| (source, None)),
        SourceKind::PluginFile => plugin::open_file_backed(path, intent),
        SourceKind::PluginRemote => plugin::open_remote(path, intent),
        SourceKind::SingleImage => {
            let metadata = fs::metadata(path)?;
            if !metadata.is_file() {
                return Err(SourceError::Unsupported(format!(
                    "Image path is not a file: {}",
                    path.display()
                )));
            }
            let Some(parent) = path.parent() else {
                return Err(SourceError::Unsupported(
                    "Image file has no parent folder".to_owned(),
                ));
            };
            let source = FolderSource::open_direct(parent)?;
            let page = source.page_index_for_path(path).ok_or_else(|| {
                SourceError::Unsupported(format!(
                    "Image file is not an indexed page in its parent folder: {}",
                    path.display()
                ))
            })?;
            Ok((Arc::new(source), Some(page)))
        }
        SourceKind::UnsupportedRar => {
            let extension = path
                .extension()
                .and_then(|extension| extension.to_str())
                .unwrap_or_default();
            Err(SourceError::Unsupported(
                unsupported_message_for_extension(extension).unwrap_or_else(|| {
                    "CBR/RAR support needs a restricted read-only backend.".to_owned()
                }),
            ))
        }
        SourceKind::Unsupported => {
            let extension = path
                .extension()
                .and_then(|extension| extension.to_str())
                .unwrap_or_default();
            Err(SourceError::Unsupported(
                unsupported_message_for_extension(extension)
                    .or_else(|| disabled_archive_message(extension))
                    .unwrap_or_else(|| format!("Unsupported file type: {}", path.display())),
            ))
        }
    }
}

/// Opens a built-in archive by its signature, so a mislabeled book still
/// opens: a `.cbz` that holds 7z or RAR data, a `.cbr` that holds ZIP data
/// (both common).
fn open_archive(path: &Path) -> Result<SharedSource, SourceError> {
    #[cfg(feature = "format-pdf")]
    if pdf::has_signature(path)? {
        return PdfSource::open(path).map(|source| Arc::new(source) as SharedSource);
    }
    #[cfg(feature = "format-7z")]
    if sevenz::has_signature(path)? {
        return SevenZSource::open(path).map(|source| Arc::new(source) as SharedSource);
    }
    if is_rar_book_extension("rar") && rar::has_signature(path)? {
        return RarSource::open(path).map(|source| Arc::new(source) as SharedSource);
    }
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default();
    match ZipCbzSource::open(path) {
        Ok(source) => Ok(Arc::new(source) as SharedSource),
        Err(SourceError::Zip(_)) if is_rar_book_extension(extension) => Err(
            SourceError::Unsupported("This file is neither a RAR nor a ZIP archive".to_owned()),
        ),
        Err(error) => Err(error),
    }
}

fn disabled_archive_message(extension: &str) -> Option<String> {
    let sevenz = extension.eq_ignore_ascii_case("7z") || extension.eq_ignore_ascii_case("cb7");
    (sevenz && !cfg!(feature = "format-7z"))
        .then(|| "7Z/CB7 support is not enabled in this build.".to_owned())
}

pub fn is_supported_image_name(name: &str) -> bool {
    is_image_page_name(name)
}

pub struct FolderSource {
    root: PathBuf,
    title: String,
    book_id: String,
    pages: Vec<FolderPage>,
    page_ids: Vec<PageId>,
    index_by_id: HashMap<PageId, usize>,
    interner: Arc<PageIdInterner>,
    instance_id: u64,
    cache_id: u64,
    recursive: bool,
}

struct FolderPage {
    relative_name: String,
    path: PathBuf,
    byte_size: u64,
}

impl FolderSource {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, SourceError> {
        let root = path.as_ref().to_path_buf();
        let mut pages = Vec::new();
        collect_folder_pages(&root, &root, &mut pages)?;
        Self::from_pages_with(
            root,
            pages,
            Arc::new(PageIdInterner::new()),
            None,
            None,
            true,
        )
    }

    pub fn open_direct(path: impl AsRef<Path>) -> Result<Self, SourceError> {
        let root = path.as_ref().to_path_buf();
        let mut pages = Vec::new();
        collect_direct_folder_pages(&root, &mut pages)?;
        Self::from_pages_with(
            root,
            pages,
            Arc::new(PageIdInterner::new()),
            None,
            None,
            false,
        )
    }

    fn from_pages_with(
        root: PathBuf,
        mut pages: Vec<FolderPage>,
        interner: Arc<PageIdInterner>,
        frozen_book_id: Option<String>,
        frozen_cache_id: Option<u64>,
        recursive: bool,
    ) -> Result<Self, SourceError> {
        if pages.is_empty() {
            return Err(SourceError::NoPages(root));
        }

        let title = root
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("Folder")
            .to_owned();
        let book_id = frozen_book_id.unwrap_or_else(|| {
            // Saved books are keyed by a hash over the pages in this order.
            pages.sort_by(|a, b| cmp_natural(&a.relative_name, &b.relative_name));
            folder_book_id(&pages)
        });
        pages.sort_by(|a, b| cmp_natural_path(&a.relative_name, &b.relative_name));

        let page_ids: Vec<PageId> = pages
            .iter()
            .map(|page| interner.intern(&page.relative_name))
            .collect();
        let index_by_id = page_ids
            .iter()
            .enumerate()
            .map(|(index, &id)| (id, index))
            .collect();
        let instance_id = next_source_instance_id();
        let cache_id = frozen_cache_id.unwrap_or(instance_id);

        Ok(Self {
            root,
            title,
            book_id,
            pages,
            page_ids,
            index_by_id,
            interner,
            instance_id,
            cache_id,
            recursive,
        })
    }

    pub fn page_index_for_path(&self, path: &Path) -> Option<usize> {
        self.pages
            .iter()
            .position(|page| page.path == path)
            .or_else(|| {
                let wanted = fs::canonicalize(path).ok()?;
                self.pages.iter().position(|page| {
                    fs::canonicalize(&page.path).is_ok_and(|candidate| candidate == wanted)
                })
            })
    }
}

impl BookSource for FolderSource {
    fn title(&self) -> &str {
        &self.title
    }

    fn source_path(&self) -> &Path {
        &self.root
    }

    fn book_id(&self) -> &str {
        &self.book_id
    }

    fn page_count(&self) -> usize {
        self.pages.len()
    }

    fn page_name(&self, index: usize) -> Option<&str> {
        self.pages
            .get(index)
            .map(|page| page.relative_name.as_str())
    }

    fn page_file_path(&self, index: usize) -> Option<PathBuf> {
        self.pages.get(index).map(|page| page.path.clone())
    }

    fn page_byte_size(&self, index: usize) -> Option<u64> {
        self.pages.get(index).map(|page| page.byte_size)
    }

    fn read_page(&self, index: usize) -> Result<Vec<u8>, SourceError> {
        let _stall_scope = suisuiview_foundation::stall_trace::scope(
            suisuiview_foundation::stall_trace::Stage::ReadPage,
        );
        let page = self.pages.get(index).ok_or(SourceError::InvalidPage {
            index,
            page_count: self.pages.len(),
        })?;
        read_file_bounded(&page.path, index, MAX_SOURCE_PAGE_BYTES)
    }

    fn read_page_prefix(&self, index: usize, max_bytes: usize) -> Result<Vec<u8>, SourceError> {
        let page = self.pages.get(index).ok_or(SourceError::InvalidPage {
            index,
            page_count: self.pages.len(),
        })?;
        let mut file = File::open(&page.path)?;
        let mut bytes = Vec::with_capacity(max_bytes.min(page.byte_size as usize));
        file.by_ref()
            .take(max_bytes as u64)
            .read_to_end(&mut bytes)?;
        Ok(bytes)
    }

    fn reads_page_prefix_cheaply(&self) -> bool {
        true
    }

    fn page_id(&self, index: usize) -> Option<PageId> {
        self.page_ids.get(index).copied()
    }

    fn page_index_for_id(&self, id: PageId) -> Option<usize> {
        self.index_by_id.get(&id).copied()
    }

    fn source_instance_id(&self) -> u64 {
        self.instance_id
    }

    fn source_cache_id(&self) -> u64 {
        self.cache_id
    }

    fn refresh_snapshot(&self) -> Option<Result<SharedSource, SourceError>> {
        let root = self.root.clone();
        let mut pages = Vec::new();
        let collected = if self.recursive {
            collect_folder_pages(&root, &root, &mut pages)
        } else {
            collect_direct_folder_pages(&root, &mut pages)
        };
        if let Err(error) = collected {
            return Some(Err(error));
        }
        if pages.is_empty() {
            return Some(Err(SourceError::NoPages(root)));
        }
        Some(
            Self::from_pages_with(
                root,
                pages,
                self.interner.clone(),
                Some(self.book_id.clone()),
                Some(self.cache_id),
                self.recursive,
            )
            .map(|source| Arc::new(source) as SharedSource),
        )
    }
}

pub struct ZipCbzSource {
    path: PathBuf,
    title: String,
    book_id: String,
    pages: Vec<ZipPage>,
    archive: Mutex<ZipArchive<BufReader<File>>>,
    instance_id: u64,
}

#[derive(Debug, Clone)]
struct ZipPage {
    name: String,
    zip_index: usize,
    crc32: u32,
    compression_method: zip::CompressionMethod,
    uncompressed_size: u64,
    compressed_size: u64,
}

impl ZipCbzSource {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, SourceError> {
        let path = path.as_ref().to_path_buf();
        // The directory is read in small pieces per entry. The default size
        // keeps the bytes lost at each page's seeks low.
        let file = BufReader::new(File::open(&path)?);
        let archive = ZipArchive::new(file)?;
        let mut pages = Vec::new();

        for hidden in HIDDEN_ENTRY_RULES {
            for index in 0..archive.len() {
                // The central directory, already in memory, holds everything a
                // listing needs. Reading each entry's own header instead would
                // cost one seek per entry, and one damaged entry (even one that
                // is not an image) would keep the whole archive from opening.
                let file = archive.by_index_data(index)?;
                if file.is_dir() {
                    continue;
                }
                let raw_name = file.name_raw();
                let Some(name) = zip_page_name(raw_name, file.flags().as_u16(), hidden) else {
                    continue;
                };
                if !is_supported_image_name(&name) {
                    continue;
                }

                pages.push(ZipPage {
                    name,
                    zip_index: index,
                    crc32: file.crc32(),
                    compression_method: file.compression(),
                    uncompressed_size: file.size(),
                    compressed_size: file.compressed_size(),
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
        let book_id = zip_book_id(&pages);
        pages.sort_by(|a, b| cmp_natural_path(&a.name, &b.name));

        let title = path
            .file_stem()
            .and_then(|name| name.to_str())
            .unwrap_or("Archive")
            .to_owned();

        Ok(Self {
            path,
            title,
            book_id,
            pages,
            archive: Mutex::new(archive),
            instance_id: next_source_instance_id(),
        })
    }
}

impl BookSource for ZipCbzSource {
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
        self.page_name(index).map(readable_entry_name)
    }

    fn page_byte_size(&self, index: usize) -> Option<u64> {
        self.pages.get(index).map(|page| page.uncompressed_size)
    }

    fn page_read_hint(&self, index: usize) -> Option<PageReadHint> {
        self.pages.get(index).map(|page| {
            PageReadHint::zip(
                page.compression_method,
                page.compressed_size,
                page.uncompressed_size,
            )
        })
    }

    fn read_page(&self, index: usize) -> Result<Vec<u8>, SourceError> {
        let _stall_scope = suisuiview_foundation::stall_trace::scope(
            suisuiview_foundation::stall_trace::Stage::ReadPage,
        );
        let page = self.pages.get(index).ok_or(SourceError::InvalidPage {
            index,
            page_count: self.pages.len(),
        })?;

        if page.uncompressed_size > MAX_SOURCE_PAGE_BYTES {
            return Err(SourceError::Unsupported(format!(
                "Page {} is too large to read safely: {:.1} MB",
                index + 1,
                page.uncompressed_size as f32 / (1024.0 * 1024.0)
            )));
        }

        let mut archive = self.archive.lock().map_err(|_| {
            SourceError::Unsupported("ZIP archive reader is unavailable".to_owned())
        })?;
        let mut zip_file = archive.by_index(page.zip_index)?;
        let initial_capacity = page
            .uncompressed_size
            .min(page.compressed_size.saturating_mul(16).max(64 * 1024))
            .min(16 * 1024 * 1024) as usize;
        let mut bytes = Vec::with_capacity(initial_capacity);
        let mut limited = zip_file.by_ref().take(MAX_SOURCE_PAGE_BYTES + 1);
        limited.read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_SOURCE_PAGE_BYTES {
            return Err(SourceError::Unsupported(format!(
                "Page {} exceeded the safe read limit: {:.1} MB",
                index + 1,
                MAX_SOURCE_PAGE_BYTES as f32 / (1024.0 * 1024.0)
            )));
        }
        if bytes.len() as u64 != page.uncompressed_size {
            return Err(SourceError::Unsupported("ZIP page length does not match its header".to_owned()));
        }
        Ok(bytes)
    }

    fn read_page_prefix(&self, index: usize, max_bytes: usize) -> Result<Vec<u8>, SourceError> {
        let page = self.pages.get(index).ok_or(SourceError::InvalidPage {
            index,
            page_count: self.pages.len(),
        })?;

        if page.uncompressed_size > MAX_SOURCE_PAGE_BYTES {
            return Err(SourceError::Unsupported("ZIP page exceeds the safe read limit".to_owned()));
        }
        let max_bytes = max_bytes.min(MAX_SOURCE_PAGE_BYTES as usize);
        if max_bytes == 0 {
            return Ok(Vec::new());
        }

        let mut archive = self.archive.lock().map_err(|_| {
            SourceError::Unsupported("ZIP archive reader is unavailable".to_owned())
        })?;
        let mut zip_file = archive.by_index(page.zip_index)?;
        let mut bytes = Vec::with_capacity(max_bytes.min(page.uncompressed_size as usize));
        zip_file
            .by_ref()
            .take(max_bytes as u64)
            .read_to_end(&mut bytes)?;
        Ok(bytes)
    }

    /// Every ZIP entry is compressed on its own, so a prefix inflates only
    /// about `max_bytes`.
    fn reads_page_prefix_cheaply(&self) -> bool {
        true
    }

    fn supports_concurrent_page_reads(&self) -> bool {
        false
    }

    fn reopen_for_independent_reads(&self) -> Result<Option<SharedSource>, SourceError> {
        ZipCbzSource::open(&self.path).map(|source| Some(Arc::new(source) as SharedSource))
    }

    fn source_instance_id(&self) -> u64 {
        self.instance_id
    }
}

const MAX_FOLDER_SCAN_DEPTH: usize = 64;

fn collect_folder_pages(
    root: &Path,
    current: &Path,
    pages: &mut Vec<FolderPage>,
) -> Result<(), SourceError> {
    let mut visited = std::collections::HashSet::new();
    let canonical = fs::canonicalize(current).unwrap_or_else(|_| current.to_path_buf());
    visited.insert(canonical);
    collect_folder_pages_bounded(root, current, 0, &mut visited, pages)
}

fn collect_folder_pages_bounded(
    root: &Path,
    current: &Path,
    depth: usize,
    visited: &mut std::collections::HashSet<PathBuf>,
    pages: &mut Vec<FolderPage>,
) -> Result<(), SourceError> {
    let entries = match fs::read_dir(current) {
        Ok(entries) => entries,
        Err(_) if depth > 0 => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(_) if depth > 0 => continue,
            Err(error) => return Err(error.into()),
        };
        let path = entry.path();
        let file_name = entry.file_name();
        let file_name = file_name.to_string_lossy();

        if should_skip_component(&file_name) {
            continue;
        }

        let is_dir = match entry.file_type() {
            Ok(file_type) if file_type.is_symlink() => path.is_dir(),
            Ok(file_type) => file_type.is_dir(),
            Err(_) => path.is_dir(),
        };
        if is_dir {
            if depth >= MAX_FOLDER_SCAN_DEPTH {
                continue;
            }
            let canonical = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
            if !visited.insert(canonical) {
                continue;
            }
            collect_folder_pages_bounded(root, &path, depth + 1, visited, pages)?;
        } else if is_supported_image_name(&file_name) {
            let relative = path.strip_prefix(root).unwrap_or(&path);
            let relative_name = normalize_path_text(relative);
            let byte_size = entry.metadata().map(|metadata| metadata.len()).unwrap_or(0);
            pages.push(FolderPage {
                relative_name,
                path,
                byte_size,
            });
        }
    }

    Ok(())
}

fn collect_direct_folder_pages(
    root: &Path,
    pages: &mut Vec<FolderPage>,
) -> Result<(), SourceError> {
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let path = entry.path();
        let file_name = entry.file_name();
        let file_name = file_name.to_string_lossy();

        let is_dir = match entry.file_type() {
            Ok(file_type) if file_type.is_symlink() => path.is_dir(),
            Ok(file_type) => file_type.is_dir(),
            Err(_) => path.is_dir(),
        };
        if is_dir
            || should_skip_component(&file_name)
            || !is_supported_image_name(&file_name)
        {
            continue;
        }

        let byte_size = entry.metadata().map(|metadata| metadata.len()).unwrap_or(0);
        pages.push(FolderPage {
            relative_name: file_name.into_owned(),
            path,
            byte_size,
        });
    }

    Ok(())
}

fn folder_sample_indices(len: usize) -> Vec<usize> {
    if len <= FOLDER_ID_SAMPLE_PAGES {
        return (0..len).collect();
    }
    let last = len - 1;
    let steps = FOLDER_ID_SAMPLE_PAGES - 1;
    (0..FOLDER_ID_SAMPLE_PAGES)
        .map(|slot| slot * last / steps)
        .collect()
}

fn folder_book_id(pages: &[FolderPage]) -> String {
    let mut hasher = Hasher::new();
    hasher.update(b"suisuiview:folder-v3\0");
    hasher.update(&(pages.len() as u64).to_le_bytes());
    for page in pages {
        hasher.update(page.relative_name.as_bytes());
        hasher.update(&[0]);
        hasher.update(&page.byte_size.to_le_bytes());
        hasher.update(&[0]);
    }
    for index in folder_sample_indices(pages.len()) {
        let page = &pages[index];
        hasher.update(&(index as u64).to_le_bytes());
        match folder_page_content_sample(&page.path, page.byte_size) {
            Some(sample) => {
                hasher.update(&[1]);
                hasher.update(&sample);
            }
            None => {
                hasher.update(&[0]);
            }
        }
        hasher.update(&[0]);
    }
    format!("folder-v3:{}", hasher.finalize().to_hex())
}

/// Bounded content identity for folder pages. Reading every byte of a large
/// image collection would put full-book I/O on the open path; three 4 KiB
/// regions catch ordinary same-size replacements while keeping the scan bounded
/// to 12 KiB per page. Small files are hashed in full.
fn folder_page_content_sample(path: &Path, byte_size: u64) -> Option<[u8; 32]> {
    let mut file = File::open(path).ok()?;
    let sample_size = FOLDER_ID_SAMPLE_BYTES as u64;
    let mut hasher = Hasher::new();
    hasher.update(b"suisuiview:folder-page-sample-v1\0");
    hasher.update(&byte_size.to_le_bytes());

    if byte_size <= sample_size * 3 {
        let mut bytes = Vec::with_capacity(byte_size as usize);
        file.take(byte_size).read_to_end(&mut bytes).ok()?;
        hasher.update(&bytes);
    } else {
        let offsets = [0, (byte_size - sample_size) / 2, byte_size - sample_size];
        let mut bytes = vec![0_u8; FOLDER_ID_SAMPLE_BYTES];
        for offset in offsets {
            file.seek(SeekFrom::Start(offset)).ok()?;
            file.read_exact(&mut bytes).ok()?;
            hasher.update(&offset.to_le_bytes());
            hasher.update(&bytes);
        }
    }
    Some(*hasher.finalize().as_bytes())
}

fn read_file_bounded(path: &Path, index: usize, limit: u64) -> Result<Vec<u8>, SourceError> {
    let mut file = File::open(path)?;
    let current_size = file.metadata()?.len();
    if current_size > limit {
        return Err(page_too_large(index, current_size, limit));
    }
    let mut bytes = Vec::with_capacity(current_size.min(limit) as usize);
    file.by_ref().take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(page_too_large(index, bytes.len() as u64, limit));
    }
    Ok(bytes)
}

fn page_too_large(index: usize, actual_size: u64, limit: u64) -> SourceError {
    SourceError::Unsupported(format!(
        "Page {} is too large to read safely: {:.1} MB (limit {:.1} MB)",
        index + 1,
        actual_size as f32 / (1024.0 * 1024.0),
        limit as f32 / (1024.0 * 1024.0)
    ))
}

fn zip_book_id(pages: &[ZipPage]) -> String {
    let mut hasher = Hasher::new();
    hasher.update(b"suisuiview:zip-v1\0");
    hasher.update(&(pages.len() as u64).to_le_bytes());
    for page in pages {
        hasher.update(page.name.as_bytes());
        hasher.update(&[0]);
        hasher.update(&page.crc32.to_le_bytes());
        hasher.update(&page.uncompressed_size.to_le_bytes());
        hasher.update(&page.compressed_size.to_le_bytes());
        hasher.update(&[0]);
    }
    format!("zip:{}", hasher.finalize().to_hex())
}

/// Whether an archive entry with this path component is left out.
type HiddenRule = fn(&str) -> bool;

/// The archive sources list entries with the first rule. Only when it leaves
/// no page at all, as for a book inside one ".hack" folder, do they list again
/// with the second.
const HIDDEN_ENTRY_RULES: [HiddenRule; 2] = [should_skip_component, is_archive_metadata];

/// The page name of a ZIP entry, or None to leave the entry out. Names are
/// identity, so only one that would be left out is read again with its split
/// characters joined.
fn zip_page_name(raw: &[u8], flags: u16, hidden: HiddenRule) -> Option<String> {
    let name = zip_name::decode_zip_entry_name(raw, flags);
    normalize_zip_name(&name, hidden).or_else(|| {
        let name = zip_name::decode_joining_split_characters(raw, flags)?;
        normalize_zip_name(&name, hidden)
    })
}

fn normalize_zip_name(name: &str, hidden: HiddenRule) -> Option<String> {
    let normalized = name.replace('\\', "/").trim_start_matches('/').to_owned();
    if normalized.is_empty() || normalized.ends_with('/') {
        return None;
    }

    for component in normalized.split('/') {
        if component.is_empty() || hidden(component) {
            return None;
        }
    }

    Some(normalized)
}

fn normalize_path_text(path: &Path) -> String {
    path.components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

fn should_skip_component(component: &str) -> bool {
    component == "__MACOSX" || component.starts_with('.') || component.starts_with("._")
}

/// macOS archive metadata and relative path steps, which are never pages.
fn is_archive_metadata(component: &str) -> bool {
    matches!(component, "__MACOSX" | "." | "..") || component.starts_with("._")
}

#[cfg(test)]
mod tests;
