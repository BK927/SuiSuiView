use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormatPolicy {
    BuiltIn,
    ExperimentalBuiltIn,
    SystemCodecOnly,
    RestrictedReadOnly,
    Blocked,
}

#[derive(Debug, Clone, Copy)]
pub struct FormatDescriptor {
    pub name: &'static str,
    pub extensions: &'static [&'static str],
    pub policy: FormatPolicy,
    pub current_decode: bool,
    pub note: &'static str,
}

impl FormatDescriptor {
    pub fn is_image_page(self) -> bool {
        self.current_decode
            && matches!(
                self.policy,
                FormatPolicy::BuiltIn | FormatPolicy::ExperimentalBuiltIn
            )
    }
}

pub const FORMAT_DESCRIPTORS: &[FormatDescriptor] = &[
    FormatDescriptor {
        name: "JPEG",
        extensions: &["jpg", "jpeg", "jpe", "jfif"],
        policy: FormatPolicy::BuiltIn,
        current_decode: true,
        note: "hot-path built-in decode; scaled JPEG fast path is benchmark-gated",
    },
    FormatDescriptor {
        name: "PNG / APNG",
        extensions: &["png", "apng"],
        policy: FormatPolicy::BuiltIn,
        current_decode: true,
        note: "built-in decode; large static PNG sampling remains benchmark-gated",
    },
    FormatDescriptor {
        name: "GIF",
        extensions: &["gif"],
        policy: FormatPolicy::BuiltIn,
        current_decode: true,
        note: "built-in decode; static large first-frame sampling remains benchmark-gated",
    },
    FormatDescriptor {
        name: "WebP",
        extensions: &["webp"],
        policy: FormatPolicy::BuiltIn,
        current_decode: true,
        note: "built-in decode with optional native-webp libwebp backend",
    },
    FormatDescriptor {
        name: "BMP",
        extensions: &["bmp", "dib"],
        policy: FormatPolicy::BuiltIn,
        current_decode: true,
        note: "built-in decode with direct uncompressed BMP fast path",
    },
    FormatDescriptor {
        name: "TIFF",
        extensions: &["tif", "tiff"],
        policy: FormatPolicy::BuiltIn,
        current_decode: true,
        note: "built-in decode through image crate",
    },
    FormatDescriptor {
        name: "TGA",
        extensions: &["tga"],
        policy: FormatPolicy::BuiltIn,
        current_decode: true,
        note: "built-in decode through image crate",
    },
    FormatDescriptor {
        name: "PNM / PBM / PGM / PPM",
        extensions: &["pnm", "pbm", "pgm", "ppm"],
        policy: FormatPolicy::BuiltIn,
        current_decode: true,
        note: "built-in decode through image crate",
    },
    FormatDescriptor {
        name: "ICO",
        extensions: &["ico"],
        policy: FormatPolicy::BuiltIn,
        current_decode: true,
        note: "built-in decode through image crate; direct ICO picker is available as fallback candidate",
    },
    FormatDescriptor {
        name: "QOI",
        extensions: &["qoi"],
        policy: FormatPolicy::BuiltIn,
        current_decode: true,
        note: "built-in decode through image crate",
    },
    FormatDescriptor {
        name: "DDS",
        extensions: &["dds"],
        policy: FormatPolicy::ExperimentalBuiltIn,
        current_decode: true,
        note: "built-in decode through image crate; texture variants remain compatibility-gated",
    },
    FormatDescriptor {
        name: "OpenEXR",
        extensions: &["exr"],
        policy: FormatPolicy::ExperimentalBuiltIn,
        current_decode: true,
        note: "built-in decode through image crate; high-bit-depth memory limits apply",
    },
    FormatDescriptor {
        name: "Radiance HDR / RGBE",
        extensions: &["hdr", "rgbe"],
        policy: FormatPolicy::ExperimentalBuiltIn,
        current_decode: true,
        note: "built-in decode through image crate; HDR output accuracy is not claimed",
    },
    FormatDescriptor {
        name: "AVIF / Animated AVIF",
        extensions: &["avif"],
        policy: FormatPolicy::ExperimentalBuiltIn,
        current_decode: cfg!(feature = "native-avif"),
        note: "decode-only native-avif libavif/dav1d backend; no encoder and no HEVC fallback",
    },
    FormatDescriptor {
        name: "Photoshop PSD",
        extensions: &["psd"],
        policy: FormatPolicy::BuiltIn,
        current_decode: true,
        note: "view-only composite/base image preview through zune-psd; layers and effects are not rendered",
    },
    FormatDescriptor {
        name: "Adobe Illustrator AI",
        extensions: &["ai"],
        policy: FormatPolicy::ExperimentalBuiltIn,
        current_decode: cfg!(feature = "native-ai"),
        note: "PDF-compatible AI first-page preview through bundled app-local PDFium",
    },
    FormatDescriptor {
        name: "JPEG XL",
        extensions: &["jxl"],
        policy: FormatPolicy::ExperimentalBuiltIn,
        current_decode: false,
        note:
            "jxl-oxide/libjxl candidate; benchmark and native audit required before default support",
    },
    FormatDescriptor {
        name: "SVG",
        extensions: &["svg", "svgz"],
        policy: FormatPolicy::ExperimentalBuiltIn,
        current_decode: false,
        note: "secure static resvg/usvg candidate; scripts and external resources are blocked",
    },
    FormatDescriptor {
        name: "HEIC / HEIF",
        extensions: &["heic", "heif", "hif"],
        policy: FormatPolicy::SystemCodecOnly,
        current_decode: false,
        note: "Windows WIC/system codec only; no bundled HEVC decoder",
    },
    FormatDescriptor {
        name: "JPEG XR",
        extensions: &["jxr", "wdp", "hdp"],
        policy: FormatPolicy::SystemCodecOnly,
        current_decode: false,
        note: "Windows WIC/system codec preferred",
    },
    FormatDescriptor {
        name: "RAW / DNG",
        extensions: &[
            "dng", "cr2", "cr3", "crw", "nef", "nrw", "orf", "rw2", "pef", "sr2", "arw", "raf",
            "raw",
        ],
        policy: FormatPolicy::SystemCodecOnly,
        current_decode: false,
        note: "Windows WIC/system RAW codec only; LibRaw is not bundled",
    },
    FormatDescriptor {
        name: "RAR / CBR",
        extensions: &["rar", "cbr"],
        policy: FormatPolicy::RestrictedReadOnly,
        current_decode: cfg!(feature = "format-rar"),
        note: "read-only books through libarchive in a separate worker process (format-rar); RAR creation is forbidden",
    },
    FormatDescriptor {
        name: "BPG",
        extensions: &["bpg"],
        policy: FormatPolicy::Blocked,
        current_decode: false,
        note: "blocked because BPG is HEVC-based",
    },
    FormatDescriptor {
        name: "CLIP",
        extensions: &["clip"],
        policy: FormatPolicy::Blocked,
        current_decode: false,
        note: "blocked except for a future thumbnail-only preview path",
    },
];

pub const OPENABLE_FILE_EXTENSIONS: &[&str] = &[
    "zip", "cbz", "rar", "cbr", "jpg", "jpeg", "jpe", "jfif", "png", "apng", "webp", "bmp", "dib",
    "gif", "tif", "tiff", "tga", "pnm", "pbm", "pgm", "ppm", "ico", "qoi", "dds", "exr", "hdr",
    "rgbe", "avif", "psd", "ai", "jxl", "svg", "svgz", "heic", "heif", "hif", "jxr", "wdp", "hdp",
    "dng", "cr2", "cr3", "crw", "nef", "nrw", "orf", "rw2", "pef", "sr2", "arw", "raf", "raw",
];

/// Archive containers the core opens itself (`source.rs`). They are not in
/// `FORMAT_DESCRIPTORS`, which describes page formats.
pub const BUILT_IN_ARCHIVE_EXTENSIONS: &[&str] = &["zip", "cbz"];

/// Whether the core handles this extension itself, which also means a plugin
/// may not claim it (ADR 0006).
pub fn is_built_in_extension(extension: &str) -> bool {
    let extension = extension.trim_start_matches('.');
    BUILT_IN_ARCHIVE_EXTENSIONS
        .iter()
        .any(|candidate| candidate.eq_ignore_ascii_case(extension))
        || is_rar_book_extension(extension)
        || descriptor_for_extension(extension).is_some_and(|descriptor| {
            matches!(
                descriptor.policy,
                FormatPolicy::BuiltIn | FormatPolicy::ExperimentalBuiltIn
            )
        })
}

/// `.rar`/`.cbr` in builds that read them (`format-rar`). They open as
/// books like ZIP/CBZ, read-only, through the archive worker.
pub fn is_rar_book_extension(extension: &str) -> bool {
    descriptor_for_extension(extension).is_some_and(|descriptor| {
        descriptor.policy == FormatPolicy::RestrictedReadOnly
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
        FormatPolicy::SystemCodecOnly => UnsupportedFormat::SystemCodecOnly,
        FormatPolicy::RestrictedReadOnly if !descriptor.current_decode => {
            UnsupportedFormat::RestrictedReadOnly
        }
        FormatPolicy::Blocked => UnsupportedFormat::Blocked,
        FormatPolicy::ExperimentalBuiltIn if !descriptor.current_decode => {
            UnsupportedFormat::NoValidatedDecoder
        }
        FormatPolicy::BuiltIn
        | FormatPolicy::ExperimentalBuiltIn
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

pub fn unsupported_content_for_bytes(bytes: &[u8]) -> Option<UnsupportedContent> {
    if is_heif_container(bytes) {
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

fn is_heif_container(bytes: &[u8]) -> bool {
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
        unsupported_message_for_extension, FormatPolicy, UnsupportedContent,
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
            descriptor_for_extension("bpg").map(|format| format.policy),
            Some(FormatPolicy::Blocked)
        );
        assert_eq!(
            descriptor_for_extension("psd").map(|format| format.policy),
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
        assert!(!is_image_page_name("iphone.heic"));
        assert!(!is_image_page_name("candidate.avif"));
        assert_eq!(
            is_image_page_name("candidate.ai"),
            cfg!(feature = "native-ai")
        );
        assert!(!is_image_page_name("document.pdf"));
        assert!(!is_image_page_name("candidate.jxl"));
        assert!(!is_image_page_name("unsafe.svg"));
        assert!(!is_image_page_name("book.cbr"));
        assert!(!is_image_page_name("unsafe.bpg"));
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
            assert_eq!(
                super::is_built_in_extension(extension),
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
        assert_eq!(
            unsupported_content_for_bytes(&heic),
            Some(UnsupportedContent::Heif)
        );
        let mut avif = b"\0\0\0\x20ftypavif\0\0\0\0mif1".to_vec();
        avif.extend_from_slice(&[0; 12]);
        assert_eq!(unsupported_content_for_bytes(&avif), None);
        assert!(unsupported_message_for_extension("clip")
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
}
