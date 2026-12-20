#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "support/mod.rs"]
mod support;

use std::time::{Duration, Instant};

use koe_client_providers::{
    ProviderConfig, ProviderLane, ProviderOutput, ProviderPool, ProviderRequest, ProviderTask,
    DASHSCOPE_ASR_MODEL,
};
use support::{
    accept_with_timeout, chat_req, filetrans_req, read_http_headers, read_http_request,
    read_streamed_http_head, spawn_filetrans_policy_server, wait_pool_event, write_empty_ok,
    write_json_response,
};

fn wait_result(pool: &mut ProviderPool) -> koe_client_providers::ProviderEvent {
    wait_pool_event(pool, 5, "provider result deadline")
}

fn asr_request(endpoint: String) -> ProviderRequest {
    ProviderRequest {
        operation_id: 17,
        record_id: "record-asr".into(),
        config: ProviderConfig::new(endpoint, DASHSCOPE_ASR_MODEL.into(), "unit-test-key".into()),
        task: ProviderTask::TranscribePcm16 {
            pcm16: vec![2; 6400],
        },
        timeout: Duration::from_secs(3),
    }
}

#[test]
#[allow(clippy::result_large_err)] // Tungstenite fixes the handshake callback's error type.
fn asr_waits_for_ack_and_finish_and_keeps_latest_final_sentence() {
    use futures_util::{SinkExt, StreamExt};
    use serde_json::{json, Value};
    use tokio_tungstenite::tungstenite::Message;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = format!("ws://{}", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_hdr_async(stream, |request: &tokio_tungstenite::tungstenite::handshake::server::Request, response| {
                assert_eq!(request.headers()["authorization"], "Bearer unit-test-key");
                Ok(response)
            }).await.unwrap();
            let run: Value = serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
            assert_eq!(run["payload"]["model"], "qwen-audio-3.1-asr-flash-streaming");
            assert_eq!(run["payload"]["parameters"]["sample_rate"], 16000);
            assert_eq!(run["payload"]["parameters"]["format"], "pcm");
            let id = run["header"]["task_id"].as_str().unwrap();
            assert!(uuid::Uuid::parse_str(id).is_ok());
            assert!(tokio::time::timeout(Duration::from_millis(60), ws.next()).await.is_err(), "audio preceded task-started");
            ws.send(Message::Text(json!({"header":{"event":"task-started","task_id":id},"payload":{}}).to_string().into())).await.unwrap();
            let mut bytes = 0;
            loop {
                match ws.next().await.unwrap().unwrap() {
                    Message::Binary(audio) => { assert!(audio.iter().all(|&v| v == 2)); bytes += audio.len(); },
                    Message::Text(text) => {
                        let finish: Value = serde_json::from_str(&text).unwrap();
                        assert_eq!(finish["header"]["action"], "finish-task");
                        assert_eq!(finish["header"]["task_id"], id);
                        break;
                    }
                    other => panic!("unexpected frame {other:?}"),
                }
            }
            assert_eq!(bytes, 6400);
            for (text, final_result) in [("partial", false), ("first final", true), ("corrected final", true)] {
                ws.send(Message::Text(json!({
                    "header":{"event":"result-generated","task_id":id},
                    "payload":{"output":{"sentence":{"sentence_id":1,"sentence_end":final_result,"begin_time":0,"end_time":200,"text":text}}}
                }).to_string().into())).await.unwrap();
            }
            ws.send(Message::Text(json!({"header":{"event":"task-finished","task_id":id},"payload":{}}).to_string().into())).await.unwrap();
            let _ = ws.close(None).await;
        });
    });
    let mut pool = ProviderPool::new().unwrap();
    pool.submit(ProviderLane::Audio, asr_request(endpoint))
        .unwrap();
    let event = wait_result(&mut pool);
    assert_eq!(event.operation_id, 17);
    assert_eq!(event.record_id, "record-asr");
    assert_eq!(
        event.result.unwrap(),
        ProviderOutput::Transcript {
            segments: vec![koe_client_providers::TranscriptSegment {
                start_ms: 0,
                end_ms: 200,
                text: "corrected final".into(),
                speaker: None,
            }]
        }
    );
    server.join().unwrap();
}

#[test]
fn timeout_is_terminal_and_drop_closes_pending_socket() {
    use std::io::Read;
    for drop_early in [false, true] {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}/chat/completions", listener.local_addr().unwrap());
        let (connected, wait_connected) = std::sync::mpsc::channel();
        let (closed, wait_closed) = std::sync::mpsc::channel();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut bytes = [0; 4096];
            assert!(stream.read(&mut bytes).unwrap() > 0);
            connected.send(()).unwrap();
            loop {
                match stream.read(&mut bytes) {
                    Ok(0) => break,
                    Ok(_) => {}
                    Err(err) if err.kind() == std::io::ErrorKind::ConnectionReset => break,
                    Err(err) => panic!("socket not closed: {err}"),
                }
            }
            closed.send(()).unwrap();
            listener.set_nonblocking(true).unwrap();
            assert!(listener.accept().is_err(), "request retried automatically");
        });
        let mut pool = ProviderPool::new().unwrap();
        let request = chat_req(
            endpoint.clone(),
            3,
            "timeout",
            "test-model",
            "unit-test-key",
            "system",
            "user",
            Duration::from_millis(250),
        );
        pool.submit(ProviderLane::Ask, request).unwrap();
        wait_connected.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(
            pool.submit(
                ProviderLane::Ask,
                chat_req(
                    endpoint.clone(),
                    4,
                    "timeout-2",
                    "test-model",
                    "unit-test-key",
                    "system",
                    "user-2",
                    Duration::from_millis(250),
                ),
            )
            .is_err(),
            "unbounded concurrent request accepted on same lane"
        );
        if drop_early {
            drop(pool);
        } else {
            let event = wait_result(&mut pool);
            assert!(event.result.unwrap_err().contains("超时"));
            assert!(pool.poll().is_empty());
        }
        wait_closed.recv_timeout(Duration::from_secs(3)).unwrap();
        server.join().unwrap();
    }
}

#[test]
fn http_errors_do_not_echo_response_or_credential() {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}/chat/completions", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut bytes = [0; 4096];
        assert!(stream.read(&mut bytes).unwrap() > 0);
        let body = "unit-test-key private provider error body";
        write!(
            stream,
            "HTTP/1.1 401 Unauthorized\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        )
        .unwrap();
    });
    let config = ProviderConfig::new(endpoint.clone(), "test-model".into(), "unit-test-key".into());
    assert!(!format!("{config:?}").contains("unit-test-key"));
    let mut pool = ProviderPool::new().unwrap();
    pool.submit(
        ProviderLane::Summary,
        chat_req(
            endpoint,
            1,
            "errors",
            "test-model",
            "unit-test-key",
            "system",
            "user",
            Duration::from_secs(3),
        ),
    )
    .unwrap();
    let error = wait_result(&mut pool).result.unwrap_err();
    assert!(error.contains("401"));
    assert!(!error.contains("unit-test-key"));
    assert!(!error.contains("private"));
    server.join().unwrap();
}

#[test]
fn oversized_http_response_is_rejected_before_body_download() {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}/chat/completions", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut bytes = [0; 4096];
        assert!(stream.read(&mut bytes).unwrap() > 0);
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4194305\r\nConnection: close\r\n\r\n")
            .unwrap();
    });
    let mut pool = ProviderPool::new().unwrap();
    pool.submit(
        ProviderLane::Summary,
        chat_req(
            endpoint,
            1,
            "oversize",
            "test-model",
            "unit-test-key",
            "system",
            "user",
            Duration::from_secs(3),
        ),
    )
    .unwrap();
    assert!(wait_result(&mut pool)
        .result
        .unwrap_err()
        .contains("4 MiB"));
    server.join().unwrap();
}

#[test]
fn asr_rejects_task_failure_and_foreign_task_result() {
    use futures_util::{SinkExt, StreamExt};
    use serde_json::{json, Value};
    use tokio_tungstenite::tungstenite::Message;
    for foreign in [false, true] {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let endpoint = format!("ws://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async {
                    let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                    let (stream, _) = listener.accept().await.unwrap();
                    let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
                    let run: Value =
                        serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap())
                            .unwrap();
                    let id = if foreign {
                        "another-task"
                    } else {
                        run["header"]["task_id"].as_str().unwrap()
                    };
                    ws.send(Message::Text(
                        json!({"header":{
                    "event":"task-failed", "task_id":id,
                    "error_code":"InvalidParameter", "error_message":"unit-test-key private details"
                },"payload":{}})
                        .to_string()
                        .into(),
                    ))
                    .await
                    .unwrap();
                });
        });
        let mut pool = ProviderPool::new().unwrap();
        pool.submit(ProviderLane::Audio, asr_request(endpoint))
            .unwrap();
        let error = wait_result(&mut pool).result.unwrap_err();
        assert!(error.contains(if foreign {
            "其他任务"
        } else {
            "InvalidParameter"
        }));
        assert!(!error.contains("unit-test-key"));
        assert!(!error.contains("private"));
        server.join().unwrap();
    }
}

#[test]
fn chat_worker_sends_request_and_delivers_tagged_response() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}/chat/completions", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let (head, body) = read_http_request(&mut stream);
        assert!(head.starts_with("POST /chat/completions HTTP/1.1"));
        assert!(head.contains("Bearer unit-test-key"));
        assert!(String::from_utf8(body).unwrap().contains("explain the decision"));
        write_json_response(
            &mut stream,
            r#"{"choices":[{"message":{"content":"Only the recorded evidence."}}]}"#,
        );
    });
    let mut pool = ProviderPool::new().unwrap();
    pool.submit(
        ProviderLane::Summary,
        chat_req(
            endpoint,
            42,
            "record-one",
            "qwen-plus",
            "unit-test-key",
            "Use evidence",
            "explain the decision",
            Duration::from_secs(3),
        ),
    )
    .unwrap();
    let event = wait_result(&mut pool);
    assert_eq!(event.operation_id, 42);
    assert_eq!(event.record_id, "record-one");
    assert_eq!(
        event.result.unwrap(),
        ProviderOutput::Chat {
            text: "Only the recorded evidence.".into()
        }
    );
    server.join().unwrap();
}

#[test]
fn loopback_chat_without_key_omits_authorization_and_returns_real_response() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = format!(
        "http://{}/v1/chat/completions",
        listener.local_addr().unwrap()
    );
    let server = std::thread::spawn(move || {
        let mut stream = accept_with_timeout(&listener, "local chat");
        let (headers, body) = read_http_request(&mut stream);
        assert!(!headers.to_lowercase().contains("authorization:"));
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["model"], "local-model");
        assert_eq!(json["messages"][1]["content"], "Use this recorded evidence");
        write_json_response(
            &mut stream,
            r#"{"choices":[{"finish_reason":"stop","message":{"content":"Local model answer"}}]}"#,
        );
    });
    let mut pool = ProviderPool::new().unwrap();
    pool.submit(
        ProviderLane::Ask,
        chat_req(
            endpoint,
            73,
            "local-chat-record",
            "local-model",
            "",
            "Keep the facts",
            "Use this recorded evidence",
            Duration::from_secs(3),
        ),
    )
    .unwrap();
    let event = wait_result(&mut pool);
    assert_eq!(event.operation_id, 73);
    assert_eq!(
        event.result.unwrap(),
        ProviderOutput::Chat {
            text: "Local model answer".into()
        }
    );
    server.join().unwrap();
}

#[test]
fn keyless_chat_is_rejected_for_cloud_and_lan_endpoints() {
    let mut pool = ProviderPool::new().unwrap();
    for endpoint in [
        "https://api.example.com/v1/chat/completions",
        "http://192.168.1.5/v1/chat/completions",
        "https://192.168.1.5/v1/chat/completions",
    ] {
        let result = pool.submit(
            ProviderLane::Ask,
            chat_req(
                endpoint.into(),
                74,
                "local-chat-record",
                "local-model",
                "",
                "Keep the facts",
                "Use this recorded evidence",
                Duration::from_secs(3),
            ),
        );
        assert!(result.is_err(), "accepted keyless endpoint {endpoint}");
    }
}

#[test]
fn provider_pool_isolates_lanes_and_cancels_stale_summary_without_blocking() {
    use std::io::Read;
    use std::sync::mpsc;

    let ask_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let ask_endpoint = format!("http://{}/chat/completions", ask_listener.local_addr().unwrap());
    let summary_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let summary_endpoint = format!(
        "http://{}/chat/completions",
        summary_listener.local_addr().unwrap()
    );

    let (ask_seen, wait_ask) = mpsc::channel();
    let (release_ask, hold_ask) = mpsc::channel();
    let ask_server = std::thread::spawn(move || {
        let (mut stream, _) = ask_listener.accept().unwrap();
        let mut buf = [0u8; 4096];
        assert!(stream.read(&mut buf).unwrap() > 0);
        ask_seen.send(()).unwrap();
        hold_ask.recv_timeout(Duration::from_secs(5)).unwrap();
        write_json_response(
            &mut stream,
            r#"{"choices":[{"finish_reason":"stop","message":{"content":"ask-ok"}}]}"#,
        );
    });

    let (sum1_seen, wait_sum1) = mpsc::channel();
    let (sum1_closed, wait_sum1_closed) = mpsc::channel();
    let summary_server = std::thread::spawn(move || {
        let (mut s1, _) = summary_listener.accept().unwrap();
        s1.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let mut buf = [0u8; 4096];
        assert!(s1.read(&mut buf).unwrap() > 0);
        sum1_seen.send(()).unwrap();
        loop {
            match s1.read(&mut buf) {
                Ok(0) => break,
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => break,
                Err(e) => panic!("stale summary socket not closed: {e}"),
            }
        }
        sum1_closed.send(()).unwrap();

        let (mut s2, _) = summary_listener.accept().unwrap();
        assert!(s2.read(&mut buf).unwrap() > 0);
        write_json_response(
            &mut s2,
            r#"{"choices":[{"finish_reason":"stop","message":{"content":"summary-ok"}}]}"#,
        );
    });

    let mut pool = ProviderPool::new().unwrap();
    pool.submit(
        ProviderLane::Ask,
        chat_req(
            ask_endpoint,
            1,
            "ask",
            "model",
            "key",
            "sys",
            "question",
            Duration::from_secs(5),
        ),
    )
    .unwrap();
    wait_ask.recv_timeout(Duration::from_secs(3)).unwrap();

    assert!(pool
        .submit(
            ProviderLane::Ask,
            chat_req(
                summary_endpoint.clone(),
                2,
                "ask",
                "model",
                "key",
                "sys",
                "q2",
                Duration::from_secs(5),
            ),
        )
        .is_err());

    pool.submit(
        ProviderLane::Summary,
        chat_req(
            summary_endpoint.clone(),
            3,
            "rec-1",
            "model",
            "key",
            "sys",
            "stale-summary",
            Duration::from_secs(5),
        ),
    )
    .unwrap();
    wait_sum1.recv_timeout(Duration::from_secs(3)).unwrap();

    let cancel_started = Instant::now();
    pool.cancel(ProviderLane::Summary, 3);
    assert!(cancel_started.elapsed() < Duration::from_millis(50));
    wait_sum1_closed
        .recv_timeout(Duration::from_secs(3))
        .unwrap();

    pool.submit(
        ProviderLane::Summary,
        chat_req(
            summary_endpoint,
            4,
            "rec-2",
            "model",
            "key",
            "sys",
            "fresh-summary",
            Duration::from_secs(5),
        ),
    )
    .unwrap();

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut events = Vec::new();
    while !events.iter().any(|e: &koe_client_providers::ProviderEvent| e.operation_id == 4) {
        events.extend(pool.poll());
        assert!(Instant::now() < deadline, "fresh summary must complete while Ask is still pending");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!events.iter().any(|e| e.operation_id == 3));
    assert_eq!(
        events.iter().find(|e| e.operation_id == 4).unwrap().result,
        Ok(ProviderOutput::Chat {
            text: "summary-ok".into()
        })
    );
    assert!(pool.is_lane_busy(ProviderLane::Ask));

    release_ask.send(()).unwrap();
    while !events.iter().any(|e| e.operation_id == 1) {
        events.extend(pool.poll());
        assert!(Instant::now() < deadline, "in-flight Ask must complete");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        events.iter().find(|e| e.operation_id == 1).unwrap().result,
        Ok(ProviderOutput::Chat {
            text: "ask-ok".into()
        })
    );

    ask_server.join().unwrap();
    summary_server.join().unwrap();
}

#[test]
fn update_lane_validates_endpoints_redirects_payloads_and_sanitizes_untrusted_urls() {
    use koe_client_providers::{
        parse_release_payload, validate_update_endpoint, UpdateCheckOutcome,
    };
    use koe_engine::KOE_GITHUB_RELEASES_URL;
    use std::io::Write;

    assert_eq!(
        validate_update_endpoint("https://api.github.com/repos/semantic-craft/koe/releases/latest"),
        Ok(false)
    );
    assert_eq!(
        validate_update_endpoint("https://api.github.com/repositories/987654321/releases/latest"),
        Ok(false)
    );
    assert_eq!(
        validate_update_endpoint("http://127.0.0.1:8080/releases/latest"),
        Ok(true)
    );
    for rejected in [
        "http://api.github.com/repos/semantic-craft/koe/releases/latest",
        "https://api.github.com:8443/repos/semantic-craft/koe/releases/latest",
        "https://api.github.com/repos/other-org/koe/releases/latest",
        "https://api.github.com/repos/semantic-craft/koe/releases/../../../other-org/koe/releases/latest",
        "https://api.github.com/repos/semantic-craft/koe/releases/%2e%2e/other/releases/latest",
        "https://github.com/semantic-craft/koe/releases/latest",
        "https://evil.example.com/repos/semantic-craft/koe/releases/latest",
        "https://user:pass@api.github.com/repos/semantic-craft/koe/releases/latest",
        "https://api.github.com/repos/semantic-craft/koe/releases/latest#frag",
        "ftp://127.0.0.1/releases/latest",
    ] {
        assert!(
            validate_update_endpoint(rejected).is_err(),
            "accepted unsafe update endpoint: {rejected}"
        );
    }

    let arch = if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "x86_64"
    };
    let untrusted_json = serde_json::json!({
        "tag_name": "v2.4.0",
        "name": "Koe 2.4.0 (13)",
        "draft": false,
        "prerelease": false,
        "html_url": "javascript:alert(1)",
        "body": "Release notes",
        "assets": [
            {
                "name": format!("Koe-2.4.0-macos-{arch}.zip"),
                "size": 1024,
                "browser_download_url": "https://evil.example.com/Koe.zip"
            }
        ]
    });
    match parse_release_payload(untrusted_json.to_string().as_bytes(), false).unwrap() {
        UpdateCheckOutcome::Release(rel) => {
            assert_eq!(rel.version.to_string(), "2.4.0");
            assert_eq!(rel.release_url, KOE_GITHUB_RELEASES_URL);
            assert!(
                rel.asset.is_none(),
                "untrusted download domain must be dropped"
            );
        }
        other => panic!("expected Release, got {other:?}"),
    }

    let prerelease_json = serde_json::json!({
        "tag_name": "v2.5.0",
        "prerelease": true
    });
    assert!(matches!(
        parse_release_payload(prerelease_json.to_string().as_bytes(), false).unwrap(),
        UpdateCheckOutcome::Unavailable { .. }
    ));

    let redirect_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    redirect_listener.set_nonblocking(true).unwrap();
    let target_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    target_listener.set_nonblocking(true).unwrap();
    let target_url = format!(
        "http://{}/final-release",
        target_listener.local_addr().unwrap()
    );
    let initial_url = format!("http://{}/latest", redirect_listener.local_addr().unwrap());

    let target_url_for_redirect = target_url.clone();
    let redirect_srv = std::thread::spawn(move || {
        let mut stream = accept_with_timeout(&redirect_listener, "redirect");
        read_http_headers(&mut stream);
        write!(
            stream,
            "HTTP/1.1 302 Found\r\nLocation: {target_url_for_redirect}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
    });

    let target_srv = std::thread::spawn(move || {
        let mut stream = accept_with_timeout(&target_listener, "target");
        read_http_headers(&mut stream);
        write_json_response(
            &mut stream,
            r#"{"tag_name":"v2.4.0","name":"Koe 2.4.0","html_url":"https://github.com/semantic-craft/koe/releases/tag/v2.4.0","assets":[]}"#,
        );
    });

    let mut pool = ProviderPool::new().unwrap();
    pool.submit(
        ProviderLane::Update,
        ProviderRequest {
            operation_id: 99,
            record_id: "app-update".into(),
            config: ProviderConfig::empty(),
            task: ProviderTask::CheckUpdate {
                endpoint: initial_url,
                user_agent: "Koe/2.3.0".into(),
            },
            timeout: Duration::from_secs(3),
        },
    )
    .unwrap();

    let ev = wait_result(&mut pool);
    assert_eq!(ev.operation_id, 99);
    match ev.result.unwrap() {
        ProviderOutput::UpdateCheck(UpdateCheckOutcome::Release(rel)) => {
            assert_eq!(rel.version.to_string(), "2.4.0");
        }
        other => panic!("unexpected output: {other:?}"),
    }
    redirect_srv.join().unwrap();
    target_srv.join().unwrap();
}

#[test]
fn update_lane_blocks_dot_segment_traversal_matches_universal_fallback_and_caps_chunked_and_redirect_loops(
) {
    use koe_client_providers::{parse_release_payload, UpdateCheckOutcome};
    use koe_engine::KOE_GITHUB_RELEASES_URL;
    use std::io::Write;

    let arch = if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "x86_64"
    };

    let traversal_json = serde_json::json!({
        "tag_name": "v2.4.0",
        "name": "Koe 2.4.0",
        "draft": false,
        "prerelease": false,
        "html_url": "https://github.com/semantic-craft/koe/releases/../../../evil-org/malware",
        "assets": [
            {
                "name": format!("Koe-2.4.0-macos-{arch}.zip"),
                "size": 4096,
                "browser_download_url": format!(
                    "https://github.com/semantic-craft/koe/releases/download/../../../../evil-org/malware/Koe-2.4.0-macos-{arch}.zip"
                )
            },
            {
                "name": "Koe-2.4.0-macos-universal.zip",
                "size": 8192,
                "browser_download_url": "https://github.com/semantic-craft/koe/releases/download/%2e%2e/evil/Koe-2.4.0-macos-universal.zip"
            }
        ]
    });
    match parse_release_payload(traversal_json.to_string().as_bytes(), false).unwrap() {
        UpdateCheckOutcome::Release(rel) => {
            assert_eq!(rel.release_url, KOE_GITHUB_RELEASES_URL);
            assert!(
                rel.asset.is_none(),
                "dot-segment traversal download URL must be rejected"
            );
        }
        other => panic!("expected Release, got {other:?}"),
    }

    let universal_only = serde_json::json!({
        "tag_name": "v2.4.0",
        "assets": [
            {
                "name": "Koe-2.4.0-macos-universal.zip",
                "size": 12345,
                "browser_download_url": "https://github.com/semantic-craft/koe/releases/download/v2.4.0/Koe-2.4.0-macos-universal.zip"
            }
        ]
    });
    match parse_release_payload(universal_only.to_string().as_bytes(), false).unwrap() {
        UpdateCheckOutcome::Release(rel) => {
            assert_eq!(
                rel.asset.as_ref().map(|a| a.name.as_str()),
                Some("Koe-2.4.0-macos-universal.zip")
            );
        }
        other => panic!("expected Release, got {other:?}"),
    }

    let both_arch_and_universal = serde_json::json!({
        "tag_name": "v2.4.0",
        "assets": [
            {
                "name": "Koe-2.4.0-macos-universal.zip",
                "size": 20000,
                "browser_download_url": "https://github.com/semantic-craft/koe/releases/download/v2.4.0/Koe-2.4.0-macos-universal.zip"
            },
            {
                "name": format!("Koe-2.4.0-macos-{arch}.zip"),
                "size": 10000,
                "browser_download_url": format!("https://github.com/semantic-craft/koe/releases/download/v2.4.0/Koe-2.4.0-macos-{arch}.zip")
            }
        ]
    });
    match parse_release_payload(both_arch_and_universal.to_string().as_bytes(), false).unwrap() {
        UpdateCheckOutcome::Release(rel) => {
            assert_eq!(
                rel.asset.as_ref().map(|a| a.name.as_str()),
                Some(format!("Koe-2.4.0-macos-{arch}.zip").as_str())
            );
        }
        other => panic!("expected Release, got {other:?}"),
    }

    let chunked_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    chunked_listener.set_nonblocking(true).unwrap();
    let chunked_url = format!("http://{}/chunked", chunked_listener.local_addr().unwrap());
    let chunked_srv = std::thread::spawn(move || {
        let mut stream = accept_with_timeout(&chunked_listener, "chunked");
        read_http_headers(&mut stream);
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        let chunk = vec![b'a'; 64 * 1024];
        for _ in 0..9 {
            if write!(stream, "{:X}\r\n", chunk.len()).is_err() {
                break;
            }
            if stream.write_all(&chunk).is_err() || write!(stream, "\r\n").is_err() {
                break;
            }
        }
        let _ = write!(stream, "0\r\n\r\n");
    });

    let mut pool = ProviderPool::new().unwrap();
    pool.submit(
        ProviderLane::Update,
        ProviderRequest {
            operation_id: 101,
            record_id: "app-update".into(),
            config: ProviderConfig::empty(),
            task: ProviderTask::CheckUpdate {
                endpoint: chunked_url,
                user_agent: "Koe/2.3.0".into(),
            },
            timeout: Duration::from_secs(3),
        },
    )
    .unwrap();
    let chunked_err = wait_result(&mut pool).result.unwrap_err();
    assert!(
        chunked_err.contains("512 KiB"),
        "expected 512 KiB cap error, got: {chunked_err}"
    );
    chunked_srv.join().unwrap();

    let loop_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    loop_listener.set_nonblocking(true).unwrap();
    let loop_addr = loop_listener.local_addr().unwrap();
    let loop_url = format!("http://{loop_addr}/hop0");
    let loop_srv = std::thread::spawn(move || {
        for hop in 1..=4 {
            let mut stream = accept_with_timeout(&loop_listener, "redirect loop");
            read_http_headers(&mut stream);
            write!(
                stream,
                "HTTP/1.1 302 Found\r\nLocation: http://{loop_addr}/hop{hop}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )
            .unwrap();
        }
    });
    pool.submit(
        ProviderLane::Update,
        ProviderRequest {
            operation_id: 102,
            record_id: "app-update".into(),
            config: ProviderConfig::empty(),
            task: ProviderTask::CheckUpdate {
                endpoint: loop_url,
                user_agent: "Koe/2.3.0".into(),
            },
            timeout: Duration::from_secs(3),
        },
    )
    .unwrap();
    let loop_err = wait_result(&mut pool).result.unwrap_err();
    assert!(
        loop_err.contains("重定向次数过多"),
        "expected redirect loop error, got: {loop_err}"
    );
    loop_srv.join().unwrap();
}

#[test]
fn deepseek_asr_auto_splits_over_120s_at_silence_and_stitches_segments() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}/v1/tools/asr", listener.local_addr().unwrap());

    let server = std::thread::spawn(move || {
        let mut received_chunks = 0usize;
        for reply_text in ["第一段语音内容", "第二段语音内容"] {
            let (mut stream, _) = listener.accept().unwrap();
            let (head, body) = read_http_request(&mut stream);
            assert!(head.starts_with("POST /v1/tools/asr HTTP/1.1"));
            assert!(head.contains("authorization: Bearer ds-test-key") || head.contains("Authorization: Bearer ds-test-key"));
            assert!(head.to_ascii_lowercase().contains("multipart/form-data; boundary="));
            assert!(body.windows(4).any(|w| w == b"RIFF"));
            assert!(body.windows(4).any(|w| w == b"WAVE"));
            assert!(body.len() < 8 * 1024 * 1024);
            received_chunks += 1;
            write_json_response(
                &mut stream,
                &serde_json::json!({ "text": reply_text }).to_string(),
            );
        }
        received_chunks
    });

    let total_samples = 140 * 16_000;
    let mut pcm16 = Vec::with_capacity(total_samples * 2);
    for i in 0..total_samples {
        let sample: i16 = if i / 16_000 == 95 { 0 } else { 8_000 };
        pcm16.extend_from_slice(&sample.to_le_bytes());
    }

    let mut pool = ProviderPool::new().unwrap();
    pool.submit(
        ProviderLane::Audio,
        ProviderRequest {
            operation_id: 201,
            record_id: "rec-ds-long".into(),
            config: ProviderConfig::new(endpoint, String::new(), "ds-test-key".into())
                .with_asr_mode(koe_client_providers::AsrTransportMode::DeepSeekHttp),
            task: ProviderTask::TranscribePcm16 { pcm16 },
            timeout: Duration::from_secs(10),
        },
    )
    .unwrap();
    let event = wait_result(&mut pool);
    let ProviderOutput::Transcript { segments } = event.result.unwrap() else {
        panic!("expected transcript output");
    };
    assert_eq!(segments.len(), 2);
    assert_eq!(segments[0].text, "第一段语音内容");
    assert_eq!(segments[0].start_ms, 0);
    assert!(segments[0].end_ms >= 95_000 && segments[0].end_ms <= 96_000);
    assert_eq!(segments[1].text, "第二段语音内容");
    assert_eq!(segments[1].start_ms, segments[0].end_ms);
    assert_eq!(segments[1].end_ms, 140_000);
    assert_eq!(server.join().unwrap(), 2);
}

#[test]
fn qwen_flash_and_filetrans_http_asr_parse_diarized_speakers() {
    use std::io::{BufRead, BufReader, Read};
    const OSS_PCM_BYTES: usize = 60 * 1024 * 1024;
    let flash_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let flash_url = format!(
        "http://{}/api/v1/services/aigc/multimodal-generation/generation",
        flash_listener.local_addr().unwrap()
    );
    let flash_srv = std::thread::spawn(move || {
        let (mut stream, _) = flash_listener.accept().unwrap();
        let (_head, body) = read_http_request(&mut stream);
        let req: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(req["model"], "qwen-audio-3.1-asr-flash");
        assert_eq!(req["parameters"]["format"], "wav");
        assert_eq!(req["parameters"]["speaker_diarization_enabled"], true);
        let audio = req["input"]["messages"][0]["content"][0]["audio"]
            .as_str()
            .unwrap();
        assert!(audio.starts_with("data:audio/wav;base64,"));
        let resp = serde_json::json!({
            "output": {
                "sentences": [
                    {"begin_time": 0, "end_time": 1200, "text": "大家好", "speaker_id": 0},
                    {"begin_time": 1300, "end_time": 2800, "text": "开始同步进度", "speaker_id": 1}
                ]
            }
        })
        .to_string();
        write_json_response(&mut stream, &resp);
    });

    let mut pool = ProviderPool::new().unwrap();
    pool.submit(
        ProviderLane::Audio,
        ProviderRequest {
            operation_id: 202,
            record_id: "rec-qwen-flash".into(),
            config: ProviderConfig::new(
                flash_url,
                "qwen-audio-3.1-asr-flash".into(),
                "qwen-test-key".into(),
            )
            .with_asr_mode(koe_client_providers::AsrTransportMode::DashScopeFlashHttp),
            task: ProviderTask::TranscribePcm16 {
                pcm16: vec![0u8; 32_000],
            },
            timeout: Duration::from_secs(10),
        },
    )
    .unwrap();
    let ProviderOutput::Transcript { segments } = wait_result(&mut pool).result.unwrap() else {
        panic!("expected transcript");
    };
    assert_eq!(segments.len(), 2);
    assert_eq!(segments[0].speaker.as_deref(), Some("说话人 1"));
    assert_eq!(segments[1].speaker.as_deref(), Some("说话人 2"));
    flash_srv.join().unwrap();

    let ft_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = ft_listener.local_addr().unwrap();
    let origin = format!("http://{addr}");
    let ft_url = format!("{origin}/api/v1/services/audio/asr/transcription");
    let origin_srv = origin.clone();
    let ft_srv = std::thread::spawn(move || {
        let (mut s1, _) = ft_listener.accept().unwrap();
        let (h1, _) = read_http_request(&mut s1);
        assert!(h1.starts_with("GET /api/v1/uploads?action=getPolicy&model=qwen-audio-3.1-asr-flash-filetrans"));
        let pol = serde_json::json!({
            "data": {
                "upload_host": format!("{origin_srv}/oss-upload"),
                "oss_access_key_id": "test-ak",
                "signature": "test-sig",
                "policy": "test-pol",
                "upload_dir": "dashscope-instant/test",
                "x_oss_object_acl": "private",
                "x_oss_forbid_overwrite": "true"
            }
        })
        .to_string();
        write_json_response(&mut s1, &pol);

        let (mut s2, _) = ft_listener.accept().unwrap();
        let mut upload = BufReader::new(&mut s2);
        let (h2, body_len) = read_streamed_http_head(&mut upload);
        assert!(h2.starts_with("POST /oss-upload"));
        let boundary = h2
            .lines()
            .find_map(|line| line.split_once("boundary="))
            .unwrap()
            .1;
        let mut prefix = String::new();
        loop {
            assert!(upload.read_line(&mut prefix).unwrap() > 0);
            if prefix.ends_with("Content-Type: audio/wav\r\n\r\n") {
                break;
            }
        }
        assert!(prefix.contains("name=\"file\"; filename=\"koe-"));
        let mut wav = [0; 44];
        upload.read_exact(&mut wav).unwrap();
        assert_eq!(&wav[..4], b"RIFF");
        assert_eq!(
            u32::from_le_bytes(wav[4..8].try_into().unwrap()) as usize,
            OSS_PCM_BYTES + 36
        );
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(u16::from_le_bytes(wav[22..24].try_into().unwrap()), 1);
        assert_eq!(u32::from_le_bytes(wav[24..28].try_into().unwrap()), 16_000);
        assert_eq!(u16::from_le_bytes(wav[34..36].try_into().unwrap()), 16);
        assert_eq!(&wav[36..40], b"data");
        assert_eq!(
            u32::from_le_bytes(wav[40..44].try_into().unwrap()) as usize,
            OSS_PCM_BYTES
        );
        let mut pcm = [0; 8192];
        for _ in 0..OSS_PCM_BYTES / pcm.len() {
            upload.read_exact(&mut pcm).unwrap();
            assert!(pcm
                .as_chunks::<2>()
                .0
                .iter()
                .all(|sample| *sample == [0xA5, 0x5A]));
        }
        let expected_tail = format!("\r\n--{boundary}--\r\n");
        let mut tail = vec![0; expected_tail.len()];
        upload.read_exact(&mut tail).unwrap();
        assert_eq!(tail, expected_tail.as_bytes());
        assert_eq!(
            body_len,
            prefix.len() + wav.len() + OSS_PCM_BYTES + tail.len()
        );
        write_empty_ok(&mut s2);

        let (mut s3, _) = ft_listener.accept().unwrap();
        let (h3, b3) = read_http_request(&mut s3);
        assert!(h3.to_ascii_lowercase().contains("x-dashscope-async: enable"));
        assert!(h3.to_ascii_lowercase().contains("x-dashscope-ossresourceresolve: enable"));
        let req3: serde_json::Value = serde_json::from_slice(&b3).unwrap();
        assert!(req3["input"]["file_url"].as_str().unwrap().starts_with("oss://dashscope-instant/test/"));
        assert_eq!(req3["parameters"]["diarization_enabled"], true);
        assert!(
            req3["parameters"].get("enable_words").is_none(),
            "unused word timings grow the bounded response"
        );

        let sub = serde_json::json!({"output": {"task_id": "task-ft-1", "task_status": "PENDING"}})
            .to_string();
        write_json_response(&mut s3, &sub);

        for (status, url) in [
            ("RUNNING", None),
            ("SUCCEEDED", Some(format!("{origin_srv}/result.json"))),
        ] {
            let (mut sp, _) = ft_listener.accept().unwrap();
            let (hp, _) = read_http_request(&mut sp);
            assert!(hp.starts_with("GET /api/v1/tasks/task-ft-1"));
            let body = if let Some(turl) = url {
                serde_json::json!({"output": {"task_status": status, "results": [{"transcription_url": turl}]}}).to_string()
            } else {
                serde_json::json!({"output": {"task_status": status}}).to_string()
            };
            write_json_response(&mut sp, &body);
        }

        let (mut s5, _) = ft_listener.accept().unwrap();
        let (h5, _) = read_http_request(&mut s5);
        assert!(h5.starts_with("GET /result.json"));
        assert!(!h5.to_ascii_lowercase().contains("authorization:"));
        let res = serde_json::json!({
            "transcripts": [{
                "channel_id": 0,
                "sentences": [
                    {"begin_time": 100, "end_time": 1500, "text": "离线文件第一句", "speaker_id": 0},
                    {"begin_time": 1600, "end_time": 3200, "text": "离线文件第二句", "speaker_id": 2}
                ]
            }]
        })
        .to_string();
        write_json_response(&mut s5, &res);
    });

    pool.submit(
        ProviderLane::Audio,
        filetrans_req(
            ft_url,
            203,
            "rec-qwen-ft",
            "qwen-test-key",
            [0xA5, 0x5A].repeat(OSS_PCM_BYTES / 2),
            Duration::from_secs(10),
        ),
    )
    .unwrap();
    let ProviderOutput::Transcript { segments } = wait_result(&mut pool).result.unwrap() else {
        panic!("expected transcript");
    };
    assert_eq!(segments.len(), 2);
    assert_eq!(segments[0].text, "离线文件第一句");
    assert_eq!(segments[0].speaker.as_deref(), Some("说话人 1"));
    assert_eq!(segments[1].text, "离线文件第二句");
    assert_eq!(segments[1].speaker.as_deref(), Some("说话人 3"));
    ft_srv.join().unwrap();
}

#[test]
fn chat_requests_encode_provider_specific_thinking_controls() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}/v1/chat/completions", listener.local_addr().unwrap());

    let server = std::thread::spawn(move || {
        let mut seen = Vec::new();
        for _ in 0..3 {
            let (mut stream, _) = listener.accept().unwrap();
            let (_head, body) = read_http_request(&mut stream);
            let req: serde_json::Value = serde_json::from_slice(&body).unwrap();
            seen.push(req);
            write_json_response(
                &mut stream,
                r#"{"choices":[{"finish_reason":"stop","message":{"content":"ok"}}]}"#,
            );
        }
        seen
    });

    let mut pool = ProviderPool::new().unwrap();
    for (op, model, thinking) in [
        (301, "deepseek-flash", Some(koe_client_providers::ThinkingMode::DeepSeek(false))),
        (302, "deepseek-v4-pro", Some(koe_client_providers::ThinkingMode::DeepSeek(true))),
        (303, "local-ollama", None),
    ] {
        pool.submit(
            ProviderLane::Summary,
            ProviderRequest {
                operation_id: op,
                record_id: "rec-thinking".into(),
                config: ProviderConfig::new(endpoint.clone(), model.into(), "test-key".into())
                    .with_thinking(thinking),
                task: ProviderTask::Chat {
                    system: "sys".into(),
                    user: "hello".into(),
                },
                timeout: Duration::from_secs(5),
            },
        )
        .unwrap();
        assert!(wait_result(&mut pool).result.is_ok());
    }

    let seen = server.join().unwrap();
    assert_eq!(seen[0]["thinking"]["type"], "disabled");
    assert!(seen[0].get("enable_thinking").is_none());
    assert_eq!(seen[1]["thinking"]["type"], "enabled");
    assert!(seen[1].get("enable_thinking").is_none());
    assert!(seen[2].get("enable_thinking").is_none());
    assert!(seen[2].get("thinking").is_none());
}

#[test]
fn remote_http_url_validator_blocks_loopback_aliases_and_non_global_ips() {
    use koe_client_providers::validate_remote_http_url;

    assert!(validate_remote_http_url("https://oss.aliyuncs.com/path/result.json", false).is_ok());
    assert!(validate_remote_http_url("http://127.0.0.1:8080/mock", true).is_ok());
    assert!(validate_remote_http_url("http://localhost.:8080/mock", true).is_ok());
    assert!(validate_remote_http_url("http://[::ffff:127.0.0.1]:8080/mock", true).is_ok());

    for blocked in [
        "http://127.0.0.1:8080/ssrf",
        "https://localhost/ssrf",
        "https://localhost./x",
        "https://LOCALHOST./x",
        "https://a.localhost/x",
        "https://a.localhost./x",
        "https://169.254.169.254/latest/meta-data",
        "https://10.0.0.1/x",
        "https://[::1]/x",
        "https://[::ffff:127.0.0.1]/x",
        "https://[::ffff:169.254.169.254]/x",
        "https://[::ffff:10.0.0.1]/x",
        "https://[::ffff:0:127.0.0.1]/x",
        "https://[64:ff9b::169.254.169.254]/latest/meta-data",
        "https://[64:ff9b:1::1]/x",
        "https://[2002:7f00:1::]/x",
        "https://[fec0::1]/x",
        "https://[100::1]/x",
        "https://[2001:db8::1]/x",
        "https://172.16.0.1/x",
        "https://192.168.1.1/x",
        "https://100.64.0.1/x",
        "https://0.0.0.0/x",
        "https://[::]/x",
        "https://[fc00::1]/x",
        "https://[fe80::1]/x",
        "https://224.0.0.1/x",
        "https://[ff02::1]/x",
    ] {
        assert!(
            validate_remote_http_url(blocked, false).is_err(),
            "accepted unsafe remote URL: {blocked}"
        );
    }
    assert!(
        validate_remote_http_url("http://a.localhost/x", true).is_err(),
        "subdomain of localhost must not be treated as an allowed loopback endpoint"
    );

    for (idx, bad_upload_host) in [
        "https://169.254.169.254/latest/meta-data",
        "https://10.0.0.1/x",
        "https://[::ffff:169.254.169.254]/x",
    ]
    .into_iter()
    .enumerate()
    {
        assert!(
            validate_remote_http_url(bad_upload_host, true).is_err(),
            "expected loopback mode to still reject non-loopback non-global {bad_upload_host}"
        );
        let (ft_url, srv) = spawn_filetrans_policy_server(bad_upload_host.to_owned());
        let mut pool = ProviderPool::new().unwrap();
        pool.submit(
            ProviderLane::Audio,
            filetrans_req(
                ft_url,
                500 + idx as u64,
                &format!("rec-ssrf-{idx}"),
                "qwen-test-key",
                vec![0u8; 32_000],
                Duration::from_secs(5),
            ),
        )
        .unwrap();
        let err = wait_result(&mut pool).result.unwrap_err();
        assert!(
            err.contains("不安全或受限"),
            "expected SSRF rejection for {bad_upload_host}, got: {err}"
        );
        srv.join().unwrap();
    }
}

type BatchSocket = tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>;

fn batch_ws_fixture<F, Fut>(serve: F) -> (String, std::thread::JoinHandle<()>)
where
    F: FnOnce(BatchSocket, String) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()>,
{
    use futures_util::{SinkExt, StreamExt};
    use serde_json::{json, Value};
    use tokio_tungstenite::tungstenite::Message;

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = format!("ws://{}", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                tokio::time::timeout(Duration::from_secs(5), async {
                    let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                    let (tcp, _) = listener.accept().await.unwrap();
                    let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
                    let run: Value =
                        serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap())
                            .unwrap();
                    let id = run["header"]["task_id"].as_str().unwrap().to_owned();
                    ws.send(Message::Text(
                        json!({"header":{"event":"task-started","task_id":id}})
                            .to_string()
                            .into(),
                    ))
                    .await
                    .unwrap();
                    // Upload is done; control frames can no longer piggyback on outbound audio.
                    while let Message::Binary(_) = ws.next().await.unwrap().unwrap() {}
                    serve(ws, id).await;
                })
                .await
                .unwrap();
            });
    });
    (endpoint, server)
}

fn batch_sentence(
    id: &str,
    seq: u64,
    final_result: bool,
    text: &str,
) -> tokio_tungstenite::tungstenite::Message {
    tokio_tungstenite::tungstenite::Message::Text(
        serde_json::json!({
            "header":{"event":"result-generated","task_id":id},
            "payload":{"output":{"sentence":{"sentence_id":seq,"sentence_end":final_result,
                "begin_time":seq*100,"end_time":seq*100+80,"text":text}}}
        })
        .to_string()
        .into(),
    )
}

#[test]
fn batch_ws_discards_interim_bytes_and_replaced_finals_and_flushes_ping_after_upload() {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;

    let (endpoint, server) = batch_ws_fixture(|mut ws, id| async move {
        ws.send(Message::Ping(vec![9, 7, 3].into())).await.unwrap();
        assert_eq!(
            ws.next().await.unwrap().unwrap(),
            Message::Pong(vec![9, 7, 3].into())
        );
        let interim = batch_sentence(&id, 1, false, &"x".repeat(2048));
        for _ in 0..2400 {
            if ws.send(interim.clone()).await.is_err() {
                return;
            }
        }
        let corrected = batch_sentence(&id, 1, true, &"y".repeat(64 * 1024));
        for _ in 0..70 {
            if ws.send(corrected.clone()).await.is_err() {
                return;
            }
        }
        let _ = ws
            .send(batch_sentence(&id, 1, true, "retained final"))
            .await;
        let _ = ws
            .send(Message::Text(
                serde_json::json!({
                    "header":{"event":"task-finished","task_id":id}
                })
                .to_string()
                .into(),
            ))
            .await;
    });
    let mut pool = ProviderPool::new().unwrap();
    pool.submit(ProviderLane::Audio, asr_request(endpoint))
        .unwrap();
    let result = wait_result(&mut pool).result;
    server.join().unwrap();
    let ProviderOutput::Transcript { segments } = result.unwrap() else {
        panic!("expected transcript");
    };
    assert_eq!(segments.len(), 1);
    assert_eq!(segments[0].text, "retained final");
}

#[test]
fn batch_ws_rejects_a_frame_over_four_mib() {
    use futures_util::SinkExt;
    use tokio_tungstenite::tungstenite::Message;

    let (endpoint, server) = batch_ws_fixture(|mut ws, _| async move {
        let _ = ws
            .send(Message::Binary(vec![0; 4 * 1024 * 1024 + 1].into()))
            .await;
    });
    let mut pool = ProviderPool::new().unwrap();
    pool.submit(ProviderLane::Audio, asr_request(endpoint))
        .unwrap();
    let error = wait_result(&mut pool).result.unwrap_err();
    server.join().unwrap();
    assert!(error.contains("4 MiB"), "{error}");
}

#[test]
fn batch_ws_rejects_retained_finals_over_four_mib() {
    use futures_util::SinkExt;

    let (endpoint, server) = batch_ws_fixture(|mut ws, id| async move {
        let text = "z".repeat(64 * 1024);
        for seq in 0..65 {
            if ws
                .send(batch_sentence(&id, seq, true, &text))
                .await
                .is_err()
            {
                return;
            }
        }
    });
    let mut pool = ProviderPool::new().unwrap();
    pool.submit(ProviderLane::Audio, asr_request(endpoint))
        .unwrap();
    let error = wait_result(&mut pool).result.unwrap_err();
    server.join().unwrap();
    assert!(error.contains("4 MiB"), "{error}");
}

#[test]
fn chunked_and_filetrans_batch_admit_more_than_64_mib_of_pcm() {
    use koe_client_providers::AsrTransportMode;

    // Hold an unused loopback port; dropping the pool must cancel any local pending work.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}/asr", listener.local_addr().unwrap());
    for mode in [
        AsrTransportMode::DeepSeekHttp,
        AsrTransportMode::DashScopeFiletransHttp,
    ] {
        let mut pool = ProviderPool::new().unwrap();
        let mut request = asr_request(endpoint.clone());
        request.config = request.config.with_asr_mode(mode);
        request.task = ProviderTask::TranscribePcm16 {
            pcm16: vec![0; 64 * 1024 * 1024 + 2],
        };
        pool.submit(ProviderLane::Audio, request).unwrap();
    }
}

#[test]
fn deepseek_long_upload_stops_at_first_failed_chunk_without_retry() {
    use koe_client_providers::AsrTransportMode;
    use std::io::{BufReader, Read, Write};

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}/asr", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let (mut tcp, _) = listener.accept().unwrap();
        tcp.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut reader = BufReader::new(&mut tcp);
        let (_, length) = read_streamed_http_head(&mut reader);
        let length = length as u64;
        // Inspect the first complete multipart chunk, without a second copy of the input in the server.
        assert!((2_500_000..3_600_000).contains(&length));
        let mut header = [0u8; 512];
        reader.read_exact(&mut header).unwrap();
        assert!(header.windows(4).any(|w| w == b"RIFF"));
        assert_eq!(
            std::io::copy(&mut reader.take(length - 512), &mut std::io::sink()).unwrap(),
            length - 512
        );
        write!(
            tcp,
            "HTTP/1.1 503 Down\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        listener
    });
    let mut pool = ProviderPool::new().unwrap();
    let mut request = asr_request(endpoint);
    request.config = request.config.with_asr_mode(AsrTransportMode::DeepSeekHttp);
    request.task = ProviderTask::TranscribePcm16 {
        pcm16: vec![42; 60 * 1024 * 1024],
    };
    request.timeout = Duration::from_secs(4);
    pool.submit(ProviderLane::Audio, request).unwrap();
    let error = wait_result(&mut pool).result.unwrap_err();
    assert!(error.contains("HTTP 503"), "{error}");
    let listener = server.join().unwrap();
    listener.set_nonblocking(true).unwrap();
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn batch_ws_caps_total_wire_bytes_even_for_discarded_interims() {
    use futures_util::SinkExt;
    use tokio_tungstenite::tungstenite::Message;

    let (endpoint, server) = batch_ws_fixture(|mut ws, id| async move {
        let draft = batch_sentence(&id, 1, false, &"x".repeat(64 * 1024));
        for _ in 0..530 {
            if ws.send(draft.clone()).await.is_err() {
                return;
            }
        }
        let _ = ws
            .send(batch_sentence(&id, 1, true, "tiny retained final"))
            .await;
        let _ = ws
            .send(Message::Text(
                serde_json::json!({
                    "header":{"event":"task-finished","task_id":id}
                })
                .to_string()
                .into(),
            ))
            .await;
    });
    let mut request = asr_request(endpoint);
    request.timeout = Duration::from_secs(5);
    let mut pool = ProviderPool::new().unwrap();
    pool.submit(ProviderLane::Audio, request).unwrap();
    let result = wait_result(&mut pool).result;
    server.join().unwrap();
    assert!(
        matches!(result, Err(ref error) if error.contains("累计接收字节")),
        "oversized interim flood was not rejected: {result:?}"
    );
}

#[test]
fn deepseek_caps_total_transcript_text_across_chunks() {
    use koe_client_providers::AsrTransportMode;
    use std::io::{BufReader, Read};

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}/asr", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let body = serde_json::json!({"text": "x".repeat(2 * 1024 * 1024 + 1)}).to_string();
        for _ in 0..2 {
            let (mut tcp, _) = listener.accept().unwrap();
            tcp.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut reader = BufReader::new(&mut tcp);
            let (_, len) = read_streamed_http_head(&mut reader);
            assert_eq!(
                std::io::copy(&mut reader.take(len as u64), &mut std::io::sink()).unwrap(),
                len as u64
            );
            write_json_response(&mut tcp, &body);
        }
    });
    let mut request = asr_request(endpoint);
    request.config = request.config.with_asr_mode(AsrTransportMode::DeepSeekHttp);
    request.task = ProviderTask::TranscribePcm16 {
        pcm16: vec![1; 140 * 32_000],
    };
    request.timeout = Duration::from_secs(5);
    let mut pool = ProviderPool::new().unwrap();
    pool.submit(ProviderLane::Audio, request).unwrap();
    let result = wait_result(&mut pool).result;
    server.join().unwrap();
    let outcome = result.map(|_| "transcript unexpectedly exceeded the cumulative limit");
    assert!(
        matches!(outcome, Err(ref error) if error.contains("4 MiB")),
        "{outcome:?}"
    );
}
