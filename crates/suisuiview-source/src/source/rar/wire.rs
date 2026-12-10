//! Wire format between the viewer and `suisuiview-archive-worker`.
//!
//! Both sides compile this file: the worker crate includes it by path, so it
//! stays std-only and free of viewer types. Every message is a frame: a
//! little-endian `u32` body length, then the body, whose first byte is the
//! message tag. Requests flow viewer to worker, one at a time; the worker
//! answers each with a sequence of responses that ends with `Opened`,
//! `Done` or `Failed`.
//!
//! - `Open` names the archive (UTF-16, as Windows paths are). The worker
//!   answers with one `Entry` per archive entry, in archive order, then
//!   `Opened`, or `Failed`.
//! - `Read` asks for one entry's bytes, capped, plus the bytes of any `keep`
//!   entries the worker passes on the way (a solid archive decodes them
//!   anyway). Each entry arrives as `Chunk`s closed by `EntryEnd`, or as
//!   `EntryFailed`; `Done` ends the request.
//! - `Progress` carries nothing: it tells the viewer the worker is still
//!   working, so a long but healthy read never looks like a hang.
#![allow(dead_code)]

use std::io::{self, Read, Write};

/// Largest request body: a long path or a keep list.
pub const MAX_REQUEST_BYTES: usize = 1 << 20;
/// Largest response body: one chunk plus its header, or one entry record.
pub const MAX_RESPONSE_BYTES: usize = CHUNK_BYTES + 64;
/// Bytes per `Chunk`.
pub const CHUNK_BYTES: usize = 1 << 20;
/// Longest entry name passed on.
pub const MAX_NAME_BYTES: usize = 32 * 1024;
/// Longest error message passed on.
pub const MAX_MESSAGE_BYTES: usize = 512;
/// Most `keep` entries in one `Read`.
pub const MAX_KEEP: usize = 4096;

const REQUEST_OPEN: u8 = 1;
const REQUEST_READ: u8 = 2;

const RESPONSE_ENTRY: u8 = 1;
const RESPONSE_OPENED: u8 = 2;
const RESPONSE_CHUNK: u8 = 3;
const RESPONSE_ENTRY_END: u8 = 4;
const RESPONSE_ENTRY_FAILED: u8 = 5;
const RESPONSE_PROGRESS: u8 = 6;
const RESPONSE_DONE: u8 = 7;
const RESPONSE_FAILED: u8 = 8;

const ENTRY_DIR: u8 = 1;
const ENTRY_ENCRYPTED: u8 = 2;
const ENTRY_STORED: u8 = 4;
const ENTRY_HAS_CRC: u8 = 8;
const ENTRY_HAS_BLAKE2: u8 = 16;
const ENTRY_HAS_PACKED: u8 = 32;
const ENTRY_LINK: u8 = 64;

const ARCHIVE_SOLID: u8 = 1;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    Open {
        path: Vec<u16>,
    },
    Read {
        entry: u32,
        cap: u64,
        keep: Vec<u32>,
    },
}

/// Why a request or an entry failed. Messages are composed from the code on
/// the viewer side; the detail text is libarchive's, which names no paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorCode {
    NotRar,
    PasswordProtected,
    MultiVolume,
    Unsupported,
    Damaged,
    Io,
    TooLarge,
    Encrypted,
    Mismatch,
    BadRequest,
}

impl ErrorCode {
    fn to_byte(self) -> u8 {
        match self {
            Self::NotRar => 1,
            Self::PasswordProtected => 2,
            Self::MultiVolume => 3,
            Self::Unsupported => 4,
            Self::Damaged => 5,
            Self::Io => 6,
            Self::TooLarge => 7,
            Self::Encrypted => 8,
            Self::Mismatch => 9,
            Self::BadRequest => 10,
        }
    }

    fn from_byte(byte: u8) -> Option<Self> {
        Some(match byte {
            1 => Self::NotRar,
            2 => Self::PasswordProtected,
            3 => Self::MultiVolume,
            4 => Self::Unsupported,
            5 => Self::Damaged,
            6 => Self::Io,
            7 => Self::TooLarge,
            8 => Self::Encrypted,
            9 => Self::Mismatch,
            10 => Self::BadRequest,
            _ => return None,
        })
    }
}

/// An entry the worker can see but not decode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unsupported {
    /// RAR5 dictionaries above libarchive's 64 MiB limit (RAR 7 archives).
    Dictionary,
    /// RAR5 entries stored without an unpacked size.
    UnknownSize,
    /// Data continues in another volume.
    Split,
    /// A compression method libarchive does not implement.
    Method,
}

impl Unsupported {
    fn to_byte(self) -> u8 {
        match self {
            Self::Dictionary => 1,
            Self::UnknownSize => 2,
            Self::Split => 3,
            Self::Method => 4,
        }
    }

    fn from_byte(byte: u8) -> Option<Option<Self>> {
        Some(match byte {
            0 => None,
            1 => Some(Self::Dictionary),
            2 => Some(Self::UnknownSize),
            3 => Some(Self::Split),
            4 => Some(Self::Method),
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntryInfo {
    pub index: u32,
    /// Identity: decoded the same way on every PC.
    pub name: String,
    /// What users see, when it differs from `name`: legacy RAR 4 names in
    /// this PC's OEM code page, or as UTF-8 when they are valid UTF-8.
    pub display: Option<String>,
    pub size: u64,
    pub packed_size: Option<u64>,
    pub crc32: Option<u32>,
    pub blake2: Option<[u8; 32]>,
    pub dir: bool,
    /// A symbolic or hard link: no data of its own.
    pub link: bool,
    pub encrypted: bool,
    pub stored: bool,
    pub unsupported: Option<Unsupported>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArchiveInfo {
    /// 4 for RAR 1.5-4.x, 5 for RAR 5+.
    pub version: u8,
    pub solid: bool,
    pub entries: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Response {
    Entry(EntryInfo),
    Opened(ArchiveInfo),
    Chunk {
        entry: u32,
        bytes: Vec<u8>,
    },
    EntryEnd {
        entry: u32,
        size: u64,
    },
    EntryFailed {
        entry: u32,
        code: ErrorCode,
        message: String,
    },
    Progress,
    Done,
    Failed {
        code: ErrorCode,
        message: String,
    },
}

/// The frame body, or `None` at a clean end of stream before a frame.
pub fn read_frame(input: &mut impl Read, max_body: usize) -> io::Result<Option<Vec<u8>>> {
    let mut length = [0_u8; 4];
    let mut filled = 0;
    while filled < length.len() {
        match input.read(&mut length[filled..]) {
            Ok(0) if filled == 0 => return Ok(None),
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(read) => filled += read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    let length = u32::from_le_bytes(length) as usize;
    if length == 0 || length > max_body {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "frame length out of range",
        ));
    }
    let mut body = vec![0_u8; length];
    input.read_exact(&mut body)?;
    Ok(Some(body))
}

fn write_frame(output: &mut impl Write, body: &[u8]) -> io::Result<()> {
    let length = u32::try_from(body.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "frame too large"))?;
    output.write_all(&length.to_le_bytes())?;
    output.write_all(body)
}

pub fn write_request(output: &mut impl Write, request: &Request) -> io::Result<()> {
    let mut body = Vec::new();
    match request {
        Request::Open { path } => {
            body.push(REQUEST_OPEN);
            for unit in path {
                body.extend_from_slice(&unit.to_le_bytes());
            }
        }
        Request::Read { entry, cap, keep } => {
            body.push(REQUEST_READ);
            body.extend_from_slice(&entry.to_le_bytes());
            body.extend_from_slice(&cap.to_le_bytes());
            let count = keep.len().min(MAX_KEEP);
            body.extend_from_slice(&(count as u32).to_le_bytes());
            for index in &keep[..count] {
                body.extend_from_slice(&index.to_le_bytes());
            }
        }
    }
    if body.len() > MAX_REQUEST_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "request too large",
        ));
    }
    write_frame(output, &body)
}

pub fn decode_request(body: &[u8]) -> Option<Request> {
    let mut reader = Cursor::new(body);
    let request = match reader.u8()? {
        REQUEST_OPEN => {
            let (units, odd) = reader.rest().as_chunks::<2>();
            if units.is_empty() || !odd.is_empty() {
                return None;
            }
            let path = units
                .iter()
                .map(|unit| u16::from_le_bytes(*unit))
                .collect::<Vec<_>>();
            if path.contains(&0) {
                return None;
            }
            Request::Open { path }
        }
        REQUEST_READ => {
            let entry = reader.u32()?;
            let cap = reader.u64()?;
            let count = reader.u32()? as usize;
            if count > MAX_KEEP {
                return None;
            }
            let mut keep = Vec::with_capacity(count);
            for _ in 0..count {
                keep.push(reader.u32()?);
            }
            reader.end()?;
            Request::Read { entry, cap, keep }
        }
        _ => return None,
    };
    Some(request)
}

pub fn write_entry(output: &mut impl Write, entry: &EntryInfo) -> io::Result<()> {
    let mut flags = 0;
    flags |= if entry.dir { ENTRY_DIR } else { 0 };
    flags |= if entry.encrypted { ENTRY_ENCRYPTED } else { 0 };
    flags |= if entry.stored { ENTRY_STORED } else { 0 };
    flags |= if entry.crc32.is_some() {
        ENTRY_HAS_CRC
    } else {
        0
    };
    flags |= if entry.blake2.is_some() {
        ENTRY_HAS_BLAKE2
    } else {
        0
    };
    flags |= if entry.packed_size.is_some() {
        ENTRY_HAS_PACKED
    } else {
        0
    };
    flags |= if entry.link { ENTRY_LINK } else { 0 };
    let name = truncate_utf8(&entry.name, MAX_NAME_BYTES);
    let display = truncate_utf8(entry.display.as_deref().unwrap_or_default(), MAX_NAME_BYTES);
    let mut body = Vec::with_capacity(64 + name.len() + display.len());
    body.push(RESPONSE_ENTRY);
    body.extend_from_slice(&entry.index.to_le_bytes());
    body.extend_from_slice(&entry.size.to_le_bytes());
    body.extend_from_slice(&entry.packed_size.unwrap_or(0).to_le_bytes());
    body.extend_from_slice(&entry.crc32.unwrap_or(0).to_le_bytes());
    body.extend_from_slice(&entry.blake2.unwrap_or([0; 32]));
    body.push(flags);
    body.push(entry.unsupported.map_or(0, Unsupported::to_byte));
    body.extend_from_slice(&(name.len() as u32).to_le_bytes());
    body.extend_from_slice(name.as_bytes());
    body.extend_from_slice(&(display.len() as u32).to_le_bytes());
    body.extend_from_slice(display.as_bytes());
    write_frame(output, &body)
}

pub fn write_opened(output: &mut impl Write, info: ArchiveInfo) -> io::Result<()> {
    let mut body = vec![RESPONSE_OPENED, info.version];
    body.push(if info.solid { ARCHIVE_SOLID } else { 0 });
    body.extend_from_slice(&info.entries.to_le_bytes());
    write_frame(output, &body)
}

/// Writes one chunk without copying `bytes` into a frame buffer.
pub fn write_chunk(output: &mut impl Write, entry: u32, bytes: &[u8]) -> io::Result<()> {
    debug_assert!(bytes.len() <= CHUNK_BYTES);
    let length = (1 + 4 + bytes.len()) as u32;
    output.write_all(&length.to_le_bytes())?;
    output.write_all(&[RESPONSE_CHUNK])?;
    output.write_all(&entry.to_le_bytes())?;
    output.write_all(bytes)
}

pub fn write_entry_end(output: &mut impl Write, entry: u32, size: u64) -> io::Result<()> {
    let mut body = vec![RESPONSE_ENTRY_END];
    body.extend_from_slice(&entry.to_le_bytes());
    body.extend_from_slice(&size.to_le_bytes());
    write_frame(output, &body)
}

pub fn write_entry_failed(
    output: &mut impl Write,
    entry: u32,
    code: ErrorCode,
    message: &str,
) -> io::Result<()> {
    let message = truncate_utf8(message, MAX_MESSAGE_BYTES);
    let mut body = vec![RESPONSE_ENTRY_FAILED];
    body.extend_from_slice(&entry.to_le_bytes());
    body.push(code.to_byte());
    body.extend_from_slice(message.as_bytes());
    write_frame(output, &body)
}

pub fn write_progress(output: &mut impl Write) -> io::Result<()> {
    write_frame(output, &[RESPONSE_PROGRESS])
}

pub fn write_done(output: &mut impl Write) -> io::Result<()> {
    write_frame(output, &[RESPONSE_DONE])
}

pub fn write_failed(output: &mut impl Write, code: ErrorCode, message: &str) -> io::Result<()> {
    let message = truncate_utf8(message, MAX_MESSAGE_BYTES);
    let mut body = vec![RESPONSE_FAILED, code.to_byte()];
    body.extend_from_slice(message.as_bytes());
    write_frame(output, &body)
}

/// Decodes a response body; `None` for anything malformed.
pub fn decode_response(body: Vec<u8>) -> Option<Response> {
    let mut reader = Cursor::new(&body);
    let response = match reader.u8()? {
        RESPONSE_ENTRY => {
            let index = reader.u32()?;
            let size = reader.u64()?;
            let packed = reader.u64()?;
            let crc = reader.u32()?;
            let blake2: [u8; 32] = reader.bytes(32)?.try_into().ok()?;
            let flags = reader.u8()?;
            let unsupported = Unsupported::from_byte(reader.u8()?)?;
            let name_len = reader.u32()? as usize;
            if name_len > MAX_NAME_BYTES {
                return None;
            }
            let name = std::str::from_utf8(reader.bytes(name_len)?)
                .ok()?
                .to_owned();
            let display_len = reader.u32()? as usize;
            if display_len > MAX_NAME_BYTES {
                return None;
            }
            let display = std::str::from_utf8(reader.bytes(display_len)?).ok()?;
            reader.end()?;
            Response::Entry(EntryInfo {
                index,
                name,
                display: (!display.is_empty()).then(|| display.to_owned()),
                size,
                packed_size: (flags & ENTRY_HAS_PACKED != 0).then_some(packed),
                crc32: (flags & ENTRY_HAS_CRC != 0).then_some(crc),
                blake2: (flags & ENTRY_HAS_BLAKE2 != 0).then_some(blake2),
                dir: flags & ENTRY_DIR != 0,
                encrypted: flags & ENTRY_ENCRYPTED != 0,
                link: flags & ENTRY_LINK != 0,
                stored: flags & ENTRY_STORED != 0,
                unsupported,
            })
        }
        RESPONSE_OPENED => {
            let version = reader.u8()?;
            let flags = reader.u8()?;
            let entries = reader.u32()?;
            reader.end()?;
            Response::Opened(ArchiveInfo {
                version,
                solid: flags & ARCHIVE_SOLID != 0,
                entries,
            })
        }
        RESPONSE_CHUNK => {
            let entry = reader.u32()?;
            let start = reader.position();
            let mut bytes = body;
            bytes.drain(..start);
            return Some(Response::Chunk { entry, bytes });
        }
        RESPONSE_ENTRY_END => {
            let entry = reader.u32()?;
            let size = reader.u64()?;
            reader.end()?;
            Response::EntryEnd { entry, size }
        }
        RESPONSE_ENTRY_FAILED => {
            let entry = reader.u32()?;
            let code = ErrorCode::from_byte(reader.u8()?)?;
            let message = message_text(reader.rest())?;
            Response::EntryFailed {
                entry,
                code,
                message,
            }
        }
        RESPONSE_PROGRESS => {
            reader.end()?;
            Response::Progress
        }
        RESPONSE_DONE => {
            reader.end()?;
            Response::Done
        }
        RESPONSE_FAILED => {
            let code = ErrorCode::from_byte(reader.u8()?)?;
            let message = message_text(reader.rest())?;
            Response::Failed { code, message }
        }
        _ => return None,
    };
    Some(response)
}

fn message_text(bytes: &[u8]) -> Option<String> {
    if bytes.len() > MAX_MESSAGE_BYTES {
        return None;
    }
    Some(String::from_utf8_lossy(bytes).into_owned())
}

fn truncate_utf8(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

struct Cursor<'a> {
    bytes: &'a [u8],
    position: usize,
}

impl<'a> Cursor<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, position: 0 }
    }

    fn bytes(&mut self, count: usize) -> Option<&'a [u8]> {
        let end = self.position.checked_add(count)?;
        let slice = self.bytes.get(self.position..end)?;
        self.position = end;
        Some(slice)
    }

    fn u8(&mut self) -> Option<u8> {
        Some(self.bytes(1)?[0])
    }

    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.bytes(4)?.try_into().ok()?))
    }

    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.bytes(8)?.try_into().ok()?))
    }

    fn rest(&mut self) -> &'a [u8] {
        let rest = &self.bytes[self.position..];
        self.position = self.bytes.len();
        rest
    }

    fn position(&self) -> usize {
        self.position
    }

    fn end(&self) -> Option<()> {
        (self.position == self.bytes.len()).then_some(())
    }
}
