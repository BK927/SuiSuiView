/*
 * Hand-written libarchive configuration for SuiSuiView's read-only RAR/RAR5
 * worker (crates/suisuiview-archive-worker), 64-bit MSVC only.
 *
 * Derived from libarchive 3.8.11 build/cmake/config.h.in and the values its
 * CMakeLists.txt chooses for MSVC. It covers only the files listed in
 * README.md. No compression library, crypto library, iconv or xattr/ACL
 * support is configured: RAR and RAR5 decode with libarchive's own code, and
 * encrypted entries stay unreadable.
 *
 * Distributed under the same BSD-2-Clause terms as libarchive (COPYING).
 */
#ifndef SUISUIVIEW_LIBARCHIVE_CONFIG_H_INCLUDED
#define SUISUIVIEW_LIBARCHIVE_CONFIG_H_INCLUDED

#if !defined(_MSC_VER) || !defined(_WIN64)
#error "third_party/libarchive/config.h covers 64-bit MSVC only"
#endif

/* Windows 10 SDK level, as libarchive's CMake build picks on Windows 10+. */
#ifndef NTDDI_VERSION
#define NTDDI_VERSION 0x0A000000
#endif
#ifndef _WIN32_WINNT
#define _WIN32_WINNT 0x0A00
#endif
#ifndef WINVER
#define WINVER 0x0A00
#endif

/* Integer types and sizes (MSVC x64, LLP64). */
#define HAVE_INT16_T 1
#define HAVE_INT32_T 1
#define HAVE_INT64_T 1
#define HAVE_INTMAX_T 1
#define HAVE_UINT8_T 1
#define HAVE_UINT16_T 1
#define HAVE_UINT32_T 1
#define HAVE_UINT64_T 1
#define HAVE_UINTMAX_T 1
#define SIZEOF_SHORT 2
#define SIZEOF_INT 4
#define SIZEOF_LONG 4
#define SIZEOF_LONG_LONG 8
#define SIZEOF_UNSIGNED_SHORT 2
#define SIZEOF_UNSIGNED 4
#define SIZEOF_UNSIGNED_LONG 4
#define SIZEOF_UNSIGNED_LONG_LONG 8

/* <stdint.h> declares these; SSIZE_MAX is left to archive_platform.h. */
#define HAVE_DECL_SIZE_MAX 1
#define HAVE_DECL_INT32_MAX 1
#define HAVE_DECL_INT32_MIN 1
#define HAVE_DECL_INT64_MAX 1
#define HAVE_DECL_INT64_MIN 1
#define HAVE_DECL_UINT32_MAX 1
#define HAVE_DECL_UINT64_MAX 1
#define HAVE_DECL_INTMAX_MAX 1
#define HAVE_DECL_INTMAX_MIN 1
#define HAVE_DECL_UINTMAX_MAX 1

/* POSIX types MSVC lacks, with the values libarchive's CMake build uses. */
#define gid_t short
#define id_t short
#define mode_t unsigned short
#define pid_t int
#define ssize_t int64_t
#define uid_t short

/* Headers. */
#define HAVE_ERRNO_H 1
#define HAVE_FCNTL_H 1
#define HAVE_INTSAFE_H 1
#define HAVE_INTTYPES_H 1
#define HAVE_IO_H 1
#define HAVE_LIMITS_H 1
#define HAVE_LOCALE_H 1
#define HAVE_STDARG_H 1
#define HAVE_STDINT_H 1
#define HAVE_STDLIB_H 1
#define HAVE_STRING_H 1
#define HAVE_SYS_STAT_H 1
#define HAVE_SYS_TYPES_H 1
#define HAVE_SYS_UTIME_H 1
#define HAVE_TIME_H 1
#define HAVE_WCHAR_H 1

/* C runtime functions. */
#define HAVE_EILSEQ 1
#define HAVE_LOCALTIME_S 1
#define HAVE_MBRTOWC 1
#define HAVE_WCRTOMB 1
#define HAVE_WCSCPY 1
#define HAVE_WCSLEN 1
#define HAVE_WCTOMB 1
#define HAVE_WMEMCMP 1
#define HAVE_WMEMCPY 1
#define HAVE_WMEMMOVE 1

#endif /* SUISUIVIEW_LIBARCHIVE_CONFIG_H_INCLUDED */
