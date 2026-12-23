//! Walks RAR block headers without decompressing anything.
//!
//! libarchive lists a solid RAR5 archive only by decoding every entry it
//! passes, which would make opening a book cost a full decode. Headers carry
//! everything a listing needs, and the data CRCs libarchive does not expose,
//! so the worker reads them here: names and sizes for RAR5, and for both
//! versions the archive flags (solid, volumes, encrypted headers) and per-file
//! CRCs. Every header's own checksum is verified; the walk stops at the first
//! damaged or truncated header and reports why.

use std::io::{self, Read, Seek, SeekFrom};

pub const RAR4_SIGNATURE: &[u8] = b"Rar!\x1a\x07\x00";
pub const RAR5_SIGNATURE: &[u8] = b"Rar!\x1a\x07\x01\x00";

/// libarchive's RAR5 header bound (`MAX_HEADER_SIZE`).
const RAR5_MAX_HEADER: u64 = 2 * 1024 * 1024;
/// libarchive's RAR5 dictionary bound.
const RAR5_MAX_WINDOW: u64 = 64 * 1024 * 1024;
const RAR5_MIN_WINDOW: u64 = 128 * 1024;

#[derive(Debug, Default)]
pub struct Scan {
    /// 4 or 5.
    pub version: u8,
    pub solid: bool,
    pub volume: bool,
    /// A volume after the first one.
    pub later_volume: bool,
    pub headers_encrypted: bool,
    pub files: Vec<ScannedFile>,
    /// Why the walk stopped before the end of the archive.
    pub damaged: Option<&'static str>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ScannedFile {
    /// RAR5 names (UTF-8). RAR4 names come from libarchive, which decodes
    /// RAR's packed Unicode form.
    pub name: Option<String>,
    /// RAR4 name bytes as stored, and whether they hold the Unicode form.
    pub raw_name: Vec<u8>,
    pub unicode_name: bool,
    pub size: u64,
    pub packed: u64,
    pub crc32: Option<u32>,
    pub blake2: Option<[u8; 32]>,
    pub dir: bool,
    pub encrypted: bool,
    /// RAR5 redirection (symbolic or hard link): no data of its own.
    pub link: bool,
    pub stored: bool,
    pub split: bool,
    pub too_large_dictionary: bool,
    pub unknown_size: bool,
}

#[derive(Debug)]
pub enum ScanError {
    NotRar,
    Io(io::Error),
}

impl From<io::Error> for ScanError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// `progress` runs before every header: on a slow disk a long archive takes
/// longer to walk than the viewer waits for a silent worker.
pub fn scan<R: Read + Seek>(
    input: &mut R,
    progress: &mut dyn FnMut() -> io::Result<()>,
) -> Result<Scan, ScanError> {
    let len = input.seek(SeekFrom::End(0))?;
    let mut source = Source { input, len };
    let head = source.read_at(0, RAR5_SIGNATURE.len().min(len as usize))?;
    if head.starts_with(RAR5_SIGNATURE) {
        scan_rar5(&mut source, progress)
    } else if head.starts_with(RAR4_SIGNATURE) {
        scan_rar4(&mut source, progress)
    } else {
        Err(ScanError::NotRar)
    }
}

struct Source<'a, R> {
    input: &'a mut R,
    len: u64,
}

impl<R: Read + Seek> Source<'_, R> {
    fn read_at(&mut self, position: u64, count: usize) -> io::Result<Vec<u8>> {
        self.input.seek(SeekFrom::Start(position))?;
        let mut bytes = vec![0; count];
        self.input.read_exact(&mut bytes)?;
        Ok(bytes)
    }

    fn fits(&self, position: u64, count: u64) -> bool {
        position
            .checked_add(count)
            .is_some_and(|end| end <= self.len)
    }
}

const RAR4_MAIN_HEAD: u8 = 0x73;
const RAR4_FILE_HEAD: u8 = 0x74;
const RAR4_NEWSUB_HEAD: u8 = 0x7a;
const RAR4_ENDARC_HEAD: u8 = 0x7b;
const RAR4_LONG_BLOCK: u16 = 0x8000;
const MHD_VOLUME: u16 = 0x0001;
const MHD_SOLID: u16 = 0x0008;
const MHD_PASSWORD: u16 = 0x0080;
const FHD_SPLIT_BEFORE: u16 = 0x0001;
const FHD_SPLIT_AFTER: u16 = 0x0002;
const FHD_PASSWORD: u16 = 0x0004;
const FHD_DIRECTORY: u16 = 0x00e0;
const FHD_LARGE: u16 = 0x0100;
const FHD_UNICODE: u16 = 0x0200;
/// RAR4's "store" method byte.
const RAR4_METHOD_STORE: u8 = 0x30;
/// Fixed FILE_HEAD fields after the 7-byte base header.
const RAR4_FILE_FIELDS: usize = 25;

fn scan_rar4<R: Read + Seek>(
    source: &mut Source<'_, R>,
    progress: &mut dyn FnMut() -> io::Result<()>,
) -> Result<Scan, ScanError> {
    let mut scan = Scan {
        version: 4,
        ..Scan::default()
    };
    let mut position = RAR4_SIGNATURE.len() as u64;
    while position < source.len {
        progress()?;
        if !source.fits(position, 7) {
            scan.damaged = Some("truncated header");
            break;
        }
        let base = source.read_at(position, 7)?;
        let kind = base[2];
        let flags = u16::from_le_bytes([base[3], base[4]]);
        let size = u16::from_le_bytes([base[5], base[6]]) as usize;
        if size < 7 || !source.fits(position, size as u64) {
            scan.damaged = Some("bad header size");
            break;
        }
        let header = source.read_at(position, size)?;
        if crc32(&header[2..]) as u16 != u16::from_le_bytes([header[0], header[1]]) {
            scan.damaged = Some("header checksum mismatch");
            break;
        }
        let mut data = 0_u64;
        match kind {
            RAR4_MAIN_HEAD => {
                scan.solid = flags & MHD_SOLID != 0;
                scan.volume = flags & MHD_VOLUME != 0;
                if flags & MHD_PASSWORD != 0 {
                    scan.headers_encrypted = true;
                    return Ok(scan);
                }
            }
            RAR4_FILE_HEAD | RAR4_NEWSUB_HEAD => {
                let large = flags & FHD_LARGE != 0;
                if size < 7 + RAR4_FILE_FIELDS + if large { 8 } else { 0 } {
                    scan.damaged = Some("short file header");
                    break;
                }
                let field = |offset: usize| {
                    u32::from_le_bytes(header[offset..offset + 4].try_into().unwrap()) as u64
                };
                let (high_packed, high_size) = if large {
                    (field(32), field(36))
                } else {
                    (0, 0)
                };
                data = field(7) | high_packed << 32;
                if kind == RAR4_FILE_HEAD {
                    let name_start = 7 + RAR4_FILE_FIELDS + if large { 8 } else { 0 };
                    let name_len = u16::from_le_bytes([header[26], header[27]]) as usize;
                    let Some(raw_name) = header.get(name_start..name_start + name_len) else {
                        scan.damaged = Some("short file header");
                        break;
                    };
                    scan.files.push(ScannedFile {
                        raw_name: raw_name.to_vec(),
                        unicode_name: flags & FHD_UNICODE != 0,
                        size: field(11) | high_size << 32,
                        packed: data,
                        crc32: Some(field(16) as u32),
                        dir: flags & FHD_DIRECTORY == FHD_DIRECTORY,
                        encrypted: flags & FHD_PASSWORD != 0,
                        stored: header[25] == RAR4_METHOD_STORE,
                        split: flags & (FHD_SPLIT_BEFORE | FHD_SPLIT_AFTER) != 0,
                        ..ScannedFile::default()
                    });
                }
            }
            RAR4_ENDARC_HEAD => break,
            _ if flags & RAR4_LONG_BLOCK != 0 => {
                if size < 11 {
                    scan.damaged = Some("short header");
                    break;
                }
                data = u32::from_le_bytes(header[7..11].try_into().unwrap()) as u64;
            }
            _ => {}
        }
        let Some(next) = (position + size as u64)
            .checked_add(data)
            .filter(|&next| next <= source.len)
        else {
            if kind == RAR4_FILE_HEAD {
                scan.files.pop();
            }
            scan.damaged = Some("truncated data");
            break;
        };
        position = next;
    }
    Ok(scan)
}

const RAR5_HEAD_MAIN: u64 = 1;
const RAR5_HEAD_FILE: u64 = 2;
const RAR5_HEAD_SERVICE: u64 = 3;
const RAR5_HEAD_CRYPT: u64 = 4;
const RAR5_HEAD_ENDARC: u64 = 5;
const HFL_EXTRA_DATA: u64 = 0x0001;
const HFL_DATA: u64 = 0x0002;
const HFL_SKIP_IF_UNKNOWN: u64 = 0x0004;
const HFL_SPLIT_BEFORE: u64 = 0x0008;
const HFL_SPLIT_AFTER: u64 = 0x0010;
const MAIN_VOLUME: u64 = 0x0001;
const MAIN_VOLUME_NUMBER: u64 = 0x0002;
const MAIN_SOLID: u64 = 0x0004;
const FILE_DIRECTORY: u64 = 0x0001;
const FILE_UTIME: u64 = 0x0002;
const FILE_CRC32: u64 = 0x0004;
const FILE_UNKNOWN_SIZE: u64 = 0x0008;
const EXTRA_CRYPT: u64 = 0x01;
const EXTRA_HASH: u64 = 0x02;
const EXTRA_VERSION: u64 = 0x04;
const EXTRA_REDIRECTION: u64 = 0x05;
const HASH_BLAKE2: u64 = 0;

fn scan_rar5<R: Read + Seek>(
    source: &mut Source<'_, R>,
    progress: &mut dyn FnMut() -> io::Result<()>,
) -> Result<Scan, ScanError> {
    let mut scan = Scan {
        version: 5,
        ..Scan::default()
    };
    let mut position = RAR5_SIGNATURE.len() as u64;
    while position < source.len {
        progress()?;
        // CRC32 plus a header size of at most 3 bytes (2 MiB) fit in 7.
        let peek = source.read_at(position, 7.min(source.len - position) as usize)?;
        let Some((size, size_len)) = vint(peek.get(4..).unwrap_or_default()) else {
            scan.damaged = Some("bad header size");
            break;
        };
        let header_start = position + 4 + size_len as u64;
        if size == 0 || size > RAR5_MAX_HEADER || !source.fits(header_start, size) {
            scan.damaged = Some("bad header size");
            break;
        }
        let checked = source.read_at(position + 4, size_len + size as usize)?;
        if crc32(&checked) != u32::from_le_bytes(peek[..4].try_into().unwrap()) {
            scan.damaged = Some("header checksum mismatch");
            break;
        }
        let header = &checked[size_len..];
        let mut fields = Fields::new(header);
        let parsed = (|| {
            let kind = fields.vint()?;
            let flags = fields.vint()?;
            let extra = if flags & HFL_EXTRA_DATA != 0 {
                fields.vint()?
            } else {
                0
            };
            let data = if flags & HFL_DATA != 0 {
                fields.vint()?
            } else {
                0
            };
            Some((kind, flags, extra, data))
        })();
        let Some((kind, flags, extra, data)) = parsed else {
            scan.damaged = Some("short header");
            break;
        };
        let Some(extra_start) = (header.len() as u64)
            .checked_sub(extra)
            .filter(|&start| start >= fields.position as u64)
        else {
            scan.damaged = Some("bad extra area");
            break;
        };
        match kind {
            RAR5_HEAD_MAIN => {
                let Some(archive_flags) = fields.vint() else {
                    scan.damaged = Some("short main header");
                    break;
                };
                scan.volume = archive_flags & MAIN_VOLUME != 0;
                scan.solid = archive_flags & MAIN_SOLID != 0;
                if archive_flags & MAIN_VOLUME_NUMBER != 0 {
                    // Present in every volume but the first.
                    scan.later_volume = true;
                }
            }
            RAR5_HEAD_CRYPT => {
                scan.headers_encrypted = true;
                return Ok(scan);
            }
            RAR5_HEAD_FILE => {
                let extras = &header[extra_start as usize..];
                let Some(mut file) = rar5_file(&mut fields, extras) else {
                    scan.damaged = Some("short file header");
                    break;
                };
                file.packed = data;
                file.split = flags & (HFL_SPLIT_BEFORE | HFL_SPLIT_AFTER) != 0;
                scan.files.push(file);
            }
            RAR5_HEAD_SERVICE => {}
            RAR5_HEAD_ENDARC => break,
            _ if flags & HFL_SKIP_IF_UNKNOWN != 0 => {}
            _ => {
                scan.damaged = Some("unknown header type");
                break;
            }
        }
        let Some(next) = (header_start + size)
            .checked_add(data)
            .filter(|&next| next <= source.len)
        else {
            if kind == RAR5_HEAD_FILE {
                scan.files.pop();
            }
            scan.damaged = Some("truncated data");
            break;
        };
        position = next;
    }
    Ok(scan)
}

fn rar5_file(fields: &mut Fields<'_>, extras: &[u8]) -> Option<ScannedFile> {
    let file_flags = fields.vint()?;
    let size = fields.vint()?;
    let _attributes = fields.vint()?;
    if file_flags & FILE_UTIME != 0 {
        fields.bytes(4)?;
    }
    let crc32 = if file_flags & FILE_CRC32 != 0 {
        Some(u32::from_le_bytes(fields.bytes(4)?.try_into().ok()?))
    } else {
        None
    };
    let compression = fields.vint()?;
    let _host = fields.vint()?;
    let name_len = fields.vint()?;
    let name = fields.bytes(usize::try_from(name_len).ok()?)?;
    let dir = file_flags & FILE_DIRECTORY != 0;
    let method = (compression >> 7) & 7;
    let window = RAR5_MIN_WINDOW << ((compression >> 10) & 15);
    let mut file = ScannedFile {
        name: Some(String::from_utf8_lossy(name).into_owned()),
        size,
        crc32,
        dir,
        stored: method == 0,
        too_large_dictionary: !dir && window > RAR5_MAX_WINDOW,
        unknown_size: file_flags & FILE_UNKNOWN_SIZE != 0,
        ..ScannedFile::default()
    };
    let mut records = Fields::new(extras);
    while records.position < extras.len() {
        let record_size = usize::try_from(records.vint()?).ok()?;
        let record_start = records.position;
        let record = records.bytes(record_size)?;
        let mut record_fields = Fields::new(record);
        match record_fields.vint()? {
            EXTRA_CRYPT => file.encrypted = true,
            EXTRA_HASH => {
                if record_fields.vint()? == HASH_BLAKE2 {
                    file.blake2 = record_fields.bytes(32)?.try_into().ok();
                }
            }
            EXTRA_REDIRECTION => file.link = true,
            EXTRA_VERSION => {
                // libarchive names file versions "name;N".
                let _flags = record_fields.vint()?;
                let version = record_fields.vint()?;
                if let Some(name) = file.name.as_mut() {
                    name.push_str(&format!(";{version}"));
                }
            }
            _ => {}
        }
        debug_assert_eq!(records.position, record_start + record_size);
    }
    Some(file)
}

struct Fields<'a> {
    bytes: &'a [u8],
    position: usize,
}

impl<'a> Fields<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, position: 0 }
    }

    fn vint(&mut self) -> Option<u64> {
        let (value, length) = vint(&self.bytes[self.position..])?;
        self.position += length;
        Some(value)
    }

    fn bytes(&mut self, count: usize) -> Option<&'a [u8]> {
        let end = self.position.checked_add(count)?;
        let slice = self.bytes.get(self.position..end)?;
        self.position = end;
        Some(slice)
    }
}

/// RAR5 variable-length integer: 7 bits per byte, low bits first.
fn vint(bytes: &[u8]) -> Option<(u64, usize)> {
    let mut value = 0_u64;
    for (index, &byte) in bytes.iter().enumerate().take(10) {
        let bits = u64::from(byte & 0x7f);
        let shift = 7 * index as u32;
        if shift == 63 && bits > 1 {
            return None;
        }
        value |= bits << shift;
        if byte & 0x80 == 0 {
            return Some((value, index + 1));
        }
    }
    None
}

/// CRC-32 (IEEE), as RAR headers and data use.
pub fn crc32(bytes: &[u8]) -> u32 {
    static TABLE: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
    let table = TABLE.get_or_init(|| {
        let mut table = [0_u32; 256];
        for (index, slot) in table.iter_mut().enumerate() {
            let mut value = index as u32;
            for _ in 0..8 {
                value = if value & 1 != 0 {
                    0xedb8_8320 ^ (value >> 1)
                } else {
                    value >> 1
                };
            }
            *slot = value;
        }
        table
    });
    !bytes.iter().fold(!0_u32, |crc, &byte| {
        table[((crc ^ u32::from(byte)) & 0xff) as usize] ^ (crc >> 8)
    })
}

#[cfg(test)]
mod tests {
    use super::{crc32, vint};

    #[test]
    fn crc32_matches_the_ieee_check_value() {
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
    }

    #[test]
    fn vint_reads_seven_bits_per_byte() {
        assert_eq!(vint(&[0x05]), Some((5, 1)));
        assert_eq!(vint(&[0x80 | 0x01, 0x02]), Some((0x101, 2)));
        assert_eq!(vint(&[0x80, 0x80]), None);
        assert_eq!(vint(&[0xff; 11]), None);
    }
}
