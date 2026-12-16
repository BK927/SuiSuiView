use std::path::Path;
use std::sync::{Arc, Once, OnceLock, RwLock};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormatPolicy {
    BuiltIn,
    ExperimentalBuiltIn,
    SystemCodecOnly,
    RestrictedReadOnly,
    Blocked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormatKind {
    Image,
    Book,
}

#[derive(Debug, Clone, Copy)]
pub struct FormatDescriptor {
    pub name: &'static str,
    pub extensions: &'static [&'static str],
    pub kind: FormatKind,
    pub policy: FormatPolicy,
    pub current_decode: bool,
    pub note: &'static str,
}

impl FormatDescriptor {
    pub fn is_image_page(self) -> bool {
        self.kind == FormatKind::Image
            && self.current_decode
            && matches!(
                self.policy,
                FormatPolicy::BuiltIn
                    | FormatPolicy::ExperimentalBuiltIn
                    | FormatPolicy::SystemCodecOnly
            )
    }
}

/// Whether this build decodes the system-codec formats (HEIC/HEIF, JPEG XR,
/// camera RAW) through Windows Imaging Component (`format-wic`), and AVIF too
/// unless `native-avif` decodes it. Nothing is bundled: whether the user's
/// Windows has the codec shows only when a page decodes.
pub const WIC_DECODE: bool = cfg!(all(windows, feature = "format-wic"));

/// Lists the file extensions (lowercase, with the dot) of the Windows image
/// decoders installed on this PC. WIC lives in suisuiview-render, out of this
/// crate's reach, so the app registers the probe at startup.
pub type SystemCodecProbe = fn() -> Vec<String>;

static SYSTEM_CODEC_PROBE: OnceLock<SystemCodecProbe> = OnceLock::new();
static INSTALLED_SYSTEM_CODECS: RwLock<Option<Arc<[String]>>> = RwLock::new(None);
const PREVIEW_MISSING_CODEC_ENV: &str = "SUISUIVIEW_PREVIEW_MISSING_CODEC";

/// Sets the probe for this process; later calls are ignored.
pub fn register_system_codec_probe(probe: SystemCodecProbe) {
    let _ = SYSTEM_CODEC_PROBE.set(probe);
}

fn filter_preview_missing_codecs(mut extensions: Vec<String>) -> Arc<[String]> {
    let masked = [
        SystemCodec::Heif,
        SystemCodec::Avif,
        SystemCodec::CameraRaw,
        SystemCodec::JpegXr,
    ]
    .into_iter()
    .filter(|codec| preview_missing_system_codec(*codec))
    .collect::<Vec<_>>();
    if !masked.is_empty() {
        extensions.retain(|ext| {
            !masked
                .iter()
                .any(|codec| codec.matches_extension(ext))
        });
    }
    Arc::from(extensions)
}

/// The installed Windows image decoders' extensions, cached after the first
/// probe. The probe reads the registry, and the first call waits for it, so
/// start it with `start_system_codec_probe` before the UI thread needs it.
/// Empty while no probe is registered.
pub fn installed_system_codecs() -> Arc<[String]> {
    if let Some(cached) = probed_system_codecs() {
        return cached;
    }
    refresh_system_codecs()
}

/// Re-runs the registered Windows codec probe and updates the cached list so
/// extensions installed while SuiSuiView is open are detected without restart.
pub fn refresh_system_codecs() -> Arc<[String]> {
    let Some(probe) = SYSTEM_CODEC_PROBE.get() else {
        return Arc::from(Vec::new());
    };
    let probed = filter_preview_missing_codecs(probe());
    if let Ok(mut guard) = INSTALLED_SYSTEM_CODECS.write() {
        *guard = Some(probed.clone());
    }
    probed
}

/// `installed_system_codecs` once the probe has finished; never waits.
pub fn probed_system_codecs() -> Option<Arc<[String]>> {
    INSTALLED_SYSTEM_CODECS
        .read()
        .ok()
        .and_then(|guard| guard.clone())
}

/// Runs the probe on a background thread unless it already started.
pub fn start_system_codec_probe() {
    static STARTED: Once = Once::new();
    if probed_system_codecs().is_some() || SYSTEM_CODEC_PROBE.get().is_none() {
        return;
    }
    STARTED.call_once(|| {
        // If the thread cannot start, the first caller probes instead.
        let _ = std::thread::Builder::new()
            .name("suisuiview-codec-probe".to_owned())
            .spawn(|| {
                installed_system_codecs();
            });
    });
}

/// Whether the opt-in `SUISUIVIEW_PREVIEW_MISSING_CODEC` variable asks to
/// simulate `codec` being absent on this PC (for UI/UX testing; values:
/// comma-separated `heif`, `avif`, `raw`, `jxr`, or `all`).
pub fn preview_missing_system_codec(codec: SystemCodec) -> bool {
    let Ok(raw) = std::env::var(PREVIEW_MISSING_CODEC_ENV) else {
        return false;
    };
    preview_missing_matches_spec(&raw, codec)
}

fn preview_missing_matches_spec(spec: &str, codec: SystemCodec) -> bool {
    spec.split([',', ';', ' ']).any(|token| {
        let token = token.trim().to_ascii_lowercase();
        match token.as_str() {
            "" => false,
            "all" | "*" => codec != SystemCodec::Hevc,
            "heif" | "heic" => codec == SystemCodec::Heif,
            "hevc" => codec == SystemCodec::Hevc,
            "avif" => codec == SystemCodec::Avif,
            "raw" | "dng" | "camera_raw" => codec == SystemCodec::CameraRaw,
            "jxr" | "jpegxr" | "jpeg_xr" => codec == SystemCodec::JpegXr,
            _ => false,
        }
    })
}

/// Whether this PC has a Windows codec for `extension` (with or without the
/// dot). May wait for the probe; see `installed_system_codecs`.
pub fn has_system_codec(extension: &str) -> bool {
    let installed = installed_system_codecs();
    lists_extension(&installed, extension)
}

fn lists_extension(installed: &[String], extension: &str) -> bool {
    let extension = extension.trim_start_matches('.');
    installed.iter().any(|candidate| {
        candidate
            .strip_prefix('.')
            .is_some_and(|candidate| candidate.eq_ignore_ascii_case(extension))
    })
}

pub const FORMAT_DESCRIPTORS: &[FormatDescriptor] = &[
    FormatDescriptor {
        name: "JPEG",
        extensions: &["jpg", "jpeg", "jpe", "jfif"],
        kind: FormatKind::Image,
        policy: FormatPolicy::BuiltIn,
        current_decode: true,
        note: "hot-path built-in decode; scaled JPEG fast path is benchmark-gated",
    },
    FormatDescriptor {
        name: "PNG / APNG",
        extensions: &["png", "apng"],
        kind: FormatKind::Image,
        policy: FormatPolicy::BuiltIn,
        current_decode: true,
        note: "built-in decode; large static PNG sampling remains benchmark-gated",
    },
    FormatDescriptor {
        name: "GIF",
        extensions: &["gif"],
        kind: FormatKind::Image,
        policy: FormatPolicy::BuiltIn,
        current_decode: true,
        note: "built-in decode; static large first-frame sampling remains benchmark-gated",
    },
    FormatDescriptor {
        name: "WebP",
        extensions: &["webp"],
        kind: FormatKind::Image,
        policy: FormatPolicy::BuiltIn,
        current_decode: true,
        note: "built-in decode with optional native-webp libwebp backend",
    },
    FormatDescriptor {
        name: "BMP",
        extensions: &["bmp", "dib"],
        kind: FormatKind::Image,
        policy: FormatPolicy::BuiltIn,
        current_decode: true,
        note: "built-in decode with direct uncompressed BMP fast path",
    },
    FormatDescriptor {
        name: "TIFF",
        extensions: &["tif", "tiff"],
        kind: FormatKind::Image,
        policy: FormatPolicy::BuiltIn,
        current_decode: true,
        note: "built-in decode through image crate",
    },
    FormatDescriptor {
        name: "TGA",
        extensions: &["tga"],
        kind: FormatKind::Image,
        policy: FormatPolicy::BuiltIn,
        current_decode: true,
        note: "built-in decode through image crate",
    },
    FormatDescriptor {
        name: "PNM / PBM / PGM / PPM",
        extensions: &["pnm", "pbm", "pgm", "ppm"],
        kind: FormatKind::Image,
        policy: FormatPolicy::BuiltIn,
        current_decode: true,
        note: "built-in decode through image crate",
    },
    FormatDescriptor {
        name: "ICO",
        extensions: &["ico"],
        kind: FormatKind::Image,
        policy: FormatPolicy::BuiltIn,
        current_decode: true,
        note: "built-in decode through image crate; direct ICO picker is available as fallback candidate",
    },
    FormatDescriptor {
        name: "QOI",
        extensions: &["qoi"],
        kind: FormatKind::Image,
        policy: FormatPolicy::BuiltIn,
        current_decode: true,
        note: "built-in decode through image crate",
    },
    FormatDescriptor {
        name: "DDS",
        extensions: &["dds"],
        kind: FormatKind::Image,
        policy: FormatPolicy::ExperimentalBuiltIn,
        current_decode: true,
        note: "built-in decode through image crate; texture variants remain compatibility-gated",
    },
    FormatDescriptor {
        name: "OpenEXR",
        extensions: &["exr"],
        kind: FormatKind::Image,
        policy: FormatPolicy::ExperimentalBuiltIn,
        current_decode: true,
        note: "built-in decode through image crate; high-bit-depth memory limits apply",
    },
    FormatDescriptor {
        name: "Radiance HDR / RGBE",
        extensions: &["hdr", "rgbe"],
        kind: FormatKind::Image,
        policy: FormatPolicy::ExperimentalBuiltIn,
        current_decode: true,
        note: "built-in decode through image crate; HDR output accuracy is not claimed",
    },
    FormatDescriptor {
        name: "AVIF / Animated AVIF",
        extensions: &["avif"],
        kind: FormatKind::Image,
        policy: FormatPolicy::ExperimentalBuiltIn,
        current_decode: cfg!(feature = "native-avif") || WIC_DECODE,
        note: "native-avif uses libavif/dav1d; default Windows builds use the user's WIC AV1 Video Extension without bundling a decoder",
    },
    FormatDescriptor {
        name: "Photoshop PSD",
        extensions: &["psd"],
        kind: FormatKind::Image,
        policy: FormatPolicy::BuiltIn,
        current_decode: true,
        note: "view-only composite/base image preview through zune-psd; layers and effects are not rendered",
    },
    FormatDescriptor {
        name: "Adobe Illustrator AI",
        extensions: &["ai"],
        kind: FormatKind::Image,
        policy: FormatPolicy::ExperimentalBuiltIn,
        current_decode: cfg!(feature = "native-ai"),
        note: "PDF-compatible AI first-page preview through bundled app-local PDFium",
    },
    FormatDescriptor {
        name: "JPEG XL",
        extensions: &["jxl"],
        kind: FormatKind::Image,
        policy: FormatPolicy::ExperimentalBuiltIn,
        current_decode: cfg!(feature = "format-jxl"),
        note: "pure-Rust jxl-oxide decode (format-jxl); first frame of animations, HDR tone-mapped to SDR",
    },
    FormatDescriptor {
        name: "SVG",
        extensions: &["svg", "svgz"],
        kind: FormatKind::Image,
        policy: FormatPolicy::ExperimentalBuiltIn,
        current_decode: cfg!(feature = "format-svg"),
        note: "static resvg/usvg rendering at display size (format-svg); no scripts, animation or external resources",
    },
    FormatDescriptor {
        name: "HEIC / HEIF",
        extensions: &["heic", "heif", "hif"],
        kind: FormatKind::Image,
        policy: FormatPolicy::SystemCodecOnly,
        current_decode: WIC_DECODE,
        note: "Windows WIC with the user's HEIF/HEVC Store extensions; no bundled HEVC decoder",
    },
    FormatDescriptor {
        name: "JPEG XR",
        extensions: &["jxr", "wdp", "hdp"],
        kind: FormatKind::Image,
        policy: FormatPolicy::SystemCodecOnly,
        current_decode: WIC_DECODE,
        note: "Windows WIC JPEG XR codec, part of Windows",
    },
    FormatDescriptor {
        name: "RAW / DNG",
        extensions: &[
            "dng", "cr2", "cr3", "crw", "nef", "nrw", "orf", "rw2", "pef", "sr2", "arw", "raf",
            "raw",
        ],
        kind: FormatKind::Image,
        policy: FormatPolicy::SystemCodecOnly,
        current_decode: WIC_DECODE,
        note: "Windows WIC with the user's Raw Image Extension, falling back to the embedded JPEG preview; LibRaw is not bundled",
    },
    FormatDescriptor {
        name: "RAR / CBR",
        extensions: &["rar", "cbr"],
        kind: FormatKind::Book,
        policy: FormatPolicy::RestrictedReadOnly,
        current_decode: cfg!(feature = "format-rar"),
        note: "read-only books through libarchive in a separate worker process (format-rar); RAR creation is forbidden",
    },
    FormatDescriptor {
        name: "BPG",
        extensions: &["bpg"],
        kind: FormatKind::Image,
        policy: FormatPolicy::Blocked,
        current_decode: false,
        note: "blocked because BPG is HEVC-based",
    },
    FormatDescriptor {
        name: "Clip Studio Paint CLIP",
        extensions: &["clip"],
        kind: FormatKind::Image,
        policy: FormatPolicy::BuiltIn,
        current_decode: true,
        note: "view-only flattened preview embedded in .clip files; layers and vector data are not rendered",
    },
];

/// What the Open dialog offers. PDF books and AI pages need PDFium, which only
/// `format-pdf` and `native-ai` builds load.
pub const OPENABLE_FILE_EXTENSIONS: &[&str] = &[
    "zip",
    "cbz",
    "7z",
    "cb7",
    "rar",
    "cbr",
    #[cfg(feature = "format-pdf")]
    "pdf",
    "jpg",
    "jpeg",
    "jpe",
    "jfif",
    "png",
    "apng",
    "webp",
    "bmp",
    "dib",
    "gif",
    "tif",
    "tiff",
    "tga",
    "pnm",
    "pbm",
    "pgm",
    "ppm",
    "ico",
    "qoi",
    "dds",
    "exr",
    "hdr",
    "rgbe",
    "avif",
    "psd",
    "clip",
    #[cfg(feature = "native-ai")]
    "ai",
    "jxl",
    "svg",
    "svgz",
    "heic",
    "heif",
    "hif",
    "jxr",
    "wdp",
    "hdp",
    "dng",
    "cr2",
    "cr3",
    "crw",
    "nef",
    "nrw",
    "orf",
    "rw2",
    "pef",
    "sr2",
    "arw",
    "raf",
    "raw",
];

/// Archive containers the core opens itself (`source.rs`). They are not in
/// `FORMAT_DESCRIPTORS`, which describes page formats.
#[cfg(feature = "format-7z")]
pub const BUILT_IN_ARCHIVE_EXTENSIONS: &[&str] = &["zip", "cbz", "7z", "cb7"];
#[cfg(not(feature = "format-7z"))]
pub const BUILT_IN_ARCHIVE_EXTENSIONS: &[&str] = &["zip", "cbz"];

/// Whether the extension names an archive/document book the core opens itself:
/// ZIP/CBZ, 7Z/CB7 (`format-7z`), RAR/CBR (`format-rar`), and PDF (`format-pdf`).
pub fn is_built_in_archive_extension(extension: &str) -> bool {
    let extension = extension.trim_start_matches('.');
    BUILT_IN_ARCHIVE_EXTENSIONS
        .iter()
        .any(|candidate| candidate.eq_ignore_ascii_case(extension))
        || is_rar_book_extension(extension)
        || is_pdf_book_extension(extension)
}

/// `.pdf` in builds that enable app-local PDFium book reading (`format-pdf`).
pub fn is_pdf_book_extension(extension: &str) -> bool {
    cfg!(feature = "format-pdf") && extension.trim_start_matches('.').eq_ignore_ascii_case("pdf")
}

/// Whether a plugin may claim `extension` as a file-backed book source.
/// Plugins provide book sources only; decoding images stays with the built-in
/// decoders and the user's Windows codecs (owner decision, 2026-12-16). Every
/// image format SuiSuiView knows is unclaimable whatever its policy, as is
/// every archive book this build opens itself. Book containers this build
/// cannot read (for example RAR/CBR without `format-rar`) stay claimable.
pub fn plugin_may_claim_extension(extension: &str) -> bool {
    let extension = extension.trim_start_matches('.');
    if is_built_in_archive_extension(extension) {
        return false;
    }
    !descriptor_for_extension(extension)
        .is_some_and(|descriptor| descriptor.kind == FormatKind::Image)
}

/// `.rar`/`.cbr` in builds that read them (`format-rar`). They open as
/// books like ZIP/CBZ, read-only, through the archive worker.
pub fn is_rar_book_extension(extension: &str) -> bool {
    descriptor_for_extension(extension).is_some_and(|descriptor| {
        descriptor.kind == FormatKind::Book
            && descriptor.current_decode
            && descriptor.extensions.contains(&"rar")
    })
}

pub fn descriptor_for_extension(extension: &str) -> Option<&'static FormatDescriptor> {
    let extension = extension.trim_start_matches('.');
    FORMAT_DESCRIPTORS.iter().find(|descriptor| {
        descriptor
            .extensions
            .iter()
            .any(|candidate| candidate.eq_ignore_ascii_case(extension))
    })
}

pub fn is_image_page_name(name: &str) -> bool {
    Path::new(name)
        .extension()
        .and_then(|extension| extension.to_str())
        .and_then(descriptor_for_extension)
        .is_some_and(|descriptor| descriptor.is_image_page())
}

/// Why a recognized format cannot be opened in this build. The app layer
/// turns it into a localized message; core errors use
/// `unsupported_message_for_extension`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnsupportedFormat {
    SystemCodecOnly,
    RestrictedReadOnly,
    Blocked,
    NoValidatedDecoder,
}

pub fn unsupported_format_for_extension(
    extension: &str,
) -> Option<(&'static FormatDescriptor, UnsupportedFormat)> {
    let descriptor = descriptor_for_extension(extension)?;
    let reason = match descriptor.policy {
        FormatPolicy::SystemCodecOnly if !descriptor.current_decode => {
            UnsupportedFormat::SystemCodecOnly
        }
        FormatPolicy::RestrictedReadOnly if !descriptor.current_decode => {
            UnsupportedFormat::RestrictedReadOnly
        }
        FormatPolicy::Blocked => UnsupportedFormat::Blocked,
        FormatPolicy::ExperimentalBuiltIn if !descriptor.current_decode => {
            UnsupportedFormat::NoValidatedDecoder
        }
        FormatPolicy::BuiltIn
        | FormatPolicy::ExperimentalBuiltIn
        | FormatPolicy::SystemCodecOnly
        | FormatPolicy::RestrictedReadOnly => return None,
    };
    Some((descriptor, reason))
}

pub fn unsupported_message_for_extension(extension: &str) -> Option<String> {
    let (descriptor, reason) = unsupported_format_for_extension(extension)?;
    Some(match reason {
        UnsupportedFormat::SystemCodecOnly => format!(
            "{} requires an installed system codec; SuiSuiView does not bundle this decoder.",
            descriptor.name
        ),
        UnsupportedFormat::RestrictedReadOnly => format!(
            "{} is restricted to read-only support and needs a licensed archive backend before it can be opened.",
            descriptor.name
        ),
        UnsupportedFormat::Blocked => format!(
            "{} is blocked for commercial distribution safety: {}.",
            descriptor.name, descriptor.note
        ),
        UnsupportedFormat::NoValidatedDecoder => format!(
            "{} is an experimental candidate, but no validated decoder is enabled in this build.",
            descriptor.name
        ),
    })
}

/// Page content recognized by its bytes that this build cannot decode. The
/// app layer turns it into a localized message; `message` is the English
/// text for logs and tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnsupportedContent {
    Heif,
    Bpg,
    PostScript,
}

impl UnsupportedContent {
    pub fn message(self) -> &'static str {
        match self {
            Self::Heif => "HEIC/HEIF requires an installed system HEIF/HEVC codec; SuiSuiView does not bundle an HEVC decoder.",
            Self::Bpg => "BPG is blocked because it is HEVC-based.",
            Self::PostScript => "AI/PostScript content requires saving the file with PDF-compatible content before SuiSuiView can preview it.",
        }
    }
}

/// An official Microsoft Store codec extension that Windows WIC uses to
/// decode a `SystemCodec` format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StoreExtension {
    pub product_id: &'static str,
    pub label_key: &'static str,
}

/// A Windows codec a page needs and this PC lacks. The app layer turns it
/// into a localized message; `message` is the English text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SystemCodec {
    Heif,
    Hevc,
    Avif,
    JpegXr,
    CameraRaw,
}

impl SystemCodec {
    pub const ALL: [Self; 4] = [Self::Heif, Self::Avif, Self::CameraRaw, Self::JpegXr];

    pub fn title(self) -> &'static str {
        match self {
            Self::Heif => "HEIC / HEIF",
            Self::Hevc => "HEIC / HEVC",
            Self::Avif => "AVIF",
            Self::CameraRaw => "RAW / DNG",
            Self::JpegXr => "JPEG XR",
        }
    }

    pub fn extensions(self) -> &'static [&'static str] {
        match self {
            Self::Heif | Self::Hevc => &["heic", "heif", "hif"],
            Self::Avif => &["avif"],
            Self::CameraRaw => &[
                "dng", "cr2", "cr3", "crw", "nef", "nrw", "orf", "rw2", "pef", "sr2", "arw", "raf",
                "raw",
            ],
            Self::JpegXr => &["jxr", "wdp", "hdp"],
        }
    }

    pub fn matches_extension(self, extension: &str) -> bool {
        let extension = extension.trim_start_matches('.');
        self.extensions()
            .iter()
            .any(|candidate| candidate.eq_ignore_ascii_case(extension))
    }

    pub fn is_installed_in(self, installed: &[String]) -> bool {
        self.extensions()
            .iter()
            .any(|ext| lists_extension(installed, ext))
    }

    pub fn store_extensions(self) -> &'static [StoreExtension] {
        match self {
            Self::Heif => &[
                StoreExtension {
                    product_id: "9PMMSR1CGPWG",
                    label_key: "codec.store.heif",
                },
                StoreExtension {
                    product_id: "9NMZLZ57R3T7",
                    label_key: "codec.store.hevc",
                },
            ],
            Self::Hevc => &[StoreExtension {
                product_id: "9NMZLZ57R3T7",
                label_key: "codec.store.hevc",
            }],
            Self::Avif => &[StoreExtension {
                product_id: "9MVZQVXJBQ9V",
                label_key: "codec.store.avif",
            }],
            Self::CameraRaw => &[StoreExtension {
                product_id: "9NCTDW2W1BH8",
                label_key: "codec.store.raw",
            }],
            Self::JpegXr => &[],
        }
    }

    pub fn message(self) -> &'static str {
        match self {
            Self::Heif => "This HEIC/HEIF page needs Windows codecs that are not installed. Due to HEVC patent licensing, SuiSuiView does not bundle an HEVC decoder; installing \"HEIF Image Extensions\" and \"HEVC Video Extensions\" from the Microsoft Store enables HEIC across File Explorer and other apps too.",
            Self::Hevc => "HEIF Image Extensions is installed, but HEVC Video Extensions is missing. Due to HEVC patent licensing, SuiSuiView does not bundle an HEVC decoder; installing \"HEVC Video Extensions\" from the Microsoft Store enables HEIC across File Explorer and other apps too.",
            Self::Avif => "This AVIF page needs a Windows codec that is not installed: get \"AV1 Video Extension\" from the Microsoft Store.",
            Self::JpegXr => "This JPEG XR page needs the Windows JPEG XR codec, which is missing or turned off on this PC.",
            Self::CameraRaw => "This camera RAW page needs a Windows codec that is not installed: get \"Raw Image Extension\" from the Microsoft Store.",
        }
    }
}

pub fn unsupported_content_for_bytes(bytes: &[u8]) -> Option<UnsupportedContent> {
    // With WIC, HEIF goes to the user's Windows codec instead.
    if !WIC_DECODE && is_heif_container(bytes) {
        return Some(UnsupportedContent::Heif);
    }
    if bytes.starts_with(b"BPG") {
        return Some(UnsupportedContent::Bpg);
    }
    if bytes.starts_with(b"%!PS-Adobe") {
        return Some(UnsupportedContent::PostScript);
    }
    None
}

pub(crate) fn is_heif_container(bytes: &[u8]) -> bool {
    if bytes.len() < 12 || &bytes[4..8] != b"ftyp" {
        return false;
    }
    let brands = &bytes[8..bytes.len().min(32)];
    if brands
        .chunks(4)
        .any(|brand| matches!(brand, b"avif" | b"avis"))
    {
        return false;
    }
    brands.chunks(4).any(|brand| {
        matches!(
            brand,
            b"heic" | b"heix" | b"hevc" | b"heim" | b"heis" | b"mif1" | b"msf1"
        )
    })
}

#[cfg(test)]
mod tests {
    use super::{
        descriptor_for_extension, is_image_page_name, unsupported_content_for_bytes,
        unsupported_message_for_extension, FormatKind, FormatPolicy, UnsupportedContent,
        WIC_DECODE,
    };

    #[test]
    fn classifies_builtin_and_system_formats() {
        assert_eq!(
            descriptor_for_extension("jpg").map(|format| format.policy),
            Some(FormatPolicy::BuiltIn)
        );
        assert_eq!(
            descriptor_for_extension("exr").map(|format| format.policy),
            Some(FormatPolicy::ExperimentalBuiltIn)
        );
        assert_eq!(
            descriptor_for_extension("heic").map(|format| format.policy),
            Some(FormatPolicy::SystemCodecOnly)
        );
        assert_eq!(
            descriptor_for_extension("rar").map(|format| format.policy),
            Some(FormatPolicy::RestrictedReadOnly)
        );
        assert_eq!(
            descriptor_for_extension("heic").map(|format| format.kind),
            Some(FormatKind::Image)
        );
        assert_eq!(
            descriptor_for_extension("rar").map(|format| format.kind),
            Some(FormatKind::Book)
        );
        assert_eq!(
            descriptor_for_extension("bpg").map(|format| format.policy),
            Some(FormatPolicy::Blocked)
        );
        assert_eq!(
            descriptor_for_extension("psd").map(|format| format.policy),
            Some(FormatPolicy::BuiltIn)
        );
        assert_eq!(
            descriptor_for_extension("clip").map(|format| format.policy),
            Some(FormatPolicy::BuiltIn)
        );
        assert_eq!(
            descriptor_for_extension("ai").map(|format| format.policy),
            Some(FormatPolicy::ExperimentalBuiltIn)
        );
    }

    #[test]
    fn image_page_names_include_system_codec_placeholders() {
        assert!(is_image_page_name("page-001.tiff"));
        assert!(is_image_page_name("texture.dds"));
        assert!(is_image_page_name("plate.exr"));
        assert!(is_image_page_name("preview.psd"));
        assert!(is_image_page_name("illustration.clip"));
        assert_eq!(is_image_page_name("iphone.heic"), WIC_DECODE);
        assert_eq!(is_image_page_name("photo.nef"), WIC_DECODE);
        assert_eq!(is_image_page_name("scan.jxr"), WIC_DECODE);
        assert_eq!(
            unsupported_message_for_extension("heic").is_none(),
            WIC_DECODE
        );
        assert_eq!(
            is_image_page_name("candidate.avif"),
            cfg!(feature = "native-avif") || WIC_DECODE
        );
        assert_eq!(
            is_image_page_name("candidate.ai"),
            cfg!(feature = "native-ai")
        );
        assert!(!is_image_page_name("document.pdf"));
        assert_eq!(
            is_image_page_name("photo.jxl"),
            cfg!(feature = "format-jxl")
        );
        assert_eq!(
            is_image_page_name("drawing.svg"),
            cfg!(feature = "format-svg")
        );
        assert_eq!(
            is_image_page_name("drawing.svgz"),
            cfg!(feature = "format-svg")
        );
        assert!(!is_image_page_name("book.cbr"));
        assert!(!is_image_page_name("unsafe.bpg"));
    }

    #[test]
    fn system_codec_lookups_match_extensions_without_case_or_dot() {
        let installed = [".heic".to_owned(), ".jxr".to_owned()];
        assert!(super::lists_extension(&installed, "HEIC"));
        assert!(super::lists_extension(&installed, ".jxr"));
        assert!(!super::lists_extension(&installed, "nef"));
        assert!(!super::lists_extension(&installed, "he"));
    }

    #[test]
    fn plugins_may_claim_only_book_sources_suisuiview_does_not_open() {
        use super::plugin_may_claim_extension;

        for extension in [
            "jpg", "png", "avif", "heic", "HIF", ".jxr", "nef", "dng", "bpg", "jxl", "svg", "ai",
            "psd", "clip",
        ] {
            assert!(!plugin_may_claim_extension(extension), "{extension}");
        }
        for extension in ["zip", "cbz", ".ZIP", "CBZ"] {
            assert!(!plugin_may_claim_extension(extension), "{extension}");
        }
        for extension in ["7z", "cb7"] {
            assert_eq!(
                plugin_may_claim_extension(extension),
                !cfg!(feature = "format-7z"),
                "{extension}"
            );
        }
        for extension in ["rar", "cbr", ".RAR"] {
            assert_eq!(
                plugin_may_claim_extension(extension),
                !cfg!(feature = "format-rar"),
                "{extension}"
            );
        }
        assert_eq!(
            plugin_may_claim_extension("pdf"),
            !cfg!(feature = "format-pdf")
        );
        for extension in ["ace", "cba", ".ACE", "epub", "synthbook"] {
            assert!(plugin_may_claim_extension(extension), "{extension}");
        }
    }

    #[test]
    fn open_dialog_offers_pdf_and_ai_only_with_pdfium() {
        let offers = |extension| super::OPENABLE_FILE_EXTENSIONS.contains(&extension);
        assert_eq!(offers("pdf"), cfg!(feature = "format-pdf"));
        assert_eq!(offers("ai"), cfg!(feature = "native-ai"));
        assert!(offers("cbz") && offers("clip") && offers("jxl"));
    }

    #[test]
    fn rar_books_are_built_in_only_with_the_reader() {
        let reader = cfg!(feature = "format-rar");
        for extension in ["rar", "CBR", ".cbr"] {
            assert_eq!(
                super::is_rar_book_extension(extension),
                reader,
                "{extension}"
            );
            // An archive book like ZIP/CBZ and 7Z/CB7 (`SourceKind::ZipCbz`).
            assert_eq!(
                super::is_built_in_archive_extension(extension),
                reader,
                "{extension}"
            );
            assert_eq!(
                unsupported_message_for_extension(extension).is_none(),
                reader,
                "{extension}"
            );
        }
        assert!(!super::is_rar_book_extension("zip"));
        assert!(!is_image_page_name("book.rar"));
    }

    #[test]
    fn risky_containers_have_specific_messages() {
        let mut heic = b"\0\0\0\x18ftypheic".to_vec();
        heic.extend_from_slice(&[0; 12]);
        // With WIC the page goes to the Windows codec instead.
        assert_eq!(
            unsupported_content_for_bytes(&heic),
            (!WIC_DECODE).then_some(UnsupportedContent::Heif)
        );
        let mut avif = b"\0\0\0\x20ftypavif\0\0\0\0mif1".to_vec();
        avif.extend_from_slice(&[0; 12]);
        assert_eq!(unsupported_content_for_bytes(&avif), None);
        assert_eq!(unsupported_message_for_extension("clip"), None);
        assert!(unsupported_message_for_extension("bpg")
            .unwrap()
            .contains("blocked"));
        assert_eq!(
            unsupported_content_for_bytes(b"BPG\xfb"),
            Some(UnsupportedContent::Bpg)
        );
        assert_eq!(
            unsupported_content_for_bytes(b"%!PS-Adobe-3.0"),
            Some(UnsupportedContent::PostScript)
        );
    }

    #[test]
    fn system_codec_store_metadata_and_preview_filter_work() {
        use super::{preview_missing_matches_spec, SystemCodec};

        assert_eq!(SystemCodec::Heif.store_extensions().len(), 2);
        assert_eq!(SystemCodec::Hevc.store_extensions().len(), 1);
        assert_eq!(
            SystemCodec::Hevc.store_extensions()[0].product_id,
            "9NMZLZ57R3T7"
        );
        assert_eq!(SystemCodec::Avif.store_extensions().len(), 1);
        assert_eq!(SystemCodec::CameraRaw.store_extensions().len(), 1);
        assert!(SystemCodec::JpegXr.store_extensions().is_empty());

        for codec in SystemCodec::ALL {
            for ext in codec.store_extensions() {
                assert!(
                    !ext.product_id.is_empty()
                        && ext.product_id.bytes().all(|b| b.is_ascii_alphanumeric()),
                    "unexpected Store product id: {}",
                    ext.product_id
                );
            }
        }

        let installed = vec![".heic".to_owned(), ".jxr".to_owned()];
        assert!(SystemCodec::Heif.is_installed_in(&installed));
        assert!(SystemCodec::JpegXr.is_installed_in(&installed));
        assert!(!SystemCodec::Avif.is_installed_in(&installed));
        assert!(!SystemCodec::CameraRaw.is_installed_in(&installed));

        assert!(preview_missing_matches_spec("all", SystemCodec::Heif));
        assert!(preview_missing_matches_spec("heif,raw", SystemCodec::Heif));
        assert!(preview_missing_matches_spec("heif,raw", SystemCodec::CameraRaw));
        assert!(!preview_missing_matches_spec("heif,raw", SystemCodec::Avif));
        assert!(!preview_missing_matches_spec("", SystemCodec::Heif));
    }
}
