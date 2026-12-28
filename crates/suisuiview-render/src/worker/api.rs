use crossbeam_channel::Sender;
use egui::{Color32, ColorImage};
use std::fmt;
use std::sync::{Arc, Weak};
use suisuiview_foundation::formats::{SystemCodec, UnsupportedContent};
use suisuiview_foundation::limits::MAX_DECODE_DIMENSION;
use suisuiview_source::source::{PageId, SharedSource};
use suisuiview_state::state::{CpuScaleFilter, DecoderPreferences, FastPrepareOverrides};

use super::cache::PublishedAppCacheHints;
use super::clamp_target_long_edge;

const WORKER_CACHE_BYTES: usize = 48 * 1024 * 1024;

pub const DEFAULT_TARGET_LONG_EDGE: u32 = 2048;
pub const MIN_TARGET_LONG_EDGE: u32 = 1024;
pub const MAX_TARGET_LONG_EDGE: u32 = 4096;
pub const MAX_ORIGINAL_TARGET_LONG_EDGE: u32 = MAX_DECODE_DIMENSION;
pub const PREVIEW_TARGET_LONG_EDGE: u32 = MIN_TARGET_LONG_EDGE;
pub const FULL_QUALITY_PREFETCH_FORWARD_PAGES: usize = 12;
pub const FULL_QUALITY_PREFETCH_BACKWARD_PAGES: usize = 1;
pub const PREVIEW_PREFETCH_FORWARD_PAGES: usize = 24;
pub const PREVIEW_PREFETCH_BACKWARD_PAGES: usize = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavigationDirection {
    Forward,
    Backward,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PreparedTargetIntent {
    NormalNavigation,
    LargeFitDisplay,
    OriginalInspection,
}

impl PreparedTargetIntent {
    pub fn is_original_inspection(self) -> bool {
        matches!(self, Self::OriginalInspection)
    }

    pub fn keeps_exact_prefetch_lightweight(self) -> bool {
        matches!(self, Self::LargeFitDisplay | Self::OriginalInspection)
    }
}

pub fn preview_prefetch_indices(
    center: usize,
    page_count: usize,
    direction: NavigationDirection,
    visible_pages: usize,
) -> Vec<usize> {
    if page_count == 0 {
        return Vec::new();
    }

    let center = center.min(page_count - 1);
    let mut indices = Vec::with_capacity(
        visible_pages
            .max(1)
            .saturating_add(PREVIEW_PREFETCH_FORWARD_PAGES)
            .saturating_add(PREVIEW_PREFETCH_BACKWARD_PAGES),
    );
    for offset in 0..visible_pages.max(1) {
        if let Some(index) = center.checked_add(offset) {
            push_unique_prefetch_index(&mut indices, index, page_count);
        }
    }

    match direction {
        NavigationDirection::Forward => {
            for offset in 1..=PREVIEW_PREFETCH_FORWARD_PAGES {
                if let Some(index) = center.checked_add(offset) {
                    push_unique_prefetch_index(&mut indices, index, page_count);
                }
            }
            for offset in 1..=PREVIEW_PREFETCH_BACKWARD_PAGES {
                if let Some(index) = center.checked_sub(offset) {
                    push_unique_prefetch_index(&mut indices, index, page_count);
                }
            }
        }
        NavigationDirection::Backward => {
            for offset in 1..=PREVIEW_PREFETCH_FORWARD_PAGES {
                if let Some(index) = center.checked_sub(offset) {
                    push_unique_prefetch_index(&mut indices, index, page_count);
                }
            }
            for offset in 1..=PREVIEW_PREFETCH_BACKWARD_PAGES {
                if let Some(index) = center.checked_add(offset) {
                    push_unique_prefetch_index(&mut indices, index, page_count);
                }
            }
        }
    }
    indices
}

fn push_unique_prefetch_index(indices: &mut Vec<usize>, index: usize, page_count: usize) {
    if index < page_count && !indices.contains(&index) {
        indices.push(index);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodeBackend {
    ImageCrate,
    JpegScaled,
    BmpSampled,
    GifSampled,
    PngSampled,
    PngExactRows,
    ZuneJpeg,
    PngCrate,
    ZunePng,
    ImageWebp,
    LibWebp,
    LibWebpScaled,
    GifCrate,
    BmpFastPath,
    IcoFastPath,
    LibAvifDav1d,
    JxlOxide,
    Resvg,
    Wic,
    ZunePsd,
    ClipPreview,
    CameraRawPreview,
    PdfiumAi,
}

impl DecodeBackend {
    pub fn is_sampled_or_scaled_prepare(self) -> bool {
        matches!(
            self,
            Self::JpegScaled
                | Self::BmpSampled
                | Self::GifSampled
                | Self::PngSampled
                | Self::LibWebpScaled
        )
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::ImageCrate => "image crate",
            Self::JpegScaled => "JPEG scaled",
            Self::BmpSampled => "BMP sampled",
            Self::GifSampled => "GIF sampled",
            Self::PngSampled => "PNG sampled",
            Self::PngExactRows => "PNG exact rows",
            Self::ZuneJpeg => "zune JPEG",
            Self::PngCrate => "png crate",
            Self::ZunePng => "zune PNG",
            Self::ImageWebp => "image-webp",
            Self::LibWebp => "libwebp",
            Self::LibWebpScaled => "libwebp scaled",
            Self::GifCrate => "gif crate",
            Self::BmpFastPath => "BMP fast path",
            Self::IcoFastPath => "ICO fast path",
            Self::LibAvifDav1d => "libavif dav1d",
            Self::JxlOxide => "jxl-oxide",
            Self::Resvg => "resvg",
            Self::Wic => "Windows Imaging Component",
            Self::ZunePsd => "zune PSD",
            Self::ClipPreview => "CLIP preview",
            Self::CameraRawPreview => "RAW preview",
            Self::PdfiumAi => "pdfium AI",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::ImageCrate => "image-crate",
            Self::JpegScaled => "jpeg-scaled",
            Self::BmpSampled => "bmp-sampled",
            Self::GifSampled => "gif-sampled",
            Self::PngSampled => "png-sampled",
            Self::PngExactRows => "png-exact-rows",
            Self::ZuneJpeg => "zune-jpeg",
            Self::PngCrate => "png-crate",
            Self::ZunePng => "zune-png",
            Self::ImageWebp => "image-webp",
            Self::LibWebp => "libwebp",
            Self::LibWebpScaled => "libwebp-scaled",
            Self::GifCrate => "gif-crate",
            Self::BmpFastPath => "bmp-fast",
            Self::IcoFastPath => "ico-fast",
            Self::LibAvifDav1d => "libavif-dav1d",
            Self::JxlOxide => "jxl-oxide",
            Self::Resvg => "resvg",
            Self::Wic => "wic",
            Self::ZunePsd => "zune-psd",
            Self::ClipPreview => "clip-preview",
            Self::CameraRawPreview => "raw-preview",
            Self::PdfiumAi => "pdfium-ai",
        }
    }
}

/// Retained pixel storage for a prepared page. Grayscale content reported as such by the decoder
/// is kept as 1 byte/px (`Luma`) to quarter its RAM footprint; everything else stays RGBA. VRAM
/// always uses RGBA, so consumers expand to RGBA only transiently at the point of use — the cache
/// never stores the expansion. The [`PreparedPage::rgba`] field was replaced with this enum on
/// purpose so the compiler flags every consumer (a missed one would silently upload a
/// wrong-length buffer and paint a blank page rather than crash).
#[derive(Clone)]
pub enum PagePixels {
    Rgba(Arc<Vec<u8>>),
    Luma(Arc<Vec<u8>>),
}

impl PagePixels {
    pub fn is_luma(&self) -> bool {
        matches!(self, PagePixels::Luma(_))
    }

    /// Bytes actually retained in RAM (RGBA: 4/px, Luma: 1/px).
    pub fn byte_len(&self) -> usize {
        match self {
            PagePixels::Rgba(bytes) | PagePixels::Luma(bytes) => bytes.len(),
        }
    }

    pub fn bytes_per_pixel(&self) -> usize {
        match self {
            PagePixels::Rgba(_) => 4,
            PagePixels::Luma(_) => 1,
        }
    }

    pub fn as_slice(&self) -> &[u8] {
        match self {
            PagePixels::Rgba(bytes) | PagePixels::Luma(bytes) => bytes,
        }
    }

    /// Transiently expand to an RGBA byte buffer sized `width*height*4`. For `Luma`, each byte
    /// becomes an opaque gray triplet. The caller owns the result; nothing is cached.
    pub fn to_rgba_vec(&self, width: usize, height: usize) -> Vec<u8> {
        match self {
            PagePixels::Rgba(bytes) => bytes.to_vec(),
            PagePixels::Luma(bytes) => {
                let mut rgba = Vec::with_capacity(width.saturating_mul(height).saturating_mul(4));
                for &gray in bytes.iter() {
                    rgba.extend_from_slice(&[gray, gray, gray, 255]);
                }
                rgba
            }
        }
    }

    /// Build an egui `ColorImage` of the given `size`. Bit-identical to expanding to RGBA and
    /// calling `ColorImage::from_rgba_unmultiplied`, but the luma branch skips the RGBA Vec.
    pub fn to_color_image(&self, size: [usize; 2]) -> ColorImage {
        match self {
            PagePixels::Rgba(bytes) => ColorImage::from_rgba_unmultiplied(size, bytes),
            PagePixels::Luma(bytes) => {
                let pixels = bytes.iter().map(|&gray| Color32::from_gray(gray)).collect();
                ColorImage::new(size, pixels)
            }
        }
    }
}

#[derive(Clone)]
pub struct PreparedPage {
    pub pixels: PagePixels,
    pub original_width: usize,
    pub original_height: usize,
    pub display_width: usize,
    pub display_height: usize,
    pub byte_size: usize,
    pub target_long_edge: u32,
    pub decode_backend: DecodeBackend,
    pub notice: Option<PageNotice>,
    pub is_animated: bool,
}

/// A non-fatal problem met while preparing a page. The app layer shows it in
/// the UI language; the error texts are the decoders' own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PageNotice {
    /// The embedded ICC profile could not be read; the page is treated as sRGB.
    IccProfileUnreadable { error: String },
    /// The embedded ICC profile could not be applied; the page is treated as sRGB.
    IccProfileNotApplied { error: String },
    /// The selected decoder failed and the image crate prepared the page.
    DecoderFallback {
        backend: DecodeBackend,
        reason: String,
    },
}

/// Why a page could not be prepared. The app layer shows it in the UI
/// language. `Detail` keeps a decoder's or page reader's own text; `Display`
/// gives the English text for benchmarks and tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PageError {
    /// Width or height is over the decoder dimension limit.
    DimensionsExceedLimit { width: u32, height: u32 },
    /// The full-size decode would exceed the per-page pixel budget.
    DecodedTooLarge { bytes: usize },
    /// The display-size pixels would exceed the per-page pixel budget.
    PreparedTooLarge { bytes: usize },
    /// A decoder panicked on this page's bytes.
    DecoderPanicked,
    /// The bytes are no image, or too damaged to tell which kind.
    UnknownFormat,
    /// The bytes are a format this build cannot decode.
    Unsupported(UnsupportedContent),
    /// The page needs a Windows codec this PC does not have.
    MissingSystemCodec(SystemCodec),
    /// The selected decoder failed and so did the image-crate fallback.
    /// Boxed so a page error stays as small as the `String` it replaced.
    FallbackFailed(Box<FallbackFailure>),
    /// A decoder's or page reader's own text.
    Detail(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FallbackFailure {
    pub backend: DecodeBackend,
    /// The selected decoder's own text.
    pub reason: String,
    pub fallback: PageError,
}

/// Megabytes with one decimal, as page errors show sizes.
pub fn page_error_megabytes(bytes: usize) -> String {
    format!("{:.1}", bytes as f32 / (1024.0 * 1024.0))
}

impl fmt::Display for PageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DimensionsExceedLimit { width, height } => {
                write!(f, "Image dimensions exceed limit: {width}x{height}")
            }
            Self::DecodedTooLarge { bytes } => write!(
                f,
                "Decoded page is too large: {} MB",
                page_error_megabytes(*bytes)
            ),
            Self::PreparedTooLarge { bytes } => write!(
                f,
                "Prepared page is too large: {} MB",
                page_error_megabytes(*bytes)
            ),
            Self::DecoderPanicked => f.write_str("The image decoder failed on this page"),
            Self::UnknownFormat => f.write_str("The file is damaged or not an image"),
            Self::Unsupported(content) => f.write_str(content.message()),
            Self::MissingSystemCodec(codec) => f.write_str(codec.message()),
            Self::FallbackFailed(failure) => write!(
                f,
                "{} failed: {}; image fallback failed: {}",
                failure.backend.as_str(),
                failure.reason,
                failure.fallback
            ),
            Self::Detail(detail) => f.write_str(detail),
        }
    }
}

impl std::error::Error for PageError {}

/// Decoder helpers keep returning `String`; `?` files their text as `Detail`.
impl From<String> for PageError {
    fn from(detail: String) -> Self {
        Self::Detail(detail)
    }
}

/// Callers that report `String` errors (benchmarks, thumbnails) keep using `?`.
impl From<PageError> for String {
    fn from(error: PageError) -> Self {
        error.to_string()
    }
}

impl PreparedPage {
    pub fn image_size(&self) -> [usize; 2] {
        [self.display_width, self.display_height]
    }

    pub fn color_image(&self) -> ColorImage {
        // Delegates to `PagePixels::to_color_image`; the luma branch builds gray Color32s directly
        // (no intermediate RGBA Vec) and is bit-identical to `from_rgba_unmultiplied` on an
        // expanded [g,g,g,255] buffer.
        self.pixels.to_color_image(self.image_size())
    }

    /// Whether the page is at its own full size because its target was larger,
    /// so that a still larger one decodes to the same pixels. At exactly the
    /// target's size it may have been reduced to it. Drawings are rendered at
    /// the target and call the result their original size.
    fn outgrown_by_target(&self) -> bool {
        self.image_size() == [self.original_width, self.original_height]
            && self.display_width.max(self.display_height) < self.target_long_edge as usize
            && !self.is_animated
            && !matches!(
                self.decode_backend,
                DecodeBackend::Resvg | DecodeBackend::PdfiumAi
            )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DecodeStrategy {
    Auto,
    ImageCrate,
}

impl DecodeStrategy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::ImageCrate => "image-crate",
        }
    }

    pub fn parse_cli(value: &str) -> Option<Self> {
        match value {
            "auto" => Some(Self::Auto),
            "image" | "image-crate" | "baseline" => Some(Self::ImageCrate),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DecodeOptions {
    pub strategy: DecodeStrategy,
    pub decoder_preferences: DecoderPreferences,
    pub fast_sampled_scaled_decode: bool,
    pub fast_prepare_overrides: FastPrepareOverrides,
    pub cpu_upscale_filter: CpuScaleFilter,
    pub cpu_downscale_filter: CpuScaleFilter,
    pub allow_display_upscale: bool,
    pub apply_exif_orientation: bool,
    pub apply_embedded_icc: bool,
    pub auto_crop_margins: bool,
}

impl Default for DecodeOptions {
    fn default() -> Self {
        Self {
            strategy: DecodeStrategy::Auto,
            decoder_preferences: DecoderPreferences::default(),
            fast_sampled_scaled_decode: true,
            fast_prepare_overrides: FastPrepareOverrides::default(),
            cpu_upscale_filter: CpuScaleFilter::CatmullRom,
            cpu_downscale_filter: CpuScaleFilter::Hamming,
            allow_display_upscale: false,
            apply_exif_orientation: false,
            apply_embedded_icc: false,
            auto_crop_margins: false,
        }
    }
}

impl DecodeOptions {
    pub fn cache_token(self) -> String {
        format!(
            "{}-{}-fastprep-{:02x}-down-{}-{}{}{}{}",
            self.strategy.as_str(),
            self.decoder_preferences.cache_token(),
            self.fast_prepare_overrides
                .enabled_mask(self.fast_sampled_scaled_decode),
            self.cpu_downscale_filter.token(),
            if self.allow_display_upscale {
                self.cpu_upscale_filter.token()
            } else {
                "no-upscale"
            },
            if self.apply_exif_orientation {
                "-exif"
            } else {
                ""
            },
            if self.apply_embedded_icc { "-icc" } else { "" },
            if self.auto_crop_margins { "-crop" } else { "" }
        )
    }

    pub fn scale_filter_for(
        self,
        source_width: u32,
        source_height: u32,
        target_width: u32,
        target_height: u32,
    ) -> CpuScaleFilter {
        if target_width > source_width || target_height > source_height {
            self.cpu_upscale_filter
        } else {
            self.cpu_downscale_filter
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CachedPageKey {
    pub page_id: PageId,
    pub target_long_edge: u32,
    pub decode: DecodeOptions,
}

impl CachedPageKey {
    pub fn new(page_id: PageId, target_long_edge: u32, decode: DecodeOptions) -> Self {
        Self {
            page_id,
            target_long_edge: clamp_target_long_edge(target_long_edge),
            decode,
        }
    }

    pub(in crate::worker) fn covers(
        self,
        page_id: PageId,
        target_long_edge: u32,
        decode: DecodeOptions,
    ) -> bool {
        let requested_target = clamp_target_long_edge(target_long_edge);
        if requested_target <= MAX_TARGET_LONG_EDGE && self.target_long_edge > MAX_TARGET_LONG_EDGE
        {
            return false;
        }
        self.page_id == page_id
            && self.decode == decode
            && self.target_long_edge >= requested_target
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerOptions {
    pub decode: DecodeOptions,
    pub target_intent: PreparedTargetIntent,
    pub prefetch_enabled: bool,
    /// How many pages ahead to decode in full, at most
    /// [`FULL_QUALITY_PREFETCH_FORWARD_PAGES`]. The app lowers it for large
    /// pages: what its cache cannot keep would be decoded again every turn.
    pub prefetch_forward_pages: usize,
    pub progressive_preview_enabled: bool,
    pub cache_bytes: usize,
    pub app_cached_pages: Vec<CachedPageRef>,
}

/// A cache observation that expires with its last real owner. This does not pin
/// pixels or assume that an earlier app snapshot still retains an evicted page.
#[derive(Clone)]
pub struct CachedPageRef {
    pub key: CachedPageKey,
    page: Weak<PreparedPage>,
}

impl CachedPageRef {
    pub fn new(key: CachedPageKey, page: &Arc<PreparedPage>) -> Self {
        Self {
            key,
            page: Arc::downgrade(page),
        }
    }

    pub(super) fn covers(&self, page_id: PageId, target: u32, decode: DecodeOptions) -> bool {
        self.key.covers(page_id, target, decode) && self.page.strong_count() != 0
    }

    /// The page itself, if something still owns exactly this key's pixels.
    pub(super) fn owned_page(&self, key: CachedPageKey) -> Option<Arc<PreparedPage>> {
        (self.key == key).then(|| self.page.upgrade()).flatten()
    }

    pub(super) fn is_alive(&self) -> bool {
        self.page.strong_count() != 0
    }
}

impl std::fmt::Debug for CachedPageRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CachedPageRef")
            .field("key", &self.key)
            .field("alive", &self.is_alive())
            .finish()
    }
}

impl PartialEq for CachedPageRef {
    fn eq(&self, other: &Self) -> bool {
        self.key == other.key && self.page.ptr_eq(&other.page)
    }
}

impl Eq for CachedPageRef {}

impl Default for WorkerOptions {
    fn default() -> Self {
        Self {
            decode: DecodeOptions::default(),
            target_intent: PreparedTargetIntent::NormalNavigation,
            prefetch_enabled: true,
            prefetch_forward_pages: FULL_QUALITY_PREFETCH_FORWARD_PAGES,
            progressive_preview_enabled: true,
            cache_bytes: WORKER_CACHE_BYTES,
            app_cached_pages: Vec::new(),
        }
    }
}

impl WorkerOptions {
    pub(in crate::worker) fn normalized(self) -> Self {
        Self {
            cache_bytes: self.cache_bytes.max(8 * 1024 * 1024),
            ..self
        }
    }

    pub(in crate::worker) fn app_cache_covers(
        &self,
        page_id: PageId,
        target_long_edge: u32,
    ) -> bool {
        self.app_cached_pages
            .iter()
            .any(|cached| cached.covers(page_id, target_long_edge, self.decode))
    }

    /// The app's own copy of a page that a larger target would not change, as
    /// the answer for that target. It shares the pixels.
    pub(in crate::worker) fn app_native_page(
        &self,
        published: &PublishedAppCacheHints,
        page_id: PageId,
        target_long_edge: u32,
    ) -> Option<Arc<PreparedPage>> {
        if target_long_edge > MAX_TARGET_LONG_EDGE || self.decode.allow_display_upscale {
            return None;
        }
        // Already sent for this target and on its way to the app.
        if published
            .iter()
            .any(|sent| sent.covers(page_id, target_long_edge, self.decode))
        {
            return None;
        }
        self.app_cached_pages
            .iter()
            .chain(published)
            .filter(|cached| {
                cached.key.page_id == page_id
                    && cached.key.decode == self.decode
                    && cached.key.target_long_edge < target_long_edge
            })
            .filter_map(|cached| cached.page.upgrade())
            .find(|page| page.outgrown_by_target())
            .map(|page| {
                Arc::new(PreparedPage {
                    target_long_edge,
                    ..(*page).clone()
                })
            })
    }
}

pub enum WorkerEvent {
    PageReady {
        book_id: String,
        source_instance_id: u64,
        page_id: PageId,
        decode: DecodeOptions,
        page: Arc<PreparedPage>,
    },
    PageFailed {
        book_id: String,
        source_instance_id: u64,
        page_id: PageId,
        target_long_edge: u32,
        decode: DecodeOptions,
        error: PageError,
    },
}

pub(in crate::worker) enum WorkerCommand {
    LoadBook {
        source: SharedSource,
        center: usize,
        direction: NavigationDirection,
        target_long_edge: u32,
        visible_pages: usize,
        options: WorkerOptions,
    },
    SetPage {
        center: usize,
        direction: NavigationDirection,
        target_long_edge: u32,
        visible_pages: usize,
        options: WorkerOptions,
    },
    ClearBook {
        ack: Sender<()>,
    },
    Shutdown,
}
