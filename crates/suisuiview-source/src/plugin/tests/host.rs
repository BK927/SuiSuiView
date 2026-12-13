use super::fake::{echo, handshake_result, serve, FakeIo, FakeLauncher, FakeStats};
use super::wait_for;
use crate::plugin::host::{HostConfig, PluginError, PluginHost, PluginStatus};
use crate::plugin::protocol::{method, InitializeParams, RpcError};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const SHORT: Duration = Duration::from_millis(200);
const LONG: Duration = Duration::from_secs(5);

fn config() -> HostConfig {
    HostConfig {
        handshake_timeout: Duration::from_secs(2),
        shutdown_grace: Duration::from_millis(500),
        max_in_flight: 4,
        max_attachment_bytes: 1024 * 1024,
        restart_backoff: Duration::ZERO,
        max_restart_backoff: Duration::ZERO,
        max_failures: 3,
        stderr_tail_bytes: 1024,
    }
}

fn host(behavior: impl Fn(FakeIo) + Send + Sync + 'static) -> (PluginHost, FakeStats) {
    host_with(config(), behavior)
}

fn host_with(
    config: HostConfig,
    behavior: impl Fn(FakeIo) + Send + Sync + 'static,
) -> (PluginHost, FakeStats) {
    let (launcher, stats) = FakeLauncher::new(behavior);
    let params = InitializeParams::new(
        "ko-KR",
        vec!["image/png".into(), "image/webp".into()],
        serde_json::Map::new(),
    );
    (PluginHost::new(Box::new(launcher), params, config), stats)
}

#[test]
fn the_first_request_starts_the_plugin_and_later_ones_reuse_it() {
    let (host, stats) = host(echo);
    assert_eq!(host.status(), PluginStatus::NotRunning);

    let reply = host.request("test/echo", json!({"n": 1}), LONG).unwrap();
    assert_eq!(reply.result, json!({"n": 1}));
    assert_eq!(reply.attachment, None);
    assert_eq!(host.status(), PluginStatus::Running);

    let handshake = host.handshake().unwrap();
    assert_eq!(handshake.plugin.name, "fake");
    assert_eq!(handshake.capabilities.sources, ["fake"]);
    assert!(handshake.capabilities.prefetch);

    host.request("test/echo", json!(2), LONG).unwrap();
    assert_eq!(stats.launches(), 1);
}

#[test]
fn initialize_tells_the_plugin_the_enforced_attachment_cap() {
    let (host, stats) = host_with(
        HostConfig {
            max_attachment_bytes: 4096,
            ..config()
        },
        echo,
    );
    host.request("test/echo", Value::Null, LONG).unwrap();

    let initialize = &stats.received_method(method::INITIALIZE)[0];
    let params = &initialize["params"];
    assert_eq!(params["protocol"], "1");
    assert_eq!(params["host"]["name"], "SuiSuiView");
    assert_eq!(params["locale"], "ko-KR");
    assert_eq!(
        params["imageMediaTypes"],
        json!(["image/png", "image/webp"])
    );
    assert_eq!(params["maxAttachmentBytes"], 4096);
}

#[test]
fn attachments_arrive_as_raw_bytes_and_keep_the_stream_in_sync() {
    let page: Vec<u8> = b"\r\n\r\nContent-Length: 3\r\n\r\n"
        .iter()
        .copied()
        .chain(0..=255)
        .collect();
    let expected = page.clone();
    let (host, _) = host(move |io| {
        serve(io, |io, message| match message["method"].as_str() {
            Some("test/page") => {
                io.reply_attachment(&message["id"], json!({"index": 0}), "image/png", &page)
            }
            _ => io.reply(&message["id"], message["params"].clone()),
        })
    });

    let reply = host.request("test/page", Value::Null, LONG).unwrap();
    let attachment = reply.attachment.unwrap();
    assert_eq!(attachment.media_type, "image/png");
    assert_eq!(attachment.bytes, expected);
    assert_eq!(reply.result["index"], 0);

    let after = host.request("test/echo", json!("after"), LONG).unwrap();
    assert_eq!(after.result, json!("after"));
}

#[test]
fn plugin_errors_keep_their_user_message_and_the_process() {
    let (host, stats) = host(|io| {
        serve(io, |io, message| {
            io.reply_error(
                &message["id"],
                -1,
                "login required",
                json!({"retryable": true, "userMessage": "로그인이 필요합니다"}),
            )
        })
    });

    let error = host.request("test/fail", Value::Null, LONG).unwrap_err();
    assert_eq!(
        error,
        PluginError::Remote(RpcError {
            code: -1,
            message: "login required".into(),
            retryable: true,
            user_message: Some("로그인이 필요합니다".into()),
        })
    );
    assert_eq!(error.to_string(), "로그인이 필요합니다");
    assert_eq!(host.status(), PluginStatus::Running);
    assert_eq!(stats.launches(), 1);
}

/// Requests named `test/hang` never get an answer; everything else echoes.
fn hang_or_echo(io: FakeIo) {
    serve(io, |io, message| {
        if message["method"] != "test/hang" && !message["id"].is_null() {
            io.reply(&message["id"], message["params"].clone());
        }
    });
}

#[test]
fn a_missed_deadline_times_out_and_cancels_the_request() {
    let (host, stats) = host(hang_or_echo);
    host.request("test/echo", Value::Null, LONG).unwrap();

    let started = Instant::now();
    let error = host.request("test/hang", Value::Null, SHORT).unwrap_err();
    assert_eq!(error, PluginError::Timeout);
    assert!(started.elapsed() >= SHORT);
    assert!(started.elapsed() < LONG);

    assert!(wait_for(LONG, || !stats
        .received_method(method::CANCEL_REQUEST)
        .is_empty()));
    let hang_id = stats.received_method("test/hang")[0]["id"].clone();
    let cancel = &stats.received_method(method::CANCEL_REQUEST)[0];
    assert_eq!(cancel["params"]["id"], hang_id);

    let reply = host
        .request("test/echo", json!("still alive"), LONG)
        .unwrap();
    assert_eq!(reply.result, json!("still alive"));
}

#[test]
fn late_replies_with_attachments_are_discarded_without_desync() {
    let (host, _) = host(|io| {
        let mut late_id = None;
        serve(io, move |io, message| match message["method"].as_str() {
            Some("test/slow") => late_id = Some(message["id"].clone()),
            Some("test/echo") => {
                if let Some(id) = late_id.take() {
                    io.reply_attachment(&id, json!({}), "image/png", &[7; 64]);
                }
                io.reply(&message["id"], message["params"].clone());
            }
            _ => {}
        })
    });

    assert_eq!(
        host.request("test/slow", Value::Null, SHORT).unwrap_err(),
        PluginError::Timeout
    );
    let reply = host.request("test/echo", json!("after"), LONG).unwrap();
    assert_eq!(reply.result, json!("after"));
    assert_eq!(reply.attachment, None);
}

#[test]
fn concurrent_replies_reach_their_own_callers() {
    // Hold four requests, then answer them in reverse order.
    let (host, stats) = host(|io| {
        let mut held = Vec::new();
        serve(io, move |io, message| {
            if message["id"].is_null() {
                return;
            }
            held.push((message["id"].clone(), message["params"].clone()));
            if held.len() == 4 {
                for (id, params) in held.drain(..).rev() {
                    io.reply(&id, params);
                }
            }
        })
    });

    std::thread::scope(|scope| {
        let handles: Vec<_> = (0..4)
            .map(|index| {
                let host = &host;
                scope.spawn(move || host.request("test/echo", json!(index), LONG))
            })
            .collect();
        for (index, handle) in handles.into_iter().enumerate() {
            assert_eq!(handle.join().unwrap().unwrap().result, json!(index));
        }
    });
    assert_eq!(stats.launches(), 1);
}

#[test]
fn requests_beyond_the_in_flight_limit_wait_for_a_free_slot() {
    let (host, stats) = host_with(
        HostConfig {
            max_in_flight: 1,
            ..config()
        },
        hang_or_echo,
    );
    host.request("test/echo", json!(0), LONG).unwrap();

    std::thread::scope(|scope| {
        let hanging =
            scope.spawn(|| host.request("test/hang", Value::Null, Duration::from_millis(600)));
        assert!(wait_for(LONG, || !stats
            .received_method("test/hang")
            .is_empty()));

        let error = host.request("test/echo", json!(1), Duration::from_millis(100));
        assert_eq!(error.unwrap_err(), PluginError::Timeout);
        // The second request never reached the plugin: it had no slot.
        assert_eq!(stats.received_method("test/echo").len(), 1);

        assert_eq!(hanging.join().unwrap().unwrap_err(), PluginError::Timeout);
    });
    let reply = host.request("test/echo", json!(2), LONG).unwrap();
    assert_eq!(reply.result, json!(2));
}

#[test]
fn a_crash_fails_pending_calls_at_once_and_the_next_request_restarts() {
    let (host, stats) = host(echo);
    host.request("test/echo", Value::Null, LONG).unwrap();

    let started = Instant::now();
    let error = host.request("fake/crash", Value::Null, LONG).unwrap_err();
    assert_eq!(error, PluginError::Crashed);
    assert!(started.elapsed() < Duration::from_secs(2));

    let reply = host.request("test/echo", json!("again"), LONG).unwrap();
    assert_eq!(reply.result, json!("again"));
    assert_eq!(stats.launches(), 2);
}

#[test]
fn consecutive_start_failures_disable_the_plugin() {
    // The process exits before answering `initialize`.
    let (host, stats) = host(drop);

    for _ in 0..3 {
        let error = host.request("test/echo", Value::Null, LONG).unwrap_err();
        assert!(matches!(error, PluginError::Handshake(_)), "{error:?}");
    }
    assert_eq!(
        host.request("test/echo", Value::Null, LONG).unwrap_err(),
        PluginError::Disabled
    );
    assert_eq!(host.status(), PluginStatus::Disabled);
    assert_eq!(stats.launches(), 3);
}

#[test]
fn a_crash_after_successful_work_does_not_add_to_earlier_failures() {
    // Each process serves one request and then crashes on the next one.
    let (host, stats) = host_with(
        HostConfig {
            max_failures: 2,
            ..config()
        },
        echo,
    );
    for round in 1..=3 {
        host.request("test/echo", Value::Null, LONG).unwrap();
        assert_eq!(
            host.request("fake/crash", Value::Null, LONG).unwrap_err(),
            PluginError::Crashed
        );
        assert_eq!(stats.launches(), round);
    }
    host.request("test/echo", Value::Null, LONG).unwrap();
}

#[test]
fn a_backoff_longer_than_the_deadline_fails_fast_without_launching() {
    let (host, stats) = host_with(
        HostConfig {
            restart_backoff: Duration::from_secs(10),
            max_restart_backoff: Duration::from_secs(10),
            max_failures: 5,
            ..config()
        },
        drop,
    );
    assert!(matches!(
        host.request("test/echo", Value::Null, LONG),
        Err(PluginError::Handshake(_))
    ));

    let started = Instant::now();
    let error = host.request("test/echo", Value::Null, SHORT).unwrap_err();
    assert!(
        matches!(error, PluginError::Backoff { retry_in } if retry_in > Duration::from_secs(5)),
        "{error:?}"
    );
    assert!(started.elapsed() < SHORT);
    assert_eq!(host.status(), PluginStatus::Backoff);
    assert_eq!(stats.launches(), 1);
}

#[test]
fn an_incompatible_protocol_disables_the_plugin_without_retrying() {
    let (host, stats) = host(|mut io| {
        if let Some(initialize) = io.next_value() {
            io.reply(&initialize["id"], handshake_result("2"));
        }
        io.drain();
    });
    assert_eq!(
        host.request("test/echo", Value::Null, LONG).unwrap_err(),
        PluginError::Incompatible {
            protocol: "2".into()
        }
    );
    assert_eq!(
        host.request("test/echo", Value::Null, LONG).unwrap_err(),
        PluginError::Disabled
    );
    assert_eq!(stats.launches(), 1);
}

#[test]
fn malformed_output_kills_the_plugin_and_fails_the_call() {
    let (host, stats) = host(|io| {
        serve(io, |io, message| match message["method"].as_str() {
            Some("test/garbage") => io.write_raw(b"this is not a frame\r\n\r\n"),
            _ => io.reply(&message["id"], message["params"].clone()),
        })
    });

    let error = host.request("test/garbage", Value::Null, LONG).unwrap_err();
    assert!(matches!(error, PluginError::Protocol(_)), "{error:?}");
    assert!(stats.kills() >= 1);

    let reply = host.request("test/echo", json!(1), LONG).unwrap();
    assert_eq!(reply.result, json!(1));
    assert_eq!(stats.launches(), 2);
}

#[test]
fn an_attachment_over_the_cap_is_a_protocol_error() {
    let (host, _) = host_with(
        HostConfig {
            max_attachment_bytes: 16,
            ..config()
        },
        |io| {
            serve(io, |io, message| {
                io.reply_attachment(&message["id"], json!({}), "image/png", &[0; 32])
            })
        },
    );
    let error = host.request("test/page", Value::Null, LONG).unwrap_err();
    assert!(
        matches!(&error, PluginError::Protocol(reason) if reason.contains("exceeds")),
        "{error:?}"
    );
}

#[test]
fn plugin_requests_are_answered_with_method_not_found() {
    let (host, _) = host(|io| {
        serve(io, |io, message| {
            io.send(&json!({"jsonrpc": "2.0", "id": "p1", "method": "host/anything"}));
            let answer = io.next_value().unwrap_or(Value::Null);
            io.reply(&message["id"], answer);
        })
    });
    let reply = host.request("test/ask", Value::Null, LONG).unwrap();
    assert_eq!(reply.result["id"], "p1");
    assert_eq!(reply.result["error"]["code"], -32601);
}

#[test]
fn stderr_keeps_a_bounded_tail_in_memory() {
    let (host, _) = host(|io| {
        serve(io, |io, message| {
            io.write_stderr(&[b'a'; 4000]);
            io.write_stderr(b"END");
            io.reply(&message["id"], Value::Null);
        })
    });
    assert!(!host.has_stderr());
    host.request("test/log", Value::Null, LONG).unwrap();
    assert!(wait_for(LONG, || host.stderr_tail().ends_with("END")));
    assert!(host.has_stderr());
    assert_eq!(host.stderr_tail().len(), 1024);
}

#[test]
fn an_idle_stop_is_orderly_and_does_not_count_as_a_failure() {
    // With max_failures 1, a single counted failure would disable the plugin.
    let (host, stats) = host_with(
        HostConfig {
            max_failures: 1,
            ..config()
        },
        echo,
    );
    host.request("test/echo", Value::Null, LONG).unwrap();
    assert!(!host.stop_if_idle(LONG));
    assert!(host.stop_if_idle(Duration::ZERO));
    assert_eq!(host.status(), PluginStatus::NotRunning);
    assert_eq!(host.handshake(), None);
    assert_eq!(stats.received_method(method::SHUTDOWN).len(), 1);
    assert!(wait_for(LONG, || stats.received_method(method::EXIT).len() == 1));

    host.request("test/echo", Value::Null, LONG).unwrap();
    assert_eq!(stats.launches(), 2);
}

#[test]
fn shutdown_refuses_later_requests() {
    let (host, stats) = host(echo);
    host.request("test/echo", Value::Null, LONG).unwrap();
    host.shutdown();
    assert_eq!(host.status(), PluginStatus::Stopped);
    assert_eq!(
        host.request("test/echo", Value::Null, LONG).unwrap_err(),
        PluginError::Stopped
    );
    assert_eq!(stats.launches(), 1);
}

#[test]
fn notifications_never_start_the_plugin() {
    let (host, stats) = host(echo);
    assert!(!host.notify(method::SOURCE_PREFETCH, json!({"indices": [1]})));
    assert_eq!(stats.launches(), 0);

    host.request("test/echo", Value::Null, LONG).unwrap();
    assert!(host.notify(method::SOURCE_PREFETCH, json!({"indices": [1]})));
    assert!(wait_for(LONG, || !stats
        .received_method(method::SOURCE_PREFETCH)
        .is_empty()));
}

#[test]
fn dropping_the_host_kills_a_running_plugin() {
    let (host, stats) = host(echo);
    host.request("test/echo", Value::Null, LONG).unwrap();
    drop(host);
    assert!(stats.kills() >= 1);
}

#[test]
fn backoff_does_not_block_short_deadline_callers() {
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_for_fake = Arc::clone(&attempts);
    let (host, stats) = host_with(
        HostConfig {
            restart_backoff: Duration::from_millis(600),
            max_restart_backoff: Duration::from_millis(600),
            max_failures: 3,
            ..config()
        },
        move |io| {
            if attempts_for_fake.fetch_add(1, Ordering::SeqCst) == 0 {
                return;
            }
            echo(io);
        },
    );
    let host = Arc::new(host);
    assert!(host.request("test/echo", json!(1), SHORT).is_err());
    assert_eq!(host.status(), PluginStatus::Backoff);

    let host_for_waiter = Arc::clone(&host);
    let waiter =
        std::thread::spawn(move || host_for_waiter.request("test/echo", json!("waited"), LONG));
    std::thread::sleep(Duration::from_millis(30));

    let started = Instant::now();
    let fast = host.request("test/echo", json!("fast"), Duration::from_millis(50));
    assert!(
        matches!(fast, Err(PluginError::Backoff { .. })),
        "expected fast Backoff error, got {fast:?}"
    );
    assert!(started.elapsed() < Duration::from_millis(250));

    let waited = waiter.join().unwrap().unwrap();
    assert_eq!(waited.result, json!("waited"));
    assert_eq!(stats.launches(), 2);
}

#[test]
fn shutdown_sends_orderly_stop_even_when_all_request_slots_are_occupied() {
    let (host, stats) = host_with(
        HostConfig {
            max_in_flight: 1,
            shutdown_grace: Duration::from_secs(2),
            ..config()
        },
        hang_or_echo,
    );
    let host = Arc::new(host);
    host.request("test/echo", Value::Null, LONG).unwrap();

    let host_for_hang = Arc::clone(&host);
    let hung = std::thread::spawn(move || host_for_hang.request("test/hang", Value::Null, LONG));
    assert!(wait_for(LONG, || !stats
        .received_method("test/hang")
        .is_empty()));

    let started = Instant::now();
    host.shutdown();
    assert!(started.elapsed() < Duration::from_secs(1));
    assert_eq!(stats.received_method(method::SHUTDOWN).len(), 1);
    assert!(wait_for(LONG, || stats.received_method(method::EXIT).len() == 1));
    assert_eq!(stats.kills(), 0);
    assert_eq!(hung.join().unwrap().unwrap_err(), PluginError::Stopped);
}
