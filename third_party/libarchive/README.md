# libarchive (read-only RAR/RAR5 subset)

The part of libarchive that `crates/suisuiview-archive-worker` compiles to
read RAR and CBR books. The worker is a separate process, so a crash or hang
in this code cannot take the viewer down (see the worker crate).

- Version: libarchive 3.8.11
- Origin: <https://github.com/libarchive/libarchive/releases/download/v3.8.11/libarchive-3.8.11.tar.xz>
- SHA-256 of that tarball:
  `a3dc0872b1b39da34dc18ef1b944f0f11ffd37425d70ae04be679279f1cf43d2`
- License: BSD-2-Clause (`COPYING`, copied from the tarball). The BLAKE2
  files (`archive_blake2*`) are CC0 1.0, OpenSSL or Apache-2.0 at the
  recipient's choice; the PPMd files (`archive_ppmd*`) are in the public
  domain. Each file's header is authoritative.

Files under `libarchive/` are copied unmodified from the tarball's
`libarchive/` directory. Nothing else from the tarball is included: no build
scripts, tests, tools, other formats, compression filters, crypto code or
writer.

## What was taken and why

| Files | Why |
| --- | --- |
| `archive_read_support_format_rar.c` | RAR 1.5-4.x reader (LZSS, PPMd, RAR VM filters) |
| `archive_read_support_format_rar5.c` | RAR 5 reader |
| `archive_ppmd7.c`, `archive_ppmd7_private.h`, `archive_ppmd_private.h` | PPMd var. H, used by RAR 3/4 |
| `archive_blake2s_ref.c`, `archive_blake2sp_ref.c`, `archive_blake2.h`, `archive_blake2_impl.h` | BLAKE2sp checksums of RAR5 data |
| `archive_crc32.c` | CRC-32 checksums (built-in; no zlib) |
| `archive_read.c`, `archive_read_private.h` | Read core. The worker opens the file itself and feeds it in through read callbacks; libarchive's `archive_read_open_filename.c` is not taken because its file handle does not share delete access, which would keep an open book from being deleted or renamed |
| `archive_entry.c`, `archive_entry_sparse.c`, `archive_entry_xattr.c`, `archive_acl.c` and their headers | Entry objects; `archive_entry.c` links the sparse, xattr and ACL helpers |
| `archive_string.c`, `archive_string_sprintf.c`, `archive_string_composition.h`, `archive_string.h`, `archive_entry_locale.h` | Name conversions (RAR's UTF-16 names, code pages) and error text |
| `archive_util.c`, `archive_random.c`, `archive_check_magic.c`, `archive_virtual.c`, `archive_time.c` and their headers | Error handling, handle checks and dispatch, time conversion; `archive_util.c` links `archive_random.c` |
| `archive_windows.c`, `archive_windows.h`, `archive_platform.h`, `archive_platform_stat.h`, `archive_endian.h`, `archive_integer.h`, `archive_private.h` | Windows shims and internal platform headers |
| `archive.h`, `archive_entry.h` | Public API used by the worker |

Every listed source is needed to link the worker (checked by removing each
one in turn). `archive_virtual.c` defines libarchive's `archive_write_*`
dispatch functions, but no writer is compiled: there is no
`archive_write_new`, no format writer and no disk writer, so nothing can
create an archive.

## Configuration

`config.h` is hand-written for 64-bit MSVC from the tarball's
`build/cmake/config.h.in` and the values its `CMakeLists.txt` picks for MSVC.
CMake was not run. It enables no external library (zlib, bzip2, lzma,
OpenSSL, iconv), so encrypted RAR entries stay unreadable and RAR data is
checked with libarchive's own CRC-32 and BLAKE2 code. The worker's
`build.rs` compiles these files with the `cc` crate, for 64-bit Windows MSVC
only.

## Updating

Replace the files with the same names from a newer release tarball (check
its SHA-256 against the release page), update this README, rebuild, and run
`cargo test -p suisuiview-archive-worker` (it cross-checks the worker's own
RAR5 header walk against this libarchive). Track libarchive security
advisories for the RAR readers.
