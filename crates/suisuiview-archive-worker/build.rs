//! Compiles the vendored read-only libarchive subset (third_party/libarchive)
//! into the worker. Only the RAR and RAR5 readers and what they need are
//! listed; no writer, filter or other format is compiled.

use std::path::PathBuf;

/// Sources under third_party/libarchive/libarchive. Keep in step with
/// third_party/libarchive/README.md.
const SOURCES: &[&str] = &[
    "archive_acl.c",
    "archive_blake2s_ref.c",
    "archive_blake2sp_ref.c",
    "archive_check_magic.c",
    "archive_crc32.c",
    "archive_entry.c",
    "archive_entry_sparse.c",
    "archive_entry_xattr.c",
    "archive_ppmd7.c",
    "archive_random.c",
    "archive_read.c",
    "archive_read_open_filename.c",
    "archive_read_support_format_rar.c",
    "archive_read_support_format_rar5.c",
    "archive_string.c",
    "archive_string_sprintf.c",
    "archive_time.c",
    "archive_util.c",
    "archive_virtual.c",
    "archive_windows.c",
];

fn main() {
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    let pointer_width = std::env::var("CARGO_CFG_TARGET_POINTER_WIDTH").unwrap_or_default();
    if target_os != "windows" || target_env != "msvc" || pointer_width != "64" {
        // third_party/libarchive/config.h describes 64-bit MSVC only; other
        // targets get a worker that reports it cannot read archives.
        return;
    }

    let manifest = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let root = manifest.join("../../third_party/libarchive");
    let sources = root.join("libarchive");
    println!("cargo:rerun-if-changed={}", root.join("config.h").display());

    let mut build = cc::Build::new();
    build
        .include(&root)
        .include(&sources)
        .define("HAVE_CONFIG_H", None)
        .define("LIBARCHIVE_STATIC", None)
        .define("_CRT_SECURE_NO_DEPRECATE", None)
        .define("_CRT_NONSTDC_NO_DEPRECATE", None)
        .define("WIN32_LEAN_AND_MEAN", None)
        // Upstream code is built as is; its warnings are not ours to fix.
        .warnings(false);
    for source in SOURCES {
        let path = sources.join(source);
        println!("cargo:rerun-if-changed={}", path.display());
        build.file(path);
    }
    build.compile("suisuiview_libarchive");
    // BCryptGenRandom (archive_random.c).
    println!("cargo:rustc-link-lib=bcrypt");
}
