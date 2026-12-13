use super::fake::{serve, FakeIo, FakeLauncher, FakeStats};
use super::wait_for;
use crate::plugin::host::{HostConfig, PluginError, PluginHost};
use crate::plugin::protocol::{method, InitializeParams, METHOD_NOT_FOUND};
use crate::source::plugin::{plugin_book_id, OpenIntent, PluginBookSource};
use crate::source::{BookSource, PageReadSourceKind, SourceError};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

const LONG: Duration = Duration::from_secs(5);

fn fake_host(behavior: impl Fn(FakeIo) + Send + Sync + 'static) -> (Arc<PluginHost>, FakeStats) {
    let (launcher, stats) = FakeLauncher::new(behavior);
    let params = InitializeParams::new("en-US", vec!["image/png".into()], serde_json::Map::new());
    let config = HostConfig {
        restart_backoff: Duration::ZERO,
        ..HostConfig::default()
    };
    (
        Arc::new(PluginHost::new(Box::new(launcher), params, config)),
        stats,
    )
}

/// A three-page book whose page `i` is four bytes of value `i`.
fn book_plugin(open_result: Value) -> impl Fn(FakeIo) + Send + Sync + 'static {
    move |io| {
        let open_result = open_result.clone();
        serve(io, move |io, message| {
            let id = &message["id"];
            match message["method"].as_str() {
                Some(method::SOURCE_OPEN) => io.reply(id, open_result.clone()),
                Some(method::SOURCE_READ_PAGE) => {
                    let index = message["params"]["index"].as_u64().unwrap() as u8;
                    io.reply_attachment(id, json!({}), "image/png", &[index; 4]);
                }
                Some(method::SOURCE_READ_PREFIX) => {
                    io.reply_error(id, METHOD_NOT_FOUND, "not implemented", Value::Null)
                }
                _ => {}
            }
        })
    }
}

fn three_pages() -> Value {
    json!({
        "bookKey": "k1",
        "stableId": "stable-1",
        "title": "Synthetic",
        "pages": [
            { "name": "001.png", "byteSize": 4 },
            { "name": "002.png" },
            { "name": "003.png", "displayName": "third" }
        ]
    })
}

fn open(host: &Arc<PluginHost>) -> Result<PluginBookSource, SourceError> {
    PluginBookSource::open(
        Arc::clone(host),
        "fake",
        "post",
        "board/1",
        PathBuf::from("suisui-plugin:fake/post/board%2F1"),
    )
}

#[test]
fn an_opened_book_exposes_pages_and_reads_their_bytes() {
    let (host, stats) = fake_host(book_plugin(three_pages()));
    let book = open(&host).unwrap();

    assert_eq!(book.book_id(), plugin_book_id("fake", "stable-1"));
    assert_ne!(book.book_id(), plugin_book_id("other", "stable-1"));
    assert_eq!(book.title(), "Synthetic");
    assert_eq!(book.page_count(), 3);
    assert_eq!(book.page_name(0), Some("001.png"));
    assert_eq!(book.page_display_name(2).as_deref(), Some("third"));
    assert_eq!(
        book.page_display_path(2).as_deref(),
        Some("Synthetic::third")
    );
    assert_eq!(book.page_byte_size(0), Some(4));
    assert_eq!(book.page_byte_size(1), None);
    assert_eq!(
        book.page_read_hint(1).unwrap().source_kind,
        PageReadSourceKind::Plugin
    );
    assert_eq!(book.read_page(1).unwrap(), vec![1; 4]);
    assert!(matches!(
        book.read_page(3),
        Err(SourceError::InvalidPage {
            index: 3,
            page_count: 3
        })
    ));

    let open_request = &stats.received_method(method::SOURCE_OPEN)[0];
    assert_eq!(
        open_request["params"],
        json!({ "sourceId": "post", "locator": "board/1" })
    );
    let read_request = &stats.received_method(method::SOURCE_READ_PAGE)[0];
    assert_eq!(
        read_request["params"],
        json!({ "bookKey": "k1", "index": 1, "variant": "original" })
    );
}

#[test]
fn a_missing_read_prefix_falls_back_to_the_whole_page() {
    let (host, _) = fake_host(book_plugin(three_pages()));
    let book = open(&host).unwrap();
    assert_eq!(book.read_page_prefix(2, 2).unwrap(), vec![2, 2]);
}

#[test]
fn reads_hint_the_next_pages_and_dropping_the_book_closes_it() {
    let (host, stats) = fake_host(book_plugin(three_pages()));
    let book = open(&host).unwrap();
    book.read_page(0).unwrap();
    assert!(wait_for(LONG, || !stats
        .received_method(method::SOURCE_PREFETCH)
        .is_empty()));
    let prefetch = &stats.received_method(method::SOURCE_PREFETCH)[0];
    assert_eq!(
        prefetch["params"],
        json!({ "bookKey": "k1", "indices": [1, 2] })
    );

    // Reading a page that was already hinted sends nothing new.
    book.read_page(1).unwrap();
    drop(book);
    assert!(wait_for(LONG, || !stats
        .received_method(method::SOURCE_CLOSE)
        .is_empty()));
    assert_eq!(stats.received_method(method::SOURCE_PREFETCH).len(), 1);
    let close = &stats.received_method(method::SOURCE_CLOSE)[0];
    assert_eq!(close["params"], json!({ "bookKey": "k1" }));
}

#[test]
fn invalid_books_are_rejected() {
    let cases = [
        (
            "repeated names",
            json!({ "bookKey": 1, "stableId": "s", "pages": [{ "name": "a" }, { "name": "a" }] }),
        ),
        (
            "empty name",
            json!({ "bookKey": 1, "stableId": "s", "pages": [{ "name": "" }] }),
        ),
        (
            "null key",
            json!({ "bookKey": null, "stableId": "s", "pages": [{ "name": "a" }] }),
        ),
        (
            "blank stable id",
            json!({ "bookKey": 1, "stableId": " ", "pages": [{ "name": "a" }] }),
        ),
        ("no pages field", json!({ "bookKey": 1, "stableId": "s" })),
    ];
    for (label, result) in cases {
        let (host, _) = fake_host(book_plugin(result));
        let error = open(&host).err();
        assert!(
            matches!(error, Some(SourceError::Unsupported(_))),
            "{label}: {error:?}"
        );
    }
    let (host, _) = fake_host(book_plugin(
        json!({ "bookKey": 1, "stableId": "s", "pages": [] }),
    ));
    assert!(matches!(open(&host), Err(SourceError::NoPages(_))));
}

#[test]
fn a_book_without_a_title_falls_back_to_the_locator() {
    let mut result = three_pages();
    result["title"] = json!("");
    let (host, _) = fake_host(book_plugin(result));
    assert_eq!(open(&host).unwrap().title(), "board/1");
}

#[test]
fn plugin_errors_reach_the_caller_with_their_user_message() {
    let (host, _) = fake_host(|io| {
        serve(io, |io, message| {
            io.reply_error(
                &message["id"],
                -1,
                "gone",
                json!({ "userMessage": "삭제된 게시글입니다" }),
            )
        })
    });
    let error = open(&host).err().unwrap();
    assert!(matches!(
        &error,
        SourceError::Plugin(PluginError::Remote(remote)) if remote.code == -1
    ));
    assert_eq!(error.to_string(), "삭제된 게시글입니다");
}

/// Each process issues its own book key and rejects keys from other
/// processes, as a real plugin would after a restart. Page names come from
/// `names` so a test can change the book between processes.
fn restarting_plugin(
    names: Arc<std::sync::Mutex<Vec<&'static str>>>,
) -> impl Fn(FakeIo) + Send + Sync + 'static {
    let launches = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    move |io| {
        let key = format!(
            "process-{}",
            launches.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
        );
        let names = Arc::clone(&names);
        serve(io, move |io, message| {
            let id = &message["id"];
            match message["method"].as_str() {
                Some(method::SOURCE_OPEN) => {
                    let pages: Vec<Value> = names
                        .lock()
                        .unwrap()
                        .iter()
                        .map(|name| json!({ "name": name }))
                        .collect();
                    io.reply(
                        id,
                        json!({ "bookKey": key, "stableId": "s", "title": "t", "pages": pages }),
                    );
                }
                Some(method::SOURCE_READ_PAGE) if message["params"]["bookKey"] == key.as_str() => {
                    io.reply_attachment(id, json!({}), "image/png", key.as_bytes())
                }
                Some(method::SOURCE_READ_PAGE) => {
                    io.reply_error(id, -1, "unknown book key", Value::Null)
                }
                _ => {}
            }
        })
    }
}

#[test]
fn a_book_reopens_itself_after_the_plugin_restarts() {
    let names = Arc::new(std::sync::Mutex::new(vec!["001.png", "002.png"]));
    let (host, stats) = fake_host(restarting_plugin(Arc::clone(&names)));
    let book = open(&host).unwrap();
    assert_eq!(book.read_page(0).unwrap(), b"process-0");

    // The process dies; the next read starts a new one, reopens the book by
    // its locator and reads with the new key.
    assert!(host.request("fake/crash", Value::Null, LONG).is_err());
    assert_eq!(book.read_page(1).unwrap(), b"process-1");
    assert_eq!(stats.launches(), 2);
    assert_eq!(stats.received_method(method::SOURCE_OPEN).len(), 2);
    let reopen = &stats.received_method(method::SOURCE_OPEN)[1];
    assert_eq!(
        reopen["params"],
        json!({ "sourceId": "post", "locator": "board/1" })
    );

    // An orderly stop (a settings change restarts plugins) behaves the same.
    host.stop();
    assert_eq!(book.read_page(0).unwrap(), b"process-2");
}

#[test]
fn a_preview_open_says_so_and_keeps_saying_so_when_reopened() {
    let names = Arc::new(std::sync::Mutex::new(vec!["001.png", "002.png"]));
    let (host, stats) = fake_host(restarting_plugin(Arc::clone(&names)));
    let book = PluginBookSource::open_with_intent(
        Arc::clone(&host),
        "fake",
        "post",
        "board/1",
        PathBuf::from("suisui-plugin:fake/post/board%2F1"),
        OpenIntent::Preview,
    )
    .unwrap();
    assert_eq!(book.read_page(0).unwrap(), b"process-0");
    assert!(host.request("fake/crash", Value::Null, LONG).is_err());
    assert_eq!(book.read_page(1).unwrap(), b"process-1");
    let opens = stats.received_method(method::SOURCE_OPEN);
    assert_eq!(opens.len(), 2);
    for open in &opens {
        assert_eq!(
            open["params"],
            json!({ "sourceId": "post", "locator": "board/1", "intent": "preview" })
        );
    }
}

#[test]
fn a_book_whose_pages_changed_in_the_new_process_asks_to_be_opened_again() {
    let names = Arc::new(std::sync::Mutex::new(vec!["001.png", "002.png"]));
    let (host, _) = fake_host(restarting_plugin(Arc::clone(&names)));
    let book = open(&host).unwrap();
    *names.lock().unwrap() = vec!["001.png", "new.png"];
    host.stop();
    let error = book.read_page(0).unwrap_err();
    assert!(
        matches!(&error, SourceError::Unsupported(message) if message.contains("open it again")),
        "{error:?}"
    );
}

#[test]
fn missing_read_prefix_is_cached_without_repeating_rpc() {
    let (host, stats) = fake_host(book_plugin(three_pages()));
    let book = open(&host).unwrap();
    assert!(book.reads_page_prefix_cheaply());
    assert_eq!(book.read_page_prefix(0, 2).unwrap(), vec![0, 0]);
    assert!(!book.reads_page_prefix_cheaply());
    assert_eq!(book.read_page_prefix(1, 2).unwrap(), vec![1, 1]);
    assert_eq!(stats.received_method(method::SOURCE_READ_PREFIX).len(), 1);
}

#[test]
fn prefetch_window_resets_after_jumping_backward() {
    let (host, stats) = fake_host(book_plugin(three_pages()));
    let book = open(&host).unwrap();
    book.read_page(2).unwrap();
    book.read_page(0).unwrap();
    assert!(wait_for(LONG, || !stats
        .received_method(method::SOURCE_PREFETCH)
        .is_empty()));
    let prefetch = &stats.received_method(method::SOURCE_PREFETCH)[0];
    assert_eq!(
        prefetch["params"],
        json!({ "bookKey": "k1", "indices": [1, 2] })
    );
}
