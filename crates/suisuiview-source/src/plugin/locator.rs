//! Virtual paths for books opened through a remote plugin source.
//!
//! The app carries book locations as `PathBuf` (open requests, history,
//! bookmarks, `known_paths`). A remote plugin book uses the virtual path
//! `suisui-plugin:<plugin-id>/<source-id>/<percent-encoded locator>`, so the
//! existing plumbing stores and compares it unchanged. Code that touches the
//! filesystem checks `is_virtual_book_path` first. File-backed plugin books
//! keep their real path.

use std::path::{Path, PathBuf};

pub const VIRTUAL_PATH_SCHEME: &str = "suisui-plugin:";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteBookLocation {
    pub plugin_id: String,
    pub source_id: String,
    /// The plugin's own locator string, decoded.
    pub locator: String,
}

impl RemoteBookLocation {
    pub fn to_path(&self) -> PathBuf {
        PathBuf::from(format!(
            "{VIRTUAL_PATH_SCHEME}{}/{}/{}",
            self.plugin_id,
            self.source_id,
            percent_encode(&self.locator)
        ))
    }

    pub fn parse(path: &Path) -> Option<Self> {
        let text = path.to_str()?;
        let rest = text.strip_prefix(VIRTUAL_PATH_SCHEME)?;
        let mut parts = rest.splitn(3, '/');
        let plugin_id = parts.next()?;
        let source_id = parts.next()?;
        let locator = percent_decode(parts.next()?)?;
        if plugin_id.is_empty() || source_id.is_empty() || locator.is_empty() {
            return None;
        }
        Some(Self {
            plugin_id: plugin_id.to_owned(),
            source_id: source_id.to_owned(),
            locator,
        })
    }
}

/// Whether `path` is a plugin virtual path rather than a filesystem path.
pub fn is_virtual_book_path(path: &Path) -> bool {
    path.to_str()
        .is_some_and(|text| text.starts_with(VIRTUAL_PATH_SCHEME))
}

/// Encode everything except RFC 3986 unreserved characters, so the locator
/// never contains a path separator or a character Windows rejects.
fn percent_encode(text: &str) -> String {
    let mut encoded = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hex = text.get(index + 1..index + 3)?;
            decoded.push(u8::from_str_radix(hex, 16).ok()?);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded).ok()
}
