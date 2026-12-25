//! Wire format shared by the host and plugins.
//!
//! Each frame is LSP-style: `Content-Length: N` (plus an optional
//! `Content-Type`) header lines, a blank line, then N body bytes. JSON frames
//! carry JSON-RPC 2.0 messages. A result that returns bytes contains
//! `"attachment": {"length": N, "mediaType": "..."}` and is followed by exactly
//! one `application/octet-stream` frame of N bytes, so image bytes are never
//! base64-encoded.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::io::{self, BufRead, Read};

pub const JSON_RPC_VERSION: &str = "2.0";
pub const OCTET_STREAM: &str = "application/octet-stream";
/// Upper bound for one JSON frame. Book listings and catalog pages stay far
/// below it; the bound keeps a broken plugin from exhausting memory.
pub const MAX_JSON_FRAME_BYTES: usize = 16 * 1024 * 1024;
const MAX_HEADER_LINE_BYTES: usize = 1024;
const MAX_HEADER_LINES: usize = 16;

pub const PARSE_ERROR: i64 = -32700;
pub const INVALID_REQUEST: i64 = -32600;
pub const METHOD_NOT_FOUND: i64 = -32601;
/// Same code as LSP `RequestCancelled`.
pub const REQUEST_CANCELLED: i64 = -32800;

pub mod method {
    pub const INITIALIZE: &str = "initialize";
    pub const SHUTDOWN: &str = "shutdown";
    pub const EXIT: &str = "exit";
    pub const CANCEL_REQUEST: &str = "$/cancelRequest";
    pub const SOURCE_OPEN: &str = "source/open";
    pub const SOURCE_READ_PAGE: &str = "source/readPage";
    pub const SOURCE_READ_PREFIX: &str = "source/readPrefix";
    pub const SOURCE_PREFETCH: &str = "source/prefetch";
    pub const SOURCE_ADJACENT: &str = "source/adjacent";
    pub const SOURCE_CLOSE: &str = "source/close";
    pub const CATALOG_DESCRIBE: &str = "catalog/describe";
    pub const CATALOG_LIST: &str = "catalog/list";
    pub const CATALOG_READ_THUMBNAIL: &str = "catalog/readThumbnail";
    pub const CATALOG_RUN_BUTTON: &str = "catalog/runButton";
    pub const ACTION_RUN: &str = "action/run";
}

#[derive(Debug)]
pub enum FrameError {
    /// The stream ended cleanly between frames.
    Eof,
    Io(io::Error),
    Malformed(String),
    TooLarge {
        length: usize,
        limit: usize,
    },
}

impl std::fmt::Display for FrameError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Eof => formatter.write_str("end of stream"),
            Self::Io(error) => write!(formatter, "I/O error: {error}"),
            Self::Malformed(reason) => write!(formatter, "malformed frame: {reason}"),
            Self::TooLarge { length, limit } => {
                write!(
                    formatter,
                    "frame of {length} bytes exceeds the {limit}-byte limit"
                )
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameHeader {
    pub length: usize,
    pub content_type: Option<String>,
}

impl FrameHeader {
    pub fn is_attachment(&self) -> bool {
        self.content_type
            .as_deref()
            .is_some_and(|content_type| content_type.eq_ignore_ascii_case(OCTET_STREAM))
    }
}

/// Encode one frame. JSON frames omit `Content-Type`.
pub fn encode_frame(content_type: Option<&str>, body: &[u8]) -> Vec<u8> {
    let mut frame = format!("Content-Length: {}\r\n", body.len());
    if let Some(content_type) = content_type {
        frame.push_str("Content-Type: ");
        frame.push_str(content_type);
        frame.push_str("\r\n");
    }
    frame.push_str("\r\n");
    let mut frame = frame.into_bytes();
    frame.extend_from_slice(body);
    frame
}

pub fn encode_json_frame(message: &Value) -> Vec<u8> {
    let body = serde_json::to_vec(message).expect("serializing a JSON value cannot fail");
    encode_frame(None, &body)
}

/// Read the header block of the next frame. Header names are
/// case-insensitive, unknown headers are ignored, and both CRLF and LF line
/// endings are accepted.
pub fn read_frame_header(reader: &mut impl BufRead) -> Result<FrameHeader, FrameError> {
    let mut length = None;
    let mut content_type = None;
    let mut lines = 0;
    loop {
        let Some(line) = read_header_line(reader)? else {
            return Err(if lines == 0 {
                FrameError::Eof
            } else {
                FrameError::Malformed("stream ended inside a header".into())
            });
        };
        if line.is_empty() {
            break;
        }
        lines += 1;
        if lines > MAX_HEADER_LINES {
            return Err(FrameError::Malformed("too many header lines".into()));
        }
        let Some((name, value)) = line.split_once(':') else {
            return Err(FrameError::Malformed("header line without a colon".into()));
        };
        let name = name.trim();
        let value = value.trim();
        if name.eq_ignore_ascii_case("content-length") {
            if length.is_some() {
                return Err(FrameError::Malformed("duplicate Content-Length".into()));
            }
            let parsed = value
                .parse::<usize>()
                .map_err(|_| FrameError::Malformed("invalid Content-Length".into()))?;
            length = Some(parsed);
        } else if name.eq_ignore_ascii_case("content-type") {
            content_type = Some(value.to_owned());
        }
    }
    let length = length.ok_or_else(|| FrameError::Malformed("missing Content-Length".into()))?;
    Ok(FrameHeader {
        length,
        content_type,
    })
}

/// Read a frame body of `length` bytes after checking it against `limit`.
/// The buffer grows as bytes arrive, so a header that lies about its length
/// does not commit the whole allocation up front.
pub fn read_frame_body(
    reader: &mut impl Read,
    length: usize,
    limit: usize,
) -> Result<Vec<u8>, FrameError> {
    if length > limit {
        return Err(FrameError::TooLarge { length, limit });
    }
    let mut body = Vec::with_capacity(length.min(1024 * 1024));
    reader
        .take(length as u64)
        .read_to_end(&mut body)
        .map_err(FrameError::Io)?;
    if body.len() != length {
        return Err(FrameError::Malformed(
            "stream ended inside a frame body".into(),
        ));
    }
    Ok(body)
}

fn read_header_line(reader: &mut impl BufRead) -> Result<Option<String>, FrameError> {
    let mut line = Vec::new();
    loop {
        let available = match reader.fill_buf() {
            Ok(available) => available,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(FrameError::Io(error)),
        };
        if available.is_empty() {
            if line.is_empty() {
                return Ok(None);
            }
            return Err(FrameError::Malformed("stream ended inside a header".into()));
        }
        let newline = available.iter().position(|byte| *byte == b'\n');
        let take = newline.unwrap_or(available.len());
        line.extend_from_slice(&available[..take]);
        reader.consume(newline.map_or(take, |position| position + 1));
        if line.len() > MAX_HEADER_LINE_BYTES {
            return Err(FrameError::Malformed("header line too long".into()));
        }
        if newline.is_some() {
            break;
        }
    }
    if line.last() == Some(&b'\r') {
        line.pop();
    }
    String::from_utf8(line)
        .map(Some)
        .map_err(|_| FrameError::Malformed("header line is not UTF-8".into()))
}

/// JSON-RPC error object returned by a plugin. `data.retryable` and
/// `data.userMessage` are the only fields the host interprets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    pub retryable: bool,
    pub user_message: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachmentSpec {
    pub length: usize,
    pub media_type: String,
}

/// A decoded message from a plugin.
#[derive(Debug, Clone, PartialEq)]
pub enum Incoming {
    Response {
        id: u64,
        outcome: Result<Value, RpcError>,
        attachment: Option<AttachmentSpec>,
    },
    /// A plugin-to-host request. v1 defines none, so the host answers
    /// `METHOD_NOT_FOUND`.
    Request {
        id: Value,
        method: String,
    },
    Notification {
        method: String,
    },
    /// An error response with a null id: the plugin could not parse one of the
    /// host's messages. The affected request times out.
    Unroutable,
}

pub fn parse_incoming(body: &[u8]) -> Result<Incoming, String> {
    let value: Value =
        serde_json::from_slice(body).map_err(|error| format!("invalid JSON: {error}"))?;
    let Value::Object(message) = value else {
        return Err("message is not a JSON object".into());
    };
    if message.get("jsonrpc").and_then(Value::as_str) != Some(JSON_RPC_VERSION) {
        return Err("missing \"jsonrpc\": \"2.0\"".into());
    }
    if let Some(method) = message.get("method") {
        let method = method
            .as_str()
            .ok_or("\"method\" is not a string")?
            .to_owned();
        return Ok(match message.get("id") {
            Some(id) if !id.is_null() => Incoming::Request {
                id: id.clone(),
                method,
            },
            _ => Incoming::Notification { method },
        });
    }
    let id = match message.get("id") {
        None => return Err("response without an id".into()),
        Some(Value::Null) => return Ok(Incoming::Unroutable),
        Some(id) => id.as_u64().ok_or("response id is not a host request id")?,
    };
    if let Some(error) = message.get("error") {
        return Ok(Incoming::Response {
            id,
            outcome: Err(parse_rpc_error(error)?),
            attachment: None,
        });
    }
    let Some(result) = message.get("result") else {
        return Err("response has neither \"result\" nor \"error\"".into());
    };
    let attachment = match result.get("attachment") {
        None | Some(Value::Null) => None,
        Some(spec) => Some(parse_attachment_spec(spec)?),
    };
    Ok(Incoming::Response {
        id,
        outcome: Ok(result.clone()),
        attachment,
    })
}

fn parse_rpc_error(error: &Value) -> Result<RpcError, String> {
    let code = error
        .get("code")
        .and_then(Value::as_i64)
        .ok_or("error object without an integer code")?;
    let message = error
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let data = error.get("data");
    Ok(RpcError {
        code,
        message,
        retryable: data
            .and_then(|data| data.get("retryable"))
            .and_then(Value::as_bool)
            .unwrap_or(false),
        user_message: data
            .and_then(|data| data.get("userMessage"))
            .and_then(Value::as_str)
            .map(str::to_owned),
    })
}

fn parse_attachment_spec(spec: &Value) -> Result<AttachmentSpec, String> {
    let length = spec
        .get("length")
        .and_then(Value::as_u64)
        .ok_or("attachment without an integer length")?;
    let media_type = spec
        .get("mediaType")
        .and_then(Value::as_str)
        .filter(|media_type| !media_type.trim().is_empty())
        .ok_or("attachment without a mediaType")?
        .to_owned();
    Ok(AttachmentSpec {
        length: usize::try_from(length).map_err(|_| "attachment length overflows")?,
        media_type,
    })
}

pub fn request_message(id: u64, method: &str, params: Value) -> Value {
    let mut message = envelope();
    message.insert("id".into(), id.into());
    message.insert("method".into(), method.into());
    if !params.is_null() {
        message.insert("params".into(), params);
    }
    Value::Object(message)
}

pub fn notification_message(method: &str, params: Value) -> Value {
    let mut message = envelope();
    message.insert("method".into(), method.into());
    if !params.is_null() {
        message.insert("params".into(), params);
    }
    Value::Object(message)
}

pub fn result_message(id: Value, result: Value) -> Value {
    let mut message = envelope();
    message.insert("id".into(), id);
    message.insert("result".into(), result);
    Value::Object(message)
}

pub fn error_message(id: Value, code: i64, text: &str) -> Value {
    let mut message = envelope();
    message.insert("id".into(), id);
    message.insert(
        "error".into(),
        serde_json::json!({ "code": code, "message": text }),
    );
    Value::Object(message)
}

fn envelope() -> Map<String, Value> {
    let mut message = Map::new();
    message.insert("jsonrpc".into(), JSON_RPC_VERSION.into());
    message
}

/// `initialize` parameters. The host overwrites `max_attachment_bytes` with
/// its configured cap so the plugin is told the limit that is enforced.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InitializeParams {
    pub protocol: String,
    pub host: HostInfo,
    pub locale: String,
    pub image_media_types: Vec<String>,
    pub max_attachment_bytes: u64,
    pub settings: Map<String, Value>,
}

impl InitializeParams {
    pub fn new(
        locale: impl Into<String>,
        image_media_types: Vec<String>,
        settings: Map<String, Value>,
    ) -> Self {
        Self {
            protocol: super::PROTOCOL_VERSION.into(),
            host: HostInfo {
                name: "SuiSuiView".into(),
                version: env!("CARGO_PKG_VERSION").into(),
            },
            locale: locale.into(),
            image_media_types,
            max_attachment_bytes: 0,
            settings,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct HostInfo {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub version: String,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct InitializeResult {
    pub protocol: String,
    #[serde(default)]
    pub plugin: HostInfo,
    #[serde(default)]
    pub capabilities: Capabilities,
}

#[derive(Debug, Clone, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Capabilities {
    #[serde(default)]
    pub sources: Vec<String>,
    #[serde(default)]
    pub catalogs: Vec<String>,
    #[serde(default)]
    pub prefetch: bool,
    #[serde(default)]
    pub thumbnails: bool,
}
