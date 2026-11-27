use crate::core::plugin::protocol::{
    encode_frame, notification_message, parse_incoming, read_frame_body, read_frame_header,
    request_message, AttachmentSpec, FrameError, Incoming, RpcError, OCTET_STREAM,
};
use crate::core::plugin::protocol_major;
use serde_json::{json, Value};
use std::io::{BufReader, Cursor};

/// A tiny buffer makes header lines and bodies cross `fill_buf` boundaries.
fn reader(bytes: impl Into<Vec<u8>>) -> BufReader<Cursor<Vec<u8>>> {
    BufReader::with_capacity(3, Cursor::new(bytes.into()))
}

#[test]
fn frames_round_trip_with_binary_bodies_that_look_like_headers() {
    let binary: Vec<u8> = b"Content-Length: 5\r\n\r\n"
        .iter()
        .copied()
        .chain(0..=255)
        .collect();
    let mut bytes = encode_frame(None, b"{}");
    bytes.extend(encode_frame(Some(OCTET_STREAM), &binary));
    let mut reader = reader(bytes);

    let header = read_frame_header(&mut reader).unwrap();
    assert_eq!(header.length, 2);
    assert!(!header.is_attachment());
    assert_eq!(
        read_frame_body(&mut reader, header.length, 64).unwrap(),
        b"{}"
    );

    let header = read_frame_header(&mut reader).unwrap();
    assert!(header.is_attachment());
    assert_eq!(
        read_frame_body(&mut reader, header.length, 1024).unwrap(),
        binary
    );

    assert!(matches!(
        read_frame_header(&mut reader),
        Err(FrameError::Eof)
    ));
}

#[test]
fn headers_are_case_insensitive_and_accept_lf_line_endings() {
    let mut reader =
        reader(&b"content-length: 2\ncontent-type: APPLICATION/OCTET-STREAM\nX-Extra: 1\n\nab"[..]);
    let header = read_frame_header(&mut reader).unwrap();
    assert_eq!(header.length, 2);
    assert!(header.is_attachment());
    assert_eq!(read_frame_body(&mut reader, 2, 2).unwrap(), b"ab");
}

#[test]
fn malformed_headers_are_rejected() {
    let too_many_lines = "X-A: 1\r\n".repeat(17) + "Content-Length: 0\r\n\r\n";
    let long_line = format!("X-Long: {}\r\nContent-Length: 0\r\n\r\n", "a".repeat(2000));
    let cases: [(&str, &[u8]); 7] = [
        (
            "duplicate length",
            b"Content-Length: 2\r\nContent-Length: 2\r\n\r\nab",
        ),
        ("missing length", b"\r\n{}"),
        ("non-numeric length", b"Content-Length: two\r\n\r\n"),
        ("no colon", b"not a frame\r\n\r\n"),
        ("eof inside header", b"Content-Length: 2\r\n"),
        ("too many lines", too_many_lines.as_bytes()),
        ("line too long", long_line.as_bytes()),
    ];
    for (label, bytes) in cases {
        let result = read_frame_header(&mut reader(bytes));
        assert!(
            matches!(result, Err(FrameError::Malformed(_))),
            "{label}: {result:?}"
        );
    }
}

#[test]
fn oversized_and_truncated_bodies_are_rejected() {
    assert!(matches!(
        read_frame_body(&mut Cursor::new(b"abc".to_vec()), 10, 5),
        Err(FrameError::TooLarge {
            length: 10,
            limit: 5
        })
    ));
    assert!(matches!(
        read_frame_body(&mut Cursor::new(b"abc".to_vec()), 5, 10),
        Err(FrameError::Malformed(_))
    ));
}

fn parse(message: Value) -> Result<Incoming, String> {
    parse_incoming(&serde_json::to_vec(&message).unwrap())
}

#[test]
fn incoming_messages_are_classified() {
    assert_eq!(
        parse(json!({"jsonrpc": "2.0", "id": 3, "result": {"title": "a"}})),
        Ok(Incoming::Response {
            id: 3,
            outcome: Ok(json!({"title": "a"})),
            attachment: None,
        })
    );
    assert_eq!(
        parse(json!({"jsonrpc": "2.0", "id": 4, "result": null})),
        Ok(Incoming::Response {
            id: 4,
            outcome: Ok(Value::Null),
            attachment: None,
        })
    );
    assert_eq!(
        parse(json!({
            "jsonrpc": "2.0", "id": 5,
            "result": {"attachment": {"length": 12, "mediaType": "image/png"}},
        })),
        Ok(Incoming::Response {
            id: 5,
            outcome: Ok(json!({"attachment": {"length": 12, "mediaType": "image/png"}})),
            attachment: Some(AttachmentSpec {
                length: 12,
                media_type: "image/png".into(),
            }),
        })
    );
    assert_eq!(
        parse(json!({
            "jsonrpc": "2.0", "id": 6,
            "error": {"code": -1, "message": "m", "data": {"retryable": true, "userMessage": "u"}},
        })),
        Ok(Incoming::Response {
            id: 6,
            outcome: Err(RpcError {
                code: -1,
                message: "m".into(),
                retryable: true,
                user_message: Some("u".into()),
            }),
            attachment: None,
        })
    );
    assert_eq!(
        parse(json!({"jsonrpc": "2.0", "id": "p1", "method": "host/x"})),
        Ok(Incoming::Request {
            id: json!("p1"),
            method: "host/x".into(),
        })
    );
    assert_eq!(
        parse(json!({"jsonrpc": "2.0", "method": "$/log", "params": {}})),
        Ok(Incoming::Notification {
            method: "$/log".into()
        })
    );
    assert_eq!(
        parse(json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": "x"}})),
        Ok(Incoming::Unroutable)
    );
}

#[test]
fn invalid_messages_are_rejected() {
    let cases = [
        json!({"id": 1, "result": 1}),
        json!({"jsonrpc": "1.0", "id": 1, "result": 1}),
        json!({"jsonrpc": "2.0", "id": "text", "result": 1}),
        json!({"jsonrpc": "2.0", "id": 1}),
        json!({"jsonrpc": "2.0", "result": 1}),
        json!({"jsonrpc": "2.0", "id": 1, "result": {"attachment": {"length": 3}}}),
        json!({"jsonrpc": "2.0", "id": 1, "error": {"message": "no code"}}),
        json!([1, 2]),
    ];
    for case in cases {
        assert!(parse(case.clone()).is_err(), "{case}");
    }
    assert!(parse_incoming(b"{not json").is_err());
}

#[test]
fn outgoing_messages_omit_null_params() {
    let request = request_message(7, "shutdown", Value::Null);
    assert_eq!(
        request,
        json!({"jsonrpc": "2.0", "id": 7, "method": "shutdown"})
    );
    let notification = notification_message("source/prefetch", json!({"indices": [1]}));
    assert_eq!(
        notification,
        json!({"jsonrpc": "2.0", "method": "source/prefetch", "params": {"indices": [1]}})
    );
}

#[test]
fn protocol_major_reads_the_leading_number() {
    assert_eq!(protocol_major("1"), Some(1));
    assert_eq!(protocol_major("1.4"), Some(1));
    assert_eq!(protocol_major(" 2 "), Some(2));
    assert_eq!(protocol_major(""), None);
    assert_eq!(protocol_major("v1"), None);
    assert_eq!(protocol_major("-1"), None);
}
