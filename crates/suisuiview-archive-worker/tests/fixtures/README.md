# RAR test archives

Taken unchanged from libarchive 3.8.11's test suite
(`libarchive/test/<name>.uu` in
<https://github.com/libarchive/libarchive/releases/download/v3.8.11/libarchive-3.8.11.tar.xz>,
SHA-256 `a3dc0872b1b39da34dc18ef1b944f0f11ffd37425d70ae04be679279f1cf43d2`),
uudecoded. They are part of libarchive and covered by its BSD-2-Clause
license (`third_party/libarchive/COPYING`). No RAR tool was used to make or
change them; tests that need damaged copies derive them at run time.

| File | Covers |
| --- | --- |
| `test_read_format_rar.rar` | RAR 4: files, a directory, a symbolic link |
| `test_read_format_rar_compress_normal.rar` | RAR 4 LZSS compression |
| `test_read_format_rar_unicode.rar` | RAR 4 non-ASCII names, Unicode form and legacy bytes |
| `test_read_format_rar_encryption_data.rar` | RAR 4 encrypted entries |
| `test_read_format_rar_encryption_partially.rar` | RAR 4, one entry encrypted |
| `test_read_format_rar_encryption_header.rar` | RAR 4 encrypted headers |
| `test_read_format_rar4_solid_encrypted.rar` | RAR 4 solid archive |
| `test_read_format_rar_invalid1.rar` | RAR 4 damaged data |
| `test_rar_multivolume_single_file.part1.rar` | RAR 4 first volume of a split file |
| `test_read_format_rar5_stored.rar` | RAR 5 stored entry |
| `test_read_format_rar5_compressed.rar` | RAR 5 compressed entry |
| `test_read_format_rar5_multiple_files.rar` | RAR 5, four entries |
| `test_read_format_rar5_multiple_files_solid.rar` | RAR 5 solid, four entries |
| `test_read_format_rar5_solid.rar` | RAR 5 solid, seven entries |
| `test_read_format_rar5_win32.rar` | RAR 5 from Windows, with a directory |
| `test_read_format_rar5_unicode.rar` | RAR 5 non-ASCII names, links |
| `test_read_format_rar5_blake2.rar` | RAR 5 BLAKE2 data hash instead of CRC-32 |
| `test_read_format_rar5_encrypted.rar` | RAR 5 encrypted entries |
| `test_read_format_rar5_encrypted_filenames.rar` | RAR 5 encrypted headers |
| `test_read_format_rar5_multiarchive_solid.part01.rar` | RAR 5 first volume |
| `test_read_format_rar5_bad_tables.rar` | RAR 5 damaged data |
| `test_read_format_rar5_truncated_huff.rar` | RAR 5 damaged headers |
| `test_read_format_rar5_extra_field_version.rar` | RAR 5 file versions (`name;N`) |
| `test_read_format_rar5_hardlink.rar`, `test_read_format_rar5_symlink.rar` | RAR 5 links |
